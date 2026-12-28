//! The maintainer login: the secret, the session cookie and the login and logout forms.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    num::NonZeroU32,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use askama::Template;
use axum::{
    Extension, Form,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use governor::Quota;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use sha2::Sha256;

use super::{no_store, not_found};
use crate::{
    client::client,
    csrf::{self, Visitor},
    notice::forbidden,
    render::render,
    state::{AppState, Limiter, unix_now},
};

/// How long a login holds.
const SESSION_SECS: u64 = 8 * 3600;

/// Shortest maintainer secret, the filters service's rule for the same file.
const MIN_SECRET_CHARS: usize = 32;

/// Login attempts per client address (D0086).
const LOGINS_PER_MINUTE: NonZeroU32 = NonZeroU32::new(10).unwrap();

/// The maintainer secret, read from the file `MYRIAD_MAINTAINER_TOKEN_FILE` names
/// (`keys/maintainer.token`), surrounding whitespace removed; at least 32 characters.
pub fn read_secret(path: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("MYRIAD_MAINTAINER_TOKEN_FILE: {path}: {err}"))?;
    let secret = text.trim();
    if secret.chars().count() < MIN_SECRET_CHARS {
        return Err(format!(
            "MYRIAD_MAINTAINER_TOKEN_FILE: {path}: the maintainer token needs at least \
             {MIN_SECRET_CHARS} characters"
        ));
    }
    Ok(secret.to_owned())
}

/// The login and its sessions. A session cookie is `generation.id.expiry.mac`, signed with a key
/// that exists only in this process, so a restart ends every session, as it voids CSRF tokens.
pub struct Maintainer {
    key: [u8; 32],
    /// MAC of the maintainer secret under `key`; a login is checked against it in constant time.
    secret_mac: Vec<u8>,
    /// Raised by "log out everywhere": sessions of an earlier generation are refused.
    generation: AtomicU64,
    /// Session ids ended by a logout, with their expiry; an expired one is dropped.
    revoked: Mutex<HashMap<String, u64>>,
    /// Login attempts by client address.
    logins: Limiter,
    /// Served over HTTPS (`MYRIAD_WEB_SECURE_COOKIE`).
    secure: bool,
    /// The secret itself, sent as the bearer token of the filters service's maintainer port,
    /// which takes the same secret (D0058). Never logged.
    pub(crate) bearer: String,
    /// `MYRIAD_MAINTAINER_TOKEN_FILE`, named by a failed login.
    pub(crate) token_file: Option<String>,
}

impl Maintainer {
    pub fn new(secret: &str, secure: bool) -> Result<Maintainer, String> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|err| format!("random secret: {err}"))?;
        let mut maintainer = Maintainer {
            key,
            secret_mac: Vec::new(),
            generation: AtomicU64::new(0),
            revoked: Mutex::default(),
            logins: Limiter::new(Quota::per_minute(LOGINS_PER_MINUTE)),
            secure,
            bearer: secret.trim().to_owned(),
            token_file: None,
        };
        maintainer.secret_mac = maintainer
            .secret(&without_whitespace(secret))
            .finalize()
            .into_bytes()
            .to_vec();
        Ok(maintainer)
    }

    pub(crate) fn logged_in(&self, headers: &HeaderMap) -> bool {
        self.session_of(headers).is_some()
    }

    fn mac(&self, message: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC takes any key length");
        mac.update(message.as_bytes());
        mac
    }

    fn secret(&self, secret: &str) -> Hmac<Sha256> {
        self.mac(&format!("myriad web maintainer secret v1\n{secret}"))
    }

    fn session(&self, generation: u64, id: &str, expires: u64) -> Hmac<Sha256> {
        self.mac(&format!(
            "myriad web maintainer session v2\n{generation}\n{id}\n{expires}"
        ))
    }

    // `verify_slice` compares in constant time.
    fn secret_matches(&self, presented: &str) -> bool {
        self.secret(&without_whitespace(presented))
            .verify_slice(&self.secret_mac)
            .is_ok()
    }

    /// A new session with a random id, so a logout can end this one alone.
    fn session_at(&self, now: u64) -> Result<String, getrandom::Error> {
        let mut id = [0; 16];
        getrandom::fill(&mut id)?;
        let id = URL_SAFE_NO_PAD.encode(id);
        let generation = self.generation.load(Ordering::SeqCst);
        let expires = now + SESSION_SECS;
        let mac = self
            .session(generation, &id, expires)
            .finalize()
            .into_bytes();
        Ok(format!(
            "{generation}.{id}.{expires}.{}",
            URL_SAFE_NO_PAD.encode(mac)
        ))
    }

    /// The session's id and expiry when `value` is a session of this process, unexpired, of
    /// the current generation and not logged out.
    fn valid_at<'a>(&self, value: &'a str, now: u64) -> Option<(&'a str, u64)> {
        let mut parts = value.split('.');
        let (Some(generation), Some(id), Some(expires), Some(mac), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return None;
        };
        let (Ok(generation), Ok(expires), Ok(mac)) = (
            generation.parse::<u64>(),
            expires.parse::<u64>(),
            URL_SAFE_NO_PAD.decode(mac),
        ) else {
            return None;
        };
        let valid = self
            .session(generation, id, expires)
            .verify_slice(&mac)
            .is_ok()
            && now < expires
            && generation == self.generation.load(Ordering::SeqCst)
            && !self.revoked.lock().unwrap().contains_key(id);
        valid.then_some((id, expires))
    }

    fn session_of<'a>(&self, headers: &'a HeaderMap) -> Option<(&'a str, u64)> {
        csrf::cookie(headers, self.cookie_name()).and_then(|value| self.valid_at(value, unix_now()))
    }

    /// Ends one session; ids past their expiry are forgotten, as their cookies fail anyway.
    fn revoke(&self, id: &str, expires: u64, now: u64) {
        let mut revoked = self.revoked.lock().unwrap();
        revoked.retain(|_, until| *until > now);
        revoked.insert(id.to_owned(), expires);
    }

    /// Counts a login attempt from `client`; false once it is over the limit.
    fn attempt(&self, client: IpAddr) -> bool {
        self.logins.admit(client)
    }

    fn cookie_name(&self) -> &'static str {
        if self.secure {
            "__Host-myriad-maintainer"
        } else {
            "myriad-maintainer"
        }
    }

    /// Browsers refuse a `__Host-` cookie with any path but `/`, so over HTTPS the cookie goes
    /// to every page of the web, which ignores it outside `/maintainer`.
    fn set_cookie(&self, value: &str, max_age: u64) -> HeaderValue {
        let (path, secure) = if self.secure {
            ("/", "; Secure")
        } else {
            ("/maintainer", "")
        };
        let cookie = format!(
            "{}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}",
            self.cookie_name()
        );
        HeaderValue::from_str(&cookie).expect("digits, base64url and fixed text")
    }
}

