//! The single-node targets (D0094, D0011). `make node-test` runs these one at a
//! time between `make up-node`, `make up-node NODE=2 MAX_PAGES=50` and `make reset`; each
//! test checks one stage. The federation URL and public key are the ones `make status`
//! prints, so its output is checked against the running node.

mod support;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use common::{FederationAnswer, FederationRequest, IngestDocument, Language, SearchResponse};

use support::{Host, client, fetched_entries, node};

/// A word no generated page contains, on the page ingested before the reset.
const RESET_WORD: &str = "resetmarker5b1e9c";
/// `make up-node NODE=2 MAX_PAGES=50`.
const MAX_PAGES: u32 = 50;
/// Host ports compose publishes on 127.0.0.1 only: web, index, crawler and engine API, filters-1,
/// the mock sites, Wikipedia and `intranet.test`. Ports of services `up-node` does not start
/// are refused all the more.
const LOOPBACK_PORTS: [u16; 9] = [8080, 29171, 29172, 29173, 29175, 29176, 29900, 29901, 29902];

/// What `make status` prints for the running node.
struct NodeInfo {
    web: String,
    federation: String,
    key: String,
}

fn node_info() -> NodeInfo {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = std::process::Command::new("make")
        .args(["-s", "--no-print-directory", "-C", root, "status"])
        .output()
        .expect("make status");
    assert!(output.status.success(), "make status: {output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let field = |label: &str| -> String {
        text.lines()
            .find_map(|line| line.strip_prefix(label))
            .unwrap_or_else(|| panic!("no {label:?} in\n{text}"))
            .trim()
            .to_owned()
    };
    let info = NodeInfo {
        web: field("Web UI:"),
        federation: field("Federation URL:"),
        key: field("Public key:"),
    };
    for entry in [
        format!("{} high {}", info.federation, info.key),
        format!("{} low", info.federation),
    ] {
        assert!(
            text.lines().any(|line| line.trim() == entry),
            "no MYRIAD_PEERS entry {entry:?} in\n{text}"
        );
    }
    info
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

fn header<'a>(response: &'a reqwest::Response, name: &str) -> &'a str {
    response
        .headers()
        .get(name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}

#[tokio::test]
#[ignore = "needs make node-test"]
async fn start_crawl_finishes_and_lan_answers_signed_only_on_29174() {
    let info = node_info();
    let federation = reqwest::Url::parse(&info.federation).unwrap();
    assert_eq!(federation.port(), Some(29174), "{federation}");
    let lan_ip = federation.host_str().unwrap().to_owned();
    assert!(
        !lan_ip
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .unwrap()
            .is_loopback(),
        "make status prints a loopback federation URL: {federation}"
    );
    let web = client().get(&info.web).send().await.unwrap();
    assert!(web.status().is_success(), "{}: {}", info.web, web.status());

    let node = node(1);
    node.finished_status().await;
    let blog = Host::mock("blog.test");
    let entry = fetched_entries(node, &blog)
        .await
        .into_iter()
        .next()
        .expect("no blog page fetched");

    let key = SigningKey::from_bytes(&random::<32>());
    let request = FederationRequest {
        query: entry.title.clone(),
        sent_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        nonce: URL_SAFE_NO_PAD.encode(random::<16>()),
        to: None,
        filters: None,
    };
    let body = serde_json::to_vec(&request).unwrap();
    let response = client()
        .post(federation.join("/federation/search").unwrap())
        .header(
            "Myriad-Key",
            URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes()),
        )
        .header(
            "Myriad-Signature",
            URL_SAFE_NO_PAD.encode(key.sign(&body).to_bytes()),
        )
        .header("Myriad-Protocol", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    assert_eq!(header(&response, "Myriad-Protocol"), "1");

    // The key make status prints is the one the node signs with.
    let node_key = info.key;
    assert_eq!(header(&response, "Myriad-Key"), node_key);
    let signature: [u8; 64] = URL_SAFE_NO_PAD
        .decode(header(&response, "Myriad-Signature"))
        .unwrap()
        .try_into()
        .unwrap();
    let node_key: [u8; 32] = URL_SAFE_NO_PAD
        .decode(&node_key)
        .unwrap()
        .try_into()
        .unwrap();
    let answer_body = response.bytes().await.unwrap();
    VerifyingKey::from_bytes(&node_key)
        .unwrap()
        .verify_strict(&answer_body, &Signature::from_bytes(&signature))
        .expect("answer signature");
    let answer: FederationAnswer = serde_json::from_slice(&answer_body).unwrap();
    assert_eq!(answer.nonce, request.nonce);
    assert!(
        answer.results.iter().any(|r| r.url == entry.url),
        "{answer:?}"
    );

    // Every other published port stays on 127.0.0.1.
    let quick = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    for port in LOOPBACK_PORTS {
        let url = format!("http://{lan_ip}:{port}/health");
        assert!(quick.get(&url).send().await.is_err(), "{url} answered");
    }
    // The ports of the services `up-node` started do answer there, so the refusals above are
    // not just services that are not running.
    for port in [8080, 29171, 29172, 29173, 29900, 29902] {
        let url = format!("http://127.0.0.1:{port}/health");
        assert!(quick.get(&url).send().await.is_ok(), "{url} did not answer");
    }
}

