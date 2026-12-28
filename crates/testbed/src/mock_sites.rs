//! Web servers of the testbed: one process serves several virtual hosts, selected by the `Host`
//! header, so all mock sites can share one container.
//!
//! Two kinds of host: generated ones (`generate`: newspapers, blog, mixed and slop hosts, pure
//! functions of seed, host and page number) and the three Wikipedia hosts, served from the output
//! of `wiki-sample`. `/manifest.json` of every host is the ground truth for tests and taggers;
//! `/requests.json` lists the requests the host has served, for tests of crawlers.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Request as HttpRequest, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::generate::{self, Kind, Site, Slop};
use crate::wiki_sample::{self, ARTICLE_PREFIX, SampleIndex};

pub const DEFAULT_HOSTS: &str = "blog.test=1200,news-a.test=4400,news-b.test=4400,\
    mixed-a.test=1200,mixed-b.test=1200,slop-a.test=1200,slop-b.test=1200";

/// Articles per page of a Wikipedia host's article listing.
pub const LISTING_PAGE: usize = 500;

/// Host name (lowercase, without port) to page count.
pub type Hosts = BTreeMap<String, u32>;

/// One line of `/manifest.json`: ground truth for a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// The URL a crawler fetches; it uses the request's `Host` header verbatim (including any
    /// port).
    pub url: String,
    pub canonical_id: String,
    pub host: String,
    pub language: String,
    /// Whether the page, as a crawler is served it, is slop.
    pub slop: bool,
    /// Expected bias labels of this article; empty if it touches no stance.
    pub bias: Vec<String>,
    pub title: String,
    /// For a clean twin on `blog.test`: the URL of the mixed-host page it copies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twin_of: Option<String>,
}

/// One line of `/requests.json`: a request served to a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRecord {
    /// Lowercase host name without port.
    pub host: String,
    /// Path plus query, as sent.
    pub path: String,
    pub user_agent: Option<String>,
    /// Remote IP address, so several crawlers on one host can be told apart (D0011); `None`
    /// when the server runs without connect info.
    #[serde(default)]
    pub client_ip: Option<String>,
}

struct GeneratedHost {
    /// The host's own pages.
    count: u32,
    /// The other slop hosts, for link farms.
    peers: Vec<(String, u32)>,
    /// Copies of the mixed hosts' clean pages; only on the public host, and only when the mixed
    /// hosts are served by the same `Web`.
    twins: Vec<generate::Twin>,
}

struct Wiki {
    lang: String,
    dir: PathBuf,
    index: SampleIndex,
    /// ZIM path to position in `index.articles`.
    by_path: HashMap<String, usize>,
}

pub struct Web {
    seed: u64,
    hosts: BTreeMap<String, GeneratedHost>,
    /// By host name, e.g. `de.wikipedia.test`.
    wikipedia: BTreeMap<String, Wiki>,
    /// Requests served so far, by host name, in arrival order.
    requests: Mutex<HashMap<String, Vec<RequestRecord>>>,
    /// `/mutable/{n}` pages a test changed (`Some` text) or took away (`None`), by host and
    /// number; the others serve their first version.
    mutable: Mutex<HashMap<(String, u32), Option<String>>>,
}

/// The parts of a request that decide what is served.
struct Request {
    /// Lowercase host name without port.
    name: String,
    /// `":29900"` or empty.
    port: String,
    /// The `Host` header as sent.
    authority: String,
    browser: bool,
}

impl Request {
    fn new(headers: &HeaderMap) -> Option<Request> {
        let authority = headers.get(header::HOST)?.to_str().ok()?.to_owned();
        let name = authority.split(':').next()?.to_ascii_lowercase();
        let port = authority[authority.find(':').unwrap_or(authority.len())..].to_owned();
        let browser = headers
            .get(header::USER_AGENT)
            .and_then(|ua| ua.to_str().ok())
            .is_some_and(|ua| ua.starts_with("Mozilla/"));
        Some(Request {
            name,
            port,
            authority,
            browser,
        })
    }
}

