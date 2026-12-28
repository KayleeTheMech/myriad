use axum::{Json, Router, extract::Query, routing::get};
use std::collections::HashMap;

use common::test_support::serve as spawn;
use common::{SearchDefaults, SearchResponse};

/// An engine that suggests "giraffe & co" for the query "girafe".
async fn web_with_suggesting_engine() -> String {
    let engine = spawn(
        Router::new()
            .route(
                "/search",
                get(|Query(params): Query<HashMap<String, String>>| async move {
                    let suggestion = (params["q"] == "girafe").then(|| "giraffe & co".to_owned());
                    Json(SearchResponse {
                        query: params["q"].clone(),
                        suggestion,
                        ..SearchResponse::default()
                    })
                }),
            )
            .route(
                "/defaults",
                get(|| async { Json(SearchDefaults::default()) }),
            ),
    )
    .await;
    spawn(web::app(&web::Config::new(&engine, "http://127.0.0.1:1"), None).unwrap()).await
}

#[tokio::test]
async fn a_suggestion_links_to_its_search_with_the_other_parameters() {
    let web = web_with_suggesting_engine().await;
    let body = reqwest::get(format!("{web}/search?q=girafe&local_only=on&low_trust=off"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains(
            r#"Did you mean <a href="/search?q=giraffe+%26+co&#38;local_only=true&#38;low_trust=false">giraffe &#38; co</a>?"#
        ),
        "{body}"
    );
    let plain = reqwest::get(format!("{web}/search?q=giraffe"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!plain.contains("Did you mean"));
}
