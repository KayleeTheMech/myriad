//! Canonical page ids and domain ids: every crate keys filters, votes and the index by these, so two
//! spellings of the same page must map to one id and two different pages must not.

use std::fmt;

use url::{Host, Url};

/// Query parameters that only identify the click or campaign, never the page. Matched in lowercase.
/// `ref` and `source` are not listed, since sites also use them for content.
const TRACKING_PARAMS: &[&str] = &[
    "fbclid", "gclid", "dclid", "gbraid", "wbraid", "msclkid", "twclid", "yclid", "igshid",
    "mc_cid", "mc_eid", "_hsenc", "_hsmi", "_ga", "_gl", "si", "mkt_tok",
];
const TRACKING_PREFIXES: &[&str] = &["utm_", "oly_", "vero_"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    InvalidUrl(url::ParseError),
    UnsupportedScheme(String),
    MissingHost,
    /// Hosts that are themselves a public suffix (`github.io`, `localhost`).
    NoRegistrableDomain,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(e) => write!(f, "invalid url: {e}"),
            Self::UnsupportedScheme(s) => {
                write!(f, "unsupported scheme {s:?}, only http and https")
            }
            Self::MissingHost => f.write_str("url has no host"),
            Self::NoRegistrableDomain => f.write_str("host has no registrable domain"),
        }
    }
}

impl std::error::Error for IdError {}

/// Canonical page id: `host[:port]/path[?query]`, without scheme, credentials or fragment.
///
/// The scheme is dropped so `http` and `https` copies of a page share one id; ports 80 and 443 are
/// dropped for the same reason. The host keeps its subdomains, so language editions such as
/// `de.wikipedia.org` and `en.wikipedia.org` stay distinct. Tracking parameters are removed and the
/// rest are sorted by key, keeping the order of repeated keys, which servers may depend on.
pub fn canonical_page_id(url: &str) -> Result<String, IdError> {
    let url = Url::parse(url).map_err(IdError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(IdError::UnsupportedScheme(url.scheme().to_owned()));
    }
    // `example.org.` is the fully qualified spelling of `example.org`.
    let host = url
        .host_str()
        .map(|host| host.trim_end_matches('.'))
        .filter(|host| !host.is_empty())
        .ok_or(IdError::MissingHost)?;

    let mut id = host.to_owned();
    if let Some(port) = url.port().filter(|port| !matches!(port, 80 | 443)) {
        id.push_str(&format!(":{port}"));
    }
    id.push_str(&normalize_percent_escapes(url.path()));

    let mut params: Vec<String> = url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|param| !param.is_empty())
        .map(normalize_percent_escapes)
        .filter(|param| !is_tracking_param(param_key(param)))
        .collect();
    params.sort_by(|a, b| param_key(a).cmp(param_key(b)));
    if !params.is_empty() {
        id.push('?');
        id.push_str(&params.join("&"));
    }
    Ok(id)
}

/// Domain id: the registrable domain of `host` per the Public Suffix List, private section
/// included, so `alice.github.io` and `bob.github.io` are separate domains that can be judged
/// separately.
///
/// An IP host is its own domain id, spelled as in page ids (`127.0.0.1`, `[::1]`); which IP hosts
/// are crawled at all is the crawler's decision (D0002).
pub fn domain_id(host: &str) -> Result<String, IdError> {
    match Host::parse(host).map_err(IdError::InvalidUrl)? {
        Host::Domain(domain) => psl::domain_str(&domain)
            .map(str::to_owned)
            .ok_or(IdError::NoRegistrableDomain),
        ip @ (Host::Ipv4(_) | Host::Ipv6(_)) => Ok(ip.to_string()),
    }
}

fn is_tracking_param(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    TRACKING_PREFIXES
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || TRACKING_PARAMS.contains(&key.as_str())
}

fn param_key(param: &str) -> &str {
    param.split_once('=').map_or(param, |(key, _)| key)
}

