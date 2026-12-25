//! The upstream client: HTTP/1.1 over rustls, the proxy tunnel (Task 19).
//!
//! One [`Upstream`] is built per gateway. It is hyper-util's legacy client over a connector chain:
//! [`HttpConnector`] (timeouts, no delay, any scheme) -> [`Dial`] (a CONNECT tunnel through the proxy the environment
//! names, when one matches the destination) -> hyper-rustls (TLS on the ring provider, verified by the platform's
//! verifier; plain http for the loopback and LAN providers the URL rule allows). HTTP/1.1 only: no `http2` feature is
//! on anywhere and `cargo deny` bans `h2`. There is no SOCKS and no PAC.
//!
//! Request URIs must be absolute (`https://host:port/path`): the connector reads the scheme, host and port from them.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::Uri;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::proxy::Tunnel;
use hyper_util::client::legacy::{self, Client};
use hyper_util::client::proxy::matcher::Matcher;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;
use tower_service::Service;

type BoxError = Box<dyn StdError + Send + Sync>;

/// The knobs of [`Upstream::new`].
#[derive(Debug, Clone, Copy)]
pub struct UpstreamOpts {
    /// How long a TCP connect may take (per address) before it is an error.
    pub connect_timeout: Duration,
}

impl Default for UpstreamOpts {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// Why a request did not get a response head. The text is for the fallback reason ("no answer", "cannot send (...)").
#[derive(Debug)]
pub enum UpstreamError {
    /// No TCP connection (refused, unreachable, timed out, name not found).
    Connect(String),
    /// The TLS handshake or the certificate check failed.
    Tls(String),
    /// The proxy refused or broke the CONNECT tunnel.
    Proxy(String),
    /// A connection existed, but the exchange failed (a reset, a bad response head, a send error).
    Protocol(String),
    /// This build cannot do it (no certificate verifier).
    Unsupported(&'static str),
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(d) => write!(f, "cannot connect: {d}"),
            Self::Tls(d) => write!(f, "TLS failed: {d}"),
            Self::Proxy(d) => write!(f, "proxy failed: {d}"),
            Self::Protocol(d) => write!(f, "protocol error: {d}"),
            Self::Unsupported(d) => write!(f, "unsupported: {d}"),
        }
    }
}

impl StdError for UpstreamError {}

/// A CONNECT tunnel that did not come up. Our own type, because hyper-util's `TunnelError` cannot be named.
#[derive(Debug)]
struct ProxyFailure(String);

impl fmt::Display for ProxyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for ProxyFailure {}

/// The connector under TLS: dials the destination directly, or through a CONNECT tunnel when the proxy rules match.
#[derive(Clone)]
struct Dial {
    http: HttpConnector,
    proxy: Rules,
}

/// The proxy rules that hold at a new connection.
type Rules = Arc<dyn Fn() -> Arc<Matcher> + Send + Sync>;

type DialFuture = Pin<Box<dyn Future<Output = Result<TokioIo<TcpStream>, BoxError>> + Send>>;

impl Service<Uri> for Dial {
    type Response = TokioIo<TcpStream>;
    type Error = BoxError;
    type Future = DialFuture;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.http.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let mut http = self.http.clone();
        match (self.proxy)().intercept(&dst) {
            None => {
                Box::pin(async move { http.call(dst).await.map_err(|e| Box::new(e) as BoxError) })
            }
            Some(hop) => {
                let mut tunnel = Tunnel::new(hop.uri().clone(), http);
                if let Some(auth) = hop.basic_auth() {
                    tunnel = tunnel.with_auth(auth.clone());
                }
                // the tunnel's own default port is 443 whatever the scheme: name the port of an `http` URL here
                let dst = with_default_port(dst);
                Box::pin(async move {
                    tunnel
                        .call(dst)
                        .await
                        .map_err(|e| Box::new(ProxyFailure(e.to_string())) as BoxError)
                })
            }
        }
    }
}

/// DST with its scheme's port written out when it names none (80 for `http`), so a CONNECT asks for the right one.
fn with_default_port(dst: Uri) -> Uri {
    if dst.port().is_some() || dst.scheme_str() != Some("http") {
        return dst;
    }
    let Some(host) = dst.host() else {
        return dst;
    };
    let mut parts = dst.clone().into_parts();
    match format!("{host}:80").parse() {
        Ok(authority) => {
            parts.authority = Some(authority);
            Uri::from_parts(parts).unwrap_or(dst)
        }
        Err(_) => dst,
    }
}

type Connector = HttpsConnector<Dial>;

