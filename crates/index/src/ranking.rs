//! Query-time score factors of the public index (D0052, D0039 and D0043): favor
//! and disfavor filters from the engine, and the adjacency penalty from the hosts' slop shares.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use tantivy::columnar::StrColumn;
use tantivy::index::SegmentId;
use tantivy::{DocId, Score, Searcher, SegmentReader};

use common::bloom::Bloom;
use common::config::Vars;
use common::filters;
use common::subscription::LocalPoll;
use common::{Role, TagDirection, Tier};

use crate::store::filters::Memberships;

pub struct Ranking {
    favor: Score,
    disfavor: Score,
    /// `p` of the adjacency penalty `(1 − p)^share`.
    penalty: Score,
    /// By host, lowercase and without port, derived from the slop counts (`slop::SlopCounts`);
    /// shares of 0 are left out.
    slop_shares: RwLock<Arc<HashMap<String, Score>>>,
    labels: RwLock<Arc<Labels>>,
}

/// One segment's tweak: from a page and its BM25 score, its score and whether it is favored.
pub type PageScore = Box<dyn Fn(DocId, Score) -> (Score, bool)>;

/// One search's tweak (`Ranking::tweak`).
pub struct Tweak<F> {
    /// The largest factor a page can get from its filters.
    pub max: Score,
    /// Every page that can be favored, when all filters that can raise a page are held as applied
    /// terms; `None` otherwise or when no filter can raise a page.
    pub favored: Option<Favored>,
    /// Per segment, the function giving a page's score and whether it is favored.
    pub segment: F,
}

/// The pages a search can favor, as `store::search::top_ranked` turns them into a query clause
/// (D0045): a page outside them is never favored.
#[derive(Debug, Default, PartialEq)]
pub struct Favored {
    /// The terms of the filters that can raise a page.
    pub terms: Vec<String>,
    /// Domain ids those filters hold, or the user's overrides put into them.
    pub domains: Vec<String>,
    /// Page ids the user's overrides put into them.
    pub pages: Vec<String>,
}

/// A search's own favor and disfavor filters (item 7 slice B, `favor=` and `disfavor=` on
/// `/search`): they replace the filters' default roles for that search. Names the index does
/// not hold have no effect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub favor: HashSet<String>,
    pub disfavor: HashSet<String>,
}

/// `MYRIAD_FAVOR_MULTIPLIER` (1.5), `MYRIAD_DISFAVOR_MULTIPLIER` (0.3) and
/// `MYRIAD_ADJACENCY_PENALTY` (0.5); an invalid value is an error naming its variable.
pub fn multipliers(var: impl Fn(&str) -> Option<String>) -> Result<(Score, Score, Score), String> {
    let v = Vars::new(&var);
    let (favor, disfavor) = filters::multipliers(&v)?;
    let penalty = v.float(
        "MYRIAD_ADJACENCY_PENALTY",
        0.5,
        "a number from 0 to 1",
        |p| (0.0..=1.0).contains(&p),
    )?;
    Ok((favor as Score, disfavor as Score, penalty as Score))
}

impl Ranking {
    pub fn new(favor: Score, disfavor: Score, penalty: Score) -> Self {
        Self {
            favor,
            disfavor,
            penalty,
            slop_shares: RwLock::default(),
            labels: RwLock::default(),
        }
    }

