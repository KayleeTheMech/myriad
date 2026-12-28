//! The services' state documents in SQLite: one `state.db` per directory, one row per document.
//!
//! A document is addressed by the path its JSON file had: the directory holds the database, the
//! file name is the key. So `peers.json` in the data directory is the row `peers.json` of
//! `<data dir>/state.db`. A commit is durable (rollback journal, full sync, secure delete) and several documents can change in
//! one transaction ([`write_all`]); two processes may use one directory (`engine invite` beside a
//! running engine). A directory's old JSON files are imported by the first read of each, then
//! renamed `<name>.migrated`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;

/// The database file in a directory.
pub const FILE: &str = "state.db";

/// How long a writer waits for another process's transaction.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

struct Db {
    file: PathBuf,
    conn: Mutex<Connection>,
}

/// The open databases by directory, for the life of the process.
fn databases() -> &'static Mutex<HashMap<PathBuf, Arc<Db>>> {
    static DATABASES: OnceLock<Mutex<HashMap<PathBuf, Arc<Db>>>> = OnceLock::new();
    DATABASES.get_or_init(Mutex::default)
}

/// The directory's database and the document name of `path`.
fn locate(path: &Path) -> Result<(Arc<Db>, String), String> {
    let at = |err: &dyn std::fmt::Display| format!("{}: {err}", path.display());
    let name = path
        .file_name()
        .ok_or_else(|| at(&"no file name"))?
        .to_string_lossy()
        .into_owned();
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut open = databases().lock().unwrap();
    // A directory removed and made again (a test, `make reset`) leaves a connection to a deleted
    // file; its database is opened anew.
    if let Some(db) = open.get(dir)
        && db.file.exists()
    {
        return Ok((Arc::clone(db), name));
    }
    let db = Arc::new(Db::open(dir).map_err(|err| at(&err))?);
    open.insert(dir.to_owned(), Arc::clone(&db));
    Ok((db, name))
}

impl Db {
    fn open(dir: &Path) -> rusqlite::Result<Db> {
        let file = dir.join(FILE);
        let created = !file.exists();
        let conn = Connection::open(&file)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // The rollback journal goes after each commit and a deleted or replaced document is
        // overwritten with zeros, so a vote record that was dropped (D0054: no per-vote records
        // after a verdict) is not left in the file, as it is not in a rewritten JSON file's new copy.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents (name TEXT PRIMARY KEY, body BLOB NOT NULL) STRICT;",
        )?;
        conn.pragma_update(None, "user_version", 1)?;
        // Votes, user names and login MACs: readable by the owner only, as `disk::write_atomic`
        // keeps its files. The journal takes the mode of this file.
        #[cfg(unix)]
        if created {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        }
        #[cfg(not(unix))]
        let _ = created;
        Ok(Db {
            file,
            conn: Mutex::new(conn),
        })
    }

    fn get(&self, name: &str) -> rusqlite::Result<Option<Vec<u8>>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT body FROM documents WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()
    }
}

const UPSERT: &str = "INSERT INTO documents (name, body) VALUES (?1, ?2) \
                      ON CONFLICT(name) DO UPDATE SET body = excluded.body";

/// The JSON document at `path`; `None` while there is none. A document that is only an old JSON
/// file is imported first. An unreadable or invalid document is an error naming the path.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let at = |err: &dyn std::fmt::Display| format!("{}: {err}", path.display());
    let (db, name) = locate(path)?;
    if let Some(body) = db.get(&name).map_err(|err| at(&err))? {
        return serde_json::from_slice(&body)
            .map(Some)
            .map_err(|err| at(&err));
    }
    // No row yet: the old file, if there is one, becomes the row. A file that is not valid JSON
    // is left where it is, and the error names it, so an operator can still mend it.
    let Some(bytes) = old_file(path)? else {
        return Ok(None);
    };
    let value = serde_json::from_slice(&bytes).map_err(|err| at(&err))?;
    import(path, &bytes)?;
    Ok(Some(value))
}

/// The bytes of the document at `path`, whatever they are; `None` while there is none. An old
/// file is imported as it is, so a caller with its own rules for broken content (the crawl state
/// sets it aside) still gets it.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let (db, name) = locate(path)?;
    if let Some(body) = db
        .get(&name)
        .map_err(|err| format!("{}: {err}", path.display()))?
    {
        return Ok(Some(body));
    }
    let Some(bytes) = old_file(path)? else {
        return Ok(None);
    };
    import(path, &bytes)?;
    Ok(Some(bytes))
}

/// The old JSON file at `path`, if there is one.
fn old_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Makes the old file `path` a row and renames the file `<name>.migrated`.
fn import(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write(path, bytes)?;
    let mut migrated = path.as_os_str().to_owned();
    migrated.push(".migrated");
    std::fs::rename(path, &migrated).map_err(|err| format!("{}: {err}", path.display()))
}

/// Sets the document at `path` to `bytes`, which must be JSON, in one durable transaction.
pub fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_all(&[(path, bytes)])
}

