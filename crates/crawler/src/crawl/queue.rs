//! The order in which waiting links are fetched: nearest to a seed first, hosts taking turns.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use url::Url;

/// A link's distance from a seed (domain hops, then link hops), then whether its domain lacks the
/// `useful` label. Smaller is fetched first.
pub(super) type Rank = (u32, u32, bool);

type Link = (Url, u32);

/// The links of one rank. `turns` names each host with a link once, the next to be served first.
#[derive(Default)]
struct Level {
    turns: VecDeque<String>,
    links: HashMap<String, VecDeque<Link>>,
}

impl Level {
    fn host_links(&mut self, url: &Url) -> &mut VecDeque<Link> {
        let host = url.host_str().unwrap_or_default();
        if !self.links.contains_key(host) {
            self.turns.push_back(host.to_owned());
        }
        self.links.entry(host.to_owned()).or_default()
    }
}

/// Seeds go ahead of everything; other links by rank, and within a rank one link per host in turn.
#[derive(Default)]
pub(super) struct Queue {
    front: VecDeque<Link>,
    levels: BTreeMap<Rank, Level>,
    len: usize,
}

impl Queue {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn push_front(&mut self, url: Url, depth: u32) {
        self.front.push_front((url, depth));
        self.len += 1;
    }

    /// Queues a link behind the links of its host and rank.
    pub(super) fn push(&mut self, rank: Rank, url: Url, depth: u32) {
        let level = self.levels.entry(rank).or_default();
        level.host_links(&url).push_back((url, depth));
        self.len += 1;
    }

    /// Queues a link ahead of the links of its host and rank, for one that waited for its host.
    pub(super) fn push_head(&mut self, rank: Rank, url: Url, depth: u32) {
        let level = self.levels.entry(rank).or_default();
        level.host_links(&url).push_front((url, depth));
        self.len += 1;
    }

    /// The next link with its depth, and whether it is a seed.
    pub(super) fn pop_front(&mut self) -> Option<(Url, u32, bool)> {
        if let Some((url, depth)) = self.front.pop_front() {
            self.len -= 1;
            return Some((url, depth, true));
        }
        let mut entry = self.levels.first_entry()?;
        let level = entry.get_mut();
        let host = level.turns.pop_front()?;
        let links = level.links.get_mut(&host)?;
        let (url, depth) = links.pop_front()?;
        if links.is_empty() {
            level.links.remove(&host);
        } else {
            level.turns.push_back(host);
        }
        if level.turns.is_empty() {
            entry.remove();
        }
        self.len -= 1;
        Some((url, depth, false))
    }

    /// Takes out one link ranked farther than `rank`, so a nearer one finds room in a full queue.
    pub(super) fn evict_beyond(&mut self, rank: Rank) -> Option<Link> {
        let mut entry = self.levels.last_entry()?;
        if *entry.key() <= rank {
            return None;
        }
        let level = entry.get_mut();
        let host = level.turns.back()?.clone();
        let links = level.links.get_mut(&host)?;
        let link = links.pop_back()?;
        if links.is_empty() {
            level.links.remove(&host);
            level.turns.pop_back();
        }
        if level.turns.is_empty() {
            entry.remove();
        }
        self.len -= 1;
        Some(link)
    }

    /// Drops every link of `hosts`.
    pub(super) fn drop_hosts(&mut self, hosts: &HashSet<String>) {
        self.front
            .retain(|(url, _)| !hosts.contains(url.host_str().unwrap_or_default()));
        for level in self.levels.values_mut() {
            level.turns.retain(|host| !hosts.contains(host));
            level.links.retain(|host, _| !hosts.contains(host));
        }
        self.levels.retain(|_, level| !level.turns.is_empty());
        let queued = self.levels.values().flat_map(|level| level.links.values());
        self.len = self.front.len() + queued.map(VecDeque::len).sum::<usize>();
    }

    /// The links in the order `pop_front` would give them.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Link> {
        let ranked = self.levels.values().flat_map(|level| {
            let mut turns: VecDeque<_> = level
                .turns
                .iter()
                .filter_map(|host| level.links.get(host))
                .map(|links| links.iter())
                .collect();
            std::iter::from_fn(move || {
                while let Some(mut links) = turns.pop_front() {
                    if let Some(link) = links.next() {
                        turns.push_back(links);
                        return Some(link);
                    }
                }
                None
            })
        });
        self.front.iter().chain(ranked)
    }
}
