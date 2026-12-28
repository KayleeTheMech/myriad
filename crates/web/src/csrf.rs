use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Length of one time window. A token is accepted in the window it was made in and the next, so
/// it lives between `WINDOW_SECS` and twice that.
/// Where `static/js/tagging.js` sends a tag or allowlist form's CSRF token. A cross-site page
/// cannot set it without a CORS preflight, which this service never allows.
pub(crate) const TOKEN_HEADER: &str = "x-csrf-token";
const WINDOW_SECS: u64 = 1800;
/// Random bytes of a visitor cookie.
const VISITOR_BYTES: usize = 32;

/// Tokens for the POST forms: an HMAC over the visitor cookie, the form's purpose and a time
/// window, keyed with a random secret that exists only in this process. The cookie is a random
/// value per browser, not an account, so a token handed to one visitor is refused from another.
/// A restart invalidates every token already handed out.
pub struct Csrf {
    secret: [u8; 32],
    /// `Secure` cookie with the `__Host-` prefix, for a web served over HTTPS
    /// (`MYRIAD_WEB_SECURE_COOKIE`); the prefix stops a sibling host from planting its own value.
    secure: bool,
}

/// The visitor cookie's value for one request: as the browser sent it, or newly made.
#[derive(Clone)]
pub struct Visitor(String);

impl Visitor {
    /// The id the engine keys this browser's tag queue by (D0079): a hash of the
    /// cookie, so `local.json` never holds the cookie itself.
    pub fn caller_id(&self) -> String {
        use sha2::Digest;
        let digest = Sha256::digest(format!("myriad visitor v1\n{}", self.0));
        URL_SAFE_NO_PAD.encode(digest)
    }
}

impl Csrf {
    pub fn new(secure: bool) -> Result<Csrf, String> {
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(|err| format!("random secret: {err}"))?;
        Ok(Csrf { secret, secure })
    }

    pub fn token(&self, visitor: &Visitor, purpose: &str) -> String {
        self.token_at(visitor, purpose, window_now())
    }

    pub fn check(&self, visitor: &Visitor, purpose: &str, token: &str) -> bool {
        self.check_at(visitor, purpose, token, window_now())
    }

    fn cookie_name(&self) -> &'static str {
        if self.secure {
            "__Host-myriad-visitor"
        } else {
            "myriad-visitor"
        }
    }

    fn set_cookie(&self, visitor: &Visitor) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        let cookie = format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict{secure}",
            self.cookie_name(),
            visitor.0
        );
        HeaderValue::from_str(&cookie).expect("base64url and fixed text")
    }

    fn mac(&self, visitor: &Visitor, purpose: &str, window: u64) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC takes any key length");
        let visitor = &visitor.0;
        mac.update(format!("myriad web csrf v2\n{visitor}\n{purpose}\n{window}").as_bytes());
        mac
    }

    fn token_at(&self, visitor: &Visitor, purpose: &str, window: u64) -> String {
        URL_SAFE_NO_PAD.encode(self.mac(visitor, purpose, window).finalize().into_bytes())
    }

    // `verify_slice` compares in constant time.
    fn check_at(&self, visitor: &Visitor, purpose: &str, token: &str, window: u64) -> bool {
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(token) else {
            return false;
        };
        [window, window.saturating_sub(1)]
            .into_iter()
            .any(|w| self.mac(visitor, purpose, w).verify_slice(&bytes).is_ok())
    }
}

