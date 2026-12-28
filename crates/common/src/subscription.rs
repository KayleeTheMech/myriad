//! `MYRIAD_SUBSCRIPTIONS` and the client that fetches, verifies and keeps filter releases
//! (D0052).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ed25519_dalek::VerifyingKey;

use crate::bloom::Bloom;
use crate::disk;
use crate::limits::{self, BodyError};
use crate::releases::{self, ReleaseError};
use crate::{FilterSet, LocalOverride, Role, SignedManifest, SubscribedRelease, Tier, signing};

/// Largest manifest response read.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Largest `GET /filters` answer read from the node's own engine. Its overrides dominate: at
/// most 50,000 of a 2,048-byte id plus filter name and JSON, about 110 MB; manifests and events
/// add little.
const MAX_FILTER_SET_BYTES: u64 = 128 * 1024 * 1024;
/// A poll of the engine's `GET /filters` that takes longer is given up until the next one.
const LOCAL_POLL_TIMEOUT: Duration = Duration::from_secs(60);
/// Answers in a row that must lack a held filter before the index or the crawler drops it, so
/// one answer of an engine that has not loaded the release yet does not lift a block.
pub const MISSING_ANSWERS_TO_DROP: u32 = 2;
/// D0052.
const DEFAULT_FILTER_POLL: Duration = Duration::from_secs(60);
/// How long the crawler waits for the engine's first answer before crawling without filters.
const DEFAULT_FILTER_WAIT: Duration = Duration::from_secs(60);

/// One `MYRIAD_SUBSCRIPTIONS` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// A filter's base URL, such as `http://filters-1:7005/filters/slop`, without a trailing slash.
    pub url: String,
    /// The URL's last path segment; releases must name it.
    pub filter: String,
    /// The maintainer's key, which must sign every release.
    pub key: VerifyingKey,
    /// Every release must be of this tier.
    pub tier: Tier,
    /// For a label filter, its ranking in a search that makes no choice (D0040); never set for
    /// a block filter.
    pub default_role: Option<Role>,
}

impl Subscription {
    /// Where tags for this filter go: the URL's origin plus `/tags`. A URL that does not parse
    /// (one built from a delegation, not parsed on the way) yields an address the send fails on,
    /// never a panic.
    pub fn tags_url(&self) -> String {
        match url::Url::parse(&self.url) {
            Ok(url) => format!("{}/tags", url.origin().ascii_serialization()),
            Err(_) => format!("{}/tags", self.url),
        }
    }
}

/// Comma-separated `url key use` entries; `use` is `block` for a block filter, `label` for a label
/// filter that neither favors nor disfavors by default, and `favor` or `disfavor` for a label
/// filter with that default. One filter name may come from two hosts (D0056); the same URL twice
/// is an error.
pub fn parse_subscriptions(value: &str) -> Result<Vec<Subscription>, String> {
    let mut subscriptions: Vec<Subscription> = Vec::new();
    for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let [url, key, usage] = entry.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err(format!("expected `url key use`, got {entry:?}"));
        };
        let url = url.trim_end_matches('/');
        let parsed = url::Url::parse(url).map_err(|err| format!("{url}: {err}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("{url}: only http and https"));
        }
        let filter = parsed
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|filter| !filter.is_empty())
            .ok_or_else(|| format!("{url}: no filter name in the path"))?
            .to_owned();
        let key = signing::decode_key(key).ok_or_else(|| format!("{url}: invalid key"))?;
        let (tier, default_role) = match usage {
            "block" => (Tier::Block, None),
            "label" => (Tier::Label, None),
            "favor" => (Tier::Label, Some(Role::Favor)),
            "disfavor" => (Tier::Label, Some(Role::Disfavor)),
            other => {
                return Err(format!(
                    "{url}: use must be block, label, favor or disfavor, got {other:?}"
                ));
            }
        };
        if subscriptions.iter().any(|known| known.url == url) {
            return Err(format!("{url} subscribed twice"));
        }
        subscriptions.push(Subscription {
            url: url.to_owned(),
            filter,
            key,
            tier,
            default_role,
        });
    }
    Ok(subscriptions)
}

/// A release that passed every subscriber check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRelease {
    /// The maintainer's signature over the manifest.
    pub signature: String,
    pub bloom: Bloom,
}

impl VerifiedRelease {
    pub fn signed(&self) -> SignedManifest {
        SignedManifest {
            manifest: self.bloom.manifest().clone(),
            signature: self.signature.clone(),
        }
    }

