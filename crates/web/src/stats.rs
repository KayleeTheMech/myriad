//! The stats strip under the title: the engine's figures as tiles.

use common::NodeStats;

use crate::format::compact;

/// One figure of the stats strip under the title, read as "26.4K pages indexed".
pub(crate) struct StatTile {
    pub(crate) value: String,
    pub(crate) label: &'static str,
    /// A symbol id of the Lucide sprite.
    pub(crate) icon: &'static str,
    /// The page the tile opens, if there is one (D0087: `/filters`, `/peers` for both peer tiles).
    /// On that page itself the tile leads back to the search.
    pub(crate) href: Option<&'static str>,
    /// The tile's page is the one shown.
    pub(crate) open: bool,
}

/// The engine's `GET /stats` as tiles; a figure the engine leaves out gets no tile. A count of
/// 0 gets none either, except pages (an empty index is news) and filters (the way to `/filters`):
/// on a lone node "0 high-trust peers" under its shield read like a badge and said nothing.
/// The eligible voters are an estimate, since each issuer only knows its own.
pub(crate) fn stat_tiles(stats: NodeStats) -> Vec<StatTile> {
    let tile = |value: Option<u64>, icon: &'static str, one: &'static str, many: &'static str| {
        let shown = |&value: &u64| value > 0 || matches!(icon, "database" | "list");
        value.filter(shown).map(|value| StatTile {
            value: compact(value),
            label: if value == 1 { one } else { many },
            icon,
            href: match icon {
                "list" => Some("/filters"),
                "shield-check" | "shield-alert" => Some("/peers"),
                _ => None,
            },
            open: false,
        })
    };
    let mut voters = tile(
        stats.eligible_voters,
        "users",
        "eligible voter",
        "eligible voters",
    );
    if let Some(voters) = &mut voters {
        voters.value.insert(0, '~');
    }
    [
        tile(stats.pages, "database", "page indexed", "pages indexed"),
        tile(
            stats.high_trust_peers,
            "shield-check",
            "high-trust peer",
            "high-trust peers",
        ),
        tile(
            stats.low_trust_peers,
            "shield-alert",
            "low-trust peer",
            "low-trust peers",
        ),
        tile(stats.filters, "list", "filter", "filters"),
        tile(
            stats.community_nodes,
            "server",
            "community node",
            "community nodes",
        ),
        voters,
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The tiles that opened the page at `href` close it again.
pub(crate) fn open_tiles(stats: &mut [StatTile], href: &str) {
    for tile in stats.iter_mut().filter(|tile| tile.href == Some(href)) {
        tile.href = Some("/");
        tile.open = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lone_node_shows_its_pages_and_filters_and_no_zero_peer_or_community_tiles() {
        let shown = |stats: NodeStats| {
            stat_tiles(stats)
                .into_iter()
                .map(|tile| format!("{} {}", tile.value, tile.label))
                .collect::<Vec<_>>()
        };
        let lone = NodeStats {
            pages: Some(26_400),
            high_trust_peers: Some(0),
            low_trust_peers: Some(0),
            filters: Some(0),
            community_nodes: Some(0),
            eligible_voters: Some(0),
            index_free_bytes: None,
        };
        assert_eq!(shown(lone), ["26.4K pages indexed", "0 filters"]);
        let federated = NodeStats {
            pages: Some(0),
            high_trust_peers: Some(1),
            low_trust_peers: Some(0),
            filters: Some(2),
            ..NodeStats::default()
        };
        assert_eq!(
            shown(federated),
            ["0 pages indexed", "1 high-trust peer", "2 filters"]
        );
    }
}
