use std::collections::HashSet;
use std::sync::Arc;

use proptest::prelude::*;
use tempfile::TempDir;

use common::bloom::{self, Bloom};
use common::releases::LABEL_TIER_MAX_BYTES;
use common::{
    DeleteRequest, IngestDocument, Language, LocalOverride, Role, SubscribedRelease, TagDirection,
};

use super::*;
use crate::ranking::Favored;
use crate::store::analysis::title_keys;
use crate::store::filters::{Memberships, Termed};
use crate::store::host;
use crate::testutil::store::{add, open, page, urls};
use crate::testutil::{release, spawn_engine, spawn_engine_with, take};

#[test]
fn english_stemming_matches_inflections() {
    let (_dir, store) = open();
    let url = "https://en.example.test/dog";
    add(
        &store,
        &page(url, "Dog", "The dog was running", Some(Language::En)),
    );
    assert_eq!(urls(&store, "run"), [url]);
    assert_eq!(urls(&store, "runs"), [url]);
}

#[test]
fn url_words_are_decoded_lowercased_and_free_of_noise() {
    use crate::store::analysis::url_words;
    assert_eq!(
        url_words("www.Example.com:8080/blog/Hudson-River_valley/index.html?x=1"),
        "example blog hudson river valley"
    );
    assert_eq!(
        url_words("de.wiki.test/wiki/%C3%96kologie_%281959%29"),
        "de wiki test ökologie 1959"
    );
    assert_eq!(
        url_words("a.test/2018/09/12/post-123.php"),
        "a test 2018 post"
    );
    assert_eq!(url_words("a.test"), "a test");
}

#[test]
fn url_words_match_only_when_on_and_a_title_word_still_wins() {
    let dir = TempDir::new().unwrap();
    let on = Store::open(dir.path(), 160, 1)
        .unwrap()
        .with_url_words(true);
    let by_url = "https://example.test/guides/kayaking-basics";
    add(&on, &page(by_url, "Welcome", "paddle", Some(Language::En)));
    assert_eq!(urls(&on, "kayaking"), [by_url]);
    // Stemmed as the page's body is.
    assert_eq!(urls(&on, "guide"), [by_url]);
    let titled = "https://example.test/x";
    add(&on, &page(titled, "Kayaking", "paddle", Some(Language::En)));
    assert_eq!(urls(&on, "kayaking"), [titled, by_url]);
    drop(on);
    // Off, the words are neither searched nor written for pages ingested while it was off.
    let off = Store::open(dir.path(), 160, 1).unwrap();
    assert_eq!(urls(&off, "kayaking"), [titled]);
}

#[test]
fn german_stemming_matches_inflections() {
    let (_dir, store) = open();
    let url = "https://de.example.test/stadt";
    add(
        &store,
        &page(url, "Stadt", "Die Häuser sind alt", Some(Language::De)),
    );
    assert_eq!(urls(&store, "Haus"), [url]);
}

#[test]
fn french_stemming_matches_inflections() {
    let (_dir, store) = open();
    let url = "https://fr.example.test/ville";
    add(
        &store,
        &page(url, "Ville", "Les maisons sont belles", Some(Language::Fr)),
    );
    assert_eq!(urls(&store, "maison"), [url]);
}

#[test]
fn neutral_field_is_unstemmed() {
    let (_dir, store) = open();
    let url = "https://xx.example.test/a";
    add(&store, &page(url, "A", "The dog was running", None));
    assert!(urls(&store, "run").is_empty());
    assert_eq!(urls(&store, "Running"), [url]);
}

#[test]
fn prefixes_match_stems_in_stemmed_fields() {
    let (_dir, store) = open();
    let url = "https://en.example.test/lib";
    add(
        &store,
        &page(
            url,
            "Libraries",
            "Public libraries lend books",
            Some(Language::En),
        ),
    );
    assert_eq!(urls(&store, "librar*"), [url]);
    assert_eq!(urls(&store, "LEND*"), [url]);
}

#[test]
fn title_match_outranks_body_match() {
    let (_dir, store) = open();
    let body = "https://example.test/body";
    let title = "https://example.test/title";
    add(
        &store,
        &page(
            body,
            "Search libraries",
            "tantivy is a search library",
            Some(Language::En),
        ),
    );
    add(
        &store,
        &page(
            title,
            "Tantivy",
            "a search library written in Rust",
            Some(Language::En),
        ),
    );
    assert_eq!(urls(&store, "tantivy"), [title, body]);
}

#[test]
fn a_page_titled_exactly_as_the_query_outranks_longer_titles_with_more_mentions() {
    let (_dir, store) = open();
    let exact = "https://example.test/water";
    add(
        &store,
        &page(
            exact,
            "Water",
            "a chemical substance; water covers the earth",
            Some(Language::En),
        ),
    );
    for (i, title) in ["Water polo", "Water supply", "Water wheel"]
        .iter()
        .enumerate()
    {
        add(
            &store,
            &page(
                &format!("https://example.test/{i}"),
                title,
                "water water water in the water by the water",
                Some(Language::En),
            ),
        );
    }
    // Case and punctuation do not matter.
    assert_eq!(urls(&store, "water")[0], exact);
    assert_eq!(urls(&store, "WATER!")[0], exact);
    assert_eq!(urls(&store, "water polo")[0], "https://example.test/0");
}

