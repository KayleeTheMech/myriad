use crate::net::ROBOTS_TOKEN;

/// Robots directives from meta tags and `X-Robots-Tag`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directives {
    pub noindex: bool,
    pub nofollow: bool,
    /// As `IngestDocument::max_snippet_chars`: `None` is the node cap, the smallest stated cap wins.
    pub max_snippet_chars: Option<u32>,
}

impl Directives {
    /// One comma-separated directive list, as in `<meta name="robots" content>`.
    pub fn apply(&mut self, list: &str) {
        for directive in list.split(',') {
            let directive = directive.trim().to_ascii_lowercase();
            match directive.as_str() {
                "noindex" => self.noindex = true,
                "nofollow" => self.nofollow = true,
                "none" => {
                    self.noindex = true;
                    self.nofollow = true;
                }
                "nosnippet" => self.cap(0),
                _ => {
                    if let Some((key, value)) = directive.split_once(':')
                        && key.trim() == "max-snippet"
                    {
                        match value.trim().parse::<i64>() {
                            Ok(n) if n >= 0 => self.cap(u32::try_from(n).unwrap_or(u32::MAX)),
                            // -1 is the node cap, and so is anything unparseable.
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// One `X-Robots-Tag` header value. A leading `agent:` limits the value to that crawler.
    pub fn apply_header(&mut self, value: &str) {
        if let Some((agent, rest)) = value.split_once(':') {
            let agent = agent.trim().to_ascii_lowercase();
            let is_agent = !agent.contains(',')
                && !matches!(
                    agent.as_str(),
                    "max-snippet" | "max-image-preview" | "max-video-preview" | "unavailable_after"
                );
            if is_agent {
                if agent.eq_ignore_ascii_case(ROBOTS_TOKEN) {
                    self.apply(rest);
                }
                return;
            }
        }
        self.apply(value);
    }

    fn cap(&mut self, n: u32) {
        self.max_snippet_chars = Some(self.max_snippet_chars.map_or(n, |cap| cap.min(n)));
    }
}
