//! The Bloom structure of a release (D0003, D0050, D0021): sizing, bit positions,
//! the cascade, and its build and check against a manifest.
//!
//! A level is an `m`-bit array, `ceil(m/8)` bytes; bit `b` is bit `b % 8` (least significant
//! first) of byte `b / 8`. Every use takes the bloom test, false positives and all.
//!
//! A block release may be a cascade (as CRLite): level 1 holds the listed ids, level 2 the
//! unlisted ids the builder knew that level 1 falsely holds, level 3 the listed ids level 2
//! falsely holds, and so on until a level has no false hits. The file is the levels one after
//! another. An id is listed when it hits an odd number of levels from level 1 on without a miss
//! in between.
//!
//! Bit positions of an id: `SHA-256(seed ‖ id)` gives `h1` (bytes 0..8) and `h2` (bytes 8..16),
//! both read big-endian; position `i` of `k` is `(h1 + i·h2) mod m` in wrapping 64-bit
//! arithmetic. Level 1's seed is the manifest's; level `j ≥ 2` uses `SHA-256(seed ‖ [j])`
//! (`j` as one byte, level 1 being 1).

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::releases::{
    BLOCK_TIER_MAX_BYTES, ReleaseError, check_declared_size, declared_levels, sha256_hex,
};
use crate::{FilterLevel, ReleaseManifest, Tier};

/// Most levels of a cascade. Every level cuts the false hits to about `1/fp_one_in` of the
/// level before, so a block release needs 2 to 4.
pub const MAX_LEVELS: usize = 9;

/// Bits `m` and positions `k` for capacity `n` at false-positive rate `1/fp_one_in`:
/// `m = ceil(−n·ln(p)/(ln 2)²)`, `k = round((m/n)·ln 2)`, both at least 1. `n = 0` is sized as 1.
pub fn size(n: u64, fp_one_in: u64) -> (u64, u32) {
    let ln2 = std::f64::consts::LN_2;
    let n = n.max(1) as f64;
    // `as` saturates, so absurd manifests give a size no file matches instead of a panic.
    let m = ((n * (fp_one_in as f64).ln() / (ln2 * ln2)).ceil() as u64).max(1);
    let k = ((m as f64 / n) * ln2).round() as u32;
    (m, k.max(1))
}

/// The `k` bit positions of `id` in an `m`-bit level with `seed`.
pub fn positions(seed: &[u8; 32], id: &str, m: u64, k: u32) -> impl Iterator<Item = u64> {
    let digest = Sha256::new()
        .chain_update(seed)
        .chain_update(id.as_bytes())
        .finalize();
    let h1 = u64::from_be_bytes(digest[0..8].try_into().expect("8 bytes"));
    let h2 = u64::from_be_bytes(digest[8..16].try_into().expect("8 bytes"));
    (0..u64::from(k)).map(move |i| h1.wrapping_add(i.wrapping_mul(h2)) % m)
}

/// The seed of the level at `index` (0 for level 1): the manifest's, or for a deeper level
/// `SHA-256(seed ‖ [level number])`.
fn level_seed(seed: &[u8; 32], index: usize) -> [u8; 32] {
    if index == 0 {
        return *seed;
    }
    Sha256::new()
        .chain_update(seed)
        .chain_update([index as u8 + 1])
        .finalize()
        .into()
}

/// One level of a [`Bloom`]: its bytes start at `start`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Level {
    start: usize,
    seed: [u8; 32],
    m: u64,
    k: u32,
}

/// A release's Bloom file, checked against its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bloom {
    manifest: ReleaseManifest,
    /// The file: every level, level 1 first.
    bits: Vec<u8>,
    levels: Vec<Level>,
}

