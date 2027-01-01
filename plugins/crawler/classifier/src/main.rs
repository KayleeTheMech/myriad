//! The example classifier of `MYRIAD_CLASSIFIER` (D0117): labels a page that loads something a
//! uBlock Origin filter list would block. `MYRIAD_CLASSIFIER_LISTS` names the lists as
//! `label=file` entries, comma separated, such as `ads=easylist.txt,tracking=easyprivacy.txt`.
//!
//! Only what the HTML names is judged: what a page's scripts request at run time is not seen.

use std::io::{self, BufRead, Write};
use std::sync::LazyLock;

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use scraper::{Html, Selector};
use url::Url;

/// The elements that load something, with the attribute naming it and the lists' request type.
static RESOURCES: LazyLock<[(Selector, &str, &str); 4]> = LazyLock::new(|| {
    [
        ("script[src]", "src", "script"),
        ("img[src]", "src", "image"),
        ("iframe[src]", "src", "sub_frame"),
        ("link[rel~=stylesheet][href]", "href", "stylesheet"),
    ]
    .map(|(selector, attribute, kind)| {
        let selector = Selector::parse(selector).expect("fixed selector");
        (selector, attribute, kind)
    })
});

#[derive(serde::Deserialize)]
struct Page {
    url: String,
    html: String,
}

/// The labels whose list blocks a resource of the page.
fn labels<'a>(lists: &'a [(String, Engine)], page: &Page) -> Vec<&'a str> {
    let Ok(url) = Url::parse(&page.url) else {
        return Vec::new();
    };
    let document = Html::parse_document(&page.html);
    let requests: Vec<Request> = RESOURCES
        .iter()
        .flat_map(|(selector, attribute, kind)| {
            document
                .select(selector)
                .filter_map(|element| url.join(element.value().attr(attribute)?).ok())
                .filter_map(|target| Request::new(target.as_str(), url.as_str(), kind, "get").ok())
        })
        .collect();
    lists
        .iter()
        .filter(|(_, engine)| {
            requests
                .iter()
                .any(|request| engine.check_network_request(request).should_block())
        })
        .map(|(label, _)| label.as_str())
        .collect()
}

fn engine(rules: String) -> Engine {
    let mut set = FilterSet::new(false);
    set.add_filter_list(rules, ParseOptions::default());
    Engine::new_with_filter_set(set)
}

/// One engine per `label=file` entry.
fn load(entries: &str) -> Result<Vec<(String, Engine)>, String> {
    let lists = entries
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (label, file) = entry
                .split_once('=')
                .ok_or_else(|| format!("expected label=file, got {entry:?}"))?;
            let rules = std::fs::read_to_string(file).map_err(|err| format!("{file}: {err}"))?;
            Ok((label.to_owned(), engine(rules)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if lists.is_empty() {
        return Err("no lists".into());
    }
    Ok(lists)
}

fn main() -> Result<(), String> {
    let entries = std::env::var("MYRIAD_CLASSIFIER_LISTS").unwrap_or_default();
    let lists = load(&entries).map_err(|err| format!("MYRIAD_CLASSIFIER_LISTS: {err}"))?;
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|err| err.to_string())?;
        let page: Page = serde_json::from_str(&line).map_err(|err| err.to_string())?;
        let answer = serde_json::json!({ "labels": labels(&lists, &page) });
        writeln!(out, "{answer}")
            .and_then(|()| out.flush())
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_labelled_by_the_lists_that_block_what_it_loads() {
        let lists = [
            ("ads".to_owned(), engine("||ads.test^".to_owned())),
            ("tracking".to_owned(), engine("/pixel.gif".to_owned())),
        ];
        let labelled = |html: &str| {
            let page = Page {
                url: "https://news.test/a/".to_owned(),
                html: html.to_owned(),
            };
            labels(&lists, &page).join(",")
        };
        assert_eq!(
            labelled("<script src=\"https://ads.test/x.js\"></script>"),
            "ads"
        );
        assert_eq!(labelled("<img src=\"/pixel.gif\">"), "tracking");
        // A link is followed by a reader, not loaded by the page.
        assert_eq!(labelled("<a href=\"https://ads.test/\">ad</a>"), "");
    }
}
