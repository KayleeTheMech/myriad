//! The encoding a page declares in its first bytes, before it is decoded.

/// The encoding label a `<meta charset>` or `<meta http-equiv="content-type">` declares in the
/// first 1024 bytes, after the WHATWG prescan (simplified: labels are not checked here, and an
/// unknown one decodes as UTF-8). UTF-16 labels mean UTF-8 there, since the page was read as
/// ASCII.
pub fn meta_charset(body: &[u8]) -> Option<String> {
    let bytes = &body[..body.len().min(1024)];
    let mut pos = 0;
    while let Some(lt) = bytes[pos..]
        .iter()
        .position(|&b| b == b'<')
        .map(|i| pos + i)
    {
        let rest = &bytes[lt..];
        if rest.starts_with(b"<!--") {
            pos = find(bytes, lt + 2, b"-->").map_or(bytes.len(), |i| i + 3);
            continue;
        }
        let is_meta = rest.len() > 5
            && rest[..5].eq_ignore_ascii_case(b"<meta")
            && (rest[5].is_ascii_whitespace() || rest[5] == b'/');
        if is_meta {
            let (end, charset) = meta_tag_charset(bytes, lt + 5);
            if let Some(charset) = charset {
                let charset = charset.to_ascii_lowercase();
                return Some(match charset.as_str() {
                    "utf-16" | "utf-16le" | "utf-16be" => "utf-8".into(),
                    "x-user-defined" => "windows-1252".into(),
                    _ => charset,
                });
            }
            pos = end;
            continue;
        }
        let name_start = lt + 1 + usize::from(rest.get(1) == Some(&b'/'));
        pos = if bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            let mut pos = name_start;
            while bytes
                .get(pos)
                .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
            {
                pos += 1;
            }
            attributes(bytes, pos, |_, _| {}).0
        } else if rest.starts_with(b"<!") || rest.starts_with(b"</") || rest.starts_with(b"<?") {
            find(bytes, lt, b">").map_or(bytes.len(), |i| i + 1)
        } else {
            lt + 1
        };
    }
    None
}

/// The charset of one `<meta>` whose attributes start at `pos`, and the position after it.
fn meta_tag_charset(bytes: &[u8], pos: usize) -> (usize, Option<String>) {
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut pragma = false;
    // The charset, and whether it came from `content` and so needs the pragma.
    let mut charset: Option<(String, bool)> = None;
    let (end, _) = attributes(bytes, pos, |name, value| {
        if names.contains(&name) {
            return;
        }
        match name.as_slice() {
            b"http-equiv" => pragma = value.eq_ignore_ascii_case(b"content-type"),
            b"content" if charset.is_none() => {
                charset = charset_from_content(&value).map(|label| (label, true));
            }
            b"charset" => charset = Some((String::from_utf8_lossy(&value).into_owned(), false)),
            _ => {}
        }
        names.push(name);
    });
    let charset = charset
        .filter(|(_, needs_pragma)| pragma || !needs_pragma)
        .map(|(label, _)| label.trim().to_owned())
        .filter(|label| !label.is_empty());
    (end, charset)
}

/// Calls `each` with every attribute's lowercase name and value from `pos` to the end of the
/// tag; returns the position after the tag and whether one ended it.
fn attributes(
    bytes: &[u8],
    mut pos: usize,
    mut each: impl FnMut(Vec<u8>, Vec<u8>),
) -> (usize, bool) {
    let space = |b: &u8| b.is_ascii_whitespace() || *b == b'/';
    loop {
        while bytes.get(pos).is_some_and(space) {
            pos += 1;
        }
        match bytes.get(pos) {
            None => return (bytes.len(), false),
            Some(b'>') => return (pos + 1, true),
            Some(_) => {}
        }
        let start = pos;
        while bytes
            .get(pos)
            .is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b'=' | b'>' | b'/'))
            || pos == start && bytes.get(pos) == Some(&b'=')
        {
            pos += 1;
        }
        let name = bytes[start..pos].to_ascii_lowercase();
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            each(name, Vec::new());
            continue;
        }
        pos += 1;
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        let value = match bytes.get(pos) {
            Some(&quote @ (b'"' | b'\'')) => {
                let end = find(bytes, pos + 1, &[quote]).unwrap_or(bytes.len());
                let value = bytes[pos + 1..end].to_vec();
                pos = (end + 1).min(bytes.len());
                value
            }
            _ => {
                let start = pos;
                while bytes
                    .get(pos)
                    .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
                {
                    pos += 1;
                }
                bytes[start..pos].to_vec()
            }
        };
        each(name, value);
    }
}

/// The charset in a `content` value such as `text/html; charset=iso-8859-1`.
fn charset_from_content(content: &[u8]) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let at = find(&lower, from, b"charset")? + "charset".len();
        let mut pos = at;
        while lower.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        if lower.get(pos) != Some(&b'=') {
            from = at;
            continue;
        }
        pos += 1;
        while lower.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        let value = match lower.get(pos) {
            Some(&quote @ (b'"' | b'\'')) => {
                let end = find(&lower, pos + 1, &[quote])?;
                &content[pos + 1..end]
            }
            _ => {
                let end = lower[pos..]
                    .iter()
                    .position(|b| b.is_ascii_whitespace() || *b == b';')
                    .map_or(lower.len(), |i| pos + i);
                &content[pos..end]
            }
        };
        return (!value.is_empty()).then(|| String::from_utf8_lossy(value).into_owned());
    }
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|i| from + i)
}
