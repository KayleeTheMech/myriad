//! Taggers against `filters-1` on the running nodes, shared by `filters.rs` and `demo.rs`: tagger
//! certificates minted with the node keys in `keys/`, paced
//! sending, the scripted votes over the generated hosts (D0104) and the maintainer
//! API with its bearer token.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::{Certificate, Tag, TagDirection};
use testbed::mock_sites::ManifestEntry;

use super::{Host, NODES, client};

pub const FILTERS: &str = "http://localhost:29175";
pub const MAINTAINER: &str = "http://localhost:29176";
/// The generated hosts the scripted taggers vote over (choice 10).
pub const HOSTS: [&str; 7] = [
    "blog.test",
    "news-a.test",
    "news-b.test",
    "mixed-a.test",
    "mixed-b.test",
    "slop-a.test",
    "slop-b.test",
];
const VOTES_PER_PAGE: usize = 5;
const NOISE_PERCENT: u32 = 5;
/// filters-1's `MYRIAD_TAG_DOMAIN_CAP`: counted votes per certificate, domain and day. A page needs
/// 5 counted votes, so the scripted taggers are many certificates, each under the cap.
pub const DOMAIN_CAP: usize = 50;
/// Past `MYRIAD_TAG_PROBATION_DAYS` (7).
pub const AGED: u32 = 8;
/// Time for a release to reach the engines (poll 5 s), then the index and crawler (poll 5 s).
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// The filters every node subscribes to in some use (Makefile `SUBSCRIPTIONS_N`).
pub const FILTERS_SHOWN: [&str; 4] = ["slop", "useful", "transphobic", "trans-friendly"];

// --- keys, certificates and tags -------------------------------------------------------------

pub fn root() -> String {
    format!("{}/../..", env!("CARGO_MANIFEST_DIR"))
}

pub fn node_key(number: u16) -> SigningKey {
    let path = format!("{}/keys/node-{number}.key", root());
    let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
    let bytes: [u8; 32] = URL_SAFE_NO_PAD
        .decode(text.trim())
        .unwrap()
        .try_into()
        .unwrap();
    SigningKey::from_bytes(&bytes)
}

pub fn random_key() -> SigningKey {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    SigningKey::from_bytes(&bytes)
}

fn encode(key: &SigningKey) -> String {
    URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes())
}

fn sign(key: &SigningKey, bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(key.sign(bytes).to_bytes())
}

pub struct Tagger {
    key: SigningKey,
    pub certificate: Certificate,
}

impl Tagger {
    /// A fresh tagger key certified by `issuer`, dated `age` days back.
    pub fn new(issuer: &SigningKey, age: u32) -> Tagger {
        let key = random_key();
        let certificate = common::signing::certify(issuer, &encode(&key), common::today() - age);
        Tagger { key, certificate }
    }

    pub fn many(count: usize, issuer: &SigningKey, age: u32) -> Vec<Tagger> {
        (0..count).map(|_| Tagger::new(issuer, age)).collect()
    }

    pub fn tag(&self, id: &str, filter: &str, direction: TagDirection) -> Tag {
        let mut tag = anonymous(id, filter, direction);
        tag.certificate = Some(self.certificate.clone());
        tag.signature = Some(sign(&self.key, &tag.signed_bytes()));
        tag
    }
}

pub fn anonymous(id: &str, filter: &str, direction: TagDirection) -> Tag {
    Tag {
        id: id.to_owned(),
        filter: filter.to_owned(),
        direction,
        day: common::today(),
        certificate: None,
        signature: None,
    }
}

pub fn page_id(url: &str) -> String {
    format!("page:{}", common::canonical_page_id(url).unwrap())
}

pub fn domain_id(host: &str) -> String {
    format!("domain:{}", common::domain_id(host).unwrap())
}

// --- sending ---------------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
pub struct Sent {
    pub accepted: usize,
    pub limited: usize,
    pub refused: usize,
}

/// filters-1's per-IP rate per second, from the Makefile's `MYRIAD_TAG_RATE_PER_IP`.
pub fn rate_per_second() -> usize {
    std::env::var("MYRIAD_TAG_RATE_PER_IP")
        .ok()
        .and_then(|rate| rate.split(',').next()?.trim().parse().ok())
        .unwrap_or(500)
}

/// A `POST /tags` of `body` to filters-1 signed with `forwarder`, as an engine sends it: filters-1
/// takes tags from engines only (D0068).
pub fn forward_as(
    http: &reqwest::Client,
    body: Vec<u8>,
    forwarder: &SigningKey,
) -> reqwest::RequestBuilder {
    let mut request = http
        .post(format!("{FILTERS}/tags"))
        .header("content-type", "application/json")
        .body(body.clone());
    for (name, value) in common::signing::request_headers(forwarder, &body) {
        request = request.header(name, value);
    }
    request
}

