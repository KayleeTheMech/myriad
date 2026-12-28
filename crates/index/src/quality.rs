//! Known-item measurement on the sampled Wikipedia pages (`make search-quality`): each
//! language's corpus from `crawler/src/search_corpus.rs` goes into a store in a temporary
//! directory, every article's title is searched, and the article's rank is counted. Ignored: it
//! needs `make testbed-data` and the corpus. Prints the share at rank 1, in the top 10 and the
//! mean reciprocal rank over the top 100, for all titles, one-word titles, and one-word titles
//! whose word is in at least three other titles ("Water" beside "Water polo").

use std::collections::HashMap;
use std::io::BufRead as _;
use std::path::PathBuf;

use serde::Deserialize;

use common::IngestDocument;

use crate::links::Links;
use crate::ranking::Ranking;
use crate::store::Store;

const LIMIT: usize = 100;
/// Other titles a one-word title's word must be in to count as shared.
const SHARED: usize = 3;

#[derive(Deserialize)]
struct Line {
    query: String,
    document: IngestDocument,
}

#[derive(Default)]
struct Tally {
    queries: usize,
    first: usize,
    top10: usize,
    reciprocal: f64,
}

impl Tally {
    fn add(&mut self, rank: Option<usize>) {
        self.queries += 1;
        if let Some(rank) = rank {
            self.first += usize::from(rank == 1);
            self.top10 += usize::from(rank <= 10);
            self.reciprocal += 1.0 / rank as f64;
        }
    }

    fn line(&self, name: &str) -> String {
        let share = |n: usize| 100.0 * n as f64 / self.queries.max(1) as f64;
        format!(
            "{name:<22} {:>6} queries  rank 1 {:>5.1} %  top 10 {:>5.1} %  MRR@{LIMIT} {:.3}",
            self.queries,
            share(self.first),
            share(self.top10),
            self.reciprocal / self.queries.max(1) as f64
        )
    }
}

/// Tallies of all titles, one-word titles and shared one-word titles.
#[derive(Default)]
struct Tallies([Tally; 3]);

impl Tallies {
    fn print(&self, name: &str) {
        for (tally, class) in self.0.iter().zip(["", " 1-word", " shared word"]) {
            eprintln!("{}", tally.line(&format!("{name}{class}")));
        }
    }
}

fn corpus_dir() -> PathBuf {
    std::env::var_os("MYRIAD_SEARCH_CORPUS").map_or_else(
        || {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/search-corpus"
            ))
        },
        PathBuf::from,
    )
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The corpus of `langs` in one store, as a node crawling those Wikipedias holds it, and each
/// article's title and URL by language.
type Items = Vec<(String, Vec<(String, String)>)>;

/// An empty store at `dir`; with `MYRIAD_QUALITY_URL_WORDS` set it has URL words on.
fn open_store(dir: &std::path::Path) -> Store {
    Store::open(dir, 160, usize::MAX)
        .unwrap()
        .with_url_words(std::env::var_os("MYRIAD_QUALITY_URL_WORDS").is_some())
}

/// With `MYRIAD_QUALITY_ANCHORS=1` the store has anchor text on, and every page's links are
/// recorded before any page is ingested, as a crawl reaches most pages through a link.
fn store(langs: &[&str]) -> (tempfile::TempDir, Store, Items) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    if std::env::var_os("MYRIAD_QUALITY_ANCHORS").is_some() {
        store = store.with_links(Links::new(true, 0.0, usize::MAX));
    }
    // Real Wikipedia's titles end in " - Wikipedia"; the testbed's do not.
    let suffix = std::env::var("MYRIAD_QUALITY_TITLE_SUFFIX").unwrap_or_default();
    let mut documents = Vec::new();
    let mut items = Vec::new();
    for lang in langs {
        let path = corpus_dir().join(format!("{lang}.jsonl"));
        let file = std::fs::File::open(&path)
            .unwrap_or_else(|err| panic!("{}: {err} (run make search-quality)", path.display()));
        let mut lang_items = Vec::new();
        for line in std::io::BufReader::new(file).lines() {
            let mut line: Line = serde_json::from_str(&line.unwrap()).unwrap();
            line.document.title.push_str(&suffix);
            let id = common::canonical_page_id(&line.document.url).unwrap();
            if let Some(links) = store.links() {
                links.record(&id, &line.document.links);
            }
            lang_items.push((line.query, line.document.url.clone()));
            documents.push((id, line.document));
        }
        items.push(((*lang).to_owned(), lang_items));
    }
    for (id, document) in &documents {
        store.ingest(id, document).unwrap();
    }
    store.commit_pending().unwrap();
    let bytes: u64 = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    eprintln!("index size {langs:?}: {bytes} bytes");
    (dir, store, items)
}