    pub fn version(&self) -> u64 {
        self.bloom.manifest().version
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// Transport errors and non-2xx answers.
    Http(String),
    /// The release was refused; a response over its size bound is [`ReleaseError::Oversize`].
    Release(ReleaseError),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(err) => write!(f, "fetch failed: {err}"),
            Self::Release(err) => write!(f, "release refused: {err}"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<ReleaseError> for FetchError {
    fn from(err: ReleaseError) -> FetchError {
        FetchError::Release(err)
    }
}

/// Fetches `{url}/manifest` and `{url}/bloom` and runs every subscriber check against `current`
/// (the version held, if any) and `now` (Unix seconds). `Ok(None)` when the offered version is
/// the one held. The Bloom file is read only up to the length its manifest declares within the tier
/// cap. Timeouts come from `http`.
pub async fn fetch(
    http: &reqwest::Client,
    subscription: &Subscription,
    current: Option<u64>,
    now: u64,
    label_cap: u64,
) -> Result<Option<VerifiedRelease>, FetchError> {
    let url = &subscription.url;
    let manifest = get_bounded(http, &format!("{url}/manifest"), MAX_MANIFEST_BYTES).await?;
    let signed: SignedManifest = serde_json::from_slice(&manifest)
        .map_err(|_| ReleaseError::Malformed("manifest is not a signed manifest"))?;
    if signed.manifest.filter != subscription.filter {
        return Err(ReleaseError::WrongList.into());
    }
    if current == Some(signed.manifest.version) {
        return Ok(None);
    }
    releases::check_manifest(&signed, &subscription.key, current, now)?;
    // After the signature, so the refusal tells only of a release the key signed.
    if signed.manifest.tier != subscription.tier {
        return Err(ReleaseError::WrongTier.into());
    }
    let bound = releases::check_declared_size(&signed.manifest, label_cap)?;
    let bits = get_bounded(http, &format!("{url}/bloom"), bound).await?;
    let bloom = Bloom::new(signed.manifest, bits, label_cap)?;
    Ok(Some(VerifiedRelease {
        signature: signed.signature,
        bloom,
    }))
}

/// The node-local copy of a subscribed release, from the engine's `GET /filters/{filter}/bloom`
/// (`engine_url` without a trailing slash). Checked against the manifest from `GET /filters`
/// without a signature, since the engine verified it.
pub async fn fetch_local(
    http: &reqwest::Client,
    engine_url: &str,
    release: &SubscribedRelease,
    label_cap: u64,
) -> Result<Bloom, FetchError> {
    let manifest = &release.manifest;
    let bound = releases::check_declared_size(manifest, label_cap)?;
    let url = format!("{engine_url}/filters/{}/bloom", release.name());
    let bits = get_bounded(http, &url, bound).await?;
    Ok(Bloom::new(manifest.clone(), bits, label_cap)?)
}

/// Where and how often the index and the crawler take the engine's filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineFilters {
    /// `MYRIAD_ENGINE_URL`, without a trailing slash.
    pub url: String,
    /// `MYRIAD_FILTER_POLL_SECS` (60).
    pub every: Duration,
    /// `MYRIAD_FILTER_WAIT_SECS` (60): how long the crawler retries its first poll before the
    /// crawls start; 0 tries once. The index does not wait.
    pub wait: Duration,
    /// `MYRIAD_LABEL_TIER_MAX_BYTES` (2 MB), the cap the engine's files are checked against.
    pub label_cap: u64,
}

/// The engine filter settings from `var` (the environment); `None` without `MYRIAD_ENGINE_URL`,
/// which means no filters. An invalid value is an error naming its variable.
pub fn engine_filters(
    var: impl Fn(&str) -> Option<String>,
) -> Result<Option<EngineFilters>, String> {
    let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());
    let seconds = |name: &str, default: Duration, zero_ok: bool| match var(name) {
        None => Ok(default),
        Some(value) => match value.trim().parse::<u64>() {
            Ok(secs) if zero_ok || secs > 0 => Ok(Duration::from_secs(secs)),
            _ => {
                let what = if zero_ok {
                    "a number"
                } else {
                    "a positive number"
                };
                Err(format!("{name} must be {what} of seconds, got {value:?}"))
            }
        },
    };
    // Read, and checked, even without an engine, so a configuration file that sets them is
    // not refused as naming unknown keys (D0090).
    let every = seconds("MYRIAD_FILTER_POLL_SECS", DEFAULT_FILTER_POLL, false)?;
    let wait = seconds("MYRIAD_FILTER_WAIT_SECS", DEFAULT_FILTER_WAIT, true)?;
    let label_cap = releases::label_tier_max_bytes(var("MYRIAD_LABEL_TIER_MAX_BYTES").as_deref())?;
    let Some(url) = var("MYRIAD_ENGINE_URL") else {
        return Ok(None);
    };
    Ok(Some(EngineFilters {
        url: url.trim().trim_end_matches('/').to_owned(),
        every,
        wait,
        label_cap,
    }))
}

/// One of the engine's filters as the index or the crawler holds it.
#[derive(Debug, Clone)]
pub struct LocalFilter {
    pub tier: Tier,
    /// As in [`SubscribedRelease::default_role`].
    pub default_role: Option<Role>,
    /// `None` while the files have never been fetched.
    pub bloom: Option<Arc<Bloom>>,
    /// Its term in the index when the engine marked it `in_index` (D0045,
    /// [`SubscribedRelease::term`](crate::SubscribedRelease::term)).
    pub term: Option<String>,
    /// Answers in a row that lacked the filter.
    missing: u32,
}

/// What one poll of the engine gave.
#[derive(Debug, Default)]
pub struct LocalPoll {
    /// The filters to hold now, by name: the answer's filters of the tiers asked for, and held ones
    /// missing from fewer than [`MISSING_ANSWERS_TO_DROP`] answers in a row.
    pub filters: HashMap<String, LocalFilter>,
    /// Releases whose files were fetched by this poll, as their manifest changed.
    pub new: Vec<Arc<Bloom>>,
    /// Filters whose files could not be fetched; each keeps the files it had, if any.
    pub failed: usize,
    pub overrides: Vec<LocalOverride>,
}

impl LocalPoll {
    /// The filters whose files are held.
    pub fn filters(&self) -> impl Iterator<Item = (&String, &Arc<Bloom>)> {
        self.filters
            .iter()
            .filter_map(|(name, filter)| Some((name, filter.bloom.as_ref()?)))
    }
}

/// Polls the engine's `GET /filters` (D0052) for the filters of `tiers`. The files of
/// a filter are fetched with [`fetch_local`] only when its manifest differs from the one `held`;
/// if that fails, the filter keeps the files it had. `Err` when the engine did not answer within
/// a minute; then `held` stays as it is.
pub async fn poll_local(
    http: &reqwest::Client,
    engine_url: &str,
    tiers: &[Tier],
    held: &HashMap<String, LocalFilter>,
    label_cap: u64,
) -> Result<LocalPoll, String> {
    let poll = async {
        let url = format!("{engine_url}/filters");
        let body = get_bounded(http, &url, MAX_FILTER_SET_BYTES)
            .await
            .map_err(|err| err.to_string())?;
        let set: FilterSet = serde_json::from_slice(&body).map_err(|err| err.to_string())?;
        let mut polled = LocalPoll {
            overrides: set.overrides,
            ..LocalPoll::default()
        };
        let asked = set
            .releases
            .iter()
            .filter(|r| tiers.contains(&r.manifest.tier));
        for release in asked {
            let filter = &release.name().to_owned();
            let had = held.get(filter).and_then(|held| held.bloom.clone());
            let bloom = match had {
                Some(bloom) if *bloom.manifest() == release.manifest => Some(bloom),
                had => match fetch_local(http, engine_url, release, label_cap).await {
                    Ok(bloom) => {
                        let bloom = Arc::new(bloom);
                        polled.new.push(Arc::clone(&bloom));
                        Some(bloom)
                    }
                    Err(err) => {
                        tracing::warn!(filter, "bloom files from the engine: {err}");
                        polled.failed += 1;
                        had
                    }
                },
            };
            let kept = LocalFilter {
                tier: release.manifest.tier,
                default_role: release.default_role,
                bloom,
                term: release.term(),
                missing: 0,
            };
            polled.filters.insert(filter.clone(), kept);
        }
        for (name, filter) in held {
            if polled.filters.contains_key(name) || filter.missing + 1 >= MISSING_ANSWERS_TO_DROP {
                continue;
            }
            tracing::warn!(
                filter = name,
                "the engine's answer lacks the filter; kept until the next"
            );
            let kept = LocalFilter {
                missing: filter.missing + 1,
                ..filter.clone()
            };
            polled.filters.insert(name.clone(), kept);
        }
        Ok(polled)
    };
    match tokio::time::timeout(LOCAL_POLL_TIMEOUT, poll).await {
        Ok(polled) => polled,
        Err(_) => Err("timed out".to_owned()),
    }
}

/// The body of a 2xx answer to `GET url`, refused as soon as it passes `max` bytes.
pub async fn get_bounded(
    http: &reqwest::Client,
    url: &str,
    max: u64,
) -> Result<Vec<u8>, FetchError> {
    let response = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| FetchError::Http(err.without_url().to_string()))?;
    limits::read_bounded(response, max)
        .await
        .map_err(|err| match err {
            BodyError::TooLarge(_) => ReleaseError::Oversize.into(),
            BodyError::Failed(text) => FetchError::Http(text),
        })
}

