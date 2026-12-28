//! Users' web sessions (D0078, D0078): a login on `/account` that the engine accepted
//! opens one, so the web names the user, not the browser's visitor id, to the engine. A random
//! id in an `HttpOnly`, `SameSite=Lax` cookie; the server keeps a hash of the id with the user
//! name and an expiry, in `sessions.json` in the web's data directory when it has one, so a
//! restart keeps users logged in.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue},
    middleware::Next,
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{csrf, state::unix_now};

tokio::task_local! {
    /// The logged-in user of the request being handled, set by [`middleware`].
    static USER: Option<String>;
}

/// The user name of the request's session; `None` without one (or outside a request).
pub(crate) fn current_user() -> Option<String> {
    USER.try_with(Clone::clone).ok().flatten()
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    user: String,
    /// Unix seconds.
    expires: u64,
    /// Unix seconds the session was opened; the oldest go first past `per_user`.
    #[serde(default)]
    created: u64,
}

pub(crate) struct Sessions {
    /// `sessions.json` in the data directory; `None` keeps sessions in memory only.
    path: Option<PathBuf>,
    /// By the SHA-256 of the session id, base64url: the file never holds a usable cookie.
    entries: Mutex<HashMap<String, Entry>>,
    secure: bool,
    /// How long a session holds without use (`MYRIAD_SESSION_DAYS`); use renews it (sliding).
    lifetime: u64,
    /// Open sessions per user (`MYRIAD_SESSIONS_PER_USER`); a new login drops the oldest beyond
    /// it, so logins cannot grow the file without bound (security review 2, M4).
    per_user: usize,
    /// Raised with each change; a write older than the last one written is skipped, since the
    /// writes run on the blocking pool and may finish out of order.
    version: std::sync::atomic::AtomicU64,
    written: Arc<Mutex<u64>>,
}

fn digest(id: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("myriad web session v1\n{id}")))
}

impl Sessions {
    /// Loads `sessions.json` from `data_dir` (absent: none yet); an unreadable or broken file
    /// fails startup naming it.
    pub(crate) fn load(
        data_dir: Option<&std::path::Path>,
        secure: bool,
        lifetime: u64,
        per_user: usize,
    ) -> Result<Sessions, String> {
        let path = data_dir.map(|dir| dir.join("sessions.json"));
        let entries = match &path {
            Some(path) => common::store::read_json(path)?.unwrap_or_default(),
            None => HashMap::new(),
        };
        Ok(Sessions {
            path,
            entries: Mutex::new(entries),
            secure,
            lifetime,
            per_user,
            version: std::sync::atomic::AtomicU64::new(0),
            written: Arc::default(),
        })
    }

    /// A session is renewed once less than this is left: a day into its lifetime, or half of a
    /// short one, so the file is written at most daily.
    fn renew_below(&self) -> u64 {
        self.lifetime - (self.lifetime / 2).min(86_400)
    }

