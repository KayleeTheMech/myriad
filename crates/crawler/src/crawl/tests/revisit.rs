//! Continuous crawl with revisits (D0028): the index is the record of what to revisit.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use axum::extract::Query;
use axum::http::HeaderMap;
use axum::routing::get;

use common::test_support::until;
use common::{DeleteRequest, PageRecord};

use super::*;

/// The index stand-in's pages by canonical id, every ingested URL in order, every deleted id.
#[derive(Default)]
struct Pages {
    pages: BTreeMap<String, IngestDocument>,
    posted: Vec<String>,
    deleted: Vec<String>,
}

type Index = Arc<Mutex<Pages>>;

#[derive(serde::Deserialize)]
struct PagesQuery {
    crawled_before: Option<u64>,
    limit: Option<usize>,
    after_crawled_at: Option<u64>,
    after_id: Option<String>,
}

/// An index on 127.0.0.1:0 with `/documents`, `/delete` and `/pages` as the real one answers
/// them: a page replaced by id, deleted by id, listed oldest `(crawled_at, id)` first.
async fn spawn_page_index() -> (String, Index) {
    let index = Index::default();
    let router = Router::new()
        .route(
            "/documents",
            post(
                |State(index): State<Index>, axum::Json(doc): axum::Json<IngestDocument>| async move {
                    let id = common::canonical_page_id(&doc.url).unwrap();
                    let mut index = index.lock().unwrap();
                    index.posted.push(doc.url.clone());
                    index.pages.insert(id, doc);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/delete",
            post(
                |State(index): State<Index>, axum::Json(request): axum::Json<DeleteRequest>| async move {
                    let mut index = index.lock().unwrap();
                    for id in request.pages {
                        index.pages.remove(&id);
                        index.deleted.push(id);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/pages",
            get(|State(index): State<Index>, Query(query): Query<PagesQuery>| async move {
                let index = index.lock().unwrap();
                let mut records: Vec<PageRecord> = index
                    .pages
                    .iter()
                    .map(|(id, doc)| PageRecord {
                        id: id.clone(),
                        url: doc.url.clone(),
                        crawled_at: doc.crawled_at,
                        etag: doc.etag.clone(),
                        last_modified: doc.last_modified.clone(),
                    })
                    .filter(|r| r.crawled_at < query.crawled_before.unwrap_or(u64::MAX))
                    .filter(|r| match (&query.after_crawled_at, &query.after_id) {
                        (Some(at), Some(id)) => (r.crawled_at, &r.id) > (*at, id),
                        _ => true,
                    })
                    .collect();
                records.sort_by(|a, b| (a.crawled_at, &a.id).cmp(&(b.crawled_at, &b.id)));
                records.truncate(query.limit.unwrap_or(1_000).min(1_000));
                axum::Json(records)
            }),
        )
        .with_state(Arc::clone(&index));
    (format!("http://{}", serve(router).await), index)
}

/// The mock web's switches and what it answered `/same`.
#[derive(Default)]
struct Web {
    /// `/changing` says "second" once set.
    changed: AtomicBool,
    /// `/gone` answers 404 once set.
    gone: AtomicBool,
    /// `/same` answers: 200, and 304 to an `If-None-Match` with its tag.
    same_full: AtomicUsize,
    same_not_modified: AtomicUsize,
}

const SAME_TAG: &str = "\"same-v1\"";

async fn spawn_changing_web(web: Arc<Web>) -> SocketAddr {
    let router = Router::new()
        .fallback(
            |State(web): State<Arc<Web>>, uri: Uri, headers: HeaderMap| async move {
                let page = |body: &str| {
                    (
                        [(header::CONTENT_TYPE, "text/html")],
                        format!(
                            "<html><head><title>{body}</title></head><body>{body}</body></html>"
                        ),
                    )
                        .into_response()
                };
                match uri.path() {
                    "/" => page(
                        "<a href=\"/changing\">c</a><a href=\"/gone\">g</a><a href=\"/same\">s</a>",
                    ),
                    "/changing" if web.changed.load(Ordering::SeqCst) => page("second"),
                    "/changing" => page("first"),
                    "/gone" if web.gone.load(Ordering::SeqCst) => {
                        StatusCode::NOT_FOUND.into_response()
                    }
                    "/gone" => page("gone soon"),
                    "/same" => {
                        let tag = headers.get(header::IF_NONE_MATCH);
                        if tag.is_some_and(|tag| tag == SAME_TAG) {
                            web.same_not_modified.fetch_add(1, Ordering::SeqCst);
                            return (StatusCode::NOT_MODIFIED, [(header::ETAG, SAME_TAG)])
                                .into_response();
                        }
                        web.same_full.fetch_add(1, Ordering::SeqCst);
                        let mut response = page("never changes");
                        response
                            .headers_mut()
                            .insert(header::ETAG, SAME_TAG.parse().unwrap());
                        response
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            },
        )
        .with_state(web);
    serve(router).await
}

#[tokio::test]
async fn revisits_reingest_a_changed_page_delete_a_gone_one_and_leave_an_unchanged_one() {
    let (index_url, index) = spawn_page_index().await;
    let web = Arc::new(Web::default());
    let base = public_base("revisit.test", spawn_changing_web(Arc::clone(&web)).await);
    let config = Config {
        revisit_interval: Some(Duration::from_secs(2)),
        // Exactly the site's four pages: revisits must not count against the limit.
        max_pages_per_host: Some(4),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let crawl =
        tokio::spawn(Arc::clone(&crawler).crawl(vec![url(&format!("{base}/"))], Scope::Public));
    let text = |path: &str| {
        let id = common::canonical_page_id(&format!("{base}{path}")).unwrap();
        index
            .lock()
            .unwrap()
            .pages
            .get(&id)
            .map(|doc| doc.text.clone())
    };
    until("the first crawl", || index.lock().unwrap().pages.len() == 4).await;
    assert!(text("/changing").unwrap().contains("first"));
    let same_id = common::canonical_page_id(&format!("{base}/same")).unwrap();
    let same_etag = index.lock().unwrap().pages[&same_id].etag.clone();
    assert_eq!(same_etag.as_deref(), Some(SAME_TAG));

    web.changed.store(true, Ordering::SeqCst);
    web.gone.store(true, Ordering::SeqCst);
    until("the changed page re-ingested", || {
        text("/changing").is_some_and(|text| text.contains("second"))
    })
    .await;
    until("the gone page deleted", || text("/gone").is_none()).await;
    until("a 304 for the unchanged page", || {
        web.same_not_modified.load(Ordering::SeqCst) > 0
    })
    .await;
    until("the next revisit scheduled", || {
        crawler.status().public.next_revisit_at.is_some()
    })
    .await;
    assert!(!crawl.is_finished(), "a continuous crawl never ends");
    crawl.abort();

    // The unchanged page went to the index once and was fetched in full once.
    let same_url = format!("{base}/same");
    let posted = index.lock().unwrap().posted.clone();
    assert_eq!(posted.iter().filter(|url| **url == same_url).count(), 1);
    assert_eq!(web.same_full.load(Ordering::SeqCst), 1);
    assert_eq!(
        index.lock().unwrap().deleted,
        [common::canonical_page_id(&format!("{base}/gone")).unwrap()]
    );
    let status = crawler.status().public;
    assert!(status.revisiting && !status.finished);
    // Four pages, each counted once however often it was fetched again.
    assert_eq!(status.hosts["revisit.test"].fetched, 4);
    // The 404 of a revisit deletes and is no fetch error.
    assert_eq!(status.fetch_errors, common::FetchErrors::default());
    let next = status.next_revisit_at.unwrap();
    let now = unix_now();
    assert!(next <= now + 3, "{next} {now}");
}

fn record(id: &str, crawled_at: u64) -> PageRecord {
    PageRecord {
        id: id.into(),
        url: format!("http://{id}"),
        crawled_at,
        etag: Some("\"t\"".into()),
        last_modified: None,
    }
}

#[test]
fn a_page_revisited_within_the_interval_is_not_queued_again_and_counts_once() {
    let mut frontier = Frontier::new(&test_config(), 1);
    // Fetched before in this crawl.
    frontier.push(url("http://a.test/seen"), 0);
    frontier.next(|_| false);
    let mut revisits = Revisits::default();
    let records = vec![record("a.test/seen", 10), record("a.test/new", 20)];
    assert_eq!(revisits.queue(records.clone(), 100, &mut frontier), 2);
    let seen = &revisits.pending["http://a.test/seen"];
    assert!(!seen.new_page);
    assert_eq!(seen.validators.etag.as_deref(), Some("\"t\""));
    assert!(revisits.pending["http://a.test/new"].new_page);
    // Listed again, as a 304 leaves `crawled_at`: not queued while the interval runs.
    assert_eq!(revisits.queue(records, 101, &mut frontier), 0);
    assert_eq!(frontier.queue.len(), 2);
}

#[test]
fn the_next_revisit_is_the_oldest_page_or_its_last_revisit_plus_the_interval() {
    let mut revisits = Revisits::default();
    assert_eq!(revisits.next_due(&[], 60), None);
    let oldest = [record("a.test/1", 100), record("a.test/2", 150)];
    assert_eq!(revisits.next_due(&oldest, 60), Some(161));
    // Revisited at 200 and left unchanged: due from then.
    revisits.started.insert("a.test/1".into(), 200);
    assert_eq!(revisits.next_due(&oldest, 60), Some(211));
}

#[test]
fn the_revisit_interval_is_seconds_and_zero_or_unset_lets_the_crawl_finish() {
    let config = |value: &str| {
        crate::settings::config(|name| {
            (name == "MYRIAD_REVISIT_INTERVAL_S").then(|| value.to_owned())
        })
    };
    assert_eq!(config("").unwrap().revisit_interval, None);
    assert_eq!(config("0").unwrap().revisit_interval, None);
    assert_eq!(
        config("28800").unwrap().revisit_interval,
        Some(Duration::from_secs(28_800))
    );
    for bad in ["-1", "8h", "1.5", &u64::MAX.to_string()] {
        let err = config(bad).unwrap_err();
        assert!(err.contains("MYRIAD_REVISIT_INTERVAL_S"), "{err}");
    }
    let crawler = crawler_with(
        "http://127.0.0.1:9",
        Config {
            revisit_interval: Some(Duration::from_secs(5)),
            ..test_config()
        },
    );
    assert!(crawler.revisit_interval(Scope::Public).is_some());
    assert_eq!(crawler.revisit_interval(Scope::Private), None);
}

/// A revisited page of a domain the crawl has not reached sits at the hop limit, so its redirect
/// into another domain is not followed: a revisit never opens a further domain.
#[tokio::test]
async fn a_revisit_does_not_follow_a_redirect_into_another_domain_at_the_limit() {
    let (index_url, index) = spawn_page_index().await;
    let (target, target_hits) = spawn_site(vec![("/", html("elsewhere"))]).await;
    let target = public_base("revisit-target.test", target);
    let (moved, moved_hits) =
        spawn_site(vec![("/moved", Reply::Redirect(format!("{target}/")))]).await;
    let moved = format!("{}/moved", public_base("revisit-moved.test", moved));
    index.lock().unwrap().pages.insert(
        common::canonical_page_id(&moved).unwrap(),
        IngestDocument {
            url: moved.clone(),
            title: "moved".into(),
            text: "moved".into(),
            snippet_text: "moved".into(),
            description: None,
            language: None,
            max_snippet_chars: None,
            crawled_at: 1,
            etag: None,
            last_modified: None,
            links: Vec::new(),
        },
    );
    let config = Config {
        revisit_interval: Some(Duration::from_secs(1)),
        max_site_hops: Some(1),
        ..test_config()
    };
    let crawl = tokio::spawn(crawler_with(&index_url, config).crawl(Vec::new(), Scope::Public));
    until("the revisit", || {
        paths(&moved_hits).contains(&"/moved".to_owned())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    crawl.abort();
    assert!(paths(&target_hits).is_empty(), "{target_hits:?}");
    assert_eq!(index.lock().unwrap().posted, Vec::<String>::new());
}

#[tokio::test]
async fn an_index_answer_over_its_cap_is_refused_with_or_without_a_length() {
    let record = r#"{"id":"a.test/1","url":"http://a.test/1","crawled_at":1}"#;
    let body = format!("[{}]", vec![record; 50].join(","));
    let sized = Router::new().route("/pages", get(move || async move { body }));
    let sized = format!("http://{}/pages", serve(sized).await);
    // Without a Content-Length: the body ends when the connection closes.
    let unsized_server = TcpListener::bind("127.0.0.1:0").unwrap();
    let unsized_addr = unsized_server.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in unsized_server.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_request(&stream).is_none() {
                continue;
            }
            let body = format!("[{}]", vec![record; 50].join(","));
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
    });
    let crawler = crawler("http://127.0.0.1:9");
    for answer in [sized, format!("http://{unsized_addr}/pages")] {
        let fits: Vec<PageRecord> = crawler.index_json(url(&answer), 1 << 20).await.unwrap();
        assert_eq!(fits.len(), 50, "{answer}");
        let err = crawler
            .index_json::<Vec<PageRecord>>(url(&answer), 1_000)
            .await
            .unwrap_err();
        assert!(err.contains("larger than 1000 bytes"), "{answer}: {err}");
    }
}