/// One typo in `word` (4+ chars), kind by `n`: deleted, swapped neighbours or replaced letter,
/// at a position from `n`. None when the result equals the word.
fn mistype(word: &str, n: usize) -> Option<String> {
    let mut chars: Vec<char> = word.chars().collect();
    if chars.len() < 4 {
        return None;
    }
    let at = (n / 3) % (chars.len() - 1);
    match n % 3 {
        0 => {
            chars.remove(at);
        }
        1 if chars[at] != chars[at + 1] => chars.swap(at, at + 1),
        1 => {
            chars.remove(at);
        }
        _ => {
            let other = if chars[at] == 'q' { 'z' } else { 'q' };
            chars[at] = other;
        }
    }
    let typo: String = chars.into_iter().collect();
    (typo != word).then_some(typo)
}

/// A suggestion's words are the title's, or stems of them (one a prefix of the other, 4+ chars:
/// the index holds stems for en, de and fr).
fn same_words(suggestion: &[String], title: &[String]) -> (bool, bool) {
    let exact = suggestion == title;
    let stems = suggestion.len() == title.len()
        && suggestion.iter().zip(title).all(|(s, t)| {
            s == t
                || (s.chars().count().min(t.chars().count()) >= 4
                    && (t.starts_with(s) || s.starts_with(t)))
        });
    (exact, stems)
}

/// Misspelt titles with `did_you_mean` on (the service's calls: `search_with`, then `suggest`
/// when fewer than three pages match). Per language a seeded sample of `MYRIAD_QUALITY_TYPOS`
/// (default 500) unique one- and two-word titles, one typo in one word of 4+ letters. Prints how
/// often a suggestion comes, how often its words equal the title's (exact, or stems allowed), how
/// often the suggested query ranks the article first, and, for comparison, the same rank 1 for
/// the misspelt query itself.
#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn misspelt_titles_get_a_suggestion() {
    let size: usize = std::env::var("MYRIAD_QUALITY_TYPOS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(500);
    let ranking = Ranking::new(1.5, 0.3, 0.5);
    for lang in ["en", "de", "fr"] {
        let (_dir, store, items) = store(&[lang]);
        let items = &items[0].1;
        let mut titles: HashMap<String, usize> = HashMap::new();
        for (query, _) in items {
            *titles.entry(query.to_lowercase()).or_default() += 1;
        }
        let mut pool: Vec<(Vec<String>, &String)> = items
            .iter()
            .filter(|(query, _)| titles[&query.to_lowercase()] == 1)
            .map(|(query, url)| (words(query), url))
            .filter(|(w, _)| {
                (1..=2).contains(&w.len()) && w.iter().any(|word| word.chars().count() >= 4)
            })
            .collect();
        // Seeded shuffle (LCG), then the first `size`.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for i in (1..pool.len()).rev() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            pool.swap(i, (state >> 33) as usize % (i + 1));
        }
        let (mut n, mut suggested, mut exact, mut stems, mut first, mut baseline) =
            (0, 0, 0, 0, 0, 0);
        // Causes: no suggestion by accented title or not; non-exact suggestions by kind.
        let (mut none_accent, mut none_plain) = (0, 0);
        let (mut suggest_time, mut slowest) =
            (std::time::Duration::ZERO, std::time::Duration::ZERO);
        let (mut by_stem, mut by_accent, mut by_other, mut other_accent_title) = (0, 0, 0, 0);
        for (i, (title, url)) in pool.iter().take(size).enumerate() {
            let longs: Vec<usize> = (0..title.len())
                .filter(|&k| title[k].chars().count() >= 4)
                .collect();
            let k = longs[i % longs.len()];
            let Some(typo) = mistype(&title[k], i) else {
                continue;
            };
            let mut misspelt = title.clone();
            misspelt[k] = typo;
            let query = misspelt.join(" ");
            n += 1;
            let (results, or_fallback) = store
                .search_with(&query, LIMIT, Some(&ranking), None)
                .unwrap();
            baseline += usize::from(results.first().is_some_and(|r| &r.url == *url));
            let found = if or_fallback { 0 } else { results.len() };
            let accented = title.iter().any(|w| !w.is_ascii());
            let started = std::time::Instant::now();
            let suggestion = store.suggest(&query, found).unwrap();
            let took = started.elapsed();
            suggest_time += took;
            slowest = slowest.max(took);
            let Some(suggestion) = suggestion else {
                if accented {
                    none_accent += 1;
                } else {
                    none_plain += 1;
                }
                continue;
            };
            suggested += 1;
            let suggestion_words = words(&suggestion);
            let (e, s) = same_words(&suggestion_words, title);
            exact += usize::from(e);
            stems += usize::from(s);
            if !e {
                let (_, folded) = same_words(&fold_all(&suggestion_words), &fold_all(title));
                if s {
                    by_stem += 1;
                } else if folded {
                    by_accent += 1;
                } else {
                    by_other += 1;
                    other_accent_title += usize::from(accented);
                }
            }
            let (results, _) = store
                .search_with(&suggestion, LIMIT, Some(&ranking), None)
                .unwrap();
            first += usize::from(results.first().is_some_and(|r| &r.url == *url));
        }
        let share = |x: usize| 100.0 * x as f64 / n.max(1) as f64;
        eprintln!(
            "{lang}: {n} misspelt titles; suggestion {suggested} ({:.1} %); words equal {exact} \
             ({:.1} %), equal or stem {stems} ({:.1} %); suggested query ranks it first {first} \
             ({:.1} %); misspelt query itself ranks it first {baseline} ({:.1} %)",
            share(suggested),
            share(exact),
            share(stems),
            share(first),
            share(baseline)
        );
        eprintln!(
            "{lang} suggest time: mean {:.2} ms, slowest {:.2} ms over {n} queries",
            suggest_time.as_secs_f64() * 1000.0 / n.max(1) as f64,
            slowest.as_secs_f64() * 1000.0
        );
        eprintln!(
            "{lang} causes: no suggestion, accented title {none_accent}, plain title {none_plain}; \
             suggestion not exact: stem only {by_stem}, differs only by accents {by_accent}, \
             other {by_other} (of which accented title {other_accent_title})"
        );
    }
}

