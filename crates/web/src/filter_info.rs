//! The engine's filters as pages show them: titles, descriptions, tones and badge classes.

use serde::Deserialize;

use common::{Role, Tier};

use crate::session;

/// The longest source a badge shows.
const SOURCE_CHARS: usize = 20;

/// The engine's `GET /filters/subscribed`, with `user` for a session.
pub(crate) fn filters_path() -> String {
    match session::current_user() {
        Some(user) => {
            let mut url = reqwest::Url::parse("http://web.invalid/").expect("fixed URL");
            url.query_pairs_mut().append_pair("user", &user);
            format!("filters/subscribed?{}", url.query().unwrap_or_default())
        }
        None => "filters/subscribed".to_owned(),
    }
}

/// One entry of the engine's `GET /filters/subscribed`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct FilterInfo {
    #[serde(rename = "filter")]
    pub(crate) name: String,
    #[serde(rename = "use")]
    pub(crate) tier: Tier,
    pub(crate) maintainer: String,
    /// The filter's URL as users of other nodes reach it: the engine names this node's own filters
    /// at their public address (`MYRIAD_PUBLIC_FILTERS_URL`), where `maintainer` is internal.
    #[serde(default)]
    url: Option<String>,
    /// The badge colour the filter's host chose, one of `common::TONES`.
    #[serde(default)]
    tone: Option<String>,
    /// The host's metadata (D0057); absent until the engine has verified the host's filter index, and
    /// then the presets of [`filter_text`] stand in.
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) criteria: Option<String>,
    /// The key the filter's releases are signed with; with the name it identifies the filter.
    #[serde(default)]
    pub(crate) host_key: Option<String>,
    /// What a search without a choice does with a label filter; absent for neither.
    #[serde(default)]
    pub(crate) default_role: Option<Role>,
    /// The host's own name for the filter when the node names it otherwise, e.g. a second host's
    /// `transphobic` as `transphobic@AbCd1234`: what a tag's signature covers.
    #[serde(default)]
    host_filter: Option<String>,
    /// Why the session user's own filter is neither fetched nor applied now (its host is not
    /// trusted); absent otherwise.
    #[serde(default)]
    pub(crate) paused: Option<String>,
    /// Set on the session user's filter subscribed from outside the node's trusted network.
    #[serde(default)]
    pub(crate) outside: Option<Outside>,
}

/// A user's filters from outside the trusted network so far, and the most they may hold.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct Outside {
    pub(crate) used: usize,
    pub(crate) cap: usize,
}

impl FilterInfo {
    /// The host's tone, else the preset one.
    pub(crate) fn tone(&self) -> Option<&str> {
        host_tone(self.tone.as_deref()).or_else(|| filter_text(&self.name).map(|(_, _, tone)| tone))
    }

    /// The host's title, else the preset one, else the name. A filter the node names apart from
    /// its host also says whose it is, by the host key's fingerprint.
    pub(crate) fn title(&self) -> String {
        let title = match &self.title {
            Some(title) if !title.trim().is_empty() => bounded(title, common::FILTER_TITLE_CHARS),
            _ if self.local_named() => self.host_name().to_owned(),
            _ => filter_text(&self.name)
                .map_or_else(|| self.name.clone(), |(title, _, _)| title.to_owned()),
        };
        match self.host_key.as_deref().filter(|_| self.local_named()) {
            Some(key) => format!("{title}, hosted by key {}…", fingerprint(key)),
            None => title,
        }
    }

    /// The source the host's title names in a trailing parenthesis, "Transphobic (Shinigami
    /// Eyes)" giving "Shinigami Eyes", cut short for a badge; `None` without one.
    pub(crate) fn source(&self) -> Option<String> {
        let title = self.title.as_deref()?.trim().strip_suffix(')')?;
        let (_, source) = title.rsplit_once('(')?;
        let source = source.trim();
        (!source.is_empty()).then(|| bounded(source, SOURCE_CHARS))
    }

    /// The name the host knows the filter by: the one a tag's signature covers.
    pub(crate) fn host_name(&self) -> &str {
        self.host_filter
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.name)
    }

    /// The node names this filter apart from its host (a second host's filter of a name in use).
    fn local_named(&self) -> bool {
        self.host_name() != self.name
    }

    /// The filter's URL for users of other nodes: the engine's `url`, else
    /// `<host>/filters/<host's name>` from an engine that sends none.
    pub(crate) fn url(&self) -> String {
        match self.url.as_deref().filter(|url| !url.is_empty()) {
            Some(url) => url.to_owned(),
            None => format!(
                "{}/filters/{}",
                self.maintainer.trim_end_matches('/'),
                self.host_name()
            ),
        }
    }

    /// The host as users of other nodes reach it: the origin of [`Self::url`], else `maintainer`.
    pub(crate) fn public_host(&self) -> String {
        reqwest::Url::parse(&self.url())
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_else(|_| self.maintainer.clone())
    }

    /// A search may favor or disfavor by it (D0040): a label filter that is applied now.
    pub(crate) fn choosable(&self) -> bool {
        self.tier == Tier::Label && self.paused.is_none()
    }

    pub(crate) fn usage_name(&self) -> &'static str {
        use_name(self.tier, self.default_role)
    }

    /// One line saying what a tag on this filter does, e.g. "slop: hidden in results from peers";
    /// `None` for a label filter without a default role, which acts on nothing but its badge
    /// unless a search chooses it. The only place the words live: the page and
    /// `static/js/tagging.js` (`data-effect`) show it.
    pub(crate) fn effect_line(&self) -> Option<String> {
        let effect = match (self.tier, self.default_role) {
            (Tier::Block, _) => "hidden in results from peers",
            (Tier::Label, Some(Role::Favor)) => "ranked higher by default",
            (Tier::Label, Some(Role::Disfavor)) => "ranked lower by default",
            (Tier::Label, None) => return None,
        };
        Some(format!("{}: {effect}", self.name))
    }
}

