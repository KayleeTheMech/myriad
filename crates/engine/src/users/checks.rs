//! What the account routes check before they change anything: limits, names, logins and keys.

use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;

use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use governor::Quota;
use hmac::{Hmac, KeyInit, Mac};
use serde::de::DeserializeOwned;
use sha2::Sha256;

use common::limits::{address_key, client_address};
use common::signing;

use super::{User, Users};
use crate::community;
use crate::state::Engine;

/// Longest stored key taken, in bytes; an encrypted PKCS#8 Ed25519 key is about 120.
pub const MAX_STORED_KEY_BYTES: usize = 1024;
/// Longest user name, in characters.
pub const MAX_USER_CHARS: usize = 64;
/// Register, login, storage, recertify and password requests from one client address, and for
/// one user name: login secrets come from passwords, so these bound online guessing. The
/// per-address rate is `MYRIAD_ACCOUNT_PER_MINUTE`.
pub const PER_NAME: Quota = Quota::per_minute(NonZeroU32::new(10).unwrap());

/// A refusal's status and reason; a reason never names the user.
pub(super) type Refusal = (StatusCode, &'static str);

/// Unknown users and wrong secrets alike.
pub(super) const WRONG_LOGIN: Refusal = (StatusCode::FORBIDDEN, "unknown user or wrong login");
pub(super) const UNUSABLE_INVITE: Refusal =
    (StatusCode::FORBIDDEN, "invite code unknown or already used");
pub(super) const TAKEN: Refusal = (
    StatusCode::CONFLICT,
    "user name taken or tagger key certified before",
);
pub(super) const ONCE_A_DAY: Refusal = (
    StatusCode::TOO_MANY_REQUESTS,
    "one new tagger key a day; try again tomorrow",
);
pub(super) const SUSPENDED: Refusal = (
    StatusCode::FORBIDDEN,
    "this user is suspended: the root revoked one of their tagger keys",
);
pub(super) const NOT_ACTIVE: Refusal = (
    StatusCode::CONFLICT,
    "tagger_key: not the active key; log in again",
);
const TOO_MANY: Refusal = (
    StatusCode::TOO_MANY_REQUESTS,
    "too many attempts; try again in a minute",
);
const FAILED: Refusal = (StatusCode::INTERNAL_SERVER_ERROR, "");

pub(super) fn bad_request(reason: &'static str) -> Refusal {
    (StatusCode::BAD_REQUEST, reason)
}

pub(super) fn failed(err: String) -> Refusal {
    tracing::error!("{err}");
    FAILED
}

/// The per-address limit, taken before the body is parsed. The address is found as on the
/// federation listener: `X-Forwarded-For` counts only behind `MYRIAD_TRUSTED_PROXIES`.
pub(super) fn address_limit(
    engine: &Engine,
    remote: SocketAddr,
    headers: &HeaderMap,
) -> Result<IpAddr, Refusal> {
    let client = client_address(remote.ip(), headers, &engine.config.trusted_proxies);
    let key = address_key(client);
    let limiter = &engine.account_per_address;
    limiter.check_key(&key).map_err(|_| TOO_MANY)?;
    Ok(key)
}

/// The per-name limit, counted whether the name exists or not, so it tells nothing about it, and
/// per client address too: guessing one user's password from one address is bounded, while
/// nobody can lock that user out from everywhere else.
pub(super) fn name_limit(engine: &Engine, name: &str, client: IpAddr) -> Result<(), Refusal> {
    let limiter = &engine.account_per_name;
    limiter
        .check_key(&(name.to_owned(), client))
        .map_err(|_| TOO_MANY)
}

/// The body as `T`; anything else is 400, also a missing field, which axum's `Json` makes 422.
pub(super) fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|_| bad_request("expected JSON with this route's fields"))
}

/// The user name as kept: trimmed, 1 to 64 characters, no control characters; case counts.
pub(super) fn user_name(name: &str) -> Result<&str, Refusal> {
    let name = name.trim();
    let length = name.chars().count();
    if (1..=MAX_USER_CHARS).contains(&length) && !name.chars().any(char::is_control) {
        Ok(name)
    } else {
        Err(bad_request(
            "user: 1 to 64 characters without control characters",
        ))
    }
}

/// The login secret's HMAC, not yet finalised: the secret is exactly 32 bytes, unpadded
/// base64url, as the browser derives it.
pub(super) fn login_mac(engine: &Engine, login: &str) -> Result<Hmac<Sha256>, Refusal> {
    let secret: [u8; 32] = URL_SAFE_NO_PAD
        .decode(login)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(bad_request("login: 32 bytes, unpadded base64url"))?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&engine.login_key).expect("HMAC takes any key length");
    mac.update(&secret);
    Ok(mac)
}

/// Whether `mac` is the login of `name`. An unknown user is checked against a dummy value, so
/// neither the answer nor the work tells an unknown user from a wrong secret.
pub(super) fn logged_in(users: &Users, name: &str, mac: Hmac<Sha256>) -> bool {
    let user = users.get(name);
    let expected = user
        .and_then(|user| URL_SAFE_NO_PAD.decode(&user.login).ok())
        .unwrap_or_else(|| vec![0; 32]);
    mac.verify_slice(&expected).is_ok() && user.is_some()
}

/// A tagger key to certify is a valid public key, never this node's own (D0072).
pub(super) fn tagger_key(engine: &Engine, key: &str) -> Result<(), Refusal> {
    if signing::decode_key(key).is_none() {
        return Err(bad_request("tagger_key: not an Ed25519 public key"));
    }
    if key == engine.public_key {
        return Err((StatusCode::CONFLICT, "tagger_key: this node's own key"));
    }
    Ok(())
}

/// A key to store is taken only where the operator offers storage, as a bounded opaque string
/// in format `v2.`, encrypted also under the storage pepper; a `v1.` copy needs only the
/// password and could be guessed offline.
pub(super) fn stored_key(engine: &Engine, stored_key: Option<&str>) -> Result<(), Refusal> {
    let Some(stored_key) = stored_key else {
        return Ok(());
    };
    if !engine.config.key_storage {
        return Err(bad_request("this node does not store keys"));
    }
    if stored_key.len() > MAX_STORED_KEY_BYTES {
        return Err(bad_request("stored_key: at most 1024 bytes"));
    }
    if !stored_key.starts_with("v2.") {
        return Err(bad_request("stored_key: expected format v2"));
    }
    Ok(())
}

/// A copy to store names its public key, checked against the active one under the users lock:
/// a recertification may land between the browser's own check and this request.
pub(super) fn key_of_copy(
    stored_key: Option<&str>,
    tagger_key: Option<&str>,
) -> Result<(), Refusal> {
    if stored_key.is_some() && tagger_key.is_none() {
        return Err(bad_request("tagger_key: needed with stored_key"));
    }
    Ok(())
}

/// Whether a copy to store, if any, is of `user`'s active key.
pub(super) fn copy_of_active_key(
    user: &User,
    stored_key: Option<&str>,
    tagger_key: Option<&str>,
) -> bool {
    stored_key.is_none() || tagger_key == Some(user.certificate.tagger_key.as_str())
}

/// Whether the root's `revoked.json` names one of `user`'s tagger keys, current or replaced: a
/// revoked user neither logs in nor gets a new certificate (D0074, suspended).
pub(super) fn suspended(engine: &Engine, user: &User) -> bool {
    let dir = &engine.config.data_dir;
    std::iter::once(&user.certificate.tagger_key)
        .chain(&user.revoked)
        .any(|key| community::revoked(dir, &signing::key_hash(key)))
}
