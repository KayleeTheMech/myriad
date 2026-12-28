use tempfile::TempDir;

use crate::store::Store;
use crate::testutil::store::{add, found, open, page, urls};

#[test]
fn query_syntax_errors_do_not_fail_the_search() {
    let (_dir, store) = open();
    add(&store, &page("https://example.test/a", "T", "word", None));
    assert_eq!(urls(&store, "word AND ("), ["https://example.test/a"]);
    assert_eq!(urls(&store, "\"word"), ["https://example.test/a"]);
    assert!(urls(&store, "").is_empty());
}

/// Before `shallow`, 500 `(` or `NOT ` overflowed a 2 MiB stack (tokio's thread size) in a
/// debug build, which aborts the index; the engine passes queries of up to 8 KiB. The last
/// six shapes hold a `)` that closes no group in tantivy's grammar (escaped, quoted, in a
/// regex or a range bound); a bound on depth counted from `)` let them through.
#[test]
fn deep_nesting_from_a_hostile_query_does_not_overflow_the_stack() {
    let (_dir, store) = open();
    add(&store, &page("https://example.test/a", "T", "word", None));
    let store = std::sync::Arc::new(store);
    for (shape, found) in [
        ("(", 1),
        ("(word ", 1),
        ("-(", 0),
        ("NOT ", 0),
        ("NOT (", 0),
        ("( NOT ", 0),
        ("-NOT ", 1),
        ("(a OR (b AND ", 0),
        ("a:(", 1),
        // Two `NOT`s per group, the deepest kept shape found (about 640 KiB of stack in a
        // debug build, 192 KiB in release).
        ("a:(NOT NOT ", 0),
        ("x\\):(", 1),
        ("((((((((\")))))))))\" ", 1),
        ("((((((((')))))))))' ", 1),
        // One `a` per group uses up `MAX_QUERY_TERMS` before `word`.
        ("(a\\) ", 0),
        ("(/)/ ", 1),
        ("([a TO )] ", 1),
    ] {
        // Within the parsed part, so the word after the shapes counts (`MAX_PARSED_BYTES`).
        let fit = common::query_guard::MAX_PARSED_BYTES - "word".len();
        let query = format!("{}word", shape.repeat(fit / shape.len()));
        let store = std::sync::Arc::clone(&store);
        let results = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || urls(&store, &query).len())
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(results, found, "{shape:?}");
    }
}

/// `common::query_guard` is tested on its own; here its effect on the search.
#[test]
fn groups_beyond_the_bound_read_as_spaces_and_a_not_chain_is_one_not() {
    let max = common::query_guard::MAX_GROUPS;
    let (open, close) = ("(".repeat(max), ")".repeat(max));
    let (_dir, store) = syntax_pages();
    assert_eq!(
        paths(&store, "red NOT NOT apple"),
        (vec!["c".into()], false)
    );
    assert_eq!(
        paths(&store, &format!("{open}((red AND pie) OR tart){close}")),
        paths(&store, "(red AND pie) OR tart")
    );
}

/// Pages `a` to `e` for the query syntax tests, unstemmed.
fn syntax_pages() -> (TempDir, Store) {
    let (dir, store) = open();
    for (path, text) in [
        ("a", "red apple pie"),
        ("b", "green apple tart"),
        ("c", "red cherry pie"),
        ("d", "pie apple red"),
        ("e", "applesauce recipe"),
    ] {
        let url = format!("https://example.test/{path}");
        add(&store, &page(&url, "T", text, None));
    }
    (dir, store)
}

/// Sorted paths of the results, for tests where rank does not matter.
fn paths(store: &Store, query: &str) -> (Vec<String>, bool) {
    let (urls, or_fallback) = found(store, query);
    let mut paths: Vec<String> = urls
        .iter()
        .map(|url| url.trim_start_matches("https://example.test/").to_owned())
        .collect();
    paths.sort();
    (paths, or_fallback)
}

