//! Blocking work run off the async workers.

/// How a blocking task ended, without the panic message a `JoinError` displays: it can quote
/// the query (D0006) or a page. `common`'s panic hook logs where the panic was.
pub(crate) fn ended(err: &tokio::task::JoinError) -> &'static str {
    if err.is_panic() {
        "panicked"
    } else {
        "was cancelled"
    }
}
