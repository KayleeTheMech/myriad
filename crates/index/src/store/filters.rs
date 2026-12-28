//! Filter membership stored in the public index (D0045): a page carries one `filters` term per
//! filter that holds its `page:` id, for the filters the engine marks `in_index`. A filter's
//! `domain:` entries are never written into pages; searches apply them as a condition on the
//! `domain` field. When a filter's membership changes, the pages whose term differs are rebuilt
//! from their stored fields, with no fetch.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tantivy::schema::{IndexRecordOption, Value};
use tantivy::{DocAddress, DocSet, Searcher, SegmentReader, TERMINATED, TantivyDocument, Term};

use common::FilterTerms;
use common::bloom::Bloom;

use super::analysis::{NEUTRAL, SLOTS};
use super::{Page, Store};
use crate::own_filters::Entries;

/// Pages rebuilt per commit; the writer lock is let go between chunks, so an ingest waits for at
/// most one chunk.
const CHUNK: usize = 1_000;
/// Bytes one rebuilt page writes before merges: 6.6 KB measured on the English Wikipedia sample
/// (`measure_filter_terms_on_the_wikipedia_sample`), rounded up. A reconcile needs twice that
/// free per page, for the merge after it.
const REBUILD_BYTES_PER_PAGE: u64 = 7 * 1024;

/// Where a filter's membership comes from.
pub enum Source {
    /// The exact entries the node's own filters service sent (`PUT /own-filters`): page ids
    /// without `page:`.
    Ids {
        version: u64,
        pages: Arc<HashSet<String>>,
    },
    /// The release's Bloom filter, for a filter this node holds no entries of: a page belongs
    /// when its id tests positive ("probably").
    Bloom(Arc<Bloom>),
}

/// One filter held as terms.
pub struct Termed {
    /// `<holder key>/<the host's name for it>` (`SubscribedRelease::term`).
    pub term: String,
    pub source: Source,
    /// Domain ids, without `domain:`, the filter holds: a search's condition on `domain`.
    pub domains: Arc<HashSet<String>>,
    /// Every page carries the term `source` gives it, so searches may rely on the terms.
    applied: AtomicBool,
}

impl Termed {
    /// A filter of the node's own filters service, from its entries.
    pub fn from_ids(term: String, entries: &Entries) -> Termed {
        Termed {
            term,
            source: Source::Ids {
                version: entries.version,
                pages: Arc::clone(&entries.pages),
            },
            domains: Arc::clone(&entries.domains),
            applied: AtomicBool::new(false),
        }
    }

    /// A filter tested by its Bloom filter, holding `domains` among the index's domains
    /// ([`Store::domains_held`]).
    pub fn from_bloom(term: String, bloom: Arc<Bloom>, domains: HashSet<String>) -> Termed {
        Termed {
            term,
            source: Source::Bloom(bloom),
            domains: Arc::new(domains),
            applied: AtomicBool::new(false),
        }
    }

    /// Whether the filter holds the page `id` (a canonical page id). Unlabelable ids are never
    /// held, as in the per-page test (`ranking::Labels::states`).
    pub fn holds_page(&self, id: &str) -> bool {
        let page = format!("page:{id}");
        if common::is_unlabelable(&page) {
            return false;
        }
        match &self.source {
            Source::Ids { pages, .. } => pages.contains(id),
            Source::Bloom(bloom) => bloom.contains(&page),
        }
    }

    pub fn applied(&self) -> bool {
        self.applied.load(Ordering::Relaxed)
    }

    pub fn mark_applied(&self) {
        self.applied.store(true, Ordering::Relaxed);
    }

    /// The release the membership comes from.
    pub fn version(&self) -> u64 {
        match &self.source {
            Source::Ids { version, .. } => *version,
            Source::Bloom(bloom) => bloom.manifest().version,
        }
    }

