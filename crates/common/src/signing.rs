//! Ed25519 key files and signatures: node keys, the filters key, tagger certificates, tags and
//! release manifests (D0011, D0050, D0054). Keys and signatures travel as
//! unpadded base64url.

use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::{
    Certificate, CertificateRole, FilterIndex, Permissions, ReleaseManifest, RevocationList,
    RevokedAnswer, SignedManifest, Tag,
};

/// Loads the key from `path`, creating it first if the file does not exist.
pub fn load_or_create(path: &Path) -> Result<SigningKey, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let bytes = URL_SAFE_NO_PAD
                .decode(text.trim())
                .map_err(|err| format!("{}: {err}", path.display()))?;
            let secret: [u8; 32] = bytes
                .try_into()
                .map_err(|_| format!("{}: not a 32-byte key", path.display()))?;
            Ok(SigningKey::from_bytes(&secret))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => create(path),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Writes a new key to `path` as one line of unpadded base64url with mode 0600; refuses to
/// replace an existing key, since peers and subscribers pin it.
pub fn create(path: &Path) -> Result<SigningKey, String> {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|err| format!("random key: {err}"))?;
    create_private(path, &URL_SAFE_NO_PAD.encode(secret))?;
    Ok(SigningKey::from_bytes(&secret))
}

/// Writes `line` and a newline to the new file `path` with mode 0600, refusing to replace an
/// existing file. File and directory are synced before this returns, so a power loss (a Pi's
/// SD card) cannot leave an empty key file that stops the service at its next start.
pub fn create_private(path: &Path, line: &str) -> Result<(), String> {
    let at = |err: std::io::Error| format!("{}: {err}", path.display());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(at)?;
    let written = writeln!(file, "{line}").and_then(|()| file.sync_all());
    if let Err(err) = written {
        // A part-written file would be read as a broken key on the next start.
        let _ = std::fs::remove_file(path);
        return Err(at(err));
    }
    crate::disk::sync_parent(path).map_err(at)
}

pub fn encode_key(key: &VerifyingKey) -> String {
    URL_SAFE_NO_PAD.encode(key.as_bytes())
}

