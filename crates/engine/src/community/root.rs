//! What only the root does: the revocation list and delegations it signs, and the commands that
//! change them.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use common::{CertificateRole, Delegation, Revocation, RevocationList, Successor, signing};

use super::Revoked;
use crate::config::Config;
use crate::datadir;
use crate::issuer::Invites;
use crate::peers::unix_now;
use crate::state::Engine;
use crate::users::Users;

/// `delegations.json` at the root: what `engine delegate` recorded, oldest first.
const DELEGATIONS: &str = "delegations";
/// The version of the last revocation list this process signed.
static LAST_VERSION: AtomicU64 = AtomicU64::new(0);

/// For the root's commands, which run without an engine: fine when `MYRIAD_ROOT` names this
/// node's own key, else an error saying `what` needs the root and why this node is not it.
pub fn require_root(config: &Config, what: &str) -> Result<(), String> {
    let Some(root) = &config.root else {
        return Err(format!(
            "{what}: only the root may, and MYRIAD_ROOT is not set"
        ));
    };
    let key = signing::load_or_create(&config.data_dir.join("node.key"))?;
    let own = signing::encode_key(&key.verifying_key());
    if root.key == own {
        Ok(())
    } else {
        Err(format!(
            "{what}: only the root may, and MYRIAD_ROOT names {}, not this node's key {own}",
            root.key
        ))
    }
}

/// `engine revoke <key>` at the root: adds the key to `revoked.json` in the role this root
/// certified it in, a node key bare and a tagger key as its hash (D0074). A key this root never
/// certified is refused, since its role is unknown.
pub fn revoke(config: &Config, key: &str) -> Result<CertificateRole, String> {
    require_root(config, "revoke")?;
    let dir = &config.data_dir;
    let invites: Invites = datadir::load(dir, "invites")?;
    let users: Users = datadir::load(dir, "users")?;
    let by_invite = invites
        .values()
        .find(|invite| invite.tagger_key.as_deref() == Some(key))
        .map(|invite| invite.role);
    let by_user = users
        .values()
        .any(|user| user.certificate.tagger_key == key || user.revoked.iter().any(|k| k == key))
        .then_some(CertificateRole::Tagger);
    let role = by_invite
        .or(by_user)
        .ok_or_else(|| format!("this root never certified {key}"))?;
    let entry = match role {
        CertificateRole::Node => key.to_owned(),
        CertificateRole::Tagger => signing::key_hash(key),
    };
    datadir::update(dir, "revoked", |revoked: &mut Revoked| {
        if revoked.iter().any(|r| r.key == entry) {
            return None;
        }
        revoked.push(revocation(role, entry));
        Some(())
    })?;
    Ok(role)
}