    /// A ranking with the factors `multipliers` reads from `var`.
    #[cfg(test)]
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let (favor, disfavor, penalty) = multipliers(var)?;
        Ok(Self::new(favor, disfavor, penalty))
    }

    /// Replaces the slop shares by host; searches already running keep the previous ones.
    pub fn set_slop_shares(&self, shares: HashMap<String, Score>) {
        *self.slop_shares.write().unwrap() = Arc::new(shares);
    }

    /// Whether the adjacency penalty lowers pages of the host of `url`, which the engine needs to
    /// cancel a favor (`Factors::net`) of a page a peer also returned.
    pub fn slop_penalized(&self, url: &str) -> bool {
        let Ok(id) = common::canonical_page_id(url) else {
            return false;
        };
        let shares = self.slop_shares.read().unwrap();
        let share = shares.get(crate::store::host(&id)).copied().unwrap_or(0.0);
        (1.0 - self.penalty).powf(share) < 1.0
    }

    /// Takes the label filters of an engine poll with their default roles (a search may choose
    /// others, `Choice`), and the user's local overrides; block filters are left out. A filter
    /// without files yet still carries its overrides.
    pub fn set_labels(&self, polled: &LocalPoll) {
        let filters = polled
            .filters
            .iter()
            .filter(|(_, filter)| filter.tier == Tier::Label)
            .map(|(name, filter)| {
                let held = Held {
                    default_role: filter.default_role,
                    bloom: filter.bloom.clone(),
                    term: filter.term.clone(),
                };
                (name.clone(), held)
            })
            .collect();
        let mut overrides: HashMap<String, HashMap<String, TagDirection>> = HashMap::new();
        for entry in &polled.overrides {
            overrides
                .entry(entry.filter.clone())
                .or_default()
                .insert(entry.id.clone(), entry.direction);
        }
        let labels = Labels {
            filters,
            overrides,
            pages: Mutex::default(),
        };
        let mut held = self.labels.write().unwrap();
        // Unchanged labels keep their page states.
        if !held.same_as(&labels) {
            *held = Arc::new(labels);
        }
    }

    /// The names of `choice` the ranking holds no filter of, sorted.
    pub fn unheld(&self, choice: &Choice) -> Vec<String> {
        let labels = self.labels.read().unwrap();
        let mut names: Vec<String> = choice
            .favor
            .iter()
            .chain(&choice.disfavor)
            .filter(|name| !labels.filters.contains_key(*name))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// The score tweak for one search over `searcher`: a snapshot of the shares and filters,
    /// applied per page by its segment's function, which gives the page's score and whether
    /// the page is favored (its label factor above 1). Also the largest factor the tweak can
    /// give a page (`Factors::max_label`), and the pages that can be favored as a query clause
    /// when every filter that can raise a page is held as applied terms in `memberships` (D0045).
    /// A filter with applied terms is decided by its term and its domains there, any other by
    /// its Bloom filter.
    pub fn tweak(
        &self,
        searcher: &Searcher,
        choice: Option<&Choice>,
        memberships: &Memberships,
    ) -> Tweak<impl Fn(&SegmentReader) -> PageScore + 'static> {
        let labels = Arc::clone(&self.labels.read().unwrap());
        let pages = if labels.filters.is_empty() {
            HashMap::new()
        } else {
            labels.segment_pages(searcher)
        };
        let termed: Vec<Option<(String, Arc<HashSet<String>>)>> = labels
            .filters
            .values()
            .map(|held| {
                let term = held.term.as_ref()?;
                let filter = memberships.get(term).filter(|filter| filter.applied())?;
                Some((term.clone(), Arc::clone(&filter.domains)))
            })
            .collect();
        let factors = Arc::new(Factors {
            favor: self.favor,
            disfavor: self.disfavor,
            penalty: self.penalty,
            slop_shares: Arc::clone(&self.slop_shares.read().unwrap()),
            roles: roles(&labels, choice),
            labels,
            termed,
        });
        let max = factors.max_label();
        let favored = factors.favored();
        let tweak = move |segment: &SegmentReader| -> PageScore {
            let column = |name: &str| segment.fast_fields().str(name).ok().flatten();
            let (ids, domains, hosts) = (column("id"), column("domain"), column("host"));
            let factors = Arc::clone(&factors);
            let n = factors.labels.filters.len();
            let pages = pages
                .get(&segment.segment_id())
                .cloned()
                .unwrap_or_default();
            // The ordinal of each applied filter's term in this segment's `filters` column, with
            // the filter's position; a term no page of the segment carries has none.
            let filters = column("filters");
            let term_ords: Vec<(u64, usize)> = factors
                .termed
                .iter()
                .enumerate()
                .filter_map(|(i, termed)| {
                    let (term, _) = termed.as_ref()?;
                    let ord = filters.as_ref()?.dictionary().term_ord(term).ok()??;
                    Some((ord, i))
                })
                .collect();
            let any_termed = factors.termed.iter().any(Option::is_some);
            let scratch = RefCell::new(vec![0u8; n]);
            // Decoding a string from a column is the costly part, so hosts and domains, shared by
            // many pages, are decoded once per segment and kept by their term ordinal; page ids
            // were read ahead in `Labels::page_states`.
            let adjacency: RefCell<HashMap<u64, Score>> = RefCell::default();
            let domain_states: RefCell<HashMap<u64, Rc<[u8]>>> = RefCell::default();
            Box::new(move |doc: DocId, score: Score| {
                let adjacency = ordinal(hosts.as_ref(), doc).map_or(1.0, |ord| {
                    *adjacency
                        .borrow_mut()
                        .entry(ord)
                        .or_insert_with(|| factors.adjacency(&decode(hosts.as_ref(), ord)))
                });
                if n == 0 {
                    return (score * adjacency, false);
                }
                let none = [0; 0];
                let page = ordinal(ids.as_ref(), doc)
                    .and_then(|ord| usize::try_from(ord).ok())
                    .and_then(|ord| pages.get(ord * n..ord * n + n))
                    .unwrap_or(&none);
                let domain = ordinal(domains.as_ref(), doc).map(|ord| {
                    let mut cached = domain_states.borrow_mut();
                    let states = cached.entry(ord).or_insert_with(|| {
                        let mut states = vec![0; n];
                        let domain = decode(domains.as_ref(), ord);
                        if !domain.is_empty() {
                            factors
                                .labels
                                .states(&format!("domain:{domain}"), &mut states);
                        }
                        factors.term_domain(&domain, &mut states);
                        states.into()
                    });
                    Rc::clone(states)
                });
                let domain = domain.as_deref().unwrap_or(&none);
                let label = if any_termed {
                    let mut states = scratch.borrow_mut();
                    for (i, state) in states.iter_mut().enumerate() {
                        let mut value = page.get(i).copied().unwrap_or(0);
                        if factors.termed[i].is_some() {
                            value &= !BLOOM;
                        }
                        *state = value;
                    }
                    if let Some(filters) = &filters {
                        for ord in filters.term_ords(doc) {
                            for &(term_ord, i) in &term_ords {
                                if ord == term_ord {
                                    states[i] |= BLOOM;
                                }
                            }
                        }
                    }
                    factors.label(&states, domain)
                } else {
                    factors.label(page, domain)
                };
                // One factor, as `Factors::factor` gives it: `score * label * adjacency` can
                // round differently.
                let (factor, favored) = Factors::net(label, adjacency);
                (score * factor, favored)
            })
        };
        Tweak {
            max,
            favored,
            segment: tweak,
        }
    }

    /// Segments whose page states the labels hold.
    #[cfg(test)]
    pub(crate) fn held_segments(&self) -> usize {
        let labels = self.labels.read().unwrap();
        let pages = labels.pages.lock().unwrap_or_else(PoisonError::into_inner);
        pages.len()
    }

    /// Poisons the lock of the held page states as a panic while holding it would.
    #[cfg(test)]
    pub(crate) fn poison_page_states(&self) {
        let labels = Arc::clone(&self.labels.read().unwrap());
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _pages = labels.pages.lock().unwrap();
                    panic!("panic while holding the page states, on purpose");
                })
                .join();
        });
    }
}

