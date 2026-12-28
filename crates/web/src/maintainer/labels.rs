//! The dashboard's labels panel (D0058): the labels the node's filters service
//! hosts, created, retired and reopened through its maintainer port with the maintainer secret
//! as the bearer token. Block filters are configuration and only listed. Plain forms with a CSRF
//! token; no script.

use askama::Template;
use axum::{
    Extension, Form,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use common::{FilterInfo, Tier};

use super::{no_store, not_found};
use crate::{
    csrf::Visitor,
    filter_info::{badge_class, bounded, host_tone, use_name},
    notice::{forbidden, notice},
    poll::poll_request,
    render::render,
    state::AppState,
};

/// One entry of the filters service's maintainer `GET /filters/all`: every filter it hosts,
/// retired ones included.
#[derive(Deserialize)]
pub(crate) struct HostedFilter {
    #[serde(flatten)]
    info: FilterInfo,
    /// `active` or `retired`.
    state: String,
    /// The current release's version; absent before the first release.
    #[serde(default)]
    version: Option<u64>,
    /// Votes waiting in the maintainer's review queue for this filter, where known.
    #[serde(default)]
    pending_review: Option<u64>,
}

pub(crate) struct LabelRow {
    pub(crate) name: String,
    pub(crate) title: String,
    pub(crate) tone_class: &'static str,
    pub(crate) usage: &'static str,
    pub(crate) version: Option<u64>,
    pub(crate) pending_review: Option<u64>,
    pub(crate) retired: bool,
}

/// The panel as the dashboard shows it.
pub(crate) struct LabelsPanel {
    /// `MYRIAD_FILTERS_MAINTAINER_URL` is set.
    pub(crate) writable: bool,
    /// `None`: not configured, or the filters service did not answer.
    pub(crate) labels: Option<Vec<LabelRow>>,
    /// Block filters, shown read-only.
    pub(crate) blocks: Vec<LabelRow>,
    /// For the retire and reopen forms.
    pub(crate) token: String,
    /// Node keys the filters service's configuration pins as trusted and the root revoked;
    /// their votes are refused until the pin is removed.
    pub(crate) revoked_pins: Vec<String>,
}

const PURPOSE: &str = "maintainer-labels";

impl From<HostedFilter> for LabelRow {
    fn from(filter: HostedFilter) -> Self {
        let title = match &filter.info.title {
            Some(title) if !title.trim().is_empty() => bounded(title, common::FILTER_TITLE_CHARS),
            _ => filter.info.name.clone(),
        };
        LabelRow {
            tone_class: badge_class(host_tone(filter.info.tone.as_deref())),
            usage: use_name(filter.info.tier, None),
            name: filter.info.name,
            title,
            version: filter.version,
            pending_review: filter.pending_review,
            retired: filter.state == "retired",
        }
    }
}

/// The panel's content: the filters service's filters when it is configured and answers.
pub(crate) async fn panel(state: &AppState, visitor: &Visitor) -> LabelsPanel {
    let mut panel = LabelsPanel {
        writable: state.filters_maintainer.is_some(),
        labels: None,
        blocks: Vec::new(),
        token: state.csrf.token(visitor, PURPOSE),
        revoked_pins: Vec::new(),
    };
    let (Some(base), Some(maintainer)) = (&state.filters_maintainer, &state.maintainer) else {
        return panel;
    };
    let get = |path: &str| {
        let url = base
            .join(path)
            .expect("a fixed relative path joins a base URL, checked by `app`");
        state.http.get(url).bearer_auth(&maintainer.bearer)
    };
    let (filters, pins) = tokio::join!(
        poll_request::<Vec<HostedFilter>>(get("filters/all"), "filters service"),
        poll_request::<Vec<String>>(
            get("community/revoked-pins"),
            "filters service revoked pins"
        ),
    );
    // At most a screenful; each key bounded, as it comes from another service.
    panel.revoked_pins = pins
        .unwrap_or_default()
        .iter()
        .take(20)
        .map(|key| bounded(key, 64))
        .collect();
    if let Some(filters) = filters {
        let (labels, blocks): (Vec<HostedFilter>, Vec<HostedFilter>) = filters
            .into_iter()
            .partition(|filter| filter.info.tier != Tier::Block);
        panel.labels = Some(labels.into_iter().map(LabelRow::from).collect());
        panel.blocks = blocks.into_iter().map(LabelRow::from).collect();
    }
    panel
}

/// The form for a new label, or with `editing` the one for a hosted filter's description.
#[derive(Template)]
#[template(path = "maintainer/label.html")]
struct LabelPage {
    token: String,
    /// The filter's name when editing; `None` for a new label.
    editing: Option<String>,
    tone_class: &'static str,
    title: String,
    description: String,
    criteria: String,
    tone: String,
    tones: &'static [&'static str],
    title_chars: usize,
    text_chars: usize,
}

