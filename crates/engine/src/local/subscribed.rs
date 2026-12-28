//! `GET /filters/subscribed`: the subscribed filters with their hosts' descriptions.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::subscription::Subscription;
use common::{Role, Tier, signing};

use super::bad_request;
use crate::state::Engine;
use crate::{metadata, user_filters, users};

#[derive(Serialize)]
pub struct SubscribedFilter {
    /// The name this node knows the filter by: in tags, overrides, `/filters` and the
    /// per-search choice.
    filter: String,
    /// The host's own name for it, which a signed tag names (D0056); differs from `filter`
    /// only for a second host's filter of a name already subscribed.
    host_filter: String,
    /// `block` or `label`; a search may favor or disfavor any label filter that is not paused
    /// (D0040).
    #[serde(rename = "use")]
    tier: Tier,
    maintainer: String,
    /// The filter's URL as users of other nodes subscribe to it: this node's own filters at
    /// `MYRIAD_PUBLIC_FILTERS_URL` where one is set, not the internal address `maintainer` names.
    url: String,
    /// The key the filter's releases and index are signed with; with the name it identifies the
    /// filter (D0056).
    host_key: String,
    /// The host's metadata, from its verified index; absent while there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tone: Option<String>,
    /// What a search without a choice does with a label filter: `favor` or `disfavor`; absent
    /// for neither.
    #[serde(skip_serializing_if = "Option::is_none")]
    default_role: Option<Role>,
    /// `config` for `MYRIAD_SUBSCRIPTIONS`, `host` for a label followed from its host's index.
    source: &'static str,
    /// Why a user's own filter is neither fetched nor applied now; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    paused: Option<&'static str>,
    /// For a user's filter subscribed from outside the trusted network: their count and the cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    outside: Option<user_filters::Outside>,
}

#[derive(Deserialize)]
pub struct SubscribedQuery {
    /// The logged-in user, whose own filters follow the node's (D0078, D0059).
    user: Option<String>,
}

/// `GET /filters/subscribed`: the subscribed filters, configured ones in configuration order,
/// then those followed from their hosts, described by their hosts where known.
pub async fn subscribed(
    State(engine): State<Arc<Engine>>,
    Query(query): Query<SubscribedQuery>,
) -> Response {
    let user = query.user.as_deref();
    if let Some(user) = user
        && !users::exists(&engine, user).unwrap_or(false)
    {
        return bad_request("user: not a user of this node");
    }
    let own: Vec<user_filters::Listed> = user
        .map(|user| user_filters::of(&engine, user))
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.own)
        .collect();
    let counted = user.map(|user| user_filters::outside_count(&engine, user));
    let node = engine.filters.read().unwrap();
    let held = engine.user_filters.read().unwrap();
    let mine = held.iter().filter_map(|f| {
        let own = own.iter().find(|own| own.subscription.filter == f.name)?;
        Some((f, own.paused, own.outside))
    });
    let entries = node
        .iter()
        .map(|f| (f, false, None, false))
        .chain(mine.map(|(f, paused, outside)| (f, true, paused, outside)));
    let described: Vec<SubscribedFilter> = entries
        .map(|(f, users, paused, is_outside)| {
            let s = &f.subscription;
            let described = metadata::described(&engine, f);
            let source = match (users, f.from_host) {
                (true, _) => "user",
                (false, true) => "host",
                (false, false) => "config",
            };
            SubscribedFilter {
                filter: f.name.clone(),
                host_filter: s.filter.clone(),
                tier: s.tier,
                maintainer: maintainer(s),
                url: user_filters::at_public_address(&engine, &s.url),
                host_key: signing::encode_key(&s.key),
                title: described.title,
                description: described.description,
                criteria: described.criteria,
                tone: described.tone,
                paused,
                outside: counted
                    .as_ref()
                    .filter(|_| is_outside)
                    .map(|c| user_filters::Outside {
                        used: c.used,
                        cap: c.cap,
                    }),
                // A user's own filters have none: they apply when chosen, never by default.
                default_role: s.default_role,
                source,
            }
        })
        .collect();
    Json(described).into_response()
}

/// Where a filter's tags go, and whom the consent page names: the subscription URL's origin.
pub fn maintainer(subscription: &Subscription) -> String {
    let tags = subscription.tags_url();
    tags.strip_suffix("/tags").unwrap_or(&tags).to_owned()
}