/// Decodes escapes of unreserved characters and uppercases the rest (RFC 3986 6.2.2), so both
/// spellings of the same URL compare equal. `s` is ASCII, as the `url` crate serialises it.
fn normalize_percent_escapes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                out.push(byte as char);
                i += 3;
            }
            Some(byte) => {
                out.push_str(&format!("%{byte:02X}"));
                i += 3;
            }
            None => {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
    }
    out
}

/// Longest id, `page:` or `domain:` form, any service takes; the filters service's bound, so a
/// longer id would fail a whole set.
pub const MAX_ID_BYTES: usize = 2_048;

/// `page:<canonical page id>` of a URL (D0001, D0050).
pub fn page_id(url: &str) -> Result<String, IdError> {
    Ok(format!("page:{}", canonical_page_id(url)?))
}

/// `domain:<domain id>` of a URL's host.
pub fn domain_id_of_url(url: &str) -> Result<String, IdError> {
    domain_of(&page_id(url)?).ok_or(IdError::NoRegistrableDomain)
}

/// The `domain:` id an id falls under: itself for a domain id, its host's domain for a page id.
/// `None` for other strings and for hosts without a registrable domain.
pub fn domain_of(id: &str) -> Option<String> {
    if id.starts_with("domain:") {
        return Some(id.to_owned());
    }
    let host = host_of(id.strip_prefix("page:")?);
    domain_id(host)
        .ok()
        .map(|domain| format!("domain:{domain}"))
}

/// Host of a canonical page id, without its port.
fn host_of(page: &str) -> &str {
    let authority = page.split('/').next().unwrap_or_default();
    if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
}

/// Domains whose domain id and root page are unlabelable, since a label there would cover a
/// whole platform; their single pages, and subdomains that are domains of their own, stay
/// labelable. Platform roots and shared-hosting suffixes (D0001).
const UNLABELABLE_ROOTS: &[&str] = &[
    "twitter.com",
    "x.com",
    "facebook.com",
    "instagram.com",
    "threads.net",
    "youtube.com",
    "tiktok.com",
    "reddit.com",
    "tumblr.com",
    "medium.com",
    "substack.com",
    "linkedin.com",
    "pinterest.com",
    "quora.com",
    "github.com",
    "gitlab.com",
    "google.com",
    "wikipedia.org",
    "wikimedia.org",
    "bsky.app",
    "mastodon.social",
    "blogspot.com",
    "wordpress.com",
    "github.io",
    "gitlab.io",
    "netlify.app",
    "pages.dev",
    "vercel.app",
    "herokuapp.com",
    "neocities.org",
    "wixsite.com",
    "weebly.com",
    "carrd.co",
];

/// Hosts where no id is labelable, subdomains included: a label would land on whatever they
/// redirect to or copy. Shorteners and archives (D0001).
const UNLABELABLE_HOSTS: &[&str] = &[
    "bit.ly",
    "t.co",
    "tinyurl.com",
    "goo.gl",
    "ow.ly",
    "buff.ly",
    "is.gd",
    "lnkd.in",
    "rebrand.ly",
    "cutt.ly",
    "archive.org",
    "archive.today",
    "archive.ph",
    "archive.is",
    "archive.li",
    "archive.vn",
    "archive.md",
    "webcache.googleusercontent.com",
];

