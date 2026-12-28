//! The bound on a query's nesting that the index applies before parsing a search and the
//! crawler before parsing a re-fetch's terms. One function, so both read the same query.

use std::borrow::Cow;

/// `(` a query keeps; later ones read as spaces (`shallow`). tantivy's parser and the walks of
/// its result recurse per group and per chained `NOT`, and a few hundred levels overflow a 2 MiB
/// thread stack, which aborts the process (D0016).
pub const MAX_GROUPS: usize = 32;

/// Bytes of a query that are parsed; the rest is dropped at the last whitespace before it. The
/// grammar's field-name scan makes parse time grow with the square of the length (8 KiB of `x\t`
/// or `/` took about 280 ms in a release build), and every index a query reaches parses it, as
/// does every re-fetch check (D0016).
pub const MAX_PARSED_BYTES: usize = 1024;

/// `query` bounded for tantivy's query parser: only its first `MAX_PARSED_BYTES` count, every
/// `(` after the first `MAX_GROUPS` becomes a space, and a `NOT` right after another `NOT` is
/// dropped, so a chain reads as one `NOT`.
///
/// The bound counts `(`, not depth: the grammar does not close a group on an escaped `\)` or a
/// `)` inside quotes, a regex, a range or a field name, so a depth taken from `)` can be fooled
/// by such a query. Every group opens at a kept `(`, so no lexing is needed. `)` stay as typed:
/// a stray one ends the parse there, which only queries with more groups than the bound see.
/// A `NOT` chain can restart only after a group's `(` or a word glued to the `NOT` (`(+NOT`),
/// so its recursion stays within a few levels per kept `(`. Inside quotes the dropped `NOT`s
/// change a phrase only where it repeats `NOT`.
pub fn shallow(query: &str) -> Cow<'_, str> {
    let query = parsed_part(query);
    if !query.contains("NOT") && query.matches('(').nth(MAX_GROUPS).is_none() {
        return Cow::Borrowed(query);
    }
    let mut groups = 0;
    let flat: String = query
        .chars()
        .map(|c| match c {
            '(' if groups >= MAX_GROUPS => ' ',
            '(' => {
                groups += 1;
                c
            }
            _ => c,
        })
        .collect();
    let mut out = String::with_capacity(flat.len());
    let mut after_not = false;
    // Pieces are a word and the one whitespace character after it, or a lone whitespace one.
    for piece in flat.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end_matches(char::is_whitespace);
        if word.is_empty() {
            out.push_str(piece);
            continue;
        }
        // tantivy reads `NOT` as the operator only with whitespace after it, also right after
        // a `(` or a sign.
        let operator = word.len() < piece.len();
        if operator && after_not && word == "NOT" {
            out.push(' ');
            continue;
        }
        out.push_str(piece);
        // One sign at most, as the grammar takes it: `+-NOT` is a word, not the operator.
        let unsigned = word.trim_start_matches('(');
        let unsigned = unsigned.strip_prefix(['+', '-']).unwrap_or(unsigned);
        after_not = operator && unsigned == "NOT";
    }
    Cow::Owned(out)
}

/// The first `MAX_PARSED_BYTES` of `query`, cut at the last whitespace within them if there is
/// one, else at a character boundary.
fn parsed_part(query: &str) -> &str {
    if query.len() <= MAX_PARSED_BYTES {
        return query;
    }
    let mut end = MAX_PARSED_BYTES;
    while !query.is_char_boundary(end) {
        end -= 1;
    }
    let head = &query[..end];
    match head.rfind(char::is_whitespace) {
        Some(space) if space > 0 => &head[..space],
        _ => head,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(query: &str) -> String {
        shallow(query)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn ordinary_queries_are_kept_as_typed() {
        let nested = format!("{}red{}", "(".repeat(MAX_GROUPS), ")".repeat(MAX_GROUPS));
        for query in [
            "red (apple OR (pie tart))",
            nested.as_str(),
            "NOT red",
            "apple NOT red NOT pie",
            "NOTE NOT red",
            "\"(red\" pie)",
            "x\\):(red) \"a)\" /b)/ [a TO )]",
        ] {
            assert_eq!(shallow(query), query);
        }
        assert!(matches!(shallow("red (pie)"), Cow::Borrowed(_)));
    }

    #[test]
    fn groups_beyond_the_bound_read_as_spaces_whatever_closes_them() {
        let open = "(".repeat(MAX_GROUPS);
        assert_eq!(
            shallow(&format!("{open}(red OR (pie))")),
            format!("{open} red OR  pie))")
        );
        // An escaped or quoted `)` closes no group in tantivy's grammar; it frees no `(` here.
        for shape in [
            "x\\):(",
            "((((((((\")))))))))\" ",
            "(a\\) ",
            "(/)/ ",
            "([a TO )] ",
        ] {
            let query = shape.repeat(8192 / shape.len());
            assert_eq!(
                shallow(&query).matches('(').count(),
                MAX_GROUPS,
                "{shape:?}"
            );
        }
    }

    #[test]
    fn only_the_first_kilobyte_is_parsed_and_parsing_it_is_cheap() {
        let words = "red ".repeat(600);
        let kept = shallow(&words);
        assert!(kept.len() <= MAX_PARSED_BYTES, "{}", kept.len());
        assert!(kept.ends_with("red"), "cut inside a word: {kept:?}");
        assert_eq!(shallow("ä".repeat(600).as_str()).len(), 1024);
        for shape in ["x\t", "/", "a:(NOT NOT "] {
            let query = shape.repeat(8192 / shape.len());
            let kept = shallow(&query);
            assert!(kept.len() <= MAX_PARSED_BYTES, "{shape:?}");
        }
    }

    #[test]
    fn one_sign_at_most_makes_not_an_operator() {
        assert_eq!(words("+-NOT NOT red"), "+-NOT NOT red");
        assert_eq!(words("-NOT NOT red"), "-NOT red");
    }

    #[test]
    fn a_not_chain_reads_as_one_not() {
        assert_eq!(words("NOT NOT  NOT red"), "NOT red");
        assert_eq!(words("(NOT NOT red)"), "(NOT red)");
        assert_eq!(words("-NOT NOT\tNOT red"), "-NOT red");
        // Groups beyond the bound leave their `NOT`s next to each other.
        let query = format!("{}red", "NOT (".repeat(100));
        let kept = shallow(&query);
        assert_eq!(kept.matches("NOT").count(), MAX_GROUPS + 1);
    }
}
