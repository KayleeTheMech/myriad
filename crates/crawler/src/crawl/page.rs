//! One page's fetch: redirect chain, crawl preferences and limits, extraction.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Instant;

use reqwest::StatusCode;
use url::Url;

use super::activity::InFlight;
use super::counts::{Counts, RECENT_TITLE_CHARS, scope_status};
use super::fetch::{Fetched, Validators, extract_page, extract_pdf_page, is_html, wants_page_body};
use super::revisit::Revisit;
use super::urls::{domain_key, may_follow, parents};
use super::{Crawler, MAX_PAGE_BYTES};
use crate::extract;
use crate::net::Scope;

/// A page whose redirect chain ended in a response other than a redirect.
pub(super) struct Crawled {
    pub(super) url: Url,
    pub(super) ingested: bool,
    pub(super) links: Vec<Url>,
    /// `links` are the page's parent folders, queued at its own depth rather than one below.
    pub(super) parents: bool,
}

/// A link only submitted pages lead to: its domain, and whether it was submitted itself.
#[derive(Clone, Copy)]
struct Follow<'a> {
    domain: &'a str,
    submitted: bool,
}

/// How far a page's redirects may lead: anywhere, within its registrable domain (it is at
/// `MYRIAD_MAX_SITE_HOPS`), or within its host (a contained one).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Redirects {
    Anywhere,
    Domain,
    Host,
}

impl Crawler {
    /// Fetches one page, following up to `MAX_REDIRECTS` redirects; every hop passes the checks
    /// of a page fetch. `None` if the chain ended without a final response.
    ///
    /// A `revisit` asks conditionally: 304 leaves the page as the index has it, 404 and 410
    /// delete it; any other answer is handled as a first fetch (a changed page is ingested
    /// again, an error keeps the page and counts as a fetch error). Its redirect hops are new
    /// fetches.
    ///
    /// A redirect beyond `redirects` is not followed, as no link would be: the chain ends there
    /// unfetched.
    pub(super) async fn crawl_page(
        &self,
        url: Url,
        scope: Scope,
        seed_hosts: &HashSet<String>,
        revisit: Option<Revisit>,
        redirects: Redirects,
        followed: bool,
    ) -> Option<Crawled> {
        let task = InFlight::new(&self.activity);
        let domain = domain_key(url.host_str().unwrap_or_default());
        // A submitted URL itself is fetched beyond the volunteered budget.
        let follow = followed.then(|| Follow {
            domain: &domain,
            submitted: self.is_volunteered(&url),
        });
        let mut chain = vec![url];
        loop {
            let url = chain
                .last()
                .expect("the chain starts with the page")
                .clone();
            let first = chain.len() == 1;
            let revisit = revisit.as_ref().filter(|_| first);
            let mut fetched = self
                .fetch_page(&url, scope, seed_hosts, &task, revisit, follow)
                .await?;
            if let Some(revisit) = revisit {
                match fetched.status {
                    StatusCode::NOT_MODIFIED => {
                        tracing::debug!(%url, "not modified since the last fetch");
                        return None;
                    }
                    StatusCode::NOT_FOUND | StatusCode::GONE => {
                        self.delete_gone(&revisit.id).await;
                        return None;
                    }
                    _ => {}
                }
            }
            let Some(next) = fetched.location.take() else {
                return Some(self.finish_page(url, fetched, scope).await);
            };
            if !may_follow(&chain, &next, scope, seed_hosts) {
                tracing::debug!(%url, %next, "redirect not followed");
                return None;
            }
            let leaves = match redirects {
                Redirects::Anywhere => false,
                Redirects::Domain => domain_key(next.host_str().unwrap_or_default()) != domain,
                Redirects::Host => next.host_str() != url.host_str(),
            };
            if leaves {
                tracing::debug!(%url, %next, "redirect not followed: site hops or contained host");
                return None;
            }
            chain.push(next);
        }
    }

    /// Whether the crawl preferences (D0026) admit the URL's domain; deny wins over
    /// allow. A host without a domain id (`nas`, `localhost`) is listed by its full name
    /// (D0026).
    pub(super) fn preferred(&self, url: &Url) -> bool {
        let domain = url
            .host_str()
            .map(|host| domain_key(host.trim_end_matches('.')));
        let listed = |list: &HashSet<String>| domain.as_ref().is_some_and(|d| list.contains(d));
        let config = &self.config;
        !listed(&config.deny_domains)
            && (config.allow_domains.is_empty() || listed(&config.allow_domains))
    }

