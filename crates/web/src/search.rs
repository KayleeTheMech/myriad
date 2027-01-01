//! The front page, the results page and a single result as the tag and allowlist forms
//! re-render it.

use askama::Template;
use axum::{
    Extension,
    extract::{Query, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use common::{PeerOutcome, PeerReport, SearchResponse, SearchResult};

use crate::{
    account::issuer_key,
    client::forward_client,
    csrf,
    filter_info::{FilterInfo, label_class, label_source, label_title},
    notice::notice_for_search,
    peers::{PeerRow, report_summary},
    render::render,
    roles::{Role, RoleChoice, append_roles, known_roles, role_choices, roles_of},
    session,
    state::{AppState, DEFAULTS_TIMEOUT, admitted},
    stats::StatTile,
    tagging::own_tags,
};

#[derive(Deserialize)]
pub(crate) struct SearchParams {
    #[serde(default)]
    q: String,
    local_only: Option<String>,
    low_trust: Option<String>,
    // Set by a hidden field of the form: an unchecked box then means "off", not "node default".
    submitted: Option<String>,
    /// The filter a tag form without the script just tagged on (`tagging::tag`'s redirect); the
    /// page says what that filter does.
    tagged: Option<String>,
    /// The page id and the action of that vote (`belongs`, `does_not_belong` or `untag`), so the
    /// page can name the page voted on and confirm every direction.
    tagged_id: Option<String>,
    tagged_action: Option<String>,
    /// The result page, from 1; anything else is page 1.
    page: Option<String>,
    /// Set by `static/js/search.js`: `local` asks for the local results alone, `peers` for the
    /// full page that follows them.
    first: Option<String>,
}

impl SearchParams {
    /// The page asked for, `None` for the first when the URL names none or names a bad one.
    fn page(&self) -> Option<u32> {
        let page = self.page.as_deref()?.parse::<u32>().ok()?;
        (page >= 1).then_some(page)
    }
}

#[derive(Template)]
#[template(path = "search/index.html")]
struct IndexPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    stats: Vec<StatTile>,
    /// The search form's "Ranking" radios.
    roles: Vec<RoleChoice>,
}

#[derive(Template)]
#[template(path = "search/results.html")]
struct ResultsPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    results: Vec<SearchResult>,
    /// The result page shown, from 1, and the links to its neighbours (D0047).
    page_number: u32,
    prev_path: Option<String>,
    next_path: Option<String>,
    /// Pages only low-trust peers returned, in their own section.
    low_trust_results: Vec<SearchResult>,
    /// The page holds local results alone, and `static/js/search.js` fetches the full one.
    waiting: bool,
    or_fallback: bool,
    /// "Did you mean": the engine's corrected query and the results page of it, which keeps this
    /// search's other parameters.
    suggestion: Option<(String, String)>,
    /// Up to three peers that answered, shown above the results.
    peers_shown: Vec<PeerRow>,
    /// The other peers asked or configured, behind a toggle: timeouts, errors, suspended ones and
    /// answers beyond the third.
    peers_more: Vec<PeerRow>,
    /// "3 peers, 2 answering" in place of both lists for a visitor who may not see the peers.
    peers_summary: Option<String>,
    error: Option<String>,
    /// This node's own index gave no answer, so the results are the peers' alone.
    local_index_notice: Option<&'static str>,
    /// What the filter just tagged on does (`FilterInfo::effect_line`), for a form without the
    /// script.
    tag_effect: Option<String>,
    /// What the vote just cast did, naming the page, for a form without the script.
    tag_confirmation: Option<String>,
    /// Filters the URL's `role-…` fields named that this visitor cannot choose here (a link from
    /// another node or user); the search ran without them.
    left_out: Vec<String>,
    /// The subscribed filters a result can be tagged on.
    filters: Vec<FilterInfo>,
    /// This page, as the local path the tag and allowlist forms return to.
    back: String,
    tag_token: String,
    allowlist_token: String,
    stats: Vec<StatTile>,
    /// This browser's queued tags as (id, filter): their labels offer "undo".
    own: Vec<(String, String)>,
    /// The node's issuer key: `static/js/tagging.js` signs a tag only with a key it certified.
    /// `None` when the engine did not answer; tags then go anonymous, and the toast says so.
    issuer_key: Option<String>,
    /// For the batch mode's Send, which posts `/tags/submit` per maintainer.
    submit_token: String,
    /// The search form's "Ranking" radios, as this search chose.
    roles: Vec<RoleChoice>,
}

