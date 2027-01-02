//! The crawler's settings, read once at startup from the `MYRIAD_*` variables over the file.

use std::collections::HashSet;
use std::net::IpAddr;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use url::Url;

use common::Language;
use common::config::{Vars, without_credentials};

use crate::crawl::Config;
use crate::net::{self, Cidr, Ranges};

/// The value of `MYRIAD_MAX_DEPTH`, `MYRIAD_MAX_SITE_HOPS` and the `MYRIAD_MAX_PAGES_PER_*` limits
/// that lifts the limit; the frontier and host limits still bound the crawl.
const UNLIMITED: &str = "unlimited";

/// Largest `MYRIAD_SCAN_RATE`.
const MAX_SCAN_RATE: u32 = 1_000;

/// `MYRIAD_SCAN_MAX_ADDRESSES` when unset: a /12.
const DEFAULT_SCAN_MAX_ADDRESSES: u64 = 1 << 20;

/// Everything the crawler reads at startup, from `var`: the environment over the file.
#[derive(Debug, PartialEq)]
pub(crate) struct Startup {
    pub(crate) config: Config,
    pub(crate) index_url: String,
    pub(crate) bind: String,
    pub(crate) filters: Option<common::subscription::EngineFilters>,
    pub(crate) seeds: Vec<Url>,
    /// Bare host names of `MYRIAD_SEEDS` as their `https` and `http` base URLs, in the order tried.
    pub(crate) host_seeds: Vec<[Url; 2]>,
    pub(crate) private_seeds: Vec<Url>,
}

pub(crate) fn startup(var: impl Fn(&str) -> Option<String>) -> Result<Startup, String> {
    let mut config = config(&var)?;
    let name = "MYRIAD_CONTAINED_SEEDS";
    config.contained_seeds = seed_entries(name, var(name), false)?.0;
    crate::crawl::check_volunteered_file(&config)?;
    let filters = common::subscription::engine_filters(&var)?;
    // The first poll's deadline is an instant (`wait_for_engine`), so the wait must fit the clock.
    if let Some(filters) = &filters
        && Instant::now().checked_add(filters.wait).is_none()
    {
        return Err("MYRIAD_FILTER_WAIT_SECS must give a time the clock can represent".into());
    }
    // The share comes from the node's engine.
    if !config.shared_seeds.is_empty() && filters.is_none() {
        return Err("MYRIAD_SHARED_SEEDS needs MYRIAD_ENGINE_URL".into());
    }
    // Without either, nothing names a page of these filters.
    if !config.nofollow_filters.is_empty() && config.classifier.is_none() && filters.is_none() {
        return Err("MYRIAD_NOFOLLOW_FILTERS needs MYRIAD_CLASSIFIER or MYRIAD_ENGINE_URL".into());
    }
    let (seeds, host_seeds) = seed_entries("MYRIAD_SEEDS", var("MYRIAD_SEEDS"), true)?;
    let (private_seeds, _) =
        seed_entries("MYRIAD_PRIVATE_SEEDS", var("MYRIAD_PRIVATE_SEEDS"), false)?;
    Ok(Startup {
        config,
        index_url: var("MYRIAD_INDEX_URL").unwrap_or_else(|| "http://localhost:29171".into()),
        bind: var("MYRIAD_BIND").unwrap_or_else(|| "0.0.0.0:29172".into()),
        filters,
        seeds,
        host_seeds,
        private_seeds,
    })
}

/// The seeds of `name`: http(s) URLs, and with `hosts` also bare host names (`host` or
/// `host:port`) as the `https://` and `http://` URLs they stand for. An invalid entry is logged
/// and skipped; entries given and none valid is an error naming each, so the crawler does not
/// start empty.
fn seed_entries(
    name: &str,
    value: Option<String>,
    hosts: bool,
) -> Result<(Vec<Url>, Vec<[Url; 2]>), String> {
    let (mut urls, mut host_seeds, mut invalid) = (Vec::new(), Vec::new(), Vec::new());
    let given = entries(value);
    for entry in &given {
        let parsed = if entry.contains("://") {
            seed_url(entry).map(|url| urls.push(url))
        } else if hosts {
            host_seed(entry).map(|bases| host_seeds.push(bases))
        } else {
            Err("not a URL (host names are taken by MYRIAD_SEEDS only)".to_owned())
        };
        if let Err(reason) = parsed {
            let shown = without_credentials(entry);
            tracing::warn!("{name}: skipping invalid entry {shown:?}: {reason}");
            invalid.push(format!("{shown:?}: {reason}"));
        }
    }
    if !given.is_empty() && urls.is_empty() && host_seeds.is_empty() {
        return Err(format!(
            "{name} holds no valid seed: {}",
            invalid.join("; ")
        ));
    }
    Ok((urls, host_seeds))
}

