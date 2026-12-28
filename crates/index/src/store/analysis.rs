//! Language slots, the analyzers of their fields, and the title keys of the exact-title match.

use tantivy::tokenizer::{
    Language as Snowball, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, TextAnalyzer,
};

use common::Language;

/// One slot per stemmer plus the unstemmed neutral one (D0008): the language it
/// holds, its field suffix and analyzer name, and its stemmer.
pub(super) const SLOTS: [(Option<Language>, &str, Option<Snowball>); 4] = [
    (Some(Language::En), "en", Some(Snowball::English)),
    (Some(Language::De), "de", Some(Snowball::German)),
    (Some(Language::Fr), "fr", Some(Snowball::French)),
    (None, "neutral", None),
];
/// Pages of a language without a slot of its own go to the unstemmed one.
pub(super) const NEUTRAL: usize = SLOTS.len() - 1;
/// Longest title key indexed; a longer title is no query anyone types.
const MAX_TITLE_KEY_BYTES: usize = 1024;
/// Words of this many bytes or more are neither indexed nor searched. The crawler's re-fetch
/// (`crawler/src/crawl/verify.rs`) has a copy, which must stay equal, or it checks terms the
/// index never searched.
const MAX_WORD_BYTES: usize = 40;
/// Separators before a site's name at the end of a title ("Water - Wikipedia").
const SITE_SEPARATORS: [&str; 5] = [" - ", " | ", " – ", " — ", " · "];

/// The slot of `language` in `SLOTS`. A match rather than a lookup, so a new `Language` fails to
/// compile here instead of being indexed unstemmed.
pub(super) fn slot(language: Option<Language>) -> usize {
    let slot = match language {
        Some(Language::En) => 0,
        Some(Language::De) => 1,
        Some(Language::Fr) => 2,
        None => NEUTRAL,
    };
    debug_assert_eq!(SLOTS[slot].0, language);
    slot
}

/// Tokens split on non-alphanumerics and lowercased, then stemmed with the slot's stemmer.
pub(super) fn analyzer(slot: usize) -> TextAnalyzer {
    let base = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_WORD_BYTES))
        .filter(LowerCaser);
    match SLOTS[slot].2 {
        Some(stemmer) => base.filter(Stemmer::new(stemmer)).build(),
        None => base.build(),
    }
}

/// The words of `text` as the neutral analyzer splits them.
pub(super) fn neutral_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    analyzer(NEUTRAL)
        .token_stream(text)
        .process(&mut |token| words.push(token.text.clone()));
    words
}

/// Words of a URL that say nothing about the page: hosts' and extensions' boilerplate.
const URL_NOISE: [&str; 16] = [
    "www", "com", "org", "net", "html", "htm", "shtml", "php", "asp", "aspx", "jsp", "index",
    "default", "http", "https", "amp",
];

/// The words of a page id's host and path, for the URL-words field: percent-decoded, split on
/// non-alphanumerics, lowercased, each once. The port and the query are left out, as are the
/// noise words of `URL_NOISE` and digit runs that are not a year (dates, ids, counters).
pub(super) fn url_words(id: &str) -> String {
    let id = id.split(['?', '#']).next().unwrap_or(id);
    let (authority, path) = id.split_once('/').unwrap_or((id, ""));
    let host = super::host(authority);
    let decoded = percent_decode(path);
    let mut words: Vec<String> = Vec::new();
    for word in neutral_words(host)
        .into_iter()
        .chain(neutral_words(&decoded))
    {
        let digits = word.bytes().all(|b| b.is_ascii_digit());
        if URL_NOISE.contains(&word.as_str()) || (digits && word.len() != 4) {
            continue;
        }
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words.join(" ")
}

/// `text` with its `%XX` escapes decoded as UTF-8, invalid bytes replaced.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |b: u8| char::from(b).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i..] {
            [b'%', hi, lo, ..] if hex(hi).is_some() && hex(lo).is_some() => {
                out.push((hex(hi).unwrap_or(0) * 16 + hex(lo).unwrap_or(0)) as u8);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The title keys of a page: its whole title's, and the one without a trailing site name, so
/// "water" names "Water - Wikipedia" as it names "Water".
pub(super) fn title_keys(title: &str) -> Vec<String> {
    let mut keys = vec![title_key(neutral_words(title))];
    for separator in SITE_SEPARATORS {
        if let Some((head, _site)) = title.rsplit_once(separator) {
            keys.push(title_key(neutral_words(head)));
        }
    }
    keys.retain(|key| !key.is_empty() && key.len() <= MAX_TITLE_KEY_BYTES);
    keys.sort();
    keys.dedup();
    keys
}

/// The title as one term: its words as the neutral analyzer splits them, joined by spaces. A
/// query whose words are the same, in the same order, names the page exactly.
fn title_key(words: impl IntoIterator<Item = String>) -> String {
    words.into_iter().collect::<Vec<_>>().join(" ")
}
