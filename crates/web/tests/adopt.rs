//! "Adopt" on the maintainer dashboard (D0061): offered next to a silent block-filter holder only
//! when the engine is the community root, and posted to the engine's `POST /community/adopt`.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    routing::{get, post},
};
use common::test_support::serve as spawn;
use serde_json::{Value, json};

const SECRET: &str = "maintainer-secret-for-tests";
const VISITOR: &str = "myriad-visitor=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// An engine whose `slop` holder 1 is silent, with a two-holder order; the adopt bodies it got.
async fn engine(is_root: bool) -> (String, Arc<Mutex<Vec<Value>>>) {
    let adopted: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = adopted.clone();
    let holders = json!([{
        "filter": "slop", "url": "http://filters-gone:29175/filters/slop", "last_answer": null,
        "silent_since": 1_700_000_000u64, "version": 7, "expires_at": 4_000_000_000u64,
        "inherited": false, "rank": 0, "holders": 2,
    }]);
    let status = json!({ "is_root": is_root });
    let router = Router::new()
        .route(
            "/filters/holders",
            get(move || async move { Json(holders) }),
        )
        .route(
            "/community/status",
            get(move || async move { Json(status) }),
        )
        .route(
            "/community/adopt",
            post(move |Json(body): Json<Value>| async move {
                seen.lock().unwrap().push(body);
                Json(json!({}))
            }),
        );
    (spawn(router).await, adopted)
}

fn browser(cookie: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::COOKIE, cookie.parse().unwrap());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn post_form(client: &reqwest::Client, url: String, body: String) -> reqwest::Response {
    client
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap()
}

/// The value of the CSRF field of the form posting to `action` in `page`.
fn csrf_of(page: &str, action: &str) -> Option<String> {
    let form = page.split(&format!(r#"action="{action}""#)).nth(1)?;
    let rest = form.split(r#"name="csrf" value=""#).nth(1)?;
    Some(rest.split('"').next()?.to_owned())
}

/// The dashboard as a logged-in maintainer, and that browser.
async fn dashboard(web: &str) -> (String, reqwest::Client) {
    let client = browser(VISITOR);
    let login = client
        .get(format!("{web}/maintainer"))
        .send()
        .await
        .unwrap();
    let login = login.text().await.unwrap();
    let token = csrf_of(&login, "/maintainer/login").unwrap();
    let response = post_form(
        &client,
        format!("{web}/maintainer/login"),
        format!("csrf={token}&secret={SECRET}"),
    )
    .await;
    let session = response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap();
    let cookie = format!("{VISITOR}; {}", session.split(';').next().unwrap());
    let client = browser(&cookie);
    let page = client
        .get(format!("{web}/maintainer"))
        .send()
        .await
        .unwrap();
    (page.text().await.unwrap(), client)
}

async fn web(engine: &str) -> String {
    let crawler = "http://127.0.0.1:1";
    spawn(web::app(&web::Config::new(engine, crawler), Some(SECRET)).unwrap()).await
}

#[tokio::test]
async fn the_root_is_offered_adopt_for_a_silent_block_filter_and_the_post_reaches_the_engine() {
    let (engine, adopted) = engine(true).await;
    let web = web(&engine).await;
    let (page, client) = dashboard(&web).await;
    assert!(page.contains("has not answered since"), "{page}");
    let token = csrf_of(&page, "/maintainer/adopt").expect("an Adopt form");

    let response = post_form(
        &client,
        format!("{web}/maintainer/adopt"),
        format!("csrf={token}&filter=slop"),
    )
    .await;
    assert_eq!(response.status(), 303);
    assert_eq!(*adopted.lock().unwrap(), [json!({ "filter": "slop" })]);

    // A wrong token reaches nothing.
    let response = post_form(
        &client,
        format!("{web}/maintainer/adopt"),
        "csrf=wrong&filter=slop".to_owned(),
    )
    .await;
    assert_eq!(response.status(), 403);
    assert_eq!(adopted.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_member_sees_the_silent_holder_without_adopt() {
    let (engine, _) = engine(false).await;
    let web = web(&engine).await;
    let (page, _) = dashboard(&web).await;
    assert!(page.contains("has not answered since"), "{page}");
    assert!(csrf_of(&page, "/maintainer/adopt").is_none());
}
