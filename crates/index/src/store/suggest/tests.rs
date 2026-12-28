use super::*;
use crate::testutil::store::{add, open, page};

/// Pages with unstemmed words (no language), so terms in the dictionary are the words typed.
fn fill(store: &Store, texts: &[&str]) {
    for (n, text) in texts.iter().enumerate() {
        add(
            store,
            &page(&format!("https://s.test/{n}"), "Page", text, None),
        );
    }
}

fn suggested(store: &Store, query: &str) -> Option<String> {
    let (results, or_fallback) = store.search(query, 20, None).unwrap();
    let matching = if or_fallback { 0 } else { results.len() };
    store.suggest(query, matching).unwrap()
}

#[test]
fn a_misspelling_gets_the_frequent_term_nearby() {
    let (_dir, store) = open();
    fill(
        &store,
        &[
            "giraffe savanna",
            "giraffe tall",
            "giraffe neck",
            "giraffes",
        ],
    );
    assert_eq!(suggested(&store, "girafe").as_deref(), Some("giraffe"));
    // A swap of neighbours and a longer word within distance 2.
    assert_eq!(suggested(&store, "girafef").as_deref(), Some("giraffe"));
    // "savanna" and "tall" share no page, so the corrected query matches nothing more.
    assert_eq!(suggested(&store, "savanan tall"), None);
}

#[test]
fn only_the_misspelt_word_of_a_query_changes() {
    let (_dir, store) = open();
    fill(
        &store,
        &["giraffe savanna", "giraffe savanna", "giraffe savanna"],
    );
    assert_eq!(
        suggested(&store, "giraffe savana").as_deref(),
        Some("giraffe savanna")
    );
}

#[test]
fn the_structure_of_the_query_stays() {
    let (_dir, store) = open();
    fill(
        &store,
        &[
            "giraffe savanna grass",
            "giraffe savanna grass",
            "giraffe savanna grass",
            "giraffe savanna zebra",
        ],
    );
    let said = |query: &str| suggested(&store, query);
    // A quoted phrase, with its slop, is kept as typed.
    assert_eq!(
        said("girafe \"savanna grass\"").as_deref(),
        Some("giraffe \"savanna grass\"")
    );
    assert_eq!(
        said("girafe \"savanna grass\"~2").as_deref(),
        Some("giraffe \"savanna grass\"~2")
    );
    // An exclusion stays, and a misspelt excluded word is not corrected.
    assert_eq!(
        said("girafe savanna -zebra").as_deref(),
        Some("giraffe savanna -zebra")
    );
    assert_eq!(
        said("girafe savanna -zebrra").as_deref(),
        Some("giraffe savanna -zebrra")
    );
    // Required words and prefixes.
    assert_eq!(
        said("+girafe +savanna gra*").as_deref(),
        Some("+giraffe +savanna gra*")
    );
    // A misspelt word inside a quoted phrase is not replaced.
    assert_eq!(said("\"girafe savanna\""), None);
    // OR and groups.
    assert_eq!(said("girafe OR zebra").as_deref(), Some("giraffe OR zebra"));
    assert_eq!(
        said("(girafe OR zebra) savanna").as_deref(),
        Some("(giraffe OR zebra) savanna")
    );
}

/// A near term's pages count over every segment: `giraffe` on three pages in two segments beats
/// `girafa` on two pages in one, which would win the tie alphabetically by one segment's count.
#[test]
fn a_near_terms_pages_are_summed_over_the_segments() {
    let dir = tempfile::TempDir::new().unwrap();
    // A commit every two pages, so each pair is a segment.
    let store = Store::open(dir.path(), 160, 2).unwrap();
    fill(
        &store,
        &[
            "girafa one",
            "girafa two",
            "giraffe three",
            "giraffe four",
            "giraffe five",
            "zebra six",
        ],
    );
    assert!(store.reader.searcher().segment_readers().len() >= 2);
    assert_eq!(suggested(&store, "girafe").as_deref(), Some("giraffe"));
}

#[test]
fn no_suggestion_when_the_query_already_finds_enough() {
    let (_dir, store) = open();
    fill(
        &store,
        &["giraffe a", "giraffe b", "giraffe c", "giraffe d"],
    );
    assert_eq!(suggested(&store, "girafe").as_deref(), Some("giraffe"));
    assert_eq!(store.suggest("girafe", FEW_RESULTS).unwrap(), None);
    // A frequent word is not corrected.
    assert_eq!(suggested(&store, "giraffe"), None);
}

#[test]
fn never_a_suggestion_that_finds_nothing_more() {
    let (_dir, store) = open();
    // "tigar" is near "tiger" and "tigon", but "tiger" and "stripes" never share a page, so
    // the corrected query matches no page with every word.
    fill(&store, &["tiger", "tiger", "tiger", "stripes only"]);
    assert_eq!(suggested(&store, "tigar stripes"), None);
    // Nothing near, nothing suggested.
    assert_eq!(suggested(&store, "qqqqqqq"), None);
    // Short words are left alone.
    assert_eq!(suggested(&store, "tig"), None);
}

#[test]
fn pages_in_a_stemmed_language_give_whole_words_not_stems() {
    let (_dir, store) = open();
    for n in 0..3 {
        let url = format!("https://s.test/{n}");
        add(
            &store,
            &page(&url, "Page", "giraffes graze", Some(common::Language::En)),
        );
    }
    // The stemmed field holds "giraff"; the suggestion is the word as written.
    assert_eq!(suggested(&store, "girafes").as_deref(), Some("giraffes"));
}

#[test]
fn odd_queries_never_fail_or_panic() {
    let (_dir, store) = open();
    fill(&store, &["giraffe savanna", "giraffe tall", "giraffe neck"]);
    let deep = format!("{}girafe{}", "(".repeat(5_000), ")".repeat(5_000));
    let long_word = "g".repeat(10_000);
    let many_words = "girafe ".repeat(2_000);
    for query in [
        "",
        " ",
        "\"",
        "\"girafe",
        "'girafe'~3",
        "girafe*",
        "-girafe",
        "+girafe -tall",
        "girafe OR tall AND",
        "((girafe",
        "title:girafe",
        "girafe^2 savanan^0.5",
        "gir\\\"afe",
        "\u{0}girafe\u{0}",
        "gíráfe girafe日本語",
        "\"girafe savanan\"~2 girafe",
        &deep,
        &long_word,
        &many_words,
    ] {
        let (results, or_fallback) = store.search(query, 20, None).unwrap();
        let matching = if or_fallback { 0 } else { results.len() };
        assert!(store.suggest(query, matching).is_ok(), "{query:.40}");
    }
}

#[test]
fn the_edit_distance_counts_swaps_as_one() {
    assert_eq!(distance_within("girafe", "giraffe", 1), Some(1));
    assert_eq!(distance_within("teh", "the", 1), Some(1));
    assert_eq!(distance_within("kitten", "sitting", 2), None);
    assert_eq!(distance_within("same", "same", 1), Some(0));
}