/// Middleware (`from_fn_with_state`): hands the handlers the request's [`Visitor`] as an
/// extension and sets the cookie when the browser sent none or a malformed one. A POST without
/// the cookie then fails its token check, since no token was made for the new value.
pub async fn visitor(State(csrf): State<Arc<Csrf>>, mut request: Request, next: Next) -> Response {
    let sent = cookie(request.headers(), csrf.cookie_name())
        .filter(|value| is_visitor(value))
        .map(str::to_owned);
    let (visitor, fresh) = match sent {
        Some(value) => (Visitor(value), false),
        None => match random_visitor() {
            Ok(visitor) => (visitor, true),
            Err(err) => {
                tracing::error!("visitor cookie: {err}");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        },
    };
    request.extensions_mut().insert(visitor.clone());
    let mut response = next.run(request).await;
    if fresh {
        response
            .headers_mut()
            .append(header::SET_COOKIE, csrf.set_cookie(&visitor));
    }
    response
}

/// The value of cookie `name` in the request's `Cookie` headers, the first if several.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value)
}

/// Only values this web makes are taken, so the MAC input never holds a separator.
fn is_visitor(value: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == VISITOR_BYTES)
}

fn random_visitor() -> Result<Visitor, String> {
    let mut bytes = [0; VISITOR_BYTES];
    getrandom::fill(&mut bytes).map_err(|err| format!("random value: {err}"))?;
    Ok(Visitor(URL_SAFE_NO_PAD.encode(bytes)))
}

fn window_now() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    secs / WINDOW_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_holds_for_its_purpose_and_the_next_window_only() {
        let csrf = Csrf::new(false).unwrap();
        let visitor = random_visitor().unwrap();
        let token = csrf.token_at(&visitor, "tag", 100);
        assert!(csrf.check_at(&visitor, "tag", &token, 100));
        assert!(csrf.check_at(&visitor, "tag", &token, 101));
        assert!(!csrf.check_at(&visitor, "tag", &token, 102));
        assert!(!csrf.check_at(&visitor, "tag", &token, 99));
        assert!(!csrf.check_at(&visitor, "allowlist", &token, 100));
    }

    #[test]
    fn a_token_holds_only_for_the_visitor_it_was_made_for() {
        let csrf = Csrf::new(false).unwrap();
        let (a, b) = (random_visitor().unwrap(), random_visitor().unwrap());
        assert!(csrf.check(&a, "tag", &csrf.token(&a, "tag")));
        assert!(!csrf.check(&b, "tag", &csrf.token(&a, "tag")));
        assert!(!csrf.check(&a, "tag", &csrf.token(&b, "tag")));
    }

    #[test]
    fn tokens_of_another_process_and_junk_are_refused() {
        let (a, b) = (Csrf::new(false).unwrap(), Csrf::new(false).unwrap());
        let visitor = random_visitor().unwrap();
        assert!(!b.check(&visitor, "tag", &a.token(&visitor, "tag")));
        for junk in ["", "x", "!!!", &a.token(&visitor, "tag")[1..]] {
            assert!(!a.check(&visitor, "tag", junk), "{junk:?}");
        }
        assert!(a.check(&visitor, "tag", &a.token(&visitor, "tag")));
    }

    #[test]
    fn only_well_formed_visitor_cookies_are_read() {
        let value = random_visitor().unwrap().0;
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, "a=1; myriad-visitor=x".parse().unwrap());
        headers.append(
            header::COOKIE,
            format!("__Host-myriad-visitor={value}").parse().unwrap(),
        );
        assert_eq!(cookie(&headers, "myriad-visitor"), Some("x"));
        assert_eq!(cookie(&headers, "__Host-myriad-visitor"), Some(&value[..]));
        assert_eq!(cookie(&headers, "b"), None);
        assert!(is_visitor(&value));
        for bad in ["", "x", &value[1..], &format!("{value}AA"), "a\nb"] {
            assert!(!is_visitor(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_cookie_is_http_only_strict_and_secure_with_the_host_prefix_over_https() {
        let visitor = Visitor("v".to_owned());
        assert_eq!(
            Csrf::new(false).unwrap().set_cookie(&visitor),
            "myriad-visitor=v; Path=/; HttpOnly; SameSite=Strict"
        );
        assert_eq!(
            Csrf::new(true).unwrap().set_cookie(&visitor),
            "__Host-myriad-visitor=v; Path=/; HttpOnly; SameSite=Strict; Secure"
        );
    }
}
