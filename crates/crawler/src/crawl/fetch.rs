//! One request without redirects: the address check, the per-host interval, both time limits
//! and the bandwidth limit.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderMap, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
    LOCATION,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

use common::FetchErrors;

use super::activity::InFlight;
use super::urls::crawlable;
use super::{Config, Crawler, KIB};
use crate::extract;
use crate::net::{self, Scope};

/// One response; `body` is empty unless the caller asked for it.
pub(super) struct Fetched {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) location: Option<Url>,
    pub(super) body: Vec<u8>,
    /// Held for a PDF whose body was read, until the page is indexed or skipped.
    pub(super) pdf_slot: Option<OwnedSemaphorePermit>,
}

/// Bytes of a validator kept; a longer one is not stored, so a page cannot fill the index's
/// page record with it.
const MAX_VALIDATOR_BYTES: usize = 512;

/// A response's `ETag` and `Last-Modified`, stored with the page and sent back on its revisit
/// as `If-None-Match` and `If-Modified-Since` (D0028).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Validators {
    pub(super) etag: Option<String>,
    pub(super) last_modified: Option<String>,
}

impl Validators {
    pub(super) fn of(headers: &HeaderMap) -> Self {
        let value = |name| {
            let value = headers.get(name)?.to_str().ok()?;
            (value.len() <= MAX_VALIDATOR_BYTES).then(|| value.to_owned())
        };
        Self {
            etag: value(ETAG),
            last_modified: value(LAST_MODIFIED),
        }
    }
}

#[derive(Debug)]
pub(super) enum FetchError {
    /// The address check of the scope (D0002, D0019) refused the host.
    Refused(net::Refused),
    /// Not requested: the crawl preferences or a block filter refused the URL.
    Skipped(&'static str),
    Failed(Failure, String),
}

/// Why a request failed, as `/status` counts it in `FetchErrors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    Timeout,
    Connect,
    Tls,
    TooLarge,
    Other,
}

impl Failure {
    pub(super) fn counter(self, errors: &mut FetchErrors) -> &mut u32 {
        match self {
            Self::Timeout => &mut errors.timeout,
            Self::Connect => &mut errors.connect,
            Self::Tls => &mut errors.tls,
            Self::TooLarge => &mut errors.too_large,
            Self::Other => &mut errors.other,
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refused) => write!(f, "refused: {refused}"),
            Self::Skipped(reason) => f.write_str(reason),
            Self::Failed(_, reason) => f.write_str(reason),
        }
    }
}

impl FetchError {
    fn from_reqwest(err: reqwest::Error) -> Self {
        let reason = net::refusal(&err);
        let failure = failure(&err);
        let message = error_chain(&err.without_url());
        match reason {
            Some(_) => Self::Refused(net::Refused { reason, message }),
            None => Self::Failed(failure, message),
        }
    }
}

