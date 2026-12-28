//! Unverified certificates (`MYRIAD_ACCEPT_UNVERIFIED_TLS`, D0031).

use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::server::TlsStream;

use super::*;
use crate::crawl::fetch::{Failure, FetchError};

/// Accepts TLS connections; a client that refuses the certificate ends its handshake and the
/// next connection is taken.
struct TlsListener {
    tcp: tokio::net::TcpListener,
    acceptor: TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((tcp, addr)) = self.tcp.accept().await else {
                continue;
            };
            if let Ok(tls) = self.acceptor.accept(tcp).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// An HTTPS site on 127.0.0.1:0 under a self-signed certificate for `localhost`, serving `/`
/// and `/page`; robots.txt and every other path are 404.
async fn spawn_self_signed_site() -> SocketAddr {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let listener = TlsListener {
        tcp,
        acceptor: TlsAcceptor::from(Arc::new(tls)),
    };
    let router = Router::new().fallback(|uri: Uri| async move {
        let page = matches!(uri.path(), "/" | "/page");
        reply(page.then(|| html("served over a self-signed certificate")))
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn with_the_flag_a_self_signed_site_is_crawled_in_both_scopes_and_after_a_redirect() {
    let (index_url, posts) = spawn_index().await;
    let tls = spawn_self_signed_site().await;
    let (plain, _) = spawn_site(vec![("/", Reply::Redirect(format!("https://{tls}/page")))]).await;
    test_seam::add_public_host("self-signed.test", localhost());
    let config = Config {
        accept_unverified_tls: true,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    // The certificate names localhost, so the public host name does not match it either.
    let public = format!("https://self-signed.test:{}/", tls.port());
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&public)], Scope::Public)
            .await,
        1
    );
    let private = vec![url(&format!("http://{plain}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(private, Scope::Private).await, 1);
    assert_eq!(
        posted_urls(&posts),
        [
            ("private", format!("https://{tls}/page")),
            ("public", public)
        ]
    );
}

#[tokio::test]
async fn without_the_flag_a_self_signed_site_fails_the_fetch_naming_the_certificate() {
    let (index_url, posts) = spawn_index().await;
    let tls = spawn_self_signed_site().await;
    let page = url(&format!("https://{tls}/"));
    let crawler = crawler(&index_url);
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![page.clone()], Scope::Private)
            .await,
        0
    );
    assert!(posts.lock().unwrap().is_empty());
    // robots.txt fails the same way, which disallows the whole host, so the page is not counted;
    // the failed robots.txt request is, as a TLS fetch error.
    let status = crawler.status().private;
    assert!(status.hosts.is_empty());
    assert_eq!(
        status.fetch_errors,
        FetchErrors {
            tls: 1,
            ..FetchErrors::default()
        }
    );

    let task = InFlight::new(&crawler.activity);
    let Err(err) = crawler
        .fetch(
            &page,
            Scope::Private,
            MAX_PAGE_BYTES,
            wants_page_body,
            &task,
        )
        .await
    else {
        panic!("fetched despite the self-signed certificate");
    };
    assert!(matches!(err, FetchError::Failed(Failure::Tls, _)), "{err}");
    assert!(
        err.to_string().contains("invalid peer certificate"),
        "{err}"
    );
    assert_eq!(crawler.status().private.fetch_errors.tls, 2);
}
