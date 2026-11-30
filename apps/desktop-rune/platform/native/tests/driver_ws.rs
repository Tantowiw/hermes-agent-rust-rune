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
