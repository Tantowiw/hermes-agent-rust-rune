//! [`Effect::Http`](hermes_platform::Effect::Http) with reqwest.
//!
//! - TLS verifies against the operating system's trust store (`rustls-platform-verifier`, the
//!   counterpart of Electron's `system-ca.ts`): a corporate root the user installed works.
//! - No proxy, even when `HTTP_PROXY` or a system proxy is set: Electron's Node `http` uses none,
//!   and a proxy would see every ticket (and the gateway would see the proxy as the peer).
//! - No redirects: a one-use ticket must never reach another target; the 3xx is returned.
//! - No `Origin` header (reqwest sends none): the gateway refuses browser-shaped requests.
//! - Pooled connections idle at most [`POOL_IDLE`], below uvicorn's 5 s keep-alive, so a request
//!   is not written onto a socket the server is closing (the `ECONNRESET` storms of Electron
//!   #92976): a reset after sending fails a `POST` for good.
//! - Exactly one attempt per effect: the core owns retries.

use hermes_platform::{HttpFailure, HttpMethod, HttpRequest, HttpResponse, Input, OpId};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::error::Error as _;
use std::sync::Arc;
use std::time::Duration;

/// How long establishing a connection (TCP and TLS) may take, within the request's own deadline.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an idle pooled connection is kept.
const POOL_IDLE: Duration = Duration::from_secs(4);

/// TLS for HTTP/1.1 (REST and WebSocket upgrades alike) that verifies against the operating
/// system's trust store.
pub(crate) fn tls_config() -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone())
        .map_err(|e| format!("system certificate verifier: {e}"))?;
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tls)
}

/// The client every request shares (its connection pool and TLS configuration).
pub(crate) fn client() -> Result<reqwest::Client, String> {
    let tls = tls_config()?;
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE)
        .tcp_nodelay(true)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))
}

const fn method(m: HttpMethod) -> reqwest::Method {
    match m {
        HttpMethod::Get => reqwest::Method::GET,
        HttpMethod::Head => reqwest::Method::HEAD,
        HttpMethod::Options => reqwest::Method::OPTIONS,
        HttpMethod::Post => reqwest::Method::POST,
        HttpMethod::Put => reqwest::Method::PUT,
        HttpMethod::Patch => reqwest::Method::PATCH,
        HttpMethod::Delete => reqwest::Method::DELETE,
    }
}

fn headers(request: &HttpRequest) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    let plain = request.headers.iter().map(|(n, v)| (n, v, false));
    let secret = request.secret_headers.iter().map(|(n, v)| (n, &v.0, true));
    for (name, value, sensitive) in plain.chain(secret) {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("invalid header name {name:?}"))?;
        // The value is not echoed: it may be a credential.
        let mut value = HeaderValue::from_str(value).map_err(|_| format!("invalid value for header {name}"))?;
        // hyper keeps sensitive values out of HPACK tables and its own debug output.
        value.set_sensitive(sensitive);
        map.append(name, value);
    }
    Ok(map)
}

/// Run one request and report it as an input.
pub(crate) async fn send(client: Result<reqwest::Client, String>, op: OpId, request: HttpRequest) -> Input {
    let failed = |failure, message: String| Input::HttpFailed { op, failure, message };
    let client = match client {
        Ok(c) => c,
        Err(e) => return failed(HttpFailure::Other, e),
    };
    let headers = match headers(&request) {
        Ok(h) => h,
        Err(e) => return failed(HttpFailure::Other, e),
    };
    let mut builder = client
        .request(method(request.method), request.url.as_str())
        .headers(headers)
        .timeout(Duration::from_millis(request.timeout_ms));
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    let response = match builder.send().await {
        Ok(r) => r,
        Err(e) => return failed(classify(&e), describe(&e)),
    };
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    match response.bytes().await {
        Ok(body) => Input::HttpDone { op, response: HttpResponse { status, headers, body: body.to_vec() } },
        Err(e) => failed(classify(&e), describe(&e)),
    }
}

/// What a reqwest error means for retrying (see [`HttpFailure`]).
pub(crate) fn classify(e: &reqwest::Error) -> HttpFailure {
    if e.is_builder() || is_tls(e) {
        HttpFailure::Other
    } else if e.is_connect() {
        // Includes the connect timeout: no connection, so no request.
        HttpFailure::Unreachable
    } else if e.is_timeout() {
        HttpFailure::TimedOut
    } else {
        // Reset, broken pipe, closed before or during the response: it may have run.
        HttpFailure::Dropped
    }
}

/// A TLS failure anywhere in the chain. tokio-rustls reports a rustls error as an `io::Error`
/// (`InvalidData`) that hyper wraps in another `io::Error`, and `io::Error::source` skips the
/// error it wraps, so each one is opened with `get_ref`.
fn is_tls(e: &reqwest::Error) -> bool {
    fn tls(err: &(dyn std::error::Error + 'static)) -> bool {
        if err.is::<rustls::Error>() {
            return true;
        }
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::InvalidData
                || io.get_ref().is_some_and(|inner| tls(inner))
                || io.source().is_some_and(tls);
        }
        err.source().is_some_and(tls)
    }
    e.source().is_some_and(tls)
}

/// The error and its causes on one line (reqwest's own `Display` stops at "error sending
/// request"), without the URL: the caller knows where it sent the request.
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    if let Some(url) = e.url() {
        text = text.replace(&format!(" for url ({url})"), "");
    }
    let mut source = e.source();
    while let Some(err) = source {
        text.push_str(": ");
        text.push_str(&err.to_string());
        source = err.source();
    }
    text
}
