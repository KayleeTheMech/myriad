//! Listener limits (D0016): a cap on open connections, deadlines for request heads and
//! idle keep-alive connections, and a bounded, timed body read for routers that opt in; on the
//! client side, [`read_bounded`] for every answer a service reads.
//!
//! axum's `serve` sets no timer on hyper, so hyper's own header timeout never fires. The
//! deadlines live on the stream instead; a middleware tells the stream when a request is being
//! handled, since hyper also reads while a handler runs (to notice a client going away).

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, HttpBody};
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

use crate::config::Vars;

/// Open connections per listener. Further ones wait in the kernel's accept queue until one
/// closes; the head and idle deadlines bound how long that takes.
pub const MAX_CONNECTIONS: usize = 512;
/// A request head must be complete this long after its first byte, or after the connection
/// opened. Cuts off clients that connect and send nothing, or trickle a header.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// A keep-alive connection without a new request for this long is closed. Above reqwest's 90 s
/// pool idle time and Caddy's 2 minutes, so clients drop an idle connection first and never
/// send into one closing.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(150);
/// Time to read a body under [`limit_body`].
pub const BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// The values [`run`] applies.
pub(crate) struct Limits {
    pub connections: usize,
    /// Open connections from one address, IPv6 by /64; further ones get a 503 and are closed.
    pub per_address: usize,
    /// Addresses exempt from `per_address`: every client behind a proxy shares its address.
    pub trusted_proxies: Vec<Network>,
    pub head: Duration,
    pub idle: Duration,
    /// Refuses requests without a real client address; `None` serves every request.
    pub policy: Option<ClientPolicy>,
}

impl Limits {
    pub fn with_address_cap(per_address: usize, trusted_proxies: Vec<Network>) -> Limits {
        Limits {
            connections: MAX_CONNECTIONS,
            per_address,
            trusted_proxies,
            head: HEAD_TIMEOUT,
            idle: IDLE_TIMEOUT,
            policy: None,
        }
    }
}

/// An address or network of `MYRIAD_TRUSTED_PROXIES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    addr: IpAddr,
    prefix: u8,
}

impl Network {
    /// One address rather than a range.
    fn is_single(&self) -> bool {
        self.prefix == if self.addr.is_ipv4() { 32 } else { 128 }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let (net, ip, bits) = match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => (u32::from(net).into(), u32::from(ip).into(), 32),
            (IpAddr::V6(net), IpAddr::V6(ip)) => (u128::from(net), u128::from(ip), 128),
            _ => return false,
        };
        self.prefix == 0 || (net ^ ip) >> (bits - self.prefix) == 0
    }
}

/// `MYRIAD_TRUSTED_PROXIES`: comma-separated addresses or CIDR networks (`10.0.0.2`,
/// `172.16.0.0/12`, `fd00::/8`); empty trusts none.
pub fn parse_trusted_proxies(value: &str) -> Result<Vec<Network>, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let invalid = || format!("{entry:?} is not an address or network");
            let (addr, prefix) = entry
                .split_once('/')
                .map_or((entry, None), |(a, p)| (a, Some(p)));
            let addr: IpAddr = addr.parse().map_err(|_| invalid())?;
            let bits = if addr.is_ipv4() { 32 } else { 128 };
            let prefix = match prefix {
                None => bits,
                Some(prefix) => prefix
                    .parse()
                    .ok()
                    .filter(|p| *p <= bits)
                    .ok_or_else(invalid)?,
            };
            // Peers are compared in canonical form, so `::ffff:10.0.0.2` must become 10.0.0.2.
            let (addr, prefix) = match addr {
                IpAddr::V6(v6) if prefix >= 96 => v6
                    .to_ipv4_mapped()
                    .map_or((addr, prefix), |v4| (IpAddr::V4(v4), prefix - 96)),
                _ => (addr, prefix),
            };
            Ok(Network { addr, prefix })
        })
        .collect()
}

/// The client's address: `peer`, unless `peer` is a trusted proxy; then the rightmost
/// `X-Forwarded-For` entry that is not itself a trusted proxy. Entries left of it are the
/// client's own claims and are never used. With no trusted proxies (the default) the header is
/// ignored, as D0011 decided.
pub fn client_address(peer: IpAddr, headers: &HeaderMap, trusted: &[Network]) -> IpAddr {
    let is_trusted = |ip: IpAddr| trusted.iter().any(|network| network.contains(ip));
    let mut client = peer.to_canonical();
    if !is_trusted(client) {
        return client;
    }
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();
    for entry in entries.into_iter().rev() {
        let parsed = entry
            .parse::<IpAddr>()
            .or_else(|_| entry.parse::<SocketAddr>().map(|addr| addr.ip()));
        // Unreadable: keep the last proxy's address rather than guess.
        let Ok(ip) = parsed else { break };
        client = ip.to_canonical();
        if !is_trusted(client) {
            break;
        }
    }
    client
}

