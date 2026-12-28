//! The node's own data and the user API around it (D0007, D0053, D0076, D0079):
//! local overrides, the allowlist, and a queue of tags with consents per caller, kept in
//! `$MYRIAD_DATA_DIR/local.json`. Tags are signed in the browser, never here.

mod allowlist;
mod store;
mod submit;
mod subscribed;
mod tags;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

pub use allowlist::allowlist;
pub use store::{Local, Queued, flush, load, run};
pub use submit::{run_holds, submit};
pub use subscribed::{maintainer, subscribed};
pub use tags::{pending, tag};

#[cfg(test)]
pub use submit::{Submitted, send_due};

fn bad_request(message: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, message).into_response()
}

#[cfg(test)]
mod tests;