/// Sets every document in one durable transaction per directory: the documents of one directory
/// change together or not at all.
pub fn write_all(documents: &[(&Path, &[u8])]) -> Result<(), String> {
    /// One directory's database, the first document's path for errors, and the documents.
    type Group<'a> = (Arc<Db>, &'a Path, Vec<(String, &'a [u8])>);
    let mut by_dir: Vec<Group> = Vec::new();
    for &(path, bytes) in documents {
        let (db, name) = locate(path)?;
        match by_dir
            .iter_mut()
            .find(|(known, ..)| Arc::ptr_eq(known, &db))
        {
            Some((.., group)) => group.push((name, bytes)),
            None => by_dir.push((db, path, vec![(name, bytes)])),
        }
    }
    for (db, first, group) in by_dir {
        let at = |err: rusqlite::Error| format!("{}: {err}", first.display());
        let mut conn = db.conn.lock().unwrap();
        let tx = conn.transaction().map_err(at)?;
        for (name, bytes) in &group {
            tx.execute(UPSERT, params![name, bytes]).map_err(at)?;
        }
        tx.commit().map_err(at)?;
    }
    Ok(())
}

/// The names of the documents in directory `dir`, sorted.
pub fn names(dir: &Path) -> Result<Vec<String>, String> {
    let (db, _) = locate(&dir.join("any"))?;
    let conn = db.conn.lock().unwrap();
    let at = |err: rusqlite::Error| format!("{}: {err}", dir.display());
    let mut statement = conn
        .prepare("SELECT name FROM documents ORDER BY name")
        .map_err(at)?;
    statement
        .query_map([], |row| row.get(0))
        .and_then(|names| names.collect())
        .map_err(at)
}

/// Removes the document at `path`, if there is one.
pub fn remove(path: &Path) -> Result<(), String> {
    let (db, name) = locate(path)?;
    let conn = db.conn.lock().unwrap();
    conn.execute("DELETE FROM documents WHERE name = ?1", params![name])
        .map(drop)
        .map_err(|err| format!("{}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_reads_back_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peers.json");
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(None));
        write(&path, b"[1,2]").unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(Some(vec![1, 2])));
        write(&path, b"[3]").unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(Some(vec![3])));
        remove(&path).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(None));
        assert!(dir.path().join(FILE).exists());
        assert!(!path.exists(), "no JSON file is written");
    }

    #[test]
    fn raw_bytes_of_an_old_file_are_imported_unchecked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crawl-state.json");
        assert_eq!(read(&path), Ok(None));
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(read(&path), Ok(Some(b"{ not json".to_vec())));
        assert!(!path.exists());
        assert_eq!(read(&path), Ok(Some(b"{ not json".to_vec())));
    }

    #[test]
    fn an_old_json_file_is_imported_once_and_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.json");
        std::fs::write(&path, "{\"a\": 1}").unwrap();
        let first: Option<serde_json::Value> = read_json(&path).unwrap();
        assert_eq!(first.unwrap()["a"], 1);
        assert!(!path.exists());
        assert!(dir.path().join("local.json.migrated").exists());
        // The row now answers, also if a file of the same name appears again.
        std::fs::write(&path, "{\"a\": 2}").unwrap();
        let second: Option<serde_json::Value> = read_json(&path).unwrap();
        assert_eq!(second.unwrap()["a"], 1);
    }

    #[test]
    fn a_broken_old_file_is_an_error_naming_it_and_stays_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.json");
        std::fs::write(&path, "{ not json").unwrap();
        let err = read_json::<serde_json::Value>(&path).unwrap_err();
        assert!(err.starts_with(&path.display().to_string()), "{err}");
        assert!(path.exists());
        std::fs::write(&path, "{}").unwrap();
        assert!(read_json::<serde_json::Value>(&path).unwrap().is_some());
    }

    #[test]
    fn documents_of_one_directory_change_together() {
        let dir = tempfile::tempdir().unwrap();
        let (votes, verdicts) = (
            dir.path().join("votes.json"),
            dir.path().join("verdicts.json"),
        );
        write_all(&[(&votes, b"[1]"), (&verdicts, b"[2]")]).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&votes), Ok(Some(vec![1])));
        assert_eq!(read_json::<Vec<u32>>(&verdicts), Ok(Some(vec![2])));
        // A transaction that fails rolls every document back.
        let db = locate(&votes).unwrap().0;
        {
            let mut conn = db.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute(UPSERT, params!["votes.json", b"[9]".as_slice()])
                .unwrap();
            drop(tx);
        }
        assert_eq!(read_json::<Vec<u32>>(&votes), Ok(Some(vec![1])));
    }

    #[test]
    fn a_directory_made_again_gets_a_fresh_database() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("peers.json");
        write(&path, b"[1]").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(None));
        write(&path, b"[2]").unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(Some(vec![2])));
    }

    #[test]
    fn another_process_sees_a_commit_and_the_database_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.json");
        write(&path, b"[1]").unwrap();
        // What a second process (`engine invite`) does: its own connection to the same file.
        let other = Connection::open(dir.path().join(FILE)).unwrap();
        other.busy_timeout(BUSY_TIMEOUT).unwrap();
        other
            .execute(UPSERT, params!["users.json", b"[2]".as_slice()])
            .unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path), Ok(Some(vec![2])));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
