//! The classifier program and the no-follow filters (D0117).

use std::path::PathBuf;

use axum::extract::Path as Route;
use axum::http::HeaderMap;

use super::*;
use crate::crawl::urls::parents;

/// Label, page id and bearer header of every `POST /classifier/{label}`.
type Labels = Arc<Mutex<Vec<(String, String, String)>>>;

async fn spawn_filters() -> (String, Labels) {
    let labels = Labels::default();
    let record = |Route(label): Route<String>,
                  State(labels): State<Labels>,
                  headers: HeaderMap,
                  axum::Json(body): axum::Json<serde_json::Value>| async move {
        let bearer = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
        let id = body["id"].as_str().unwrap().to_owned();
        labels.lock().unwrap().push((label, id, bearer));
        StatusCode::NO_CONTENT
    };
    let router = Router::new()
        .route("/classifier/{label}", post(record))
        .with_state(Arc::clone(&labels));
    (format!("http://{}", serve(router).await), labels)
}

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/classifier.sh")
}

#[test]
fn parents_drop_one_folder_at_a_time_down_to_the_host_root() {
    let above =
        |link: &str| -> Vec<String> { parents(&url(link)).into_iter().map(String::from).collect() };
    for link in [
        "https://www.example.org/technik/kueche/",
        "https://www.example.org/technik/kueche",
        "https://www.example.org/technik/kueche/?page=2#top",
    ] {
        assert_eq!(
            above(link),
            [
                "https://www.example.org/technik/",
                "https://www.example.org/"
            ],
            "{link}"
        );
    }
    assert_eq!(above("http://a.test/x.html"), ["http://a.test/"]);
    assert_eq!(above("http://a.test/?q=1"), ["http://a.test/"]);
    assert_eq!(above("http://a.test/"), Vec::<String>::new());
}

#[tokio::test]
async fn a_labelled_page_is_indexed_and_only_its_parents_are_fetched() {
    let (index_url, posts) = spawn_index().await;
    let (service, labels) = spawn_filters().await;
    let (site, hits) = spawn_site(vec![
        ("/a/b/", html("<p data-ad>x</p><a href=\"/linked\">no</a>")),
        ("/a/", html("<a href=\"/a/other\">yes</a>")),
        ("/", html("<p data-ad>x</p><a href=\"/top\">no</a>")),
        ("/a/other", html("plain")),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "secret\n").unwrap();
    let config = Config {
        classifier: Some(script()),
        label_sink: Some((service, token)),
        nofollow_filters: vec!["ads".to_owned()],
        // Parents stay at the seed's depth, so the limit does not cut them.
        max_depth: Some(1),
        ..test_config()
    };
    test_seam::add_public_host("classify.test", localhost());
    let seed = format!("http://classify.test:{}/a/b/", site.port());
    crawler_with(&index_url, config)
        .crawl(vec![url(&seed)], Scope::Public)
        .await;

    let mut fetched = paths(&hits);
    fetched.retain(|path| path != "/robots.txt");
    fetched.sort();
    assert_eq!(fetched, ["/", "/a/", "/a/b/", "/a/other"]);
    let mut linking: Vec<(String, bool)> = posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, document)| {
            let path = url(&document.url).path().to_owned();
            (path, !document.links.is_empty())
        })
        .collect();
    linking.sort();
    // Every page is indexed; a flagged one gives the link graph nothing.
    let expected = [
        ("/", false),
        ("/a/", true),
        ("/a/b/", false),
        ("/a/other", false),
    ];
    assert_eq!(
        linking,
        expected.map(|(path, links)| (path.to_owned(), links))
    );
    let labels = labels.lock().unwrap();
    assert_eq!(labels.len(), 2, "{labels:?}");
    for (label, id, bearer) in labels.iter() {
        assert_eq!((label.as_str(), bearer.as_str()), ("ads", "Bearer secret"));
        assert!(id.starts_with("page:"), "{id}");
    }
}

#[tokio::test]
async fn a_dead_classifier_leaves_the_page_unlabelled_and_is_started_again() {
    let crawler = crawler_with(
        "http://127.0.0.1:9",
        Config {
            classifier: Some(script()),
            ..test_config()
        },
    );
    let page = url("http://a.test/");
    assert_eq!(crawler.classify(&page, "data-ad").await, ["ads"]);
    assert!(crawler.classify(&page, "data-crash").await.is_empty());
    assert_eq!(crawler.classify(&page, "data-ad").await, ["ads"]);
}
