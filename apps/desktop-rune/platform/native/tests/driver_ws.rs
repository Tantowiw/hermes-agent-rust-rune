//! The driver against a real local WebSocket server.

// tungstenite fixes the handshake callback's error type (a full HTTP response).
#![allow(clippy::result_large_err)]

use futures_util::{SinkExt, StreamExt};
use hermes_native::Driver;
use hermes_platform::{ConnId, Effect, Input, Sensitive};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

async fn next(rx: &mut mpsc::UnboundedReceiver<Input>) -> Input {
    tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an input in time").expect("channel open")
}

fn open(conn: ConnId, url: String) -> Effect {
    Effect::WsOpen {
        conn,
        url,
        subprotocols: vec!["hermes-gateway-v1".into()],
        secret_subprotocols: vec![Sensitive("hermes-gateway-ticket.t".into())],
        secret_query: Vec::new(),
        secret_headers: Vec::new(),
    }
}

#[tokio::test]
async fn opens_with_the_gateway_subprotocol_exchanges_frames_and_reports_the_close_code() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut offered = String::new();
        let mut origin = None;
        let ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
            offered =
                req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
            origin = req.headers().get("Origin").cloned();
            resp.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("hermes-gateway-v1"));
            Ok(resp)
        })
        .await
        .expect("handshake");
        let (mut sink, mut source) = ws.split();
        sink.send(Message::text("{\"hello\":1}")).await.expect("send");
        let got = source.next().await.expect("a frame").expect("ok");
        sink.send(Message::Close(Some(CloseFrame { code: CloseCode::from(4000), reason: "control taken".into() })))
            .await
            .expect("close");
        (offered, origin, got)
    });

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let conn = ConnId(1);
    driver.execute(open(conn, format!("ws://{addr}/api/ws")));
    assert_eq!(next(&mut rx).await, Input::WsOpened { conn, protocol: Some("hermes-gateway-v1".into()) });
    assert_eq!(next(&mut rx).await, Input::WsText { conn, text: "{\"hello\":1}".into() });
    driver.execute(Effect::WsSendText { conn, text: "ping".into() });
    assert_eq!(next(&mut rx).await, Input::WsClosed { conn, code: Some(4000), reason: "control taken".into() });

    let (offered, origin, got) = server.await.expect("server");
    assert_eq!(offered, "hermes-gateway-v1, hermes-gateway-ticket.t");
    assert!(origin.is_none(), "native dials send no Origin");
    assert_eq!(got, Message::text("ping"));
}

#[tokio::test]
async fn a_closed_port_fails_fast() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    driver.execute(open(ConnId(2), format!("ws://{addr}/api/ws")));
    assert!(matches!(next(&mut rx).await, Input::WsFailed { conn: ConnId(2), .. }));
}

#[tokio::test]
async fn closing_while_connecting_cancels_quietly() {
    // A server that accepts TCP and never answers the upgrade.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let _hold = tokio::spawn(async move {
        let (_tcp, _) = listener.accept().await.expect("accept");
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let conn = ConnId(3);
    driver.execute(open(conn, format!("ws://{addr}/api/ws")));
    tokio::time::sleep(Duration::from_millis(100)).await;
    driver.execute(Effect::WsClose { conn, code: 1000, reason: "user switched gateway".into() });
    let quiet = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(quiet.is_err(), "no input after a cancelled connect: {quiet:?}");
}

#[tokio::test]
async fn timers_fire_and_cancelled_timers_do_not() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let now = driver.now();
    let a = hermes_platform::TimerId::scoped(0, 1);
    let b = hermes_platform::TimerId::scoped(0, 2);
    driver.execute(Effect::TimerSet { timer: a, at: now.plus(30) });
    driver.execute(Effect::TimerSet { timer: b, at: now.plus(60) });
    driver.execute(Effect::TimerCancel { timer: b });
    assert_eq!(next(&mut rx).await, Input::TimerFired { timer: a });
    let quiet = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(quiet.is_err(), "the cancelled timer stayed silent");
}

#[tokio::test]
async fn a_timer_longer_than_one_slice_fires_on_time_and_a_re_armed_one_only_once() {
    // The driver waits in slices of at most 1 s against its sleep-aware clock: a 2.5 s timer
    // crosses several slices and must fire neither early nor twice; re-arming it moves it.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let start = driver.now();
    let long = hermes_platform::TimerId::scoped(0, 7);
    let moved = hermes_platform::TimerId::scoped(0, 8);
    driver.execute(Effect::TimerSet { timer: long, at: start.plus(2_500) });
    driver.execute(Effect::TimerSet { timer: moved, at: start.plus(1_200) });
    driver.execute(Effect::TimerSet { timer: moved, at: start.plus(3_200) });
    let first = tokio::time::timeout(Duration::from_secs(6), rx.recv()).await.expect("in time").expect("open");
    assert_eq!(first, Input::TimerFired { timer: long }, "the re-armed timer did not fire at its old time");
    let at = driver.now().since(start);
    assert!((2_500..3_400).contains(&at), "fired after {at} ms");
    let second = tokio::time::timeout(Duration::from_secs(6), rx.recv()).await.expect("in time").expect("open");
    assert_eq!(second, Input::TimerFired { timer: moved });
    assert!(driver.now().since(start) >= 3_200);
    let quiet = tokio::time::timeout(Duration::from_millis(1_300), rx.recv()).await;
    assert!(quiet.is_err(), "each timer fired once");
}

