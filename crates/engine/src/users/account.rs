//! The account routes: register, login, storage, recertify and password.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use common::{Certificate, CertificateRole, signing};

use super::checks::{
    NOT_ACTIVE, ONCE_A_DAY, Refusal, SUSPENDED, TAKEN, UNUSABLE_INVITE, WRONG_LOGIN, address_limit,
    bad_request, copy_of_active_key, failed, key_of_copy, logged_in, login_mac, name_limit, parse,
    stored_key, suspended, tagger_key, user_name,
};
use super::{User, Users, certified_before};
use crate::datadir;
use crate::issuer::{self, Invite, Invites};
use crate::state::Engine;

#[derive(Deserialize)]
struct RegisterRequest {
    user: String,
    login: String,
    code: String,
    tagger_key: String,
    stored_key: Option<String>,
}

#[derive(Deserialize)]
struct LoginRequest {
    user: String,
    login: String,
}

#[derive(Deserialize)]
struct StorageRequest {
    user: String,
    login: String,
    /// `null` deletes the stored key.
    stored_key: Option<String>,
    /// The public key of the stored copy; needed with one.
    tagger_key: Option<String>,
}

#[derive(Deserialize)]
struct RecertifyRequest {
    user: String,
    login: String,
    tagger_key: String,
    stored_key: Option<String>,
}

#[derive(Deserialize)]
struct PasswordRequest {
    user: String,
    login: String,
    new_login: String,
    /// The key re-encrypted under the new password; missing or `null` deletes the stored copy.
    stored_key: Option<String>,
    /// The public key of the stored copy; needed with one.
    tagger_key: Option<String>,
}

#[derive(Serialize)]
struct Answer {
    certificate: Certificate,
    #[serde(skip_serializing_if = "Option::is_none")]
    stored_key: Option<String>,
    storage_pepper: String,
}

/// `POST /users/register`: an unused invite code certifies the browser's tagger key for a new
/// user name. The invite is checked before the name, so without one no name can be probed.
pub async fn register(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let client = address_limit(&engine, remote, &headers)?;
    let request: RegisterRequest = parse(&body)?;
    let name = user_name(&request.user)?.to_owned();
    name_limit(&engine, &name, client)?;
    let mac = login_mac(&engine, &request.login)?;
    tagger_key(&engine, &request.tagger_key)?;
    stored_key(&engine, request.stored_key.as_deref())?;
    let (worker, owned) = (engine.clone(), name.clone());
    let certificate = datadir::blocking(move || save_user(&worker, &owned, mac, &request)).await?;
    tracing::info!("user registered");
    Ok(answer(&engine, &name, certificate, None))
}

/// `POST /users/login`: the user's certificate, and the stored key while both the operator and
/// the user keep storage on. An unknown user and a wrong secret get the same 403.
pub async fn login(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let client = address_limit(&engine, remote, &headers)?;
    let request: LoginRequest = parse(&body)?;
    let name = user_name(&request.user)?;
    name_limit(&engine, name, client)?;
    let mac = login_mac(&engine, &request.login)?;
    let dir = engine.config.data_dir.clone();
    let users: Users = datadir::blocking(move || datadir::load(&dir, "users"))
        .await
        .map_err(failed)?;
    if !logged_in(&users, name, mac) {
        return Err(WRONG_LOGIN);
    }
    let user = &users[name];
    if suspended(&engine, user) {
        return Err(SUSPENDED);
    }
    let stored_key = user.stored_key.clone();
    Ok(answer(
        &engine,
        name,
        user.certificate.clone(),
        stored_key.filter(|_| engine.config.key_storage),
    ))
}

