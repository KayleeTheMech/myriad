//! Browser taggers' accounts at this node as their issuer (D0076): a user name, the login secret
//! the browser derives from the password, the active certificate of the browser's tagger key
//! and, where the operator offers it and the user chose it, that key as the browser encrypted
//! it. Kept in `$MYRIAD_DATA_DIR/users.json`; user names and secrets never reach a log.

mod account;
mod checks;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Json, extract::State};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use common::{Certificate, CertificateRole, signing};

use crate::datadir;
use crate::issuer::Invites;
use crate::state::Engine;

pub use account::{login, password, recertify, register, storage};
pub use checks::PER_NAME;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    /// HMAC-SHA256 of the login secret under the login key from `login.secret`, unpadded
    /// base64url, so a copy of this file alone logs nobody in.
    pub login: String,
    /// The one active certificate; submissions under any other are refused.
    pub certificate: Certificate,
    /// The tagger key as the browser encrypted it, under a key that also needs the user's
    /// storage pepper; opaque here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_key: Option<String>,
    /// Earlier tagger keys, oldest first, for revocation at the maintainer (2.3b).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked: Vec<String>,
    /// Day of the last recertification, days since the Unix epoch; one a day bounds `revoked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recertified: Option<u32>,
}

pub type Users = BTreeMap<String, User>;

#[derive(Serialize)]
pub struct Info {
    issuer_key: String,
    key_storage: bool,
}

/// `GET /users`: what the browser needs before it derives anything from a password: the issuer
/// key, part of the salt, and whether this node offers key storage.
pub async fn info(State(engine): State<Arc<Engine>>) -> Json<Info> {
    Json(Info {
        issuer_key: engine.public_key.clone(),
        key_storage: engine.config.key_storage,
    })
}

/// The login MAC key and the storage pepper key, both HMAC-SHA256 of a label under
/// `login.secret`. Separate keys, since a login secret is any 32 bytes the client chooses and
/// could otherwise spell a pepper's input.
pub fn derive_keys(login_secret: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let derive = |label: &[u8]| {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(login_secret).expect("HMAC takes any key length");
        mac.update(label);
        mac.finalize().into_bytes().into()
    };
    (
        derive(b"myriad login mac v1"),
        derive(b"myriad storage pepper v1"),
    )
}

/// The user whose active certificate `certificate` is, if it verifies, is this node's and is
/// valid today (tagger certificates last 90 days). A replaced certificate has none; beyond this
/// check only the root's own users' replaced keys reach maintainers, in its revocation list.
pub fn active_user(engine: &Engine, certificate: &Certificate) -> Result<Option<String>, String> {
    if certificate.issuer_key != engine.public_key
        || !signing::verify_certificate(certificate)
        || !certificate.valid_on(common::today())
    {
        return Ok(None);
    }
    let users: Users = datadir::load(&engine.config.data_dir, "users")?;
    let mut active = users
        .into_iter()
        .filter(|(_, u)| u.certificate == *certificate);
    Ok(active.next().map(|(name, _)| name))
}

/// Whether `name` is a user of this node. A suspended user (a tagger key revoked at the root)
/// counts as none, so the web's open sessions of theirs act for nobody.
pub fn exists(engine: &Engine, name: &str) -> Result<bool, String> {
    let users: Users = datadir::load(&engine.config.data_dir, "users")?;
    Ok(users
        .get(name)
        .is_some_and(|user| !checks::suspended(engine, user)))
}

/// Whether this issuer certified `key` before, as a user's key, active or revoked, or through
/// an invite redeemed by another node.
pub fn certified_before(users: &Users, invites: &Invites, key: &str) -> bool {
    certified_as_tagger(users, invites, key)
        || invites
            .values()
            .any(|invite| invite.tagger_key.as_deref() == Some(key))
}

/// Whether this issuer certified `key` as a tagger: a user's key, active or revoked, or through
/// a tagger invite. A node may join again with its key, never with a tagger's (D0072).
pub fn certified_as_tagger(users: &Users, invites: &Invites, key: &str) -> bool {
    users
        .values()
        .any(|user| user.certificate.tagger_key == key || user.revoked.iter().any(|k| k == key))
        || invites.values().any(|invite| {
            invite.role == CertificateRole::Tagger && invite.tagger_key.as_deref() == Some(key)
        })
}

#[cfg(test)]
mod tests;
