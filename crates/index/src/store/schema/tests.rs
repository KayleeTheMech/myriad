use tantivy::{IndexWriter, TantivyDocument};
use tempfile::TempDir;

use super::*;
use crate::store::analysis::analyzer;
use crate::store::{Store, WRITER_HEAP_BYTES};
use crate::testutil::store::{add, fetched, listed, page, urls};

#[test]
fn an_index_built_before_the_validators_opens_and_lists_its_pages_as_crawled_at_0() {
    let dir = TempDir::new().unwrap();
    {
        let index = Index::create_in_dir(dir.path(), schema_version(0)).unwrap();
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let schema = index.schema();
        let field = |name: &str| schema.get_field(name).unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES).unwrap();
        let mut doc = TantivyDocument::new();
        doc.add_text(field("id"), "old.test/a");
        doc.add_text(field("host"), "old.test");
        doc.add_text(field("domain"), "old.test");
        doc.add_text(field("url"), "https://old.test/a");
        doc.add_text(field("title"), "Old");
        doc.add_text(field("snippet_text"), "ancient word");
        doc.add_text(field("language"), "neutral");
        doc.add_u64(field("crawled_at"), 1_700_000_000);
        doc.add_text(field("body_neutral"), "ancient word");
        writer.add_document(doc).unwrap();
        writer.commit().unwrap();
    }
    let store = Store::open(dir.path(), 160, 1).unwrap();
    assert_eq!(urls(&store, "ancient"), ["https://old.test/a"]);
    assert_eq!(
        listed(&store.pages_before(u64::MAX, None, 10).unwrap()),
        [("old.test/a", 0)]
    );
    add(
        &store,
        &fetched("https://new.test/a", 5, Some("\"n\""), None),
    );
    // Merged with a segment that has the fast column, the old page still reads as 0.
    {
        let mut writer = store.writer.lock().unwrap();
        let segments = store.index.searchable_segment_ids().unwrap();
        assert_eq!(segments.len(), 2);
        writer.merge(&segments).wait().unwrap();
        writer.commit().unwrap();
    }
    store.reader.reload().unwrap();
    assert_eq!(store.reader.searcher().segment_readers().len(), 1);
    let all = store.pages_before(u64::MAX, None, 10).unwrap();
    assert_eq!(listed(&all), [("old.test/a", 0), ("new.test/a", 5)]);
    assert_eq!(all[1].etag.as_deref(), Some("\"n\""));
    assert_eq!(urls(&store, "word").len(), 2);
    drop(store);
    // Opened again, the upgraded index is today's.
    let store = Store::open(dir.path(), 160, 1).unwrap();
    assert_eq!(store.pages_before(u64::MAX, None, 10).unwrap().len(), 2);
}

#[test]
fn a_damaged_or_foreign_index_is_refused_with_an_error_not_a_panic() {
    let dir = TempDir::new().unwrap();
    drop(Store::open(dir.path(), 160, 1).unwrap());
    let meta = dir.path().join("meta.json");
    let good = std::fs::read(&meta).unwrap();
    for bad in [
        &b""[..],
        b"{",
        b"null",
        b"{\"schema\": 1}",
        &good[..good.len() / 2],
    ] {
        std::fs::write(&meta, bad).unwrap();
        assert!(Store::open(dir.path(), 160, 1).is_err());
    }
    // An index of a schema this code does not know.
    std::fs::remove_file(&meta).unwrap();
    let mut builder = Schema::builder();
    builder.add_text_field("other", tantivy::schema::STRING);
    drop(Index::create_in_dir(dir.path(), builder.build()).unwrap());
    assert!(Store::open(dir.path(), 160, 1).is_err());
}

