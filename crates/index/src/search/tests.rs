use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;

use common::{Role, SearchResponse};

use super::Searches;
use crate::testutil::{
    page, release, spawn, spawn_engine, spawn_following, spawn_limited, spawn_suggesting, until,
};

#[tokio::test]
async fn a_search_finding_every_permit_taken_gets_503_on_both_routes_and_runs_again_once_one_frees()
{
    let permits = Arc::new(Searches::new(1, 0));
    let node = spawn_limited(Arc::clone(&permits)).await;
    for prefix in ["", "/private"] {
        node.ingest(
            &format!("{prefix}/documents"),
            &page("https://example.test/a", "zebra"),
        )
        .await;
    }
    let held = permits.take(false).unwrap();
    for prefix in ["", "/private"] {
        let url = format!("{}{prefix}/search?q=zebra", node.base);
        let refused = node.http.get(url).send().await.unwrap();
        assert_eq!(
            refused.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{prefix}"
        );
        assert_eq!(refused.headers()["retry-after"], "1");
    }
    drop(held);
    for prefix in ["", "/private"] {
        let found = node.search(&format!("{prefix}/search"), "zebra").await;
        assert_eq!(found.results.len(), 1, "{prefix}");
    }
    // The permit came back after each search.
    assert!(permits.take(false).is_some());
}

/// Whether the public and the private route answer 503 on `max` slots with `percent` reserved,
/// once `held_public` public and `local_held` local searches hold slots.
async fn refused(max: usize, percent: usize, held_public: usize, local_held: usize) -> [bool; 2] {
    let slots = Arc::new(Searches::new(max, percent));
    let node = spawn_limited(Arc::clone(&slots)).await;
    for prefix in ["", "/private"] {
        node.ingest(
            &format!("{prefix}/documents"),
            &page("https://example.test/a", "zebra"),
        )
        .await;
    }
    let mut held: Vec<_> = (0..held_public)
        .map(|_| slots.take(false).unwrap())
        .collect();
    held.extend((0..local_held).map(|_| slots.take(true).unwrap()));
    let mut out = [false; 2];
    for (i, prefix) in ["", "/private"].into_iter().enumerate() {
        let url = format!("{}{prefix}/search?q=zebra", node.base);
        out[i] =
            node.http.get(url).send().await.unwrap().status() == StatusCode::SERVICE_UNAVAILABLE;
    }
    out
}

#[tokio::test]
async fn a_reserve_of_zero_shares_every_slot_between_both_routes() {
    // 5 slots, all held by public searches: both routes are refused, as before the setting.
    assert_eq!(refused(5, 0, 5, 0).await, [true, true]);
    assert_eq!(refused(5, 0, 4, 0).await, [false, false]);
}

#[tokio::test]
async fn with_a_reserve_a_private_search_runs_while_the_public_slots_are_full() {
    // 5 slots, 20 % = 1 reserved: 4 public slots full, public refused, private runs.
    assert_eq!(refused(5, 20, 4, 0).await, [true, false]);
    // Free shared slots stay open to both.
    assert_eq!(refused(5, 20, 3, 0).await, [false, false]);
    // Shared slots and the reserve all taken: private is refused too.
    assert_eq!(refused(5, 20, 4, 1).await, [true, true]);
}

#[tokio::test]
async fn a_public_search_marked_local_uses_the_reserve_and_an_unmarked_one_does_not() {
    // 5 slots, 1 reserved, the 4 shared ones held.
    let slots = Arc::new(Searches::new(5, 20));
    let node = spawn_limited(Arc::clone(&slots)).await;
    node.ingest("/documents", &page("https://example.test/a", "zebra"))
        .await;
    let _held: Vec<_> = (0..4).map(|_| slots.take(false).unwrap()).collect();
    for (suffix, status) in [
        ("", StatusCode::SERVICE_UNAVAILABLE),
        ("&local=false", StatusCode::SERVICE_UNAVAILABLE),
        ("&local=true", StatusCode::OK),
    ] {
        let url = format!("{}/search?q=zebra{suffix}", node.base);
        let response = node.http.get(url).send().await.unwrap();
        assert_eq!(response.status(), status, "{suffix}");
    }
}

#[tokio::test]
async fn a_reserve_of_100_percent_leaves_the_public_route_no_slot() {
    assert_eq!(refused(4, 100, 0, 0).await, [true, false]);
    assert_eq!(refused(4, 100, 0, 4).await, [true, true]);
}

