//! `local.json`: the node's overrides, allowlist and the tag queues, and how they are written.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use common::store::{read_json, write};
use common::{LocalOverride, Tag};

use super::subscribed::maintainer;
use crate::datadir;
use crate::peers::unix_now;
use crate::state::Engine;

/// Tags one `POST /tags/submit` sends at most, and one caller's queue holds at most (D0079);
/// the rest follow with the next submission.
pub(super) const MAX_TAGS: usize = 100;
pub(super) use common::MAX_ID_BYTES;
/// The queue of `local.json` before queues per caller; sent anonymously by the first
/// `send_due` round after a load, then gone.
pub(super) const LEGACY: &str = "legacy";

/// Unknown fields are ignored: a `local.json` that still holds node tagger `certificates` loads.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Local {
    /// The node's tags, applied at once and before any subscribed filter (D0052).
    #[serde(default)]
    pub overrides: Vec<LocalOverride>,
    /// `page:` ids shown although a block filter holds them; the crawler does not index them
    /// (D0003, D0053).
    #[serde(default)]
    pub allowlist: BTreeSet<String>,
    /// `(filter, id)` of the overrides last set by a visitor, not a user: the ones that make
    /// room at `max_overrides`.
    #[serde(default)]
    pub visitor_overrides: BTreeSet<(String, String)>,
    /// `allowlist` in the order the pages were added, oldest first, for making room at
    /// `max_allowlist`; a page missing here counts as oldest.
    #[serde(default)]
    pub allowlist_order: VecDeque<String>,
    /// By caller, `user:<name>` or `visitor:<id>` (D0079), and [`LEGACY`].
    #[serde(default)]
    pub queues: BTreeMap<String, Queue>,
    /// The one queue before D0079; read only, moved to [`LEGACY`] on load.
    #[serde(default, skip_serializing)]
    queue: Vec<Tag>,
}

/// One caller's tags not yet submitted, and their consents.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Queue {
    #[serde(default)]
    pub tags: Vec<Queued>,
    /// Maintainers this caller has submitted to, which means they saw the consent (D0007).
    #[serde(default)]
    pub consented: BTreeSet<String>,
    /// Unix second of the caller's last tag or submission, for making room (`queue_of`).
    #[serde(default)]
    pub last_used: u64,
}

/// A queued tag: unsigned, or signed in the browser when it was made (D0079, option c).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    #[serde(flatten)]
    pub tag: Tag,
    /// Unix second the engine sends it by itself (D0079); absent: it waits for a
    /// submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_at: Option<u64>,
    /// The filter's URL and host key when the tag was queued: the tag goes there, whatever the
    /// local name means later. Absent in tags queued before (found by name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl Queued {
    pub(super) fn is(&self, filter: &str, id: &str) -> bool {
        self.tag.filter == filter && self.tag.id == id
    }

    /// Where the tag goes: the host's origin and its own name for the filter.
    pub(super) fn route(&self, routes: &Routes) -> Option<(String, String)> {
        let recorded = self.url.as_deref().and_then(|url| {
            let url = reqwest::Url::parse(url).ok()?;
            let name = url.path_segments()?.next_back()?.to_owned();
            Some((url.origin().ascii_serialization(), name))
        });
        recorded.or_else(|| routes.get(&self.tag.filter).cloned())
    }
}

pub fn load(data_dir: &Path) -> Result<Local, String> {
    let path = data_dir.join("local.json");
    let mut local: Local = read_json(&path)?.unwrap_or_default();
    // Its consents are dropped: consent is each caller's own now.
    let legacy = std::mem::take(&mut local.queue);
    if !legacy.is_empty() {
        let queue = local.queues.entry(LEGACY.to_owned()).or_default();
        let tags = legacy.into_iter().map(|tag| Queued {
            tag,
            send_at: None,
            url: None,
            key: None,
        });
        queue.tags.extend(tags);
    }
    // Nothing submits the legacy tags any more: they are due at once, and the first round of
    // `submit::send_due` sends them anonymously and drops them.
    if let Some(legacy) = local.queues.get_mut(LEGACY) {
        for queued in &mut legacy.tags {
            queued.send_at.get_or_insert(0);
        }
    }
    Ok(local)
}

/// Wait between a change and the write, so a burst of changes becomes one write. A crash loses
/// the changes of at most this window (plus the write itself); a graceful stop flushes them.
const COALESCE: Duration = Duration::from_secs(1);
/// Wait before a failed write is tried again.
const RETRY: Duration = Duration::from_secs(10);

/// Marks the state changed and wakes the writer ([`run`]); call after changing it, with or
/// without the lock held. Nothing waits for the write.
pub(super) fn changed(engine: &Engine) {
    engine.local_dirty.store(true, Ordering::SeqCst);
    engine.local_wake.notify_one();
}

