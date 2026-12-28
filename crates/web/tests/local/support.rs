//! What the tests of every area share: the fake engine and crawler, the web served over them,
//! and the test browser that reads forms out of pages.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    Json, Router,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use common::{PeerReport, SearchDefaults, SearchResponse, SearchResult};

pub const PAGE: &str = "https://news.test/story";
pub const MAINTAINER: &str = "http://filters-1:29175";
pub const SECRET: &str = "maintainer-secret-for-tests";
pub const HOST_KEY: &str = "Q2F0c0FyZUdyZWF0QW5kU29Bcmlz";

/// The pepper the engine answers for the stored key copy: 32 bytes, unpadded base64url.
pub const PEPPER: &str = "cGVwcGVyLXBlcHBlci1wZXBwZXItcGVwcGVyLXBlcHA";

/// The visitor cookie of the test browser; any well-formed value (32 bytes, base64url) works.
pub const COOKIE: &str = "myriad-visitor=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
pub const OTHER_COOKIE: &str = "myriad-visitor=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

const NO_CALLER: (StatusCode, &str) = (StatusCode::BAD_REQUEST, "user or visitor needed");

pub use common::test_support::serve as spawn;

// ---- The fake engine and crawler ----

#[derive(Default)]
pub struct Engine {
    /// Every POST the engine received: path and JSON body, the tag routes' `visitor` taken out.
    pub posts: Mutex<Vec<(String, Value)>>,
    /// The `visitor` of every tag route call, in order (2.12's caller).
    pub callers: Mutex<Vec<String>>,
    /// The query string of every search.
    pub searches: Mutex<Vec<String>>,
    pub pending: Mutex<Vec<Value>>,
    /// The operator's switch `GET /users` reports.
    pub key_storage: AtomicBool,
    /// `GET /users` answers 500.
    pub users_down: AtomicBool,
    /// Status and text the engine answers `POST /tags` with, when not 200.
    pub tag_failure: Mutex<Option<(StatusCode, &'static str)>>,
    /// The same for `POST /tags/submit`.
    pub submit_failure: Mutex<Option<(StatusCode, &'static str)>>,
    /// The JSON of a 200 to `POST /tags/submit`; two accepted and one rejected when unset.
    pub submit_answer: Mutex<Option<Value>>,
    /// The JSON of a 200 to `POST /tags`; `{"consented": true}` when unset.
    pub tag_answer: Mutex<Option<Value>>,
    /// The engine's `GET /filters/subscribed`; two filters without host metadata when unset.
    pub filters_answer: Mutex<Option<Value>>,
    /// The users' subscriptions (2.18), one user enough for the tests.
    pub subscriptions: Mutex<Vec<Value>>,
    /// Filter previews the engine was asked for.
    pub previews: std::sync::atomic::AtomicUsize,
    /// `GET /defaults` calls.
    pub defaults: std::sync::atomic::AtomicUsize,
}

pub type Shared = Arc<Engine>;

pub async fn start() -> (String, Shared) {
    start_with(false).await
}

pub async fn start_with(secure_cookie: bool) -> (String, Shared) {
    start_answering(secure_cookie, Vec::new()).await
}

/// A web told the filters service's probation (`MYRIAD_TAG_PROBATION_DAYS`).
pub async fn start_probation(days: u32) -> (String, Shared) {
    let (url, crawler, engine) = fake_engine().await;
    let config = web::Config {
        tag_probation_days: Some(days),
        ..web::Config::new(&url, &crawler)
    };
    let web = web::app(&config, Some(SECRET)).unwrap();
    (spawn(web).await, engine)
}

/// A web that also answers the names of `web_hosts` (`MYRIAD_WEB_HOSTS`).
pub async fn start_answering(secure_cookie: bool, web_hosts: Vec<String>) -> (String, Shared) {
    let (url, crawler, engine) = fake_engine().await;
    let config = web::Config {
        secure_cookie,
        web_hosts,
        ..web::Config::new(&url, &crawler)
    };
    let web = web::app(&config, Some(SECRET)).unwrap();
    (spawn(web).await, engine)
}

/// The fake engine and crawler: their URLs and the engine's record.
pub async fn fake_engine() -> (String, String, Shared) {
    let engine = Shared::default();
    let router = Router::new()
        .route("/search", get(search))
        .route(
            "/defaults",
            get(|State(engine): State<Shared>| async move {
                engine.defaults.fetch_add(1, Ordering::SeqCst);
                Json(SearchDefaults::default())
            }),
        )
        .route("/filters/subscribed", get(subscribed_filters))
        .route("/tags", post(tags))
        .route("/tags/pending", get(pending))
        .route("/tags/submit", post(submit))
        .route("/users", get(users))
        .route("/users/{action}", post(user_action))
        .route("/allowlist", post(allowlist))
        .route("/users/subscriptions/preview", get(preview))
        .route(
            "/users/subscriptions",
            post(subscribe).get(own_subscriptions),
        )
        .route("/users/subscriptions/remove", post(unsubscribe))
        .route("/filters", get(filters))
        .route(
            "/stats",
            get(|| async { Json(json!({ "pages": 12, "filters": 2 })) }),
        )
        .route(
            "/peers",
            get(|| async {
                Json(json!([{
                    "url": "http://peer-node:29174", "trust": "high", "weight": 1.0,
                    "last_filters": { "sent": 2, "applied": 1, "skipped": { "rate_limit": 1 } }
                }]))
            }),
        )
        .with_state(engine.clone());
    let url = spawn(router).await;
    let crawler = spawn(Router::new().route("/status", get(crawl_status))).await;
    (url, crawler, engine)
}

/// The results as the actions posted so far leave them, the way the engine treats peer results:
/// a tag decides the page's label or block at once, an allowlisted page is no longer blocked,
/// and a blocked page from a low-trust peer is dropped (`merge` in `crates/engine/src/peers.rs`).
/// `untag`, which brings back the filter's own verdict, is not modelled.
async fn search(State(engine): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    engine.searches.lock().unwrap().push(query.clone());
    // As the engine refuses a filter it does not subscribe (item 7 slice B).
    if query.contains("favor=unknown") {
        return (StatusCode::BAD_REQUEST, "favor: unknown filter unknown").into_response();
    }
    let mut response = SearchResponse {
        query: "story".to_owned(),
        results: vec![
            SearchResult {
                labels: vec!["transphobic".to_owned()],
                slop_host: true,
                ..result(PAGE, "Labelled story")
            },
            SearchResult {
                blocked: true,
                ..result("https://blocked.test/page", "Blocked story")
            },
            result("javascript:alert(1)", "Sneaky"),
        ],
        low_trust: vec![result("https://low.test/page", "Low trust story")],
        or_fallback: true,
        peers: vec![PeerReport {
            url: "http://peer-node:29174".to_owned(),
            trust: common::Trust::High,
            outcome: common::PeerOutcome::Answered,
            filters: Some(common::FiltersSummary {
                sent: 2,
                applied: Some(1),
                skipped: [(common::SkipReason::RateLimit, 1)].into(),
            }),
        }],
        suggestion: None,
        // As the engine marks its own index when only the peers answered.
        local_index: if query.contains("q=index-busy") {
            Some(common::PeerOutcome::Error)
        } else if query.contains("q=index-slow") {
            Some(common::PeerOutcome::Timeout)
        } else {
            None
        },
        unheld: Vec::new(),
        page: None,
        has_next: false,
    };
    // A search that has three pages, as the engine answers `page=N` (D0047).
    if query.contains("q=paged") {
        let asked = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("page="))
            .and_then(|page| page.parse::<usize>().ok())
            .unwrap_or(1);
        response.page = Some(asked);
        response.has_next = asked < 3;
    }
    // Titles a page can have: markup, far too long, none.
    if query.contains("q=odd-titles") {
        response.results = vec![
            result(
                "https://odd.test/markup",
                "<script>alert(1)</script> & \"q\"",
            ),
            result("https://odd.test/long", &"long title ".repeat(12)),
            result("https://odd.test/none", ""),
        ];
        response.low_trust.clear();
    }
    for (path, body) in posts(&engine) {
        let belongs = match body["action"].as_str() {
            Some("belongs") => true,
            Some("does_not_belong") => false,
            _ if path == "/allowlist" => false,
            _ => continue,
        };
        let on = |result: &SearchResult| body["url"] == result.url.as_str();
        let pages = response.results.iter_mut().chain(&mut response.low_trust);
        for result in pages.filter(|result| on(result)) {
            match (path.as_str(), body["filter"].as_str()) {
                ("/allowlist", _) => result.blocked = false,
                ("/tags", Some("transphobic")) => {
                    result.labels.retain(|label| label != "transphobic");
                    if belongs {
                        result.labels.push("transphobic".to_owned());
                    }
                }
                ("/tags", Some("slop")) => result.blocked = belongs,
                _ => {}
            }
        }
        response.low_trust.retain(|result| !result.blocked);
    }
    Json(response).into_response()
}

fn result(url: &str, title: &str) -> SearchResult {
    SearchResult {
        url: url.to_owned(),
        title: title.to_owned(),
        snippet: "A snippet".to_owned(),
        ..SearchResult::default()
    }
}

async fn subscribed_filters(
    State(engine): State<Shared>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    let mut filters = engine
        .filters_answer
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| {
            json!([
                { "filter": "slop", "use": "block", "maintainer": MAINTAINER },
                { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER },
            ])
        });
    // A logged-in user's own subscriptions follow the node's filters (D0078).
    if query.contains_key("user") {
        for own in engine.subscriptions.lock().unwrap().iter() {
            filters.as_array_mut().unwrap().push(json!({
                "filter": own["filter"], "use": "label", "maintainer": "http://filters-2:29175",
                "host_key": own["key"], "source": "user",
            }));
        }
    }
    Json(filters)
}