/// The worst case for `suggest`: queries of eight gibberish words of 8 letters each, which match
/// nothing and make every word a rare one. Prints the mean and slowest time per query.
#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn gibberish_suggestion_time() {
    let (_dir, store, _items) = store(&["en"]);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut word = || -> String {
        (0..8)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                char::from(b'a' + ((state >> 33) % 26) as u8)
            })
            .collect()
    };
    let (mut total, mut slowest) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    let runs = 50;
    for _ in 0..runs {
        let query = (0..8).map(|_| word()).collect::<Vec<_>>().join(" ");
        let started = std::time::Instant::now();
        let suggestion = store.suggest(&query, 0).unwrap();
        let took = started.elapsed();
        total += took;
        slowest = slowest.max(took);
        assert!(suggestion.is_none() || !suggestion.unwrap().is_empty());
    }
    eprintln!(
        "gibberish: mean {:.1} ms, slowest {:.1} ms per 8-word query over {runs} queries",
        total.as_secs_f64() * 1000.0 / f64::from(runs),
        slowest.as_secs_f64() * 1000.0
    );
}

/// Lowercase words without the accents of de and fr, so a suggestion can be compared ignoring them.
fn fold_all(words: &[String]) -> Vec<String> {
    let fold = |c: char| match c {
        'à' | 'â' | 'ä' | 'á' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' => 'i',
        'ô' | 'ö' | 'ó' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ç' => 'c',
        c => c,
    };
    words
        .iter()
        .map(|w| w.chars().map(fold).collect())
        .collect()
}