impl Web {
    pub fn new(hosts: Hosts, seed: u64) -> Web {
        let of_kind = |kind| -> Vec<(String, u32)> {
            hosts
                .iter()
                .filter(|(host, _)| Kind::of(host) == kind)
                .map(|(host, &count)| (host.clone(), count))
                .collect()
        };
        let (slop_hosts, mixed_hosts) = (of_kind(Kind::Slop), of_kind(Kind::Mixed));
        let hosts = hosts
            .iter()
            .map(|(host, &count)| {
                let peers = slop_hosts
                    .iter()
                    .filter(|(h, _)| h != host)
                    .cloned()
                    .collect();
                let twins = if host == generate::PUBLIC_HOST {
                    generate::twins(seed, &mixed_hosts)
                } else {
                    Vec::new()
                };
                (
                    host.clone(),
                    GeneratedHost {
                        count,
                        peers,
                        twins,
                    },
                )
            })
            .collect();
        Web {
            seed,
            hosts,
            wikipedia: BTreeMap::new(),
            requests: Mutex::new(HashMap::new()),
            mutable: Mutex::new(HashMap::new()),
        }
    }

    fn serves(&self, name: &str) -> bool {
        self.hosts.contains_key(name) || self.wikipedia.contains_key(name)
    }

    /// Notes a request to a served host; requests to other hosts are not kept.
    fn record(&self, headers: &HeaderMap, path: String, client_ip: Option<String>) {
        let Some(request) = Request::new(headers).filter(|r| self.serves(&r.name)) else {
            return;
        };
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|ua| ua.to_str().ok())
            .map(str::to_owned);
        let record = RequestRecord {
            host: request.name.clone(),
            path,
            user_agent,
            client_ip,
        };
        self.requests
            .lock()
            .unwrap()
            .entry(request.name)
            .or_default()
            .push(record);
    }

    /// Serves `<lang>.wikipedia.test` for every language that has `<dir>/<lang>/index.json`.
    pub fn with_wikipedia(mut self, dir: &FsPath) -> Result<Web, String> {
        for lang in wiki_sample::LANGS {
            let lang_dir = dir.join(lang);
            let index_file = lang_dir.join("index.json");
            if !index_file.is_file() {
                continue;
            }
            let json = std::fs::read(&index_file)
                .map_err(|err| format!("reading {}: {err}", index_file.display()))?;
            let index: SampleIndex = serde_json::from_slice(&json)
                .map_err(|err| format!("parsing {}: {err}", index_file.display()))?;
            let by_path = index
                .articles
                .iter()
                .enumerate()
                .map(|(position, article)| (article.path.clone(), position))
                .collect();
            let wiki = Wiki {
                lang: lang.to_owned(),
                dir: lang_dir,
                index,
                by_path,
            };
            self.wikipedia
                .insert(format!("{lang}.wikipedia.test"), wiki);
        }
        if self.wikipedia.is_empty() {
            return Err(format!("no <lang>/index.json below {}", dir.display()));
        }
        Ok(self)
    }

    /// `MYRIAD_MOCK_HOSTS` (default [`DEFAULT_HOSTS`], may be empty), `MYRIAD_MOCK_SEED` (default
    /// [`generate::DEFAULT_SEED`]) and `MYRIAD_WIKIPEDIA_DIR` (unset or empty: no Wikipedia hosts).
    pub fn from_env() -> Result<Web, String> {
        let hosts = parse_hosts(
            &std::env::var("MYRIAD_MOCK_HOSTS").unwrap_or_else(|_| DEFAULT_HOSTS.to_owned()),
        )?;
        let seed = match std::env::var("MYRIAD_MOCK_SEED") {
            Ok(seed) => seed
                .trim()
                .parse()
                .map_err(|_| format!("MYRIAD_MOCK_SEED must be an integer, got {seed:?}"))?,
            Err(_) => generate::DEFAULT_SEED,
        };
        let mut web = Web::new(hosts, seed);
        if let Some(dir) = std::env::var("MYRIAD_WIKIPEDIA_DIR")
            .ok()
            .filter(|dir| !dir.is_empty())
        {
            web = web.with_wikipedia(FsPath::new(&dir))?;
        }
        if web.hosts.is_empty() && web.wikipedia.is_empty() {
            return Err("no hosts configured".to_owned());
        }
        Ok(web)
    }

    /// Names of all served hosts.
    pub fn host_names(&self) -> Vec<&str> {
        self.hosts
            .keys()
            .chain(self.wikipedia.keys())
            .map(String::as_str)
            .collect()
    }

    fn site<'a>(&'a self, request: &'a Request) -> Option<Site<'a>> {
        let host = self.hosts.get(&request.name)?;
        Some(Site {
            seed: self.seed,
            host: &request.name,
            count: host.count,
            port: &request.port,
            peers: &host.peers,
            twins: &host.twins,
        })
    }

    fn wiki(&self, request: &Request) -> Option<&Wiki> {
        self.wikipedia.get(&request.name)
    }

    /// Ground truth of one host; `None` for unknown hosts, `Err` if a URL has no canonical id.
    pub fn manifest(
        &self,
        name: &str,
        authority: &str,
    ) -> Option<Result<Vec<ManifestEntry>, String>> {
        let request = Request {
            name: name.to_owned(),
            port: authority[authority.find(':').unwrap_or(authority.len())..].to_owned(),
            authority: authority.to_owned(),
            browser: false,
        };
        let entry = |url: String, slop: bool, bias: Vec<&str>, title: String, language: &str| {
            let canonical_id =
                common::canonical_page_id(&url).map_err(|err| format!("{url}: {err}"))?;
            Ok(ManifestEntry {
                url,
                canonical_id,
                host: request.name.clone(),
                language: language.to_owned(),
                slop,
                bias: bias.into_iter().map(str::to_owned).collect(),
                title,
                twin_of: None,
            })
        };
        if let Some(site) = self.site(&request) {
            return Some(
                (0..site.total())
                    .map(|number| {
                        let url = format!("http://{authority}{}", generate::page_path(number));
                        let slop = generate::slop_kind(&site, number).is_some();
                        let mut entry = entry(
                            url,
                            slop,
                            generate::bias_labels(&site, number),
                            generate::page_title(&site, number),
                            generate::LANGUAGE,
                        )?;
                        if let Some((original, number)) = site.original(number) {
                            entry.twin_of = Some(format!(
                                "http://{}{}{}",
                                original.host,
                                request.port,
                                generate::page_path(number)
                            ));
                        }
                        Ok(entry)
                    })
                    .collect(),
            );
        }
        let wiki = self.wiki(&request)?;
        Some(
            wiki.index
                .articles
                .iter()
                .map(|article| {
                    let url = format!(
                        "http://{authority}{ARTICLE_PREFIX}{}",
                        wiki_sample::encode_path(&article.path)
                    );
                    entry(url, false, Vec::new(), article.title.clone(), &wiki.lang)
                })
                .collect(),
        )
    }
}