impl LabelPage {
    fn selected(&self, option: &str) -> bool {
        self.tone == option
    }
}

/// `GET /maintainer/labels/new`: the form for a new label, on a page that does not reload.
pub async fn new_page(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    if !maintainer.logged_in(&headers) || state.filters_maintainer.is_none() {
        return no_store(Redirect::to("/maintainer").into_response());
    }
    no_store(render(
        StatusCode::OK,
        &LabelPage {
            token: state.csrf.token(&visitor, PURPOSE),
            editing: None,
            tone_class: "",
            title: String::new(),
            description: String::new(),
            criteria: String::new(),
            tone: String::new(),
            tones: &common::TONES,
            title_chars: common::FILTER_TITLE_CHARS,
            text_chars: common::FILTER_TEXT_CHARS,
        },
    ))
}

/// `GET /maintainer/labels/{name}/edit`: a hosted filter's title, description, criteria and
/// colour in a form, filled from the filters service; block and retired filters too.
pub async fn edit_page(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    let Some(base) = &state.filters_maintainer else {
        return no_store(Redirect::to("/maintainer").into_response());
    };
    if !maintainer.logged_in(&headers) {
        return no_store(Redirect::to("/maintainer").into_response());
    }
    let url = base
        .join("filters/all")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    let request = state.http.get(url).bearer_auth(&maintainer.bearer);
    let Some(filters) = poll_request::<Vec<HostedFilter>>(request, "filters service").await else {
        return no_store(
            notice(
                &state,
                StatusCode::BAD_GATEWAY,
                "The filters service did not answer. Please try again later.",
            )
            .await,
        );
    };
    let Some(filter) = filters.into_iter().find(|filter| filter.info.name == name) else {
        return not_found(&state).await;
    };
    let info = filter.info;
    let text = |value: Option<String>| value.unwrap_or_default();
    no_store(render(
        StatusCode::OK,
        &LabelPage {
            token: state.csrf.token(&visitor, PURPOSE),
            tone_class: badge_class(host_tone(info.tone.as_deref())),
            editing: Some(info.name),
            title: text(info.title),
            description: text(info.description),
            criteria: text(info.criteria),
            tone: text(info.tone),
            tones: &common::TONES,
            title_chars: common::FILTER_TITLE_CHARS,
            text_chars: common::FILTER_TEXT_CHARS,
        },
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct EditLabel {
    csrf: String,
    title: String,
    description: String,
    criteria: String,
    tone: String,
}

/// `POST /maintainer/labels/{name}/edit`: `PUT /filters/{name}/meta` on the filters service, which
/// checks the fields (400) and signs its filter index anew.
pub async fn edit(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Form(form): Form<EditLabel>,
) -> Response {
    let (mut url, bearer) = match admitted(&state, &visitor, &headers, &form.csrf).await {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    match url.path_segments_mut() {
        Ok(mut segments) => {
            segments.pop_if_empty().extend(["filters", &name, "meta"]);
        }
        Err(()) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    let body = json!({
        "title": form.title.trim(),
        "description": form.description.trim(),
        "criteria": form.criteria.trim(),
        "tone": form.tone.trim(),
    });
    forward(&state, state.http.put(url).bearer_auth(bearer).json(&body)).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct NewLabel {
    csrf: String,
    name: String,
    title: String,
    description: String,
    criteria: String,
    tone: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct LabelAction {
    csrf: String,
}

/// The checks every labels POST passes first: a dashboard, a session, the form's token, a filters
/// service. `Err` is the answer to send instead.
async fn admitted(
    state: &AppState,
    visitor: &Visitor,
    headers: &HeaderMap,
    token: &str,
) -> Result<(reqwest::Url, String), Box<Response>> {
    let Some(maintainer) = &state.maintainer else {
        return Err(Box::new(not_found(state).await));
    };
    if !maintainer.logged_in(headers) {
        return Err(Box::new(no_store(
            Redirect::to("/maintainer").into_response(),
        )));
    }
    if !state.csrf.check(visitor, PURPOSE, token) {
        return Err(Box::new(forbidden(state).await));
    }
    let Some(base) = &state.filters_maintainer else {
        return Err(Box::new(
            notice(
                state,
                StatusCode::NOT_FOUND,
                "This web has no filters service to manage labels on (MYRIAD_FILTERS_MAINTAINER_URL).",
            )
            .await,
        ));
    };
    Ok((base.clone(), maintainer.bearer.clone()))
}

/// Sends one request to the filters service; a success returns to the dashboard, a refusal shows
/// the service's reason.
async fn forward(state: &AppState, request: reqwest::RequestBuilder) -> Response {
    let result = async {
        let response = request.send().await?;
        let status = response.status();
        Ok::<_, reqwest::Error>((status, response.text().await?))
    }
    .await;
    match result {
        Ok((status, _)) if status.is_success() => {
            no_store(Redirect::to("/maintainer").into_response())
        }
        Ok((status, text)) => {
            let reason: String = text.trim().chars().take(300).collect();
            let message = if reason.is_empty() {
                format!("The filters service refused ({status}).")
            } else {
                format!("The filters service refused: {reason}")
            };
            let status = if status.is_client_error() {
                status
            } else {
                StatusCode::BAD_GATEWAY
            };
            no_store(notice(state, status, &message).await)
        }
        Err(err) => {
            tracing::warn!("filters service request failed: {}", err.without_url());
            no_store(
                notice(
                    state,
                    StatusCode::BAD_GATEWAY,
                    "The filters service did not answer. Please try again later.",
                )
                .await,
            )
        }
    }
}

/// `POST /maintainer/labels`: a new label, `POST /filters` on the filters service. The service
/// checks name and tone (400) and a name in use (409).
pub async fn create(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<NewLabel>,
) -> Response {
    let (base, bearer) = match admitted(&state, &visitor, &headers, &form.csrf).await {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    let mut body = json!({
        "name": form.name.trim(),
        "use": "label",
        "title": form.title.trim(),
        "description": form.description.trim(),
        "tone": form.tone,
    });
    if !form.criteria.trim().is_empty() {
        body["criteria"] = Value::String(form.criteria.trim().to_owned());
    }
    let url = base
        .join("filters")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    forward(&state, state.http.post(url).bearer_auth(bearer).json(&body)).await
}

/// `POST /maintainer/labels/{name}/{retire|reopen}`: `POST /filters/{name}/{action}` on the
/// filters service.
pub async fn change(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Path((name, action)): Path<(String, String)>,
    headers: HeaderMap,
    Form(form): Form<LabelAction>,
) -> Response {
    if !["retire", "reopen"].contains(&action.as_str()) {
        return not_found(&state).await;
    }
    let (mut url, bearer) = match admitted(&state, &visitor, &headers, &form.csrf).await {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    // Segments are percent-encoded, so no name can reach another path.
    match url.path_segments_mut() {
        Ok(mut segments) => {
            segments.pop_if_empty().extend(["filters", &name, &action]);
        }
        Err(()) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
    forward(&state, state.http.post(url).bearer_auth(bearer)).await
}