/// False suggestions: a seeded sample (`MYRIAD_QUALITY_RARE`, default 300) of correctly spelt
/// one-word titles (4+ letters, unique) whose word matches fewer than three pages, searched
/// unchanged with `did_you_mean` on. Prints how often a suggestion appears (each is a wrong
/// "correction") and whether the article still ranks first.
#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn correct_rare_words_get_no_suggestion() {
    let size: usize = std::env::var("MYRIAD_QUALITY_RARE")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300);
    let ranking = Ranking::new(1.5, 0.3, 0.5);
    for lang in ["en", "de", "fr"] {
        let (_dir, store, items) = store(&[lang]);
        let items = &items[0].1;
        let mut titles: HashMap<String, usize> = HashMap::new();
        for (query, _) in items {
            *titles.entry(query.to_lowercase()).or_default() += 1;
        }
        let mut pool: Vec<(&String, &String)> = items
            .iter()
            .filter(|(query, _)| {
                titles[&query.to_lowercase()] == 1 && {
                    let w = words(query);
                    w.len() == 1 && w[0].chars().count() >= 4
                }
            })
            .map(|(query, url)| (query, url))
            .collect();
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for i in (1..pool.len()).rev() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            pool.swap(i, (state >> 33) as usize % (i + 1));
        }
        let (mut n, mut suggested, mut first_all, mut first_suggested) = (0, 0, 0, 0);
        for (query, url) in pool {
            if n == size {
                break;
            }
            let query = query.to_lowercase();
            let (results, or_fallback) = store
                .search_with(&query, LIMIT, Some(&ranking), None)
                .unwrap();
            // Rare: the word matches fewer than three pages.
            if or_fallback || results.len() >= 3 {
                continue;
            }
            n += 1;
            let ranks_first = results.first().is_some_and(|r| &r.url == url);
            first_all += usize::from(ranks_first);
            if store.suggest(&query, results.len()).unwrap().is_some() {
                suggested += 1;
                first_suggested += usize::from(ranks_first);
            }
        }
        eprintln!(
            "{lang}: {n} correct rare words; suggestion {suggested} ({:.1} %); article ranks first \
             {first_all} of {n}, {first_suggested} of the {suggested} with a suggestion",
            100.0 * suggested as f64 / n.max(1) as f64
        );
    }
}

/// Fusion weight of the local index and of the peer, as the engine's defaults.
const FUSE_WEIGHT: f64 = 1.0;
/// `MYRIAD_MERGE_SOURCE_BONUS` default. Pages are in one half only here, so it never applies.
const FUSE_BONUS: f64 = 0.1;
/// Reciprocal rank fusion's constant, as in `engine/src/peers/merge.rs`.
const RRF_K: f64 = 60.0;
/// Title separators before a site name, as `engine/src/peers/merge.rs` has them.
const SITE_SEPARATORS: [&str; 5] = [" - ", " | ", " – ", " — ", " · "];

