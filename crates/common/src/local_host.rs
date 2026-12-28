//! The DNS-rebinding guard of the engine's user API and the web: only a
//! `Host` naming this machine or a single-label name such as a compose service is answered.
//! Also the rule both use for requests a browser marks as coming from another site.

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Middleware (`axum::middleware::from_fn`) answering 421 unless `Host` passes
/// [`is_local_host`], so a page under another DNS name cannot reach the routes by DNS
/// rebinding. A missing `Host` is refused too.
pub async fn middleware(request: Request, next: Next) -> Response {
    let host = request.headers().get(header::HOST);
    if host
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_local_host)
    {
        next.run(request).await
    } else {
        (StatusCode::MISDIRECTED_REQUEST, "unexpected Host header").into_response()
    }
}

/// [`middleware`] that also answers the names of `allowed` (the web's `MYRIAD_WEB_HOSTS`), for a
/// node whose pages visitors open by its LAN address or DNS name, such as the display page of
/// a congress kiosk (D0097). Use with `axum::middleware::from_fn_with_state`.
pub async fn middleware_allowing(
    axum::extract::State(allowed): axum::extract::State<std::sync::Arc<[String]>>,
    request: Request,
    next: Next,
) -> Response {
    let host = request.headers().get(header::HOST);
    if host
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| is_local_host(host) || is_allowed_host(host, &allowed))
    {
        next.run(request).await
    } else {
        (StatusCode::MISDIRECTED_REQUEST, "unexpected Host header").into_response()
    }
}

/// Whether `host`, without its port, is one of `allowed` (names or addresses, case-insensitive;
/// an IPv6 address in brackets as in a URL).
pub fn is_allowed_host(host: &str, allowed: &[String]) -> bool {
    let name = if host.starts_with('[') {
        match host.split_once(']') {
            Some((address, rest)) if rest.is_empty() || rest.starts_with(':') => {
                &host[..address.len() + 1]
            }
            _ => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                name
            }
            Some(_) => return false,
            None => host,
        }
    };
    !name.is_empty() && allowed.iter().any(|entry| entry.eq_ignore_ascii_case(name))
}

/// Parses `MYRIAD_WEB_HOSTS`: comma-separated host names or addresses, without ports.
pub fn parse_allowed_hosts(value: Option<&str>) -> Result<Vec<String>, String> {
    let mut hosts = Vec::new();
    for entry in value.unwrap_or_default().split(',').map(str::trim) {
        if entry.is_empty() {
            continue;
        }
        let plain = entry.trim_start_matches('[').trim_end_matches(']');
        let valid = plain.parse::<std::net::IpAddr>().is_ok()
            || (!entry.contains(':')
                && entry
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_'));
        if !valid {
            return Err(format!(
                "MYRIAD_WEB_HOSTS: {entry:?} is not a host name or address"
            ));
        }
        let entry = if plain.contains(':') {
            format!("[{plain}]")
        } else {
            entry.to_owned()
        };
        hosts.push(entry);
    }
    Ok(hosts)
}

/// Whether a browser marks the request as started by another site: `Sec-Fetch-Site` other than
/// `none` (typed URL, bookmark) or `same-origin`. Pages cannot set the header. Another port of
/// `localhost` is `same-site`, so that counts as foreign too. Services send no such header.
pub fn is_cross_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .is_some_and(|site| !matches!(site.as_bytes(), b"none" | b"same-origin"))
}

/// `localhost`, `127.0.0.1`, `[::1]` or a name without a dot, each with an optional port.
pub fn is_local_host(host: &str) -> bool {
    let is_port = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = host.strip_prefix('[') {
        return match rest.split_once(']') {
            Some(("::1", "")) => true,
            Some(("::1", port)) => port.strip_prefix(':').is_some_and(is_port),
            _ => false,
        };
    }
    let name = match host.split_once(':') {
        Some((name, port)) if is_port(port) => name,
        Some(_) => return false,
        None => host,
    };
    name.eq_ignore_ascii_case("localhost")
        || name == "127.0.0.1"
        || (!name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_single_label_hosts_pass_and_others_do_not() {
        for host in [
            "localhost",
            "LocalHost:7003",
            "127.0.0.1",
            "127.0.0.1:7000",
            "[::1]",
            "[::1]:7000",
            "engine-1",
            "web_1:7000",
        ] {
            assert!(is_local_host(host), "{host}");
        }
        for host in [
            "",
            "evil.test",
            "evil.test:7003",
            "192.168.1.20:7003",
            "127.0.0.2",
            "localhost.",
            "localhost:",
            "localhost:x",
            "localhost:7003:1",
            "[::2]:7000",
            "[::1]7000",
            "[::1]:",
            "a b",
        ] {
            assert!(!is_local_host(host), "{host:?}");
        }
    }

    #[test]
    fn configured_names_and_addresses_pass_with_any_port_and_nothing_else_does() {
        let allowed =
            parse_allowed_hosts(Some(" myriad.congress.example, 151.217.3.4 ,fd00::7")).unwrap();
        for host in [
            "myriad.congress.example",
            "MYRIAD.congress.example:7000",
            "151.217.3.4",
            "151.217.3.4:7000",
            "[fd00::7]:7000",
        ] {
            assert!(is_allowed_host(host, &allowed), "{host}");
        }
        for host in [
            "congress.example",
            "evil.myriad.congress.example",
            "151.217.3.5",
            "myriad.congress.example:x",
            "[fd00::8]",
            "",
        ] {
            assert!(!is_allowed_host(host, &allowed), "{host:?}");
        }
        assert!(parse_allowed_hosts(Some("a.example:7000")).is_err());
        assert!(parse_allowed_hosts(Some("a b")).is_err());
        assert_eq!(parse_allowed_hosts(None).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn only_requests_from_this_origin_typed_urls_and_services_are_not_cross_site() {
        let site = |value: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(value) = value {
                headers.insert("sec-fetch-site", value.parse().unwrap());
            }
            is_cross_site(&headers)
        };
        for value in [None, Some("none"), Some("same-origin")] {
            assert!(!site(value), "{value:?}");
        }
        for value in ["cross-site", "same-site", "other", ""] {
            assert!(site(Some(value)), "{value:?}");
        }
    }
}
