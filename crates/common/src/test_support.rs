//! Helpers the services' tests share. Compiled for `common`'s own tests and for the crates that
//! enable the `test-support` feature in their `[dev-dependencies]`; a release build has none.

use std::fmt::Debug;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use tokio::net::TcpListener;

use crate::config::Settings;

/// A service's parser as `check_default_file` and `check_unknown_key` call it.
type Parse<'a, T> = &'a dyn Fn(&dyn Fn(&str) -> Option<String>) -> Result<T, String>;

/// The default file `text` (named `file` in failures) holds the built-in defaults, names no
/// key the parser does not read, and lists every variable the parser reads, set or as a
/// commented example. `extra` are variables set for that last read, such as an engine URL that
/// makes the settings behind it read; `ignored` are variables read only to be refused.
pub fn check_default_file<T: PartialEq + Debug>(
    text: &str,
    file: &str,
    extra: &[(&str, &str)],
    ignored: &[&str],
    parse: Parse<T>,
) {
    let settings = Settings::parse(text).unwrap();
    let defaults = parse(&|_| None).unwrap();
    let from_file = parse(&|name| settings.file_value(name).map(str::to_owned)).unwrap();
    assert_eq!(
        from_file, defaults,
        "{file} differs from the built-in defaults"
    );
    parse(&|name| settings.var(name)).unwrap();
    settings.check_unknown().expect("no unknown keys");
    let read = Mutex::new(Vec::new());
    parse(&|name| {
        read.lock().unwrap().push(name.to_owned());
        extra
            .iter()
            .find(|(asked, _)| *asked == name)
            .map(|(_, value)| (*value).to_owned())
    })
    .unwrap();
    for name in read.into_inner().unwrap() {
        if ignored.contains(&name.as_str()) {
            continue;
        }
        let key = name["MYRIAD_".len()..].to_ascii_lowercase();
        let listed = text.lines().any(|line| {
            line.trim_start_matches("# ")
                .starts_with(&format!("{key} = "))
        });
        assert!(listed, "{key} missing from {file}");
    }
}

/// A file (`text`) with the misspelt key `typo` parses, and then fails `check_unknown` naming it.
pub fn check_unknown_key<T>(text: &str, typo: &str, parse: Parse<T>) {
    let settings = Settings::parse(text).unwrap();
    assert!(parse(&|name| settings.var(name)).is_ok());
    let err = settings.check_unknown().unwrap_err();
    assert!(err.contains(typo), "{err}");
}

/// Makes the store of `dir` refuse every write of the document `name`, as a full disk would, until
/// [`allow_document`].
pub fn refuse_document(dir: &Path, name: &str) {
    let conn = rusqlite::Connection::open(dir.join(crate::store::FILE)).unwrap();
    for event in ["INSERT", "UPDATE"] {
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS refuse_{event}_{} BEFORE {event} ON documents \
             WHEN NEW.name = '{name}' BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            name.replace(['.', '-'], "_")
        ))
        .unwrap();
    }
}

/// Lifts [`refuse_document`].
pub fn allow_document(dir: &Path, name: &str) {
    let conn = rusqlite::Connection::open(dir.join(crate::store::FILE)).unwrap();
    for event in ["INSERT", "UPDATE"] {
        conn.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS refuse_{event}_{};",
            name.replace(['.', '-'], "_")
        ))
        .unwrap();
    }
}

/// Serves `router` on a free local port and returns its base URL.
pub async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

/// Waits up to 30 s for `ready` to hold; panics naming `what` otherwise.
pub async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..3_000 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}
