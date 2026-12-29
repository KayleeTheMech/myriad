//! Page extraction: everything the crawler takes from one HTML page or PDF, behind `extract` so
//! the extraction method can change without touching the crawl.

mod charset;
mod depth;
mod directives;
mod pdf;
#[cfg(test)]
pub(crate) mod tests;

use std::sync::LazyLock;

use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

use common::{Language, MAX_ANCHOR_CHARS, MAX_OUT_LINKS, OutLink};

use crate::net::ROBOTS_TOKEN;

pub use self::charset::meta_charset;
#[cfg(test)]
use self::depth::PIECE_BYTES;
use self::depth::parse;
pub use self::directives::Directives;
pub use self::pdf::extract_pdf;
#[cfg(test)]
pub(crate) use self::pdf::tests::{padded_pdf, test_pdf};

/// Path segments, without a file ending, that name a redirect page.
const REDIRECT_PAGES: &[&str] = &[
    "away",
    "deref",
    "dereferer",
    "dereferrer",
    "external",
    "l",
    "leave",
    "leaving",
    "linkfilter",
    "out",
    "outbound",
    "redir",
    "redirect",
    "url",
];
/// Query parameters a redirect page takes its target in.
const TARGET_KEYS: &[&str] = &["url", "u", "q", "to", "target"];
/// Shortest `:<signature>` cut off a dereferrer's target, so a port is never taken for one.
const MIN_SIGNATURE_CHARS: usize = 20;

/// Language detection reads only the start of the text; enough for whatlang, bounded on a Pi.
const LANGUAGE_SAMPLE_CHARS: usize = 4000;

/// Subtrees whose text is never page text.
const SKIPPED: &[&str] = &[
    "head", "script", "style", "noscript", "template", "svg", "iframe", "object", "canvas",
];

/// Elements that separate words, so `<p>a</p><p>b</p>` reads "a b" while `<b>W</b>ord` stays "Word".
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "caption",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "option",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "td",
    "th",
    "tr",
    "ul",
];

const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

static TITLE: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("title").expect("fixed selector"));
static H1: LazyLock<Selector> = LazyLock::new(|| Selector::parse("h1").expect("fixed selector"));
static META: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("meta[content]").expect("fixed selector"));
static BASE: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("base[href]").expect("fixed selector"));
static LINKS: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href], area[href]").expect("fixed selector"));
static IMAGES: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("img[alt]").expect("fixed selector"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub text: String,
    pub snippet_text: String,
    pub description: Option<String>,
    pub language: Option<Language>,
    pub directives: Directives,
    /// Absolute http(s) links without fragment, `rel="nofollow"` excluded.
    pub links: Vec<Url>,
    /// The first `MAX_OUT_LINKS` of `links` to other pages, with their anchor text (D0042).
    pub out_links: Vec<OutLink>,
}

/// Extracts one page fetched from `url`. `x_robots_tag` holds the response's `X-Robots-Tag`
/// header values. Elements nested deeper than `max_nesting` are left out and the page is read
/// no further (`depth::parse`); the flag says whether that happened.
pub fn extract(html: &str, url: &Url, x_robots_tag: &[String], max_nesting: usize) -> (Page, bool) {
    let (document, cut) = parse(html, max_nesting);
    let (text, snippet_text) = visible_text(&document);

    // HTML elements only: a `<title>` inside `<svg>` or `<math>` names a graphic, not the page.
    let title = [&*TITLE, &*H1]
        .into_iter()
        .find_map(|selector| {
            document
                .select(selector)
                .filter(|el| &*el.value().name.ns == HTML_NAMESPACE)
                .map(|el| collapse(&el.text().collect::<String>()))
                .find(|title| !title.is_empty())
        })
        .unwrap_or_default();

    let mut directives = Directives::default();
    for value in x_robots_tag {
        directives.apply_header(value);
    }
    let mut description = None;
    let mut og_description = None;
    for meta in document.select(&META) {
        let content = meta.value().attr("content").unwrap_or_default();
        let name = meta.value().attr("name").map(str::to_ascii_lowercase);
        match name.as_deref() {
            Some("robots") => directives.apply(content),
            Some(token) if token.eq_ignore_ascii_case(ROBOTS_TOKEN) => directives.apply(content),
            Some("description") if description.is_none() => description = non_empty(content),
            _ => {}
        }
        if og_description.is_none()
            && meta
                .value()
                .attr("property")
                .is_some_and(|p| p.eq_ignore_ascii_case("og:description"))
        {
            og_description = non_empty(content);
        }
    }

    let (links, out_links) = links(&document, url);
    let page = Page {
        title,
        language: detect_language(&text),
        text,
        snippet_text,
        description: description.or(og_description),
        directives,
        links,
        out_links,
    };
    (page, cut)
}

