//! The query syntax: a lenient parse of the user's query into classic syntax, and the tantivy
//! query built from it.

use std::collections::HashMap;

use tantivy::query::{BooleanQuery, EmptyQuery, Query, QueryParser};
use tantivy::query_grammar::{Delimiter, Occur, UserInputAst, UserInputLeaf, UserInputLiteral};

use super::analysis::neutral_words;

// The crawler's re-fetch (`crawler/src/crawl/verify.rs`) has copies of the next three, which
// must stay equal, or it checks terms the index never searched.
/// Words a query uses, excluded ones included; later ones are dropped. Bounds the cost of a
/// query from any peer (D0016).
const MAX_QUERY_TERMS: usize = 32;
/// `word*` terms matched as prefixes, eight regex matchers each; later ones are plain words
/// (D0016).
const MAX_PREFIX_TERMS: usize = 4;
/// Characters a prefix needs before `*`; a shorter one is a plain word, as it would match much
/// of the term dictionary (D0016).
const MIN_PREFIX_CHARS: usize = 3;

/// What `classic` gathers from a query.
#[derive(Default)]
pub(super) struct Reading {
    /// Words of the clauses that are not excluded.
    pub(super) positive: Vec<String>,
    /// Words taken so far, excluded ones included, against `MAX_QUERY_TERMS`.
    terms: usize,
    /// Words matched as prefixes, against `MAX_PREFIX_TERMS`; each stands in the query as a
    /// regex leaf whose pattern is the word, which `build` replaces by its prefix query.
    pub(super) prefixes: Vec<String>,
}

/// The query in classic syntax (choice 13): `+term`, `-term`, `AND`, `OR`, `"phrase"` and a
/// trailing `*` as a prefix. A field name is ignored and a leading `*` dropped; ranges, sets,
/// regexes, `*` alone and `field:*` drop their clause, and boosts are ignored. A group of
/// exclusions only becomes exclusions of its parent, so `apple AND NOT red` is apple without
/// red rather than nothing. Words beyond `MAX_QUERY_TERMS` are dropped, and a `word*` beyond
/// `MAX_PREFIX_TERMS` or shorter than `MIN_PREFIX_CHARS` is a plain word.
pub(super) fn classic(
    ast: UserInputAst,
    excluded: bool,
    reading: &mut Reading,
) -> Option<UserInputAst> {
    match ast {
        UserInputAst::Clause(clauses) => {
            let mut kept = Vec::new();
            for (occur, clause) in clauses {
                let excluded = excluded || occur == Some(Occur::MustNot);
                match classic(clause, excluded, reading) {
                    Some(UserInputAst::Clause(inner))
                        if occur != Some(Occur::MustNot)
                            && inner.iter().all(|(o, _)| *o == Some(Occur::MustNot)) =>
                    {
                        kept.extend(inner);
                    }
                    Some(clause) => kept.push((occur, clause)),
                    None => {}
                }
            }
            (!kept.is_empty()).then_some(UserInputAst::Clause(kept))
        }
        UserInputAst::Boost(clause, _) => classic(*clause, excluded, reading),
        UserInputAst::Leaf(leaf) => match *leaf {
            UserInputLeaf::Literal(literal) => classic_literal(literal, excluded, reading),
            _ => None,
        },
    }
}

/// The tantivy query for an AST of `classic`, as `parser` would build it, except that each prefix
/// leaf takes its query from `prefixes`. A clause without occur is `Must` under `conjunction`,
/// else `Should`.
pub(super) fn build(
    ast: &UserInputAst,
    parser: &QueryParser,
    conjunction: bool,
    prefixes: &HashMap<String, Box<dyn Query>>,
) -> Box<dyn Query> {
    let default = if conjunction {
        Occur::Must
    } else {
        Occur::Should
    };
    match ast {
        UserInputAst::Clause(clauses) => Box::new(BooleanQuery::new(
            clauses
                .iter()
                .map(|(occur, clause)| {
                    let query = build(clause, parser, conjunction, prefixes);
                    (occur.unwrap_or(default), query)
                })
                .collect(),
        )),
        UserInputAst::Leaf(leaf) => match &**leaf {
            UserInputLeaf::Regex { pattern, .. } => prefixes.get(pattern).map_or_else(
                || Box::new(EmptyQuery) as Box<dyn Query>,
                |query| query.box_clone(),
            ),
            _ => {
                parser
                    .build_query_from_user_input_ast_lenient(ast.clone())
                    .0
            }
        },
        // `classic` drops boosts.
        UserInputAst::Boost(clause, _) => build(clause, parser, conjunction, prefixes),
    }
}

fn classic_literal(
    literal: UserInputLiteral,
    excluded: bool,
    reading: &mut Reading,
) -> Option<UserInputAst> {
    let quoted = !matches!(literal.delimiter, Delimiter::None);
    let mut prefix = literal.prefix || (!quoted && literal.phrase.ends_with('*'));
    let text = literal.phrase.trim_matches('*');
    let mut words = neutral_words(text);
    let room = MAX_QUERY_TERMS - reading.terms;
    let truncated = words.len() > room;
    if truncated {
        // The prefix was on the last word.
        words.truncate(room);
        prefix = false;
    }
    if words.is_empty() {
        return None;
    }
    reading.terms += words.len();
    if !excluded {
        reading.positive.push(words.join(" "));
    }
    if let [word] = words.as_slice()
        && prefix
    {
        if word.chars().count() >= MIN_PREFIX_CHARS && reading.prefixes.len() < MAX_PREFIX_TERMS {
            reading.prefixes.push(word.clone());
            return Some(UserInputAst::Leaf(Box::new(UserInputLeaf::Regex {
                field: None,
                pattern: word.clone(),
            })));
        }
        prefix = false;
    }
    let phrase = UserInputAst::Leaf(Box::new(UserInputLeaf::Literal(UserInputLiteral {
        field_name: None,
        phrase: if prefix || truncated {
            words.join(" ")
        } else {
            text.to_owned()
        },
        // tantivy matches the last word of a quoted phrase as a prefix.
        delimiter: if prefix {
            Delimiter::DoubleQuotes
        } else {
            literal.delimiter
        },
        slop: literal.slop,
        prefix,
    })));
    if excluded && words.len() > 1 {
        // An excluded phrase that only one field can match would be tantivy's bare phrase
        // scorer, which trips a debug assertion of tantivy 0.27 when used for exclusion. Twice
        // the same clause makes it a union, which is exclusion-safe and matches the same pages.
        return Some(UserInputAst::Clause(vec![
            (Some(Occur::Should), phrase.clone()),
            (Some(Occur::Should), phrase),
        ]));
    }
    Some(phrase)
}

#[cfg(test)]
mod tests;