/// One filter of [`Labels`].
struct Held {
    default_role: Option<Role>,
    /// Its files once fetched.
    bloom: Option<Arc<Bloom>>,
    /// Its term in the index, when the engine marked it `in_index` (D0045).
    term: Option<String>,
}

/// The node's label subscriptions and its user's local overrides.
#[derive(Default)]
struct Labels {
    /// By filter.
    filters: HashMap<String, Held>,
    /// By filter, then `page:` or `domain:` id.
    overrides: HashMap<String, HashMap<String, TagDirection>>,
    /// Per segment of the latest search, the page states (`Labels::states`) of every `id` term
    /// ordinal, `filters.len()` each in the order of `filters`. Decoding a page id per matching
    /// page cost about 6 µs; the segment's ids are read once in a stream instead, for as long as
    /// these labels hold.
    pages: Mutex<HashMap<SegmentId, Arc<Vec<u8>>>>,
}

/// One filter's part of a page or domain decision (`Labels::states`).
const BLOOM: u8 = 1;
const OVERRIDE: u8 = 2;
const BELONGS: u8 = 4;

impl Labels {
    /// The same subscriptions with the same files and the same overrides.
    fn same_as(&self, other: &Labels) -> bool {
        self.overrides == other.overrides
            && self.filters.len() == other.filters.len()
            && self.filters.iter().all(|(name, held)| {
                other.filters.get(name).is_some_and(|other| {
                    held.default_role == other.default_role
                        && held.term == other.term
                        && match (&held.bloom, &other.bloom) {
                            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                            (None, None) => true,
                            _ => false,
                        }
                })
            })
    }

