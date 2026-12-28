//! Helpers the module tests share: the service on 127.0.0.1:0 with an injected clock (so
//! probation and the domain cap are tested without a test-only variable or route), taggers and
//! the keys of the nodes around it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::Value;

use common::TagDirection;
use common::subscription::{self, Subscription, VerifiedRelease};
use common::{Certificate, SignedManifest, Tag, Tier, signing};

use crate::config::Config;
use crate::routes::{maintainer_router, public_router};
use crate::state::{Filters, unix_now};
use crate::store;

/// Node 1 is the maintainer's own node, node 2 is high trust, node 3 low trust, node 4 unknown.
pub fn node(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

pub fn public(key: &SigningKey) -> String {
    signing::encode_key(&key.verifying_key())
}

/// The community root of the chain tests; node 6 is a node it certified, node 7 one it did not.
pub fn root() -> SigningKey {
    node(5)
}

pub fn root_var() -> String {
    format!("http://engine-root:29174 {}", public(&root()))
}

/// The repository's metadata file of the four compose filters.
pub fn meta_file() -> String {
    format!(
        "{}/../../config/filters-meta.json",
        env!("CARGO_MANIFEST_DIR")
    )
}

pub struct Service {
    pub filters: Arc<Filters>,
    pub public: String,
    pub maintainer: String,
    /// The maintainer token as read from the data directory.
    pub token: String,
    pub dir: Arc<tempfile::TempDir>,
    pub clock: Arc<AtomicU64>,
    pub http: reqwest::Client,
}

/// Serves `router` on a free local port and returns its base URL.
pub async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{addr}")
}

impl Service {
    pub async fn start(vars: &[(&str, &str)]) -> Service {
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let clock = Arc::new(AtomicU64::new(unix_now()));
        Service::start_in(dir, clock, vars).await
    }

    pub async fn start_in(
        dir: Arc<tempfile::TempDir>,
        clock: Arc<AtomicU64>,
        vars: &[(&str, &str)],
    ) -> Service {
        let peers = format!(
            "http://engine-2:29174 high {},http://engine-3:29174 low {},{}",
            public(&node(2)),
            public(&node(3)),
            fellow_peers(&[node(1), node(2)])
        );
        let mut all: Vec<(String, String)> = vec![
            ("MYRIAD_DATA_DIR".into(), dir.path().display().to_string()),
            ("MYRIAD_MAINTAINER_NODE_KEY".into(), public(&node(1))),
            ("MYRIAD_PEERS".into(), peers),
            ("MYRIAD_TAG_RATE_PER_IP".into(), "100000,100000".into()),
        ];
        for (name, value) in vars {
            all.retain(|(known, _)| known != name);
            all.push((name.to_string(), value.to_string()));
        }
        let config = Config::from_vars(|name| {
            all.iter()
                .find(|(known, _)| known == name)
                .map(|(_, value)| value.clone())
        })
        .unwrap();
        let time = clock.clone();
        let filters =
            Filters::start(config, Arc::new(move || time.load(Ordering::SeqCst))).unwrap();
        let token = std::fs::read_to_string(dir.path().join("maintainer.token")).unwrap();
        Service {
            public: serve(public_router(filters.clone())).await,
            maintainer: serve(maintainer_router(filters.clone())).await,
            token: token.trim().to_owned(),
            filters,
            dir,
            clock,
            http: reqwest::Client::new(),
        }
    }

    /// The same data directory and clock, with other variables.
    pub async fn restart(&self, vars: &[(&str, &str)]) -> Service {
        Service::start_in(self.dir.clone(), self.clock.clone(), vars).await
    }

    pub fn today(&self) -> u32 {
        self.filters.today()
    }

    pub fn advance_days(&self, days: u64) {
        self.clock.fetch_add(days * 86_400, Ordering::SeqCst);
    }

