//! Address guard of D0002: which addresses each crawl may connect to, enforced in the client's
//! own resolver so the address that was checked is the address that is connected to.

mod ranges;
#[cfg(test)]
pub mod test_seam;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::{Host, Url};

use common::Refusals;

pub use self::ranges::{Cidr, Ranges};

/// User agent without a contact, kept for the testbed, whose tests match its prefix.
pub const USER_AGENT: &str = "MyriadNode/0.1";
/// Product token matched against robots.txt groups and robots meta names.
pub const ROBOTS_TOKEN: &str = "MyriadNode";

/// The user agent naming `contact` (`MYRIAD_CRAWLER_CONTACT`), so a site operator can reach
/// whoever runs the crawl; without one, [`USER_AGENT`]. Only printable ASCII is accepted, so the
/// value is a valid header, and no parentheses, which would end the comment early.
pub fn user_agent(contact: Option<&str>) -> Result<String, String> {
    let Some(contact) = contact.map(str::trim).filter(|c| !c.is_empty()) else {
        return Ok(USER_AGENT.to_owned());
    };
    if let Some(c) = contact
        .chars()
        .find(|c| !(c.is_ascii_graphic() || *c == ' ') || matches!(c, '(' | ')'))
    {
        return Err(format!(
            "MYRIAD_CRAWLER_CONTACT must be printable ASCII without parentheses, found {c:?}"
        ));
    }
    Ok(format!("{USER_AGENT} (+{contact})"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Public seeds and links: never a private address (rule 1).
    Public,
    /// Operator-configured private seeds: only private addresses, results go to the private index.
    Private,
}

/// The fetch client of one scope: own resolver, no proxy (a proxy would resolve for us), no
/// automatic redirects (each hop is checked by the caller). Time limits are applied per fetch
/// by the caller, so the client has none. `user_agent` comes from [`user_agent`]. The resolver
/// counts its refusals in `refused`. Every fetch of the crawl goes through a client made here,
/// so `accept_unverified_tls` (`MYRIAD_ACCEPT_UNVERIFIED_TLS`) covers all of them.
pub fn client(
    scope: Scope,
    ranges: &Ranges,
    refused: Arc<RefusalCounts>,
    user_agent: &str,
    accept_unverified_tls: bool,
) -> reqwest::Client {
    client_with(
        scope,
        ranges,
        Arc::default(),
        refused,
        user_agent,
        accept_unverified_tls,
    )
}

/// [`client`] whose public resolver also lifts the allow ranges for the host names in
/// `volunteered`, a set that grows while the crawler runs.
pub fn client_with(
    scope: Scope,
    ranges: &Ranges,
    volunteered: Arc<RwLock<HashSet<String>>>,
    refused: Arc<RefusalCounts>,
    user_agent: &str,
    accept_unverified_tls: bool,
) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_danger_accept_invalid_certs(accept_unverified_tls)
        .user_agent(user_agent)
        .dns_resolver(Arc::new(GuardedResolver {
            scope,
            ranges: Arc::new(ranges.clone()),
            volunteered,
            refused,
        }))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client configuration is valid, the user agent checked at startup")
}

/// Checks what the resolver never sees: the scheme, and IP-literal hosts, which reqwest connects
/// to without resolving. Public IP hosts also need the allowlist (rule 4), allow ranges or not,
/// or to lie in the seed scan's ranges, whose hosts are found by address (D0030).
/// A refused literal is counted in `refused`.
pub fn check_url(
    url: &Url,
    scope: Scope,
    ip_allowlist: &[IpAddr],
    ranges: &Ranges,
    refused: &RefusalCounts,
) -> Result<(), Refused> {
    let other = |message: String| Refused {
        reason: None,
        message,
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Err(other(format!("scheme {} not crawled", url.scheme())));
    }
    let ip = match url.host() {
        None => return Err(other("url has no host".into())),
        Some(Host::Domain(_)) => return Ok(()),
        Some(Host::Ipv4(v4)) => IpAddr::V4(v4),
        Some(Host::Ipv6(v6)) => IpAddr::V6(v6),
    };
    if let Err(reason) = admits(scope, ip, ranges) {
        refused.count(reason);
        return Err(Refused {
            reason: Some(reason),
            message: format!("address {ip} {}", reason.describe(scope)),
        });
    }
    let ip = ip.to_canonical();
    let scanned = ranges.scan.iter().any(|range| range.contains(ip));
    if scope == Scope::Public && !ip_allowlist.contains(&ip) && !scanned {
        return Err(other(format!(
            "public IP host {ip} not in MYRIAD_IP_ALLOWLIST"
        )));
    }
    Ok(())
}

/// Whether the public crawl may fetch from every address `host` resolves to, judged as the
/// resolver judges a volunteered host (allow ranges lifted); one refused address refuses the
/// host, as at fetch. `None` when the lookup fails.
pub async fn resolves_publicly(host: &str, ranges: &Ranges) -> Option<bool> {
    #[cfg(test)]
    if test_seam::hangs(host) {
        std::future::pending::<()>().await;
    }
    #[cfg(test)]
    let apparent = match test_seam::lookup(host) {
        Some(test_seam::Mapping::Unchecked(_)) => return Some(true),
        Some(test_seam::Mapping::Apparent(ip)) => Some(SocketAddr::new(ip, 0)),
        None => None,
    };
    #[cfg(not(test))]
    let apparent: Option<SocketAddr> = None;
    #[cfg(test)]
    if let Some(ips) = test_seam::multi(host) {
        return Some(ips.into_iter().all(|ip| volunteerable(ip, ranges)));
    }
    let addrs: Vec<SocketAddr> = match apparent {
        Some(addr) => vec![addr],
        None => tokio::net::lookup_host((host, 0)).await.ok()?.collect(),
    };
    if addrs.is_empty() {
        return None;
    }
    Some(addrs.iter().all(|addr| volunteerable(addr.ip(), ranges)))
}

/// Whether the public crawl may fetch a volunteered name's address `ip`.
fn volunteerable(ip: IpAddr, ranges: &Ranges) -> bool {
    !is_gateway(ip, ranges)
        && matches!(
            admits(Scope::Public, ip, ranges),
            Ok(()) | Err(Refusal::NotAllowed)
        )
}

/// Whether a crawl in `scope` may connect to `ip`, and if not, why. Deny ranges bind both
/// scopes and win over everything; then D0002's scope with the local ranges counted as
/// public; then, for the public crawl, the allow ranges. Unspecified addresses reach the local
/// host on most systems, and multicast or broadcast are never a web server, so neither scope
/// admits them. An IPv6 address embedding IPv4 is denied if it or an embedded address is; the
/// private crawl refuses it, as its packets go through a public relay or translator with the
/// private URL inside; the public crawl admits it only if every embedded address is admitted.
pub fn admits(scope: Scope, ip: IpAddr, ranges: &Ranges) -> Result<(), Refusal> {
    let ip = ip.to_canonical();
    let embedded = match ip {
        IpAddr::V6(v6) => embedded_ipv4(v6),
        IpAddr::V4(_) => [None, None],
    };
    let denied = |ip: IpAddr| ranges.deny.iter().any(|range| range.contains(ip));
    if denied(ip) || embedded.into_iter().flatten().any(|v4| denied(v4.into())) {
        return Err(Refusal::Denied);
    }
    if let IpAddr::V6(v6) = ip {
        if embeds_ipv4_unroutably(v6) {
            return Err(Refusal::Scope);
        }
        if embedded[0].is_some() && scope == Scope::Private {
            return Err(Refusal::Scope);
        }
        if embedded[0].is_some() {
            return embedded
                .into_iter()
                .flatten()
                .filter_map(|v4| admits(scope, v4.into(), ranges).err())
                .min()
                .map_or(Ok(()), Err);
        }
    }
    let unroutable = ip.is_unspecified()
        || ip.is_multicast()
        || matches!(ip, IpAddr::V4(v4) if v4.is_broadcast());
    if unroutable || is_private(ip, &ranges.local) != (scope == Scope::Private) {
        return Err(Refusal::Scope);
    }
    let allowed = ranges.allow.is_empty() || ranges.allow.iter().any(|r| r.contains(ip));
    if scope == Scope::Public && !allowed {
        return Err(Refusal::NotAllowed);
    }
    Ok(())
}

/// [`admits`] for an address that host name `host` resolved to: a name in `allow_hosts` lifts
/// the allow ranges for the public crawl, and nothing else (deny ranges and the scope still
/// apply). A redirect hop resolves its own name, so each hop is judged by its own.
pub fn admits_host(scope: Scope, host: &str, ip: IpAddr, ranges: &Ranges) -> Result<(), Refusal> {
    match admits(scope, ip, ranges) {
        Err(Refusal::NotAllowed) if scope == Scope::Public && ranges.names(host) => Ok(()),
        judged => judged,
    }
}

/// Whether `ip` is the first host address of a local range, where a container network puts its
/// bridge gateway, the host machine. A volunteered name never reaches it: anyone can point a
/// name at it, and the ranges are counted as public only so the demo's own servers are crawled.
pub fn is_gateway(ip: IpAddr, ranges: &Ranges) -> bool {
    let IpAddr::V4(ip) = ip.to_canonical() else {
        return false;
    };
    ranges.local.iter().any(|range| match range {
        // `Cidr::parse` refuses host bits, so below /31 the network's low bits are 0 and +1 fits.
        Cidr::V4 { network, prefix } => *prefix < 31 && u32::from(ip) == network + 1,
        Cidr::V6 { .. } => false,
    })
}

/// D0002's private ranges, exactly as listed there, minus the local ranges. IPv4-mapped
/// IPv6 addresses are judged as the IPv4 address they reach; NAT64, 6to4 and Teredo addresses
/// are private if an IPv4 address they embed is.
pub fn is_private(ip: IpAddr, local: &[Cidr]) -> bool {
    let ip = ip.to_canonical();
    let is_local = || local.iter().any(|range| range.contains(ip));
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            let listed = a == 127
                || a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 169 && b == 254);
            listed && !is_local()
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                || (first & 0xfe00 == 0xfc00 && !is_local())
                || first & 0xffc0 == 0xfe80
                || embedded_ipv4(v6)
                    .into_iter()
                    .flatten()
                    .any(|v4| is_private(IpAddr::V4(v4), local))
        }
    }
}

