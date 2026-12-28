//! Users' own subscriptions: `/subscribe` previews a filter from its locator and lets a logged-in
//! user subscribe, `/filters` unsubscribes (D0059, D0078).

use std::sync::atomic::Ordering;

use serde_json::json;

use crate::support::{
    FormBody, OTHER_COOKIE, browser, browser_with, fetch, forms_to, logged_in, post_forms, posts,
    start, text,
};

const FILTER_URL: &str = "http://filters-2:29175/filters/cats";

/// The value of the first CSRF field of `page`.
fn csrf_field(page: &str) -> String {
    let rest = page.split(r#"name="csrf" value=""#).nth(1).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

/// `/subscribe` with a filter as a link from elsewhere brings it: no form token.
fn arriving_url(web: &str, filter: &str, key: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("{web}/subscribe")).unwrap();
    url.query_pairs_mut()
        .append_pair("filter", filter)
        .append_pair("key", key);
    url.to_string()
}

/// "Show the filter" as this node's form sends it: a POST with the form token of the visitor
/// cookie every test browser holds, the token in the body.
async fn show(
    client: &reqwest::Client,
    web: &str,
    filter: &str,
    key: &str,
) -> reqwest::RequestBuilder {
    let token = csrf_field(&fetch(format!("{web}/subscribe")).await);
    client.post(format!("{web}/subscribe/show")).form(&[
        ("csrf", token.as_str()),
        ("filter", filter),
        ("key", key),
    ])
}

#[tokio::test]
async fn previews_from_another_site_wait_for_a_click_and_are_limited_per_client() {
    let (web, engine) = start().await;
    let arriving = arriving_url(&web, FILTER_URL, "CATKEY");
    // A link or image on another site, or any link without this node's form token (a plain
    // HTTP node gets no Sec-Fetch-Site): the overlay shows the address, nothing is fetched.
    for site in [Some("cross-site"), Some("same-origin"), None] {
        let mut request = browser().get(&arriving);
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        let page = text(response).await;
        assert_eq!(
            page.contains("Another site sent you here"),
            site == Some("cross-site"),
            "{page}"
        );
        assert!(
            page.contains(r#"<div class="modal is-active subscribe-overlay""#),
            "{page}"
        );
        assert!(
            page.contains(&format!(r#"<dd class="url">{FILTER_URL}</dd>"#)),
            "{page}"
        );
        assert!(
            page.contains(r#"<code class="key">CATKEY</code>"#),
            "{page}"
        );
        assert!(page.contains(">Show the filter</button>"), "{page}");
        assert!(page.contains(r#"href="/filters">Decline</a>"#), "{page}");
        assert!(!page.contains("subscribe-preview"), "{page}");
    }
    // A token of another visitor cookie does not count either.
    let other = csrf_field(
        &text(
            browser_with(Some(OTHER_COOKIE))
                .get(format!("{web}/subscribe"))
                .send()
                .await
                .unwrap(),
        )
        .await,
    );
    let forged = browser()
        .post(format!("{web}/subscribe/show"))
        .form(&[
            ("csrf", other.as_str()),
            ("filter", FILTER_URL),
            ("key", "CATKEY"),
        ])
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    let page = text(forged).await;
    assert!(!page.contains("subscribe-preview"), "{page}");
    assert!(page.contains("Another site sent you here"), "{page}");
    // A GET never previews, even with a valid token in its query.
    let token = csrf_field(&fetch(format!("{web}/subscribe")).await);
    let page = fetch(format!("{arriving}&csrf={token}")).await;
    assert!(!page.contains("subscribe-preview"), "{page}");
    assert_eq!(engine.previews.load(Ordering::SeqCst), 0);
    // From the page itself: previews, then the per-client limit (a burst of five).
    let mut shown = 0;
    let refused = loop {
        let response = show(&browser(), &web, FILTER_URL, "CATKEY")
            .await
            .header("sec-fetch-site", "same-origin")
            .send()
            .await
            .unwrap();
        assert_eq!(response.url().query(), None);
        if response.status() != 200 {
            break response;
        }
        shown += 1;
        assert!(shown <= 100, "no limit");
    };
    assert!(shown >= 5, "{shown}");
    assert_eq!(refused.status(), 429);
    assert!(text(refused).await.contains("Too many filter previews"));
}

#[tokio::test]
async fn the_subscribe_page_previews_a_filter_and_asks_to_log_in_without_a_session() {
    let (web, engine) = start().await;
    // Without a locator: the form only.
    let empty = fetch(format!("{web}/subscribe")).await;
    assert!(
        empty.contains(r#"<form method="post" action="/subscribe/show" class="box add-filter">"#)
    );
    assert!(!empty.contains("subscribe-preview"), "{empty}");
    assert!(!empty.contains("modal"), "{empty}");
    assert!(empty.contains(r#"action="/search""#), "{empty}");

    // A pasted locator, URL and key split from it, sent by the page's own form: the overlay
    // with all of the filter's metadata.
    let token = csrf_field(&empty);
    let page = text(
        browser()
            .post(format!("{web}/subscribe/show"))
            .form(&[
                ("csrf", token.as_str()),
                ("filter", &format!("{FILTER_URL}#key=CATKEY")),
            ])
            .send()
            .await
            .unwrap(),
    )
    .await;
    let overlay = page
        .split(r#"<div class="modal is-active subscribe-overlay""#)
        .nth(1)
        .unwrap_or_else(|| panic!("no overlay in {page}"));
    assert!(overlay.contains("subscribe-preview"), "{overlay}");
    assert!(
        overlay.contains("<h3>Cat &#60;pictures&#62;</h3>"),
        "{overlay}"
    );
    assert!(overlay.contains(r#"<span class="tag is-info badge filter-label">cats</span>"#));
    assert!(
        overlay.contains(
            r#"<dt>Colour</dt><dd><span class="tag is-info badge filter-label">blue</span></dd>"#
        ),
        "{overlay}"
    );
    assert!(
        overlay
            .contains("<dt>Use</dt><dd>labels results; each search may favor or disfavor it</dd>"),
        "{overlay}"
    );
    assert!(
        overlay.contains(r#"<dt>Host</dt><dd class="url">filters-2:29175</dd>"#),
        "{overlay}"
    );
    assert!(overlay.contains(r#"<span class="fingerprint">Q2F0c0Fy</span>"#));
    assert!(overlay.contains(r#"<code class="key">CATKEY</code>"#));
    assert!(overlay.contains("Cats only."), "{overlay}");
    assert!(
        overlay.contains("otherwise the host takes them as anonymous reports"),
        "{overlay}"
    );
    assert!(
        overlay.contains(r#"<a href="/account">Log in</a> to subscribe"#),
        "{overlay}"
    );
    assert!(!overlay.contains(">Accept</button>"), "{overlay}");
    assert!(
        overlay.contains(r#"href="/filters">Decline</a>"#),
        "{overlay}"
    );
    assert!(!page.contains(r#"action="/search""#), "{page}");
    assert!(page.contains(r#"name="key" value="CATKEY""#), "{page}");

    // A refusal of the preview and a filter that cannot be subscribed say why.
    let response = show(&browser(), &web, FILTER_URL, "BAD")
        .await
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(text(response).await.contains("key: not an Ed25519 key"));
    let low = text(
        show(&browser(), &web, "http://lowtrust:29175/filters/cats", "K")
            .await
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        low.contains(
            "This node cannot subscribe you to it: the host is not a high-trust peer of this node"
        ),
        "{low}"
    );
    let response = browser()
        .get(format!("{web}/subscribe?filter=not-a-locator"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(text(response).await.contains("That is no filter locator"));

    // Confirming without a session reaches no engine, even with a valid token (taken from a
    // logged-in page of the same visitor cookie).
    let user = logged_in(&web).await;
    let confirm_page = text(
        show(&user, &web, FILTER_URL, "CATKEY")
            .await
            .send()
            .await
            .unwrap(),
    )
    .await;
    let forms = post_forms(&confirm_page);
    let token = forms_to(&forms, "/subscribe")[0].hidden("csrf");
    let response = browser()
        .post(format!("{web}/subscribe"))
        .form(&[
            ("csrf", token.as_str()),
            ("url", FILTER_URL),
            ("key", "CATKEY"),
            ("use", "favor"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(
        posts(&engine)
            .iter()
            .all(|(path, _)| path != "/users/subscriptions")
    );
}

#[tokio::test]
async fn a_logged_in_user_subscribes_ranks_by_the_filter_and_unsubscribes_on_filters() {
    let (web, engine) = start().await;
    let user = logged_in(&web).await;
    let page = text(
        show(&user, &web, FILTER_URL, "CATKEY")
            .await
            .send()
            .await
            .unwrap(),
    )
    .await;
    let forms = post_forms(&page);
    let confirm = forms_to(&forms, "/subscribe")[0];
    assert!(page.contains(">Accept</button>"), "{page}");
    let response = user
        .post(format!("{web}/subscribe"))
        .form(&confirm.fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["location"], "/filters");
    assert_eq!(
        posts(&engine).last().unwrap(),
        &(
            "/users/subscriptions".to_owned(),
            json!({ "user": "alice", "url": FILTER_URL, "key": "CATKEY" })
        )
    );

    // The user's filter joins the per-search choice and the filters page, with Unsubscribe.
    let results = text(
        user.get(format!("{web}/search?q=story"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        results.contains(r#"name="role-cats" value="favor""#),
        "{results}"
    );
    let filters = text(user.get(format!("{web}/filters")).send().await.unwrap()).await;
    let forms = post_forms(&filters);
    let unsubscribe = forms_to(&forms, "/filters/unsubscribe");
    assert_eq!(unsubscribe.len(), 1, "{filters}");
    assert_eq!(unsubscribe[0].hidden("url"), FILTER_URL);
    // A visitor without a session sees neither.
    assert!(
        !fetch(format!("{web}/filters"))
            .await
            .contains("Unsubscribe")
    );

    let response = user
        .post(format!("{web}/filters/unsubscribe"))
        .form(&unsubscribe[0].fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(
        posts(&engine).last().unwrap(),
        &(
            "/users/subscriptions/remove".to_owned(),
            json!({ "user": "alice", "url": FILTER_URL })
        )
    );
    assert!(
        !text(user.get(format!("{web}/filters")).send().await.unwrap())
            .await
            .contains("Unsubscribe")
    );

    // The engine's refusal shows with its reason.
    let page = text(
        show(
            &user,
            &web,
            "http://filters-2:29175/filters/already",
            "CATKEY",
        )
        .await
        .send()
        .await
        .unwrap(),
    )
    .await;
    let forms = post_forms(&page);
    let response = user
        .post(format!("{web}/subscribe"))
        .form(&forms_to(&forms, "/subscribe")[0].fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(text(response).await.contains("subscribed already"));
}
