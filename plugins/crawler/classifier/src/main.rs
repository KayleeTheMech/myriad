//! The example classifier of `MYRIAD_CLASSIFIER` (D0117): labels a page that loads something a
//! uBlock Origin filter list would block. Without `MYRIAD_CLASSIFIER_LISTS` it downloads and
//! caches lists a uBlock Origin installation starts with; the variable names local files instead,
//! as `label=file` entries, comma separated, such as `ads=easylist.txt,tracking=easyprivacy.txt`.
//!
//! Only what the HTML names is judged: what a page's scripts request at run time is not seen.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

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

/// The default lists as (label, cache file name, address).
const DEFAULT_LISTS: [(&str, &str, &str); 4] = [
    (
        "ads",
        "easylist.txt",
        "https://easylist.to/easylist/easylist.txt",
    ),
    (
        "tracking",
        "easyprivacy.txt",
        "https://easylist.to/easylist/easyprivacy.txt",
    ),
    // The minified file has the list's `!#include` parts built in.
    (
        "ads",
        "ublock-filters.txt",
        "https://ublockorigin.github.io/uAssets/filters/filters.min.txt",
    ),
    (
        "ads",
        "peter-lowe.txt",
        "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
    ),
];

/// A cached list older than this is downloaded again at the next start.
const MAX_AGE: Duration = Duration::from_secs(4 * 24 * 60 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LIST_BYTES: u64 = 16 * 1024 * 1024;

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

/// The (label, file) entries of `MYRIAD_CLASSIFIER_LISTS`.
fn named(entries: &str) -> Result<Vec<(String, PathBuf)>, String> {
    entries
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (label, file) = entry
                .split_once('=')
                .ok_or_else(|| format!("expected label=file, got {entry:?}"))?;
            Ok((label.to_owned(), PathBuf::from(file)))
        })
        .collect()
}

/// One engine per label, over all its lists, so an exception in one list counts for the others.
fn load(entries: &[(String, PathBuf)]) -> Result<Vec<(String, Engine)>, String> {
    let mut rules: BTreeMap<&str, String> = BTreeMap::new();
    for (label, file) in entries {
        let text = fs::read_to_string(file).map_err(|err| format!("{}: {err}", file.display()))?;
        let of_label = rules.entry(label).or_default();
        of_label.push_str(&text);
        of_label.push('\n');
    }
    if rules.is_empty() {
        return Err("no lists".into());
    }
    Ok(rules
        .into_iter()
        .map(|(label, rules)| (label.to_owned(), engine(rules)))
        .collect())
}

fn download(address: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|err| err.to_string())?;
    let response = client
        .get(address)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|err| err.to_string())?;
    let mut list = Vec::new();
    response
        .take(MAX_LIST_BYTES + 1)
        .read_to_end(&mut list)
        .map_err(|err| err.to_string())?;
    // A web page answered in place of the list must not replace the cached one.
    if list.len() as u64 > MAX_LIST_BYTES || list.is_empty() || list.starts_with(b"<") {
        return Err("not a filter list".into());
    }
    Ok(list)
}

/// Downloads the list to `file` unless the copy there is recent. If that fails, an older copy
/// is still used.
fn refresh(address: &str, file: &Path) -> Result<(), String> {
    let age = fs::metadata(file).and_then(|meta| meta.modified());
    if age.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MAX_AGE)) {
        return Ok(());
    }
    let partial = file.with_extension("part");
    let fetched = download(address).and_then(|list| {
        fs::write(&partial, list)
            .and_then(|()| fs::rename(&partial, file))
            .map_err(|err| err.to_string())
    });
    match fetched {
        Err(err) if file.exists() => {
            eprintln!("{address}: {err}; using the cached copy");
            Ok(())
        }
        other => other.map_err(|err| format!("{address}: {err}")),
    }
}

/// `MYRIAD_CLASSIFIER_CACHE_DIR`, else the user's cache directory.
fn cache_dir() -> Result<PathBuf, String> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    var("MYRIAD_CLASSIFIER_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(var("XDG_CACHE_HOME")?).join("myriad-classifier")))
        .or_else(|| Some(PathBuf::from(var("HOME")?).join(".cache/myriad-classifier")))
        .ok_or_else(|| "set MYRIAD_CLASSIFIER_CACHE_DIR: there is no home directory".into())
}

/// The default lists, downloaded into the cache directory.
fn default_lists() -> Result<Vec<(String, PathBuf)>, String> {
    let dir = cache_dir()?;
    fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    DEFAULT_LISTS
        .iter()
        .map(|(label, name, address)| {
            let file = dir.join(name);
            refresh(address, &file)?;
            Ok(((*label).to_owned(), file))
        })
        .collect()
}

fn main() -> Result<(), String> {
    let entries = std::env::var("MYRIAD_CLASSIFIER_LISTS").unwrap_or_default();
    let entries = if entries.trim().is_empty() {
        default_lists()?
    } else {
        named(&entries).map_err(|err| format!("MYRIAD_CLASSIFIER_LISTS: {err}"))?
    };
    let lists = load(&entries)?;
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
    use std::net::TcpListener;

    use super::*;

    /// Answers one request with `body`, then stops listening.
    fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/list.txt", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            )
            .unwrap();
        });
        address
    }

    #[test]
    fn a_list_is_downloaded_once_and_a_stale_copy_outlives_a_failed_download() {
        let dir = std::env::temp_dir().join(format!("myriad-classifier-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("list.txt");
        let address = serve_once("||ads.test^");
        refresh(&address, &file).unwrap();
        // Recent, so the server, gone by now, is not asked.
        refresh(&address, &file).unwrap();
        // Stale, and what answers is a web page: the copy stays.
        let stale = std::time::SystemTime::now() - MAX_AGE * 2;
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(stale)
            .unwrap();
        refresh(&serve_once("<html>sign in</html>"), &file).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "||ads.test^");
        assert!(refresh(&serve_once("<html>"), &dir.join("other.txt")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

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
