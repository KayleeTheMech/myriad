//! Peers: configuration, `peers.json`, fan-out, merge and re-fetch checks (D0011, D0041).

mod fan_out;
mod http;
mod info;
mod list;
mod merge;
mod peer_state;
mod refetch;

pub use fan_out::{Cache, fan_out};
pub use http::{read_json, signed_request};
#[cfg(test)]
pub use info::refresh_info;
pub use info::{INFO_INTERVAL, poll_info};
pub use list::list;
#[cfg(test)]
pub use merge::merge;
pub use merge::{SHOWN_RESULTS, merge_deep};
pub use peer_state::{
    PeerRuntime, SavedPeer, high_trust_now, is_known_key, is_suspended_key, load_saved,
    set_certified, trust, unix_now, weight_of,
};
pub use refetch::sample;

#[cfg(test)]
mod tests;