/// TLS over `dial`, verified by the platform verifier on the ring provider; http stays plain.
#[cfg(feature = "platform-verifier")]
fn tls_connector(dial: Dial) -> Result<Connector, UpstreamError> {
    use hyper_rustls::HttpsConnectorBuilder;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = HttpsConnectorBuilder::new()
        .with_provider_and_platform_verifier(provider)
        .map_err(|e| UpstreamError::Tls(format!("platform verifier: {e}")))?;
    Ok(builder.https_or_http().enable_http1().wrap_connector(dial))
}

#[cfg(not(feature = "platform-verifier"))]
fn tls_connector(_dial: Dial) -> Result<Connector, UpstreamError> {
    Err(UpstreamError::Unsupported(
        "no certificate verifier in this build",
    ))
}

/// The gateway's HTTP/1.1 client. Cheap to share behind an `Arc`; connections are pooled.
pub struct Upstream {
    client: Client<Connector, Full<Bytes>>,
}

/// The variables that name a proxy, the upper case first. The address in one can hold a password.
pub const PROXY_VARS: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// The variables that say where the machine's own certificates are: the check of a server reads them.
pub const CERT_VARS: &[&str] = &["SSL_CERT_FILE", "SSL_CERT_DIR"];

/// What a process that got no proxy in its environment was handed in its place ([`use_proxies`]).
static HANDED: std::sync::OnceLock<Value> = std::sync::OnceLock::new();

/// The value of a name of [`PROXY_VARS`], as it is now.
type Value = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// From now on each [`Upstream`] of this process takes its proxy rules from VALUE, which gives the value of a name of
/// [`PROXY_VARS`], and not from the environment: VALUE is asked at each new connection. For a service whose hub hands it
/// the proxies. The first call counts.
pub fn use_proxies(value: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
    HANDED.get_or_init(|| Box::new(value));
}

/// The proxy variables that this process was handed, as they are now; none in a process that has them in its environment.
/// For a child that makes connections of its own: it gets them, and no one else.
pub fn handed_vars() -> Vec<(&'static str, String)> {
    HANDED.get().map_or_else(Vec::new, |value| vars_of(value))
}

fn vars_of(value: &Value) -> Vec<(&'static str, String)> {
    PROXY_VARS
        .iter()
        .filter_map(|name| Some((*name, value(name)?)))
        .collect()
}