/// Page text and snippet text in one walk; the snippet text leaves out `data-nosnippet` subtrees.
/// Iterative, since hostile pages can nest deep enough to overflow a recursive walk.
fn visible_text(document: &Html) -> (String, String) {
    let mut text = String::new();
    let mut snippet = String::new();
    let mut nosnippet_depth = 0usize;
    let mut stack = vec![(*document.root_element(), false)];
    while let Some((node, closing)) = stack.pop() {
        let Some(element) = ElementRef::wrap(node) else {
            if let Node::Text(t) = node.value() {
                text.push_str(t);
                if nosnippet_depth == 0 {
                    snippet.push_str(t);
                }
            }
            continue;
        };
        let el = element.value();
        let block = BLOCKS.contains(&el.name());
        let nosnippet = el.attr("data-nosnippet").is_some();
        if closing {
            nosnippet_depth -= usize::from(nosnippet);
        } else {
            if SKIPPED.contains(&el.name()) {
                continue;
            }
            nosnippet_depth += usize::from(nosnippet);
            stack.push((node, true));
            stack.extend(node.children().rev().map(|child| (child, false)));
        }
        if block {
            text.push(' ');
            snippet.push(' ');
        }
    }
    (collapse(&text), collapse(&snippet))
}

/// The followed links, and the first `MAX_OUT_LINKS` of them to other pages with their text for
/// the index's anchor text (D0042).
fn links(document: &Html, url: &Url) -> (Vec<Url>, Vec<OutLink>) {
    let base = document
        .select(&BASE)
        .next()
        .and_then(|el| url.join(el.value().attr("href")?).ok())
        .unwrap_or_else(|| url.clone());
    let mut page = url.clone();
    page.set_fragment(None);
    let mut followed = Vec::new();
    let mut out = Vec::new();
    for a in document.select(&LINKS).filter(|a| {
        !a.value()
            .attr("rel")
            .unwrap_or_default()
            .split_ascii_whitespace()
            .any(|rel| rel.eq_ignore_ascii_case("nofollow"))
    }) {
        let Some(mut link) = a
            .value()
            .attr("href")
            .and_then(|h| base.join(h.trim()).ok())
        else {
            continue;
        };
        if !matches!(link.scheme(), "http" | "https") {
            continue;
        }
        link.set_fragment(None);
        let link = dereferrer_target(&link).unwrap_or(link);
        if out.len() < MAX_OUT_LINKS && link != page {
            out.push(OutLink {
                url: link.to_string(),
                text: anchor_text(a),
            });
        }
        followed.push(link);
    }
    (followed, out)
}

/// The page a "you are leaving" link leads to, so the crawl fetches it without the pages in between.
/// The path must name a redirect page and a query parameter must hold the whole http(s) target,
/// which some sites follow with `:<signature>`.
fn dereferrer_target(link: &Url) -> Option<Url> {
    let redirects = |segment: &str| {
        let name = segment.split('.').next().unwrap_or_default();
        REDIRECT_PAGES
            .iter()
            .any(|page| name.eq_ignore_ascii_case(page))
    };
    if !link.path_segments()?.any(redirects) {
        return None;
    }
    let (_, value) = link.query_pairs().find(|(key, value)| {
        TARGET_KEYS.contains(&&**key)
            && (value.starts_with("https://") || value.starts_with("http://"))
    })?;
    let signed = value.rsplit_once(':').filter(|(_, signature)| {
        signature.len() >= MIN_SIGNATURE_CHARS
            && signature
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    });
    let mut target = Url::parse(signed.map_or(&*value, |(target, _)| target)).ok()?;
    target.set_fragment(None);
    Some(target)
}

/// A link's words: its text, else the `alt` of an image in it; at most `MAX_ANCHOR_CHARS`.
fn anchor_text(a: ElementRef) -> String {
    let mut text = collapse(&a.text().collect::<String>());
    if text.is_empty() {
        text = a
            .select(&IMAGES)
            .find_map(|img| non_empty(img.value().attr("alt")?))
            .unwrap_or_default();
    }
    match text.char_indices().nth(MAX_ANCHOR_CHARS) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn detect_language(text: &str) -> Option<Language> {
    let end = text
        .char_indices()
        .nth(LANGUAGE_SAMPLE_CHARS)
        .map_or(text.len(), |(i, _)| i);
    let info = whatlang::detect(&text[..end]).filter(whatlang::Info::is_reliable)?;
    match info.lang() {
        whatlang::Lang::Eng => Some(Language::En),
        whatlang::Lang::Deu => Some(Language::De),
        whatlang::Lang::Fra => Some(Language::Fr),
        _ => None,
    }
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn non_empty(s: &str) -> Option<String> {
    Some(collapse(s)).filter(|s| !s.is_empty())
}
