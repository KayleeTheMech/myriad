//! Port of the Shinigami Eyes identifier rules: how a URL becomes the id the filters are asked
//! about (`getIdentifier`, `getIdentifierFromURLImpl`, `getIdentifierFromURLIgnoreBridges`,
//! `tryUnwrapNestedURL`, `getPartialPath`, `domainIs` of `extension/content.ts`).
//!
//! Ported from https://github.com/shinigami-eyes/shinigami-eyes at commit
//! `07d8c4f65a00dfe113f7bb7fa0c7092985f829bf` (MIT, see the notice in `shinigami`).
//!
//! Left out because they need a browser page: the link-element rules (`getIdentifierFromElementImpl`),
//! the Mastodon self-link check and the Twitter numeric-id lookup. Rules that compare with the
//! page being viewed (`hostname`, `window.location.href`) assume the indexed URL is that page.

use reqwest::Url;

use crate::wiki_sample::decode_path;

/// Hosts where `/@name` paths are not Mastodon accounts.
const MASTODON_FALSE_POSITIVES: [&str; 5] = [
    "tiktok.com",
    "youtube.com",
    "medium.com",
    "foundation.app",
    "pronouns.page",
];

/// The id the extension looks up for `url`, lowercase. `None` when the extension has no id for
/// it, or one with a `!` (a failed path rule), or the URL is not `http(s)`.
pub fn identifier(url: &str) -> Option<String> {
    let id = from_url(&parse(url)?)?;
    (!id.contains('!')).then(|| id.to_lowercase())
}

