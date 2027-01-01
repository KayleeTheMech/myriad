use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use tokio::net::TcpListener;

use common::test_support::serve as spawn;
use common::{
    Health, PeerOutcome, PeerReport, SearchDefaults, SearchResponse, SearchResult, Trust,
};

/// The crawler of webs without a dashboard; nothing listens there.
const NO_CRAWLER: &str = "http://127.0.0.1:1";
const SECRET: &str = "maintainer-secret-for-tests";
/// Any well-formed visitor cookie (32 bytes, base64url).
const VISITOR: &str = "myriad-visitor=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// The value of the first CSRF field of `page`.
fn csrf_field(page: &str) -> String {
    let rest = page.split(r#"name="csrf" value=""#).nth(1).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

/// Logs in to `web`'s dashboard as a browser holding [`VISITOR`]; the `Cookie` header that then
/// carries both cookies.
async fn maintainer_cookies(web: &str) -> String {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let login = client
        .get(format!("{web}/maintainer"))
        .header("cookie", VISITOR)
        .send()
        .await
        .unwrap();
    let token = csrf_field(&login.text().await.unwrap());
    let response = client
        .post(format!("{web}/maintainer/login"))
        .header("cookie", VISITOR)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("csrf={token}&secret={SECRET}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let session = response.headers()["set-cookie"].to_str().unwrap();
    format!("{VISITOR}; {}", session.split(';').next().unwrap())
}

/// Every `<script>` of `page` loads a file under `/static/` and holds no code of its own.
fn assert_scripts_are_files_under_static(page: &str) {
    for script in page.split("<script").skip(1) {
        let (opening, rest) = script.split_once('>').unwrap();
        assert!(opening.contains(r#" src="/static/"#), "<script{opening}>");
        assert!(rest.starts_with("</script>"), "<script{opening}>{rest}");
    }
}

#[derive(Deserialize)]
struct EngineParams {
    q: String,
}

async fn fake_engine(Query(params): Query<EngineParams>) -> Json<SearchResponse> {
    let results = match params.q.as_str() {
        "nothing" => Vec::new(),
        _ => vec![
            SearchResult {
                url: "https://example.org/rust".to_owned(),
                title: "Rust <lang>".to_owned(),
                snippet: format!("About {}", params.q),
                ..SearchResult::default()
            },
            SearchResult {
                url: "javascript:alert(1)".to_owned(),
                title: "Sneaky".to_owned(),
                snippet: String::new(),
                ..SearchResult::default()
            },
        ],
    };
    Json(SearchResponse {
        query: params.q,
        results,
        ..SearchResponse::default()
    })
}

async fn web_with_engine() -> String {
    let engine = spawn(Router::new().route("/search", get(fake_engine)).route(
        "/defaults",
        get(|| async { Json(SearchDefaults::default()) }),
    ))
    .await;
    spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await
}

#[tokio::test]
async fn index_renders_search_form() {
    let web =
        spawn(web::app(&web::Config::new("http://127.0.0.1:1", NO_CRAWLER), None).unwrap()).await;
    let response = reqwest::get(format!("{web}/")).await.unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains(r#"<form method="get" action="/search">"#));
    assert!(body.contains(r#"name="q""#));
    assert_scripts_are_files_under_static(&body);
}

#[tokio::test]
async fn only_the_results_page_loads_the_tagging_script_and_the_binary_serves_it() {
    let (web, _) = recording_engine(vec![]).await;
    let script = r#"<script type="module" src="/static/js/tagging.js"></script>"#;
    assert!(get_body(&web, "/search?q=x").await.contains(script));
    // The start page loads the search script alone, so that a first search shows local results.
    let start = get_body(&web, "/").await;
    assert!(!start.contains("tagging.js"), "{start}");
    assert!(start.contains(r#"<script type="module" src="/static/js/search.js"></script>"#));

    let response = reqwest::get(format!("{web}/static/js/tagging.js"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    let body = response.text().await.unwrap();
    assert!(body.contains("'X-CSRF-Token'"), "{body}");
    assert!(body.contains("'Escape'"), "{body}");
}

#[tokio::test]
async fn the_key_scripts_and_vectors_are_served_under_static_with_the_csp() {
    let web = web_with_engine().await;
    let mut bodies = HashMap::new();
    for (path, content_type) in [
        ("/static/js/tagger.js", "text/javascript; charset=utf-8"),
        ("/static/js/vectors.js", "text/javascript; charset=utf-8"),
        ("/static/js/vectors.html", "text/html; charset=utf-8"),
        ("/static/tag-vectors.json", "application/json"),
    ] {
        let response = reqwest::get(format!("{web}{path}")).await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(response.headers()["content-type"], content_type, "{path}");
        assert_eq!(response.headers()["content-security-policy"], CSP, "{path}");
        bodies.insert(path, response.text().await.unwrap());
    }
    // The vectors the Rust side checks, byte for byte.
    assert_eq!(
        bodies["/static/tag-vectors.json"],
        include_str!("../static/tag-vectors.json")
    );
    let vectors = &bodies["/static/js/vectors.html"];
    assert_scripts_are_files_under_static(vectors);
    assert!(vectors.contains(r#"<script type="module" src="/static/js/vectors.js"></script>"#));
    assert!(bodies["/static/js/vectors.js"].contains("from '/static/js/tagger.js'"));
    assert!(bodies["/static/js/vectors.js"].contains("'/static/tag-vectors.json'"));
    // The derivation and signing constants of D0076, which the engine's side relies on.
    let tagger = &bodies["/static/js/tagger.js"];
    for constant in [
        r"'myriad tag v1\n'",
        "`myriad login v1\\n${issuerKey}\\n${user}`",
        "iterations: 600_000",
        "info('myriad key encryption v1')",
        "info('myriad login v1')",
        "utf8(`myriad tagger key ${format}`)",
        "info: utf8('myriad stored key v1')",
        "'X-CSRF-Token'",
        "format: 'myriad tagger backup v1'",
    ] {
        assert!(tagger.contains(constant), "{constant}");
    }
}

/// The policy as sent; a change to it should be a decision, so it is spelled out here.
const CSP: &str = "default-src 'self'; script-src 'self'; worker-src 'self'; style-src 'self'; \
    object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

#[tokio::test]
async fn every_response_carries_the_content_security_policy() {
    // This fake engine answers `/search` and `/defaults` only, so `/account` is a 502 notice page.
    let web = web_with_engine().await;
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let no_engine = spawn(web::app(&web::Config::new(&gone, NO_CRAWLER), None).unwrap()).await;
    // Neither engine nor crawler answers; the dashboard still renders.
    let dashboard =
        spawn(web::app(&web::Config::new(&gone, NO_CRAWLER), Some(SECRET)).unwrap()).await;
    let session = maintainer_cookies(&dashboard).await;
    let login_token = csrf_field(
        &reqwest::Client::new()
            .get(format!("{dashboard}/maintainer"))
            .header("cookie", VISITOR)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let form = "application/x-www-form-urlencoded";
    let requests = [
        (client.get(format!("{web}/maintainer")), 404),
        (client.get(format!("{dashboard}/maintainer")), 200),
        (
            client
                .get(format!("{dashboard}/maintainer"))
                .header("cookie", &session),
            200,
        ),
        (
            client
                .post(format!("{dashboard}/maintainer/login"))
                .header("cookie", VISITOR)
                .header("content-type", form)
                .body(format!("csrf={login_token}&secret=wrong")),
            403,
        ),
        (
            client
                .post(format!("{dashboard}/maintainer/login"))
                .header("cookie", VISITOR)
                .header("content-type", form)
                .body(format!("csrf={login_token}&secret={SECRET}")),
            303,
        ),
        (client.get(format!("{web}/")), 200),
        (client.get(format!("{web}/search?q=rust")), 200),
        (client.get(format!("{web}/static/css/style.css")), 200),
        (
            client.get(format!("{web}/static/vendor/bulma/bulma.min.css")),
            200,
        ),
        (client.get(format!("{web}/static/js/tagging.js")), 200),
        (client.get(format!("{web}/static/js/tagger.js")), 200),
        (client.get(format!("{web}/static/js/vectors.html")), 200),
        (client.get(format!("{web}/static/js/vectors.js")), 200),
        (client.get(format!("{web}/static/tag-vectors.json")), 200),
        (client.get(format!("{web}/static/js/display.js")), 200),
        (client.get(format!("{no_engine}/display")), 200),
        (client.get(format!("{no_engine}/peers")), 200),
        (client.get(format!("{no_engine}/display/data")), 200),
        (client.get(format!("{web}/health")), 200),
        (client.get(format!("{web}/no-such-page")), 404),
        (client.get(format!("{web}/tags")), 303),
        (client.get(format!("{web}/tags/queue")), 502),
        (client.get(format!("{web}/account")), 502),
        (client.get(format!("{web}/certificates")), 308),
        // An account action without its header token.
        (
            client
                .post(format!("{web}/account/register"))
                .header("content-type", "application/json")
                .body("{}"),
            403,
        ),
        (
            client
                .post(format!("{web}/account/password"))
                .header("content-type", "application/json")
                .body("{}"),
            403,
        ),
        (client.get(format!("{no_engine}/search?q=rust")), 502),
        // The notice page of a form without its token.
        (
            client
                .post(format!("{web}/tag"))
                .header("content-type", form)
                .body("url=https%3A%2F%2Fa.test%2F&filter=l&action=belongs"),
            403,
        ),
        (
            client
                .post(format!("{web}/tag"))
                .header("content-type", form)
                .body("a".repeat(web::MAX_FORM_BYTES + 1)),
            413,
        ),
        (
            client.get(format!("{web}/")).header("host", "evil.test"),
            421,
        ),
    ];
    for (request, status) in requests {
        let response = request.send().await.unwrap();
        let url = response.url().clone();
        assert_eq!(response.status(), status, "{url}");
        assert_eq!(
            response.headers()["content-security-policy"],
            CSP,
            "{url} {status}"
        );
    }
}

#[tokio::test]
async fn stylesheet_is_served_from_the_binary() {
    let web =
        spawn(web::app(&web::Config::new("http://127.0.0.1:1", NO_CRAWLER), None).unwrap()).await;
    let response = reqwest::get(format!("{web}/static/css/style.css"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.text().await.unwrap().contains(".badge"));
}

#[tokio::test]
async fn bulma_is_served_from_the_binary_as_css_and_linked_before_the_own_stylesheet() {
    let web =
        spawn(web::app(&web::Config::new("http://127.0.0.1:1", NO_CRAWLER), None).unwrap()).await;
    let response = reqwest::get(format!("{web}/static/vendor/bulma/bulma.min.css"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "text/css; charset=utf-8"
    );
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("bulma.io v1.0.4 | MIT License")
    );

    let page = reqwest::get(format!("{web}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let bulma = page
        .find(r#"<link rel="stylesheet" href="/static/vendor/bulma/bulma.min.css">"#)
        .unwrap();
    let own = page
        .find(r#"<link rel="stylesheet" href="/static/css/style.css">"#)
        .unwrap();
    assert!(bulma < own, "{page}");
}

#[tokio::test]
async fn search_renders_escaped_engine_results() {
    let web = web_with_engine().await;
    let response = reqwest::get(format!("{web}/search?q=rust%20%26%20more"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains(r#"<a href="https://example.org/rust">Rust &#60;lang&#62;</a>"#));
    assert!(body.contains("About rust &#38; more"));
    assert!(!body.contains(r#"href="javascript:"#));
    assert!(body.contains("Sneaky"));
}

#[tokio::test]
async fn search_without_hits_shows_no_results() {
    let web = web_with_engine().await;
    let body = reqwest::get(format!("{web}/search?q=nothing"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("No results"));
}

#[tokio::test]
async fn unreachable_engine_returns_bad_gateway_with_message() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let web = spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await;

    let response = reqwest::get(format!("{web}/search?q=rust")).await.unwrap();
    assert_eq!(response.status(), 502);
    let body = response.text().await.unwrap();
    assert!(body.contains("search engine is unreachable"));
}

type Seen = Arc<Mutex<Vec<HashMap<String, String>>>>;

/// Fake engine that records the query parameters of each search.
async fn recording_engine(peers: Vec<PeerReport>) -> (String, Seen) {
    recording_engine_with(peers, Some(SearchDefaults::default())).await
}

/// An engine recording every search's parameters; its URL and the searches. `defaults` is what
/// its `GET /defaults` answers; `None` answers 500.
async fn recording_engine_only(
    peers: Vec<PeerReport>,
    defaults: Option<SearchDefaults>,
) -> (String, Seen) {
    let seen = Seen::default();
    let router = Router::new()
        .route(
            "/defaults",
            get(move || async move { defaults.map(Json).ok_or(StatusCode::INTERNAL_SERVER_ERROR) }),
        )
        .route(
            "/search",
            get(
                |State((seen, peers)): State<(Seen, Vec<PeerReport>)>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let query = params["q"].clone();
                    seen.lock().unwrap().push(params);
                    Json(SearchResponse {
                        query,
                        results: vec![],
                        peers,
                        ..SearchResponse::default()
                    })
                },
            ),
        )
        .with_state((seen.clone(), peers));
    (spawn(router).await, seen)
}

/// [`recording_engine_only`] with a web in front of it; the web's URL and the searches.
async fn recording_engine_with(
    peers: Vec<PeerReport>,
    defaults: Option<SearchDefaults>,
) -> (String, Seen) {
    let (engine, seen) = recording_engine_only(peers, defaults).await;
    (
        spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await,
        seen,
    )
}

/// [`recording_engine`] behind a web that shows peers to everyone (`MYRIAD_PEERS_SHOWN_TO = everyone`).
async fn recording_engine_shown(peers: Vec<PeerReport>) -> (String, Seen) {
    let (engine, seen) = recording_engine_only(peers, Some(SearchDefaults::default())).await;
    let config = web::Config {
        peers_public: true,
        ..web::Config::new(&engine, NO_CRAWLER)
    };
    (spawn(web::app(&config, None).unwrap()).await, seen)
}

async fn get_body(web: &str, path_and_query: &str) -> String {
    reqwest::get(format!("{web}{path_and_query}"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[tokio::test]
async fn both_switches_render_unchecked_on_home_and_results() {
    let (web, _) = recording_engine(vec![]).await;
    for path in ["/", "/search?q=x"] {
        let body = get_body(&web, path).await;
        assert!(
            body.contains(r#"<input type="checkbox" name="local_only" value="on">"#),
            "{path}: {body}"
        );
        assert!(
            body.contains(r#"<input type="checkbox" name="low_trust" value="on">"#),
            "{path}: {body}"
        );
        assert!(body.contains(r#"<input type="hidden" name="submitted" value="1">"#));
        assert_scripts_are_files_under_static(&body);
    }
}

#[tokio::test]
async fn plain_url_uses_the_node_defaults_for_switches_not_given() {
    let (web, seen) = recording_engine(vec![]).await;
    get_body(&web, "/search?q=a").await;
    get_body(&web, "/search?q=b&low_trust=on").await;
    get_body(&web, "/search?q=c&local_only=off&low_trust=1").await;
    get_body(&web, "/search?q=d&local_only=maybe").await;
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            params(&[("q", "a"), ("local_only", "false"), ("low_trust", "false")]),
            params(&[("q", "b"), ("local_only", "false"), ("low_trust", "true")]),
            params(&[("q", "c"), ("local_only", "false"), ("low_trust", "true")]),
            params(&[("q", "d"), ("local_only", "false"), ("low_trust", "false")]),
        ]
    );
}

#[tokio::test]
async fn defaults_that_are_on_render_checked_and_hold_unless_the_form_unticks_them() {
    let on = SearchDefaults {
        local_only: true,
        low_trust: true,
    };
    let (web, seen) = recording_engine_with(vec![], Some(on)).await;
    // `/account` fails at this fake engine; its notice page still carries the search form.
    for path in ["/", "/search?q=x", "/account"] {
        let body = get_body(&web, path).await;
        assert!(
            body.contains(r#"name="local_only" value="on" checked>"#),
            "{path}: {body}"
        );
        assert!(
            body.contains(r#"name="low_trust" value="on" checked>"#),
            "{path}: {body}"
        );
    }
    // A form submitted with local_only unticked turns it off for that query only.
    get_body(&web, "/search?submitted=1&q=y&low_trust=on").await;
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            params(&[("q", "x"), ("local_only", "true"), ("low_trust", "true")]),
            params(&[("q", "y"), ("local_only", "false"), ("low_trust", "true")]),
        ]
    );
}

#[tokio::test]
async fn without_the_engine_defaults_boxes_render_off_and_unsent_switches_are_left_to_the_engine() {
    let (web, seen) = recording_engine_with(vec![], None).await;
    for path in ["/", "/search?q=x", "/account"] {
        let body = get_body(&web, path).await;
        assert!(
            body.contains(r#"<input type="checkbox" name="local_only" value="on">"#),
            "{path}: {body}"
        );
        assert!(
            body.contains(r#"<input type="checkbox" name="low_trust" value="on">"#),
            "{path}: {body}"
        );
        // Without the marker an unticked box of the next submission means "node default".
        assert!(!body.contains(r#"name="submitted""#), "{path}: {body}");
    }
    get_body(&web, "/search?q=y&low_trust=on").await;
    get_body(&web, "/search?submitted=1&q=z").await;
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            params(&[("q", "x")]),
            params(&[("q", "y"), ("low_trust", "true")]),
            params(&[("q", "z"), ("local_only", "false"), ("low_trust", "false")]),
        ]
    );
}

#[tokio::test]
async fn form_submission_sends_false_for_unchecked_boxes() {
    let (web, seen) = recording_engine(vec![]).await;
    get_body(&web, "/search?submitted=1&q=a").await;
    get_body(&web, "/search?submitted=1&q=b&low_trust=on").await;
    get_body(&web, "/search?submitted=1&q=c&local_only=on&low_trust=on").await;
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            params(&[("q", "a"), ("local_only", "false"), ("low_trust", "false")]),
            params(&[("q", "b"), ("local_only", "false"), ("low_trust", "true")]),
            params(&[("q", "c"), ("local_only", "true"), ("low_trust", "true")]),
        ]
    );
}

#[tokio::test]
async fn a_search_another_site_started_runs_local_only_and_others_ask_the_peers() {
    let (web, seen) = recording_engine(vec![]).await;
    let client = reqwest::Client::new();
    let search = async |site: Option<&str>, query: &str| {
        let mut request = client.get(format!("{web}/search?q={query}&local_only=off"));
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        response.text().await.unwrap()
    };
    let body = search(Some("cross-site"), "a").await;
    // The page shows what ran, so searching again from it asks the peers.
    assert!(
        body.contains(r#"name="local_only" value="on" checked>"#),
        "{body}"
    );
    search(Some("same-site"), "b").await;
    search(Some("same-origin"), "c").await;
    search(Some("none"), "d").await;
    search(None, "e").await;
    let local_only: Vec<(String, String)> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|params| (params["q"].clone(), params["local_only"].clone()))
        .collect();
    let expected = [
        ("a", "true"),
        ("b", "true"),
        ("c", "false"),
        ("d", "false"),
        ("e", "false"),
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(q, local)| ((*q).to_owned(), (*local).to_owned()))
        .collect();
    assert_eq!(local_only, expected);
}

#[tokio::test]
async fn results_page_keeps_switch_state_for_resubmission() {
    let (web, _) = recording_engine(vec![]).await;
    let body = get_body(&web, "/search?submitted=1&q=x&low_trust=on").await;
    assert!(
        body.contains(r#"name="low_trust" value="on" checked>"#),
        "{body}"
    );
    assert!(body.contains(r#"name="local_only" value="on">"#), "{body}");

    let body = get_body(&web, "/search?q=x&local_only=on&low_trust=off").await;
    assert!(
        body.contains(r#"name="local_only" value="on" checked>"#),
        "{body}"
    );
    assert!(body.contains(r#"name="low_trust" value="on">"#), "{body}");
}

#[tokio::test]
async fn peer_list_shows_url_trust_and_outcome() {
    let outcomes = [
        (PeerOutcome::Answered, "answered"),
        (PeerOutcome::Timeout, "timeout"),
        (PeerOutcome::Error, "error"),
        (PeerOutcome::BadSignature, "bad signature"),
        (PeerOutcome::KeyMismatch, "key mismatch"),
        (PeerOutcome::BackingOff, "backing off"),
        (PeerOutcome::Suspended, "suspended"),
        (PeerOutcome::NotAsked, "not asked"),
        (PeerOutcome::Incompatible, "incompatible"),
    ];
    let peers = outcomes
        .iter()
        .enumerate()
        .map(|(i, (outcome, _))| PeerReport {
            url: format!("http://peer-{i}:29174"),
            trust: if i % 2 == 0 { Trust::High } else { Trust::Low },
            outcome: *outcome,
            filters: None,
        })
        .collect();
    let (web, _) = recording_engine_shown(peers).await;
    let body = get_body(&web, "/search?q=x").await;
    for (i, (_, label)) in outcomes.iter().enumerate() {
        let (trust, icon) = if i % 2 == 0 {
            ("high", "shield-check")
        } else {
            ("low", "shield-alert")
        };
        let expected = format!(
            r#"<li><svg class="lucide trust-{trust}" aria-hidden="true"><use href="/static/lucide.svg#{icon}"/></svg> <span class="url">http://peer-{i}:29174</span> <span class="trust">{trust} trust</span>: <span class="outcome">{label}</span></li>"#
        );
        assert!(body.contains(&expected), "{expected} missing in {body}");
    }
}

#[tokio::test]
async fn up_to_three_answering_peers_show_and_the_rest_sit_behind_the_toggle() {
    let outcomes = [
        PeerOutcome::Timeout,
        PeerOutcome::Answered,
        PeerOutcome::Suspended,
        PeerOutcome::Answered,
        PeerOutcome::Answered,
        PeerOutcome::Answered,
    ];
    let peers = outcomes
        .iter()
        .enumerate()
        .map(|(i, outcome)| PeerReport {
            url: format!("http://peer-{i}:29174"),
            trust: Trust::High,
            outcome: *outcome,
            filters: None,
        })
        .collect();
    let (web, _) = recording_engine_shown(peers).await;
    let body = get_body(&web, "/search?q=x").await;
    let toggle = body.find("<details>").expect("toggle for the other peers");
    for shown in [1, 3, 4] {
        let at = body.find(&format!("http://peer-{shown}:29174")).unwrap();
        assert!(at < toggle, "peer-{shown} behind the toggle: {body}");
    }
    for hidden in [0, 2, 5] {
        let at = body.find(&format!("http://peer-{hidden}:29174")).unwrap();
        assert!(at > toggle, "peer-{hidden} shown above the toggle: {body}");
    }
    assert!(body.contains("<summary>3 more peers</summary>"), "{body}");
}

#[tokio::test]
async fn one_peer_behind_the_toggle_reads_one_more_peer() {
    let peers = [PeerOutcome::Answered, PeerOutcome::Timeout]
        .iter()
        .enumerate()
        .map(|(i, outcome)| PeerReport {
            url: format!("http://peer-{i}:29174"),
            trust: Trust::High,
            outcome: *outcome,
            filters: None,
        })
        .collect();
    let (web, _) = recording_engine_shown(peers).await;
    let body = get_body(&web, "/search?q=x").await;
    assert!(body.contains("<summary>1 more peer</summary>"), "{body}");
}

#[tokio::test]
async fn by_default_a_visitor_sees_the_peers_counted_not_named() {
    let peers = [
        PeerOutcome::Answered,
        PeerOutcome::Answered,
        PeerOutcome::Timeout,
    ]
    .iter()
    .enumerate()
    .map(|(i, outcome)| PeerReport {
        url: format!("http://peer-{i}:29174"),
        trust: Trust::Low,
        outcome: *outcome,
        filters: None,
    })
    .collect();
    let (web, _) = recording_engine(peers).await;
    let body = get_body(&web, "/search?q=x").await;
    for hidden in ["peer-0", "low trust", "timeout", "<details>"] {
        assert!(!body.contains(hidden), "{hidden} in {body}");
    }
    assert!(body.contains("3 peers, 2 answering"), "{body}");
}

#[tokio::test]
async fn results_with_peer_details_for_a_login_are_not_cacheable() {
    let peers = vec![PeerReport {
        url: "http://peer-0:29174".to_owned(),
        trust: Trust::Low,
        outcome: PeerOutcome::Answered,
        filters: None,
    }];
    let (engine, _) = recording_engine_only(peers, Some(SearchDefaults::default())).await;
    let web = spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), Some(SECRET)).unwrap()).await;
    let client = reqwest::Client::new();
    // A visitor gets the counts and a page a cache may keep.
    let visitor = client
        .get(format!("{web}/search?q=x"))
        .header("cookie", VISITOR)
        .send()
        .await
        .unwrap();
    assert!(visitor.headers().get("cache-control").is_none());
    assert!(!visitor.text().await.unwrap().contains("peer-0"));
    // The maintainer's login shows the addresses, so the page is private.
    let cookie = maintainer_cookies(&web).await;
    let response = client
        .get(format!("{web}/search?q=x"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert!(response.text().await.unwrap().contains("peer-0"));
    // Shown to everyone, the page stays as cacheable as before.
    let (shown, _) = recording_engine_shown(vec![PeerReport {
        url: "http://peer-0:29174".to_owned(),
        trust: Trust::Low,
        outcome: PeerOutcome::Answered,
        filters: None,
    }])
    .await;
    let response = reqwest::get(format!("{shown}/search?q=x")).await.unwrap();
    assert!(response.headers().get("cache-control").is_none());
}

#[tokio::test]
async fn pages_send_no_referrer() {
    let (web, _) = recording_engine(vec![]).await;
    for path in ["/", "/search?q=x"] {
        let body = get_body(&web, path).await;
        assert!(
            body.contains(r#"<meta name="referrer" content="no-referrer">"#),
            "{path}: {body}"
        );
    }
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let web = spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await;
    let body = get_body(&web, "/search?q=x").await;
    assert!(body.contains(r#"<meta name="referrer" content="no-referrer">"#));
}

#[tokio::test]
async fn no_peer_list_without_peers() {
    let (web, _) = recording_engine(vec![]).await;
    let body = get_body(&web, "/search?q=x").await;
    assert!(!body.contains("Peers"));
    assert!(!body.contains(r#"class="peers""#));
}

#[tokio::test]
async fn only_local_and_single_label_hosts_are_answered() {
    let (web, seen) = recording_engine(Vec::new()).await;
    let port = web.rsplit(':').next().unwrap().to_owned();
    let client = reqwest::Client::new();
    let status = async |path: &str, host: &str| {
        let request = client.get(format!("{web}{path}")).header("host", host);
        request.send().await.unwrap().status().as_u16()
    };
    let local_port = format!("127.0.0.1:{port}");
    let localhost_port = format!("localhost:{port}");
    for host in [
        local_port.as_str(),
        localhost_port.as_str(),
        "localhost",
        "[::1]:8080",
        "web-1:8080",
    ] {
        assert_eq!(status("/health", host).await, 200, "{host}");
    }
    for host in [
        "evil.test",
        "rebind.attacker.example:8080",
        "127.0.0.2:8080",
        "192.168.1.20:8080",
        "[::2]:8080",
        "localhost:x",
        "",
    ] {
        assert_eq!(status("/health", host).await, 421, "{host:?}");
    }
    // Refused before the handler: the engine is not asked.
    assert_eq!(status("/search?q=rust", "evil.test:8080").await, 421);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(status("/search?q=rust", &localhost_port).await, 200);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_names_of_myriad_web_hosts_are_answered_with_any_port_and_others_still_421() {
    let (engine, seen) = recording_engine_only(Vec::new(), Some(SearchDefaults::default())).await;
    let hosts = common::local_host::parse_allowed_hosts(Some(
        "node.congress.example, 151.217.0.7, fd00::7",
    ))
    .unwrap();
    let config = web::Config {
        web_hosts: hosts,
        ..web::Config::new(&engine, NO_CRAWLER)
    };
    let web = spawn(web::app(&config, None).unwrap()).await;
    let client = reqwest::Client::new();
    let status = async |path: &str, host: &str, site: Option<&str>| {
        let mut request = client.get(format!("{web}{path}")).header("host", host);
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        request.send().await.unwrap().status().as_u16()
    };
    for host in [
        "node.congress.example",
        "NODE.congress.example:8080",
        "151.217.0.7:8080",
        "151.217.0.7",
        "[fd00::7]:8080",
        "localhost:8080",
        "web-1",
    ] {
        assert_eq!(status("/display", host, None).await, 200, "{host}");
    }
    for host in [
        "other.congress.example",
        "151.217.0.8:8080",
        "node.congress.example.evil.test",
        "[fd00::8]:8080",
    ] {
        assert_eq!(status("/display", host, None).await, 421, "{host}");
    }
    // A search started from the page itself, opened by its LAN name, still asks the peers; one
    // from another site stays local, as on localhost.
    assert_eq!(
        status(
            "/search?q=a&local_only=off",
            "node.congress.example:8080",
            Some("same-origin")
        )
        .await,
        200
    );
    assert_eq!(
        status(
            "/search?q=b&local_only=off",
            "node.congress.example:8080",
            Some("cross-site")
        )
        .await,
        200
    );
    let local_only: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|params| params["local_only"].clone())
        .collect();
    assert_eq!(local_only, ["false", "true"]);

    // Without the setting, the LAN name is refused as before.
    let (engine, _) = recording_engine_only(Vec::new(), Some(SearchDefaults::default())).await;
    let plain = spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await;
    let response = client
        .get(format!("{plain}/display"))
        .header("host", "node.congress.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 421);
}

#[tokio::test]
async fn health_reports_service_and_version() {
    let web =
        spawn(web::app(&web::Config::new("http://127.0.0.1:1", NO_CRAWLER), None).unwrap()).await;
    let health: Health = reqwest::get(format!("{web}/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health,
        Health {
            service: "web".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            crawler: None,
        }
    );
}

/// D0087: a filter preview makes the engine fetch the host, and only a POST carrying this
/// node's token does that; the token stays out of every URL.
#[tokio::test]
async fn a_filter_is_previewed_only_by_a_post_with_this_nodes_token() {
    let fetches = Arc::new(Mutex::new(0_u32));
    let engine = spawn(
        Router::new()
            .route(
                "/defaults",
                get(|| async { Json(SearchDefaults::default()) }),
            )
            .route(
                "/users/subscriptions/preview",
                get(|State(fetches): State<Arc<Mutex<u32>>>| async move {
                    *fetches.lock().unwrap() += 1;
                    Json(serde_json::json!({ "fingerprint": "AAAA", "subscribable": true }))
                }),
            )
            .with_state(fetches.clone()),
    )
    .await;
    let web = spawn(web::app(&web::Config::new(&engine, NO_CRAWLER), None).unwrap()).await;
    let client = reqwest::Client::new();
    let filter = "http://filters-1:29175/filters/cats";
    let get_page = |query: String| {
        let client = client.clone();
        let url = format!("{web}/subscribe?{query}");
        async move {
            let response = client
                .get(url)
                .header("cookie", VISITOR)
                .send()
                .await
                .unwrap();
            response.text().await.unwrap()
        }
    };
    let token = csrf_field(&get_page(String::new()).await);
    let post = |token: String| {
        let client = client.clone();
        let url = format!("{web}/subscribe/show");
        async move {
            let response = client
                .post(url)
                .header("cookie", VISITOR)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(format!(
                    "csrf={token}&filter=http%3A%2F%2Ffilters-1%3A29175%2Ffilters%2Fcats&key=K"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(response.url().query(), None);
            (response.status(), response.text().await.unwrap())
        }
    };
    let waiting = "This node fetches nothing about the filter until you ask";

    // A link, even one carrying a valid token, only shows the address.
    let body = get_page(format!("filter={filter}&key=K&csrf={token}")).await;
    assert!(body.contains(waiting), "{body}");
    // A form post without this node's token (another site's) does the same.
    let (_, body) = post("forged".to_owned()).await;
    assert!(body.contains(waiting), "{body}");
    assert_eq!(*fetches.lock().unwrap(), 0);

    // This node's own form fetches, and its button carries the token in the body only.
    let (status, body) = post(token.clone()).await;
    assert_eq!(status, 200);
    assert!(body.contains("Subscribe to this filter?"), "{body}");
    assert_eq!(*fetches.lock().unwrap(), 1);

    // The waiting overlay's own button is a POST, not a GET with the token in its query.
    let body = get_page(format!("filter={filter}&key=K")).await;
    assert!(
        body.contains(r#"method="post" action="/subscribe/show""#),
        "{body}"
    );
    assert!(
        !body.contains(r#"method="get" action="/subscribe""#),
        "{body}"
    );
}
