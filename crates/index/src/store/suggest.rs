//! "Did you mean" (D0042): a corrected query from the index's own unstemmed words.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use levenshtein_automata::{DFA, Distance, LevenshteinAutomatonBuilder, SINK_STATE};
use tantivy::Term;
use tantivy::query_grammar::{self, Delimiter, Occur, UserInputAst, UserInputLeaf};
use tantivy::schema::Field;

use common::query_guard::shallow;

use super::Store;
use super::analysis::NEUTRAL;
use super::query::{Reading, classic};

/// A query that found fewer results than this gets a suggestion.
const FEW_RESULTS: usize = 3;
/// A query word held by fewer pages than this is taken as misspelt.
const RARE_PAGES: u64 = 1;
/// Words checked per query; the rest are left as typed.
const MAX_CHECKED_WORDS: usize = 4;
/// Terms within the edit distance looked at per word; a word near thousands of terms is not a
/// typo of one of them, and the rest would only cost time. A scan cut there ranks the terms it
/// met by their pages in the segments and fields it read.
const MAX_NEAR_TERMS: usize = 5_000;
/// Time after which a query gets no suggestion, so gibberish stays cheap for the index.
const BUDGET: Duration = Duration::from_millis(50);
/// Words shorter than this are not corrected: at distance 1 they match too much.
const MIN_WORD_CHARS: usize = 4;
/// Words up to this many characters are corrected within distance 1, longer ones within 2.
const SHORT_WORD_CHARS: usize = 7;

impl Store {
    /// A query with the misspelt words of `query` replaced by the closest frequent term of the
    /// index, when `found` (the pages matching every word of `query`; 0 after an OR fallback) is
    /// below `FEW_RESULTS` and the corrected query matches more. An automaton search of the term
    /// dictionary per rare word, bounded by `MAX_CHECKED_WORDS`, `MAX_NEAR_TERMS` and `BUDGET`.
    pub fn suggest(&self, query: &str, found: usize) -> tantivy::Result<Option<String>> {
        if found >= FEW_RESULTS {
            return Ok(None);
        }
        let deadline = Instant::now() + BUDGET;
        let mut reading = Reading::default();
        let (ast, _errors) = query_grammar::parse_query_lenient(&shallow(query));
        // `classic` is the query as the index reads it; only its plain words change.
        let Some(mut ast) = classic(ast, false, &mut reading) else {
            return Ok(None);
        };
        let searcher = self.reader.searcher();
        let mut checked = 0;
        if !self.correct(&searcher, &mut ast, false, &mut checked, deadline)?
            || Instant::now() > deadline
        {
            return Ok(None);
        }
        let mut suggestion = String::new();
        render(&ast, true, &mut suggestion);
        // A suggestion that finds nothing more is no help; results of the OR fallback are
        // not matches of every word.
        let (results, or_fallback) = self.search_with(&suggestion, FEW_RESULTS, None, None)?;
        let matches = if or_fallback { 0 } else { results.len() };
        Ok((matches > found).then_some(suggestion))
    }

    /// Replaces the misspelt plain words of `ast` by their closest term; true when one changed.
    /// Quoted phrases, prefixes and excluded words stay as typed.
    fn correct(
        &self,
        searcher: &tantivy::Searcher,
        ast: &mut UserInputAst,
        excluded: bool,
        checked: &mut usize,
        deadline: Instant,
    ) -> tantivy::Result<bool> {
        let mut changed = false;
        match ast {
            UserInputAst::Clause(clauses) => {
                for (occur, clause) in clauses {
                    let excluded = excluded || *occur == Some(Occur::MustNot);
                    changed |= self.correct(searcher, clause, excluded, checked, deadline)?;
                }
            }
            UserInputAst::Boost(clause, _) => {
                changed |= self.correct(searcher, clause, excluded, checked, deadline)?;
            }
            UserInputAst::Leaf(leaf) => {
                if let UserInputLeaf::Literal(literal) = &mut **leaf
                    && !excluded
                    && !literal.prefix
                    && matches!(literal.delimiter, Delimiter::None)
                    && let [word] = super::analysis::neutral_words(&literal.phrase).as_slice()
                    && *checked < MAX_CHECKED_WORDS
                    && Instant::now() < deadline
                {
                    *checked += 1;
                    if let Some(better) = self.closest(searcher, word, deadline)? {
                        literal.phrase = better;
                        changed = true;
                    }
                }
            }
        }
        Ok(changed)
    }