#[test]
fn terms_are_anded_by_default() {
    let (_dir, store) = syntax_pages();
    assert_eq!(
        paths(&store, "red pie"),
        (vec!["a".into(), "c".into(), "d".into()], false)
    );
    assert_eq!(
        paths(&store, "red apple pie"),
        (vec!["a".into(), "d".into()], false)
    );
    assert_eq!(
        paths(&store, "red AND apple"),
        (vec!["a".into(), "d".into()], false)
    );
}

#[test]
fn and_without_matches_falls_back_to_or_and_says_so() {
    let (_dir, store) = syntax_pages();
    // No page holds both, so the same query runs as OR.
    assert_eq!(
        paths(&store, "cherry tart"),
        (vec!["b".into(), "c".into()], true)
    );
    // No fallback when OR finds nothing either.
    assert_eq!(paths(&store, "plum"), (vec![], false));
    assert_eq!(paths(&store, "plum kiwi"), (vec![], false));
    // A required term stays required in the fallback.
    assert_eq!(paths(&store, "+cherry tart"), (vec!["c".into()], true));
}

#[test]
fn explicit_or_matches_either_term() {
    let (_dir, store) = syntax_pages();
    assert_eq!(
        paths(&store, "cherry OR tart"),
        (vec!["b".into(), "c".into()], false)
    );
    assert_eq!(
        paths(&store, "green OR cherry"),
        (vec!["b".into(), "c".into()], false)
    );
}

#[test]
fn plus_requires_and_minus_excludes_a_term() {
    let (_dir, store) = syntax_pages();
    assert_eq!(paths(&store, "+apple +tart"), (vec!["b".into()], false));
    assert_eq!(paths(&store, "apple -red"), (vec!["b".into()], false));
    assert_eq!(paths(&store, "pie -cherry -apple"), (vec![], false));
    assert_eq!(
        paths(&store, "pie -\"apple pie\""),
        (vec!["c".into(), "d".into()], false)
    );
    assert_eq!(
        paths(&store, "apple -\"green app\"*"),
        (vec!["a".into(), "d".into()], false)
    );
    assert_eq!(paths(&store, "pie -app*"), (vec!["c".into()], false));
    // Exclusions alone would list the whole index.
    assert_eq!(paths(&store, "-cherry"), (vec![], false));
    assert_eq!(paths(&store, "-cherry -tart"), (vec![], false));
}

#[test]
fn a_quoted_phrase_matches_its_words_in_order() {
    let (_dir, store) = syntax_pages();
    assert_eq!(paths(&store, "\"apple pie\""), (vec!["a".into()], false));
    assert_eq!(
        paths(&store, "\"red apple\" pie"),
        (vec!["a".into()], false)
    );
    assert_eq!(paths(&store, "\"pie apple\""), (vec!["d".into()], false));
}

#[test]
fn a_trailing_star_matches_a_prefix_and_a_leading_one_is_ignored() {
    let (_dir, store) = syntax_pages();
    assert_eq!(
        paths(&store, "apple*"),
        (vec!["a".into(), "b".into(), "d".into(), "e".into()], false)
    );
    assert_eq!(paths(&store, "appl* recipe"), (vec!["e".into()], false));
    assert_eq!(
        paths(&store, "app* -red"),
        (vec!["b".into(), "e".into()], false)
    );
    assert_eq!(paths(&store, "\"green app\"*"), (vec!["b".into()], false));
    // No leading wildcards: `*sauce` is the word `sauce`, and a bare `*` matches nothing.
    assert_eq!(paths(&store, "*sauce"), (vec![], false));
    assert_eq!(paths(&store, "*pplesauce"), (vec![], false));
    assert_eq!(paths(&store, "*"), (vec![], false));
    assert_eq!(paths(&store, "* cherry"), (vec!["c".into()], false));
}

