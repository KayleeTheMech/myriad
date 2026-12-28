//! Filter releases: what a maintainer signs, what an engine serves to its crawler and index, and
//! the events the dashboard shows.

use std::fmt;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bloom::{Bloom, MAX_LEVELS, size};
use crate::filters::Role;
use crate::signing;
use crate::tags::TagDirection;
use crate::wire::signed_bytes;

/// Declared false-positive rate of the block tier, as one in this many.
pub const BLOCK_FP_ONE_IN: u64 = 1_000;
/// Declared false-positive rate of the label tier (plan assertion 5).
pub const LABEL_FP_ONE_IN: u64 = 1_000_000;
/// Cap of a block-tier filter (D0003).
pub const BLOCK_TIER_MAX_BYTES: u64 = 20_000_000;
/// Default cap of a label-tier filter, `MYRIAD_LABEL_TIER_MAX_BYTES` (D0003).
pub const LABEL_TIER_MAX_BYTES: u64 = 2_000_000;

pub fn fp_one_in(tier: Tier) -> u64 {
    match tier {
        Tier::Block => BLOCK_FP_ONE_IN,
        Tier::Label => LABEL_FP_ONE_IN,
    }
}

/// `MYRIAD_LABEL_TIER_MAX_BYTES` from its value, the default when unset; errors name the variable.
pub fn label_tier_max_bytes(value: Option<&str>) -> Result<u64, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(LABEL_TIER_MAX_BYTES),
        Some(value) => match value.parse::<u64>() {
            Ok(bytes) if bytes > 0 => Ok(bytes),
            _ => Err(format!(
                "MYRIAD_LABEL_TIER_MAX_BYTES: expected a positive integer, got {value:?}"
            )),
        },
    }
}

/// Lowercase hex SHA-256, as in the manifest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Kind of a filter, by its size tier (D0003, D0050): a large block filter only keeps pages out of
/// the index; a small label filter only labels results and, per search, favors or disfavors them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Block,
    Label,
}

/// What a filter maintainer signs for each release (D0050). Integers only, so the
/// signed JSON comes out byte for byte the same after a round trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub filter: String,
    pub tier: Tier,
    /// Rises with every release; a subscriber refuses anything not above its current one.
    pub version: u64,
    /// Unix seconds; a subscriber refuses the release afterwards (freeze attack).
    pub expires_at: u64,
    /// Declared capacity of level 1: the level is sized for it, and a level with more set bits
    /// than `n` entries can set is refused.
    pub n: u64,
    /// Declared false-positive rate `p` of every level as one in `fp_one_in`: 10⁶ for the label
    /// tier, 10³ for the block tier.
    pub fp_one_in: u64,
    /// 32 random bytes of this release, unpadded base64url; seeds the filter positions.
    pub seed: String,
    /// SHA-256 of level 1, lowercase hex.
    pub bloom_sha256: String,
    /// Levels 2 and up of a block release's cascade, in order; empty for a single filter. The
    /// filter file is the levels one after another, level 1 first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<FilterLevel>,
}

/// A cascade level below the first: its entry count and the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterLevel {
    pub n: u64,
    /// Lowercase hex.
    pub sha256: String,
}

impl ReleaseManifest {
    /// The bytes the maintainer's key signs.
    pub fn signed_bytes(&self) -> Vec<u8> {
        signed_bytes("release", self)
    }
}

/// A filter's `GET .../manifest`: the manifest and the maintainer's signature over
/// [`ReleaseManifest::signed_bytes`], unpadded base64url.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedManifest {
    pub manifest: ReleaseManifest,
    pub signature: String,
}

/// The engine's `GET /filters` on the node network: its subscriptions' verified releases and the
/// user's local overrides, for the index and the crawler (D0052). The filters are at
/// `GET /filters/{filter}/bloom`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterSet {
    pub releases: Vec<SubscribedRelease>,
    pub overrides: Vec<LocalOverride>,
    /// The latest releases taken, oldest first, at most [`FILTER_EVENTS`] (D0017).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<FilterEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribedRelease {
    /// The node's ranking of a label filter's results in a search that makes no choice; the
    /// filter's kind is `manifest.tier`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_role: Option<Role>,
    pub manifest: ReleaseManifest,
    /// The name this node knows the filter by, when it differs from `manifest.filter`: a second
    /// host's filter of a name already subscribed (D0056). The files and the index, the
    /// crawler and the web use this name; tags still go to the host under its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_name: Option<String>,
    /// The key the release is signed with, unpadded base64url (D0045).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_key: Option<String>,
    /// The engine's verdict that the index stores this filter's membership as terms: one of the
    /// node's own filters or a filter its votes go to on a trusted node (D0045). An engine of an
    /// earlier build sends neither field, and the index stores no terms.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_index: bool,
}