#[test]
fn a_site_name_after_the_title_does_not_hide_the_exact_match() {
    let (_dir, store) = open();
    for i in 0..20 {
        add(
            &store,
            &page(
                &format!("https://en.wiki.test/wiki/{i}"),
                &format!("Topic {i} - Wikipedia"),
                "an article about something else",
                Some(Language::En),
            ),
        );
    }
    let exact = "https://en.wiki.test/wiki/River";
    add(
        &store,
        &page(
            exact,
            "River - Wikipedia",
            "a river is a natural stream of water",
            Some(Language::En),
        ),
    );
    add(
        &store,
        &page(
            "https://en.wiki.test/wiki/Hudson_River",
            "Hudson River - Wikipedia",
            "the river river river of New York",
            Some(Language::En),
        ),
    );
    assert_eq!(urls(&store, "river")[0], exact);
    assert_eq!(
        title_keys("Rivers | A – B · Wiki"),
        ["rivers", "rivers a", "rivers a b", "rivers a b wiki"]
    );
}

#[test]
fn pages_of_a_language_few_pages_have_are_not_crushed_by_the_others_lengths() {
    let (_dir, store) = open();
    // Thirty long English pages and one page whose language went undetected: tantivy's own
    // statistics average the neutral fields' lengths over all 31 pages, so the one page
    // looked thirty times too long.
    let filler = "the quick brown fox jumps over the lazy dog ".repeat(20);
    for i in 0..30 {
        // Three mention it once, so it is a rare word among the English pages.
        let star = if i < 3 {
            "a star rich in manganese"
        } else {
            "a star"
        };
        add(
            &store,
            &page(
                &format!("https://en.test/{i}"),
                &format!("Star catalogue {i}"),
                &format!("{filler} {star} {filler}"),
                Some(Language::En),
            ),
        );
    }
    let neutral = "https://elements.test/mn";
    add(
        &store,
        &page(
            neutral,
            "Manganese metal",
            "Manganese, 25Mn: manganese is a hard metal; manganese ore",
            None,
        ),
    );
    assert_eq!(urls(&store, "manganese")[0], neutral);
}

#[test]
fn reingest_replaces_the_page() {
    let (_dir, store) = open();
    add(
        &store,
        &page("https://example.test/a", "Old", "alpha", None),
    );
    add(
        &store,
        &page("http://example.test/a?utm_source=x", "New", "beta", None),
    );
    assert!(urls(&store, "alpha").is_empty());
    assert_eq!(urls(&store, "beta"), ["http://example.test/a?utm_source=x"]);
}

#[test]
fn limit_bounds_the_results() {
    let (_dir, store) = open();
    for i in 0..5 {
        add(
            &store,
            &page(&format!("https://example.test/{i}"), "T", "word", None),
        );
    }
    assert_eq!(store.search("word", 3, None).unwrap().0.len(), 3);
    assert!(store.search("word", 0, None).unwrap().0.is_empty());
    assert!(store.search("nothing", 0, None).unwrap().0.is_empty());
}

#[test]
fn snippets_of_large_pages_matched_by_their_titles_are_cheap() {
    let (_dir, store) = open();
    // 3.4 MB of snippet text without the query's word.
    let text = "filler words that never match the query here ".repeat(75_000);
    for i in 0..20 {
        let document = page(&format!("https://big.test/{i}"), "needle", &text, None);
        add(&store, &document);
    }
    let start = std::time::Instant::now();
    let (results, _) = store.search("needle", 20, None).unwrap();
    let took = start.elapsed();
    assert_eq!(results.len(), 20);
    assert!(results[0].snippet.starts_with("filler words"));
    // In the debug profile: about 21 s for the whole pages, under 1 s for the window.
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
}

/// A store with the given link signals, a commit per page.
fn open_with_links(anchor_text: bool, hosts_boost: Score) -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, 1)
        .unwrap()
        .with_links(Links::new(anchor_text, hosts_boost, 1_000));
    (dir, store)
}

fn linking(url: &str, to: &str, text: &str) -> IngestDocument {
    IngestDocument {
        links: vec![common::OutLink {
            url: to.into(),
            text: text.into(),
        }],
        ..page(url, "Links", "a page of links", Some(Language::En))
    }
}

#[test]
fn anchor_text_finds_a_page_by_the_words_others_link_to_it_with_only_when_on() {
    let target = "https://b.test/h2o";
    for on in [false, true] {
        let (_dir, store) = open_with_links(on, 0.0);
        add(
            &store,
            &linking("https://a.test/1", target, "dihydrogen monoxide"),
        );
        add(
            &store,
            &page(target, "H2O", "a molecule", Some(Language::En)),
        );
        let found = urls(&store, "dihydrogen");
        assert_eq!(found.contains(&target.to_owned()), on, "{found:?}");
    }
}

