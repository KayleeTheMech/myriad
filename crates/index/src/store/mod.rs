//! One tantivy index on disk. The public and the private index are separate `Store`s.

mod analysis;
pub mod filters;
mod listing;
mod query;
mod schema;
mod search;
mod suggest;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use tantivy::directory::MmapDirectory;
use tantivy::index::SegmentId;
use tantivy::indexer::LogMergePolicy;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

use common::{DeleteRequest, IngestDocument};

use self::analysis::{NEUTRAL, SLOTS, analyzer, slot, title_keys, url_words};
use self::filters::Memberships;
use self::schema::{Fields, schema, upgrade, write_version};
use crate::links::Links;

pub use self::listing::MAX_PAGES;

/// Writer heap for the Pi target (plan section 2.2). It is a ceiling, reached only by large
/// batches; tantivy needs at least 15 MB per thread.
const WRITER_HEAP_BYTES: usize = 50_000_000;
/// Longest `ETag` or `Last-Modified` stored; real ones are tens of bytes, and `GET /pages`
/// answers up to `MAX_PAGES` records with them.
const MAX_VALIDATOR_BYTES: usize = 1024;
/// Share of deleted pages in a segment above which it is merged (D0045): a filter's rebuild
/// deletes many pages at once, and tantivy's default of 1.0 kept their old copies until enough
/// segments gathered.
const DELETED_RATIO_BEFORE_MERGE: f32 = 0.3;

pub struct Store {
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter>,
    /// Pages ingested since the last commit; changed only under the writer lock.
    pending: AtomicUsize,
    /// Pending pages that make an ingest commit (`MYRIAD_INDEX_COMMIT_PAGES`).
    commit_pages: usize,
    fields: Fields,
    /// Node snippet cap in characters (`MYRIAD_SNIPPET_MAX_CHARS`).
    snippet_cap: usize,
    /// Pages per language slot of each segment, for `SlotStatistics`; segments never change.
    slot_docs: Mutex<HashMap<SegmentId, [u64; SLOTS.len()]>>,
    /// Anchor text and linking hosts (D0042), when either is on; the public index only.
    links: Option<Links>,
    /// The words of page URLs are indexed and searched (`MYRIAD_URL_WORDS`).
    url_words: bool,
    /// Where the index lives, for its free space.
    dir: PathBuf,
    /// The filters whose membership pages carry as terms (D0045); empty on the private index.
    memberships: RwLock<Arc<Memberships>>,
}

/// The parts one indexed page is written from: a crawl's document or a page's stored fields.
struct Page<'a> {
    id: &'a str,
    url: &'a str,
    title: &'a str,
    /// The searchable text.
    text: &'a str,
    snippet_text: &'a str,
    description: Option<&'a str>,
    slot: usize,
    max_snippet_chars: Option<u64>,
    crawled_at: u64,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    /// Anchor words and linking hosts, when the store counts links.
    anchors: Option<(&'a str, u64)>,
}

