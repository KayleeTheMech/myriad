//! Merging the local index's results with the peers' answers by reciprocal rank fusion.

use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::collections::{HashMap, HashSet};

use common::{SearchResult, Trust, page_id};

use super::fan_out::{Answer, Hit};
use crate::filters;
use crate::state::Engine;

const RRF_K: f64 = 60.0;

/// Merged results returned by default (choice 6). A caller may ask for up to `MAX_RESULTS`, so
/// results that rank below the first 20, such as low-trust ones, can still be seen.
pub const SHOWN_RESULTS: usize = 20;

/// A merged result with its score.
pub type Scored = (f64, SearchResult);

/// One peer's screened hits and its weight.
struct Source {
    weight: f64,
    low: bool,
    hits: Vec<Hit>,
    /// Per hit, its net factor in this search (`Lookup::factor`).
    factors: Vec<f64>,
}

#[derive(Clone)]
struct Fused {
    score: f64,
    /// Title match class of the query (`match_class`); 0 throughout when classes are off.
    class: u8,
    result: SearchResult,
    /// Returned by low-trust peers only.
    low_only: bool,
    /// Net factor above 1 (`Lookup::factor`).
    favored: bool,
}

/// [`merge_deep`] of one page: the top `shown` and the low-trust section, nothing deeper.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn merge(
    engine: &Engine,
    query: &str,
    local: Vec<SearchResult>,
    answers: &[Answer],
    shown: usize,
    low_trust_shown: usize,
    choice: Option<&filters::Choice>,
    extra: Vec<filters::Extra>,
) -> (Vec<Scored>, Vec<Scored>) {
    let first_page_only = (shown, shown);
    merge_deep(
        engine,
        query,
        local,
        answers,
        first_page_only,
        low_trust_shown,
        choice,
        extra,
    )
}

/// The top `depth` of local results and peer answers, with each peer's current weight, and up to
/// `low_trust_shown` pages only low-trust peers returned that rank below the first page of
/// `shown`, in merged order (D0041). Those pages also keep their merged place in the results,
/// so the first page shows the section as it always did and a later page shows them where they
/// rank (D0047). Peer results are screened against the block filters first: from a low-trust
/// peer a blocked page is dropped, from a high-trust one it is badged (D0003). Local results are
/// not screened, since blocking acts at crawl time. Every page shown gets its labels. Screening
/// changes no peer weight: shown as locally blocked does not count (D0041). Every result,
/// local or a peer's, is weighed by its net factor in this search (`Lookup::factor`), and
/// favored ones come first (`fuse`). With `MYRIAD_MATCH_CLASSES`, `query` ranks results by title
/// match class after favored and before score.
#[allow(clippy::too_many_arguments)]
pub fn merge_deep(
    engine: &Engine,
    query: &str,
    mut local: Vec<SearchResult>,
    answers: &[Answer],
    (shown, depth): (usize, usize),
    low_trust_shown: usize,
    choice: Option<&filters::Choice>,
    extra: Vec<filters::Extra>,
) -> (Vec<Scored>, Vec<Scored>) {
    let weights = source_weights(engine, answers);
    let lookup = filters::Lookup::with(engine, extra);
    // The same filters weigh local and peer results; each source ranked by its own filters first.
    let net = |page: &str| lookup.factor(choice, page, &engine.config);
    // A favor and the host's slop penalty cancel (the index's `Factors::net`). Only the local
    // index knows the slop shares, so the pages of its hosts that it penalizes decide, for a
    // peer's result of such a page too; a peer's result of any other page is weighed as it is.
    let slop: HashSet<String> = local
        .iter()
        .filter(|result| result.slop_host)
        .filter_map(|result| page_id(&result.url).ok())
        .map(|page| same_page_key(&page))
        .collect();
    // The variants of a page share one factor, so a filter holding one of them weighs the merged result.
    let pages = local
        .iter()
        .filter_map(|result| page_id(&result.url).ok())
        .chain(
            answers
                .iter()
                .flat_map(|answer| &answer.hits)
                .map(|hit| format!("page:{}", hit.id)),
        );
    let mut factors: HashMap<String, f64> = HashMap::new();
    for page in pages {
        let key = same_page_key(&page);
        let factor = match net(&page) {
            favor if favor > 1.0 && slop.contains(&key) => 1.0,
            factor => factor,
        };
        factors
            .entry(key)
            .and_modify(|held| *held = shared_factor(*held, factor))
            .or_insert(factor);
    }
    let factor = |page: &str| factors.get(&same_page_key(page)).copied().unwrap_or(1.0);
    // The note stays only on a result whose favor was cancelled.
    let local_factors: Vec<f64> = local
        .iter_mut()
        .map(|result| {
            let page = page_id(&result.url).ok();
            result.slop_host &= page.as_deref().is_some_and(|page| net(page) > 1.0);
            page.map_or(1.0, |page| {
                result.labels = lookup.labels(&page);
                factor(&page)
            })
        })
        .collect();
    let remote = screened_sources(answers, &weights, &lookup, factor);
    let fused = fuse(
        engine.config.weight_local,
        engine.config.merge_source_bonus,
        engine.config.match_classes.then_some(query),
        local.into_iter().zip(local_factors).collect(),
        &remote,
    );
    let (results, low_trust) = window(fused, (shown, depth), low_trust_shown);
    let labelled = |entries: Vec<Fused>| -> Vec<Scored> {
        entries
            .into_iter()
            .map(|mut entry| {
                if let Ok(page) = page_id(&entry.result.url) {
                    entry.result.labels = lookup.labels(&page);
                }
                (entry.score, entry.result)
            })
            .collect()
    };
    (labelled(results), labelled(low_trust))
}