    /// Whether `self` gives every page the membership `earlier` gave it, so terms written for
    /// `earlier` stay right: the same entries, or the same release's Bloom filter. A new Bloom
    /// filter always counts as a change; its reconcile then finds which pages, if any, differ.
    pub fn same_pages(&self, earlier: &Termed) -> bool {
        match (&self.source, &earlier.source) {
            (Source::Ids { pages: a, .. }, Source::Ids { pages: b, .. }) => {
                Arc::ptr_eq(a, b) || a == b
            }
            (Source::Bloom(a), Source::Bloom(b)) => {
                Arc::ptr_eq(a, b) || a.manifest() == b.manifest()
            }
            _ => false,
        }
    }

    /// `self`, applied when `earlier` was and gives every page the same membership.
    pub fn after(self, earlier: Option<&Termed>) -> Termed {
        if earlier.is_some_and(|earlier| earlier.applied() && self.same_pages(earlier)) {
            self.mark_applied();
        }
        self
    }
}

/// The filters the public index holds as terms.
#[derive(Default)]
pub struct Memberships {
    filters: Vec<Termed>,
}

impl Memberships {
    pub fn new(filters: Vec<Termed>) -> Memberships {
        Memberships { filters }
    }

    pub fn filters(&self) -> &[Termed] {
        &self.filters
    }

    pub fn get(&self, term: &str) -> Option<&Termed> {
        self.filters.iter().find(|filter| filter.term == term)
    }

    /// The terms of the filters that hold the page `id`.
    pub fn terms(&self, id: &str) -> Vec<&str> {
        self.filters
            .iter()
            .filter(|filter| filter.holds_page(id))
            .map(|filter| filter.term.as_str())
            .collect()
    }
}

impl Store {
    /// The domains of the index, without `domain:`, that `bloom` holds; unlabelable ones never.
    /// Terms of deleted pages count until a merge, which only adds a condition that matches
    /// nothing.
    pub fn domains_held(&self, bloom: &Bloom) -> tantivy::Result<HashSet<String>> {
        let searcher = self.reader.searcher();
        let (mut tested, mut held) = (HashSet::new(), HashSet::new());
        for segment in searcher.segment_readers() {
            let index = segment.inverted_index(self.fields.domain)?;
            let mut terms = index.terms().stream()?;
            while terms.advance() {
                let Ok(domain) = std::str::from_utf8(terms.key()) else {
                    continue;
                };
                if !tested.insert(domain.to_owned()) {
                    continue;
                }
                let id = format!("domain:{domain}");
                if !common::is_unlabelable(&id) && bloom.contains(&id) {
                    held.insert(domain.to_owned());
                }
            }
        }
        Ok(held)
    }

    /// Brings every committed page's term of filter `term` in line with its membership: the
    /// pages whose term differs are rebuilt from their stored fields with all their filters'
    /// terms, in chunks of [`CHUNK`], each committed. The number of pages rebuilt, or `None`
    /// when the free space is short of what the rebuild writes; then nothing is written and the
    /// caller keeps the filter off the terms. Pending pages are committed first: the reader
    /// would not see them, and a failed rebuild commit must not drop them.
    pub fn reconcile(&self, term: &str) -> tantivy::Result<Option<u64>> {
        let memberships = self.memberships();
        let Some(filter) = memberships.get(term) else {
            return Ok(Some(0));
        };
        self.commit_pending()?;
        let searcher = self.reader.searcher();
        let mut stale = Vec::new();
        for segment in searcher.segment_readers() {
            stale.extend(self.stale_pages(segment, filter)?);
        }
        let needed = stale.len() as u64 * REBUILD_BYTES_PER_PAGE * 2;
        if let Some(free) = self.free_bytes().filter(|free| *free < needed) {
            tracing::warn!(
                filter = term,
                pages = stale.len(),
                free,
                needed,
                "too little free space to rebuild the pages of a filter; its terms are not used"
            );
            return Ok(None);
        }
        let mut rebuilt = 0;
        for chunk in stale.chunks(CHUNK) {
            rebuilt += self.rebuild(chunk)?;
        }
        Ok(Some(rebuilt))
    }