/// The engine's `GET /users/subscriptions/preview` (2.18): a key `BAD` is refused, a URL naming
/// `lowtrust` is not subscribable.
async fn preview(
    State(engine): State<Shared>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    engine.previews.fetch_add(1, Ordering::SeqCst);
    if query.get("key").map(String::as_str) == Some("BAD") {
        return (StatusCode::BAD_REQUEST, "key: not an Ed25519 key").into_response();
    }
    let low = query.get("url").is_some_and(|url| url.contains("lowtrust"));
    let mut answer = json!({
        "filter": { "name": "cats", "use": "label", "title": "Cat <pictures>",
                  "criteria": "Cats only.", "tone": "blue" },
        "host_key": query.get("key"), "fingerprint": "Q2F0c0Fy", "subscribable": !low,
    });
    if low {
        answer["reason"] = json!("the host is not a high-trust peer of this node");
    }
    Json(answer).into_response()
}

async fn subscribe(State(engine): State<Shared>, Json(body): Json<Value>) -> Response {
    record(&engine, "/users/subscriptions", body.clone()).await;
    if body["url"]
        .as_str()
        .is_some_and(|url| url.contains("already"))
    {
        return (StatusCode::FORBIDDEN, "subscribed already").into_response();
    }
    engine.subscriptions.lock().unwrap().push(json!({
        "filter": "cats", "url": body["url"], "key": body["key"], "use": body["use"],
    }));
    StatusCode::NO_CONTENT.into_response()
}

