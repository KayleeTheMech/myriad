//! JSON documents of `$MYRIAD_DATA_DIR` (`common::store`) that the engine and its commands share,
//! read and changed under a lock so neither loses the other's writes.

use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

use common::store::{read_json, write};

/// The document `{stem}.json` of `data_dir`, or the empty value while there is none.
pub fn load<V: DeserializeOwned + Default>(data_dir: &Path, stem: &str) -> Result<V, String> {
    Ok(read_json(&data_dir.join(format!("{stem}.json")))?.unwrap_or_default())
}

/// Runs `change` on the document `{stem}.json` under a lock on `{stem}.lock`, so `engine invite`
/// and a running engine never lose each other's writes, and writes it back when `change`
/// returns `Some`.
pub fn update<V: Serialize + DeserializeOwned + Default, T>(
    data_dir: &Path,
    stem: &str,
    change: impl FnOnce(&mut V) -> Option<T>,
) -> Result<Option<T>, String> {
    let _lock = lock(data_dir, stem)?;
    let mut value: V = load(data_dir, stem)?;
    let Some(result) = change(&mut value) else {
        return Ok(None);
    };
    let path = data_dir.join(format!("{stem}.json"));
    let json = serde_json::to_vec_pretty(&value).expect("string-keyed maps of derived Serialize");
    write(&path, &json)?;
    Ok(Some(result))
}

/// The lock on `{stem}.lock`, held until the returned file is dropped.
pub fn lock(data_dir: &Path, stem: &str) -> Result<std::fs::File, String> {
    let lock_path = data_dir.join(format!("{stem}.lock"));
    let at = |err: std::io::Error| format!("{}: {err}", lock_path.display());
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(at)?;
    lock.lock().map_err(at)?;
    Ok(lock)
}

/// Runs `work` on tokio's blocking pool, as file locks and syncs would stall an async worker.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}