/// A filter's kind and, for a label filter, its default in a search that makes no choice.
pub(crate) fn use_name(tier: Tier, default_role: Option<Role>) -> &'static str {
    match (tier, default_role) {
        (Tier::Block, _) => "block",
        (Tier::Label, None) => "label",
        (Tier::Label, Some(Role::Favor)) => "label, favored by default",
        (Tier::Label, Some(Role::Disfavor)) => "label, disfavored by default",
    }
}

/// A host's tone as shown: one of `common::TONES`, anything else grey; `None` when the host
/// sent none.
pub(crate) fn host_tone(tone: Option<&str>) -> Option<&str> {
    tone.map(|tone| {
        if common::TONES.contains(&tone) {
            tone
        } else {
            "grey"
        }
    })
}

/// `text` trimmed and cut to `max` characters, an ellipsis marking the cut: a host cannot make
/// a page render a novel.
pub(crate) fn bounded(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The host's key as a reader compares it: the first 16 characters in groups of four, enough to
/// tell hosts apart at a glance; the full key goes in the `title` attribute.
pub(crate) fn fingerprint(key: &str) -> String {
    key.chars()
        .take(16)
        .collect::<Vec<char>>()
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<String>>()
        .join(" ")
}

/// The badge classes for a filter's tone. A fixed set, so a host's choice never reaches a `style`
/// attribute; an unknown or missing tone is neutral grey.
pub(crate) fn badge_class(tone: Option<&str>) -> &'static str {
    match tone {
        Some("red") => "tag is-danger badge filter-label",
        Some("green") => "tag is-success badge filter-label",
        Some("yellow") => "tag is-warning badge filter-label",
        Some("blue") => "tag is-info badge filter-label",
        Some("purple") => "tag is-link badge filter-label",
        // Block filters: the colour "locally blocked" wears, never a label's red.
        Some("dark") => "tag is-dark badge filter-label",
        _ => "tag badge filter-label",
    }
}

/// The badge class of a result's label: the tone of the subscribed filter of that name, else the
/// preconfigured one, else grey.
pub(crate) fn label_class(filters: &[FilterInfo], name: &str) -> &'static str {
    match filters.iter().find(|filter| filter.name == name) {
        Some(filter) => badge_class(filter.tone()),
        None => badge_class(filter_text(name).map(|(_, _, tone)| tone)),
    }
}

/// The source a label's filter names in its title, shown on the badge so a wrong label is
/// traceable.
pub(crate) fn label_source(filters: &[FilterInfo], name: &str) -> Option<String> {
    filters
        .iter()
        .find(|filter| filter.name == name)
        .and_then(FilterInfo::source)
}

/// The hover title of a label badge: the host's title of a subscribed filter, else the preset,
/// else the name.
pub(crate) fn label_title(filters: &[FilterInfo], name: &str) -> String {
    match filters.iter().find(|filter| filter.name == name) {
        Some(filter) => filter.title(),
        None => filter_text(name).map_or_else(|| name.to_owned(), |(title, _, _)| title.to_owned()),
    }
}

/// Title, description and tone of the preconfigured filters (D0085), until the hosting node signs its
/// own: then the host's text and tone replace these. The two trans filters follow the Shinigami
/// Eyes criteria and colours. `None` for a filter this node does not know.
pub(crate) fn filter_text(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match name {
        "slop" => (
            "Slop",
            "Machine-generated filler, content farms and copied pages that waste a reader's time. \
             Pages on this filter are kept out of the index, and a host that is mostly slop drops \
             in the ranking. Vote for a page that is slop, against one that is real work.",
            "dark",
        ),
        "useful" => (
            "Useful",
            "Pages that do what they promise: documentation, references, first-hand writing, \
             working tools, answers that answer. Marks results worth opening first.",
            "grey",
        ),
        "transphobic" => (
            "Transphobic",
            "Pages that deny trans people their identity or their rights: deliberate misgendering \
             or deadnaming, \"gender critical\" campaigning, calls to keep trans people out of \
             public life, promotion of conversion practices, or harassment of trans people. \
             Disagreeing on a policy is not enough; the page has to be against trans people as \
             such. Marked red so a reader knows before clicking.",
            "red",
        ),
        "trans-friendly" => (
            "Trans-friendly",
            "Pages by trans people, or by allies, that treat trans people as who they say they \
             are: support groups and resources, writing that uses people's names and pronouns, \
             organisations that stand up for trans rights, places where trans people are safe. \
             Marked green so a reader finds them quickly.",
            "green",
        ),
        _ => return None,
    })
}
