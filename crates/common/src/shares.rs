//! Shared crawl responsibility among high-trust nodes (`docs/design-crawl-shares.md`): what a
//! node offers to crawl, the federation answer that carries it, and the share a crawler gets.

use serde::{Deserialize, Serialize};

/// Seconds between a crawler's offers to its engine, and between an engine's requests to its
/// high-trust peers.
pub const ROUND_SECS: u64 = 30;
/// Most seeds one offer names.
pub const MAX_SHARED_SEEDS: usize = 1_000;
/// Longest seed URL taken, as the crawler's bound on queued URLs.
pub const MAX_SEED_BYTES: usize = 2_048;
/// Largest offer, and so largest `POST /crawl/share` body and federation answer: every seed at its
/// longest with quotes and comma, plus the other fields.
pub const MAX_OFFER_BYTES: usize = MAX_SHARED_SEEDS * (MAX_SEED_BYTES + 3) + 4 * 1024;
/// Largest `POST /crawl/share` answer: every seed of a few full offers. The engine keeps its
/// answer within it and the crawler reads no more.
pub const MAX_SHARE_BYTES: usize = 8 * MAX_OFFER_BYTES;

/// What a node's crawler offers to crawl for its high-trust peers; the body of the engine's
/// `POST /crawl/share`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlOffer {
    /// `MYRIAD_SHARED_SEEDS`: http or https URLs.
    pub seeds: Vec<String>,
    /// `MYRIAD_MAX_SITE_HOPS`; absent for unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_hops: Option<u32>,
    /// `MYRIAD_BANDWIDTH_KBPS`.
    pub bandwidth_kib_per_sec: u64,
    /// The most pages the node's index should take; absent for no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_index_pages: Option<u64>,
}

impl CrawlOffer {
    /// Why the offer is refused: too many seeds, a seed too long or not an http(s) URL with a host.
    pub fn problem(&self) -> Option<String> {
        if self.seeds.len() > MAX_SHARED_SEEDS {
            return Some(format!("seeds: at most {MAX_SHARED_SEEDS}"));
        }
        let bad = self
            .seeds
            .iter()
            .find(|seed| seed.len() > MAX_SEED_BYTES || site_of(seed).is_none())?;
        Some(format!(
            "seeds: {:?} is not an http(s) URL of at most {MAX_SEED_BYTES} bytes",
            bad.chars().take(80).collect::<String>()
        ))
    }
}

/// The answer to `POST /federation/crawl-offer`, signed with the node key like a search answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferAnswer {
    /// The request's nonce, so an answer cannot be replayed to another request.
    pub nonce: String,
    /// The answering node's public key.
    pub key: String,
    /// Its live offer; `null` while it takes no part.
    pub offer: Option<CrawlOffer>,
}

/// The answer to `POST /crawl/share`: what this node crawls of the shared seeds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlShare {
    /// Seeds of the sites this node owns, its own and other claimants', sorted.
    pub seeds: Vec<String>,
    /// Sites other nodes own ([`site_of`]); this node's crawl does not enter them.
    pub elsewhere: Vec<String>,
    /// Keys of the nodes whose offers counted, this node's included, sorted.
    pub nodes: Vec<String>,
}

/// The site a URL belongs to for the split: its host without a leading `www.`, with the port when
/// it is not the scheme's default. `None` for anything but an http(s) URL with a host.
pub fn site_of(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str().filter(|host| !host.is_empty())?;
    Some(site_of_host(host, url.port()))
}

/// [`site_of`] for a host and its non-default port, as a crawler sees a link.
pub fn site_of_host(host: &str, port: Option<u16>) -> String {
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(seeds: &[&str]) -> CrawlOffer {
        CrawlOffer {
            seeds: seeds.iter().map(|s| (*s).to_owned()).collect(),
            site_hops: Some(1),
            bandwidth_kib_per_sec: 256,
            max_index_pages: None,
        }
    }

    #[test]
    fn sites_drop_www_and_default_ports_and_keep_subdomains() {
        assert_eq!(
            site_of("https://de.wikipedia.org/wiki/Berlin").as_deref(),
            Some("de.wikipedia.org")
        );
        assert_eq!(
            site_of("https://www.Reddit.com:443/r/x").as_deref(),
            Some("reddit.com")
        );
        assert_eq!(
            site_of("http://blog.test:7100/").as_deref(),
            Some("blog.test:7100")
        );
        assert_eq!(site_of("ftp://example.org/"), None);
        assert_eq!(site_of("not a url"), None);
        assert_eq!(site_of_host("WWW.Example.org", None), "example.org");
    }

    #[test]
    fn offers_are_bounded_and_need_web_urls() {
        assert_eq!(offer(&["https://reddit.com/"]).problem(), None);
        assert!(offer(&["mailto:a@b.test"]).problem().is_some());
        let long = format!("https://a.test/{}", "x".repeat(MAX_SEED_BYTES));
        assert!(offer(&[&long]).problem().is_some());
        let many: Vec<String> = (0..=MAX_SHARED_SEEDS)
            .map(|n| format!("https://s{n}.test/"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(offer(&refs).problem().is_some());
    }

    #[test]
    fn unknown_limits_are_left_out_of_the_json() {
        let json = serde_json::to_value(CrawlOffer {
            site_hops: None,
            ..offer(&[])
        })
        .unwrap();
        let expected = serde_json::json!({ "seeds": [], "bandwidth_kib_per_sec": 256 });
        assert_eq!(json, expected);
        let answer = OfferAnswer {
            nonce: "n".into(),
            key: "k".into(),
            offer: None,
        };
        assert_eq!(
            serde_json::to_value(&answer).unwrap()["offer"],
            serde_json::Value::Null
        );
    }
}