impl Store {
    /// `commit_pages` pending pages make an ingest commit; below that, `commit_pending` does.
    pub fn open(dir: &Path, snippet_cap: usize, commit_pages: usize) -> tantivy::Result<Store> {
        std::fs::create_dir_all(dir)?;
        let directory = MmapDirectory::open(dir)?;
        if Index::exists(&directory)? {
            upgrade(&directory)?;
        }
        let index = Index::open_or_create(directory.clone(), schema())?;
        // Records the version this code writes, so the next open needs no schema comparison.
        write_version(&directory)?;
        // Analyzers are not persisted with the index, so they are registered on every open.
        for (slot, (_, name, _)) in SLOTS.iter().enumerate() {
            index.tokenizers().register(name, analyzer(slot));
        }
        let fields = Fields::new(&index.schema())?;
        let writer: IndexWriter = index.writer_with_num_threads(1, WRITER_HEAP_BYTES)?;
        let mut merges = LogMergePolicy::default();
        merges.set_del_docs_ratio_before_merge(DELETED_RATIO_BEFORE_MERGE);
        writer.set_merge_policy(Box::new(merges));
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Store {
            index,
            reader,
            writer: Mutex::new(writer),
            pending: AtomicUsize::new(0),
            commit_pages,
            fields,
            snippet_cap,
            slot_docs: Mutex::default(),
            links: None,
            url_words: false,
            dir: dir.to_owned(),
            memberships: RwLock::default(),
        })
    }

    /// The filters held as terms now; searches and ingests take this snapshot.
    pub fn memberships(&self) -> Arc<Memberships> {
        Arc::clone(&self.memberships.read().unwrap())
    }

    /// Replaces the filters held as terms; pages ingested from now on carry their terms.
    pub fn set_memberships(&self, memberships: Memberships) {
        *self.memberships.write().unwrap() = Arc::new(memberships);
    }

    /// The store with URL words on: pages ingested from now on carry them, and searches match
    /// them.
    pub fn with_url_words(mut self, on: bool) -> Store {
        self.url_words = on;
        self
    }

    /// The store with the link signals of `links` on.
    pub fn with_links(mut self, links: Links) -> Store {
        self.links = Some(links);
        self
    }

    /// Free bytes of the file system this index is on; `None` when unreadable.
    pub fn free_bytes(&self) -> Option<u64> {
        common::disk::free_bytes(&self.dir)
    }

    #[cfg(test)]
    pub fn links(&self) -> Option<&Links> {
        self.links.as_ref()
    }

    /// Adds the page under `id` to the writer, replacing an earlier version, and commits once
    /// `commit_pages` pages are pending. Below that the page becomes searchable at the next
    /// `commit_pending`, and is lost if the process dies first: a commit is an fsync and a new
    /// segment, too costly per page at crawl rates.
    pub fn ingest(&self, id: &str, document: &IngestDocument) -> tantivy::Result<()> {
        let anchors = self.links.as_ref().map(|links| {
            links.record(id, &document.links);
            links.of(id)
        });
        let page = Page {
            id,
            url: &document.url,
            title: &document.title,
            text: &document.text,
            snippet_text: &document.snippet_text,
            description: document.description.as_deref(),
            slot: slot(document.language),
            max_snippet_chars: document.max_snippet_chars.map(u64::from),
            crawled_at: document.crawled_at,
            etag: document.etag.as_deref(),
            last_modified: document.last_modified.as_deref(),
            anchors: anchors
                .as_ref()
                .map(|(words, hosts)| (words.as_str(), *hosts)),
        };
        let doc = self.document(&page, &self.memberships().terms(id));
        let f = &self.fields;
        let mut writer = self.writer.lock()?;
        writer.delete_term(Term::from_field_text(f.id, id));
        if let Err(err) = writer.add_document(doc) {
            self.restart_writer(&mut writer);
            return Err(err);
        }
        if self.pending.fetch_add(1, Ordering::Relaxed) + 1 >= self.commit_pages {
            self.commit(&mut writer)?;
        }
        Ok(())
    }

    /// The document of `page` with the filter terms `terms`: what an ingest writes, and what a
    /// rebuild writes again from the stored fields (`filters::rebuild`).
    fn document(&self, page: &Page, terms: &[&str]) -> TantivyDocument {
        let f = &self.fields;
        let (id, slot) = (page.id, page.slot);
        let mut doc = TantivyDocument::new();
        doc.add_text(f.id, id);
        let host = host(id);
        doc.add_text(f.host, host);
        if let Ok(domain) = common::domain_id(host) {
            doc.add_text(f.domain, domain);
        }
        doc.add_text(f.url, page.url);
        doc.add_text(f.title, page.title);
        doc.add_text(f.snippet_text, page.snippet_text);
        if page.text != page.snippet_text {
            doc.add_text(f.body_text, page.text);
        }
        if let Some(description) = page.description {
            doc.add_text(f.description, description);
        }
        doc.add_text(f.language, SLOTS[slot].1);
        if let Some(max) = page.max_snippet_chars {
            doc.add_u64(f.max_snippet_chars, max);
        }
        doc.add_u64(f.crawled_at, page.crawled_at);
        doc.add_text(f.titles[slot], page.title);
        doc.add_text(f.bodies[slot], page.text);
        // Neutral-slot pages already hold their words unstemmed.
        if slot != NEUTRAL {
            doc.add_text(f.spell, page.title);
            doc.add_text(f.spell, page.text);
        }
        if self.url_words {
            let words = url_words(id);
            if !words.is_empty() {
                doc.add_text(f.urls[slot], words);
            }
        }
        for key in title_keys(page.title) {
            doc.add_text(f.title_key, key);
        }
        if let Some((words, hosts)) = page.anchors {
            if !words.is_empty() {
                doc.add_text(f.anchors[slot], words);
                // At most 500 bytes (`links::MAX_ANCHOR_CHARS_PER_TARGET`).
                doc.add_text(f.anchor_text, words);
            }
            if hosts > 0 {
                doc.add_u64(f.linking_hosts, hosts);
            }
        }
        // A cut validator would never match; an overlong one is left out, and the revisit is
        // unconditional.
        for (field, value) in [(f.etag, page.etag), (f.last_modified, page.last_modified)] {
            if let Some(value) = value.filter(|v| v.len() <= MAX_VALIDATOR_BYTES) {
                doc.add_text(field, value);
            }
        }
        for term in terms {
            doc.add_text(f.filters, term);
        }
        doc
    }

    /// Commits the pages ingested since the last commit, if any, so they become searchable.
    pub fn commit_pending(&self) -> tantivy::Result<()> {
        let mut writer = self.writer.lock()?;
        if self.pending.load(Ordering::Relaxed) > 0 {
            self.commit(&mut writer)?;
        }
        Ok(())
    }

    /// Deletes the pages by page id and every page of the domain ids, and commits at once, with
    /// any pending pages: a blocked page must stop being served.
    pub fn delete(&self, request: &DeleteRequest) -> tantivy::Result<()> {
        let f = &self.fields;
        let mut writer = self.writer.lock()?;
        for id in &request.pages {
            writer.delete_term(Term::from_field_text(f.id, id));
        }
        for domain in &request.domains {
            writer.delete_term(Term::from_field_text(f.domain, domain));
        }
        self.commit(&mut writer)
    }

    /// Deletes every page whose `page:` id or `domain:` id `blocked` holds (a
    /// block release applied by the index itself, whatever crawler ingested the page), and
    /// commits; the number of pages deleted. The ids are read from the `id` and `domain` terms
    /// under the writer lock, so no ingest slips in between reading and deleting; pending pages
    /// are committed first, as the reader would not see their terms.
    pub fn purge(&self, mut blocked: impl FnMut(&str) -> bool) -> tantivy::Result<u64> {
        let f = &self.fields;
        let mut writer = self.writer.lock()?;
        if self.pending.load(Ordering::Relaxed) > 0 {
            self.commit(&mut writer)?;
        }
        let searcher = self.reader.searcher();
        let mut held = 0;
        for segment in searcher.segment_readers() {
            for (field, kind) in [(f.id, "page"), (f.domain, "domain")] {
                let index = segment.inverted_index(field)?;
                let mut terms = index.terms().stream()?;
                while terms.advance() {
                    // Terms of pages deleted before stay until a merge; deleting again is no error.
                    let Ok(value) = std::str::from_utf8(terms.key()) else {
                        continue;
                    };
                    if blocked(&format!("{kind}:{value}")) {
                        writer.delete_term(Term::from_field_text(field, value));
                        held += 1;
                    }
                }
            }
        }
        if held == 0 {
            return Ok(0);
        }
        self.commit(&mut writer)?;
        Ok(searcher.num_docs() - self.reader.searcher().num_docs())
    }

    /// False once a panic while writing poisoned the writer lock: every later write fails, and
    /// only a restart brings the index back (D0010).
    pub fn writable(&self) -> bool {
        !self.writer.is_poisoned()
    }

    /// Poisons the writer lock as a panic inside tantivy would.
    #[cfg(test)]
    pub(crate) fn poison_writer(&self) {
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _writer = self.writer.lock().unwrap();
                    panic!("panic while writing, on purpose");
                })
                .join();
        });
    }

    /// Commits everything in `writer`, the locked writer, and makes it searchable.
    fn commit(&self, writer: &mut IndexWriter) -> tantivy::Result<()> {
        if let Err(err) = writer.commit() {
            self.restart_writer(writer);
            return Err(err);
        }
        self.pending.store(0, Ordering::Relaxed);
        self.reader.reload()
    }

    /// After a failed write (a full disk) tantivy's indexing thread is gone: later pages are
    /// accepted into a queue nobody reads and a commit saves nothing. A rollback starts new
    /// threads and drops the uncommitted pages, which the dead thread had lost anyway.
    fn restart_writer(&self, writer: &mut IndexWriter) {
        let lost = self.pending.swap(0, Ordering::Relaxed);
        match writer.rollback() {
            Ok(_) => tracing::warn!(
                "index writer restarted after a failed write; {lost} uncommitted pages dropped"
            ),
            Err(err) => tracing::error!("index writer restart failed: {err}"),
        }
    }
}

