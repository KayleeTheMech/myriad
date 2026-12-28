//! The footer every page carries, and the About page it links to.

use std::sync::Arc;

use askama::Template;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};

use crate::{config::Config, render::render};

/// The operator's own links and About page text, from `MYRIAD_PROJECT_URL`, `MYRIAD_OPERATOR_CONTACT` and
/// `MYRIAD_ABOUT_HTML`.
pub(crate) struct Footer {
    project_url: Option<String>,
    contact: Option<String>,
    about_html: Option<String>,
}

impl Footer {
    pub(crate) fn new(config: &Config) -> Footer {
        Footer {
            project_url: config.project_url.clone(),
            contact: config.operator_contact.clone(),
            about_html: config.about_html.clone(),
        }
    }
}

tokio::task_local! {
    /// The footer of the request being handled, so the base template reads it without every
    /// page struct carrying it.
    static FOOTER: Arc<Footer>;
}

pub(crate) async fn footer_scope(
    State(footer): State<Arc<Footer>>,
    request: Request,
    next: Next,
) -> Response {
    FOOTER.scope(footer, next.run(request)).await
}

/// The project link's target; `None` hides the link.
pub(crate) fn project_url() -> Option<String> {
    FOOTER.try_with(|f| f.project_url.clone()).ok().flatten()
}

/// The operator's HTML description; `None` shows the built-in one.
pub(crate) fn about_html() -> Option<String> {
    FOOTER.try_with(|f| f.about_html.clone()).ok().flatten()
}

/// The operator's contact as text; `None` hides it.
pub(crate) fn contact() -> Option<String> {
    FOOTER.try_with(|f| f.contact.clone()).ok().flatten()
}

/// Where the contact links to: a web address as it is, an e-mail address as `mailto:`, else
/// nowhere (plain text).
pub(crate) fn contact_href() -> Option<String> {
    let contact = contact()?;
    if contact.starts_with("http://") || contact.starts_with("https://") {
        Some(contact)
    } else if contact.contains('@') && !contact.contains(char::is_whitespace) {
        Some(format!("mailto:{contact}"))
    } else {
        None
    }
}

#[derive(Template)]
#[template(path = "about.html")]
struct AboutPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
}

pub(crate) async fn about(State(state): State<crate::state::AppState>) -> Response {
    let defaults = state.switch_defaults().await;
    render(
        axum::http::StatusCode::OK,
        &AboutPage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use askama::Template;

    use super::{AboutPage, FOOTER, Footer};
    use crate::config::Config;

    #[test]
    fn the_about_page_shows_the_operators_html() {
        let mut config = Config::new("http://engine", "http://crawler");
        config.about_html = Some("<p>Run by <em>us</em>.</p>".to_owned());
        let page = AboutPage {
            query: String::new(),
            local_only: false,
            low_trust: false,
            defaults_known: false,
        };
        let html = FOOTER
            .sync_scope(Arc::new(Footer::new(&config)), || page.render())
            .unwrap();
        assert!(html.contains("<p>Run by <em>us</em>.</p>"));
        assert!(!html.contains("an experiment in decentralized search"));
    }
}
