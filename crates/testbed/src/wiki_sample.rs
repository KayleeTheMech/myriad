//! Wikipedia sampler (D0104): turns a `zimdump dump` directory into the pages one
//! `<lang>.wikipedia.test` host serves.
//!
//! An article is an HTML file that is not a redirect and not the ZIM's main entry. Articles are
//! sorted by the SHA-256 of their title and the first N are kept, N being 0.2 % of the language's
//! article total, rounded up. Fewer articles than that are all kept, down to 0.1 % of the total;
//! below that the run fails. Links to kept articles point to the host, all other links are dropped
//! and keep their text. Every page states its licence and the original URL as plain text.
//!
//! Layout of the output directory: `index.json` ([`SampleIndex`], in sampled order) and
//! `pages/<sha256 of path>.html`. File names are hashes since the output may land on a
//! case-insensitive file system.

use std::collections::HashSet;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use scraper::{Html, Node};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const LANGS: [&str; 3] = ["de", "fr", "en"];

/// Article totals from Wikipedia's API on 2026-10-25 (D0008).
const TOTALS: [(&str, u64); 3] = [("en", 7_254_786), ("de", 3_160_744), ("fr", 2_786_425)];

/// Share of a language's articles that is served, in per mille.
const SHARE_PER_MILLE: u64 = 2;

/// Fewest articles a sample may have, in per mille of the language's total (the README's lower
/// bound).
const MIN_SHARE_PER_MILLE: u64 = 1;

pub const LICENCE: &str = "CC BY-SA 4.0";

/// URL prefix of served articles.
pub const ARTICLE_PREFIX: &str = "/wiki/";

/// Class of the attribution block, so tests and consumers can find it.
pub const ATTRIBUTION_CLASS: &str = "attribution";

/// Root directory where zimdump puts entries whose path collides with a directory; file names are
/// the full path with `/` written as `%2f`.
const EXCEPTIONS_DIR: &str = "_exceptions";

/// Root directory of Kiwix's asset store (scripts, styles, namespace documents); never article
/// content, although some of its files are HTML.
const ASSETS_DIR: &str = "_assets_";

/// Elements that load or embed something; removed with their content, so pages reference nothing
/// outside the testbed. `meta` with `http-equiv` or `property` goes too, see [`is_removed`].
const REMOVED_ELEMENTS: [&str; 19] = [
    "script", "style", "link", "noscript", "img", "picture", "source", "video", "audio", "track",
    "iframe", "object", "embed", "base", "form", "svg", "canvas", "template", "area",
];

/// Attributes that load or point to something; removed so pages reference nothing outside the
/// testbed.
const URL_ATTRIBUTES: [&str; 10] = [
    "src",
    "srcset",
    "data",
    "poster",
    "action",
    "formaction",
    "cite",
    "longdesc",
    "background",
    "ping",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampledArticle {
    /// Path of the article in the ZIM, percent-decoded; served at [`ARTICLE_PREFIX`] + path.
    pub path: String,
    pub title: String,
    /// File name in `pages/`.
    pub file: String,
    pub original_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleIndex {
    pub lang: String,
    pub target: usize,
    /// Non-redirect articles found in the dump.
    pub available: usize,
    pub articles: Vec<SampledArticle>,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    /// ZIM path: the file's path below the dump root, `/` between directories.
    pub path: String,
    pub title: String,
    file: PathBuf,
}

/// Articles to serve for a language with `total` articles: 0.2 % rounded up.
pub fn target_count(total: u64) -> usize {
    (total * SHARE_PER_MILLE).div_ceil(1000) as usize
}

/// Fewest articles a sample of a language with `total` articles may have: 0.1 %, rounded up.
pub fn min_count(total: u64) -> usize {
    (total * MIN_SHARE_PER_MILLE).div_ceil(1000) as usize
}

fn total_for_lang(lang: &str) -> Option<u64> {
    TOTALS
        .iter()
        .find(|(l, _)| *l == lang)
        .map(|&(_, total)| total)
}

pub fn target_for_lang(lang: &str) -> Option<usize> {
    total_for_lang(lang).map(target_count)
}

fn language_name(lang: &str) -> &str {
    match lang {
        "de" => "German",
        "fr" => "French",
        "en" => "English",
        other => other,
    }
}

/// Finds the articles of a dump directory.
///
/// The dump has no namespace directories: every entry is a file at its path below the root, so
/// the whole tree is scanned except the top-level asset store. Symlinks are skipped, as are
/// non-HTML files and HTML stubs that redirect with a meta refresh.
pub fn scan(dump_dir: &Path) -> std::io::Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    let mut stack = vec![(dump_dir.to_path_buf(), String::new())];
    while let Some((dir, rel_dir)) = stack.pop() {
        let exceptions = rel_dir == format!("{EXCEPTIONS_DIR}/") && dir.parent() == Some(dump_dir);
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if rel_dir.is_empty() && name == ASSETS_DIR {
                    continue;
                }
                stack.push((entry.path(), format!("{rel_dir}{name}/")));
            } else if kind.is_file() {
                let bytes = fs::read(entry.path())?;
                let html = String::from_utf8_lossy(&bytes);
                if !is_article(&html) {
                    continue;
                }
                let path = if exceptions {
                    name.replace("%2f", "/").replace("%2F", "/")
                } else {
                    format!("{rel_dir}{name}")
                };
                let title = title_of(&html).unwrap_or_else(|| path.replace('_', " "));
                candidates.push(Candidate {
                    path,
                    title,
                    file: entry.path(),
                });
            }
        }
    }
    Ok(candidates)
}

