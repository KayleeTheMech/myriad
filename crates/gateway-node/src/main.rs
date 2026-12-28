mod config;
mod federation;
mod plugin;
mod rank;
mod routes;
mod state;

#[cfg(test)]
mod tests;

use crate::config::Config;
use crate::state::Node;

use common::config::Settings;

fn load_file_text() -> Option<String> {
    if let Ok(path) = std::env::var("MYRIAD_CONFIG")
        && !path.trim().is_empty()
    {
        return std::fs::read_to_string(path.trim()).ok();
    }
    let path = std::path::Path::new("/etc/myriad/gateway-node.toml");
    if path.exists() {
        std::fs::read_to_string(path).ok()
    } else {
        None
    }
}

fn flatten_top_level(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let print = match args.as_slice() {
        [] => false,
        [command] if command == "config" => true,
        _ => {
            eprintln!("usage: gateway-node [config]");
            return Ok(());
        }
    };
    common::init_tracing();

    let file_text = load_file_text();
    let flat = file_text
        .as_deref()
        .map(flatten_top_level)
        .unwrap_or_default();
    let settings = Settings::parse(&flat).map_err(|e| e.to_string())?;
    let config = common::config::read(&settings, |var| {
        Config::from_vars_and_plugins(var, file_text.as_deref())
    })?;

    if print {
        print!("{}", settings.print());
        return Ok(());
    }

    let node = Node::start(config)?;
    tracing::info!("public key {}", node.public_key);
    let listener = tokio::net::TcpListener::bind(&node.config.federation_bind).await?;
    let mut background = tokio::task::JoinSet::new();
    background.spawn(state::sweep_expired(node.clone()));
    tokio::select! {
        served = common::serve_with_address_cap(
            routes::router(node),
            listener,
            32,
            Vec::new(),
        ) => served?,
        failed = common::service::first_to_end(background) => return Err(failed.into()),
    }
    Ok(())
}
