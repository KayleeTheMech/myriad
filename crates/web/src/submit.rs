//! "Index your webpage" (PQ22 (d)): anyone may hand the crawler one URL, behind a proof-of-work
//! challenge the browser solves. The node signs challenges and keeps none: issuing writes
//! nothing. An accepted answer (within the limits, and the crawler queued the URL) records its
//! id and the submission time, which set the next difficulty and the limits.

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use common::limits::address_key;

use crate::{
    client::client,
    config::Config,
    render::render,
    state::{AppState, unix_now},
};

/// A harder challenge for an address that had a submission accepted this recently; a nuisance
/// for scripts, the caps are the real limit.
const RECENT_SECS: u64 = 120;
/// A signed challenge is about 100 bytes; the browser's nonce is a counter of at most 20 digits.
const MAX_CHALLENGE_BYTES: usize = 200;
const MAX_NONCE_BYTES: usize = 20;
/// Most answers remembered after a refused or failed crawler call.
const MAX_SPENT: usize = 10_000;
/// Largest `/submit` body: a URL of 2,048 bytes percent-encoded, a challenge and a nonce.
pub(crate) const MAX_SUBMIT_BYTES: usize = 8 * 1024;
/// Time to solve a first challenge; each extra bit adds [`EXPIRY_PER_BIT_SECS`], as the work
/// doubles with it.
const EXPIRY_SECS: u64 = 600;
const EXPIRY_PER_BIT_SECS: u64 = 300;
const HOUR_SECS: u64 = 3_600;
const DAY_SECS: u64 = 86_400;
/// Longest URL taken, as the crawler's own bound.
const MAX_URL_BYTES: usize = 2_048;
const CRAWLER_TIMEOUT: Duration = Duration::from_secs(5);

/// The signing secret and what correct answers left behind. With a data directory the secret
/// is kept in `submit.key` (mode 0600) and the book in `submissions.json`, so a restart does
/// not reset the limits. The book holds keyed address hashes only; without the key file a copy
/// of it cannot be used to test guessed addresses.
pub(crate) struct Submissions {
    /// Signs challenges and keys the address hashes.
    secret: [u8; 32],
    base_bits: u32,
    per_hour: usize,
    per_day: usize,
    path: Option<PathBuf>,
    book: Mutex<Book>,
    /// Raised with each snapshot; the writes run on the blocking pool and may finish out of
    /// order, so one older than the last written is skipped.
    version: AtomicU64,
    written: Arc<Mutex<u64>>,
}

/// An answer reserved by [`Submissions::reserve`], to be confirmed or released.
pub(crate) struct Ticket {
    id: String,
    hash: String,
    at: u64,
}

/// A reservation that is released when dropped unless confirmed, so a client that disconnects
/// during the crawler call (the handler's future is dropped) does not keep its slot.
struct Reservation<'a> {
    submissions: &'a Submissions,
    ticket: Ticket,
    confirmed: bool,
}

