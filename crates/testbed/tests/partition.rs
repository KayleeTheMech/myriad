//! Outages on the running nodes: peers stopped and started again, the filter maintainer down; and
//! the slop hosts `filters.rs` culled, seen from nodes 1 and 2. Run by `make feature-test`.
//!
//! Cargo runs test binaries alphabetically, so this one runs after `filters.rs`, whose culls
//! `culled_slop_hosts_are_dropped_or_badged_on_nodes_1_and_2` needs, and last, since it stops and
//! starts containers (`docker compose`, as `filters.rs` restarts the crawlers). Every container a
//! test stops is started again when the test ends, also when an assertion fails. The hung-peer
//! test recreates engine-1 with an extra peer and recreates it as before at its end, on the same
//! volume.

mod support;

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use common::{PeerOutcome, SearchResponse};

use support::federation::{LOW_TRUST, all_finished, outcome, search_until_answered};
use support::hostile::{
    FEDERATION_PORT, NETWORK, compose, document, image, ingest, probe_script, token,
    unverifiable_url, wait_until_up,
};
use support::taggers::{
    FILTERS, MAINTAINER, domain_id, engines_have, entries, maintainer_token, release, root,
};
use support::{Host, NODES, client, fetched_entries, node};

/// The first backoff of a peer that did not answer (D0041).
const FIRST_BACKOFF: Duration = Duration::from_secs(30);
/// Allowed beyond the backoff for the containers to start and answer.
const MARGIN: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// Engines poll their subscriptions every 5 s in compose (`MYRIAD_SUBSCRIPTION_POLL_SECS`).
const SUBSCRIPTION_POLL: Duration = Duration::from_secs(5);
const SLOP_HOSTS: [&str; 2] = ["slop-a.test", "slop-b.test"];

/// Runs `docker compose <command> <services>` when dropped: restores what a test stopped or
/// paused, also after a failed assertion.
struct Restore {
    command: &'static str,
    services: &'static [&'static str],
}

impl Drop for Restore {
    fn drop(&mut self) {
        let mut args = vec![self.command];
        args.extend(self.services);
        let (ok, stderr) = compose(&args);
        if !ok {
            eprintln!("docker compose {args:?} failed: {stderr}");
        }
    }
}

fn stop_or_pause(command: &str, services: &[&str]) {
    let mut args = vec![command];
    args.extend(services);
    let (ok, stderr) = compose(&args);
    assert!(ok, "docker compose {args:?}: {stderr}");
}

/// A page only node 1 holds and queries that all find it, each a different string, so no
/// query is answered from a peer cache.
struct Probe {
    token: String,
    url: String,
}

impl Probe {
    const QUERIES: usize = 100;

    async fn plant(prefix: &str) -> Probe {
        let token = token(prefix);
        let url = unverifiable_url("news-b.test", &token, "local");
        let mut words = vec![token.clone()];
        words.extend((0..Self::QUERIES).map(|i| format!("{token}q{i}")));
        let text = words.join(" ");
        ingest(node(1), &document(&url, "Partition probe", &text, None)).await;
        support::searchable(node(1), &token, &url).await;
        Probe { token, url }
    }

    fn query(&self, i: usize) -> String {
        assert!(i < Self::QUERIES);
        format!("{} {}q{i}", self.token, self.token)
    }

    /// Node 1's search of query `i` with low trust on; asserts that the local page is in it.
    async fn search(&self, i: usize) -> SearchResponse {
        let response = node(1).search(&self.query(i), LOW_TRUST).await;
        assert!(
            response.results.iter().any(|r| r.url == self.url),
            "local page missing: {response:#?}"
        );
        response
    }
}

/// Node 1 with both peers answering, the starting state of every outage test.
async fn settled(probe: &Probe) {
    let response = search_until_answered(node(1), &[2, 3], &probe.query(0), LOW_TRUST).await;
    for peer in [2, 3] {
        assert_eq!(
            outcome(&response, peer),
            Some(PeerOutcome::Answered),
            "peer {peer} not answering before the outage: {response:#?}"
        );
    }
}

