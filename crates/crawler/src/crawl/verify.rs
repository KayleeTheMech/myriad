//! The re-fetch check of peer results (D0064).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use frostem::{Algorithm, Stemmer};
use reqwest::StatusCode;
use tantivy::query_grammar::{self, Delimiter, Occur as Grammar, UserInputAst, UserInputLeaf};
use tokio::task::JoinSet;
use url::Url;

use common::query_guard::shallow;
use common::{Language, VerifyOutcome, VerifyRequest};

use super::activity::InFlight;
use super::fetch::{FetchError, Fetched, Validators, extract_page, is_html, wants_html_body};
use super::urls::{crawlable, may_follow};
use super::{Crawler, MAX_PAGE_BYTES, MAX_URL_BYTES};
use crate::net::{self, Refusal, Scope};

// Copies of the index's query limits (`index/src/store.rs`), which must stay equal: a term the
// index drops but the re-fetch checks would fail honest peers under AND.
/// Words of this many bytes or more are not indexed (tantivy's `RemoveLongFilter`).
const MAX_WORD_BYTES: usize = 40;
/// Words a query uses, excluded ones included (D0016).
const MAX_QUERY_TERMS: usize = 32;
/// `word*` terms the index matches as prefixes (D0016).
const MAX_PREFIX_TERMS: usize = 4;
/// Characters a prefix needs before `*` (D0016).
const MIN_PREFIX_CHARS: usize = 3;
/// Shorter words are matched as whole words of the page, not as substrings.
const MIN_SUBSTRING_CHARS: usize = 3;

impl Crawler {
    /// `verify` in its own task, like a fetch: a panic ends that task only, is counted in
    /// `panicked` (D0010), and gives `None`. The log line says only that a verify
    /// task panicked: the URL is a peer's result for the user's query (D0064), and
    /// the panic message may quote it. Dropping the returned future (the engine gave up on the
    /// request) aborts the check, so it reserves no more host slots and fetches nothing more.
    pub async fn verify_task(self: &Arc<Self>, request: VerifyRequest) -> Option<VerifyOutcome> {
        let crawler = Arc::clone(self);
        // A set of one: dropping it aborts the task, where a dropped `JoinHandle` would not.
        let mut task = JoinSet::new();
        task.spawn(async move {
            if request.exists {
                crawler.exists(&request.url).await
            } else {
                crawler
                    .verify(&request.url, &request.terms, request.or_fallback)
                    .await
            }
        });
        match task.join_next().await.expect("the set holds the task") {
            Ok(outcome) => Some(outcome),
            Err(err) if err.is_panic() => {
                self.activity.panicked.fetch_add(1, Ordering::Relaxed);
                tracing::error!("a verify task panicked");
                None
            }
            Err(_) => {
                tracing::error!("a verify task was cancelled");
                None
            }
        }
    }

    /// Re-fetch check of a peer result (D0064) under the public crawl rules, with
    /// redirects as in `crawl_page`. Counts toward no crawl limit. Never logs the terms; the URL
    /// shows up only in the ingest log of a page enriched with `MYRIAD_ENRICH_FROM_PEERS`.
    /// `or_fallback`: the peer said its index ran the query as OR, so clauses without an
    /// operator or sign are optional.
    pub async fn verify(&self, url: &str, query: &str, or_fallback: bool) -> VerifyOutcome {
        let query = query_terms(query);
        let conjunction = !or_fallback;
        let Some(mut url) = Url::parse(url).ok().and_then(crawlable) else {
            return VerifyOutcome::Unverifiable;
        };
        url.set_fragment(None);
        // No terms would pass every page.
        let checks_a_term = query.passes(conjunction, &|_| true).is_some();
        if !checks_a_term || url.as_str().len() > MAX_URL_BYTES {
            return VerifyOutcome::Unverifiable;
        }
        let task = InFlight::check(&self.activity, false);
        let (url, fetched) = match self.verify_chain(url, &task).await {
            Ok(last) => last,
            Err(outcome) => return outcome,
        };
        self.verify_page(&url, fetched, &query, conjunction).await
    }