impl Reservation<'_> {
    fn confirm(mut self) {
        self.submissions.confirm(&self.ticket);
        self.confirmed = true;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.confirmed {
            self.submissions.release(&self.ticket);
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Book {
    /// Ids of accepted answers until their expiry.
    solved: HashMap<String, u64>,
    /// Ids of answers whose submission the crawler did not take, until their expiry. Kept in
    /// memory only, so attacker compute never rewrites the file.
    #[serde(skip)]
    spent: HashMap<String, u64>,
    /// Accepted submissions per keyed hash of the client key, within the last hour.
    by_address: HashMap<String, Vec<u64>>,
    /// Accepted submissions on the node, within the last day.
    node: VecDeque<u64>,
}

impl Book {
    /// Drops what has expired.
    fn prune(&mut self, now: u64) {
        self.solved.retain(|_, until| *until > now);
        self.spent.retain(|_, until| *until > now);
        for times in self.by_address.values_mut() {
            times.retain(|t| t.saturating_add(HOUR_SECS) > now);
        }
        self.by_address.retain(|_, times| !times.is_empty());
        // Saturating: the times come from a file on disk.
        while self
            .node
            .front()
            .is_some_and(|t| t.saturating_add(DAY_SECS) <= now)
        {
            self.node.pop_front();
        }
    }
}

/// Why an answer was declined, with the status the page answers with.
#[derive(Debug, PartialEq)]
pub(crate) enum Refusal {
    Invalid,
    Expired,
    WrongAddress,
    TooEasy,
    WrongAnswer,
    Replayed,
    AddressLimit,
    NodeLimit,
}

impl Refusal {
    fn status(&self) -> StatusCode {
        match self {
            Refusal::AddressLimit | Refusal::NodeLimit => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    fn message(&self) -> &'static str {
        match self {
            Refusal::Invalid => "The challenge is not valid. Open the form again.",
            Refusal::Expired => "The challenge expired. Open the form again.",
            Refusal::WrongAddress => {
                "The challenge was issued to another address. Open the form again."
            }
            Refusal::TooEasy => {
                "A submission from your address was accepted meanwhile, so this challenge is too easy now. Open the form again."
            }
            Refusal::WrongAnswer => "The answer to the challenge is wrong.",
            Refusal::Replayed => "This challenge was answered already. Open the form again.",
            Refusal::AddressLimit => {
                "Too many submissions from your address in the last hour. Try again later."
            }
            Refusal::NodeLimit => {
                "This node has taken as many submissions as it takes in a day. Try again tomorrow."
            }
        }
    }
}

impl Submissions {
    pub(crate) fn new(config: &Config) -> Result<Submissions, String> {
        let dir = config.data_dir.as_deref().map(Path::new);
        let path = dir.map(|dir| dir.join("submissions.json"));
        let mut secret = [0; 32];
        let mut book = Book::default();
        let kept = match dir {
            Some(dir) => read_key(&dir.join("submit.key"))?,
            None => None,
        };
        match kept {
            Some(key) => {
                secret = key;
                if let Some(path) = &path
                    && let Some(kept) = common::store::read_json::<Book>(path)?
                {
                    book = kept;
                    book.prune(unix_now());
                }
            }
            None => {
                getrandom::fill(&mut secret).map_err(|err| format!("random secret: {err}"))?;
                if let (Some(dir), Some(path)) = (dir, &path) {
                    let key_path = dir.join("submit.key");
                    // Hashes made with another key could not be matched, so the book restarts.
                    if common::store::read_json::<serde_json::Value>(path)
                        .is_ok_and(|v| v.is_some())
                    {
                        tracing::warn!(
                            "{} has no matching {}: submission limits start fresh",
                            path.display(),
                            key_path.display()
                        );
                    }
                    common::disk::write_atomic(
                        &key_path,
                        URL_SAFE_NO_PAD.encode(secret).as_bytes(),
                    )
                    .map_err(|err| format!("{}: {err}", key_path.display()))?;
                }
            }
        }
        Ok(Submissions {
            secret,
            base_bits: config.submit_bits,
            per_hour: config.submit_per_hour,
            per_day: config.submit_per_day,
            path,
            book: Mutex::new(book),
            version: AtomicU64::new(0),
            written: Arc::default(),
        })
    }

    /// Writes a snapshot of the book, on the blocking pool when there is a runtime, so neither
    /// the lock nor an async worker waits for the disk. A failure is logged, the limits then
    /// hold in memory until a restart. Called with the book locked, which orders the versions.
    fn persist(&self, book: &Book) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let json = serde_json::to_vec(book).expect("plain strings and numbers");
        let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        let written = self.written.clone();
        let write = move || {
            let mut last = written.lock().expect("written lock");
            if version <= *last {
                return;
            }
            match common::store::write(&path, &json) {
                Ok(()) => *last = version,
                Err(err) => tracing::error!("{err}"),
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(write)),
            Err(_) => write(),
        }
    }

    /// The key the book files `key` under: a keyed hash, so the file holds no address.
    fn address_hash(&self, key: &IpAddr) -> String {
        let mac = self.mac("myriad web submit book v1\n", &key.to_string());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// Accepted submissions filed under `hash` in the last [`RECENT_SECS`].
    fn recent(book: &Book, hash: &str, now: u64) -> u32 {
        book.by_address.get(hash).map_or(0, |times| {
            times
                .iter()
                .filter(|t| t.saturating_add(RECENT_SECS) > now)
                .count() as u32
        })
    }

    fn required_bits(&self, book: &Book, hash: &str, now: u64) -> u32 {
        self.base_bits + Self::recent(book, hash, now)
    }

    /// Binds a challenge to its address; keyed, so a copy of a challenge does not reveal it.
    fn address_tag(&self, key: &IpAddr) -> String {
        let mac = self.mac("myriad web submit address v2\n", &key.to_string());
        URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..8])
    }

    fn mac(&self, domain: &str, text: &str) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC takes any key length");
        mac.update(domain.as_bytes());
        mac.update(text.as_bytes());
        mac
    }

    fn sign(&self, text: &str) -> Hmac<Sha256> {
        self.mac("myriad web submit v1\n", text)
    }

    /// A signed challenge for `addr`: `v1.<id>.<bits>.<expiry>.<address>.<mac>`. Reads the book,
    /// writes nothing.
    pub(crate) fn issue(&self, addr: IpAddr, now: u64) -> Result<String, String> {
        let key = address_key(addr);
        let hash = self.address_hash(&key);
        let bits = {
            let book = self.book.lock().expect("book lock");
            self.required_bits(&book, &hash, now)
        };
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|err| format!("random id: {err}"))?;
        let expiry = now + EXPIRY_SECS + EXPIRY_PER_BIT_SECS * u64::from(bits - self.base_bits);
        let text = format!(
            "v1.{}.{bits}.{expiry}.{}",
            URL_SAFE_NO_PAD.encode(id),
            self.address_tag(&key)
        );
        let tag = URL_SAFE_NO_PAD.encode(self.sign(&text).finalize().into_bytes());
        Ok(format!("{text}.{tag}"))
    }

    /// [`Self::reserve`] and [`Self::confirm`] in one step.
    #[cfg(test)]
    fn answer(&self, challenge: &str, nonce: &str, addr: IpAddr, now: u64) -> Result<(), Refusal> {
        self.reserve(challenge, nonce, addr, now)
            .map(|ticket| self.confirm(&ticket))
    }

    /// Writes the book once the crawler took the submission `ticket` stands for.
    pub(crate) fn confirm(&self, _ticket: &Ticket) {
        let guard = self.book.lock().expect("book lock");
        self.persist(&guard);
    }

    /// Gives back the limits a reservation held, as the crawler did not take the submission.
    /// The answer stays used (in memory only, [`MAX_SPENT`] at most), so a proof cannot be
    /// replayed against the crawler.
    pub(crate) fn release(&self, ticket: &Ticket) {
        let mut guard = self.book.lock().expect("book lock");
        let book = &mut *guard;
        if let Some(until) = book.solved.remove(&ticket.id)
            && book.spent.len() < MAX_SPENT
        {
            book.spent.insert(ticket.id.clone(), until);
        }
        if let Some(times) = book.by_address.get_mut(&ticket.hash) {
            if let Some(i) = times.iter().position(|t| *t == ticket.at) {
                times.remove(i);
            }
            if times.is_empty() {
                book.by_address.remove(&ticket.hash);
            }
        }
        if let Some(i) = book.node.iter().position(|t| *t == ticket.at) {
            book.node.remove(i);
        }
    }

    /// Checks the signed `challenge` and the `nonce` answering it for `addr`. A correct answer
    /// within the limits is reserved in memory: its id and the time count at once, so parallel
    /// requests cannot spend one proof or the caps twice. The caller then [`Self::confirm`]s
    /// (the file is written) or [`Self::release`]s the ticket. A declined answer stores nothing.
    pub(crate) fn reserve(
        &self,
        challenge: &str,
        nonce: &str,
        addr: IpAddr,
        now: u64,
    ) -> Result<Ticket, Refusal> {
        // Bounded before any hashing: a wrong guess stays cheap for the node.
        if challenge.len() > MAX_CHALLENGE_BYTES {
            return Err(Refusal::Invalid);
        }
        if nonce.len() > MAX_NONCE_BYTES {
            return Err(Refusal::WrongAnswer);
        }
        let key = address_key(addr);
        let parts: Vec<&str> = challenge.split('.').collect();
        let [version, id, bits, expiry, address, tag] = parts[..] else {
            return Err(Refusal::Invalid);
        };
        let signed = challenge
            .rsplit_once('.')
            .map(|(text, _)| text)
            .ok_or(Refusal::Invalid)?;
        let tag = URL_SAFE_NO_PAD.decode(tag).map_err(|_| Refusal::Invalid)?;
        // `verify_slice` compares in constant time.
        if version != "v1" || self.sign(signed).verify_slice(&tag).is_err() {
            return Err(Refusal::Invalid);
        }
        let bits: u32 = bits.parse().map_err(|_| Refusal::Invalid)?;
        let expiry: u64 = expiry.parse().map_err(|_| Refusal::Invalid)?;
        if now >= expiry {
            return Err(Refusal::Expired);
        }
        if address != self.address_tag(&key) {
            return Err(Refusal::WrongAddress);
        }
        let hash = self.address_hash(&key);
        let mut guard = self.book.lock().expect("book lock");
        let book = &mut *guard;
        // A used id is signed and was kept for an accepted answer, so a repeat names the real
        // reason even while the address's raised difficulty would decline it too.
        if book.solved.contains_key(id) || book.spent.contains_key(id) {
            return Err(Refusal::Replayed);
        }
        if bits < self.required_bits(book, &hash, now) {
            return Err(Refusal::TooEasy);
        }
        let digest = Sha256::digest(format!("{challenge}{nonce}"));
        if leading_zero_bits(&digest) < bits {
            return Err(Refusal::WrongAnswer);
        }
        // Expired entries go first, so the maps stay bounded. A declined answer is not stored:
        // it was never accepted, and its repeat meets the same limit.
        book.prune(now);
        if book.by_address.get(&hash).map_or(0, Vec::len) >= self.per_hour {
            return Err(Refusal::AddressLimit);
        }
        if book.node.len() >= self.per_day {
            return Err(Refusal::NodeLimit);
        }
        book.solved.insert(id.to_owned(), expiry);
        book.by_address.entry(hash.clone()).or_default().push(now);
        book.node.push_back(now);
        Ok(Ticket {
            id: id.to_owned(),
            hash,
            at: now,
        })
    }
}