    /// The page states of every segment of `searcher`, read for segments not held yet. They are
    /// read outside the lock, so other searches do not wait for the stream; a panic while
    /// holding the lock leaves a map that is still whole, so its poison is ignored.
    fn segment_pages(&self, searcher: &Searcher) -> HashMap<SegmentId, Arc<Vec<u8>>> {
        let mut pages = HashMap::new();
        let mut missing = Vec::new();
        {
            let cached = self.pages.lock().unwrap_or_else(PoisonError::into_inner);
            for segment in searcher.segment_readers() {
                match cached.get(&segment.segment_id()) {
                    Some(states) => {
                        pages.insert(segment.segment_id(), Arc::clone(states));
                    }
                    None => missing.push(segment),
                }
            }
        }
        for segment in missing {
            pages.insert(segment.segment_id(), Arc::new(self.page_states(segment)));
        }
        let mut cached = self.pages.lock().unwrap_or_else(PoisonError::into_inner);
        // Segments merged away since the last search are dropped.
        cached.retain(|id, _| pages.contains_key(id));
        for (id, states) in &pages {
            cached.entry(*id).or_insert_with(|| Arc::clone(states));
        }
        pages
    }

    /// The page states of every `id` term of `segment`, read in one stream of its dictionary.
    fn page_states(&self, segment: &SegmentReader) -> Vec<u8> {
        let n = self.filters.len();
        let Some(ids) = segment.fast_fields().str("id").ok().flatten() else {
            return Vec::new();
        };
        let mut states = vec![0; ids.num_terms() * n];
        let Ok(mut terms) = ids.dictionary().stream() else {
            return states;
        };
        let mut page = String::new();
        while terms.advance() {
            let (Ok(id), Ok(ord)) = (
                std::str::from_utf8(terms.key()),
                usize::try_from(terms.term_ord()),
            ) else {
                continue;
            };
            page.clear();
            page.push_str("page:");
            page.push_str(id);
            if let Some(slot) = states.get_mut(ord * n..ord * n + n) {
                self.states(&page, slot);
            }
        }
        states
    }

    /// Per filter, in the order of `filters`, what the `page:` or `domain:` id `id` says: a local
    /// override and its direction, and the bloom test unless the id is unlabelable.
    fn states(&self, id: &str, out: &mut [u8]) {
        for ((name, Held { bloom, .. }), state) in self.filters.iter().zip(out) {
            *state = 0;
            if let Some(direction) = self.overrides.get(name).and_then(|o| o.get(id)) {
                *state |= OVERRIDE;
                if *direction == TagDirection::Belongs {
                    *state |= BELONGS;
                }
            }
            if bloom
                .as_ref()
                .is_some_and(|bloom| !common::is_unlabelable(id) && bloom.contains(id))
            {
                *state |= BLOOM;
            }
        }
    }
}

/// Per filter of `labels`, in its order, what a search does with it: with a choice, favor or
/// disfavor as named and nothing for the others; without, the filter's default role.
fn roles(labels: &Labels, choice: Option<&Choice>) -> Vec<Option<Role>> {
    labels
        .filters
        .iter()
        .map(|(name, held)| match choice {
            Some(choice) if choice.favor.contains(name) => Some(Role::Favor),
            Some(choice) if choice.disfavor.contains(name) => Some(Role::Disfavor),
            Some(_) => None,
            None => held.default_role,
        })
        .collect()
}

/// What one search applies.
struct Factors {
    favor: Score,
    disfavor: Score,
    penalty: Score,
    slop_shares: Arc<HashMap<String, Score>>,
    labels: Arc<Labels>,
    /// By filter, in the order of `labels.filters` (`roles`).
    roles: Vec<Option<Role>>,
    /// By filter, in the same order: its term and domains when the index holds it as applied
    /// terms, which then decide instead of its Bloom filter.
    termed: Vec<Option<(String, Arc<HashSet<String>>)>>,
}

impl Factors {
    /// Sets the Bloom bit of each filter held as terms in `states`, a domain's states, from the
    /// filter's domains.
    fn term_domain(&self, domain: &str, states: &mut [u8]) {
        for (termed, state) in self.termed.iter().zip(states) {
            if let Some((_, domains)) = termed {
                *state &= !BLOOM;
                if domains.contains(domain) {
                    *state |= BLOOM;
                }
            }
        }
    }