    /// Existence check of a page in a cull's sample (D0055): fetched under the public
    /// crawl rules as `verify` fetches, but also when a block filter holds it, since the sample is
    /// of held pages. `Pass` for a page the crawler would index (2xx HTML within the size cap),
    /// `Fail` for 404 and 410, `Unverifiable` otherwise. Nothing is ingested or counted.
    pub async fn exists(&self, url: &str) -> VerifyOutcome {
        let Some(mut url) = Url::parse(url).ok().and_then(crawlable) else {
            return VerifyOutcome::Unverifiable;
        };
        url.set_fragment(None);
        if url.as_str().len() > MAX_URL_BYTES {
            return VerifyOutcome::Unverifiable;
        }
        let task = InFlight::check(&self.activity, true);
        // A refused address says nothing about whether the page exists, a private one included
        // (which fails a peer's result).
        let Ok((_, fetched)) = self.verify_chain(url, &task).await else {
            return VerifyOutcome::Unverifiable;
        };
        if matches!(fetched.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            VerifyOutcome::Fail
        } else if fetched.status.is_success() && is_html(&fetched.headers) {
            VerifyOutcome::Pass
        } else {
            VerifyOutcome::Unverifiable
        }
    }

    /// The final URL and response of `url`'s redirect chain, with redirects as in
    /// `crawl_page`; `Err` holds the outcome when the chain ends the check.
    async fn verify_chain(
        &self,
        url: Url,
        task: &InFlight<'_>,
    ) -> Result<(Url, Fetched), VerifyOutcome> {
        let mut chain = vec![url];
        loop {
            let url = chain
                .last()
                .expect("the chain starts with the page")
                .clone();
            let mut fetched = self.verify_fetch(&url, task).await?;
            let Some(next) = fetched.location.take() else {
                return Ok((url, fetched));
            };
            if !may_follow(&chain, &next, Scope::Public, &HashSet::new()) {
                return Err(VerifyOutcome::Unverifiable);
            }
            chain.push(next);
        }
    }

    /// One request or redirect hop of `verify`; `Err` holds the outcome when it ends the check.
    async fn verify_fetch(&self, url: &Url, task: &InFlight<'_>) -> Result<Fetched, VerifyOutcome> {
        use VerifyOutcome::Unverifiable;
        // Before the preferences, so an allow list cannot turn a private address into
        // unverifiable. Neither check sends a request or resolves a name.
        if let Err(refused) = self.check_url(url, Scope::Public) {
            return Err(refused_outcome(&refused));
        }
        // Before robots.txt, so a blocked page or culled domain costs no request at all; an
        // existence check fetches it.
        if !self.preferred(url) || (!task.past_blocks && self.blocked(url).is_some()) {
            return Err(Unverifiable);
        }
        match self
            .robots_allow(url, Scope::Public, &HashSet::new(), task)
            .await
        {
            Ok(true) => {}
            Ok(false) => return Err(Unverifiable),
            Err(refused) => return Err(refused_outcome(&refused)),
        }
        let fetched = self
            .fetch(url, Scope::Public, MAX_PAGE_BYTES, wants_html_body, task)
            .await;
        self.activity.touch();
        match fetched {
            Ok(fetched) => Ok(fetched),
            Err(FetchError::Refused(refused)) => Err(refused_outcome(&refused)),
            Err(FetchError::Failed(..) | FetchError::Skipped(_)) => Err(Unverifiable),
        }
    }

