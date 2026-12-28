//! Result snippets (D0006): the publisher description, else an extract of the page's snippet
//! text around the first query match. Never longer than the cap, cut at a word boundary.

use std::collections::HashSet;

use tantivy::tokenizer::TextAnalyzer;

use common::cut;

/// Bytes of the snippet text an extract is taken from. Collapsing and tokenizing a whole page of
/// up to 3.5 MiB per result cost about 60 ms each (release), so a query whose words are only in
/// titles made every result that dear; a match further in gives the lead instead.
const EXTRACT_WINDOW_BYTES: usize = 64 * 1024;

/// Cap in characters: the publisher's `max-snippet` if smaller than the node cap. `Some(0)` is
/// `nosnippet` or `max-snippet:0`.
pub fn cap(node_cap: usize, max_snippet_chars: Option<u64>) -> usize {
    match max_snippet_chars {
        Some(max) => node_cap.min(usize::try_from(max).unwrap_or(usize::MAX)),
        None => node_cap,
    }
}

/// `analyzer` is the page's, so query words match their inflections in the extract.
pub fn build(
    description: Option<&str>,
    snippet_text: &str,
    cap: usize,
    analyzer: &mut TextAnalyzer,
    query: &str,
) -> String {
    if cap == 0 {
        return String::new();
    }
    if let Some(description) = description.map(collapse_whitespace)
        && !description.is_empty()
    {
        return cut(&description, cap).to_owned();
    }
    let window = &snippet_text[..snippet_text.floor_char_boundary(EXTRACT_WINDOW_BYTES)];
    let text = collapse_whitespace(window);
    // The extract starts at the match only when the lead of the text would not reach it.
    let start = first_match(&text, analyzer, query)
        .filter(|&(_, end)| text[..end].chars().count() > cap)
        .map_or(0, |(start, _)| start);
    cut(&text[start..], cap).to_owned()
}

/// Byte range of the first token of `text` that equals a token of `query`.
fn first_match(text: &str, analyzer: &mut TextAnalyzer, query: &str) -> Option<(usize, usize)> {
    let mut terms = HashSet::new();
    analyzer.token_stream(query).process(&mut |token| {
        terms.insert(token.text.clone());
    });
    if terms.is_empty() {
        return None;
    }
    let mut stream = analyzer.token_stream(text);
    while stream.advance() {
        let token = stream.token();
        if terms.contains(&token.text) {
            return Some((token.offset_from, token.offset_to));
        }
    }
    None
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tantivy::tokenizer::{LowerCaser, SimpleTokenizer};

    use super::*;

    fn analyzer() -> TextAnalyzer {
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(LowerCaser)
            .build()
    }

    fn snippet(description: Option<&str>, text: &str, cap: usize, query: &str) -> String {
        build(description, text, cap, &mut analyzer(), query)
    }

    #[test]
    fn description_comes_first() {
        assert_eq!(
            snippet(Some("Publisher text."), "body mentions rust", 160, "rust"),
            "Publisher text."
        );
    }

    #[test]
    fn blank_description_falls_back_to_extract() {
        assert_eq!(snippet(Some("  \n"), "body text", 160, "body"), "body text");
    }

    #[test]
    fn cap_of_160_cuts_at_a_word_boundary() {
        let text = "lorem ipsum dolor sit amet consectetur ".repeat(10);
        let result = snippet(None, &text, 160, "lorem");
        assert!(result.chars().count() <= 160, "{result}");
        assert!(result.chars().count() > 150, "{result}");
        assert!(text.starts_with(&format!("{result} ")), "{result}");
    }

    #[test]
    fn description_is_capped_too() {
        let description = "word ".repeat(50);
        let result = snippet(Some(&description), "", 160, "x");
        assert_eq!(result.chars().count(), 159);
        assert!(result.ends_with("word"));
    }

    #[test]
    fn cap_counts_characters_not_bytes() {
        assert_eq!(snippet(None, "ää öö üü", 5, "x"), "ää öö");
    }

    #[test]
    fn extract_starts_at_a_match_beyond_the_lead() {
        let text = format!("{}needle and the rest", "filler ".repeat(40));
        assert_eq!(snippet(None, &text, 20, "Needle"), "needle and the rest");
    }

    #[test]
    fn a_match_beyond_the_window_gives_the_lead() {
        let filler = "filler ".repeat(EXTRACT_WINDOW_BYTES / 7 - 10);
        let near = format!("{filler}needle and the rest");
        assert_eq!(snippet(None, &near, 20, "needle"), "needle and the rest");
        let far = format!("{filler}{filler}needle and the rest");
        assert_eq!(snippet(None, &far, 20, "needle"), "filler filler filler");
        // The window ends on a character boundary.
        let wide = format!("o{}", "ä".repeat(EXTRACT_WINDOW_BYTES));
        assert_eq!(snippet(None, &wide, 3, "x"), "oää");
    }

    #[test]
    fn extract_keeps_the_lead_when_the_match_fits() {
        assert_eq!(
            snippet(None, "one two needle three", 15, "needle"),
            "one two needle"
        );
    }

    #[test]
    fn no_match_gives_the_lead() {
        assert_eq!(snippet(None, "one two three four", 9, "absent"), "one two");
    }

    #[test]
    fn overlong_word_is_cut_at_the_cap() {
        assert_eq!(snippet(None, "abcdefghij", 4, "x"), "abcd");
    }

    #[test]
    fn whitespace_is_collapsed() {
        assert_eq!(snippet(None, " one\n\ttwo  ", 160, "x"), "one two");
    }

    #[test]
    fn zero_cap_is_empty_even_with_description() {
        assert_eq!(snippet(Some("Publisher text."), "body", 0, "body"), "");
    }

    #[test]
    fn publisher_cap_applies_only_below_node_cap() {
        assert_eq!(cap(160, None), 160);
        assert_eq!(cap(160, Some(0)), 0);
        assert_eq!(cap(160, Some(20)), 20);
        assert_eq!(cap(160, Some(500)), 160);
        assert_eq!(cap(160, Some(u64::MAX)), 160);
    }

    proptest! {
        #[test]
        fn snippet_is_within_cap_and_from_the_source(
            text in "[a-zä .\n]{0,400}",
            query in "[a-z ]{0,20}",
            cap in 0usize..200,
        ) {
            let result = snippet(None, &text, cap, &query);
            prop_assert!(result.chars().count() <= cap);
            prop_assert!(collapse_whitespace(&text).contains(&result));
        }
    }
}
