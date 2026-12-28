//! Hostile-input guards for the filter hosts users name (D0060): the one form a user filter's
//! URL may take, and the addresses the engine may connect to for a host outside the trusted
//! network.
//! The address check runs in the client's own resolver, so the address checked is the address
//! connected to (no DNS rebinding between a check and the fetch); IP-literal hosts, which reqwest
//! connects to without resolving, are checked from the URL.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use common::filters::is_filter_name;

/// Longest filter URL taken; `https://<253-character host>:65535/filters/<64 characters>` fits.
pub(super) const MAX_URL_BYTES: usize = 512;
/// Bounds of one request to an outside host; the caller bounds a user's whole request apart.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The Fetch standard's bad ports: services a browser never sends HTTP to (mail, SSH, DNS,
/// NFS, IRC, SIP, ...), so a crafted filter URL cannot aim the engine's requests at them.
const BAD_PORTS: [u16; 82] = [
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
    103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
    512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
    995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
    6669, 6679, 6697, 10080,
];

/// What a refused outside host is told; the same for every reason, so it says nothing of what
/// answers at the address.
pub(super) const NOT_PUBLIC: &str = "the filter's host is not at a public address";

/// `text` as the one URL a user's filter is kept under,
/// `http[s]://<host>[:<port>]/filters/<name>`, or why not. A `#key=` fragment and trailing
/// slashes are dropped; the host is lowercased and in ASCII (an IDN as punycode, so a look-alike
/// shows as `xn--`), IPv4 forms such as `0x7f.1` are written out, and a default port is left
/// out. Refused: other schemes, credentials, whitespace, control characters and backslashes
/// anywhere, a host that is no letter-digit-hyphen name or IP address (a trailing dot, an IPv6
/// zone), port 0 and the bad ports, a query, and any path but `/filters/` and a name of
/// lowercase letters, digits and hyphens (so no percent-encoding).
pub(super) fn filter_url(text: &str) -> Result<String, &'static str> {
    let text = text.split('#').next().unwrap_or_default();
    let text = text.trim_end_matches('/');
    if text.len() > MAX_URL_BYTES {
        return Err("url: longer than 512 bytes");
    }
    if text.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\') {
        return Err("url: whitespace, control characters or backslashes");
    }
    if text.contains('@') {
        return Err("url: credentials are not taken");
    }
    let url = reqwest::Url::parse(text).map_err(|_| "url: not a URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("url: only http and https");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url: credentials are not taken");
    }
    let host = url.host_str().ok_or("url: no host")?;
    if ip_literal(host).is_none() && !host_name(host) {
        return Err("url: the host is no name of letters, digits, hyphens and dots");
    }
    if let Some(port) = url.port()
        && (port == 0 || BAD_PORTS.contains(&port))
    {
        return Err("url: a port filters are not served on");
    }
    if url.query().is_some() {
        return Err("url: a query is not taken");
    }
    let name = url.path().strip_prefix("/filters/").unwrap_or_default();
    if !is_filter_name(name) {
        return Err(
            "url: the path must be /filters/<name>, the name 1 to 64 lowercase letters, digits and hyphens",
        );
    }
    Ok(url.as_str().to_owned())
}

/// Whether `host` is a DNS name in ASCII: at most 253 characters, labels of 1 to 63 lowercase
/// letters, digits and hyphens, no label starting or ending with a hyphen, no trailing dot.
fn host_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The address of an IP-literal host as the URL parser wrote it (`[::1]` with brackets).
pub(super) fn ip_literal(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// Why the engine may not fetch the outside host of `url` (a URL [`filter_url`] took), judged
/// from the URL alone: an IP literal that is not publicly routable, or a name that is never
/// public (one label, `localhost`, `.local`, `.internal`, `.home.arpa`). Names are judged again
/// by every address they resolve to, at connect time ([`client`]).
pub(super) fn host_refusal(url: &str) -> Option<&'static str> {
    let Ok(url) = reqwest::Url::parse(url) else {
        return Some(NOT_PUBLIC);
    };
    let host = url.host_str().unwrap_or_default();
    if let Some(ip) = ip_literal(host) {
        return (!routable(ip)).then_some(NOT_PUBLIC);
    }
    let private_name = !host.contains('.')
        || host == "localhost"
        || [".localhost", ".local", ".internal", ".home.arpa"]
            .iter()
            .any(|suffix| host.ends_with(suffix));
    private_name.then_some(NOT_PUBLIC)
}