    /// The ids of the live pages of `segment` whose term of `filter` differs from its membership.
    fn stale_pages(
        &self,
        segment: &SegmentReader,
        filter: &Termed,
    ) -> tantivy::Result<Vec<String>> {
        let Some(ids) = segment.fast_fields().str("id")? else {
            return Ok(Vec::new());
        };
        // One membership test per id, read in one stream of the column's dictionary.
        let mut wanted = vec![false; ids.num_terms()];
        let mut terms = ids.dictionary().stream()?;
        while terms.advance() {
            if let (Ok(id), Some(slot)) = (
                std::str::from_utf8(terms.key()),
                usize::try_from(terms.term_ord())
                    .ok()
                    .and_then(|ord| wanted.get_mut(ord)),
            ) {
                *slot = filter.holds_page(id);
            }
        }
        // Segments from before schema version 5 have no column: no page there carries a term.
        let filters = segment.fast_fields().str("filters")?;
        let ord = match &filters {
            Some(filters) => filters.dictionary().term_ord(&filter.term)?,
            None => None,
        };
        let alive = segment.alive_bitset();
        let mut stale = Vec::new();
        for doc in 0..segment.max_doc() {
            if alive.is_some_and(|alive| alive.is_deleted(doc)) {
                continue;
            }
            let Some(id_ord) = ids.term_ords(doc).next() else {
                continue;
            };
            let has = match (&filters, ord) {
                (Some(filters), Some(ord)) => filters.term_ords(doc).any(|o| o == ord),
                _ => false,
            };
            let want = usize::try_from(id_ord)
                .ok()
                .and_then(|ord| wanted.get(ord))
                .copied()
                .unwrap_or(false);
            if has != want {
                let mut id = String::new();
                ids.ord_to_str(id_ord, &mut id)?;
                stale.push(id);
            }
        }
        Ok(stale)
    }

    /// Rebuilds the live pages of `ids` whose filter terms differ from the ones the filters held
    /// now give them, under the writer lock, and commits; the number rebuilt. Each page is read
    /// again under the lock, so a page ingested since the scan keeps its new content.
    fn rebuild(&self, ids: &[String]) -> tantivy::Result<u64> {
        let f = &self.fields;
        let mut writer = self.writer.lock()?;
        if self.pending.load(Ordering::Relaxed) > 0 {
            self.commit(&mut writer)?;
        }
        let searcher = self.reader.searcher();
        let memberships = self.memberships();
        let mut rebuilt = 0;
        for id in ids {
            let Some(address) = live(&searcher, f.id, id)? else {
                continue;
            };
            let segment = searcher.segment_reader(address.segment_ord);
            let mut terms = memberships.terms(id);
            let mut has = carried_terms(segment, address.doc_id)?;
            terms.sort_unstable();
            has.sort_unstable();
            if has == terms {
                continue;
            }
            let stored: TantivyDocument = searcher.doc(address)?;
            let hosts = segment
                .fast_fields()
                .column_opt::<u64>("linking_hosts")?
                .and_then(|column| column.first(address.doc_id))
                .unwrap_or(0);
            let Some(doc) = self.rebuilt(&stored, hosts, &terms) else {
                continue;
            };
            writer.delete_term(Term::from_field_text(f.id, id));
            if let Err(err) = writer.add_document(doc) {
                self.restart_writer(&mut writer);
                return Err(err);
            }
            rebuilt += 1;
        }
        if rebuilt > 0 {
            self.commit(&mut writer)?;
        }
        Ok(rebuilt)
    }

