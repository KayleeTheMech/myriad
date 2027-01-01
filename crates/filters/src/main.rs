//! The filter maintainer: tags, verdicts, culling and signed filter releases (D0056).
//!
//! Public API on `MYRIAD_BIND` (29175): `POST /tags`, the releases and the signed filter index
//! (`GET /filters`). Maintainer API on
//! `MYRIAD_MAINTAINER_BIND` (29176, bearer token): reference sets, tagger trust, bans, review,
//! re-opening and release on demand.

mod classifier;
mod community;
mod config;
mod evidence;
mod handover;
mod holders;
mod maintainer;
mod release;
mod routes;
mod rules;
mod state;
mod status;
mod store;
mod tags;
mod tasks;
#[cfg(test)]
mod testutil;

use std::sync::Arc;

use crate::config::Config;
use crate::routes::{maintainer_router, serve_public};
use crate::state::{Filters, unix_now};
use crate::tasks::spawn_tasks;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(config) = common::config::startup("filters", "usage: filters [config]", |var| {
        Config::from_vars(var)
    })?
    else {
        return Ok(());
    };
    let filters = Filters::start(config, Arc::new(unix_now))?;
    tracing::info!("public key {}", filters.public_key);
    // A task that ends exits the process so the restart policy brings the service back.
    let background = spawn_tasks(&filters);
    let public_bind = filters.config.bind.clone();
    let maintainer_bind = filters.config.maintainer_bind.clone();
    let failed = tokio::select! {
        served = async {
            let public = tokio::net::TcpListener::bind(&public_bind).await?;
            tokio::try_join!(
                serve_public(filters.clone(), public),
                common::serve(maintainer_router(filters.clone()), &maintainer_bind),
            )
        } => {
            served?;
            None
        }
        failed = common::service::first_to_end(background) => Some(failed),
    };
    // The last batch of votes, after both listeners stopped taking more.
    filters.persist()?;
    match failed {
        Some(failed) => Err(failed.into()),
        None => Ok(()),
    }
}
