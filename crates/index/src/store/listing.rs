//! What a store holds, for `GET /stats`, `POST /pages/known` and the crawler's revisit list.

use std::collections::BinaryHeap;

use tantivy::collector::Count;
use tantivy::columnar::TermOrdHit;
use tantivy::query::TermQuery;
use tantivy::schema::{IndexRecordOption, Value};
use tantivy::{DocAddress, DocId, Searcher, TantivyDocument, Term};

use common::PageRecord;

use super::Store;

/// Most records one `GET /pages` answers.
pub const MAX_PAGES: usize = 1_000;

impl Store {
    /// Committed pages, deleted ones left out; pages waiting for their commit are not counted.
    pub fn pages(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// The canonical page ids of `ids` that are committed pages, in the order given.
    pub fn known(&self, ids: &[String]) -> tantivy::Result<Vec<String>> {
        let searcher = self.reader.searcher();
        let mut known = Vec::new();
        for id in ids {
            let term = Term::from_field_text(self.fields.id, id);
            let query = TermQuery::new(term, IndexRecordOption::Basic);
            // Counts live pages only: a deleted page's term stays until a merge.
            if searcher.search(&query, &Count)? > 0 {
                known.push(id.clone());
            }
        }
        Ok(known)
    }

    /// Committed pages crawled before `before` (Unix seconds), in `(crawled_at, id)` order and
    /// past `after` in that order, at most `limit`: the crawler's revisit list. Reads the fast
    /// `crawled_at` of every page and decodes ids and documents only for the pages kept.
    pub fn pages_before(
        &self,
        before: u64,
        after: Option<(u64, &str)>,
        limit: usize,
    ) -> tantivy::Result<Vec<PageRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let searcher = self.reader.searcher();
        // The latest kept page on top, so it is the one to drop.
        let mut kept: BinaryHeap<(u64, String, DocAddress)> = BinaryHeap::new();
        for (ord, segment) in searcher.segment_readers().iter().enumerate() {
            let segment_ord = u32::try_from(ord).expect("tantivy numbers segments with u32");
            let crawled = segment.fast_fields().column_opt::<u64>("crawled_at")?;
            let Some(ids) = segment.fast_fields().str("id")? else {
                continue;
            };
            // Within a segment ids compare as their term ordinals, so ids are decoded only for
            // the segment's oldest `limit` pages, in one pass over its dictionary; decoding one
            // id costs microseconds.
            let after = match after {
                Some((at, id)) => Some(match ids.dictionary().term_ord_or_next(id)? {
                    TermOrdHit::Exact(ord) => (at, ord + 1),
                    TermOrdHit::Next(ord) => (at, ord),
                }),
                None => None,
            };
            let latest = kept
                .peek()
                .filter(|_| kept.len() >= limit)
                .map(|kept| kept.0);
            let mut oldest: BinaryHeap<(u64, u64, DocId)> = BinaryHeap::new();
            let alive = segment.alive_bitset();
            for doc in 0..segment.max_doc() {
                if alive.is_some_and(|alive| !alive.is_alive(doc)) {
                    continue;
                }
                // Pages ingested before the upgrade (`schema::upgrade`) have no fast value.
                let at = crawled.as_ref().and_then(|c| c.first(doc)).unwrap_or(0);
                let Some(id) = ids.term_ords(doc).next() else {
                    continue;
                };
                let page = (at, id, doc);
                if at >= before
                    || after.is_some_and(|after| (at, id) < after)
                    || latest.is_some_and(|latest| at > latest)
                    || oldest.len() >= limit && oldest.peek().is_some_and(|top| page > *top)
                {
                    continue;
                }
                oldest.push(page);
                if oldest.len() > limit {
                    oldest.pop();
                }
            }
            let mut oldest = oldest.into_vec();
            oldest.sort_unstable_by_key(|&(_, id, _)| id);
            let ords: Vec<u64> = oldest.iter().map(|&(_, id, _)| id).collect();
            let mut pages = oldest.into_iter();
            ids.dictionary().sorted_ords_to_term_cb(&ords, |id| {
                if let Some((at, _, doc)) = pages.next() {
                    let id = String::from_utf8_lossy(id).into_owned();
                    kept.push((at, id, DocAddress::new(segment_ord, doc)));
                    if kept.len() > limit {
                        kept.pop();
                    }
                }
            })?;
        }
        self.records(&searcher, kept)
    }

    /// The records of the kept pages, oldest first, read from their stored documents.
    fn records(
        &self,
        searcher: &Searcher,
        kept: BinaryHeap<(u64, String, DocAddress)>,
    ) -> tantivy::Result<Vec<PageRecord>> {
        let f = &self.fields;
        kept.into_sorted_vec()
            .into_iter()
            .map(|(crawled_at, id, address)| {
                let doc: TantivyDocument = searcher.doc(address)?;
                let text = |field| {
                    doc.get_first(field)
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                };
                Ok(PageRecord {
                    id,
                    url: text(f.url).unwrap_or_default(),
                    crawled_at,
                    etag: text(f.etag),
                    last_modified: text(f.last_modified),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
