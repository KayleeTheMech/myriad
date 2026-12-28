use tempfile::TempDir;

use common::DeleteRequest;

use super::*;
use crate::testutil::store::{add, fetched, listed, open};

#[test]
fn pages_are_listed_oldest_first_by_id_with_their_validators() {
    let (_dir, store) = open();
    let date = "Wed, 21 Oct 2026 07:28:00 GMT";
    add(
        &store,
        &fetched("https://b.test/2", 20, Some("\"v2\""), None),
    );
    add(&store, &fetched("https://a.test/1", 10, None, Some(date)));
    add(&store, &fetched("https://c.test/3", 20, None, None));
    add(&store, &fetched("https://a.test/0", 20, None, None));
    add(&store, &fetched("https://d.test/4", 30, None, None));
    let all = store.pages_before(u64::MAX, None, 10).unwrap();
    assert_eq!(
        listed(&all),
        [
            ("a.test/1", 10),
            ("a.test/0", 20),
            ("b.test/2", 20),
            ("c.test/3", 20),
            ("d.test/4", 30)
        ]
    );
    assert_eq!(all[0].url, "https://a.test/1");
    assert_eq!(
        (all[0].etag.as_deref(), all[0].last_modified.as_deref()),
        (None, Some(date))
    );
    assert_eq!(
        (all[2].etag.as_deref(), all[2].last_modified.as_deref()),
        (Some("\"v2\""), None)
    );
    // Strictly before; the limit keeps the oldest.
    assert_eq!(listed(&store.pages_before(30, None, 10).unwrap()).len(), 4);
    assert_eq!(
        listed(&store.pages_before(30, None, 2).unwrap()),
        [("a.test/1", 10), ("a.test/0", 20)]
    );
    assert!(store.pages_before(10, None, 10).unwrap().is_empty());
    assert!(store.pages_before(u64::MAX, None, 0).unwrap().is_empty());
    // Past a record, ties broken by id.
    assert_eq!(
        listed(&store.pages_before(30, Some((20, "a.test/0")), 2).unwrap()),
        [("b.test/2", 20), ("c.test/3", 20)]
    );
    assert!(
        store
            .pages_before(30, Some((20, "c.test/3")), 2)
            .unwrap()
            .is_empty()
    );
    // A revisit replaces the page and its validators; a delete removes it.
    add(
        &store,
        &fetched("https://a.test/1", 40, Some("\"w\""), None),
    );
    store
        .delete(&DeleteRequest {
            pages: vec!["d.test/4".into()],
            domains: vec![],
        })
        .unwrap();
    let all = store.pages_before(u64::MAX, None, 10).unwrap();
    assert_eq!(
        listed(&all),
        [
            ("a.test/0", 20),
            ("b.test/2", 20),
            ("c.test/3", 20),
            ("a.test/1", 40)
        ]
    );
    assert_eq!(
        (all[3].etag.as_deref(), all[3].last_modified.as_deref()),
        (Some("\"w\""), None)
    );
    // A validator too long to be real is not stored.
    add(
        &store,
        &fetched("https://e.test/", 50, Some(&"x".repeat(2000)), None),
    );
    assert_eq!(
        store
            .pages_before(u64::MAX, Some((40, "a.test/1")), 10)
            .unwrap()[0]
            .etag,
        None
    );
}

#[test]
fn pages_waiting_for_their_commit_are_not_listed() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, 100).unwrap();
    add(&store, &fetched("https://a.test/", 1, None, None));
    assert!(store.pages_before(u64::MAX, None, 10).unwrap().is_empty());
    store.commit_pending().unwrap();
    assert_eq!(store.pages_before(u64::MAX, None, 10).unwrap().len(), 1);
}

/// 20,000 pages with distinct times, committed ten times: the oldest 1,000 before a time.
/// Release build: about 3 ms; 9 ms at 100,000 pages.
#[test]
fn the_page_list_reads_fast_fields_not_documents() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, 2_000).unwrap();
    for i in 0..20_000u64 {
        // Crawled out of order, so the oldest are spread over every segment.
        let at = (i * 7_919) % 20_000;
        add(
            &store,
            &fetched(
                &format!("https://h{}.test/p{i}", i % 300),
                at,
                Some("\"e\""),
                None,
            ),
        );
    }
    store.commit_pending().unwrap();
    let start = std::time::Instant::now();
    let records = store.pages_before(15_000, None, MAX_PAGES).unwrap();
    let took = start.elapsed();
    eprintln!("page list of 1,000 out of 20,000 pages: {took:?}");
    assert_eq!(records.len(), MAX_PAGES);
    assert!(
        records
            .iter()
            .enumerate()
            .all(|(n, record)| record.crawled_at == n as u64)
    );
    let last = &records[999];
    let next = store
        .pages_before(u64::MAX, Some((last.crawled_at, &last.id)), 10)
        .unwrap();
    assert_eq!(next[0].crawled_at, 1_000);
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");

    // Every page at one time, as pages from before the upgrade: the ids decide, and every
    // page's id is decoded.
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, 2_000).unwrap();
    for i in 0..20_000u64 {
        add(
            &store,
            &fetched(&format!("https://h{}.test/p{i}", i % 300), 0, None, None),
        );
    }
    store.commit_pending().unwrap();
    let start = std::time::Instant::now();
    let records = store.pages_before(u64::MAX, None, MAX_PAGES).unwrap();
    let took = start.elapsed();
    eprintln!("page list of 1,000 out of 20,000 pages at one time: {took:?}");
    assert_eq!(records.len(), MAX_PAGES);
    assert!(records.windows(2).all(|pair| pair[0].id < pair[1].id));
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");
}
