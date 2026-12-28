//! Subscriptions (D0052): polling, verified releases kept in
//! `$MYRIAD_DATA_DIR/releases/<filter>/`, `GET /filters` for the node's index and crawler, and
//! the lookups behind labels (D0052, D0039) and the screening of peer results (D0053).

mod endpoints;
mod failover;
mod follow;
mod lookup;
mod poll;
mod sent;
mod subscriptions;

pub use endpoints::{bloom, filter_set, holders};
pub use lookup::{Choice, Extra, Lookup, choice};
pub use poll::{fetch_releases, run};
pub use sent::sent_filters;
pub use subscriptions::{
    Answers, Subscribed, keep_name, kept_names, kept_release, load, local_name,
};

#[cfg(test)]
pub use endpoints::Holder;
#[cfg(test)]
pub use failover::age_silence;
#[cfg(test)]
pub use poll::poll;

#[cfg(test)]
mod tests;