/// A failed connection is a TLS failure when the handshake failed: rustls reports that, a
/// certificate it cannot verify included, as an `InvalidData` I/O error, which a refused or
/// reset TCP connection never is.
fn failure(err: &reqwest::Error) -> Failure {
    if err.is_timeout() {
        return Failure::Timeout;
    }
    if !err.is_connect() {
        return Failure::Other;
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(err) = source {
        source = match err.downcast_ref::<std::io::Error>() {
            Some(io) if io.kind() == std::io::ErrorKind::InvalidData => return Failure::Tls,
            // An I/O error's `source` skips the error it wraps, which may be the handshake's.
            Some(io) => io.get_ref().map(|inner| inner as _),
            None => err.source(),
        };
    }
    Failure::Connect
}

impl Crawler {
    /// One request after the address check and the host's politeness wait, no redirects. If
    /// `wants_body` accepts the response, its body is read through the bandwidth limit, up to
    /// `max_bytes`. Both time limits run from the request to the last body byte. A crawl task's
    /// bytes and failed requests, robots.txt included, count in the scope's `/status`.
    pub(super) async fn fetch(
        &self,
        url: &Url,
        scope: Scope,
        max_bytes: usize,
        wants_body: fn(&reqwest::Response) -> bool,
        task: &InFlight<'_>,
    ) -> Result<Fetched, FetchError> {
        let none = Validators::default();
        self.fetch_if(url, scope, max_bytes, wants_body, task, &none)
            .await
    }

    /// [`Crawler::fetch`] as a conditional request with `validators`, for a revisit.
    pub(super) async fn fetch_if(
        &self,
        url: &Url,
        scope: Scope,
        max_bytes: usize,
        wants_body: fn(&reqwest::Response) -> bool,
        task: &InFlight<'_>,
        validators: &Validators,
    ) -> Result<Fetched, FetchError> {
        let fetched = self
            .request(url, scope, max_bytes, wants_body, task, validators)
            .await;
        if let Err(FetchError::Failed(failure, _)) = &fetched
            && task.crawl
        {
            self.count_error(scope, |errors| failure.counter(errors));
        }
        fetched
    }

    async fn request(
        &self,
        url: &Url,
        scope: Scope,
        max_bytes: usize,
        wants_body: fn(&reqwest::Response) -> bool,
        task: &InFlight<'_>,
        validators: &Validators,
    ) -> Result<Fetched, FetchError> {
        self.check_url(url, scope).map_err(FetchError::Refused)?;
        // Callers check pages earlier; this catches robots.txt and its redirect hops.
        if !self.preferred(url) {
            return Err(FetchError::Skipped(
                "domain refused by the crawl preferences",
            ));
        }
        if scope == Scope::Public && !task.past_blocks && self.blocked(url).is_some() {
            return Err(FetchError::Skipped("refused by a block filter"));
        }
        let interval = self.host_interval(url, scope);
        if !interval.is_zero() {
            let host = url.host_str().unwrap_or_default();
            let at = self.hosts.lock().unwrap().reserve(host, interval);
            task.waiting(tokio::time::sleep_until(at.into())).await;
        }
        let client = match scope {
            Scope::Public => &self.public,
            Scope::Private => &self.private,
        };
        let mut limits = TimeLimits::start(&self.config);
        task.enter();
        self.activity.touch();
        let mut request = client.get(url.clone());
        if let Some(etag) = &validators.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        if let Some(date) = &validators.last_modified {
            request = request.header(IF_MODIFIED_SINCE, date);
        }
        let mut response = limits.server(request.send()).await?;
        self.activity.touch();
        let status = response.status();
        let headers = response.headers().clone();
        let location = status
            .is_redirection()
            .then(|| location(url, &headers))
            .flatten();
        // The response head counts too; a body is read only if the caller wants it, since
        // what arrives unread cannot be measured.
        let mut owed = head_bytes(&headers);
        let count_bytes = |bytes: usize| {
            if task.crawl {
                self.count_bytes(scope, bytes);
            }
        };
        count_bytes(owed);
        let mut body = Vec::new();
        let mut too_large = false;
        let mut pdf_slot = None;
        // A PDF without `crawl_pdf` is skipped like any other type nobody wants: only its head is read.
        let skipped_pdf = !self.config.crawl_pdf && is_pdf(&headers);
        if wants_body(&response) && !skipped_pdf {
            // A PDF has its own cap, so the page cap stays what bounds HTML.
            let max_bytes = if is_pdf(&headers) {
                self.config.max_pdf_bytes.get()
            } else {
                max_bytes
            };
            let declared = headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
            too_large = declared.is_some_and(|len| len > max_bytes);
            // One PDF at a time from download to index, which bounds a Pi's memory.
            if let Some(slot) = &self.pdf_slot
                && is_pdf(&headers)
                && !too_large
            {
                let permit = task.waiting(limits.queue(Arc::clone(slot))).await?;
                pdf_slot = Some(permit);
            }
            while !too_large && let Some(chunk) = limits.server(response.chunk()).await? {
                self.activity.touch();
                count_bytes(chunk.len());
                body.extend_from_slice(&chunk);
                owed += chunk.len();
                too_large = body.len() > max_bytes;
                let spend = self.spend_bandwidth(owed / KIB);
                task.waiting(limits.limiter(spend)).await?;
                owed %= KIB;
            }
        }
        // The last partial KiB counts as a whole one.
        let spend = self.spend_bandwidth(owed.div_ceil(KIB));
        task.waiting(limits.limiter(spend)).await?;
        if too_large {
            return Err(FetchError::Failed(
                Failure::TooLarge,
                format!("body larger than {max_bytes} bytes"),
            ));
        }
        Ok(Fetched {
            status,
            headers,
            location,
            body,
            pdf_slot,
        })
    }

    /// Waits for `kib` cells one at a time. A wait for several cells at once never ends while
    /// other workers keep taking single cells as they come, so a large body would starve
    /// behind small ones; one cell per wait gives every waiting worker the same chance.
    async fn spend_bandwidth(&self, kib: usize) {
        for _ in 0..kib {
            self.bandwidth.until_ready().await;
        }
    }
}

/// The two time limits of one fetch (D0009). Server time counts only waits on the
/// server: connecting, the headers and each body chunk. Fetch time is wall-clock time from the
/// request to the last body byte, waits in the bandwidth limit included.
struct TimeLimits {
    /// Kept as start and length rather than a deadline, which a long limit could overflow.
    start: Instant,
    fetch_limit: Duration,
    server_left: Duration,
}

impl TimeLimits {
    fn start(config: &Config) -> Self {
        Self {
            start: Instant::now(),
            fetch_limit: config.fetch_timeout,
            server_left: config.server_timeout,
        }
    }

    fn fetch_left(&self) -> Duration {
        self.fetch_limit.saturating_sub(self.start.elapsed())
    }

    async fn server<T>(
        &mut self,
        wait: impl Future<Output = reqwest::Result<T>>,
    ) -> Result<T, FetchError> {
        let start = Instant::now();
        let fetch_left = self.fetch_left();
        let (limit, which) = if self.server_left < fetch_left {
            (self.server_left, "server")
        } else {
            (fetch_left, "fetch")
        };
        let result = tokio::time::timeout(limit, wait).await;
        self.server_left = self.server_left.saturating_sub(start.elapsed());
        result
            .map_err(|_| {
                FetchError::Failed(Failure::Timeout, format!("{which} time limit reached"))
            })?
            .map_err(FetchError::from_reqwest)
    }

    /// Waits for the PDF slot for at most the fetch time, so a stuck parse cannot hold every
    /// worker; the wait does not count against this fetch.
    async fn queue(&mut self, slot: Arc<Semaphore>) -> Result<OwnedSemaphorePermit, FetchError> {
        let queued = Instant::now();
        let permit = tokio::time::timeout(self.fetch_limit, slot.acquire_owned())
            .await
            .map_err(|_| {
                FetchError::Failed(Failure::Timeout, "no PDF slot within the time limit".into())
            })?
            .expect("the semaphore is never closed");
        self.start += queued.elapsed();
        Ok(permit)
    }

    async fn limiter(&self, wait: impl Future<Output = ()>) -> Result<(), FetchError> {
        tokio::time::timeout(self.fetch_left(), wait)
            .await
            .map_err(|_| FetchError::Failed(Failure::Timeout, "fetch time limit reached".into()))
    }
}

pub(super) fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let ct = ct.trim_start().to_ascii_lowercase();
            ct.starts_with("text/html") || ct.starts_with("application/xhtml+xml")
        })
}