/// Host of a canonical page id (`host[:port]/path`), without the port.
pub(crate) fn host(id: &str) -> &str {
    let authority = id.split('/').next().unwrap_or(id);
    match authority.find(']') {
        Some(end) if authority.starts_with('[') => &authority[..=end],
        _ => authority.split(':').next().unwrap_or(authority),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::testutil::store::{add, open, page, urls};

    #[test]
    fn host_of_a_page_id_has_no_port() {
        assert_eq!(host("example.test/a"), "example.test");
        assert_eq!(host("example.test:8080/a?b=c"), "example.test");
        assert_eq!(host("[::1]:8080/"), "[::1]");
        assert_eq!(host("[::1]/x"), "[::1]");
        assert_eq!(host("127.0.0.1:7100/wiki/a"), "127.0.0.1");
    }

    #[test]
    fn delete_removes_pages_by_id_and_by_domain() {
        let (_dir, store) = open();
        for url in [
            "https://a.example.test/1",
            "https://b.example.test/2",
            "https://other.test/3",
            "https://other.test/4",
            "http://127.0.0.1:8080/5",
        ] {
            add(&store, &page(url, "T", "word", None));
        }
        store
            .delete(&DeleteRequest {
                pages: vec!["other.test/3".into(), "absent.test/9".into()],
                domains: vec!["example.test".into()],
            })
            .unwrap();
        let mut left = urls(&store, "word");
        left.sort();
        assert_eq!(left, ["http://127.0.0.1:8080/5", "https://other.test/4"]);
        store
            .delete(&DeleteRequest {
                pages: vec![],
                domains: vec!["127.0.0.1".into()],
            })
            .unwrap();
        assert_eq!(urls(&store, "word"), ["https://other.test/4"]);
    }

    #[test]
    fn purge_deletes_the_pages_and_domains_held_and_counts_them() {
        let (_dir, store) = open();
        for url in [
            "https://a.example.test/1",
            "https://b.example.test/2",
            "https://other.test/3",
            "https://other.test/4",
            "http://127.0.0.1:8080/5",
        ] {
            add(&store, &page(url, "T", "word", None));
        }
        // An earlier delete leaves its terms until a merge; they are not counted again.
        store
            .delete(&DeleteRequest {
                pages: vec!["other.test/4".into()],
                domains: vec![],
            })
            .unwrap();
        let held = [
            "domain:example.test",
            "page:other.test/4",
            "page:127.0.0.1:8080/5",
        ];
        let mut asked = Vec::new();
        let purged = store.purge(|id| {
            asked.push(id.to_owned());
            held.contains(&id)
        });
        assert_eq!(purged.unwrap(), 3);
        assert_eq!(urls(&store, "word"), ["https://other.test/3"]);
        // Both kinds of id are offered, with their prefixes.
        assert!(asked.contains(&"page:other.test/3".to_owned()), "{asked:?}");
        assert!(asked.contains(&"domain:other.test".to_owned()), "{asked:?}");
        assert_eq!(store.purge(|id| held.contains(&id)).unwrap(), 0);
    }

    #[test]
    fn purge_deletes_pending_pages_too() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), 160, 100).unwrap();
        for url in ["https://slop.test/1", "https://fine.test/2"] {
            add(&store, &page(url, "T", "word", None));
        }
        assert!(urls(&store, "word").is_empty(), "pending");
        assert_eq!(store.purge(|id| id == "domain:slop.test").unwrap(), 1);
        assert_eq!(urls(&store, "word"), ["https://fine.test/2"]);
    }

    /// A read-only directory fails a commit as a full disk does.
    #[test]
    fn a_commit_that_fails_leaves_a_writer_that_works_once_writes_do() {
        use std::fs::{Permissions, set_permissions};
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), 160, 100).unwrap();
        add(&store, &page("https://a.test/1", "T", "kept", None));
        store.commit_pending().unwrap();
        add(&store, &page("https://a.test/2", "T", "lost", None));
        set_permissions(dir.path(), Permissions::from_mode(0o555)).unwrap();
        let failed = store.commit_pending();
        set_permissions(dir.path(), Permissions::from_mode(0o755)).unwrap();
        if failed.is_ok() {
            return; // root ignores the mode
        }
        add(&store, &page("https://a.test/3", "T", "after", None));
        store.commit_pending().unwrap();
        assert_eq!(urls(&store, "after"), ["https://a.test/3"]);
        assert_eq!(urls(&store, "kept"), ["https://a.test/1"]);
        assert!(urls(&store, "lost").is_empty());
    }

    #[test]
    fn pages_committed_by_commit_pending_survive_a_reopen_and_pending_ones_do_not() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), 160, 100).unwrap();
        add(&store, &page("https://a.test/1", "T", "kept", None));
        store.commit_pending().unwrap();
        add(&store, &page("https://a.test/2", "T", "lost", None));
        drop(store);
        let store = Store::open(dir.path(), 160, 100).unwrap();
        assert_eq!(urls(&store, "kept"), ["https://a.test/1"]);
        assert!(urls(&store, "lost").is_empty());
    }
}