#[tokio::test]
async fn more_linking_hosts_lift_a_page_only_when_the_boost_is_on() {
    let ranked = |store: &Store| -> Vec<String> {
        let ranking = Ranking::new(1.5, 0.3, 0.5);
        let (results, _) = store
            .search_with("river", 20, Some(&ranking), None)
            .unwrap();
        results.into_iter().map(|r| r.url).collect()
    };
    for boost in [0.0, 0.1] {
        let (_dir, store) = open_with_links(false, boost);
        // Three other hosts link to the second page; the first says "river" once more.
        for host in ["x.test", "y.test", "z.test"] {
            add(
                &store,
                &linking(&format!("https://{host}/"), "https://b.test/2", "a stream"),
            );
        }
        add(
            &store,
            &page(
                "https://b.test/1",
                "River",
                "the river, a river",
                Some(Language::En),
            ),
        );
        add(
            &store,
            &page(
                "https://b.test/2",
                "River",
                "the river, a stream",
                Some(Language::En),
            ),
        );
        let first = ranked(&store)[0].clone();
        let lifted = first == "https://b.test/2";
        assert_eq!(lifted, boost > 0.0, "{boost}: {first}");
    }
}

/// Score of each result URL for `query`, run as AND, with or without `ranking`.
fn scores(store: &Store, query: &str, ranking: Option<&Ranking>) -> HashMap<String, Score> {
    let mut reading = Reading::default();
    let ast = classic(
        query_grammar::parse_query_lenient(query).0,
        false,
        &mut reading,
    );
    let prefixes = store.prefix_queries(&reading.prefixes).unwrap();
    let searcher = store.reader.searcher();
    let built = store.query(&ast.unwrap(), &prefixes, &reading.positive.join(" "), true);
    store
        .top(
            &searcher,
            built.as_ref(),
            20,
            ranking.map(|ranking| (ranking, None)),
        )
        .unwrap()
        .into_iter()
        .map(|(score, address)| {
            let doc: TantivyDocument = searcher.doc(address).unwrap();
            (store.result(&doc, query).url, score)
        })
        .collect()
}

#[tokio::test]
async fn favor_disfavor_and_penalty_scale_the_bm25_score() {
    let (_dir, store) = open();
    let url = |host: &str| format!("https://{host}/a");
    let hosts = [
        "fav.test",
        "plain.test",
        "dis.test",
        "both.test",
        "slop.test",
    ];
    for host in hosts {
        add(&store, &page(&url(host), "T", "word", None));
    }
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:fav.test/a", "domain:both.test"]),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["domain:dis.test", "page:both.test/a"]),
            ),
        ],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    ranking.set_slop_shares(HashMap::from([("slop.test".to_owned(), 0.5)]));
    let plain = scores(&store, "word", None);
    let ranked = scores(&store, "word", Some(&ranking));
    // Equal pages, so equal BM25.
    assert!(
        plain
            .values()
            .all(|score| *score == plain[&url("plain.test")])
    );
    for (host, factor) in [
        ("fav.test", 1.5),
        ("plain.test", 1.0),
        ("dis.test", 0.3),
        ("both.test", 1.5 * 0.3),
        ("slop.test", 0.5_f32.powf(0.5)),
    ] {
        assert_eq!(ranked[&url(host)], plain[&url(host)] * factor, "{host}");
    }
    let (results, _) = store.search("word", 20, Some(&ranking)).unwrap();
    let order: Vec<String> = results.into_iter().map(|result| result.url).collect();
    let expected = [
        "fav.test",
        "plain.test",
        "slop.test",
        "both.test",
        "dis.test",
    ]
    .map(url);
    assert_eq!(order, expected);
}

/// A favor and a host's slop penalty cancel; a page with only one of them, or a disfavor with the
/// penalty, keeps what it has. Results from penalized hosts say so.
#[tokio::test]
async fn a_favor_and_the_slop_penalty_cancel() {
    let (_dir, store) = open();
    let url = |host: &str| format!("https://{host}/a");
    let hosts = ["favslop.test", "fav.test", "slop.test", "disslop.test"];
    for host in hosts {
        add(&store, &page(&url(host), "T", "word", None));
    }
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:favslop.test/a", "page:fav.test/a"]),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["page:disslop.test/a"]),
            ),
        ],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    ranking.set_slop_shares(HashMap::from(
        ["favslop.test", "slop.test", "disslop.test"].map(|host| (host.to_owned(), 1.0)),
    ));
    let plain = scores(&store, "word", None);
    let ranked = scores(&store, "word", Some(&ranking));
    for (host, factor) in [
        // As if neither applied.
        ("favslop.test", 1.0),
        ("fav.test", 1.5),
        ("slop.test", 0.5),
        ("disslop.test", 0.3 * 0.5),
    ] {
        assert_eq!(ranked[&url(host)], plain[&url(host)] * factor, "{host}");
    }
    let (results, _) = store.search("word", 20, Some(&ranking)).unwrap();
    let seen: Vec<(String, bool)> = results.into_iter().map(|r| (r.url, r.slop_host)).collect();
    // Only `fav` is favored; the page with the cancelled favor ranks by its plain score.
    let expected = [
        ("fav.test", false),
        ("favslop.test", true),
        ("slop.test", true),
        ("disslop.test", true),
    ]
    .map(|(host, slop)| (url(host), slop));
    assert_eq!(seen, expected);
}

