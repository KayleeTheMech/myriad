use std::collections::HashSet;
use std::sync::Arc;

use tantivy::TantivyDocument;
use tantivy::schema::OwnedValue;
use tempfile::TempDir;

use common::{IngestDocument, Language, OutLink};

use super::*;
use crate::links::Links;
use crate::own_filters::Entries;
use crate::store::Store;
use crate::testutil::release;
use crate::testutil::store::{add, open, page, urls};

const KEY: &str = "KEY";

fn term(name: &str) -> String {
    format!("{KEY}/{name}")
}

/// One of the node's own filters with the entries `ids`.
fn own(name: &str, version: u64, ids: &[&str]) -> Termed {
    Termed::from_ids(term(name), &Entries::new(version, ids))
}

/// A filter tested by a Bloom filter of `ids`.
fn filtered(name: &str, bloom: common::bloom::Bloom) -> Termed {
    Termed::from_bloom(term(name), Arc::new(bloom), HashSet::new())
}

/// The terms the committed page `id` carries, sorted.
fn carried(store: &Store, id: &str) -> Vec<String> {
    let searcher = store.reader.searcher();
    let address = live(&searcher, store.fields.id, id).unwrap().unwrap();
    let segment = searcher.segment_reader(address.segment_ord);
    let mut terms = carried_terms(segment, address.doc_id).unwrap();
    terms.sort();
    terms
}

/// Holds `filters` and reconciles each, then marks it applied; the pages rebuilt per filter.
fn hold(store: &Store, filters: Vec<Termed>) -> Vec<u64> {
    let terms: Vec<String> = filters.iter().map(|filter| filter.term.clone()).collect();
    store.set_memberships(Memberships::new(filters));
    terms
        .iter()
        .map(|term| {
            let rebuilt = store.reconcile(term).unwrap().unwrap();
            store.memberships().get(term).unwrap().mark_applied();
            rebuilt
        })
        .collect()
}

fn ingest(store: &Store, urls: &[&str]) {
    for url in urls {
        add(store, &page(url, "T", "word", None));
    }
}

#[test]
fn an_ingested_page_carries_the_terms_of_the_filters_holding_its_page_id_only() {
    let (_dir, store) = open();
    let useful = own(
        "useful",
        1,
        &["page:a.test/1", "domain:b.test", "page:bit.ly/x"],
    );
    let friendly = filtered(
        "friendly",
        release("friendly", 1, &["page:a.test/1", "page:c.test/1"]),
    );
    store.set_memberships(Memberships::new(vec![useful, friendly]));
    ingest(
        &store,
        &[
            "https://a.test/1",
            "https://a.test/2",
            "https://b.test/1",
            "https://c.test/1",
            "https://bit.ly/x",
        ],
    );
    assert_eq!(
        carried(&store, "a.test/1"),
        [term("friendly"), term("useful")]
    );
    assert!(carried(&store, "a.test/2").is_empty());
    // A domain entry is the query's condition, never written into the domain's pages.
    assert!(carried(&store, "b.test/1").is_empty());
    assert_eq!(carried(&store, "c.test/1"), [term("friendly")]);
    assert!(carried(&store, "bit.ly/x").is_empty(), "unlabelable");
}

#[test]
fn a_reconcile_rebuilds_exactly_the_pages_whose_membership_changed() {
    let (_dir, store) = open();
    let all: Vec<String> = (0..5).map(|i| format!("https://a.test/{i}")).collect();
    ingest(&store, &all.iter().map(String::as_str).collect::<Vec<_>>());
    // A first release: the pages from before carry no term yet.
    let first = ["page:a.test/0", "page:a.test/1"];
    assert_eq!(hold(&store, vec![own("useful", 1, &first)]), [2]);
    assert_eq!(carried(&store, "a.test/0"), [term("useful")]);
    assert!(carried(&store, "a.test/2").is_empty());
    // A later release adds one page and removes one; the others are not written.
    let later = ["page:a.test/1", "page:a.test/2"];
    assert_eq!(hold(&store, vec![own("useful", 2, &later)]), [2]);
    assert!(carried(&store, "a.test/0").is_empty());
    assert_eq!(carried(&store, "a.test/1"), [term("useful")]);
    assert_eq!(carried(&store, "a.test/2"), [term("useful")]);
    // The same entries in a newer release: nothing to rebuild, and no reconcile needed.
    assert_eq!(hold(&store, vec![own("useful", 3, &later)]), [0]);
    let earlier = store.memberships();
    let earlier = earlier.get(&term("useful"));
    assert!(own("useful", 4, &later).after(earlier).applied());
    assert!(!own("useful", 5, &first).after(earlier).applied());
    assert_eq!(urls(&store, "word").len(), 5, "no page lost or doubled");
    // A domain entry rebuilds nothing.
    let with_domain = ["page:a.test/1", "page:a.test/2", "domain:a.test"];
    assert_eq!(hold(&store, vec![own("useful", 6, &with_domain)]), [0]);
}

