//! Verdicts, culls, the review queue and release contents (D0054, D0013).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Serialize;

use common::TagDirection::{self, Belongs, DoesNotBelong};
use common::Tier;

use crate::config::Config;
use crate::store::{self, FilterState, Verdict};

/// The block filter that culled domains join; its pages' verdicts make the slop share.
pub const SLOP: &str = "slop";
/// The favor filter: its verdicts make the useful share, and it vetoes culls.
pub const USEFUL: &str = "useful";
/// Filters whose labels contradict each other: an id on one joins the other only through a
/// verdict that includes a high-trust vote.
const CONFLICTS: &[(&str, &str)] = &[(SLOP, USEFUL), ("transphobic", "trans-friendly")];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ReviewEntry {
    pub filter: String,
    pub id: String,
    /// `reports`, `needs_high_trust`, `contests_reference`, `cull_vetoed` or `cull_unconfirmed`.
    pub reason: &'static str,
}

fn conflicting(filter: &str) -> Option<&'static str> {
    CONFLICTS.iter().find_map(|&(a, b)| {
        if a == filter {
            Some(b)
        } else if b == filter {
            Some(a)
        } else {
            None
        }
    })
}

/// The direction of `id`'s pending tally on `filter` if it reaches a verdict: a strict majority of
/// at least `verdict_min_votes` counted votes, each issuer counting at most `votes_per_issuer`
/// of its taggers' votes (D0055), its majority's first. At the default of 1 an issuer
/// casts its taggers' majority, none on a tie, so a verdict needs that many distinct issuers.
/// For a vote through a community node the issuer is that node.
pub fn majority(filter: &FilterState, id: &str, config: &Config) -> Option<TagDirection> {
    let tally = filter.pending.get(id)?;
    let mut by_issuer: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for vote in tally.values() {
        let (belongs, against) = by_issuer.entry(&vote.issuer).or_default();
        match vote.direction {
            Belongs => *belongs += 1,
            DoesNotBelong => *against += 1,
        }
    }
    let cap = config.votes_per_issuer;
    let (mut belongs, mut against) = (0, 0);
    for (b, a) in by_issuer.into_values() {
        let (counted_b, counted_a) = if b + a <= cap {
            (b, a)
        } else if b == a {
            (cap / 2, cap / 2)
        } else if b > a {
            let lean = b.min(cap);
            (lean, a.min(cap - lean))
        } else {
            let lean = a.min(cap);
            (b.min(cap - lean), lean)
        };
        belongs += counted_b;
        against += counted_a;
    }
    if belongs + against < config.verdict_min_votes || belongs == against {
        None
    } else if belongs > against {
        Some(Belongs)
    } else {
        Some(DoesNotBelong)
    }
}

/// Why a tally reaching `direction` on `filters[index]` is held back for review, if it is: it
/// contests a reference entry, or, without a high-trust vote in its direction, it is about a
/// domain, removes a listed id, or gives an id the conflicting filter holds.
pub fn held_back(
    filters: &[FilterState],
    index: usize,
    id: &str,
    direction: TagDirection,
    high_trust: bool,
) -> Option<&'static str> {
    let filter = &filters[index];
    let in_reference = filter
        .reference
        .as_ref()
        .is_some_and(|reference| reference.contains(id));
    let other_holds = || {
        conflicting(&filter.name)
            .and_then(|other| filters.iter().find(|l| l.name == other))
            .is_some_and(|other| other.holds(id))
    };
    if in_reference && direction == DoesNotBelong {
        Some("contests_reference")
    } else if !high_trust
        && (id.starts_with("domain:")
            || (direction == DoesNotBelong && filter.holds(id))
            || (direction == Belongs && other_holds()))
    {
        Some("needs_high_trust")
    } else {
        None
    }
}

