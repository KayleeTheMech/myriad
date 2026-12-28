//! The tag and allowlist forms of a result (D0079), and the queue behind them: the
//! consent page and dialog, the batch mode's queue and the submission (D0079, D0076).
//! Every POST checks a CSRF token bound to the visitor cookie first, so a refused form reaches
//! the engine with nothing. The engine does the work; the web forwards exactly the fields of the
//! engine's contract. The browser signs queued tags with `static/js/tagger.js`; the engine
//! checks the signatures, the web passes them on.

use std::collections::HashMap;

use askama::Template;
use axum::{
    Extension, Form, Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use common::{Tag, TagDirection};

use crate::{
    account::issuer_key,
    csrf::{TOKEN_HEADER, Visitor},
    filter_info::{FilterInfo, filters_path},
    format::day_text,
    notice::{engine_message, forbidden, notice, refused, unreachable},
    render::render,
    search::result_fragment,
    session,
    state::{AppState, admitted},
};

/// Seconds the engine holds a vote before sending it to the maintainer, as `HOLD_SECS` in
/// `static/js/tagging.js`; a vote from a form without the script is held the same way.
const HOLD_SECS: u32 = 15;

/// Tags per submission: the engine's `POST /tags/submit` refuses more (413), so a page offers
/// the first this many and the rest go with the next click (D0079).
const SUBMIT_TAGS: usize = 100;

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct TagForm {
    csrf: String,
    url: String,
    filter: String,
    action: String,
    back: String,
    /// The rest is `static/js/tagging.js`'s alone (D0079), taken only with the header
    /// token: the hold in seconds, and the browser's signature of the tag with its day and
    /// certificate (JSON).
    hold_secs: String,
    day: String,
    certificate: String,
    signature: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct AllowlistForm {
    csrf: String,
    url: String,
    back: String,
}

/// What the engine's `POST /tags` answers (D0079).
#[derive(Deserialize)]
struct Tagged {
    send_at: Option<u64>,
    #[serde(default = "yes")]
    consented: bool,
}

impl Default for Tagged {
    fn default() -> Self {
        Tagged {
            send_at: None,
            consented: true,
        }
    }
}

/// `POST /tag`: one button of a result's tag form, forwarded to the engine's `POST /tags`.
/// The script's answer, the result's fragment, carries the engine's hold in `X-Tag-Send-At` and
/// whether the maintainer has this browser's consent in `X-Tag-Consented` and the configured
/// probation in `X-Tag-Probation-Days` when there is one.
pub(crate) async fn tag(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<TagForm>,
) -> Response {
    let (script, token) = sent_token(&headers, &form.csrf);
    if !state.csrf.check(&visitor, "tag", token) {
        return forbidden(&state).await;
    }
    if !is_page_url(&form.url)
        || form.filter.is_empty()
        || !["belongs", "does_not_belong", "untag"].contains(&form.action.as_str())
    {
        return notice(
            &state,
            StatusCode::BAD_REQUEST,
            "The tag form is incomplete.",
        )
        .await;
    }
    let mut body = json!({
        "url": form.url,
        "filter": form.filter,
        "action": form.action,
    });
    let (field, value) = caller(&visitor);
    body[field] = json!(value);
    if script {
        let Some(fields) = script_fields(&form) else {
            return (StatusCode::BAD_REQUEST, "malformed hold or signature").into_response();
        };
        body.as_object_mut()
            .expect("a JSON object literal")
            .extend(fields);
    } else {
        // Nobody confirms a vote without the script, so the engine sends it by itself.
        body["hold_secs"] = json!(HOLD_SECS);
    }
    // Only what reaches the engine counts.
    if let Err(response) = within_write_limit(&state, script).await {
        return *response;
    }
    match state.engine_post("tags", &body).await {
        Ok(reply) if reply.status.is_success() => {
            let back = local_path(&form.back);
            let tagged: Tagged = serde_json::from_str(&reply.body).unwrap_or_default();
            if !script {
                // A first vote to a maintainer waits for its consent: the full consent page.
                if !tagged.consented && form.action != "untag" {
                    let groups = state
                        .engine_get::<Vec<PendingGroup>>(&pending_path(&visitor))
                        .await;
                    let waiting = groups.iter().flatten().find(|group| {
                        !group.consented && group.tags.iter().any(|q| q.tag.filter == form.filter)
                    });
                    if let Some(group) = waiting {
                        return consent_page(&state, &visitor, group).await;
                    }
                }
                return Redirect::to(&tagged_back(back, &form)).into_response();
            }
            let mut response = result_fragment(&state, &visitor, &headers, &form.url, back).await;
            let headers = response.headers_mut();
            if let Some(send_at) = tagged.send_at {
                headers.insert("x-tag-send-at", send_at.into());
            }
            let consented = if tagged.consented { "true" } else { "false" };
            headers.insert("x-tag-consented", HeaderValue::from_static(consented));
            if let Some(days) = state.tag_probation_days {
                headers.insert("x-tag-probation-days", days.into());
            }
            response
        }
        // The script shows the engine's reason in its toast (a 403 for a signed vote: the
        // certificate is no longer active); the marker tells it from the web's own refusals.
        Ok(reply) if script => {
            let (status, message) = engine_message(&reply);
            (
                status,
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                    (header::HeaderName::from_static("x-engine-refusal"), "1"),
                ],
                message,
            )
                .into_response()
        }
        Ok(reply) => refused(&state, &reply).await,
        Err(err) => unreachable(&state, &err).await,
    }
}

/// `POST /allowlist`: forwarded to the engine's `POST /allowlist`.
pub(crate) async fn allowlist(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<AllowlistForm>,
) -> Response {
    let (script, token) = sent_token(&headers, &form.csrf);
    if !state.csrf.check(&visitor, "allowlist", token) {
        return forbidden(&state).await;
    }
    if !is_page_url(&form.url) {
        return notice(
            &state,
            StatusCode::BAD_REQUEST,
            "The allowlist form is incomplete.",
        )
        .await;
    }
    if let Err(response) = within_write_limit(&state, script).await {
        return *response;
    }
    match state
        .engine_post("allowlist", &json!({ "url": form.url }))
        .await
    {
        Ok(reply) if reply.status.is_success() => {
            let back = local_path(&form.back);
            if script {
                result_fragment(&state, &visitor, &headers, &form.url, back).await
            } else {
                Redirect::to(back).into_response()
            }
        }
        Ok(reply) => refused(&state, &reply).await,
        Err(err) => unreachable(&state, &err).await,
    }
}

/// Counts a tag, allowlist or submit action from the request's client (`MYRIAD_TRUSTED_PROXIES`'
/// client address); `Err` with the 429 to answer once it is over the write limit. The script
/// gets plain text for its toast, a form the notice page.
pub(crate) async fn within_write_limit(
    state: &AppState,
    script: bool,
) -> Result<(), Box<Response>> {
    if admitted(&state.writes) {
        return Ok(());
    }
    let message =
        "Too many tag actions from this address in the last minute. Wait a moment and try again.";
    Err(Box::new(if script {
        (StatusCode::TOO_MANY_REQUESTS, message).into_response()
    } else {
        notice(state, StatusCode::TOO_MANY_REQUESTS, message).await
    }))
}

/// The token a tag or allowlist POST is checked with, and whether the script sent it: then only
/// the header counts and the answer is the result's fragment instead of a redirect.
fn sent_token<'a>(headers: &'a HeaderMap, field: &'a str) -> (bool, &'a str) {
    match headers.get(TOKEN_HEADER) {
        Some(value) => (true, value.to_str().unwrap_or_default()),
        None => (false, field),
    }
}