    /// One page request or redirect hop: crawl preferences, address check, robots.txt of its
    /// origin, then the page limits, which count the fetch even if the address check refused it.
    /// The limits count pages, not fetches: a revisit of a page this crawl fetched before is
    /// neither limited nor counted.
    async fn fetch_page(
        &self,
        url: &Url,
        scope: Scope,
        seed_hosts: &HashSet<String>,
        task: &InFlight<'_>,
        revisit: Option<&Revisit>,
        follow: Option<Follow<'_>>,
    ) -> Option<Fetched> {
        let host = url.host_str().unwrap_or_default();
        let limited = revisit.is_none_or(|revisit| revisit.new_page);
        // Before robots.txt and the limits, so a refused domain costs no request and no count.
        if !self.preferred(url) {
            tracing::debug!(%url, "domain refused by the crawl preferences");
            return None;
        }
        if scope == Scope::Public && self.refuse(url) {
            tracing::debug!(%url, "refused by a block filter");
            return None;
        }
        // Checked before robots.txt too, so hosts past a limit cost no robots.txt request.
        if limited {
            let mut counts = self.counts.lock().unwrap();
            if !self.within_limits(&counts, scope, host, follow) {
                *counts.limited.entry(scope).or_default() += 1;
                return None;
            }
        }
        let access = match self.check_url(url, scope) {
            Ok(()) => self.robots_allow(url, scope, seed_hosts, task).await,
            Err(refused) => Err(refused),
        };
        if matches!(access, Ok(false)) {
            tracing::debug!(%url, "disallowed by robots.txt");
            return None;
        }
        if limited && !self.count_fetch(scope, host, follow) {
            return None;
        }
        if let Err(reason) = access {
            if reason.reason.is_none() && seed_hosts.contains(host) {
                // A seed IP literal outside MYRIAD_IP_ALLOWLIST would otherwise ingest nothing silently.
                tracing::warn!(%url, "seed refused: {reason}");
            }
            tracing::debug!(%url, "refused: {reason}");
            self.activity.touch();
            return None;
        }
        let none = Validators::default();
        let validators = revisit.map_or(&none, |revisit| &revisit.validators);
        let fetched = self
            .fetch_if(
                url,
                scope,
                MAX_PAGE_BYTES,
                wants_page_body,
                task,
                validators,
            )
            .await;
        self.activity.touch();
        match fetched {
            Ok(fetched) => Some(fetched),
            Err(err) => {
                tracing::debug!(%url, "fetch failed: {err}");
                None
            }
        }
    }

    /// Counts one fetch for `host` and its registrable domain; false, and only the URL counted
    /// as limited, if either is at its limit.
    fn count_fetch(&self, scope: Scope, host: &str, follow: Option<Follow<'_>>) -> bool {
        let mut counts = self.counts.lock().unwrap();
        if !self.within_limits(&counts, scope, host, follow) {
            *counts.limited.entry(scope).or_default() += 1;
            return false;
        }
        let Counts {
            status,
            domains,
            followed,
            ..
        } = &mut *counts;
        if follow.is_some_and(|follow| follow.domain == domain_key(host)) {
            *followed.entry(domain_key(host)).or_default() += 1;
        }
        let host_counts = scope_status(status, scope)
            .hosts
            .entry(host.to_owned())
            .or_default();
        host_counts.fetched += 1;
        *domains.entry((scope, domain_key(host))).or_default() += 1;
        true
    }

    /// Whether the links that only submissions lead to have used up `domain`'s budget; never for
    /// a domain of a configured seed.
    pub(super) fn over_volunteered_budget(&self, counts: &Counts, domain: &str) -> bool {
        let fetched = counts.followed.get(domain).copied().unwrap_or(0);
        !counts.seed_domains.contains(domain)
            && self
                .config
                .max_pages_per_volunteered_domain
                .is_some_and(|max| fetched >= max)
    }