/// Collapses `id`'s pending tally into a verdict signed on `day`: counts, the day and the
/// issuers stay, the vote and authorship records go. A tally agreeing with a signed verdict
/// merges into it; the larger tally's counts stay, since a replayed tally looks like a new one.
pub fn sign(
    filter: &mut FilterState,
    id: &str,
    direction: TagDirection,
    high_trust: bool,
    day: u32,
) {
    let Some(tally) = filter.pending.remove(id) else {
        return;
    };
    let taggers = tally.len() as u32;
    let belongs = tally.values().filter(|v| v.direction == Belongs).count() as u32;
    let against = taggers - belongs;
    let issuers = tally.into_values().map(|vote| vote.issuer);
    match filter.verdicts.get_mut(id) {
        Some(verdict) if verdict.direction == direction => {
            if taggers > verdict.taggers {
                verdict.belongs = belongs;
                verdict.does_not_belong = against;
                verdict.taggers = taggers;
            }
            verdict.days.insert(day);
            verdict.issuers.extend(issuers);
            verdict.high_trust |= high_trust;
        }
        _ => {
            filter.verdicts.insert(
                id.to_owned(),
                Verdict {
                    direction,
                    belongs,
                    does_not_belong: against,
                    taggers,
                    days: BTreeSet::from([day]),
                    issuers: issuers.collect(),
                    high_trust,
                },
            );
        }
    }
    filter.dirty = true;
}

/// The node keys whose taggers' votes are in `id`'s pending tally on `filter`, sorted.
pub fn tally_issuers(filter: &FilterState, id: &str) -> BTreeSet<String> {
    filter
        .pending
        .get(id)
        .map(|tally| tally.values().map(|vote| vote.issuer.clone()).collect())
        .unwrap_or_default()
}

/// How `crawled` holds evidence that this node or a node other than `issuers` holds `id`: the
/// engine's answer for a tally with those issuers (D0055).
pub fn evidence_key(id: &str, issuers: &BTreeSet<String>) -> String {
    let issuers: Vec<&str> = issuers.iter().map(String::as_str).collect();
    format!("{id}\n{}", issuers.join(","))
}

/// Signs every pending tally that reaches a verdict on `day` and is not held back; the held
/// ones keep their records and are returned for review. With `crawled` (D0055), a page
/// tally needs evidence that its page was crawled: its `evidence_key` there, as the engine
/// answered for its own index or a node other than the tally's issuers; without it the tally
/// waits.
pub fn sign_verdicts(
    filters: &mut [FilterState],
    config: &Config,
    crawled: Option<&HashSet<String>>,
    day: u32,
) -> Vec<ReviewEntry> {
    let mut review = Vec::new();
    for index in 0..filters.len() {
        let mut ids: Vec<String> = filters[index].pending.keys().cloned().collect();
        ids.sort();
        for id in ids {
            if id.starts_with("page:")
                && crawled.is_some_and(|crawled| {
                    !crawled.contains(&evidence_key(&id, &tally_issuers(&filters[index], &id)))
                })
            {
                continue;
            }
            let filter = &filters[index];
            let Some(direction) = majority(filter, &id, config) else {
                continue;
            };
            let high_trust = filter.pending[&id]
                .iter()
                .any(|(tagger, vote)| vote.direction == direction && filter.high.contains(tagger));
            if let Some(reason) = held_back(filters, index, &id, direction, high_trust) {
                review.push(ReviewEntry {
                    filter: filter.name.clone(),
                    id,
                    reason,
                });
                continue;
            }
            sign(&mut filters[index], &id, direction, high_trust, day);
        }
    }
    review
}

#[derive(Debug, Default)]
pub struct Culls {
    /// `domain:` ids that join the slop filter.
    pub culled: BTreeSet<String>,
    /// Domains meeting the rule that go to review: vetoed, or not confirmed by a sample fetch.
    pub held: Vec<ReviewEntry>,
    /// Every domain that meets the cull rule, vetoed or not.
    pub meeting: BTreeSet<String>,
}

#[derive(Default)]
struct DomainCounts {
    /// Pages with a verdict on slop or useful.
    pages: u32,
    slop: u32,
    useful: u32,
    /// Most distinct taggers behind one of these verdicts: a lower bound for the domain, since
    /// signed verdicts keep counts, not taggers.
    taggers: u32,
    /// A useful verdict that includes a high-trust vote.
    veto: bool,
}

