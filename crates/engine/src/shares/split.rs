//! The split every node computes alike from the same offers: a site goes to one of the nodes that
//! offered it, by weighted rendezvous hashing over their bandwidth (`docs/design-crawl-shares.md`,
//! section 4).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use common::shares::{CrawlOffer, CrawlShare, site_of};

/// Bandwidth per draw: a node draws one score per started 64 KiB/s.
const SLOT_KIB: u64 = 64;
/// Draws at most, so a fast node costs bounded hashing and cannot claim everything.
const MAX_SLOTS: u64 = 64;

/// One node's live offer.
pub struct Claimant<'a> {
    pub key: &'a str,
    pub offer: &'a CrawlOffer,
}

/// The share of the node `own` among `claimants` (its own offer among them). A site goes to the
/// claimant with the highest [`score`], equal scores to the smaller key; its owner gets every
/// claimant's seeds of it.
pub fn share_of(own: &str, claimants: &[Claimant]) -> CrawlShare {
    // Seeds by site, then by claimant index, so each claimant counts once per site.
    let mut sites: BTreeMap<String, BTreeMap<usize, Vec<&str>>> = BTreeMap::new();
    for (i, claimant) in claimants.iter().enumerate() {
        for seed in &claimant.offer.seeds {
            if let Some(site) = site_of(seed) {
                let seeds = sites.entry(site).or_default().entry(i).or_default();
                seeds.push(seed);
            }
        }
    }
    let mut seeds = BTreeSet::new();
    let mut elsewhere = Vec::new();
    for (site, by_claimant) in &sites {
        let scored = by_claimant.keys().map(|&i| {
            let claimant = &claimants[i];
            let slots = slots(claimant.offer.bandwidth_kib_per_sec);
            (score(site, claimant.key, slots), claimant.key)
        });
        if owner(scored) == Some(own) {
            seeds.extend(
                by_claimant
                    .values()
                    .flatten()
                    .map(|seed| (*seed).to_owned()),
            );
        } else {
            elsewhere.push(site.clone());
        }
    }
    let nodes: BTreeSet<String> = claimants.iter().map(|c| c.key.to_owned()).collect();
    CrawlShare {
        seeds: seeds.into_iter().collect(),
        elsewhere,
        nodes: nodes.into_iter().collect(),
    }
}

/// The key with the highest score; equal scores go to the smaller key.
pub(super) fn owner<'a>(scored: impl Iterator<Item = (u64, &'a str)>) -> Option<&'a str> {
    let best = scored.max_by_key(|&(score, key)| (score, Reverse(key)));
    best.map(|(_, key)| key)
}

/// Draws per bandwidth: one per started [`SLOT_KIB`], from 1 to [`MAX_SLOTS`].
fn slots(bandwidth_kib_per_sec: u64) -> u64 {
    bandwidth_kib_per_sec.div_ceil(SLOT_KIB).clamp(1, MAX_SLOTS)
}

/// The best of `slots` draws, draw `j` the first 8 bytes of SHA-256 over `site, 0, key, 0, j`.
/// Integers only, so every platform computes the same.
fn score(site: &str, key: &str, slots: u64) -> u64 {
    (0..slots)
        .map(|j| {
            let mut hash = Sha256::new();
            hash.update(site.as_bytes());
            hash.update([0]);
            hash.update(key.as_bytes());
            hash.update([0]);
            hash.update(j.to_be_bytes());
            let digest = hash.finalize();
            u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"))
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
pub(super) fn site_score(site: &str, key: &str, bandwidth: u64) -> u64 {
    score(site, key, slots(bandwidth))
}
