//! `shinigami-labels`: Shinigami Eyes labels for a live node's Wikipedia pages, see
//! `testbed::shinigami_labels`. Settings from variables: `MYRIAD_INDEX_URL`,
//! `MYRIAD_FILTERS_MAINTAINER_URL`, `MYRIAD_MAINTAINER_TOKEN_FILE`, `MYRIAD_SHINIGAMI_DIR` and
//! `MYRIAD_SHINIGAMI_INTERVAL_SECS` (600). Without filter files in the directory it exits, so the
//! labels are off.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use testbed::shinigami_labels::{FILTERS, Import};

#[tokio::main]
async fn main() -> ExitCode {
    common::init_tracing();
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let (Some(index), Some(maintainer), Some(token), Some(dir)) = (
        var("MYRIAD_INDEX_URL"),
        var("MYRIAD_FILTERS_MAINTAINER_URL"),
        var("MYRIAD_MAINTAINER_TOKEN_FILE"),
        var("MYRIAD_SHINIGAMI_DIR"),
    ) else {
        eprintln!(
            "shinigami-labels: set MYRIAD_INDEX_URL, MYRIAD_FILTERS_MAINTAINER_URL, \
             MYRIAD_MAINTAINER_TOKEN_FILE and MYRIAD_SHINIGAMI_DIR"
        );
        return ExitCode::from(2);
    };
    let interval = match var("MYRIAD_SHINIGAMI_INTERVAL_SECS").map(|v| v.trim().parse::<u64>()) {
        None => Duration::from_secs(600),
        Some(Ok(secs)) if secs > 0 => Duration::from_secs(secs),
        Some(_) => {
            eprintln!("shinigami-labels: MYRIAD_SHINIGAMI_INTERVAL_SECS must be a positive number");
            return ExitCode::from(2);
        }
    };
    let mut import = match Import::new(&index, &maintainer, Path::new(&token), Path::new(&dir)) {
        Ok(import) => import,
        Err(err) => {
            tracing::warn!("Shinigami Eyes labels off: {err}");
            return ExitCode::SUCCESS;
        }
    };
    tracing::info!(
        filters = ?FILTERS,
        interval_s = interval.as_secs(),
        "Shinigami Eyes labels on: reference sets from the published filters"
    );
    loop {
        match import.round().await {
            Ok(round) => tracing::info!(
                pages = round.pages,
                tested = round.tested,
                articles = round.articles,
                transphobic = round.labelled[0],
                trans_friendly = round.labelled[1],
                sets_sent = round.sent,
                "Shinigami Eyes labels"
            ),
            // The index or the filters service may still be starting; the next round retries.
            Err(err) => tracing::warn!("Shinigami Eyes labels: {err}"),
        }
        tokio::time::sleep(interval).await;
    }
}