/// The script's fields of a tag as the engine's `POST /tags` takes them; `None` when they are
/// malformed or only some of the signature's three came.
fn script_fields(form: &TagForm) -> Option<serde_json::Map<String, Value>> {
    let mut fields = serde_json::Map::new();
    if !form.hold_secs.is_empty() {
        let hold: u32 = form.hold_secs.parse().ok().filter(|hold| *hold <= 300)?;
        fields.insert("hold_secs".to_owned(), json!(hold));
    }
    match (
        form.day.as_str(),
        form.certificate.as_str(),
        form.signature.as_str(),
    ) {
        ("", "", "") => {}
        (_, _, _) if form.action == "untag" => return None,
        (day, certificate, signature) if !day.is_empty() && !signature.is_empty() => {
            let day: u32 = day.parse().ok()?;
            let certificate: Value = serde_json::from_str(certificate).ok()?;
            if !certificate.is_object() {
                return None;
            }
            fields.insert("day".to_owned(), json!(day));
            fields.insert("certificate".to_owned(), certificate);
            fields.insert("signature".to_owned(), json!(signature));
        }
        _ => return None,
    }
    Some(fields)
}

/// An answer without the field (an older engine) asks for no consent dialog.
fn yes() -> bool {
    true
}

/// Redirect targets come from a hidden field, so only a local path is followed: one `/`, then
/// printable characters, no backslash (browsers read `/\` like `//`).
fn local_path(back: &str) -> &str {
    let plain = back.bytes().all(|b| b.is_ascii_graphic()) && !back.contains('\\');
    if plain && back.starts_with('/') && !back.starts_with("//") {
        back
    } else {
        "/"
    }
}

