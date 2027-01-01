//! The maintainer API on 29176 (D0056, D0054, D0013). Tagger keys arrive here only to be
//! turned into `tagger_ref`s; they are not stored.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use common::{Tier, signing};

use crate::config::valid_filter_name;
use crate::state::{Filters, filter_info, open_filter};
use crate::store::{self, FilterState, Listing, TaggerRef};
use crate::{release, rules, tags};

/// Refusals of this port carry a plain-text reason (`docs/protocol.md` 4.3).
pub(crate) const NO_SUCH_FILTER: (StatusCode, &str) = (StatusCode::NOT_FOUND, "no such filter");
/// A failed write; the error is logged, the caller learns no more.
pub(crate) const FAILED: (StatusCode, &str) = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "the filters service failed",
);

/// SHA-256 of the maintainer token in `path` (one line, surrounding whitespace ignored, at least
/// 32 characters). A missing file is created with 32 random bytes, unpadded base64url, mode 0600,
/// and synced to disk.
pub fn load_or_create_token(path: &std::path::Path) -> Result<[u8; 32], String> {
    let token = match std::fs::read_to_string(path) {
        Ok(text) => {
            let token = text.trim().to_owned();
            if token.chars().count() < 32 {
                return Err(format!(
                    "{}: the token needs at least 32 characters",
                    path.display()
                ));
            }
            token
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|err| format!("random token: {err}"))?;
            let token = URL_SAFE_NO_PAD.encode(bytes);
            signing::create_private(path, &token)?;
            tracing::info!("created {}", path.display());
            token
        }
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    Ok(Sha256::digest(token.as_bytes()).into())
}

/// Whether the request carries `Authorization: Bearer <token>` for the token with digest
/// `expected`. Digests are compared with a fold over every byte, so the time taken says nothing
/// about the token.
pub(crate) fn bears(headers: &HeaderMap, expected: &[u8; 32]) -> bool {
    let presented = headers
        .get(header::AUTHORIZATION)
        .map(|value| value.as_bytes())
        // The scheme name is case-insensitive (RFC 9110).
        .filter(|value| value.len() > 7 && value[..7].eq_ignore_ascii_case(b"bearer "))
        .map(|value| Sha256::digest(value[7..].trim_ascii()));
    presented.is_some_and(|digest| {
        digest
            .iter()
            .zip(expected)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
    })
}

/// Answers 401 unless the request carries the maintainer token.
pub async fn authorize(
    State(filters): State<Arc<Filters>>,
    request: Request,
    next: Next,
) -> Response {
    if !bears(request.headers(), &filters.maintainer_token) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "the maintainer token is missing or wrong",
        )
            .into_response();
    }
    next.run(request).await
}

fn persisted(filters: &Filters, status: StatusCode) -> Response {
    match filters.persist() {
        Ok(()) => status.into_response(),
        Err(err) => {
            tracing::error!("vote store write failed: {err}");
            FAILED.into_response()
        }
    }
}

/// The tagger's ref in every filter, by filter name.
fn refs(filters: &Filters, tagger_key: &str) -> Option<Vec<(String, TaggerRef)>> {
    let key = signing::decode_key(tagger_key)?;
    Some(
        filters
            .secrets
            .read()
            .unwrap()
            .iter()
            .map(|(filter, secret)| (filter.clone(), tags::tagger_ref(secret, key.as_bytes())))
            .collect(),
    )
}

#[derive(Deserialize)]
pub struct Reference {
    ids: Vec<String>,
}