    /// The outcome for the final response of `verify`.
    async fn verify_page(
        &self,
        url: &Url,
        fetched: Fetched,
        query: &Query,
        conjunction: bool,
    ) -> VerifyOutcome {
        if matches!(fetched.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return VerifyOutcome::Fail;
        }
        if !fetched.status.is_success() || !is_html(&fetched.headers) {
            return VerifyOutcome::Unverifiable;
        }
        let validators = Validators::of(&fetched.headers);
        let (page, cut, _) = extract_page(url, fetched, self.config.max_nesting.get()).await;
        if cut {
            // No URL: it is a peer's result for the user's query.
            tracing::debug!("verified page nested deeper than MYRIAD_MAX_NESTING: rest cut off");
        }
        let title = page.title.to_lowercase();
        let text = page.text.to_lowercase();
        let stemmer = stemmer(page.language);
        // The page's words and stems as the index holds them: a stem that changes letters
        // (`lazy` → `lazi`, `Häuser` → `haus`) is no substring of the page, but the index
        // matches it.
        let page_words: HashSet<&str> = [&title, &text]
            .into_iter()
            .flat_map(|field| field.split(|c: char| !c.is_alphanumeric()))
            .filter(|word| !word.is_empty())
            .collect();
        let page_stems: HashSet<String> = match &stemmer {
            Some(stemmer) => page_words
                .iter()
                .map(|word| stemmer.stem(word).into_owned())
                .collect(),
            None => HashSet::new(),
        };
        let found = |term: &Term| {
            if term.prefix {
                // The index matches a prefix against the stems of stemmed fields.
                return title.contains(&term.word)
                    || text.contains(&term.word)
                    || page_stems.iter().any(|stem| stem.starts_with(&term.word));
            }
            let stem = match &stemmer {
                Some(stemmer) => stemmer.stem(&term.word),
                None => Cow::Borrowed(term.word.as_str()),
            };
            // A word of one or two letters is a substring of almost any page, so it must be a
            // word of the page, as the index needs it to be.
            let whole_word = term.word.chars().count() < MIN_SUBSTRING_CHARS;
            (!whole_word && (title.contains(stem.as_ref()) || text.contains(stem.as_ref())))
                || page_words.contains(term.word.as_str())
                || page_stems.contains(stem.as_ref())
        };
        if query.passes(conjunction, &found) != Some(true) {
            return VerifyOutcome::Fail;
        }
        if self.config.enrich_from_peers && self.wants(&page) {
            self.ingest(url, page, Scope::Public, true, validators)
                .await;
        }
        VerifyOutcome::Pass
    }
}

/// A word the page must hold: lowercase, and matched as typed when it is a prefix (`term*`),
/// else as its stem.
#[derive(Debug, PartialEq)]
pub(super) struct Term {
    pub(super) word: String,
    pub(super) prefix: bool,
}

/// How a clause joins its group, as in tantivy's query grammar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Occur {
    Must,
    Should,
    /// Excluded: never checked (choice 15).
    MustNot,
    /// No operator next to it and no sign: required, or optional under the OR fallback.
    Default,
}

/// A query as the index reads it (choice 13).
#[derive(Debug, PartialEq)]
pub(super) enum Query {
    /// The words of one literal, all required: a phrase counts as its words. Empty when the
    /// index drops the literal.
    Words(Vec<Term>),
    /// Clauses of a group or of the whole query.
    Clause(Vec<(Occur, Query)>),
}

impl Query {
    /// Whether the page satisfies the query by `found`, judged like the index's boolean query:
    /// with a required clause, every required one and no optional one is needed; otherwise one
    /// optional clause. `conjunction` is false under the OR fallback. `None` if nothing is
    /// left to check.
    pub(super) fn passes(&self, conjunction: bool, found: &impl Fn(&Term) -> bool) -> Option<bool> {
        match self {
            Self::Words(words) if words.is_empty() => None,
            Self::Words(words) => Some(words.iter().all(found)),
            Self::Clause(clauses) => {
                let mut must = None;
                let mut should = None;
                for (occur, clause) in clauses {
                    let required = match occur {
                        Occur::MustNot => continue,
                        Occur::Must => true,
                        Occur::Should => false,
                        Occur::Default => conjunction,
                    };
                    let Some(passed) = clause.passes(conjunction, found) else {
                        continue;
                    };
                    if required {
                        must = Some(must.unwrap_or(true) && passed);
                    } else {
                        should = Some(should.unwrap_or(false) || passed);
                    }
                }
                must.or(should)
            }
        }
    }
}

