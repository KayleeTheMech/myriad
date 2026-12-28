//! A block filter's holders as a root-signed order (D0061) on the running compose nodes: node 1
//! is the root, filters-1 the only filters service, so holder 1 of the order is an address nobody
//! serves. Engine-1 follows filters-1 as holder 2 after `MYRIAD_HOLDER_SILENCE_SECS` (15 in
//! compose), drops filters-1's release at once when a move marks filters-1 compromised, and
//! holds it again once `slop` is delegated back to filters-1. Runs after `pyramid` and
//! `revocation` (name order) and leaves `slop` delegated to filters-1. Start the nodes with
//! `make up`.

mod support;

use std::time::{Duration, Instant};

use common::{FilterSet, signing};

use support::taggers::{random_key, root};
use support::{client, node};

fn compose(args: &[&str]) -> std::process::Output {
    std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(args)
        .output()
        .unwrap()
}

/// `engine <command>` in the running engine-1; fails the test if it fails.
fn engine_1(command: &[&str]) -> String {
    let mut args = vec!["exec", "-T", "engine-1", "engine"];
    args.extend(command);
    let output = compose(&args);
    assert!(
        output.status.success(),
        "engine {command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Engine-1's `GET /filters/holders` entry for `slop`.
async fn slop_holder() -> serde_json::Value {
    let holders: Vec<serde_json::Value> =
        support::json(client().get(format!("{}/filters/holders", node(1).engine()))).await;
    holders
        .into_iter()
        .find(|holder| holder["filter"] == "slop")
        .expect("engine-1 subscribes to slop")
}

async fn slop_held() -> bool {
    let filters: FilterSet =
        support::json(client().get(format!("{}/filters", node(1).engine()))).await;
    filters
        .releases
        .iter()
        .any(|release| release.name() == "slop")
}

/// Polls `check` every second until it holds or `within` passes.
async fn eventually<F, Fut>(within: Duration, what: &str, check: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < within, "not within {within:?}: {what}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make up"]
async fn block_filter_follows_the_second_holder_after_silence_and_drops_a_compromised_one() {
    let filters_key = std::fs::read_to_string(format!("{}/keys/filters.pub", root())).unwrap();
    let filters_key = filters_key.trim();
    let gone = signing::encode_key(&random_key().verifying_key());

    // Holder 1 at an address nobody serves, filters-1 second.
    let printed = engine_1(&[
        "delegate",
        "slop",
        &gone,
        "http://filters-gone:29175",
        filters_key,
        "http://filters-1:29175",
    ]);
    assert!(printed.contains("holder 2"), "{printed}");
    // Silence of 15 s, polls every 5 s: within a minute engine-1 follows filters-1.
    eventually(
        Duration::from_secs(60),
        "engine-1 follows holder 2",
        || async { slop_holder().await["rank"] == 1 },
    )
    .await;
    let holder = slop_holder().await;
    assert_eq!(holder["holders"], 2);
    assert_eq!(holder["url"], "http://filters-1:29175/filters/slop");
    eventually(
        Duration::from_secs(20),
        "slop held from holder 2",
        slop_held,
    )
    .await;

    // Moved away with filters-1 marked compromised: its release goes at once, though the new
    // holder (a stranger's key at filters-1's address) never releases.
    let stranger = signing::encode_key(&random_key().verifying_key());
    engine_1(&[
        "delegate",
        "slop",
        &stranger,
        "http://filters-1:29175",
        "--compromised",
        filters_key,
    ]);
    eventually(
        Duration::from_secs(20),
        "the compromised release dropped",
        || async { !slop_held().await },
    )
    .await;

    // Back to filters-1 alone, as the other tests expect.
    engine_1(&["delegate", "slop", filters_key, "http://filters-1:29175"]);
    eventually(Duration::from_secs(30), "slop held again", slop_held).await;
    assert_eq!(slop_holder().await["rank"], 0);
}