/// Each answering peer's current weight, and whether only low trust vouches for it: a community
/// peer with a certificate counts as trusted whatever its configured trust.
fn source_weights(engine: &Engine, answers: &[Answer]) -> Vec<(f64, bool)> {
    let runtime = engine.runtime.lock().unwrap();
    answers
        .iter()
        .map(|a| {
            let peer = &engine.config.peers[a.peer];
            let certified = peer.community && runtime[a.peer].certified.is_some();
            (
                runtime[a.peer].weight,
                peer.trust == Trust::Low && !certified,
            )
        })
        .collect()
}

/// The peers' hits with each page's net factor. Screened against the block filters: a blocked
/// page from a low-trust peer is dropped, from a high-trust one it is badged (D0003).
fn screened_sources(
    answers: &[Answer],
    weights: &[(f64, bool)],
    lookup: &filters::Lookup,
    factor: impl Fn(&str) -> f64,
) -> Vec<Source> {
    answers
        .iter()
        .zip(weights)
        .map(|(answer, &(weight, low))| {
            let (hits, factors) = answer
                .hits
                .iter()
                .filter_map(|hit| {
                    let page = format!("page:{}", hit.id);
                    let blocked = lookup.blocked(&page);
                    if blocked && low {
                        return None;
                    }
                    let mut hit = hit.clone();
                    hit.result.blocked = blocked;
                    hit.result.labels = lookup.labels(&page);
                    hit.result.slop_host = false;
                    Some((hit, factor(&page)))
                })
                .unzip();
            Source {
                weight,
                low,
                hits,
                factors,
            }
        })
        .collect()
}

/// The first `depth` of `fused` as the results, and up to `low_trust_shown` pages only low-trust
/// peers returned that rank below the first `shown`, in merged order.
fn window(
    fused: Vec<Fused>,
    (shown, depth): (usize, usize),
    low_trust_shown: usize,
) -> (Vec<Fused>, Vec<Fused>) {
    let mut results = Vec::new();
    let mut low_trust = Vec::new();
    for (position, entry) in fused.into_iter().enumerate() {
        if position >= shown && entry.low_only && low_trust.len() < low_trust_shown {
            low_trust.push(entry.clone());
        }
        if results.len() < depth {
            results.push(entry);
        } else if low_trust.len() >= low_trust_shown {
            break;
        }
    }
    (results, low_trust)
}

/// One source's score for a page, before the sources' pages are fused by id.
struct Contribution {
    /// 0 for the local index, else the peer's place among the answers.
    source: usize,
    id: String,
    score: f64,
    favored: bool,
    result: SearchResult,
    /// `None` for the local index.
    source_weight: Option<f64>,
    low: bool,
}

/// The key under which results count as one page: the canonical id without a trailing slash and without the
/// `set-locale` parameter, which only switches the interface language. The ids themselves keep both (D0121).
pub(super) fn same_page_key(id: &str) -> String {
    let (path, query) = id.split_once('?').unwrap_or((id, ""));
    let mut key = path.trim_end_matches('/').to_owned();
    let mut separator = '?';
    for param in query.split('&') {
        if !param.is_empty() && param.split('=').next() != Some("set-locale") {
            key.push(separator);
            key.push_str(param);
            separator = '&';
        }
    }
    key
}

/// The factor of two variants of a page: a disfavor on either holds, else the larger favor.
fn shared_factor(a: f64, b: f64) -> f64 {
    if a.min(b) < 1.0 { a.min(b) } else { a.max(b) }
}