    /// The pages this search can favor: those of every filter whose multiplier for this search
    /// raises a page, by term, domain and the user's overrides that put a page or domain into
    /// it. `None` when no filter raises a page or one that does is not held as applied terms.
    fn favored(&self) -> Option<Favored> {
        let mut favored = Favored::default();
        for (i, (name, _)) in self.labels.filters.iter().enumerate() {
            let multiplier = match self.roles.get(i).copied().flatten() {
                Some(Role::Favor) => self.favor,
                Some(Role::Disfavor) => self.disfavor,
                None => continue,
            };
            if multiplier <= 1.0 {
                continue;
            }
            let (term, domains) = self.termed.get(i)?.as_ref()?;
            favored.terms.push(term.clone());
            favored.domains.extend(domains.iter().cloned());
            for (id, direction) in self.labels.overrides.get(name).into_iter().flatten() {
                if *direction != TagDirection::Belongs {
                    continue;
                }
                if let Some(page) = id.strip_prefix("page:") {
                    favored.pages.push(page.to_owned());
                } else if let Some(domain) = id.strip_prefix("domain:") {
                    favored.domains.push(domain.to_owned());
                }
            }
        }
        if favored.terms.is_empty() {
            return None;
        }
        favored.domains.sort_unstable();
        favored.domains.dedup();
        Some(favored)
    }

    /// Plan 2.3: the label multiplier times `(1 − p)^share` of the page's host. `domain` is empty
    /// for hosts without a domain id.
    #[cfg(test)]
    fn factor(&self, page: &str, domain: &str, host: &str) -> Score {
        let n = self.labels.filters.len();
        let (mut page_states, mut domain_states) = (vec![0; n], vec![0; n]);
        self.labels
            .states(&format!("page:{page}"), &mut page_states);
        if !domain.is_empty() {
            self.labels
                .states(&format!("domain:{domain}"), &mut domain_states);
        }
        Self::net(
            self.label(&page_states, &domain_states),
            self.adjacency(host),
        )
        .0
    }

    /// A page's score factor and whether it is favored, from its label multiplier and its host's
    /// adjacency penalty. A favor and a penalty cancel: the page ranks as if neither applied.
    fn net(label: Score, adjacency: Score) -> (Score, bool) {
        if label > 1.0 && adjacency < 1.0 {
            (1.0, false)
        } else {
            (label * adjacency, label > 1.0)
        }
    }

    /// `(1 − p)^share` of the host's slop share.
    fn adjacency(&self, host: &str) -> Score {
        let share = self.slop_shares.get(host).copied().unwrap_or(0.0);
        (1.0 - self.penalty).powf(share)
    }

    /// The label multiplier of a page from the states (`Labels::states`) of its `page:` id and
    /// its `domain:` id (empty or zero when it has none): the favor multiplier for each filter
    /// favoring it times the disfavor multiplier for each filter disfavoring it (README: the
    /// factors multiply).
    fn label(&self, page: &[u8], domain: &[u8]) -> Score {
        let mut factor = 1.0;
        for (i, role) in self.roles.iter().enumerate() {
            let multiplier = match role {
                Some(Role::Favor) => self.favor,
                Some(Role::Disfavor) => self.disfavor,
                None => continue,
            };
            let (page, domain) = (
                page.get(i).copied().unwrap_or(0),
                domain.get(i).copied().unwrap_or(0),
            );
            if holds(page, domain) {
                factor *= multiplier;
            }
        }
        factor
    }

    /// The largest label multiplier of this search: every filter that can raise a page holding
    /// it. Block skipping relies on no page exceeding it; the adjacency penalty only lowers.
    fn max_label(&self) -> Score {
        self.roles.iter().fold(1.0, |max, role| match role {
            Some(Role::Favor) => max * self.favor.max(1.0),
            Some(Role::Disfavor) => max * self.disfavor.max(1.0),
            None => max,
        })
    }
}

/// Whether a filter holds the page (D0052), from the filter's states of its page id
/// and its domain id: a local override of the page, else one of its domain, decides; otherwise
/// the bloom test of either id (`Labels::states` leaves out unlabelable ids).
fn holds(page: u8, domain: u8) -> bool {
    if page & OVERRIDE != 0 {
        page & BELONGS != 0
    } else if domain & OVERRIDE != 0 {
        domain & BELONGS != 0
    } else {
        (page | domain) & BLOOM != 0
    }
}

/// The term ordinal of the document's value in a fast text column, if it has one.
fn ordinal(column: Option<&StrColumn>, doc: DocId) -> Option<u64> {
    column?.term_ords(doc).next()
}

/// The value of a term ordinal of a fast text column; empty if missing.
fn decode(column: Option<&StrColumn>, ord: u64) -> String {
    let mut value = String::new();
    if let Some(column) = column {
        let _ = column.ord_to_str(ord, &mut value);
    }
    value
}

#[cfg(test)]
mod tests;