/// `back` with the filter, the page's id and the action just cast added when it is a results
/// page, so the page can name the page voted on, confirm the vote and (for a "belongs") say what
/// the tag does; `back` as it was otherwise.
fn tagged_back(back: &str, form: &TagForm) -> String {
    let Ok(mut url) = reqwest::Url::parse(&format!("http://web.invalid{back}")) else {
        return back.to_owned();
    };
    let Ok(id) = common::page_id(&form.url) else {
        return back.to_owned();
    };
    if url.path() != "/search" {
        return back.to_owned();
    }
    // The page this form sits on may carry an earlier vote's marks: they are replaced.
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| !name.starts_with("tagged"))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(kept)
        .append_pair("tagged", &form.filter)
        .append_pair("tagged_id", &id)
        .append_pair("tagged_action", &form.action);
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

fn is_page_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[derive(Template)]
#[template(path = "tags/consent.html")]
struct ConsentPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    maintainer: String,
    /// The maintainer as a person is told: its public address.
    shown: String,
    /// The first [`SUBMIT_TAGS`]: exactly what the button sends.
    tags: Vec<TagRow>,
    /// Queued tags beyond those, sent with a later submission.
    more: usize,
    token: String,
    /// The node's issuer key; `static/js/tagger.js` signs only with a key it certified. `None`
    /// when the engine did not answer: the page says so and its button is disabled, so no
    /// tagger is sent anonymous without seeing it (D0079).
    issuer_key: Option<String>,
}

/// The consent page's content alone, for the results page's `<dialog>` (D0079): what
/// is shown is what the Confirm button sends.
#[derive(Template)]
#[template(path = "tags/consent_fragment.html")]
struct ConsentFragment {
    maintainer: String,
    shown: String,
    tags: Vec<TagRow>,
    more: usize,
    token: String,
    issuer_key: Option<String>,
}

/// What a submission without the script did, in words.
#[derive(Template)]
#[template(path = "tags/sent.html")]
struct SentPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    /// Whether the maintainer took anything.
    taken: bool,
    text: String,
}

/// One tag of the caller's queue (D0079): signed already when the browser signed it
/// at tagging time, held while the engine waits to send it.
#[derive(Deserialize)]
pub(crate) struct Queued {
    #[serde(flatten)]
    pub(crate) tag: Tag,
    #[serde(default)]
    send_at: Option<u64>,
}

struct TagRow {
    id: String,
    filter: String,
    direction: &'static str,
    day: String,
    /// The direction and day as on the wire, for the script that signs the tag.
    wire_direction: &'static str,
    wire_day: u32,
    /// Signed at tagging time: it goes as it is, the script signs it no second time.
    signed: bool,
    /// The host's name of the filter, which the script signs over; the filter's node name
    /// unless the node names it apart.
    host_filter: String,
}

impl From<&Queued> for TagRow {
    fn from(queued: &Queued) -> Self {
        let tag = &queued.tag;
        let (direction, wire_direction) = match tag.direction {
            TagDirection::Belongs => ("belongs", "belongs"),
            TagDirection::DoesNotBelong => ("does not belong", "does_not_belong"),
        };
        TagRow {
            id: tag.id.clone(),
            filter: tag.filter.clone(),
            direction,
            day: format!("{} ({})", tag.day, day_text(tag.day)),
            wire_direction,
            wire_day: tag.day,
            signed: tag.signature.is_some(),
            host_filter: tag.filter.clone(),
        }
    }
}

