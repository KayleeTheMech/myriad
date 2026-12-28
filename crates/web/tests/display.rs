//! The public display page (D0088) against a fake crawler and a fake engine on
//! 127.0.0.1:0: what it shows, what it never shows, and the 2 s cache of `/display/data`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Json, Router, routing::get};
use common::test_support::serve as spawn;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const PRIVATE_HOST: &str = "intranet.secret.example";
const PRIVATE_TITLE: &str = "Payroll of the secret intranet";

/// An address nothing listens on.
async fn gone() -> String {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    url
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A public crawl with two hosts, a refused one and three recent pages, a private crawl with a
/// host, a recent page and refusals, and a block event.
fn crawl_status() -> Value {
    let now = now();
    json!({
        "public": {
            "finished": false,
            "hosts": {
                "alpha.test": { "fetched": 11, "ingested": 9, "blocked": 2, "queued": 4 },
                "beta.test": { "fetched": 7, "ingested": 6, "blocked": 0, "queued": 13 },
                // A public link to a private address: fetched once, refused, nothing indexed.
                "refused.test": { "fetched": 1, "ingested": 0, "blocked": 0, "queued": 0 },
            },
            "refused": { "private": 1, "not_allowed": 2, "denied": 3 },
            "pages_per_minute": 37,
            "revisiting": true,
            "next_revisit_at": now + 1_830,
            "recent": [
                { "url": "https://alpha.test/one", "title": "First <page>", "at": now - 60 },
                { "url": "https://beta.test/two", "title": "Second page", "at": now - 30 },
                { "url": "https://alpha.test/three", "title": "", "at": now - 5 },
            ],
        },
        "private": {
            "finished": false,
            "hosts": { PRIVATE_HOST: { "fetched": 5, "ingested": 4, "blocked": 0, "queued": 2 } },
            "refused": { "private": 0, "not_allowed": 9, "denied": 0 },
            "recent": [{ "url": format!("http://{PRIVATE_HOST}/pay"), "title": PRIVATE_TITLE, "at": now }],
        },
        "events": [{ "at": now - 10, "kind": "page_blocked", "filter": "slop", "subject": "https://alpha.test/spam" }],
        "scan": { "probed": 512, "open_ports": 7, "hosts_added": 3 },
    })
}

/// A crawler answering `crawl_status`, counting its polls.
async fn crawler(polls: Arc<AtomicUsize>) -> String {
    spawn(Router::new().route(
        "/status",
        get(move || async move {
            polls.fetch_add(1, Ordering::SeqCst);
            Json(crawl_status())
        }),
    ))
    .await
}

async fn engine() -> String {
    let peers = json!([
        { "url": "http://engine-2:29174", "trust": "high", "weight": 1.0, "last_outcome": "answered", "last_outcome_at": now() },
        { "url": "http://engine-3:29174", "trust": "low", "weight": 0.5, "suspended_until": now() + 600, "last_outcome": "timeout" },
        { "url": "http://engine-4:29174", "trust": "low", "weight": 0.5 },
    ]);
    spawn(
        Router::new()
            .route(
                "/stats",
                get(|| async {
                    Json(json!({ "pages": 26_400, "high_trust_peers": 1, "low_trust_peers": 2, "filters": 3 }))
                }),
            )
            .route("/peers", get(move || async move { Json(peers) })),
    )
    .await
}

/// A web that shows peers to everyone (`MYRIAD_PEERS_SHOWN_TO = everyone`, as on congress nodes)
/// and page titles (`MYRIAD_DISPLAY_TITLES = titles`).
async fn web(engine: &str, crawler: &str) -> String {
    let config = web::Config {
        peers_public: true,
        display_titles: true,
        ..web::Config::new(engine, crawler)
    };
    spawn(web::app(&config, None).unwrap()).await
}

async fn get_text(url: String) -> (u16, String) {
    let response = reqwest::get(url).await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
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

/// The texts of the `<li>` of the `[data-block=name]` list.
fn block(page: &str, name: &str) -> Vec<String> {
    let start = page
        .find(&format!(r#"data-block="{name}""#))
        .unwrap_or_else(|| panic!("no block {name} in {page}"));
    let rest = &page[start..];
    let list = &rest[..rest.find("</ul>").unwrap()];
    list.split("<li")
        .skip(1)
        .map(|item| text(&format!("<li{}", item.split("</li>").next().unwrap())))
        .collect()
}

#[tokio::test]
async fn the_page_shows_the_figures_the_public_crawl_its_recent_pages_and_the_peers() {
    let web = web(&engine().await, &crawler(Arc::default()).await).await;
    let (status, page) = get_text(format!("{web}/display")).await;
    assert_eq!(status, 200, "{page}");

    assert_eq!(
        block(&page, "stats"),
        [
            "26.4K pages indexed",
            "1 high-trust peer",
            "2 low-trust peers",
            "3 filters"
        ]
    );
    assert!(
        page.contains(r#"data-field="state">revisiting</span>"#),
        "{page}"
    );
    assert_eq!(
        block(&page, "crawl"),
        [
            "2 hosts",
            "18 pages fetched",
            "15 pages added by this crawl",
            "17 queued",
        ]
    );
    // Newest first; an empty title shows the URL; titles escaped.
    assert_eq!(
        block(&page, "recent"),
        [
            "https://alpha.test/three·alpha.test",
            "Second page·beta.test",
            "First &#60;page&#62;·alpha.test",
        ]
    );
    assert_eq!(
        block(&page, "peers"),
        [
            "http://engine-2:29174 high trust: answered",
            "http://engine-3:29174 low trust: suspended",
            "http://engine-4:29174 low trust: not asked yet",
        ]
    );
    // The live view and the no-script reload.
    assert!(
        page.contains(r#"<script type="module" src="/static/js/display.js"></script>"#),
        "{page}"
    );
    assert!(
        page.contains(r#"<noscript><meta http-equiv="refresh" content="30"></noscript>"#),
        "{page}"
    );
    assert!(!page.contains("<form"), "{page}");
}

#[tokio::test]
async fn nothing_of_the_private_crawl_refusals_or_events_reaches_page_or_data() {
    let web = web(&engine().await, &crawler(Arc::default()).await).await;
    let (_, page) = get_text(format!("{web}/display")).await;
    let (_, data) = get_text(format!("{web}/display/data")).await;
    for body in [&page, &data] {
        for secret in [
            PRIVATE_HOST,
            PRIVATE_TITLE,
            "spam",
            "page_blocked",
            "not_allowed",
            "denied",
            "refused",
        ] {
            assert!(!body.contains(secret), "{secret} in {body}");
        }
    }
}

#[tokio::test]
async fn the_data_route_carries_what_the_page_shows_as_text() {
    let web = web(&engine().await, &crawler(Arc::default()).await).await;
    let response = reqwest::get(format!("{web}/display/data")).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "application/json");
    let data: Value = response.json().await.unwrap();
    assert_eq!(
        data["stats"][0],
        json!({ "value": "26.4K", "label": "pages indexed", "icon": "database" })
    );
    assert_eq!(
        data["crawl"],
        json!({
            "state": "revisiting", "hosts": "2", "hosts_label": "hosts", "fetched": "18",
            "ingested": "15", "queued": "17",
        })
    );
    assert_eq!(
        data["recent"][1],
        json!({ "title": "Second page", "host": "beta.test" })
    );
    assert_eq!(
        data["peers"][1],
        json!({ "url": "http://engine-3:29174", "trust": "low", "state": "suspended" })
    );
}

#[tokio::test]
async fn a_service_that_does_not_answer_leaves_its_blocks_empty() {
    let gone = gone().await;
    // Without the engine: no figures, no peers; the crawl shows.
    let web_a = web(&gone, &crawler(Arc::default()).await).await;
    let (status, page) = get_text(format!("{web_a}/display")).await;
    assert_eq!(status, 200, "{page}");
    assert!(block(&page, "stats").is_empty(), "{page}");
    assert!(block(&page, "peers").is_empty(), "{page}");
    assert_eq!(block(&page, "crawl").len(), 4, "{page}");
    let (_, data) = get_text(format!("{web_a}/display/data")).await;
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["stats"], Value::Null);
    assert_eq!(data["peers"], Value::Null);

    // Without the crawler: no crawl, no recent pages; the figures and peers show.
    let web_b = web(&engine().await, &gone).await;
    let (status, page) = get_text(format!("{web_b}/display")).await;
    assert_eq!(status, 200, "{page}");
    assert!(block(&page, "crawl").is_empty(), "{page}");
    assert!(block(&page, "recent").is_empty(), "{page}");
    assert!(page.contains(r#"data-field="state"></span>"#), "{page}");
    assert_eq!(block(&page, "peers").len(), 3, "{page}");

    // Neither.
    let web_c = web(&gone, &gone).await;
    let (status, data) = get_text(format!("{web_c}/display/data")).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap(),
        json!({ "stats": null, "crawl": null, "recent": [], "peers": null, "peer_summary": null })
    );
}

#[tokio::test]
async fn by_default_the_kiosk_counts_the_peers_without_naming_them() {
    let (engine, crawler) = (engine().await, crawler(Arc::default()).await);
    let restricted = spawn(web::app(&web::Config::new(&engine, &crawler), None).unwrap()).await;
    let response = reqwest::get(format!("{restricted}/display")).await.unwrap();
    assert!(response.headers().get("cache-control").is_none());
    let page = response.text().await.unwrap();
    assert_eq!(block(&page, "peers"), ["3 peers, 1 answering"]);
    let (_, data) = get_text(format!("{restricted}/display/data")).await;
    for body in [&page, &data] {
        for hidden in [
            "engine-2",
            "engine-3",
            "engine-4",
            "high trust",
            "low trust",
        ] {
            assert!(!body.contains(hidden), "{hidden} in {body}");
        }
    }
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["peers"], Value::Null);
    assert_eq!(data["peer_summary"], "3 peers, 1 answering");
    // Counts in the strip stay for everyone.
    assert!(block(&page, "stats").contains(&"2 low-trust peers".to_owned()));

    // Shown to everyone, the addresses come with the counts.
    let public = web(&engine, &crawler).await;
    let (_, data) = get_text(format!("{public}/display/data")).await;
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["peers"][0]["url"], "http://engine-2:29174");
    assert_eq!(data["peer_summary"], "3 peers, 1 answering");
}

#[tokio::test]
async fn a_lone_node_has_no_peers_box() {
    let engine = spawn(
        Router::new()
            .route("/stats", get(|| async { Json(json!({ "pages": 5, "high_trust_peers": 0, "low_trust_peers": 0, "filters": 0 })) }))
            .route("/peers", get(|| async { Json(json!([])) })),
    )
    .await;
    let web = web(&engine, &crawler(Arc::default()).await).await;
    let (_, page) = get_text(format!("{web}/display")).await;
    assert!(!page.contains(r#"data-block="peers""#), "{page}");
    assert!(!page.contains("is-two-thirds"), "{page}");
    assert_eq!(block(&page, "stats"), ["5 pages indexed", "0 filters"]);
}

#[tokio::test]
async fn a_finished_crawl_of_one_host_reads_one_host_and_shows_no_pace() {
    let mut status = crawl_status();
    status["public"]["finished"] = json!(true);
    status["public"]["revisiting"] = json!(false);
    status["public"]["hosts"]
        .as_object_mut()
        .unwrap()
        .remove("beta.test");
    status["public"]["hosts"]["alpha.test"]["queued"] = json!(0);
    let crawler =
        spawn(Router::new().route("/status", get(move || async move { Json(status) }))).await;
    let web = web(&engine().await, &crawler).await;
    let (_, page) = get_text(format!("{web}/display")).await;
    assert!(
        page.contains(r#"data-field="state">finished</span>"#),
        "{page}"
    );
    assert_eq!(
        block(&page, "crawl"),
        [
            "1 host",
            "11 pages fetched",
            "9 pages added by this crawl",
            "0 queued"
        ]
    );
    let (_, data) = get_text(format!("{web}/display/data")).await;
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["crawl"]["hosts_label"], "host");
    for gone in ["pages_per_minute", "next_revisit", "hosts_found"] {
        assert_eq!(data["crawl"][gone], Value::Null, "{gone}");
    }
}

#[tokio::test]
async fn many_visitors_within_two_seconds_cost_one_poll() {
    let polls = Arc::new(AtomicUsize::new(0));
    let web = web(&engine().await, &crawler(polls.clone()).await).await;
    let visits = (0..20).map(|i| {
        let path = if i % 2 == 0 {
            "display"
        } else {
            "display/data"
        };
        reqwest::get(format!("{web}/{path}"))
    });
    for response in futures_join(visits).await {
        assert_eq!(response.unwrap().status(), 200);
    }
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    get_text(format!("{web}/display/data")).await;
    assert_eq!(polls.load(Ordering::SeqCst), 2);
}

/// Runs the requests at once, on their own tasks.
async fn futures_join<F>(requests: impl Iterator<Item = F>) -> Vec<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let tasks: Vec<_> = requests.map(tokio::spawn).collect();
    let mut out = Vec::new();
    for task in tasks {
        out.push(task.await.unwrap());
    }
    out
}

#[tokio::test]
async fn the_script_is_served_as_javascript() {
    let web = web(&gone().await, &gone().await).await;
    let response = reqwest::get(format!("{web}/static/js/display.js"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    let script = response.text().await.unwrap();
    assert!(script.contains("/display/data"), "{script}");
    assert!(!script.contains("innerHTML"), "{script}");
}

#[tokio::test]
async fn by_default_just_indexed_shows_each_host_once_and_no_page_title() {
    let (engine, crawler) = (engine().await, crawler(Arc::default()).await);
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), None).unwrap()).await;
    let (_, page) = get_text(format!("{web}/display")).await;
    // Newest first, alpha.test twice in the crawl but once here.
    assert_eq!(block(&page, "recent"), ["alpha.test", "beta.test"]);
    let (_, data) = get_text(format!("{web}/display/data")).await;
    for body in [&page, &data] {
        for title in ["First", "Second page", "alpha.test/three"] {
            assert!(!body.contains(title), "{title} in {body}");
        }
    }
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(
        data["recent"],
        json!([{ "host": "alpha.test" }, { "host": "beta.test" }])
    );
}

#[tokio::test]
async fn the_titles_mode_shows_the_titles_cut_to_the_newest_eight() {
    let mut status = crawl_status();
    status["public"]["recent"] = (0..12)
        .map(|i| json!({ "url": format!("https://h{i}.test/"), "title": format!("Title {i}"), "at": now() - 100 + i }))
        .collect();
    let crawler =
        spawn(Router::new().route("/status", get(move || async move { Json(status) }))).await;
    let web = web(&engine().await, &crawler).await;
    let (_, page) = get_text(format!("{web}/display")).await;
    let rows = block(&page, "recent");
    assert_eq!(rows.len(), 8, "{rows:?}");
    assert_eq!(rows[0], "Title 11·h11.test");
    let (_, data) = get_text(format!("{web}/display/data")).await;
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(
        data["recent"][0],
        json!({ "title": "Title 11", "host": "h11.test" })
    );
}

#[tokio::test]
async fn the_try_it_panel_comes_first_whenever_there_is_an_address_even_without_the_services() {
    let gone = gone().await;
    let page = display_with(web::Config {
        web_hosts: vec!["192.168.1.20".to_owned()],
        ..web::Config::new(&gone, &gone)
    })
    .await;
    let panel = page.find(r#"class="box try-it""#).expect("a panel");
    assert!(
        panel < page.find(r#"data-block="stats""#).unwrap(),
        "{page}"
    );
    assert!(page.contains(r#"<svg class="qr""#), "{page}");
    assert!(page.contains("http://192.168.1.20:8080/"), "{page}");
    // It stays server-made: the live script never touches it.
    let script = reqwest::get(format!(
        "{}/static/js/display.js",
        spawn(web::app(&web::Config::new(&gone, &gone), None).unwrap()).await
    ))
    .await
    .unwrap()
    .text()
    .await
    .unwrap();
    assert!(!script.contains("try-it"), "{script}");
}

/// The display page of a web set up as `config` says.
async fn display_with(config: web::Config) -> String {
    let web = spawn(web::app(&config, None).unwrap()).await;
    let (status, page) = get_text(format!("{web}/display")).await;
    assert_eq!(status, 200, "{page}");
    page
}

#[tokio::test]
async fn the_try_it_panel_shows_the_public_address_its_qr_code_and_the_invite_line() {
    let (engine, crawler) = (gone().await, gone().await);
    let page = display_with(web::Config {
        public_url: Some("http://151.217.0.7:8080/".to_owned()),
        display_invite: "Invites at the <Collective of Myriads> stand".to_owned(),
        ..web::Config::new(&engine, &crawler)
    })
    .await;
    let panel = page
        .split(r#"<section class="box try-it">"#)
        .nth(1)
        .unwrap();
    let panel = panel.split("</section>").next().unwrap();
    assert!(
        panel.contains(r#"<p class="try-it-url">http://151.217.0.7:8080/</p>"#),
        "{panel}"
    );
    assert!(
        panel.contains("Invites at the &#60;Collective of Myriads&#62; stand"),
        "{panel}"
    );
    // Version 2 (25 modules) with a four-module quiet zone, filled by attributes, no style.
    assert!(
        panel.contains(r#"<svg class="qr" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 33 33""#),
        "{panel}"
    );
    assert!(
        panel.contains(r#"aria-label="QR code of http://151.217.0.7:8080/""#),
        "{panel}"
    );
    assert!(!panel.contains("style"), "{panel}");
    assert!(panel.contains(r##"fill="#000""##), "{panel}");
    // The top-left finder: the first module row has seven dark modules from (4, 4).
    assert!(
        panel.contains("M4,4h1v1h-1zM5,4h1v1h-1zM6,4h1v1h-1z"),
        "{panel}"
    );
}

#[tokio::test]
async fn the_page_says_what_this_is_and_gives_three_steps_without_script() {
    let (engine, crawler) = (gone().await, gone().await);
    let page = display_with(web::Config {
        public_url: Some("http://151.217.0.7:8080/".to_owned()),
        ..web::Config::new(&engine, &crawler)
    })
    .await;
    assert!(
        page.contains(r#"<p class="display-about">An experiment: a search engine run by many small computers, not by one company.</p>"#),
        "{page}"
    );
    let steps = page
        .split(r#"<section class="box display-steps">"#)
        .nth(1)
        .unwrap();
    let steps = steps.split("</section>").next().unwrap();
    assert_eq!(steps.matches("<li>").count(), 3, "{steps}");
    assert!(
        steps.contains("<ol>") && steps.contains("Scan the code"),
        "{steps}"
    );
    assert!(steps.contains("invite card"), "{steps}");
    // Static text: no script is needed to read it, and it follows the panel.
    assert!(page.find("box try-it").unwrap() < page.find("display-steps").unwrap());
}

#[tokio::test]
async fn without_a_public_url_the_first_web_host_is_the_address_and_without_either_no_panel() {
    let (engine, crawler) = (gone().await, gone().await);
    let page = display_with(web::Config {
        web_hosts: vec!["192.168.1.20".to_owned(), "node.example".to_owned()],
        ..web::Config::new(&engine, &crawler)
    })
    .await;
    assert!(
        page.contains(r#"<p class="try-it-url">http://192.168.1.20:8080/</p>"#),
        "{page}"
    );
    assert!(
        page.contains("Ask at the stand for an invite to vote."),
        "{page}"
    );
    let page = display_with(web::Config::new(&engine, &crawler)).await;
    assert!(!page.contains("try-it"), "{page}");
    // An address too long for a version-9 code keeps the text and drops the code.
    let page = display_with(web::Config {
        public_url: Some(format!("http://{}.example/", "a".repeat(200))),
        ..web::Config::new(&engine, &crawler)
    })
    .await;
    assert!(
        page.contains(r#"<p class="try-it-url">http://aaa"#),
        "{page}"
    );
    assert!(!page.contains(r#"<svg class="qr""#), "{page}");
}

#[tokio::test]
async fn a_long_host_is_cut_to_64_characters_with_an_ellipsis() {
    let long = format!("{}.test", "a".repeat(80));
    let mut status = crawl_status();
    status["public"]["recent"] =
        json!([{ "url": format!("https://{long}/x"), "title": "t", "at": now() }]);
    let crawler =
        spawn(Router::new().route("/status", get(move || async move { Json(status) }))).await;
    let engine = engine().await;
    let web = spawn(web::app(&web::Config::new(&engine, &crawler), None).unwrap()).await;
    let (_, data) = get_text(format!("{web}/display/data")).await;
    let data: Value = serde_json::from_str(&data).unwrap();
    let host = data["recent"][0]["host"].as_str().unwrap();
    assert_eq!(host.chars().count(), 64, "{host}");
    assert_eq!(host, format!("{}…", "a".repeat(63)));
}