pub fn decode_key(text: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Signature over `bytes`, unpadded base64url.
pub fn sign(key: &SigningKey, bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(key.sign(bytes).to_bytes())
}

/// Whether `signature` (unpadded base64url) is `key`'s over `bytes`. Strict verification, so
/// weak keys and malleable signatures are refused.
pub fn verify_with(key: &VerifyingKey, bytes: &[u8], signature: &str) -> bool {
    let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(&signature) else {
        return false;
    };
    key.verify_strict(bytes, &signature).is_ok()
}

/// [`verify_with`] for a key in its wire form.
pub fn verify(key: &str, bytes: &[u8], signature: &str) -> bool {
    decode_key(key).is_some_and(|key| verify_with(&key, bytes, signature))
}

/// Header naming the node key that signed a request body (federation requests, forwarded tags).
pub const KEY_HEADER: &str = "myriad-key";
/// Header holding that key's signature over the exact body.
pub const SIGNATURE_HEADER: &str = "myriad-signature";

/// The federation protocol's major version (`docs/protocol.md` 4.4). Raised only for a change an
/// older reader would misread; optional fields do not raise it.
pub const PROTOCOL: u32 = 1;
/// Header carrying [`PROTOCOL`] on every federation request and answer.
pub const PROTOCOL_HEADER: &str = "myriad-protocol";

/// [`KEY_HEADER`], [`SIGNATURE_HEADER`] and [`PROTOCOL_HEADER`] values for `body`.
pub fn request_headers(key: &SigningKey, body: &[u8]) -> [(&'static str, String); 3] {
    [
        (KEY_HEADER, encode_key(&key.verifying_key())),
        (SIGNATURE_HEADER, sign(key, body)),
        (PROTOCOL_HEADER, PROTOCOL.to_string()),
    ]
}

/// The protocol a message announces: `None` when it carries no header, else the header's text cut
/// to 16 printable ASCII characters, so a peer cannot put a long or odd string on a page.
pub fn announced_protocol(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers.get(PROTOCOL_HEADER)?.as_bytes();
    let text: String = value
        .iter()
        .take(16)
        .map(|&byte| {
            if byte.is_ascii_graphic() {
                byte as char
            } else {
                '?'
            }
        })
        .collect();
    Some(text)
}

/// Whether the message announces exactly [`PROTOCOL`]. A missing header does not.
pub fn same_protocol(headers: &axum::http::HeaderMap) -> bool {
    announced_protocol(headers).is_some_and(|text| text == PROTOCOL.to_string())
}

/// The key that signed `body`, if both headers are present and the signature is valid.
pub fn signed_by(headers: &axum::http::HeaderMap, body: &[u8]) -> Option<VerifyingKey> {
    let key = decode_key(headers.get(KEY_HEADER)?.to_str().ok()?)?;
    let signature = headers.get(SIGNATURE_HEADER)?.to_str().ok()?;
    verify_with(&key, body, signature).then_some(key)
}

/// 16 random bytes, unpadded base64url.
pub fn nonce() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("operating system random source");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Days a tagger certificate is valid, the day of issue included (D0072).
pub const TAGGER_DAYS: u32 = 90;
/// Days a node certificate is valid.
pub const NODE_DAYS: u32 = 30;

/// A tagger certificate for `tagger_key` (wire form), issued by `issuer` on `day`, valid for
/// [`TAGGER_DAYS`].
pub fn certify(issuer: &SigningKey, tagger_key: &str, day: u32) -> Certificate {
    certify_role(issuer, CertificateRole::Tagger, tagger_key, day)
}

/// A certificate of `role` for `key`; permissions and validity follow from the role.
pub fn certify_role(
    issuer: &SigningKey,
    role: CertificateRole,
    key: &str,
    day: u32,
) -> Certificate {
    issue(issuer, role, key, day, None)
}

/// A node certificate for `key` that also certifies its federation `address` (already
/// normalised, [`crate::community::normalize_address`]).
pub fn certify_node(
    issuer: &SigningKey,
    key: &str,
    day: u32,
    address: Option<String>,
) -> Certificate {
    issue(issuer, CertificateRole::Node, key, day, address)
}

fn issue(
    issuer: &SigningKey,
    role: CertificateRole,
    key: &str,
    day: u32,
    address: Option<String>,
) -> Certificate {
    let (days, permissions) = match role {
        CertificateRole::Tagger => (TAGGER_DAYS, Permissions::default()),
        CertificateRole::Node => (
            NODE_DAYS,
            Permissions {
                certify_taggers: true,
                certify_nodes: false,
            },
        ),
    };
    let mut certificate = Certificate {
        tagger_key: key.to_owned(),
        issuer_key: encode_key(&issuer.verifying_key()),
        day,
        role,
        expires: day.saturating_add(days - 1),
        depth: 0,
        permissions,
        address,
        signature: String::new(),
        issuer_certificate: None,
    };
    certificate.signature = sign(issuer, &certificate.signed_bytes());
    certificate
}

/// Whether the certificate is a tagger certificate signed by the issuer key it names. Says
/// nothing about whether that issuer is trusted, nor about its dates ([`Certificate::valid_on`]).
pub fn verify_certificate(certificate: &Certificate) -> bool {
    verify_role(certificate, CertificateRole::Tagger)
}

/// Whether the certificate has `role` and is signed by the issuer key it names under that
/// role's prefix.
pub fn verify_role(certificate: &Certificate, role: CertificateRole) -> bool {
    certificate.role == role
        && verify(
            &certificate.issuer_key,
            &certificate.signed_bytes(),
            &certificate.signature,
        )
}

/// Whether a tagger certificate issued by a non-root node reaches `root` through the attached
/// node certificate on `today`: a node certificate signed by the root for the tagger
/// certificate's issuer, allowed to certify taggers, depth 0, no further chain, both valid on
/// `today` (D0073's one-level pyramid). Revocation is the caller's check.
pub fn chain_reaches(certificate: &Certificate, root: &str, today: u32) -> bool {
    let Some(node) = &certificate.issuer_certificate else {
        return false;
    };
    verify_certificate(certificate)
        && certificate.valid_on(today)
        && node.issuer_certificate.is_none()
        && node.issuer_key == root
        && node.tagger_key == certificate.issuer_key
        && node.permissions.certify_taggers
        && node.depth == 0
        && node.valid_on(today)
        && verify_role(node, CertificateRole::Node)
}

/// The form a tagger key takes in a [`RevocationList`]: SHA-256 of its wire form, lowercase hex.
pub fn key_hash(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn sign_filter_index(host: &SigningKey, mut index: FilterIndex) -> FilterIndex {
    index.host_key = encode_key(&host.verifying_key());
    index.signature = sign(host, &index.signed_bytes());
    index
}

/// Whether the index is signed by `host` (wire form) and names it.
pub fn verify_filter_index(index: &FilterIndex, host: &str) -> bool {
    index.host_key == host && verify(host, &index.signed_bytes(), &index.signature)
}

pub fn sign_revocations(root: &SigningKey, mut list: RevocationList) -> RevocationList {
    list.issuer_key = encode_key(&root.verifying_key());
    list.signature = sign(root, &list.signed_bytes());
    list
}

/// Whether the list is signed by `root` (wire form) and names it as issuer.
pub fn verify_revocations(list: &RevocationList, root: &str) -> bool {
    list.issuer_key == root && verify(root, &list.signed_bytes(), &list.signature)
}

/// The root's signed 410 body for `member_key`'s request carrying `nonce`, answered at `at`.
pub fn sign_revoked(root: &SigningKey, member_key: &str, nonce: &str, at: u64) -> RevokedAnswer {
    let mut answer = RevokedAnswer {
        issuer_key: encode_key(&root.verifying_key()),
        member_key: member_key.to_owned(),
        at,
        nonce: nonce.to_owned(),
        signature: String::new(),
    };
    answer.signature = sign(root, &answer.signed_bytes());
    answer
}

/// Whether `answer` is signed by `root`, names `member_key` and answers the request with
/// `nonce`, and was made within `max_age` seconds of `now` (either side).
pub fn verify_revoked(
    answer: &RevokedAnswer,
    root: &str,
    member_key: &str,
    nonce: &str,
    now: u64,
    max_age: u64,
) -> bool {
    answer.issuer_key == root
        && answer.member_key == member_key
        && answer.nonce == nonce
        && answer.at.abs_diff(now) <= max_age
        && verify(root, &answer.signed_bytes(), &answer.signature)
}

/// Attaches `certificate` and the tagger's signature to `tag`.
pub fn sign_tag(tagger: &SigningKey, certificate: Certificate, tag: &mut Tag) {
    tag.signature = Some(sign(tagger, &tag.signed_bytes()));
    tag.certificate = Some(certificate);
}

/// Whether the tag is signed by its certificate's tagger key and the certificate by its issuer.
/// An anonymous tag (neither certificate nor signature) is not signed, so `false`.
pub fn verify_tag(tag: &Tag) -> bool {
    let (Some(certificate), Some(signature)) = (&tag.certificate, &tag.signature) else {
        return false;
    };
    verify_certificate(certificate)
        && verify(&certificate.tagger_key, &tag.signed_bytes(), signature)
}

pub fn sign_manifest(key: &SigningKey, manifest: ReleaseManifest) -> SignedManifest {
    SignedManifest {
        signature: sign(key, &manifest.signed_bytes()),
        manifest,
    }
}

pub fn verify_manifest(signed: &SignedManifest, maintainer: &VerifyingKey) -> bool {
    verify_with(
        maintainer,
        &signed.manifest.signed_bytes(),
        &signed.signature,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TagDirection, Tier};

    #[test]
    fn only_the_exact_protocol_major_is_the_same() {
        use axum::http::{HeaderMap, HeaderValue};
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(PROTOCOL_HEADER, HeaderValue::from_str(value).unwrap());
            headers
        };
        assert!(same_protocol(&with("1")));
        for other in ["2", "0", "01", "1 ", "", "one"] {
            assert!(!same_protocol(&with(other)), "{other:?}");
        }
        assert!(!same_protocol(&HeaderMap::new()));
        assert_eq!(announced_protocol(&HeaderMap::new()), None);
        assert_eq!(announced_protocol(&with("2")).as_deref(), Some("2"));
        assert_eq!(
            announced_protocol(&with(&"9".repeat(40))).unwrap().len(),
            16
        );
        let signed = request_headers(&SigningKey::from_bytes(&[3; 32]), b"x");
        assert_eq!(signed[2], (PROTOCOL_HEADER, "1".to_owned()));
    }

    #[test]
    fn a_certificate_relabelled_to_the_other_role_fails() {
        let root = SigningKey::from_bytes(&[1; 32]);
        let node = certify_role(&root, CertificateRole::Node, "N", 20_000);
        assert!(verify_role(&node, CertificateRole::Node));
        assert!(
            !verify_certificate(&node),
            "a node certificate is no tagger certificate"
        );
        let relabelled = Certificate {
            role: CertificateRole::Tagger,
            ..node.clone()
        };
        assert!(!verify_certificate(&relabelled));
        assert!(!verify_role(&relabelled, CertificateRole::Node));
    }

    #[test]
    fn certificates_expire_and_old_ones_never_validate() {
        let issuer = SigningKey::from_bytes(&[2; 32]);
        let tagger = certify(&issuer, "T", 20_000);
        assert_eq!(tagger.expires, 20_000 + TAGGER_DAYS - 1);
        assert!(tagger.valid_on(20_000) && tagger.valid_on(tagger.expires));
        assert!(!tagger.valid_on(tagger.expires + 1));
        assert!(tagger.valid_on(19_999), "a day of clock skew");
        assert!(!tagger.valid_on(19_998));
        let old: Certificate = serde_json::from_value(serde_json::json!({
            "tagger_key": "T", "issuer_key": encode_key(&issuer.verifying_key()), "day": 20_000,
            "signature": tagger.signature
        }))
        .unwrap();
        assert_eq!(old.role, CertificateRole::Tagger);
        assert!(!old.valid_on(20_000) && !verify_certificate(&old));
    }

    #[test]
    fn a_tagger_certificate_reaches_the_root_through_one_node_certificate_only() {
        let root = SigningKey::from_bytes(&[3; 32]);
        let root_key = encode_key(&root.verifying_key());
        let member = SigningKey::from_bytes(&[4; 32]);
        let member_key = encode_key(&member.verifying_key());
        let day = 20_000;
        let mut tagger = certify(&member, "T", day);
        assert!(!chain_reaches(&tagger, &root_key, day), "no chain attached");
        tagger.issuer_certificate = Some(Box::new(certify_role(
            &root,
            CertificateRole::Node,
            &member_key,
            day,
        )));
        assert!(chain_reaches(&tagger, &root_key, day));
        assert!(
            !chain_reaches(&tagger, &root_key, day + NODE_DAYS),
            "node certificate expired"
        );
        let stranger = SigningKey::from_bytes(&[5; 32]);
        assert!(!chain_reaches(
            &tagger,
            &encode_key(&stranger.verifying_key()),
            day
        ));

        // A tagger certificate standing in for the node's, and a node certificate of another key.
        let mut as_tagger = tagger.clone();
        as_tagger.issuer_certificate = Some(Box::new(certify(&root, &member_key, day)));
        assert!(!chain_reaches(&as_tagger, &root_key, day));
        let mut other = tagger.clone();
        other.issuer_certificate = Some(Box::new(certify_role(
            &root,
            CertificateRole::Node,
            "X",
            day,
        )));
        assert!(!chain_reaches(&other, &root_key, day));

        // Two levels: the node certificate itself carries a chain.
        let mut nested = tagger.clone();
        let mut node = *nested.issuer_certificate.take().unwrap();
        node.issuer_certificate = Some(Box::new(certify_role(
            &root,
            CertificateRole::Node,
            &root_key,
            day,
        )));
        nested.issuer_certificate = Some(Box::new(node));
        assert!(!chain_reaches(&nested, &root_key, day));
    }

    #[test]
    fn a_revocation_list_is_signed_by_the_root_and_names_taggers_by_hash() {
        let root = SigningKey::from_bytes(&[6; 32]);
        let root_key = encode_key(&root.verifying_key());
        let list = sign_revocations(
            &root,
            RevocationList {
                issuer_key: String::new(),
                day: 20_000,
                version: 0,
                revoked: vec![
                    crate::Revocation {
                        role: CertificateRole::Node,
                        key: "N".into(),
                        reason: None,
                        successor: None,
                    },
                    crate::Revocation {
                        role: CertificateRole::Tagger,
                        key: key_hash("T"),
                        reason: Some(crate::RevocationReason::Compromised),
                        successor: Some("T2".into()),
                    },
                ],
                delegations: vec![
                    crate::Delegation {
                        filter: "slop".into(),
                        holder_key: "H1".into(),
                        url: "http://filters-holder:7005".into(),
                        day: 19_000,
                        successors: Vec::new(),
                        compromised: Vec::new(),
                    },
                    crate::Delegation {
                        filter: "slop".into(),
                        holder_key: "H2".into(),
                        url: "http://filters-holder:7005".into(),
                        day: 19_500,
                        successors: vec![crate::Successor {
                            holder_key: "H3".into(),
                            url: "http://filters-pi:7005".into(),
                        }],
                        compromised: vec!["H1".into()],
                    },
                ],
                signature: String::new(),
            },
        );
        assert!(verify_revocations(&list, &root_key));
        assert_eq!(
            crate::community::holder(&list.delegations, "slop").map(|d| d.holder_key.as_str()),
            Some("H2"),
            "the newest delegation is in force"
        );
        assert!(crate::community::holder(&list.delegations, "useful").is_none());
        let mut handed = list.clone();
        handed.delegations.pop();
        assert!(
            !verify_revocations(&handed, &root_key),
            "delegations are signed"
        );
        let mut reordered = list.clone();
        reordered.delegations[1].successors.clear();
        assert!(
            !verify_revocations(&reordered, &root_key),
            "the holder order is signed"
        );
        assert_eq!(key_hash("T").len(), 64);
        assert_ne!(list.revoked[1].key, "T");
        let mut forged = list.clone();
        forged.revoked.pop();
        assert!(!verify_revocations(&forged, &root_key));
        let other = SigningKey::from_bytes(&[7; 32]);
        assert!(!verify_revocations(
            &list,
            &encode_key(&other.verifying_key())
        ));
        let json = serde_json::to_value(&list.revoked[0]).unwrap();
        assert_eq!(json, serde_json::json!({ "role": "node", "key": "N" }));
    }

    #[test]
    fn a_filter_index_is_signed_by_its_host() {
        let host = SigningKey::from_bytes(&[9; 32]);
        let host_key = encode_key(&host.verifying_key());
        let index = sign_filter_index(
            &host,
            FilterIndex {
                host_key: String::new(),
                day: 20_000,
                filters: vec![crate::FilterInfo {
                    name: "transphobic".into(),
                    tier: crate::Tier::Label,
                    tone: Some("red".into()),
                    title: Some("Transphobic".into()),
                    description: None,
                    criteria: Some("Pages that deny trans people's existence.".into()),
                }],
                signature: String::new(),
            },
        );
        assert!(verify_filter_index(&index, &host_key));
        let mut retoned = index.clone();
        retoned.filters[0].tone = Some("green".into());
        assert!(!verify_filter_index(&retoned, &host_key));
        let other = encode_key(&SigningKey::from_bytes(&[10; 32]).verifying_key());
        assert!(!verify_filter_index(&index, &other));
        let json = serde_json::to_value(&index.filters[0]).unwrap();
        assert_eq!(json["use"], "label");
        assert!(json.get("description").is_none());
    }

    #[test]
    fn the_root_variable_takes_a_url_and_a_key() {
        let key = encode_key(&SigningKey::from_bytes(&[8; 32]).verifying_key());
        let root = crate::parse_root(Some(&format!(" http://engine-1:7004/ {key} "))).unwrap();
        assert_eq!(
            root,
            Some(crate::Root {
                url: "http://engine-1:7004".into(),
                key: key.clone()
            })
        );
        assert_eq!(crate::parse_root(Some("  ")).unwrap(), None);
        assert_eq!(crate::parse_root(None).unwrap(), None);
        for bad in [
            "http://engine-1:7004",
            "nope key",
            &format!("http://a {key} extra"),
        ] {
            assert!(crate::parse_root(Some(bad)).is_err(), "{bad}");
        }
    }

    fn scratch_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("myriad-signing-{}", nonce()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The tag vectors the browser's tagger script is checked against by hand (D0076), so the
    /// bytes a browser signs are the bytes `Tag::signed_bytes` makes.
    #[test]
    fn tag_vectors_shared_with_the_browser_match() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../web/static/tag-vectors.json")).unwrap();
        let seed = vectors["seed_hex"].as_str().unwrap();
        let seed: Vec<u8> = (0..seed.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&seed[i..i + 2], 16).unwrap())
            .collect();
        let key = SigningKey::from_bytes(&seed.try_into().unwrap());
        let public_key = encode_key(&key.verifying_key());
        assert_eq!(vectors["public_key"], public_key.as_str());
        let tags = vectors["tags"].as_array().unwrap();
        let (mut expected, mut computed) = (Vec::new(), Vec::new());
        for vector in tags {
            let tag: Tag = serde_json::from_value(vector.clone()).unwrap();
            let bytes = tag.signed_bytes();
            let signature = sign(&key, &bytes);
            expected.push((vector["signed_bytes"].clone(), vector["signature"].clone()));
            computed.push((String::from_utf8(bytes).unwrap().into(), signature.into()));
        }
        assert_eq!(expected, computed);
    }

    #[test]
    fn created_key_is_private_and_loads_back() {
        let dir = scratch_dir();
        let path = dir.join("filters.key");
        let created = load_or_create(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.trim_end().len(), 43, "{text}");
        assert!(!text.contains('='));
        let loaded = load_or_create(&path).unwrap();
        assert_eq!(created.to_bytes(), loaded.to_bytes());
        assert!(create(&path).is_err(), "an existing key is never replaced");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_files_are_written_whole_and_their_directory_synced() {
        let dir = scratch_dir();
        let path = dir.join("maintainer.token");
        create_private(&path, "secret").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret\n");
        assert!(create_private(&path, "other").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret\n");
        // A bare file name syncs the working directory; a missing directory is an error.
        crate::disk::sync_parent(Path::new("node.key")).unwrap();
        crate::disk::sync_parent(&dir.join("absent/node.key")).unwrap_err();
        assert!(create_private(&dir.join("absent/node.key"), "x").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn signatures_cover_exact_bytes_and_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = encode_key(&key.verifying_key());
        let signature = sign(&key, b"body");
        assert_eq!(public.len(), 43);
        assert_eq!(signature.len(), 86);
        assert!(verify(&public, b"body", &signature));
        assert!(!verify(&public, b"bodY", &signature));
        let other = encode_key(&SigningKey::from_bytes(&[8; 32]).verifying_key());
        assert!(!verify(&other, b"body", &signature));
        assert!(!verify(&public, b"body", "not base64!"));
        assert!(!verify("short", b"body", &signature));
        assert_eq!(URL_SAFE_NO_PAD.decode(nonce()).unwrap().len(), 16);
    }

    #[test]
    fn tags_certificates_and_manifests_verify_and_detect_changes() {
        let issuer = SigningKey::from_bytes(&[1; 32]);
        let tagger = SigningKey::from_bytes(&[2; 32]);
        let certificate = certify(&issuer, &encode_key(&tagger.verifying_key()), 20_380);
        assert!(verify_certificate(&certificate));
        let mut later = certificate.clone();
        later.day += 1;
        assert!(!verify_certificate(&later), "the day is signed");

        let mut tag = Tag {
            id: "page:blog.test:7100/page/1".into(),
            filter: "slop".into(),
            direction: TagDirection::Belongs,
            day: 20_390,
            certificate: None,
            signature: None,
        };
        assert!(!verify_tag(&tag), "anonymous");
        sign_tag(&tagger, certificate.clone(), &mut tag);
        assert!(verify_tag(&tag));
        let mut moved = tag.clone();
        moved.filter = "useful".into();
        assert!(!verify_tag(&moved), "the filter is signed");
        let mut forged = tag.clone();
        forged.certificate = Some(later);
        assert!(!verify_tag(&forged), "the certificate must verify too");
        // A tag signature never passes as a certificate signature, thanks to the kind line.
        let mut swapped = certificate;
        swapped.signature = tag.signature.clone().unwrap();
        assert!(!verify_certificate(&swapped));

        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier: Tier::Block,
            version: 1,
            expires_at: 2,
            n: 3,
            fp_one_in: 1_000,
            seed: "s".into(),
            bloom_sha256: "f".into(),
            levels: Vec::new(),
        };
        let signed = sign_manifest(&issuer, manifest);
        assert!(verify_manifest(&signed, &issuer.verifying_key()));
        assert!(!verify_manifest(&signed, &tagger.verifying_key()));
        let mut bumped = signed.clone();
        bumped.manifest.version = 2;
        assert!(!verify_manifest(&bumped, &issuer.verifying_key()));
    }
}