impl Bloom {
    /// Checks the file against the manifest, without the signature: seed and `p` well formed,
    /// tier cap (block 20 MB for all levels together, label `label_cap`), level count, length
    /// of every level `ceil(m/8)`, each level's SHA-256, and no more set bits in a level than its
    /// `n` entries can set (`k·n`), which refuses a level filled to hit nearly every id. Used as
    /// is for the node-local copy an engine serves.
    pub fn new(
        manifest: ReleaseManifest,
        file: Vec<u8>,
        label_cap: u64,
    ) -> Result<Bloom, ReleaseError> {
        if manifest.fp_one_in < 2 {
            return Err(ReleaseError::Malformed("fp_one_in below 2"));
        }
        let seed: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&manifest.seed)
            .ok()
            .and_then(|seed| seed.try_into().ok())
            .ok_or(ReleaseError::Malformed("seed is not 32 bytes of base64url"))?;
        let expected = check_declared_size(&manifest, label_cap)?;
        if file.len() as u64 != expected {
            return Err(ReleaseError::BloomLength);
        }
        let mut levels = Vec::new();
        let mut start = 0;
        for (index, (n, sha256)) in declared_levels(&manifest).enumerate() {
            let (m, k) = size(n, manifest.fp_one_in);
            let end = start + m.div_ceil(8) as usize;
            let bytes = &file[start..end];
            if sha256_hex(bytes) != sha256 {
                return Err(ReleaseError::Tampered);
            }
            let set: u64 = bytes.iter().map(|b| u64::from(b.count_ones())).sum();
            if set > u64::from(k).saturating_mul(n.max(1)) {
                return Err(ReleaseError::OverCapacity);
            }
            levels.push(Level {
                start,
                seed: level_seed(&seed, index),
                m,
                k,
            });
            start = end;
        }
        Ok(Bloom {
            manifest,
            bits: file,
            levels,
        })
    }

    pub fn manifest(&self) -> &ReleaseManifest {
        &self.manifest
    }

    /// The release's file: every level, level 1 first.
    pub fn bloom_bytes(&self) -> &[u8] {
        &self.bits
    }

    /// The number of levels, 1 for a single Bloom.
    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// The test every use takes: listed when the id hits an odd number of levels from level 1
    /// without a miss in between. A single level is a bloom test; in a cascade a false positive
    /// remains only for an id the builder did not know, at about the declared rate
    /// (D0003, D0021).
    pub fn contains(&self, id: &str) -> bool {
        let hits = self
            .levels
            .iter()
            .take_while(|level| {
                positions(&level.seed, id, level.m, level.k).all(|bit| {
                    let at = level.start + (bit / 8) as usize;
                    self.bits[at] & (1 << (bit % 8)) != 0
                })
            })
            .count();
        hits % 2 == 1
    }
}

/// Builds a release's single-level Bloom from `ids`; see [`build_cascade`].
pub fn build<I: AsRef<str>>(
    manifest: ReleaseManifest,
    ids: impl IntoIterator<Item = I>,
    label_cap: u64,
) -> Result<Bloom, ReleaseError> {
    let ids: Vec<I> = ids.into_iter().collect();
    build_cascade(manifest, &ids, &[] as &[&str], label_cap)
}