/// The rules of VALUE at each look.
fn rules_of(value: impl Fn() -> Vec<(&'static str, String)> + Send + Sync + 'static) -> Rules {
    Arc::new(move || Arc::new(matcher_of(&value())))
}

/// The rules that VARS say, as [`Matcher::from_env`] reads them from the environment.
fn matcher_of(vars: &[(&'static str, String)]) -> Matcher {
    let first = |name: &str| {
        let found = vars.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.clone()).unwrap_or_default()
    };
    Matcher::builder()
        .all(first("ALL_PROXY"))
        .http(first("HTTP_PROXY"))
        .https(first("HTTPS_PROXY"))
        .no(first("NO_PROXY"))
        .build()
}

impl Upstream {
    /// A client whose proxy rules are read once from the environment ([`PROXY_VARS`]); in a process that was handed them
    /// ([`use_proxies`]), at each new connection.
    pub fn new(opts: UpstreamOpts) -> Result<Self, UpstreamError> {
        if HANDED.get().is_some() {
            return Self::with_rules(opts, rules_of(handed_vars));
        }
        Self::with_proxy(opts, Matcher::from_env())
    }

    /// As [`Upstream::new`], with the proxy rules given (tests, and a caller that has its own).
    pub fn with_proxy(opts: UpstreamOpts, proxy: Matcher) -> Result<Self, UpstreamError> {
        let proxy = Arc::new(proxy);
        Self::with_rules(opts, Arc::new(move || proxy.clone()))
    }

    fn with_rules(opts: UpstreamOpts, proxy: Rules) -> Result<Self, UpstreamError> {
        let mut http = HttpConnector::new();
        http.set_connect_timeout(Some(opts.connect_timeout));
        http.set_nodelay(true);
        http.enforce_http(false);
        let connector = tls_connector(Dial { http, proxy })?;
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(connector),
        })
    }

    /// A client that sends every request through the HTTP proxy at PROXY (`http://host:port`), a CONNECT tunnel for http
    /// and https alike: for a caller whose proxy is its own, not the environment's.
    pub fn through(opts: UpstreamOpts, proxy: &str) -> Result<Self, UpstreamError> {
        let matcher = Matcher::builder()
            .http(proxy.to_string())
            .https(proxy.to_string())
            .build();
        Self::with_proxy(opts, matcher)
    }

    /// A download of `url` (absolute): its body, a piece at a time, to SINK, after up to REDIRECTS redirects (301, 302,
    /// 303, 307 and 308, each to an `http` or `https` URL, absolute or a path on the same host). Any other status than 200
    /// ends it with that status. A SINK that fails ends it too.
    pub async fn download(
        &self,
        url: &str,
        redirects: u8,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(), UpstreamError> {
        let mut at: Uri = url
            .parse()
            .map_err(|e| UpstreamError::Protocol(format!("{url}: {e}")))?;
        for _ in 0..=redirects {
            let mut got = self.get(&at, &[]).await?;
            match got.status() {
                200 => {
                    while let Some(piece) = got.chunk().await {
                        let piece = piece?;
                        sink(&piece)
                            .map_err(|e| UpstreamError::Protocol(format!("writing: {e}")))?;
                    }
                    return Ok(());
                }
                301 | 302 | 303 | 307 | 308 => {
                    let to = got.header("location").ok_or_else(|| {
                        UpstreamError::Protocol(format!("{at}: a redirect with no location"))
                    })?;
                    at = redirect_target(&at, to)?;
                }
                status => {
                    return Err(UpstreamError::Protocol(format!("{at}: status {status}")));
                }
            }
        }
        Err(UpstreamError::Protocol(format!(
            "{url}: more than {redirects} redirects"
        )))
    }

    /// Send `req` (an absolute URI) and return the response as soon as its head is read; the body streams.
    pub async fn send(
        &self,
        req: http::Request<Full<Bytes>>,
    ) -> Result<http::Response<Incoming>, UpstreamError> {
        self.client.request(req).await.map_err(|e| classify(&e))
    }

    /// A GET of `url` (absolute) for a caller with no HTTP types of its own. `headers` are all it sends.
    pub async fn get(
        &self,
        url: &Uri,
        headers: &[(&str, String)],
    ) -> Result<Fetched, UpstreamError> {
        let mut req = http::Request::get(url.clone());
        for (name, value) in headers {
            req = req.header(*name, value);
        }
        let req = req
            .body(Full::new(Bytes::new()))
            .map_err(|e| UpstreamError::Protocol(e.to_string()))?;
        let (head, body) = self.send(req).await?.into_parts();
        Ok(Fetched { head, body })
    }
}

/// Where a redirect from AT to LOCATION leads: an absolute `http` or `https` URL as it is, or a path on AT's host.
fn redirect_target(at: &Uri, location: &str) -> Result<Uri, UpstreamError> {
    let bad = |why: &str| UpstreamError::Protocol(format!("{at}: redirect to {location:?}: {why}"));
    let full = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_string()
    } else if location.starts_with('/') {
        let scheme = at.scheme_str().ok_or_else(|| bad("no scheme"))?;
        let host = at.authority().ok_or_else(|| bad("no host"))?;
        format!("{scheme}://{host}{location}")
    } else {
        return Err(bad("not an http(s) URL or a path"));
    };
    full.parse().map_err(|e| bad(&format!("{e}")))
}

/// The response of [`Upstream::get`]; the body is read a piece at a time.
pub struct Fetched {
    head: http::response::Parts,
    body: Incoming,
}

impl Fetched {
    pub fn status(&self) -> u16 {
        self.head.status.as_u16()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.headers.get(name)?.to_str().ok()
    }

    /// The next piece of the body; none at its end. An error is a connection that broke before the end.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, UpstreamError>> {
        loop {
            match self.body.frame().await? {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        return Some(Ok(data));
                    }
                }
                Err(e) => return Some(Err(UpstreamError::Protocol(e.to_string()))),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Tls,
    Proxy,
}

