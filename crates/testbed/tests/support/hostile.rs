//! Helpers of `adversarial.rs` and `partition.rs`: documents planted in a node's index, compose
//! commands, and raw HTTP from a one-off container on compose's `federation` network.
//!
//! Compose publishes no engine's federation port 29174 (only `make up-node` does), so requests to
//! it are built and signed here and sent by bash's `/dev/tcp` in a container of the Makefile's
//! helper image on `federation`. Each such container is a fresh address there, so its requests
//! use no real peer's per-IP budget.

use std::io::{Seek, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;

use common::{FederationRequest, IngestDocument, Language, signing};

use super::taggers::root;
use super::{Node, client};

/// Compose's `federation` network (project `myriad`).
pub const NETWORK: &str = "myriad_federation";
pub const FEDERATION_PORT: u16 = 29174;

/// The Makefile's `HELPER_IMAGE`, which `make up` already pulled; bash and coreutils are all a
/// probe needs.
pub fn image() -> String {
    std::env::var("HELPER_IMAGE").unwrap_or_else(|_| "debian:bookworm-slim".to_owned())
}

// --- documents -------------------------------------------------------------------------------

/// `prefix` and 16 random hex digits: one index token no other document holds, also across runs
/// on the same nodes.
pub fn token(prefix: &str) -> String {
    format!("{prefix}{:016x}", getrandom::u64().unwrap())
}

pub fn document(url: &str, title: &str, text: &str, description: Option<&str>) -> IngestDocument {
    IngestDocument {
        url: url.to_owned(),
        title: title.to_owned(),
        text: text.to_owned(),
        snippet_text: text.to_owned(),
        description: description.map(str::to_owned),
        language: Some(Language::En),
        max_snippet_chars: None,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

/// `POST /documents` on `node`'s public index; the status.
pub async fn try_ingest(node: &Node, document: &IngestDocument) -> reqwest::StatusCode {
    client()
        .post(format!("{}/documents", node.index()))
        .json(document)
        .send()
        .await
        .unwrap()
        .status()
}

pub async fn ingest(node: &Node, document: &IngestDocument) {
    let status = try_ingest(node, document).await;
    assert!(
        status.is_success(),
        "node {}: ingest {}: {status}",
        node.number,
        document.url
    );
}

/// Text of `length` words holding `token` `times` times.
pub fn probe_text(token: &str, times: usize, length: usize) -> String {
    let mut words = vec![token; times];
    words.resize(length, "filler");
    words.join(" ")
}

/// A URL on a generated host whose re-fetch check is unverifiable: the path is robots.txt,
/// which is not HTML, so a planted peer result changes no peer weight and sends no request off
/// the testbed. `host` must not be one of the re-fetching node's own crawl hosts, whose crawler
/// requests `crawl.rs` checks against the manifest.
pub fn unverifiable_url(host: &str, tag: &str, n: &str) -> String {
    format!("http://{host}:29900/robots.txt?adv={tag}&n={n}")
}

// --- compose ---------------------------------------------------------------------------------

/// `docker compose -f <root>/docker-compose.yml <args>`; whether it succeeded, and its stderr.
pub fn compose(args: &[&str]) -> (bool, String) {
    let output = Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Polls `url` (with the maintainer token when `bearer`) until it answers 2xx; fails after
/// `limit`.
pub async fn wait_until_up(url: &str, bearer: Option<&str>, limit: Duration) {
    let start = Instant::now();
    loop {
        let mut request = client().get(url).timeout(Duration::from_secs(2));
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if request
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return;
        }
        assert!(start.elapsed() < limit, "{url} not up after {limit:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// --- raw HTTP on the federation network ------------------------------------------------------

/// One request: target host and port on `federation`, and the bytes sent.
pub struct Raw {
    pub host: String,
    pub port: u16,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct Response {
    /// `None` when no connection was made or nothing came back (refused, reset, timed out).
    pub status: Option<u16>,
    /// Names lowercased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn parse(raw: &[u8]) -> Response {
        let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Response {
                status: None,
                headers: Vec::new(),
                body: Vec::new(),
            };
        };
        let head = String::from_utf8_lossy(&raw[..end]);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse().ok());
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
            .collect();
        let mut body = raw[end + 4..].to_vec();
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse::<usize>().ok());
        if let Some(length) = length {
            body.truncate(length);
        }
        Response {
            status,
            headers,
            body,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(have, _)| have == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Reads `host port length` lines, each followed by that many request bytes, and sends each
/// request on its own connection; writes one line per request, the response in base64, empty
/// when no connection was made. `$1` is a Unix second to wait for before the first request (0:
/// none), so several probes can start together.
const SCRIPT: &str = r#"
if [ "$1" -gt 0 ]; then while [ "$(date +%s)" -lt "$1" ]; do sleep 0.02; done; fi
while read -r host port len; do
  dd bs="$len" count=1 iflag=fullblock status=none of=/tmp/request 2>/dev/null
  if { exec 3<>"/dev/tcp/$host/$port"; } 2>/dev/null; then
    cat /tmp/request >&3 2>/dev/null &
    writer=$!
    timeout 20 base64 -w0 <&3 2>/dev/null
    kill "$writer" 2>/dev/null
    wait "$writer" 2>/dev/null
    exec 3<&-
  fi
  echo
done
"#;

/// Starts a probe container that sends `requests` in order, from Unix second `start_at` of the
/// container's clock (0: at once).
pub fn spawn_probe(requests: &[Raw], start_at: u64) -> Child {
    let mut input = tempfile::tempfile().unwrap();
    for request in requests {
        writeln!(
            input,
            "{} {} {}",
            request.host,
            request.port,
            request.bytes.len()
        )
        .unwrap();
        input.write_all(&request.bytes).unwrap();
    }
    input.rewind().unwrap();
    Command::new("docker")
        .args(["run", "--rm", "-i", "--network", NETWORK, &image()])
        .args(["bash", "-c", SCRIPT, "probe", &start_at.to_string()])
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The responses of a probe started with `count` requests.
pub fn probe_responses(child: Child, count: usize) -> Vec<Response> {
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "probe container: {stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), count, "probe output: {stdout} {stderr}");
    lines
        .iter()
        .map(|line| Response::parse(&STANDARD.decode(line.trim()).unwrap()))
        .collect()
}

/// Sends `requests` in order from one probe container.
pub fn probe(requests: &[Raw]) -> Vec<Response> {
    probe_responses(spawn_probe(requests, 0), requests.len())
}

/// Runs bash `script` with `args` in a probe container on `federation`; its standard output.
pub fn probe_script(script: &str, args: &[&str]) -> String {
    let output = Command::new("docker")
        .args(["run", "--rm", "--network", NETWORK, &image()])
        .args(["bash", "-c", script, "probe"])
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "probe container: {stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Unix seconds by the clock the nodes run on, which may differ from the host's (podman VM).
pub fn vm_now() -> u64 {
    let output = Command::new("docker")
        .args(["run", "--rm", &image(), "date", "+%s"])
        .output()
        .unwrap();
    assert!(output.status.success(), "date in a container");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap()
}

pub fn search_body(query: &str, sent_at: u64, nonce: &str) -> Vec<u8> {
    serde_json::to_vec(&FederationRequest {
        query: query.to_owned(),
        sent_at,
        nonce: nonce.to_owned(),
        to: None,
        filters: None,
    })
    .unwrap()
}

/// `POST /federation/search` to engine `number` with `body`, signed by `signer` when given:
/// `Myriad-Key` and `Myriad-Signature` over `signed` (normally `body`) as the engines send them.
pub fn federation_post(number: u16, body: &[u8], signer: Option<(&SigningKey, &[u8])>) -> Raw {
    let host = format!("engine-{number}");
    let mut head = format!(
        "POST /federation/search HTTP/1.1\r\nHost: {host}:{FEDERATION_PORT}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\
         Myriad-Protocol: 1\r\n",
        body.len()
    );
    if let Some((key, signed)) = signer {
        head.push_str(&format!(
            "Myriad-Key: {}\r\nMyriad-Signature: {}\r\n",
            signing::encode_key(&key.verifying_key()),
            signing::sign(key, signed)
        ));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    Raw {
        host,
        port: FEDERATION_PORT,
        bytes,
    }
}

/// A signed federation search of `query` to engine `number`, fresh by `now`.
pub fn signed_search(number: u16, query: &str, now: u64, key: &SigningKey) -> Raw {
    let body = search_body(query, now, &signing::nonce());
    federation_post(number, &body, Some((key, &body)))
}