pub(super) fn is_pdf(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            let ct = ct.trim_start().to_ascii_lowercase();
            ct.starts_with("application/pdf") || ct.starts_with("application/x-pdf")
        })
}

/// Bytes of the status line and headers as HTTP/1.1 sends them.
fn head_bytes(headers: &HeaderMap) -> usize {
    let status_line = "HTTP/1.1 200 OK\r\n".len();
    let fields: usize = headers
        .iter()
        .map(|(name, value)| name.as_str().len() + ": \r\n".len() + value.len())
        .sum();
    status_line + fields + "\r\n".len()
}

/// Pages read the body of successful HTML and PDF responses only; a redirect needs only its
/// headers.
pub(super) fn wants_page_body(response: &reqwest::Response) -> bool {
    response.status().is_success() && (is_html(response.headers()) || is_pdf(response.headers()))
}

/// The body of a successful HTML response only: `verify` reads no PDFs.
pub(super) fn wants_html_body(response: &reqwest::Response) -> bool {
    response.status().is_success() && is_html(response.headers())
}

/// The page of a PDF response within `limit`, or why it is skipped (`extract::extract_pdf`).
/// The PDF slot moves into the blocking task, so a parse that outlives its time limit keeps
/// holding it; with a page it comes back to be held while the page is indexed.
pub(super) async fn extract_pdf_page(
    url: &Url,
    fetched: Fetched,
    slot: OwnedSemaphorePermit,
    limit: Duration,
) -> Result<(extract::Page, OwnedSemaphorePermit), &'static str> {
    let deadline = Instant::now() + limit;
    let x_robots_tag: Vec<String> = fetched
        .headers
        .get_all("x-robots-tag")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let url = url.clone();
    let parse = tokio::task::spawn_blocking(move || {
        let page = extract::extract_pdf(&fetched.body, &url, &x_robots_tag, deadline);
        page.map(|page| (page, slot))
    });
    // The parse stops itself at the deadline between pages; this ends the wait for one stuck
    // inside a page.
    match tokio::time::timeout_at(deadline.into(), parse).await {
        Ok(Ok(parsed)) => parsed,
        Ok(Err(_)) => Err("the parse was cancelled"),
        Err(_) => Err("parse time limit reached"),
    }
}

