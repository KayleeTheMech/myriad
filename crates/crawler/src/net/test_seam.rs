//! Test-only hostnames for the resolver, so tests can run servers on loopback that the crawl
//! sees as other hosts, and URLs whose fetch task panics. Compiled only into tests, never
//! reachable from the environment.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use super::Cidr;

#[derive(Debug, Clone, Copy)]
pub enum Mapping {
    /// Returned to the public scope without the range check; the private scope ignores it.
    Unchecked(IpAddr),
    /// Returned in place of the system lookup, so the resolver's own checks judge it in both
    /// scopes; an admitted answer connects to 127.0.0.1.
    Apparent(IpAddr),
}

/// A host's mapping and how often it was looked up.
struct Entry {
    answers: Vec<Mapping>,
    lookups: usize,
}

static HOSTS: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

pub fn add_public_host(host: &str, ip: IpAddr) {
    add(host, vec![Mapping::Unchecked(ip)]);
}

pub fn add_host_at(host: &str, apparent: IpAddr) {
    add(host, vec![Mapping::Apparent(apparent)]);
}

/// A name whose answer changes per lookup, as under DNS rebinding: lookup `n` gets
/// `Apparent(answers[n])`, the last answer repeats.
pub fn add_rebinding_host(host: &str, answers: &[IpAddr]) {
    add(
        host,
        answers.iter().copied().map(Mapping::Apparent).collect(),
    );
}

fn add(host: &str, answers: Vec<Mapping>) {
    HOSTS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(
            host.to_owned(),
            Entry {
                answers,
                lookups: 0,
            },
        );
}

pub fn lookup(host: &str) -> Option<Mapping> {
    let mut hosts = HOSTS.lock().unwrap();
    let entry = hosts.as_mut()?.get_mut(host)?;
    let answer = entry.answers[entry.lookups.min(entry.answers.len() - 1)];
    entry.lookups += 1;
    Some(answer)
}

/// Names answering several addresses at once, for the volunteer-time lookup only.
static MULTI: Mutex<Vec<(String, Vec<IpAddr>)>> = Mutex::new(Vec::new());

pub fn add_multi_host(host: &str, ips: &[IpAddr]) {
    MULTI.lock().unwrap().push((host.to_owned(), ips.to_vec()));
}

pub fn multi(host: &str) -> Option<Vec<IpAddr>> {
    let multi = MULTI.lock().unwrap();
    multi
        .iter()
        .find(|(h, _)| h == host)
        .map(|(_, ips)| ips.clone())
}

/// Lookups of `host` by the guarded resolver so far.
pub fn lookups(host: &str) -> usize {
    HOSTS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|hosts| hosts.get(host))
        .map_or(0, |entry| entry.lookups)
}

/// PTR names set by `add_reverse`, by address.
static REVERSE: Mutex<Vec<(IpAddr, Vec<String>)>> = Mutex::new(Vec::new());

/// Gives `ip` these PTR names for the seed scan's reverse lookup, whatever they resolve to.
pub fn add_reverse(ip: IpAddr, names: &[&str]) {
    let names = names.iter().map(|n| (*n).to_owned()).collect();
    REVERSE.lock().unwrap().push((ip, names));
}

/// The seed scan's reverse lookup: the names `add_reverse` set, else the name a host was
/// added under with this apparent address.
pub fn reverse(ip: IpAddr) -> Vec<String> {
    if let Some((_, names)) = REVERSE.lock().unwrap().iter().find(|(at, _)| *at == ip) {
        return names.clone();
    }
    name_of(ip).into_iter().collect()
}

/// The name a host was added under with this apparent address.
pub fn name_of(ip: IpAddr) -> Option<String> {
    let hosts = HOSTS.lock().unwrap();
    hosts.as_ref()?.iter().find_map(|(name, entry)| {
        matches!(entry.answers.as_slice(), [Mapping::Apparent(at)] if *at == ip)
            .then(|| name.clone())
    })
}

/// Ranges whose addresses the seed scan probes on 127.0.0.1, same port.
static LOOPBACK_PROBES: Mutex<Vec<Cidr>> = Mutex::new(Vec::new());

pub fn probe_on_loopback(range: &str) {
    let range = Cidr::parse(range).unwrap();
    LOOPBACK_PROBES.lock().unwrap().push(range);
}

pub fn probes_on_loopback(ip: IpAddr) -> bool {
    LOOPBACK_PROBES
        .lock()
        .unwrap()
        .iter()
        .any(|range| range.contains(ip))
}

/// Hosts whose volunteer-time lookup never answers.
static HANGING: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn hang_on(host: &str) {
    HANGING.lock().unwrap().push(host.to_owned());
}

pub fn hangs(host: &str) -> bool {
    HANGING.lock().unwrap().iter().any(|h| h == host)
}

/// Final URLs whose extraction panics (on the blocking pool, resumed in the fetch or
/// verify task).
static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn panic_on(url: &str) {
    PANICS.lock().unwrap().push(url.to_owned());
}

pub fn panics_on(url: &url::Url) -> bool {
    PANICS.lock().unwrap().iter().any(|u| u == url.as_str())
}