/// For a listener that is only meant to be reached through a proxy (`MYRIAD_REQUIRE_PROXY`): a
/// request must come from a trusted proxy and carry a real client address, so no per-address limit
/// is shared by every client. Anything else is a deployment error and is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPolicy {
    trusted: Vec<Network>,
    refused: Vec<Network>,
    /// The node's own services (`MYRIAD_INTERNAL_CLIENTS`), exact addresses: a request from one
    /// without `X-Forwarded-For` is internal and needs no client address.
    internal: Vec<Network>,
}

/// Status of a refusal: the service, not the client, is set up wrongly.
pub const NO_CLIENT_ADDRESS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

/// `MYRIAD_TRUSTED_PROXIES`, and with `MYRIAD_REQUIRE_PROXY` (default off) the client policy:
/// `MYRIAD_REFUSED_CLIENTS` (addresses or networks that are no client: a container network's
/// gateway, a host bridge) on top of loopback and the unspecified address, which are never a
/// client, and `MYRIAD_INTERNAL_CLIENTS`. The proxies are parsed once for both.
pub fn proxy_settings(v: &Vars) -> Result<(Vec<Network>, Option<ClientPolicy>), String> {
    let networks = |name: &str| {
        parse_trusted_proxies(&v.optional(name).unwrap_or_default())
            .map_err(|err| format!("{name}: {err}"))
    };
    let trusted = networks("MYRIAD_TRUSTED_PROXIES")?;
    if !v.switch("MYRIAD_REQUIRE_PROXY", false)? {
        return Ok((trusted, None));
    }
    if trusted.is_empty() {
        return Err(
            "MYRIAD_REQUIRE_PROXY: needs MYRIAD_TRUSTED_PROXIES (the proxy's address)".into(),
        );
    }
    let refused = networks("MYRIAD_REFUSED_CLIENTS")?;
    let internal = networks("MYRIAD_INTERNAL_CLIENTS")?;
    for network in &internal {
        let entry = network.addr;
        if !network.is_single() {
            return Err(format!(
                "MYRIAD_INTERNAL_CLIENTS: {entry}/{} is a range, only exact addresses",
                network.prefix
            ));
        }
        // A rewriting forwarder shows visitors as the gateway or the service's own address.
        if entry.is_unspecified() || refused.iter().any(|n| n.contains(entry)) {
            return Err(format!(
                "MYRIAD_INTERNAL_CLIENTS: {entry} is unspecified or in MYRIAD_REFUSED_CLIENTS"
            ));
        }
    }
    let policy = ClientPolicy {
        trusted: trusted.clone(),
        refused,
        internal,
    };
    Ok((trusted, Some(policy)))
}

impl ClientPolicy {
    /// Refuses a list that holds the address the service listens on (not loopback, which only
    /// local processes reach): a rewriting forwarder shows every visitor as that address.
    pub fn check_own_address(&self, local: IpAddr) -> Result<(), String> {
        let local = local.to_canonical();
        if !local.is_loopback() && !local.is_unspecified() && self.is_internal(local) {
            return Err(format!(
                "MYRIAD_INTERNAL_CLIENTS holds the service's own address {local}"
            ));
        }
        Ok(())
    }

    fn is_internal(&self, ip: IpAddr) -> bool {
        self.internal.iter().any(|n| n.contains(ip))
    }

    /// The node's own services, exempt from the per-address connection cap.
    pub fn internal(&self) -> &[Network] {
        &self.internal
    }

    /// Why the request has no usable client address, if it has none.
    pub fn check(&self, peer: IpAddr, headers: &HeaderMap) -> Result<(), &'static str> {
        let peer = peer.to_canonical();
        if self.is_internal(peer) && !headers.contains_key("x-forwarded-for") {
            return Ok(());
        }
        if !self.trusted.iter().any(|n| n.contains(peer)) {
            return Err("reached the service past its proxy");
        }
        let client = client_address(peer, headers, &self.trusted);
        if self.trusted.iter().any(|n| n.contains(client)) {
            return Err("the proxy sent no client address");
        }
        if client.is_loopback()
            || client.is_unspecified()
            || self.refused.iter().any(|n| n.contains(client))
        {
            return Err("the client address is the host's or its network's own (rewritten)");
        }
        Ok(())
    }
}

/// Refuses a request without a real client address under `policy`; `/health` is exempt, for the
/// checks that read it from this host.
async fn require_client_address(
    State(policy): State<Arc<ClientPolicy>>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != "/health"
        && let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>()
        && let Err(why) = policy.check(peer.ip(), request.headers())
    {
        warn_refused(why);
        let text = format!(
            "deployment error: {why}; this service must be reached through its proxy, which names the client in X-Forwarded-For\n"
        );
        return (NO_CLIENT_ADDRESS, text).into_response();
    }
    next.run(request).await
}