/// Longest page title the vote's toast and confirmation show, in characters.
const PAGE_TITLE_CHARS: usize = 80;

/// A page's title as a vote names it: cut at [`PAGE_TITLE_CHARS`], the URL's host when the page
/// has no title (the text is crawled, so the caller escapes it).
fn page_title(title: &str, url: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        let host = reqwest::Url::parse(url).ok();
        return host
            .as_ref()
            .and_then(reqwest::Url::host_str)
            .unwrap_or(url)
            .to_owned();
    }
    match title.char_indices().nth(PAGE_TITLE_CHARS) {
        Some((end, _)) => format!("{}…", title[..end].trim_end()),
        None => title.to_owned(),
    }
}

/// What the vote the redirect names did, in words, naming the page by the title of the matching
/// result (its id when the results no longer hold it). `None` without a known action and filter.
fn tag_confirmation<'a>(
    params: &SearchParams,
    filters: &[FilterInfo],
    mut results: impl Iterator<Item = &'a SearchResult>,
) -> Option<String> {
    let (name, id) = (params.tagged.as_deref()?, params.tagged_id.as_deref()?);
    if !filters.iter().any(|filter| filter.name == name) {
        return None;
    }
    let page = match results.find(|result| common::page_id(&result.url).is_ok_and(|p| p == id)) {
        Some(result) => page_title(&result.title, &result.url),
        None => id.to_owned(),
    };
    let title = label_title(filters, name);
    match params.tagged_action.as_deref()? {
        "belongs" => Some(format!("{page}: you voted that it belongs to {title}.")),
        "does_not_belong" => Some(format!("{page}: you voted that {title} is wrong for it.")),
        "untag" => Some(format!("{page}: your vote on {title} is taken back.")),
        _ => None,
    }
}

/// One result as the results page renders it, from the same template, for a tag or allowlist
/// action sent by `static/js/tagging.js`.
#[derive(Template)]
#[template(path = "search/result.html")]
struct ResultFragment {
    result: SearchResult,
    filters: Vec<FilterInfo>,
    back: String,
    tag_token: String,
    allowlist_token: String,
    own: Vec<(String, String)>,
}

/// What `result.html` asks of the page it is rendered in, the results page or one result alone.
trait TagMenus {
    fn filters(&self) -> &[FilterInfo];
    fn own(&self) -> &[(String, String)];

    fn label_class(&self, name: &str) -> &'static str {
        label_class(self.filters(), name)
    }

    fn label_source(&self, name: &str) -> Option<String> {
        label_source(self.filters(), name)
    }

    fn label_title(&self, name: &str) -> String {
        label_title(self.filters(), name)
    }

    /// The result's title for a vote's toast: cut, the URL's host when there is none.
    fn page_title(&self, result: &SearchResult) -> String {
        page_title(&result.title, &result.url)
    }

    /// Only page URLs get a link and tag forms.
    fn taggable(&self, url: &str) -> bool {
        url.starts_with("http://") || url.starts_with("https://")
    }

    /// The id a tag on `url` names; `None` for a URL without one.
    fn page_id(&self, url: &str) -> Option<String> {
        common::page_id(url).ok()
    }

    /// A label of a filter this node subscribes to, which can be voted on.
    fn subscribed(&self, name: &str) -> bool {
        self.filters().iter().any(|filter| filter.name == name)
    }

    /// The host's name of the node's filter `name`, which the browser signs.
    fn host_name_of<'a>(&'a self, name: &'a str) -> &'a str {
        self.filters()
            .iter()
            .find(|filter| filter.name == name)
            .map_or(name, FilterInfo::host_name)
    }

    fn maintainer_of(&self, name: &str) -> &str {
        self.filters()
            .iter()
            .find(|filter| filter.name == name)
            .map_or("", |filter| filter.maintainer.as_str())
    }

    /// [`Self::maintainer_of`] as a person is told it: the public address.
    fn maintainer_shown_of(&self, name: &str) -> String {
        self.filters()
            .iter()
            .find(|filter| filter.name == name)
            .map_or_else(String::new, FilterInfo::public_host)
    }

    /// This browser has a tag on `url` and `filter` in its queue.
    fn is_own(&self, url: &str, filter: &str) -> bool {
        self.page_id(url).is_some_and(|id| {
            self.own()
                .iter()
                .any(|(own, on)| *own == id && on == filter)
        })
    }

    /// The subscribed filters `result` carries no label of: the tag menu's "belongs" buttons.
    fn missing(&self, result: &SearchResult) -> Vec<&FilterInfo> {
        self.filters()
            .iter()
            .filter(|filter| !result.labels.contains(&filter.name))
            .collect()
    }
}