async fn own_subscriptions(State(engine): State<Shared>) -> Json<Value> {
    Json(Value::Array(engine.subscriptions.lock().unwrap().clone()))
}

async fn unsubscribe(State(engine): State<Shared>, Json(body): Json<Value>) -> StatusCode {
    record(&engine, "/users/subscriptions/remove", body.clone()).await;
    engine
        .subscriptions
        .lock()
        .unwrap()
        .retain(|own| own["url"] != body["url"]);
    StatusCode::NO_CONTENT
}

async fn record(engine: &Shared, path: &str, body: Value) {
    engine.posts.lock().unwrap().push((path.to_owned(), body));
}

/// The caller every tag route must name, as the engine requires (2.12); recorded apart from the
/// body, so the body assertions stay about the tag.
fn caller(engine: &Shared, visitor: Option<String>) -> bool {
    let Some(visitor) = visitor else {
        return false;
    };
    engine.callers.lock().unwrap().push(visitor);
    true
}

/// The body's `visitor`, taken out.
/// The body's caller, taken out: the `visitor` id as it is, a `user` as `user:<name>` (D0078).
fn take_visitor(body: &mut Value) -> Option<String> {
    let fields = body.as_object_mut()?;
    if let Some(user) = fields.remove("user") {
        return user.as_str().map(|user| format!("user:{user}"));
    }
    let visitor = fields.remove("visitor")?;
    visitor.as_str().map(str::to_owned)
}

