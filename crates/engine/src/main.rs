mod cli;
mod community;
mod config;
mod datadir;
mod evidence;
mod federation;
mod filters;
mod invite_sheet;
mod issuer;
mod keys;
mod local;
mod metadata;
mod peer_filters;
mod peers;
mod routes;
mod search;
mod shares;
mod state;
mod status;
mod user_filters;
mod users;

#[cfg(test)]
mod testutil;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Before the settings are read, so warnings while parsing them are not lost.
    common::init_tracing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(config) = cli::run(&args).await? else {
        return Ok(());
    };
    let federation_bind = config.federation_bind.clone();
    let user_bind = config.user_bind.clone();
    let trusted_proxies = config.trusted_proxies.clone();
    let client_policy = config.client_policy.clone();
    let engine = state::Engine::start(config)?;
    // `make node-test` greps this line; `make status` reads `keys/node-1.pub` instead.
    tracing::info!("public key {}", engine.public_key);

    // Every task is an endless loop, idle ones included; one that ends exits the process so the
    // restart policy brings the engine back.
    let mut background = tokio::task::JoinSet::new();
    background.spawn(filters::run(engine.clone()));
    background.spawn(peers::poll_info(engine.clone()));
    background.spawn(local::run_holds(engine.clone()));
    background.spawn(local::run(engine.clone()));
    background.spawn(community::poll(engine.clone()));
    background.spawn(user_filters::run(engine.clone()));
    background.spawn(shares::run(engine.clone()));
    background.spawn(state::sweep_expired(engine.clone()));

    let federation_listener = tokio::net::TcpListener::bind(&federation_bind).await?;
    let to_flush = engine.clone();
    tokio::select! {
        served = async {
            tokio::try_join!(
                common::serve(routes::user_router(engine.clone()), &user_bind),
                common::serve_behind_proxy(
                    routes::federation_router(engine),
                    federation_listener,
                    federation::CONNECTIONS_PER_ADDRESS,
                    trusted_proxies,
                    client_policy,
                ),
            )
        } => { served?; }
        failed = common::service::first_to_end(background) => return Err(failed.into()),
    }
    // Both servers stopped on the signal: the changes of the last second are written first.
    local::flush(&to_flush).await;
    Ok(())
}
