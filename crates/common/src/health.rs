//! Response of every service's `GET /health`.

use serde::{Deserialize, Serialize};

use crate::crawl::CrawlerActivity;

/// Response of every service's `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub service: String,
    pub version: String,
    /// Set by the crawler only, left out of the JSON elsewhere (D0010).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crawler: Option<CrawlerActivity>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_serializes_with_expected_field_names() {
        let health = Health {
            service: "index".into(),
            version: "0.1.0".into(),
            crawler: None,
        };
        assert_eq!(
            serde_json::to_value(&health).unwrap(),
            serde_json::json!({ "service": "index", "version": "0.1.0" })
        );
    }

    #[test]
    fn crawler_health_carries_its_activity() {
        let health = Health {
            service: "crawler".into(),
            version: "0.1.0".into(),
            crawler: Some(CrawlerActivity {
                last_activity_secs: None,
                in_flight: 2,
                panicked: 0,
            }),
        };
        let json = serde_json::to_value(&health).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "service": "crawler",
                "version": "0.1.0",
                "crawler": { "last_activity_secs": null, "in_flight": 2, "panicked": 0 }
            })
        );
        assert_eq!(serde_json::from_value::<Health>(json).unwrap(), health);
    }
}