/// Whether `id` is on the unlabelable denylist. Applies to every label filter, whatever its role,
/// never to block.
pub fn is_unlabelable(id: &str) -> bool {
    let on = |host: &str, entry: &str| {
        host == entry
            || host
                .strip_suffix(entry)
                .is_some_and(|rest| rest.ends_with('.'))
    };
    if let Some(domain) = id.strip_prefix("domain:") {
        return UNLABELABLE_ROOTS.contains(&domain)
            || UNLABELABLE_HOSTS.iter().any(|entry| on(domain, entry));
    }
    let Some(page) = id.strip_prefix("page:") else {
        return false;
    };
    let host = host_of(page);
    if UNLABELABLE_HOSTS.iter().any(|entry| on(host, entry)) {
        return true;
    }
    let path = &page[page.find('/').unwrap_or(page.len())..];
    let root = path.is_empty() || path == "/" || path.starts_with("/?");
    root && UNLABELABLE_ROOTS
        .iter()
        .any(|entry| host == *entry || host.strip_prefix("www.") == Some(entry))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn id(url: &str) -> String {
        canonical_page_id(url).unwrap()
    }

    #[test]
    fn ids_and_domains_follow_adr_0001() {
        assert_eq!(
            page_id("https://Blog.test:7100/a?utm_source=x#f").unwrap(),
            "page:blog.test:7100/a"
        );
        assert_eq!(
            domain_id_of_url("http://www.alice.github.io/x").unwrap(),
            "domain:alice.github.io"
        );
        assert_eq!(
            domain_of("page:de.wikipedia.test:7100/wiki/X").unwrap(),
            "domain:wikipedia.test"
        );
        assert_eq!(domain_of("page:[::1]:8080/x").unwrap(), "domain:[::1]");
        assert_eq!(domain_of("page:10.0.0.1/").unwrap(), "domain:10.0.0.1");
        assert_eq!(domain_of("domain:blog.test").unwrap(), "domain:blog.test");
        assert_eq!(domain_of("page:github.io/"), None);
        assert_eq!(domain_of("blog.test/"), None);
        assert!(domain_id_of_url("ftp://blog.test/").is_err());
    }

    #[test]
    fn unlabelable_denylist_covers_roots_shorteners_and_archives_only() {
        for id in [
            "domain:twitter.com",
            "page:twitter.com/",
            "page:www.reddit.com/?feed=home",
            "domain:github.io",
            "page:github.io/",
            "page:bit.ly/abc",
            "domain:t.co",
            "page:web.archive.org/web/2020/https://blog.test/",
            "page:archive.ph/xyz",
        ] {
            assert!(is_unlabelable(id), "{id}");
        }
        for id in [
            "page:twitter.com/someone",
            "page:en.wikipedia.org/wiki/Example",
            "domain:alice.github.io",
            "page:alice.github.io/",
            "domain:blog.test",
            "page:notbit.ly/abc",
            "page:blog.test/",
            "twitter.com",
        ] {
            assert!(!is_unlabelable(id), "{id}");
        }
    }

    #[test]
    fn host_is_lowercased_and_scheme_dropped() {
        assert_eq!(id("HTTPS://Example.ORG/Path"), "example.org/Path");
        assert_eq!(id("http://example.org/Path"), "example.org/Path");
    }

    #[test]
    fn idn_host_becomes_punycode() {
        assert_eq!(id("https://Bücher.example/"), "xn--bcher-kva.example/");
    }

    #[test]
    fn default_ports_dropped_other_ports_kept() {
        assert_eq!(id("http://example.org:80/"), "example.org/");
        assert_eq!(id("https://example.org:443/"), "example.org/");
        assert_eq!(id("http://example.org:443/"), "example.org/");
        assert_eq!(id("https://example.org:8443/"), "example.org:8443/");
    }

    #[test]
    fn fragment_and_credentials_dropped() {
        assert_eq!(id("https://user:pw@example.org/a#section"), "example.org/a");
    }

    #[test]
    fn www_is_kept() {
        assert_eq!(id("https://www.example.org/"), "www.example.org/");
    }

    #[test]
    fn empty_path_becomes_slash_but_trailing_slash_is_kept() {
        assert_eq!(id("https://example.org"), "example.org/");
        assert_eq!(id("https://example.org/a/"), "example.org/a/");
        assert_ne!(id("https://example.org/a/"), id("https://example.org/a"));
    }

    #[test]
    fn dot_segments_resolved() {
        assert_eq!(id("https://example.org/a/./b/../c"), "example.org/a/c");
        assert_eq!(id("https://example.org/a/%2e%2E/c"), "example.org/c");
    }

    #[test]
    fn unreserved_escapes_decoded_others_uppercased() {
        assert_eq!(
            id("https://example.org/%7Euser/%41b%2fc%3a"),
            "example.org/~user/Ab%2Fc%3A"
        );
        assert_eq!(
            id("https://example.org/?q=a%2db%2c"),
            "example.org/?q=a-b%2C"
        );
    }

    #[test]
    fn path_case_kept() {
        assert_ne!(
            id("https://example.org/Wiki"),
            id("https://example.org/wiki")
        );
    }

    #[test]
    fn tracking_params_stripped() {
        assert_eq!(
            id("https://example.org/a?utm_source=x&id=7&fbclid=1&gclid=2&utm_medium=y"),
            "example.org/a?id=7"
        );
        assert_eq!(id("https://example.org/a?utm_source=x"), "example.org/a");
        assert_eq!(id("https://example.org/a?utm%5Fsource=x"), "example.org/a");
    }

    #[test]
    fn tracking_param_match_ignores_case() {
        assert_eq!(
            id("https://example.org/?UTM_Source=x&FBCLID=1"),
            "example.org/"
        );
    }

    #[test]
    fn extended_tracking_params_stripped_but_ref_and_source_kept() {
        assert_eq!(
            id(
                "https://example.org/?_ga=1&_gl=2&si=3&mkt_tok=4&oly_enc_id=5&vero_id=6&ref=a&source=b"
            ),
            "example.org/?ref=a&source=b"
        );
    }

    #[test]
    fn query_sorted_by_key_keeping_repeated_key_order() {
        assert_eq!(
            id("https://example.org/?b=2&a=9&b=1&&a=3"),
            "example.org/?a=9&a=3&b=2&b=1"
        );
    }

    #[test]
    fn empty_query_dropped() {
        assert_eq!(id("https://example.org/a?"), "example.org/a");
    }

    #[test]
    fn language_subdomain_kept() {
        assert_eq!(
            id("https://de.wikipedia.org/wiki/Rust_(Programmiersprache)"),
            "de.wikipedia.org/wiki/Rust_(Programmiersprache)"
        );
        assert_ne!(
            id("https://de.wikipedia.org/wiki/Rust"),
            id("https://en.wikipedia.org/wiki/Rust")
        );
    }

    #[test]
    fn non_http_schemes_and_garbage_rejected() {
        assert_eq!(
            canonical_page_id("ftp://example.org/"),
            Err(IdError::UnsupportedScheme("ftp".into()))
        );
        assert!(matches!(
            canonical_page_id("mailto:a@example.org"),
            Err(IdError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            canonical_page_id("not a url"),
            Err(IdError::InvalidUrl(_))
        ));
    }

    #[test]
    fn ip_hosts_are_valid_page_ids() {
        assert_eq!(id("http://127.0.0.1:8080/x"), "127.0.0.1:8080/x");
        assert_eq!(id("http://[::1]/x"), "[::1]/x");
    }

    #[test]
    fn domain_id_uses_psl_private_section() {
        assert_eq!(domain_id("alice.github.io").unwrap(), "alice.github.io");
        assert_eq!(domain_id("www.alice.github.io").unwrap(), "alice.github.io");
        assert_eq!(domain_id("bob.blogspot.com").unwrap(), "bob.blogspot.com");
        assert_ne!(domain_id("alice.github.io"), domain_id("bob.github.io"));
        assert_eq!(domain_id("github.io"), Err(IdError::NoRegistrableDomain));
        assert_eq!(domain_id("blogspot.com"), Err(IdError::NoRegistrableDomain));
    }

    #[test]
    fn domain_id_uses_psl_icann_section() {
        assert_eq!(domain_id("de.wikipedia.org").unwrap(), "wikipedia.org");
        assert_eq!(domain_id("news.bbc.co.uk").unwrap(), "bbc.co.uk");
        assert_eq!(domain_id("github.com").unwrap(), "github.com");
    }

    #[test]
    fn domain_id_normalises_case_and_idn() {
        assert_eq!(domain_id("WWW.Example.COM").unwrap(), "example.com");
        assert_eq!(domain_id("shop.Bücher.de").unwrap(), "xn--bcher-kva.de");
    }

    #[test]
    fn ip_host_is_its_own_domain_id() {
        assert_eq!(domain_id("127.0.0.1").unwrap(), "127.0.0.1");
        assert_eq!(domain_id("127.1").unwrap(), "127.0.0.1");
        assert_eq!(domain_id("[::1]").unwrap(), "[::1]");
        assert_eq!(domain_id("[0:0::1]").unwrap(), "[::1]");
        let page = id("http://[0:0::1]:8080/x");
        assert!(page.starts_with(&domain_id("[::1]").unwrap()));
    }

    #[test]
    fn domain_id_rejects_bare_suffixes() {
        assert_eq!(domain_id("co.uk"), Err(IdError::NoRegistrableDomain));
        assert_eq!(domain_id("localhost"), Err(IdError::NoRegistrableDomain));
        assert!(matches!(domain_id(""), Err(IdError::InvalidUrl(_))));
    }

    #[test]
    fn domain_id_of_unlisted_tld_uses_psl_default_rule() {
        assert_eq!(
            domain_id("www.example.unlistedtld").unwrap(),
            "example.unlistedtld"
        );
    }

    #[test]
    fn trailing_dot_stripped() {
        assert_eq!(id("https://example.org./"), "example.org/");
        assert_eq!(id("https://example.org.:8080/a"), "example.org:8080/a");
        assert_eq!(domain_id("www.example.org.").unwrap(), "example.org");
        assert_eq!(canonical_page_id("http://./"), Err(IdError::MissingHost));
    }

    fn url_strategy() -> impl Strategy<Value = String> {
        let host = "([a-zA-Z0-9]{1,8}\\.){1,3}(com|org|DE|io)";
        let port = prop::option::of(prop::sample::select(vec![80u16, 443, 8080]));
        let segment = prop::sample::select(vec![
            "a", "B", ".", "..", "%2e", "%7E", "%41", "%2f", "%e4", "ä", "x y", "",
        ]);
        let key = prop::sample::select(vec![
            "id",
            "utm_source",
            "utm_Medium",
            "utm%5Fterm",
            "fbclid",
            "gclid",
            "q",
            "B",
            "",
        ]);
        let value = "[a-z0-9%+]{0,4}";
        let fragment = prop::option::of("[a-z#?]{0,4}");
        (
            prop::sample::select(vec!["http", "HTTPS"]),
            host,
            port,
            prop::collection::vec(segment, 0..5),
            prop::option::of(prop::collection::vec((key, value), 0..5)),
            fragment,
        )
            .prop_map(|(scheme, host, port, path, query, fragment)| {
                let mut url = format!("{scheme}://{host}");
                if let Some(port) = port {
                    url.push_str(&format!(":{port}"));
                }
                for segment in path {
                    url.push('/');
                    url.push_str(segment);
                }
                if let Some(query) = query {
                    let pairs: Vec<String> =
                        query.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    url.push('?');
                    url.push_str(&pairs.join("&"));
                }
                if let Some(fragment) = fragment {
                    url.push('#');
                    url.push_str(&fragment);
                }
                url
            })
    }

    proptest! {
        #[test]
        fn canonical_is_idempotent(url in url_strategy()) {
            let first = id(&url);
            prop_assert_eq!(id(&format!("https://{first}")), first);
        }

        #[test]
        fn tracking_params_never_survive(url in url_strategy()) {
            let canonical = id(&url);
            if let Some((_, query)) = canonical.split_once('?') {
                for param in query.split('&') {
                    prop_assert!(!is_tracking_param(param_key(param)), "{} in {}", param, canonical);
                }
            }
        }

        #[test]
        fn host_is_always_lowercase(url in url_strategy()) {
            let canonical = id(&url);
            let host = canonical.split('/').next().unwrap();
            prop_assert_eq!(host, host.to_ascii_lowercase());
        }
    }
}