impl TagMenus for ResultsPage {
    fn filters(&self) -> &[FilterInfo] {
        &self.filters
    }

    fn own(&self) -> &[(String, String)] {
        &self.own
    }
}

impl TagMenus for ResultFragment {
    fn filters(&self) -> &[FilterInfo] {
        &self.filters
    }

    fn own(&self) -> &[(String, String)] {
        &self.own
    }
}

/// Why the engine gave no results.
pub(crate) enum Searched {
    /// A 4xx with the engine's plain-text reason, shown to the user.
    Refused(StatusCode, String),
    /// Unreachable, 5xx or not a search response.
    Failed(reqwest::Error),
}

pub(crate) async fn index(State(state): State<AppState>) -> Response {
    let (defaults, stats, filters) =
        tokio::join!(state.switch_defaults(), state.stats(), state.filters(),);
    render(
        StatusCode::OK,
        &IndexPage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            stats,
            roles: role_choices(&filters.unwrap_or_default(), &[]),
        },
    )
}

/// The paths of the previous and the next results page of `base` (the search without a page), for
/// the pages that exist. The form's `submitted` marker stays, so an unticked box keeps meaning
/// "off" on the next page.
fn neighbours(
    base: &str,
    submitted: Option<&str>,
    page_number: u32,
    has_next: bool,
    has_prev_page: bool,
) -> (Option<String>, Option<String>) {
    let base = match submitted {
        Some(marker) => {
            let mut url = reqwest::Url::parse(&format!("http://web.invalid{base}"))
                .expect("a path made here");
            url.query_pairs_mut().append_pair("submitted", marker);
            format!("{}?{}", url.path(), url.query().unwrap_or_default())
        }
        None => base.to_owned(),
    };
    let prev =
        (page_number > 1 && has_prev_page).then(|| with_page(base.clone(), Some(page_number - 1)));
    let next = has_next.then(|| with_page(base.clone(), Some(page_number + 1)));
    (prev, next)
}

/// The line saying what a vote on the filter just tagged does, shown after a "belongs" vote.
fn tag_effect(params: &SearchParams, filters: &[FilterInfo]) -> Option<String> {
    params
        .tagged
        .as_deref()
        .filter(|_| matches!(params.tagged_action.as_deref(), None | Some("belongs")))
        .and_then(|tagged| {
            let filter = filters.iter().find(|filter| filter.name == tagged)?;
            filter.effect_line()
        })
}