async fn tags(State(engine): State<Shared>, Json(mut body): Json<Value>) -> Response {
    if !caller(&engine, take_visitor(&mut body)) {
        return NO_CALLER.into_response();
    }
    record(&engine, "/tags", body).await;
    match *engine.tag_failure.lock().unwrap() {
        Some((status, text)) => (status, text).into_response(),
        None => {
            let answer = engine.tag_answer.lock().unwrap().clone();
            Json(answer.unwrap_or_else(|| json!({ "consented": true }))).into_response()
        }
    }
}

async fn pending(
    State(engine): State<Shared>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let named = query
        .get("user")
        .map(|user| format!("user:{user}"))
        .or_else(|| query.get("visitor").cloned());
    if !caller(&engine, named) {
        return NO_CALLER.into_response();
    }
    Json(Value::Array(engine.pending.lock().unwrap().clone())).into_response()
}

async fn submit(State(engine): State<Shared>, Json(mut body): Json<Value>) -> Response {
    if !caller(&engine, take_visitor(&mut body)) {
        return NO_CALLER.into_response();
    }
    record(&engine, "/tags/submit", body).await;
    if let Some((status, text)) = *engine.submit_failure.lock().unwrap() {
        return (status, text).into_response();
    }
    // The engine records consent and empties the queue.
    engine.pending.lock().unwrap().clear();
    let answer = engine.submit_answer.lock().unwrap().clone();
    Json(answer.unwrap_or_else(|| json!({ "accepted": 2, "rejected": 1 }))).into_response()
}

async fn users(State(engine): State<Shared>) -> Response {
    if engine.users_down.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Json(json!({
        "issuer_key": "ISSUERKEY",
        "key_storage": engine.key_storage.load(Ordering::SeqCst),
    }))
    .into_response()
}