/// 95 % Wilson score interval of `hits` in `total`.
fn wilson(hits: u32, total: u32) -> (f64, f64) {
    let z: f64 = 1.96;
    let n = f64::from(total);
    let p = f64::from(hits) / n;
    let denominator = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / denominator;
    let margin = z / denominator * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt();
    (centre - margin, centre + margin)
}

/// Domains culled from the signed page verdicts of `slop` and `useful` (D0055): at least
/// `cull_min_pages` pages with a verdict, from at least `cull_min_taggers` taggers, slop share
/// at least `cull_slop_share` and useful share at most `cull_useful_max`. A domain with a
/// high-trust useful verdict, or on the useful filter itself, goes to review instead, and so does
/// one no sample fetch confirmed while `MYRIAD_EVIDENCE_CRAWLER_URL` is set (D0055), unless
/// the maintainer accepted its cull (culled) or dismissed it (neither culled nor in review).
pub fn culls(filters: &[FilterState], config: &Config) -> Culls {
    let mut result = Culls::default();
    let find = |name: &str| filters.iter().find(|filter| filter.name == name);
    let (Some(slop), Some(useful)) = (find(SLOP), find(USEFUL)) else {
        return result;
    };
    let pages: BTreeSet<&String> = slop
        .verdicts
        .keys()
        .chain(useful.verdicts.keys())
        .filter(|id| id.starts_with("page:"))
        .collect();
    let mut domains: BTreeMap<String, DomainCounts> = BTreeMap::new();
    for id in pages {
        let Some(domain) = common::domain_of(id) else {
            continue;
        };
        let counts = domains.entry(domain).or_default();
        counts.pages += 1;
        let on_slop = slop.verdicts.get(id);
        let on_useful = useful.verdicts.get(id);
        for verdict in on_slop.iter().chain(on_useful.iter()) {
            counts.taggers = counts.taggers.max(verdict.taggers);
        }
        if on_slop.is_some_and(|verdict| verdict.direction == Belongs) {
            counts.slop += 1;
        }
        if let Some(verdict) = on_useful.filter(|verdict| verdict.direction == Belongs) {
            counts.useful += 1;
            counts.veto |= verdict.high_trust;
        }
    }
    for (domain, counts) in domains {
        if counts.pages < config.cull_min_pages || counts.taggers < config.cull_min_taggers {
            continue;
        }
        let (slop_share, useful_share) = if config.cull_wilson {
            (
                wilson(counts.slop, counts.pages).0,
                wilson(counts.useful, counts.pages).1,
            )
        } else {
            let pages = f64::from(counts.pages);
            (
                f64::from(counts.slop) / pages,
                f64::from(counts.useful) / pages,
            )
        };
        if slop_share < config.cull_slop_share || useful_share > config.cull_useful_max {
            continue;
        }
        result.meeting.insert(domain.clone());
        let vetoed = counts.veto || useful.holds(&domain);
        let unconfirmed =
            config.evidence_crawler_url.is_some() && !slop.culls.confirmed.contains(&domain);
        if (!vetoed && !unconfirmed) || slop.culls.accepted.contains(&domain) {
            result.culled.insert(domain);
        } else if !slop.culls.dismissed.contains(&domain) {
            result.held.push(ReviewEntry {
                filter: slop.name.clone(),
                id: domain,
                reason: if vetoed {
                    "cull_vetoed"
                } else {
                    "cull_unconfirmed"
                },
            });
        }
    }
    result
}

/// Accepted, dismissed and confirmed culls lapse once their domain no longer meets the cull
/// rule, so the rule firing again later puts the domain back in review or a new sample.
pub fn lapse_culls(filters: &mut [FilterState], meeting: &BTreeSet<String>) {
    let Some(slop) = filters.iter_mut().find(|filter| filter.name == SLOP) else {
        return;
    };
    let culls = &mut slop.culls;
    let held =
        |culls: &store::Culls| culls.accepted.len() + culls.dismissed.len() + culls.confirmed.len();
    let before = held(culls);
    culls.accepted.retain(|domain| meeting.contains(domain));
    culls.dismissed.retain(|domain| meeting.contains(domain));
    culls.confirmed.retain(|domain| meeting.contains(domain));
    if held(culls) != before {
        slop.dirty = true;
    }
}

