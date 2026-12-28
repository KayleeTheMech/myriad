//! Searching a store: the query, its scoring per language slot, the ranking factors, and the
//! results with their snippets.

use std::collections::{BinaryHeap, HashMap};
use std::sync::PoisonError;

use tantivy::collector::TopDocs;
use tantivy::query::{
    Bm25StatisticsProvider, BooleanQuery, BoostQuery, ConstScoreQuery, EnableScoring, Occur, Query,
    QueryParser, RegexQuery, TermQuery, TermSetQuery,
};
use tantivy::query_grammar::{self, UserInputAst};
use tantivy::schema::{Field, IndexRecordOption, Value};
use tantivy::{DocAddress, DocId, Score, Searcher, SegmentReader, TantivyDocument, Term};

use common::SearchResult;
use common::query_guard::shallow;

use super::Store;
use super::analysis::{NEUTRAL, SLOTS, analyzer};
use super::query::{Reading, build, classic};
use super::schema::Fields;
use crate::links::Links;
use crate::ranking::{Choice, PageScore, Ranking, Tweak};
use crate::snippet;

/// Score factor of title fields over body fields.
const TITLE_BOOST: f32 = 2.0;
/// Factor of the exact-title match's BM25 score (`title_keys`), measured with
/// `make search-quality`.
const EXACT_TITLE_BOOST: f32 = 1.0;
/// Score factor of anchor text fields (D0042, off unless `MYRIAD_ANCHOR_TEXT`).
const ANCHOR_BOOST: f32 = 1.0;
/// Score factor of URL word fields (off unless `MYRIAD_URL_WORDS`), measured with
/// `make search-quality`.
const URL_BOOST: f32 = 0.5;
/// Pages a language slot needs before a term's rarity is taken within it alone
/// (`SlotStatistics`).
const MIN_SLOT_RARITY_PAGES: u64 = 1_000;

impl Store {
    /// Top `limit` pages for `query` in rank order, with snippets, and whether AND found nothing
    /// so the query ran as OR (D0038). `ranking` scales each page's score, with the
    /// search's own favor and disfavor filters if it chose them (`choice`).
    pub fn search_with(
        &self,
        query: &str,
        limit: usize,
        ranking: Option<&Ranking>,
        choice: Option<&Choice>,
    ) -> tantivy::Result<(Vec<SearchResult>, bool)> {
        let penalizer = ranking;
        let ranking = ranking.map(|ranking| (ranking, choice));
        let mut reading = Reading::default();
        // Syntax errors are ignored: the lenient parse keeps what it understood, and the errors
        // quote the query, which must not reach logs or replies (D0006). `shallow` bounds
        // the nesting the parser, `classic` and `build` recurse on; the re-fetch applies it too.
        let (ast, _errors) = query_grammar::parse_query_lenient(&shallow(query));
        let ast = classic(ast, false, &mut reading);
        // A query of exclusions only would list the whole index.
        let Some(ast) = ast.filter(|_| limit > 0 && !reading.positive.is_empty()) else {
            return Ok((Vec::new(), false));
        };
        // Built once for both runs: compiling the regexes is the costly part.
        let prefixes = self.prefix_queries(&reading.prefixes)?;
        let terms = reading.positive.join(" ");
        let searcher = self.reader.searcher();
        let query = self.query(&ast, &prefixes, &terms, true);
        let mut hits = self.top(&searcher, query.as_ref(), limit, ranking)?;
        let mut or_fallback = false;
        if hits.is_empty() {
            let query = self.query(&ast, &prefixes, &terms, false);
            hits = self.top(&searcher, query.as_ref(), limit, ranking)?;
            or_fallback = !hits.is_empty();
        }
        let results = hits
            .into_iter()
            .map(|(_score, address)| {
                let doc: TantivyDocument = searcher.doc(address)?;
                let mut result = self.result(&doc, &terms);
                result.slop_host = penalizer.is_some_and(|r| r.slop_penalized(&result.url));
                Ok(result)
            })
            .collect::<tantivy::Result<_>>()?;
        Ok((results, or_fallback))
    }