/// `GET /search`. A search another site started (a link, an image tag, a form) runs local only:
/// shared links still work, but no foreign page can make this node send a query of its choosing
/// to its peers. Searching again from the page asks the peers.
pub(crate) async fn search(
    State(state): State<AppState>,
    Extension(visitor): Extension<csrf::Visitor>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
    RawQuery(raw): RawQuery,
) -> Response {
    if !admitted(&state.searches) {
        // The form comes back refilled, so the visitor retries without retyping; no search runs.
        let submitted = params.submitted.is_some();
        return notice_for_search(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many searches from this address in the last minute. Wait a moment and try again.",
            &params.q,
            switch(params.local_only.as_deref(), submitted, None),
            switch(params.low_trust.as_deref(), submitted, None),
        );
    }
    let asked = reqwest::Url::parse(&format!("http://web.invalid/?{}", raw.unwrap_or_default()))
        .map(|url| roles_of(url.query_pairs()))
        .unwrap_or_default();
    let submitted = params.submitted.is_some();
    let cross_site = common::local_host::is_cross_site(&headers);
    // The filters are read before the search, to know which choices this visitor can make; as
    // short a wait as the defaults', so a hung engine costs the search little more.
    let (defaults, filters) = tokio::join!(
        state.switch_defaults(),
        tokio::time::timeout(DEFAULTS_TIMEOUT, state.filters())
    );
    let filters = filters_or_none(filters);
    let (roles, left_out) = known_roles(asked, &filters);
    let searched = async {
        let local_only = if cross_site {
            Some(true)
        } else {
            switch(
                params.local_only.as_deref(),
                submitted,
                defaults.map(|d| d.local_only),
            )
        };
        let low_trust = switch(
            params.low_trust.as_deref(),
            submitted,
            defaults.map(|d| d.low_trust),
        );
        // Only a first page that would ask peers has anything to show ahead of them.
        let follow_up = !cross_site && params.first.as_deref() == Some("peers");
        let waiting = params.first.as_deref() == Some("local")
            && local_only != Some(true)
            && params.page().unwrap_or(1) == 1;
        let searched = query_engine(
            &state,
            &params.q,
            if waiting { Some(true) } else { local_only },
            low_trust,
            &roles,
            params.page(),
            follow_up,
        )
        .await;
        (defaults.is_some(), local_only, low_trust, waiting, searched)
    };
    let ((defaults_known, local_only, low_trust, waiting, searched), stats, own, issuer_key) = tokio::join!(
        searched,
        state.stats(),
        own_tags(&state, &visitor),
        issuer_key(&state),
    );
    let (mut status, mut response, mut error) = answer_of(searched);
    // A refused search would be refused again: there is nothing to wait for.
    let waiting = waiting && !status.is_client_error();
    if waiting {
        // A failed local search is not the answer yet; the full page decides.
        if status == StatusCode::BAD_GATEWAY {
            (status, error) = (StatusCode::OK, None);
        }
        response.peers.clear();
    }
    // The page the engine served (a page past the end may come back as the last one).
    let page_number = response
        .page
        .and_then(|page| u32::try_from(page).ok())
        .or(params.page())
        .unwrap_or(1)
        .max(1);
    let base = results_path(&params.q, local_only, low_trust, &roles);
    let (prev_path, next_path) = neighbours(
        &base,
        params.submitted.as_deref(),
        page_number,
        response.has_next && error.is_none(),
        error.is_none(),
    );
    let (mut peers_shown, mut peers_more) = split_peers(response.peers);
    let any_peers = !(peers_shown.is_empty() && peers_more.is_empty());
    // A session, peer details shown for a login or the browser's own queued tags make the page
    // this visitor's alone: no shared cache may hand it to the next one.
    let user_specific = session::current_user().is_some()
        || !own.is_empty()
        || (any_peers && !state.peers_public && state.peers_visible(&headers));
    // Addresses and trust follow `MYRIAD_PEERS_SHOWN_TO`, as on `/peers`: others get the counts.
    let peers_summary = if !state.peers_visible(&headers) && any_peers {
        let all: Vec<PeerRow> = peers_shown.drain(..).chain(peers_more.drain(..)).collect();
        Some(report_summary(&all))
    } else {
        None
    };
    let tag_confirmation = tag_confirmation(
        &params,
        &filters,
        response.results.iter().chain(&response.low_trust),
    );
    let suggestion = response
        .suggestion
        .filter(|suggestion| !suggestion.trim().is_empty() && *suggestion != params.q)
        .map(|suggestion| {
            let path = results_path(&suggestion, local_only, low_trust, &roles);
            (suggestion, path)
        });
    let tag_effect = tag_effect(&params, &filters);
    let mut page = render(
        status,
        &ResultsPage {
            back: marked(with_page(base, Some(page_number)), waiting),
            page_number,
            prev_path,
            next_path,
            suggestion,
            roles: role_choices(&filters, &roles),
            query: params.q,
            local_only: local_only.unwrap_or(false),
            low_trust: low_trust.unwrap_or(false),
            defaults_known,
            results: response.results,
            low_trust_results: response.low_trust,
            waiting,
            or_fallback: response.or_fallback,
            peers_shown,
            peers_more,
            peers_summary,
            error,
            local_index_notice: response.local_index.map(local_index_notice),
            tag_effect,
            tag_confirmation,
            left_out,
            filters,
            tag_token: state.csrf.token(&visitor, "tag"),
            allowlist_token: state.csrf.token(&visitor, "allowlist"),
            stats,
            own,
            issuer_key,
            submit_token: state.csrf.token(&visitor, "submit"),
        },
    );
    if user_specific {
        page.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    page
}

/// The result for `result_url` as the results page `back` now shows it, after a tag or allowlist
/// action sent by `static/js/tagging.js`. The search runs again as a reload would (the engine
/// keeps peers' answers in its cache), so the fragment cannot differ from the reloaded page. 204
/// when that page no longer shows the result; the plain form's redirect when `back` is no
/// results page or the search fails, so the script reloads.
pub(crate) async fn result_fragment(
    state: &AppState,
    visitor: &csrf::Visitor,
    headers: &HeaderMap,
    result_url: &str,
    back: &str,
) -> Response {
    let reload = || Redirect::to(back).into_response();
    let Ok(page) = reqwest::Url::parse(&format!("http://web.invalid{back}")) else {
        return reload();
    };
    let param = |name: &str| {
        page.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let Some(query) = param("q").filter(|_| page.path() == "/search") else {
        return reload();
    };
    // `back` holds the switches as sent to the engine; one left out stays the engine's default.
    let local_only = if common::local_host::is_cross_site(headers) {
        Some(true)
    } else {
        switch(param("local_only").as_deref(), false, None)
    };
    let low_trust = switch(param("low_trust").as_deref(), false, None);
    // A vote on a page still waiting for its peers reads the local results it shows, without
    // waiting for them and without counting a search.
    let waiting = param("first").as_deref() == Some("local");
    let roles = roles_of(page.query_pairs());
    // The result page `back` names: a vote on page 2 reloads page 2.
    let result_page = param("page")
        .and_then(|page| page.parse::<u32>().ok())
        .filter(|page| *page >= 1);
    let (searched, filters, own) = tokio::join!(
        query_engine(
            state,
            &query,
            if waiting { Some(true) } else { local_only },
            low_trust,
            &roles,
            result_page,
            waiting,
        ),
        state.filters(),
        own_tags(state, visitor),
    );
    // Without the node's own index a result may be missing for that alone, not for the action:
    // the reloaded page says so instead of the result vanishing.
    let Some(response) = searched.ok().filter(|r| r.local_index.is_none()) else {
        return reload();
    };
    let mut shown = response.results.into_iter().chain(response.low_trust);
    let Some(result) = shown.find(|result| result.url == result_url) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    render(
        StatusCode::OK,
        &ResultFragment {
            result,
            filters: filters.unwrap_or_default(),
            back: marked(
                with_page(
                    results_path(&query, local_only, low_trust, &roles),
                    result_page,
                ),
                waiting,
            ),
            tag_token: state.csrf.token(visitor, "tag"),
            allowlist_token: state.csrf.token(visitor, "allowlist"),
            own,
        },
    )
}

/// Without the filters the results still show, only without tag forms.
fn filters_or_none(
    filters: Result<Result<Vec<FilterInfo>, reqwest::Error>, tokio::time::error::Elapsed>,
) -> Vec<FilterInfo> {
    match filters {
        Ok(Ok(filters)) => filters,
        Ok(Err(err)) => {
            tracing::debug!("engine filters unavailable: {err}");
            Vec::new()
        }
        Err(_) => {
            tracing::debug!("engine filters unavailable: timed out");
            Vec::new()
        }
    }
}

/// The page's status, the engine's answer and the error to show, from what the engine gave.
fn answer_of(
    searched: Result<SearchResponse, Searched>,
) -> (StatusCode, SearchResponse, Option<String>) {
    match searched {
        Ok(response) => (StatusCode::OK, response, None),
        // Such as a query over the engine's length limit; the engine's text names no query.
        Err(Searched::Refused(status, message)) => {
            (status, SearchResponse::default(), Some(message))
        }
        Err(Searched::Failed(err)) => {
            tracing::warn!("engine request failed: {err}");
            let message = "The search engine is unreachable. Please try again later.";
            (
                StatusCode::BAD_GATEWAY,
                SearchResponse::default(),
                Some(message.to_owned()),
            )
        }
    }
}

/// `path` (a results path) for result page `page`; the first page has no `page` field.
fn with_page(mut path: String, page: Option<u32>) -> String {
    if let Some(page) = page.filter(|page| *page > 1) {
        path.push_str(&format!("&page={page}"));
    }
    path
}

/// `back` of a page still waiting for its peers, for `result_fragment`.
fn marked(mut back: String, waiting: bool) -> String {
    if waiting {
        back.push_str("&first=local");
    }
    back
}

/// The notice above the results when this node's own index gave no answer.
fn local_index_notice(outcome: PeerOutcome) -> &'static str {
    match outcome {
        PeerOutcome::Timeout => {
            "The index of this node did not answer in time; these results come from its peers only."
        }
        _ => "The index of this node is busy or failed; these results come from its peers only.",
    }
}

/// Up to three answering peers to show above the results, and all the others.
fn split_peers(peers: Vec<PeerReport>) -> (Vec<PeerRow>, Vec<PeerRow>) {
    let (mut shown, mut more) = (Vec::new(), Vec::new());
    for peer in peers {
        if peer.outcome == PeerOutcome::Answered && shown.len() < 3 {
            shown.push(PeerRow::from(peer));
        } else {
            more.push(PeerRow::from(peer));
        }
    }
    (shown, more)
}

pub(crate) async fn query_engine(
    state: &AppState,
    query: &str,
    local_only: Option<bool>,
    low_trust: Option<bool>,
    roles: &[Role],
    page: Option<u32>,
    follow_up: bool,
) -> Result<SearchResponse, Searched> {
    let mut url = state.engine_url("search");
    url.query_pairs_mut().append_pair("q", query);
    if follow_up {
        url.query_pairs_mut().append_pair("follow_up", "true");
    }
    append_switches(&mut url, local_only, low_trust);
    append_roles(&mut url, roles);
    if let Some(page) = page {
        url.query_pairs_mut().append_pair("page", &page.to_string());
    }
    // The user's own filters apply to their results (D0078).
    if let Some(user) = session::current_user() {
        url.query_pairs_mut().append_pair("user", &user);
    }
    let result: Result<Result<SearchResponse, Searched>, reqwest::Error> = async {
        let response = forward_client(state.http.get(url)).send().await?;
        let status = response.status();
        if status.is_client_error() {
            let text: String = response.text().await?.trim().chars().take(300).collect();
            let message = if text.is_empty() {
                format!("The search engine refused the search ({status}).")
            } else {
                format!("The search engine refused the search: {text}.")
            };
            return Ok(Err(Searched::Refused(status, message)));
        }
        Ok(Ok(response.error_for_status()?.json().await?))
    }
    .await;
    // The URL carries the query, which must never reach logs (D0006).
    result.unwrap_or_else(|err| Err(Searched::Failed(err.without_url())))
}

/// The switch's value for this query: as given, else off for an unchecked box of a submitted
/// form, else the node default. `None` (default unknown) leaves the switch to the engine.
fn switch(value: Option<&str>, submitted: bool, default: Option<bool>) -> Option<bool> {
    match value {
        Some("true" | "1" | "on") => Some(true),
        Some("false" | "0" | "off") => Some(false),
        // Unknown values count as absent rather than failing the page.
        _ if submitted => Some(false),
        _ => default,
    }
}

/// The results page for a query, with the switches as sent to the engine, as a local path.
pub(crate) fn results_path(
    query: &str,
    local_only: Option<bool>,
    low_trust: Option<bool>,
    roles: &[Role],
) -> String {
    let mut url = reqwest::Url::parse("http://web.invalid/search").expect("fixed URL");
    url.query_pairs_mut().append_pair("q", query);
    append_switches(&mut url, local_only, low_trust);
    {
        let mut pairs = url.query_pairs_mut();
        for (name, role) in roles {
            pairs.append_pair(&format!("role-{name}"), role);
        }
    }
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

/// A switch left as `None` is not sent, so the engine applies its own default.
fn append_switches(url: &mut reqwest::Url, local_only: Option<bool>, low_trust: Option<bool>) {
    let mut pairs = url.query_pairs_mut();
    for (name, value) in [("local_only", local_only), ("low_trust", low_trust)] {
        if let Some(value) = value {
            pairs.append_pair(name, if value { "true" } else { "false" });
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{Json, Router, routing::get};
    use tokio::net::TcpListener;

    use common::SearchDefaults;

    use super::*;
    use crate::{Config, app, state::ENGINE_TIMEOUT};

    const SENTINEL: &str = "sentinel-query-7f3a";

    fn state(engine: &str) -> AppState {
        AppState::new(&Config::new(engine, "http://127.0.0.1:1"), None).unwrap()
    }

    #[test]
    fn switches_are_as_given_else_off_when_submitted_else_the_default() {
        assert_eq!(switch(Some("on"), true, Some(false)), Some(true));
        assert_eq!(switch(Some("0"), false, Some(true)), Some(false));
        assert_eq!(switch(None, true, Some(true)), Some(false));
        assert_eq!(switch(Some("maybe"), true, None), Some(false));
        assert_eq!(switch(None, false, Some(true)), Some(true));
        assert_eq!(switch(Some("maybe"), false, Some(false)), Some(false));
        assert_eq!(switch(None, false, None), None);
    }

    #[test]
    fn switches_without_a_value_are_not_sent() {
        assert_eq!(
            results_path("a b", Some(true), None, &[]),
            "/search?q=a+b&local_only=true"
        );
        assert_eq!(
            results_path("a", None, Some(false), &[]),
            "/search?q=a&low_trust=false"
        );
    }

    #[tokio::test]
    async fn a_hung_engine_is_bad_gateway_after_the_engine_timeout() {
        // Accepts connections and never answers.
        let hung = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine = format!("http://{}", hung.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = hung.accept().await {
                held.push(stream);
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = format!("http://{}", listener.local_addr().unwrap());
        let router = app(&Config::new(&engine, "http://127.0.0.1:1"), None).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let started = std::time::Instant::now();
        let response = reqwest::get(format!("{web}/search?q=a")).await.unwrap();
        let elapsed = started.elapsed();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(
            elapsed >= ENGINE_TIMEOUT && elapsed < ENGINE_TIMEOUT * 2,
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn engine_errors_do_not_carry_the_query() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unreachable = format!("http://{}", unused.local_addr().unwrap());
        drop(unused);

        let failing = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let failing_url = format!("http://{}", failing.local_addr().unwrap());
        let router = Router::new().route(
            "/search",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        tokio::spawn(async move { axum::serve(failing, router).await.unwrap() });

        for engine in [unreachable, failing_url] {
            let Err(Searched::Failed(err)) = query_engine(
                &state(&engine),
                SENTINEL,
                Some(false),
                None,
                &[],
                None,
                false,
            )
            .await
            else {
                panic!("not a failed request");
            };
            assert!(!format!("{err} {err:?}").contains(SENTINEL), "{err:?}");
        }
    }

    #[tokio::test]
    async fn an_engine_refusal_shows_its_reason_not_unreachable() {
        let engine = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine_url = format!("http://{}", engine.local_addr().unwrap());
        let router = Router::new()
            .route(
                "/search",
                get(|| async { (StatusCode::BAD_REQUEST, "query longer than 8192 bytes") }),
            )
            .route(
                "/defaults",
                get(|| async { Json(SearchDefaults::default()) }),
            );
        tokio::spawn(async move { axum::serve(engine, router).await.unwrap() });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = format!("http://{}", listener.local_addr().unwrap());
        let router = app(&Config::new(&engine_url, "http://127.0.0.1:1"), None).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let response = reqwest::get(format!("{web}/search?q={SENTINEL}"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = response.text().await.unwrap();
        assert!(body.contains("refused the search: query longer than 8192 bytes."));
        assert!(!body.contains("unreachable"), "{body}");
    }
}