/// `engine delegate <filter> <key> <url> [<key> <url>]... [--compromised <key>]...` at the root
/// (D0061): from today the first holder alive in `holders` (key, public filters
/// URL) releases block filter `filter` for the community, and its tags go to the holder an
/// engine follows. Releases signed by a `compromised` key are dropped at once (decision 12). A
/// later delegation of the same filter replaces the order and keeps the marks of the one it
/// replaces, except for a key it names as a holder again.
pub fn delegate(
    config: &Config,
    filter: &str,
    holders: &[(&str, &str)],
    compromised: &[&str],
) -> Result<Delegation, String> {
    require_root(config, "delegate")?;
    if filter.is_empty() || filter.contains(['/', ',']) || filter.contains(char::is_whitespace) {
        return Err(format!("{filter:?} is not a filter name"));
    }
    let mut order = Vec::new();
    for (key, url) in holders {
        if signing::decode_key(key).is_none() {
            return Err(format!("{key:?} is not a public key"));
        }
        if order.iter().any(|(held, _)| held == key) {
            return Err(format!("{key} is named twice in the order"));
        }
        let url = url.trim_end_matches('/');
        let parsed = reqwest::Url::parse(url).map_err(|err| format!("{url}: {err}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("{url}: only http and https"));
        }
        order.push((key.to_string(), url.to_owned()));
    }
    for key in compromised {
        if signing::decode_key(key).is_none() {
            return Err(format!("--compromised {key:?} is not a public key"));
        }
        if order.iter().any(|(held, _)| held == key) {
            return Err(format!("{key} is both a holder and compromised"));
        }
    }
    // Marks of the delegation in force stay unless the key is named a holder again, so a later
    // order never brings a compromised holder's releases back by omission.
    let previous: Vec<Delegation> = datadir::load(&config.data_dir, DELEGATIONS)?;
    let mut marks: Vec<String> = compromised.iter().map(|key| key.to_string()).collect();
    for key in common::community::holder(&previous, filter)
        .map(|delegation| delegation.compromised.clone())
        .unwrap_or_default()
    {
        if !marks.contains(&key) && !order.iter().any(|(held, _)| *held == key) {
            marks.push(key);
        }
    }
    let mut order = order.into_iter();
    let Some((holder_key, url)) = order.next() else {
        return Err("delegate: name at least one holder".into());
    };
    let delegation = Delegation {
        filter: filter.to_owned(),
        holder_key,
        url,
        day: common::today(),
        successors: order
            .map(|(holder_key, url)| Successor { holder_key, url })
            .collect(),
        compromised: marks,
    };
    datadir::update(
        &config.data_dir,
        DELEGATIONS,
        |all: &mut Vec<Delegation>| {
            all.push(delegation.clone());
            Some(())
        },
    )?;
    Ok(delegation)
}

/// The root's list as of now: `revoked.json`, and every user's replaced tagger keys as hashes,
/// signed by the node key.
pub fn root_list(engine: &Engine) -> Result<RevocationList, String> {
    let dir = &engine.config.data_dir;
    let mut revoked: Revoked = datadir::load(dir, "revoked")?;
    let users: Users = datadir::load(dir, "users")?;
    for key in users.values().flat_map(|user| user.revoked.iter()) {
        let hash = signing::key_hash(key);
        if !revoked.iter().any(|entry| entry.key == hash) {
            revoked.push(revocation(CertificateRole::Tagger, hash));
        }
    }
    // The unix second of signing, but never one this process signed before, so of two lists
    // signed in one second the later still counts as newer.
    let mut version = 0;
    let _ = LAST_VERSION.try_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
        version = unix_now().max(last + 1);
        Some(version)
    });
    let list = RevocationList {
        issuer_key: String::new(),
        day: common::today(),
        version,
        revoked,
        delegations: datadir::load(dir, DELEGATIONS)?,
        signature: String::new(),
    };
    Ok(signing::sign_revocations(&engine.key, list))
}

/// The delegations this engine goes by: the root's own, or those of the list a member took
/// from the root; none without a root (pinned-only nodes keep their subscriptions as they are).
pub fn delegations(engine: &Engine) -> Vec<Delegation> {
    if engine.config.root.is_none() {
        return Vec::new();
    }
    if engine.is_root() {
        return datadir::load(&engine.config.data_dir, DELEGATIONS).unwrap_or_else(|err| {
            tracing::error!("{err}");
            Vec::new()
        });
    }
    let held = engine.revocations.lock().unwrap();
    held.list
        .as_ref()
        .map(|list| list.delegations.clone())
        .unwrap_or_default()
}

/// Whether the root's `revoked.json` in `dir` names `key`; an unreadable file counts as yes.
pub fn revoked(dir: &Path, key: &str) -> bool {
    match datadir::load::<Revoked>(dir, "revoked") {
        Ok(revoked) => revoked.iter().any(|r| r.key == key),
        Err(err) => {
            tracing::error!("{err}");
            true
        }
    }
}

pub(super) fn revocation(role: CertificateRole, key: String) -> Revocation {
    Revocation {
        role,
        key,
        reason: None,
        successor: None,
    }
}