/// A TLS server on `127.0.0.1` presenting a self-signed certificate for `localhost`, which no
/// system trust store knows. It accepts one connection and tries the handshake.
async fn untrusted_tls_server() -> std::net::SocketAddr {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("certificate");
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .expect("server config");
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let _ = acceptor.accept(tcp).await;
        }
    });
    addr
}

#[tokio::test]
async fn wss_and_https_verify_against_the_system_trust_store() {
    let addr = untrusted_tls_server().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let conn = ConnId(3);
    driver.execute(Effect::WsOpen {
        conn,
        url: format!("wss://localhost:{}/api/ws", addr.port()),
        subprotocols: Vec::new(),
        secret_subprotocols: Vec::new(),
        secret_query: vec![("token".into(), Sensitive("tls-secret".into()))],
        secret_headers: Vec::new(),
    });
    match next(&mut rx).await {
        Input::WsFailed { conn: c, message } => {
            assert_eq!(c, conn);
            assert!(message.starts_with("TLS:"), "{message}");
            assert!(!message.contains("tls-secret"), "{message}");
        }
        other => panic!("an untrusted certificate must not open: {other:?}"),
    }
    let op = hermes_platform::OpId(1);
    driver.execute(Effect::Http {
        op,
        request: hermes_platform::HttpRequest {
            method: hermes_platform::HttpMethod::Get,
            url: format!("https://localhost:{}/api/status", addr.port()),
            headers: Vec::new(),
            secret_headers: Vec::new(),
            body: None,
            timeout_ms: 5_000,
        },
    });
    assert!(
        matches!(next(&mut rx).await, Input::HttpFailed { op: o, failure: hermes_platform::HttpFailure::Other, .. } if o == op),
        "a TLS failure is not retried"
    );
}

#[tokio::test]
async fn the_query_credential_and_secret_headers_reach_the_upgrade_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut seen = (String::new(), None, None, None);
        let ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, resp: Response| {
            let header = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
            seen = (req.uri().to_string(), header("x-test-header"), header("sec-websocket-protocol"), header("origin"));
            Ok(resp)
        })
        .await
        .expect("handshake");
        drop(ws);
        seen
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let conn = ConnId(4);
    driver.execute(Effect::WsOpen {
        conn,
        url: format!("ws://{addr}/gw/api/ws"),
        subprotocols: Vec::new(),
        secret_subprotocols: Vec::new(),
        secret_query: vec![("token".into(), Sensitive("a b&c".into()))],
        secret_headers: vec![("X-Test-Header".into(), Sensitive("hv".into()))],
    });
    assert_eq!(next(&mut rx).await, Input::WsOpened { conn, protocol: None });
    let (target, header, protocol, origin) = server.await.expect("server");
    assert_eq!(target, "/gw/api/ws?token=a+b%26c");
    assert_eq!(header.as_deref(), Some("hv"));
    assert_eq!((protocol, origin), (None, None));
}

#[tokio::test]
async fn the_sign_in_listener_answers_on_loopback_only_and_closes_when_told() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    let op = hermes_platform::OpId(9);
    driver.execute(Effect::LoopbackListen { op });
    let Input::LoopbackListening { op: o, port } = next(&mut rx).await else { panic!("not listening") };
    assert_eq!(o, op);
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tcp.write_all(b"GET /callback?code=c&state=s HTTP/1.1\r\nHost: x\r\n\r\n").await.expect("send");
    let mut page = String::new();
    tcp.read_to_string(&mut page).await.expect("page");
    assert!(page.starts_with("HTTP/1.1 200") && page.contains("no-store") && !page.contains("code=c"), "{page}");
    assert_eq!(
        next(&mut rx).await,
        Input::LoopbackRequest { op, target: Sensitive("/callback?code=c&state=s".into()) }
    );

    driver.execute(Effect::LoopbackClose { op });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
        assert!(tokio::time::Instant::now() < deadline, "the listener outlived its close");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_refused_upgrade_reports_its_http_status() {
    // A gateway that closes before accepting (a bad ticket's 4403, a drain's 1013) answers the
    // upgrade with a plain HTTP 403, as Starlette does.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut tcp, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let _ = tcp.read(&mut buf).await;
        let _ = tcp.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx);
    driver.execute(open(ConnId(1), format!("ws://{addr}/api/ws")));
    match next(&mut rx).await {
        Input::WsRefused { conn: ConnId(1), status: 403 } => {}
        other => panic!("{other:?}"),
    }
    server.await.expect("server");
}