    /// The term within the edit distance of `word` held by the most pages and by more than
    /// `word`, when `word` itself is rare.
    fn closest(
        &self,
        searcher: &tantivy::Searcher,
        word: &str,
        deadline: Instant,
    ) -> tantivy::Result<Option<String>> {
        let f = &self.fields;
        // Unstemmed words only: `spell` for the stemmed slots, the neutral fields for the rest.
        let fields: Vec<Field> = vec![f.spell, f.titles[NEUTRAL], f.bodies[NEUTRAL]];
        let held = |term: &str| -> tantivy::Result<u64> {
            let mut pages = 0;
            for field in &fields {
                pages += searcher.doc_freq(&Term::from_field_text(*field, term))?;
            }
            Ok(pages)
        };
        let chars = word.chars().count();
        if chars < MIN_WORD_CHARS {
            return Ok(None);
        }
        let own = held(word)?;
        if own >= RARE_PAGES {
            return Ok(None);
        }
        let limit = if chars <= SHORT_WORD_CHARS { 1 } else { 2 };
        // Transpositions count one, as in `distance_within`, which then gives the exact distance.
        let dfa = LevenshteinAutomatonBuilder::new(u8::try_from(limit).unwrap_or(2), true)
            .build_dfa(word);
        // Each near term's distance and pages, summed over the fields and segments as
        // `Searcher::doc_freq` sums them, so the frequencies cost no lookup after the scan.
        let mut near: HashMap<String, (usize, u64)> = HashMap::new();
        let mut visited = 0;
        'scan: for segment in searcher.segment_readers() {
            for field in &fields {
                let inverted = segment.inverted_index(*field)?;
                let mut stream = inverted.terms().search(Near(&dfa)).into_stream()?;
                while stream.advance() {
                    visited += 1;
                    if visited > MAX_NEAR_TERMS || Instant::now() > deadline {
                        break 'scan;
                    }
                    let Ok(term) = std::str::from_utf8(stream.key()) else {
                        continue;
                    };
                    let pages = u64::from(stream.value().doc_freq);
                    if let Some((_, held)) = near.get_mut(term) {
                        *held += pages;
                    } else if term != word
                        && let Some(distance) = distance_within(word, term, limit)
                    {
                        near.insert(term.to_owned(), (distance, pages));
                    }
                }
            }
        }
        let mut best: Option<(usize, u64, String)> = None;
        for (term, (distance, pages)) in near {
            if pages <= own {
                continue;
            }
            // Closest first, then most pages, then alphabetical so the answer is stable.
            let better = best.as_ref().is_none_or(|(d, p, t)| {
                (distance, std::cmp::Reverse(pages), &term) < (*d, std::cmp::Reverse(*p), t)
            });
            if better {
                best = Some((distance, pages, term));
            }
        }
        Ok(best.map(|(_, _, term)| term))
    }
}

/// A Levenshtein DFA as an automaton over the term dictionary's FST, which then visits only the
/// terms within the distance.
struct Near<'a>(&'a DFA);

impl tantivy_fst::Automaton for Near<'_> {
    type State = u32;

    fn start(&self) -> u32 {
        self.0.initial_state()
    }

    fn is_match(&self, state: &u32) -> bool {
        matches!(self.0.distance(*state), Distance::Exact(_))
    }

    fn can_match(&self, state: &u32) -> bool {
        *state != SINK_STATE
    }

    fn accept(&self, state: &u32, byte: u8) -> u32 {
        self.0.transition(*state, byte)
    }
}

/// The query text of an AST of `classic`: `+`, `-`, `OR`, quotes with slop, prefixes and groups
/// as typed. A `Should` clause among other occurs is written plain, as the syntax has no way to
/// say it.
fn render(ast: &UserInputAst, root: bool, out: &mut String) {
    match ast {
        UserInputAst::Clause(clauses) => {
            let all_should = clauses.iter().all(|(o, _)| *o == Some(Occur::Should));
            let mut parts: Vec<String> = Vec::new();
            for (occur, clause) in clauses {
                let mut part = String::new();
                match occur {
                    Some(Occur::Must) => part.push('+'),
                    Some(Occur::MustNot) => part.push('-'),
                    _ => {}
                }
                render(clause, false, &mut part);
                // An excluded phrase is a union of the same clause twice (see `classic`).
                if !(all_should && parts.last() == Some(&part)) {
                    parts.push(part);
                }
            }
            let text = parts.join(if all_should { " OR " } else { " " });
            if root || parts.len() == 1 && !text.starts_with(['+', '-']) {
                out.push_str(&text);
            } else {
                out.push('(');
                out.push_str(&text);
                out.push(')');
            }
        }
        UserInputAst::Boost(clause, _) => render(clause, root, out),
        UserInputAst::Leaf(leaf) => match &**leaf {
            UserInputLeaf::Literal(literal) => {
                let (open, close) = match literal.delimiter {
                    Delimiter::None => ("", ""),
                    Delimiter::DoubleQuotes => ("\"", "\""),
                    Delimiter::SingleQuotes => ("'", "'"),
                };
                out.push_str(&format!("{open}{}{close}", literal.phrase));
                if literal.slop > 0 {
                    out.push_str(&format!("~{}", literal.slop));
                } else if literal.prefix {
                    out.push('*');
                }
            }
            // The prefix leaf `classic` makes: the pattern is the word.
            UserInputLeaf::Regex { pattern, .. } => {
                out.push_str(pattern);
                out.push('*');
            }
            _ => {}
        },
    }
}

/// The optimal-string-alignment distance of `a` and `b` (substitution, insertion, deletion and
/// swapping neighbours), when it is at most `limit`.
fn distance_within(a: &str, b: &str, limit: usize) -> Option<usize> {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    // Words are at most `MAX_WORD_BYTES` long, so the whole table is small.
    let mut table = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in table.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in table[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (table[i - 1][j] + 1)
                .min(table[i][j - 1] + 1)
                .min(table[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(table[i - 2][j - 2] + 1);
            }
            table[i][j] = best;
        }
    }
    let distance = table[a.len()][b.len()];
    (distance <= limit).then_some(distance)
}

#[cfg(test)]
mod tests;