fn is_article(html: &str) -> bool {
    let head: String = html
        .trim_start_matches('\u{feff}')
        .trim_start()
        .chars()
        .take(2048)
        .collect::<String>()
        .to_ascii_lowercase();
    let is_html = head.starts_with("<!doctype html") || head.starts_with("<html");
    is_html && !head.contains("http-equiv=\"refresh\"") && !head.contains("http-equiv='refresh'")
}

/// Text of `<title>`, with entities decoded.
fn title_of(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let start = start + lower[start..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    let title = decode_entities(html[start..end].trim());
    (!title.is_empty()).then_some(title)
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let entity = &rest[1..end];
            let ch = match entity {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                _ => {
                    let digits = entity.strip_prefix('#')?;
                    let code = match digits.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => digits.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((ch, end + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The first `target` articles by SHA-256 of the title, ties broken by path. Fewer articles than
/// `target` are all kept.
pub fn select(mut articles: Vec<Candidate>, target: usize) -> Vec<Candidate> {
    articles.sort_by_cached_key(|a| (Sha256::digest(a.title.as_bytes()), a.path.clone()));
    articles.truncate(target);
    articles
}

/// Percent-encodes everything but unreserved characters and `/`.
pub fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            write!(out, "%{byte:02X}").unwrap();
        }
    }
    out
}

/// `None` when the escapes do not decode to UTF-8.
pub fn decode_path(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Path of the sampled article an `href` in the article at `full_path` points to, `None` for
/// every other link (other hosts, other languages, same-page anchors, unsampled articles).
///
/// Relative links resolve against the directory of `path` within the dump root, absolute ones
/// against the root; links that climb above the root are dropped.
fn linked_article<'a>(href: &str, path: &str, sampled: &'a HashSet<&str>) -> Option<&'a str> {
    let href = href.trim();
    if href.starts_with('#') || href.starts_with("//") {
        return None;
    }
    let target = href.split(['#', '?']).next()?;
    // A scheme is a colon before the first slash.
    if target.split('/').next()?.contains(':') {
        return None;
    }
    let target = decode_path(target)?;
    let mut segments: Vec<&str> = Vec::new();
    if !target.starts_with('/') {
        segments.extend(path.split('/'));
        segments.pop();
    }
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    sampled.get(segments.join("/").as_str()).copied()
}

fn is_removed(element: &scraper::node::Element) -> bool {
    REMOVED_ELEMENTS.contains(&element.name())
        || (element.name() == "meta"
            && (element.attr("http-equiv").is_some() || element.attr("property").is_some()))
}

/// The served page for the article at `path`.
pub fn rewrite_page(lang: &str, html: &str, path: &str, sampled: &HashSet<&str>) -> String {
    let mut doc = Html::parse_document(html);
    remove_elements(&mut doc);
    rewrite_links(&mut doc, path, sampled);
    append_attribution(&mut doc, lang, path);
    doc.html()
}

/// Detaches the elements `is_removed` names (scripts, styles, metadata that point outside).
fn remove_elements(doc: &mut Html) {
    let removed: Vec<_> = doc
        .tree
        .root()
        .descendants()
        .filter(|node| matches!(node.value(), Node::Element(el) if is_removed(el)))
        .map(|node| node.id())
        .collect();
    for id in removed {
        doc.tree.get_mut(id).unwrap().detach();
    }
}

/// Drops the URL and event attributes, points anchors to sampled articles at the served copy and
/// replaces the other anchors by their content.
fn rewrite_links(doc: &mut Html, path: &str, sampled: &HashSet<&str>) {
    let elements: Vec<_> = doc
        .tree
        .root()
        .descendants()
        .filter(|node| node.value().is_element())
        .map(|node| node.id())
        .collect();
    // Anchors to unsampled articles are replaced by their content once all attributes are done.
    let mut unlinked = Vec::new();
    for id in elements {
        let mut node = doc.tree.get_mut(id).unwrap();
        let Node::Element(el) = node.value() else {
            continue;
        };
        el.attrs = std::mem::take(&mut el.attrs)
            .into_iter()
            .filter(|(name, _)| {
                !URL_ATTRIBUTES.contains(&&*name.local) && !name.local.starts_with("on")
            })
            .collect();
        if el.name() != "a" {
            continue;
        }
        let Some(href) = el.attr("href") else {
            continue;
        };
        match linked_article(href, path, sampled) {
            Some(key) => {
                let local = format!("{ARTICLE_PREFIX}{}", encode_path(key));
                el.attrs = std::mem::take(&mut el.attrs)
                    .into_iter()
                    .map(|(name, value)| {
                        if &*name.local == "href" {
                            (name, local.as_str().into())
                        } else {
                            (name, value)
                        }
                    })
                    .collect();
            }
            None => unlinked.push(id),
        }
    }
    for id in unlinked {
        let content: Vec<_> = doc
            .tree
            .get(id)
            .unwrap()
            .children()
            .map(|c| c.id())
            .collect();
        let mut anchor = doc.tree.get_mut(id).unwrap();
        for child in content {
            anchor.insert_id_before(child);
        }
        anchor.detach();
    }
}

/// Adds the attribution footer to the end of the body.
fn append_attribution(doc: &mut Html, lang: &str, path: &str) {
    // The fragment parses as `<html>` holding the footer; its children move into the body.
    let body = doc
        .tree
        .root()
        .descendants()
        .find(|node| matches!(node.value(), Node::Element(el) if el.name() == "body"))
        .map(|node| node.id());
    let fragment = Html::parse_fragment(&attribution_html(lang, path));
    let graft = doc.tree.extend_tree(fragment.tree).id();
    let pieces: Vec<_> = doc
        .tree
        .get(graft)
        .and_then(|root| root.first_child())
        .map(|wrapper| wrapper.children().map(|c| c.id()).collect())
        .unwrap_or_default();
    let mut parent = match body {
        Some(id) => doc.tree.get_mut(id).unwrap(),
        None => doc.tree.root_mut(),
    };
    for piece in pieces {
        parent.append_id(piece);
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
}

fn original_url(lang: &str, path: &str) -> String {
    format!("https://{lang}.wikipedia.org/wiki/{}", encode_path(path))
}

fn attribution_html(lang: &str, path: &str) -> String {
    format!(
        "<footer class=\"{ATTRIBUTION_CLASS}\"><p>Text from the {} Wikipedia, licensed under {LICENCE}. \
         Original article: {}</p></footer>\n",
        language_name(lang),
        original_url(lang, path)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub target: usize,
    pub available: usize,
    pub sampled: usize,
}

/// Samples `dump_dir` into `out_dir`, never taking the ZIM path `main_entry` (the start page that
/// `zimdump info` reports). See [`sample_with_total`] for the size rules.
pub fn sample(
    lang: &str,
    dump_dir: &Path,
    out_dir: &Path,
    main_entry: &str,
) -> Result<Summary, String> {
    let total = total_for_lang(lang).ok_or_else(|| format!("unknown language {lang:?}"))?;
    sample_with_total(lang, total, dump_dir, out_dir, main_entry)
}

/// [`sample`] for a language with `total` articles. A dump with fewer articles than the target keeps
/// them all if it has at least 0.1 % of `total`; with fewer, or none, it is an error (no articles
/// means the layout was not recognised).
pub fn sample_with_total(
    lang: &str,
    total: u64,
    dump_dir: &Path,
    out_dir: &Path,
    main_entry: &str,
) -> Result<Summary, String> {
    let target = target_count(total);
    let io = |what: &str, path: &Path| {
        let (what, path) = (what.to_owned(), path.display().to_string());
        move |err: std::io::Error| format!("{what} {path}: {err}")
    };
    let mut candidates = scan(dump_dir).map_err(io("reading", dump_dir))?;
    candidates.retain(|c| c.path != main_entry);
    let available = candidates.len();
    if available == 0 {
        return Err(format!("no articles found in {}", dump_dir.display()));
    }
    let minimum = min_count(total);
    if available < minimum {
        return Err(format!(
            "only {available} articles in {}, below 0.1 % of {total} ({minimum})",
            dump_dir.display()
        ));
    }
    let selected = select(candidates, target);
    let sampled_paths: HashSet<&str> = selected.iter().map(|c| c.path.as_str()).collect();

    let pages_dir = out_dir.join("pages");
    fs::create_dir_all(&pages_dir).map_err(io("creating", &pages_dir))?;
    let mut articles = Vec::with_capacity(selected.len());
    for candidate in &selected {
        let bytes = fs::read(&candidate.file).map_err(io("reading", &candidate.file))?;
        let html = rewrite_page(
            lang,
            &String::from_utf8_lossy(&bytes),
            &candidate.path,
            &sampled_paths,
        );
        let file = format!("{}.html", sha256_hex(&candidate.path));
        let target_file = pages_dir.join(&file);
        fs::write(&target_file, html).map_err(io("writing", &target_file))?;
        articles.push(SampledArticle {
            path: candidate.path.clone(),
            title: candidate.title.clone(),
            file,
            original_url: original_url(lang, &candidate.path),
        });
    }
    let summary = Summary {
        target,
        available,
        sampled: articles.len(),
    };
    let index = SampleIndex {
        lang: lang.to_owned(),
        target,
        available,
        articles,
    };
    let index_file = out_dir.join("index.json");
    let json = serde_json::to_vec(&index).map_err(|err| err.to_string())?;
    fs::write(&index_file, json).map_err(io("writing", &index_file))?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(title: &str, body: &str) -> String {
        format!(
            "<!DOCTYPE html>\n<html><head><title>{title}</title>\
             <link rel=\"stylesheet\" href=\"https://en.wikipedia.org/style.css\">\
             <script src=\"https://example.org/x.js\"></script></head>\
             <body><h1>{title}</h1>{body}\
             <img src=\"https://upload.wikimedia.org/a.png\"></body></html>"
        )
    }

    fn write(dir: &Path, path: &str, content: &str) {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    fn candidate(path: &str, title: &str) -> Candidate {
        Candidate {
            path: path.to_owned(),
            title: title.to_owned(),
            file: PathBuf::new(),
        }
    }

    fn set<'a>(paths: &[&'a str]) -> HashSet<&'a str> {
        paths.iter().copied().collect()
    }

    #[test]
    fn counts_rule_is_two_per_mille_rounded_up() {
        assert_eq!(target_for_lang("en"), Some(14_510));
        assert_eq!(target_for_lang("de"), Some(6_322));
        assert_eq!(target_for_lang("fr"), Some(5_573));
        assert_eq!(target_for_lang("es"), None);
        assert_eq!(target_count(1000), 2);
        assert_eq!(target_count(1001), 3);
        assert_eq!(target_count(500), 1);
    }

    #[test]
    fn selection_orders_by_sha256_of_title_and_keeps_the_first_n() {
        let titles: Vec<String> = (0..40).map(|n| format!("Title {n}")).collect();
        // Reverse input order, so the result cannot be input order.
        let articles: Vec<Candidate> = titles
            .iter()
            .rev()
            .map(|t| candidate(&t.replace(' ', "_"), t))
            .collect();
        let mut expected: Vec<(Vec<u8>, &String)> = titles
            .iter()
            .map(|t| (Sha256::digest(t.as_bytes()).to_vec(), t))
            .collect();
        expected.sort();
        let kept = select(articles, 7);
        let got: Vec<&str> = kept.iter().map(|c| c.title.as_str()).collect();
        let want: Vec<&str> = expected.iter().take(7).map(|(_, t)| t.as_str()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn selection_keeps_everything_when_short() {
        let articles = vec![candidate("A", "A"), candidate("B", "B")];
        assert_eq!(select(articles, 10).len(), 2);
    }

    #[test]
    fn redirects_and_non_html_are_not_articles() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dir.path();
        write(dump, "Real_One", &page("Real One", ""));
        write(dump, "Nested/Two", &page("Two", ""));
        write(
            dump,
            "Stub",
            "<html><head><meta http-equiv=\"refresh\" content=\"0;url=Real_One\"></head></html>",
        );
        write(dump, "logo.png", "\u{89}PNG data");
        #[cfg(unix)]
        std::os::unix::fs::symlink("Real_One", dump.join("Alias")).unwrap();

        assert_eq!(paths_of(dump), ["Nested/Two", "Real_One"]);
    }

    fn paths_of(dump: &Path) -> Vec<String> {
        let mut paths: Vec<String> = scan(dump).unwrap().into_iter().map(|c| c.path).collect();
        paths.sort();
        paths
    }

    #[test]
    fn slash_titled_articles_in_top_level_directories_sit_next_to_root_articles() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dir.path();
        write(dump, "Komet", &page("Komet", ""));
        write(dump, "C/1995_O1", &page("C/1995 O1", ""));
        write(dump, "A/2017_U1", &page("A/2017 U1", ""));
        write(dump, "A/Foo", &page("Foo", ""));
        write(dump, "M/Title", &page("M/Title", ""));
        write(dump, "I/pic", &page("I/pic", ""));
        write(dump, "-", &page("-", ""));
        write(dump, "X/Y/Deep", &page("Deep", ""));
        write(
            dump,
            "C/Redirect",
            "<html><head><meta http-equiv=\"refresh\" content=\"0;url=Komet\" /></head></html>",
        );
        assert_eq!(
            paths_of(dump),
            [
                "-",
                "A/2017_U1",
                "A/Foo",
                "C/1995_O1",
                "I/pic",
                "Komet",
                "M/Title",
                "X/Y/Deep"
            ]
        );
    }

    #[test]
    fn exceptions_directory_holds_articles_named_by_their_path_with_percent_2f() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dir.path();
        write(dump, "China/History", &page("China/History", ""));
        write(dump, "_exceptions/China", &page("China", ""));
        write(dump, "_exceptions/Nobel_Prize%2fPeace", &page("Peace", ""));
        write(dump, "_exceptions/AC%2FDC%2Flive", &page("Live", ""));
        write(dump, "_exceptions/100%25_Hits", &page("Hits", ""));
        write(
            dump,
            "_exceptions/Stub",
            "<html><head><meta http-equiv=\"refresh\" content=\"0;url=China\" /></head></html>",
        );
        assert_eq!(
            paths_of(dump),
            // Only `%2f` is an escape; other `%` stay literal.
            [
                "100%25_Hits",
                "AC/DC/live",
                "China",
                "China/History",
                "Nobel_Prize/Peace"
            ]
        );
    }

    #[test]
    fn top_level_assets_directory_is_not_scanned_but_exceptions_still_are() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dir.path();
        write(dump, "Real", &page("Real", ""));
        write(
            dump,
            "_assets_/abc123_MathML",
            &page("MathML Namespace", ""),
        );
        write(dump, "_assets_/sub/Deep", &page("Deep", ""));
        write(dump, "_exceptions/China", &page("China", ""));
        // Only the top-level asset store is skipped.
        write(dump, "X/_assets_/Kept", &page("Kept", ""));
        assert_eq!(paths_of(dump), ["China", "Real", "X/_assets_/Kept"]);
    }

    #[test]
    fn title_comes_from_the_title_element_with_entities_decoded() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "AC_DC", &page("AC&#47;DC &amp; Co", ""));
        write(dir.path(), "No_Title", "<html><body>text</body></html>");
        let mut found = scan(dir.path()).unwrap();
        found.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(found[0].title, "AC/DC & Co");
        assert_eq!(found[1].title, "No Title");
    }

    #[test]
    fn links_to_sampled_articles_are_rewritten_and_all_others_dropped() {
        let sampled = set(&["Alpha", "Sub/Alpha", "Sub/Beta gamma", "Sub/Café"]);
        let body = "<p>\
            <a href=\"./Alpha\">one</a> \
            <a href=\"Beta%20gamma#History\">two</a> \
            <a href=\"../Alpha\">three</a> \
            <a href=\"./Missing\">four</a> \
            <a href=\"https://en.wikipedia.org/wiki/Alpha\">five</a> \
            <a href=\"//de.wikipedia.org/wiki/Alpha\">six</a> \
            <a href=\"#top\">seven</a> \
            <a href=\"./Caf%C3%A9\">eight</a> \
            <a href=\"mailto:x@example.org\">nine</a></p>";
        let out = rewrite_page("en", &page("Sub/Page", body), "Sub/Page", &sampled);
        // Relative links resolve below `Sub/`; `../Alpha` leaves it.
        assert!(out.contains("<a href=\"/wiki/Sub/Alpha\">one</a>"), "{out}");
        assert!(
            out.contains("<a href=\"/wiki/Sub/Beta%20gamma\">two</a>"),
            "{out}"
        );
        assert!(out.contains("<a href=\"/wiki/Alpha\">three</a>"), "{out}");
        assert!(
            out.contains("<a href=\"/wiki/Sub/Caf%C3%A9\">eight</a>"),
            "{out}"
        );
        for dropped in ["four", "five", "six", "seven", "nine"] {
            assert!(out.contains(dropped), "text of {dropped} was lost");
        }
        assert_eq!(out.matches("<a ").count(), 4, "{out}");
        for gone in [
            "wikimedia",
            "stylesheet",
            "<script",
            "<img",
            "example.org/x.js",
        ] {
            assert!(!out.contains(gone), "{gone} survived: {out}");
        }
    }

    #[test]
    fn relative_links_resolve_against_the_directory_of_the_page_in_the_dump_root() {
        let sampled = set(&["Komet", "C/1995_O1", "C/Delta", "A/Top"]);
        let body = "<a href=\"../Komet\">a</a><a href=\"Delta\">b</a><a href=\"./1995_O1\">c</a>\
                    <a href=\"/A/Top\">d</a><a href=\"../../Komet\">e</a>\
                    <a href=\"../C/Delta#x\">f</a><a href=\"Komet\">g</a>";
        let out = rewrite_page("de", &page("C/1995 O1", body), "C/1995_O1", &sampled);
        assert!(out.contains("<a href=\"/wiki/Komet\">a</a>"), "{out}");
        assert!(out.contains("<a href=\"/wiki/C/Delta\">b</a>"), "{out}");
        assert!(out.contains("<a href=\"/wiki/C/1995_O1\">c</a>"), "{out}");
        assert!(out.contains("<a href=\"/wiki/A/Top\">d</a>"), "{out}");
        assert!(out.contains("<a href=\"/wiki/C/Delta\">f</a>"), "{out}");
        // `../../Komet` leaves the dump root; `Komet` resolves to `C/Komet`, which is not sampled.
        assert_eq!(out.matches("<a ").count(), 5, "{out}");
    }

    #[test]
    fn links_escaping_the_dump_root_are_dropped() {
        let sampled = set(&["Alpha"]);
        let out = rewrite_page(
            "en",
            &page("T", "<a href=\"../../Alpha\">x</a>"),
            "T",
            &sampled,
        );
        assert!(!out.contains("<a "), "{out}");
        assert!(out.contains('x'));
    }

    #[test]
    fn every_page_states_licence_and_original_url_as_plain_text() {
        let sampled = set(&["Zürich"]);
        for (lang, name) in [("de", "German"), ("fr", "French"), ("en", "English")] {
            let out = rewrite_page(lang, &page("Zürich", "<p>text</p>"), "Zürich", &sampled);
            let url = format!("https://{lang}.wikipedia.org/wiki/Z%C3%BCrich");
            assert!(out.contains("CC BY-SA 4.0"), "{out}");
            assert!(out.contains(name));
            let at = out
                .find(&url)
                .unwrap_or_else(|| panic!("no original URL in {out}"));
            assert!(!out[..at].ends_with("href=\""), "URL is a link: {out}");
            assert!(!out.contains(&format!("href=\"{url}")));
        }
    }

    #[test]
    fn attribution_ends_the_body_and_the_page_keeps_one_body() {
        let out = rewrite_page("en", &page("T", "<p>text</p>"), "T", &set(&[]));
        assert_eq!(out.matches("<body").count(), 1, "{out}");
        let footer = out.find("<footer class=\"attribution\">").expect(&out);
        assert!(out[..footer].contains("<p>text</p>"), "{out}");
        assert!(out[footer..].contains("</footer>\n</body></html>"), "{out}");
    }

    #[test]
    fn attribution_is_added_to_pages_without_a_body() {
        let out = rewrite_page("en", "<html><title>T</title></html>", "T", &set(&[]));
        assert!(out.contains("CC BY-SA 4.0"), "{out}");
    }

    #[test]
    fn sample_keeps_all_articles_below_target_and_reports_counts() {
        let dir = tempfile::tempdir().unwrap();
        let (dump, out) = (dir.path().join("dump"), dir.path().join("out"));
        write(
            &dump,
            "Alpha",
            &page("Alpha", "<a href=\"./Beta\">b</a><a href=\"./Nope\">n</a>"),
        );
        write(&dump, "Beta", &page("Beta", "<a href=\"./Alpha\">a</a>"));
        write(&dump, "Gamma", &page("Gamma", ""));
        // A language of 3,000 articles: target 6, minimum 3.
        let summary = sample_with_total("de", 3_000, &dump, &out, "index").unwrap();
        assert_eq!(
            summary,
            Summary {
                target: 6,
                available: 3,
                sampled: 3
            }
        );

        let index: SampleIndex =
            serde_json::from_slice(&fs::read(out.join("index.json")).unwrap()).unwrap();
        assert_eq!(
            (index.lang.as_str(), index.target, index.available),
            ("de", 6, 3)
        );
        let order: Vec<&str> = index.articles.iter().map(|a| a.title.as_str()).collect();
        let mut by_hash = vec!["Alpha", "Beta", "Gamma"];
        by_hash.sort_by_key(|t| Sha256::digest(t.as_bytes()));
        assert_eq!(order, by_hash);
        let alpha = index.articles.iter().find(|a| a.path == "Alpha").unwrap();
        assert_eq!(alpha.original_url, "https://de.wikipedia.org/wiki/Alpha");
        let served = fs::read_to_string(out.join("pages").join(&alpha.file)).unwrap();
        assert!(served.contains("<a href=\"/wiki/Beta\">b</a>"), "{served}");
        assert!(!served.contains("Nope\""), "{served}");
    }

    #[test]
    fn selection_keeps_exactly_the_target_when_there_are_more() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..10 {
            write(dir.path(), &format!("P{n}"), &page(&format!("P{n}"), ""));
        }
        let kept = select(scan(dir.path()).unwrap(), target_count(1000));
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn empty_dump_and_unknown_language_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (dump, out) = (dir.path().join("dump"), dir.path().join("out"));
        write(
            &dump,
            "Stub",
            "<meta http-equiv=\"refresh\" content=\"0;url=X\" />",
        );
        write(&dump, "logo.png", "png data");
        assert!(
            sample("en", &dump, &out, "index")
                .unwrap_err()
                .contains("no articles")
        );
        assert!(
            sample("es", &dump, &out, "index")
                .unwrap_err()
                .contains("unknown language")
        );
    }

    /// Dump with `n` articles `P0` to `P{n-1}` and the main entry `index`, which is HTML too.
    fn dump_with_main_entry(dir: &Path, n: usize) -> PathBuf {
        let dump = dir.join("dump");
        for i in 0..n {
            write(&dump, &format!("P{i}"), &page(&format!("P{i}"), ""));
        }
        write(&dump, "index", &page("Start", "<a href=\"./P0\">first</a>"));
        dump
    }

    #[test]
    fn minimum_is_one_per_mille_rounded_up() {
        assert_eq!(min_count(3_160_744), 3_161);
        assert_eq!(min_count(1_000), 1);
        assert_eq!(min_count(1_001), 2);
    }

    #[test]
    fn the_main_entry_is_never_an_article() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dump_with_main_entry(dir.path(), 4);
        let out = dir.path().join("out");
        // 2,000 articles: target 4, minimum 2. Without the skip, five would be available.
        let summary = sample_with_total("en", 2_000, &dump, &out, "index").unwrap();
        assert_eq!(
            summary,
            Summary {
                target: 4,
                available: 4,
                sampled: 4
            }
        );
        let index: SampleIndex =
            serde_json::from_slice(&fs::read(out.join("index.json")).unwrap()).unwrap();
        assert!(index.articles.iter().all(|a| a.path != "index"));
        assert!(index.articles.iter().all(|a| a.title != "Start"));
        for article in &index.articles {
            let served = fs::read_to_string(out.join("pages").join(&article.file)).unwrap();
            assert!(!served.contains("Start"), "{served}");
        }

        // A different entry name leaves `index` in the pool.
        let other = dir.path().join("other");
        let summary = sample_with_total("en", 2_000, &dump, &other, "Main_Page").unwrap();
        assert_eq!(summary.available, 5);
        assert_eq!(summary.sampled, 4);
    }

    #[test]
    fn a_main_entry_that_is_not_in_the_dump_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let dump = dir.path().join("dump");
        for i in 0..3 {
            write(&dump, &format!("P{i}"), &page(&format!("P{i}"), ""));
        }
        let summary = sample_with_total("en", 1_500, &dump, &dir.path().join("out"), "index");
        assert_eq!(summary.unwrap().available, 3);
    }

    #[test]
    fn a_shortfall_of_at_least_one_per_mille_keeps_every_article() {
        let dir = tempfile::tempdir().unwrap();
        // 6,000 articles: target 12, minimum 6. Six articles plus the main entry.
        let dump = dump_with_main_entry(dir.path(), 6);
        let out = dir.path().join("out");
        let summary = sample_with_total("en", 6_000, &dump, &out, "index").unwrap();
        assert_eq!(
            summary,
            Summary {
                target: 12,
                available: 6,
                sampled: 6
            }
        );
        let index: SampleIndex =
            serde_json::from_slice(&fs::read(out.join("index.json")).unwrap()).unwrap();
        assert_eq!(index.articles.len(), 6);
        assert_eq!(fs::read_dir(out.join("pages")).unwrap().count(), 6);
    }

    #[test]
    fn a_shortfall_below_one_per_mille_fails_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // 6,000 articles: minimum 6. Five articles plus the main entry; the main entry does not
        // count towards the minimum.
        let dump = dump_with_main_entry(dir.path(), 5);
        let out = dir.path().join("out");
        let err = sample_with_total("en", 6_000, &dump, &out, "index").unwrap_err();
        assert!(err.contains("below 0.1 %"), "{err}");
        assert!(err.contains("only 5 articles"), "{err}");
        assert!(!out.exists(), "nothing is written on failure");
    }
}
