//! The maintainer dashboard (D0086): login, session cookie, and the page built from a fake
//! crawler and a fake engine on 127.0.0.1:0.

use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::SearchDefaults;
use common::test_support::serve as spawn;

const SECRET: &str = "maintainer-secret-for-tests";
const VISITOR: &str = "myriad-visitor=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const SECURE_VISITOR: &str = "__Host-myriad-visitor=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const PRIVATE_HOSTS: [&str; 2] = ["intranet.secret.example", "wiki.private.example"];

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn event(at: u64, kind: &str, filter: &str, subject: &str) -> Value {
    json!({ "at": at, "kind": kind, "filter": filter, "subject": subject })
}

fn manifest(filter: &str, tier: &str, version: u64, expires_at: u64) -> Value {
    json!({
        "filter": filter, "tier": tier, "version": version, "expires_at": expires_at, "n": 100,
        "fp_one_in": 1000, "seed": "", "bloom_sha256": "",
    })
}

/// Two public hosts, two private ones, block events at now-30 and now-10.
fn crawl_status() -> Value {
    let now = now();
    let private = json!({ "fetched": 5, "ingested": 4, "blocked": 0, "queued": 2 });
    json!({
        "public": {
            "finished": true,
            "hosts": {
                "alpha.test": { "fetched": 11, "ingested": 9, "blocked": 2, "queued": 0 },
                "beta.test": { "fetched": 7, "ingested": 6, "blocked": 0, "queued": 13 },
            },
            "refused": { "private": 1, "not_allowed": 0, "denied": 3 },
            "domains": {
                "alpha.test": { "fetched": 11, "ingested": 9, "origin": "seed" },
                "beta.test": { "fetched": 7, "ingested": 6, "origin": "outside" },
            },
            "domain_count": 2,
            "seed_fetched": 11,
            "dropped": { "queue_full": 4, "host_share": 2 },
        },
        "private": {
            "finished": false,
            "hosts": { PRIVATE_HOSTS[0]: private, PRIVATE_HOSTS[1]: private },
            "refused": { "private": 0, "not_allowed": 0, "denied": 0 },
        },
        "events": [
            event(now - 30, "page_blocked", "slop", "https://alpha.test/spam"),
            event(now - 10, "domain_culled", "slop", "domain:beta.test"),
        ],
    })
}

/// Two active releases, one taken at now-125, a release event at now-20, and the stats.
fn engine(filters_events: Option<Vec<Value>>) -> Router {
    let now = now();
    let events = filters_events.unwrap_or_else(|| {
        vec![
            event(now - 125, "release", "slop", "7"),
            event(now - 20, "release", "useful", "12"),
        ]
    });
    let filters = json!({
        "releases": [
            { "manifest": manifest("slop", "block", 7, now + 3 * 86_400 + 100) },
            { "manifest": manifest("transphobic", "label", 2, now - 1) },
        ],
        "overrides": [],
        "events": events,
    });
    Router::new()
        .route("/filters", get(move || async move { Json(filters) }))
        .route(
            "/stats",
            get(|| async { Json(json!({ "pages": 26_400, "filters": 3 })) }),
        )
        .route(
            "/defaults",
            get(|| async { Json(SearchDefaults::default()) }),
        )
        .route(
            "/peers",
            get(|| async {
                Json(json!([{ "url": "http://engine-2:29174", "trust": "low", "weight": 0.5 }]))
            }),
        )
        .route(
            "/filters/holders",
            get(move || async move {
                Json(json!([
                    { "filter": "slop", "url": "http://filters-2:29175/filters/slop", "last_answer": now - 600,
                      "silent_since": now - 300, "version": 7, "expires_at": now + 3 * 86_400, "inherited": false },
                    { "filter": "transphobic", "url": "http://filters-1:29175/filters/transphobic",
                      "last_answer": now, "version": 2, "expires_at": now + 60, "inherited": false },
                ]))
            }),
        )
}

async fn crawler(status: Value) -> String {
    spawn(Router::new().route("/status", get(move || async move { Json(status) }))).await
}

/// A web with the dashboard on, against the fake engine and crawler.
async fn start() -> String {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await
}

/// A browser that holds `cookie` and shows redirects instead of following them.
fn browser(cookie: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::COOKIE, cookie.parse().unwrap());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn load(client: &reqwest::Client, url: String) -> (u16, String) {
    let response = client.get(url).send().await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

/// The value of the first CSRF field of `page`.
fn csrf_field(page: &str) -> String {
    let rest = page.split(r#"name="csrf" value=""#).nth(1).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

async fn post(client: &reqwest::Client, url: String, body: String) -> reqwest::Response {
    client
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap()
}

/// Submits the login form with `secret`, as a browser holding `visitor`.
async fn log_in(web: &str, visitor: &str, secret: &str) -> reqwest::Response {
    let client = browser(visitor);
    let (_, login) = load(&client, format!("{web}/maintainer")).await;
    let token = csrf_field(&login);
    post(
        &client,
        format!("{web}/maintainer/login"),
        format!("csrf={token}&secret={secret}"),
    )
    .await
}

fn set_cookies(response: &reqwest::Response) -> Vec<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect()
}

/// The `Cookie` header of a browser holding `visitor` and the session the response set.
fn with_session(visitor: &str, response: &reqwest::Response) -> String {
    let session = &set_cookies(response)[0];
    format!("{visitor}; {}", session.split(';').next().unwrap())
}

/// What a reader sees of `html`: the tags dropped, the whitespace collapsed.
fn text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The dashboard section with the class `name`, up to its end.
fn section<'a>(page: &'a str, name: &str) -> &'a str {
    let start = page
        .find(&format!("{name}\""))
        .unwrap_or_else(|| panic!("no {name} in {page}"));
    let rest = &page[start..];
    &rest[..rest.find("</section>").unwrap()]
}

/// The text of each `<element>` in `html`: the items of a list, the cells of a row.
fn texts(html: &str, element: &str) -> Vec<String> {
    html.split(&format!("<{element}"))
        .skip(1)
        .map(|rest| {
            let inner = rest.split(&format!("</{element}>")).next().unwrap();
            text(&format!("<{inner}"))
        })
        .collect()
}

/// The `<td>` texts of each body row of the events table.
fn event_rows(page: &str) -> Vec<Vec<String>> {
    let events = section(page, "dashboard-events");
    let body = events.split("<tbody>").nth(1).unwrap_or_default();
    body.split("<tr")
        .skip(1)
        .map(|row| texts(row.split("</tr>").next().unwrap(), "td"))
        .collect()
}

/// The markup of the public table's row for `host`.
fn host_row<'a>(page: &'a str, host: &str) -> &'a str {
    let public = section(page, "dashboard-public");
    let start = public
        .find(&format!(r#"<td class="url">{host}</td>"#))
        .unwrap_or_else(|| panic!("no row for {host} in {public}"));
    let rest = &public[start..];
    &rest[..rest.find("</tr>").unwrap()]
}

/// The markup of the public table's totals row, which sits in its head.
fn totals_row(page: &str) -> &str {
    let public = section(page, "dashboard-public");
    let head = public.split("<thead>").nth(1).unwrap();
    let head = head.split("</thead>").next().unwrap();
    let start = head
        .find(r#"<tr class="totals">"#)
        .unwrap_or_else(|| panic!("no totals in {head}"));
    let rest = &head[start..];
    &rest[..rest.find("</tr>").unwrap()]
}

/// Whether the active releases list a release of `filter`.
fn shows_release_of(page: &str, filter: &str) -> bool {
    let releases = section(page, "dashboard-releases");
    texts(releases, "li")
        .iter()
        .any(|release| release.starts_with(&format!("{filter}·")))
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|&value| value.to_owned()).collect()
}

fn is_login_form(page: &str) -> bool {
    page.contains(r#"<form method="post" action="/maintainer/login">"#)
        && page.contains(r#"type="password""#)
}

#[tokio::test]
async fn without_a_token_file_the_dashboard_is_not_found() {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), None).unwrap()).await;
    let client = browser(VISITOR);
    let (status, page) = load(&client, format!("{web}/maintainer")).await;
    assert_eq!(status, 404);
    assert!(page.contains("This page does not exist."), "{page}");
    assert!(!is_login_form(&page), "{page}");
    for path in ["login", "logout"] {
        let response = post(&client, format!("{web}/maintainer/{path}"), String::new()).await;
        assert_eq!(response.status(), 404, "{path}");
    }
}