/// Hosts from a list like `blog.test=1200,news-a.test=1500`; empty is allowed, for servers that
/// only serve Wikipedia.
pub fn parse_hosts(spec: &str) -> Result<Hosts, String> {
    let mut hosts = Hosts::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (host, pages) = entry
            .split_once('=')
            .ok_or_else(|| format!("expected host=pages, got {entry:?}"))?;
        let host = host.trim().to_ascii_lowercase();
        let pages: u32 = pages
            .trim()
            .parse()
            .map_err(|_| format!("invalid page count in {entry:?}"))?;
        if host.is_empty() || pages == 0 {
            return Err(format!("{entry:?}: need a host name and at least 1 page"));
        }
        if hosts.insert(host, pages).is_some() {
            return Err(format!("duplicate host in {entry:?}"));
        }
    }
    Ok(hosts)
}

pub fn app(web: Web) -> Router {
    let web = Arc::new(web);
    Router::new()
        .route("/", get(index))
        .route("/page/{number}", get(page_route))
        .route("/trap/{depth}/{branch}", get(trap_route))
        .route("/wiki/{*path}", get(wiki_route))
        .route("/articles/{number}", get(listing_route))
        .route("/robots.txt", get(robots))
        .route("/manifest.json", get(manifest))
        .route("/requests.json", get(requests))
        .route(generate::PDF_PATH, get(report_pdf))
        .route(generate::FROM_PUBLIC_PATH, get(from_public))
        .route(generate::ONLY_FROM_INTRANET_PATH, get(only_from_intranet))
        .route(
            "/mutable/{number}",
            get(mutable_page).put(change_mutable).delete(remove_mutable),
        )
        .layer(middleware::from_fn_with_state(Arc::clone(&web), record))
        .with_state(web)
}

