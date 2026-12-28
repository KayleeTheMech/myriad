//! Feature tests against node 1 of the running compose nodes (all three for the sentinel). Start
//! them with `make feature-test`.

mod support;

use std::time::{Duration, Instant};

use serde_json::Value;

use common::{IngestDocument, Language};

use support::{NODES, node};

const READY_TIMEOUT: Duration = Duration::from_secs(60);

const SERVICES: [&str; 4] = ["web", "index", "crawler", "engine"];

/// Node 1's published address of `service`.
fn base_url(service: &str) -> String {
    let node = node(1);
    match service {
        "web" => node.web(),
        "index" => node.index(),
        "crawler" => node.crawler(),
        "engine" => node.engine(),
        _ => panic!("unknown service {service}"),
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build http client")
}

/// Polls every service's /health until it answers 200, failing with the name of the first
/// service that is not ready within the timeout.
async fn wait_until_ready(client: &reqwest::Client) {
    let deadline = Instant::now() + READY_TIMEOUT;
    for service in &SERVICES {
        let url = format!("{}/health", base_url(service));
        loop {
            let last_error = match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => break,
                Ok(resp) => format!("status {}", resp.status()),
                Err(err) => err.to_string(),
            };
            assert!(
                Instant::now() < deadline,
                "service `{}` not ready at {url} after {READY_TIMEOUT:?}: {last_error}",
                *service
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

async fn get(client: &reqwest::Client, url: &str) -> reqwest::Response {
    let resp = client
        .get(url)
        .send()
        .await
        .unwrap_or_else(|err| panic!("GET {url}: {err}"));
    assert!(
        resp.status().is_success(),
        "GET {url}: status {}",
        resp.status()
    );
    resp
}

fn content_type(resp: &reqwest::Response) -> String {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn every_service_reports_its_name_on_health() {
    let client = client();
    wait_until_ready(&client).await;
    for service in &SERVICES {
        let url = format!("{}/health", base_url(service));
        let body: Value = get(&client, &url)
            .await
            .json()
            .await
            .unwrap_or_else(|err| panic!("GET {url}: body is not JSON: {err}"));
        assert_eq!(
            body["service"], *service,
            "GET {url}: wrong service in {body}"
        );
        assert!(
            body["version"].is_string(),
            "GET {url}: missing version in {body}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn only_the_crawler_reports_activity_on_health() {
    let client = client();
    wait_until_ready(&client).await;
    for service in &SERVICES {
        let url = format!("{}/health", base_url(service));
        let body: Value = get(&client, &url).await.json().await.unwrap();
        if *service == "crawler" {
            let activity = &body["crawler"];
            assert!(activity["in_flight"].is_u64(), "GET {url}: {body}");
            assert!(activity["panicked"].is_u64(), "GET {url}: {body}");
            assert!(
                activity["last_activity_secs"].is_u64() || activity["last_activity_secs"].is_null(),
                "GET {url}: {body}"
            );
        } else {
            assert!(body.get("crawler").is_none(), "GET {url}: {body}");
        }
    }
}

#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn engine_search_returns_query_and_results() {
    let client = client();
    wait_until_ready(&client).await;
    let url = format!("{}/search?q=hello", base_url("engine"));
    let body: Value = get(&client, &url)
        .await
        .json()
        .await
        .unwrap_or_else(|err| panic!("GET {url}: body is not JSON: {err}"));
    assert_eq!(body["query"], "hello", "GET {url}: wrong query in {body}");
    assert!(
        body["results"].is_array(),
        "GET {url}: results is not an array in {body}"
    );
}

#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn web_home_page_has_search_form() {
    let client = client();
    wait_until_ready(&client).await;
    let url = format!("{}/", base_url("web"));
    let resp = get(&client, &url).await;
    let content_type = content_type(&resp);
    assert!(
        content_type.starts_with("text/html"),
        "GET {url}: content type {content_type:?}"
    );
    let html = resp.text().await.expect("read body");
    assert!(html.contains("<form"), "GET {url}: no form in\n{html}");
}

/// Web renders this page from the engine, so a 200 proves the wiring inside the compose network.
#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn web_search_renders_results_page() {
    let client = client();
    wait_until_ready(&client).await;
    let url = format!("{}/search?q=hello", base_url("web"));
    let resp = get(&client, &url).await;
    let content_type = content_type(&resp);
    assert!(
        content_type.starts_with("text/html"),
        "GET {url}: content type {content_type:?}"
    );
    let html = resp.text().await.expect("read body");
    assert!(
        html.contains("<html") || html.contains("<!DOCTYPE") || html.contains("<!doctype"),
        "GET {url}: not an HTML document\n{html}"
    );
}

/// A word no other document contains, so the page is the only hit.
const FEATURE_TERM: &str = "quorblaxite";

fn feature_document(
    path: &str,
    description: Option<&str>,
    max_snippet_chars: Option<u32>,
) -> IngestDocument {
    let text = format!(
        "The {FEATURE_TERM} mineral is described here at length for the Collective of Myriads feature test."
    );
    IngestDocument {
        url: format!("https://feature.example/{path}"),
        title: format!("Feature page {path}"),
        snippet_text: text.clone(),
        text,
        description: description.map(str::to_owned),
        language: Some(Language::En),
        max_snippet_chars,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

async fn ingest(client: &reqwest::Client, document: &IngestDocument) {
    let url = format!("{}/documents", base_url("index"));
    let resp = client
        .post(&url)
        .json(document)
        .send()
        .await
        .unwrap_or_else(|err| panic!("POST {url}: {err}"));
    assert!(
        resp.status().is_success(),
        "POST {url}: status {}",
        resp.status()
    );
}

async fn web_search(client: &reqwest::Client, query: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("{}/search", base_url("web"))).unwrap();
    url.query_pairs_mut().append_pair("q", query);
    get(client, url.as_str())
        .await
        .text()
        .await
        .expect("read body")
}

/// D0006: the publisher description is the snippet, and `nosnippet` removes it.
#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn ingested_page_is_found_in_web_ui_with_snippet() {
    let client = client();
    wait_until_ready(&client).await;
    let description = "Publisher description of the feature page.";
    let with_snippet = feature_document("described", Some(description), None);
    let without_snippet = feature_document("nosnippet", Some("Hidden description text."), Some(0));
    ingest(&client, &with_snippet).await;
    ingest(&client, &without_snippet).await;
    support::searchable(node(1), FEATURE_TERM, &without_snippet.url).await;

    let html = web_search(&client, FEATURE_TERM).await;
    assert!(
        html.contains(&with_snippet.url),
        "result missing in\n{html}"
    );
    assert!(
        html.contains(description),
        "description snippet missing in\n{html}"
    );
    assert!(
        html.contains(&without_snippet.url),
        "nosnippet page missing in\n{html}"
    );
    assert!(
        !html.contains("Hidden description text."),
        "nosnippet ignored in\n{html}"
    );
}

/// Sends the sentinel through every node's web UI with low-trust peers asked, so it crosses every
/// federation link; `make feature-test` then fails if any container log or data volume contains
/// it (D0006, D0105).
///
/// Alone, the sentinel matches nothing. With a word every blog page may hold, the AND search
/// finds nothing, the OR fallback finds pages, and each peer answer has a result the engine
/// re-fetches with the whole query as terms: the sentinel also crosses engine → crawler `/verify`.
#[tokio::test]
#[ignore = "needs the example node: make feature-test"]
async fn sentinel_query_goes_through_every_node() {
    let client = client();
    wait_until_ready(&client).await;
    let sentinel =
        std::env::var("MYRIAD_SENTINEL").expect("MYRIAD_SENTINEL is set by the Makefile");
    for node in &NODES {
        let html = sentinel_search(&client, node, &sentinel).await;
        assert!(
            html.contains("No results"),
            "node {}: sentinel matched something in\n{html}",
            node.number
        );
        let html = sentinel_search(&client, node, &format!("{sentinel} garden")).await;
        assert!(
            !html.contains("No results"),
            "node {}: the OR fallback found nothing, so no re-fetch carries the sentinel\n{html}",
            node.number
        );
    }
    // The re-fetch checks run after the answer; let them finish before the log check.
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// The web UI's results page for `query` with low trust on, once both peers answered.
async fn sentinel_search(client: &reqwest::Client, node: &support::Node, query: &str) -> String {
    const ANSWERED: &str = r#"<span class="outcome">answered</span>"#;
    {
        let mut url = reqwest::Url::parse(&format!("{}/search", node.web())).unwrap();
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("low_trust", "on");
        // Both peers must answer, or the query did not cross the federation links; a peer that
        // answered 429 is not asked again for its first back-off of 30 s.
        const BACKING_OFF: &str = r#"<span class="outcome">backing off</span>"#;
        let mut html = String::new();
        for _ in 0..5 {
            html = get(client, url.as_str()).await.text().await.unwrap();
            if html.matches(ANSWERED).count() == 2 {
                break;
            }
            let wait = if html.contains(BACKING_OFF) { 31 } else { 2 };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
        assert_eq!(
            html.matches(ANSWERED).count(),
            2,
            "node {}: not both peers answered\n{html}",
            node.number
        );
        html
    }
}

/// `name=value` of each `Set-Cookie`, attributes dropped.
fn cookie_pairs(response: &reqwest::Response) -> Vec<String> {
    let values = response.headers().get_all("set-cookie").iter();
    values
        .map(|value| {
            let value = value.to_str().unwrap();
            value.split(';').next().unwrap().to_owned()
        })
        .collect()
}

/// Node 1's maintainer dashboard (D0017, D0086): web-1 got `keys/maintainer.token` from the
/// Makefile, the login takes it, and the page shows the crawl's hosts, the engine's releases and
/// the node figures from the running crawler and engine, with no private host name.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_maintainer_dashboard_logs_in_with_the_token_and_shows_the_running_node() {
    let path = format!("{}/../../keys/maintainer.token", env!("CARGO_MANIFEST_DIR"));
    let token = std::fs::read_to_string(&path).unwrap();
    node(1).finished_status().await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let dashboard = format!("{}/maintainer", node(1).web());
    let login = client.get(&dashboard).send().await.unwrap();
    assert_eq!(login.status(), 200);
    let visitor = cookie_pairs(&login).join("; ");
    let form = login.text().await.unwrap();
    assert!(form.contains(r#"type="password""#), "{form}");
    let csrf = form.split(r#"name="csrf" value=""#).nth(1).unwrap();
    let csrf = csrf.split('"').next().unwrap();

    let post = |secret: String| {
        client
            .post(format!("{dashboard}/login"))
            .header("cookie", &visitor)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("csrf={csrf}&secret={secret}"))
            .send()
    };
    let refused = post(format!("{}x", token.trim())).await.unwrap();
    assert_eq!(refused.status(), 403);
    assert!(cookie_pairs(&refused).is_empty());
    let accepted = post(token.trim().to_owned()).await.unwrap();
    assert_eq!(accepted.status(), 303);
    let session = cookie_pairs(&accepted);
    assert_eq!(session.len(), 1, "{session:?}");
    let cookies = format!("{visitor}; {}", session[0]);

    // filters-1 releases every 30 s and the engine polls every 5 s, so the first release may
    // still be on its way.
    let start = Instant::now();
    let page = loop {
        let response = client.get(&dashboard).header("cookie", &cookies);
        let page = response.send().await.unwrap().text().await.unwrap();
        if page.contains("<td>slop</td>") || start.elapsed() > Duration::from_secs(90) {
            break page;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    };
    assert!(page.contains("Maintainer dashboard"), "{page}");
    for host in node(1).hosts {
        assert!(
            page.contains(&format!(r#"<td class="url">{host}</td>"#)),
            "{host}\n{page}"
        );
    }
    assert!(page.contains("<td>slop</td>"), "no slop release\n{page}");
    assert!(page.contains("pages indexed"), "no node figures\n{page}");
    // Crawl detail (2.13): the public crawl's pace line names a start and bytes fetched, and the
    // recent pages name a seed host.
    let pace = page.split(r#"<p class="pace muted">"#).nth(1).unwrap();
    let pace = pace.split("</p>").next().unwrap();
    assert!(
        pace.contains("started") && pace.contains("fetched"),
        "{pace}"
    );
    assert!(
        !pace.contains("<strong>0 B</strong>"),
        "no bytes counted: {pace}"
    );
    let recent = page.split("dashboard-recent").nth(1).unwrap();
    let recent = recent.split("</section>").next().unwrap();
    assert!(
        node(1).hosts.iter().any(|host| recent.contains(host)),
        "no seed host among the recent pages\n{recent}"
    );
    // intranet.test may show as a public host: public pages link to it and the address check
    // refused those links. Its pages come only from the private crawl, shown as counts.
    let private = page.split("dashboard-private").nth(1).unwrap();
    let private = private.split("</section>").next().unwrap();
    assert!(
        private.contains("<li><strong>1</strong> host</li>"),
        "{private}"
    );
    assert!(!private.contains(".test"), "{private}");
    assert!(!page.contains("intranet.test:"), "a private URL\n{page}");
}

/// Every node's web has the dashboard with its own token (D0086): web-2 and web-3 take
/// `keys/dashboard-N.token` and refuse node 1's.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn every_node_has_a_dashboard_with_its_own_token() {
    let keys = format!("{}/../../keys", env!("CARGO_MANIFEST_DIR"));
    let node_1 = std::fs::read_to_string(format!("{keys}/maintainer.token")).unwrap();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for n in [2, 3] {
        let own = std::fs::read_to_string(format!("{keys}/dashboard-{n}.token")).unwrap();
        assert_ne!(own.trim(), node_1.trim());
        let dashboard = format!("{}/maintainer", node(n).web());
        let login = |secret: String| {
            let client = client.clone();
            let dashboard = dashboard.clone();
            async move {
                let form = client.get(&dashboard).send().await.unwrap();
                assert_eq!(form.status(), 200, "node {n}");
                let visitor = cookie_pairs(&form).join("; ");
                let form = form.text().await.unwrap();
                let csrf = form.split(r#"name="csrf" value=""#).nth(1).unwrap();
                let csrf = csrf.split('"').next().unwrap().to_owned();
                client
                    .post(format!("{dashboard}/login"))
                    .header("cookie", &visitor)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(format!("csrf={csrf}&secret={secret}"))
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(login(node_1.trim().to_owned()).await, 403, "node {n}");
        assert_eq!(login(own.trim().to_owned()).await, 303, "node {n}");
    }
}

/// Node 1's public display page (D0088) after its crawl: the last pages name a seed host,
/// and neither the page nor its data route names the private crawl's host.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_display_page_shows_the_public_crawl_and_nothing_private() {
    node(1).finished_status().await;
    let client = client();
    let page = client
        .get(format!("{}/display", node(1).web()))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let page = page.text().await.unwrap();
    let recent = page.split(r#"class="recent-pages""#).nth(1).unwrap();
    let recent = recent.split("</ul>").next().unwrap();
    assert!(
        node(1)
            .hosts
            .iter()
            .any(|host| recent.contains(&format!(r#"<span class="url">{host}</span>"#))),
        "no seed host among the recent pages\n{recent}"
    );
    let data = client
        .get(format!("{}/display/data", node(1).web()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for text in [&page, &data] {
        assert!(!text.contains("intranet.test"), "a private host\n{text}");
    }
}

/// Node 1's peers page (D0069) names engine-2 with the page count engine-2 signed in
/// its `/federation/info`, polled every 60 s.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_peers_page_names_a_peer_with_the_pages_it_indexes() {
    node(2).finished_status().await;
    let client = client();
    let start = Instant::now();
    let panel = loop {
        let page = client
            .get(format!("{}/peers", node(1).web()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let panel = page
            .split(r#"<section class="box peer-card">"#)
            .find(|panel| panel.contains("http://engine-2:29174"))
            .map(str::to_owned);
        if let Some(panel) = panel.filter(|panel| panel.contains("pages indexed")) {
            break panel;
        }
        assert!(
            start.elapsed() < Duration::from_secs(150),
            "engine-2 never described itself\n{page}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    assert!(panel.contains("high trust"), "{panel}");
    let pages = panel.split("<strong>").nth(1).unwrap();
    let pages = pages.split("</strong>").next().unwrap();
    // The figure may carry thousands separators.
    let pages: u64 = pages
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap();
    assert!(pages > 0, "{panel}");
}

/// filters-1's maintainer API, which peers on `federation` can reach, answers only with the token
/// from `make keys`.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_maintainer_api_needs_its_token() {
    let path = format!("{}/../../keys/maintainer.token", env!("CARGO_MANIFEST_DIR"));
    let token = std::fs::read_to_string(&path).unwrap();
    let longer = format!("{}x", token.trim());
    let client = client();
    let review = "http://localhost:29176/review";
    for wrong in [None, Some("wrong"), Some(longer.as_str())] {
        let mut request = client.get(review);
        if let Some(wrong) = wrong {
            request = request.bearer_auth(wrong);
        }
        let status = request.send().await.unwrap().status();
        assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "{wrong:?}");
    }
    let status = client
        .get(review)
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap()
        .status();
    assert!(status.is_success(), "{status}");
}

/// The index is the record of the slop counts (D0043): counts the crawler put survive an
/// index restart. The crawler sends only hosts that had blocked pages, which node 1 has none of
/// before the filters tests, so the counts are put here as the crawler would.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_index_keeps_the_slop_counts_across_a_restart() {
    let url = format!("{}/slop-counts", node(1).index());
    let client = client();
    let probe = "slop-counts-probe.test";
    let put = |blocked: u32, ingested: u32| {
        client
            .put(&url)
            .json(&serde_json::json!({ probe: { "blocked": blocked, "ingested": ingested } }))
            .send()
    };
    assert!(put(2, 6).await.unwrap().status().is_success());

    let (restarted, err) = support::hostile::compose(&["restart", "index-1"]);
    assert!(restarted, "{err}");
    let start = Instant::now();
    let after: Value = loop {
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            break response.json().await.unwrap();
        }
        assert!(start.elapsed() < READY_TIMEOUT, "index-1 did not come back");
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    assert_eq!(
        after[probe],
        serde_json::json!({ "blocked": 2, "ingested": 6 }),
        "{after}"
    );
    // Both counts 0 removes the host again.
    assert!(put(0, 0).await.unwrap().status().is_success());
}

/// The per-search ranking choice (D0040, item 7 slice B) reaches the engine: a subscribed
/// favor filter can be chosen, a name the node does not subscribe to is refused with a reason.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_search_may_choose_its_favor_filters_among_the_subscribed_ones() {
    let client = client();
    let search = |favor: &'static str| {
        client
            .get(format!(
                "{}/search?q=mineral&favor={favor}&disfavor=",
                node(2).engine()
            ))
            .send()
    };
    let chosen = search("useful").await.unwrap();
    assert_eq!(chosen.status(), 200);
    let refused = search("no-such-filter").await.unwrap();
    assert_eq!(refused.status(), 400);
    assert!(
        !refused.text().await.unwrap().is_empty(),
        "the refusal names no reason"
    );
}