#[tokio::test]
async fn without_a_session_the_login_form_shows_and_no_search_form_or_dashboard() {
    let web = start().await;
    let (status, page) = load(&browser(VISITOR), format!("{web}/maintainer")).await;
    assert_eq!(status, 200);
    assert!(is_login_form(&page), "{page}");
    assert!(!csrf_field(&page).is_empty());
    // A secret typed into a search field would reach the peers as a query.
    assert!(!page.contains(r#"action="/search""#), "{page}");
    assert!(!page.contains("alpha.test"), "{page}");
    assert!(!page.contains("http-equiv"), "{page}");
}

#[tokio::test]
async fn a_wrong_secret_or_a_missing_csrf_token_is_refused_and_sets_no_cookie() {
    let web = start().await;
    let wrong = log_in(&web, VISITOR, "not-the-secret").await;
    assert_eq!(wrong.status(), 403);
    assert!(set_cookies(&wrong).is_empty(), "{:?}", set_cookies(&wrong));
    let page = wrong.text().await.unwrap();
    assert!(is_login_form(&page), "{page}");
    assert!(
        page.contains("Login failed: that is not this node&#39;s maintainer secret."),
        "{page}"
    );
    assert!(page.contains("keys/maintainer.token"), "{page}");
    assert!(!page.contains("not-the-secret"), "{page}");

    let no_token = post(
        &browser(VISITOR),
        format!("{web}/maintainer/login"),
        format!("secret={SECRET}"),
    )
    .await;
    assert_eq!(no_token.status(), 403);
    assert!(set_cookies(&no_token).is_empty());
    // An expired form comes back as a fresh one that says so.
    let page = no_token.text().await.unwrap();
    assert!(is_login_form(&page), "{page}");
    assert!(page.contains("The login form had expired"), "{page}");
}

#[tokio::test]
async fn a_pasted_secret_with_line_breaks_logs_in_and_a_failure_names_the_token_file() {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    let config = web::Config {
        maintainer_token_file: Some("/data/maintainer.token".to_owned()),
        ..web::Config::new(&engine, &crawler)
    };
    let web = spawn(web::app(&config, Some(SECRET)).unwrap()).await;
    // A copy from a terminal: a break inside, a newline and a carriage return after.
    let (head, tail) = SECRET.split_at(10);
    let pasted = log_in(&web, VISITOR, &format!("{head}%0A{tail}%0D%0A")).await;
    assert_eq!(pasted.status(), 303);
    // One character off still fails, and the page says where the secret is.
    let wrong = log_in(&web, VISITOR, &format!("{head}{tail}%25")).await;
    assert_eq!(wrong.status(), 403);
    let page = wrong.text().await.unwrap();
    assert!(
        page.contains("This web reads it from /data/maintainer.token."),
        "{page}"
    );
}

#[tokio::test]
async fn the_right_secret_sets_a_session_cookie_and_the_dashboard_shows_crawl_releases_events_and_stats()
 {
    let web = start().await;
    // The secret file's surrounding whitespace is not part of the secret.
    let response = log_in(&web, VISITOR, &format!("%20{SECRET}%0A")).await;
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["location"], "/maintainer");
    let cookies = set_cookies(&response);
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    let (value, attributes) = cookies[0].split_once(';').unwrap();
    assert!(value.starts_with("myriad-maintainer="), "{value}");
    assert!(!value.contains(SECRET), "{value}");
    assert_eq!(
        attributes,
        " Path=/maintainer; Max-Age=28800; HttpOnly; SameSite=Strict"
    );

    let client = browser(&with_session(VISITOR, &response));
    let (status, page) = load(&client, format!("{web}/maintainer")).await;
    assert_eq!(status, 200);
    assert!(!is_login_form(&page), "{page}");
    assert!(
        page.contains(r#"<meta http-equiv="refresh" content="10">"#),
        "{page}"
    );
    assert!(
        page.contains(r#"<form method="post" action="/maintainer/logout""#),
        "{page}"
    );
    assert!(!page.contains(r#"action="/search""#), "{page}");
    // Stats, as the stats strip shows them.
    let stats = section(&page, "dashboard-stats");
    assert_eq!(
        texts(stats, "li"),
        strings(&["26.4K pages indexed", "3 filters"]),
        "{stats}"
    );
    let items = stats.split("<li").skip(1);
    for item in items.map(|item| item.split("</li>").next().unwrap()) {
        assert!(item.contains("<svg"), "no icon in {item}");
    }
    // A silent holder is named in the releases with since when; an answering one is not.
    let releases = section(&page, "dashboard-releases");
    let notices: Vec<&str> = releases
        .split(r#"<p class="notification is-warning holder-silent">"#)
        .skip(1)
        .collect();
    assert_eq!(notices.len(), 1, "{releases}");
    assert!(
        notices[0].starts_with(
            "Filter slop: its holder http://filters-2:29175/filters/slop has not answered since "
        ),
        "{}",
        notices[0]
    );
    // The peers by address, whoever else may see them (PQ14).
    assert_eq!(
        texts(section(&page, "dashboard-peers"), "li"),
        strings(&["http://engine-2:29174 low trust: not asked yet"])
    );
    // Public crawl: a row per host with its done cell, the totals first, the refusals, finished.
    let alpha = host_row(&page, "alpha.test");
    assert_eq!(
        texts(alpha, "td"),
        strings(&["alpha.test", "11", "9", "2", "0", ""])
    );
    assert!(
        alpha.contains(r#"aria-label="done""#),
        "nothing queued: {alpha}"
    );
    let beta = host_row(&page, "beta.test");
    assert_eq!(
        texts(beta, "td"),
        strings(&["beta.test", "7", "6", "0", "13", "7 of 20"])
    );
    assert!(
        beta.contains(r#"<progress class="progress is-primary is-small" value="7" max="20">"#),
        "{beta}"
    );
    let totals = totals_row(&page);
    assert_eq!(
        texts(totals, "th"),
        strings(&["2 hosts", "18", "15", "2", "13", ""])
    );
    assert!(totals.contains(r#"aria-label="finished""#), "{totals}");
    let public = section(&page, "dashboard-public");
    assert!(
        text(public).contains("Refused by the address check: 1 private 0 not allowed 3 denied"),
        "{public}"
    );
    assert!(
        public.contains(r#"<h3>Public crawl</h3> <span class="tag is-success">finished</span>"#),
        "{public}"
    );
    // Private crawl: counts only, as a stats strip.
    let private = section(&page, "dashboard-private");
    assert!(
        private.contains(
            r#"<h3>Private crawl</h3> <span class="tag is-primary pulse">running</span>"#
        ),
        "{private}"
    );
    assert_eq!(
        texts(private, "li"),
        strings(&[
            "2 hosts",
            "10 fetched",
            "8 ingested",
            "0 blocked",
            "4 queued"
        ])
    );
    // Crawl focus: the share on seed domains, each domain's kind, and the dropped links.
    let public = section(&page, "dashboard-public");
    for part in [
        "<strong>61%</strong> of fetches are on seed domains.",
        r#"<td class="domain-name">beta.test</td><td>outside</td>"#,
        "4 queue full",
        "2 host&#39;s share full",
    ] {
        let found = public.contains(part) || public.contains(&part.replace("&#39;", "'"));
        assert!(found, "{part} in {public}");
    }
    // Releases: use, version, when taken (from the engine's events), expiry.
    let releases = section(&page, "dashboard-releases");
    assert_eq!(
        texts(releases, "li"),
        strings(&[
            "slop·block·v7·taken 2 min ago, expires in 3 d",
            "transphobic·label·v2·taken unknown, expires expired",
        ])
    );
    // Events of both services, newest first, each kind a tag, closed in a toggle.
    let events: Vec<Vec<String>> = event_rows(&page)
        .into_iter()
        .map(|cells| cells[1..].to_vec())
        .collect();
    assert_eq!(
        events,
        [
            strings(&["crawler", "domain culled", "slop", "domain:beta.test"]),
            strings(&["engine", "release", "useful", "12"]),
            strings(&["crawler", "page blocked", "slop", "https://alpha.test/spam"]),
            strings(&["engine", "release", "slop", "7"]),
        ]
    );
    let events = section(&page, "dashboard-events");
    for tag in [
        r#"<span class="tag is-dark">domain culled</span>"#,
        r#"<span class="tag is-danger is-light">page blocked</span>"#,
        r#"<span class="tag is-success is-light">release</span>"#,
    ] {
        assert!(events.contains(tag), "{tag} in {events}");
    }
    let details = events.find("<details").expect("events in a toggle");
    let closed = events.find("</details>").unwrap();
    let first = events.find("domain:beta.test").unwrap();
    assert!(details < first && first < closed, "{events}");
}

#[tokio::test]
async fn over_https_the_session_cookie_is_secure_with_the_host_prefix_and_only_that_name_counts() {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    let web = spawn(
        web::app(
            &web::Config {
                secure_cookie: true,
                ..web::Config::new(&engine, &crawler)
            },
            Some(SECRET),
        )
        .unwrap(),
    )
    .await;
    let response = log_in(&web, SECURE_VISITOR, SECRET).await;
    assert_eq!(response.status(), 303);
    let cookie = &set_cookies(&response)[0];
    let (value, attributes) = cookie.split_once(';').unwrap();
    assert!(value.starts_with("__Host-myriad-maintainer="), "{value}");
    // Browsers refuse a `__Host-` cookie whose path is not `/`.
    assert_eq!(
        attributes,
        " Path=/; Max-Age=28800; HttpOnly; SameSite=Strict; Secure"
    );
    let (_, page) = load(
        &browser(&with_session(SECURE_VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    assert!(page.contains("alpha.test"), "{page}");
    let unprefixed = format!("{SECURE_VISITOR}; {}", value.trim_start_matches("__Host-"));
    let (_, page) = load(&browser(&unprefixed), format!("{web}/maintainer")).await;
    assert!(is_login_form(&page), "{page}");
}

#[tokio::test]
async fn a_tampered_session_or_one_from_before_a_restart_shows_the_login_form() {
    let web = start().await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let cookies = with_session(VISITOR, &response);
    let (_, page) = load(&browser(&cookies), format!("{web}/maintainer")).await;
    assert!(page.contains("alpha.test"), "{page}");

    // `myriad-maintainer=<generation>.<expiry>.<mac>`
    let (head, mac) = cookies.rsplit_once('.').unwrap();
    let (prefix, expiry) = head.rsplit_once('.').unwrap();
    let later = expiry.parse::<u64>().unwrap() + 86_400;
    let flipped = if mac.starts_with('A') { "B" } else { "A" };
    for tampered in [
        format!("{prefix}.{later}.{mac}"),
        format!("{head}.{flipped}{}", &mac[1..]),
        format!("{head}."),
        format!("{VISITOR}; myriad-maintainer=0.{later}"),
    ] {
        let (status, page) = load(&browser(&tampered), format!("{web}/maintainer")).await;
        assert_eq!(status, 200);
        assert!(is_login_form(&page), "{tampered}: {page}");
    }

    // Another process, as after a restart, holds another key.
    let restarted = start().await;
    let (_, page) = load(&browser(&cookies), format!("{restarted}/maintainer")).await;
    assert!(is_login_form(&page), "{page}");
}

#[tokio::test]
async fn logout_clears_the_cookie_and_ends_this_session_only_even_for_a_copy_of_it() {
    let web = start().await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let cookies = with_session(VISITOR, &response);
    let client = browser(&cookies);
    let copy = browser(&cookies);
    let other = browser(&with_session(VISITOR, &log_in(&web, VISITOR, SECRET).await));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let token = csrf_field(&page);

    let response = post(
        &client,
        format!("{web}/maintainer/logout"),
        format!("csrf={token}"),
    )
    .await;
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["location"], "/maintainer");
    assert_eq!(
        set_cookies(&response),
        ["myriad-maintainer=; Path=/maintainer; Max-Age=0; HttpOnly; SameSite=Strict"]
    );
    for ended in [&client, &copy] {
        let (_, page) = load(ended, format!("{web}/maintainer")).await;
        assert!(is_login_form(&page), "{page}");
    }
    // Another browser's session holds.
    let (_, page) = load(&other, format!("{web}/maintainer")).await;
    assert!(page.contains("alpha.test"), "{page}");

    // A new login works again.
    let response = log_in(&web, VISITOR, SECRET).await;
    let (_, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    assert!(page.contains("alpha.test"), "{page}");
}

#[tokio::test]
async fn log_out_everywhere_ends_every_session() {
    let web = start().await;
    let sessions = [
        browser(&with_session(VISITOR, &log_in(&web, VISITOR, SECRET).await)),
        browser(&with_session(VISITOR, &log_in(&web, VISITOR, SECRET).await)),
    ];
    let (_, page) = load(&sessions[0], format!("{web}/maintainer")).await;
    assert!(
        page.contains(r#"name="everywhere" value="yes">Log out everywhere</button>"#),
        "{page}"
    );
    let response = post(
        &sessions[0],
        format!("{web}/maintainer/logout"),
        format!("csrf={}&everywhere=yes", csrf_field(&page)),
    )
    .await;
    assert_eq!(response.status(), 303);
    for session in &sessions {
        let (_, page) = load(session, format!("{web}/maintainer")).await;
        assert!(is_login_form(&page), "{page}");
    }
}

#[tokio::test]
async fn ten_login_attempts_a_minute_per_client_address_behind_the_trusted_proxy() {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    let trusted = common::limits::parse_trusted_proxies("127.0.0.1").unwrap();
    let config = web::Config {
        trusted_proxies: trusted,
        ..web::Config::new(&engine, &crawler)
    };
    let router = web::app(&config, Some(SECRET)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap()
    });
    // As the TLS proxy forwards a client.
    let attempt = |client: &'static str, secret: &'static str| {
        let web = web.clone();
        async move {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert("cookie", VISITOR.parse().unwrap());
            headers.insert("x-forwarded-for", client.parse().unwrap());
            let browser = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .default_headers(headers)
                .build()
                .unwrap();
            let (_, login) = load(&browser, format!("{web}/maintainer")).await;
            let body = format!("csrf={}&secret={secret}", csrf_field(&login));
            post(&browser, format!("{web}/maintainer/login"), body)
                .await
                .status()
                .as_u16()
        }
    };
    for _ in 0..10 {
        assert_eq!(attempt("203.0.113.9", "wrong").await, 403);
    }
    // The right secret too: the limit counts attempts, not failures.
    assert_eq!(attempt("203.0.113.9", SECRET).await, 429);
    assert_eq!(attempt("198.51.100.1", SECRET).await, 303);
}

#[tokio::test]
async fn a_logout_without_its_csrf_token_is_refused_and_the_session_holds() {
    let web = start().await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let refused = post(&client, format!("{web}/maintainer/logout"), String::new()).await;
    assert_eq!(refused.status(), 403);
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    assert!(page.contains("alpha.test"), "{page}");
}

/// A crawler that lists `seeds` and records the body of each `DELETE /seeds`, answering `answer`.
async fn seeding_crawler(
    seeds: Value,
    answer: u16,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let deleted = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&deleted);
    let mut status = crawl_status();
    status["volunteered"] = json!({ "total": 2, "queued": 1 });
    let router = Router::new()
        .route("/status", get(move || async move { Json(status) }))
        .route(
            "/seeds",
            get(move || async move { Json(seeds) }).delete(
                move |Json(body): Json<Value>| async move {
                    record.lock().unwrap().push(body);
                    axum::http::StatusCode::from_u16(answer).unwrap()
                },
            ),
        );
    (spawn(router).await, deleted)
}

#[tokio::test]
async fn volunteered_sites_list_with_a_remove_form_that_deletes_at_the_crawler() {
    let seeds = json!([
        { "url": "http://new.example/", "added": now() },
        { "url": "http://legacy.example/<b>", "added": null },
    ]);
    let (crawler, deleted) = seeding_crawler(seeds, 204).await;
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let panel = section(&page, "dashboard-volunteered");
    let shown = text(panel);
    assert!(shown.contains("2 sites"), "{shown}");
    assert!(shown.contains("1 waiting for the crawl"), "{shown}");
    assert!(shown.contains("http://new.example/"), "{shown}");
    assert!(shown.contains("unknown"), "{shown}");
    // A submitted URL is escaped, never markup.
    assert!(!panel.contains("<b>"), "{panel}");
    assert_eq!(panel.matches("Remove</button>").count(), 2, "{panel}");

    let token = csrf_field(panel);
    // No token: refused, nothing deleted.
    let refused = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        "url=http%3A%2F%2Fnew.example%2F".to_owned(),
    )
    .await;
    assert_eq!(refused.status(), 403);
    assert!(deleted.lock().unwrap().is_empty());
    // Without a session: sent to the login, nothing deleted.
    let anonymous = post(
        &browser(VISITOR),
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url=http%3A%2F%2Fnew.example%2F"),
    )
    .await;
    assert_eq!(anonymous.status(), 303);
    assert!(deleted.lock().unwrap().is_empty());

    let removed = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url=http%3A%2F%2Fnew.example%2F"),
    )
    .await;
    assert_eq!(removed.status(), 303);
    assert_eq!(removed.headers()["location"], "/maintainer");
    assert_eq!(
        *deleted.lock().unwrap(),
        [json!({ "url": "http://new.example/" })]
    );
}

#[tokio::test]
async fn the_dashboard_lists_users_with_outside_filters_and_bars_one_through_the_engine() {
    let barred = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen = barred.clone();
    let router = engine(None)
        .route(
            "/users/outside",
            get(|| async {
                Json(json!([
                    { "user": "alice", "filters": 2, "barred": false },
                    { "user": "bo<b>", "filters": 1, "barred": true },
                ]))
            }),
        )
        .route(
            "/users/outside/bar",
            axum::routing::post(move |Json(body): Json<Value>| async move {
                seen.lock().unwrap().push(body);
                axum::http::StatusCode::NO_CONTENT
            }),
        );
    let engine = spawn(router).await;
    let (crawler, _) = seeding_crawler(json!([]), 204).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let panel = section(&page, "dashboard-outside");
    assert!(panel.contains("alice"), "{panel}");
    assert!(!panel.contains("<b>"), "escaped: {panel}");
    assert!(panel.contains("Lift the bar"), "{panel}");
    let token = csrf_field(panel);

    let refused = post(
        &client,
        format!("{web}/maintainer/outside/bar"),
        "user=alice&barred=yes".to_owned(),
    )
    .await;
    assert_eq!(refused.status(), 403);
    assert!(barred.lock().unwrap().is_empty());
    let done = post(
        &client,
        format!("{web}/maintainer/outside/bar"),
        format!("csrf={token}&user=alice&barred=yes"),
    )
    .await;
    assert_eq!(done.status(), 303);
    assert_eq!(
        *barred.lock().unwrap(),
        [json!({ "user": "alice", "barred": true })]
    );
}

#[tokio::test]
async fn removing_with_the_pages_asks_first_and_only_the_confirmed_form_deletes_them() {
    let seeds = json!([{ "url": "http://www.new.example/start", "added": now() }]);
    let (crawler, deleted) = seeding_crawler(seeds, 204).await;
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let panel = section(&page, "dashboard-volunteered");
    assert_eq!(panel.matches("Remove and delete pages</button>").count(), 1);
    let token = csrf_field(panel);
    let url = "http%3A%2F%2Fwww.new.example%2Fstart";

    // Without a confirmation the answer is the question; nothing reaches the crawler.
    let asked = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url={url}&delete_pages=yes"),
    )
    .await;
    assert_eq!(asked.status(), 200);
    let question = asked.text().await.unwrap();
    assert!(question.contains("every page of the domain"), "{question}");
    assert!(question.contains("new.example"), "{question}");
    assert!(
        question.contains("name=\"confirm\" value=\"yes\""),
        "{question}"
    );
    assert!(deleted.lock().unwrap().is_empty());

    // A confirmation without a token is refused.
    let forged = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("url={url}&delete_pages=yes&confirm=yes"),
    )
    .await;
    assert_eq!(forged.status(), 403);
    assert!(deleted.lock().unwrap().is_empty());

    // The question's own form deletes.
    let confirmed = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url={url}&delete_pages=yes&confirm=yes"),
    )
    .await;
    assert_eq!(confirmed.status(), 303);
    assert_eq!(
        *deleted.lock().unwrap(),
        [json!({ "url": "http://www.new.example/start", "delete_pages": true })]
    );
}

#[tokio::test]
async fn a_plain_removal_never_asks_the_crawler_to_delete_pages_even_when_confirm_is_sent() {
    let (crawler, deleted) = seeding_crawler(json!([{ "url": "http://x.example/" }]), 204).await;
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let token = csrf_field(section(&page, "dashboard-volunteered"));
    let removed = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url=http%3A%2F%2Fx.example%2F&confirm=yes"),
    )
    .await;
    assert_eq!(removed.status(), 303);
    assert_eq!(
        *deleted.lock().unwrap(),
        [json!({ "url": "http://x.example/" })]
    );
}

#[tokio::test]
async fn deleting_pages_of_a_site_without_a_domain_is_refused_on_the_question() {
    let (crawler, deleted) = seeding_crawler(json!([{ "url": "http://localhost/" }]), 204).await;
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let token = csrf_field(section(&page, "dashboard-volunteered"));
    let refused = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url=http%3A%2F%2Flocalhost%2F&delete_pages=yes"),
    )
    .await;
    assert_eq!(refused.status(), 400);
    assert!(deleted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_crawler_that_refuses_the_removal_shows_a_notice() {
    let (crawler, _) = seeding_crawler(json!([{ "url": "http://x.example/" }]), 500).await;
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let token = csrf_field(section(&page, "dashboard-volunteered"));
    let failed = post(
        &client,
        format!("{web}/maintainer/seeds/remove"),
        format!("csrf={token}&url=http%3A%2F%2Fx.example%2F"),
    )
    .await;
    assert_eq!(failed.status(), 502);
}

#[tokio::test]
async fn a_confirmed_page_deletion_that_found_no_seed_or_failed_at_the_index_is_not_shown_as_done()
{
    for (answer, wanted) in [
        (404, "no pages were deleted"),
        (502, "did not delete its pages"),
    ] {
        let (crawler, _) = seeding_crawler(json!([{ "url": "http://x.example/" }]), answer).await;
        let engine = spawn(engine(None)).await;
        let web =
            spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
        let response = log_in(&web, VISITOR, SECRET).await;
        let client = browser(&with_session(VISITOR, &response));
        let (_, page) = load(&client, format!("{web}/maintainer")).await;
        let token = csrf_field(section(&page, "dashboard-volunteered"));
        let url = "http%3A%2F%2Fx.example%2F";
        let shown = post(
            &client,
            format!("{web}/maintainer/seeds/remove"),
            format!("csrf={token}&url={url}&delete_pages=yes&confirm=yes"),
        )
        .await;
        assert_eq!(shown.status(), answer, "{answer}");
        let body = shown.text().await.unwrap();
        assert!(body.contains(wanted), "{answer}: {body}");
        // A plain removal of a seed already gone stays a success.
        let plain = post(
            &client,
            format!("{web}/maintainer/seeds/remove"),
            format!("csrf={token}&url={url}"),
        )
        .await;
        assert_eq!(plain.status(), if answer == 404 { 303 } else { 502 });
    }
}

#[tokio::test]
async fn without_volunteered_sites_the_panel_says_so_and_without_the_route_it_is_absent() {
    let (crawler, _) = seeding_crawler(json!([]), 204).await;
    let page = dashboard_with(&crawler).await;
    let panel = text(section(&page, "dashboard-volunteered"));
    assert!(panel.contains("Nobody has volunteered"), "{panel}");
    // A crawler without `/seeds` (the mock's plain `/status`) leaves the panel out.
    let older = dashboard_with(&self::crawler(crawl_status()).await).await;
    assert!(!older.contains("dashboard-volunteered"), "{older}");
}

#[tokio::test]
async fn more_volunteered_sites_than_the_row_cap_say_how_many_are_shown() {
    let many: Vec<Value> = (0..201)
        .map(|n| json!({ "url": format!("http://site{n}.example/"), "added": null }))
        .collect();
    let (crawler, _) = seeding_crawler(Value::Array(many), 204).await;
    let page = dashboard_with(&crawler).await;
    let panel = section(&page, "dashboard-volunteered");
    assert_eq!(panel.matches("Remove</button>").count(), 200, "{panel}");
    assert!(text(panel).contains("201 sites"), "{panel}");
    assert!(text(panel).contains("Showing 200 of 201"), "{panel}");

    let few = seeding_crawler(json!([{ "url": "http://x.example/" }]), 204).await;
    let page = dashboard_with(&few.0).await;
    assert!(!page.contains("Showing "), "{page}");
}

#[tokio::test]
async fn private_host_names_appear_nowhere_on_the_dashboard() {
    let web = start().await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let (_, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    let private = section(&page, "dashboard-private");
    assert!(
        texts(private, "li").contains(&"10 fetched".to_owned()),
        "{private}"
    );
    for host in PRIVATE_HOSTS {
        assert!(!page.contains(host), "{host} in {page}");
        let first_label = host.split('.').next().unwrap();
        assert!(!page.contains(first_label), "{first_label} in {page}");
    }
}

#[tokio::test]
async fn a_crawler_that_does_not_answer_still_yields_a_page_with_the_engines_sections() {
    // Accepts connections and never answers.
    let hung = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let crawler = format!("http://{}", hung.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = hung.accept().await {
            held.push(stream);
        }
    });
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let started = std::time::Instant::now();
    let (status, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(6));
    assert_eq!(status, 200);
    assert!(page.contains("The crawler did not answer."), "{page}");
    assert!(shows_release_of(&page, "transphobic"), "{page}");
    let useful = strings(&["engine", "release", "useful", "12"]);
    assert!(
        event_rows(&page).iter().any(|cells| cells[1..] == useful),
        "{page}"
    );
    assert!(page.contains("pages indexed"), "{page}");
}

#[tokio::test]
async fn an_engine_that_does_not_answer_still_yields_a_page_with_the_crawl() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let crawler = crawler(crawl_status()).await;
    let web = spawn(web::app(&web::Config::new(&gone, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let (status, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        page.contains("The engine's filters are unavailable."),
        "{page}"
    );
    assert!(
        page.contains("The engine's figures are unavailable."),
        "{page}"
    );
    assert!(page.contains("alpha.test"), "{page}");
    assert!(page.contains(">domain:beta.test<"), "{page}");
}

#[tokio::test]
async fn at_most_the_last_hundred_events_show_newest_first() {
    let now = now();
    // 80 engine events and 80 crawler events, interleaved; the newest is the crawler's at now-41.
    let engine_events = (0..80)
        .map(|i| event(now - 200 + 2 * i, "release", "slop", &format!("e{i}")))
        .collect();
    let mut status = crawl_status();
    status["events"] = (0..80)
        .map(|i| event(now - 199 + 2 * i, "page_blocked", "slop", &format!("c{i}")))
        .collect();
    let engine = spawn(engine(Some(engine_events))).await;
    let crawler = crawler(status).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let (_, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    let events = page.split("Last events").nth(1).unwrap();
    let subjects: Vec<&str> = events
        .split(r#"<td class="url">"#)
        .skip(1)
        .map(|cell| cell.split('<').next().unwrap())
        .collect();
    assert_eq!(subjects.len(), 100, "{subjects:?}");
    assert_eq!(&subjects[..3], ["c79", "e79", "c78"]);
    assert_eq!(subjects[99], "e30");
}

/// The dashboard as a logged-in maintainer sees it, against `crawler`.
async fn dashboard_with(crawler: &str) -> String {
    let engine = spawn(engine(None)).await;
    let web = spawn(web::app(&web::Config::new(&engine, crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let (status, page) = load(
        &browser(&with_session(VISITOR, &response)),
        format!("{web}/maintainer"),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    page
}

#[tokio::test]
async fn the_nodes_figures_warn_only_when_the_crawler_accepts_unverified_certificates() {
    // The normal case gets no badge.
    let verified = dashboard_with(&crawler(crawl_status()).await).await;
    let node = section(&verified, "dashboard-stats");
    assert!(!node.contains("tls-setting"), "{node}");
    assert!(!text(node).contains("certificates"), "{node}");

    let mut status = crawl_status();
    status["accept_unverified_tls"] = json!(true);
    let unverified = dashboard_with(&crawler(status).await).await;
    let node = text(section(&unverified, "dashboard-stats"));
    assert!(
        node.contains("the crawler accepts unverified TLS certificates"),
        "{node}"
    );
}

#[tokio::test]
async fn each_crawl_shows_its_pace_and_fetch_errors_and_the_public_recent_pages_show_newest_first()
{
    let now = now();
    let mut status = crawl_status();
    status["public"]["started_at"] = json!(now - 7_300);
    status["public"]["pages_per_minute"] = json!(42);
    status["public"]["bytes_fetched"] = json!(3 * 1_048_576 + 104_858);
    status["public"]["fetch_errors"] = json!({ "timeout": 3, "connect": 0, "tls": 2, "status": 0, "too_large": 0, "robots": 1, "other": 0 });
    status["public"]["recent"] = json!([
        // Minutes, with half a minute of slack for the web's later clock.
        { "url": "https://alpha.test/old", "title": "Old page", "at": now - 330 },
        { "url": "https://beta.test/new", "title": "New <b>page</b>", "at": now - 210 },
        { "url": "javascript:alert(1)", "title": "Sneaky", "at": now - 90 },
    ]);
    status["public"]["revisiting"] = json!(true);
    // Half a minute of slack, as the web's clock reads later.
    status["public"]["next_revisit_at"] = json!(now + 630);
    status["private"]["started_at"] = json!(now - 90);
    status["private"]["pages_per_minute"] = json!(5);
    // The crawler keeps none; a private page here must still never show.
    status["private"]["recent"] =
        json!([{ "url": "http://intranet.secret.example/x", "title": "Secret", "at": now }]);
    status["scan"] =
        json!({ "probed": 512, "open_ports": 7, "hosts_added": 3, "started_at": now - 120 });
    let page = dashboard_with(&crawler(status).await).await;

    let public = text(section(&page, "dashboard-public"));
    assert!(public.contains(" UTC, 2 h ago"), "{public}");
    assert!(public.contains("42 pages in the last minute"), "{public}");
    assert!(public.contains("3.1 MiB fetched"), "{public}");
    assert!(
        public.contains("revisiting next revisit in 10 min"),
        "{public}"
    );
    assert!(
        public.contains("Fetch errors: 3 timeout 2 TLS 1 robots"),
        "{public}"
    );
    assert!(
        public.contains(
            "Seed scan: 512 probed·7 open ports·3 hosts added·pass started 2 min ago·running"
        ),
        "{public}"
    );
    let private = text(section(&page, "dashboard-private"));
    assert!(private.contains("1 min ago"), "{private}");
    assert!(private.contains("5 pages in the last minute"), "{private}");
    assert!(private.contains("Fetch errors: none"), "{private}");
    assert!(!private.contains("revisiting"), "{private}");

    let recent = section(&page, "dashboard-recent");
    assert_eq!(
        texts(recent, "li"),
        [
            "Sneaky··1 min ago",
            "New &#60;b&#62;page&#60;/b&#62;·beta.test·3 min ago",
            "Old page·alpha.test·5 min ago",
        ]
    );
    // A crawled title is bidi-isolated from the host after it.
    assert!(
        recent.contains(r#"<bdi><a href="https://beta.test/new" rel="noreferrer">"#),
        "{recent}"
    );
    assert!(!recent.contains("javascript:"), "{recent}");
    assert!(!page.contains("Secret"), "{page}");
    // Between the crawls and the releases.
    let at = |name: &str| page.find(name).unwrap();
    assert!(at("dashboard-private") < at("dashboard-recent"));
    assert!(at("dashboard-recent") < at("dashboard-releases"));
}

#[tokio::test]
async fn without_the_new_figures_the_crawls_show_zero_pace_and_no_scan() {
    let page = dashboard_with(&crawler(crawl_status()).await).await;
    let public = text(section(&page, "dashboard-public"));
    assert!(!public.contains("started"), "{public}");
    assert!(
        public.contains("0 pages in the last minute· 0 B fetched"),
        "{public}"
    );
    assert!(!public.contains("Seed scan"), "{public}");
    assert!(page.contains("No page ingested yet."), "{page}");
}

/// A crawler answering `body` in 1 MiB chunks without a `Content-Length`. Blocking, on its own
/// thread, so it writes as fast as the web reads.
fn chunked_crawler(body: Vec<u8>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 8192];
            let _ = stream.read(&mut request);
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            // Write errors mean the web stopped reading.
            let _ = (|| {
                stream.write_all(head.as_bytes())?;
                for chunk in body.chunks(1 << 20) {
                    write!(stream, "{:x}\r\n", chunk.len())?;
                    stream.write_all(chunk)?;
                    stream.write_all(b"\r\n")?;
                }
                stream.write_all(b"0\r\n\r\n")
            })();
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_crawler_answer_over_16_mib_shows_the_did_not_answer_notice() {
    // Valid JSON the dashboard would show if it read it all: the padding is an unknown field.
    let mut status = crawl_status();
    status["padding"] = json!("x".repeat(16 * 1024 * 1024));
    let large = serde_json::to_vec(&status).unwrap();

    // With a Content-Length, and in chunks without one.
    let sized = spawn(Router::new().route(
        "/status",
        get(move || {
            let large = large.clone();
            async move { large }
        }),
    ))
    .await;
    let chunked = chunked_crawler(serde_json::to_vec(&status).unwrap());
    for crawler in [sized, chunked] {
        let page = dashboard_with(&crawler).await;
        assert!(page.contains("The crawler did not answer."), "{crawler}");
        assert!(shows_release_of(&page, "transphobic"), "{crawler}");
    }

    // The same server with an answer under the cap is read.
    let small = serde_json::to_vec(&crawl_status()).unwrap();
    let page = dashboard_with(&chunked_crawler(small)).await;
    assert!(page.contains("alpha.test"), "{page}");
}

#[tokio::test]
async fn crawl_totals_beyond_u32_saturate_instead_of_failing_the_page() {
    let mut status = crawl_status();
    status["public"]["hosts"]["alpha.test"]["fetched"] = json!(u32::MAX);
    status["public"]["hosts"]["beta.test"]["fetched"] = json!(u32::MAX);
    let page = dashboard_with(&crawler(status).await).await;
    let max = u32::MAX.to_string();
    assert_eq!(texts(totals_row(&page), "th")[1], max, "{page}");
    assert_eq!(texts(host_row(&page, "alpha.test"), "td")[1], max);
    assert_eq!(texts(host_row(&page, "beta.test"), "td")[1], max);
}

#[tokio::test]
async fn the_login_page_dashboard_login_and_logout_are_not_stored_by_any_cache() {
    let web = start().await;
    let no_store = |response: &reqwest::Response| {
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .map(|v| v.to_str().unwrap()),
            Some("no-store"),
            "{}",
            response.url()
        );
    };
    let client = browser(VISITOR);
    no_store(
        &client
            .get(format!("{web}/maintainer"))
            .send()
            .await
            .unwrap(),
    );
    let refused = log_in(&web, VISITOR, "wrong").await;
    assert_eq!(refused.status(), 403);
    no_store(&refused);
    let response = log_in(&web, VISITOR, SECRET).await;
    no_store(&response);

    let client = browser(&with_session(VISITOR, &response));
    let dashboard = client
        .get(format!("{web}/maintainer"))
        .send()
        .await
        .unwrap();
    no_store(&dashboard);
    let token = csrf_field(&dashboard.text().await.unwrap());
    let logout = post(
        &client,
        format!("{web}/maintainer/logout"),
        format!("csrf={token}"),
    )
    .await;
    assert_eq!(logout.status(), 303);
    no_store(&logout);
}

#[tokio::test]
async fn at_most_fifty_public_hosts_show_most_fetched_then_most_queued_and_the_totals_count_all() {
    let mut status = crawl_status();
    let hosts: serde_json::Map<String, Value> = (0..60)
        .map(|i| {
            let counts = json!({ "fetched": i, "ingested": 1, "blocked": 0, "queued": 0 });
            (format!("h{i:02}.test"), counts)
        })
        .collect();
    status["public"]["hosts"] = Value::Object(hosts);
    // A tie on fetched goes to the host with more queued.
    status["public"]["hosts"]["h58.test"] =
        json!({ "fetched": 59, "ingested": 1, "blocked": 0, "queued": 1 });
    status["public"]["hosts"]["h59.test"] =
        json!({ "fetched": 59, "ingested": 1, "blocked": 0, "queued": 5 });
    let page = dashboard_with(&crawler(status).await).await;

    let public = section(&page, "dashboard-public");
    let shown: Vec<&str> = public
        .split(r#"<td class="url">"#)
        .skip(1)
        .map(|cell| cell.split('<').next().unwrap())
        .collect();
    assert_eq!(shown.len(), 50, "{shown:?}");
    assert_eq!(&shown[..3], ["h59.test", "h58.test", "h57.test"]);
    assert_eq!(shown[49], "h10.test");
    assert!(!public.contains("h09.test"), "{public}");
    assert!(public.contains("and 10 more hosts"), "{public}");
    // The phone layout stacks the cells under their own labels and drops the column heads.
    assert!(public.contains(r#"class="column-heads""#), "{public}");
    assert!(public.contains(r#"data-label="Queued""#), "{public}");
    // Totals over all 60: fetched 0..=57 plus 59 and 59; ingested one each.
    let fetched: u32 = (0..58).sum::<u32>() + 59 + 59;
    let totals = texts(totals_row(&page), "th");
    assert_eq!(
        totals[..3],
        strings(&["60 hosts", &fetched.to_string(), "60"])
    );
}

/// What the fake filters service received: method and path, the bearer token, the JSON body.
type FiltersCalls = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;

/// A filters service's maintainer port as 2.14's protocol (the web lane's log) describes it.
async fn filters_service() -> (String, FiltersCalls) {
    use axum::{extract::Path, http::HeaderMap, http::StatusCode, response::IntoResponse};
    let calls = FiltersCalls::default();
    let bearer = |headers: &HeaderMap| {
        headers
            .get("authorization")
            .map_or(String::new(), |value| value.to_str().unwrap().to_owned())
    };
    let (all, create, change, edit) = (calls.clone(), calls.clone(), calls.clone(), calls.clone());
    let router = Router::new()
        .route(
            "/community/revoked-pins",
            get(|| async { Json(json!(["REVOKEDPEERKEY"])) }),
        )
        .route(
            "/filters/all",
            get(move |headers: HeaderMap| async move {
                all.lock()
                    .unwrap()
                    .push(("GET /filters/all".into(), bearer(&headers), Value::Null));
                Json(json!([
                    { "name": "slop", "use": "block", "title": "Slop", "tone": "grey",
                      "state": "active", "version": 7 },
                    { "name": "cats", "use": "label", "title": "Cat <pictures>", "tone": "blue",
                      "description": "Pages with cats.", "criteria": "Cats & kittens.",
                      "state": "active", "version": 12, "pending_review": 3 },
                    { "name": "old", "use": "label", "title": "Old label", "tone": "neon",
                      "state": "retired", "version": 4 },
                    { "name": "fresh", "use": "label", "state": "active" },
                ]))
            }),
        )
        .route(
            "/filters",
            axum::routing::post(
                move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    create.lock().unwrap().push((
                        "POST /filters".into(),
                        bearer(&headers),
                        body.clone(),
                    ));
                    if body["name"] == "taken" {
                        return (StatusCode::CONFLICT, "name in use").into_response();
                    }
                    StatusCode::CREATED.into_response()
                },
            ),
        )
        .route(
            "/filters/{filter}/{action}",
            axum::routing::post(
                move |headers: HeaderMap, Path((filter, action)): Path<(String, String)>| async move {
                    change.lock().unwrap().push((
                        format!("POST /filters/{filter}/{action}"),
                        bearer(&headers),
                        Value::Null,
                    ));
                    StatusCode::NO_CONTENT
                },
            )
            .put(
                move |headers: HeaderMap,
                      Path((filter, action)): Path<(String, String)>,
                      Json(body): Json<Value>| async move {
                    edit.lock().unwrap().push((
                        format!("PUT /filters/{filter}/{action}"),
                        bearer(&headers),
                        body.clone(),
                    ));
                    if body["tone"] == "pink" {
                        return (StatusCode::BAD_REQUEST, "tone must be one of …").into_response();
                    }
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        );
    (spawn(router).await, calls)
}

/// A web with the dashboard and the filters service, and a logged-in browser's cookies.
async fn web_with_filters(filters: Option<&str>) -> (String, String) {
    let engine = spawn(engine(None)).await;
    let crawler = crawler(crawl_status()).await;
    let web = spawn(
        web::app(
            &web::Config {
                filters_maintainer_url: filters.map(str::to_owned),
                ..web::Config::new(&engine, &crawler)
            },
            Some(SECRET),
        )
        .unwrap(),
    )
    .await;
    let cookies = with_session(VISITOR, &log_in(&web, VISITOR, SECRET).await);
    (web, cookies)
}

#[tokio::test]
async fn the_labels_panel_lists_the_hosted_labels_with_retire_or_reopen_and_blocks_read_only() {
    let (filters, calls) = filters_service().await;
    let (web, cookies) = web_with_filters(Some(&filters)).await;
    let (_, page) = load(&browser(&cookies), format!("{web}/maintainer")).await;
    let panel = section(&page, "dashboard-labels");
    assert_eq!(
        texts(panel, "li"),
        [
            "cats·Cat &#60;pictures&#62;·label·v12·3 votes to review Edit Retire",
            "old·Old label·label·v4·retired Edit Reopen",
            "fresh·fresh·label·no release yet Edit Retire",
            "slop·Slop·block·v7 Edit",
        ]
    );
    for name in ["cats", "old", "fresh", "slop"] {
        assert!(
            panel.contains(&format!(r#"href="/maintainer/labels/{name}/edit""#)),
            "{name}: {panel}"
        );
    }
    // A pinned node the root revoked is named above everything, with the setting to change.
    let pin = page
        .split(r#"<p class="notification is-danger revoked-pin">"#)
        .nth(1)
        .unwrap_or_else(|| panic!("no revoked pin in {page}"));
    let pin = text(pin.split("</p>").next().unwrap());
    assert!(
        pin.starts_with("The community root revoked node REVOKEDPEERKEY,"),
        "{pin}"
    );
    assert!(pin.contains("filters service's MYRIAD_PEERS"), "{pin}");
    assert!(page.find("revoked-pin").unwrap() < page.find("dashboard-stats").unwrap());
    assert!(
        panel.contains(r#"<span class="tag is-info badge filter-label">cats</span>"#),
        "{panel}"
    );
    // A tone outside the fixed set is grey.
    assert!(
        panel.contains(r#"<span class="tag badge filter-label">old</span>"#),
        "{panel}"
    );
    assert!(panel.contains("Block filters are configuration"), "{panel}");
    let forms: Vec<&str> = panel.split("<form ").skip(1).collect();
    assert_eq!(forms.len(), 3, "{panel}");
    assert!(forms[0].contains(r#"action="/maintainer/labels/cats/retire""#));
    assert!(forms[1].contains(r#"action="/maintainer/labels/old/reopen""#));
    assert!(
        panel.contains(r#"href="/maintainer/labels/new""#),
        "{panel}"
    );
    // Between the releases and the events; asked with the maintainer secret.
    let at = |name: &str| page.find(name).unwrap();
    assert!(at("dashboard-releases") < at("dashboard-labels"));
    assert!(at("dashboard-labels") < at("dashboard-events"));
    assert_eq!(
        calls.lock().unwrap()[0],
        (
            "GET /filters/all".to_owned(),
            format!("Bearer {SECRET}"),
            Value::Null
        )
    );
}

#[tokio::test]
async fn retire_reopen_and_a_new_label_go_to_the_filters_service_with_the_secret() {
    let (filters, calls) = filters_service().await;
    let (web, cookies) = web_with_filters(Some(&filters)).await;
    let client = browser(&cookies);
    let (_, page) = load(&client, format!("{web}/maintainer")).await;
    let token = section(&page, "dashboard-labels")
        .split(r#"name="csrf" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    for (path, expected) in [
        ("cats/retire", "POST /filters/cats/retire"),
        ("old/reopen", "POST /filters/old/reopen"),
    ] {
        let response = post(
            &client,
            format!("{web}/maintainer/labels/{path}"),
            format!("csrf={token}"),
        )
        .await;
        assert_eq!(response.status(), 303, "{path}");
        assert_eq!(response.headers()["location"], "/maintainer");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let last = calls.lock().unwrap().last().unwrap().clone();
        assert_eq!(
            (last.0.as_str(), last.1.as_str()),
            (expected, format!("Bearer {SECRET}").as_str())
        );
    }

    // The form page, then the label.
    let (status, form_page) = load(&client, format!("{web}/maintainer/labels/new")).await;
    assert_eq!(status, 200);
    assert!(!form_page.contains("http-equiv=\"refresh\""), "{form_page}");
    for tone in common::TONES {
        assert!(
            form_page.contains(&format!(r#"<option value="{tone}">"#)),
            "{tone}"
        );
    }
    let form_token = csrf_field(&form_page);
    let body = format!(
        "csrf={form_token}&name=dogs&title=Dog+%3Cpictures%3E&description=Dogs.&criteria=&tone=green"
    );
    let response = post(&client, format!("{web}/maintainer/labels"), body).await;
    assert_eq!(response.status(), 303);
    let last = calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        last,
        (
            "POST /filters".to_owned(),
            format!("Bearer {SECRET}"),
            json!({ "name": "dogs", "use": "label", "title": "Dog <pictures>", "description": "Dogs.", "tone": "green" })
        )
    );

    // A refusal shows the service's reason.
    let body = format!("csrf={form_token}&name=taken&title=T&description=D&tone=red");
    let response = post(&client, format!("{web}/maintainer/labels"), body).await;
    assert_eq!(response.status(), 409);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("The filters service refused: name in use")
    );

    // Without the form's token, nothing is sent; an unknown action is no route of the service.
    let before = calls.lock().unwrap().len();
    let response = post(
        &client,
        format!("{web}/maintainer/labels/cats/retire"),
        "csrf=wrong".to_owned(),
    )
    .await;
    assert_eq!(response.status(), 403);
    let response = post(
        &client,
        format!("{web}/maintainer/labels/cats/delete"),
        format!("csrf={token}"),
    )
    .await;
    assert_eq!(response.status(), 404);
    assert_eq!(calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn a_filters_description_is_edited_in_a_filled_form_and_sent_to_the_filters_service() {
    let (filters, calls) = filters_service().await;
    let (web, cookies) = web_with_filters(Some(&filters)).await;
    let client = browser(&cookies);
    let (status, form) = load(&client, format!("{web}/maintainer/labels/cats/edit")).await;
    assert_eq!(status, 200, "{form}");
    assert!(!form.contains("http-equiv=\"refresh\""), "{form}");
    assert!(
        form.contains(r#"<form method="post" action="/maintainer/labels/cats/edit""#),
        "{form}"
    );
    assert!(!form.contains(r#"name="name""#), "the name stays: {form}");
    assert!(
        form.contains(r#"name="title" value="Cat &#60;pictures&#62;""#),
        "{form}"
    );
    assert!(form.contains(">Pages with cats.</textarea>"), "{form}");
    assert!(form.contains(">Cats &#38; kittens.</textarea>"), "{form}");
    assert!(
        form.contains(r#"<option value="blue" selected>blue</option>"#),
        "{form}"
    );
    let token = csrf_field(&form);
    let body =
        format!("csrf={token}&title=Cats&description=Cat+pages.&criteria=+Whiskers.+&tone=purple");
    let response = post(&client, format!("{web}/maintainer/labels/cats/edit"), body).await;
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["location"], "/maintainer");
    let last = calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        last,
        (
            "PUT /filters/cats/meta".to_owned(),
            format!("Bearer {SECRET}"),
            json!({ "title": "Cats", "description": "Cat pages.", "criteria": "Whiskers.", "tone": "purple" })
        )
    );
    // A block filter's form too; a refusal shows the reason; an unknown filter is 404.
    let (status, _) = load(&client, format!("{web}/maintainer/labels/slop/edit")).await;
    assert_eq!(status, 200);
    let body = format!("csrf={token}&title=Cats&description=D&tone=pink");
    let response = post(&client, format!("{web}/maintainer/labels/cats/edit"), body).await;
    assert_eq!(response.status(), 400);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("The filters service refused: tone must be one of")
    );
    let (status, _) = load(&client, format!("{web}/maintainer/labels/nosuch/edit")).await;
    assert_eq!(status, 404);
    // Without a session the form is not shown and nothing is sent.
    let before = calls.lock().unwrap().len();
    let anonymous = browser(VISITOR);
    let response = anonymous
        .get(format!("{web}/maintainer/labels/cats/edit"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let response = post(
        &anonymous,
        format!("{web}/maintainer/labels/cats/edit"),
        format!("csrf={token}&title=x"),
    )
    .await;
    assert_eq!(response.status(), 303);
    assert_eq!(calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn without_a_session_no_label_request_reaches_the_filters_service() {
    let (filters, calls) = filters_service().await;
    let (web, cookies) = web_with_filters(Some(&filters)).await;
    let (_, page) = load(&browser(&cookies), format!("{web}/maintainer")).await;
    let token = section(&page, "dashboard-labels")
        .split(r#"name="csrf" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let before = calls.lock().unwrap().len();
    // The visitor cookie alone, the token valid for it, but no session.
    let anonymous = browser(VISITOR);
    for path in ["labels/cats/retire", "labels"] {
        let response = post(
            &anonymous,
            format!("{web}/maintainer/{path}"),
            format!("csrf={token}&name=x"),
        )
        .await;
        assert_eq!(response.status(), 303, "{path}");
        assert_eq!(response.headers()["location"], "/maintainer");
    }
    let (status, _) = load(&anonymous, format!("{web}/maintainer/labels/new")).await;
    assert_eq!(status, 303);
    assert_eq!(calls.lock().unwrap().len(), before);
}

#[tokio::test]
async fn without_a_filters_service_the_panel_is_read_only_and_says_so() {
    let (web, cookies) = web_with_filters(None).await;
    let (_, page) = load(&browser(&cookies), format!("{web}/maintainer")).await;
    let panel = text(section(&page, "dashboard-labels"));
    assert!(
        panel.contains("MYRIAD_FILTERS_MAINTAINER_URL is not set"),
        "{panel}"
    );
    assert!(panel.contains("read-only"), "{panel}");
    assert!(
        !section(&page, "dashboard-labels").contains("<form"),
        "{panel}"
    );
    assert!(!panel.contains("New label"), "{panel}");

    // A filters service that does not answer: a warning, the rest of the page stands.
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let (web, cookies) = web_with_filters(Some(&gone)).await;
    let (status, page) = load(&browser(&cookies), format!("{web}/maintainer")).await;
    assert_eq!(status, 200);
    assert!(
        text(section(&page, "dashboard-labels")).contains("The filters service did not answer.")
    );
    assert!(page.contains("alpha.test"), "{page}");
}

/// The dashboard against an engine that answers `community/status` with `status`, or 404 for `None`.
async fn dashboard_with_community_status(status: Option<Value>) -> String {
    let router = match status {
        Some(status) => engine(None).route(
            "/community/status",
            get(move || async move { Json(status) }),
        ),
        None => engine(None),
    };
    let engine = spawn(router).await;
    let crawler = crawler(crawl_status()).await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (status, page) = load(&client, format!("{web}/maintainer")).await;
    assert_eq!(status, 200);
    page
}

#[tokio::test]
async fn unverified_revocation_answers_show_above_zero_and_stay_hidden_at_zero_or_on_404() {
    let page = dashboard_with_community_status(Some(
        json!({ "unverified_revocation_answers": 3, "unverified_revocation_last": 1_700_000_000 }),
    ))
    .await;
    let start = page.find("forged-revocations").expect("the warning");
    let shown = text(&page[start..start + page[start..].find("</p>").unwrap()]);
    assert!(
        shown.contains("3 unverified revocation answers, last "),
        "{shown}"
    );
    assert_eq!(shown.matches("UTC").count(), 1, "{shown}");

    let page =
        dashboard_with_community_status(Some(json!({ "unverified_revocation_answers": 0 }))).await;
    assert!(!page.contains("forged-revocations"), "{page}");
    let page = dashboard_with_community_status(None).await;
    assert!(!page.contains("forged-revocations"), "{page}");
}

#[tokio::test]
async fn the_node_certificate_and_a_failed_renewal_show_when_set_and_hide_otherwise() {
    let page = dashboard_with_community_status(Some(json!({
        "certificate_expires": 20_000,
        "renewal_due": 19_994,
        "renewal_failed_last": 1_700_000_000,
    })))
    .await;
    let start = page.find("node-certificate").expect("the certificate");
    let shown = text(&page[start..start + page[start..].find("</p>").unwrap()]);
    assert!(
        shown.contains("Node certificate valid until 2024-10-04, renewal from 2024-09-28"),
        "{shown}"
    );
    let start = page.find("renewal-failed").expect("the warning");
    let shown = text(&page[start..start + page[start..].find("</p>").unwrap()]);
    assert!(
        shown.contains("Last renewal failed at 2023-11-14 22:13 UTC"),
        "{shown}"
    );

    for status in [Some(json!({})), None] {
        let page = dashboard_with_community_status(status).await;
        assert!(!page.contains("node-certificate"), "{page}");
        assert!(!page.contains("renewal-failed"), "{page}");
    }
}

#[tokio::test]
async fn revoked_nodes_still_polling_are_listed_and_hidden_when_empty_or_on_404() {
    let page = dashboard_with_community_status(Some(json!({
        "revoked_still_polling": [
            { "fingerprint": "abcd1234", "count": 3, "last": 1_700_000_000 },
            { "fingerprint": "ffff0000", "count": 1, "last": 1_700_000_100 },
        ]
    })))
    .await;
    let start = page.find("revoked-polling").expect("the list");
    let shown = text(&page[start..start + page[start..].find("</section>").unwrap()]);
    assert!(shown.contains("Revoked nodes still polling: 2"), "{shown}");
    assert!(shown.contains("abcd1234: 3 answers, last "), "{shown}");
    assert!(shown.contains("ffff0000: 1 answers, last "), "{shown}");
    assert!(shown.contains(" UTC"), "{shown}");

    let page = dashboard_with_community_status(Some(json!({}))).await;
    assert!(!page.contains("revoked-polling"), "{page}");
    let page = dashboard_with_community_status(None).await;
    assert!(!page.contains("revoked-polling"), "{page}");
}

/// The dashboard against an engine reporting the index's free bytes and a crawler its own, with
/// the warning threshold `warn_bytes`.
async fn dashboard_with_free_space(warn_bytes: u64, index: Option<u64>, crawler: u64) -> String {
    let engine = spawn(Router::new().route(
        "/stats",
        get(move || async move { Json(json!({ "pages": 5, "index_free_bytes": index })) }),
    ))
    .await;
    let crawler = self::crawler(json!({
        "public": { "finished": true, "hosts": {} },
        "private": { "finished": true, "hosts": {} },
        "disk_free_bytes": crawler,
    }))
    .await;
    let config = web::Config {
        disk_warn_bytes: warn_bytes,
        ..web::Config::new(&engine, &crawler)
    };
    let web = spawn(web::app(&config, Some(SECRET)).unwrap()).await;
    let response = log_in(&web, VISITOR, SECRET).await;
    let client = browser(&with_session(VISITOR, &response));
    let (status, page) = load(&client, format!("{web}/maintainer")).await;
    assert_eq!(status, 200);
    page
}

#[tokio::test]
async fn the_dashboard_warns_of_a_service_below_the_free_space_threshold() {
    const GIB: u64 = 1_073_741_824;
    // Above the threshold: the figures, no warning.
    let page = dashboard_with_free_space(GIB, Some(3 * GIB), 5 * GIB).await;
    assert!(!page.contains("disk-warning"), "{page}");
    let start = page.find("disk-free").expect("the figures");
    let shown = text(&page[start..start + page[start..].find("</p>").unwrap()]);
    assert!(
        shown.contains("Free disk space: index 3.0 GiB; crawler 5.0 GiB"),
        "{shown}"
    );

    // The index below it: the warning names it only.
    let page = dashboard_with_free_space(4 * GIB, Some(3 * GIB), 5 * GIB).await;
    let start = page.find("disk-warning").expect("the warning");
    let shown = text(&page[start..start + page[start..].find("</p>").unwrap()]);
    assert!(
        shown.contains("Disk space is running low (index 3.0 GiB)"),
        "{shown}"
    );

    // A huge threshold: both; 0 turns the warning off; an unreported figure is left out.
    let page = dashboard_with_free_space(u64::MAX, Some(3 * GIB), 5 * GIB).await;
    assert!(page.contains("index 3.0 GiB, crawler 5.0 GiB"), "{page}");
    let page = dashboard_with_free_space(0, Some(1), 1).await;
    assert!(!page.contains("disk-warning"), "{page}");
    let page = dashboard_with_free_space(u64::MAX, None, 5 * GIB).await;
    assert!(
        page.contains("Disk space is running low (crawler 5.0 GiB)"),
        "{page}"
    );
}
