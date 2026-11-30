//! The HTTP effect: one request out ([`crate::Effect::Http`]), one outcome back
//! ([`crate::Input::HttpDone`] / [`crate::Input::HttpFailed`]).
//!
//! The driver sends exactly what it is given, once: no retries (the core decides those, since only
//! it knows whether a request may run twice), no redirects (a one-use credential must never reach
//! another target), no proxy, no `Origin` header (the gateway refuses browser-shaped requests).
//! Credentials go in [`HttpRequest::secret_headers`]; bodies may carry secrets too (saved API
//! keys), so `Debug` prints their length only.

use crate::Sensitive;
use std::fmt;

/// An HTTP verb.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Head,
    Options,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    /// The verb as it goes on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
            HttpMethod::Options => "OPTIONS",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Patch => "PATCH",
            HttpMethod::Delete => "DELETE",
        }
    }

    /// Whether running it twice is harmless by definition (`GET`, `HEAD`, `OPTIONS`; the Electron
    /// transport's `IDEMPOTENT_METHODS`).
    pub const fn is_idempotent(self) -> bool {
        matches!(self, HttpMethod::Get | HttpMethod::Head | HttpMethod::Options)
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One request for the driver to send.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: HttpMethod,
    /// Absolute `http://` or `https://` URL.
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Credentials (a gateway ticket, a session token, a bearer): sent like `headers`, never
    /// printed.
    pub secret_headers: Vec<(String, Sensitive<String>)>,
    pub body: Option<Vec<u8>>,
    /// The whole exchange, from connecting to the last byte of the response body.
    pub timeout_ms: u64,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &self.headers)
            .field("secret_headers", &self.secret_headers)
            .field("body", &self.body.as_ref().map(|b| BodyLen(b.len())))
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// A response, whatever its status (redirects are returned, not followed).
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    /// Names in lower case; values that are not UTF-8 are left out.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first value of header `name` (lower case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

// Response headers may carry credentials too (`set-cookie`, an OAuth `location` with a code):
// only their names are printed.
impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &names)
            .field("body", &BodyLen(self.body.len()))
            .finish()
    }
}

struct BodyLen(usize);

impl fmt::Debug for BodyLen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

/// Why no response came, as far as retrying is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpFailure {
    /// No connection was made (refused, unreachable, name not found, connect timeout): the
    /// request provably never reached the server, so any verb may be sent again.
    Unreachable,
    /// The connection failed once the request may have gone out (reset, broken pipe, closed
    /// before or during the response): the server may have run it.
    Dropped,
    /// [`HttpRequest::timeout_ms`] passed; the server may have run it.
    TimedOut,
    /// Retrying cannot help: an invalid request, a TLS failure (an untrusted certificate).
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_bodies_never_reach_debug_output() {
        let request = HttpRequest {
            method: HttpMethod::Post,
            url: "http://127.0.0.1:9/api/env".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            secret_headers: vec![("X-Hermes-Gateway-Ticket".into(), Sensitive("t1ck3t".into()))],
            body: Some(br#"{"OPENAI_API_KEY":"sk-s3cr3t"}"#.to_vec()),
            timeout_ms: 30_000,
        };
        let response = HttpResponse {
            status: 200,
            headers: vec![("set-cookie".into(), "session=s3cr3t".into())],
            body: b"{\"key\":\"sk-s3cr3t\"}".to_vec(),
        };
        for text in [format!("{request:?}"), format!("{response:?}")] {
            assert!(!text.contains("t1ck3t") && !text.contains("s3cr3t"), "{text}");
        }
        assert!(format!("{request:?}").contains("<30 bytes>"));
    }

    #[test]
    fn only_get_head_and_options_are_idempotent() {
        use HttpMethod::*;
        let idempotent: Vec<_> =
            [Get, Head, Options, Post, Put, Patch, Delete].into_iter().filter(|m| m.is_idempotent()).collect();
        assert_eq!(idempotent, [Get, Head, Options]);
    }
}
