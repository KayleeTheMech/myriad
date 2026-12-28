//! The operator's address ranges, parsed at startup.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Host;

/// An IPv4 or IPv6 address range, `address/prefix` with no host bits set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cidr {
    V4 { network: u32, prefix: u32 },
    V6 { network: u128, prefix: u32 },
}

impl Cidr {
    /// Any range of either family. IPv4-mapped IPv6 ranges are refused: the check judges a
    /// mapped address as its IPv4 address, so such a range would never match.
    pub fn parse(s: &str) -> Result<Self, String> {
        let invalid = |why: &str| format!("{s:?} {why}");
        let (addr, prefix) = s
            .split_once('/')
            .ok_or_else(|| invalid("is not a range address/prefix"))?;
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| invalid("does not start with an IP address"))?;
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let prefix: u32 = prefix
            .parse()
            .ok()
            .filter(|p| *p <= bits)
            .ok_or_else(|| invalid(&format!("has no prefix length from 0 to {bits}")))?;
        let range = match addr {
            IpAddr::V4(v4) => Self::V4 {
                network: u32::from(v4),
                prefix,
            },
            IpAddr::V6(v6) => {
                if v6.to_ipv4_mapped().is_some() {
                    return Err(invalid("is IPv4-mapped; write the IPv4 range"));
                }
                Self::V6 {
                    network: u128::from(v6),
                    prefix,
                }
            }
        };
        if !range.contains(addr) {
            return Err(invalid("has host bits set"));
        }
        Ok(range)
    }

    /// A local range: IPv4 inside `10.0.0.0/8`, `172.16.0.0/12` or `192.168.0.0/16` and /16 or
    /// narrower; IPv6 inside `fc00::/7` and /48 or narrower. This keeps loopback, link-local
    /// (cloud metadata) and public ranges out.
    pub fn parse_local(s: &str) -> Result<Self, String> {
        let range = Self::parse(s)?;
        let invalid = |why: &str| Err(format!("{s:?} {why}"));
        // With a prefix at least as long as the block's, the range lies inside the block
        // exactly when its network address does.
        match range {
            Self::V4 { prefix, .. } if prefix < 16 => invalid("is wider than /16"),
            Self::V4 { network, .. }
                if !["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"]
                    .into_iter()
                    .any(|block| block_contains(block, IpAddr::V4(network.into()))) =>
            {
                invalid("is outside 10.0.0.0/8, 172.16.0.0/12 and 192.168.0.0/16")
            }
            Self::V6 { prefix, .. } if prefix < 48 => invalid("is wider than /48"),
            Self::V6 { network, .. } if !block_contains("fc00::/7", IpAddr::V6(network.into())) => {
                invalid("is outside fc00::/7")
            }
            _ => Ok(range),
        }
    }

    /// Whether `ip`, of the same family, lies inside; `ip` is taken as it is, not canonical.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { network, prefix }, IpAddr::V4(v4)) => {
                let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
                u32::from(v4) & mask == network
            }
            (Self::V6 { network, prefix }, IpAddr::V6(v6)) => {
                let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
                u128::from(v6) & mask == network
            }
            _ => false,
        }
    }

    /// Whether `other` lies wholly inside this range.
    pub fn covers(&self, other: &Cidr) -> bool {
        match (*self, *other) {
            (
                Self::V4 { prefix, .. },
                Self::V4 {
                    network,
                    prefix: inner,
                },
            ) => prefix <= inner && self.contains(IpAddr::V4(network.into())),
            (
                Self::V6 { prefix, .. },
                Self::V6 {
                    network,
                    prefix: inner,
                },
            ) => prefix <= inner && self.contains(IpAddr::V6(network.into())),
            _ => false,
        }
    }

    /// Whether the two ranges share an address: then one covers the other.
    pub fn overlaps(&self, other: &Cidr) -> bool {
        self.covers(other) || other.covers(self)
    }

    /// The addresses a scan probes: every address of an IPv4 range but its network and
    /// broadcast address when it has more than two; none of an IPv6 range.
    pub fn hosts(&self) -> impl Iterator<Item = Ipv4Addr> {
        let (first, last) = match *self {
            Self::V4 { network, prefix } => {
                let last = network | u32::MAX.checked_shr(prefix).unwrap_or(0);
                if prefix < 31 {
                    (u64::from(network) + 1, u64::from(last) - 1)
                } else {
                    (u64::from(network), u64::from(last))
                }
            }
            // An empty span.
            Self::V6 { .. } => (1, 0),
        };
        (first..=last).map(|n| Ipv4Addr::from(n as u32))
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::V4 { network, prefix } => write!(f, "{}/{prefix}", Ipv4Addr::from(network)),
            Self::V6 { network, prefix } => write!(f, "{}/{prefix}", Ipv6Addr::from(network)),
        }
    }
}

fn block_contains(block: &str, ip: IpAddr) -> bool {
    Cidr::parse(block)
        .expect("the blocks are valid ranges")
        .contains(ip)
}

/// The operator's address ranges (D0019), parsed at startup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ranges {
    /// `MYRIAD_LOCAL_CIDRS`: private ranges both crawls treat as public, as a demo network.
    pub local: Vec<Cidr>,
    /// `MYRIAD_ALLOW_CIDRS`: when set, the only addresses the public crawl connects to, local
    /// ranges included.
    pub allow: Vec<Cidr>,
    /// `MYRIAD_DENY_CIDRS` and `MYRIAD_DENY_CIDRS_FILE`: addresses neither crawl connects to.
    pub deny: Vec<Cidr>,
    /// `MYRIAD_ALLOW_HOSTS` (D0025): host names the public crawl connects to outside
    /// the allow ranges, lowercase; `.example.org` stands for that name and its subdomains.
    pub allow_hosts: Vec<String>,
    /// `MYRIAD_SCAN_CIDRS` (D0030): IPv4 ranges inside the allow ranges, outside the
    /// deny ranges, probed for web ports; their addresses are crawled as IP-literal hosts.
    pub scan: Vec<Cidr>,
}

impl Ranges {
    /// Whether `host`, lowercase and without trailing dot, is one of `allow_hosts`.
    pub fn names(&self, host: &str) -> bool {
        self.allow_hosts
            .iter()
            .any(|entry| match entry.strip_prefix('.') {
                Some(domain) => {
                    host == domain
                        || host
                            .strip_suffix(domain)
                            .is_some_and(|sub| sub.ends_with('.'))
                }
                None => host == entry,
            })
    }

    /// A `MYRIAD_ALLOW_HOSTS` entry: a host name, or `.` and a name for it and its subdomains;
    /// lowercase as URLs carry it, no port, no address (those are ranges or the IP allowlist).
    pub fn parse_host(entry: &str) -> Result<String, String> {
        let name = entry.strip_prefix('.').unwrap_or(entry);
        if name.contains('*') {
            return Err(format!(
                "{entry:?}: no wildcards; .example.org stands for example.org and its subdomains"
            ));
        }
        match Host::parse(name) {
            Ok(Host::Domain(parsed)) if parsed == name && !name.ends_with('.') => {
                Ok(entry.to_owned())
            }
            Ok(Host::Domain(_)) => Err(format!(
                "{entry:?} is not a host name as URLs write it (lowercase, no port, no trailing dot)"
            )),
            Ok(_) => Err(format!(
                "{entry:?} is an address; addresses go in MYRIAD_ALLOW_CIDRS"
            )),
            Err(_) => Err(format!("{entry:?} is not a host name")),
        }
    }
}