#[derive(Template)]
#[template(path = "maintainer/login.html")]
struct LoginPage {
    token: String,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct LoginForm {
    csrf: String,
    secret: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct LogoutForm {
    csrf: String,
    /// `yes` from the "Log out everywhere" button.
    everywhere: String,
}

/// `POST /maintainer/login`. Neither the secret nor the cookie is logged.
pub(crate) async fn login(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Form(form): Form<LoginForm>,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    // An old form (over 30 minutes, or from before a restart of the web) gets a fresh one, not
    // a bare refusal that reads like a wrong secret.
    if !state.csrf.check(&visitor, "maintainer-login", &form.csrf) {
        return no_store(login_page(
            &state,
            &visitor,
            StatusCode::FORBIDDEN,
            Some(
                "The login form had expired (it holds 30 minutes, and a restart of the web ends \
                 it). Paste the secret again."
                    .to_owned(),
            ),
        ));
    }
    // Without a peer address (a router served bare in tests) every attempt shares one budget.
    let client = client().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if !maintainer.attempt(client) {
        tracing::info!("maintainer login refused: too many attempts");
        return no_store(login_page(
            &state,
            &visitor,
            StatusCode::TOO_MANY_REQUESTS,
            Some("Too many login attempts. Try again in a minute.".to_owned()),
        ));
    }
    if !maintainer.secret_matches(&form.secret) {
        tracing::info!("maintainer login refused");
        return no_store(login_page(
            &state,
            &visitor,
            StatusCode::FORBIDDEN,
            Some(login_failed(maintainer.token_file.as_deref())),
        ));
    }
    let session = match maintainer.session_at(unix_now()) {
        Ok(session) => session,
        Err(err) => {
            tracing::error!("random session id: {err}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    tracing::info!("maintainer logged in");
    let mut response = Redirect::to("/maintainer").into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        maintainer.set_cookie(&session, SESSION_SECS),
    );
    no_store(response)
}

/// `POST /maintainer/logout`: ends this browser's session, or with `everywhere=yes` every
/// session (a copied cookie too), and clears the cookie.
pub(crate) async fn logout(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<LogoutForm>,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    if !state.csrf.check(&visitor, "maintainer-logout", &form.csrf) {
        return forbidden(&state).await;
    }
    if let Some((id, expires)) = maintainer.session_of(&headers) {
        if form.everywhere == "yes" {
            maintainer.generation.fetch_add(1, Ordering::SeqCst);
            tracing::info!("maintainer logged out everywhere");
        } else {
            maintainer.revoke(id, expires, unix_now());
            tracing::info!("maintainer logged out");
        }
    }
    let mut response = Redirect::to("/maintainer").into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, maintainer.set_cookie("", 0));
    no_store(response)
}

/// The login form, with `error` when the last attempt failed.
pub(super) fn login_page(
    state: &AppState,
    visitor: &Visitor,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    render(
        status,
        &LoginPage {
            token: state.csrf.token(visitor, "maintainer-login"),
            error,
        },
    )
}

/// The secret as compared: every whitespace character dropped. `make keys` writes base64url,
/// which has none, so a paste with a trailing newline, a line break from a narrow terminal or
/// a stray space still logs in; every other character still has to match.
fn without_whitespace(text: &str) -> String {
    text.split_whitespace().collect()
}

/// The answer to a wrong secret: where the right one is.
fn login_failed(token_file: Option<&str>) -> String {
    let read_from = token_file
        .map(|path| format!(" This web reads it from {path}."))
        .unwrap_or_default();
    format!(
        "Login failed: that is not this node's maintainer secret. Paste the one line of \
         keys/maintainer.token on the machine that started the node (keys/dashboard-2.token or \
         keys/dashboard-3.token for compose nodes 2 and 3).{read_from} A % that zsh prints after \
         the line is not part of it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_holds_for_eight_hours_and_until_a_logout_everywhere() {
        let maintainer = Maintainer::new("s3cret", false).unwrap();
        let session = maintainer.session_at(1_000).unwrap();
        assert!(maintainer.valid_at(&session, 1_000).is_some());
        assert!(
            maintainer
                .valid_at(&session, 1_000 + SESSION_SECS - 1)
                .is_some()
        );
        assert!(
            maintainer
                .valid_at(&session, 1_000 + SESSION_SECS)
                .is_none()
        );
        maintainer.generation.fetch_add(1, Ordering::SeqCst);
        assert!(maintainer.valid_at(&session, 1_000).is_none());
        let fresh = maintainer.session_at(1_000).unwrap();
        assert!(maintainer.valid_at(&fresh, 1_000).is_some());
    }

    #[test]
    fn a_logout_ends_one_session_and_forgets_it_once_expired() {
        let maintainer = Maintainer::new("s3cret", false).unwrap();
        let (one, other) = (
            maintainer.session_at(1_000).unwrap(),
            maintainer.session_at(1_000).unwrap(),
        );
        let (id, expires) = maintainer.valid_at(&one, 1_000).unwrap();
        maintainer.revoke(id, expires, 1_000);
        assert!(maintainer.valid_at(&one, 1_000).is_none());
        assert!(maintainer.valid_at(&other, 1_000).is_some());
        let (id, expires) = maintainer.valid_at(&other, 1_000).unwrap();
        maintainer.revoke(id, expires, expires);
        assert_eq!(maintainer.revoked.lock().unwrap().len(), 1);
    }

    #[test]
    fn sessions_of_another_process_tampered_or_junk_are_refused() {
        let (a, b) = (
            Maintainer::new("s3cret", false).unwrap(),
            Maintainer::new("s3cret", false).unwrap(),
        );
        let session = a.session_at(1_000).unwrap();
        assert!(b.valid_at(&session, 1_000).is_none());
        let parts: Vec<&str> = session.split('.').collect();
        let longer = format!("0.{}.{}.{}", parts[1], 1_000 + SESSION_SECS + 1, parts[3]);
        let other_id = format!("0.AAAA.{}.{}", parts[2], parts[3]);
        for junk in [
            "",
            "0",
            "0.1",
            "0.1.x",
            "0.a.1.x.y",
            &longer,
            &other_id,
            &session[1..],
        ] {
            assert!(a.valid_at(junk, 1_000).is_none(), "{junk:?}");
        }
    }

    #[test]
    fn ten_login_attempts_a_minute_per_client_address() {
        let maintainer = Maintainer::new("s3cret", false).unwrap();
        let (one, other) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        for _ in 0..10 {
            assert!(maintainer.attempt(one));
        }
        assert!(!maintainer.attempt(one));
        assert!(maintainer.attempt(other));
    }

    #[test]
    fn only_the_maintainer_secret_logs_in_whitespace_aside() {
        let maintainer = Maintainer::new("s3cret\n", false).unwrap();
        assert!(maintainer.secret_matches("s3cret"));
        assert!(maintainer.secret_matches(" s3cret\n"));
        assert!(maintainer.secret_matches("s3c\r\nret\t"));
        for wrong in ["", "s3cre", "s3cret2", "S3CRET", "s3cret%", "s3-cret"] {
            assert!(!maintainer.secret_matches(wrong), "{wrong:?}");
        }
    }

    #[test]
    fn the_secret_file_is_trimmed_and_a_short_empty_or_missing_one_names_the_variable() {
        let dir = std::env::temp_dir().join(format!("myriad-web-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("maintainer.token");
        let secret = "a".repeat(MIN_SECRET_CHARS);
        std::fs::write(&file, format!("  {secret}\n")).unwrap();
        assert_eq!(read_secret(file.to_str().unwrap()).unwrap(), secret);
        std::fs::write(&file, format!(" {}\n", &secret[1..])).unwrap();
        let short = read_secret(file.to_str().unwrap()).unwrap_err();
        assert!(short.ends_with("needs at least 32 characters"), "{short}");
        std::fs::write(&file, " \n").unwrap();
        let empty = read_secret(file.to_str().unwrap()).unwrap_err();
        let missing = read_secret(dir.join("absent").to_str().unwrap()).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        for err in [short, empty, missing] {
            assert!(err.starts_with("MYRIAD_MAINTAINER_TOKEN_FILE: "), "{err}");
        }
    }
}
