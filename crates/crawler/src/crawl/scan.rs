//! The seed scan of `MYRIAD_SCAN_CIDRS` (D0030, D0030): finds web servers no page
//! links to by a plain TCP connect per address and port, and hands them to the public crawl, by
//! host name when reverse DNS gives one that resolves back, else by address.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::{Interval, MissedTickBehavior};
use url::Url;

use common::ScanStatus;

use super::Crawler;
use super::counts::unix_now;
use crate::net::{self, Scope};

/// A probe that is not answered within this counts as a closed port.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// What the scan found over all passes, so a host is added and logged once.
#[derive(Default)]
pub(super) struct Found {
    ports: HashSet<SocketAddr>,
    hosts: HashSet<Ipv4Addr>,
}

impl Crawler {
    /// Scans every `MYRIAD_SCAN_INTERVAL_S`, the first pass at once, for ever.
    pub async fn scan(self: Arc<Self>) {
        let mut found = Found::default();
        loop {
            self.scan_pass(&mut found).await;
            let next = unix_now().saturating_add(self.config.scan_interval.as_secs());
            self.update_scan(|scan| scan.next_at = Some(next));
            tokio::time::sleep(self.config.scan_interval).await;
        }
    }

    /// One pass over the scan ranges: each address's ports one after another, at most
    /// `MYRIAD_SCAN_RATE` connects per second overall, evenly spaced (no burst). Open ports
    /// become seeds of the public crawl. The pace is a tokio interval behind a fair lock rather
    /// than the bandwidth's governor limiter, whose waits overshoot by about 6 ms each (a
    /// tenth of the spacing at 20 per second, measured).
    pub(super) async fn scan_pass(self: &Arc<Self>, found: &mut Found) {
        let rate = self.config.scan_rate;
        let mut ticks = tokio::time::interval(Duration::from_secs(1) / rate.get());
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let pace = Arc::new(Mutex::new(ticks));
        self.update_scan(|scan| {
            scan.probed = 0;
            scan.started_at = Some(unix_now());
            scan.next_at = None;
        });
        // Enough addresses in flight to keep the rate with every probe timing out.
        let in_flight = rate.get() as usize * (PROBE_TIMEOUT.as_secs() as usize + 1);
        let mut probes = JoinSet::new();
        let ranges = self.config.ranges.scan.clone();
        for ip in ranges.iter().flat_map(|range| range.hosts()) {
            while probes.len() >= in_flight {
                if let Some(Ok(open)) = probes.join_next().await {
                    self.take_open(found, open);
                }
            }
            let crawler = Arc::clone(self);
            let pace = Arc::clone(&pace);
            probes.spawn(async move {
                let open = crawler.probe_address(ip, &pace).await;
                let name = if open.is_empty() {
                    None
                } else {
                    crawler.host_name(ip).await
                };
                (ip, open, name)
            });
        }
        while let Some(done) = probes.join_next().await {
            if let Ok(open) = done {
                self.take_open(found, open);
            }
        }
        let scan = self.status().scan.unwrap_or_default();
        tracing::info!(
            probed = scan.probed,
            open_ports = scan.open_ports,
            hosts_added = scan.hosts_added,
            "seed scan pass done"
        );
    }

