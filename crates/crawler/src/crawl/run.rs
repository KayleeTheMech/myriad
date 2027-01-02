//! One crawl of a scope: the worker loop over the frontier.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use tokio::task::{Id, JoinSet};
use url::Url;

use common::DroppedLinks;

use super::counts::{scope_status, unix_now};
use super::frontier::Frontier;
use super::page::Redirects;
use super::revisit::Revisits;
use super::share::{hosts_of, owned_elsewhere};
use super::state::{Fetched, SavedState};
use super::urls::{crawlable, domain_key, stays_in_scope};
use super::{Crawler, MAX_URL_BYTES};
use crate::net::Scope;

impl Crawler {
    /// Crawls from `seeds` until the frontier is empty; returns the number of pages ingested.
    ///
    /// A private crawl stays on the hosts of its seeds. Public links found on private pages are
    /// dropped, not handed to the public crawl, so no link data leaves the private side (ADR
    /// 0002 rule 3).
    pub async fn crawl(self: Arc<Self>, seeds: Vec<Url>, scope: Scope) -> usize {
        let mut saved = self.saved(scope);
        self.mark_started(scope, !seeds.is_empty() || self.has_saved(scope));
        let seeds = self.usable_seeds(seeds, scope);
        // The private crawl continues only from the seeds it is given now.
        if scope == Scope::Private && seeds.is_empty() {
            saved = SavedState::default();
        }
        let seed_hosts: Arc<HashSet<String>> = Arc::new(
            seeds
                .iter()
                .filter_map(|url| url.host_str().map(str::to_owned))
                .collect(),
        );
        if scope == Scope::Public {
            let configured = seeds.iter().chain(&self.config.shared_seeds);
            self.counts
                .lock()
                .unwrap()
                .seed_domains
                .extend(configured.filter_map(|url| url.host_str()).map(domain_key));
        }
        let workers = match scope {
            Scope::Public => self.config.public_workers,
            Scope::Private => self.config.private_workers,
        }
        .get();
        let interval = self.revisit_interval(scope);
        let mut frontier = Frontier::new(&self.config, workers);
        frontier.useful = self.useful.read().unwrap().clone();
        let contained_seeds: HashSet<Url> = match scope {
            Scope::Public => {
                let configured = self.config.contained_seeds.iter().cloned();
                configured.filter_map(crawlable).collect()
            }
            Scope::Private => HashSet::new(),
        };
        let hosts = contained_seeds.iter().filter_map(|url| url.host_str());
        frontier.contained = hosts.map(str::to_owned).collect();
        for (seed, host) in std::mem::take(&mut saved.moved) {
            if contained_seeds.iter().any(|url| url.as_str() == seed) {
                frontier.contained.insert(host.clone());
                frontier.moved.push((seed, host));
            }
        }
        let mut fetched = Fetched::new(self.config.max_saved_fetched);
        let mut revisits = Revisits::default();
        self.restore_counts(scope, &saved);
        let now = unix_now();
        for (id, at) in saved.fetched {
            fetched.record(id, at);
        }
        // The saved links first, then the seeds, which a queued or recently fetched one does not
        // join twice. A seed fetched before the interval is due again, as at a first start.
        for link in &saved.queue {
            if let Some(url) = self.restorable(link, scope, &seed_hosts) {
                let domain = domain_key(url.host_str().unwrap_or_default());
                if link.followed {
                    frontier.push_followed(url, link.depth, &domain, link.hops);
                } else {
                    frontier.push_hopped(url, link.depth, &domain, link.hops);
                }
            }
        }
        for id in saved.followed_pages {
            frontier.remember_followed(id);
        }
        let secs = interval.map(|interval| interval.as_secs());
        for seed in seeds {
            // A configured seed that was read as a submitted page is read again.
            let held = !frontier.unfollow(&seed)
                && common::canonical_page_id(seed.as_str())
                    .is_ok_and(|id| fetched.recent(&id, now, secs));
            if !held {
                let domain = domain_key(seed.host_str().unwrap_or_default());
                frontier.push_hopped(seed, 0, &domain, 0);
            }
        }
        // Fetched pages count as seen, so links to them are not queued, and their fetches are
        // not counted toward the page limits again when they are revisited.
        for id in fetched.ids() {
            frontier.seen.insert(id);
        }
        if let Some(secs) = secs {
            revisits.started = fetched.within(secs, now);
        }
        let keeps = self.keeps_state();
        let save_every = self.config.state_save_interval;
        let mut last_saved = Instant::now();
        let mut changed = false;
        if keeps {
            let first = self.snapshot(scope, &frontier, std::iter::empty(), &fetched);
            self.publish_state(scope, first);
            self.clear_pending(scope);
        }
        let mut ingested = 0;
        let mut tasks = JoinSet::new();
        // Each running fetch task's URL, so a panic can be logged with it, whether it holds its
        // host's turn, its depth, and whether it is a revisit.
        let mut running: HashMap<Id, (Url, bool, u32, bool)> = HashMap::new();
        let spaced = |url: &Url| !self.host_interval(url, scope).is_zero();
        let scanned = self.takes_found(scope);
        // Hosts whose volunteered seed was removed: links found on pages still in flight are
        // not queued, until a seed of the host is volunteered again.
        let mut stopped: HashSet<String> = HashSet::new();
        // Sites other nodes own (D0033); a site newly among them leaves the frontier.
        let mut elsewhere: Arc<HashSet<String>> = Arc::default();
        loop {
            frontier.useful = self.useful.read().unwrap().clone();
            if scanned {
                let gone: HashSet<String> = self.take_stopped().into_iter().collect();
                frontier.drop_hosts(&gone);
                stopped.extend(gone);
                let current = self.elsewhere();
                if !Arc::ptr_eq(&current, &elsewhere) {
                    let foreign: HashSet<String> = current
                        .difference(&elsewhere)
                        .flat_map(|site| hosts_of(site))
                        .filter(|host| !seed_hosts.contains(host))
                        .collect();
                    frontier.drop_hosts(&foreign);
                    elsewhere = current;
                }
                let found = self.take_found();
                if !found.is_empty() {
                    changed = true;
                    scope_status(&mut self.counts.lock().unwrap().status, scope).finished = false;
                }
                for seed in found {
                    stopped.remove(seed.host_str().unwrap_or_default());
                    let domain = domain_key(seed.host_str().unwrap_or_default());
                    // A seed of the crawl-share split is an operator's seed, submitted too or not.
                    let configured = self.counts.lock().unwrap().seed_domains.contains(&domain);
                    if !configured && self.is_volunteered(&seed) {
                        frontier.push_submitted(seed, &domain);
                    } else {
                        frontier.push_seed(seed, &domain);
                    }
                }
            }
            while tasks.len() < workers
                && let Some((url, depth, turn)) = frontier.next(spaced)
            {
                let crawler = Arc::clone(&self);
                let seed_hosts = Arc::clone(&seed_hosts);
                let page = url.clone();
                let revisit = revisits.pending.remove(url.as_str());
                let revisiting = revisit.is_some();
                changed = true;
                // A redirect into another domain takes a hop, as a link would; a contained host's
                // page may redirect off it only if it is the seed itself.
                let host = url.host_str().unwrap_or_default();
                let may_hop = self
                    .config
                    .max_site_hops
                    .is_none_or(|max| frontier.hops_of(&domain_key(host)) < max);
                let redirects =
                    if frontier.contained.contains(host) && !contained_seeds.contains(&url) {
                        Redirects::Host
                    } else if may_hop {
                        Redirects::Anywhere
                    } else {
                        Redirects::Domain
                    };
                let followed = frontier.is_followed(&url);
                let task = tasks.spawn(async move {
                    let crawled = crawler
                        .crawl_page(page, scope, &seed_hosts, revisit, redirects, followed)
                        .await;
                    (depth, followed, crawled)
                });
                running.insert(task.id(), (url, turn, depth, revisiting));
            }
            self.publish_queued(scope, &mut frontier);
            // Saved when the crawl idles or the interval has passed since the last save; a
            // revisit in flight is left out, the index's walk finds it again.
            if keeps && changed && (tasks.is_empty() || last_saved.elapsed() >= save_every) {
                let flying = running
                    .values()
                    .filter(|(.., revisiting)| !revisiting)
                    .map(|(url, _, depth, _)| (url, *depth));
                let state = self.snapshot(scope, &frontier, flying, &fetched);
                self.publish_state(scope, state);
                last_saved = Instant::now();
                changed = false;
            }
            // A continuous crawl takes due pages from the index whenever a worker would idle.
            if let Some(interval) = interval
                && frontier.queue.is_empty()
                && tasks.len() < workers
                && revisits.next_check.is_none_or(|at| at <= Instant::now())
            {
                if self
                    .queue_revisits(interval, &mut revisits, &mut frontier)
                    .await
                    > 0
                {
                    changed = true;
                    continue;
                }
                self.end_pass(scope, &mut frontier);
                if tasks.is_empty() {
                    // Revisits of hosts whose share was dropped while parked.
                    revisits.pending.clear();
                }
                let wait = self.schedule_check(interval, &mut revisits).await;
                revisits.next_check = Some(Instant::now() + wait);
            }
            // Seeds the scan finds wake the crawl, also while fetches run.
            let found = async {
                if scanned {
                    self.found_any.notified().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            let result = if tasks.is_empty() {
                if interval.is_none() && !scanned {
                    break;
                }
                // Idle and only waiting for volunteered seeds: the crawl has done all it has, so
                // /status says finished until one arrives. A scanned crawl keeps going with its
                // scan's next round.
                if interval.is_none() && !self.scans(scope) {
                    self.end_pass(scope, &mut frontier);
                    scope_status(&mut self.counts.lock().unwrap().status, scope).finished = true;
                }
                let next_check = async {
                    match revisits.next_check.filter(|_| interval.is_some()) {
                        Some(at) => tokio::time::sleep_until(at.into()).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    () = next_check => {}
                    () = found => {}
                }
                continue;
            } else {
                // A change that waits for its save is saved when the interval is over, even if
                // every fetch runs long.
                let save_due = async {
                    if keeps && changed {
                        tokio::time::sleep_until((last_saved + save_every).into()).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    joined = tasks.join_next_with_id() => joined,
                    () = found => continue,
                    () = save_due => continue,
                }
            };
            let Some(result) = result else {
                break;
            };
            changed = true;
            let id = match &result {
                Ok((id, _)) => *id,
                Err(err) => err.id(),
            };
            let finished = running.remove(&id);
            let revisited = finished
                .as_ref()
                .is_some_and(|(.., revisiting)| *revisiting);
            let url = finished.map(|(url, turn, ..)| {
                frontier.done(&url, turn);
                url
            });
            // A panic ends its fetch task only (D0010). The log line leaves out the
            // panic message, which can quote anything; `common`'s panic hook logs where it was.
            let (depth, was_followed, page) = match result {
                Ok((_, done)) => done,
                Err(err) => {
                    let url = url.map(String::from);
                    if err.is_panic() {
                        self.activity.panicked.fetch_add(1, Ordering::Relaxed);
                        tracing::error!(
                            url = url.unwrap_or_default(),
                            ?scope,
                            "a fetch task panicked"
                        );
                    }
                    continue;
                }
            };
            // The fetch times a restart goes by: every page the crawl got, requested and final
            // URL, and a revisit that left its page as the index has it.
            let at = unix_now();
            if let Some(url) = url.as_ref().filter(|_| page.is_some() || revisited)
                && let Ok(id) = common::canonical_page_id(url.as_str())
            {
                fetched.record(id, at);
            }
            // The domain whose links stay followed ones: none once the page was found otherwise.
            let mut followed = None;
            if let Some(url) = url.as_ref() {
                let still = frontier.finish_followed(url, page.is_some());
                let domain = domain_key(url.host_str().unwrap_or_default());
                // A link the budget refused is forgotten, so any later find queues it again; one
                // found otherwise while it was refused is queued again now.
                if was_followed
                    && page.is_none()
                    && !revisited
                    && self.over_volunteered_budget(&self.counts.lock().unwrap(), &domain)
                    && let Ok(id) = common::canonical_page_id(url.as_str())
                {
                    frontier.seen.remove(&id);
                    if !still {
                        let hops = frontier.hops_of(&domain);
                        frontier.push_hopped(url.clone(), depth, &domain, hops);
                    }
                }
                followed = still.then_some(domain);
            }
            let Some(page) = page else {
                continue;
            };
            // Redirect hops add no depth. The final URL counts as seen, so links to it are not
            // fetched again.
            if let Ok(id) = common::canonical_page_id(page.url.as_str()) {
                // A redirect's target is read again too, once found without a submission.
                if followed.is_some() && !frontier.seen.contains(&id) {
                    frontier.remember_followed(id.clone());
                }
                frontier.seen.insert(&id);
                fetched.record(id, at);
            }
            ingested += usize::from(page.ingested);
            let host = page.url.host_str().unwrap_or_default().to_owned();
            // A contained seed that moved takes the containment to its new host.
            if let Some(seed) = url.as_ref().filter(|url| contained_seeds.contains(url))
                && seed.host_str() != Some(host.as_str())
                && frontier.contained.insert(host.clone())
            {
                frontier.moved.push((seed.to_string(), host.clone()));
            }
            let contained = frontier.contained.contains(&host);
            // Parent folders stay at the page's depth; with a depth of 0 only seeds are fetched.
            let step = u32::from(!page.parents);
            if self
                .config
                .max_depth
                .is_some_and(|max| depth + step > max || max == 0)
            {
                continue;
            }
            // A redirect to another domain is a hop too.
            let domain = domain_key(page.url.host_str().unwrap_or_default());
            if let Some(requested) = url
                .as_ref()
                .map(|url| domain_key(url.host_str().unwrap_or_default()))
                && requested != domain
            {
                let hops = frontier.hops_of(&requested).saturating_add(1);
                frontier.reach(&domain, hops);
            }
            let hops = frontier.hops_of(&domain);
            for link in page.links.into_iter().filter_map(crawlable) {
                if link.as_str().len() > MAX_URL_BYTES
                    || !stays_in_scope(&link, scope, &seed_hosts)
                    || (contained && link.host_str() != Some(host.as_str()))
                    || stopped.contains(link.host_str().unwrap_or_default())
                    || owned_elsewhere(&link, &elsewhere, &seed_hosts)
                {
                    continue;
                }
                let link_domain = domain_key(link.host_str().unwrap_or_default());
                let link_hops = hops.saturating_add(u32::from(link_domain != domain));
                if self.config.max_site_hops.is_none_or(|max| link_hops <= max) {
                    if followed.as_ref() == Some(&link_domain) {
                        frontier.push_followed(link, depth + step, &link_domain, link_hops);
                    } else {
                        frontier.push_hopped(link, depth + step, &link_domain, link_hops);
                    }
                }
            }
        }
        if keeps {
            let state = self.snapshot(scope, &frontier, std::iter::empty(), &fetched);
            self.publish_state(scope, state);
        }
        self.end_pass(scope, &mut frontier);
        scope_status(&mut self.counts.lock().unwrap().status, scope).finished = true;
        ingested
    }

    /// Whether the seed scan feeds `scope`'s crawl: the public one when `MYRIAD_SCAN_CIDRS` is
    /// set. Such a crawl waits for found hosts rather than finishing.
    pub fn scans(&self, scope: Scope) -> bool {
        scope == Scope::Public && !self.config.ranges.scan.is_empty()
    }

    /// Whether `scope`'s crawl takes seeds that arrive while it runs, from the scan or from
    /// volunteers, and so waits for them rather than finishing.
    pub fn takes_found(&self, scope: Scope) -> bool {
        self.scans(scope)
            || (scope == Scope::Public
                && (self.config.accept_volunteers || !self.config.shared_seeds.is_empty()))
    }

    /// Resets `scope`'s `/status` for a new crawl; `started_at` is set when the crawl has work.
    fn mark_started(&self, scope: Scope, has_seeds: bool) {
        let mut counts = self.counts.lock().unwrap();
        let status = scope_status(&mut counts.status, scope);
        status.finished = false;
        status.revisiting = self.revisit_interval(scope).is_some();
        if has_seeds || status.revisiting || self.takes_found(scope) {
            status.started_at = Some(unix_now());
        }
    }

    /// The seeds that are crawlable URLs of a preferred domain; the others are logged.
    pub(super) fn usable_seeds(&self, seeds: Vec<Url>, scope: Scope) -> Vec<Url> {
        seeds
            .into_iter()
            .filter_map(|seed| {
                let crawlable = crawlable(seed.clone());
                if crawlable.is_none() {
                    // Without credentials, which must not reach logs.
                    let mut seed = seed;
                    let _ = seed.set_username("");
                    let _ = seed.set_password(None);
                    tracing::warn!(%seed, ?scope, "seed skipped: not a crawlable URL");
                }
                crawlable
            })
            .filter(|seed| {
                let preferred = self.preferred(seed);
                if !preferred {
                    tracing::warn!(%seed, ?scope, "seed skipped: domain refused by MYRIAD_ALLOW_DOMAINS or MYRIAD_DENY_DOMAINS");
                }
                preferred
            })
            .collect()
    }

    /// Copies the frontier's per-host counts that moved since the last call into `/status`.
    pub(super) fn publish_queued(&self, scope: Scope, frontier: &mut Frontier) {
        let mut counts = self.counts.lock().unwrap();
        scope_status(&mut counts.status, scope).dropped = DroppedLinks {
            queue_full: frontier.dropped_full,
            host_share: frontier.dropped_parked,
        };
        for host in frontier.changed.drain() {
            match frontier.waiting.get(&host) {
                Some(&n) => counts.queued.insert((scope, host), n),
                None => counts.queued.remove(&(scope, host)),
            };
        }
    }

    /// Logs what a pass of the crawl left out, once per pass rather than once per URL: at the
    /// end of a crawl, and in a continuous crawl each time it runs out of due pages.
    fn end_pass(&self, scope: Scope, frontier: &mut Frontier) {
        let dropped = frontier.dropped_full - frontier.logged_full;
        frontier.logged_full = frontier.dropped_full;
        if dropped > 0 {
            tracing::info!(?scope, dropped, "links dropped for a full frontier");
        }
        let dropped = frontier.dropped_parked - frontier.logged_parked;
        frontier.logged_parked = frontier.dropped_parked;
        if dropped > 0 {
            tracing::info!(
                ?scope,
                dropped,
                "links dropped beyond a spaced host's share of the frontier"
            );
        }
        if let Some(dropped) = self.counts.lock().unwrap().limited.remove(&scope) {
            tracing::debug!(?scope, dropped, "page limit reached");
        }
    }
}