/// The secret in `path` (base64url, 32 bytes); `None` if there is no such file.
fn read_key(path: &Path) -> Result<Option<[u8; 32]>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    URL_SAFE_NO_PAD
        .decode(text.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .map(Some)
        .ok_or_else(|| format!("{}: secret is not 32 bytes", path.display()))
}

/// Zero bits at the start of `bytes`.
fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
        } else {
            return bits + byte.leading_zeros();
        }
    }
    bits
}

fn client_address() -> IpAddr {
    // Without a peer address (a router served bare in tests) every request shares one address.
    client().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

#[derive(Template)]
#[template(path = "submit.html")]
struct SubmitPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    /// The form is shown with this challenge; `None` after an answer.
    challenge: Option<String>,
    outcome: Option<Outcome>,
}

struct Outcome {
    ok: bool,
    message: String,
}

async fn page(
    state: &AppState,
    status: StatusCode,
    challenge: Option<String>,
    outcome: Option<Outcome>,
) -> Response {
    let defaults = state.switch_defaults().await;
    render(
        status,
        &SubmitPage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            challenge,
            outcome,
        },
    )
}

pub(crate) async fn form(State(state): State<AppState>) -> Response {
    match state.submissions.issue(client_address(), unix_now()) {
        Ok(challenge) => page(&state, StatusCode::OK, Some(challenge), None).await,
        Err(err) => {
            tracing::error!("submit challenge: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct SubmitForm {
    url: String,
    challenge: String,
    nonce: String,
}

pub(crate) async fn submit(
    State(state): State<AppState>,
    Form(form): Form<SubmitForm>,
) -> Response {
    let url = form.url.trim();
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        let message = "Enter one address of at most 2,048 characters.";
        return refused(&state, StatusCode::BAD_REQUEST, message).await;
    }
    // Before the proof is looked at, so a mistyped address costs the submitter nothing.
    if let Err(reason) = check_url(url) {
        let message = format!("Refused: {reason}.");
        return refused(&state, StatusCode::BAD_REQUEST, &message).await;
    }
    let ticket =
        match state
            .submissions
            .reserve(&form.challenge, &form.nonce, client_address(), unix_now())
        {
            Ok(ticket) => ticket,
            Err(refusal) => return refused(&state, refusal.status(), refusal.message()).await,
        };
    let reservation = Reservation {
        submissions: &state.submissions,
        ticket,
        confirmed: false,
    };
    let (status, message) = send_to_crawler(&state, url).await;
    let ok = status == StatusCode::OK;
    // Only a queued submission counts against the limits and is written to the book; any other
    // outcome, or a dropped request, releases the reservation.
    if ok {
        reservation.confirm();
    } else {
        drop(reservation);
    }
    page(&state, status, None, Some(Outcome { ok, message })).await
}

/// Why the crawler would refuse `raw` whatever DNS says: not an http(s) address, with
/// credentials, or a host that names this machine or a private range.
fn check_url(raw: &str) -> Result<(), &'static str> {
    let url = reqwest::Url::parse(raw).map_err(|_| "not a web address")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https addresses are taken");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("an address with a user name or password is not taken");
    }
    let host = url.host_str().ok_or("the address has no host")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err("the address names this machine");
    }
    let private_v4 = |ip: Ipv4Addr| {
        ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
    };
    let private = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => private_v4(ip),
        Ok(IpAddr::V6(ip)) => {
            ip.to_ipv4_mapped().is_some_and(private_v4)
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                // Unique local fc00::/7 and link local fe80::/10.
                || matches!(ip.segments()[0], 0xfc00..=0xfdff | 0xfe80..=0xfebf)
        }
        Err(_) => false,
    };
    if private {
        return Err("the address is in a private range");
    }
    Ok(())
}

