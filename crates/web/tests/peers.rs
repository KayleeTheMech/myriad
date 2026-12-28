//! The peers page (D0069, D0069) against a fake engine on 127.0.0.1:0.

use axum::{Json, Router, routing::get};
use serde_json::{Value, json};

use common::SearchDefaults;
use common::test_support::serve as spawn;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A described high-trust peer, a suspended low-trust one without a description, one never
/// asked.
fn peers() -> Value {
    let now = now();
    json!([
        {
            "url": "http://engine-2:29174", "trust": "high", "key": "PEERKEY2", "weight": 1.0,
            "last_outcome": "answered", "last_outcome_at": now - 130,
            "info": {
                "key": "PEERKEY2", "pages": 12_900, "version": "0.1.0", "uptime_secs": 7_300,
                "hosts": [
                    { "name": "trans-friendly", "use": "label" },
                    { "name": "glow", "use": "label", "tone": "neon", "title": "g".repeat(200) },
                ],
                "subscribes": [
                    { "name": "slop", "use": "block" },
                    { "name": "cats", "use": "label", "tone": "blue", "title": "Cat <pictures>" },
                ],
            },
            // Minutes, with half a minute of slack for the web's later clock.
            "info_at": now - 630,
        },
        {
            "url": "http://engine-3:29174", "trust": "low", "weight": 0.25,
            "suspended_until": now + 630, "last_outcome": "bad_signature", "last_outcome_at": now - 330,
        },
        { "url": "http://engine-4:29174", "trust": "low", "weight": 0.5 },
    ])
}

async fn engine(peers: Option<Value>) -> String {
    let mut router = Router::new()
        .route(
            "/stats",
            get(|| async {
                Json(json!({ "pages": 26_400, "high_trust_peers": 1, "low_trust_peers": 2, "filters": 3 }))
            }),
        )
        .route(
            "/defaults",
            get(|| async { Json(SearchDefaults::default()) }),
        );
    if let Some(peers) = peers {
        router = router.route("/peers", get(move || async move { Json(peers) }));
    }
    spawn(router).await
}

/// A web that shows peers to everyone (`MYRIAD_PEERS_SHOWN_TO = everyone`, as on congress nodes).
async fn web(engine: &str) -> String {
    let config = web::Config {
        peers_public: true,
        ..web::Config::new(engine, "http://127.0.0.1:1")
    };
    spawn(web::app(&config, None).unwrap()).await
}