/// Keeps `release` in `dir` as `bloom` and `manifest.json`, each written atomically, the
/// manifest last. A crash in between leaves files that [`load`] refuses, so the release is
/// fetched again.
pub fn save(dir: &Path, release: &VerifiedRelease) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    disk::write_atomic(&dir.join("bloom"), release.bloom.bloom_bytes())?;
    let manifest = serde_json::to_vec(&release.signed()).expect("manifest serialises");
    disk::write_atomic(&dir.join("manifest.json"), &manifest)
}

/// The release [`save`] kept in `dir`, checked again against `maintainer`'s signature, `tier`
/// (the subscription may have changed since) and its own manifest; `Ok(None)` if there is none.
/// Expiry is the caller's to check.
pub fn load(
    dir: &Path,
    maintainer: &VerifyingKey,
    tier: Tier,
    label_cap: u64,
) -> Result<Option<VerifiedRelease>, String> {
    let manifest = match std::fs::read(dir.join("manifest.json")) {
        Ok(manifest) => manifest,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", dir.display())),
    };
    let read = |name: &str| {
        std::fs::read(dir.join(name)).map_err(|err| format!("{}/{name}: {err}", dir.display()))
    };
    let signed: SignedManifest = serde_json::from_slice(&manifest)
        .map_err(|err| format!("{}/manifest.json: {err}", dir.display()))?;
    if !signing::verify_manifest(&signed, maintainer) {
        return Err(format!("{}: {}", dir.display(), ReleaseError::Signature));
    }
    if signed.manifest.tier != tier {
        return Err(format!("{}: {}", dir.display(), ReleaseError::WrongTier));
    }
    let bloom = Bloom::new(signed.manifest, read("bloom")?, label_cap)
        .map_err(|err| format!("{}: {err}", dir.display()))?;
    Ok(Some(VerifiedRelease {
        signature: signed.signature,
        bloom,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, extract::State, routing::get};
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::bloom;
    use crate::releases::{LABEL_TIER_MAX_BYTES, fp_one_in, sha256_hex};
    use crate::{ReleaseManifest, Tier};

    const NOW: u64 = 1_800_000_000;

    #[derive(Clone, Default)]
    struct Served {
        manifest: Vec<u8>,
        bloom: Vec<u8>,
        /// Requests for the Bloom file so far.
        file_requests: usize,
    }

    type Shared = Arc<Mutex<Served>>;

    async fn serve() -> (String, Shared) {
        let shared = Shared::default();
        let router = Router::new()
            .route(
                "/filters/slop/manifest",
                get(|State(s): State<Shared>| async move { s.lock().unwrap().manifest.clone() }),
            )
            .route(
                "/filters/slop/bloom",
                get(|State(s): State<Shared>| async move {
                    let mut served = s.lock().unwrap();
                    served.file_requests += 1;
                    served.bloom.clone()
                }),
            )
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://{addr}"), shared)
    }

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[5; 32])
    }

    fn release(tier: Tier, version: u64, expires_at: u64, n: u64, entries: usize) -> Served {
        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier,
            version,
            expires_at,
            n,
            fp_one_in: fp_one_in(tier),
            seed: String::new(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        let ids = (0..entries).map(|i| format!("page:slop-a.test/{i}"));
        let bloom = bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap();
        served(&key(), bloom.manifest().clone(), &bloom)
    }

    fn served(key: &SigningKey, manifest: ReleaseManifest, bloom: &Bloom) -> Served {
        Served {
            manifest: serde_json::to_vec(&signing::sign_manifest(key, manifest)).unwrap(),
            bloom: bloom.bloom_bytes().to_vec(),
            file_requests: 0,
        }
    }

    fn subscription(base: &str, key: &SigningKey) -> Subscription {
        let entry = format!(
            "{base}/filters/slop {} block",
            signing::encode_key(&key.verifying_key())
        );
        parse_subscriptions(&entry).unwrap().remove(0)
    }

    #[tokio::test]
    async fn fetch_takes_a_cascade_whole_and_refuses_a_cut_one() {
        let (base, shared) = serve().await;
        let http = reqwest::Client::new();
        let sub = subscription(&base, &key());
        let listed: Vec<String> = (0..100).map(|i| format!("page:slop-a.test/{i}")).collect();
        let known: Vec<String> = (0..30_000)
            .map(|i| format!("page:known.test/{i}"))
            .collect();
        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier: Tier::Block,
            version: 4,
            expires_at: NOW + 60,
            n: 100,
            fp_one_in: fp_one_in(Tier::Block),
            seed: String::new(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        // Full at its declared capacity, 30,000 known ids make about 30 false hits for level 2.
        let bloom = bloom::build_cascade(manifest, &listed, &known, 0).unwrap();
        assert!(bloom.level_count() >= 2);
        *shared.lock().unwrap() = served(&key(), bloom.manifest().clone(), &bloom);
        let fetched = fetch(&http, &sub, None, NOW, 0).await.unwrap().unwrap();
        assert_eq!(fetched.bloom.level_count(), bloom.level_count());
        assert!(listed.iter().all(|id| fetched.bloom.contains(id)));
        assert!(!known.iter().any(|id| fetched.bloom.contains(id)));
        // The last level cut off: the length no longer matches the manifest.
        let mut cut = served(&key(), bloom.manifest().clone(), &bloom);
        cut.bloom.pop();
        *shared.lock().unwrap() = cut;
        assert_eq!(
            fetch(&http, &sub, None, NOW, 0).await,
            Err(FetchError::Release(ReleaseError::BloomLength))
        );
    }

    #[tokio::test]
    async fn fetch_accepts_a_signed_release_and_refuses_bad_ones() {
        let (base, shared) = serve().await;
        let http = reqwest::Client::new();
        let sub = subscription(&base, &key());
        let fetch = |current| {
            let (http, sub) = (http.clone(), sub.clone());
            async move { fetch(&http, &sub, current, NOW, LABEL_TIER_MAX_BYTES).await }
        };

        *shared.lock().unwrap() = release(Tier::Block, 7, NOW + 60, 100, 40);
        let fetched = fetch(None).await.unwrap().unwrap();
        assert_eq!(fetched.version(), 7);
        assert!(fetched.bloom.contains("page:slop-a.test/3"));
        assert_eq!(fetch(Some(7)).await, Ok(None), "the version held");
        assert_eq!(
            fetch(Some(8)).await,
            Err(FetchError::Release(ReleaseError::Rollback {
                current: 8,
                offered: 7
            }))
        );

        *shared.lock().unwrap() = release_expired();
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::Expired))
        );

        // Tampered: a flipped filter bit under a valid signature.
        let mut tampered = release_fresh();
        tampered.bloom[0] ^= 1;
        *shared.lock().unwrap() = tampered;
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::Tampered))
        );

        // Another key's signature.
        let other = SigningKey::from_bytes(&[6; 32]);
        let mut forged = release_fresh();
        let mut signed: SignedManifest = serde_json::from_slice(&forged.manifest).unwrap();
        signed = signing::sign_manifest(&other, signed.manifest);
        forged.manifest = serde_json::to_vec(&signed).unwrap();
        *shared.lock().unwrap() = forged;
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::Signature))
        );

        // Over capacity: every bit set under a declared n of 10, signed by the maintainer.
        let (m, _) = bloom::size(10, 1_000);
        let bits = vec![0xff; m.div_ceil(8) as usize];
        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier: Tier::Block,
            version: 9,
            expires_at: NOW + 60,
            n: 10,
            fp_one_in: 1_000,
            seed: URL_SAFE_NO_PAD.encode([0; 32]),
            bloom_sha256: sha256_hex(&bits),
            levels: Vec::new(),
        };
        *shared.lock().unwrap() = Served {
            manifest: serde_json::to_vec(&signing::sign_manifest(&key(), manifest)).unwrap(),
            bloom: bits,
            file_requests: 0,
        };
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::OverCapacity))
        );

        // A body longer than the manifest allows is cut off as oversize.
        let mut padded = release_fresh();
        padded.bloom.extend_from_slice(&[0; 4096]);
        *shared.lock().unwrap() = padded;
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::Oversize))
        );

        // A label release for a block subscription, refused from its manifest alone.
        *shared.lock().unwrap() = release(Tier::Label, 3, NOW + 60, 100, 10);
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::WrongTier))
        );
        assert_eq!(shared.lock().unwrap().file_requests, 0);
        let label_sub = Subscription {
            tier: Tier::Label,
            ..sub.clone()
        };
        assert_eq!(
            super::fetch(&http, &label_sub, None, NOW, LABEL_TIER_MAX_BYTES)
                .await
                .unwrap()
                .unwrap()
                .version(),
            3
        );

        // A label release over the configured cap, refused from its manifest alone.
        *shared.lock().unwrap() = release(Tier::Label, 3, NOW + 60, 2_000, 10);
        assert_eq!(
            super::fetch(&http, &label_sub, None, NOW, 4_000).await,
            Err(FetchError::Release(ReleaseError::Oversize))
        );
        assert_eq!(shared.lock().unwrap().file_requests, 0);
        // A signed label manifest declaring a billion entries: the filter is not downloaded.
        let mut huge: SignedManifest = serde_json::from_slice(&release_fresh().manifest).unwrap();
        huge.manifest.tier = Tier::Label;
        huge.manifest.n = 1_000_000_000;
        huge.manifest.fp_one_in = fp_one_in(Tier::Label);
        *shared.lock().unwrap() = Served {
            manifest: serde_json::to_vec(&signing::sign_manifest(&key(), huge.manifest)).unwrap(),
            ..Served::default()
        };
        assert_eq!(
            super::fetch(&http, &label_sub, None, NOW, LABEL_TIER_MAX_BYTES).await,
            Err(FetchError::Release(ReleaseError::Oversize))
        );
        assert_eq!(shared.lock().unwrap().file_requests, 0);

        // A manifest for another filter.
        let mut renamed = release_fresh();
        let mut signed: SignedManifest = serde_json::from_slice(&renamed.manifest).unwrap();
        signed.manifest.filter = "useful".into();
        renamed.manifest =
            serde_json::to_vec(&signing::sign_manifest(&key(), signed.manifest)).unwrap();
        *shared.lock().unwrap() = renamed;
        assert_eq!(
            fetch(None).await,
            Err(FetchError::Release(ReleaseError::WrongList))
        );

        // Not found.
        let missing = subscription(&format!("{base}/nothing"), &key());
        assert!(matches!(
            super::fetch(&http, &missing, None, NOW, LABEL_TIER_MAX_BYTES).await,
            Err(FetchError::Http(_))
        ));
    }

    fn release_fresh() -> Served {
        release(Tier::Block, 7, NOW + 60, 100, 40)
    }

    fn release_expired() -> Served {
        release(Tier::Block, 7, NOW, 100, 40)
    }

    #[tokio::test]
    async fn saved_release_loads_back_and_tampering_on_disk_is_refused() {
        let (base, shared) = serve().await;
        *shared.lock().unwrap() = release_fresh();
        let release = fetch(
            &reqwest::Client::new(),
            &subscription(&base, &key()),
            None,
            NOW,
            LABEL_TIER_MAX_BYTES,
        )
        .await
        .unwrap()
        .unwrap();

        let dir = std::env::temp_dir().join(format!("myriad-subscription-{}", signing::nonce()));
        let public = key().verifying_key();
        let load = |key: &VerifyingKey, tier| load(&dir, key, tier, LABEL_TIER_MAX_BYTES);
        assert_eq!(load(&public, Tier::Block), Ok(None));
        save(&dir, &release).unwrap();
        assert_eq!(load(&public, Tier::Block), Ok(Some(release.clone())));
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "no temporary files left: {names:?}");
        let other = SigningKey::from_bytes(&[6; 32]).verifying_key();
        assert!(load(&other, Tier::Block).is_err());
        // The subscription changed to a label filter since the block release was kept.
        assert!(load(&public, Tier::Label).is_err());
        let mut bits = std::fs::read(dir.join("bloom")).unwrap();
        bits[0] ^= 1;
        std::fs::write(dir.join("bloom"), bits).unwrap();
        assert!(load(&public, Tier::Block).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the engine stand-in serves on `GET /filters`; `files` false answers 404 to the files.
    #[derive(Default)]
    struct Engine {
        releases: Vec<(Option<Role>, Bloom)>,
        overrides: Vec<LocalOverride>,
        files: bool,
        file_requests: usize,
    }

    type SharedEngine = Arc<Mutex<Engine>>;

    async fn serve_engine() -> (String, SharedEngine) {
        use axum::extract::Path as UrlPath;
        let shared = SharedEngine::default();
        let set = |State(engine): State<SharedEngine>| async move {
            let engine = engine.lock().unwrap();
            axum::Json(FilterSet {
                releases: engine
                    .releases
                    .iter()
                    .map(|(default_role, bloom)| SubscribedRelease {
                        default_role: *default_role,
                        manifest: bloom.manifest().clone(),
                        local_name: None,
                        holder_key: None,
                        in_index: false,
                    })
                    .collect(),
                overrides: engine.overrides.clone(),
                events: Vec::new(),
            })
        };
        let file = |State(engine): State<SharedEngine>,
                    UrlPath((filter, kind)): UrlPath<(String, String)>| async move {
            let mut engine = engine.lock().unwrap();
            engine.file_requests += 1;
            let bloom = engine
                .releases
                .iter()
                .map(|(_, bloom)| bloom)
                .find(|bloom| bloom.manifest().filter == filter && engine.files);
            match (bloom, kind.as_str()) {
                (Some(bloom), "bloom") => Ok(bloom.bloom_bytes().to_vec()),
                _ => Err(axum::http::StatusCode::NOT_FOUND),
            }
        };
        let router = Router::new()
            .route("/filters", get(set))
            .route("/filters/{filter}/{kind}", get(file))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://{addr}"), shared)
    }

    fn local_release(filter: &str, tier: Tier, version: u64, ids: &[&str]) -> Bloom {
        let manifest = ReleaseManifest {
            filter: filter.into(),
            tier,
            version,
            expires_at: u64::MAX,
            n: 100,
            fp_one_in: fp_one_in(tier),
            seed: String::new(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap()
    }

    #[tokio::test]
    async fn poll_local_fetches_files_for_new_manifests_only_and_keeps_them_on_failure() {
        let (url, engine) = serve_engine().await;
        let http = reqwest::Client::new();
        let poll = |held: HashMap<String, LocalFilter>, tiers: &'static [Tier]| {
            let (http, url) = (http.clone(), url.clone());
            async move { poll_local(&http, &url, tiers, &held, LABEL_TIER_MAX_BYTES).await }
        };
        {
            let mut engine = engine.lock().unwrap();
            engine.files = true;
            engine.releases = vec![
                (
                    None,
                    local_release("slop", Tier::Block, 1, &["page:a.test/1"]),
                ),
                (
                    Some(Role::Favor),
                    local_release("useful", Tier::Label, 1, &["page:b.test/1"]),
                ),
            ];
            engine.overrides = vec![LocalOverride {
                filter: "useful".into(),
                id: "domain:c.test".into(),
                direction: crate::TagDirection::Belongs,
            }];
        }
        let first = poll(HashMap::new(), &[Tier::Block]).await.unwrap();
        assert_eq!(first.filters.len(), 1, "only the tiers asked for");
        assert_eq!(first.new.len(), 1);
        assert_eq!(first.failed, 0);
        assert_eq!(first.overrides.len(), 1, "overrides of every filter");
        let (name, bloom) = first.filters().next().unwrap();
        assert_eq!(name, "slop");
        assert_eq!(first.filters["slop"].tier, Tier::Block);
        assert!(bloom.contains("page:a.test/1"));
        assert_eq!(engine.lock().unwrap().file_requests, 1);

        // Unchanged manifest: no file request, nothing new.
        let same = poll(first.filters.clone(), &[Tier::Block]).await.unwrap();
        assert!(same.new.is_empty());
        assert_eq!(engine.lock().unwrap().file_requests, 1);

        // A new version whose files fail: the old files stay, the failure is counted.
        {
            let mut engine = engine.lock().unwrap();
            engine.releases[0].1 = local_release("slop", Tier::Block, 2, &["page:x.test/1"]);
            engine.files = false;
        }
        let failed = poll(same.filters, &[Tier::Block]).await.unwrap();
        assert_eq!(failed.failed, 1);
        assert!(failed.new.is_empty());
        let kept = failed.filters().next().unwrap().1;
        assert_eq!(kept.manifest().version, 1);

        // A filter never fetched is held without files, so its overrides can still apply.
        let fresh = poll(HashMap::new(), &[Tier::Label]).await.unwrap();
        assert_eq!(fresh.failed, 1);
        assert!(fresh.filters["useful"].bloom.is_none());
        assert_eq!(fresh.filters["useful"].default_role, Some(Role::Favor));
        assert_eq!(fresh.filters().count(), 0);

        // An engine that does not answer leaves the caller's filters as they are.
        let down = poll_local(
            &http,
            "http://127.0.0.1:9",
            &[Tier::Block],
            &failed.filters,
            LABEL_TIER_MAX_BYTES,
        )
        .await;
        assert!(down.is_err());
    }

    #[tokio::test]
    async fn poll_local_refuses_a_filters_answer_over_its_bound_unread() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 1024]).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{{",
                MAX_FILTER_SET_BYTES + 1
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            // Held open: the poll must not wait for the rest.
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let http = reqwest::Client::new();
        let (held, blocks) = (HashMap::new(), [Tier::Block]);
        let poll = poll_local(&http, &url, &blocks, &held, LABEL_TIER_MAX_BYTES);
        let err = tokio::time::timeout(Duration::from_secs(5), poll)
            .await
            .expect("refused before the body arrives")
            .unwrap_err();
        assert!(err.contains(&ReleaseError::Oversize.to_string()), "{err}");
    }

    #[tokio::test]
    async fn a_filter_missing_from_one_answer_is_kept_and_dropped_after_the_second() {
        let (url, engine) = serve_engine().await;
        let http = reqwest::Client::new();
        let blocks = [Tier::Block];
        let poll = |held: HashMap<String, LocalFilter>| {
            let (http, url) = (http.clone(), url.clone());
            async move { poll_local(&http, &url, &blocks, &held, LABEL_TIER_MAX_BYTES).await }
        };
        let slop = local_release("slop", Tier::Block, 1, &["page:a.test/1"]);
        {
            let mut engine = engine.lock().unwrap();
            engine.files = true;
            engine.releases = vec![(None, slop.clone())];
        }
        let held = poll(HashMap::new()).await.unwrap().filters;
        engine.lock().unwrap().releases.clear();
        let once = poll(held).await.unwrap();
        assert_eq!(once.filters().count(), 1, "kept over one answer");
        assert!(once.new.is_empty());
        // Back in the next answer: the count starts again, and no files are fetched.
        engine.lock().unwrap().releases = vec![(None, slop)];
        let back = poll(once.filters).await.unwrap();
        assert!(back.new.is_empty());
        engine.lock().unwrap().releases.clear();
        let once = poll(back.filters).await.unwrap();
        assert_eq!(once.filters.len(), 1);
        let twice = poll(once.filters).await.unwrap();
        assert!(
            twice.filters.is_empty(),
            "dropped after two answers in a row"
        );
    }

    #[test]
    fn engine_filter_variables_are_read_and_checked() {
        let read = |vars: &[(&str, &str)]| {
            let vars: HashMap<String, String> = vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            engine_filters(|name| vars.get(name).cloned())
        };
        assert_eq!(read(&[]), Ok(None));
        assert_eq!(read(&[("MYRIAD_FILTER_POLL_SECS", "5")]), Ok(None));
        assert_eq!(read(&[("MYRIAD_ENGINE_URL", " ")]), Ok(None));
        assert_eq!(
            read(&[("MYRIAD_ENGINE_URL", "http://engine-1:7003/")]),
            Ok(Some(EngineFilters {
                url: "http://engine-1:7003".into(),
                every: Duration::from_secs(60),
                wait: Duration::from_secs(60),
                label_cap: 2_000_000,
            }))
        );
        assert_eq!(
            read(&[
                ("MYRIAD_ENGINE_URL", "http://engine-1:7003"),
                ("MYRIAD_FILTER_POLL_SECS", "5"),
                ("MYRIAD_FILTER_WAIT_SECS", "0"),
                ("MYRIAD_LABEL_TIER_MAX_BYTES", "1000"),
            ]),
            Ok(Some(EngineFilters {
                url: "http://engine-1:7003".into(),
                every: Duration::from_secs(5),
                wait: Duration::ZERO,
                label_cap: 1000,
            }))
        );
        for (name, value) in [
            ("MYRIAD_FILTER_POLL_SECS", "0"),
            ("MYRIAD_FILTER_POLL_SECS", "soon"),
            ("MYRIAD_FILTER_WAIT_SECS", "-1"),
            ("MYRIAD_FILTER_WAIT_SECS", "1.5"),
            ("MYRIAD_LABEL_TIER_MAX_BYTES", "0"),
            ("MYRIAD_LABEL_TIER_MAX_BYTES", "-1"),
        ] {
            let err = read(&[("MYRIAD_ENGINE_URL", "http://e"), (name, value)]).unwrap_err();
            assert!(err.contains(name), "{err}");
        }
    }

    #[test]
    fn subscriptions_parse_entries_and_refuse_bad_ones() {
        let key = signing::encode_key(&key().verifying_key());
        let parsed = parse_subscriptions(&format!(
            " http://filters-1:7005/filters/slop {key} block,\
              http://filters-1:7005/filters/trans-friendly/ {key} favor ,"
        ))
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].filter, "slop");
        assert_eq!(
            (parsed[0].tier, parsed[0].default_role),
            (Tier::Block, None)
        );
        assert_eq!(
            (parsed[1].tier, parsed[1].default_role),
            (Tier::Label, Some(Role::Favor))
        );
        assert_eq!(
            parsed[1].url,
            "http://filters-1:7005/filters/trans-friendly"
        );
        assert_eq!(parsed[1].filter, "trans-friendly");
        assert_eq!(parsed[1].tags_url(), "http://filters-1:7005/tags");
        // A URL built from a root's delegation is not parsed on the way; it must not panic.
        let unparsed = Subscription {
            url: "http://[::1".to_owned(),
            ..parsed[1].clone()
        };
        assert_eq!(unparsed.tags_url(), "http://[::1/tags");
        assert_eq!(parse_subscriptions(""), Ok(vec![]));
        for bad in [
            format!("http://a/filters/slop {key}"),
            format!("ftp://a/filters/slop {key} block"),
            format!("http://a/ {key} block"),
            "http://a/filters/slop nokey block".to_owned(),
            format!("http://a/filters/slop {key} hide"),
            format!("http://a/filters/slop {key} informative"),
            format!("http://a/filters/slop {key} block, http://a/filters/slop/ {key} label"),
        ] {
            assert!(parse_subscriptions(&bad).is_err(), "{bad}");
        }
        let two_hosts = format!("http://a/filters/slop {key} block, http://b/x/slop {key} label");
        assert_eq!(parse_subscriptions(&two_hosts).unwrap().len(), 2);
    }
}
