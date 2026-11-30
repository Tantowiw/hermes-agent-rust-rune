use super::*;
use hermes_platform::{ConnId, Effect, Input, Millis};
use serde_json::{Value, json};

const C: ConnId = ConnId(7);

fn open_channel() -> Channel {
    let mut ch = Channel::new(C, ChannelConfig::default());
    ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: Some("hermes-gateway-v1".into()) });
    ch
}

fn text(s: Value) -> Input {
    Input::WsText { conn: C, text: s.to_string() }
}

fn sent(out: &Output) -> Vec<Value> {
    out.effects
        .iter()
        .filter_map(|e| match e {
            Effect::WsSendText { text, .. } => serde_json::from_str(text).ok(),
            _ => None,
        })
        .collect()
}

fn ready(heartbeat: bool) -> Input {
    text(json!({"jsonrpc": "2.0", "method": "event",
        "params": {"type": "gateway.ready", "payload": {"heartbeat": heartbeat, "session_authority": true}}}))
}

#[test]
fn classify_matches_the_ts_channel_rules() {
    let req = classify(r#"{"jsonrpc":"2.0","id":"r1","method":"approval","params":{"x":1}}"#);
    assert!(
        matches!(req, Some(Incoming::ServerRequest { ref id, ref method, .. }) if id == "r1" && method == "approval")
    );

    let resp = classify(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#);
    assert!(matches!(resp, Some(Incoming::Response { result: Ok(_), .. })));

    let err = classify(r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"nope","data":{"reason":"x"}}}"#);
    let Some(Incoming::Response { result: Err(e), .. }) = err else { panic!("{err:?}") };
    assert_eq!((e.code, e.reason()), (RpcError::METHOD_NOT_FOUND, Some("x")));

    let ev = classify(r#"{"jsonrpc":"2.0","method":"event","params":{"type":"message.delta","seq":4}}"#);
    assert!(matches!(ev, Some(Incoming::Event(_))));

    assert_eq!(classify("not json"), None);
    assert_eq!(classify("42"), None);
    assert_eq!(classify(r#"{"jsonrpc":"2.0","method":"event","params":{}}"#), Some(Incoming::Other));
}

#[test]
fn a_response_settles_its_request_and_cancels_the_deadline() {
    let mut ch = open_channel();
    let mut out = Output::default();
    let id = ch.request(Millis(10), "session.list", json!({}), &mut out);
    assert_eq!(sent(&out)[0]["method"], "session.list");
    assert!(out.effects.iter().any(|e| matches!(e, Effect::TimerSet { at: Millis(120_010), .. })));

    let out = ch.handle(Millis(20), text(json!({"jsonrpc": "2.0", "id": id, "result": {"sessions": []}})));
    assert!(matches!(&out.events[..], [Event::Response { method, result: Ok(_), .. }] if method == "session.list"));
    assert!(out.effects.iter().any(|e| matches!(e, Effect::TimerCancel { .. })));
    assert_eq!(ch.pending_count(), 0);

    // A duplicate answer is ignored.
    let out = ch.handle(Millis(30), text(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    assert!(out.events.is_empty());
}

#[test]
fn an_unanswered_request_times_out_at_its_deadline() {
    let mut ch = open_channel();
    let mut out = Output::default();
    ch.request(Millis(0), "runtime.describe", json!({}), &mut out);
    let timer = out
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::TimerSet { timer, .. } => Some(*timer),
            _ => None,
        })
        .expect("deadline timer");
    let out = ch.handle(Millis(120_000), Input::TimerFired { timer });
    assert!(matches!(&out.events[..], [Event::TimedOut { method, .. }] if method == "runtime.describe"));
}

#[test]
fn gateway_ready_advertises_capabilities_then_identity_once() {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), ready(false));
    let frames = sent(&out);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["method"], "client.capabilities");
    assert_eq!(frames[0]["params"], json!({"server_requests": true}));
    assert_eq!(frames[1]["params"]["client"]["name"], "hermes-desktop-rune");
    assert!(matches!(out.events.last(), Some(Event::GatewayEvent(_))));

    // A second gateway.ready on the same connection repeats server_requests, not the identity.
    let out = ch.handle(Millis(5), ready(false));
    let frames = sent(&out);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["params"], json!({"server_requests": true}));
}

#[test]
fn server_requests_are_delivered_and_answered_with_their_string_id() {
    let mut ch = open_channel();
    let out = ch.handle(
        Millis(0),
        text(json!({"jsonrpc": "2.0", "id": "srv-1", "method": "approval", "params": {"prompt_id": "p"}})),
    );
    assert!(
        matches!(&out.events[..], [Event::ServerRequest { id, method, .. }] if id == "srv-1" && method == "approval")
    );

    let mut out = Output::default();
    ch.respond("srv-1", Ok(json!({"choice": "once"})), &mut out);
    assert_eq!(sent(&out)[0], json!({"jsonrpc": "2.0", "id": "srv-1", "result": {"choice": "once"}}));

    let mut out = Output::default();
    ch.respond("srv-2", Err(RpcError::method_not_found("tour")), &mut out);
    assert_eq!(sent(&out)[0]["error"]["code"], -32601);
}

