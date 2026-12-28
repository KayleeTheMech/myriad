//! Link signals (D0042), each off by default: anchor text (the words other pages link to a page
//! with, searchable for that page) and the number of distinct hosts linking to it (a gentle
//! boost). The node sees only the links of the pages it crawled, a partial graph
//! (`docs/design-ranking.md`), so both are lower bounds of what the web says.
//!
//! The crawler sends each page's outgoing links (`IngestDocument::links`); they are kept here by
//! target page and written into the target's document when the target is ingested. A crawl
//! reaches most pages through a link, so their anchors are known by then; links found after a
//! page was ingested reach it at its next fetch (a revisit). Kept in memory only, so a restart
//! starts the counts again.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tantivy::Score;

use common::OutLink;

use crate::store::host;

/// Characters of anchor text kept per target; distinct texts are appended until it is full.
const MAX_ANCHOR_CHARS_PER_TARGET: usize = 500;
/// Linking hosts counted per target; the boost is flat beyond.
pub const MAX_COUNTED_HOSTS: u64 = 64;

pub struct Links {
    anchor_text: bool,
    /// `w` of the factor `1 + w · ln(1 + hosts)`; 0 is off.
    hosts_boost: Score,
    /// Targets kept; links to further targets are not recorded.
    max_targets: usize,
    targets: Mutex<HashMap<String, Target>>,
    full_logged: AtomicBool,
}

#[derive(Default)]
struct Target {
    /// Distinct anchor texts, space-separated.
    words: String,
    /// Hashes of the linking hosts other than the target's own.
    hosts: Vec<u64>,
}

impl Links {
    pub fn new(anchor_text: bool, hosts_boost: Score, max_targets: usize) -> Links {
        Links {
            anchor_text,
            hosts_boost,
            max_targets,
            targets: Mutex::default(),
            full_logged: AtomicBool::new(false),
        }
    }

    pub fn anchor_text(&self) -> bool {
        self.anchor_text
    }

    pub fn hosts_boost(&self) -> Score {
        self.hosts_boost
    }

    /// Records the links of the page `source` (a canonical page id). Links to the page itself
    /// say nothing about it; links within its host count as anchor text but not as a host.
    pub fn record(&self, source: &str, links: &[OutLink]) {
        let source_host = host(source);
        let mut targets = self.targets.lock().unwrap_or_else(|e| e.into_inner());
        for link in links {
            let Ok(target) = common::canonical_page_id(&link.url) else {
                continue;
            };
            if target == source {
                continue;
            }
            let full = targets.len() >= self.max_targets;
            let entry = match targets.get_mut(&target) {
                Some(entry) => entry,
                None if full => {
                    if !self.full_logged.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            "link targets full: links to further pages are not counted \
                             (MYRIAD_LINK_TARGETS)"
                        );
                    }
                    continue;
                }
                None => targets.entry(target.clone()).or_default(),
            };
            let text = link.text.trim();
            if self.anchor_text
                && !text.is_empty()
                && entry.words.len() + text.len() < MAX_ANCHOR_CHARS_PER_TARGET
                && !entry.words.to_lowercase().contains(&text.to_lowercase())
            {
                if !entry.words.is_empty() {
                    entry.words.push(' ');
                }
                entry.words.push_str(text);
            }
            if host(&target) != source_host && (entry.hosts.len() as u64) < MAX_COUNTED_HOSTS {
                let mut hasher = DefaultHasher::new();
                source_host.hash(&mut hasher);
                let hashed = hasher.finish();
                if !entry.hosts.contains(&hashed) {
                    entry.hosts.push(hashed);
                }
            }
        }
    }

    /// The anchor text and the count of linking hosts recorded for `target`.
    pub fn of(&self, target: &str) -> (String, u64) {
        let targets = self.targets.lock().unwrap_or_else(|e| e.into_inner());
        targets.get(target).map_or((String::new(), 0), |entry| {
            (
                if self.anchor_text {
                    entry.words.clone()
                } else {
                    String::new()
                },
                entry.hosts.len() as u64,
            )
        })
    }

    /// The score factor of a page that `hosts` other hosts link to.
    pub fn hosts_factor(&self, hosts: u64) -> Score {
        1.0 + self.hosts_boost * (1.0 + hosts.min(MAX_COUNTED_HOSTS) as Score).ln()
    }

    /// The largest factor `hosts_factor` gives.
    pub fn max_hosts_factor(&self) -> Score {
        self.hosts_factor(MAX_COUNTED_HOSTS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str, text: &str) -> OutLink {
        OutLink {
            url: url.into(),
            text: text.into(),
        }
    }

    #[test]
    fn distinct_anchor_texts_and_other_hosts_are_kept_per_target() {
        let links = Links::new(true, 0.1, 100);
        links.record(
            "a.test/1",
            &[
                link("https://b.test/water", "Water"),
                link("https://b.test/water#history", "water"),
                link("https://a.test/1", "this page"),
                link("https://a.test/2", "next"),
            ],
        );
        links.record("c.test/x", &[link("https://b.test/water", "H2O")]);
        links.record("b.test/index", &[link("https://b.test/water", "")]);
        assert_eq!(links.of("b.test/water"), ("Water H2O".into(), 2));
        // Within its own host a link is anchor text, not a linking host.
        assert_eq!(links.of("a.test/2"), ("next".into(), 0));
        assert_eq!(links.of("a.test/1"), (String::new(), 0));
        assert_eq!(links.hosts_factor(0), 1.0);
        assert!(links.hosts_factor(2) > 1.0);
        assert_eq!(links.hosts_factor(1_000), links.max_hosts_factor());
    }

    #[test]
    fn targets_beyond_the_limit_and_text_when_off_are_not_kept() {
        let links = Links::new(false, 0.1, 1);
        links.record(
            "a.test/1",
            &[
                link("https://b.test/1", "one"),
                link("https://b.test/2", "two"),
            ],
        );
        assert_eq!(links.of("b.test/1"), (String::new(), 1));
        assert_eq!(links.of("b.test/2"), (String::new(), 0));
        let text = Links::new(true, 0.0, 10);
        let long = "w".repeat(MAX_ANCHOR_CHARS_PER_TARGET);
        text.record("a.test/1", &[link("https://b.test/1", &long)]);
        assert_eq!(text.of("b.test/1").0, "");
    }
}