/// The IPv4 addresses an IPv6 address reaches through a translator or tunnel, judged in its
/// place: NAT64's well-known prefix `64:ff9b::/96`, 6to4 `2002::/16`, and Teredo `2001::/32`
/// with its server and its (inverted) client address.
fn embedded_ipv4(v6: Ipv6Addr) -> [Option<Ipv4Addr>; 2] {
    let s = v6.segments();
    let o = v6.octets();
    let at = |i: usize| Ipv4Addr::new(o[i], o[i + 1], o[i + 2], o[i + 3]);
    match s {
        [0x64, 0xff9b, 0, 0, 0, 0, ..] => [Some(at(12)), None],
        [0x2002, ..] => [Some(at(2)), None],
        [0x2001, 0, ..] => [Some(at(4)), Some(Ipv4Addr::from(!u32::from(at(12))))],
        _ => [None, None],
    }
}

/// IPv6 forms with an IPv4 address inside that no web server uses and whose route is unclear:
/// IPv4-compatible `::a.b.c.d` (`::/96` but `::` and `::1`), IPv4-translated `::ffff:0:0/96`,
/// and NAT64's local-use prefix `64:ff9b:1::/48`.
fn embeds_ipv4_unroutably(v6: Ipv6Addr) -> bool {
    match v6.segments() {
        [0, 0, 0, 0, 0, 0, ..] => !v6.is_loopback() && !v6.is_unspecified(),
        [0, 0, 0, 0, 0xffff, 0, ..] => true,
        [0x64, 0xff9b, 1, ..] => true,
        _ => false,
    }
}