#[tokio::test]
async fn a_suggestion_comes_only_with_the_setting_and_only_on_the_public_route() {
    for (node, on) in [(spawn().await, false), (spawn_suggesting().await, true)] {
        for prefix in ["", "/private"] {
            for n in 0..3 {
                let url = format!("https://example.test/{prefix}{n}");
                node.ingest(
                    &format!("{prefix}/documents"),
                    &page(&url, "giraffe savanna"),
                )
                .await;
            }
            let found = node.search(&format!("{prefix}/search"), "girafe").await;
            // The test pages are English, stemmed in the index, and the suggestion is the word.
            let suggestion = (on && prefix.is_empty()).then(|| "giraffe".to_owned());
            assert_eq!(found.suggestion, suggestion, "{prefix} {on}");
        }
    }
}

#[tokio::test]
async fn the_response_says_when_the_query_fell_back_to_or_on_both_routes() {
    let node = spawn().await;
    for prefix in ["", "/private"] {
        node.ingest(
            &format!("{prefix}/documents"),
            &page("https://example.test/a", "zebra"),
        )
        .await;
        node.ingest(
            &format!("{prefix}/documents"),
            &page("https://example.test/b", "okapi"),
        )
        .await;
        let path = format!("{prefix}/search");
        let and = node.search(&path, "zebra").await;
        assert_eq!(and.results.len(), 1);
        assert!(!and.or_fallback);
        let or = node.search(&path, "zebra okapi").await;
        assert_eq!(or.results.len(), 2, "{prefix}");
        assert!(or.or_fallback, "{prefix}");
        // The flag is in the JSON only when set.
        let url =
            reqwest::Url::parse_with_params(&format!("{}{path}", node.base), [("q", "zebra")])
                .unwrap();
        let json: serde_json::Value = node
            .http
            .get(url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(json.get("or_fallback").is_none(), "{json}");
    }
}

#[tokio::test]
async fn the_public_route_ranks_by_the_engines_filters_and_the_private_one_does_not() {
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:fav.test/a"]),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["domain:dis.test"]),
            ),
        ],
        vec![],
    )
    .await;
    let node = spawn_following(&engine).await;
    // The disfavored page has the best BM25, below 1/0.3 times the others', so only the
    // filters put it last.
    for (host, text) in [
        ("dis.test", "word word"),
        ("plain.test", "word"),
        ("fav.test", "word"),
    ] {
        let document = page(&format!("https://{host}/a"), text);
        node.ingest("/documents", &document).await;
        node.ingest("/private/documents", &document).await;
    }
    let order = |response: SearchResponse| -> Vec<String> {
        response.results.into_iter().map(|r| r.url).collect()
    };
    let expected = [
        "https://fav.test/a",
        "https://plain.test/a",
        "https://dis.test/a",
    ];
    let mut public = Vec::new();
    for _ in 0..100 {
        public = order(node.search("/search", "word").await);
        if public == expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(public, expected);
    let private = order(node.search("/private/search", "word").await);
    assert_eq!(private[0], "https://dis.test/a");
}