/// The first TLS or proxy error in the chain, looking inside `io::Error` wrappers (hyper-rustls wraps the handshake
/// error in one, and `io::Error::source` skips what it wraps).
fn kind_of(e: &(dyn StdError + 'static)) -> Option<Kind> {
    if e.is::<rustls::Error>() {
        return Some(Kind::Tls);
    }
    if e.is::<ProxyFailure>() {
        return Some(Kind::Proxy);
    }
    if let Some(inner) = e.downcast_ref::<io::Error>().and_then(io::Error::get_ref)
        && let Some(k) = kind_of(inner)
    {
        return Some(k);
    }
    e.source().and_then(kind_of)
}

/// The messages of the whole chain, outermost first.
fn chain_text(e: &(dyn StdError + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

fn classify(e: &legacy::Error) -> UpstreamError {
    let text = chain_text(e);
    match kind_of(e) {
        Some(Kind::Tls) => UpstreamError::Tls(text),
        Some(Kind::Proxy) => UpstreamError::Proxy(text),
        None if e.is_connect() => UpstreamError::Connect(text),
        None => UpstreamError::Protocol(text),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::*;

    fn get(url: &str) -> http::Request<Full<Bytes>> {
        http::Request::get(url)
            .body(Full::new(Bytes::new()))
            .unwrap()
    }

    /// Read until the blank line that ends a request head; returns the head.
    async fn read_head(s: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut b = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut b).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&b[..n]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn direct() -> Upstream {
        Upstream::with_proxy(UpstreamOpts::default(), Matcher::builder().build()).unwrap()
    }

    #[test]
    fn plain_http_to_a_local_server() {
        saman::block_on_current(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            saman::spawn("test-server", async move {
                let (mut s, _) = l.accept().await.unwrap();
                read_head(&mut s).await;
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .await
                .unwrap();
            })
            .detach("a test server ends with its one connection");
            let resp = direct()
                .send(get(&format!("http://127.0.0.1:{port}/x")))
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let body = resp.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(&body[..], b"hello");
        });
    }

    #[test]
    fn get_sends_the_headers_and_reads_the_body() {
        saman::block_on_current(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            let (tx, rx) = oneshot::channel();
            saman::spawn("test-server", async move {
            let (mut s, _) = l.accept().await.unwrap();
            saman::delivered(tx.send(read_head(&mut s).await), "test head");
            s.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 2-6/7\r\nConnection: close\r\n\r\nhello")
                .await
                .unwrap();
        }).detach("a test server ends with its one connection");
            let url: Uri = format!("http://127.0.0.1:{port}/x").parse().unwrap();
            let mut got = direct()
                .get(&url, &[("range", "bytes=2-".to_string())])
                .await
                .unwrap();
            assert_eq!(got.status(), 206);
            assert_eq!(got.header("content-range"), Some("bytes 2-6/7"));
            let mut body = Vec::new();
            while let Some(piece) = got.chunk().await {
                body.extend_from_slice(&piece.unwrap());
            }
            assert_eq!(body, b"hello");
            assert!(rx.await.unwrap().to_lowercase().contains("range: bytes=2-"));
        });
    }

    #[test]
    fn a_connect_failure_ends_within_the_timeout() {
        saman::block_on_current(async {
            // A port nothing listens on, held for the whole test: no other socket can be given it.
            let down = eitri::socket::refused_port().unwrap();
            let port = down.port();
            let up = Upstream::with_proxy(
                UpstreamOpts {
                    connect_timeout: Duration::from_millis(100),
                },
                Matcher::builder().build(),
            )
            .unwrap();
            let err = stund::real::timeout(
                Duration::from_millis(200),
                up.send(get(&format!("http://127.0.0.1:{port}/"))),
            )
            .await
            .expect("the connect error arrives within the test timeout")
            .unwrap_err();
            assert!(matches!(err, UpstreamError::Connect(_)), "{err}");
        });
    }

    #[test]
    fn https_proxy_from_the_environment_goes_through_connect() {
        saman::block_on_current(async {
            // The matcher is what `Matcher::from_env` builds from HTTPS_PROXY; the test builds it directly so that it
            // does not touch the process environment.
            let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let pport = proxy.local_addr().unwrap().port();
            let (tx, rx) = oneshot::channel();
            saman::spawn("test-server", async move {
                let (mut s, _) = proxy.accept().await.unwrap();
                let head = read_head(&mut s).await;
                saman::delivered(tx.send(head), "test head");
                drop(s.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await);
            })
            .detach("a test server ends with its one connection");
            let m = Matcher::builder()
                .https(format!("http://127.0.0.1:{pport}"))
                .build();
            let up = Upstream::with_proxy(UpstreamOpts::default(), m).unwrap();
            let err = up
                .send(get("https://localhost:4443/v1/messages"))
                .await
                .unwrap_err();
            assert!(matches!(err, UpstreamError::Proxy(_)), "{err}");
            let head = rx.await.unwrap();
            assert!(head.starts_with("CONNECT localhost:4443 "), "{head}");
        });
    }

    /// Catches: a service that got the proxies from its hub and reads another rule out of them than the hub does.
    #[test]
    fn the_handed_variables_make_the_rules_of_the_environment() {
        let vars = [
            ("https_proxy", "http://user:pw@proxy.test:3128".to_string()),
            ("ALL_PROXY", "http://all.test:1".to_string()),
            ("NO_PROXY", "inside.test".to_string()),
        ];
        let rules = matcher_of(&vars);
        let through = |url: &str| {
            let to = rules.intercept(&url.parse::<Uri>().unwrap());
            to.map(|i| i.uri().host().unwrap_or_default().to_string())
        };
        assert_eq!(through("https://a.test/").as_deref(), Some("proxy.test"));
        assert_eq!(through("http://a.test/").as_deref(), Some("all.test"));
        assert_eq!(through("https://inside.test/"), None);
        assert!(
            matcher_of(&[])
                .intercept(&"https://a.test/".parse().unwrap())
                .is_none()
        );
    }

    #[test]
    fn no_proxy_is_respected() {
        saman::block_on_current(async {
            let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let pport = proxy.local_addr().unwrap().port();
            let seen = Arc::new(AtomicUsize::new(0));
            let seen2 = seen.clone();
            saman::spawn("test-server", async move {
                while proxy.accept().await.is_ok() {
                    seen2.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach("a test server ends with its one connection");
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            saman::spawn("test-server", async move {
                let (mut s, _) = l.accept().await.unwrap();
                read_head(&mut s).await;
                s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            })
            .detach("a test server ends with its one connection");
            let m = Matcher::builder()
                .http(format!("http://127.0.0.1:{pport}"))
                .no("127.0.0.1")
                .build();
            let up = Upstream::with_proxy(UpstreamOpts::default(), m).unwrap();
            let resp = up
                .send(get(&format!("http://127.0.0.1:{port}/")))
                .await
                .unwrap();
            assert_eq!(resp.status(), 204);
            assert_eq!(
                seen.load(Ordering::SeqCst),
                0,
                "the proxy must not be dialled for a NO_PROXY host"
            );
        });
    }

    #[test]
    fn the_response_streams() {
        saman::block_on_current(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            let (go, wait) = oneshot::channel::<()>();
            saman::spawn("test-server", async move {
                let (mut s, _) = l.accept().await.unwrap();
                read_head(&mut s).await;
                s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\none\r\n")
                    .await
                    .unwrap();
                // The second chunk is written only after the client has read the first.
                wait.await.unwrap();
                s.write_all(b"3\r\ntwo\r\n0\r\n\r\n").await.unwrap();
            })
            .detach("a test server ends with its one connection");
            let resp = direct()
                .send(get(&format!("http://127.0.0.1:{port}/")))
                .await
                .unwrap();
            let mut body = resp.into_body();
            let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert_eq!(&first[..], b"one");
            go.send(()).unwrap();
            let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
            assert_eq!(&second[..], b"two");
        });
    }

    // the rules are asked at each new connection; a proxy's password is in no error
    #[test]
    fn a_handed_proxy_is_read_at_each_connection_and_its_password_is_in_no_error() {
        saman::block_on_current(async {
            let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = |l: &TcpListener, auth: &str| {
                format!("http://{auth}127.0.0.1:{}", l.local_addr().unwrap().port())
            };
            let (then, later) = (url(&first, ""), url(&second, "user:s3cretword@"));
            let now = Arc::new(std::sync::Mutex::new(then));
            let held = now.clone();
            let rules = rules_of(move || vec![("http_proxy", saman::lock(&held).clone())]);
            let client = Upstream::with_rules(Default::default(), rules).unwrap();
            for (listener, next) in [(first, Some(later)), (second, None)] {
                let proxy = saman::spawn("test:proxy", async move {
                    let (mut conn, _) = listener.accept().await.unwrap();
                    let mut head = vec![0; 4096];
                    let n = conn.read(&mut head).await.unwrap();
                    conn.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")
                        .await
                        .unwrap();
                    String::from_utf8_lossy(&head[..n]).into_owned()
                });
                let err = client.send(get("http://cloud.test/")).await.unwrap_err();
                assert!(!err.to_string().contains("s3cretword"), "{err}");
                let head = stund::real::timeout(Duration::from_secs(10), proxy)
                    .await
                    .expect("the connection goes to the proxy of now")
                    .unwrap();
                assert!(head.starts_with("CONNECT cloud.test:80 "), "{head}");
                if let Some(next) = next {
                    *saman::lock(&now) = next;
                } else {
                    let auth = head.to_ascii_lowercase();
                    assert!(auth.contains("proxy-authorization: basic "), "{head}");
                }
            }
        });
    }
}