/// One entry of the engine's `GET /tags/pending`.
#[derive(Deserialize)]
struct PendingGroup {
    maintainer: String,
    consented: bool,
    /// The caller's queue for this maintainer.
    #[serde(default)]
    tags: Vec<Queued>,
}

impl PendingGroup {
    /// The rows a submission sends: the caller's first [`SUBMIT_TAGS`], and how many stay
    /// queued. `hosts` maps a node name to its host's name.
    fn rows(&self, hosts: &HashMap<String, String>) -> (Vec<TagRow>, usize) {
        let sent = self.tags.iter().take(SUBMIT_TAGS);
        let mut tags: Vec<TagRow> = sent.map(TagRow::from).collect();
        let more = self.tags.len().saturating_sub(SUBMIT_TAGS);
        for row in &mut tags {
            if let Some(host) = hosts.get(&row.filter) {
                row.host_filter.clone_from(host);
            }
        }
        (tags, more)
    }
}

/// What a submission did, for the page after it: the tags are with the maintainer and, when
/// the probation is known, when a signed vote counts as a vote. Facts only, no promise about
/// verdicts, which need other voters too.
fn outcome_text(
    accepted: usize,
    rejected: usize,
    signed: bool,
    probation_days: Option<u32>,
) -> String {
    let mut text = if accepted == 0 {
        "Nothing was taken by the maintainer.".to_owned()
    } else {
        match (signed, probation_days) {
            (false, _) => {
                "Sent as an anonymous report. Register with an invite to vote.".to_owned()
            }
            (true, Some(0)) => "Your vote was signed and sent. It counts as a vote now.".to_owned(),
            (true, Some(days)) => format!(
                "Your vote was signed and sent. It counts as a report for the first {days} day{}, then as a vote.",
                if days == 1 { "" } else { "s" }
            ),
            (true, None) => "Your vote was signed and sent.".to_owned(),
        }
    };
    if rejected > 0 {
        text.push_str(&format!(
            " The maintainer rejected {rejected}, for example for a replaced certificate; they are not queued any more."
        ));
    }
    text
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct SubmitForm {
    csrf: String,
    maintainer: String,
    /// `yes` from the consent page's button.
    confirm: String,
    /// The browser's certificate and its signed tags, both JSON, filled by
    /// `static/js/tagger.js`; empty without a script or a key, which makes the submission
    /// anonymous.
    certificate: String,
    signed: String,
}

/// What the engine's `POST /tags/submit` answers.
#[derive(Deserialize)]
struct Submitted {
    accepted: usize,
    rejected: usize,
}

#[derive(Deserialize)]
pub(crate) struct ConsentParams {
    maintainer: String,
}

/// `POST /tags/submit`. A maintainer that has not been consented to yet gets the consent page
/// instead; the engine is called only once the form comes back with `confirm=yes`. The engine
/// checks the browser's signatures; the web only passes them on. A script (`Accept: text/plain`)
/// gets the counts as JSON, a form a page that says what was done.
pub(crate) async fn submit(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<SubmitForm>,
) -> Response {
    if !state.csrf.check(&visitor, "submit", &form.csrf) {
        return forbidden(&state).await;
    }
    let Some(mut body) = submit_body(&form) else {
        return notice(
            &state,
            StatusCode::BAD_REQUEST,
            "The signed tags are incomplete. Reload the page and try again.",
        )
        .await;
    };
    let (field, value) = caller(&visitor);
    body[field] = json!(value);
    let groups: Vec<PendingGroup> = match state.engine_get(&pending_path(&visitor)).await {
        Ok(groups) => groups,
        Err(err) => return unreachable(&state, &err).await,
    };
    let Some(group) = groups.iter().find(|g| g.maintainer == form.maintainer) else {
        return notice(
            &state,
            StatusCode::NOT_FOUND,
            "No tags are waiting for that maintainer.",
        )
        .await;
    };
    if !group.consented && form.confirm != "yes" {
        return consent_page(&state, &visitor, group).await;
    }
    let script = wants_plain_text(&headers);
    if let Err(response) = within_write_limit(&state, script).await {
        return *response;
    }
    match state.engine_post("tags/submit", &body).await {
        Ok(reply) if reply.status.is_success() => {
            // Anonymous: unsigned tags when the browser sent no key.
            let signed = !form.certificate.trim().is_empty()
                || group
                    .tags
                    .iter()
                    .take(SUBMIT_TAGS)
                    .all(|queued| queued.tag.signature.is_some());
            let done = serde_json::from_str::<Submitted>(&reply.body).ok();
            if script {
                let (accepted, rejected) = done.map_or((0, 0), |d| (d.accepted, d.rejected));
                return Json(
                    json!({ "accepted": accepted, "rejected": rejected, "signed": signed }),
                )
                .into_response();
            }
            let (taken, text) = match done {
                Some(done) => (
                    done.accepted > 0,
                    outcome_text(
                        done.accepted,
                        done.rejected,
                        signed,
                        state.tag_probation_days,
                    ),
                ),
                None => (true, "Your tags were sent to the maintainer.".to_owned()),
            };
            let defaults = state.switch_defaults().await;
            render(
                StatusCode::OK,
                &SentPage {
                    query: String::new(),
                    local_only: defaults.is_some_and(|d| d.local_only),
                    low_trust: defaults.is_some_and(|d| d.low_trust),
                    defaults_known: defaults.is_some(),
                    taken,
                    text,
                },
            )
        }
        // The batch Send asks for plain text (`Accept`) to show the engine's reason in a toast;
        // the marker tells it from the web's own refusals.
        Ok(reply) if script => {
            let (status, message) = engine_message(&reply);
            (
                status,
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                    (header::HeaderName::from_static("x-engine-refusal"), "1"),
                ],
                message,
            )
                .into_response()
        }
        Ok(reply) => refused(&state, &reply).await,
        Err(err) => unreachable(&state, &err).await,
    }
}