#[tokio::test]
async fn a_search_chooses_its_own_favor_and_disfavor_filters() {
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:fav.test/a"]),
            ),
            (None, release("friendly", 1, &["page:label.test/a"])),
        ],
        vec![],
    )
    .await;
    let node = spawn_following(&engine).await;
    // BM25 within a factor of 1.5 of each other; `plain.test` best.
    for (host, text) in [
        ("plain.test", "word word"),
        ("fav.test", "word"),
        ("label.test", "word"),
    ] {
        let document = page(&format!("https://{host}/a"), text);
        node.ingest("/documents", &document).await;
        node.ingest("/private/documents", &document).await;
    }
    let first = async |query: &str| -> String {
        let url = format!("{}/search?q=word&{query}", node.base);
        let response = node.http.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{query}");
        let response: SearchResponse = response.json().await.unwrap();
        response.results[0].url.clone()
    };
    // Without a choice the filter favored by default favors; the label filter waits for the
    // poll here.
    until(async || first("").await == "https://fav.test/a").await;
    until(async || first("favor=friendly&disfavor=").await == "https://label.test/a").await;
    // A choice replaces the default roles: the filter favored by default named as disfavor, or
    // left out, does not favor.
    assert_eq!(
        first("favor=friendly&disfavor=useful").await,
        "https://label.test/a"
    );
    assert_eq!(first("favor=&disfavor=").await, "https://plain.test/a");
    assert_eq!(
        first("favor=&disfavor=friendly,useful").await,
        "https://plain.test/a"
    );
    // A name the index does not hold has no effect and is no error; the answer names it
    // (`unheld`, which the engine reports to a peer as `not_in_index`).
    assert_eq!(
        first("favor=nosuchlist,useful&disfavor=").await,
        "https://fav.test/a"
    );
    let named = async |query: &str| -> Vec<String> {
        let url = format!("{}/search?q=word&{query}", node.base);
        let response: SearchResponse = node
            .http
            .get(url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        response.unheld
    };
    assert_eq!(
        named("favor=nosuchlist,useful&disfavor=gone").await,
        ["gone", "nosuchlist"]
    );
    assert!(named("favor=useful&disfavor=friendly").await.is_empty());
    assert!(named("").await.is_empty());
    // The private index takes no filters.
    let url = format!("{}/private/search?q=word&favor=friendly", node.base);
    let private: SearchResponse = node
        .http
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(private.results[0].url, "https://plain.test/a");
}

#[tokio::test]
async fn search_without_query_is_rejected() {
    let node = spawn().await;
    for path in ["/search", "/private/search"] {
        let status = reqwest::get(format!("{}{path}", node.base))
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn limit_parameter_bounds_results() {
    let node = spawn().await;
    for i in 0..4 {
        node.ingest(
            "/documents",
            &page(&format!("https://example.test/{i}"), "word"),
        )
        .await;
    }
    let response: SearchResponse = node
        .http
        .get(format!("{}/search?q=word&limit=2", node.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.results.len(), 2);
}

#[tokio::test]
async fn snippet_prefers_description() {
    let node = spawn().await;
    let mut document = page("https://example.test/a", "body mentions kiwi");
    document.description = Some("Publisher description.".into());
    node.ingest("/documents", &document).await;
    assert_eq!(node.snippet("kiwi").await, "Publisher description.");
}

#[tokio::test]
async fn snippet_cap_is_160_characters_at_a_word_boundary() {
    let node = spawn().await;
    let text = "papaya grows in warm climates and needs water ".repeat(10);
    node.ingest("/documents", &page("https://example.test/a", &text))
        .await;
    let snippet = node.snippet("papaya").await;
    assert!(snippet.chars().count() <= 160, "{snippet}");
    assert!(snippet.chars().count() > 140, "{snippet}");
    assert!(text.starts_with(&format!("{snippet} ")), "{snippet}");
}

#[tokio::test]
async fn nosnippet_gives_no_snippet_even_with_description() {
    let node = spawn().await;
    let mut document = page("https://example.test/a", "mango text");
    document.description = Some("Publisher description.".into());
    document.max_snippet_chars = Some(0);
    node.ingest("/documents", &document).await;
    assert_eq!(node.snippet("mango").await, "");
}

#[tokio::test]
async fn max_snippet_n_caps_the_snippet() {
    let node = spawn().await;
    let mut document = page("https://example.test/a", "lychee one two three four five");
    document.max_snippet_chars = Some(12);
    node.ingest("/documents", &document).await;
    assert_eq!(node.snippet("lychee").await, "lychee one");
}

#[tokio::test]
async fn max_snippet_above_node_cap_keeps_node_cap() {
    let node = spawn().await;
    let mut document = page("https://example.test/a", &"guava fruit ".repeat(40));
    document.max_snippet_chars = Some(1000);
    node.ingest("/documents", &document).await;
    assert!(node.snippet("guava").await.chars().count() <= 160);
}

#[tokio::test]
async fn data_nosnippet_text_never_in_extract() {
    let node = spawn().await;
    let mut document = page(
        "https://example.test/a",
        "visible intro hiddenword secret part visible outro",
    );
    document.snippet_text = "visible intro visible outro".into();
    node.ingest("/documents", &document).await;
    for query in ["hiddenword", "secret", "visible", "hiddenword visible"] {
        let snippet = node.snippet(query).await;
        assert!(!snippet.contains("hiddenword"), "{snippet}");
        assert!(!snippet.contains("secret"), "{snippet}");
        assert_eq!(snippet, "visible intro visible outro");
    }
}