/// The engine's `POST /users/{action}`, by the route table of D0076; the user names `taken`
/// and `broken` stand for a refusal and an engine failure.
async fn user_action(
    State(engine): State<Shared>,
    Path(action): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    record(&engine, &format!("/users/{action}"), body.clone()).await;
    match (action.as_str(), body["user"].as_str()) {
        (_, Some("taken")) => (StatusCode::CONFLICT, "user name taken").into_response(),
        (_, Some("broken")) => (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response(),
        ("storage", _) => StatusCode::NO_CONTENT.into_response(),
        ("password", _) => Json(json!({ "storage_pepper": PEPPER })).into_response(),
        ("login", _) => Json(json!({
            "certificate": certificate(),
            "stored_key": "v2.IV.SEALED",
            "storage_pepper": PEPPER,
        }))
        .into_response(),
        _ => {
            Json(json!({ "certificate": certificate(), "storage_pepper": PEPPER })).into_response()
        }
    }
}

async fn allowlist(State(engine): State<Shared>, Json(body): Json<Value>) -> StatusCode {
    record(&engine, "/allowlist", body).await;
    StatusCode::NO_CONTENT
}

/// The dashboard's sources, one entry of each kind.
async fn filters() -> Json<Value> {
    Json(json!({
        "releases": [{ "use": "block", "manifest": {
            "filter": "slop", "tier": "block", "version": 3, "expires_at": 4_000_000_000_u64,
            "n": 10, "fp_one_in": 1000, "seed": "", "bloom_sha256": "",
        } }],
        "overrides": [],
        "events": [{ "at": 1_800_000_000_u64, "kind": "release", "filter": "slop", "subject": "3" }],
    }))
}

async fn crawl_status() -> Json<Value> {
    let host = json!({ "fetched": 3, "ingested": 2, "blocked": 1, "queued": 4 });
    Json(json!({
        "public": { "finished": false, "hosts": { "news.test": host } },
        "private": { "finished": true, "hosts": { "intranet.test": host } },
        "events": [{
            "at": 1_800_000_001_u64, "kind": "page_blocked", "filter": "slop",
            "subject": "https://blocked.test/page",
        }],
    }))
}

// ---- Fixtures: what the engine's routes answer ----

/// A certificate as the engine answers it; the web passes it on without reading it, so the
/// unknown `role` field must survive.
pub fn certificate() -> Value {
    json!({
        "tagger_key": "TAGGERKEY",
        "issuer_key": "ISSUERKEY",
        "day": 20_000,
        "role": "tagger",
        "signature": "ISSUERSIG",
    })
}

pub fn pending_group(consented: bool) -> Value {
    json!({
        "maintainer": MAINTAINER,
        "consented": consented,
        "tags": [
            { "id": "page:news.test/story", "filter": "transphobic", "direction": "belongs", "day": 20_000 },
            { "id": "domain:blocked.test", "filter": "slop", "direction": "does_not_belong", "day": 20_001 },
        ],
    })
}

/// A queue entry as the engine's `GET /tags/pending` answers it since 2.12.
pub fn queued(
    id: &str,
    filter: &str,
    direction: &str,
    signed: bool,
    send_at: Option<u64>,
) -> Value {
    let mut tag = json!({ "id": id, "filter": filter, "direction": direction, "day": 20_400 });
    if signed {
        tag["certificate"] = certificate();
        tag["signature"] = json!("TAGSIG");
    }
    if let Some(send_at) = send_at {
        tag["send_at"] = json!(send_at);
    }
    tag
}

/// The engine's `GET /filters/subscribed` once it has verified the hosts' filter indexes (item 7
/// slice A).
pub fn described_filters() -> Value {
    json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "title": "Machine <filler>", "tone": "neon" },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "title": format!("Anti-trans pages {}", "x".repeat(100)),
          "description": format!("Pages against trans people. {}", "y".repeat(2_100)),
          "criteria": "Misgendering on purpose belongs; a policy debate does not.",
          "tone": "purple" },
    ])
}

/// Every POST the fake engine has received.
pub fn posts(engine: &Shared) -> Vec<(String, Value)> {
    engine.posts.lock().unwrap().clone()
}

/// The visitor id of [`COOKIE`] as the engine's protocol defines it.
pub fn visitor_id(cookie: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest;
    let value = cookie.split_once('=').unwrap().1;
    let digest = sha2::Sha256::digest(format!("myriad visitor v1\n{value}"));
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

// ---- The test browser ----

/// `application/x-www-form-urlencoded` bodies, as a browser sends a form (reqwest's own `form`
/// needs a feature the workspace does not enable).
pub trait FormBody {
    fn form<K: AsRef<str>, V: AsRef<str>>(self, fields: &[(K, V)]) -> Self;
}

impl FormBody for reqwest::RequestBuilder {
    fn form<K: AsRef<str>, V: AsRef<str>>(self, fields: &[(K, V)]) -> Self {
        // The URL query encoding is the same as a form body's.
        let mut url = reqwest::Url::parse("http://form.invalid/").unwrap();
        for (name, value) in fields {
            url.query_pairs_mut()
                .append_pair(name.as_ref(), value.as_ref());
        }
        self.header("content-type", "application/x-www-form-urlencoded")
            .body(url.query().unwrap_or_default().to_owned())
    }
}

/// A browser that holds the visitor cookie and shows redirects instead of following them.
pub fn browser() -> reqwest::Client {
    browser_with(Some(COOKIE))
}

pub fn browser_with(cookie: Option<&str>) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(cookie) = cookie {
        headers.insert(reqwest::header::COOKIE, cookie.parse().unwrap());
    }
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .unwrap()
}