/// An index of the overnight-run line wrote version 1's fields with `crawled_at` not fast, which
/// no exact comparison matched; it upgrades by its fields, and a marker records the result.
#[test]
fn an_index_with_v1_fields_and_a_plain_crawled_at_upgrades_and_is_marked() {
    fn overnight_schema() -> Schema {
        let mut builder = Schema::builder();
        builder.add_text_field("id", STRING | STORED | FAST);
        builder.add_text_field("domain", STRING | FAST);
        builder.add_text_field("host", STRING | FAST);
        builder.add_text_field("url", STORED);
        builder.add_text_field("title", STORED);
        builder.add_text_field("snippet_text", STORED);
        builder.add_text_field("description", STORED);
        builder.add_text_field("language", STORED);
        builder.add_u64_field("max_snippet_chars", STORED);
        builder.add_u64_field("crawled_at", STORED);
        for (_, name, _) in SLOTS {
            let options = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(name)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            );
            builder.add_text_field(&format!("title_{name}"), options.clone());
            builder.add_text_field(&format!("body_{name}"), options);
        }
        builder.add_text_field("etag", STORED);
        builder.add_text_field("last_modified", STORED);
        builder.build()
    }
    let dir = TempDir::new().unwrap();
    {
        let index = Index::create_in_dir(dir.path(), overnight_schema()).unwrap();
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let schema = index.schema();
        let field = |name: &str| schema.get_field(name).unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES).unwrap();
        let mut doc = TantivyDocument::new();
        doc.add_text(field("id"), "old.test/a");
        doc.add_text(field("host"), "old.test");
        doc.add_text(field("url"), "https://old.test/a");
        doc.add_text(field("language"), "en");
        doc.add_u64(field("crawled_at"), 3);
        doc.add_text(field("body_en"), "ancient word");
        writer.add_document(doc).unwrap();
        writer.commit().unwrap();
    }
    let store = Store::open(dir.path(), 160, 1).unwrap();
    assert_eq!(urls(&store, "ancient"), ["https://old.test/a"]);
    let marker = std::fs::read_to_string(dir.path().join("schema-version")).unwrap();
    assert_eq!(marker.trim(), SCHEMA_VERSION.to_string());
    // Opened again, the marker answers before any schema comparison.
    drop(store);
    Store::open(dir.path(), 160, 1).unwrap();
}

/// A fresh index carries the marker from the start.
#[test]
fn a_new_index_writes_the_schema_version_marker() {
    let dir = TempDir::new().unwrap();
    drop(Store::open(dir.path(), 160, 1).unwrap());
    let marker = std::fs::read_to_string(dir.path().join("schema-version")).unwrap();
    assert_eq!(marker.trim(), SCHEMA_VERSION.to_string());
}

/// An index a newer binary wrote is refused with the binary to run, not a bare schema error.
#[test]
fn an_index_of_a_newer_schema_version_is_refused_with_the_binary_to_run() {
    let dir = TempDir::new().unwrap();
    drop(Index::create_in_dir(dir.path(), schema_version(4)).unwrap());
    std::fs::write(dir.path().join("schema-version"), "6").unwrap();
    let error = Store::open(dir.path(), 160, 1)
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(error.contains("newer than this code"), "{error}");
}

/// An index no version's fields start with is refused with the way out.
#[test]
fn a_foreign_index_is_refused_with_the_way_out() {
    let dir = TempDir::new().unwrap();
    let mut builder = Schema::builder();
    builder.add_text_field("id", STRING | STORED | FAST);
    builder.add_text_field("other", STORED);
    drop(Index::create_in_dir(dir.path(), builder.build()).unwrap());
    let error = Store::open(dir.path(), 160, 1)
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot be upgraded in place"), "{error}");
    assert!(error.contains("make reset"), "{error}");
}

#[test]
fn an_index_of_version_3_gets_url_words_from_pages_ingested_after_the_upgrade() {
    let dir = TempDir::new().unwrap();
    {
        let index = Index::create_in_dir(dir.path(), schema_version(3)).unwrap();
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let schema = index.schema();
        let field = |name: &str| schema.get_field(name).unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES).unwrap();
        let mut doc = TantivyDocument::new();
        doc.add_text(field("id"), "old.test/kayaking");
        doc.add_text(field("host"), "old.test");
        doc.add_text(field("url"), "https://old.test/kayaking");
        doc.add_text(field("language"), "en");
        doc.add_u64(field("crawled_at"), 1);
        doc.add_text(field("body_en"), "paddle");
        writer.add_document(doc).unwrap();
        writer.commit().unwrap();
    }
    let store = Store::open(dir.path(), 160, 1)
        .unwrap()
        .with_url_words(true);
    assert_eq!(urls(&store, "paddle").len(), 1);
    // The old page has no URL words yet; a page ingested now has.
    assert!(urls(&store, "kayaking").is_empty());
    let new = "https://new.test/kayaking";
    add(
        &store,
        &page(new, "T", "paddle", Some(common::Language::En)),
    );
    assert_eq!(urls(&store, "kayaking"), [new]);
    // Merged with the old segment, as a crawl's merges do.
    {
        let mut writer = store.writer.lock().unwrap();
        let segments = store.index.searchable_segment_ids().unwrap();
        writer.merge(&segments).wait().unwrap();
        writer.commit().unwrap();
    }
    store.reader.reload().unwrap();
    assert_eq!(urls(&store, "kayaking"), [new]);
    assert_eq!(urls(&store, "paddle").len(), 2);
}

