//! The driver's [`Effect::Http`] against small local servers: what goes on the wire, and how each
//! way of failing is reported (the core's retry rule depends on it).

use hermes_native::Driver;
use hermes_platform::{Effect, HttpFailure, HttpMethod, HttpRequest, Input, OpId, Sensitive};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// One request as the server read it: the head (lower-cased) and the body.
struct Seen {
    head: String,
    body: Vec<u8>,
}

async fn read_request(tcp: &mut TcpStream) -> Seen {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        let n = tcp.read(&mut chunk).await.expect("read");
        assert!(n > 0, "client closed before its request ended");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
    let len = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map_or(0, |v| v.trim().parse::<usize>().expect("length"));
    let mut body = buf[end..].to_vec();
    while body.len() < len {
        let n = tcp.read(&mut chunk).await.expect("read body");
        body.extend_from_slice(&chunk[..n]);
    }
    Seen { head, body }
}

/// A server that answers one request with `reply` (raw bytes) and returns what it read.
async fn serve_once(reply: &'static str) -> (String, tokio::task::JoinHandle<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.expect("accept");
        let seen = read_request(&mut tcp).await;
        tcp.write_all(reply.as_bytes()).await.expect("reply");
        let _ = tcp.shutdown().await;
        seen
    });
    (origin, task)
}

fn request(method: HttpMethod, url: String) -> HttpRequest {
    HttpRequest {
        method,
        url,
        headers: vec![("Content-Type".into(), "application/json".into())],
        secret_headers: vec![("X-Hermes-Gateway-Ticket".into(), Sensitive("tk-wire".into()))],
        body: None,
        timeout_ms: 5_000,
    }
}

async fn run(request: HttpRequest) -> Input {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    driver.execute(Effect::Http { op: OpId(7), request });
    tokio::time::timeout(Duration::from_secs(15), rx.recv()).await.expect("an input in time").expect("open")
}

fn failure(input: &Input) -> HttpFailure {
    match input {
        Input::HttpFailed { op: OpId(7), failure, .. } => *failure,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn sends_the_ticket_header_and_body_without_an_origin_and_returns_the_response() {
    let (origin, server) =
        serve_once("HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nX-Extra: a\r\nContent-Length: 11\r\n\r\n{\"ok\":true}")
            .await;
    let mut req = request(HttpMethod::Post, format!("{origin}/api/profiles?x=1"));
    req.body = Some(br#"{"name":"work"}"#.to_vec());
    let input = run(req).await;
    let seen = server.await.expect("server");
    assert!(seen.head.starts_with("post /api/profiles?x=1 http/1.1\r\n"), "{}", seen.head);
    assert!(seen.head.contains("\r\nx-hermes-gateway-ticket: tk-wire\r\n"), "{}", seen.head);
    assert!(seen.head.contains("\r\ncontent-type: application/json\r\n"));
    assert!(!seen.head.contains("\r\norigin:"), "no Origin header: {}", seen.head);
    assert_eq!(seen.body, br#"{"name":"work"}"#);
    let Input::HttpDone { op: OpId(7), response } = input else { panic!("{input:?}") };
    assert_eq!(response.status, 201);
    assert_eq!(response.header("x-extra"), Some("a"));
    assert_eq!(response.body, br#"{"ok":true}"#);
}

#[tokio::test]
async fn a_redirect_is_returned_and_never_followed() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let target = format!("http://{}/steal", elsewhere.local_addr().expect("addr"));
    let reply: &'static str =
        Box::leak(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n").into_boxed_str());
    let (origin, server) = serve_once(reply).await;
    let input = run(request(HttpMethod::Get, format!("{origin}/api/status"))).await;
    server.await.expect("server");
    let Input::HttpDone { response, .. } = input else { panic!("{input:?}") };
    assert_eq!((response.status, response.header("location")), (302, Some(target.as_str())));
    // The ticket never reached the redirect's target.
    assert!(tokio::time::timeout(Duration::from_millis(200), elsewhere.accept()).await.is_err());
}

#[tokio::test]
async fn a_closed_port_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let input = run(request(HttpMethod::Post, format!("http://{addr}/api/x"))).await;
    assert_eq!(failure(&input), HttpFailure::Unreachable, "{input:?}");
}

#[tokio::test]
async fn a_connection_closed_after_the_request_is_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.expect("accept");
        read_request(&mut tcp).await;
        // The request arrived (it may have run); the response never comes.
    });
    let input = run(request(HttpMethod::Post, format!("http://{addr}/api/x"))).await;
    assert_eq!(failure(&input), HttpFailure::Dropped, "{input:?}");
}

#[tokio::test]
async fn a_slow_server_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.expect("accept");
        read_request(&mut tcp).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let mut req = request(HttpMethod::Get, format!("http://{addr}/api/x"));
    req.timeout_ms = 300;
    let input = run(req).await;
    assert_eq!(failure(&input), HttpFailure::TimedOut, "{input:?}");
}

#[tokio::test]
async fn a_tls_failure_is_not_worth_retrying() {
    // Plain HTTP where TLS was expected: rustls refuses the reply.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.expect("accept");
        let mut hello = [0u8; 512];
        let _ = tcp.read(&mut hello).await;
        let _ = tcp.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
    });
    let input = run(request(HttpMethod::Get, format!("https://{addr}/api/x"))).await;
    assert_eq!(failure(&input), HttpFailure::Other, "{input:?}");
}

#[tokio::test]
async fn failures_never_echo_the_ticket() {
    let mut req = request(HttpMethod::Get, "http://127.0.0.1:9/x".into());
    req.secret_headers = vec![("X-Hermes-Gateway-Ticket".into(), Sensitive("bad\nvalue-s3cr3t".into()))];
    let input = run(req).await;
    assert_eq!(failure(&input), HttpFailure::Other);
    assert!(!format!("{input:?}").contains("s3cr3t"), "{input:?}");
}