/// At most one log line a minute: a misconfigured proxy refuses every request.
fn warn_refused(why: &str) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 60
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!("request refused, deployment error: {why}");
    }
}

/// The key under which connections and requests from one client are counted: IPv6 by /64, the
/// usual smallest prefix of one subscriber, so rotating addresses within it gains nothing;
/// IPv4 by address.
pub fn address_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & !u128::from(u64::MAX))),
        ip => ip,
    }
}

/// Serves `router` on `listener` within `limits` until `shutdown` completes. Handlers can
/// extract `ConnectInfo<SocketAddr>`.
pub(crate) async fn run(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let mut exempt = limits.trusted_proxies;
    exempt.extend_from_slice(limits.policy.as_ref().map_or(&[], ClientPolicy::internal));
    let listener = Limited {
        listener,
        permits: Arc::new(Semaphore::new(limits.connections)),
        per_address: limits.per_address,
        trusted_proxies: exempt,
        open: Arc::default(),
        head: limits.head,
        idle: limits.idle,
    };
    let router = match limits.policy {
        Some(policy) => router.layer(middleware::from_fn_with_state(
            Arc::new(policy),
            require_client_address,
        )),
        None => router,
    };
    let service = router
        .layer(middleware::from_fn(track))
        .into_make_service_with_connect_info::<Connection>();
    axum::serve(listener, service)
        .with_graceful_shutdown(shutdown)
        .await
}

/// Where a connection is between requests; shared by its stream and the requests on it.
struct Phase {
    /// Requests being handled. Meanwhile reads have no deadline, since a handler may take long.
    busy: AtomicUsize,
    /// Whether the connection waits for a new request (idle) rather than reading a head, and
    /// the deadline of that state.
    state: Mutex<(bool, Instant)>,
    head: Duration,
    idle: Duration,
}

impl Phase {
    fn handling(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0
    }

    fn deadline(&self) -> Instant {
        self.state.lock().unwrap().1
    }

    /// The next request's head has begun: it has `head` to complete.
    fn read_some(&self) {
        let mut state = self.state.lock().unwrap();
        if state.0 {
            *state = (false, Instant::now() + self.head);
        }
    }

    /// A response is still being sent, so the idle time starts later.
    fn wrote_some(&self) {
        let mut state = self.state.lock().unwrap();
        if state.0 {
            state.1 = Instant::now() + self.idle;
        }
    }

    fn request_ended(&self) {
        *self.state.lock().unwrap() = (true, Instant::now() + self.idle);
        self.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Counts of open connections by [`address_key`].
type Open = Arc<Mutex<HashMap<IpAddr, usize>>>;

struct Limited {
    listener: TcpListener,
    permits: Arc<Semaphore>,
    per_address: usize,
    trusted_proxies: Vec<Network>,
    open: Open,
    head: Duration,
    idle: Duration,
}

impl Listener for Limited {
    type Io = Guarded;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Guarded, SocketAddr) {
        loop {
            let permit = self
                .permits
                .clone()
                .acquire_owned()
                .await
                .expect("the semaphore is never closed");
            let (stream, addr) = Listener::accept(&mut self.listener).await;
            let proxy = self.trusted_proxies.iter().any(|n| n.contains(addr.ip()));
            let key = (!proxy).then(|| address_key(addr.ip()));
            let admitted = key.is_none_or(|key| {
                let mut open = self.open.lock().unwrap();
                let count = open.entry(key).or_default();
                *count < self.per_address && {
                    *count += 1;
                    true
                }
            });
            if !admitted {
                // Answered off the accept loop, so waiting on the client cannot hold the queue.
                tokio::spawn(refuse(stream));
                continue;
            }
            let phase = Arc::new(Phase {
                busy: AtomicUsize::new(0),
                state: Mutex::new((false, Instant::now() + self.head)),
                head: self.head,
                idle: self.idle,
            });
            let stream = Guarded {
                sleep: Box::pin(tokio::time::sleep_until(phase.deadline())),
                stream,
                phase,
                key,
                open: self.open.clone(),
                _permit: permit,
            };
            return (stream, addr);
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// Answers a connection over the address cap with 503 and `Retry-After`, then closes it. The
/// client's request is read (bounded, within a second) so closing does not reset the connection
/// before the answer arrives.
async fn refuse(mut stream: TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const ANSWER: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\n\
        Connection: close\r\nContent-Length: 0\r\n\r\n";
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        stream.write_all(ANSWER).await?;
        stream.shutdown().await?;
        let mut sink = [0u8; 4096];
        let _ = stream.read(&mut sink).await?;
        io::Result::Ok(())
    })
    .await;
}

/// A connection's stream: refuses to wait past the phase's deadline for data, and holds its
/// place under the connection caps until dropped.
struct Guarded {
    stream: TcpStream,
    phase: Arc<Phase>,
    sleep: Pin<Box<Sleep>>,
    /// `None` for a trusted proxy, which is not counted by address.
    key: Option<IpAddr>,
    open: Open,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Guarded {
    fn drop(&mut self) {
        let Some(key) = self.key else { return };
        let mut open = self.open.lock().unwrap();
        if let Some(count) = open.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                open.remove(&key);
            }
        }
    }
}

impl AsyncRead for Guarded {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let poll = Pin::new(&mut this.stream).poll_read(cx, buf);
        if this.phase.handling() {
            return poll;
        }
        match poll {
            Poll::Ready(Ok(())) if buf.filled().len() > before => this.phase.read_some(),
            Poll::Pending => {
                let deadline = this.phase.deadline();
                if this.sleep.deadline() != deadline {
                    this.sleep.as_mut().reset(deadline);
                }
                if this.sleep.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
                }
            }
            Poll::Ready(_) => {}
        }
        poll
    }
}