#[test]
fn a_new_filter_holding_the_same_pages_rebuilds_nothing() {
    let (_dir, store) = open();
    ingest(&store, &["https://a.test/0", "https://a.test/1"]);
    let first = release("friendly", 1, &["page:a.test/0"]);
    let second = release("friendly", 2, &["page:a.test/0"]);
    assert_ne!(first.manifest().seed, second.manifest().seed);
    assert_eq!(hold(&store, vec![filtered("friendly", first)]), [1]);
    let earlier = store.memberships();
    let next = filtered("friendly", second);
    assert!(!next.same_pages(earlier.get(&term("friendly")).unwrap()));
    assert_eq!(hold(&store, vec![next]), [0]);
    assert_eq!(carried(&store, "a.test/0"), [term("friendly")]);
}

#[test]
fn a_rebuild_keeps_the_terms_of_every_filter_holding_the_page() {
    let (_dir, store) = open();
    ingest(&store, &["https://a.test/0"]);
    let useful = || own("useful", 1, &["page:a.test/0"]);
    assert_eq!(hold(&store, vec![useful()]), [1]);
    let other = own("other", 1, &["page:a.test/0"]);
    assert_eq!(hold(&store, vec![useful(), other]), [0, 1]);
    assert_eq!(carried(&store, "a.test/0"), [term("other"), term("useful")]);
    // A filter no longer held leaves its term until the page is written again for another.
    assert_eq!(hold(&store, vec![own("other", 2, &["page:a.test/0"])]), [0]);
    assert_eq!(carried(&store, "a.test/0").len(), 2);
}

#[test]
fn the_domains_a_filter_holds_are_those_of_the_index_it_tests_positive() {
    let (_dir, store) = open();
    ingest(
        &store,
        &[
            "https://www.a.test/1",
            "https://b.test/1",
            "https://github.com/x",
        ],
    );
    let bloom = release(
        "friendly",
        1,
        &["domain:a.test", "domain:absent.test", "domain:github.com"],
    );
    let held = store.domains_held(&bloom).unwrap();
    // Only domains the index holds, and never an unlabelable one.
    assert_eq!(held, HashSet::from(["a.test".to_owned()]));
}

/// Every stored value of the page `id`, by field name, and its linking hosts.
fn stored(store: &Store, id: &str) -> (Vec<(String, Vec<OwnedValue>)>, Option<u64>) {
    let searcher = store.reader.searcher();
    let address = live(&searcher, store.fields.id, id).unwrap().unwrap();
    let doc: TantivyDocument = searcher.doc(address).unwrap();
    let schema = store.index.schema();
    let values = schema
        .fields()
        .map(|(field, entry)| {
            let values = doc.get_all(field).map(OwnedValue::from).collect();
            (entry.name().to_owned(), values)
        })
        .collect();
    let hosts = searcher
        .segment_reader(address.segment_ord)
        .fast_fields()
        .column_opt::<u64>("linking_hosts")
        .unwrap()
        .and_then(|column| column.first(address.doc_id));
    (values, hosts)
}

fn open_linked(dir: &TempDir) -> Store {
    Store::open(dir.path(), 160, 1)
        .unwrap()
        .with_url_words(true)
        .with_links(Links::new(true, 0.5, 100))
}

