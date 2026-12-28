//! A member node's side: joining the community, its node certificate and renewing it.

use std::time::Duration;

use axum::http::header;
use ed25519_dalek::SigningKey;

use common::store;
use common::{
    Certificate, CertificateRequest, CertificateRole, MemberRequest, RevocationsAnswer, Stamp,
    signing,
};

use crate::config::Config;
use crate::keys;
use crate::peers::{read_json, unix_now};
use crate::state::Engine;

/// Where `engine join` keeps the node certificate; read again on each use.
pub(super) const NODE_CERTIFICATE: &str = "node-certificate.json";
/// Bounds `engine join` and each revocation-list fetch.
pub(super) const ROOT_TIMEOUT: Duration = Duration::from_secs(10);
/// A node certificate is about 500 bytes.
pub(super) const MAX_CERTIFICATE_BYTES: usize = 16 * 1024;
/// A revocation list larger than this is refused; one entry is under 100 bytes.
pub(super) const MAX_LIST_BYTES: usize = 4 << 20;
/// A member renews its node certificate when fewer days than this remain.
pub(super) const RENEW_DAYS: u32 = 7;

/// `engine join <code>`: asks the root for a node certificate of this node's key with a node
/// invite, and keeps it as `node-certificate.json`. The request names the root's key, so no
/// other node can pass it on.
pub async fn join(
    config: &Config,
    code: &str,
    address: Option<&str>,
) -> Result<Certificate, String> {
    let key = member_key(config)?;
    let root = config.root.as_ref().ok_or("MYRIAD_ROOT is not set")?;
    let address = address.map(address_arg).transpose()?;
    let body = serde_json::to_vec(&CertificateRequest {
        node_key: signing::encode_key(&key.verifying_key()),
        code: code.to_owned(),
        address: address.clone(),
        stamp: Stamp {
            sent_at: unix_now(),
            nonce: signing::nonce(),
            to: Some(root.key.clone()),
        },
    })
    .expect("derived Serialize of strings and numbers");
    let response = from_root(config, &key, "certificates", body).await?;
    let certificate = read_json(response, MAX_CERTIFICATE_BYTES)
        .await
        .ok_or("the root's answer is not a certificate")?;
    keep(
        config,
        &signing::encode_key(&key.verifying_key()),
        certificate,
        address.as_deref(),
    )
}

/// `--address`'s value in canonical form, or why it is not one.
fn address_arg(value: &str) -> Result<String, String> {
    common::community::normalize_address(value).ok_or_else(|| {
        format!("--address {value:?}: expected host:port of the federation port, no scheme or path")
    })
}

/// `engine join --renew [--address host:port]`: a fresh node certificate for the same key,
/// against the current one while it is still valid, asked with the revocation list (a member's
/// poll renews by itself when fewer than [`RENEW_DAYS`] remain). The certified address stays
/// unless a new one is given (a moved node).
pub async fn renew(config: &Config, address: Option<&str>) -> Result<Certificate, String> {
    let key = member_key(config)?;
    let address = address.map(address_arg).transpose()?;
    let path = config.data_dir.join(NODE_CERTIFICATE);
    let certificate: Certificate = store::read_json(&path)?
        .ok_or_else(|| format!("{}: no node certificate", path.display()))?;
    let root = config.root.as_ref().ok_or("MYRIAD_ROOT is not set")?;
    let expected = address.clone().or_else(|| certificate.address.clone());
    let body = serde_json::to_vec(&MemberRequest {
        stamp: Stamp {
            sent_at: unix_now(),
            nonce: signing::nonce(),
            to: Some(root.key.clone()),
        },
        certificate,
        renew: true,
        address,
    })
    .expect("derived Serialize");
    let response = from_root(config, &key, "revocations", body).await?;
    let answer: RevocationsAnswer = read_json(response, MAX_LIST_BYTES)
        .await
        .ok_or("the root's answer is not its revocation list")?;
    let certificate = answer
        .certificate
        .ok_or("the root sent no certificate; it may run an earlier build")?;
    keep(
        config,
        &signing::encode_key(&key.verifying_key()),
        certificate,
        expected.as_deref(),
    )
}

/// Whether a member asks for a fresh certificate with its next poll: fewer than [`RENEW_DAYS`]
/// remain.
pub(super) fn due(certificate: &Certificate) -> bool {
    certificate.expires < common::today().saturating_add(RENEW_DAYS)
}

/// The first day [`renew_if_due`] renews a certificate that expires on `expires`.
pub fn renewal_due_day(expires: u32) -> u32 {
    expires.saturating_add(1).saturating_sub(RENEW_DAYS)
}

/// `$MYRIAD_DATA_DIR/node-certificate.json`, `None` while there is none or it does not parse.
pub fn node_certificate(engine: &Engine) -> Option<Certificate> {
    let path = engine.config.data_dir.join(NODE_CERTIFICATE);
    store::read_json(&path)
        .inspect_err(|err| tracing::warn!("{err}"))
        .ok()
        .flatten()
}