impl AsyncWrite for Guarded {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.stream).poll_write(cx, buf);
        if matches!(poll, Poll::Ready(Ok(n)) if n > 0) {
            this.phase.wrote_some();
        }
        poll
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.stream).poll_write_vectored(cx, bufs);
        if matches!(poll, Poll::Ready(Ok(n)) if n > 0) {
            this.phase.wrote_some();
        }
        poll
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

/// Connection info of [`Limited`]: what handlers get as `ConnectInfo<SocketAddr>`, and the
/// connection's phase for [`track`].
#[derive(Clone)]
struct Connection {
    addr: SocketAddr,
    phase: Arc<Phase>,
}

impl Connected<IncomingStream<'_, Limited>> for Connection {
    fn connect_info(stream: IncomingStream<'_, Limited>) -> Connection {
        Connection {
            addr: *stream.remote_addr(),
            phase: stream.io().phase.clone(),
        }
    }
}

/// Marks the connection busy while a request is handled; its head has been read by then.
async fn track(
    ConnectInfo(connection): ConnectInfo<Connection>,
    mut request: Request,
    next: Next,
) -> Response {
    request
        .extensions_mut()
        .insert(ConnectInfo(connection.addr));
    connection.phase.busy.fetch_add(1, Ordering::SeqCst);
    let response = next.run(request).await;
    connection.phase.request_ended();
    response
}

/// Reads each request body of `router` before its handler, at most `limit` bytes within
/// [`BODY_TIMEOUT`]: 413 over the limit, 408 when slower, so a client trickling its body cannot
/// hold a connection (the head deadline ends once a request is handled).
pub fn limit_body(router: Router, limit: usize) -> Router {
    limit_body_within(router, limit, BODY_TIMEOUT)
}

fn limit_body_within(router: Router, limit: usize, timeout: Duration) -> Router {
    // The extractors' own cap, 2 MiB by default, follows `limit`, so no body under it is
    // refused by the handler.
    router
        .layer(DefaultBodyLimit::max(limit))
        .layer(middleware::from_fn_with_state((limit, timeout), read_body))
}

async fn read_body(
    State((limit, timeout)): State<(usize, Duration)>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, mut body) = request.into_parts();
    if body.size_hint().lower() > limit as u64 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let read = async {
        let mut bytes = Vec::new();
        while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        {
            let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
            if let Ok(data) = frame.into_data() {
                if bytes.len() + data.len() > limit {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                bytes.extend_from_slice(&data);
            }
        }
        Ok(bytes)
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(Ok(bytes)) => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Ok(Err(status)) => status.into_response(),
        Err(_elapsed) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

/// Why [`read_bounded`] gave up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    /// Larger than the bound, by its stated length or by the bytes read.
    TooLarge(u64),
    /// The connection failed or the body was cut off; reqwest's text without the URL.
    Failed(String),
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BodyError::TooLarge(max) => write!(f, "answer larger than {max} bytes"),
            BodyError::Failed(text) => f.write_str(text),
        }
    }
}

