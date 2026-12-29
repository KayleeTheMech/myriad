//! A search's `role-<filter>` fields: which filters it favors or disfavors (D0059).

use std::borrow::Cow;

use crate::filter_info::{FilterInfo, badge_class, bounded};

/// One `role-<filter>` field of a search: the filter's name and `favor`, `disfavor` or `none`.
pub(crate) type Role = (String, &'static str);

/// A label filter in the search form's "Ranking" radios.
pub(crate) struct RoleChoice {
    pub(crate) name: String,
    pub(crate) title: String,
    pub(crate) tone_class: &'static str,
    /// The radio checked: the request's choice, else the filter's default, else `none`.
    pub(crate) role: &'static str,
    /// The node's default, for static/js/ranking.js.
    pub(crate) default_role: &'static str,
}

/// The request's `role-<filter>` fields; values other than the three are left out.
pub(crate) fn roles_of<'a>(pairs: impl Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>) -> Vec<Role> {
    pairs
        .filter_map(|(key, value)| {
            let name = key.strip_prefix("role-").filter(|name| !name.is_empty())?;
            let role = match value.as_ref() {
                "favor" => "favor",
                "disfavor" => "disfavor",
                "none" => "none",
                _ => return None,
            };
            Some((name.to_owned(), role))
        })
        .collect()
}

/// The roles of filters this visitor can choose, and the names of the others, bounded. A linked
/// search from another node or user then still runs (a search is linkable and repeatable)
/// instead of failing on the engine's 400 for an unknown filter. Without the filters (the
/// engine did not answer) every role is kept and the engine decides.
pub(crate) fn known_roles(asked: Vec<Role>, filters: &[FilterInfo]) -> (Vec<Role>, Vec<String>) {
    if filters.is_empty() {
        return (asked, Vec::new());
    }
    let (roles, unknown): (Vec<Role>, Vec<Role>) = asked
        .into_iter()
        .partition(|(name, _)| filters.iter().any(|f| f.choosable() && f.name == *name));
    let left_out = unknown
        .into_iter()
        .take(8)
        .map(|(name, _)| bounded(&name, 64))
        .collect();
    (roles, left_out)
}

pub(crate) fn role_choices(filters: &[FilterInfo], roles: &[Role]) -> Vec<RoleChoice> {
    filters
        .iter()
        .filter(|filter| filter.choosable())
        .map(|filter| {
            let default_role = match filter.default_role {
                Some(common::Role::Favor) => "favor",
                Some(common::Role::Disfavor) => "disfavor",
                None => "none",
            };
            RoleChoice {
                role: roles
                    .iter()
                    .find(|(name, _)| *name == filter.name)
                    .map_or(default_role, |(_, role)| *role),
                default_role,
                name: filter.name.clone(),
                title: filter.title(),
                tone_class: badge_class(filter.tone()),
            }
        })
        .collect()
}

/// The choice as the engine takes it: `favor` and `disfavor`, comma-joined, both sent when the
/// form carried any role, neither otherwise (the node's defaults apply).
pub(crate) fn append_roles(url: &mut reqwest::Url, roles: &[Role]) {
    if roles.is_empty() {
        return;
    }
    let names = |wanted: &str| {
        roles
            .iter()
            .filter(|(_, role)| *role == wanted)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    let (favor, disfavor) = (names("favor"), names("disfavor"));
    url.query_pairs_mut()
        .append_pair("favor", &favor)
        .append_pair("disfavor", &disfavor);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::results_path;

    #[test]
    fn role_fields_are_read_kept_in_the_results_path_and_sent_as_favor_and_disfavor() {
        let url = reqwest::Url::parse(
            "http://w/search?q=a&role-cats=favor&role-dogs=disfavor&role-x=none&role-bad=both&role-=favor&rolecats=favor",
        )
        .unwrap();
        let roles = roles_of(url.query_pairs());
        assert_eq!(
            roles,
            [
                ("cats".to_owned(), "favor"),
                ("dogs".to_owned(), "disfavor"),
                ("x".to_owned(), "none")
            ]
        );
        assert_eq!(
            results_path("a", None, None, &roles),
            "/search?q=a&role-cats=favor&role-dogs=disfavor&role-x=none"
        );
        let mut engine = reqwest::Url::parse("http://e/search?q=a").unwrap();
        append_roles(&mut engine, &roles);
        assert_eq!(engine.query(), Some("q=a&favor=cats&disfavor=dogs"));
        // All none: both sent empty, so the node's defaults do not apply.
        let mut engine = reqwest::Url::parse("http://e/search?q=a").unwrap();
        append_roles(&mut engine, &[("x".to_owned(), "none")]);
        assert_eq!(engine.query(), Some("q=a&favor=&disfavor="));
        // No field: neither.
        let mut engine = reqwest::Url::parse("http://e/search?q=a").unwrap();
        append_roles(&mut engine, &[]);
        assert_eq!(engine.query(), Some("q=a"));
    }
}