    /// [`Store::search_with`] without a choice of filters.
    #[cfg(test)]
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        ranking: Option<&Ranking>,
    ) -> tantivy::Result<(Vec<SearchResult>, bool)> {
        self.search_with(query, limit, ranking, None)
    }

    /// The query of `ast` over the title and body fields, with literals ANDed (`conjunction`) or
    /// ORed unless the query says, plus the exact-title match of `terms`, the query's positive
    /// words. `prefixes` holds the query of each prefix word of `ast`.
    fn query(
        &self,
        ast: &UserInputAst,
        prefixes: &HashMap<String, Box<dyn Query>>,
        terms: &str,
        conjunction: bool,
    ) -> Box<dyn Query> {
        let f = &self.fields;
        let anchors: &[Field] = match &self.links {
            Some(links) if links.anchor_text() => &f.anchors,
            _ => &[],
        };
        let urls: &[Field] = if self.url_words { &f.urls } else { &[] };
        let mut parser = QueryParser::for_index(
            &self.index,
            f.titles
                .iter()
                .chain(&f.bodies)
                .chain(anchors)
                .chain(urls)
                .copied()
                .collect(),
        );
        for url in urls {
            parser.set_field_boost(*url, URL_BOOST);
        }
        for title in f.titles {
            parser.set_field_boost(title, TITLE_BOOST);
        }
        for anchor in anchors {
            parser.set_field_boost(*anchor, ANCHOR_BOOST);
        }
        // Pages whose whole title is the query's words score more; the term's rarity makes a
        // title many pages share ("Home") count little.
        let exact = BoostQuery::new(
            Box::new(TermQuery::new(
                Term::from_field_text(f.title_key, terms),
                IndexRecordOption::Basic,
            )),
            EXACT_TITLE_BOOST,
        );
        Box::new(BooleanQuery::new(vec![
            (Occur::Must, build(ast, &parser, conjunction, prefixes)),
            (Occur::Should, Box::new(exact)),
        ]))
    }

    /// Per prefix word, pages with a word starting with it in any title or body field. The words
    /// are tokens of the neutral analyzer, alphanumerics only, so they need no regex escaping.
    /// Stemmed fields hold stems, so a prefix longer than a word's stem does not match it.
    fn prefix_queries(&self, words: &[String]) -> tantivy::Result<HashMap<String, Box<dyn Query>>> {
        let f = &self.fields;
        let titles = f.titles.map(|field| (field, TITLE_BOOST));
        let bodies = f.bodies.map(|field| (field, 1.0));
        let mut queries = HashMap::new();
        for word in words {
            if queries.contains_key(word) {
                continue;
            }
            let clauses = titles
                .iter()
                .chain(&bodies)
                .map(|&(field, boost)| {
                    // The error would quote the pattern, which is the user's word (D0006).
                    let regex =
                        RegexQuery::from_pattern(&format!("{word}.*"), field).map_err(|_| {
                            tantivy::TantivyError::InvalidArgument("prefix query".into())
                        })?;
                    let boosted: Box<dyn Query> = Box::new(BoostQuery::new(Box::new(regex), boost));
                    Ok((Occur::Should, boosted))
                })
                .collect::<tantivy::Result<_>>()?;
            let query: Box<dyn Query> = Box::new(BooleanQuery::new(clauses));
            queries.insert(word.clone(), query);
        }
        Ok(queries)
    }

    /// One run of `query`, scored with the slots' own statistics.
    fn top(
        &self,
        searcher: &Searcher,
        query: &dyn Query,
        limit: usize,
        ranking: Option<(&Ranking, Option<&Choice>)>,
    ) -> tantivy::Result<Vec<(Score, DocAddress)>> {
        let statistics = self.slot_statistics(searcher)?;
        match ranking {
            Some((ranking, choice)) => {
                let links = self.links.as_ref().filter(|l| l.hosts_boost() > 0.0);
                let tweak = ranking.tweak(searcher, choice, &self.memberships());
                let ranked = Ranked {
                    searcher,
                    statistics: &statistics,
                    limit,
                    links,
                };
                top_ranked(&ranked, query, tweak, &self.fields)
            }
            None => searcher.search_with_statistics_provider(
                query,
                &TopDocs::with_limit(limit).order_by_score(),
                &statistics,
            ),
        }
    }

    /// BM25 statistics per language slot (`SlotStatistics`), with each segment's slot counts
    /// read once.
    fn slot_statistics<'a>(&self, searcher: &'a Searcher) -> tantivy::Result<SlotStatistics<'a>> {
        let f = &self.fields;
        let mut per_slot = [0u64; SLOTS.len()];
        let mut cached = self
            .slot_docs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut seen = HashMap::new();
        for segment in searcher.segment_readers() {
            let id = segment.segment_id();
            let counts = match cached.get(&id) {
                Some(counts) => *counts,
                None => slot_counts(segment, f)?,
            };
            for (total, n) in per_slot.iter_mut().zip(counts) {
                *total += n;
            }
            seen.insert(id, counts);
        }
        // Segments merged away are dropped.
        *cached = seen;
        let all: u64 = searcher
            .segment_readers()
            .iter()
            .map(|s| u64::from(s.max_doc()))
            .sum();
        let mut scale = HashMap::new();
        for (slot, docs) in per_slot.into_iter().enumerate() {
            let length = all as f64 / docs.max(1) as f64;
            let rarity = (all as f64 / docs.max(MIN_SLOT_RARITY_PAGES) as f64).max(1.0);
            scale.insert(f.titles[slot], (length, rarity));
            scale.insert(f.bodies[slot], (length, rarity));
            scale.insert(f.anchors[slot], (length, rarity));
            scale.insert(f.urls[slot], (length, rarity));
        }
        Ok(SlotStatistics { searcher, scale })
    }

    fn result(&self, doc: &TantivyDocument, query: &str) -> SearchResult {
        let f = &self.fields;
        let text = |field| doc.get_first(field).and_then(|v| v.as_str());
        let slot = text(f.language)
            .and_then(|code| SLOTS.iter().position(|(_, name, _)| *name == code))
            .unwrap_or(NEUTRAL);
        let max = doc.get_first(f.max_snippet_chars).and_then(|v| v.as_u64());
        let snippet = snippet::build(
            text(f.description),
            text(f.snippet_text).unwrap_or_default(),
            snippet::cap(self.snippet_cap, max),
            &mut analyzer(slot),
            query,
        );
        SearchResult {
            url: text(f.url).unwrap_or_default().to_owned(),
            title: text(f.title).unwrap_or_default().to_owned(),
            snippet,
            ..SearchResult::default()
        }
    }
}