/// [`forward_as`] with the node key of the engine that issued the tag's certificate, as it
/// would forward its own user's tag: node 1 to 3, or node 1 for an anonymous tag. A certificate
/// of any other issuer goes under a throwaway key, which filters-1 refuses.
pub fn forward(http: &reqwest::Client, tag: &Tag) -> reqwest::RequestBuilder {
    static NODE_KEYS: std::sync::OnceLock<Vec<SigningKey>> = std::sync::OnceLock::new();
    let nodes = NODE_KEYS.get_or_init(|| (1..=3).map(node_key).collect());
    let forwarder = match &tag.certificate {
        None => nodes[0].clone(),
        Some(certificate) => nodes
            .iter()
            .find(|key| encode(key) == certificate.issuer_key)
            .cloned()
            .unwrap_or_else(random_key),
    };
    forward_as(http, serde_json::to_vec(tag).unwrap(), &forwarder)
}

pub async fn post_tag(http: &reqwest::Client, tag: &Tag) -> reqwest::StatusCode {
    forward(http, tag).send().await.unwrap().status()
}

/// Sends `tags` in order at about 90 % of the per-IP rate, in batches every 100 ms; a 429 is sent
/// again later, so every paced tag arrives.
pub async fn send_paced(tags: Vec<Tag>) -> Sent {
    let per_batch = (rate_per_second() * 9 / 100).max(1);
    let http = client();
    let mut sent = Sent::default();
    let mut queue: VecDeque<Tag> = tags.into();
    while !queue.is_empty() {
        let started = Instant::now();
        let mut tasks = tokio::task::JoinSet::new();
        for tag in queue.drain(..per_batch.min(queue.len())) {
            let http = http.clone();
            tasks.spawn(async move {
                let status = post_tag(&http, &tag).await;
                (tag, status)
            });
        }
        while let Some(done) = tasks.join_next().await {
            let (tag, status) = done.unwrap();
            if status.is_success() {
                sent.accepted += 1;
            } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                sent.limited += 1;
                queue.push_back(tag);
            } else {
                sent.refused += 1;
            }
        }
        if let Some(rest) = Duration::from_millis(100).checked_sub(started.elapsed()) {
            tokio::time::sleep(rest).await;
        }
    }
    sent
}

// --- the filter maintainer --------------------------------------------------------------------

/// The maintainer API's token from `make keys`.
pub fn maintainer_token() -> String {
    let path = format!("{}/keys/maintainer.token", root());
    let token = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
    token.trim().to_owned()
}