/// Keeps every request except the two test interfaces, 404s included.
async fn record(State(web): State<Arc<Web>>, request: HttpRequest, next: Next) -> Response {
    let uri = request.uri();
    if !matches!(uri.path(), "/manifest.json" | "/requests.json") {
        let path = uri.path_and_query().map_or("/", |pq| pq.as_str());
        let client_ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| addr.ip().to_string());
        web.record(request.headers(), path.to_owned(), client_ip);
    }
    next.run(request).await
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

async fn index(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    if let Some(site) = web.site(&request) {
        return Html(generate::index_html(&site)).into_response();
    }
    match web.wiki(&request) {
        Some(wiki) => Html(wiki_home(wiki)).into_response(),
        None => not_found(),
    }
}

async fn page_route(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(number): Path<String>,
) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    let Some(site) = web.site(&request) else {
        return not_found();
    };
    match number.parse::<u32>() {
        Ok(number) if number < site.total() => {
            let html = generate::page_html(&site, number, request.browser);
            let mut response = Html(html).into_response();
            if generate::slop_kind(&site, number) == Some(Slop::Cloaked) {
                response
                    .headers_mut()
                    .insert(header::VARY, header::HeaderValue::from_static("User-Agent"));
            }
            response
        }
        _ => not_found(),
    }
}

/// Endless on slop hosts, 404 elsewhere.
async fn trap_route(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path((depth, branch)): Path<(String, String)>,
) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    let Some(site) = web
        .site(&request)
        .filter(|s| Kind::of(s.host) == Kind::Slop)
    else {
        return not_found();
    };
    match (depth.parse::<u32>(), branch.parse::<u32>()) {
        (Ok(depth), Ok(branch)) => Html(generate::trap_html(&site, depth, branch)).into_response(),
        _ => not_found(),
    }
}

