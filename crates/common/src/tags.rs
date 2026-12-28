//! A tagger's vote on a page or a domain.

use serde::{Deserialize, Serialize};

use crate::community::Certificate;
use crate::config::Vars;
use crate::wire::signed_bytes;

/// The probation the filters service applies unless `MYRIAD_TAG_PROBATION_DAYS` says otherwise.
pub const DEFAULT_PROBATION_DAYS: u32 = 7;

/// `MYRIAD_TAG_PROBATION_DAYS`, 0 to 14 (D0054), or `None` when unset: the filters service
/// applies it and the web mirrors it for the message after a vote.
pub fn probation_days(v: &Vars) -> Result<Option<u32>, String> {
    v.with("MYRIAD_TAG_PROBATION_DAYS", |days| {
        days.parse::<u32>()
            .ok()
            .filter(|n| *n <= 14)
            .ok_or_else(|| "a whole number of days from 0 to 14".to_owned())
    })
}

/// A tagger's vote on one id (README: "belonging or not belonging to a filter").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagDirection {
    Belongs,
    DoesNotBelong,
}

/// Why a filters service answers `POST /tags` with 409.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// The block filter was handed to other holders; the tag belongs at one of them.
    Delegated,
    /// A resubmission older than the tagger's pending vote; never acceptable.
    Stale,
}

/// The JSON body of that 409: `{"error":"delegated"}` or `{"error":"stale"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagConflict {
    pub error: Conflict,
}

/// Body of a filter maintainer's `POST /tags`: exactly D0007's fields, nothing about the
/// tagger's client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    /// `page:<canonical page id>` or `domain:<domain id>` (D0001, D0050).
    pub id: String,
    pub filter: String,
    pub direction: TagDirection,
    /// Days since the Unix epoch; never a finer time.
    pub day: u32,
    /// `None` makes the vote anonymous: a report only (D0054).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
    /// By the certificate's tagger key over [`Tag::signed_bytes`], unpadded base64url; present
    /// with a certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Tag {
    /// The bytes the tagger key signs: id, filter, direction and day.
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            id: &'a str,
            filter: &'a str,
            direction: TagDirection,
            day: u32,
        }
        signed_bytes(
            "tag",
            &Signed {
                id: &self.id,
                filter: &self.filter,
                direction: self.direction,
                day: self.day,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::community::{CertificateRole, Permissions};
    use crate::releases::{ReleaseManifest, Tier};

    fn tag() -> Tag {
        Tag {
            id: "page:blog.test:7100/page/1".into(),
            filter: "slop".into(),
            direction: TagDirection::DoesNotBelong,
            day: 20_386,
            certificate: Some(Certificate {
                tagger_key: "T".into(),
                issuer_key: "I".into(),
                day: 20_380,
                role: CertificateRole::Tagger,
                expires: 20_469,
                depth: 0,
                permissions: Permissions::default(),
                address: None,
                signature: "C".into(),
                issuer_certificate: None,
            }),
            signature: Some("S".into()),
        }
    }

    #[test]
    fn tag_wire_format_has_adr_0007_fields_only() {
        let json = serde_json::to_value(tag()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "page:blog.test:7100/page/1",
                "filter": "slop",
                "direction": "does_not_belong",
                "day": 20_386,
                "certificate": {
                    "tagger_key": "T", "issuer_key": "I", "day": 20_380, "role": "tagger",
                    "expires": 20_469, "depth": 0,
                    "permissions": { "certify_taggers": false, "certify_nodes": false },
                    "signature": "C"
                },
                "signature": "S"
            })
        );
        let anonymous = serde_json::json!({
            "id": "domain:blog.test", "filter": "slop", "direction": "belongs", "day": 1
        });
        let parsed: Tag = serde_json::from_value(anonymous.clone()).unwrap();
        assert!(parsed.certificate.is_none() && parsed.signature.is_none());
        assert_eq!(serde_json::to_value(&parsed).unwrap(), anonymous);
    }

    #[test]
    fn signed_bytes_name_their_kind_and_leave_out_signatures() {
        let tag = tag();
        assert_eq!(
            String::from_utf8(tag.signed_bytes()).unwrap(),
            "myriad tag v1\n\
             {\"id\":\"page:blog.test:7100/page/1\",\"filter\":\"slop\",\"direction\":\"does_not_belong\",\"day\":20386}"
        );
        let certificate = tag.certificate.unwrap();
        assert_eq!(
            String::from_utf8(certificate.signed_bytes()).unwrap(),
            "myriad tagger-certificate v1\n{\"tagger_key\":\"T\",\"issuer_key\":\"I\",\"day\":20380,\
             \"expires\":20469,\"depth\":0,\"permissions\":{\"certify_taggers\":false,\"certify_nodes\":false}}"
        );
        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier: Tier::Block,
            version: 3,
            expires_at: 1_800_000_000,
            n: 10_000,
            fp_one_in: 1_000,
            seed: "s".into(),
            bloom_sha256: "f".into(),
            levels: Vec::new(),
        };
        let bytes = manifest.signed_bytes();
        assert!(bytes.starts_with(b"myriad release v1\n{\"filter\":\"slop\",\"tier\":\"block\""));
        let json = serde_json::to_string(&manifest).unwrap();
        let round_trip: ReleaseManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(round_trip.signed_bytes(), bytes);
    }
}