/// Searches with fresh queries from `first` every 2 s until both peers answer; fails at
/// `deadline`.
async fn answered_again(probe: &Probe, first: usize, deadline: Instant, since: Instant) {
    for i in first.. {
        let response = probe.search(i).await;
        let answered = [2, 3]
            .iter()
            .all(|&peer| outcome(&response, peer) == Some(PeerOutcome::Answered));
        if answered {
            eprintln!(
                "both peers answered again {:?} after the outage began",
                since.elapsed()
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "peers not answered again: {response:#?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn is_down(outcome: Option<PeerOutcome>) -> bool {
    matches!(outcome, Some(PeerOutcome::Error | PeerOutcome::Timeout))
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_1_answers_alone_while_its_peers_are_down_and_asks_them_again_after_the_backoff() {
    all_finished().await;
    let probe = Probe::plant("partdown").await;
    settled(&probe).await;

    let restore = Restore {
        command: "start",
        services: &["engine-2", "engine-3", "web-2", "web-3"],
    };
    stop_or_pause("stop", &["engine-2", "engine-3"]);
    let failed_at = Instant::now();
    let down = probe.search(1).await;
    for peer in [2, 3] {
        assert!(is_down(outcome(&down, peer)), "peer {peer}: {down:#?}");
    }
    let waiting = probe.search(2).await;
    for peer in [2, 3] {
        assert_eq!(
            outcome(&waiting, peer),
            Some(PeerOutcome::BackingOff),
            "peer {peer}: {waiting:#?}"
        );
    }

    drop(restore);
    for port in [29183, 29193] {
        let health = format!("http://localhost:{port}/health");
        wait_until_up(&health, None, START_TIMEOUT).await;
    }
    let deadline = (failed_at + FIRST_BACKOFF).max(Instant::now()) + MARGIN;
    answered_again(&probe, 3, deadline, failed_at).await;
}

/// The one-off peer on `federation` that accepts connections and never answers; also its DNS name.
const HUNG_PEER: &str = "myriad-hung-peer";
/// The engine's default `MYRIAD_PEER_TIMEOUT_MS`; compose sets none.
const PEER_TIMEOUT: Duration = Duration::from_millis(800);
/// Allowed beyond the peer timeout for the local search and the published port.
const ANSWER_MARGIN: Duration = Duration::from_secs(2);

/// Accepts every connection on 29174 and holds it open, never reading or writing. Perl is in
/// `debian:bookworm-slim` (perl-base); bash's `/dev/tcp` can only connect.
const HUNG_LISTENER: &str = "use Socket; socket(my $s, PF_INET, SOCK_STREAM, 0) or die \"socket: $!\"; \
    setsockopt($s, SOL_SOCKET, SO_REUSEADDR, 1) or die \"setsockopt: $!\"; \
    bind($s, sockaddr_in(29174, INADDR_ANY)) or die \"bind: $!\"; listen($s, 128) or die \"listen: $!\"; \
    my @held; while (accept(my $c, $s)) { push @held, $c }";

/// Connects to `$1` on 29174, retrying while it starts; prints `held` if the connection stays open
/// and silent for 3 s (124 is `timeout`'s status), `closed` if it ends, `refused` if none is made.
const HUNG_CHECK: &str = r#"
for i in $(seq 50); do
  if { exec 3<>"/dev/tcp/$1/29174"; } 2>/dev/null; then
    timeout 3 cat <&3 >/dev/null
    if [ $? -eq 124 ]; then echo held; else echo closed; fi
    exit 0
  fi
  sleep 0.2
done
echo refused
"#;

/// `docker <args>` with `env` added; standard output, or standard error on failure.
fn docker(args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let output = Command::new("docker")
        .args(args)
        .envs(env.iter().copied())
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// `docker compose` on the file `hostile::compose` uses; standard output, failing on an error.
fn compose_output(args: &[&str]) -> String {
    let file = format!("{}/docker-compose.yml", root());
    let mut all = vec!["compose", "-f", &file];
    all.extend(args);
    docker(&all, &[]).unwrap_or_else(|err| panic!("docker {all:?}: {err}"))
}

/// `MYRIAD_PEERS` and `MYRIAD_SUBSCRIPTIONS` of the running engine-1, as `make up` set them; the
/// test process does not have the Makefile's `MYRIAD_PEERS_1`.
fn engine_1_env() -> (String, String) {
    let var = |name: &str| engine_1_var(name).unwrap_or_else(|| panic!("engine-1 has no {name}"));
    (var("MYRIAD_PEERS"), var("MYRIAD_SUBSCRIPTIONS"))
}

/// A variable of the running engine-1's environment.
fn engine_1_var(name: &str) -> Option<String> {
    let id = compose_output(&["ps", "-q", "engine-1"]);
    let inspect = docker(&["inspect", id.trim()], &[])
        .unwrap_or_else(|err| panic!("docker inspect engine-1: {err}"));
    let inspect: Value = serde_json::from_str(&inspect).unwrap();
    let env = inspect[0]["Config"]["Env"].as_array().unwrap();
    env.iter()
        .filter_map(Value::as_str)
        .find_map(|entry| entry.strip_prefix(name)?.strip_prefix('='))
        .map(str::to_owned)
}

/// Recreates engine-1 alone, as `make up` starts it but with `peers` and `subscriptions`. Its
/// named volume `engine-data-1` (node key, peers.json) stays; its log goes with the container.
/// `MYRIAD_ROOT` is carried over, or node 1 would come back without being the community's root
/// for the later `pyramid` tests.
fn recreate_engine_1(peers: &str, subscriptions: &str) -> Result<String, String> {
    let file = format!("{}/docker-compose.yml", root());
    let community_root = engine_1_var("MYRIAD_ROOT").unwrap_or_default();
    docker(
        &[
            "compose",
            "-f",
            &file,
            "up",
            "-d",
            "--no-deps",
            "--no-build",
            "--force-recreate",
            "engine-1",
        ],
        &[
            ("MYRIAD_PEERS_1", peers),
            ("MYRIAD_SUBSCRIPTIONS_1", subscriptions),
            ("MYRIAD_ROOT", &community_root),
        ],
    )
}

/// SHA-256 of engine-1's node key, which lives in its volume.
fn engine_1_key_digest() -> String {
    compose_output(&["exec", "-T", "engine-1", "sha256sum", "/data/node.key"])
}

/// Recreating engine-1 drops its log before the Makefile's sentinel check reads it, so the log
/// is checked for the sentinel query here first.
fn assert_sentinel_not_in_engine_1_log() {
    let Ok(sentinel) = std::env::var("MYRIAD_SENTINEL") else {
        eprintln!("MYRIAD_SENTINEL not set (not run by the Makefile): engine-1's log not checked");
        return;
    };
    let logs = compose_output(&["logs", "--no-color", "engine-1"]);
    assert!(
        !logs.contains(&sentinel),
        "sentinel query found in engine-1's log"
    );
}

/// Recreates engine-1 with its environment from before the test and removes the hung peer when
/// dropped, also after a failed assertion.
struct RestoreEngine1 {
    peers: String,
    subscriptions: String,
}

impl Drop for RestoreEngine1 {
    fn drop(&mut self) {
        if let Err(err) = recreate_engine_1(&self.peers, &self.subscriptions) {
            eprintln!("recreating engine-1 as before failed: {err}");
        }
        if let Err(err) = docker(&["rm", "-f", HUNG_PEER], &[]) {
            eprintln!("removing {HUNG_PEER} failed: {err}");
        }
    }
}

fn peer_outcome(response: &SearchResponse, url: &str) -> Option<PeerOutcome> {
    response
        .peers
        .iter()
        .find(|p| p.url == url)
        .map(|p| p.outcome)
}

/// A peer that accepts the connection and never answers (D0022), a one-off container rather
/// than a paused engine: `docker compose pause` on podman 5.6 left the engine frozen after
/// `unpause`. Node 1, recreated with it as an extra low-trust peer, answers with its own page
/// within its peer timeout and reports the peer as timed out, then as backing off. Engine-1 is
/// recreated as before afterwards, with the same node key. Named to run last in this file.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_1_answers_within_its_peer_timeout_while_a_peer_hangs_and_reports_the_timeout() {
    all_finished().await;
    let probe = Probe::plant("parthung").await;
    assert_sentinel_not_in_engine_1_log();
    let (peers, subscriptions) = engine_1_env();
    let key = engine_1_key_digest();
    let restore = RestoreEngine1 {
        peers: peers.clone(),
        subscriptions: subscriptions.clone(),
    };

    // A container left by an aborted run would hold the name.
    let _ = docker(&["rm", "-f", HUNG_PEER], &[]);
    let image = image();
    docker(
        &[
            "run",
            "-d",
            "--rm",
            "--name",
            HUNG_PEER,
            "--network",
            NETWORK,
            &image,
            "perl",
            "-e",
            HUNG_LISTENER,
        ],
        &[],
    )
    .unwrap_or_else(|err| panic!("starting {HUNG_PEER}: {err}"));
    let check = probe_script(HUNG_CHECK, &[HUNG_PEER]);
    assert_eq!(
        check.trim(),
        "held",
        "{HUNG_PEER} must accept and stay silent"
    );

    let hung_url = format!("http://{HUNG_PEER}:{FEDERATION_PORT}");
    let entry = format!("{hung_url} low");
    let with_hung = if peers.is_empty() {
        entry
    } else {
        format!("{peers},{entry}")
    };
    recreate_engine_1(&with_hung, &subscriptions)
        .unwrap_or_else(|err| panic!("recreating engine-1 with {HUNG_PEER}: {err}"));
    let health = format!("{}/health", node(1).engine());
    wait_until_up(&health, None, START_TIMEOUT).await;
    // Without peers, so the timed search measures the fan-out rather than a cold start.
    node(1)
        .search(&probe.query(0), &[("local_only", "true")])
        .await;

    let started = Instant::now();
    let response = probe.search(1).await;
    let elapsed = started.elapsed();
    assert_eq!(
        peer_outcome(&response, &hung_url),
        Some(PeerOutcome::Timeout),
        "{response:#?}"
    );
    assert!(
        elapsed < PEER_TIMEOUT + ANSWER_MARGIN,
        "answered after {elapsed:?}: {response:#?}"
    );
    let again = probe.search(2).await;
    assert_eq!(
        peer_outcome(&again, &hung_url),
        Some(PeerOutcome::BackingOff),
        "{again:#?}"
    );

    drop(restore);
    wait_until_up(&health, None, START_TIMEOUT).await;
    assert_eq!(
        engine_1_env(),
        (peers, subscriptions),
        "engine-1 not recreated as before"
    );
    assert_eq!(engine_1_key_digest(), key, "engine-1's node key changed");
}

/// The `slop` version each engine holds, by node.
async fn slop_versions() -> Vec<Option<u64>> {
    let mut versions = Vec::new();
    for node in &NODES {
        let filters: Value =
            support::json(client().get(format!("{}/filters", node.engine()))).await;
        versions.push(
            filters["releases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["manifest"]["filter"] == "slop")
                .and_then(|r| r["manifest"]["version"].as_u64()),
        );
    }
    versions
}

/// While filters-1 is down, no release can be fetched and every engine keeps the one it holds;
/// a release built after filters-1 is back reaches every engine.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn engines_keep_their_releases_while_filters_1_is_down_and_catch_up_after() {
    all_finished().await;
    let restore = Restore {
        command: "start",
        services: &["filters-1"],
    };
    stop_or_pause("stop", &["filters-1"]);
    let manifest = client()
        .get(format!("{FILTERS}/filters/slop/manifest"))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    assert!(
        manifest.is_err() || !manifest.as_ref().unwrap().status().is_success(),
        "filters-1 still serves releases: {manifest:?}"
    );
    // Read after any poll that started before the stop has ended: a timed release of filters-1
    // may have come out just before it.
    tokio::time::sleep(SUBSCRIPTION_POLL + Duration::from_secs(2)).await;
    let held = slop_versions().await;
    assert!(held.iter().all(Option::is_some), "{held:?}");
    tokio::time::sleep(3 * SUBSCRIPTION_POLL).await;
    assert_eq!(
        slop_versions().await,
        held,
        "a release changed while filters-1 was down"
    );
    // The nodes still search.
    node(1).search("garden", &[("local_only", "true")]).await;

    drop(restore);
    wait_until_up(&format!("{FILTERS}/health"), None, START_TIMEOUT).await;
    let token = maintainer_token();
    wait_until_up(&format!("{MAINTAINER}/review"), Some(&token), START_TIMEOUT).await;
    let versions = release().await;
    let newest = held.iter().flatten().max().copied().unwrap();
    assert!(versions["slop"] > newest, "{versions:?} vs {held:?}");
    engines_have(&versions).await;
}

fn on_slop_host(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(|host| SLOP_HOSTS.contains(&host)))
        .unwrap_or(false)
}

/// Item 1 of the adversarial suite on the real slop hosts: after `filters.rs` culled them, titles
/// of pages node 3 crawled there show none of their pages on node 1 (low trust on), and on node 2
/// (which trusts node 3 high) only badged as locally blocked (D0003), with node 3 answering.
/// Node 2 can still get them: its answer cache may hold node 3's answers from before the cull.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn culled_slop_hosts_are_dropped_or_badged_on_nodes_1_and_2() {
    all_finished().await;
    let slop = entries("slop").await;
    for host in SLOP_HOSTS {
        assert_eq!(
            slop.get(&domain_id(host)).map(String::as_str),
            Some("cull"),
            "{host} not culled; this test needs filters.rs to have run first"
        );
    }
    // Checked searches by node 1 and node 2; each must check at least one.
    let mut checked = [0usize; 2];
    for host in SLOP_HOSTS {
        for entry in fetched_entries(node(3), &Host::mock(host))
            .await
            .into_iter()
            .take(5)
        {
            // Node 1 asks node 3 only with low trust on; node 2 always.
            for (searcher, peers) in [(node(1), [2, 3]), (node(2), [1, 3])] {
                let switches = if searcher.number == 1 { LOW_TRUST } else { &[] };
                let response =
                    search_until_answered(searcher, &peers, &entry.title, switches).await;
                if outcome(&response, 3) != Some(PeerOutcome::Answered) {
                    continue;
                }
                let shown: Vec<(&str, bool)> = response
                    .results
                    .iter()
                    .chain(&response.low_trust)
                    .filter(|r| on_slop_host(&r.url))
                    .map(|r| (r.url.as_str(), r.blocked))
                    .collect();
                let allowed = searcher.number == 2 && shown.iter().all(|(_, blocked)| *blocked);
                assert!(
                    shown.is_empty() || allowed,
                    "node {}: {shown:?}",
                    searcher.number
                );
                checked[usize::from(searcher.number) - 1] += 1;
            }
        }
    }
    for (number, count) in [1, 2].into_iter().zip(checked) {
        assert!(
            count > 0,
            "node 3 never answered node {number}, so nothing was checked there"
        );
    }
}