/// `PUT /filters/{filter}/reference`: replaces a label filter's reference set.
pub async fn put_reference(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
    Json(body): Json<Reference>,
) -> Response {
    if !body.ids.iter().all(|id| tags::valid_id(id)) {
        return (StatusCode::BAD_REQUEST, "ids are page:<id> or domain:<id>").into_response();
    }
    {
        let mut state = filters.state.lock().unwrap();
        let Some(filter) = state.iter_mut().find(|filter| filter.name == name) else {
            return NO_SUCH_FILTER.into_response();
        };
        if filter.tier != Tier::Label {
            return (
                StatusCode::BAD_REQUEST,
                "only label filters have a reference set",
            )
                .into_response();
        }
        filter.reference = Some(body.ids.into_iter().collect());
        filter.dirty = true;
    }
    persisted(&filters, StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Trust {
    Normal,
    High,
}

#[derive(Deserialize)]
pub struct TaggerTrust {
    tagger_key: String,
    trust: Trust,
}

/// `PUT /taggers`: sets a tagger's trust level in every filter.
pub async fn put_tagger(
    State(filters): State<Arc<Filters>>,
    Json(body): Json<TaggerTrust>,
) -> Response {
    let Some(refs) = refs(&filters, &body.tagger_key) else {
        return (StatusCode::BAD_REQUEST, "invalid tagger key").into_response();
    };
    {
        let mut state = filters.state.lock().unwrap();
        for (name, tagger_ref) in refs {
            let filter = state
                .iter_mut()
                .find(|filter| filter.name == name)
                .expect("secrets and state hold the same filters");
            match body.trust {
                Trust::High => filter.high.insert(tagger_ref),
                Trust::Normal => filter.high.remove(&tagger_ref),
            };
            filter.dirty = true;
        }
    }
    persisted(&filters, StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Ban {
    tagger_key: String,
}

/// `POST /bans`: refuses the tagger's future votes in every filter and drops its pending ones.
/// Votes already in signed verdicts cannot be told apart; re-opening covers those.
pub async fn ban(State(filters): State<Arc<Filters>>, Json(body): Json<Ban>) -> Response {
    let Some(refs) = refs(&filters, &body.tagger_key) else {
        return (StatusCode::BAD_REQUEST, "invalid tagger key").into_response();
    };
    {
        let mut state = filters.state.lock().unwrap();
        for (name, tagger_ref) in refs {
            let filter = state
                .iter_mut()
                .find(|filter| filter.name == name)
                .expect("secrets and state hold the same filters");
            filter.banned.insert(tagger_ref);
            filter.drop_votes_of(&tagger_ref);
        }
    }
    persisted(&filters, StatusCode::NO_CONTENT)
}

/// `GET /review`.
pub async fn review(State(filters): State<Arc<Filters>>) -> Json<Vec<rules::ReviewEntry>> {
    let day = filters.today();
    let crawled = filters.crawled();
    let state = filters.state.lock().unwrap();
    Json(rules::review(
        &state,
        &filters.config,
        crawled.as_ref(),
        day,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewItem {
    filter: String,
    id: String,
}

/// The reasons `item` is in the review queue now.
fn queued(
    filters: &Filters,
    state: &[FilterState],
    crawled: Option<&HashSet<String>>,
    item: &ReviewItem,
) -> Vec<&'static str> {
    rules::review(state, &filters.config, crawled, filters.today())
        .into_iter()
        .filter(|entry| entry.filter == item.filter && entry.id == item.id)
        .map(|entry| entry.reason)
        .collect()
}

fn not_queued() -> Response {
    (StatusCode::NOT_FOUND, "not in the review queue").into_response()
}

/// Review reasons of a cull the maintainer can accept or dismiss.
const HELD_CULLS: [&str; 2] = ["cull_vetoed", "cull_unconfirmed"];

/// `POST /review/dismiss`: takes the entry out of the review queue. A held-back tally is
/// dropped with its vote and authorship records, an id's reports are cleared, and a held cull
/// (or an accepted one) stays uncut and out of the queue until the cull rule fires anew.
pub async fn dismiss(
    State(filters): State<Arc<Filters>>,
    Json(body): Json<ReviewItem>,
) -> Response {
    {
        let crawled = filters.crawled();
        let mut state = filters.state.lock().unwrap();
        let Some(index) = state.iter().position(|filter| filter.name == body.filter) else {
            return NO_SUCH_FILTER.into_response();
        };
        let reasons = queued(&filters, &state, crawled.as_ref(), &body);
        let filter = &mut state[index];
        let accepted_cull = filter.culls.accepted.contains(&body.id);
        if reasons.is_empty() && !accepted_cull {
            return not_queued();
        }
        if accepted_cull || reasons.iter().any(|reason| HELD_CULLS.contains(reason)) {
            filter.culls.accepted.remove(&body.id);
            filter.culls.dismissed.insert(body.id.clone());
        }
        if reasons.contains(&"reports") {
            filter.clear_report(&body.id);
        }
        if reasons.contains(&"needs_high_trust") || reasons.contains(&"contests_reference") {
            filter.pending.remove(&body.id);
        }
        filter.dirty = true;
    }
    persisted(&filters, StatusCode::NO_CONTENT)
}

/// `POST /review/accept`: signs a tally held back for `needs_high_trust` as a verdict, as if it
/// had a high-trust vote in its direction, or culls a held domain despite the veto or the missing
/// sample until the cull rule stops holding. A contested reference entry changes only through its reference
/// set, and reports form no verdict: both answer 409.
pub async fn accept(State(filters): State<Arc<Filters>>, Json(body): Json<ReviewItem>) -> Response {
    {
        let crawled = filters.crawled();
        let mut state = filters.state.lock().unwrap();
        let Some(index) = state.iter().position(|filter| filter.name == body.filter) else {
            return NO_SUCH_FILTER.into_response();
        };
        let reasons = queued(&filters, &state, crawled.as_ref(), &body);
        let direction = rules::majority(&state[index], &body.id, &filters.config);
        let filter = &mut state[index];
        if reasons.iter().any(|reason| HELD_CULLS.contains(reason)) {
            filter.culls.dismissed.remove(&body.id);
            filter.culls.accepted.insert(body.id.clone());
            filter.dirty = true;
        } else if let (true, Some(direction)) = (reasons.contains(&"needs_high_trust"), direction) {
            rules::sign(filter, &body.id, direction, true, filters.today());
        } else if reasons.is_empty() {
            return not_queued();
        } else {
            let message = "a contested reference entry changes through its reference set; \
                           reports form no verdict";
            return (StatusCode::CONFLICT, message).into_response();
        }
    }
    persisted(&filters, StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct Entry {
    id: String,
    source: &'static str,
}

/// `GET /filters/{filter}/entries`: what the next release holds, pending tallies signed as the
/// next build would sign them.
pub async fn entries(State(filters): State<Arc<Filters>>, Path(name): Path<String>) -> Response {
    let day = filters.today();
    let crawled = filters.crawled();
    let mut next = filters.state.lock().unwrap().clone();
    rules::sign_verdicts(&mut next, &filters.config, crawled.as_ref(), day);
    let culled = rules::culls(&next, &filters.config).culled;
    match rules::entries(&next, &name, &culled) {
        Some(entries) => Json(
            entries
                .into_iter()
                .map(|(id, source)| Entry { id, source })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        None => NO_SUCH_FILTER.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reopen {
    filter: Option<String>,
    id: Option<String>,
    from_day: Option<u32>,
    to_day: Option<u32>,
    /// Domain ids, with or without `domain:`.
    domains: Option<Vec<String>>,
    issuer: Option<String>,
}

/// `POST /reopen`: deletes the matching verdicts with their counts, days and issuers, so their
/// ids leave the next release and need new verdicts. Filters combine; one of an id, a period
/// bound or an issuer is required. A verdict matches a period when one of its signing days
/// falls in it. Reference entries have no verdict and are never re-opened.
pub async fn reopen(State(filters): State<Arc<Filters>>, Json(body): Json<Reopen>) -> Response {
    if body.id.is_none()
        && body.from_day.is_none()
        && body.to_day.is_none()
        && body.issuer.is_none()
    {
        return (StatusCode::BAD_REQUEST, "name an id, a period or an issuer").into_response();
    }
    let (from, to) = (body.from_day.unwrap_or(0), body.to_day.unwrap_or(u32::MAX));
    if from > to {
        return (StatusCode::BAD_REQUEST, "from_day after to_day").into_response();
    }
    let period = body.from_day.is_some() || body.to_day.is_some();
    let issuer = match &body.issuer {
        Some(key) => match signing::decode_key(key) {
            Some(key) => Some(signing::encode_key(&key)),
            None => return (StatusCode::BAD_REQUEST, "invalid issuer key").into_response(),
        },
        None => None,
    };
    let domains: Option<BTreeSet<String>> = body.domains.map(|domains| {
        domains
            .iter()
            .map(|domain| format!("domain:{}", domain.trim_start_matches("domain:")))
            .collect()
    });
    let mut reopened = 0;
    {
        let mut state = filters.state.lock().unwrap();
        if let Some(name) = &body.filter
            && !state.iter().any(|filter| &filter.name == name)
        {
            return NO_SUCH_FILTER.into_response();
        }
        for filter in state.iter_mut() {
            if body
                .filter
                .as_ref()
                .is_some_and(|name| name != &filter.name)
            {
                continue;
            }
            let before = filter.verdicts.len();
            filter.verdicts.retain(|id, verdict| {
                let matches = body.id.as_ref().is_none_or(|wanted| wanted == id)
                    && (!period || verdict.days.range(from..=to).next().is_some())
                    && domains.as_ref().is_none_or(|domains| {
                        common::domain_of(id).is_some_and(|d| domains.contains(&d))
                    })
                    && issuer
                        .as_ref()
                        .is_none_or(|issuer| verdict.issuers.contains(issuer));
                !matches
            });
            if filter.verdicts.len() != before {
                reopened += before - filter.verdicts.len();
                filter.dirty = true;
            }
        }
    }
    match filters.persist() {
        Ok(()) => Json(serde_json::json!({ "reopened": reopened })).into_response(),
        Err(err) => {
            tracing::error!("vote store write failed: {err}");
            FAILED.into_response()
        }
    }
}

/// `POST /release`: builds and signs every filter now, as the timer does.
pub async fn release(State(filters): State<Arc<Filters>>) -> Response {
    match release::run_blocking(&filters).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

/// One hosted filter in `GET /filters/all`.
#[derive(Serialize)]
pub struct Hosted {
    #[serde(flatten)]
    info: common::FilterInfo,
    /// `active` or `retired`.
    state: &'static str,
    /// Of the release last built; absent before the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u64>,
    /// Entries of `GET /review` for the filter.
    pending_review: usize,
}

/// `GET /filters/all`: every hosted filter, retired and block filters included, in the register's
/// order, with its state, release version and review entries, for the dashboard (2.14).
pub async fn all_filters(State(filters): State<Arc<Filters>>) -> Json<Vec<Hosted>> {
    let crawled = filters.crawled();
    let published = filters.published.read().unwrap().clone();
    let state = filters.state.lock().unwrap();
    let review = rules::review(&state, &filters.config, crawled.as_ref(), filters.today());
    Json(
        state
            .iter()
            .map(|filter| Hosted {
                info: filter_info(&filter.listing),
                state: if filter.listing.retired {
                    "retired"
                } else {
                    "active"
                },
                version: published.get(&filter.name).map(|release| release.version),
                pending_review: review
                    .iter()
                    .filter(|entry| entry.filter == filter.name)
                    .count(),
            })
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFilter {
    name: String,
    #[serde(rename = "use")]
    usage: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    tone: String,
    #[serde(default)]
    criteria: Option<String>,
}

/// Longest name of a filter created on the dashboard.
const MAX_NAME_CHARS: usize = 32;

/// A filter's describing fields as stored: trimmed, empty ones absent.
struct Meta {
    title: Option<String>,
    description: Option<String>,
    criteria: Option<String>,
    tone: Option<String>,
}

impl Meta {
    /// The fields within their bounds and the tone one of `common::TONES` (or empty, unless
    /// `tone_required`); `Err` is the reason for a 400.
    fn checked(
        title: &str,
        description: &str,
        criteria: Option<&str>,
        tone: &str,
        tone_required: bool,
    ) -> Result<Meta, String> {
        let tone = tone.trim();
        if !common::TONES.contains(&tone) && (tone_required || !tone.is_empty()) {
            return Err(format!("tone must be one of {}", common::TONES.join(", ")));
        }
        let text = |value: &str| Some(value.trim().to_owned()).filter(|value| !value.is_empty());
        let meta = Meta {
            title: text(title),
            description: text(description),
            criteria: criteria.and_then(text),
            tone: text(tone),
        };
        let chars = |value: &Option<String>| value.as_deref().map_or(0, |v| v.chars().count());
        if chars(&meta.title) > common::FILTER_TITLE_CHARS {
            return Err(format!(
                "title over {} characters",
                common::FILTER_TITLE_CHARS
            ));
        }
        if chars(&meta.description).max(chars(&meta.criteria)) > common::FILTER_TEXT_CHARS {
            return Err(format!(
                "description or criteria over {} characters",
                common::FILTER_TEXT_CHARS
            ));
        }
        Ok(meta)
    }
}

/// `POST /filters`: a new label filter (D0058), active at once; it gets its first release
/// with the next build. Block filters are configuration (400); a name in use, retired or not, is
/// 409. Empty title, description and criteria are left out.
pub async fn create_filter(
    State(filters): State<Arc<Filters>>,
    Json(body): Json<NewFilter>,
) -> Response {
    let refuse = |status: StatusCode, reason: String| (status, reason).into_response();
    let name = body.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || !valid_filter_name(&name) {
        let reason = format!(
            "a filter name is 1 to {MAX_NAME_CHARS} lowercase letters, digits and hyphens, not \
             ending in -reference"
        );
        return refuse(StatusCode::BAD_REQUEST, reason);
    }
    if body.usage != "label" {
        let reason = "only label filters are created here; block filters are configuration";
        return refuse(StatusCode::BAD_REQUEST, reason.into());
    }
    let meta = match Meta::checked(
        &body.title,
        &body.description,
        body.criteria.as_deref(),
        &body.tone,
        true,
    ) {
        Ok(meta) => meta,
        Err(reason) => return refuse(StatusCode::BAD_REQUEST, reason),
    };
    let listing = Listing {
        name: name.clone(),
        tier: Tier::Label,
        retired: false,
        title: meta.title,
        description: meta.description,
        criteria: meta.criteria,
        tone: meta.tone,
        version_floor: 0,
    };
    {
        let mut state = filters.state.lock().unwrap();
        if state.iter().any(|filter| filter.name == name) {
            let reason = format!("{name} is in use; a retired filter is reopened, not created");
            return refuse(StatusCode::CONFLICT, reason);
        }
        let opened = open_filter(&filters.config.data_dir, listing);
        let (secret, filter) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                tracing::error!("new filter not created: {err}");
                return FAILED.into_response();
            }
        };
        state.push(filter);
        if let Err(err) = store::save_register(&filters.config.data_dir, &state) {
            tracing::error!("filter register write failed: {err}");
            state.pop();
            return FAILED.into_response();
        }
        filters
            .secrets
            .write()
            .unwrap()
            .insert(name.clone(), secret);
    }
    filters.filters_changed();
    tracing::info!("label filter {name} created");
    StatusCode::CREATED.into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterMeta {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    criteria: String,
    #[serde(default)]
    tone: String,
}

/// `PUT /filters/{filter}/meta`: replaces a filter's title, description, criteria and tone (answer
/// 1.5: the maintainer edits them). Any hosted filter, block and retired ones too, since these
/// fields describe a filter and change nothing it does. Empty fields are left out; 204, 404 for
/// an unknown filter, 400 as for a new filter. The signed `GET /filters` is signed anew.
pub async fn put_meta(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
    Json(body): Json<FilterMeta>,
) -> Response {
    let meta = match Meta::checked(
        &body.title,
        &body.description,
        Some(&body.criteria),
        &body.tone,
        false,
    ) {
        Ok(meta) => meta,
        Err(reason) => return (StatusCode::BAD_REQUEST, reason).into_response(),
    };
    {
        let mut state = filters.state.lock().unwrap();
        let Some(at) = state.iter().position(|filter| filter.name == name) else {
            return NO_SUCH_FILTER.into_response();
        };
        let listing = &mut state[at].listing;
        let before = (
            listing.title.clone(),
            listing.description.clone(),
            listing.criteria.clone(),
            listing.tone.clone(),
        );
        listing.title = meta.title;
        listing.description = meta.description;
        listing.criteria = meta.criteria;
        listing.tone = meta.tone;
        if let Err(err) = store::save_register(&filters.config.data_dir, &state) {
            tracing::error!("filter register write failed: {err}");
            let listing = &mut state[at].listing;
            (
                listing.title,
                listing.description,
                listing.criteria,
                listing.tone,
            ) = before;
            return FAILED.into_response();
        }
    }
    filters.filters_changed();
    tracing::info!("filter {name}: description changed");
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /filters/{filter}/retire` and `POST /filters/{filter}/reopen`: a retired filter builds
/// no release and takes no tags, its last release is served until it expires, and its entries and
/// votes stay (D0058). Idempotent; 404 for an unknown filter, 400 for a block filter.
pub async fn retire_filter(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
) -> Response {
    set_retired(&filters, &name, true)
}

pub async fn reopen_filter(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
) -> Response {
    set_retired(&filters, &name, false)
}

fn set_retired(filters: &Filters, name: &str, retired: bool) -> Response {
    {
        let mut state = filters.state.lock().unwrap();
        let Some(filter) = state.iter_mut().find(|filter| filter.name == name) else {
            return NO_SUCH_FILTER.into_response();
        };
        if filter.tier == Tier::Block {
            let reason = "block filters are configuration, not retired or reopened here";
            return (StatusCode::BAD_REQUEST, reason).into_response();
        }
        if filter.listing.retired == retired {
            return StatusCode::NO_CONTENT.into_response();
        }
        filter.listing.retired = retired;
        if let Err(err) = store::save_register(&filters.config.data_dir, &state) {
            tracing::error!("filter register write failed: {err}");
            if let Some(filter) = state.iter_mut().find(|filter| filter.name == name) {
                filter.listing.retired = !retired;
            }
            return FAILED.into_response();
        }
    }
    filters.filters_changed();
    let done = if retired { "retired" } else { "reopened" };
    tracing::info!("label filter {name} {done}");
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests;