/// BM25 statistics of each language slot as if the slot's pages were an index of their own.
/// tantivy averages a field's length over every page of the index and takes a term's rarity
/// against every page, so in a slot that holds few of them (German pages on an English node,
/// pages whose language went undetected) a page's length looked many times the average and its
/// score collapsed. Scaling the field's token count by all pages over the slot's pages gives the
/// slot's own average length; scaling the term's page count likewise gives nearly the slot's
/// own rarity, once the slot has `MIN_SLOT_RARITY_PAGES` pages: in a slot of a few pages every
/// word is in most of them, and the index-wide rarity says more.
struct SlotStatistics<'a> {
    searcher: &'a Searcher,
    /// By title and body field: the factors of its token count and of a term's page count.
    scale: HashMap<Field, (f64, f64)>,
}

impl Bm25StatisticsProvider for SlotStatistics<'_> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        let (length, _) = self.scale.get(&field).copied().unwrap_or((1.0, 1.0));
        Ok((self.searcher.total_num_tokens(field)? as f64 * length).round() as u64)
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        self.searcher.total_num_docs()
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        let (_, rarity) = self.scale.get(&term.field()).copied().unwrap_or((1.0, 1.0));
        Ok((self.searcher.doc_freq(term)? as f64 * rarity).round() as u64)
    }
}

/// Pages of each slot in `segment`, deleted ones included as tantivy's statistics include them:
/// a page is in the slot whose title or body field holds a token.
fn slot_counts(segment: &SegmentReader, f: &Fields) -> tantivy::Result<[u64; SLOTS.len()]> {
    let mut norms = Vec::new();
    for slot in 0..SLOTS.len() {
        norms.push((
            segment.get_fieldnorms_reader(f.titles[slot])?,
            segment.get_fieldnorms_reader(f.bodies[slot])?,
        ));
    }
    let mut counts = [0; SLOTS.len()];
    for doc in 0..segment.max_doc() {
        if let Some(slot) = norms
            .iter()
            .position(|(title, body)| title.fieldnorm_id(doc) > 0 || body.fieldnorm_id(doc) > 0)
        {
            counts[slot] += 1;
        }
    }
    Ok(counts)
}