/// Copy of the engine's `match_class`: 0 when the title, or the title without a trailing site
/// name, has exactly the query's words in order; 1 when it has all of them; 2 otherwise.
fn match_class(query: &str, title: &str) -> u8 {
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

/// Copy of the engine's `fuse` for one local list and one high-trust peer's list (no factors, no
/// low-trust sources): the URLs of the merged list in order. Each page scores its best
/// `w / (60 + rank)` times `1 + bonus` per extra source; sorted by class (when `query` is given)
/// and then score, stable so local comes first on ties.
fn fuse(query: Option<&str>, local: &[(String, String)], peer: &[(String, String)]) -> Vec<String> {
    // (url, title, best score, sources)
    let mut entries: Vec<(String, String, f64, u32)> = Vec::new();
    let mut by_url: HashMap<String, usize> = HashMap::new();
    for list in [local, peer] {
        for (rank, (url, title)) in list.iter().enumerate() {
            let score = FUSE_WEIGHT / (RRF_K + (rank + 1) as f64);
            if let Some(&at) = by_url.get(url) {
                entries[at].2 = entries[at].2.max(score);
                entries[at].3 += 1;
            } else {
                by_url.insert(url.clone(), entries.len());
                entries.push((url.clone(), title.clone(), score, 1));
            }
        }
    }
    let mut fused: Vec<(u8, f64, String)> = entries
        .into_iter()
        .map(|(url, title, best, sources)| {
            let class = query.map_or(0, |query| match_class(query, &title));
            (
                class,
                best * (1.0 + FUSE_BONUS * f64::from(sources - 1)),
                url,
            )
        })
        .collect();
    fused.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    fused.into_iter().map(|(_, _, url)| url).collect()
}

/// Match classes (engine decision 6): the corpus of each language split at random into two
/// indexes of half the pages (seeded), every unique article title searched on both, the two
/// lists merged as the engine does, with and without title match classes. Prints rank 1, top 10
/// and MRR@100 per language for all titles, one-word titles and shared-word titles.
#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn match_classes_on_two_merged_indexes() {
    let ranking = Ranking::new(1.5, 0.3, 0.5);
    let suffix = std::env::var("MYRIAD_QUALITY_TITLE_SUFFIX").unwrap_or_default();
    for lang in ["en", "de", "fr"] {
        let path = corpus_dir().join(format!("{lang}.jsonl"));
        let file = std::fs::File::open(&path)
            .unwrap_or_else(|err| panic!("{}: {err} (run make search-quality)", path.display()));
        let mut lines: Vec<Line> = std::io::BufReader::new(file)
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for i in (1..lines.len()).rev() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            lines.swap(i, (state >> 33) as usize % (i + 1));
        }
        let mut titles: HashMap<String, usize> = HashMap::new();
        let mut in_titles: HashMap<String, usize> = HashMap::new();
        for line in &lines {
            *titles.entry(line.query.to_lowercase()).or_default() += 1;
            let mut seen = words(&line.query);
            seen.dedup();
            for word in seen {
                *in_titles.entry(word).or_default() += 1;
            }
        }
        let half = lines.len() / 2;
        let mut stores = Vec::new();
        let (first, second) = lines.split_at_mut(half);
        for part in [first, second] {
            let dir = tempfile::tempdir().unwrap();
            let store = open_store(dir.path());
            for line in part.iter_mut() {
                line.document.title.push_str(&suffix);
                let id = common::canonical_page_id(&line.document.url).unwrap();
                store.ingest(&id, &line.document).unwrap();
            }
            store.commit_pending().unwrap();
            stores.push((dir, store));
        }
        let (mut off, mut on) = (Tallies::default(), Tallies::default());
        for line in &lines {
            if titles[&line.query.to_lowercase()] > 1 {
                continue;
            }
            let [local, peer] = [&stores[0].1, &stores[1].1].map(|store| {
                let (results, _) = store
                    .search_with(&line.query, LIMIT, Some(&ranking), None)
                    .unwrap();
                results
                    .into_iter()
                    .map(|r| (r.url, r.title))
                    .collect::<Vec<_>>()
            });
            let one = words(&line.query);
            let classes = [
                true,
                one.len() == 1,
                one.len() == 1 && in_titles[&one[0]] > SHARED,
            ];
            for (tallies, query) in [(&mut off, None), (&mut on, Some(line.query.as_str()))] {
                let rank = fuse(query, &local, &peer)
                    .iter()
                    .position(|url| *url == line.document.url)
                    .map(|i| i + 1)
                    .filter(|rank| *rank <= LIMIT);
                for (i, _) in classes.iter().enumerate().filter(|(_, c)| **c) {
                    tallies.0[i].add(rank);
                }
            }
        }
        off.print(&format!("{lang} merged, classes off"));
        on.print(&format!("{lang} merged, classes on"));
    }
}