    /// A `POST /tags` of `body` signed by `forwarder`, as an engine sends it.
    pub fn forwarded(&self, body: &[u8], forwarder: &SigningKey) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(format!("{}/tags", self.public))
            .header("content-type", "application/json")
            .body(body.to_vec());
        for (name, value) in signing::request_headers(forwarder, body) {
            request = request.header(name, value);
        }
        request
    }

    /// `body` forwarded by the issuer of its certificate, or by node 1 when it has none.
    pub async fn send_raw(&self, body: &Value) -> StatusCode {
        let issuer = body["certificate"]["issuer_key"].as_str();
        let bytes = serde_json::to_vec(body).unwrap();
        let sent = self.forwarded(&bytes, &forwarder(issuer)).send().await;
        sent.unwrap().status()
    }

    /// The JSON body of the 409 `tag` gets; panics on another answer.
    pub async fn conflict(&self, tag: &Tag) -> common::TagConflict {
        let body = serde_json::to_vec(tag).unwrap();
        let issuer = tag.certificate.as_ref().map(|c| c.issuer_key.as_str());
        let response = self.forwarded(&body, &forwarder(issuer)).send().await;
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response.headers()["content-type"], "application/json");
        response.json().await.unwrap()
    }

    pub async fn send(&self, tag: &Tag) -> StatusCode {
        self.send_raw(&serde_json::to_value(tag).unwrap()).await
    }

    /// Sends 16 at a time; every one must be stored.
    pub async fn send_all(&self, tags: Vec<Tag>) {
        for chunk in tags.chunks(16) {
            let mut sending = tokio::task::JoinSet::new();
            for tag in chunk {
                let body = serde_json::to_vec(tag).unwrap();
                let issuer = tag.certificate.as_ref().map(|c| c.issuer_key.as_str());
                let request = self.forwarded(&body, &forwarder(issuer));
                sending.spawn(async move { request.send().await.unwrap() });
            }
            while let Some(response) = sending.join_next().await {
                assert_eq!(response.unwrap().status(), StatusCode::ACCEPTED);
            }
        }
    }

    /// A request to the maintainer API with the service's token.
    pub fn maintainer_request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.maintainer))
            .bearer_auth(&self.token)
    }

    pub async fn release(&self) {
        let response = self
            .maintainer_request(reqwest::Method::POST, "/release")
            .send()
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "{}",
            response.text().await.unwrap()
        );
    }

    pub async fn maintain(&self, method: reqwest::Method, path: &str, body: Value) -> StatusCode {
        self.maintainer_request(method, path)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    }

    /// Makes `tagger` high trust in every filter.
    pub async fn make_high(&self, tagger: &Tagger) {
        let trust = serde_json::json!({ "tagger_key": public(&tagger.key), "trust": "high" });
        assert_eq!(
            self.maintain(reqwest::Method::PUT, "/taggers", trust).await,
            StatusCode::NO_CONTENT
        );
    }

    /// The review queue as `(filter, id, reason)`.
    pub async fn review(&self) -> Vec<(String, String, String)> {
        let entries: Vec<Value> = self
            .maintainer_request(reqwest::Method::GET, "/review")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        entries
            .iter()
            .map(|e| {
                let field = |name: &str| e[name].as_str().unwrap().to_owned();
                (field("filter"), field("id"), field("reason"))
            })
            .collect()
    }

    pub fn in_review(
        review: &[(String, String, String)],
        filter: &str,
        id: &str,
        reason: &str,
    ) -> bool {
        review
            .iter()
            .any(|(f, i, r)| f == filter && i == id && r == reason)
    }

    /// Id to source.
    pub async fn entries(&self, filter: &str) -> BTreeMap<String, String> {
        let entries: Vec<Value> = self
            .maintainer_request(reqwest::Method::GET, &format!("/filters/{filter}/entries"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        entries
            .iter()
            .map(|e| {
                (
                    e["id"].as_str().unwrap().to_owned(),
                    e["source"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    pub async fn reopen(&self, body: Value) -> u64 {
        let response = self
            .maintainer_request(reqwest::Method::POST, "/reopen")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["reopened"]
            .as_u64()
            .unwrap()
    }

    pub fn subscription(&self, filter: &str, tier: Tier) -> Subscription {
        let entry = format!(
            "{}/filters/{filter} {} {}",
            self.public,
            self.filters.public_key,
            serde_json::to_value(tier).unwrap().as_str().unwrap()
        );
        subscription::parse_subscriptions(&entry).unwrap().remove(0)
    }

    /// The current release of `filter` as a subscriber of its tier gets it.
    pub async fn fetch(&self, filter: &str) -> VerifiedRelease {
        let url = format!("{}/filters/{filter}/manifest", self.public);
        let signed: SignedManifest = self
            .http
            .get(url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        subscription::fetch(
            &self.http,
            &self.subscription(filter, signed.manifest.tier),
            None,
            unix_now(),
            self.filters.config.label_cap,
        )
        .await
        .unwrap()
        .unwrap()
    }

    /// Every file under the data directory with its bytes.
    pub fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        let mut dirs = vec![self.dir.path().to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    files.push((path.clone(), std::fs::read(path).unwrap()));
                }
            }
        }
        files
    }

    /// Every document under the data directory, by the path its file had, and every file that is
    /// not a database.
    pub fn documents(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for (path, bytes) in self.files() {
            if path
                .file_name()
                .is_some_and(|name| name == common::store::FILE)
            {
                let dir = path.parent().unwrap();
                for name in common::store::names(dir).unwrap() {
                    let bytes = common::store::read(&dir.join(&name)).unwrap().unwrap();
                    found.push((dir.join(name), bytes));
                }
            } else {
                found.push((path, bytes));
            }
        }
        found
    }

    /// The document `file` of `filter` as text; empty while there is none.
    pub fn read(&self, filter: &str, file: &str) -> String {
        let path = store::filter_dir(self.dir.path(), filter).join(file);
        let bytes = common::store::read(&path).unwrap().unwrap_or_default();
        String::from_utf8(bytes).unwrap()
    }

    /// The signed record of one filter's verdict on `id`.
    pub fn verdict(&self, filter: &str, id: &str) -> Value {
        let verdicts: Value = serde_json::from_str(&self.read(filter, "verdicts.json")).unwrap();
        verdicts[id].clone()
    }

    /// Counted votes and reports the filter holds on `id`.
    pub fn held(&self, filter: &str, id: &str) -> (usize, u32) {
        let state = self.filters.state.lock().unwrap();
        let filter = state.iter().find(|held| held.name == filter).unwrap();
        (
            filter.pending.get(id).map_or(0, |tally| tally.len()),
            filter.reports.get(id).copied().unwrap_or(0),
        )
    }

    /// `GET /filters` of the public API.
    pub async fn filter_index(&self) -> common::FilterIndex {
        let response = reqwest::get(format!("{}/filters", self.public))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    pub async fn all_filters(&self) -> Vec<Value> {
        let response = self
            .maintainer_request(reqwest::Method::GET, "/filters/all")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    pub fn hosted(filters: &[Value], name: &str) -> Value {
        filters
            .iter()
            .find(|filter| filter["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} not in {filters:?}"))
    }

    pub async fn post_text(&self, path: &str, body: Option<Value>) -> (StatusCode, String) {
        let mut request = self.maintainer_request(reqwest::Method::POST, path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        (response.status(), response.text().await.unwrap())
    }

    /// The version of the release `filter` serves, if any.
    pub async fn served_version(&self, filter: &str) -> Option<u64> {
        let response = reqwest::get(format!("{}/filters/{filter}/manifest", self.public))
            .await
            .unwrap();
        if response.status() == StatusCode::NOT_FOUND {
            return None;
        }
        let manifest: Value = response.json().await.unwrap();
        manifest["manifest"]["version"].as_u64()
    }
}

/// Issuers of the certificates the tests made, so a tag is forwarded by the node that issued it.
static ISSUERS: Mutex<Vec<SigningKey>> = Mutex::new(Vec::new());

/// The node key that forwards a tag whose certificate names `issuer`: the one that issued it,
/// else node 1.
pub fn forwarder(issuer: Option<&str>) -> SigningKey {
    let issuers = ISSUERS.lock().unwrap();
    issuer
        .and_then(|issuer| issuers.iter().find(|key| public(key) == issuer))
        .cloned()
        .unwrap_or_else(|| node(1))
}

pub struct Tagger {
    pub key: SigningKey,
    pub certificate: Certificate,
}

impl Tagger {
    pub fn new(issuer: &SigningKey, day: u32) -> Tagger {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).unwrap();
        Tagger::with_key(SigningKey::from_bytes(&seed), issuer, day)
    }

    pub fn with_key(key: SigningKey, issuer: &SigningKey, day: u32) -> Tagger {
        let mut issuers = ISSUERS.lock().unwrap();
        if !issuers
            .iter()
            .any(|known| known.to_bytes() == issuer.to_bytes())
        {
            issuers.push(issuer.clone());
        }
        drop(issuers);
        let certificate = signing::certify(issuer, &public(&key), day);
        Tagger { key, certificate }
    }

    /// A tagger certified on `day` by `node`, carrying `node`'s certificate from `root` of
    /// `node_day`, as the forwarding engine attaches it.
    pub fn chained(node: &SigningKey, root: &SigningKey, day: u32, node_day: u32) -> Tagger {
        let mut tagger = Tagger::new(node, day);
        tagger.certificate.issuer_certificate = Some(Box::new(signing::certify_role(
            root,
            common::CertificateRole::Node,
            &public(node),
            node_day,
        )));
        tagger
    }

    pub fn tag(&self, id: &str, filter: &str, direction: TagDirection, day: u32) -> Tag {
        let mut tag = anonymous(id, filter, direction, day);
        signing::sign_tag(&self.key, self.certificate.clone(), &mut tag);
        tag
    }
}

pub fn anonymous(id: &str, filter: &str, direction: TagDirection, day: u32) -> Tag {
    Tag {
        id: id.into(),
        filter: filter.into(),
        direction,
        day,
        certificate: None,
        signature: None,
    }
}

/// The `k`th node trusted like `issuer` (k from 1 to 4): a verdict needs votes from distinct
/// issuers (D0055), so a group of taggers comes from `issuer` and its fellows.
pub fn fellow(issuer: &SigningKey, k: u8) -> SigningKey {
    let mut seed = issuer.to_bytes();
    seed[31] ^= k;
    SigningKey::from_bytes(&seed)
}

/// `MYRIAD_PEERS` entries making the fellows of `issuers` high trust.
fn fellow_peers(issuers: &[SigningKey]) -> String {
    issuers
        .iter()
        .flat_map(|issuer| (1..=4).map(move |k| fellow(issuer, k)))
        .enumerate()
        .map(|(i, key)| format!("http://fellow-{i}.test:29174 high {}", public(&key)))
        .collect::<Vec<_>>()
        .join(",")
}

/// `count` taggers past probation, the first certified by `issuer` and the others each by one
/// of its fellows, so they are trusted as `issuer` is and their votes form a verdict.
pub fn taggers(service: &Service, issuer: &SigningKey, count: usize) -> Vec<Tagger> {
    (0..count)
        .map(|k| match k {
            0 => Tagger::new(issuer, service.today() - 8),
            k => Tagger::new(&fellow(issuer, k as u8), service.today() - 8),
        })
        .collect()
}

/// One vote per tagger on `id`.
pub fn votes(
    service: &Service,
    taggers: &[Tagger],
    id: &str,
    filter: &str,
    direction: TagDirection,
) -> Vec<Tag> {
    taggers
        .iter()
        .map(|tagger| tagger.tag(id, filter, direction, service.today()))
        .collect()
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}