/// This node's node certificate while it can be shown: a member's (not the root's), signed by
/// the configured root for this node's key, valid today, not on a list taken from the root, and
/// not refused by the root at the last fetch.
pub fn own_certificate(engine: &Engine) -> Option<Certificate> {
    let root = engine.config.root.as_ref()?;
    if engine.is_root() {
        return None;
    }
    let certificate = node_certificate(engine)?;
    let usable = certificate.issuer_key == root.key
        && certificate.tagger_key == engine.public_key
        && certificate.issuer_certificate.is_none()
        && certificate.valid_on(common::today())
        && signing::verify_role(&certificate, CertificateRole::Node)
        && {
            let held = engine.revocations.lock().unwrap();
            !held.refused && !held.keys.contains(&engine.public_key)
        };
    usable.then_some(certificate)
}

/// The node key of a member: `MYRIAD_ROOT` set and naming another key.
fn member_key(config: &Config) -> Result<SigningKey, String> {
    let root = config.root.as_ref().ok_or("MYRIAD_ROOT is not set")?;
    std::fs::create_dir_all(&config.data_dir)
        .map_err(|err| format!("{}: {err}", config.data_dir.display()))?;
    let key = signing::load_or_create(&config.data_dir.join("node.key"))?;
    if signing::encode_key(&key.verifying_key()) == root.key {
        return Err("this node is the root".into());
    }
    Ok(key)
}

/// Posts `body`, signed by `key`, to the root's `/federation/<route>`: its 2xx answer, or why
/// the root refused, a signed 410 told apart from an unsigned one.
async fn from_root(
    config: &Config,
    key: &SigningKey,
    route: &str,
    body: Vec<u8>,
) -> Result<reqwest::Response, String> {
    let root = config.root.as_ref().ok_or("MYRIAD_ROOT is not set")?;
    let own = signing::encode_key(&key.verifying_key());
    let sent = body.clone();
    let mut request = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| err.to_string())?
        .post(format!("{}/federation/{route}", root.url))
        .header(header::CONTENT_TYPE, "application/json")
        .timeout(ROOT_TIMEOUT);
    for (name, value) in keys::sign(key, &body) {
        request = request.header(name, value);
    }
    let response = request
        .body(body)
        .send()
        .await
        .map_err(|err| format!("root {}: {}", root.url, err.without_url()))?;
    let status = response.status();
    if status == reqwest::StatusCode::GONE {
        let nonce = serde_json::from_slice::<serde_json::Value>(&sent)
            .ok()
            .and_then(|request| request["nonce"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let signed = super::poll::revoked_body(response, &root.key, &own, &nonce).await;
        return Err(if signed {
            format!("root answered {status}: the root revoked this node")
        } else {
            format!("root answered {status} without its signature for this request; not revoked")
        });
    }
    if !status.is_success() {
        // The root's refusals are status only (federation port); a renewal of a revoked key gets
        // the signed 410 above.
        let why = match (status.as_u16(), route) {
            (404, _) => "the node at MYRIAD_ROOT's address is not the root",
            (421, _) => "the node at MYRIAD_ROOT's address has another key",
            (426, _) => "the root speaks another protocol version than this node",
            (403, "certificates") => {
                "the code is unknown, used or not a node invite, or this key is revoked"
            }
            (403, _) => {
                "the certificate is not the root's, or expired (an expired one needs a new \
                    node invite)"
            }
            (409, _) => "this key is certified already, or as a tagger",
            _ => "refused",
        };
        return Err(format!("root answered {status}: {why}"));
    }
    Ok(response)
}

/// Keeps `certificate` as `node-certificate.json` once it is a node certificate of the root for
/// the key `own`, valid today, certifying the address `expected` (none: none): a root that
/// drops or changes the address would turn this node low at every sibling unnoticed.
pub(super) fn keep(
    config: &Config,
    own: &str,
    certificate: Certificate,
    expected: Option<&str>,
) -> Result<Certificate, String> {
    if certificate.address.as_deref() != expected {
        return Err(format!(
            "the root certified the address {:?}, not {expected:?}; it may run an earlier build",
            certificate.address
        ));
    }
    let root = config.root.as_ref().ok_or("MYRIAD_ROOT is not set")?;
    let valid = certificate.issuer_key == root.key
        && certificate.tagger_key == own
        && signing::verify_role(&certificate, CertificateRole::Node)
        && certificate.valid_on(common::today());
    if !valid {
        return Err("the root's answer is not a node certificate for this node".into());
    }
    let path = config.data_dir.join(NODE_CERTIFICATE);
    let json = serde_json::to_vec_pretty(&certificate).expect("derived Serialize");
    store::write(&path, &json)?;
    Ok(certificate)
}