#[test]
fn a_rebuilt_page_keeps_its_stored_fields_and_is_found_by_the_same_words_after_a_restart() {
    let dir = TempDir::new().unwrap();
    let store = open_linked(&dir);
    let url = "https://site.test/kayaking";
    let linking = IngestDocument {
        links: vec![OutLink {
            url: url.into(),
            text: "anchorword".into(),
        }],
        ..page("https://other.test/a", "Other", "nothing", None)
    };
    add(&store, &linking);
    let target = IngestDocument {
        url: url.into(),
        title: "Paddling Guide".into(),
        // `hiddenword` sits in a `data-nosnippet` element.
        text: "rivers lakes hiddenword".into(),
        snippet_text: "rivers lakes".into(),
        description: Some("A guide".into()),
        language: Some(Language::En),
        max_snippet_chars: Some(80),
        crawled_at: 1_700_000_000,
        etag: Some("\"e1\"".into()),
        last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
        links: Vec::new(),
    };
    add(&store, &target);
    let queries = [
        "paddling",
        "rivers",
        "hiddenword",
        "kayaking",
        "anchorword",
        "paddling guide",
    ];
    let found = |store: &Store| queries.map(|query| urls(store, query));
    let before = found(&store);
    assert!(before.iter().all(|urls| urls == &[url]), "{before:?}");
    let (mut fields, hosts) = stored(&store, "site.test/kayaking");
    assert_eq!(hosts, Some(1));
    let pages = store.pages_before(u64::MAX, None, 10).unwrap();
    assert_eq!(
        hold(&store, vec![own("useful", 1, &["page:site.test/kayaking"])]),
        [1]
    );
    assert_eq!(found(&store), before);
    assert_eq!(store.pages_before(u64::MAX, None, 10).unwrap(), pages);
    assert_eq!(
        stored(&store, "site.test/kayaking"),
        (fields.clone(), hosts)
    );
    // Reopened, `Links` has forgotten the anchors and hosts: the stored ones serve.
    drop(store);
    let store = open_linked(&dir);
    assert_eq!(
        hold(
            &store,
            vec![
                own("useful", 2, &[]),
                own("other", 1, &["page:site.test/kayaking"])
            ]
        ),
        [1, 0]
    );
    assert_eq!(found(&store), before);
    assert_eq!(carried(&store, "site.test/kayaking"), [term("other")]);
    // Only the filter terms differ.
    let (after, after_hosts) = stored(&store, "site.test/kayaking");
    fields.retain(|(name, _)| name != "filters");
    let after: Vec<_> = after
        .into_iter()
        .filter(|(name, _)| name != "filters")
        .collect();
    assert_eq!((after, after_hosts), (fields, hosts));
}

#[test]
fn the_body_text_is_stored_only_where_it_differs_from_the_snippet_text() {
    let (_dir, store) = open();
    ingest(&store, &["https://a.test/same"]);
    let differs = IngestDocument {
        text: "shown hidden".into(),
        snippet_text: "shown".into(),
        ..page("https://a.test/differs", "T", "", None)
    };
    add(&store, &differs);
    let body = |id: &str| {
        let (fields, _) = stored(&store, id);
        fields
            .into_iter()
            .find(|(name, _)| name == "body_text")
            .map(|(_, values)| values.len())
    };
    assert_eq!(body("a.test/same"), Some(0));
    assert_eq!(body("a.test/differs"), Some(1));
}

#[test]
fn filter_terms_count_the_live_pages_carrying_each_term() {
    let (_dir, store) = open();
    ingest(
        &store,
        &["https://a.test/0", "https://a.test/1", "https://b.test/0"],
    );
    hold(
        &store,
        vec![own(
            "useful",
            7,
            &["page:a.test/0", "page:a.test/1", "domain:c.test"],
        )],
    );
    store
        .delete(&common::DeleteRequest {
            pages: vec!["a.test/1".into()],
            domains: vec![],
        })
        .unwrap();
    let filters = store.filter_terms().unwrap();
    assert_eq!(
        filters,
        [FilterTerms {
            holder_key: KEY.into(),
            filter: "useful".into(),
            version: 7,
            source: "ids".into(),
            applied: true,
            pages: 1,
            domains: 1,
        }]
    );
}
