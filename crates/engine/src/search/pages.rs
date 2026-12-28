//! Pages of one search (D0047): the merged ranking is kept in memory for a few minutes, so a
//! later page continues the ranking of the first instead of merging peers' new answers again.
//! Like every cache of peer answers it is memory only, with a time limit (D0006).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{PeerOutcome, PeerReport, SearchResult};

use crate::federation;
use crate::filters::Choice;

/// Merged results kept per search: as deep as the index answers and a peer may answer
/// (`federation::MAX_RESULTS`), so a page never asks a Pi for a deeper set than a first search
/// does. At the default 20 per page that is 5 pages.
pub const DEPTH: usize = federation::MAX_RESULTS;
/// How long a merged ranking serves later pages; a request after that merges again.
pub const TTL: Duration = Duration::from_secs(300);
/// Merged rankings held at most; the oldest goes first. At 100 results with long texts one is
/// up to about 350 KB, so about 35 MB at the bound.
pub const MAX_RANKINGS: usize = 100;

/// What makes two requests pages of one search: the query, the caller and every choice that
/// changes the merge or what peers were sent, and the page size.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    query: String,
    user: Option<String>,
    local_only: bool,
    low_trust: bool,
    choice: Option<(Vec<String>, Vec<String>)>,
    size: usize,
}

impl Key {
    pub fn new(
        query: &str,
        user: Option<&str>,
        (local_only, low_trust): (bool, bool),
        choice: Option<&Choice>,
        size: usize,
    ) -> Key {
        Key {
            query: query.to_owned(),
            user: user.map(str::to_owned),
            local_only,
            low_trust,
            choice: choice.map(|c| (c.favor.clone(), c.disfavor.clone())),
            size,
        }
    }
}

/// One search's merged ranking and what its answer carries besides the results.
#[derive(Debug)]
pub struct Merged {
    at: Instant,
    /// Up to [`DEPTH`], in merged order.
    pub results: Vec<SearchResult>,
    /// The low-trust section, shown with the first page only (D0041).
    pub low_trust: Vec<SearchResult>,
    pub peers: Vec<PeerReport>,
    pub or_fallback: bool,
    pub suggestion: Option<String>,
    pub local_index: Option<PeerOutcome>,
}

impl Merged {
    pub fn new(
        results: Vec<SearchResult>,
        low_trust: Vec<SearchResult>,
        peers: Vec<PeerReport>,
        or_fallback: bool,
        suggestion: Option<String>,
        local_index: Option<PeerOutcome>,
    ) -> Merged {
        Merged {
            at: Instant::now(),
            results,
            low_trust,
            peers,
            or_fallback,
            suggestion,
            local_index,
        }
    }

    /// Page `page` (from 1) of `size` results, and the low-trust section on the first page.
    /// Empty past the last result.
    pub fn page(&self, page: usize, size: usize) -> (Vec<SearchResult>, Vec<SearchResult>) {
        let start = (page - 1).saturating_mul(size).min(self.results.len());
        let end = start.saturating_add(size).min(self.results.len());
        let low_trust = if page == 1 {
            self.low_trust.clone()
        } else {
            Vec::new()
        };
        (self.results[start..end].to_vec(), low_trust)
    }

    /// Whether a page after `page` holds results, within [`deepest`].
    pub fn has_next(&self, page: usize, size: usize) -> bool {
        page < deepest(size) && self.results.len() > page.saturating_mul(size)
    }
}

/// The merged rankings of recent searches.
#[derive(Debug, Default)]
pub struct Pages {
    rankings: HashMap<Key, Arc<Merged>>,
}

impl Pages {
    /// The ranking for `key` if it is younger than [`TTL`]; an older one is dropped.
    pub fn get(&mut self, key: &Key) -> Option<Arc<Merged>> {
        match self.rankings.get(key) {
            Some(merged) if merged.at.elapsed() < TTL => Some(Arc::clone(merged)),
            Some(_) => {
                self.rankings.remove(key);
                None
            }
            None => None,
        }
    }

    /// Keeps `merged` for `key`, dropping expired rankings and then the oldest beyond
    /// [`MAX_RANKINGS`].
    pub fn insert(&mut self, key: Key, merged: Arc<Merged>) {
        self.rankings.insert(key, merged);
        self.drop_expired();
        while self.rankings.len() > MAX_RANKINGS {
            let oldest = (self.rankings.iter())
                .min_by_key(|(_, merged)| merged.at)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            self.rankings.remove(&oldest);
        }
    }

    /// Drops the rankings older than [`TTL`] (the minute sweep, so none stays past its time).
    pub fn drop_expired(&mut self) {
        self.rankings.retain(|_, merged| merged.at.elapsed() < TTL);
    }

    /// Moves every ranking `by` into the past: a test lets the time limit pass without waiting.
    #[cfg(test)]
    pub fn age(&mut self, by: Duration) {
        for merged in self.rankings.values_mut() {
            let merged = Arc::get_mut(merged).expect("no page served meanwhile");
            merged.at = merged
                .at
                .checked_sub(by)
                .expect("the clock reaches back that far");
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.rankings.len()
    }
}

/// The deepest page for `size` results a page: the last that can hold any of [`DEPTH`].
pub fn deepest(size: usize) -> usize {
    DEPTH.div_ceil(size.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(range: std::ops::Range<u32>) -> Vec<SearchResult> {
        range
            .map(|n| SearchResult {
                url: format!("http://p.test/{n}"),
                ..SearchResult::default()
            })
            .collect()
    }

    fn key(query: &str) -> Key {
        Key::new(query, None, (false, false), None, 20)
    }

    #[test]
    fn pages_slice_the_ranking_and_only_the_first_shows_the_low_trust_section() {
        let merged = Merged::new(results(0..45), results(100..102), vec![], false, None, None);
        let (first, low) = merged.page(1, 20);
        assert_eq!((first.len(), low.len()), (20, 2));
        let (third, low) = merged.page(3, 20);
        assert_eq!(third, results(40..45));
        assert!(low.is_empty());
        assert!(merged.page(4, 20).0.is_empty());
        assert!(merged.page(usize::MAX, 20).0.is_empty());
        assert_eq!(
            [deepest(20), deepest(30), deepest(100), deepest(0)],
            [5, 4, 1, 100]
        );
    }

    #[test]
    fn the_oldest_ranking_goes_beyond_the_bound() {
        let mut pages = Pages::default();
        for n in 0..=MAX_RANKINGS {
            let merged = Merged::new(vec![], vec![], vec![], false, None, None);
            pages.insert(key(&n.to_string()), Arc::new(merged));
        }
        assert_eq!(pages.len(), MAX_RANKINGS);
        assert!(pages.get(&key("0")).is_none(), "the oldest went");
        assert!(pages.get(&key(&MAX_RANKINGS.to_string())).is_some());
    }
}
