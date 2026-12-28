//! The one-level pyramid (D0073): node certificates from the root, the root's
//! revocation list, and the chain a member node attaches to its users' tags.

mod endpoints;
mod member;
mod poll;
mod root;

use std::collections::HashSet;

use common::{Revocation, RevocationList};

use crate::state::Engine;

pub use endpoints::{adopt, held, revocations, status};
pub use member::{join, own_certificate, renew};
pub use poll::{check_siblings, load_held, poll};
pub use root::{delegate, delegations, require_root, revoke, revoked};

/// Whether the community root revoked the node key `key`: at the root, its `revoked.json`; at a
/// member, the keys taken from the root's lists.
pub fn node_revoked(engine: &Engine, key: &str) -> bool {
    if engine.is_root() {
        revoked(&engine.config.data_dir, key)
    } else {
        engine.revocations.lock().unwrap().keys.contains(key)
    }
}

/// `revoked.json` at the root: what `engine revoke` withdrew.
pub type Revoked = Vec<Revocation>;

/// What a member holds of the root's revocation lists: the latest verified one, served to the
/// node's filters service, and the union of every key taken, since a list only grows (plan
/// choice D).
#[derive(Default)]
pub struct Held {
    pub list: Option<RevocationList>,
    /// Node keys and tagger key hashes.
    pub keys: HashSet<String>,
    /// The root's last answer was its signed 410 for this node's key: the root revoked it.
    pub refused: bool,
    /// 410 answers from the root's address that its signature did not cover, and the time of the
    /// last one.
    pub unverified: u64,
    pub unverified_last: Option<u64>,
    /// At the root: signed 410 answers per revoked member key, with the time of the last.
    pub still_polling: Vec<(String, u64, u64)>,
    /// At a member: when the last certificate renewal attempt failed; `None` after a success.
    pub renewal_failed: Option<u64>,
    /// When the warning was last logged, and how many answers came since.
    logged_at: Option<u64>,
    since_log: u64,
}

/// At most one warning per this many seconds about unverified revocation answers.
const UNVERIFIED_LOG_EVERY: u64 = 3600;

impl Held {
    /// Counts a signed 410 to the revoked member `key` at `now`; a new key is ignored once the
    /// cap is reached, so a flood of keys cannot grow the table.
    pub fn note_revoked_poll(&mut self, key: &str, now: u64) {
        if let Some(entry) = self.still_polling.iter_mut().find(|e| e.0 == key) {
            entry.1 += 1;
            entry.2 = now;
        } else if self.still_polling.len() < common::community::MAX_STILL_POLLING {
            self.still_polling.push((key.to_owned(), 1, now));
        }
    }

    /// Counts an unverified 410 at `now`. Returns the number of answers since the last warning
    /// when one is due, at most once an hour.
    pub fn note_unverified(&mut self, now: u64) -> Option<u64> {
        self.unverified += 1;
        self.unverified_last = Some(now);
        self.since_log += 1;
        let due = self
            .logged_at
            .is_none_or(|at| now.saturating_sub(at) >= UNVERIFIED_LOG_EVERY);
        due.then(|| {
            self.logged_at = Some(now);
            std::mem::take(&mut self.since_log)
        })
    }
}

#[cfg(test)]
mod tests;