    /// The open ports of `ip` among `MYRIAD_SCAN_PORTS`, probed one at a time.
    async fn probe_address(&self, ip: Ipv4Addr, pace: &Mutex<Interval>) -> Vec<u16> {
        let mut open = Vec::new();
        for &port in &self.config.scan_ports {
            pace.lock().await.tick().await;
            let target = probe_target(ip, port);
            let connected =
                tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(target))
                    .await
                    .is_ok_and(|connected| connected.is_ok());
            self.update_scan(|scan| scan.probed += 1);
            if connected {
                open.push(port);
            }
        }
        open
    }

    /// The host name to crawl `ip` by: a PTR name of it that resolves back to it,
    /// and to nothing the public crawl would refuse. `None` keeps the address, as when the
    /// network has no reverse DNS.
    pub(super) async fn host_name(&self, ip: Ipv4Addr) -> Option<String> {
        for name in reverse_names(ip).await {
            let Ok(addrs) = forward(&name).await else {
                continue;
            };
            let back = addrs.contains(&IpAddr::V4(ip));
            let admitted = addrs.iter().all(|addr| {
                net::admits_host(Scope::Public, &name, *addr, &self.config.ranges).is_ok()
            });
            if back && admitted && Url::parse(&format!("http://{name}/")).is_ok() {
                return Some(name);
            }
            tracing::debug!(%ip, back, admitted, "seed scan: a reverse name not taken");
        }
        None
    }

    /// Counts and hands to the public crawl the open ports of one address not found before, by
    /// `name` if the address has one.
    pub(super) fn take_open(
        &self,
        found: &mut Found,
        (ip, ports, name): (Ipv4Addr, Vec<u16>, Option<String>),
    ) {
        let host = name.clone().unwrap_or_else(|| ip.to_string());
        let mut seeds = Vec::new();
        for port in ports {
            if !found.ports.insert(SocketAddr::new(IpAddr::V4(ip), port)) {
                continue;
            }
            self.update_scan(|scan| scan.open_ports += 1);
            seeds.push(seed_url(&host, port));
        }
        if seeds.is_empty() {
            return;
        }
        if found.hosts.insert(ip) {
            self.update_scan(|scan| scan.hosts_added += 1);
            let urls: Vec<&str> = seeds.iter().map(Url::as_str).collect();
            tracing::info!(
                %ip,
                named = name.is_some(),
                seeds = urls.join(" "),
                "seed scan found a host"
            );
        }
        self.found.lock().unwrap().extend(seeds);
        self.found_any.notify_one();
    }

    /// The seeds found since the last call, for the public crawl.
    pub(super) fn take_found(&self) -> Vec<Url> {
        std::mem::take(&mut *self.found.lock().unwrap())
    }

    /// The hosts whose volunteered seeds were removed since the last call.
    pub(super) fn take_stopped(&self) -> Vec<String> {
        std::mem::take(&mut *self.stopped_hosts.lock().unwrap())
    }

    fn update_scan(&self, update: impl FnOnce(&mut ScanStatus)) {
        let mut counts = self.counts.lock().unwrap();
        update(counts.status.scan.get_or_insert_with(ScanStatus::default));
    }
}

/// Where the probe of `ip` and `port` connects; tests probe chosen addresses on loopback.
fn probe_target(ip: Ipv4Addr, port: u16) -> SocketAddr {
    #[cfg(test)]
    if crate::net::test_seam::probes_on_loopback(IpAddr::V4(ip)) {
        return SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    }
    SocketAddr::new(IpAddr::V4(ip), port)
}

/// The seed for an open port of `host`, a checked name or the address: `https://` for 443,
/// `http://` otherwise, the port written unless it is the scheme's.
pub(super) fn seed_url(host: &str, port: u16) -> Url {
    let url = match port {
        443 => format!("https://{host}/"),
        80 => format!("http://{host}/"),
        port => format!("http://{host}:{port}/"),
    };
    Url::parse(&url).expect("an address or a checked name and a port make a URL")
}

/// The PTR names of `ip`; tests take them from the resolver seam.
async fn reverse_names(ip: Ipv4Addr) -> Vec<String> {
    #[cfg(test)]
    return crate::net::test_seam::reverse(IpAddr::V4(ip));
    #[cfg(not(test))]
    super::rdns::ptr_names(ip).await
}

/// The addresses `name` resolves to, as the crawl's resolver would look it up.
async fn forward(name: &str) -> std::io::Result<Vec<IpAddr>> {
    #[cfg(test)]
    if let Some(mapping) = crate::net::test_seam::lookup(name) {
        return Ok(vec![match mapping {
            crate::net::test_seam::Mapping::Unchecked(ip)
            | crate::net::test_seam::Mapping::Apparent(ip) => ip,
        }]);
    }
    Ok(tokio::net::lookup_host((name, 0))
        .await?
        .map(|addr| addr.ip())
        .collect())
}