impl SubscribedRelease {
    /// The name this node knows the filter by.
    pub fn name(&self) -> &str {
        self.local_name.as_deref().unwrap_or(&self.manifest.filter)
    }

    /// The filter's term in the index, `<holder key>/<the host's name for it>`, when the engine
    /// marked it `in_index`. A key has no `/`, so the first `/` splits the two.
    pub fn term(&self) -> Option<String> {
        let key = self.holder_key.as_deref().filter(|_| self.in_index)?;
        Some(format!("{key}/{}", self.manifest.filter))
    }
}

/// Body of the index's `PUT /own-filters` (D0045): the exact entries of every label-tier filter
/// the node's own filters service released, sent by that service after each release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnFilters {
    /// The filters service's key, unpadded base64url.
    pub key: String,
    pub filters: Vec<OwnFilter>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnFilter {
    /// The filter's name as its service names it.
    pub filter: String,
    /// The release these entries went into.
    pub version: u64,
    /// `page:` and `domain:` ids.
    pub ids: Vec<String>,
}

/// A tag of the node's user, applied at once and before any subscribed filter (D0052).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalOverride {
    pub filter: String,
    /// `page:<id>` or `domain:<id>`, as in [`Tag::id`](crate::Tag::id).
    pub id: String,
    pub direction: TagDirection,
}

/// Bound of the event lists in the crawler's `GET /status` and the engine's `GET /filters`.
pub const FILTER_EVENTS: usize = 100;

/// One entry of the event lists the maintainer dashboard shows (D0017). Memory only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterEvent {
    /// Unix seconds.
    pub at: u64,
    pub kind: FilterEventKind,
    /// The filter behind the event.
    pub filter: String,
    /// A public page URL (`page_blocked`), a domain id (`domain_culled`) or a release version
    /// (`release`).
    pub subject: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterEventKind {
    /// The crawler refused a page a block filter holds, before its fetch or its ingest.
    PageBlocked,
    /// A new block release holds a domain among the crawler's hosts, which it purged.
    DomainCulled,
    /// The engine took a new verified release of a subscribed filter.
    Release,
}