/// `POST /users/storage`: stores the browser's encrypted key, or with `null` deletes it.
pub async fn storage(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let client = address_limit(&engine, remote, &headers)?;
    let request: StorageRequest = parse(&body)?;
    let name = user_name(&request.user)?.to_owned();
    name_limit(&engine, &name, client)?;
    let mac = login_mac(&engine, &request.login)?;
    let (copy, of_key) = (request.stored_key.as_deref(), request.tagger_key.as_deref());
    stored_key(&engine, copy)?;
    key_of_copy(copy, of_key)?;
    let dir = engine.config.data_dir.clone();
    datadir::blocking(move || {
        let (copy, of_key) = (request.stored_key.as_deref(), request.tagger_key.as_deref());
        let mut refusal = WRONG_LOGIN;
        let changed = datadir::update(&dir, "users", |users: &mut Users| {
            if !logged_in(users, &name, mac) {
                return None;
            }
            let user = users.get_mut(&name)?;
            if !copy_of_active_key(user, copy, of_key) {
                refusal = NOT_ACTIVE;
                return None;
            }
            user.stored_key = copy.map(str::to_owned);
            Some(())
        });
        changed.map_err(failed)?.ok_or(refusal)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /users/recertify`: certifies a new tagger key for a logged-in user without an invite;
/// the previous key is revoked, and the stored key replaced, since it held the previous key.
/// At most once a user and day.
pub async fn recertify(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let client = address_limit(&engine, remote, &headers)?;
    let request: RecertifyRequest = parse(&body)?;
    let name = user_name(&request.user)?.to_owned();
    name_limit(&engine, &name, client)?;
    let mac = login_mac(&engine, &request.login)?;
    tagger_key(&engine, &request.tagger_key)?;
    stored_key(&engine, request.stored_key.as_deref())?;
    let (worker, owned) = (engine.clone(), name.clone());
    let certificate = datadir::blocking(move || renew(&worker, &owned, mac, &request)).await?;
    tracing::info!("user certificate renewed");
    Ok(answer(&engine, &name, certificate, None))
}

/// `POST /users/password`: replaces the login secret. The stored key is replaced by the copy the
/// browser re-encrypted, or deleted, since the new password cannot open the old copy. The
/// certificate stays: the tagger key is the same.
pub async fn password(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let client = address_limit(&engine, remote, &headers)?;
    let request: PasswordRequest = parse(&body)?;
    let name = user_name(&request.user)?.to_owned();
    name_limit(&engine, &name, client)?;
    let mac = login_mac(&engine, &request.login)?;
    let new_mac = login_mac(&engine, &request.new_login)
        .map_err(|_| bad_request("new_login: 32 bytes, unpadded base64url"))?;
    if request.new_login == request.login {
        return Err(bad_request("new_login: the same as login"));
    }
    let (copy, of_key) = (request.stored_key.as_deref(), request.tagger_key.as_deref());
    stored_key(&engine, copy)?;
    key_of_copy(copy, of_key)?;
    let new_login = URL_SAFE_NO_PAD.encode(new_mac.finalize().into_bytes());
    let (dir, owned) = (engine.config.data_dir.clone(), name.clone());
    datadir::blocking(move || {
        let (copy, of_key) = (request.stored_key.as_deref(), request.tagger_key.as_deref());
        let mut refusal = WRONG_LOGIN;
        let changed = datadir::update(&dir, "users", |users: &mut Users| {
            if !logged_in(users, &owned, mac) {
                return None;
            }
            let user = users.get_mut(&owned)?;
            if !copy_of_active_key(user, copy, of_key) {
                refusal = NOT_ACTIVE;
                return None;
            }
            user.login = new_login;
            user.stored_key = copy.map(str::to_owned);
            Some(())
        });
        changed.map_err(failed)?.ok_or(refusal)
    })
    .await?;
    tracing::info!("user password changed");
    let pepper = storage_pepper(&engine, &name);
    Ok(Json(serde_json::json!({ "storage_pepper": pepper })).into_response())
}

/// A checked login's or invite's answer for the user `name`.
fn answer(
    engine: &Engine,
    name: &str,
    certificate: Certificate,
    stored_key: Option<String>,
) -> Response {
    Json(Answer {
        certificate,
        stored_key,
        storage_pepper: storage_pepper(engine, name),
    })
    .into_response()
}

/// HMAC-SHA256 of the user name under the pepper key, unpadded base64url. The browser's key
/// for the stored copy needs it, so a copy of `users.json` alone lets no password be tested.
fn storage_pepper(engine: &Engine, name: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&engine.pepper_key).expect("HMAC takes any key length");
    mac.update(name.as_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

/// Uses the invite and saves the user, under the users lock and then the invites lock.
fn save_user(
    engine: &Engine,
    name: &str,
    mac: Hmac<Sha256>,
    request: &RegisterRequest,
) -> Result<Certificate, Refusal> {
    let key = request.tagger_key.as_str();
    let dir = &engine.config.data_dir;
    let day = common::today();
    let mut refusal = UNUSABLE_INVITE;
    let mut claimed = false;
    // Users lock first, then the invites lock; `engine invite` takes only the second.
    let registered = datadir::update(dir, "users", |users: &mut Users| {
        let used = datadir::update(dir, "invites", |invites: &mut Invites| {
            let code = issuer::stored_code(invites, &request.code);
            let invite = invites.get(&code)?;
            let unused = invite.tagger_key.is_none() && invite.role == CertificateRole::Tagger;
            if !unused {
                return None;
            }
            if users.contains_key(name) || certified_before(users, invites, key) {
                refusal = TAKEN;
                return None;
            }
            let invite = invites.get_mut(&code)?;
            invite.tagger_key = Some(key.to_owned());
            invite.day = Some(day);
            Some(())
        });
        match used {
            Ok(Some(())) => claimed = true,
            Ok(None) => return None,
            Err(err) => {
                refusal = failed(err);
                return None;
            }
        }
        let certificate = signing::certify(&engine.key, key, day);
        users.insert(
            name.to_owned(),
            User {
                login: URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
                certificate: certificate.clone(),
                stored_key: request.stored_key.clone(),
                revoked: Vec::new(),
                recertified: None,
            },
        );
        Some(certificate)
    });
    match registered {
        Ok(registered) => registered.ok_or(refusal),
        Err(err) => {
            if claimed && let Err(err) = free_invite(dir, &request.code, key, name) {
                tracing::error!("{err}");
            }
            Err(failed(err))
        }
    }
}

/// Puts invite `code` back to unused after a failed user write, unless `users.json` holds the
/// user after all: a write also fails when only the sync after its rename did.
pub(super) fn free_invite(dir: &Path, code: &str, key: &str, name: &str) -> Result<(), String> {
    let _users = datadir::lock(dir, "users")?;
    // An unreadable file shows the user to no request either.
    let saved = datadir::load::<Users>(dir, "users").is_ok_and(|users| {
        users
            .get(name)
            .is_some_and(|u| u.certificate.tagger_key == key)
    });
    if saved {
        return Ok(());
    }
    datadir::update(dir, "invites", |invites: &mut Invites| {
        let invite = invites.get_mut(&issuer::stored_code(invites, code))?;
        (invite.tagger_key.as_deref() == Some(key)).then(|| *invite = Invite::default())
    })?;
    Ok(())
}

/// Certifies the request's key for `name` under the users lock, revoking the previous one.
fn renew(
    engine: &Engine,
    name: &str,
    mac: Hmac<Sha256>,
    request: &RecertifyRequest,
) -> Result<Certificate, Refusal> {
    let key = request.tagger_key.as_str();
    let dir = &engine.config.data_dir;
    let today = common::today();
    let mut refusal = WRONG_LOGIN;
    let renewed = datadir::update(dir, "users", |users: &mut Users| {
        if !logged_in(users, name, mac) {
            return None;
        }
        if suspended(engine, &users[name]) {
            refusal = SUSPENDED;
            return None;
        }
        if users[name].recertified.is_some_and(|day| day >= today) {
            refusal = ONCE_A_DAY;
            return None;
        }
        let invites: Invites = match datadir::load(dir, "invites") {
            Ok(invites) => invites,
            Err(err) => {
                refusal = failed(err);
                return None;
            }
        };
        if certified_before(users, &invites, key) {
            refusal = TAKEN;
            return None;
        }
        let certificate = signing::certify(&engine.key, key, today);
        let user = users.get_mut(name)?;
        let previous = std::mem::replace(&mut user.certificate, certificate.clone());
        user.revoked.push(previous.tagger_key);
        user.stored_key = request.stored_key.clone();
        user.recertified = Some(today);
        Some(certificate)
    });
    renewed.map_err(failed)?.ok_or(refusal)
}