/// The URLs `store` returns for `query` with `ranking`, up to `limit`.
fn ranked_urls(store: &Store, query: &str, limit: usize, ranking: Option<&Ranking>) -> Vec<String> {
    let (results, _) = store.search(query, limit, ranking).unwrap();
    results.into_iter().map(|result| result.url).collect()
}

/// The README's test: every favored page among the top 1,000 comes before any other.
#[tokio::test]
async fn a_favored_page_at_bm25_rank_500_comes_first() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, 100).unwrap();
    // Page `i` says the word `n − i` times, so BM25 ranks the pages about in order (lengths are
    // stored rounded).
    let n = 1_100;
    let url = |i: usize| format!("https://p{i}.test/a");
    for i in 0..n {
        add(&store, &page(&url(i), "T", &"word ".repeat(n - i), None));
    }
    store.commit_pending().unwrap();
    store.reader.reload().unwrap();
    let plain = ranked_urls(&store, "word", n, None);
    let rank = |page: &str| plain.iter().position(|u| u == page).unwrap();
    assert!((400..700).contains(&rank(&url(500))), "{}", rank(&url(500)));
    assert!(rank(&url(1_050)) > 1_000, "{}", rank(&url(1_050)));
    let engine = spawn_engine(
        vec![(
            Some(Role::Favor),
            release("useful", 1, &["page:p500.test/a", "page:p1050.test/a"]),
        )],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    // Favored before not favored, then by score: beyond rank 1,000 too.
    let ranked = ranked_urls(&store, "word", 20, Some(&ranking));
    assert_eq!(ranked[..3], [url(500), url(1_050), plain[0].clone()]);
    assert_eq!(ranked.len(), 20);
}

#[tokio::test]
async fn two_favor_filters_lift_more_than_one_and_favor_times_disfavor_is_not_favored() {
    let (_dir, store) = open();
    let url = |host: &str| format!("https://{host}/a");
    // Equal BM25 for the first two; `mixed` says the word once more than `plain`.
    for (host, times) in [
        ("two.test", 3),
        ("one.test", 3),
        ("plain.test", 3),
        ("mixed.test", 4),
    ] {
        add(&store, &page(&url(host), "T", &"word ".repeat(times), None));
    }
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:two.test/a", "page:one.test/a"]),
            ),
            (
                Some(Role::Favor),
                release("credible", 1, &["page:two.test/a", "page:mixed.test/a"]),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["page:mixed.test/a"]),
            ),
        ],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    let plain = scores(&store, "word", None);
    let ranked = scores(&store, "word", Some(&ranking));
    assert_eq!(
        ranked[&url("two.test")],
        plain[&url("two.test")] * (1.5 * 1.5)
    );
    // 1.5 × 0.3 is below 1: not favored, so ranked by its lower score after `plain`.
    let order = ranked_urls(&store, "word", 20, Some(&ranking));
    let expected = ["two.test", "one.test", "plain.test", "mixed.test"].map(url);
    assert_eq!(order, expected);
}