/// Topic-like queries built from a page's lead text: per language a seeded sample of
/// `MYRIAD_QUALITY_TOPICS` (default 500) pages. Per page the two rarest words (by pages of the
/// language's corpus whose lead holds them, 5+ letters, at least 2 pages, not in the title) of its
/// lead give a "lead" query; one title word (4+ letters) plus the rarest lead word gives a
/// "title+lead" query. The page itself is the only relevant page counted, so the rank is a lower
/// bound of the quality; the comparison between runs (with and without
/// `MYRIAD_QUALITY_URL_WORDS`) is what counts. Prints rank 1, top 10 and MRR@100.
#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn topic_queries_find_the_page_their_words_came_from() {
    let size: usize = std::env::var("MYRIAD_QUALITY_TOPICS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(500);
    let ranking = Ranking::new(1.5, 0.3, 0.5);
    for lang in ["en", "de", "fr"] {
        let (_dir, store, _) = store(&[lang]);
        let path = corpus_dir().join(format!("{lang}.jsonl"));
        let file = std::fs::File::open(&path).unwrap();
        let lines: Vec<Line> = std::io::BufReader::new(file)
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        let lead_words = |line: &Line| -> Vec<String> {
            let mut seen = words(&line.document.snippet_text);
            seen.sort();
            seen.dedup();
            seen
        };
        let mut df: HashMap<String, usize> = HashMap::new();
        for line in &lines {
            for word in lead_words(line) {
                *df.entry(word).or_default() += 1;
            }
        }
        let mut pool: Vec<usize> = (0..lines.len()).collect();
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for i in (1..pool.len()).rev() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            pool.swap(i, (state >> 33) as usize % (i + 1));
        }
        let (mut lead, mut mixed) = (Tally::default(), Tally::default());
        for &at in &pool {
            if lead.queries == size {
                break;
            }
            let line = &lines[at];
            let title = words(&line.query);
            let mut rare: Vec<(usize, String)> = lead_words(line)
                .into_iter()
                .filter(|w| w.chars().count() >= 5 && !w.chars().any(char::is_numeric))
                .filter(|w| !title.contains(w) && df[w] >= 2)
                .map(|w| (df[&w], w))
                .collect();
            rare.sort();
            let Some(title_word) = title.iter().find(|w| w.chars().count() >= 4) else {
                continue;
            };
            if rare.len() < 2 {
                continue;
            }
            let queries = [
                (&mut lead, format!("{} {}", rare[0].1, rare[1].1)),
                (&mut mixed, format!("{title_word} {}", rare[0].1)),
            ];
            for (tally, query) in queries {
                let (results, _) = store
                    .search_with(&query, LIMIT, Some(&ranking), None)
                    .unwrap();
                let rank = results
                    .iter()
                    .position(|r| r.url == line.document.url)
                    .map(|i| i + 1);
                tally.add(rank);
            }
        }
        eprintln!("{}", lead.line(&format!("{lang} topic, lead words")));
        eprintln!("{}", mixed.line(&format!("{lang} topic, title+lead")));
    }
}

#[test]
#[ignore = "needs make testbed-data and the corpus; run by make search-quality"]
fn known_items_are_found_by_their_titles() {
    let ranking = Ranking::new(1.5, 0.3, 0.5);
    let shown: usize = std::env::var("MYRIAD_QUALITY_SHOW_MISSES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    // One language per store, as each compose node crawls one Wikipedia, then all three in one.
    let runs: [(&str, &[&str]); 4] = [
        ("", &["en"]),
        ("", &["de"]),
        ("", &["fr"]),
        ("mixed ", &["en", "de", "fr"]),
    ];
    for (run, langs) in runs {
        let (_dir, store, items) = store(langs);
        // A title in several languages ("Golf") names several known items; only unique ones
        // count. Per word, the titles it is in.
        let mut titles: HashMap<String, usize> = HashMap::new();
        let mut in_titles: HashMap<String, usize> = HashMap::new();
        for (_, items) in &items {
            for (query, _) in items {
                *titles.entry(query.to_lowercase()).or_default() += 1;
                let mut seen = words(query);
                seen.dedup();
                for word in seen {
                    *in_titles.entry(word).or_default() += 1;
                }
            }
        }
        let mut total = Tallies::default();
        for (lang, items) in &items {
            let mut tallies = Tallies::default();
            let mut misses = 0;
            for (query, url) in items {
                if titles[&query.to_lowercase()] > 1 {
                    continue;
                }
                // The service's path: the ranking's factors, all 1 without filters.
                let (results, _) = store
                    .search_with(query, LIMIT, Some(&ranking), None)
                    .unwrap();
                let rank = results.iter().position(|r| &r.url == url).map(|i| i + 1);
                let one = words(query);
                let classes = [
                    true,
                    one.len() == 1,
                    one.len() == 1 && in_titles[&one[0]] > SHARED,
                ];
                for (i, _) in classes.iter().enumerate().filter(|(_, c)| **c) {
                    tallies.0[i].add(rank);
                    total.0[i].add(rank);
                }
                if rank != Some(1) && misses < shown {
                    misses += 1;
                    let first: Vec<&str> =
                        results.iter().take(3).map(|r| r.title.as_str()).collect();
                    eprintln!("{run}{lang} {query:?}: rank {rank:?}, first {first:?}");
                }
            }
            tallies.print(&format!("{run}{lang}"));
        }
        if langs.len() > 1 {
            total.print(&format!("{run}all"));
        }
    }
}
