use std::sync::atomic::Ordering;

use reqwest::StatusCode;
use serde_json::{Value, json};

use common::TagDirection::Belongs;

use super::*;
use crate::testutil::{Service, node, public, taggers, votes};

async fn export_record(service: &Service, filter: &str) -> (StatusCode, Value) {
    let response = service
        .maintainer_request(reqwest::Method::GET, &format!("/filters/{filter}/record"))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.json().await.unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn a_block_filter_record_moves_to_a_new_holder_who_releases_above_its_version() {
    let old = Service::start(&[]).await;
    let group = taggers(&old, &node(1), 3);
    let mut tags = votes(&old, &group, "page:slop.test/1", "slop", Belongs);
    tags.extend(votes(&old, &group, "page:slop.test/2", "slop", Belongs));
    old.send_all(tags).await;
    old.release().await;
    let old_version = old.served_version("slop").await.unwrap();

    let (status, record) = export_record(&old, "slop").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(record["holder_key"], json!(old.filters.public_key));
    assert_eq!(record["record"]["version"], json!(old_version));
    assert!(record["record"]["verdicts"]["page:slop.test/1"].is_object());
    // Nothing per vote or per tagger leaves with it.
    let text = record.to_string();
    assert!(
        !text.contains("tagger_ref") && !text.contains("pending"),
        "{text}"
    );
    let (status, _) = export_record(&old, "useful").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "labels are not handed over"
    );

    // A new holder whose clock runs behind the old one's still releases above it.
    let new = Service::start(&[]).await;
    new.clock.fetch_sub(3_600, Ordering::SeqCst);
    let (status, imported) = new
        .post_text("/filters/slop/record", Some(record.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert!(imported.contains("\"verdicts_taken\":2"), "{imported}");
    new.release().await;
    let new_version = new.served_version("slop").await.unwrap();
    assert!(new_version > old_version, "{new_version} {old_version}");
    let entries = new.entries("slop").await;
    assert!(entries.contains_key("page:slop.test/1") && entries.contains_key("page:slop.test/2"));
    // The floor survives a restart.
    let restarted = new.restart(&[]).await;
    restarted.release().await;
    assert!(restarted.served_version("slop").await.unwrap() > new_version);

    // A record its named key did not sign, or of another filter, or a host's own: refused.
    let mut forged = record.clone();
    forged["holder_key"] = json!(public(&node(1)));
    let mut tampered = record.clone();
    tampered["record"]["verdicts"]["page:victim.test/1"] =
        record["record"]["verdicts"]["page:slop.test/1"].clone();
    let mut resigned: FilterRecord = serde_json::from_value(record.clone()).unwrap();
    resigned.signature = signing::sign(&node(1), &resigned.signed_bytes());
    for (n, bad) in [forged, tampered, serde_json::to_value(&resigned).unwrap()]
        .into_iter()
        .enumerate()
    {
        let (status, reason) = new.post_text("/filters/slop/record", Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{n}: {reason}");
    }
    let (status, _) = new
        .post_text("/filters/useful/record", Some(record.clone()))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "another filter's path");
    let (status, _) = old
        .post_text("/filters/slop/record", Some(record.clone()))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "its own record");

    // A version far in the future, signed by the old holder, would pin every later release.
    let mut future: FilterRecord = serde_json::from_value(record).unwrap();
    future.record.version = Some(u64::MAX);
    future.signature = signing::sign(&old.filters.key, &future.signed_bytes());
    let (status, reason) = new
        .post_text(
            "/filters/slop/record",
            Some(serde_json::to_value(&future).unwrap()),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reason}");
}

/// Records signed by earlier builds must keep verifying: the signed bytes are pinned.
#[test]
fn a_records_signed_bytes_stay_as_earlier_builds_signed_them() {
    let record = FilterRecord {
        filter: "slop".into(),
        holder_key: "K".into(),
        day: 20_000,
        record: Record {
            verdicts: Default::default(),
            reference: None,
            culls: Default::default(),
            version: Some(7),
        },
        signature: String::new(),
    };
    assert_eq!(
        String::from_utf8(record.signed_bytes()).unwrap(),
        "myriad filter-record v1\n{\"filter\":\"slop\",\"holder_key\":\"K\",\"day\":20000,\
         \"record\":{\"verdicts\":{},\"reference\":null,\"culls\":{\"accepted\":[],\
         \"dismissed\":[]},\"version\":7}}"
    );
}
