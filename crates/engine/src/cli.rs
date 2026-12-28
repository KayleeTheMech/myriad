//! The subcommands: `config`, `keygen`, `invite`, `invite-sheet`, `join`, `revoke` and `delegate`.

use std::error::Error;
use std::path::Path;

use common::config::Settings;
use common::{CertificateRole, signing};

use crate::config::Config;
use crate::{community, invite_sheet, issuer};

const USAGE: &str = "usage: engine [config | keygen <file> | invite [node] [--count N] \
                     | invite-sheet <public url> (codes on stdin, HTML on stdout) \
                     | join <code> [--address host:port] \
                     | join --renew [--address host:port] | revoke <key> \
                     | delegate <filter> <holder key> <holder url> [<key> <url>]... \
                     [--compromised <key>]...]";

/// Runs the subcommand in `args` and returns `None`; with no subcommand returns the settings
/// to serve with.
pub async fn run(args: &[String]) -> Result<Option<Config>, Box<dyn Error>> {
    if let [command, file] = args
        && command == "keygen"
    {
        let key = signing::create(Path::new(file))?;
        println!("{}", signing::encode_key(&key.verifying_key()));
        return Ok(None);
    }
    // Needs no settings: codes in, HTML out.
    if let [command, url] = args
        && command == "invite-sheet"
    {
        invite_sheet::run(url)?;
        return Ok(None);
    }
    // The configuration as at startup also for `config` and `invite`, so both see the same
    // data directory and fail on the same errors.
    let settings = Settings::load("engine")?;
    let config = Config::from_settings(&settings)?;
    match args {
        [] => return Ok(Some(config)),
        [command] if command == "config" => print!("{}", settings.print()),
        [command, rest @ ..] if command == "invite" => invite(&config, rest)?,
        [command, rest @ ..] if command == "join" => join(&config, rest).await?,
        [command, filter, rest @ ..] if command == "delegate" && !rest.is_empty() => {
            delegate(&config, filter, rest)?
        }
        [command, key] if command == "revoke" => revoke(&config, key)?,
        _ => return Err(USAGE.into()),
    }
    Ok(None)
}

/// `invite [node] [--count N]`: prints the codes, which only the root may issue for nodes.
fn invite(config: &Config, args: &[String]) -> Result<(), Box<dyn Error>> {
    let (role, rest) = match args {
        [role, rest @ ..] if role == "node" => (CertificateRole::Node, rest),
        rest => (CertificateRole::Tagger, rest),
    };
    let count = match rest {
        [] => 1,
        [flag, count] if flag == "--count" => count
            .parse()
            .ok()
            .filter(|count| (1..=10_000).contains(count))
            .ok_or("--count: a number from 1 to 10000")?,
        _ => return Err(USAGE.into()),
    };
    if role == CertificateRole::Node {
        community::require_root(config, "invite node")?;
    }
    for code in issuer::invites(&config.data_dir, count, role)? {
        println!("{}", issuer::grouped(&code));
    }
    Ok(())
}

/// `join <code> [--address host:port]` or `join --renew [--address host:port]`.
async fn join(config: &Config, args: &[String]) -> Result<(), Box<dyn Error>> {
    let (code, address) = match args {
        [code] => (code, None),
        [code, flag, address] if flag == "--address" => (code, Some(address.as_str())),
        _ => return Err(USAGE.into()),
    };
    let certificate = if code == "--renew" {
        community::renew(config, address).await?
    } else {
        community::join(config, code, address).await?
    };
    println!(
        "node certificate from {} until day {}, address {}",
        certificate.issuer_key,
        certificate.expires,
        certificate.address.as_deref().unwrap_or("none")
    );
    Ok(())
}

/// `delegate <filter> <key> <url> [<key> <url>]... [--compromised <key>]...`.
fn delegate(config: &Config, filter: &str, args: &[String]) -> Result<(), Box<dyn Error>> {
    let (mut holders, mut compromised) = (Vec::new(), Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = args.next().ok_or(USAGE)?;
        if arg == "--compromised" {
            compromised.push(next.as_str());
        } else {
            holders.push((arg.as_str(), next.as_str()));
        }
    }
    let delegation = community::delegate(config, filter, &holders, &compromised)?;
    for (rank, (key, url)) in delegation.holders().iter().enumerate() {
        println!(
            "block filter {} holder {}: {key} at {url} from day {}",
            delegation.filter,
            rank + 1,
            delegation.day
        );
    }
    for key in &delegation.compromised {
        println!(
            "block filter {}: releases of {key} dropped",
            delegation.filter
        );
    }
    Ok(())
}

fn revoke(config: &Config, key: &str) -> Result<(), Box<dyn Error>> {
    let role = community::revoke(config, key)?;
    println!("revoked {key} ({role:?})");
    Ok(())
}
