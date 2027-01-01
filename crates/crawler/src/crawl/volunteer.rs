//! Seeds volunteered through `POST /seeds`: checked, kept in `volunteered-seeds.txt` and handed
//! to the public crawl, with their hosts lifted over the allow ranges.

use std::collections::HashMap;
use std::path::PathBuf;

use common::crawl::{VolunteeredCounts, VolunteeredSeed};
use url::Url;

use super::counts::unix_now;
use super::urls::{crawlable, domain_key};
use super::{Crawler, MAX_URL_BYTES};
use crate::net::Scope;

const FILE: &str = "volunteered-seeds.txt";

/// Bound on the lookup at `POST /seeds`, so a slow name server cannot hold the request open.
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Bytes of a line beyond its URL: a unix time, a tab and the newline.
const LINE_OVERHEAD_BYTES: u64 = 32;

/// Refuses a seeds file larger than `max_volunteered` lines of the longest URL could make, which
/// the node's own writes never reach, so the file is read whole only when it is of that order.
/// Checked at startup, so an oversized file is an error the operator sees.
pub(crate) fn check_file(path: &std::path::Path, config: &super::Config) -> Result<(), String> {
    // Saturating: the count is operator input and a huge one must not overflow.
    let limit = (config.max_volunteered.get() as u64)
        .saturating_mul(MAX_URL_BYTES as u64 + LINE_OVERHEAD_BYTES);
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > limit => Err(format!(
            "{} is {} bytes, over the {limit} that MYRIAD_MAX_VOLUNTEERED_SEEDS allows; \
             trim or remove it",
            path.display(),
            meta.len()
        )),
        _ => Ok(()),
    }
}

/// [`check_file`] for the file of `config`'s data directory, if it has one.
pub(crate) fn check_startup(config: &super::Config) -> Result<(), String> {
    match &config.data_dir {
        Some(dir) => check_file(&dir.join(FILE), config),
        None => Ok(()),
    }
}

/// Why a volunteered URL was not queued.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Not a URL this crawler fetches; the text says why, without echoing the URL.
    Invalid(&'static str),
    /// The cap on volunteered seeds is reached, or volunteering is off.
    Full,
}

/// The URLs volunteered so far with the unix time each was added (`None`: saved without one),
/// as written to the file, one `<time>\t<url>` per line.
#[derive(Default)]
pub(super) struct Volunteers {
    urls: HashMap<String, Option<u64>>,
}