    /// The document `stored` was written from, with the filter terms `terms`. The searchable
    /// text is `body_text` where stored, else `snippet_text`; anchor words come from `Links`,
    /// else from `anchor_text`, and the linking hosts from `Links`, else from the page's column
    /// (`hosts`). `None` for a document without an id.
    fn rebuilt(
        &self,
        stored: &TantivyDocument,
        hosts: u64,
        terms: &[&str],
    ) -> Option<TantivyDocument> {
        let f = &self.fields;
        let text = |field| stored.get_first(field).and_then(|v| v.as_str());
        let number = |field| stored.get_first(field).and_then(|v| v.as_u64());
        let id = text(f.id)?;
        let snippet_text = text(f.snippet_text).unwrap_or_default();
        let remembered = self.links.as_ref().map(|links| links.of(id));
        let anchors = remembered.as_ref().map(|(words, remembered_hosts)| {
            let words = if words.is_empty() {
                text(f.anchor_text).unwrap_or_default()
            } else {
                words.as_str()
            };
            let hosts = if *remembered_hosts > 0 {
                *remembered_hosts
            } else {
                hosts
            };
            (words, hosts)
        });
        let page = Page {
            id,
            url: text(f.url).unwrap_or_default(),
            title: text(f.title).unwrap_or_default(),
            text: text(f.body_text).unwrap_or(snippet_text),
            snippet_text,
            description: text(f.description),
            slot: text(f.language)
                .and_then(|code| SLOTS.iter().position(|(_, name, _)| *name == code))
                .unwrap_or(NEUTRAL),
            max_snippet_chars: number(f.max_snippet_chars),
            crawled_at: number(f.crawled_at).unwrap_or(0),
            etag: text(f.etag),
            last_modified: text(f.last_modified),
            anchors,
        };
        Some(self.document(&page, terms))
    }

    /// Each filter held as terms, with the committed pages carrying its term, for `GET /stats`.
    pub fn filter_terms(&self) -> tantivy::Result<Vec<FilterTerms>> {
        let searcher = self.reader.searcher();
        let memberships = self.memberships();
        let mut out = Vec::new();
        for filter in memberships.filters() {
            let term = Term::from_field_text(self.fields.filters, &filter.term);
            let mut pages = 0;
            for segment in searcher.segment_readers() {
                let index = segment.inverted_index(self.fields.filters)?;
                let Some(mut postings) = index.read_postings(&term, IndexRecordOption::Basic)?
                else {
                    continue;
                };
                let alive = segment.alive_bitset();
                let mut doc = postings.doc();
                while doc != TERMINATED {
                    if alive.is_none_or(|alive| alive.is_alive(doc)) {
                        pages += 1;
                    }
                    doc = postings.advance();
                }
            }
            let (holder_key, name) = filter.term.split_once('/').unwrap_or(("", &filter.term));
            out.push(FilterTerms {
                holder_key: holder_key.to_owned(),
                filter: name.to_owned(),
                version: filter.version(),
                // The wire value for a Bloom-tested filter stays `filter` (common::FilterTerms).
                source: match filter.source {
                    Source::Ids { .. } => "ids",
                    Source::Bloom(_) => "filter",
                }
                .to_owned(),
                applied: filter.applied(),
                pages,
                domains: filter.domains.len() as u64,
            });
        }
        Ok(out)
    }
}

/// The live page under `id`, if any.
pub(super) fn live(
    searcher: &Searcher,
    field: tantivy::schema::Field,
    id: &str,
) -> tantivy::Result<Option<DocAddress>> {
    let term = Term::from_field_text(field, id);
    for (ord, segment) in searcher.segment_readers().iter().enumerate() {
        let index = segment.inverted_index(field)?;
        let Some(mut postings) = index.read_postings(&term, IndexRecordOption::Basic)? else {
            continue;
        };
        let alive = segment.alive_bitset();
        let mut doc = postings.doc();
        while doc != TERMINATED {
            if alive.is_none_or(|alive| alive.is_alive(doc)) {
                let ord = u32::try_from(ord).expect("tantivy numbers segments with u32");
                return Ok(Some(DocAddress::new(ord, doc)));
            }
            doc = postings.advance();
        }
    }
    Ok(None)
}

/// The filter terms a page carries now.
pub(super) fn carried_terms(
    segment: &SegmentReader,
    doc: tantivy::DocId,
) -> tantivy::Result<Vec<String>> {
    let Some(filters) = segment.fast_fields().str("filters")? else {
        return Ok(Vec::new());
    };
    let mut terms = Vec::new();
    for ord in filters.term_ords(doc) {
        let mut term = String::new();
        filters.ord_to_str(ord, &mut term)?;
        terms.push(term);
    }
    Ok(terms)
}

#[cfg(test)]
mod tests;
