use std::collections::HashSet;
use std::net::IpAddr;

use url::Url;

use super::{MAX_REDIRECTS, MAX_URL_BYTES};
use crate::net::Scope;

/// A seed, link or redirect target as the crawl fetches it; `None` for other schemes, which have
/// no host to count under, and for URLs with credentials, which would be sent as basic auth and
/// ingested. Trailing dots leave the host, so `example.org.` and `example.org` share the page
/// limits, the per-host interval, the robots.txt cache and their `/status` entry; likewise an
/// IPv4-mapped IPv6 host becomes its IPv4 address, so it meets the same deny entries.
pub(super) fn crawlable(mut url: Url) -> Option<Url> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    if let Some(host) = url.host_str().filter(|host| host.ends_with('.')) {
        let host = host.trim_end_matches('.').to_owned();
        url.set_host(Some(&host)).ok()?;
    }
    if let Some(url::Host::Ipv6(v6)) = url.host()
        && let Some(v4) = v6.to_ipv4_mapped()
    {
        url.set_ip_host(IpAddr::V4(v4)).ok()?;
    }
    Some(url)
}

/// Public crawls go wherever the address check admits; private crawls stay on the seed hosts.
pub(super) fn stays_in_scope(url: &Url, scope: Scope, seed_hosts: &HashSet<String>) -> bool {
    scope == Scope::Public || url.host_str().is_some_and(|h| seed_hosts.contains(h))
}

/// Whether a redirect chain goes on to `next` (D0009): at most `MAX_REDIRECTS`
/// redirects, no URL twice, none over `MAX_URL_BYTES`, and in scope.
pub(super) fn may_follow(
    chain: &[Url],
    next: &Url,
    scope: Scope,
    seed_hosts: &HashSet<String>,
) -> bool {
    chain.len() <= MAX_REDIRECTS
        && !chain.contains(next)
        && next.as_str().len() <= MAX_URL_BYTES
        && stays_in_scope(next, scope, seed_hosts)
}

/// The folders above `url`, nearest first, up to its host's root, without query or fragment:
/// what is crawled instead of a page's links when its links are not followed.
pub(super) fn parents(url: &Url) -> Vec<Url> {
    let mut parent = url.clone();
    parent.set_query(None);
    parent.set_fragment(None);
    let mut parents = Vec::new();
    // A root with a query has the plain root above it.
    if parent.path() == "/" && url.query().is_some() {
        parents.push(parent.clone());
    }
    while parent.path() != "/" {
        let path = parent.path().trim_end_matches('/');
        let above = path[..path.rfind('/').map_or(0, |at| at + 1)].to_owned();
        parent.set_path(&above);
        parents.push(parent.clone());
    }
    parents
}

/// The registrable domain the domain limit counts by; hosts without one count alone.
pub(super) fn domain_key(host: &str) -> String {
    common::domain_id(host).unwrap_or_else(|_| host.to_owned())
}