    fn within_limits(
        &self,
        counts: &Counts,
        scope: Scope,
        host: &str,
        follow: Option<Follow<'_>>,
    ) -> bool {
        let status = match scope {
            Scope::Public => &counts.status.public,
            Scope::Private => &counts.status.private,
        };
        let host_count = match status.hosts.get(host) {
            Some(counts) => counts.fetched,
            None if status.hosts.len() < self.config.max_hosts.get() => 0,
            None => {
                if !self.hosts_full_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        ?scope,
                        "host limit reached: further hosts are not fetched (MYRIAD_MAX_HOSTS)"
                    );
                }
                return false;
            }
        };
        let domain_count = counts
            .domains
            .get(&(scope, domain_key(host)))
            .copied()
            .unwrap_or(0);
        let below = |count: u32, limit: Option<u32>| limit.is_none_or(|max| count < max);
        below(host_count, self.config.max_pages_per_host)
            && below(domain_count, self.config.max_pages_per_domain)
            && !follow.is_some_and(|follow| {
                !follow.submitted
                    && follow.domain == domain_key(host)
                    && self.over_volunteered_budget(counts, follow.domain)
            })
    }

    /// Extracts and ingests a final response if it is an HTML page or a PDF.
    async fn finish_page(&self, url: Url, mut fetched: Fetched, scope: Scope) -> Crawled {
        if fetched.status.is_client_error() || fetched.status.is_server_error() {
            self.count_error(scope, |errors| &mut errors.status);
        }
        // Only a PDF that was read holds the slot; without it, a PDF is just another non-HTML type.
        let slot = fetched.pdf_slot.take();
        if !fetched.status.is_success() || !(slot.is_some() || is_html(&fetched.headers)) {
            return Crawled {
                url,
                ingested: false,
                links: Vec::new(),
                parents: false,
            };
        }
        let validators = Validators::of(&fetched.headers);
        // `_slot` lives to the end, so the next PDF waits until this one is indexed.
        let (mut page, cut, html, _slot) = if let Some(slot) = slot {
            match extract_pdf_page(&url, fetched, slot, self.config.pdf_timeout).await {
                Ok((page, slot)) => (page, false, None, Some(slot)),
                Err(reason) => {
                    // A scan, a broken or hostile file: counted with the other bodies that gave no page.
                    tracing::debug!(%url, "PDF skipped: {reason}");
                    self.count_error(scope, |errors| &mut errors.other);
                    return Crawled {
                        url,
                        ingested: false,
                        links: Vec::new(),
                        parents: false,
                    };
                }
            }
        } else {
            let (page, cut, html) =
                extract_page(&url, fetched, self.config.max_nesting.get()).await;
            (page, cut, Some(html), None)
        };
        if cut {
            tracing::debug!(%url, "nested deeper than MYRIAD_MAX_NESTING: rest of the page cut off");
        }
        let public = scope == Scope::Public;
        let wanted = self.wants(&page);
        // Public pages only: nothing of a private page leaves the private side.
        let labels = match &html {
            Some(html) if public && wanted && self.blocked(&url).is_none() => {
                self.classify(&url, html).await
            }
            _ => Vec::new(),
        };
        let no_follow = public
            && (labels
                .iter()
                .any(|label| self.config.nofollow_filters.contains(label))
                || self.nofollow_listed(&url));
        let links = if no_follow {
            // The index's link graph does not take them either.
            page.out_links.clear();
            parents(&url)
        } else if page.directives.nofollow {
            Vec::new()
        } else {
            std::mem::take(&mut page.links)
        };
        let title: String = page.title.chars().take(RECENT_TITLE_CHARS).collect();
        let ingested = wanted && self.ingest(&url, page, scope, false, validators).await;
        if ingested {
            self.send_labels(&url, &labels).await;
            let mut counts = self.counts.lock().unwrap();
            let host = url.host_str().unwrap_or_default().to_owned();
            scope_status(&mut counts.status, scope)
                .hosts
                .entry(host)
                .or_default()
                .ingested += 1;
            counts.ingested(scope, Instant::now(), &url, &title);
        }
        Crawled {
            url,
            ingested,
            links,
            parents: no_follow,
        }
    }

    /// Whether a page should go into the index: no `noindex`, and a language in `MYRIAD_LANGUAGES`.
    pub(super) fn wants(&self, page: &extract::Page) -> bool {
        let languages = &self.config.languages;
        !page.directives.noindex && (languages.is_empty() || languages.contains(&page.language))
    }
}