/// The page of an HTML response, with its `X-Robots-Tag` directives, and whether markup nested
/// deeper than `max_nesting` cut it off (`extract::extract`). Parsing runs on the blocking pool,
/// so a slow page holds one blocking thread instead of an async worker; a panic there is
/// resumed in the calling task, which counts it as before.
pub(super) async fn extract_page(
    url: &Url,
    fetched: Fetched,
    max_nesting: usize,
) -> (extract::Page, bool, String) {
    let x_robots_tag: Vec<String> = fetched
        .headers
        .get_all("x-robots-tag")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let html = decode(&fetched.headers, fetched.body).await;
    let url = url.clone();
    let parsed = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if crate::net::test_seam::panics_on(&url) {
            panic!("test seam panic for {url}");
        }
        let (page, cut) = extract::extract(&html, &url, &x_robots_tag, max_nesting);
        (page, cut, html)
    })
    .await;
    match parsed {
        Ok(parsed) => parsed,
        Err(err) => match err.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Only when the runtime shuts down.
            Err(_) => panic!("page extraction was cancelled"),
        },
    }
}

/// The body as text (WHATWG encoding sniffing, simplified): a byte order mark, else the charset
/// of `Content-Type`, else of a `<meta>` in the first 1024 bytes, else UTF-8. Bytes invalid in
/// the encoding become U+FFFD.
pub(super) async fn decode(headers: &HeaderMap, body: Vec<u8>) -> String {
    let fallback = extract::meta_charset(&body).unwrap_or_else(|| "utf-8".into());
    // reqwest's `charset` feature decodes with encoding_rs, reached through a response built
    // from the bytes already read, so no second HTTP client or direct dependency is needed.
    let mut response = axum::http::Response::new(body);
    if let Some(content_type) = headers.get(CONTENT_TYPE) {
        response
            .headers_mut()
            .insert(CONTENT_TYPE, content_type.clone());
    }
    reqwest::Response::from(response)
        .text_with_charset(&fallback)
        .await
        .unwrap_or_default()
}

/// The redirect target, without fragment like every link; `None` if it is not crawlable.
pub(super) fn location(url: &Url, headers: &HeaderMap) -> Option<Url> {
    let location = headers.get(LOCATION)?.to_str().ok()?;
    let mut next = url.join(location).ok()?;
    next.set_fragment(None);
    crawlable(next)
}

/// The error with its sources, which carry the resolver's refusal reason.
pub(super) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        out.push_str(": ");
        out.push_str(&err.to_string());
        source = err.source();
    }
    out
}