fn reset_document() -> IngestDocument {
    let text = format!("The {RESET_WORD} page exists only until make reset.");
    IngestDocument {
        url: "https://reset.example/".into(),
        title: "Reset marker".into(),
        snippet_text: text.clone(),
        text,
        description: None,
        language: Some(Language::En),
        max_snippet_chars: None,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

/// Searches the engine once it answers.
async fn search_reset_word() -> SearchResponse {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let mut url = reqwest::Url::parse(&format!("{}/search", node(1).engine())).unwrap();
        url.query_pairs_mut()
            .append_pair("q", RESET_WORD)
            .append_pair("local_only", "true");
        match client().get(url).send().await {
            Ok(response) if response.status().is_success() => {
                return response.json().await.unwrap();
            }
            other => assert!(Instant::now() < deadline, "engine not ready: {other:?}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test]
#[ignore = "needs make node-test"]
async fn before_reset_an_ingested_page_is_found() {
    let document = reset_document();
    let response = client()
        .post(format!("{}/documents", node(1).index()))
        .json(&document)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    support::searchable(node(1), RESET_WORD, &document.url).await;
    let found = search_reset_word().await;
    assert!(
        found.results.iter().any(|r| r.url == document.url),
        "{found:?}"
    );
}

#[tokio::test]
#[ignore = "needs make node-test"]
async fn node_2_with_max_pages_50() {
    // Node 1's services run with node 2's seeds; the crawler keeps node 1's address.
    let status = node(1).finished_status().await;
    for host in support::node(2).hosts {
        assert!(
            status.public.hosts.contains_key(*host),
            "{host} missing from {status:?}"
        );
    }
    for host in ["news-a.test", "mixed-a.test"] {
        assert!(
            !status.public.hosts.contains_key(host),
            "{host} in {status:?}"
        );
    }
    for (host, counts) in status.public.hosts.iter().chain(&status.private.hosts) {
        assert!(counts.fetched <= MAX_PAGES, "{host}: {counts:?}");
    }
    // Between half and all, as for the compose crawl (D0009): the seed hosts and
    // `intranet.test` have 100 pages or more, so a crawl stopping well short of 50 shows here.
    let seeded = support::node(2)
        .hosts
        .iter()
        .map(|host| (*host, &status.public))
        .chain([(testbed::generate::INTRANET_HOST, &status.private)]);
    for (host, scope) in seeded {
        let counts = scope
            .hosts
            .get(host)
            .unwrap_or_else(|| panic!("{host} missing from {status:?}"));
        assert!(
            (MAX_PAGES / 2..=MAX_PAGES).contains(&counts.fetched),
            "{host}: {counts:?}"
        );
    }
}

#[tokio::test]
#[ignore = "needs make node-test"]
async fn after_reset_the_page_is_gone() {
    let found = search_reset_word().await;
    assert!(
        !found.results.iter().any(|r| r.url == reset_document().url),
        "{found:?}"
    );
}