fn wants_plain_text(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.starts_with("text/plain"))
}

/// `GET /tags/consent?maintainer=`: the consent page's content alone, for the results page's
/// dialog (D0079, D0079). 404 when nothing waits for that maintainer.
pub(crate) async fn consent_fragment(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Query(params): Query<ConsentParams>,
) -> Response {
    let path = pending_path(&visitor);
    let (groups, issuer_key, names) = tokio::join!(
        state.engine_get::<Vec<PendingGroup>>(&path),
        issuer_key(&state),
        filter_names(&state),
    );
    let groups = match groups {
        Ok(groups) => groups,
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let Some(group) = groups.iter().find(|g| g.maintainer == params.maintainer) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (tags, more) = group.rows(&names.hosts);
    render(
        StatusCode::OK,
        &ConsentFragment {
            maintainer: group.maintainer.clone(),
            shown: names.shown(&group.maintainer),
            tags,
            more,
            token: state.csrf.token(&visitor, "submit"),
            issuer_key,
        },
    )
}

/// `GET /tags/queue`: this browser's queue as JSON, for the batch mode's toasts (D0079).
/// The engine's answer, signatures left out.
pub(crate) async fn queue(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
) -> Response {
    let path = pending_path(&visitor);
    let (groups, names) = tokio::join!(
        state.engine_get::<Vec<PendingGroup>>(&path),
        filter_names(&state),
    );
    match groups {
        Ok(groups) => {
            let groups: Vec<Value> = groups
                .iter()
                .map(|group| {
                    let tags: Vec<Value> = group
                        .tags
                        .iter()
                        .map(|queued| {
                            json!({
                                "id": queued.tag.id,
                                "filter": queued.tag.filter,
                                "host_filter": names.hosts.get(&queued.tag.filter).unwrap_or(&queued.tag.filter),
                                "direction": queued.tag.direction,
                                "signed": queued.tag.signature.is_some(),
                                "send_at": queued.send_at,
                            })
                        })
                        .collect();
                    json!({
                        "maintainer": group.maintainer,
                        "maintainer_shown": names.shown(&group.maintainer),
                        "consented": group.consented,
                        "tags": tags,
                    })
                })
                .collect();
            Json(groups).into_response()
        }
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

/// This browser's own queued tags as (page or domain id, filter): a label it voted on shows
/// "undo" (D0079). Empty when the engine does not answer.
pub(crate) async fn own_tags(state: &AppState, visitor: &Visitor) -> Vec<(String, String)> {
    match state
        .engine_get::<Vec<PendingGroup>>(&pending_path(visitor))
        .await
    {
        Ok(groups) => groups
            .into_iter()
            .flat_map(|group| group.tags)
            .map(|queued| (queued.tag.id, queued.tag.filter))
            .collect(),
        Err(err) => {
            tracing::debug!("engine pending tags unavailable: {err}");
            Vec::new()
        }
    }
}

/// Who the engine's tag routes act for: the session's user (D0078), else this browser's visitor
/// id. As a field name and value.
pub(crate) fn caller(visitor: &Visitor) -> (&'static str, String) {
    match session::current_user() {
        Some(user) => ("user", user),
        None => ("visitor", visitor.caller_id()),
    }
}

/// The consent page for `group`, shown before its first submission.
async fn consent_page(state: &AppState, visitor: &Visitor, group: &PendingGroup) -> Response {
    let (defaults, names) = tokio::join!(state.switch_defaults(), filter_names(state));
    let (tags, more) = group.rows(&names.hosts);
    render(
        StatusCode::OK,
        &ConsentPage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            maintainer: group.maintainer.clone(),
            shown: names.shown(&group.maintainer),
            tags,
            more,
            token: state.csrf.token(visitor, "submit"),
            issuer_key: issuer_key(state).await,
        },
    )
}

/// The engine's `GET /tags/pending` for this browser's queue. The web has no user sessions (the
/// key lives in the browser), so the caller is always the visitor; signed tags go from its queue.
fn pending_path(visitor: &Visitor) -> String {
    let (field, value) = caller(visitor);
    let mut url = reqwest::Url::parse("http://web.invalid/tags/pending").expect("fixed URL");
    url.query_pairs_mut().append_pair(field, &value);
    format!("tags/pending?{}", url.query().unwrap_or_default())
}

/// What the engine's filters tell the queue's pages.
#[derive(Default)]
struct FilterNames {
    /// The host's name of each filter by node name; empty when the engine does not answer, and
    /// then a tag is signed over its node name.
    hosts: HashMap<String, String>,
    /// The public address of each filter's maintainer by the engine's maintainer value, which
    /// stays the key everywhere; a node's own filters are internal addresses there.
    public: HashMap<String, String>,
}

impl FilterNames {
    /// The maintainer as a person is told it.
    fn shown(&self, maintainer: &str) -> String {
        self.public
            .get(maintainer)
            .map_or_else(|| maintainer.to_owned(), Clone::clone)
    }
}

async fn filter_names(state: &AppState) -> FilterNames {
    match state.engine_get::<Vec<FilterInfo>>(&filters_path()).await {
        Ok(filters) => {
            let mut names = FilterNames::default();
            for filter in &filters {
                names
                    .hosts
                    .insert(filter.name.clone(), filter.host_name().to_owned());
                names
                    .public
                    .entry(filter.maintainer.clone())
                    .or_insert_with(|| filter.public_host());
            }
            names
        }
        Err(err) => {
            tracing::debug!("engine filters unavailable: {err}");
            FilterNames::default()
        }
    }
}

/// The engine's `POST /tags/submit` body: the maintainer, and the browser's certificate and
/// signed tags unchanged when the script sent both. `None` when only one came or either is no
/// JSON of the right shape.
fn submit_body(form: &SubmitForm) -> Option<Value> {
    match (form.certificate.trim(), form.signed.trim()) {
        ("", "") => Some(json!({ "maintainer": form.maintainer })),
        ("", _) | (_, "") => None,
        (certificate, signed) => {
            let certificate: Value = serde_json::from_str(certificate).ok()?;
            let signed: Value = serde_json::from_str(signed).ok()?;
            (certificate.is_object() && signed.is_array()).then(|| {
                json!({
                    "maintainer": form.maintainer,
                    "certificate": certificate,
                    "signed": signed,
                })
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_paths_are_followed() {
        assert_eq!(
            local_path("/search?q=a&local_only=true"),
            "/search?q=a&local_only=true"
        );
        for bad in [
            "",
            "search",
            "//evil.test",
            "/\\evil.test",
            "https://evil.test/",
            "/a b",
            "/a\r\nSet-Cookie: x=1",
            "/é",
        ] {
            assert_eq!(local_path(bad), "/", "{bad:?}");
        }
    }
}