fn parse(url: &str) -> Option<Url> {
    let url = Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// `url.host` of JavaScript: the host with a non-default port.
fn host_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

fn domain_is(host: &str, base: &str) -> bool {
    host == base
        || host
            .strip_suffix(base)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// `getPartialPath`: the first `num` segments, or `!!` (which the caller's `!` check drops).
fn partial_path(path: &str, num: usize) -> String {
    let mut parts: Vec<&str> = path.split('/').skip(1).take(num).collect();
    if parts.last().is_some_and(|last| last.is_empty()) {
        parts.pop();
    }
    if parts.len() != num {
        return "!!".to_owned();
    }
    format!("/{}", parts.join("/"))
}

/// `getPathPart`: segment `index` of the path, `None` when absent or empty.
fn path_part(path: &str, index: usize) -> Option<&str> {
    path.split('/')
        .nth(index + 1)
        .filter(|part| !part.is_empty())
}

/// A query parameter's first value; `None` when absent or empty (both falsy in JavaScript).
fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

fn nested(url: &Url) -> Option<Url> {
    let host = host_port(url);
    if domain_is(&host, "youtube.com")
        && url.path() == "/redirect"
        && let Some(q) = param(url, "q")
        && !q.starts_with("http:")
        && !q.starts_with("https:")
        && q.contains('.')
    {
        return parse(&format!("http://{q}"));
    }
    let href = url.as_str();
    let at = href.get(1..)?.find("http")? + 1;
    if url.path().starts_with("/intl/") {
        return None;
    }
    // The extension splits `url.search`, whose first piece keeps its `?`.
    let search = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    for piece in search.split('&') {
        if piece.starts_with("ref_url=") {
            continue;
        }
        let Some((_, value)) = piece.split_once('=') else {
            continue;
        };
        let value = decode_path(value)?;
        if value.starts_with("http:") || value.starts_with("https:") {
            return parse(&value);
        }
    }
    parse(&href[at..])
}

/// `getIdentifierFromURLImpl`: the id, with the bridge hosts of the fediverse and Bluesky unwrapped.
fn from_url(url: &Url) -> Option<String> {
    let id = ignoring_bridges(url)?;
    if let Some(account) = id.strip_prefix("bsky.brid.gy/@") {
        return Some(account.to_owned());
    }
    if let Some(site) = id.strip_prefix("web.brid.gy/@") {
        return Some(site.to_owned());
    }
    if !id.contains('/') {
        if let Some(account) = id.strip_suffix(".ap.brid.gy")
            && let Some((name, server)) = account.split_once('.')
        {
            return Some(format!("{server}/@{name}"));
        }
        if let Some(site) = id.strip_suffix(".web.brid.gy") {
            return Some(site.to_owned());
        }
    }
    Some(id)
}

/// The `/web/<timestamp>/<url>` part of an archive.org URL, as `/\/web\/\w+\/(.*)/` finds it.
fn archived(href: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(at) = href[from..].find("/web/") {
        let rest = &href[from + at + 5..];
        let word = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if word > 0 && rest[word..].starts_with('/') {
            return Some(&rest[word + 1..]).filter(|rest| !rest.is_empty());
        }
        from += at + 1;
    }
    None
}

fn ignoring_bridges(url: &Url) -> Option<String> {
    if let Some(inner) = nested(url) {
        return from_url(&inner);
    }
    if url.path().contains("/badge_member_list/") {
        return None;
    }
    let full_host = url.host_str()?;
    if domain_is(full_host, "web.archive.org") {
        return from_url(&parse(&format!("http://{}", archived(url.as_str())?))?);
    }
    let mut host = full_host.strip_prefix("www.").unwrap_or(full_host);
    let path = url.path();
    let segments: Vec<&str> = path.split('/').collect();

    if domain_is(host, "bsky.social") || domain_is(host, "bsky.app") {
        return bluesky(host, path, &segments);
    }
    if domain_is(host, "facebook.com") {
        if param(url, "story_fbid").is_some() {
            return None;
        }
        let p = path.replacen("/pg/", "/", 1);
        let group = p.starts_with("/groups/");
        if group && p.contains("/user/") {
            return Some(format!(
                "facebook.com/{}",
                segments.get(4).copied().unwrap_or("undefined")
            ));
        }
        let rest = param(url, "id")
            .unwrap_or_else(|| partial_path(&p, if group { 2 } else { 1 })[1..].to_owned());
        return Some(format!("facebook.com/{rest}"));
    }
    if domain_is(host, "reddit.com") {
        let path = path.replacen("/u/", "/user/", 1);
        if !path.starts_with("/user/") && !path.starts_with("/r/") {
            return None;
        }
        // The extension skips posts on reddit.com itself; the indexed page is that site.
        if path.contains("/comments/") {
            return None;
        }
        return Some(format!("reddit.com{}", partial_path(&path, 2)));
    }
    if domain_is(host, "twitter.com") || domain_is(host, "x.com") {
        return Some(format!("twitter.com{}", partial_path(path, 1)));
    }
    if domain_is(host, "youtube.com") {
        let two = ["/user/", "/c/", "/channel/"]
            .iter()
            .any(|prefix| path.starts_with(prefix));
        return Some(format!(
            "youtube.com{}",
            partial_path(path, if two { 2 } else { 1 })
        ));
    }
    if domain_is(host, "disqus.com") && path.starts_with("/by/") {
        return Some(format!("disqus.com{}", partial_path(path, 2)));
    }
    if domain_is(host, "medium.com") {
        if host.split('.').count() == 3 {
            return Some(host.to_owned());
        }
        return Some(format!(
            "medium.com{}",
            partial_path(&path.replacen("/t/", "/", 1), 1)
        ));
    }
    if domain_is(host, "tumblr.com") {
        return tumblr(url, host, path);
    }
    if domain_is(host, "wikipedia.org") || domain_is(host, "rationalwiki.org") {
        return wikipedia(url, path, &segments);
    }
    if let Some(at) = host.find(".blogspot.") {
        let before = &host[..at];
        let start = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .map_or(0, |i| i + 1);
        let name = &before[start..];
        return (!name.is_empty()).then(|| format!("{name}.blogspot.com"));
    }
    if host.contains("google.") {
        if path == "/search"
            && param(url, "stick").is_some()
            && param(url, "tbm").is_none()
            && param(url, "start").is_none()
            && let Some(q) = param(url, "q")
        {
            let title: String = q
                .chars()
                .map(|c| if c.is_whitespace() { '_' } else { c })
                .collect();
            return Some(format!("wikipedia.org/wiki/{title}"));
        }
        return None;
    }
    if domain_is(host, "cohost.org") {
        return Some(format!("cohost.org{}", partial_path(path, 1)));
    }
    if let Some(rest) = host.strip_prefix("m.") {
        host = rest;
    }
    if path.starts_with("/@") || path.starts_with("/web/@") {
        let mut name = path_part(path, 0)?;
        if name == "web" {
            name = path_part(path, 1)?;
        }
        let name = name.get(1..)?;
        let parts: Vec<&str> = name.split('@').collect();
        if parts.len() == 2 {
            return Some(format!("{}/@{}", parts[1], parts[0]));
        }
        if parts.len() == 1 && !name.is_empty() && !MASTODON_FALSE_POSITIVES.contains(&host) {
            return Some(format!("{host}/@{name}"));
        }
    }
    if path.starts_with("/users/")
        && let Some(name) = path_part(path, 1)
        && !MASTODON_FALSE_POSITIVES.contains(&host)
    {
        return Some(format!("{host}/@{name}"));
    }
    Some(host.to_owned())
}

fn bluesky(host: &str, path: &str, segments: &[&str]) -> Option<String> {
    if matches!(segments.get(3), Some(&"lists" | &"feed")) {
        return None;
    }
    let name = if segments.get(1) == Some(&"profile") {
        let name = *segments.get(2)?;
        name.strip_prefix('@').unwrap_or(name).to_owned()
    } else if path.starts_with("/@") {
        segments.get(1)?.get(1..)?.to_owned()
    } else if let Some(at) = host.rfind(".bsky") {
        host[..at].to_owned()
    } else {
        String::new()
    };
    if name.is_empty() {
        None
    } else if name.contains('.') {
        Some(name)
    } else {
        Some(format!("{name}.bsky.social"))
    }
}

fn tumblr(url: &Url, host: &str, path: &str) -> Option<String> {
    if path.starts_with("/register/follow/") {
        return path_part(path, 2).map(|name| format!("{name}.tumblr.com"));
    }
    if path.contains("/tagged/") {
        return None;
    }
    if host == "tumblr.com" || host == "at.tumblr.com" {
        let mut name = path_part(path, 0)?;
        if name == "blog" {
            name = path_part(path, 1)?;
        }
        const RESERVED: [&str; 14] = [
            "new",
            "dashboard",
            "explore",
            "inbox",
            "likes",
            "following",
            "settings",
            "changes",
            "help",
            "about",
            "apps",
            "policy",
            "post",
            "search",
        ];
        if RESERVED.contains(&name) || name == "tagged" {
            return None;
        }
        let name = name.strip_prefix('@').unwrap_or(name);
        return Some(format!("{name}.tumblr.com"));
    }
    if host != "assets.tumblr.com" && !host.contains(".media.") {
        return Some(host_port(url));
    }
    None
}

fn wikipedia(url: &Url, path: &str, segments: &[&str]) -> Option<String> {
    if url.fragment().is_some_and(|hash| !hash.is_empty()) {
        return None;
    }
    if path == "/w/index.php"
        && param(url, "action").as_deref() == Some("edit")
        && let Some(title) = param(url, "title").filter(|title| title.starts_with("User:"))
    {
        return Some(format!("wikipedia.org/wiki/{title}"));
    }
    let user = |segment: &str| segment.split(':').nth(1).unwrap_or_default().to_owned();
    let single = segments.get(3).is_none_or(|part| part.is_empty());
    if path.starts_with("/wiki/Special:Contributions/") {
        return Some(format!(
            "wikipedia.org/wiki/User:{}",
            segments.get(3).copied().unwrap_or("undefined")
        ));
    }
    if (path.starts_with("/wiki/User:") || path.starts_with("/wiki/User_talk:")) && single {
        return Some(format!("wikipedia.org/wiki/User:{}", user(segments[2])));
    }
    if path.contains(':') || !path.starts_with("/wiki/") {
        return None;
    }
    let title = decode_path(&partial_path(path, 2))?;
    Some(format!("wikipedia.org{title}"))
}

#[cfg(test)]
mod tests;