/// The query as the index reads it (choice 15), parsed by the index's own grammar (tantivy's
/// lenient parser) and read as the index's `classic` reads it: literals and phrases are
/// checked, ranges, sets, regexes and `*` alone are dropped, boosts and field names ignored,
/// excluded clauses never checked. So `a b OR c d` needs `a` and `d`, and `b` or `c` only when
/// nothing is required. Words are split on non-alphanumerics like the index's tokenizer and
/// follow its limits (`index_words`). A hand-written copy of the grammar was stricter than the
/// index on boosts, ranges and stray `)`, which failed honest peers. `shallow` bounds the
/// nesting first, as in the index, so a hostile query cannot overflow the task's stack in the
/// parser or `read`, which would abort the crawler.
pub(super) fn query_terms(query: &str) -> Query {
    let mut taken = 0;
    let mut prefixes = 0;
    let (ast, _errors) = query_grammar::parse_query_lenient(&shallow(query));
    read(ast, &mut taken, &mut prefixes)
}

/// One node of the parsed query, in the order the index's `classic` takes words.
fn read(ast: UserInputAst, taken: &mut usize, prefixes: &mut usize) -> Query {
    match ast {
        UserInputAst::Clause(clauses) => Query::Clause(
            clauses
                .into_iter()
                .map(|(occur, clause)| {
                    let occur = match occur {
                        None => Occur::Default,
                        Some(Grammar::Must) => Occur::Must,
                        Some(Grammar::Should) => Occur::Should,
                        Some(Grammar::MustNot) => Occur::MustNot,
                    };
                    (occur, read(clause, taken, prefixes))
                })
                .collect(),
        ),
        UserInputAst::Boost(clause, _) => read(*clause, taken, prefixes),
        UserInputAst::Leaf(leaf) => match *leaf {
            UserInputLeaf::Literal(literal) => {
                let quoted = !matches!(literal.delimiter, Delimiter::None);
                let prefix = literal.prefix || (!quoted && literal.phrase.ends_with('*'));
                let text = literal.phrase.trim_matches('*');
                let (words, prefix) = index_words(text, prefix, taken, prefixes);
                let last = words.len().saturating_sub(1);
                Query::Words(
                    words
                        .into_iter()
                        .enumerate()
                        .map(|(i, word)| Term {
                            word,
                            prefix: prefix && i == last,
                        })
                        .collect(),
                )
            }
            // Dropped by the index.
            _ => Query::Words(Vec::new()),
        },
    }
}

/// The words of one clause the index searches, lowercase, and whether the last is a prefix,
/// under the index's limits: words of `MAX_WORD_BYTES` or more are not indexed, words beyond
/// `MAX_QUERY_TERMS` are dropped (a phrase keeps those that fit, without its prefix), and a lone
/// `word*` is a plain word when shorter than `MIN_PREFIX_CHARS` or beyond `MAX_PREFIX_TERMS`.
/// Mirrors `classic_literal` in `index/src/store.rs`.
fn index_words(
    text: &str,
    mut prefix: bool,
    taken: &mut usize,
    prefixes: &mut usize,
) -> (Vec<String>, bool) {
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && word.len() < MAX_WORD_BYTES)
        .map(str::to_lowercase)
        .collect();
    let room = MAX_QUERY_TERMS - *taken;
    if words.len() > room {
        words.truncate(room);
        prefix = false;
    }
    *taken += words.len();
    if let [word] = words.as_slice()
        && prefix
    {
        if word.chars().count() >= MIN_PREFIX_CHARS && *prefixes < MAX_PREFIX_TERMS {
            *prefixes += 1;
        } else {
            prefix = false;
        }
    }
    (words, prefix)
}

/// The index's stemmer for the page's language; other and undetected languages are unstemmed.
fn stemmer(language: Option<Language>) -> Option<Stemmer> {
    let algorithm = match language? {
        Language::En => Algorithm::English,
        Language::De => Algorithm::German,
        Language::Fr => Algorithm::French,
    };
    Some(Stemmer::new(algorithm))
}

/// A peer whose result is a private address is lying, so that fails. Deny and allow ranges are
/// this node's own choice, and a public IP outside the allowlist is only not crawled here: the
/// result is unverifiable and does not count against the peer.
fn refused_outcome(refused: &net::Refused) -> VerifyOutcome {
    match refused.reason {
        Some(Refusal::Scope) => VerifyOutcome::Fail,
        _ => VerifyOutcome::Unverifiable,
    }
}