#[test]
fn an_index_of_version_2_gets_spelling_words_from_pages_ingested_after_the_upgrade() {
    let dir = TempDir::new().unwrap();
    {
        let index = Index::create_in_dir(dir.path(), schema_version(2)).unwrap();
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let schema = index.schema();
        let field = |name: &str| schema.get_field(name).unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES).unwrap();
        let mut doc = TantivyDocument::new();
        doc.add_text(field("id"), "old.test/a");
        doc.add_text(field("host"), "old.test");
        doc.add_text(field("url"), "https://old.test/a");
        doc.add_text(field("language"), "en");
        doc.add_u64(field("crawled_at"), 1);
        doc.add_text(field("body_en"), "giraffes graze");
        writer.add_document(doc).unwrap();
        writer.commit().unwrap();
    }
    let store = Store::open(dir.path(), 160, 1).unwrap();
    assert_eq!(urls(&store, "giraffes").len(), 1);
    // The old page has no spelling words yet.
    assert_eq!(store.suggest("giraffs", 0).unwrap(), None);
    for n in 0..3 {
        let url = format!("https://new.test/{n}");
        let page = page(&url, "T", "giraffes graze", Some(common::Language::En));
        add(&store, &page);
    }
    assert_eq!(
        store.suggest("giraffs", 0).unwrap().as_deref(),
        Some("giraffes")
    );
    assert_eq!(store.reader.searcher().num_docs(), 4);
}

/// An index of version 4 opens without a re-crawl: a reconcile writes the filter terms into its
/// pages from their stored fields, searchable by their `snippet_text`, and its segments merge
/// with new ones.
#[test]
fn an_index_of_version_4_gets_filter_terms_by_a_reconcile() {
    use crate::own_filters::Entries;
    use crate::store::filters::{Memberships, Termed};

    let dir = TempDir::new().unwrap();
    {
        let index = Index::create_in_dir(dir.path(), schema_version(4)).unwrap();
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let schema = index.schema();
        let field = |name: &str| schema.get_field(name).unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES).unwrap();
        let mut doc = TantivyDocument::new();
        doc.add_text(field("id"), "old.test/a");
        doc.add_text(field("host"), "old.test");
        doc.add_text(field("domain"), "old.test");
        doc.add_text(field("url"), "https://old.test/a");
        doc.add_text(field("title"), "Old");
        doc.add_text(field("snippet_text"), "zebras run");
        doc.add_text(field("language"), "en");
        doc.add_u64(field("crawled_at"), 7);
        doc.add_text(field("body_en"), "zebras run");
        writer.add_document(doc).unwrap();
        writer.commit().unwrap();
    }
    let store = Store::open(dir.path(), 160, 1).unwrap();
    add(
        &store,
        &page(
            "https://new.test/a",
            "T",
            "zebras",
            Some(common::Language::En),
        ),
    );
    let term = "KEY/useful".to_owned();
    let ids = ["page:old.test/a", "page:new.test/a"];
    let filter = Termed::from_ids(term.clone(), &Entries::new(1, &ids));
    store.set_memberships(Memberships::new(vec![filter]));
    assert_eq!(store.reconcile(&term).unwrap(), Some(2));
    {
        let mut writer = store.writer.lock().unwrap();
        let segments = store.index.searchable_segment_ids().unwrap();
        writer.merge(&segments).wait().unwrap();
        writer.commit().unwrap();
    }
    store.reader.reload().unwrap();
    assert_eq!(urls(&store, "zebras").len(), 2);
    assert_eq!(store.filter_terms().unwrap()[0].pages, 2);
    assert_eq!(
        listed(&store.pages_before(u64::MAX, None, 10).unwrap()),
        [("new.test/a", 0), ("old.test/a", 7)]
    );
}