#[test]
fn heartbeat_starts_only_when_advertised_and_pings_every_interval() {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), ready(false));
    assert!(!out.effects.iter().any(|e| matches!(e, Effect::TimerSet { timer: HEARTBEAT_TIMER, .. })));

    let mut ch = open_channel();
    let out = ch.handle(Millis(0), ready(true));
    assert!(out.effects.contains(&Effect::TimerSet { timer: HEARTBEAT_TIMER, at: Millis(15_000) }));

    let out = ch.handle(Millis(15_000), Input::TimerFired { timer: HEARTBEAT_TIMER });
    let ping = &sent(&out)[0];
    assert_eq!((ping["method"].as_str(), ping["id"].as_str()), (Some("gateway.ping"), Some("heartbeat-1")));
    assert!(out.effects.contains(&Effect::TimerSet { timer: HEARTBEAT_TIMER, at: Millis(30_000) }));
}

#[test]
fn a_silent_peer_is_dropped_after_the_deadline() {
    let mut ch = open_channel();
    ch.handle(Millis(0), ready(true));
    // The handshake requests are answered, so only heartbeat silence remains.
    for id in 1..=2 {
        ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    }
    let mut last = Output::default();
    for t in [15_000, 30_000, 45_000, 60_000] {
        last = ch.handle(Millis(t), Input::TimerFired { timer: HEARTBEAT_TIMER });
        if last.events.iter().any(|e| matches!(e, Event::Disconnected { .. })) {
            break;
        }
    }
    assert!(matches!(last.events.last(), Some(Event::Disconnected { reason }) if reason.contains("heartbeat")));
    assert!(last.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    assert!(!ch.is_open());
}

#[test]
fn a_pong_keeps_the_connection_alive() {
    let mut ch = open_channel();
    ch.handle(Millis(0), ready(true));
    for id in 1..=2 {
        ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    }
    for n in 1..=10u64 {
        let t = n * 15_000;
        let out = ch.handle(Millis(t), Input::TimerFired { timer: HEARTBEAT_TIMER });
        assert!(!out.events.iter().any(|e| matches!(e, Event::Disconnected { .. })), "dropped at {t}");
        ch.handle(Millis(t + 50), text(json!({"jsonrpc": "2.0", "id": format!("heartbeat-{n}"), "result": {}})));
    }
    assert!(ch.is_open());
}

#[test]
fn a_local_stall_earns_one_grace_probe_instead_of_a_drop() {
    let mut ch = Channel::new(C, ChannelConfig { any_inbound_is_liveness: false, ..ChannelConfig::default() });
    ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: None });
    ch.handle(Millis(0), ready(true));
    for id in 1..=2 {
        ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    }
    // One on-time tick sends a ping, then the laptop sleeps for ten minutes.
    ch.handle(Millis(15_000), Input::TimerFired { timer: HEARTBEAT_TIMER });
    let woke = ch.handle(Millis(615_000), Input::TimerFired { timer: HEARTBEAT_TIMER });
    assert!(!woke.events.iter().any(|e| matches!(e, Event::Disconnected { .. })), "stall must not drop");
    assert_eq!(sent(&woke)[0]["method"], "gateway.ping");

    // Still silent on the next on-time tick: now it is the peer.
    let next = ch.handle(Millis(630_000), Input::TimerFired { timer: HEARTBEAT_TIMER });
    assert!(next.events.iter().any(|e| matches!(e, Event::Disconnected { .. })));
}

#[test]
fn losing_the_socket_fails_pending_requests_then_reports_disconnect() {
    let mut ch = open_channel();
    let mut out = Output::default();
    ch.request(Millis(0), "session.resume", json!({"session_id": "s"}), &mut out);
    let out = ch.handle(Millis(5), Input::WsClosed { conn: C, code: Some(1013), reason: "not ready".into() });
    assert!(
        matches!(&out.events[..], [Event::TimedOut { .. }, Event::Disconnected { reason }] if reason.contains("1013"))
    );
    // The driver already lost the socket, so the channel does not ask to close it again.
    assert!(!out.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
}

#[test]
fn inputs_for_another_connection_are_ignored() {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), Input::WsClosed { conn: ConnId(99), code: Some(1000), reason: String::new() });
    assert_eq!(out, Output::default());
    assert!(ch.is_open());
}