/// The body of an answer, refused as soon as it passes `max` bytes, unread when its stated
/// length is larger: the one bounded reader for answers of peers and of a node's own services,
/// so none can make a service buffer without bound.
pub async fn read_bounded(mut response: reqwest::Response, max: u64) -> Result<Vec<u8>, BodyError> {
    if response.content_length().is_some_and(|length| length > max) {
        return Err(BodyError::TooLarge(max));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| BodyError::Failed(err.without_url().to_string()))?
    {
        if (body.len() + chunk.len()) as u64 > max {
            return Err(BodyError::TooLarge(max));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";

    fn router() -> Router {
        Router::new()
            .route("/", get(|| async { "ok" }))
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    "slow"
                }),
            )
            .route(
                "/peer",
                get(|ConnectInfo(addr): ConnectInfo<SocketAddr>| async move { addr.to_string() }),
            )
            .route(
                "/echo",
                post(|body: axum::body::Bytes| async move { body.len().to_string() }),
            )
    }

    async fn start(router: Router, limits: Limits) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(run(listener, router, limits, std::future::pending()));
        addr
    }

    fn limits(connections: usize, per_address: usize, head_ms: u64, idle_ms: u64) -> Limits {
        Limits {
            connections,
            per_address,
            trusted_proxies: Vec::new(),
            head: Duration::from_millis(head_ms),
            idle: Duration::from_millis(idle_ms),
            policy: None,
        }
    }

    /// Reads until the server closes the connection or `wait` passes; the bytes and whether it
    /// closed.
    async fn read_until_closed(stream: &mut TcpStream, wait: Duration) -> (String, bool) {
        let mut bytes = Vec::new();
        let closed = tokio::time::timeout(wait, async {
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                }
            }
        })
        .await
        .is_ok();
        (String::from_utf8_lossy(&bytes).into_owned(), closed)
    }

    /// Sends `request` and reads one response, whose body is short and sent with a length.
    async fn exchange(stream: &mut TcpStream, request: &[u8]) -> String {
        stream.write_all(request).await.unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "closed: {}", String::from_utf8_lossy(&bytes));
                bytes.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&bytes);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .map_or(0, |n| n.parse().unwrap());
                    if body.len() >= length {
                        return;
                    }
                }
            }
        })
        .await
        .expect("no response");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn a_client_that_sends_nothing_or_trickles_its_head_is_cut_off() {
        let addr = start(router(), limits(8, 8, 300, 5000)).await;

        let started = Instant::now();
        let mut silent = TcpStream::connect(addr).await.unwrap();
        let (answer, closed) = read_until_closed(&mut silent, Duration::from_secs(3)).await;
        assert!(closed && answer.is_empty(), "{answer:?}");
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");

        // One byte every 50 ms: progress, but the head is never done in time.
        let started = Instant::now();
        let mut trickling = TcpStream::connect(addr).await.unwrap();
        let mut closed_at = None;
        for byte in b"GET / HTTP/1.1\r\nHost: a\r\nX-Padding: "
            .iter()
            .cycle()
            .take(200)
        {
            if trickling.write_all(&[*byte]).await.is_err() {
                closed_at = Some(started.elapsed());
                break;
            }
            let (_, closed) = read_until_closed(&mut trickling, Duration::from_millis(50)).await;
            if closed {
                closed_at = Some(started.elapsed());
                break;
            }
        }
        let closed_at = closed_at.expect("never cut off");
        assert!(
            closed_at >= Duration::from_millis(300) && closed_at < Duration::from_secs(2),
            "{closed_at:?}"
        );
    }

    #[tokio::test]
    async fn a_slow_handler_is_not_cut_off_and_idle_keep_alive_ends_at_the_idle_timeout() {
        let addr = start(router(), limits(8, 8, 300, 1000)).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // The handler takes 600 ms, twice the head timeout.
        let answer = exchange(&mut stream, b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").await;
        assert!(
            answer.starts_with("HTTP/1.1 200") && answer.ends_with("slow"),
            "{answer}"
        );
        // Idle longer than the head timeout but within the idle one: still served.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let answer = exchange(&mut stream, GET).await;
        assert!(answer.ends_with("ok"), "{answer}");
        let idle = Instant::now();
        let (rest, closed) = read_until_closed(&mut stream, Duration::from_secs(3)).await;
        assert!(closed && rest.is_empty(), "{rest:?}");
        let elapsed = idle.elapsed();
        assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
    }

    #[tokio::test]
    async fn the_connection_cap_holds_and_waiting_connections_are_served_when_one_closes() {
        let addr = start(router(), limits(2, 8, 5000, 5000)).await;
        let mut held = Vec::new();
        for _ in 0..2 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
            held.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Accepted by the kernel, but not served while two connections are open.
        let mut waiting = TcpStream::connect(addr).await.unwrap();
        waiting.write_all(GET).await.unwrap();
        let (answer, closed) = read_until_closed(&mut waiting, Duration::from_millis(500)).await;
        assert!(!closed && answer.is_empty(), "{answer:?}");

        drop(held.pop());
        let (answer, _) = read_until_closed(&mut waiting, Duration::from_secs(2)).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer:?}");
    }

    #[tokio::test]
    async fn connections_over_the_address_cap_get_a_503_and_are_closed() {
        let addr = start(router(), limits(8, 2, 5000, 5000)).await;
        let mut held = Vec::new();
        for _ in 0..2 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
            held.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut refused = TcpStream::connect(addr).await.unwrap();
        let _ = refused.write_all(GET).await;
        let (answer, closed) = read_until_closed(&mut refused, Duration::from_secs(1)).await;
        assert!(
            closed && answer.starts_with("HTTP/1.1 503") && answer.contains("Retry-After: 1"),
            "{answer:?}"
        );

        drop(held.pop());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        assert!(exchange(&mut stream, GET).await.ends_with("ok"));
    }

    #[tokio::test]
    async fn a_trusted_proxy_is_not_held_to_the_address_cap() {
        let proxy = Limits {
            trusted_proxies: parse_trusted_proxies("127.0.0.1").unwrap(),
            ..limits(8, 2, 5000, 5000)
        };
        let addr = start(router(), proxy).await;
        let mut held = Vec::new();
        for _ in 0..4 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            assert!(exchange(&mut stream, GET).await.ends_with("ok"));
            held.push(stream);
        }
    }

    fn try_policy(vars: &[(&str, &str)], proxies: &str) -> Result<Option<ClientPolicy>, String> {
        let var = |name: &str| match name {
            "MYRIAD_TRUSTED_PROXIES" => Some(proxies.to_owned()),
            _ => vars
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned()),
        };
        proxy_settings(&Vars::new(&var)).map(|(_, policy)| policy)
    }

    fn policy(vars: &[(&str, &str)], proxies: &str) -> Option<ClientPolicy> {
        try_policy(vars, proxies).unwrap()
    }

    /// The status line and body of `GET path` with the given extra header lines.
    async fn get_with(addr: SocketAddr, path: &str, headers: &str) -> (String, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\n{headers}\r\n");
        let answer = exchange(&mut stream, request.as_bytes()).await;
        let status = answer.lines().next().unwrap().to_owned();
        let body = answer.split_once("\r\n\r\n").unwrap().1.to_owned();
        (status, body)
    }

    #[tokio::test]
    async fn a_listener_behind_a_proxy_refuses_requests_without_a_real_client_address() {
        let required = [
            ("MYRIAD_REQUIRE_PROXY", "true"),
            ("MYRIAD_REFUSED_CLIENTS", "10.99.31.1"),
        ];
        let behind = Limits {
            policy: policy(&required, "127.0.0.1"),
            ..limits(8, 8, 5000, 5000)
        };
        let addr = start(router(), behind).await;

        let (status, _) = get_with(addr, "/", "X-Forwarded-For: 203.0.113.9\r\n").await;
        assert!(status.contains("200"), "{status}");
        let (status, body) = get_with(addr, "/peer", "X-Forwarded-For: 2001:db8::7\r\n").await;
        assert!(
            status.contains("200") && body.starts_with("127.0.0.1:"),
            "{status} {body}"
        );

        for (what, headers) in [
            ("no forwarded address", ""),
            ("an unreadable one", "X-Forwarded-For: caddy\r\n"),
            ("the proxy's own", "X-Forwarded-For: 127.0.0.1\r\n"),
            ("loopback", "X-Forwarded-For: ::1\r\n"),
            ("the network's gateway", "X-Forwarded-For: 10.99.31.1\r\n"),
        ] {
            let (status, body) = get_with(addr, "/", headers).await;
            assert!(status.contains("503"), "{what}: {status}");
            assert!(body.contains("deployment error"), "{what}: {body}");
        }
        // The checks on this host read /health directly.
        let (status, _) = get_with(addr, "/health", "").await;
        assert!(
            status.contains("404"),
            "{status}: past the policy, to the router"
        );

        // Reached without passing the proxy: the peer is not the proxy.
        let past = Limits {
            policy: policy(&required, "192.0.2.1"),
            ..limits(8, 8, 5000, 5000)
        };
        let addr = start(router(), past).await;
        let (status, body) = get_with(addr, "/", "X-Forwarded-For: 203.0.113.9\r\n").await;
        assert!(
            status.contains("503") && body.contains("past its proxy"),
            "{status} {body}"
        );

        // Off by default: every request is served.
        let open = Limits {
            policy: policy(&[], "127.0.0.1"),
            ..limits(8, 8, 5000, 5000)
        };
        assert!(open.policy.is_none());
        let addr = start(router(), open).await;
        let (status, _) = get_with(addr, "/", "").await;
        assert!(status.contains("200"), "{status}");
    }

    #[test]
    fn the_client_policy_needs_a_trusted_proxy_and_valid_values() {
        let err = try_policy(&[("MYRIAD_REQUIRE_PROXY", "true")], "").unwrap_err();
        assert!(err.contains("MYRIAD_TRUSTED_PROXIES"), "{err}");
        assert!(try_policy(&[("MYRIAD_REQUIRE_PROXY", "yes")], "127.0.0.1").is_err());
        let refused = [
            ("MYRIAD_REQUIRE_PROXY", "true"),
            ("MYRIAD_REFUSED_CLIENTS", "gateway"),
        ];
        let err = try_policy(&refused, "127.0.0.1").unwrap_err();
        assert!(err.starts_with("MYRIAD_REFUSED_CLIENTS"), "{err}");
    }

    #[tokio::test]
    async fn an_internal_client_needs_no_forwarded_address_and_no_connection_cap() {
        let vars = [
            ("MYRIAD_REQUIRE_PROXY", "true"),
            ("MYRIAD_INTERNAL_CLIENTS", "127.0.0.1"),
        ];
        // The proxy is another address, so only the internal list exempts this client.
        let internal = Limits {
            policy: policy(&vars, "192.0.2.1"),
            ..limits(8, 2, 5000, 5000)
        };
        let addr = start(router(), internal).await;
        let mut held = Vec::new();
        for _ in 0..4 {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            assert!(exchange(&mut stream, GET).await.ends_with("ok"));
            held.push(stream);
        }
        // A request that carries a forwarded address is a visitor's, and this peer is no proxy.
        let (status, body) = get_with(addr, "/", "X-Forwarded-For: 203.0.113.9\r\n").await;
        assert!(
            status.contains("503") && body.contains("past its proxy"),
            "{status} {body}"
        );

        // The same address as the proxy: with a forwarded address a visitor, without one internal.
        let both = Limits {
            policy: policy(&vars, "127.0.0.1"),
            ..limits(8, 8, 5000, 5000)
        };
        let addr = start(router(), both).await;
        let (status, _) = get_with(addr, "/", "").await;
        assert!(status.contains("200"), "{status}");
        let (status, _) = get_with(addr, "/", "X-Forwarded-For: 203.0.113.9\r\n").await;
        assert!(status.contains("200"), "{status}");
        let (status, _) = get_with(addr, "/", "X-Forwarded-For: 127.0.0.1\r\n").await;
        assert!(status.contains("503"), "{status}");
    }

    #[test]
    fn the_internal_list_holds_exact_addresses_that_are_no_gateway_or_own_address() {
        let internal = |list: &'static str, refused: &'static str| {
            try_policy(
                &[
                    ("MYRIAD_REQUIRE_PROXY", "true"),
                    ("MYRIAD_INTERNAL_CLIENTS", list),
                    ("MYRIAD_REFUSED_CLIENTS", refused),
                ],
                "10.0.0.5",
            )
        };
        assert!(internal("10.0.0.11, 127.0.0.1, ::1", "10.0.0.1").is_ok());
        assert!(internal("10.0.0.11/32", "").is_ok());
        for (list, refused) in [
            ("10.0.0.0/24", ""),
            ("10.0.0.11/31", ""),
            ("fd00::/64", ""),
            ("0.0.0.0", ""),
            ("10.0.0.1", "10.0.0.1"),
            ("10.0.0.7", "10.0.0.0/24"),
            ("engine", ""),
        ] {
            let err = internal(list, refused).unwrap_err();
            assert!(err.starts_with("MYRIAD_INTERNAL_CLIENTS"), "{list}: {err}");
        }

        let own = |ip: &str| {
            internal("10.0.0.11, 127.0.0.1", "")
                .unwrap()
                .unwrap()
                .check_own_address(ip.parse().unwrap())
        };
        assert!(own("10.0.0.11").unwrap_err().contains("own address"));
        assert!(own("10.0.0.12").is_ok());
        // Loopback is reached only by local processes, and 0.0.0.0 names no address.
        assert!(own("127.0.0.1").is_ok());
        assert!(own("0.0.0.0").is_ok());
    }

    fn forwarded(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn the_forwarded_address_counts_only_behind_a_trusted_proxy() {
        let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
        let trusted = parse_trusted_proxies(" 10.0.0.2, 172.16.0.0/12 ,fd00::/8").unwrap();
        let spoofed = forwarded(&["198.51.100.7"]);

        // Untrusted peers: the header is theirs to invent, so ignored.
        assert_eq!(
            client_address(ip("192.0.2.1"), &spoofed, &trusted),
            ip("192.0.2.1")
        );
        assert_eq!(
            client_address(ip("10.0.0.2"), &spoofed, &[]),
            ip("10.0.0.2")
        );
        // A trusted proxy: the rightmost entry that is not a trusted proxy itself; the
        // client's own claims to the left are passed over.
        let chain = forwarded(&["203.0.113.9, 198.51.100.7", "172.20.0.5"]);
        assert_eq!(
            client_address(ip("10.0.0.2"), &chain, &trusted),
            ip("198.51.100.7")
        );
        assert_eq!(
            client_address(
                ip("::ffff:10.0.0.2"),
                &forwarded(&["2001:db8::1"]),
                &trusted
            ),
            ip("2001:db8::1")
        );
        assert_eq!(
            client_address(ip("fd00::1"), &forwarded(&["[2001:db8::1]:4711"]), &trusted),
            ip("2001:db8::1")
        );
        // No header, or one the proxy did not write sensibly: the proxy's own address.
        assert_eq!(
            client_address(ip("10.0.0.2"), &HeaderMap::new(), &trusted),
            ip("10.0.0.2")
        );
        let garbage = forwarded(&["198.51.100.7, unknown"]);
        assert_eq!(
            client_address(ip("10.0.0.2"), &garbage, &trusted),
            ip("10.0.0.2")
        );

        // Keyed by /64 as before.
        let a = client_address(ip("10.0.0.2"), &forwarded(&["2001:db8:1:2::1"]), &trusted);
        let b = client_address(ip("10.0.0.2"), &forwarded(&["2001:db8:1:2::9"]), &trusted);
        assert_eq!(address_key(a), address_key(b));
    }

    #[test]
    fn trusted_proxies_parse_addresses_and_networks() {
        let networks = parse_trusted_proxies("10.0.0.0/8,::1, 192.0.2.1/32,0.0.0.0/0").unwrap();
        assert_eq!(networks.len(), 4);
        assert!(networks[0].contains("10.255.0.1".parse().unwrap()));
        assert!(!networks[0].contains("11.0.0.1".parse().unwrap()));
        assert!(networks[1].contains("::1".parse().unwrap()));
        assert!(!networks[1].contains("127.0.0.1".parse().unwrap()));
        assert!(networks[3].contains("198.51.100.1".parse().unwrap()));
        assert!(!networks[3].contains("2001:db8::1".parse().unwrap()));
        assert!(parse_trusted_proxies("").unwrap().is_empty());
        for bad in [
            "10.0.0.0/33",
            "fd00::/129",
            "proxy",
            "10.0.0.1/x",
            "10.0.0.0/8/8",
        ] {
            assert!(parse_trusted_proxies(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ipv4_mapped_proxies_match_ipv4_peers_either_way() {
        let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
        let networks = parse_trusted_proxies("::ffff:10.0.0.2,::ffff:172.16.0.0/108").unwrap();
        for peer in ["10.0.0.2", "::ffff:10.0.0.2"] {
            assert!(networks[0].contains(ip(peer)), "{peer}");
        }
        assert!(!networks[0].contains(ip("10.0.0.3")));
        assert!(networks[1].contains(ip("172.31.255.1")));
        assert!(!networks[1].contains(ip("172.32.0.1")));
        let behind = forwarded(&["198.51.100.7"]);
        assert_eq!(
            client_address(ip("10.0.0.2"), &behind, &networks),
            ip("198.51.100.7")
        );
        assert!(parse_trusted_proxies("::ffff:10.0.0.0/95").is_ok());
    }

    #[tokio::test]
    async fn handlers_still_get_the_peer_address() {
        let addr = start(router(), limits(8, 8, 5000, 5000)).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let local = stream.local_addr().unwrap();
        let answer = exchange(&mut stream, b"GET /peer HTTP/1.1\r\nHost: a\r\n\r\n").await;
        assert!(answer.ends_with(&local.to_string()), "{answer}");
    }

    #[tokio::test]
    async fn a_limited_body_is_read_within_its_size_and_time_or_refused() {
        let router = limit_body_within(router(), 16, Duration::from_millis(300));
        let addr = start(router, limits(8, 8, 5000, 5000)).await;
        let post = |length: usize, body: &str| {
            format!("POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: {length}\r\n\r\n{body}")
        };

        let mut stream = TcpStream::connect(addr).await.unwrap();
        let answer = exchange(&mut stream, post(16, &"a".repeat(16)).as_bytes()).await;
        assert!(
            answer.starts_with("HTTP/1.1 200") && answer.ends_with("16"),
            "{answer}"
        );

        let mut stream = TcpStream::connect(addr).await.unwrap();
        let answer = exchange(&mut stream, post(17, &"a".repeat(17)).as_bytes()).await;
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");

        // Chunked, so no length is declared: refused once the bytes pass the limit.
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let chunked = "POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n\
                       a\r\naaaaaaaaaa\r\na\r\naaaaaaaaaa\r\n0\r\n\r\n";
        let answer = exchange(&mut stream, chunked.as_bytes()).await;
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");

        // Three of ten bytes, then nothing.
        let started = Instant::now();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let answer = exchange(&mut stream, post(10, "aaa").as_bytes()).await;
        assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(2),
            "{elapsed:?}"
        );
    }

    #[test]
    fn addresses_count_ipv6_by_64_and_ipv4_by_address() {
        let key = |ip: &str| address_key(ip.parse().unwrap());
        assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2:ffff::9"));
        assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2::"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
        assert_ne!(key("192.0.2.1"), key("192.0.2.2"));
        assert_eq!(key("::ffff:192.0.2.1"), key("192.0.2.1"));
    }
}