#[test]
fn many_prefix_terms_cost_no_more_than_their_first_four() {
    let (_dir, store) = syntax_pages();
    // AND finds no page with both cherry and tart, so both runs happen; the later terms, as
    // plain words, match no page.
    let first = "cher* tar* pie* gre*";
    let query = (0..196).fold(first.to_owned(), |query, i| format!("{query} word{i}*"));
    let start = std::time::Instant::now();
    let (many, or_many) = paths(&store, &query);
    let took = start.elapsed();
    assert_eq!((many, or_many), paths(&store, first));
    // In the debug profile: about 5 s without the limits, about 0.1 s with them.
    assert!(took < std::time::Duration::from_millis(1000), "{took:?}");
}

#[test]
fn prefixes_beyond_the_limits_are_plain_words() {
    let (_dir, store) = syntax_pages();
    // The fifth prefix is the word `applesauc`, which no page holds, so AND finds nothing.
    assert_eq!(
        paths(&store, "apple* appl* recip* app* applesauc*"),
        (vec!["a".into(), "b".into(), "d".into(), "e".into()], true)
    );
    assert_eq!(
        paths(&store, "apple* appl* recip* applesauc*"),
        (vec!["e".into()], false)
    );
    // Two characters are too short for a prefix; `ap` is no word of any page.
    assert_eq!(paths(&store, "ap*"), (vec![], false));
    assert_eq!(
        paths(&store, "app*"),
        (vec!["a".into(), "b".into(), "d".into(), "e".into()], false)
    );
}

#[test]
fn terms_beyond_the_limit_are_dropped() {
    let (_dir, store) = syntax_pages();
    // Distinct words, as the parser drops repeated clauses. Exclusions count too.
    let excluded = |n: usize| (0..n).map(|i| format!("-plum{i} ")).collect::<String>();
    // `cherry` is the 33rd term, so the query is `red pie`, not `red pie cherry`.
    let query = format!("red pie {}cherry", excluded(30));
    assert_eq!(
        paths(&store, &query),
        (vec!["a".into(), "c".into(), "d".into()], false)
    );
    let query = format!("red pie {}cherry", excluded(29));
    assert_eq!(paths(&store, &query), (vec!["c".into()], false));
    // A phrase keeps the words that fit: `"tart pie"` becomes `tart`.
    let query = format!("green {}\"tart pie\"", excluded(30));
    assert_eq!(paths(&store, &query), (vec!["b".into()], false));
    // Whole, no page has the phrase, so only the OR run finds `green`.
    let query = format!("green {}\"tart pie\"", excluded(29));
    assert_eq!(paths(&store, &query), (vec!["b".into()], true));
}

#[test]
fn a_group_of_exclusions_only_excludes_from_its_parent() {
    let (_dir, store) = syntax_pages();
    let apple_not_red = (vec!["b".into(), "e".into()], false);
    assert_eq!(paths(&store, "apple* AND NOT red"), apple_not_red);
    assert_eq!(paths(&store, "apple* AND (-red)"), apple_not_red);
    assert_eq!(
        paths(&store, "apple* AND (NOT red AND NOT pie)"),
        apple_not_red
    );
    assert_eq!(paths(&store, "NOT red AND apple*"), apple_not_red);
    assert_eq!(
        paths(&store, "-red AND -tart pie"),
        (vec![], false),
        "no page has pie without red"
    );
    assert_eq!(
        paths(&store, "-green AND -cherry pie"),
        (vec!["a".into(), "d".into()], false)
    );
    // Still nothing without a term to look for.
    assert_eq!(paths(&store, "NOT red AND NOT pie"), (vec![], false));
}

#[test]
fn field_names_ranges_and_regexes_are_not_query_syntax() {
    let (_dir, store) = syntax_pages();
    // A field name is ignored, so `title:cherry` searches for cherry.
    assert_eq!(paths(&store, "title:cherry"), (vec!["c".into()], false));
    assert_eq!(
        paths(&store, "body_neutral:cherry"),
        (vec!["c".into()], false)
    );
    for query in [
        "body_neutral:/.*/",
        "body_neutral:[a TO z]",
        "body_neutral:IN [cherry]",
        "body_neutral:*",
        "id:*",
    ] {
        assert_eq!(paths(&store, query), (vec![], false), "{query}");
    }
}
