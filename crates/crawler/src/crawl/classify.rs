//! The classifier program (`MYRIAD_CLASSIFIER`): labels public HTML pages, and its labels go to
//! the node's filters service. It is started once and fed one page at a time, as a JSON line
//! `{"url","html"}` on stdin answered by a line `{"labels":[...]}` on stdout.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use url::Url;

use super::Crawler;

/// One page's answer, the first one included, for which the program may still be loading its rules.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// Wait for the filters service to take one label.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest answer line.
const MAX_ANSWER_BYTES: u64 = 64 * 1024;
/// Labels taken from one answer.
const MAX_LABELS: usize = 16;

pub(super) struct Running {
    /// Killed when dropped.
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(serde::Deserialize)]
struct Answer {
    labels: Vec<String>,
}

fn start(program: &Path) -> io::Result<Running> {
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    Ok(Running {
        _child: child,
        stdin,
        stdout,
    })
}

async fn ask(running: &mut Running, line: &[u8]) -> io::Result<Vec<String>> {
    running.stdin.write_all(line).await?;
    running.stdin.flush().await?;
    let mut answer = Vec::new();
    (&mut running.stdout)
        .take(MAX_ANSWER_BYTES)
        .read_until(b'\n', &mut answer)
        .await?;
    if answer.last() != Some(&b'\n') {
        return Err(io::Error::other("the answer ended early or is too long"));
    }
    let answer: Answer = serde_json::from_slice(&answer)?;
    Ok(answer.labels)
}

impl Crawler {
    /// The classifier's labels for the page, those that are filter names; none without a
    /// classifier, and none if it fails or takes too long, after which it is started anew.
    pub(super) async fn classify(&self, url: &Url, html: &str) -> Vec<String> {
        let Some(program) = &self.config.classifier else {
            return Vec::new();
        };
        let mut line = serde_json::json!({ "url": url.as_str(), "html": html }).to_string();
        line.push('\n');
        let mut slot = self.classifier.lock().await;
        // Out of the slot while asked, so a half-done exchange is never continued.
        let running = match slot.take() {
            Some(running) => Ok(running),
            None => start(program),
        };
        let answered = match running {
            Ok(mut running) => {
                tokio::time::timeout(ANSWER_TIMEOUT, ask(&mut running, line.as_bytes()))
                    .await
                    .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
                    .inspect(|_| *slot = Some(running))
            }
            Err(err) => Err(err),
        };
        match answered {
            Ok(labels) => labels
                .into_iter()
                .filter(|label| common::filters::is_filter_name(label))
                .take(MAX_LABELS)
                .collect(),
            Err(err) => {
                tracing::warn!(%url, "classifier failed, page left unlabelled: {err}");
                Vec::new()
            }
        }
    }

    /// Adds the page to the filters its labels name on the node's filters service. A label that
    /// service does not take from the classifier is refused there and only logged.
    pub(super) async fn send_labels(&self, url: &Url, labels: &[String]) {
        let Some((service, token_file)) = &self.config.label_sink else {
            return;
        };
        let Ok(page) = common::canonical_page_id(url.as_str()) else {
            return;
        };
        if labels.is_empty() {
            return;
        }
        // Read each time: the filters service creates the file on its first start.
        let token = match std::fs::read_to_string(token_file) {
            Ok(token) => token,
            Err(err) => {
                tracing::warn!("MYRIAD_CLASSIFIER_TOKEN_FILE: {err}");
                return;
            }
        };
        let body = serde_json::json!({ "id": format!("page:{page}") });
        for label in labels {
            let sent = self
                .index
                .post(format!("{service}/classifier/{label}"))
                .bearer_auth(token.trim())
                .timeout(SEND_TIMEOUT)
                .json(&body)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            if let Err(err) = sent {
                tracing::warn!(label, "label not taken: {}", err.without_url());
            }
        }
    }
}