pub async fn text(response: reqwest::Response) -> String {
    response.text().await.unwrap()
}

/// A page as the test browser sees it.
pub async fn fetch(url: String) -> String {
    text(browser().get(url).send().await.unwrap()).await
}

pub async fn results_page(web: &str) -> String {
    fetch(format!("{web}/search?q=story")).await
}

/// The submit form of `maintainer`'s tags, from the consent content the results page's dialog
/// loads; there is no page of pending tags to read it from.
pub async fn submit_form(web: &str, maintainer: &str) -> Form {
    post_forms(&consent_fragment(web, maintainer).await).remove(0)
}

/// The consent content of `maintainer`'s queued tags.
pub async fn consent_fragment(web: &str, maintainer: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("{web}/tags/consent")).unwrap();
    url.query_pairs_mut().append_pair("maintainer", maintainer);
    fetch(url.to_string()).await
}

/// The login page and, after logging in through it, the dashboard.
pub async fn maintainer_pages(web: &str) -> (String, String) {
    let login = fetch(format!("{web}/maintainer")).await;
    let mut fields = forms_to(&post_forms(&login), "/maintainer/login")[0].fields(None);
    fields.push(("secret".to_owned(), SECRET.to_owned()));
    let response = browser()
        .post(format!("{web}/maintainer/login"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let session = response.headers()["set-cookie"].to_str().unwrap();
    let cookies = format!("{COOKIE}; {}", session.split(';').next().unwrap());
    let dashboard = browser_with(Some(&cookies))
        .get(format!("{web}/maintainer"))
        .send()
        .await
        .unwrap();
    let dashboard = text(dashboard).await;
    assert!(dashboard.contains("news.test"), "{dashboard}");
    (login, dashboard)
}

/// Sends a form's `fields` as `static/js/tagging.js` does: the CSRF token moved into the header.
pub async fn by_script(web: &str, action: &str, fields: &[(String, String)]) -> reqwest::Response {
    let token = fields.iter().find(|(name, _)| name == "csrf").unwrap();
    let body: Vec<(&str, &str)> = fields
        .iter()
        .filter(|(name, _)| name != "csrf")
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    with_header(web, action, &body, &token.1).await
}

pub async fn with_header<K: AsRef<str>, V: AsRef<str>>(
    web: &str,
    action: &str,
    body: &[(K, V)],
    token: &str,
) -> reqwest::Response {
    browser()
        .post(format!("{web}{action}"))
        .header("x-csrf-token", token)
        .form(body)
        .send()
        .await
        .unwrap()
}

/// The token `static/js/tagger.js` sends in the header of `POST /account/...`.
pub async fn account_token(web: &str) -> String {
    let page = fetch(format!("{web}/account")).await;
    element_attrs(&page, "div", "data-token").remove(0)
}

/// `body` as `static/js/tagger.js` sends it.
pub async fn account_post(
    web: &str,
    action: &str,
    token: Option<&str>,
    body: &Value,
) -> reqwest::Response {
    let mut request = browser().post(format!("{web}/account/{action}")).json(body);
    if let Some(token) = token {
        request = request.header("x-csrf-token", token);
    }
    request.send().await.unwrap()
}

/// The `name=value` of the `Set-Cookie` for `name` in `response`, if any.
pub fn set_cookie<'a>(response: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|cookie| cookie.starts_with(&format!("{name}=")))
}

/// A browser with the visitor cookie and a session for `alice`.
pub async fn logged_in(web: &str) -> reqwest::Client {
    let token = account_token(web).await;
    let login = json!({ "user": "alice", "login": "A".repeat(43) });
    let response = account_post(web, "login", Some(&token), &login).await;
    let session = set_cookie(&response, "myriad-session")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    browser_with(Some(&format!("{COOKIE}; {session}")))
}

// ---- Reading pages ----

/// A `<form method="post">` as a browser reads it.
#[derive(Debug)]
pub struct Form {
    pub action: String,
    pub hidden: Vec<(String, String)>,
    /// Submit buttons that carry a name and value.
    pub buttons: Vec<(String, String)>,
    /// Visible inputs, by name.
    pub inputs: Vec<String>,
}

impl Form {
    pub fn hidden(&self, name: &str) -> String {
        self.hidden
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("no hidden {name} in {self:?}"))
            .1
            .clone()
    }

    pub fn hidden_names(&self) -> Vec<&str> {
        self.hidden.iter().map(|(n, _)| n.as_str()).collect()
    }

    /// The fields a click on `button` (if any) sends.
    pub fn fields(&self, button: Option<(&str, &str)>) -> Vec<(String, String)> {
        let mut fields = self.hidden.clone();
        fields.extend(button.map(|(n, v)| (n.to_owned(), v.to_owned())));
        fields
    }
}