    pub(crate) fn cookie_name(&self) -> &'static str {
        if self.secure {
            "__Host-myriad-session"
        } else {
            "myriad-session"
        }
    }

    fn set_cookie(&self, value: &str, max_age: u64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        let cookie = format!(
            "{}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}",
            self.cookie_name()
        );
        HeaderValue::from_str(&cookie).expect("base64url and fixed text")
    }

    /// Drops expired entries and writes a snapshot of the rest, on the blocking pool when there
    /// is a runtime, so neither the lock nor an async worker waits for the disk. A failed write
    /// is logged: the sessions hold in memory, only a restart would lose the change.
    fn persist(&self, entries: &mut HashMap<String, Entry>) {
        let now = unix_now();
        entries.retain(|_, entry| entry.expires > now);
        let Some(path) = self.path.clone() else {
            return;
        };
        let json = serde_json::to_vec(&*entries).expect("plain strings and numbers");
        let version = self
            .version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let written = self.written.clone();
        let write = move || {
            let mut last = written.lock().unwrap();
            if version <= *last {
                return;
            }
            match common::store::write(&path, &json) {
                Ok(()) => *last = version,
                Err(err) => tracing::error!("{err}"),
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(write)),
            Err(_) => write(),
        }
    }

    /// Opens a session for `user`: the `Set-Cookie` value to answer with. Past `per_user` the
    /// user's oldest session ends.
    pub(crate) fn start(&self, user: &str) -> Result<HeaderValue, getrandom::Error> {
        let mut id = [0; 32];
        getrandom::fill(&mut id)?;
        let id = URL_SAFE_NO_PAD.encode(id);
        let now = unix_now();
        let mut entries = self.entries.lock().unwrap();
        let mut own: Vec<(u64, String)> = entries
            .iter()
            .filter(|(_, entry)| entry.user == user && entry.expires > now)
            .map(|(key, entry)| (entry.created, key.clone()))
            .collect();
        own.sort();
        let excess = (own.len() + 1).saturating_sub(self.per_user);
        for (_, key) in own.into_iter().take(excess) {
            entries.remove(&key);
        }
        entries.insert(
            digest(&id),
            Entry {
                user: user.to_owned(),
                expires: now + self.lifetime,
                created: now,
            },
        );
        self.persist(&mut entries);
        Ok(self.set_cookie(&id, self.lifetime))
    }

    /// Ends the request's session, if any: the `Set-Cookie` value that clears the cookie.
    pub(crate) fn end(&self, headers: &HeaderMap) -> HeaderValue {
        if let Some(id) = csrf::cookie(headers, self.cookie_name()) {
            let mut entries = self.entries.lock().unwrap();
            if entries.remove(&digest(id)).is_some() {
                self.persist(&mut entries);
            }
        }
        self.set_cookie("", 0)
    }

    /// Ends every session of `user` but the request's own (after a password change), or all of
    /// them with `keep_own` false ("log out everywhere").
    pub(crate) fn end_others(&self, user: &str, headers: &HeaderMap, keep_own: bool) {
        let own = csrf::cookie(headers, self.cookie_name())
            .filter(|_| keep_own)
            .map(digest);
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|key, entry| entry.user != user || Some(key) == own.as_ref());
        if entries.len() != before {
            self.persist(&mut entries);
        }
    }

    /// The user of the session `id`, and whether it was renewed (at most once a day of use).
    fn user(&self, id: &str) -> Option<(String, bool)> {
        let mut entries = self.entries.lock().unwrap();
        let now = unix_now();
        let entry = entries.get_mut(&digest(id))?;
        if entry.expires <= now {
            return None;
        }
        let user = entry.user.clone();
        let renew = entry.expires - now < self.renew_below();
        if renew {
            entry.expires = now + self.lifetime;
            self.persist(&mut entries);
        }
        Some((user, renew))
    }
}

/// Holds the request's session user for its handler (see [`current_user`]); a renewed
/// session's cookie gets its full lifetime again.
pub(crate) async fn middleware(
    State(sessions): State<Arc<Sessions>>,
    request: Request,
    next: Next,
) -> Response {
    let id = csrf::cookie(request.headers(), sessions.cookie_name()).map(str::to_owned);
    let found = id.as_deref().and_then(|id| sessions.user(id));
    let renewed = found.as_ref().is_some_and(|(_, renewed)| *renewed);
    // Pages for one browser or user stay out of shared caches: everything a session sees, and
    // the visitor's own queue and account pages.
    let path = request.uri().path();
    let personal = !path.starts_with("/static/")
        && (found.is_some()
            || ["/tags", "/account", "/subscribe", "/certificates"]
                .iter()
                .any(|own| path == *own || path.starts_with(&format!("{own}/"))));
    let mut response = USER
        .scope(found.map(|(user, _)| user), next.run(request))
        .await;
    let headers = response.headers_mut();
    if personal && !headers.contains_key(axum::http::header::CACHE_CONTROL) {
        headers.insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    if let (true, Some(id)) = (renewed, id) {
        headers.append(
            axum::http::header::SET_COOKIE,
            sessions.set_cookie(&id, sessions.lifetime),
        );
    }
    response
}