async fn refused(state: &AppState, status: StatusCode, message: &str) -> Response {
    let outcome = Outcome {
        ok: false,
        message: message.to_owned(),
    };
    page(state, status, None, Some(outcome)).await
}

/// Posts `url` to the crawler's `/seeds`: 202 queued, 400 refused, 503 busy.
async fn send_to_crawler(state: &AppState, url: &str) -> (StatusCode, String) {
    let endpoint = state
        .crawler
        .join("seeds")
        .expect("a fixed relative path joins a base URL, checked by `new`");
    let sent = state
        .http
        .post(endpoint)
        .timeout(CRAWLER_TIMEOUT)
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await;
    match sent.map(|response| response.status()) {
        Ok(StatusCode::ACCEPTED) => (
            StatusCode::OK,
            "Queued: the crawler will fetch the page and follow its links.".to_owned(),
        ),
        Ok(StatusCode::BAD_REQUEST) => (
            StatusCode::BAD_REQUEST,
            "Refused: the crawler takes only http and https addresses it may crawl.".to_owned(),
        ),
        Ok(StatusCode::SERVICE_UNAVAILABLE) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "The crawler is busy. Try again later.".to_owned(),
        ),
        Ok(other) => {
            tracing::warn!("crawler answered {other} to a submitted seed");
            (
                StatusCode::BAD_GATEWAY,
                "The crawler gave an unexpected answer.".to_owned(),
            )
        }
        Err(err) => {
            tracing::warn!("crawler unavailable: {}", err.without_url());
            (
                StatusCode::BAD_GATEWAY,
                "The crawler is not reachable.".to_owned(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    const OTHER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
    const NOW: u64 = 1_000_000;

    fn submissions(bits: u32, per_hour: usize, per_day: usize) -> Submissions {
        let config = Config {
            submit_bits: bits,
            submit_per_hour: per_hour,
            submit_per_day: per_day,
            ..Config::new("http://e:1", "http://c:1")
        };
        Submissions::new(&config).unwrap()
    }

    /// The smallest nonce answering `challenge`, as the browser finds it.
    fn solve(challenge: &str) -> String {
        let bits: u32 = challenge.split('.').nth(2).unwrap().parse().unwrap();
        (0u64..)
            .map(|n| n.to_string())
            .find(|nonce| leading_zero_bits(&Sha256::digest(format!("{challenge}{nonce}"))) >= bits)
            .unwrap()
    }

    fn bits_of(challenge: &str) -> u32 {
        challenge.split('.').nth(2).unwrap().parse().unwrap()
    }

    fn accept(s: &Submissions, addr: IpAddr, now: u64) -> Result<(), Refusal> {
        let challenge = s.issue(addr, now).unwrap();
        s.answer(&challenge, &solve(&challenge), addr, now)
    }

    #[test]
    fn leading_zero_bits_counts_across_bytes() {
        assert_eq!(leading_zero_bits(&[0x80]), 0);
        assert_eq!(leading_zero_bits(&[0x00, 0x10]), 11);
        assert_eq!(leading_zero_bits(&[0x00, 0x00]), 16);
    }

    #[test]
    fn a_signed_challenge_answered_correctly_is_accepted_and_issuing_stores_nothing() {
        let s = submissions(6, 3, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        s.issue(ME, NOW).unwrap();
        {
            let book = s.book.lock().unwrap();
            assert!(book.solved.is_empty() && book.by_address.is_empty() && book.node.is_empty());
        }
        assert_eq!(bits_of(&challenge), 6);
        assert_eq!(s.answer(&challenge, &solve(&challenge), ME, NOW), Ok(()));
    }

    #[test]
    fn a_wrong_nonce_a_forged_field_and_an_expired_challenge_are_declined() {
        let s = submissions(8, 3, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        let nonce = solve(&challenge);
        let wrong = (0u64..)
            .map(|n| n.to_string())
            .find(|n| leading_zero_bits(&Sha256::digest(format!("{challenge}{n}"))) < 8)
            .unwrap();
        assert_eq!(
            s.answer(&challenge, &wrong, ME, NOW),
            Err(Refusal::WrongAnswer)
        );
        // An easier difficulty in the text breaks the signature.
        let forged = challenge.replacen(".8.", ".1.", 1);
        assert_eq!(
            s.answer(&forged, &solve(&forged), ME, NOW),
            Err(Refusal::Invalid)
        );
        assert_eq!(s.answer("garbage", "1", ME, NOW), Err(Refusal::Invalid));
        // Another node's secret does not verify.
        let other = submissions(8, 3, 50).issue(ME, NOW).unwrap();
        assert_eq!(
            s.answer(&other, &solve(&other), ME, NOW),
            Err(Refusal::Invalid)
        );
        let late = NOW + EXPIRY_SECS;
        assert_eq!(
            s.answer(&challenge, &nonce, ME, late),
            Err(Refusal::Expired)
        );
        assert_eq!(s.answer(&challenge, &nonce, ME, late - 1), Ok(()));
    }

    #[test]
    fn a_challenge_belongs_to_the_address_it_was_issued_to_and_a_v6_64_counts_as_one() {
        let s = submissions(4, 3, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        assert_eq!(
            s.answer(&challenge, &solve(&challenge), OTHER, NOW),
            Err(Refusal::WrongAddress)
        );
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let challenge = s.issue(a, NOW).unwrap();
        assert_eq!(s.answer(&challenge, &solve(&challenge), b, NOW), Ok(()));
    }

    #[test]
    fn a_solved_id_is_declined_the_second_time_until_it_expires() {
        let s = submissions(4, 10, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        let nonce = solve(&challenge);
        assert_eq!(s.answer(&challenge, &nonce, ME, NOW), Ok(()));
        // Straight after, the address's difficulty has risen too, but the replay is the reason
        // named (a reloaded result page).
        assert_eq!(
            s.answer(&challenge, &nonce, ME, NOW + 1),
            Err(Refusal::Replayed)
        );
        // Two minutes on the difficulty is back at the base, and the cached id declines it.
        assert_eq!(
            s.answer(&challenge, &nonce, ME, NOW + RECENT_SECS),
            Err(Refusal::Replayed)
        );
        // At its expiry the challenge fails on that, and its id leaves the cache with the next
        // correct answer.
        assert_eq!(
            s.answer(&challenge, &nonce, ME, NOW + EXPIRY_SECS),
            Err(Refusal::Expired)
        );
        let later = NOW + EXPIRY_SECS;
        assert_eq!(accept(&s, OTHER, later), Ok(()));
        assert!(
            !s.book
                .lock()
                .unwrap()
                .solved
                .contains_key(challenge.split('.').nth(1).unwrap())
        );
    }

    #[test]
    fn each_accepted_submission_within_two_minutes_adds_a_bit_and_it_fades() {
        let s = submissions(4, 10, 50);
        let mut seen = Vec::new();
        for i in 0..3 {
            let challenge = s.issue(ME, NOW + i).unwrap();
            seen.push(bits_of(&challenge));
            s.answer(&challenge, &solve(&challenge), ME, NOW + i)
                .unwrap();
        }
        assert_eq!(seen, [4, 5, 6]);
        assert_eq!(bits_of(&s.issue(OTHER, NOW + 3).unwrap()), 4);
        assert_eq!(bits_of(&s.issue(ME, NOW + 3).unwrap()), 7);
        // Past two minutes from the last one the base is back.
        assert_eq!(bits_of(&s.issue(ME, NOW + 2 + RECENT_SECS).unwrap()), 4);
        // A harder expiry is given for the harder work.
        let hard = s.issue(ME, NOW + 3).unwrap();
        let expiry: u64 = hard.split('.').nth(3).unwrap().parse().unwrap();
        assert_eq!(expiry, NOW + 3 + EXPIRY_SECS + 3 * EXPIRY_PER_BIT_SECS);
    }

    #[test]
    fn a_challenge_issued_before_a_submission_is_too_easy_after_it() {
        let s = submissions(4, 10, 50);
        let first = s.issue(ME, NOW).unwrap();
        let second = s.issue(ME, NOW).unwrap();
        assert_eq!(s.answer(&first, &solve(&first), ME, NOW), Ok(()));
        assert_eq!(
            s.answer(&second, &solve(&second), ME, NOW),
            Err(Refusal::TooEasy)
        );
    }

    #[test]
    fn three_an_hour_per_address_and_fifty_a_day_per_node() {
        let s = submissions(1, 3, 5);
        for i in 0..3 {
            assert_eq!(accept(&s, ME, NOW + i * 200), Ok(()));
        }
        assert_eq!(accept(&s, ME, NOW + 700), Err(Refusal::AddressLimit));
        // A refused answer leaves no submission time: the hour passes from the third one.
        assert_eq!(accept(&s, ME, NOW + 400 + HOUR_SECS), Ok(()));
        // Node cap: five accepted in the day so far (three, plus one above, plus another address).
        assert_eq!(accept(&s, OTHER, NOW + 400 + HOUR_SECS), Ok(()));
        let third: IpAddr = "192.0.2.3".parse().unwrap();
        assert_eq!(
            accept(&s, third, NOW + 500 + HOUR_SECS),
            Err(Refusal::NodeLimit)
        );
        // A day after, the node takes submissions again.
        assert_eq!(accept(&s, third, NOW + 3 * DAY_SECS), Ok(()));
    }

    /// An empty directory of its own, removed by the caller.
    fn data_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("myriad-submit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stored(dir: &std::path::Path, bits: u32, per_hour: usize) -> Submissions {
        let config = Config {
            submit_bits: bits,
            submit_per_hour: per_hour,
            data_dir: Some(dir.display().to_string()),
            ..Config::new("http://e:1", "http://c:1")
        };
        Submissions::new(&config).unwrap()
    }

    #[test]
    fn nothing_is_written_until_a_correct_answer_and_the_file_holds_no_address() {
        let dir = data_dir("write");
        let file = dir.join("submissions.json");
        let s = stored(&dir, 4, 3);
        let challenge = s.issue(ME, unix_now()).unwrap();
        s.issue(ME, unix_now()).unwrap();
        assert!(common::store::read(&file).unwrap().is_none());
        let wrong = (0u64..)
            .map(|n| n.to_string())
            .find(|n| leading_zero_bits(&Sha256::digest(format!("{challenge}{n}"))) < 4)
            .unwrap();
        assert!(s.answer(&challenge, &wrong, ME, unix_now()).is_err());
        assert!(common::store::read(&file).unwrap().is_none());
        s.answer(&challenge, &solve(&challenge), ME, unix_now())
            .unwrap();
        let text = String::from_utf8(common::store::read(&file).unwrap().unwrap()).unwrap();
        assert!(!text.contains("192.0.2.1") && !text.contains(&s.address_tag(&ME)));
        let key = std::fs::read_to_string(dir.join("submit.key")).unwrap();
        assert!(!text.contains(key.trim()) && !text.contains("secret"));
        let stored: Book = serde_json::from_str(&text).unwrap();
        assert_eq!(stored.by_address.len(), 1);
        assert_eq!(stored.solved.len(), 1);
        assert_eq!(stored.node.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("submit.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_key_file_starts_fresh_and_a_new_key_is_kept() {
        let dir = data_dir("nokey");
        let now = unix_now();
        let s = stored(&dir, 1, 1);
        let first = s.issue(ME, now).unwrap();
        assert_eq!(s.answer(&first, &solve(&first), ME, now), Ok(()));
        drop(s);
        let key = std::fs::read_to_string(dir.join("submit.key")).unwrap();
        std::fs::remove_file(dir.join("submit.key")).unwrap();

        let s = stored(&dir, 1, 1);
        assert_ne!(
            std::fs::read_to_string(dir.join("submit.key")).unwrap(),
            key
        );
        // The old limits are gone, and the old challenge no longer verifies.
        assert_eq!(bits_of(&s.issue(ME, now).unwrap()), 1);
        assert_eq!(accept(&s, ME, now), Ok(()));
        assert_eq!(
            s.answer(&first, &solve(&first), ME, now),
            Err(Refusal::Invalid)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_limits_and_solved_ids_survive_a_restart_and_expired_entries_are_dropped() {
        let dir = data_dir("restart");
        let now = unix_now();
        let s = stored(&dir, 1, 2);
        let first = s.issue(ME, now).unwrap();
        assert_eq!(s.answer(&first, &solve(&first), ME, now), Ok(()));
        let second = s.issue(ME, now).unwrap();
        assert_eq!(s.answer(&second, &solve(&second), ME, now), Ok(()));
        let open = s.issue(ME, now).unwrap();
        drop(s);

        let s = stored(&dir, 1, 2);
        // The hourly limit holds, and the difficulty is still raised.
        assert_eq!(bits_of(&s.issue(ME, now).unwrap()), 3);
        assert_eq!(
            accept(&s, ME, now + RECENT_SECS),
            Err(Refusal::AddressLimit)
        );
        // A challenge signed before the restart verifies, and an answered id is declined.
        assert_eq!(
            s.answer(&first, &solve(&first), ME, now + RECENT_SECS),
            Err(Refusal::Replayed)
        );
        assert_eq!(
            s.answer(&open, &solve(&open), ME, now + RECENT_SECS),
            Err(Refusal::AddressLimit)
        );
        drop(s);

        // Past the hour and the challenges' expiry, the file's entries are dropped on load.
        let late = unix_now() + 3 * DAY_SECS;
        let mut book: Book = common::store::read_json(&dir.join("submissions.json"))
            .unwrap()
            .unwrap();
        book.prune(late);
        assert!(book.solved.is_empty() && book.by_address.is_empty());
        assert!(book.node.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_file_fails_startup_and_no_data_dir_keeps_memory_only() {
        let dir = data_dir("broken");
        stored(&dir, 1, 1);
        common::store::write(&dir.join("submissions.json"), b"{").unwrap();
        let config = Config {
            data_dir: Some(dir.display().to_string()),
            ..Config::new("http://e:1", "http://c:1")
        };
        let err = Submissions::new(&config).err().unwrap();
        assert!(err.contains("submissions.json"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(accept(&submissions(1, 3, 50), ME, NOW), Ok(()));
    }

    #[test]
    fn an_answer_a_limit_declines_is_neither_stored_nor_written() {
        let dir = data_dir("declined");
        let file = dir.join("submissions.json");
        let now = unix_now();
        let s = stored(&dir, 1, 1);
        assert_eq!(accept(&s, ME, now), Ok(()));
        let before = common::store::read(&file).unwrap().unwrap();
        for _ in 0..5 {
            let challenge = s.issue(ME, now + RECENT_SECS).unwrap();
            assert_eq!(
                s.answer(&challenge, &solve(&challenge), ME, now + RECENT_SECS),
                Err(Refusal::AddressLimit)
            );
        }
        {
            let book = s.book.lock().unwrap();
            assert_eq!(book.solved.len(), 1);
            assert!(book.spent.is_empty());
        }
        // The blocking write, if any, would have finished by now.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(common::store::read(&file).unwrap().unwrap(), before);
        // Declined again with the same proof: it meets the limit, not a replay entry.
        let challenge = s.issue(ME, now + RECENT_SECS).unwrap();
        let nonce = solve(&challenge);
        for _ in 0..2 {
            assert_eq!(
                s.answer(&challenge, &nonce, ME, now + RECENT_SECS),
                Err(Refusal::AddressLimit)
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_reservation_counts_at_once_and_is_written_only_when_confirmed() {
        let dir = data_dir("reserve");
        let file = dir.join("submissions.json");
        let now = unix_now();
        let s = stored(&dir, 1, 1);
        let challenge = s.issue(ME, now).unwrap();
        let nonce = solve(&challenge);
        let ticket = s.reserve(&challenge, &nonce, ME, now).unwrap();
        // A parallel answer sees the reserved id and the used hourly slot.
        assert_eq!(
            s.reserve(&challenge, &nonce, ME, now).err(),
            Some(Refusal::Replayed)
        );
        assert_eq!(
            accept(&s, ME, now + RECENT_SECS),
            Err(Refusal::AddressLimit)
        );
        assert!(common::store::read(&file).unwrap().is_none());
        s.confirm(&ticket);
        let stored: Book = common::store::read_json(&file).unwrap().unwrap();
        assert_eq!((stored.solved.len(), stored.node.len()), (1, 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_released_reservation_frees_the_limits_but_the_proof_stays_used() {
        let s = submissions(1, 1, 1);
        let challenge = s.issue(ME, NOW).unwrap();
        let nonce = solve(&challenge);
        let ticket = s.reserve(&challenge, &nonce, ME, NOW).unwrap();
        s.release(&ticket);
        {
            let book = s.book.lock().unwrap();
            assert!(book.solved.is_empty() && book.by_address.is_empty() && book.node.is_empty());
            assert_eq!(book.spent.len(), 1);
        }
        assert_eq!(bits_of(&s.issue(ME, NOW).unwrap()), 1);
        assert_eq!(
            s.reserve(&challenge, &nonce, ME, NOW).err(),
            Some(Refusal::Replayed)
        );
        // The hourly and the daily slot are free again for a new proof.
        assert_eq!(accept(&s, ME, NOW + 1), Ok(()));
        // The memory-only entries are never serialised and expire.
        let book = s.book.lock().unwrap();
        assert!(!serde_json::to_string(&*book).unwrap().contains("spent"));
        let mut book = book.clone();
        book.prune(NOW + 3 * DAY_SECS);
        assert!(book.spent.is_empty());
    }

    #[test]
    fn a_dropped_reservation_is_released_and_a_confirmed_one_is_kept() {
        let s = submissions(1, 2, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        let ticket = s.reserve(&challenge, &solve(&challenge), ME, NOW).unwrap();
        // The request future dropped during the crawler call.
        drop(Reservation {
            submissions: &s,
            ticket,
            confirmed: false,
        });
        assert_eq!(accept(&s, ME, NOW + 1), Ok(()));

        let challenge = s.issue(ME, NOW + 2).unwrap();
        let ticket = s
            .reserve(&challenge, &solve(&challenge), ME, NOW + 2)
            .unwrap();
        Reservation {
            submissions: &s,
            ticket,
            confirmed: false,
        }
        .confirm();
        let challenge = s.issue(ME, NOW + 3).unwrap();
        assert_eq!(
            s.reserve(&challenge, &solve(&challenge), ME, NOW + 3).err(),
            Some(Refusal::AddressLimit)
        );
    }

    #[test]
    fn a_long_nonce_or_challenge_is_declined_before_any_hashing() {
        let s = submissions(1, 3, 50);
        let challenge = s.issue(ME, NOW).unwrap();
        let long = "1".repeat(MAX_NONCE_BYTES + 1);
        assert_eq!(
            s.answer(&challenge, &long, ME, NOW),
            Err(Refusal::WrongAnswer)
        );
        let padded = format!("{challenge}{}", "x".repeat(MAX_CHALLENGE_BYTES));
        assert_eq!(s.answer(&padded, "1", ME, NOW), Err(Refusal::Invalid));
        // The longest nonce a browser makes is still taken.
        assert_eq!(s.answer(&challenge, &solve(&challenge), ME, NOW), Ok(()));
    }

    #[test]
    fn a_book_with_times_at_the_edge_of_u64_prunes_without_overflow() {
        let mut book = Book::default();
        book.by_address.insert("a".to_owned(), vec![u64::MAX]);
        book.node.push_back(u64::MAX);
        book.prune(NOW);
        assert_eq!((book.by_address.len(), book.node.len()), (1, 1));
        assert_eq!(Submissions::recent(&book, "a", NOW), 1);
    }

    #[test]
    fn the_address_tag_is_keyed_by_the_nodes_secret() {
        let (a, b) = (submissions(1, 3, 50), submissions(1, 3, 50));
        assert_ne!(a.address_tag(&ME), b.address_tag(&ME));
        assert_ne!(a.address_tag(&ME), a.address_tag(&OTHER));
        let unkeyed = Sha256::digest(format!("myriad submit address v1\n{ME}"));
        assert_ne!(a.address_tag(&ME), URL_SAFE_NO_PAD.encode(&unkeyed[..8]));
    }

    #[test]
    fn check_url_refuses_what_the_crawler_would_without_asking_dns() {
        for ok in [
            "https://example.org/",
            "http://example.org:8080/a?b=1#c",
            "http://93.184.216.34/",
            "http://[2606:4700::1111]/",
        ] {
            assert_eq!(check_url(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "example.org",
            "ftp://example.org/",
            "javascript:alert(1)",
            "https://user:pw@example.org/",
            "https://user@example.org/",
            "http://localhost/",
            "http://LOCALHOST./",
            "http://app.localhost/",
            "http://127.0.0.1/",
            "http://0x7f.1/",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:10.0.0.1]/",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }
}