/// The page states read ahead per segment follow a new release and new pages.
#[tokio::test]
async fn the_label_factors_follow_new_releases_and_new_pages_after_a_search() {
    let (_dir, store) = open();
    let url = |host: &str| format!("https://{host}/a");
    for host in ["a.test", "b.test"] {
        add(&store, &page(&url(host), "T", "word", None));
    }
    let first = spawn_engine(
        vec![(Some(Role::Favor), release("useful", 1, &["page:a.test/a"]))],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    let held = take(&ranking, &first, &HashMap::new()).await.unwrap();
    let factors = |ranking: &Ranking| -> HashMap<String, Score> {
        let plain = scores(&store, "word", None);
        let ranked = scores(&store, "word", Some(ranking));
        plain
            .into_iter()
            .map(|(url, score)| (url.clone(), ranked[&url] / score))
            .collect()
    };
    assert_eq!(
        factors(&ranking),
        HashMap::from([(url("a.test"), 1.5), (url("b.test"), 1.0)])
    );
    // A new version holds the other page and one ingested after the first search.
    let second = spawn_engine(
        vec![(
            Some(Role::Favor),
            release("useful", 2, &["page:b.test/a", "page:c.test/a"]),
        )],
        vec![],
    )
    .await;
    take(&ranking, &second, &held).await.unwrap();
    add(&store, &page(&url("c.test"), "T", "word", None));
    assert_eq!(
        factors(&ranking),
        HashMap::from([
            (url("a.test"), 1.0),
            (url("b.test"), 1.5),
            (url("c.test"), 1.5)
        ])
    );
}

/// The page states held per segment follow a delete and a merge: the merged segment's ids
/// are read again under their new ordinals, and the merged-away segments are let go.
#[tokio::test]
async fn the_label_factors_follow_deletes_and_merges() {
    let (_dir, store) = open();
    let url = |host: &str| format!("https://{host}/a");
    // One commit, so one segment, per page.
    for host in ["a.test", "b.test", "c.test", "d.test"] {
        add(&store, &page(&url(host), "T", "word", None));
    }
    let engine = spawn_engine(
        vec![(
            Some(Role::Favor),
            release("useful", 1, &["page:a.test/a", "page:d.test/a"]),
        )],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    let factors = |ranking: &Ranking| -> HashMap<String, Score> {
        let plain = scores(&store, "word", None);
        let ranked = scores(&store, "word", Some(ranking));
        plain
            .into_iter()
            .map(|(url, score)| (url.clone(), ranked[&url] / score))
            .collect()
    };
    let after_delete = HashMap::from([
        (url("b.test"), 1.0),
        (url("c.test"), 1.0),
        (url("d.test"), 1.5),
    ]);
    let mut all = after_delete.clone();
    all.insert(url("a.test"), 1.5);
    assert_eq!(factors(&ranking), all);
    assert_eq!(ranking.held_segments(), 4);
    store
        .delete(&DeleteRequest {
            pages: vec!["a.test/a".into()],
            domains: vec![],
        })
        .unwrap();
    assert_eq!(factors(&ranking), after_delete);
    let segments = store.index.searchable_segment_ids().unwrap();
    store
        .writer
        .lock()
        .unwrap()
        .merge(&segments)
        .wait()
        .unwrap();
    store.reader.reload().unwrap();
    assert_eq!(store.reader.searcher().segment_readers().len(), 1);
    assert_eq!(factors(&ranking), after_delete);
    assert_eq!(ranking.held_segments(), 1);
    // A panic while the lock was held does not end ranked search.
    ranking.poison_page_states();
    assert_eq!(factors(&ranking), after_delete);
}

/// Without the page states read ahead and a bound on the factor, a word on 200,000 pages took
/// 1.6 s with the ranking (release build) against 0.1 ms without.
#[tokio::test]
async fn the_ranking_costs_little_on_a_word_most_pages_hold() {
    let (_dir, store) = open();
    {
        let f = &store.fields;
        let mut writer = store.writer.lock().unwrap();
        for i in 0..50_000 {
            let id = format!("h{}.example.test/p{i}", i % 500);
            let mut doc = TantivyDocument::new();
            doc.add_text(f.id, &id);
            doc.add_text(f.host, host(&id));
            doc.add_text(f.domain, "example.test");
            doc.add_text(f.url, format!("https://{id}"));
            doc.add_text(f.title, "T");
            doc.add_text(f.snippet_text, "word");
            doc.add_text(f.language, "neutral");
            doc.add_u64(f.crawled_at, 0);
            doc.add_text(f.bodies[NEUTRAL], "word ".repeat(i % 7 + 1));
            writer.add_document(doc).unwrap();
        }
        writer.commit().unwrap();
    }
    store.reader.reload().unwrap();
    let engine = spawn_engine(
        vec![(
            Some(Role::Favor),
            release("useful", 1, &["page:h1.example.test/p1"]),
        )],
        vec![],
    )
    .await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    ranking.set_slop_shares(HashMap::from([("h2.example.test".to_owned(), 0.5)]));
    // The first search reads the page states ahead; the second uses them.
    store.search("word", 20, Some(&ranking)).unwrap();
    let start = std::time::Instant::now();
    let (results, _) = store.search("word", 20, Some(&ranking)).unwrap();
    let took = start.elapsed();
    assert_eq!(results.len(), 20);
    // One favored page, fewer than the 20 asked for, so every matching page is scored
    // (`top_ranked`): about 5 ms in release and 90 ms in debug on an M-series Mac, against
    // 0.4 ms and 5 ms when the blocks can be skipped. The old per-page decoding, at its
    // measured release cost, would take 0.4 s here in release (estimated).
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    assert_eq!(results[0].url, "https://h1.example.test/p1");
    eprintln!("one pass over 50,000 matches: {took:?}");
    // The filter held as applied terms: the two passes of `top_ranked`.
    let favor = release("useful", 1, &["page:h1.example.test/p1"]);
    let ranking = termed(&store, vec![(Some(Role::Favor), favor)], vec![]).await;
    ranking.set_slop_shares(HashMap::from([("h2.example.test".to_owned(), 0.5)]));
    store.search("word", 20, Some(&ranking)).unwrap();
    let start = std::time::Instant::now();
    let (two_passes, _) = store.search("word", 20, Some(&ranking)).unwrap();
    let took = start.elapsed();
    eprintln!("two passes over 50,000 matches: {took:?}");
    // About 0.65 ms in release on an M-series Mac, against 3.1 ms for the one pass above in the
    // same run (D0045).
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    let urls = |results: &[SearchResult]| results.iter().map(|r| r.url.clone()).collect::<Vec<_>>();
    assert_eq!(urls(&two_passes), urls(&results));
}

const KEY: &str = "KEY";

/// A ranking from an engine serving `filters` marked `in_index` under [`KEY`], with each filter's
/// membership held as applied terms in `store`, decided by its Bloom filter.
async fn termed(
    store: &Store,
    filters: Vec<(Option<Role>, Bloom)>,
    overrides: Vec<LocalOverride>,
) -> Ranking {
    let mut memberships = Vec::new();
    let releases = filters
        .into_iter()
        .map(|(default_role, bloom)| {
            let release = SubscribedRelease {
                default_role,
                manifest: bloom.manifest().clone(),
                local_name: None,
                holder_key: Some(KEY.into()),
                in_index: true,
            };
            let domains = store.domains_held(&bloom).unwrap();
            let term = release.term().unwrap();
            memberships.push(Termed::from_bloom(term, Arc::new(bloom.clone()), domains));
            (release, bloom)
        })
        .collect();
    let engine = spawn_engine_with(releases, overrides).await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    let terms: Vec<String> = memberships.iter().map(|m| m.term.clone()).collect();
    store.set_memberships(Memberships::new(memberships));
    for term in terms {
        store.reconcile(&term).unwrap().unwrap();
        store.memberships().get(&term).unwrap().mark_applied();
    }
    ranking
}

/// `(url, score)` of the top `limit` for `query` as `search_with` ranks them.
fn top_scored(
    store: &Store,
    query: &str,
    limit: usize,
    ranking: &Ranking,
    choice: Option<&Choice>,
) -> Vec<(String, Score)> {
    let mut reading = Reading::default();
    let ast = classic(
        query_grammar::parse_query_lenient(query).0,
        false,
        &mut reading,
    );
    let prefixes = store.prefix_queries(&reading.prefixes).unwrap();
    let searcher = store.reader.searcher();
    let built = store.query(&ast.unwrap(), &prefixes, &reading.positive.join(" "), true);
    store
        .top(&searcher, built.as_ref(), limit, Some((ranking, choice)))
        .unwrap()
        .into_iter()
        .map(|(score, address)| {
            let doc: TantivyDocument = searcher.doc(address).unwrap();
            (store.result(&doc, query).url, score)
        })
        .collect()
}

/// `(url, score)` of each result in rank order.
type Scored = Vec<(String, Score)>;

/// [`top_scored`] with the terms held now, and with none, so every filter takes its Bloom test
/// in one pass.
fn with_and_without_terms(
    store: &Store,
    query: &str,
    limit: usize,
    ranking: &Ranking,
    choice: Option<&Choice>,
) -> (Scored, Scored) {
    let with = top_scored(store, query, limit, ranking, choice);
    let held = store.memberships();
    store.set_memberships(Memberships::default());
    let without = top_scored(store, query, limit, ranking, choice);
    *store.memberships.write().unwrap() = held;
    (with, without)
}

#[tokio::test]
async fn a_search_takes_two_passes_only_when_every_raising_filter_is_applied_terms() {
    let (_dir, store) = open();
    add(&store, &page("https://a.test/1", "T", "word", None));
    let ranking = termed(
        &store,
        vec![
            (Some(Role::Favor), release("useful", 1, &["page:a.test/1"])),
            (None, release("friendly", 1, &["domain:a.test"])),
        ],
        vec![],
    )
    .await;
    let searcher = store.reader.searcher();
    let favored = |choice: Option<&Choice>| {
        ranking
            .tweak(&searcher, choice, &store.memberships())
            .favored
    };
    let useful = format!("{KEY}/useful");
    assert_eq!(
        favored(None),
        Some(Favored {
            terms: vec![useful.clone()],
            ..Favored::default()
        })
    );
    // A label filter chosen to favor: its domain is the condition.
    let choice = Choice {
        favor: HashSet::from(["friendly".to_owned()]),
        disfavor: HashSet::new(),
    };
    let friendly = favored(Some(&choice)).unwrap();
    assert_eq!(friendly.domains, ["a.test"]);
    // A filter not yet applied, or none that raises a page: one pass.
    store.set_memberships(Memberships::new(vec![Termed::from_bloom(
        useful,
        Arc::new(release("useful", 1, &["page:a.test/1"])),
        HashSet::new(),
    )]));
    assert_eq!(favored(None), None);
    let none = Choice::default();
    assert_eq!(favored(Some(&none)), None);
}

#[tokio::test]
async fn two_passes_rank_as_one_with_domains_overrides_disfavor_and_penalty() {
    let (_dir, store) = open();
    let urls: Vec<String> = (0..12)
        .map(|i| format!("https://h{}.d{}.test/p{i}", i % 4, i % 3))
        .collect();
    for (i, url) in urls.iter().enumerate() {
        let text = format!("{} {}", "word ".repeat(i + 1), "filler ".repeat(12 - i));
        add(&store, &page(url, "T", &text, None));
    }
    let overrides = vec![
        LocalOverride {
            filter: "useful".into(),
            id: "page:h3.d0.test/p3".into(),
            direction: TagDirection::Belongs,
        },
        LocalOverride {
            filter: "useful".into(),
            id: "page:h0.d0.test/p0".into(),
            direction: TagDirection::DoesNotBelong,
        },
        LocalOverride {
            filter: "useful".into(),
            id: "domain:d2.test".into(),
            direction: TagDirection::Belongs,
        },
    ];
    let ranking = termed(
        &store,
        vec![
            (
                Some(Role::Favor),
                release(
                    "useful",
                    1,
                    &["page:h0.d0.test/p0", "page:h1.d1.test/p1", "domain:d1.test"],
                ),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["page:h1.d1.test/p1", "page:h2.d2.test/p2"]),
            ),
        ],
        overrides,
    )
    .await;
    ranking.set_slop_shares(HashMap::from([("h1.d1.test".to_owned(), 0.5)]));
    for limit in [1, 3, 5, 12] {
        let (with, without) = with_and_without_terms(&store, "word", limit, &ranking, None);
        assert_eq!(with, without, "limit {limit}");
    }
}

fn host_count() -> impl Strategy<Value = usize> {
    1usize..5
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// The two passes and the single pass by filters give the same pages in the same order with
    /// the same scores.
    #[test]
    fn two_passes_and_one_pass_rank_alike(
        pages in 2usize..30,
        hosts in host_count(),
        favored in prop::collection::vec(any::<bool>(), 30),
        disfavored in prop::collection::vec(any::<bool>(), 30),
        domain_entry in any::<bool>(),
        overrides in prop::collection::vec((0usize..30, any::<bool>(), any::<bool>()), 0..4),
        slop in prop::option::of(0usize..5),
        links in any::<bool>(),
        choose in any::<bool>(),
        limit in 1usize..12,
    ) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let dir = TempDir::new().unwrap();
            let mut store = Store::open(dir.path(), 160, 1).unwrap();
            if links {
                store = store.with_links(crate::links::Links::new(false, 0.5, 1_000));
            }
            let url = |i: usize| format!("https://h{}.d{}.test/p{i}", i % hosts, i % 3);
            let id = |i: usize| format!("h{}.d{}.test/p{i}", i % hosts, i % 3);
            for i in 0..pages {
                let text = format!("{} {}", "word ".repeat(i + 1), "filler ".repeat(30 - i));
                let mut document = page(&url(i), "T", &text, None);
                if links {
                    document.links = vec![common::OutLink {
                        url: url((i + 1) % pages),
                        text: String::new(),
                    }];
                }
                add(&store, &document);
            }
            let pick = |flags: &[bool]| -> Vec<String> {
                (0..pages).filter(|&i| flags[i]).map(|i| format!("page:{}", id(i))).collect()
            };
            fn strs(ids: &[String]) -> Vec<&str> {
                ids.iter().map(String::as_str).collect()
            }
            let mut useful = pick(&favored);
            if domain_entry {
                useful.push("domain:d1.test".into());
            }
            let stance = pick(&disfavored);
            let overrides: Vec<LocalOverride> = overrides
                .into_iter()
                .map(|(i, domain, belongs)| LocalOverride {
                    filter: "useful".into(),
                    id: if domain {
                        format!("domain:d{}.test", i % 3)
                    } else {
                        format!("page:{}", id(i % pages))
                    },
                    direction: if belongs {
                        TagDirection::Belongs
                    } else {
                        TagDirection::DoesNotBelong
                    },
                })
                .collect();
            let default_role = if choose { None } else { Some(Role::Favor) };
            let ranking = termed(
                &store,
                vec![
                    (default_role, release("useful", 1, &strs(&useful))),
                    (Some(Role::Disfavor), release("stance", 1, &strs(&stance))),
                ],
                overrides,
            )
            .await;
            if let Some(host) = slop {
                ranking.set_slop_shares(HashMap::from([(format!("h{host}.d{}.test", host % 3), 0.5)]));
            }
            let choice = choose.then(|| Choice {
                favor: HashSet::from(["useful".to_owned()]),
                disfavor: HashSet::from(["stance".to_owned()]),
            });
            let (with, without) =
                with_and_without_terms(&store, "word", limit, &ranking, choice.as_ref());
            assert_eq!(with, without);
        });
    }
}

