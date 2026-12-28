//! `GET /peers`.

use std::sync::Arc;

use axum::{Json, extract::State};

use common::{PeerState, Trust, signing};

use super::peer_state::{saved_key, unix_now};
use crate::state::Engine;

/// `GET /peers`: every configured peer in configuration order with its current state. Only
/// public keys.
pub async fn list(State(engine): State<Arc<Engine>>) -> Json<Vec<PeerState>> {
    let now = unix_now();
    let saved = engine.saved.lock().unwrap();
    let runtime = engine.runtime.lock().unwrap();
    let states = engine
        .config
        .peers
        .iter()
        .zip(runtime.iter())
        .map(|(peer, state)| PeerState {
            url: peer.url.clone(),
            trust: match state.certified {
                Some(_) => Trust::High,
                None => peer.trust,
            },
            key: (state.certified.or_else(|| saved_key(peer, &saved)))
                .map(|key| signing::encode_key(&key)),
            weight: state.weight,
            suspended_until: saved
                .get(&peer.url)
                .and_then(|entry| entry.suspended_until)
                .filter(|&until| until > now),
            last_outcome: state.last_outcome.map(|(outcome, _)| outcome),
            last_outcome_at: state.last_outcome.map(|(_, at)| at),
            last_filters: state.last_filters.clone(),
            info: state.info.as_ref().map(|(info, _)| info.clone()),
            info_at: state.info.as_ref().map(|(_, at)| *at),
            incompatible: state.incompatible.clone(),
        })
        .collect();
    Json(states)
}
