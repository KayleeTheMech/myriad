//! `shinigami-proxy`: Shinigami Eyes badges in front of a node's web, see `testbed::shinigami_proxy`. Settings from
//! `MYRIAD_PROXY_BIND` (127.0.0.1:8081), `MYRIAD_WEB_URL` (http://127.0.0.1:8080) and `MYRIAD_SHINIGAMI_DIR`.

use std::path::Path;

use testbed::shinigami;
use testbed::shinigami_proxy::Proxy;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    common::init_tracing();
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let dir = var("MYRIAD_SHINIGAMI_DIR").ok_or("set MYRIAD_SHINIGAMI_DIR")?;
    let bind = var("MYRIAD_PROXY_BIND").unwrap_or_else(|| "127.0.0.1:8081".to_owned());
    let web = var("MYRIAD_WEB_URL").unwrap_or_else(|| "http://127.0.0.1:8080".to_owned());
    let (transphobic, friendly) = shinigami::load_filters(Path::new(&dir))?;
    let proxy = Proxy::new(&web, transphobic, friendly)?;
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, %web, "Shinigami Eyes proxy on");
    axum::serve(listener, proxy.router()).await?;
    Ok(())
}