pub async fn maintainer(method: reqwest::Method, path: &str, body: Value) -> Value {
    let response = client()
        .request(method, format!("{MAINTAINER}{path}"))
        .bearer_auth(maintainer_token())
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "{path}: {status} {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

pub async fn maintainer_get(path: &str) -> Value {
    super::json(
        client()
            .get(format!("{MAINTAINER}{path}"))
            .bearer_auth(maintainer_token()),
    )
    .await
}

/// What the next release of `filter` holds: id → source (`reference`, `verdict` or `cull`).
pub async fn entries(filter: &str) -> BTreeMap<String, String> {
    maintainer_get(&format!("/filters/{filter}/entries"))
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap().to_owned(),
                e["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

pub type Snapshot = BTreeMap<String, BTreeMap<String, String>>;

pub async fn snapshot() -> Snapshot {
    let mut snapshot = Snapshot::new();
    for filter in FILTERS_SHOWN {
        snapshot.insert(filter.to_owned(), entries(filter).await);
    }
    snapshot
}

/// The review queue as (filter, id, reason).
pub async fn review() -> Vec<(String, String, String)> {
    maintainer_get("/review")
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let text = |key: &str| e[key].as_str().unwrap_or_default().to_owned();
            (text("filter"), text("id"), text("reason"))
        })
        .collect()
}

/// Builds and signs every filter now; returns each filter's released version.
pub async fn release() -> BTreeMap<String, u64> {
    maintainer(reqwest::Method::POST, "/release", json!({})).await;
    let mut versions = BTreeMap::new();
    for filter in FILTERS_SHOWN {
        let signed: Value =
            super::json(client().get(format!("{FILTERS}/filters/{filter}/manifest"))).await;
        versions.insert(
            filter.to_owned(),
            signed["manifest"]["version"].as_u64().unwrap(),
        );
    }
    versions
}

/// Waits until every engine serves at least `versions` of the filters it subscribes to.
pub async fn engines_have(versions: &BTreeMap<String, u64>) {
    let start = Instant::now();
    for node in &NODES {
        loop {
            let filters: Value =
                super::json(client().get(format!("{}/filters", node.engine()))).await;
            let current = |name: &str| {
                filters["releases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["manifest"]["filter"] == name)
                    .and_then(|r| r["manifest"]["version"].as_u64())
            };
            let behind = versions
                .iter()
                .any(|(name, version)| current(name).is_some_and(|have| have < *version));
            let has_slop = current("slop").is_some();
            if !behind && has_slop {
                break;
            }
            assert!(
                start.elapsed() < APPLY_TIMEOUT,
                "node {}: releases {versions:?} not applied: {filters}",
                node.number
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

/// Polls `check` every 3 s until it holds or `APPLY_TIMEOUT` passes; returns the last result.
pub async fn eventually<F, Fut>(mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    loop {
        if check().await {
            return true;
        }
        if start.elapsed() > APPLY_TIMEOUT {
            return false;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

// --- scripted votes (choice 10) --------------------------------------------------------------

/// The manifests of [`HOSTS`], by host.
pub async fn manifests() -> BTreeMap<String, Vec<ManifestEntry>> {
    let mut manifests = BTreeMap::new();
    for host in HOSTS {
        manifests.insert(host.to_owned(), Host::mock(host).manifest().await);
    }
    manifests
}

/// A vote before it is signed: which pool tagger casts it, on what.
struct Planned {
    tagger: usize,
    id: String,
    filter: &'static str,
    direction: TagDirection,
}

/// Whether replica `replica`'s vote on `key` is noise: about `NOISE_PERCENT` %, the same every
/// run.
fn noisy(key: &str, replica: usize) -> bool {
    let digest = Sha256::digest(format!("{key}#{replica}"));
    u32::from_be_bytes(digest[..4].try_into().unwrap()) % 100 < NOISE_PERCENT
}

fn other(filter: &'static str) -> &'static str {
    match filter {
        "slop" => "useful",
        "useful" => "slop",
        "transphobic" => "trans-friendly",
        _ => "transphobic",
    }
}

/// The filters a page belongs to by the manifest: `slop` or `useful`, and its trans stance.
pub fn truth(entry: &ManifestEntry) -> Vec<&'static str> {
    let mut filters = vec![if entry.slop { "slop" } else { "useful" }];
    for label in &entry.bias {
        match label.as_str() {
            "transphobic" => filters.push("transphobic"),
            "trans-friendly" => filters.push("trans-friendly"),
            _ => {}
        }
    }
    filters
}

/// One `belongs` vote per page, filter and replica, 5 % sent to the other filter, in page order.
/// Within a domain, replica r's votes go to pool taggers `r·G + k/50`, so every tagger stays under
/// the domain cap and a page's replicas come from distinct taggers. Returns the plan and the pool
/// size it needs.
fn scripted_plan(manifests: &BTreeMap<String, Vec<ManifestEntry>>) -> (Vec<Planned>, usize) {
    let mut plan = Vec::new();
    let mut pool = 0;
    for entries in manifests.values() {
        let jobs: usize = entries.iter().map(|e| truth(e).len()).sum();
        let group = jobs.div_ceil(DOMAIN_CAP);
        pool = pool.max(VOTES_PER_PAGE * group);
        let mut done = [0usize; VOTES_PER_PAGE];
        for entry in entries {
            for (replica, done) in done.iter_mut().enumerate() {
                for filter in truth(entry) {
                    let filter = if noisy(&format!("{}|{filter}", entry.url), replica) {
                        other(filter)
                    } else {
                        filter
                    };
                    plan.push(Planned {
                        tagger: replica * group + *done / DOMAIN_CAP,
                        id: format!("page:{}", entry.canonical_id),
                        filter,
                        direction: TagDirection::Belongs,
                    });
                    *done += 1;
                }
            }
        }
    }
    (plan, pool)
}

/// The scripted taggers' signed votes over `manifests`, in plan order, from a pool of aged
/// certificates issued alternately by `node_1` and `node_2`; also the pool's size.
pub fn scripted_tags(
    manifests: &BTreeMap<String, Vec<ManifestEntry>>,
    node_1: &SigningKey,
    node_2: &SigningKey,
) -> (Vec<Tag>, usize) {
    let (plan, pool) = scripted_plan(manifests);
    let taggers: Vec<Tagger> = (0..pool)
        .map(|i| Tagger::new(if i % 2 == 0 { node_1 } else { node_2 }, AGED))
        .collect();
    let tags = plan
        .iter()
        .map(|vote| taggers[vote.tagger].tag(&vote.id, vote.filter, vote.direction))
        .collect();
    (tags, pool)
}
