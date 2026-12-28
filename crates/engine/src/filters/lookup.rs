//! What a search asks of the held filters: its favor and disfavor choice, labels and blocks.

use std::sync::{Arc, MutexGuard, RwLockReadGuard};

use common::subscription::{Subscription, VerifiedRelease};
use common::{Role, TagDirection, Tier, domain_of, is_unlabelable};

use super::subscriptions::Subscribed;
use crate::config::Config;
use crate::local::Local;
use crate::state::Engine;

/// The label filters one search favors and disfavors instead of the node's default roles (D0040),
/// from `/search`'s `favor` and `disfavor` parameters.
#[derive(Debug, Default, PartialEq)]
pub struct Choice {
    pub favor: Vec<String>,
    pub disfavor: Vec<String>,
}

/// A user's own filter for one request (D0078): its local name and release. Always a label
/// filter without a default role: it acts on the rank only when a search chooses it.
pub type Extra = (String, Option<Arc<VerifiedRelease>>);

/// The releases and the local state as one search sees them.
pub struct Lookup<'a> {
    filters: RwLockReadGuard<'a, Vec<Subscribed>>,
    /// The requesting user's own filters, after the node's; empty without a user.
    extra: Vec<Extra>,
    local: MutexGuard<'a, Local>,
}

/// The search's choice: `None` when it names neither parameter, so the default roles apply;
/// with either, exactly the named filters (the other empty). Comma-separated subscribed label
/// filter names; anything else, or a name in both, is refused.
pub fn choice(
    subscriptions: &[Subscription],
    favor: Option<&str>,
    disfavor: Option<&str>,
) -> Result<Option<Choice>, &'static str> {
    if favor.is_none() && disfavor.is_none() {
        return Ok(None);
    }
    let names = |value: Option<&str>| -> Result<Vec<String>, &'static str> {
        let mut names: Vec<String> = Vec::new();
        for name in value.unwrap_or_default().split(',').map(str::trim) {
            if name.is_empty() || names.iter().any(|n| n == name) {
                continue;
            }
            let known = subscriptions
                .iter()
                .any(|s| s.filter == name && s.tier == Tier::Label);
            if !known {
                return Err("favor, disfavor: not a subscribed label filter");
            }
            names.push(name.to_owned());
        }
        Ok(names)
    };
    let choice = Choice {
        favor: names(favor)?,
        disfavor: names(disfavor)?,
    };
    if choice
        .favor
        .iter()
        .any(|name| choice.disfavor.contains(name))
    {
        return Err("favor, disfavor: a filter in both");
    }
    Ok(Some(choice))
}

impl Lookup<'_> {
    /// The node's filters and a user's own (`user_filters::extra`), empty without a user.
    pub fn with(engine: &Engine, extra: Vec<Extra>) -> Lookup<'_> {
        Lookup {
            filters: engine.filters.read().unwrap(),
            extra,
            local: engine.local.lock().unwrap(),
        }
    }

    /// Label filters that hold `page`, in subscription order: a filter's role changes how it
    /// weighs, never whether it is shown.
    pub fn labels(&self, page: &str) -> Vec<String> {
        let domain = domain_of(page);
        self.subscriptions()
            .enumerate()
            .filter(|(_, (_, tier, _))| *tier == Tier::Label)
            .filter(|(i, _)| self.holds(*i, page, domain.as_deref()))
            .map(|(_, (name, _, _))| name.to_owned())
            .collect()
    }

    /// The net factor of `page` (a `page:` id) in one search, as the index computes it: the
    /// favor multiplier for each favoring filter that holds it times the disfavor multiplier for
    /// each disfavoring one (README: the factors multiply). The roles are the search's choice
    /// if it made one, else the node's default roles; a user's own filters act only when chosen.
    pub fn factor(&self, choice: Option<&Choice>, page: &str, config: &Config) -> f64 {
        let domain = domain_of(page);
        let named = |names: &[String], name: &str| names.iter().any(|n| n == name);
        let mut factor = 1.0;
        for (i, (name, _, default_role)) in self.subscriptions().enumerate() {
            let role = match choice {
                Some(choice) if named(&choice.favor, name) => Role::Favor,
                Some(choice) if named(&choice.disfavor, name) => Role::Disfavor,
                Some(_) => continue,
                None => match default_role {
                    Some(role) => role,
                    None => continue,
                },
            };
            let multiplier = match role {
                Role::Favor => config.favor_multiplier,
                Role::Disfavor => config.disfavor_multiplier,
            };
            if self.holds(i, page, domain.as_deref()) {
                factor *= multiplier;
            }
        }
        factor
    }

    /// Whether a block filter holds `page` and the user has not allowlisted it (D0003).
    pub fn blocked(&self, page: &str) -> bool {
        if self.local.allowlist.contains(page) {
            return false;
        }
        let domain = domain_of(page);
        self.subscriptions()
            .enumerate()
            .any(|(i, (_, tier, _))| tier == Tier::Block && self.holds(i, page, domain.as_deref()))
    }

    /// Each filter's local name, tier and default role, in subscription order: the node's, then
    /// the user's own, which have no default role.
    fn subscriptions(&self) -> impl Iterator<Item = (&str, Tier, Option<Role>)> {
        let node = self.filters.iter().map(|f| {
            let s = &f.subscription;
            (f.name.as_str(), s.tier, s.default_role)
        });
        node.chain(
            self.extra
                .iter()
                .map(|(name, _)| (name.as_str(), Tier::Label, None)),
        )
    }

    /// Whether subscription `i` holds `page` (a `page:` id) or its domain. A local override on
    /// the page, else on its domain, decides before the release (D0052). Every filter takes
    /// the bloom test; label filters skip unlabelable ids.
    fn holds(&self, i: usize, page: &str, domain: Option<&str>) -> bool {
        let (name, tier, release) = self.entry(i);
        let overridden = |id: &str| {
            self.local
                .overrides
                .iter()
                .find(|o| o.filter == name && o.id == id)
                .map(|o| o.direction)
        };
        if let Some(direction) = overridden(page).or_else(|| domain.and_then(overridden)) {
            return direction == TagDirection::Belongs;
        }
        let Some(release) = release else {
            return false;
        };
        let mut ids = std::iter::once(page).chain(domain);
        if tier == Tier::Block {
            ids.any(|id| release.bloom.contains(id))
        } else {
            ids.filter(|id| !is_unlabelable(id))
                .any(|id| release.bloom.contains(id))
        }
    }

    /// Filter `i`'s local name, tier and release: the node's first, then the user's.
    fn entry(&self, i: usize) -> (&str, Tier, Option<&Arc<VerifiedRelease>>) {
        match self.filters.get(i) {
            Some(f) => (&f.name, f.subscription.tier, f.release.as_ref()),
            None => {
                let (name, release) = &self.extra[i - self.filters.len()];
                (name, Tier::Label, release.as_ref())
            }
        }
    }
}
