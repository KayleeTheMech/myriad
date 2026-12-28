//! The snippet cut shared by the index and the federation answer.

/// `MYRIAD_SNIPPET_MAX_CHARS` when unset: the node's cap (D0006).
pub const DEFAULT_MAX_CHARS: usize = 160;

/// At most `cap` characters of `text`, ending before a space. A single word longer than the cap
/// is cut inside the word, since the cap is the legal bound (D0006) and the boundary is not.
pub fn cut(text: &str, cap: usize) -> &str {
    let Some((end, next)) = text.char_indices().nth(cap) else {
        return text;
    };
    let head = &text[..end];
    if next == ' ' {
        return head.trim_end();
    }
    match head.rfind(' ') {
        Some(space) => head[..space].trim_end(),
        None => head,
    }
}
