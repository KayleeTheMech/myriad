//! Testbed for Collective of Myriads.
//!
//! `mock_sites` backs the `mock-sites` binary: the generated web (clean, mixed and slop hosts,
//! `intranet.test`) and the Wikipedia hosts the nodes crawl. `wiki_sample` backs the `wiki-sample`
//! binary that prepares the Wikipedia pages.
//!
//! The container tests in `tests/` run against the three compose nodes (`make feature-test`,
//! `make wikipedia-test`) or the single node (`make node-test`); `tests/support` describes the
//! nodes. Taggers come with the filters (D0003).

pub mod generate;
pub mod mock_sites;
pub mod shinigami;
pub mod shinigami_id;
pub mod shinigami_labels;
pub mod shinigami_proxy;
pub mod wiki_sample;
