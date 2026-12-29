//! A proxy in front of a node's web that badges every shown result the Shinigami Eyes filters list, read only.
//! It is not part of a release (D0063): a node's operator runs it beside the web.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::shinigami::Filter;
use crate::shinigami_id;

/// The markup of `result.html` around a result's address.
const URL_OPEN: &str = "<div class=\"url\">";
const URL_CLOSE: &str = "</div>";

/// Largest request body passed on; the web's forms are far smaller.
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Headers that belong to one connection, or that the proxy sets anew.
const NOT_FORWARDED: [&str; 8] = [
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "content-length",
    "accept-encoding",
];

pub struct Proxy {
    http: reqwest::Client,
    web_url: String,
    transphobic: Filter,
    friendly: Filter,
}

impl Proxy {
    pub fn new(web_url: &str, transphobic: Filter, friendly: Filter) -> Result<Proxy, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|err| format!("HTTP client: {err}"))?;
        Ok(Proxy {
            http,
            web_url: web_url.trim_end_matches('/').to_owned(),
            transphobic,
            friendly,
        })
    }

    pub fn router(self) -> Router {
        Router::new().fallback(forward).with_state(Arc::new(self))
    }

    /// The badges of the result at `url`; empty when neither filter lists it.
    fn badges(&self, url: &str) -> String {
        let Some(id) = shinigami_id::identifier(url) else {
            return String::new();
        };
        [
            (&self.transphobic, "is-danger", "transphobic"),
            (&self.friendly, "is-success", "trans-friendly"),
        ]
        .iter()
        .filter(|(filter, _, _)| filter.contains(&id))
        .map(|(_, class, name)| {
            format!(
                "<span class=\"tag {class} badge filter-label\">{name} (Shinigami Eyes)</span> "
            )
        })
        .collect()
    }

    /// `html` with the badges of each result after its address.
    fn annotate(&self, html: &str) -> String {
        let mut out = String::with_capacity(html.len());
        let mut rest = html;
        while let Some(start) = rest.find(URL_OPEN) {
            let (before, from) = rest.split_at(start + URL_OPEN.len());
            out.push_str(before);
            let Some(end) = from.find(URL_CLOSE) else {
                rest = from;
                break;
            };
            let (url, after) = from.split_at(end);
            out.push_str(url);
            out.push_str(URL_CLOSE);
            let badges = self.badges(&unescape(url));
            if !badges.is_empty() {
                out.push_str("<div>");
                out.push_str(&badges);
                out.push_str("</div>");
            }
            rest = &after[URL_CLOSE.len()..];
        }
        out.push_str(rest);
        out
    }
}

/// Undoes the escapes the web's templates write.
fn unescape(text: &str) -> String {
    text.replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#38;", "&")
}

fn forwarded(headers: &HeaderMap) -> HeaderMap {
    let mut kept = HeaderMap::new();
    for (name, value) in headers {
        if !NOT_FORWARDED.contains(&HeaderName::as_str(name)) {
            kept.append(name.clone(), value.clone());
        }
    }
    kept
}

/// Passes a request to the web as it came, `Host` and `X-Forwarded-For` included, and badges an HTML answer.
async fn forward(State(proxy): State<Arc<Proxy>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_REQUEST_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let answer = proxy
        .http
        .request(parts.method, format!("{}{path}", proxy.web_url))
        .headers(forwarded(&parts.headers))
        .body(body)
        .send()
        .await;
    match answer {
        Ok(answer) => relay(&proxy, answer).await,
        Err(err) => {
            tracing::warn!("web: {}", err.without_url());
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

async fn relay(proxy: &Proxy, answer: reqwest::Response) -> Response {
    let status = answer.status();
    let headers = forwarded(answer.headers());
    let html = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    let Ok(mut body) = answer.bytes().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if html && let Ok(text) = std::str::from_utf8(&body) {
        body = Bytes::from(proxy.annotate(text));
    }
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

#[cfg(test)]
mod tests {
    use axum::routing::get;

    use super::*;

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn a_listed_result_is_badged_and_the_request_headers_reach_the_web() {
        let web = Router::new().route(
            "/search",
            get(|headers: HeaderMap| async move {
                let from = headers["x-forwarded-for"].to_str().unwrap().to_owned();
                let host = headers["host"].to_str().unwrap().to_owned();
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    format!(
                        "{from} {host}<div class=\"url\">https://listed.test/a?x=1&#38;y=2</div>\
                         <div class=\"url\">https://other.test/</div>"
                    ),
                )
            }),
        );
        let friendly = Filter::holding(&["listed.test"], 4096);
        let proxy = Proxy::new(&serve(web).await, Filter::holding(&[], 4096), friendly).unwrap();
        let base = serve(proxy.router()).await;
        let page = reqwest::Client::new()
            .get(format!("{base}/search"))
            .header("x-forwarded-for", "192.0.2.7")
            .header("host", "node.test")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(page.starts_with("192.0.2.7 node.test"), "{page}");
        assert!(page.contains(
            "y=2</div><div><span class=\"tag is-success badge filter-label\">trans-friendly (Shinigami Eyes)"
        ));
        assert!(
            page.ends_with("<div class=\"url\">https://other.test/</div>"),
            "{page}"
        );
    }
}