/// Top `limit` pages, best first, by the key (favored, score): every favored page (label factor
/// above 1) before any other (README), then BM25 times `ranking`'s factor, as tantivy's
/// `tweak_score` collector ranked by score. No factor exceeds the largest the tweak can give, so
/// once the `limit`th page is favored, or no page can be, a page whose BM25 score times it
/// cannot beat that page is passed over before its factor is computed, and tantivy skips such
/// blocks. While a search with a filter that can favor holds fewer than `limit` favored pages,
/// any matching page may still be favored, so every one is scored.
///
/// When every filter that can favor is held as applied terms (D0045, `Tweak::favored`), the
/// search runs in two passes instead: first the matching pages that can be favored, then, unless
/// `limit` favored pages are found, the others, none of which can be favored, so their pass is
/// bounded from its first full heap. Scores and order are those of the single pass.
fn top_ranked(
    ranked: &Ranked,
    query: &dyn Query,
    tweak: Tweak<impl Fn(&SegmentReader) -> PageScore>,
    fields: &Fields,
) -> tantivy::Result<Vec<(Score, DocAddress)>> {
    let Tweak {
        max: max_label,
        favored,
        segment: tweak,
    } = tweak;
    let hosts_max = ranked.links.map_or(1.0, Links::max_hosts_factor);
    let mut heap: BinaryHeap<Hit> = BinaryHeap::with_capacity(ranked.limit + 1);
    match favored {
        None => ranked.pass(
            &mut heap,
            query,
            &tweak,
            max_label > 1.0,
            max_label * hosts_max,
        )?,
        Some(favored) => {
            let mut terms: Vec<Term> = favored
                .terms
                .iter()
                .map(|term| Term::from_field_text(fields.filters, term))
                .collect();
            terms.extend(
                favored
                    .domains
                    .iter()
                    .map(|domain| Term::from_field_text(fields.domain, domain)),
            );
            terms.extend(
                favored
                    .pages
                    .iter()
                    .map(|page| Term::from_field_text(fields.id, page)),
            );
            let candidates = TermSetQuery::new(terms);
            // Scored 0, so a page's score is its query's, as in the single pass.
            let first = BooleanQuery::new(vec![
                (Occur::Must, query.box_clone()),
                (
                    Occur::Must,
                    Box::new(ConstScoreQuery::new(Box::new(candidates.clone()), 0.0)),
                ),
            ]);
            ranked.pass(&mut heap, &first, &tweak, true, max_label * hosts_max)?;
            let done = heap.len() >= ranked.limit && heap.peek().is_some_and(|lowest| lowest.0);
            if !done {
                let rest = BooleanQuery::new(vec![
                    (Occur::Must, query.box_clone()),
                    (Occur::MustNot, Box::new(candidates)),
                ]);
                ranked.pass(&mut heap, &rest, &tweak, false, hosts_max)?;
            }
        }
    }
    Ok(heap
        .into_sorted_vec()
        .into_iter()
        .map(|Hit(_, score, address)| (score, address))
        .collect())
}

/// What every pass of one ranked search shares.
struct Ranked<'a> {
    searcher: &'a Searcher,
    statistics: &'a dyn Bm25StatisticsProvider,
    limit: usize,
    links: Option<&'a Links>,
}

/// Worst key first, so the heap's top is the page to drop: not favored before favored, then the
/// lower score; among equal keys the later page goes first.
struct Hit(bool, Score, DocAddress);

impl PartialEq for Hit {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Hit {}

impl PartialOrd for Hit {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Hit {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .0
            .cmp(&self.0)
            .then(other.1.total_cmp(&self.1))
            .then(self.2.cmp(&other.2))
    }
}

impl Ranked<'_> {
    /// Adds the pages `query` matches to `heap`, keeping the best `limit`. `can_favor`: a page
    /// of this pass may be favored; `max`: the largest factor a page of this pass can get.
    fn pass(
        &self,
        heap: &mut BinaryHeap<Hit>,
        query: &dyn Query,
        tweak: &impl Fn(&SegmentReader) -> PageScore,
        can_favor: bool,
        max: Score,
    ) -> tantivy::Result<()> {
        let (searcher, limit, links) = (self.searcher, self.limit, self.links);
        let weight = query.weight(EnableScoring::enabled_from_statistics_provider(
            self.statistics,
            searcher,
        ))?;
        for (ord, segment) in searcher.segment_readers().iter().enumerate() {
            let tweaked = tweak(segment);
            // Segments from before the field have no column; their pages count no linking host.
            let hosts = links.and_then(|_| {
                segment
                    .fast_fields()
                    .column_opt::<u64>("linking_hosts")
                    .ok()
                    .flatten()
            });
            let factor = |doc: DocId, bm25: Score| {
                let (score, favored) = tweaked(doc, bm25);
                let score = match (links, &hosts) {
                    (Some(links), Some(hosts)) => {
                        score * links.hosts_factor(hosts.first(doc).unwrap_or(0))
                    }
                    _ => score,
                };
                (score, favored)
            };
            let alive = segment.alive_bitset();
            let segment_ord = u32::try_from(ord).expect("tantivy numbers segments with u32");
            // A page that is not favored yet beaten by any favored page bounds nothing.
            let threshold = |heap: &BinaryHeap<Hit>| match heap.peek() {
                Some(lowest) if heap.len() >= limit && (lowest.0 || !can_favor) => lowest.1 / max,
                _ => Score::MIN,
            };
            let start = threshold(heap);
            weight.for_each_pruning(start, segment, &mut |doc, bm25| {
                if alive.is_none_or(|alive| alive.is_alive(doc)) {
                    let (score, favored) = factor(doc, bm25);
                    heap.push(Hit(favored, score, DocAddress::new(segment_ord, doc)));
                    if heap.len() > limit {
                        heap.pop();
                    }
                }
                threshold(heap)
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
