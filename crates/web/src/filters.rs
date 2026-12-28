//! The filters page (D0087): every filter the node subscribes to with its current release.

use askama::Template;
use axum::{Extension, extract::State, http::StatusCode, response::Response};

use common::{FilterSet, Role, SubscribedRelease, Tier};

use crate::{
    csrf,
    filter_info::{FilterInfo, badge_class, bounded, filter_text, fingerprint},
    format::{ago, compact, span},
    render::render,
    state::{AppState, unix_now},
    stats::{StatTile, open_tiles},
    subscribe::{self, Subscription},
};

struct FilterRelease {
    /// Versions are Unix seconds (`crates/filters/src/release.rs`), so a release has an age.
    released: String,
    expires: String,
    capacity: String,
}

/// One filter on the filters page. Title and description are the host's; until the host
/// publishes them the name stands in.
struct FilterRow {
    name: String,
    title: String,
    description: String,
    /// What belongs on the filter and what does not, as the host states it.
    criteria: Option<String>,
    usage: &'static str,
    /// The host's origin as users of other nodes reach it.
    maintainer: String,
    /// The host key's fingerprint and the full key.
    host: Option<(String, String)>,
    /// A block filter (D0058): configuration, never created or retired on a dashboard.
    block: bool,
    /// The filter's URL, host key and locator, where the engine names the key.
    locator: Option<(String, String, String)>,
    /// The session user's own subscription of it: the URL to unsubscribe.
    own: Option<String>,
    /// Why the session user's own filter does nothing now.
    paused: Option<String>,
    /// The session user's filter from outside the node's trusted network: their count and the cap.
    outside: Option<(usize, usize)>,
    tone_class: &'static str,
    release: Option<FilterRelease>,
}

#[derive(Template)]
#[template(path = "filters/filters.html")]
struct FiltersPage {
    filters: Vec<FilterRow>,
    stats: Vec<StatTile>,
    /// For the unsubscribe forms.
    token: String,
    // The search form of `base.html`, as on the front page.
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
}

/// `GET /filters`: every filter the engine subscribes to, with its current release.
pub(crate) async fn filters_page(
    State(state): State<AppState>,
    Extension(visitor): Extension<csrf::Visitor>,
) -> Response {
    let (filters, set, mut stats, defaults, subscriptions) = tokio::join!(
        state.filters(),
        state.engine_get::<FilterSet>("filters"),
        state.stats(),
        state.switch_defaults(),
        subscribe::subscriptions(&state),
    );
    open_tiles(&mut stats, "/filters");
    let releases = set.map(|set| set.releases).unwrap_or_default();
    let now = unix_now();
    let filters = filters
        .unwrap_or_default()
        .into_iter()
        .map(|filter| filter_row(filter, &releases, &subscriptions, now))
        .collect();
    render(
        StatusCode::OK,
        &FiltersPage {
            filters,
            stats,
            token: subscribe::token(&state, &visitor),
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
        },
    )
}

fn filter_row(
    filter: FilterInfo,
    releases: &[SubscribedRelease],
    subscriptions: &[Subscription],
    now: u64,
) -> FilterRow {
    let host_key = filter.host_key.as_deref().filter(|key| !key.is_empty());
    FilterRow {
        tone_class: badge_class(filter.tone()),
        title: filter.title(),
        criteria: filter
            .criteria
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| bounded(text, common::FILTER_TEXT_CHARS)),
        host: host_key.map(|key| (fingerprint(key), key.to_owned())),
        block: filter.tier == Tier::Block,
        locator: host_key.map(|key| locator_of(&filter, key)),
        own: subscriptions
            .iter()
            .find(|own| own.filter == filter.name)
            .map(|own| own.url.clone()),
        paused: filter.paused.as_deref().map(|text| bounded(text, 400)),
        outside: filter.outside.as_ref().map(|o| (o.used, o.cap)),
        usage: usage_text(filter.tier, filter.default_role),
        description: description_of(&filter),
        release: release_of(&filter, releases, now),
        maintainer: filter.public_host(),
        name: filter.name,
    }
}

/// The host's text where it published one, else the node's preset.
fn description_of(filter: &FilterInfo) -> String {
    match filter.description.as_deref().map(str::trim) {
        Some(text) if !text.is_empty() => bounded(text, common::FILTER_TEXT_CHARS),
        _ => filter_text(&filter.name).map_or(
            "The host has not published a description yet.".to_owned(),
            |(_, description, _)| description.to_owned(),
        ),
    }
}

fn release_of(
    filter: &FilterInfo,
    releases: &[SubscribedRelease],
    now: u64,
) -> Option<FilterRelease> {
    releases
        .iter()
        .find(|release| release.manifest.filter == filter.name)
        .map(|release| FilterRelease {
            released: ago(now, release.manifest.version),
            expires: if release.manifest.expires_at > now {
                format!("in {}", span(release.manifest.expires_at - now))
            } else {
                "expired".to_owned()
            },
            capacity: compact(release.manifest.n),
        })
}

/// The filter's URL, host key and locator.
fn locator_of(filter: &FilterInfo, key: &str) -> (String, String, String) {
    (
        filter.url(),
        key.to_owned(),
        subscribe::locator(&filter.url(), key),
    )
}

/// What the filter does on this node: a label filter labels, and each search may favor or
/// disfavor it; the default is what a search without a choice does.
fn usage_text(tier: Tier, default_role: Option<Role>) -> &'static str {
    match (tier, default_role) {
        (Tier::Block, _) => "blocks pages from the index",
        (Tier::Label, None) => "labels results",
        (Tier::Label, Some(Role::Favor)) => "labels results, favored by default",
        (Tier::Label, Some(Role::Disfavor)) => "labels results, disfavored by default",
    }
}