/// Why a release was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseError {
    /// Not signed by the configured maintainer key.
    Signature,
    /// Not above the subscriber's current version.
    Rollback {
        current: u64,
        offered: u64,
    },
    /// `expires_at` has passed (freeze attack).
    Expired,
    /// Over the tier's size cap.
    Oversize,
    /// More entries than the declared capacity `n`: when building, more ids; in a Bloom file, more
    /// set bits than `n` entries can set.
    OverCapacity,
    /// The Bloom file is not `ceil(m/8)` bytes for the declared `n` and `p`.
    BloomLength,
    /// More than [`MAX_LEVELS`] levels (declared, or needed by the builder), or levels on a label
    /// release.
    Levels,
    /// A level does not match its SHA-256 in the manifest.
    Tampered,
    /// The manifest names another filter than the one subscribed.
    WrongList,
    /// The release's tier is not the subscribed one: only a block release blocks, and only a
    /// label release labels and ranks.
    WrongTier,
    Malformed(&'static str),
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signature => f.write_str("bad signature"),
            Self::Rollback { current, offered } => {
                write!(f, "version {offered} is not above the current {current}")
            }
            Self::Expired => f.write_str("expired"),
            Self::Oversize => f.write_str("over the tier's size cap"),
            Self::OverCapacity => f.write_str("more entries than the declared capacity"),
            Self::BloomLength => f.write_str("bloom length does not match n and p"),
            Self::Levels => f.write_str("too many bloom levels"),
            Self::Tampered => f.write_str("file does not match its hash"),
            Self::WrongList => f.write_str("manifest names another filter"),
            Self::WrongTier => f.write_str("release is not of the subscribed tier"),
            Self::Malformed(what) => write!(f, "malformed: {what}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

/// Signature by `maintainer`, version strictly above `current`, and `expires_at` after `now`
/// (Unix seconds).
pub fn check_manifest(
    signed: &SignedManifest,
    maintainer: &VerifyingKey,
    current: Option<u64>,
    now: u64,
) -> Result<(), ReleaseError> {
    if !signing::verify_manifest(signed, maintainer) {
        return Err(ReleaseError::Signature);
    }
    let offered = signed.manifest.version;
    if let Some(current) = current.filter(|&current| offered <= current) {
        return Err(ReleaseError::Rollback { current, offered });
    }
    if signed.manifest.expires_at <= now {
        return Err(ReleaseError::Expired);
    }
    Ok(())
}

/// Every subscriber check: [`check_manifest`], then the file as in [`Bloom::new`].
pub fn verify_release(
    signed: &SignedManifest,
    maintainer: &VerifyingKey,
    current: Option<u64>,
    now: u64,
    file: Vec<u8>,
    label_cap: u64,
) -> Result<Bloom, ReleaseError> {
    check_manifest(signed, maintainer, current, now)?;
    Bloom::new(signed.manifest.clone(), file, label_cap)
}

/// Entry count and SHA-256 of each level a manifest declares, level 1 first.
pub(crate) fn declared_levels(manifest: &ReleaseManifest) -> impl Iterator<Item = (u64, &str)> {
    std::iter::once((manifest.n, manifest.bloom_sha256.as_str())).chain(
        manifest
            .levels
            .iter()
            .map(|level| (level.n, level.sha256.as_str())),
    )
}

/// The length of the Bloom file a manifest declares (all levels), refused when over its tier's
/// cap or when it has more than [`MAX_LEVELS`] levels (any on a label release); checked before
/// the file is downloaded, and the bound the download is read within.
pub fn check_declared_size(
    manifest: &ReleaseManifest,
    label_cap: u64,
) -> Result<u64, ReleaseError> {
    let (cap, most) = match manifest.tier {
        Tier::Block => (BLOCK_TIER_MAX_BYTES, MAX_LEVELS),
        Tier::Label => (label_cap, 1),
    };
    if 1 + manifest.levels.len() > most {
        return Err(ReleaseError::Levels);
    }
    let mut length = 0u64;
    for (n, _) in declared_levels(manifest) {
        let (m, _) = size(n, manifest.fp_one_in);
        length = length.saturating_add(m.div_ceil(8));
        if length > cap {
            return Err(ReleaseError::Oversize);
        }
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use proptest::prelude::*;

    use super::*;
    use crate::bloom::build;
    use crate::bloom::tests::{arbitrary_manifest, ids, template};
    use crate::index::DeleteRequest;

    #[test]
    fn declared_size_bounds_the_download_by_the_tier_cap() {
        let cap = 10_000;
        let small = template(Tier::Label, 10);
        let (m, _) = size(10, LABEL_FP_ONE_IN);
        assert_eq!(check_declared_size(&small, cap), Ok(m.div_ceil(8)));
        let mut loose = template(Tier::Label, 1_000_000);
        loose.fp_one_in = 2;
        assert_eq!(
            check_declared_size(&loose, cap),
            Err(ReleaseError::Oversize)
        );
        let huge = template(Tier::Block, u64::MAX);
        assert_eq!(check_declared_size(&huge, cap), Err(ReleaseError::Oversize));
        // A block file up to 20 MB: about 11 million entries at one in 10³.
        let (m, _) = size(11_000_000, BLOCK_FP_ONE_IN);
        assert!(m.div_ceil(8) <= BLOCK_TIER_MAX_BYTES);
        assert!(check_declared_size(&template(Tier::Block, 11_000_000), cap).is_ok());
    }

    #[test]
    fn rollback_expired_and_badly_signed_manifests_are_refused() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let mut manifest = template(Tier::Label, 10);
        manifest.version = 5;
        manifest.expires_at = 1_000;
        let bloom = build(manifest, ids("a", 3), LABEL_TIER_MAX_BYTES).unwrap();
        let signed = signing::sign_manifest(&key, bloom.manifest().clone());
        let public = key.verifying_key();
        let verify = |signed: &SignedManifest, current, now| {
            let bits = bloom.bloom_bytes().to_vec();
            verify_release(signed, &public, current, now, bits, LABEL_TIER_MAX_BYTES)
        };
        assert!(verify(&signed, None, 999).is_ok());
        assert!(verify(&signed, Some(4), 999).is_ok());
        assert_eq!(
            verify(&signed, Some(5), 999),
            Err(ReleaseError::Rollback {
                current: 5,
                offered: 5
            })
        );
        assert!(matches!(
            verify(&signed, Some(9), 999),
            Err(ReleaseError::Rollback { .. })
        ));
        assert_eq!(verify(&signed, None, 1_000), Err(ReleaseError::Expired));
        let mut tampered = signed.clone();
        tampered.manifest.expires_at = 5_000;
        assert_eq!(verify(&tampered, None, 2_000), Err(ReleaseError::Signature));
        let other = signing::sign_manifest(&SigningKey::from_bytes(&[4; 32]), signed.manifest);
        assert_eq!(verify(&other, None, 999), Err(ReleaseError::Signature));
    }

    #[test]
    fn label_tier_cap_reads_its_variable() {
        assert_eq!(label_tier_max_bytes(None), Ok(2_000_000));
        assert_eq!(label_tier_max_bytes(Some(" 5000 ")), Ok(5_000));
        for bad in ["0", "-1", "2MB"] {
            let err = label_tier_max_bytes(Some(bad)).unwrap_err();
            assert!(err.starts_with("MYRIAD_LABEL_TIER_MAX_BYTES"), "{err}");
        }
    }

    proptest! {
        #[test]
        fn manifest_parser_never_panics_and_round_trips(
            manifest in arbitrary_manifest(),
            bytes in proptest::collection::vec(any::<u8>(), 0..300),
        ) {
            let _ = serde_json::from_slice::<SignedManifest>(&bytes);
            let _ = serde_json::from_slice::<ReleaseManifest>(&bytes);
            let signed = SignedManifest { manifest, signature: "s".into() };
            let json = serde_json::to_vec(&signed).unwrap();
            let parsed: SignedManifest = serde_json::from_slice(&json).unwrap();
            prop_assert_eq!(parsed.manifest.signed_bytes(), signed.manifest.signed_bytes());
            prop_assert_eq!(parsed, signed);
        }
    }

    #[test]
    fn filter_set_wire_format() {
        let set = FilterSet {
            releases: vec![],
            overrides: vec![LocalOverride {
                filter: "useful".into(),
                id: "domain:blog.test".into(),
                direction: TagDirection::Belongs,
            }],
            events: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(&set).unwrap(),
            serde_json::json!({
                "releases": [],
                "overrides": [{ "filter": "useful", "id": "domain:blog.test", "direction": "belongs" }]
            })
        );
        assert_eq!(serde_json::to_value(Role::Disfavor).unwrap(), "disfavor");
        let delete: DeleteRequest = serde_json::from_str(r#"{"domains":["slop-a.test"]}"#).unwrap();
        assert!(delete.pages.is_empty());
    }

    #[test]
    fn a_release_without_index_fields_has_the_wire_form_from_before_and_no_term() {
        let manifest = ReleaseManifest {
            filter: "useful".into(),
            tier: Tier::Label,
            version: 1,
            expires_at: 2,
            n: 3,
            fp_one_in: 4,
            seed: String::new(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        let mut release = SubscribedRelease {
            default_role: Some(Role::Favor),
            manifest,
            local_name: Some("useful-2".into()),
            holder_key: None,
            in_index: false,
        };
        let json = serde_json::to_value(&release).unwrap();
        assert!(json.get("holder_key").is_none() && json.get("in_index").is_none());
        assert_eq!(json["default_role"], "favor");
        assert_eq!(release.term(), None);
        release.holder_key = Some("KEY".into());
        assert_eq!(release.term(), None, "not in_index");
        release.in_index = true;
        // The host's name, not the local one.
        assert_eq!(release.term().as_deref(), Some("KEY/useful"));
        let json = serde_json::to_value(&release).unwrap();
        assert_eq!(json["holder_key"], "KEY");
        assert_eq!(json["in_index"], true);
    }
}