/// Why the address check refused an address, in order of precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    /// Inside a deny range.
    Denied,
    /// Outside the scope of D0002: private, loopback, link-local or unroutable for the public
    /// crawl, public for the private crawl.
    Scope,
    /// Outside the allow ranges (public crawl only).
    NotAllowed,
}

impl Refusal {
    fn describe(self, scope: Scope) -> String {
        match self {
            Self::Denied => "inside MYRIAD_DENY_CIDRS".into(),
            Self::Scope => format!("outside the {scope:?} scope"),
            Self::NotAllowed => "outside MYRIAD_ALLOW_CIDRS".into(),
        }
    }
}

/// A refused URL or address. The resolver's refusal is found again in reqwest's error chain by
/// `refusal`.
#[derive(Debug, Clone)]
pub struct Refused {
    /// `None` for what is no address range: the scheme, a missing host, or a public IP-literal
    /// host outside `MYRIAD_IP_ALLOWLIST`.
    pub reason: Option<Refusal>,
    pub message: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// The resolver's address refusal, if it is `err` or one of its sources.
pub fn refusal(err: &(dyn std::error::Error + 'static)) -> Option<Refusal> {
    let mut current = Some(err);
    while let Some(err) = current {
        if let Some(refused) = err.downcast_ref::<Refused>() {
            return refused.reason;
        }
        current = err.source();
    }
    None
}

/// Refusals of one crawl's address check by reason, for `/status`. One count is one refused
/// host lookup by the resolver or one refused IP-literal URL, re-fetch checks of peer results
/// included; a host whose robots.txt lookup was refused is not looked up again for its pages.
#[derive(Debug, Default)]
pub struct RefusalCounts {
    scope: AtomicU32,
    not_allowed: AtomicU32,
    denied: AtomicU32,
}

impl RefusalCounts {
    fn count(&self, refusal: Refusal) {
        let counter = match refusal {
            Refusal::Denied => &self.denied,
            Refusal::Scope => &self.scope,
            Refusal::NotAllowed => &self.not_allowed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self) -> Refusals {
        Refusals {
            private: self.scope.load(Ordering::Relaxed),
            not_allowed: self.not_allowed.load(Ordering::Relaxed),
            denied: self.denied.load(Ordering::Relaxed),
        }
    }
}

struct GuardedResolver {
    scope: Scope,
    ranges: Arc<Ranges>,
    volunteered: Arc<RwLock<HashSet<String>>>,
    refused: Arc<RefusalCounts>,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let scope = self.scope;
        let ranges = Arc::clone(&self.ranges);
        let volunteered = Arc::clone(&self.volunteered);
        let counts = Arc::clone(&self.refused);
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // Neither error names the host: re-fetch checks of peer results resolve here too,
            // and their errors reach debug lines without a URL.
            let refused =
                |ip: IpAddr, reason: Refusal| -> Box<dyn std::error::Error + Send + Sync> {
                    counts.count(reason);
                    Box::new(Refused {
                        reason: Some(reason),
                        message: format!("resolves to {ip} {}", reason.describe(scope)),
                    })
                };
            // The seam replaces only the lookup: an apparent answer goes through the checks
            // below and is connected to on loopback.
            #[cfg(test)]
            let apparent = match test_seam::lookup(&host) {
                Some(test_seam::Mapping::Unchecked(ip)) if scope == Scope::Public => {
                    return Ok(Box::new(std::iter::once(SocketAddr::new(ip, 0))) as Addrs);
                }
                Some(test_seam::Mapping::Apparent(ip)) => Some(SocketAddr::new(ip, 0)),
                _ => None,
            };
            #[cfg(not(test))]
            let apparent: Option<SocketAddr> = None;
            let addrs: Vec<SocketAddr> = match apparent {
                Some(addr) => vec![addr],
                None => tokio::net::lookup_host((host.as_str(), 0)).await?.collect(),
            };
            // A host with any address outside the scope is refused whole, so the connector
            // cannot fall back to the outside address.
            if let Some((ip, reason)) = addrs.iter().find_map(|addr| {
                let is_volunteered =
                    scope == Scope::Public && volunteered.read().unwrap().contains(&host);
                if is_volunteered && is_gateway(addr.ip(), &ranges) {
                    return Some((addr.ip(), Refusal::Scope));
                }
                let refused = match admits_host(scope, &host, addr.ip(), &ranges) {
                    // A volunteered site is crawled outside the allow ranges; deny ranges and
                    // the scope still apply.
                    Err(Refusal::NotAllowed) if is_volunteered => return None,
                    judged => judged.err()?,
                };
                Some((addr.ip(), refused))
            }) {
                return Err(refused(ip, reason));
            }
            if addrs.is_empty() {
                return Err("the name has no address".into());
            }
            #[cfg(test)]
            let addrs = if apparent.is_some() {
                vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)]
            } else {
                addrs
            };
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}
