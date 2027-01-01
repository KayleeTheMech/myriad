//! The panic hook every service installs through [`crate::init_tracing`]. Rust's default hook
//! prints the panic message to stderr, the container log, and a message can quote a URL or a
//! query (D0006, D0007). This hook logs where the panic happened, never what it said.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind};

thread_local! {
    static EXPECTED: Cell<bool> = const { Cell::new(false) };
}

/// Runs a parser of untrusted input that is known to panic on broken files: the caller skips the input, so the
/// panic is logged at debug only.
pub fn catch_expected<T>(parse: impl FnOnce() -> T) -> std::thread::Result<T> {
    let before = EXPECTED.replace(true);
    let result = catch_unwind(AssertUnwindSafe(parse));
    EXPECTED.set(before);
    result
}

/// Replaces the process's panic hook with [`log_location`].
pub fn install_hook() {
    std::panic::set_hook(Box::new(log_location));
}

/// Logs the panicking thread and the panic's `file:line` at error, without the payload.
fn log_location(info: &PanicHookInfo<'_>) {
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("unnamed");
    match info.location() {
        Some(at) if EXPECTED.get() => {
            tracing::debug!(thread, "panicked at {}:{}", at.file(), at.line())
        }
        Some(at) => tracing::error!(thread, "panicked at {}:{}", at.file(), at.line()),
        None => tracing::error!(thread, "panicked"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_panic_is_logged_with_its_location_and_thread_but_never_its_message() {
        const SENTINEL: &str = "sentinel-panic-9c41";
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let previous = std::panic::take_hook();
        install_hook();
        // The subscriber is the panicking thread's own, so other tests' panics are not captured.
        let outcome = std::thread::Builder::new()
            .name("panicking-worker".into())
            .spawn(move || {
                tracing::subscriber::with_default(subscriber, || {
                    // An expected panic stays out of the log, which the one location below shows.
                    assert!(catch_expected(|| panic!("{SENTINEL}")).is_err());
                    panic!("fetching http://{SENTINEL}.test/?q={SENTINEL}")
                })
            })
            .unwrap()
            .join();
        std::panic::set_hook(previous);
        assert!(outcome.is_err(), "the thread panicked");

        let logged = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("ERROR"), "{logged}");
        let at = format!("panicked at {}:", file!());
        let line = logged
            .split_once(&at)
            .map(|(_, rest)| rest.chars().take_while(char::is_ascii_digit).count());
        assert!(line.is_some_and(|digits| digits > 0), "{logged}");
        assert!(logged.contains("panicking-worker"), "{logged}");
        assert!(!logged.contains(SENTINEL), "{logged}");
        assert_eq!(logged.matches("panicked at").count(), 1, "{logged}");
    }
}