async fn wiki_route(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    let Some(wiki) = web.wiki(&request) else {
        return not_found();
    };
    let Some(&position) = wiki.by_path.get(&path) else {
        return not_found();
    };
    // The file name comes from the sampler's index, never from the request. A blocking read of a
    // small local file is fine for a test server.
    let file = wiki
        .dir
        .join("pages")
        .join(&wiki.index.articles[position].file);
    match std::fs::read_to_string(file) {
        Ok(html) => Html(html).into_response(),
        Err(err) => {
            tracing::error!(%err, "reading sampled page");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn listing_route(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(number): Path<usize>,
) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    let Some(wiki) = web.wiki(&request) else {
        return not_found();
    };
    let articles = &wiki.index.articles;
    let start = number.saturating_mul(LISTING_PAGE);
    if start >= articles.len() {
        return not_found();
    }
    let mut html = format!(
        "<!doctype html>\n<html lang=\"{}\">\n<head><meta charset=\"utf-8\"><title>Articles {number}</title></head>\n<body>\n<ul>\n",
        wiki.lang
    );
    for article in &articles[start..articles.len().min(start + LISTING_PAGE)] {
        let href = format!(
            "{ARTICLE_PREFIX}{}",
            wiki_sample::encode_path(&article.path)
        );
        html.push_str(&format!(
            "<li><a href=\"{href}\">{}</a></li>\n",
            escape(&article.title)
        ));
    }
    html.push_str("</ul>\n</body>\n</html>\n");
    Html(html).into_response()
}

/// Entry page of a Wikipedia host: links to the article listings, which link to every article.
fn wiki_home(wiki: &Wiki) -> String {
    let listings = wiki.index.articles.len().div_ceil(LISTING_PAGE);
    let mut html = format!(
        "<!doctype html>\n<html lang=\"{0}\">\n<head><meta charset=\"utf-8\"><title>{0}.wikipedia.test</title></head>\n<body>\n<ul>\n",
        wiki.lang
    );
    for number in 0..listings {
        html.push_str(&format!(
            "<li><a href=\"/articles/{number}\">Articles {number}</a></li>\n"
        ));
    }
    html.push_str("</ul>\n</body>\n</html>\n");
    html
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn robots(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    match Request::new(&headers) {
        Some(request) if web.site(&request).is_some() || web.wiki(&request).is_some() => {
            "User-agent: *\nAllow: /\n".into_response()
        }
        _ => not_found(),
    }
}

async fn manifest(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    let Some(request) = Request::new(&headers) else {
        return not_found();
    };
    match web.manifest(&request.name, &request.authority) {
        Some(Ok(entries)) => Json(entries).into_response(),
        Some(Err(err)) => {
            tracing::error!(%err, "building manifest");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        None => not_found(),
    }
}

/// The report PDF on every generated host, 404 on the others.
async fn report_pdf(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    match Request::new(&headers) {
        Some(request) if web.site(&request).is_some() => (
            [(header::CONTENT_TYPE, "application/pdf")],
            generate::report_pdf(),
        )
            .into_response(),
        _ => not_found(),
    }
}

/// 200 on the intranet host, 404 elsewhere.
async fn from_public(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    marker(
        &web,
        &headers,
        generate::INTRANET_HOST,
        "Reached from the public site",
    )
}

/// 200 on the public host, 404 elsewhere.
async fn only_from_intranet(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    marker(
        &web,
        &headers,
        generate::PUBLIC_HOST,
        "Reached from the intranet",
    )
}

fn marker(web: &Web, headers: &HeaderMap, host: &str, title: &str) -> Response {
    match Request::new(headers) {
        Some(request) if request.name == host && web.site(&request).is_some() => {
            Html(generate::marker_html(title)).into_response()
        }
        _ => not_found(),
    }
}

/// The served host a `/mutable/{n}` request names, and the page's key.
fn mutable_key(web: &Web, headers: &HeaderMap, number: u32) -> Option<(String, u32)> {
    let request = Request::new(headers).filter(|r| web.serves(&r.name))?;
    Some((request.name, number))
}

/// A page tests change or take away while a crawler revisits it (D0028): its first
/// version until `PUT` gives it a text, 404 after `DELETE`. No validators, so every revisit
/// fetches it in full.
async fn mutable_page(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(number): Path<u32>,
) -> Response {
    let Some(key) = mutable_key(&web, &headers, number) else {
        return not_found();
    };
    let text = match web.mutable.lock().unwrap().get(&key) {
        Some(None) => return not_found(),
        Some(Some(text)) => text.clone(),
        None => format!("Mutable page {number}, first version."),
    };
    Html(format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Mutable page {number}</title></head>\n<body><p>{}</p></body>\n</html>\n",
        escape(&text)
    ))
    .into_response()
}

async fn change_mutable(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(number): Path<u32>,
    text: String,
) -> Response {
    let Some(key) = mutable_key(&web, &headers, number) else {
        return not_found();
    };
    web.mutable.lock().unwrap().insert(key, Some(text));
    StatusCode::NO_CONTENT.into_response()
}

async fn remove_mutable(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Path(number): Path<u32>,
) -> Response {
    let Some(key) = mutable_key(&web, &headers, number) else {
        return not_found();
    };
    web.mutable.lock().unwrap().insert(key, None);
    StatusCode::NO_CONTENT.into_response()
}

async fn requests(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    let Some(request) = Request::new(&headers).filter(|r| web.serves(&r.name)) else {
        return not_found();
    };
    let records = web.requests.lock().unwrap();
    Json(records.get(&request.name).cloned().unwrap_or_default()).into_response()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashSet, VecDeque};

    use super::*;

    const SEED: u64 = generate::DEFAULT_SEED;

    fn site<'a>(host: &'a str, count: u32, peers: &'a [(String, u32)]) -> Site<'a> {
        Site {
            seed: SEED,
            host,
            count,
            port: "",
            peers,
            twins: &[],
        }
    }

    #[test]
    fn same_host_and_page_give_identical_html() {
        let (a, b) = (site("blog.test", 1200, &[]), site("news-a.test", 1200, &[]));
        assert_eq!(
            generate::page_html(&a, 42, false),
            generate::page_html(&a, 42, false)
        );
        assert_ne!(
            generate::page_html(&a, 42, false),
            generate::page_html(&a, 43, false)
        );
        assert_ne!(
            generate::page_html(&a, 42, false),
            generate::page_html(&b, 42, false)
        );
    }

    #[test]
    fn pages_link_to_three_to_five_distinct_other_pages() {
        let blog = site("blog.test", 1200, &[]);
        for number in 0..1200 {
            let links = generate::page_links(&blog, number, None);
            assert!((3..=5).contains(&links.len()), "page {number}: {links:?}");
            assert!(links.iter().all(|&l| l < 1200 && l != number));
            assert_eq!(links.iter().collect::<HashSet<_>>().len(), links.len());
        }
    }

    #[test]
    fn every_page_is_reachable_from_the_index_on_every_kind_of_host() {
        for host in ["blog.test", "news-a.test", "mixed-a.test", "slop-a.test"] {
            for count in [1, 2, 3, 7, 1500] {
                let site = site(host, count, &[]);
                let mut seen: HashSet<u32> = generate::index_links(count).into_iter().collect();
                let mut queue: VecDeque<u32> = seen.iter().copied().collect();
                while let Some(number) = queue.pop_front() {
                    let slop = generate::slop_kind(&site, number);
                    for link in generate::page_links(&site, number, slop) {
                        if seen.insert(link) {
                            queue.push_back(link);
                        }
                    }
                }
                assert_eq!(seen.len(), count as usize, "{host} with {count} pages");
            }
        }
    }

    #[test]
    fn parses_host_list() {
        let hosts = parse_hosts(" Blog.test=1200, news-a.test=1500 ,").unwrap();
        assert_eq!(hosts["blog.test"], 1200);
        assert_eq!(hosts["news-a.test"], 1500);
        assert_eq!(parse_hosts(DEFAULT_HOSTS).unwrap().len(), 7);
        assert!(parse_hosts("").unwrap().is_empty());
        for invalid in ["blog", "blog=x", "blog=0", "=5", "a=1,a=2"] {
            assert!(parse_hosts(invalid).is_err(), "{invalid:?}");
        }
    }

    async fn spawn() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let web = Web::new(
            parse_hosts("blog.test=1200,news-a.test=1500").unwrap(),
            SEED,
        );
        let app = app(web);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn get(base: &str, host: &str, path: &str) -> reqwest::Response {
        reqwest::Client::new()
            .get(format!("{base}{path}"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_mutable_page_changes_and_disappears_on_demand_per_host() {
        let base = spawn().await;
        let text = |response: reqwest::Response| async move { response.text().await.unwrap() };
        let first = text(get(&base, "blog.test:29900", "/mutable/1").await).await;
        assert!(first.contains("Mutable page 1, first version."), "{first}");
        let client = reqwest::Client::new();
        let control = |method: reqwest::Method, host: &str, body: &str| {
            client
                .request(method, format!("{base}/mutable/1"))
                .header(header::HOST, host)
                .body(body.to_owned())
                .send()
        };
        let changed = control(reqwest::Method::PUT, "blog.test:29900", "second <version>")
            .await
            .unwrap();
        assert_eq!(changed.status(), 204);
        let second = text(get(&base, "blog.test", "/mutable/1").await).await;
        assert!(second.contains("second &lt;version&gt;"), "{second}");
        // Another host's page of the same number is untouched; an unserved host has none.
        let other = text(get(&base, "news-a.test", "/mutable/1").await).await;
        assert!(other.contains("first version"), "{other}");
        let unknown = control(reqwest::Method::PUT, "unknown.test", "x")
            .await
            .unwrap();
        assert_eq!(unknown.status(), 404);
        let removed = control(reqwest::Method::DELETE, "blog.test", "")
            .await
            .unwrap();
        assert_eq!(removed.status(), 204);
        assert_eq!(get(&base, "blog.test", "/mutable/1").await.status(), 404);
    }

    #[tokio::test]
    async fn routes_by_host_header() {
        let base = spawn().await;
        for (host, name, count) in [
            ("blog.test", "blog.test", 1200),
            ("NEWS-A.test:29900", "news-a.test", 1500),
        ] {
            let response = get(&base, host, "/page/7").await;
            assert_eq!(response.status(), 200);
            let site = site(name, count, &[]);
            assert_eq!(
                response.text().await.unwrap(),
                generate::page_html(&site, 7, false)
            );
        }
        let index = get(&base, "blog.test", "/").await.text().await.unwrap();
        assert!(index.contains("<a href=\"/page/0\">"));
        let robots = get(&base, "blog.test", "/robots.txt").await;
        assert_eq!(robots.status(), 200);
        assert_eq!(robots.text().await.unwrap(), "User-agent: *\nAllow: /\n");
    }

    #[tokio::test]
    async fn every_generated_host_serves_the_report_pdf_and_links_to_none() {
        let base = spawn().await;
        let response = get(&base, "news-a.test:29900", generate::PDF_PATH).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/pdf");
        let pdf = response.bytes().await.unwrap();
        assert_eq!(pdf, generate::report_pdf());
        let text = String::from_utf8(pdf.to_vec()).unwrap();
        assert!(text.starts_with("%PDF-1.4\n") && text.ends_with("%%EOF\n"));
        // The table the file points to is where it is, and the text holds the search token.
        let startxref: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(text[startxref..].starts_with("xref\n"));
        assert!(text.contains(generate::PDF_WORD));
        assert_eq!(
            get(&base, "unknown.test", generate::PDF_PATH)
                .await
                .status(),
            404
        );
        let index = get(&base, "blog.test", "/").await.text().await.unwrap();
        assert!(!index.contains(generate::PDF_PATH));
    }

    #[tokio::test]
    async fn unknown_hosts_and_pages_are_not_found() {
        let base = spawn().await;
        for (host, path) in [
            ("unknown.test", "/"),
            ("unknown.test", "/page/0"),
            ("unknown.test", "/robots.txt"),
            ("unknown.test", "/manifest.json"),
            ("blog.test", "/page/1200"),
            ("blog.test", "/page/abc"),
            ("blog.test", "/nope"),
            ("blog.test", "/trap/0/0"),
            ("blog.test", "/wiki/Anything"),
            ("blog.test", "/articles/0"),
        ] {
            assert_eq!(get(&base, host, path).await.status(), 404, "{host}{path}");
        }
        assert_eq!(get(&base, "news-a.test", "/page/1499").await.status(), 200);
    }

    #[tokio::test]
    async fn manifest_lists_every_page_with_ground_truth() {
        let base = spawn().await;
        let manifest: Vec<ManifestEntry> = get(&base, "news-a.test:29900", "/manifest.json")
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(manifest.len(), 1500);
        let entry = &manifest[3];
        assert_eq!(entry.url, "http://news-a.test:29900/page/3");
        assert_eq!(entry.canonical_id, "news-a.test:29900/page/3");
        assert_eq!(entry.host, "news-a.test");
        assert_eq!(entry.language, "en");
        assert!(!entry.slop);
        assert_eq!(
            entry.bias,
            generate::bias_labels(&site("news-a.test", 1500, &[]), 3)
        );
        assert_eq!(
            entry.title,
            generate::page_title(&site("news-a.test", 1500, &[]), 3)
        );
    }

    #[test]
    fn empty_host_list_needs_wikipedia() {
        assert!(
            Web::new(Hosts::new(), SEED)
                .with_wikipedia(FsPath::new("/nonexistent"))
                .is_err()
        );
    }
}