/// Every address `host` resolves to when all are publicly routable; `None` when one is not,
/// or the name has none or does not resolve within 5 s.
pub(super) async fn public_addresses(host: &str) -> Option<Vec<SocketAddr>> {
    #[cfg(test)]
    if let Some(ips) = test_dns::lookup(host) {
        // An admitted test answer is connected to on loopback, where the test's server runs.
        let public = !ips.is_empty() && ips.into_iter().all(routable);
        return public.then(|| vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))]);
    }
    // A name server that never answers holds no request longer than a connection may take.
    let lookup = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, 0)));
    let addresses: Vec<SocketAddr> = lookup.await.ok()?.ok()?.collect();
    let public = !addresses.is_empty() && addresses.iter().all(|a| routable(a.ip()));
    public.then_some(addresses)
}

/// The client for outside hosts: no redirects, no proxy (a proxy would resolve the name itself),
/// bounded times, no idle connections kept (each request resolves and is checked anew), and
/// unless `allow_private` (`MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS`) a resolver that refuses a name
/// with any address that is not publicly routable. reqwest is built without decompression, so
/// a body's size is its size on the wire.
pub(crate) fn client(allow_private: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .pool_max_idle_per_host(0)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT);
    let builder = match allow_private {
        true => builder,
        false => builder.dns_resolver(Arc::new(PublicOnly)),
    };
    builder
        .build()
        .expect("TLS backend already built the engine's client at start")
}

struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            match public_addresses(&host).await {
                Some(addresses) => Ok(Box::new(addresses.into_iter()) as Addrs),
                None => Err(NOT_PUBLIC.into()),
            }
        })
    }
}

/// Whether `ip` is a publicly routable unicast address. IPv6 addresses that reach an IPv4
/// address (mapped, NAT64's well-known prefix as DNS64 answers on IPv6-only networks, 6to4)
/// are judged by it; other IPv4-embedding forms and Teredo are refused.
pub(super) fn routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => routable_v4(ip),
        IpAddr::V6(ip) => routable_v6(ip),
    }
}

fn routable_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let reserved = a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        // Multicast, reserved and broadcast.
        || a >= 224;
    !(reserved
        || ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation())
}

fn routable_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let o = ip.octets();
    let v4_at = |i: usize| Ipv4Addr::new(o[i], o[i + 1], o[i + 2], o[i + 3]);
    match s {
        [0, 0, 0, 0, 0, 0xffff, _, _] | [0x64, 0xff9b, 0, 0, 0, 0, _, _] => routable_v4(v4_at(12)),
        [0x2002, ..] => routable_v4(v4_at(2)),
        // `::/64`: unspecified, loopback, IPv4-compatible and -translated; then local-use NAT64,
        // discard, Teredo and documentation.
        [0, 0, 0, 0, ..] | [0x64, 0xff9b, ..] | [0x100, 0, 0, 0, ..] | [0x2001, 0, ..] => false,
        [0x2001, 0xdb8, ..] => false,
        [first, ..] => {
            let unique_local = first & 0xfe00 == 0xfc00;
            let link_or_site_local = first & 0xff80 == 0xfe80;
            let multicast = first & 0xff00 == 0xff00;
            !(unique_local || link_or_site_local || multicast)
        }
    }
}

/// Test-only answers for [`public_addresses`], so a test can name a host that resolves to any
/// address while its server runs on loopback. Compiled only into tests.
#[cfg(test)]
pub(crate) mod test_dns {
    use std::collections::HashMap;
    use std::net::IpAddr;
    use std::sync::Mutex;

    static NAMES: Mutex<Option<HashMap<String, Vec<Vec<IpAddr>>>>> = Mutex::new(None);

    /// `name` gives `answers` in turn, one per lookup, the last one from then on: a name whose
    /// answer changes between lookups, as under DNS rebinding. Each answer may hold several
    /// addresses.
    pub fn set(name: &str, answers: &[&[IpAddr]]) {
        let answers = answers.iter().map(|ips| ips.to_vec()).collect();
        let mut names = NAMES.lock().unwrap();
        names
            .get_or_insert_with(HashMap::new)
            .insert(name.to_owned(), answers);
    }

    pub(super) fn lookup(name: &str) -> Option<Vec<IpAddr>> {
        let mut names = NAMES.lock().unwrap();
        let answers = names.as_mut()?.get_mut(name)?;
        let answer = answers.first()?.clone();
        if answers.len() > 1 {
            answers.remove(0);
        }
        Some(answer)
    }
}

#[cfg(test)]
mod tests;