fn seed_url(entry: &str) -> Result<Url, String> {
    let url = Url::parse(entry).map_err(|err| format!("not a URL ({err})"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("scheme {} is not crawled", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in a URL are not accepted".into());
    }
    if url.host().is_none() {
        return Err("no host".into());
    }
    Ok(url)
}

/// `https://<entry>/` and `http://<entry>/` for a bare host name with an optional port.
fn host_seed(entry: &str) -> Result<[Url; 2], String> {
    if entry.contains(['/', '?', '#', '@', ' ']) {
        return Err("not a host name (a bare host or host:port, or a full URL)".into());
    }
    let base = |scheme: &str| {
        Url::parse(&format!("{scheme}://{entry}/"))
            .ok()
            .filter(|url| url.host().is_some())
            .ok_or_else(|| "not a host name".to_owned())
    };
    Ok([base("https")?, base("http")?])
}

/// The crawler's settings from `var` (the environment); an invalid value is an error, so the
/// crawler does not start. Unset or empty variables keep their defaults.
pub(crate) fn config(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
    let v = Vars::new(&var);
    let var = |name: &str| v.optional(name);
    let defaults = Config::default();
    // `unlimited` lifts a page, depth or hop limit; unset keeps the default.
    let limit = |name: &str, default: Option<u32>, what: &str| {
        let parsed = v.with(name, |value| {
            if value == UNLIMITED {
                return Ok(None);
            }
            // A page limit cannot be 0; a depth or hop limit can.
            let n = value.parse::<u32>().map_err(|_| what.to_owned())?;
            Ok(Some(n))
        })?;
        Ok::<_, String>(parsed.unwrap_or(default))
    };
    let pages = |name: &str, default: Option<u32>| {
        let what = "a positive integer or \"unlimited\"";
        match limit(name, default, what)? {
            Some(0) => Err(format!("{name}: expected {what}, got \"0\"")),
            other => Ok::<_, String>(other),
        }
    };
    // 0 keeps a crawl that finishes, as unset does.
    let revisit_interval =
        Some(v.seconds("MYRIAD_REVISIT_INTERVAL_S", 0, 0)?).filter(|wait| !wait.is_zero());
    let host_interval = v.millis(
        "MYRIAD_HOST_INTERVAL_MS",
        defaults.host_interval.as_millis() as u64,
        0,
    )?;
    let max_crawl_delay = v.seconds(
        "MYRIAD_MAX_CRAWL_DELAY_SECS",
        defaults.max_crawl_delay.as_secs(),
        0,
    )?;
    // Renamed without an alias; a node still setting the old name must not lose its local
    // ranges unnoticed.
    if v.optional("MYRIAD_TESTBED_CIDRS").is_some() {
        return Err("MYRIAD_TESTBED_CIDRS: renamed to MYRIAD_LOCAL_CIDRS".into());
    }
    let ranges = address_ranges(&var)?;
    let scan_ports = match var("MYRIAD_SCAN_PORTS") {
        None => defaults.scan_ports.clone(),
        Some(value) => {
            let ports = entries(Some(value.clone()))
                .iter()
                .map(|port| match port.parse::<u16>() {
                    Ok(port) if port > 0 => Ok(port),
                    _ => Err(format!("MYRIAD_SCAN_PORTS: {port:?} is not a port")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if ports.is_empty() {
                return Err(format!("MYRIAD_SCAN_PORTS: {value:?} holds no port"));
            }
            ports
        }
    };
    // The scan spaces its connects by 1 s / rate; past a millisecond that is below the timer's
    // resolution, and past 10^9 a zero period.
    let scan_rate = v.number_where(
        "MYRIAD_SCAN_RATE",
        defaults.scan_rate,
        &format!("a whole number from 1 to {MAX_SCAN_RATE} (connects per second)"),
        |rate: &NonZeroU32| rate.get() <= MAX_SCAN_RATE,
    )?;
    // A time limit gives a deadline, so it must fit the clock; no fixed maximum.
    let seconds = |name: &str, default: Duration| v.seconds(name, default.as_secs(), 1);
    let count = |name: &str, default: NonZeroUsize| v.number(name, default);
    let classifier = var("MYRIAD_CLASSIFIER").map(|path| PathBuf::from(path.trim()));
    if let Some(path) = &classifier
        && !path.is_file()
    {
        return Err(format!("MYRIAD_CLASSIFIER: {}: not a file", path.display()));
    }
    let label_sink = match (
        var("MYRIAD_FILTERS_MAINTAINER_URL"),
        var("MYRIAD_CLASSIFIER_TOKEN_FILE"),
    ) {
        (None, None) => None,
        (Some(url), Some(token)) => Some((
            url.trim().trim_end_matches('/').to_owned(),
            PathBuf::from(token.trim()),
        )),
        _ => {
            return Err(
                "MYRIAD_FILTERS_MAINTAINER_URL and MYRIAD_CLASSIFIER_TOKEN_FILE go together".into(),
            );
        }
    };
    Ok(Config {
        classifier,
        label_sink,
        nofollow_filters: entries(var("MYRIAD_NOFOLLOW_FILTERS")),
        contained_seeds: Vec::new(),
        scan_ports,
        scan_rate,
        scan_interval: seconds("MYRIAD_SCAN_INTERVAL_S", defaults.scan_interval)?,
        ip_allowlist: parse_list("MYRIAD_IP_ALLOWLIST", var("MYRIAD_IP_ALLOWLIST"), |s| {
            s.parse::<IpAddr>().ok()
        }),
        ranges,
        bandwidth_kib_per_sec: v.number_where(
            "MYRIAD_BANDWIDTH_KBPS",
            defaults.bandwidth_kib_per_sec,
            "a positive whole number (KiB/s)",
            |_| true,
        )?,
        host_interval,
        max_crawl_delay,
        max_pages_per_host: pages("MYRIAD_MAX_PAGES_PER_HOST", defaults.max_pages_per_host)?,
        max_pages_per_domain: pages("MYRIAD_MAX_PAGES_PER_DOMAIN", defaults.max_pages_per_domain)?,
        max_pages_per_volunteered_domain: pages(
            "MYRIAD_MAX_PAGES_PER_VOLUNTEERED_DOMAIN",
            defaults.max_pages_per_volunteered_domain,
        )?,
        // 0 keeps its meaning, seeds only, so no number stands for no limit.
        max_depth: limit(
            "MYRIAD_MAX_DEPTH",
            defaults.max_depth,
            "a number of link hops or \"unlimited\"",
        )?,
        // Unset or `unlimited` follows links into every domain.
        max_site_hops: limit(
            "MYRIAD_MAX_SITE_HOPS",
            defaults.max_site_hops,
            "a number of domain hops or \"unlimited\"",
        )?,
        max_hosts: count("MYRIAD_MAX_HOSTS", defaults.max_hosts)?,
        max_queued_links: count("MYRIAD_MAX_QUEUED_LINKS", defaults.max_queued_links)?,
        max_seen_links: count("MYRIAD_MAX_SEEN_LINKS", defaults.max_seen_links)?,
        robots_cache_origins: count("MYRIAD_ROBOTS_CACHE_ORIGINS", defaults.robots_cache_origins)?,
        max_nesting: count("MYRIAD_MAX_NESTING", defaults.max_nesting)?,
        crawl_pdf: v.switch("MYRIAD_CRAWL_PDF", defaults.crawl_pdf)?,
        max_pdf_bytes: count("MYRIAD_MAX_PDF_BYTES", defaults.max_pdf_bytes)?,
        pdf_timeout: seconds("MYRIAD_PDF_PARSE_SECS", defaults.pdf_timeout)?,
        server_timeout: seconds("MYRIAD_SERVER_TIMEOUT_SECS", defaults.server_timeout)?,
        fetch_timeout: seconds("MYRIAD_FETCH_TIMEOUT_SECS", defaults.fetch_timeout)?,
        public_workers: count("MYRIAD_PUBLIC_WORKERS", defaults.public_workers)?,
        private_workers: count("MYRIAD_PRIVATE_WORKERS", defaults.private_workers)?,
        allow_domains: domains("MYRIAD_ALLOW_DOMAINS", var("MYRIAD_ALLOW_DOMAINS"))?,
        deny_domains: domains("MYRIAD_DENY_DOMAINS", var("MYRIAD_DENY_DOMAINS"))?,
        languages: languages(var("MYRIAD_LANGUAGES"))?,
        enrich_from_peers: v.switch("MYRIAD_ENRICH_FROM_PEERS", defaults.enrich_from_peers)?,
        accept_volunteers: true,
        data_dir: Some(v.text("MYRIAD_DATA_DIR", "data").into()),
        max_volunteered: count("MYRIAD_MAX_VOLUNTEERED_SEEDS", defaults.max_volunteered)?,
        shared_seeds: shared_seeds(var("MYRIAD_SHARED_SEEDS"))?,
        share_max_index_pages: v.with("MYRIAD_SHARE_MAX_INDEX_PAGES", |pages| {
            pages
                .parse::<NonZeroU64>()
                .map(NonZeroU64::get)
                .map_err(|_| "a positive number of pages".to_owned())
        })?,
        seed_retry_delays: defaults.seed_retry_delays,
        state_save_interval: defaults.state_save_interval,
        max_saved_fetched: defaults.max_saved_fetched,
        user_agent: net::user_agent(var("MYRIAD_CRAWLER_CONTACT").as_deref())?,
        revisit_interval,
        accept_unverified_tls: v.switch("MYRIAD_ACCEPT_UNVERIFIED_TLS", false)?,
    })
}

/// The local, allow, deny and scan ranges and the allowed host names, from `var`.
fn address_ranges(var: &impl Fn(&str) -> Option<String>) -> Result<Ranges, String> {
    // A set value without a range would read as no restriction, so an allow list of "," would
    // open the whole public crawl; blank values stay unset, as for every other variable.
    let cidrs = |name: &str, parse: fn(&str) -> Result<Cidr, String>| {
        let Some(value) = var(name) else {
            return Ok(Vec::new());
        };
        let ranges = entries(Some(value.clone()))
            .iter()
            .map(|entry| parse(entry).map_err(|why| format!("{name}: {why}")))
            .collect::<Result<Vec<_>, _>>()?;
        if ranges.is_empty() {
            return Err(format!("{name}: {value:?} holds no address range"));
        }
        Ok(ranges)
    };
    let mut deny = cidrs("MYRIAD_DENY_CIDRS", Cidr::parse)?;
    if let Some(path) = var("MYRIAD_DENY_CIDRS_FILE") {
        let path = path.trim();
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("MYRIAD_DENY_CIDRS_FILE: cannot read {path:?}: {err}"))?;
        deny.extend(range_lines("MYRIAD_DENY_CIDRS_FILE", &text)?);
    }
    let allow_hosts = match var("MYRIAD_ALLOW_HOSTS") {
        None => Vec::new(),
        Some(value) => {
            let hosts = entries(Some(value.clone()))
                .iter()
                .map(|entry| {
                    Ranges::parse_host(entry).map_err(|why| format!("MYRIAD_ALLOW_HOSTS: {why}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if hosts.is_empty() {
                return Err(format!("MYRIAD_ALLOW_HOSTS: {value:?} holds no host name"));
            }
            hosts
        }
    };
    let allow = cidrs("MYRIAD_ALLOW_CIDRS", Cidr::parse)?;
    let scan = cidrs("MYRIAD_SCAN_CIDRS", Cidr::parse)?;
    let max_addresses = Vars::new(var)
        .number(
            "MYRIAD_SCAN_MAX_ADDRESSES",
            NonZeroU64::new(DEFAULT_SCAN_MAX_ADDRESSES).expect("not zero"),
        )?
        .get();
    check_scan(&scan, &allow, &deny, max_addresses)?;
    Ok(Ranges {
        local: cidrs("MYRIAD_LOCAL_CIDRS", Cidr::parse_local)?,
        allow,
        deny,
        allow_hosts,
        scan,
    })
}

/// The seed scan's ranges (D0030): IPv4 only (an IPv6 range cannot be enumerated),
/// each inside one allow range, so no configuration scans the internet by accident, none
/// overlapping a deny range, and at most `max_addresses` addresses together.
fn check_scan(
    scan: &[Cidr],
    allow: &[Cidr],
    deny: &[Cidr],
    max_addresses: u64,
) -> Result<(), String> {
    let mut addresses: u64 = 0;
    for range in scan {
        let Cidr::V4 { prefix, .. } = *range else {
            return Err(format!(
                "MYRIAD_SCAN_CIDRS: {range} is IPv6, which cannot be enumerated; IPv6 hosts come from links"
            ));
        };
        if !allow.iter().any(|allowed| allowed.covers(range)) {
            return Err(format!(
                "MYRIAD_SCAN_CIDRS: {range} is not inside a range of MYRIAD_ALLOW_CIDRS"
            ));
        }
        if let Some(denied) = deny.iter().find(|denied| denied.overlaps(range)) {
            return Err(format!(
                "MYRIAD_SCAN_CIDRS: {range} overlaps {denied} of MYRIAD_DENY_CIDRS"
            ));
        }
        addresses += 1 << (32 - prefix);
    }
    if addresses > max_addresses {
        return Err(format!(
            "MYRIAD_SCAN_CIDRS: {addresses} addresses, more than MYRIAD_SCAN_MAX_ADDRESSES={max_addresses}"
        ));
    }
    Ok(())
}

/// The ranges of a file, one per line; `#` and `;` start a comment and blank lines are skipped,
/// so a Spamhaus DROP file (`1.2.3.0/24 ; SBL123`) loads unchanged. A bare address is the range
/// of that one address.
fn range_lines(name: &str, text: &str) -> Result<Vec<Cidr>, String> {
    text.lines()
        .enumerate()
        .filter_map(|(n, line)| {
            let range = line.split(['#', ';']).next().unwrap_or_default().trim();
            (!range.is_empty()).then(|| {
                let parsed = match range.parse::<IpAddr>() {
                    Ok(IpAddr::V4(_)) => Cidr::parse(&format!("{range}/32")),
                    Ok(IpAddr::V6(_)) => Cidr::parse(&format!("{range}/128")),
                    Err(_) => Cidr::parse(range),
                };
                parsed.map_err(|why| format!("{name}: line {}: {why}", n + 1))
            })
        })
        .collect()
}

/// Domain ids of D0001, written exactly as `domain_id` returns them, so a host name such as
/// `www.example.org` fails instead of silently standing for its whole domain. A single-label
/// host name (`nas`, `localhost`) has no domain id and stands for itself (D0026); a
/// public suffix such as `co.uk` still fails.
fn domains(name: &str, value: Option<String>) -> Result<HashSet<String>, String> {
    let single_label = |entry: &str| {
        !entry.contains('.')
            && matches!(url::Host::parse(entry), Ok(url::Host::Domain(host)) if host == entry)
    };
    entries(value)
        .into_iter()
        .map(|entry| match common::domain_id(&entry) {
            Ok(id) if id == entry => Ok(id),
            Ok(id) => Err(format!(
                "{name}: {entry:?} is not a domain id, its domain id is {id:?}"
            )),
            Err(_) if single_label(&entry) => Ok(entry),
            Err(_) => Err(format!("{name}: {entry:?} has no domain id")),
        })
        .collect()
}

/// A subset of `en,de,fr,other`; `other` is `None`, D0008's neutral field.
fn languages(value: Option<String>) -> Result<Vec<Option<Language>>, String> {
    entries(value)
        .into_iter()
        .map(|entry| match entry.as_str() {
            "en" => Ok(Some(Language::En)),
            "de" => Ok(Some(Language::De)),
            "fr" => Ok(Some(Language::Fr)),
            "other" => Ok(None),
            _ => Err(format!(
                "MYRIAD_LANGUAGES: {entry:?} is not one of en, de, fr, other"
            )),
        })
        .collect()
}

/// Comma-separated entries of `value`, trimmed, empty ones left out.
fn entries(value: Option<String>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `MYRIAD_SHARED_SEEDS`: http(s) URLs within the offer's bounds; others are skipped as in
/// `MYRIAD_SEEDS`, more than an offer takes is an error.
fn shared_seeds(value: Option<String>) -> Result<Vec<Url>, String> {
    use common::shares::{MAX_SEED_BYTES, MAX_SHARED_SEEDS, site_of};
    let seeds = parse_list("MYRIAD_SHARED_SEEDS", value, |s| {
        // The offer carries the normalized form, which percent-encoding can make longer than `s`;
        // the engine refuses a whole offer with one seed over the bound.
        let url = Url::parse(s).ok()?;
        (s.len() <= MAX_SEED_BYTES && url.as_str().len() <= MAX_SEED_BYTES && site_of(s).is_some())
            .then_some(url)
    });
    if seeds.len() > MAX_SHARED_SEEDS {
        return Err(format!(
            "MYRIAD_SHARED_SEEDS takes at most {MAX_SHARED_SEEDS} seeds, got {}",
            seeds.len()
        ));
    }
    Ok(seeds)
}

/// Comma-separated values of `var`; entries that do not parse are logged and skipped.
fn parse_list<T>(var: &str, value: Option<String>, parse: impl Fn(&str) -> Option<T>) -> Vec<T> {
    entries(value)
        .into_iter()
        .filter_map(|s| {
            let parsed = parse(&s);
            if parsed.is_none() {
                tracing::warn!("{var}: skipping invalid entry {s:?}");
            }
            parsed
        })
        .collect()
}

#[cfg(test)]
mod tests;