impl Crawler {
    /// Loads the file's seeds into the queue of the public crawl and their hosts into the
    /// resolver's set; lines that no longer pass the checks are skipped. Returns how many lines
    /// were skipped.
    pub(super) fn load_volunteered(&self) -> usize {
        let Some(path) = self.volunteer_path() else {
            return 0;
        };
        if let Err(why) = check_file(&path, &self.config) {
            tracing::error!(%why, "volunteered seeds not loaded");
            return 0;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return 0;
        };
        let mut volunteers = self.volunteers.lock().unwrap();
        let mut seeds = Vec::new();
        let mut skipped = 0_usize;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let (added, line) = match line.split_once('\t') {
                Some((time, url)) => (time.parse().ok(), url),
                None => (None, line),
            };
            // Lines beyond the cap count as skipped.
            let loaded = volunteers.urls.len() < self.config.max_volunteered.get()
                && self.check_volunteered(line).is_ok_and(|url| {
                    let new = volunteers.urls.insert(url.to_string(), added).is_none();
                    if new {
                        self.note_volunteered(&url);
                        seeds.push(url);
                    }
                    new
                });
            skipped += usize::from(!loaded);
        }
        drop(volunteers);
        if skipped > 0 {
            // Counted only: the lines are not echoed.
            tracing::warn!(skipped, "lines of the volunteered seeds file skipped");
        }
        if !seeds.is_empty() {
            tracing::info!(seeds = seeds.len(), "volunteered seeds loaded");
            self.found.lock().unwrap().extend(seeds);
            self.found_any.notify_one();
        }
        skipped
    }

    /// [`Self::volunteer`] after resolving a host name once: refused when no address of it may
    /// be fetched. A failed or timed-out lookup passes, as the fetch decides again later.
    pub(crate) async fn volunteer_resolved(&self, raw: &str) -> Result<(), Refusal> {
        if self.config.accept_volunteers
            && let Ok(url) = self.check_volunteered(raw)
            && let Some(url::Host::Domain(host)) = url.host()
            && tokio::time::timeout(
                LOOKUP_TIMEOUT,
                crate::net::resolves_publicly(host, &self.config.ranges),
            )
            .await
                == Ok(Some(false))
        {
            return Err(Refusal::Invalid(
                "resolves to no address the public crawl may fetch",
            ));
        }
        self.volunteer(raw)
    }

    /// Queues `raw` as a seed of the public crawl at depth 0 and wakes the crawl. A URL queued
    /// before is accepted again without counting.
    pub(crate) fn volunteer(&self, raw: &str) -> Result<(), Refusal> {
        if !self.config.accept_volunteers {
            return Err(Refusal::Full);
        }
        let url = self.check_volunteered(raw)?;
        let mut volunteers = self.volunteers.lock().unwrap();
        if volunteers.urls.contains_key(url.as_str()) {
            return Ok(());
        }
        if volunteers.urls.len() >= self.config.max_volunteered.get() {
            return Err(Refusal::Full);
        }
        let now = unix_now();
        self.keep(&url, now);
        volunteers.urls.insert(url.to_string(), Some(now));
        drop(volunteers);
        self.note_volunteered(&url);
        // No host at info level: the name is what a site owner wants kept private.
        tracing::info!("seed volunteered");
        self.found.lock().unwrap().push(url);
        self.found_any.notify_one();
        Ok(())
    }

    /// Lifts a volunteered seed's host over the allow ranges and marks its domain as volunteered.
    fn note_volunteered(&self, url: &Url) {
        let Some(host) = url.host_str() else {
            return;
        };
        self.volunteered_hosts
            .write()
            .unwrap()
            .insert(host.to_owned());
        self.volunteered_domains
            .write()
            .unwrap()
            .insert(domain_key(host));
    }

    /// Whether `url` is a volunteered seed itself.
    pub(super) fn is_volunteered(&self, url: &Url) -> bool {
        self.volunteers
            .lock()
            .unwrap()
            .urls
            .contains_key(url.as_str())
    }

    /// The volunteered seeds, newest first; those saved without a time come last.
    pub(crate) fn volunteered(&self) -> Vec<VolunteeredSeed> {
        let volunteers = self.volunteers.lock().unwrap();
        let mut seeds: Vec<VolunteeredSeed> = volunteers
            .urls
            .iter()
            .map(|(url, &added)| VolunteeredSeed {
                url: url.clone(),
                added,
            })
            .collect();
        seeds.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.url.cmp(&b.url)));
        seeds
    }

    /// The count of volunteered seeds and of those the public crawl has not taken up yet.
    pub(crate) fn volunteered_counts(&self) -> VolunteeredCounts {
        let volunteers = self.volunteers.lock().unwrap();
        let queued = self
            .found
            .lock()
            .unwrap()
            .iter()
            .filter(|url| volunteers.urls.contains_key(url.as_str()))
            .count();
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        VolunteeredCounts {
            total: count(volunteers.urls.len()),
            queued: count(queued),
        }
    }

    /// Forgets a volunteered seed: out of the file and, if the crawl has not taken it up yet,
    /// out of the queue. When no other volunteered seed is on its host, the running crawl also
    /// drops the host's waiting links; fetches already running finish. Pages already indexed
    /// stay. `false` when `raw` is not a volunteered seed. The URL is never logged.
    pub(crate) fn unvolunteer(&self, raw: &str) -> bool {
        let raw = raw.trim();
        let key = Url::parse(raw).map_or_else(
            |_| raw.to_owned(),
            |mut url| {
                url.set_fragment(None);
                url.to_string()
            },
        );
        let mut volunteers = self.volunteers.lock().unwrap();
        if volunteers.urls.remove(&key).is_none() {
            return false;
        }
        self.found.lock().unwrap().retain(|url| url.as_str() != key);
        // Another seed may share the host, so the lifted set is rebuilt from what is left.
        {
            let mut hosts = self.volunteered_hosts.write().unwrap();
            hosts.clear();
            hosts.extend(
                volunteers
                    .urls
                    .keys()
                    .filter_map(|url| Url::parse(url).ok())
                    .filter_map(|url| url.host_str().map(str::to_owned)),
            );
            *self.volunteered_domains.write().unwrap() =
                hosts.iter().map(|host| domain_key(host)).collect();
            // A host no longer lifted is dropped from the running crawl's frontier.
            if let Some(host) = Url::parse(&key)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                && !hosts.contains(&host)
            {
                self.stopped_hosts.lock().unwrap().push(host);
                self.found_any.notify_one();
            }
        }
        self.rewrite(&volunteers);
        tracing::info!("volunteered seed removed");
        true
    }

    /// The domain id of `raw`'s host, whose pages `delete_domain` removes; `None` for a URL
    /// without a registrable domain.
    pub(crate) fn site_domain(raw: &str) -> Option<String> {
        let url = Url::parse(raw.trim()).ok()?;
        common::domain_id(url.host_str()?).ok()
    }

    /// Has the index delete every page of the domain id `domain`. Fetches already running may
    /// still bring a page in afterwards.
    pub(crate) async fn delete_domain(&self, domain: &str) -> Result<(), String> {
        let request = common::DeleteRequest {
            pages: Vec::new(),
            domains: vec![domain.to_owned()],
        };
        self.index
            .post(format!("{}/delete", self.index_url))
            .json(&request)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map(|_| ())
            .map_err(|err| err.without_url().to_string())
    }

    /// The seed `raw` stands for, if the public crawl may fetch it: a short http(s) URL without
    /// credentials, of a preferred domain, and an IP literal only where the address check admits it.
    fn check_volunteered(&self, raw: &str) -> Result<Url, Refusal> {
        let raw = raw.trim();
        if raw.len() > MAX_URL_BYTES {
            return Err(Refusal::Invalid("the URL is too long"));
        }
        let url = Url::parse(raw).map_err(|_| Refusal::Invalid("not a URL"))?;
        let mut url = crawlable(url).ok_or(Refusal::Invalid("not an http or https URL"))?;
        url.set_fragment(None);
        if url.host_str().is_none() {
            return Err(Refusal::Invalid("the URL has no host"));
        }
        if let Err(refused) = self.check_url(&url, Scope::Public) {
            return Err(Refusal::Invalid(if refused.reason.is_none() {
                "an IP address needs an entry in MYRIAD_IP_ALLOWLIST"
            } else {
                "the address is not crawled"
            }));
        }
        if !self.preferred(&url) {
            return Err(Refusal::Invalid("the domain is not crawled"));
        }
        Ok(url)
    }

    fn volunteer_path(&self) -> Option<PathBuf> {
        self.config.data_dir.as_ref().map(|dir| dir.join(FILE))
    }

    /// Appends `url` to the file. A failure is logged and the seed still crawled, so a full
    /// disk costs the seed its restart, not its crawl.
    fn keep(&self, url: &Url, added: u64) {
        use std::io::Write;
        let Some(path) = self.volunteer_path() else {
            return;
        };
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
            })
            .and_then(|mut file| writeln!(file, "{added}\t{url}"));
        if let Err(err) = written {
            tracing::warn!(%err, "volunteered seed not saved");
        }
    }

    /// Replaces the file with `volunteers`, oldest first, through a rename so a crash leaves
    /// the old file whole. A failure is logged; the seed then returns at the next restart.
    fn rewrite(&self, volunteers: &Volunteers) {
        let Some(path) = self.volunteer_path() else {
            return;
        };
        let mut seeds: Vec<_> = volunteers.urls.iter().collect();
        seeds.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
        let text: String = seeds
            .iter()
            .map(|(url, added)| match added {
                Some(added) => format!("{added}\t{url}\n"),
                None => format!("{url}\n"),
            })
            .collect();
        if let Err(err) = common::disk::write_atomic(&path, text.as_bytes()) {
            tracing::warn!(%err, "volunteered seeds not saved");
        }
    }
}