async fn page(url: String) -> String {
    let response = reqwest::get(url).await.unwrap();
    assert_eq!(response.status(), 200);
    response.text().await.unwrap()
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

/// The `href` of each link in the stats strip.
fn tile_links(page: &str) -> Vec<String> {
    let strip = page.split(r#"<ul class="stats""#).nth(1).unwrap();
    let strip = strip.split("</ul>").next().unwrap();
    strip
        .split(r#"<a href=""#)
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn both_peer_tiles_open_the_peers_page_and_lead_back_from_it() {
    let web = web(&engine(Some(peers())).await).await;
    let home = page(format!("{web}/")).await;
    assert_eq!(tile_links(&home), ["/peers", "/peers", "/filters"]);
    let peers = page(format!("{web}/peers")).await;
    assert_eq!(tile_links(&peers), ["/", "/", "/filters"]);
}

#[tokio::test]
async fn a_panel_per_peer_with_trust_state_pages_and_filters() {
    let web = web(&engine(Some(peers())).await).await;
    let page = page(format!("{web}/peers")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 3, "{page}");

    let described = panels[0];
    assert!(described.contains("trust-high"), "{described}");
    assert!(
        described.contains(r#"<span class="tag is-success is-light">answered</span>"#),
        "{described}"
    );
    let shown = text(described);
    for part in [
        "http://engine-2:29174",
        "high trust·weight 1.00·last asked 2 min ago",
        "12.9K pages indexed·version 0.1.0·up 2 h·described 10 min ago",
        "Hosts trans-friendly glow",
        "Uses slop cats",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
    // Tones and titles: the host's where given, else the preset ones.
    assert!(described.contains(r#"<span class="tag is-success badge filter-label" title="Trans-friendly">trans-friendly</span>"#), "{described}");
    assert!(
        described
            .contains(r#"<span class="tag is-dark badge filter-label" title="Slop">slop</span>"#),
        "{described}"
    );
    assert!(described.contains(r#"<span class="tag is-info badge filter-label" title="Cat &#60;pictures&#62;">cats</span>"#), "{described}");
    // A tone outside the fixed set reads as grey; a title is cut to 80 characters.
    let cut = format!("{}…", "g".repeat(common::FILTER_TITLE_CHARS - 1));
    assert!(
        described.contains(&format!(
            r#"<span class="tag badge filter-label" title="{cut}">glow</span>"#
        )),
        "{described}"
    );
    // No key material on the page.
    assert!(!page.contains("PEERKEY2"), "{page}");

    let suspended = panels[1];
    assert!(suspended.contains("trust-low"), "{suspended}");
    assert!(
        suspended.contains(r#"<span class="tag is-danger is-light">suspended</span>"#),
        "{suspended}"
    );
    let shown = text(suspended);
    assert!(
        shown.contains("low trust·weight 0.25·suspended, back in 10 min·last asked 5 min ago"),
        "{shown}"
    );
    assert!(
        shown.contains("The peer has not described itself yet."),
        "{shown}"
    );

    let unasked = text(panels[2]);
    assert!(unasked.contains("not asked yet"), "{unasked}");
    assert!(!unasked.contains("last asked"), "{unasked}");
}

#[tokio::test]
async fn by_default_a_visitor_without_a_login_sees_the_peers_counted_not_named() {
    let engine = engine(Some(peers())).await;
    let config = web::Config::new(&engine, "http://127.0.0.1:1");
    let restricted = spawn(web::app(&config, None).unwrap()).await;
    let response = reqwest::get(format!("{restricted}/peers")).await.unwrap();
    assert!(response.headers().get("cache-control").is_none());
    let page = response.text().await.unwrap();
    assert!(!page.contains("<section"), "{page}");
    for hidden in ["engine-2", "engine-3", "high trust", "low trust", "weight"] {
        assert!(!page.contains(hidden), "{hidden} in {page}");
    }
    let summary = page
        .split(r#"<p class="box peer-summary">"#)
        .nth(1)
        .unwrap();
    assert_eq!(
        text(summary.split("</p>").next().unwrap()),
        "3 peers, 1 answering"
    );
    assert!(
        page.contains(r#"<a href="/account">Log in</a> to see their addresses and trust."#),
        "{page}"
    );
    // Shown to everyone, the page names them and stays cacheable as before.
    let public = web(&engine).await;
    let response = reqwest::get(format!("{public}/peers")).await.unwrap();
    assert!(response.headers().get("cache-control").is_none());
    assert!(response.text().await.unwrap().contains("engine-2"));
}

#[tokio::test]
async fn without_an_answer_or_without_peers_the_page_says_so() {
    let web_a = web(&engine(None).await).await;
    let down = page(format!("{web_a}/peers")).await;
    assert!(
        down.contains("The search engine did not answer, so the peers are unknown."),
        "{down}"
    );

    // Also without a login: there is no address to keep back.
    let engine_b = engine(Some(json!([]))).await;
    let web_b =
        spawn(web::app(&web::Config::new(&engine_b, "http://127.0.0.1:1"), None).unwrap()).await;
    let none = page(format!("{web_b}/peers")).await;
    assert!(
        none.contains("This node has no peers configured."),
        "{none}"
    );
    assert!(!none.contains("<section"), "{none}");
}

#[tokio::test]
async fn an_incompatible_peer_shows_what_it_announced() {
    let peers = json!([
        { "url": "http://engine-5:29174", "trust": "high", "weight": 1.0,
          "last_outcome": "incompatible", "last_outcome_at": now(), "incompatible": "2" },
        { "url": "http://engine-6:29174", "trust": "low", "weight": 0.5,
          "last_outcome": "incompatible", "last_outcome_at": now(), "incompatible": "none" },
    ]);
    let web = web(&engine(Some(peers)).await).await;
    let page = page(format!("{web}/peers")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 2, "{page}");
    assert!(
        panels[0].contains(r#"<span class="tag is-warning is-light">incompatible</span>"#),
        "{}",
        panels[0]
    );
    assert!(
        text(panels[0])
            .contains("Incompatible: the peer announces protocol 2, this node speaks 1."),
        "{}",
        text(panels[0])
    );
    assert!(
        text(panels[1]).contains("announces no protocol version, this node speaks 1"),
        "{}",
        text(panels[1])
    );
}
