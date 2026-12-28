//! The filters a search names to the node's high-trust peers (D0062, D0062).

use std::collections::HashSet;

use common::filters::is_filter_name;
use common::subscription::Subscription;
use common::{FilterId, MAX_REQUEST_FILTERS, Role, SearchFilters, signing};

use super::lookup::Choice;
use crate::state::Engine;
use crate::user_filters;

/// The identities of the filters a search applies: with a `choice`, its names mapped to the
/// node's filters and `user`'s sendable own filters (`user_filters::sendable`); without one, the
/// node's filters by their default role. A name that maps to neither is left out, so a filter
/// a user holds from outside the trusted network (D0060) never reaches a peer. Repeats, a filter
/// on both sides (favor wins) and names a peer would refuse are left out, and at most
/// `MAX_REQUEST_FILTERS` go, favor first.
pub fn sent_filters(engine: &Engine, choice: Option<&Choice>, user: Option<&str>) -> SearchFilters {
    let own = user.map_or_else(Vec::new, |user| user_filters::sendable(engine, user));
    let node = engine.filters.read().unwrap();
    let id = |s: &Subscription| FilterId {
        key: signing::encode_key(&s.key),
        filter: s.filter.clone(),
    };
    let (favor, disfavor) = match choice {
        None => {
            let of = |role| {
                node.iter()
                    .filter(|f| f.subscription.default_role == Some(role))
                    .map(|f| id(&f.subscription))
                    .collect()
            };
            (of(Role::Favor), of(Role::Disfavor))
        }
        Some(choice) => {
            let named = |names: &[String]| {
                names
                    .iter()
                    .filter_map(|name| {
                        let node = node.iter().find(|f| &f.name == name);
                        let s = node.map(|f| &f.subscription).or_else(|| {
                            own.iter().find(|(local, _)| local == name).map(|(_, s)| s)
                        })?;
                        Some(id(s))
                    })
                    .collect()
            };
            (named(&choice.favor), named(&choice.disfavor))
        }
    };
    let mut sent = SearchFilters { favor, disfavor };
    let mut seen = HashSet::new();
    let mut kept = 0;
    let mut keep = |id: &FilterId| {
        let keep =
            is_filter_name(&id.filter) && kept < MAX_REQUEST_FILTERS && seen.insert(id.clone());
        kept += usize::from(keep);
        keep
    };
    sent.favor.retain(&mut keep);
    sent.disfavor.retain(&mut keep);
    sent
}
