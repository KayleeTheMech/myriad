//! Every route of the web, grouped by area in the order of the modules.

use axum::{
    Json, Router,
    response::Redirect,
    routing::{get, post},
};

use common::Health;

use crate::{
    account,
    assets::{
        BULMA_CSS, CSS, DASHBOARD_JS, DISPLAY_JS, FAVICON_SVG, FILTERS_JS, HTML, JAVASCRIPT, JSON,
        LUCIDE_SVG, RANKING_JS, SEARCH_JS, STYLE_CSS, SUBMIT_JS, SVG, TAG_VECTORS_JSON, TAGGER_JS,
        TAGGING_JS, VECTORS_HTML, VECTORS_JS, asset,
    },
    display, filters, footer, images, maintainer, peers, search,
    state::AppState,
    submit, subscribe, tagging,
};

pub(crate) fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        // Search
        .route("/", get(search::index))
        .route("/search", get(search::search))
        // Tagging and the queue of tags to send
        .route("/tag", post(tagging::tag))
        .route("/allowlist", post(tagging::allowlist))
        .route("/tags/submit", post(tagging::submit))
        .route("/tags/consent", get(tagging::consent_fragment))
        .route("/tags/queue", get(tagging::queue))
        // The page of pending tags is gone; old bookmarks land on the search.
        .route("/tags", get(|| async { Redirect::to("/") }))
        // Account
        .route("/account", get(account::account_page))
        // The page's earlier path, kept for bookmarks.
        .route(
            "/certificates",
            get(|| async { Redirect::permanent("/account") }),
        )
        .route("/account/{action}", post(account::account))
        // Filters and subscriptions
        .route("/filters", get(filters::filters_page))
        .route("/filters/unsubscribe", post(subscribe::unsubscribe))
        .route("/subscribe", get(subscribe::page).post(subscribe::confirm))
        .route("/subscribe/show", post(subscribe::show))
        // Peers
        .route("/peers", get(peers::peers_page))
        // Footer pages
        .route("/about", get(footer::about))
        .route("/images/{name}", get(images::image))
        .route(
            "/submit",
            get(submit::form).merge(post(submit::submit).layer(
                axum::extract::DefaultBodyLimit::max(submit::MAX_SUBMIT_BYTES),
            )),
        )
        // Display
        .route("/display", get(display::page))
        .route("/display/data", get(display::json))
        // Maintainer
        .route("/maintainer", get(maintainer::page))
        .route("/maintainer/login", post(maintainer::auth::login))
        .route("/maintainer/logout", post(maintainer::auth::logout))
        .route("/maintainer/seeds/remove", post(maintainer::seeds::remove))
        .route("/maintainer/outside/bar", post(maintainer::outside::bar))
        .route("/maintainer/adopt", post(maintainer::adopt::adopt))
        .route("/maintainer/labels", post(maintainer::labels::create))
        .route("/maintainer/labels/new", get(maintainer::labels::new_page))
        .route(
            "/maintainer/labels/{name}/edit",
            get(maintainer::labels::edit_page).post(maintainer::labels::edit),
        )
        .route(
            "/maintainer/labels/{name}/{action}",
            post(maintainer::labels::change),
        )
        // Static assets
        .route("/static/favicon.svg", get(|| asset(SVG, FAVICON_SVG)))
        .route("/favicon.ico", get(|| asset(SVG, FAVICON_SVG)))
        .route("/static/css/style.css", get(|| asset(CSS, STYLE_CSS)))
        .route(
            "/static/vendor/bulma/bulma.min.css",
            get(|| asset(CSS, BULMA_CSS)),
        )
        .route("/static/lucide.svg", get(|| asset(SVG, LUCIDE_SVG)))
        .route(
            "/static/js/tagging.js",
            get(|| asset(JAVASCRIPT, TAGGING_JS)),
        )
        .route("/static/js/search.js", get(|| asset(JAVASCRIPT, SEARCH_JS)))
        .route(
            "/static/js/ranking.js",
            get(|| asset(JAVASCRIPT, RANKING_JS)),
        )
        .route("/static/js/tagger.js", get(|| asset(JAVASCRIPT, TAGGER_JS)))
        .route(
            "/static/js/display.js",
            get(|| asset(JAVASCRIPT, DISPLAY_JS)),
        )
        .route(
            "/static/js/filters.js",
            get(|| asset(JAVASCRIPT, FILTERS_JS)),
        )
        .route("/static/js/submit.js", get(|| asset(JAVASCRIPT, SUBMIT_JS)))
        .route(
            "/static/js/dashboard.js",
            get(|| asset(JAVASCRIPT, DASHBOARD_JS)),
        )
        .route("/static/js/vectors.html", get(|| asset(HTML, VECTORS_HTML)))
        .route(
            "/static/js/vectors.js",
            get(|| asset(JAVASCRIPT, VECTORS_JS)),
        )
        .route(
            "/static/tag-vectors.json",
            get(|| asset(JSON, TAG_VECTORS_JSON)),
        )
        .with_state(state)
}

async fn health() -> Json<Health> {
    Json(Health {
        service: "web".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: None,
    })
}