/// The one writer: after a change, waits [`COALESCE`], then writes everything changed so far.
/// At most one write runs, and changes made during it ride on the next. Runs for the engine's
/// lifetime; a failed write is logged and tried again.
pub async fn run(engine: Arc<Engine>) {
    loop {
        engine.local_wake.notified().await;
        tokio::time::sleep(COALESCE).await;
        let again = Arc::clone(&engine);
        if let Err(err) = datadir::blocking(move || persist(&again)).await {
            tracing::error!("local.json write failed: {err}");
            tokio::time::sleep(RETRY).await;
            engine.local_wake.notify_one();
        }
    }
}

/// Writes pending changes now; on graceful shutdown, so no accepted change is lost.
pub async fn flush(engine: &Arc<Engine>) {
    let engine = Arc::clone(engine);
    if let Err(err) = datadir::blocking(move || persist(&engine)).await {
        tracing::error!("local.json write failed: {err}");
    }
}

fn persist(engine: &Engine) -> Result<(), String> {
    persist_with(engine, write)
}

/// Serialises the state under its lock (memory only), releases it, then writes the bytes.
/// The write lock is held throughout, so writes never overtake each other and a flush waits
/// for one in flight. The dirty flag is cleared first: a change during the write sets it again.
pub(super) fn persist_with(
    engine: &Engine,
    write: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut writes = engine.local_written.lock().unwrap();
    if !engine.local_dirty.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    let json = {
        let local = engine.local.lock().unwrap();
        serde_json::to_vec(&*local).expect("derived Serialize, string sets only")
    };
    let path = engine.config.data_dir.join("local.json");
    if let Err(err) = write(&path, &json) {
        engine.local_dirty.store(true, Ordering::SeqCst);
        return Err(err);
    }
    *writes += 1;
    Ok(())
}

/// A visitor's queue to drop, other than `keep`: one without a recorded consent if any, else the
/// longest unused. Users' queues are never chosen.
fn visitor_victim(local: &Local, keep: &str) -> Option<String> {
    local
        .queues
        .iter()
        .filter(|(k, _)| k.starts_with("visitor:") && *k != keep)
        .min_by_key(|(_, q)| (!q.consented.is_empty(), q.last_used))
        .map(|(k, _)| k.clone())
}

/// `key`'s queue, made if needed, marked used now. A new queue beyond `max_visitor_queues`
/// (visitors' queues only) first drops a visitor's queue ([`visitor_victim`]).
pub(super) fn queue_of<'a>(
    local: &'a mut Local,
    key: &str,
    max_visitor_queues: usize,
) -> &'a mut Queue {
    let visitors = |local: &Local| {
        local
            .queues
            .keys()
            .filter(|k| k.starts_with("visitor:"))
            .count()
    };
    if key.starts_with("visitor:") && !local.queues.contains_key(key) {
        while visitors(local) >= max_visitor_queues {
            let Some(victim) = visitor_victim(local, key) else {
                break;
            };
            local.queues.remove(&victim);
        }
    }
    let queue = local.queues.entry(key.to_owned()).or_default();
    queue.last_used = unix_now();
    queue
}

/// Drops visitors' queues other than `keep`, oldest first, until the visitors' queued tags
/// together are at most `max`.
pub(super) fn trim_queued_tags(local: &mut Local, keep: &str, max: usize) {
    let queued = |local: &Local| -> usize {
        let visitors = local
            .queues
            .iter()
            .filter(|(k, _)| k.starts_with("visitor:"));
        visitors.map(|(_, q)| q.tags.len()).sum()
    };
    while queued(local) > max {
        let Some(victim) = visitor_victim(local, keep) else {
            break;
        };
        local.queues.remove(&victim);
    }
}

/// By local name, each subscribed filter's host origin and the host's name for it (the node's
/// and all users' filters); taken before the state's lock, as `Lookup` takes the filters first.
pub(super) type Routes = BTreeMap<String, (String, String)>;

pub(super) fn routes(engine: &Engine) -> Routes {
    let (node, own) = (
        engine.filters.read().unwrap(),
        engine.user_filters.read().unwrap(),
    );
    node.iter()
        .chain(own.iter())
        .map(|f| {
            let route = (maintainer(&f.subscription), f.subscription.filter.clone());
            (f.name.clone(), route)
        })
        .collect()
}

/// The tag as it leaves the node: under the host's name for the filter.
pub(super) fn on_the_wire(queued: &Queued, mut tag: Tag, routes: &Routes) -> Tag {
    if let Some((_, host_filter)) = queued.route(routes) {
        tag.filter = host_filter;
    }
    tag
}