/// Builds a release's Bloom from `listed` and fills in the manifest's seed, hashes and levels.
/// The caller sets list, tier, version, `expires_at`, `n` and `fp_one_in`; an empty `seed` gets
/// 32 random bytes, a given one is kept. `known` are ids not on the list that the builder knows
/// (those also in `listed` are ignored): level 1 holds `listed`, and each further level the
/// known unlisted ids, then the listed ones, that the level before falsely holds, until none
/// remain, so no id in either set tests wrong. More than `n` listed ids, a file over the tier
/// cap, or more than [`MAX_LEVELS`] levels needed is refused, so such a release is never signed.
/// `known` is used for the block tier only.
pub fn build_cascade<L: AsRef<str>, K: AsRef<str>>(
    mut manifest: ReleaseManifest,
    listed: &[L],
    known: &[K],
    label_cap: u64,
) -> Result<Bloom, ReleaseError> {
    if manifest.seed.is_empty() {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("operating system random source");
        manifest.seed = URL_SAFE_NO_PAD.encode(seed);
    }
    let seed: [u8; 32] = URL_SAFE_NO_PAD
        .decode(&manifest.seed)
        .ok()
        .and_then(|seed| seed.try_into().ok())
        .ok_or(ReleaseError::Malformed("seed is not 32 bytes of base64url"))?;
    manifest.levels.clear();
    if listed.len() as u64 > manifest.n {
        return Err(ReleaseError::OverCapacity);
    }
    let (cap, most) = match manifest.tier {
        Tier::Block => (BLOCK_TIER_MAX_BYTES, MAX_LEVELS),
        Tier::Label => (label_cap, 1),
    };
    let listed_set: HashSet<&str> = listed.iter().map(AsRef::as_ref).collect();
    // The set the current level holds, and the other side it is tested against.
    let mut holds: Vec<&str> = listed.iter().map(AsRef::as_ref).collect();
    let mut against: Vec<&str> = match manifest.tier {
        Tier::Block => known
            .iter()
            .map(AsRef::as_ref)
            .filter(|id| !listed_set.contains(id))
            .collect(),
        Tier::Label => Vec::new(),
    };
    let mut file = Vec::new();
    let mut index = 0;
    loop {
        let n = if index == 0 {
            manifest.n
        } else {
            holds.len() as u64
        };
        let (m, k) = size(n, manifest.fp_one_in);
        let length = m.div_ceil(8);
        if file.len() as u64 + length > cap {
            return Err(ReleaseError::Oversize);
        }
        let level_seed = level_seed(&seed, index);
        let mut bits = vec![0u8; length as usize];
        for id in &holds {
            for bit in positions(&level_seed, id, m, k) {
                bits[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        }
        let hash = sha256_hex(&bits);
        if index == 0 {
            manifest.bloom_sha256 = hash;
        } else {
            manifest.levels.push(FilterLevel { n, sha256: hash });
        }
        let falsely_held: Vec<&str> = against
            .iter()
            .copied()
            .filter(|id| {
                positions(&level_seed, id, m, k)
                    .all(|bit| bits[(bit / 8) as usize] & (1 << (bit % 8)) != 0)
            })
            .collect();
        file.extend_from_slice(&bits);
        if falsely_held.is_empty() {
            break;
        }
        index += 1;
        if index >= most {
            return Err(ReleaseError::Levels);
        }
        against = std::mem::replace(&mut holds, falsely_held);
    }
    Bloom::new(manifest, file, label_cap)
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::releases::{BLOCK_FP_ONE_IN, LABEL_FP_ONE_IN, LABEL_TIER_MAX_BYTES, fp_one_in};

    pub(crate) fn template(tier: Tier, n: u64) -> ReleaseManifest {
        ReleaseManifest {
            filter: "slop".into(),
            tier,
            version: 1,
            expires_at: 2_000_000_000,
            n,
            fp_one_in: fp_one_in(tier),
            seed: String::new(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        }
    }

    pub(crate) fn ids(prefix: &str, count: usize) -> Vec<String> {
        (0..count)
            .map(|i| format!("page:{prefix}.test/{i}"))
            .collect()
    }

    fn rebuilt(bloom: &Bloom, bits: Vec<u8>) -> Result<Bloom, ReleaseError> {
        let mut manifest = bloom.manifest().clone();
        manifest.bloom_sha256 = sha256_hex(&bits);
        Bloom::new(manifest, bits, LABEL_TIER_MAX_BYTES)
    }

    #[test]
    fn sizing_follows_the_formula() {
        // m = ceil(−n·ln p / ln²2), k = round(m/n · ln 2), worked out by hand.
        assert_eq!(size(10_000, 1_000), (143_776, 10));
        assert_eq!(size(10_000, 1_000_000), (287_552, 20));
        assert_eq!(size(1, 1_000), (15, 10));
        assert_eq!(size(0, 1_000), size(1, 1_000));
        for (n, one_in) in [(1_000, 1_000), (556_000, 1_000_000), (123_457, 1_000)] {
            let (m, k) = size(n, one_in);
            let ln2 = std::f64::consts::LN_2;
            let exact = n as f64 * (one_in as f64).ln() / (ln2 * ln2);
            assert!(
                m as f64 >= exact && (m as f64) < exact + 1.0,
                "{n} {one_in}"
            );
            assert_eq!(k, (m as f64 / n as f64 * ln2).round() as u32);
        }
        // Absurd manifests size without panicking.
        let _ = size(u64::MAX, u64::MAX);
        assert_eq!(size(5, 1).1, 1);
    }

    /// Bloom hits among `trials` ids that are not in `bloom`, on every core.
    fn false_positives(bloom: &Bloom, trials: u64) -> u64 {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()) as u64;
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|t| {
                    scope.spawn(move || {
                        use std::fmt::Write as _;
                        let mut id = String::new();
                        let mut hits = 0u64;
                        for i in (t..trials).step_by(threads as usize) {
                            id.clear();
                            write!(id, "page:other.test/{i}").unwrap();
                            hits += u64::from(bloom.contains(&id));
                        }
                        hits
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).sum()
        })
    }

    #[test]
    fn false_positive_rate_is_at_most_declared_on_ten_million_ids() {
        const N: u64 = 10_000;
        const TRIALS: u64 = 10_000_000;
        let declared = TRIALS / BLOCK_FP_ONE_IN;
        let started = std::time::Instant::now();
        let mut manifest = template(Tier::Block, N);
        manifest.seed = URL_SAFE_NO_PAD.encode([0u8; 32]);
        // As the lists service declares it: 8,000 entries under n = 10⁴ (25 % headroom).
        let listed = build(manifest.clone(), ids("member", 8_000), 0).unwrap();
        let hits = false_positives(&listed, TRIALS);
        // Filled to n exactly, the formula's expected rate is p itself (1.00004e-3 for m =
        // 143,776 and k = 10), and runs with random seeds measured 0.985e-3 to 1.035e-3. A
        // strict bound there is a coin toss, so full capacity is held to p + 5 %.
        let full = build(manifest, ids("member", N as usize), 0).unwrap();
        let full_hits = false_positives(&full, TRIALS);
        eprintln!(
            "false positives of {TRIALS}: {hits} at 8,000 entries, {full_hits} at 10,000; \
             declared {declared}; {:.1} s",
            started.elapsed().as_secs_f64()
        );
        assert!(hits <= declared, "{hits} false positives at 8,000 entries");
        assert!(
            full_hits <= declared + declared / 20,
            "{full_hits} false positives at capacity"
        );
    }

    /// The accepted risk of bloom-only blocking (D0003, D0021): whoever gets crafted entries
    /// through the verdict thresholds can make an id they never listed test positive.
    #[test]
    fn crafted_entries_make_an_unlisted_id_test_positive() {
        let mut manifest = template(Tier::Block, 1_000);
        manifest.seed = URL_SAFE_NO_PAD.encode([42u8; 32]);
        let (m, k) = size(manifest.n, manifest.fp_one_in);
        let victim = "page:victim.test/";
        // The seed is published, so an attacker who can add entries picks one per victim bit.
        let mut crafted = Vec::new();
        for bit in positions(&[42; 32], victim, m, k) {
            let entry = (0..)
                .map(|j| format!("page:attacker.test/{bit}/{j}"))
                .find(|entry| positions(&[42; 32], entry, m, k).any(|p| p == bit))
                .unwrap();
            crafted.push(entry);
        }
        let mut entries = ids("honest", 900);
        entries.extend(crafted);
        let bloom = build(manifest, &entries, 0).unwrap();
        assert!(!entries.iter().any(|id| id == victim));
        assert!(bloom.contains(victim), "the bloom bits are covered");
        assert!(entries.iter().all(|id| bloom.contains(id)));
    }

    #[test]
    fn over_capacity_oversize_and_inconsistent_files_are_refused() {
        let bloom = build(template(Tier::Block, 100), ids("a", 100), 0).unwrap();
        // Over capacity: the builder refuses more ids than `n`, a subscriber a file with more
        // set bits than `n` entries can set.
        assert_eq!(
            build(template(Tier::Block, 100), ids("a", 101), 0),
            Err(ReleaseError::OverCapacity)
        );
        let full = vec![0xff; bloom.bloom_bytes().len()];
        assert_eq!(rebuilt(&bloom, full), Err(ReleaseError::OverCapacity));
        // Oversize: a label file over the configured cap, a block file over 20 MB, refused
        // from the manifest alone.
        let label = template(Tier::Label, 1_000);
        assert!(build(label.clone(), ids("a", 10), 10_000).is_ok());
        assert_eq!(
            build(label, ids("a", 10), 3_000),
            Err(ReleaseError::Oversize)
        );
        let big = template(Tier::Block, 12_000_000);
        assert_eq!(
            build(big.clone(), ids("a", 1), 0),
            Err(ReleaseError::Oversize)
        );
        let mut signed_big = big;
        signed_big.seed = URL_SAFE_NO_PAD.encode([0; 32]);
        assert_eq!(
            Bloom::new(signed_big, Vec::new(), 0),
            Err(ReleaseError::Oversize)
        );
        // Wrong length, tampered file.
        let mut short = bloom.bloom_bytes().to_vec();
        short.pop();
        assert_eq!(rebuilt(&bloom, short), Err(ReleaseError::BloomLength));
        let mut flipped = bloom.bloom_bytes().to_vec();
        flipped[3] ^= 1;
        assert_eq!(
            Bloom::new(bloom.manifest().clone(), flipped, 0),
            Err(ReleaseError::Tampered)
        );
    }

    fn cascade(
        listed: &[String],
        known: &[String],
        n: u64,
        fp_one_in: u64,
        seed: u8,
    ) -> Result<Bloom, ReleaseError> {
        let mut manifest = template(Tier::Block, n);
        manifest.fp_one_in = fp_one_in;
        manifest.seed = URL_SAFE_NO_PAD.encode([seed; 32]);
        build_cascade(manifest, listed, known, 0)
    }

    /// 1,000 listed ids and 26,000 known unlisted ones (the size of the Wikipedia sample) at the
    /// block tier's rate, with the build time and level sizes printed (`--release --nocapture`
    /// for the figures of D0051).
    #[test]
    fn a_cascade_has_no_false_hits_among_the_ids_the_builder_knew() {
        let listed = ids("listed", 1_000);
        let mut known = ids("known", 26_000);
        known.extend(listed.iter().take(10).cloned());
        let started = std::time::Instant::now();
        let bloom = cascade(&listed, &known, 1_250, BLOCK_FP_ONE_IN, 9).unwrap();
        let built = started.elapsed();
        let manifest = bloom.manifest();
        let sizes: Vec<u64> = declared_levels(manifest).map(|(n, _)| n).collect();
        assert!(bloom.level_count() >= 2, "26,000 known ids at 1/1000");
        assert!(listed.iter().all(|id| bloom.contains(id)));
        assert!(!known[..26_000].iter().any(|id| bloom.contains(id)));
        // The cascade's own seed, so that the two differ by the further levels only, on every run.
        let mut manifest_of_single = template(Tier::Block, 1_250);
        manifest_of_single.seed = URL_SAFE_NO_PAD.encode([9; 32]);
        let single = build(manifest_of_single, &listed, 0).unwrap();
        let trials = 1_000_000u64;
        let unknown_hits = false_positives(&bloom, trials);
        let single_hits = false_positives(&single, trials);
        eprintln!(
            "cascade of 1,000 listed and 26,000 known ids: built in {built:?}, {} levels with \
             entries {sizes:?}, {} bytes (single level {} bytes); unknown ids hitting: {unknown_hits} \
             of {trials} against {single_hits} for the single level",
            bloom.level_count(),
            bloom.bloom_bytes().len(),
            single.bloom_bytes().len(),
        );
        assert!(unknown_hits <= single_hits + single_hits / 10 + 50);
        // The whole file is the levels in order.
        let file = bloom.bloom_bytes().to_vec();
        let reread = Bloom::new(manifest.clone(), file, 0).unwrap();
        assert!(reread.contains(&listed[0]) && !reread.contains(&known[0]));
    }

    /// The build cost at a larger size, for D0051: `cargo test -p common --release
    /// cascade_cost_at_scale -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn cascade_cost_at_scale() {
        let listed = ids("listed", 100_000);
        let known = ids("known", 1_000_000);
        let started = std::time::Instant::now();
        let bloom = cascade(&listed, &known, 125_000, BLOCK_FP_ONE_IN, 5).unwrap();
        let sizes: Vec<u64> = declared_levels(bloom.manifest()).map(|(n, _)| n).collect();
        eprintln!(
            "100,000 listed, 1,000,000 known: {:?}, levels {sizes:?}, {} bytes",
            started.elapsed(),
            bloom.bloom_bytes().len()
        );
        assert!(listed.iter().all(|id| bloom.contains(id)));
    }

    /// A deep cascade (a high false-positive rate makes one) tests right at every depth, odd and
    /// even.
    #[test]
    fn a_deep_cascade_reads_listed_on_an_odd_number_of_hits() {
        let listed = ids("listed", 300);
        let known = ids("known", 300);
        let mut deepest = 0;
        for seed in 0..60 {
            let Ok(bloom) = cascade(&listed, &known, 300, 4, seed) else {
                continue;
            };
            assert!(listed.iter().all(|id| bloom.contains(id)), "seed {seed}");
            assert!(!known.iter().any(|id| bloom.contains(id)), "seed {seed}");
            deepest = deepest.max(bloom.level_count());
        }
        assert!(deepest >= 5, "deepest {deepest}");
        // More levels than the cap: refused instead of signed with errors left in.
        let wide = ids("known", 5_000);
        assert_eq!(
            cascade(&listed, &wide, 300, 2, 1).map(|_| ()),
            Err(ReleaseError::Levels)
        );
    }

    #[test]
    fn cascade_levels_are_bound_by_the_manifest_and_the_tier() {
        let listed = ids("listed", 100);
        let known = ids("known", 20_000);
        let bloom = cascade(&listed, &known, 100, BLOCK_FP_ONE_IN, 3).unwrap();
        assert!(bloom.level_count() >= 2);
        let bytes = bloom.bloom_bytes().to_vec();
        // Any flipped byte, in level 1 or a deeper one.
        for at in [0, bytes.len() - 1] {
            let mut flipped = bytes.clone();
            flipped[at] ^= 1;
            assert_eq!(
                Bloom::new(bloom.manifest().clone(), flipped, 0),
                Err(ReleaseError::Tampered)
            );
        }
        let mut short = bytes.clone();
        short.pop();
        assert_eq!(
            Bloom::new(bloom.manifest().clone(), short, 0),
            Err(ReleaseError::BloomLength)
        );
        // A deeper level full of ones under a matching hash: over its capacity.
        let mut manifest = bloom.manifest().clone();
        let (m, _) = size(manifest.levels[0].n, manifest.fp_one_in);
        let (m1, _) = size(manifest.n, manifest.fp_one_in);
        let mut forged = bytes[..m1.div_ceil(8) as usize].to_vec();
        let full = vec![0xff; m.div_ceil(8) as usize];
        manifest.levels = vec![FilterLevel {
            n: manifest.levels[0].n,
            sha256: sha256_hex(&full),
        }];
        forged.extend_from_slice(&full);
        assert_eq!(
            Bloom::new(manifest.clone(), forged, 0),
            Err(ReleaseError::OverCapacity)
        );
        // More than MAX_LEVELS declared, or any on a label release: refused from the manifest.
        let mut many = bloom.manifest().clone();
        many.levels = vec![many.levels[0].clone(); MAX_LEVELS];
        assert_eq!(check_declared_size(&many, 0), Err(ReleaseError::Levels));
        let mut label = bloom.manifest().clone();
        label.tier = Tier::Label;
        label.fp_one_in = LABEL_FP_ONE_IN;
        assert_eq!(
            check_declared_size(&label, LABEL_TIER_MAX_BYTES),
            Err(ReleaseError::Levels)
        );
        // All levels together are under the block cap: declared sizes add up.
        let mut huge = bloom.manifest().clone();
        huge.n = 6_000_000;
        huge.levels = vec![FilterLevel {
            n: 6_000_000,
            sha256: String::new(),
        }];
        assert_eq!(check_declared_size(&huge, 0), Err(ReleaseError::Oversize));
        huge.levels.clear();
        assert!(check_declared_size(&huge, 0).is_ok());
    }

    pub(crate) fn arbitrary_manifest() -> impl Strategy<Value = ReleaseManifest> {
        (
            "[a-z-]{0,12}",
            any::<bool>(),
            any::<u64>(),
            any::<u64>(),
            prop_oneof![any::<u64>(), 0u64..5_000],
            prop_oneof![any::<u64>(), Just(1_000u64), Just(1_000_000u64), 0u64..4],
            prop_oneof![".{0,50}", Just(URL_SAFE_NO_PAD.encode([1u8; 32]))],
            "[0-9a-f]{0,64}",
            proptest::collection::vec(
                (prop_oneof![any::<u64>(), 0u64..50], "[0-9a-f]{0,64}"),
                0..4,
            ),
        )
            .prop_map(
                |(filter, block, version, expires_at, n, fp_one_in, seed, bloom_sha256, levels)| {
                    ReleaseManifest {
                        filter,
                        tier: if block { Tier::Block } else { Tier::Label },
                        version,
                        expires_at,
                        n,
                        fp_one_in,
                        seed,
                        bloom_sha256,
                        levels: levels
                            .into_iter()
                            .map(|(n, sha256)| FilterLevel { n, sha256 })
                            .collect(),
                    }
                },
            )
    }

    proptest! {
        #[test]
        fn bloom_parser_never_panics_on_arbitrary_files(
            manifest in arbitrary_manifest(),
            file in proptest::collection::vec(any::<u8>(), 0..64),
            consistent in any::<bool>(),
        ) {
            let mut manifest = manifest;
            if consistent {
                manifest.bloom_sha256 = sha256_hex(&file);
            }
            if let Ok(parsed) = Bloom::new(manifest.clone(), file.clone(), 1_000) {
                let declared: u64 = declared_levels(&manifest)
                    .map(|(n, _)| size(n, manifest.fp_one_in).0.div_ceil(8))
                    .sum();
                prop_assert_eq!(file.len() as u64, declared);
                prop_assert!(parsed.level_count() <= MAX_LEVELS);
                let _ = parsed.contains("page:x/");
            }
        }

        #[test]
        fn built_releases_hold_every_id_and_refuse_any_flipped_byte(
            ids in proptest::collection::btree_set("[a-z0-9./:]{1,30}", 0..40),
            block in any::<bool>(),
            flip in any::<prop::sample::Index>(),
        ) {
            let tier = if block { Tier::Block } else { Tier::Label };
            let bloom = build(template(tier, 50), &ids, LABEL_TIER_MAX_BYTES).unwrap();
            prop_assert!(ids.iter().all(|id| bloom.contains(id)));
            let mut bits = bloom.bloom_bytes().to_vec();
            let at = flip.index(bits.len());
            bits[at] ^= 0x80;
            prop_assert_eq!(
                Bloom::new(bloom.manifest().clone(), bits, LABEL_TIER_MAX_BYTES),
                Err(ReleaseError::Tampered)
            );
        }
    }
}