fn language() -> impl Strategy<Value = Option<Language>> {
    prop_oneof![
        Just(None),
        Just(Some(Language::En)),
        Just(Some(Language::De)),
        Just(Some(Language::Fr)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn ingest_query_round_trip(
        path in "[a-z0-9]{1,12}",
        title in "[A-Za-zäöüéè ]{0,30}",
        words in prop::collection::vec("[a-zäöüßéèç]{2,12}", 1..30),
        pick in any::<prop::sample::Index>(),
        language in language(),
    ) {
        let (_dir, store) = open();
        let url = format!("https://example.test/{path}");
        let document = page(&url, &title, &words.join(" "), language);
        add(&store, &document);

        let word = pick.get(&words);
        let (results, _) = store.search(word, 20, None).unwrap();
        prop_assert_eq!(results.len(), 1);
        prop_assert_eq!(&results[0].url, &url);
        prop_assert_eq!(&results[0].title, &title);

        add(&store, &document);
        prop_assert_eq!(store.search(word, 20, None).unwrap().0.len(), 1);
    }
}

/// Bytes of the files in `dir`.
fn dir_bytes(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

/// A measurement, not a check (D0045): ingest, rebuild and query costs of filter terms on the
/// English Wikipedia sample of `make search-quality` (14,510 pages). Run with
/// `cargo test --release -p index --bin index measure_filter_terms -- --ignored --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_filter_terms_on_the_wikipedia_sample() {
    use std::io::BufRead;
    use std::time::Instant;

    #[derive(serde::Deserialize)]
    struct Line {
        document: IngestDocument,
    }
    let corpus = std::env::var_os("MYRIAD_SEARCH_CORPUS").map_or_else(
        || {
            std::path::PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/search-corpus"
            ))
        },
        std::path::PathBuf::from,
    );
    let file = std::fs::File::open(corpus.join("en.jsonl")).unwrap();
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), 160, usize::MAX).unwrap();
    let mut ids = Vec::new();
    let start = Instant::now();
    for line in std::io::BufReader::new(file).lines() {
        let line: Line = serde_json::from_str(&line.unwrap()).unwrap();
        let id = common::canonical_page_id(&line.document.url).unwrap();
        store.ingest(&id, &line.document).unwrap();
        ids.push(id);
    }
    store.commit_pending().unwrap();
    eprintln!(
        "ingest {} pages: {:?}, {} bytes",
        ids.len(),
        start.elapsed(),
        dir_bytes(dir.path())
    );
    // The demo's `useful` size.
    let members: Vec<String> = ids
        .iter()
        .take(12_323)
        .map(|id| format!("page:{id}"))
        .collect();
    let term = format!("{KEY}/useful");
    let own = |version: u64, members: &[String]| {
        Termed::from_ids(
            term.clone(),
            &crate::own_filters::Entries::new(version, members),
        )
    };
    store.set_memberships(Memberships::new(vec![own(1, &members)]));
    let start = Instant::now();
    let rebuilt = store.reconcile(&term).unwrap().unwrap();
    eprintln!(
        "first reconcile: {rebuilt} pages rebuilt in {:?}, {} bytes after the commits",
        start.elapsed(),
        dir_bytes(dir.path())
    );
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    store.reader.reload().unwrap();
    eprintln!(
        "5 s later (background merges at 0.3 deleted): {} bytes, {} segments",
        dir_bytes(dir.path()),
        store.reader.searcher().segment_readers().len()
    );
    let mut changed = members.clone();
    changed.truncate(12_273);
    changed.extend(
        ids.iter()
            .skip(12_323)
            .take(50)
            .map(|id| format!("page:{id}")),
    );
    store.set_memberships(Memberships::new(vec![own(2, &changed)]));
    let start = Instant::now();
    let rebuilt = store.reconcile(&term).unwrap().unwrap();
    eprintln!(
        "100 pages changed: {rebuilt} rebuilt in {:?}",
        start.elapsed()
    );
    store.set_memberships(Memberships::new(vec![own(3, &changed)]));
    let start = Instant::now();
    let rebuilt = store.reconcile(&term).unwrap().unwrap();
    eprintln!(
        "same entries, full scan: {rebuilt} rebuilt in {:?}",
        start.elapsed()
    );
    let mut manifest = release("useful", 4, &[]).manifest().clone();
    manifest.n = 15_000;
    manifest.seed = String::new();
    let bloom = bloom::build(manifest, &changed, LABEL_TIER_MAX_BYTES).unwrap();
    let bloom = Arc::new(bloom);
    let start = Instant::now();
    let domains = store.domains_held(&bloom).unwrap();
    let filter = Termed::from_bloom(term.clone(), bloom, domains);
    store.set_memberships(Memberships::new(vec![filter]));
    let rebuilt = store.reconcile(&term).unwrap().unwrap();
    eprintln!(
        "the same pages by a filter (domains and scan): {rebuilt} rebuilt in {:?}",
        start.elapsed()
    );
    // One favored page among many matches: one pass by the filter against two by the terms.
    let favor = release("useful", 5, &[&format!("page:{}", ids[7_000])]);
    let ranking = termed(&store, vec![(Some(Role::Favor), favor)], vec![]).await;
    for query in ["the", "history"] {
        let matches = store.search(query, 10_000, None).unwrap().0.len();
        // The ranked top 20 alone, without snippets.
        let time = |store: &Store| {
            let mut reading = Reading::default();
            let ast = classic(
                query_grammar::parse_query_lenient(query).0,
                false,
                &mut reading,
            );
            let prefixes = store.prefix_queries(&reading.prefixes).unwrap();
            let built = store.query(&ast.unwrap(), &prefixes, &reading.positive.join(" "), true);
            let run = || {
                let searcher = store.reader.searcher();
                store
                    .top(&searcher, built.as_ref(), 20, Some((&ranking, None)))
                    .unwrap()
            };
            let first = run();
            let start = Instant::now();
            for _ in 0..200 {
                run();
            }
            (start.elapsed() / 200, first)
        };
        let (two, two_hits) = time(&store);
        let held = store.memberships();
        store.set_memberships(Memberships::default());
        let (one, one_hits) = time(&store);
        *store.memberships.write().unwrap() = held;
        assert_eq!(two_hits, one_hits);
        eprintln!(
            "query {query:?} ({matches}+ matches, ranked top 20): one pass {one:?}, two passes {two:?}"
        );
    }
}
