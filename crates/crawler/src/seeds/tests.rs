//! `DELETE /seeds` with and without `delete_pages`, against a mock index on 127.0.0.1:0.

use std::sync::{Arc, Mutex};

use axum::{Json, Router, routing::post};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::crawl::{Config, Crawler};
use crate::testutil::spawn;

/// An index that records each `POST /delete` body and answers `answer`.
async fn index(answer: StatusCode) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let router = Router::new().route(
        "/delete",
        post(move |Json(body): Json<Value>| async move {
            record.lock().unwrap().push(body);
            answer
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A crawler on `index_url` with one volunteered seed, and its base URL.
async fn crawler_with_seed(index_url: &str) -> String {
    let config = Config {
        accept_volunteers: true,
        ..Config::default()
    };
    let base = spawn(Arc::new(Crawler::new(index_url, config))).await;
    let client = reqwest::Client::new();
    let posted = client
        .post(format!("{base}/seeds"))
        .json(&json!({ "url": "http://www.gone.example/start" }))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), StatusCode::ACCEPTED);
    base
}

async fn delete(base: &str, body: Value) -> StatusCode {
    reqwest::Client::new()
        .delete(format!("{base}/seeds"))
        .json(&body)
        .send()
        .await
        .unwrap()
        .status()
}

async fn listed(base: &str) -> usize {
    let seeds: Vec<Value> = reqwest::get(format!("{base}/seeds"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    seeds.len()
}

#[tokio::test]
async fn removing_a_seed_leaves_the_index_alone_unless_its_pages_are_asked_for() {
    let (index_url, seen) = index(StatusCode::NO_CONTENT).await;
    let base = crawler_with_seed(&index_url).await;
    let status = delete(&base, json!({ "url": "http://www.gone.example/start" })).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(listed(&base).await, 0);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn removing_a_seed_with_its_pages_deletes_the_domain_in_the_index() {
    let (index_url, seen) = index(StatusCode::NO_CONTENT).await;
    let base = crawler_with_seed(&index_url).await;
    let body = json!({ "url": "http://www.gone.example/start", "delete_pages": true });
    assert_eq!(delete(&base, body).await, StatusCode::NO_CONTENT);
    assert_eq!(listed(&base).await, 0);
    assert_eq!(
        *seen.lock().unwrap(),
        [json!({ "pages": [], "domains": ["gone.example"] })]
    );
}

#[tokio::test]
async fn a_seed_that_is_not_volunteered_deletes_no_pages() {
    let (index_url, seen) = index(StatusCode::NO_CONTENT).await;
    let base = crawler_with_seed(&index_url).await;
    let body = json!({ "url": "http://other.example/", "delete_pages": true });
    assert_eq!(delete(&base, body).await, StatusCode::NOT_FOUND);
    assert_eq!(listed(&base).await, 1);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_url_without_a_domain_is_refused_before_the_seed_is_removed() {
    let (index_url, seen) = index(StatusCode::NO_CONTENT).await;
    let base = crawler_with_seed(&index_url).await;
    let body = json!({ "url": "http://localhost/", "delete_pages": true });
    assert_eq!(delete(&base, body).await, StatusCode::BAD_REQUEST);
    assert_eq!(listed(&base).await, 1);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_index_that_fails_leaves_the_seed_removed_and_answers_502() {
    let (index_url, seen) = index(StatusCode::INTERNAL_SERVER_ERROR).await;
    let base = crawler_with_seed(&index_url).await;
    let body = json!({ "url": "http://www.gone.example/start", "delete_pages": true });
    assert_eq!(delete(&base, body).await, StatusCode::BAD_GATEWAY);
    assert_eq!(listed(&base).await, 0);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_ip_seed_in_a_local_range_needs_the_ip_allowlist_and_the_refusal_says_so() {
    let post = |allowlist: Vec<std::net::IpAddr>| async move {
        let config = Config {
            accept_volunteers: true,
            ip_allowlist: allowlist,
            ranges: crate::net::Ranges {
                local: vec![crate::net::Cidr::parse_local("10.99.0.0/24").unwrap()],
                ..Default::default()
            },
            ..Config::default()
        };
        let base = spawn(Arc::new(Crawler::new("http://127.0.0.1:1", config))).await;
        let response = reqwest::Client::new()
            .post(format!("{base}/seeds"))
            .json(&json!({ "url": "http://10.99.0.5:8000/" }))
            .send()
            .await
            .unwrap();
        (response.status(), response.text().await.unwrap())
    };
    let (status, why) = post(Vec::new()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(why.contains("MYRIAD_IP_ALLOWLIST"), "{why}");
    let (status, _) = post(vec!["10.99.0.5".parse().unwrap()]).await;
    assert_eq!(status, StatusCode::ACCEPTED);
}
