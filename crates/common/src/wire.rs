//! Helpers the wire types share: serde skip predicate, signing preamble, the day count.

use serde::Serialize;

/// `skip_serializing_if` for a flag that is left out of the JSON while false.
pub(crate) fn is_false(value: &bool) -> bool {
    !value
}

/// JSON of `value` behind a line naming its kind, so a signature over one kind can never pass
/// as a signature over another, nor over a federation body.
pub fn signed_bytes(kind: &str, value: &impl Serialize) -> Vec<u8> {
    let mut bytes = format!("myriad {kind} v1\n").into_bytes();
    serde_json::to_writer(&mut bytes, value).expect("plain structs serialize");
    bytes
}

/// Seconds since the Unix epoch; 0 before it.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Days since the Unix epoch.
pub fn today() -> u32 {
    (unix_now() / 86_400) as u32
}