pub fn post_forms(page: &str) -> Vec<Form> {
    let mut forms = Vec::new();
    for segment in page.split("<form ").skip(1) {
        let segment = segment.split("</form>").next().unwrap();
        let opening = &segment[..segment.find('>').unwrap()];
        if attr(&format!(" {opening}"), "method").as_deref() != Some("post") {
            continue;
        }
        let mut form = Form {
            action: attr(&format!(" {opening}"), "action").unwrap(),
            hidden: Vec::new(),
            buttons: Vec::new(),
            inputs: Vec::new(),
        };
        for element in segment.split('<').skip(1) {
            let element = format!(" {}", element.split('>').next().unwrap());
            if element.trim_start().starts_with("input") {
                // A browser sends no input without a name.
                let Some(name) = attr(&element, "name") else {
                    continue;
                };
                if attr(&element, "type").as_deref() == Some("hidden") {
                    form.hidden.push((name, attr(&element, "value").unwrap()));
                } else {
                    form.inputs.push(name);
                }
            } else if element.trim_start().starts_with("button")
                && let (Some(n), Some(v)) = (attr(&element, "name"), attr(&element, "value"))
            {
                form.buttons.push((n, v));
            }
        }
        forms.push(form);
    }
    forms
}

pub fn forms_to<'a>(forms: &'a [Form], action: &str) -> Vec<&'a Form> {
    forms.iter().filter(|f| f.action == action).collect()
}

pub fn tag_form_for<'a>(forms: &'a [Form], url: &str, filter: &str) -> &'a Form {
    forms
        .iter()
        .find(|f| f.action == "/tag" && f.hidden("url") == url && f.hidden("filter") == filter)
        .unwrap_or_else(|| panic!("no tag form for {url} on {filter}"))
}

/// `fields` with `name` set to `value`.
pub fn with_field(
    mut fields: Vec<(String, String)>,
    name: &str,
    value: &str,
) -> Vec<(String, String)> {
    let field = fields.iter_mut().find(|(n, _)| n == name).unwrap();
    field.1 = value.to_owned();
    fields
}

/// The value of every `name="..."` attribute on `<element` tags of `page`.
pub fn element_attrs(page: &str, element: &str, name: &str) -> Vec<String> {
    page.split(&format!("<{element} "))
        .skip(1)
        .filter_map(|segment| attr(&format!(" {}", segment.split('>').next().unwrap()), name))
        .collect()
}

/// `html` without indentation and blank lines, so a fragment compares with the page around it.
pub fn lines(html: &str) -> String {
    let lines: Vec<&str> = html
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n")
}

/// Every `<script>` of `page` loads a file under `/static/` and holds no code of its own.
pub fn assert_scripts_are_files_under_static(page: &str) {
    for script in page.split("<script").skip(1) {
        let (opening, rest) = script.split_once('>').unwrap();
        assert!(opening.contains(r#" src="/static/"#), "<script{opening}>");
        assert!(rest.starts_with("</script>"), "<script{opening}>{rest}");
    }
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = start + tag[start..].find('"')?;
    Some(unescape(&tag[start..end]))
}

fn unescape(value: &str) -> String {
    value
        .replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#38;", "&")
}
