use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};

use common::signing;

use crate::config::Config;
use crate::federation;

pub struct Node {
    pub config: Config,
    pub key: SigningKey,
    pub public_key: String,
    pub nonces: Mutex<federation::Nonces>,
    pub per_key: DefaultKeyedRateLimiter<[u8; 32]>,
    pub per_ip: DefaultKeyedRateLimiter<IpAddr>,
    pub unknown_keys: DefaultDirectRateLimiter,
    pub plugin_limiters: Vec<DefaultDirectRateLimiter>,
    pub started: Instant,
}

impl Node {
    pub fn start(config: Config) -> Result<Arc<Node>, String> {
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|err| format!("{}: {err}", config.data_dir.display()))?;
        let key = signing::load_or_create(&config.data_dir.join("node.key"))?;
        let per_key = RateLimiter::keyed(
            Quota::per_second(config.rate_per_key.0).allow_burst(config.rate_per_key.1),
        );
        let per_ip = RateLimiter::keyed(
            Quota::per_second(config.rate_per_ip.0).allow_burst(config.rate_per_ip.1),
        );
        let unknown_keys = RateLimiter::direct(
            Quota::per_second(config.rate_unknown_keys.0).allow_burst(config.rate_unknown_keys.1),
        );
        let plugin_limiters = config
            .plugins
            .iter()
            .map(|p| RateLimiter::direct(Quota::per_second(p.rate.0).allow_burst(p.rate.1)))
            .collect();
        Ok(Arc::new(Node {
            per_key,
            per_ip,
            unknown_keys,
            plugin_limiters,
            public_key: signing::encode_key(&key.verifying_key()),
            key,
            nonces: Mutex::default(),
            started: Instant::now(),
            config,
        }))
    }
}

pub async fn sweep_expired(node: Arc<Node>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        node.per_key.retain_recent();
        node.per_ip.retain_recent();
    }
}
