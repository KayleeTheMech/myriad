//! The signed "revoked" answer between real engines: node 2 joins node 1 (the root), the root
//! revokes it, and node 2's next poll gets a 410 it accepts as the root's own. Node 2 is used
//! because `pyramid` leaves node 3 revoked, and a revoked key cannot join again. Node 2 stays
//! revoked afterwards (no way to withdraw a revocation); the later tests use it only for its index.
//! It runs after `pyramid` by name. Start with `make feature-test`.
//!
//! Not covered: a forged or unsigned 410 reaching a member. That needs a fake root on an address
//! the member's `MYRIAD_ROOT` names, and compose fixes that to engine-1; the cases are covered by
//! the engine's unit tests (`only_a_410_the_root_signed_for_this_member_and_request_revokes`).

mod support;

use std::time::{Duration, Instant};

use common::community::CommunityStatus;

use support::taggers::root;
use support::{client, node};

fn engine(n: u16, command: &[&str]) -> String {
    let service = format!("engine-{n}");
    let output = std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(["exec", "-T", service.as_str(), "engine"])
        .args(command)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "engine {command:?} on node {n}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

async fn status(n: u16) -> CommunityStatus {
    support::json(client().get(format!("{}/community/status", node(n).engine()))).await
}

/// Polls node `n`'s status every second for up to `secs` until `done` holds; the last status.
async fn wait_for(n: u16, secs: u64, done: impl Fn(&CommunityStatus) -> bool) -> CommunityStatus {
    let start = Instant::now();
    loop {
        let current = status(n).await;
        if done(&current) || start.elapsed() > Duration::from_secs(secs) {
            return current;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_revoked_member_gets_the_roots_signed_410_and_the_root_counts_its_polls() {
    // A new invite also works if node 2 holds a certificate already (it is still valid).
    let code = engine(1, &["invite", "node"]);
    engine(2, &["join", &code, "--address", "engine-2:29174"]);
    let joined = wait_for(2, 30, |s| s.certificate_expires.is_some()).await;
    assert!(
        joined.certificate_expires.is_some(),
        "node 2 shows no node certificate after joining: {joined:?}"
    );
    assert_eq!(
        joined.certificate_address.as_deref(),
        Some("engine-2:29174")
    );
    assert_eq!(joined.unverified_revocation_answers, 0);
    let key = std::fs::read_to_string(format!("{}/keys/node-2.pub", root())).unwrap();
    let key = key.trim();
    let fingerprint: String = key.chars().take(8).collect();
    // Only node 2 is checked: `pyramid` revoked node 3 earlier, and it keeps polling.
    let before = status(1).await;
    assert!(
        !before
            .revoked_still_polling
            .iter()
            .any(|e| e.fingerprint == fingerprint),
        "the root counts node 2 as revoked before the revocation: {before:?}"
    );

    engine(1, &["revoke", key]);

    // Node 2 polls every 5 s (`MYRIAD_ROOT_POLL_SECS`). Observed: its status stops showing a
    // certificate, which happens when the root's 410 carried a signature that verified.
    let revoked = wait_for(2, 30, |s| s.certificate_expires.is_none()).await;
    assert!(
        revoked.certificate_expires.is_none(),
        "node 2 still shows its certificate 30 s after the revocation: {revoked:?}"
    );
    assert_eq!(
        revoked.unverified_revocation_answers, 0,
        "the root's 410 was counted as unsigned or forged: {revoked:?}"
    );
    assert!(revoked.renewal_due.is_none());

    // Observed at the root: the revoked key, by fingerprint, with a count that rises while node 2
    // keeps polling with the certificate it still holds.
    let entry = |s: &CommunityStatus| {
        s.revoked_still_polling
            .iter()
            .find(|e| e.fingerprint == fingerprint)
            .map(|e| e.count)
    };
    let first = wait_for(1, 30, |s| entry(s).is_some()).await;
    let first_count = entry(&first)
        .unwrap_or_else(|| panic!("the root lists no revoked node {fingerprint}: {first:?}"));
    assert!(first_count >= 1);
    let later = wait_for(1, 30, |s| entry(s).is_some_and(|c| c > first_count)).await;
    assert!(
        entry(&later).is_some_and(|c| c > first_count),
        "the count did not rise past {first_count}: {later:?}"
    );
    assert_eq!(
        later.unverified_revocation_answers, 0,
        "the root never receives 410s"
    );
}