/// Each page by `same_page_key` scores its best `w / (60 + rank)` over all sources, plus `bonus`
/// times that per extra source, so pages several sources hold rise without crowding out pages
/// only one holds (D0041). `w` carries the source's weight times the page's net factor.
/// Sorted favored (net factor above 1, from any source) before not favored, then by the title
/// match class of the query when `classes` holds it, then by score; ties keep local first, then
/// configuration order. Title and snippet come from the local index if it holds the page, else
/// from the peer with the highest weight. Of differing variants, a blocked or more labelled one
/// is shown, so that no mark is hidden.
fn fuse(
    local_weight: f64,
    bonus: f64,
    classes: Option<&str>,
    local: Vec<(SearchResult, f64)>,
    remote: &[Source],
) -> Vec<Fused> {
    struct Entry {
        best: f64,
        sources: u32,
        /// Index of the last source counted, 0 for the local index.
        last_source: usize,
        low_only: bool,
        favored: bool,
        result: SearchResult,
        /// Canonical id of `result`.
        id: String,
        /// `None` for the local index.
        source_weight: Option<f64>,
    }
    let marks = |result: &SearchResult| (result.blocked, result.labels.len());
    let local_scores = local
        .into_iter()
        .zip(1u32..)
        .map(|((result, factor), rank)| {
            let id = common::canonical_page_id(&result.url).unwrap_or_else(|_| result.url.clone());
            let score = factor * local_weight / (RRF_K + f64::from(rank));
            Contribution {
                source: 0,
                id,
                score,
                favored: factor > 1.0,
                result,
                source_weight: None,
                low: false,
            }
        });
    let remote_scores = remote.iter().zip(1usize..).flat_map(|(source, n)| {
        source
            .hits
            .iter()
            .zip(&source.factors)
            .map(move |(hit, factor)| Contribution {
                source: n,
                id: hit.id.clone(),
                score: factor * source.weight / (RRF_K + f64::from(hit.rank)),
                favored: *factor > 1.0,
                result: hit.result.clone(),
                source_weight: Some(source.weight),
                low: source.low,
            })
    });
    let mut entries: Vec<Entry> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for Contribution {
        source,
        id,
        score,
        favored,
        result,
        source_weight,
        low,
    } in local_scores.chain(remote_scores)
    {
        match by_id.entry(same_page_key(&id)) {
            Occupied(slot) => {
                let entry = &mut entries[*slot.get()];
                entry.best = entry.best.max(score);
                entry.favored |= favored;
                if entry.last_source != source {
                    entry.sources += 1;
                    entry.last_source = source;
                }
                entry.low_only &= low;
                let better = if entry.id == id {
                    matches!((entry.source_weight, source_weight), (Some(held), Some(new)) if new > held)
                } else {
                    marks(&result) > marks(&entry.result)
                };
                if better {
                    entry.result = result;
                    entry.id = id;
                    entry.source_weight = source_weight;
                }
            }
            Vacant(slot) => {
                slot.insert(entries.len());
                entries.push(Entry {
                    best: score,
                    sources: 1,
                    last_source: source,
                    low_only: low,
                    favored,
                    result,
                    id,
                    source_weight,
                });
            }
        }
    }
    let mut fused: Vec<Fused> = entries
        .into_iter()
        .map(|entry| Fused {
            score: entry.best * (1.0 + bonus * f64::from(entry.sources - 1)),
            class: classes.map_or(0, |query| match_class(query, &entry.result.title)),
            result: entry.result,
            low_only: entry.low_only,
            favored: entry.favored,
        })
        .collect();
    // Stable, so ties keep local first, then configuration order.
    fused.sort_by(|a, b| {
        b.favored
            .cmp(&a.favored)
            .then(a.class.cmp(&b.class))
            .then(b.score.total_cmp(&a.score))
    });
    fused
}

/// Title separators before a site name, as the index's `title_keys` knows them.
const SITE_SEPARATORS: [&str; 5] = [" - ", " | ", " – ", " — ", " · "];

/// Lowercased alphanumeric runs.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// 0 when the title, or the title without a trailing site name, has exactly the query's words in
/// order; 1 when it has all of them; 2 otherwise. Scores differ between nodes, titles do not.
pub(super) fn match_class(query: &str, title: &str) -> u8 {
    let query = words(query);
    if query.is_empty() {
        return 2;
    }
    let exact = std::iter::once(title)
        .chain(
            SITE_SEPARATORS
                .iter()
                .filter_map(|separator| title.rsplit_once(separator).map(|(head, _)| head)),
        )
        .any(|candidate| words(candidate) == query);
    if exact {
        return 0;
    }
    let title = words(title);
    if query.iter().all(|word| title.contains(word)) {
        1
    } else {
        2
    }
}