/// The review queue as of the next release build: held-back tallies, vetoed culls, and ids
/// with `review_after_reports` reports and no verdict.
pub fn review(
    filters: &[FilterState],
    config: &Config,
    crawled: Option<&HashSet<String>>,
    day: u32,
) -> Vec<ReviewEntry> {
    let mut next = filters.to_vec();
    let mut review = sign_verdicts(&mut next, config, crawled, day);
    review.extend(culls(&next, config).held);
    for filter in &next {
        for (id, &reports) in &filter.reports {
            if reports >= config.review_after_reports && !filter.verdicts.contains_key(id) {
                review.push(ReviewEntry {
                    filter: filter.name.clone(),
                    id: id.clone(),
                    reason: "reports",
                });
            }
        }
    }
    review.sort();
    review
}

/// Every release the service publishes: each filter, and `<filter>-reference` for a label filter
/// with a reference set (choice 2). Retired filters only `with_retired`: they build no release,
/// and their last one is served until it expires (D0058).
pub fn release_names(filters: &[FilterState], with_retired: bool) -> Vec<(String, Tier)> {
    let mut names = Vec::new();
    for filter in filters
        .iter()
        .filter(|filter| with_retired || !filter.listing.retired)
    {
        names.push((filter.name.clone(), filter.tier));
        if filter.tier == Tier::Label && filter.reference.is_some() {
            names.push((format!("{}-reference", filter.name), filter.tier));
        }
    }
    names
}

/// What release `name` holds, by id with its source: `reference`, `verdict`, `cull` or
/// `classifier`. The reference wins over the others, and a verdict against an id removes the
/// classifier's entry. `None` for an unknown release.
pub fn entries(
    filters: &[FilterState],
    name: &str,
    culled: &BTreeSet<String>,
) -> Option<BTreeMap<String, &'static str>> {
    if let Some(base) = name.strip_suffix("-reference") {
        let filter = filters.iter().find(|filter| filter.name == base)?;
        if filter.tier != Tier::Label {
            return None;
        }
        let reference = filter.reference.as_ref()?;
        return Some(
            reference
                .iter()
                .map(|id| (id.clone(), "reference"))
                .collect(),
        );
    }
    let filter = filters.iter().find(|filter| filter.name == name)?;
    let mut entries = BTreeMap::new();
    if filter.tier == Tier::Label {
        for id in &filter.classified {
            entries.insert(id.clone(), "classifier");
        }
    }
    if filter.name == SLOP {
        for domain in culled {
            entries.insert(domain.clone(), "cull");
        }
    }
    for (id, verdict) in &filter.verdicts {
        if verdict.direction == Belongs {
            entries.insert(id.clone(), "verdict");
        } else {
            entries.remove(id);
        }
    }
    for id in filter.reference.iter().flatten() {
        entries.insert(id.clone(), "reference");
    }
    Some(entries)
}

/// The ids the filters service knows that a block release does not hold, for its cascade: every
/// verdict (either direction) and reference id of every filter, the culls the maintainer ruled on
/// and the domain of each page id. Pending tallies and reports are left out: no verdict yet, and
/// anyone can report any id. It has no index, so a page only the node's index holds is not here.
pub fn known_unlisted(
    filters: &[FilterState],
    members: &BTreeMap<String, &'static str>,
) -> BTreeSet<String> {
    let mut known = BTreeSet::new();
    for filter in filters {
        known.extend(filter.verdicts.keys().cloned());
        known.extend(filter.reference.iter().flatten().cloned());
        known.extend(filter.culls.accepted.iter().cloned());
        known.extend(filter.culls.dismissed.iter().cloned());
        known.extend(filter.culls.confirmed.iter().cloned());
    }
    let domains: Vec<String> = known
        .iter()
        .filter_map(|id| common::domain_of(id))
        .collect();
    known.extend(domains);
    known.retain(|id| !members.contains_key(id));
    known
}

#[cfg(test)]
mod tests;
