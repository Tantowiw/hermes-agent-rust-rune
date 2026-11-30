use super::*;
use hermes_platform::{ConnId, Effect, Input, Millis, TimerId};
use serde_json::{Value, json};

const C: ConnId = ConnId(7);

fn identity() -> ClientIdentity {
    ClientIdentity { kind: "desktop".into(), name: "hermes-desktop-rune".into(), version: "0.0.0".into() }
}

fn channel(conn: ConnId) -> Channel {
    let mut ch = Channel::new(conn, ChannelConfig::new(Some(identity())));
    let _ = ch.handle(Millis(0), Input::WsOpened { conn, protocol: Some("hermes-gateway-v1".into()) });
    ch
}

fn open_channel() -> Channel {
    channel(C)
}

fn text(s: Value) -> Input {
    Input::WsText { conn: C, text: s.to_string().into() }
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

fn timers_set(out: &Output) -> Vec<(TimerId, Millis)> {
    out.effects
        .iter()
        .filter_map(|e| match e {
            Effect::TimerSet { timer, at } => Some((*timer, *at)),
            _ => None,
        })
        .collect()
}

fn ready(heartbeat: bool) -> Input {
    text(json!({"jsonrpc": "2.0", "method": "event",
        "params": {"type": "gateway.ready", "payload": {"heartbeat": heartbeat, "session_authority": true}}}))
}

/// Open, receive gateway.ready, and answer both handshake requests.
fn ready_channel(heartbeat: bool) -> (Channel, Option<TimerId>) {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), ready(heartbeat));
    let hb = timers_set(&out).into_iter().find(|(_, at)| *at == Millis(15_000)).map(|(t, _)| t);
    for f in sent(&out) {
        let _ = ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": f["id"], "result": {}})));
    }
    (ch, hb)
}

fn request(ch: &mut Channel, now: u64, method: &str, timeout: Timeout) -> (u64, Output) {
    let mut out = Output::default();
    let id = ch.request(Millis(now), method, json!({}), timeout, &mut out).expect("open");
    (id, out)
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

    // A string id on an `event` frame does not make it a server request (TS isServerRequestFrame).
    let ev_id = classify(r#"{"jsonrpc":"2.0","id":"x","method":"event","params":{"type":"t"}}"#);
    assert!(!matches!(ev_id, Some(Incoming::ServerRequest { .. })), "{ev_id:?}");

    assert_eq!(classify("not json"), None);
    assert_eq!(classify("42"), None);
    assert_eq!(classify(r#"{"jsonrpc":"2.0","method":"event","params":{}}"#), Some(Incoming::Other));
}

#[test]
fn a_response_settles_its_request_and_cancels_the_deadline() {
    let mut ch = open_channel();
    let (id, out) = request(&mut ch, 10, "session.list", Timeout::Default);
    assert_eq!(sent(&out)[0]["method"], "session.list");
    assert_eq!(timers_set(&out)[0].1, Millis(120_010));

    let out = ch.handle(Millis(20), text(json!({"jsonrpc": "2.0", "id": id, "result": {"sessions": []}})));
    assert!(matches!(&out.events[..], [Event::Response { method, result: Ok(_), .. }] if method == "session.list"));
    assert!(out.effects.iter().any(|e| matches!(e, Effect::TimerCancel { .. })));
    assert_eq!(ch.pending_count(), 0);

    // A duplicate answer is ignored.
    let out = ch.handle(Millis(30), text(json!({"jsonrpc": "2.0", "id": id, "result": {}})));
    assert!(out.events.is_empty());
}

#[test]
fn timeouts_are_per_request() {
    let mut ch = open_channel();
    let (_, out) = request(&mut ch, 0, "prompt.submit", Timeout::After(1_800_000));
    assert_eq!(timers_set(&out)[0].1, Millis(1_800_000));

    let (_, out) = request(&mut ch, 0, "cron.wait", Timeout::Never);
    assert!(timers_set(&out).is_empty(), "no deadline for Timeout::Never");

    let (id, out) = request(&mut ch, 0, "runtime.describe", Timeout::After(30_000));
    let (timer, _) = timers_set(&out)[0];
    let out = ch.handle(Millis(30_000), Input::TimerFired { timer });
    assert_eq!(
        out.events,
        [Event::Failed { id, method: "runtime.describe".into(), cause: FailCause::TimedOut { after_ms: 30_000 } }]
    );
}

#[test]
fn a_cancelled_request_never_settles_even_if_its_timer_fire_was_queued() {
    let mut ch = open_channel();
    let (id, out) = request(&mut ch, 0, "session.search", Timeout::After(5_000));
    let (timer, _) = timers_set(&out)[0];

    let mut out = Output::default();
    assert!(ch.cancel(id, &mut out));
    assert!(out.effects.contains(&Effect::TimerCancel { timer }));
    assert!(out.events.is_empty());

    // The driver had already queued the fire: it is stale and ignored.
    assert_eq!(ch.handle(Millis(5_000), Input::TimerFired { timer }), Output::default());
    // And a late answer is ignored too.
    assert!(ch.handle(Millis(6_000), text(json!({"jsonrpc": "2.0", "id": id, "result": {}}))).events.is_empty());
}

#[test]
fn timer_ids_never_collide_across_connections() {
    let mut a = channel(ConnId(1));
    let mut b = channel(ConnId(2));
    let mut out_a = Output::default();
    let mut out_b = Output::default();
    let ida = a.request(Millis(0), "a.slow", json!({}), Timeout::After(120_000), &mut out_a).unwrap_or(0);
    b.request(Millis(100_000), "b.fresh", json!({}), Timeout::After(120_000), &mut out_b).unwrap_or(0);
    let (ta, _) = timers_set(&out_a)[0];
    let (tb, _) = timers_set(&out_b)[0];
    assert_ne!(ta, tb);

    // Each channel only reacts to its own timers.
    assert_eq!(b.handle(Millis(120_000), Input::TimerFired { timer: ta }), Output::default());
    let out = a.handle(Millis(120_000), Input::TimerFired { timer: ta });
    assert!(matches!(&out.events[..], [Event::Failed { id, .. }] if *id == ida));
    assert_eq!(b.pending_count(), 1);
}

#[test]
fn handshake_requests_stay_internal_and_set_capabilities() {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), ready(false));
    let frames = sent(&out);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["method"], "client.capabilities");
    assert_eq!(frames[0]["params"], json!({"server_requests": true}));
    assert_eq!(
        frames[1]["params"]["client"],
        json!({"kind": "desktop", "name": "hermes-desktop-rune", "version": "0.0.0"})
    );
    assert!(matches!(&out.events[..], [Event::GatewayEvent(_)]));
    assert_eq!(ch.pending_count(), 0, "handshake requests are not the caller's");

    let caps = json!({"declines_not_shown": true, "canonical_clarify_batch": true, "client_activity": false});
    let a = ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": frames[0]["id"], "result": caps})));
    let b = ch.handle(
        Millis(1),
        text(json!({"jsonrpc": "2.0", "id": frames[1]["id"],
        "error": {"code": -32601, "message": "older backend"}})),
    );
    assert!(a.events.is_empty() && b.events.is_empty(), "handshake answers never surface");
    assert_eq!(
        ch.server_caps(),
        ServerCaps { declines_not_shown: true, canonical_clarify_batch: true, client_activity: false }
    );

    // A second gateway.ready repeats server_requests but not the identity.
    let out = ch.handle(Millis(5), ready(false));
    let frames = sent(&out);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["params"], json!({"server_requests": true}));
}

#[test]
fn no_identity_is_announced_without_one() {
    let mut ch = Channel::new(C, ChannelConfig::new(None));
    let _ = ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: Some("hermes-gateway-v1".into()) });
    assert_eq!(sent(&ch.handle(Millis(0), ready(false))).len(), 1);
}

#[test]
fn server_requests_are_answered_once_with_their_string_id() {
    let mut ch = open_channel();
    let out = ch.handle(
        Millis(0),
        text(json!({"jsonrpc": "2.0", "id": "srv-1", "method": "approval", "params": {"prompt_id": "p"}})),
    );
    assert!(
        matches!(&out.events[..], [Event::ServerRequest { id, method, replayed: false, .. }] if id == "srv-1" && method == "approval")
    );

    let mut out = Output::default();
    assert!(ch.respond("srv-1", Ok(json!({"choice": "once"})), &mut out));
    assert_eq!(sent(&out)[0], json!({"jsonrpc": "2.0", "id": "srv-1", "result": {"choice": "once"}}));

    // First answer wins; answering again, or something never delivered, sends nothing.
    let mut out = Output::default();
    assert!(!ch.respond("srv-1", Err(RpcError::method_not_found("approval")), &mut out));
    assert!(!ch.respond("never-delivered", Ok(json!({})), &mut out));
    assert!(out.effects.is_empty());
}

#[test]
fn declines_are_sent_only_to_a_backend_that_counts_them() {
    let (mut ch, _) = ready_channel(false);
    let _ = ch.handle(Millis(2), text(json!({"jsonrpc": "2.0", "id": "c1", "method": "clarify", "params": {}})));
    let mut out = Output::default();
    assert!(!ch.decline("c1", "not shown", &mut out), "caps say the backend does not count declines");
    assert!(out.effects.is_empty());

    let mut ch = open_channel();
    let ready_out = ch.handle(Millis(0), ready(false));
    let caps_id = sent(&ready_out)[0]["id"].clone();
    let _ =
        ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": caps_id, "result": {"declines_not_shown": true}})));
    let _ = ch.handle(Millis(2), text(json!({"jsonrpc": "2.0", "id": "c2", "method": "clarify", "params": {}})));
    let mut out = Output::default();
    assert!(ch.decline("c2", "not shown", &mut out));
    assert_eq!(sent(&out)[0]["error"]["code"], 4404);
}

#[test]
fn open_requests_are_replayed_before_the_response() {
    let mut ch = open_channel();
    let (id, _) = request(&mut ch, 0, "session.resume", Timeout::Default);
    let out = ch.handle(
        Millis(5),
        text(json!({"jsonrpc": "2.0", "id": id, "result": {
            "messages": [],
            "open_requests": [{"id": "srv-9", "method": "clarify", "params": {"q": "?"}}, {"bogus": true}]
        }})),
    );
    assert!(matches!(&out.events[0], Event::ServerRequest { id, replayed: true, .. } if id == "srv-9"));
    assert!(matches!(&out.events[1], Event::Response { method, .. } if method == "session.resume"));
    assert_eq!(out.events.len(), 2);
    let mut answer = Output::default();
    assert!(ch.respond("srv-9", Ok(json!({"answers": []})), &mut answer));
}

#[test]
fn heartbeat_starts_only_when_advertised_and_pings_every_interval() {
    let (_, hb) = ready_channel(false);
    assert!(hb.is_none());

    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat armed at 15 s");
    let out = ch.handle(Millis(15_000), Input::TimerFired { timer: hb });
    let ping = &sent(&out)[0];
    assert_eq!((ping["method"].as_str(), ping["id"].as_str()), (Some("gateway.ping"), Some("heartbeat-1")));
    assert!(out.effects.contains(&Effect::TimerSet { timer: hb, at: Millis(30_000) }));
}

#[test]
fn a_silent_peer_is_dropped_after_the_deadline() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    let mut last = Output::default();
    for t in [15_000, 30_000, 45_000, 60_000] {
        last = ch.handle(Millis(t), Input::TimerFired { timer: hb });
        if last.events.iter().any(|e| matches!(e, Event::Disconnected { .. })) {
            break;
        }
    }
    assert!(matches!(
        last.events.last(),
        Some(Event::Disconnected { by_heartbeat: true, was_open: true, code: None, .. })
    ));
    assert!(last.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    assert_eq!(ch.phase(), Phase::Closed);
}

#[test]
fn a_pong_keeps_the_connection_alive() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    for n in 1..=10u64 {
        let t = n * 15_000;
        let out = ch.handle(Millis(t), Input::TimerFired { timer: hb });
        assert!(!out.events.iter().any(|e| matches!(e, Event::Disconnected { .. })), "dropped at {t}");
        let _ =
            ch.handle(Millis(t + 50), text(json!({"jsonrpc": "2.0", "id": format!("heartbeat-{n}"), "result": {}})));
    }
    assert!(ch.is_open());
}

#[test]
fn a_local_stall_earns_one_grace_probe_instead_of_a_drop() {
    let mut cfg = ChannelConfig::new(None);
    cfg.any_inbound_is_liveness = false;
    let mut ch = Channel::new(C, cfg);
    let _ = ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: Some("hermes-gateway-v1".into()) });
    let out = ch.handle(Millis(0), ready(true));
    let hb = timers_set(&out).into_iter().find(|(_, at)| *at == Millis(15_000)).map(|(t, _)| t).expect("heartbeat");
    let caps_id = sent(&out)[0]["id"].clone();
    let _ = ch.handle(Millis(1), text(json!({"jsonrpc": "2.0", "id": caps_id, "result": {}})));

    // One on-time tick sends a ping, then the laptop sleeps for ten minutes.
    let _ = ch.handle(Millis(15_000), Input::TimerFired { timer: hb });
    let woke = ch.handle(Millis(615_000), Input::TimerFired { timer: hb });
    assert!(!woke.events.iter().any(|e| matches!(e, Event::Disconnected { .. })), "stall must not drop");
    assert_eq!(sent(&woke)[0]["method"], "gateway.ping");

    // Still silent on the next on-time tick: now it is the peer.
    let next = ch.handle(Millis(630_000), Input::TimerFired { timer: hb });
    assert!(next.events.iter().any(|e| matches!(e, Event::Disconnected { .. })));
}

#[test]
fn a_second_gateway_ready_restarts_the_heartbeat_and_resets_liveness() {
    let mut cfg = ChannelConfig::new(None);
    cfg.any_inbound_is_liveness = false;
    let mut ch = Channel::new(C, cfg);
    let _ = ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: Some("hermes-gateway-v1".into()) });
    let first = ch.handle(Millis(0), ready(true));
    let old = timers_set(&first).into_iter().find(|(_, at)| *at == Millis(15_000)).map(|(t, _)| t).expect("hb");
    let _ = ch.handle(Millis(15_000), Input::TimerFired { timer: old });

    // The gateway restarts and says ready again at 40 s: the old keepalive stops, a new one starts.
    let second = ch.handle(Millis(40_000), ready(true));
    assert!(second.effects.contains(&Effect::TimerCancel { timer: old }));
    let new = timers_set(&second).into_iter().find(|(_, at)| *at == Millis(55_000)).map(|(t, _)| t).expect("new hb");
    assert_ne!(old, new);

    // The old timer's queued fire is stale.
    assert!(ch.handle(Millis(45_000), Input::TimerFired { timer: old }).effects.is_empty());
    // Liveness was reset at 40 s, so 55 s is not a missed deadline.
    let tick = ch.handle(Millis(55_000), Input::TimerFired { timer: new });
    assert!(!tick.events.iter().any(|e| matches!(e, Event::Disconnected { .. })));
}

#[test]
fn a_refused_handshake_is_reported_with_its_close_code() {
    let mut ch = Channel::new(C, ChannelConfig::new(None));
    let out = ch.handle(Millis(0), Input::WsClosed { conn: C, code: Some(4401), reason: "bad ticket".into() });
    assert_eq!(
        out.events,
        [Event::Disconnected {
            code: Some(4401),
            reason: "bad ticket".into(),
            refused: None,
            was_open: false,
            by_heartbeat: false
        }]
    );

    let mut ch = Channel::new(C, ChannelConfig::new(None));
    let out = ch.handle(Millis(0), Input::WsFailed { conn: C, message: "connection refused".into() });
    assert!(matches!(&out.events[..], [Event::Disconnected { code: None, was_open: false, .. }]));
}

#[test]
fn losing_the_socket_fails_pending_requests_then_reports_once() {
    let mut ch = open_channel();
    let (id, _) = request(&mut ch, 0, "session.resume", Timeout::Default);
    let out = ch.handle(Millis(5), Input::WsClosed { conn: C, code: Some(1013), reason: "not ready".into() });
    assert_eq!(
        out.events,
        [
            Event::Failed { id, method: "session.resume".into(), cause: FailCause::Disconnected },
            Event::Disconnected {
                code: Some(1013),
                reason: "not ready".into(),
                refused: None,
                was_open: true,
                by_heartbeat: false
            },
        ]
    );
    // The driver already lost the socket, so the channel does not ask to close it again.
    assert!(!out.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    // A second loss report is ignored.
    assert_eq!(ch.handle(Millis(6), Input::WsFailed { conn: C, message: "x".into() }), Output::default());
}

#[test]
fn a_closed_channel_ignores_inputs_and_refuses_requests() {
    let mut ch = open_channel();
    let _ = ch.close("user switched gateway");
    assert_eq!(ch.phase(), Phase::Closed);

    let mut out = Output::default();
    assert_eq!(ch.request(Millis(1), "session.list", json!({}), Timeout::Default, &mut out), Err(NotOpen));
    assert!(out.effects.is_empty());
    assert_eq!(ch.handle(Millis(2), ready(true)), Output::default(), "late frames are dropped");
    assert!(!ch.respond("srv", Ok(json!({})), &mut out));
}

#[test]
fn requests_are_refused_before_the_socket_opens() {
    let mut ch = Channel::new(C, ChannelConfig::new(None));
    let mut out = Output::default();
    assert_eq!(ch.request(Millis(0), "session.list", json!({}), Timeout::Default, &mut out), Err(NotOpen));
}

#[test]
fn closing_from_this_side_reports_once_and_asks_the_driver_to_close() {
    let mut ch = open_channel();
    let (id, _) = request(&mut ch, 0, "session.list", Timeout::Default);
    let out = ch.close("bye");
    assert!(out.effects.iter().any(|e| matches!(e, Effect::WsClose { code: 1000, .. })));
    assert!(
        matches!(&out.events[..], [Event::Failed { id: i, cause: FailCause::Disconnected, .. }, Event::Disconnected { was_open: true, .. }] if *i == id)
    );
    assert_eq!(ch.close("again"), Output::default());
}

#[test]
fn binary_frames_carry_json_too() {
    let mut ch = open_channel();
    let bytes =
        json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "message.delta"}}).to_string().into_bytes();
    let out = ch.handle(Millis(0), Input::WsBinary { conn: C, bytes: bytes.into() });
    assert!(matches!(&out.events[..], [Event::GatewayEvent(_)]));
    assert!(ch.handle(Millis(0), Input::WsBinary { conn: C, bytes: vec![0xff, 0xfe].into() }).events.is_empty());
}

#[test]
fn inputs_for_another_connection_are_ignored() {
    let mut ch = open_channel();
    let out = ch.handle(Millis(0), Input::WsClosed { conn: ConnId(99), code: Some(1000), reason: String::new() });
    assert_eq!(out, Output::default());
    assert!(ch.is_open());
}

#[test]
fn a_socket_opened_with_another_subprotocol_is_refused() {
    // The client offers the ticket subprotocol too; a server that picks it (or nothing) is not
    // speaking the gateway protocol.
    for picked in [None, Some("hermes-gateway-ticket.abc".to_owned())] {
        let mut ch = Channel::new(C, ChannelConfig::new(None));
        let out = ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: picked.clone() });
        assert!(out.effects.iter().any(|e| matches!(e, Effect::WsClose { code: 1002, .. })), "{picked:?}");
        assert!(
            matches!(&out.events[..], [Event::Disconnected { was_open: true, by_heartbeat: false, .. }]),
            "{picked:?}: {:?}",
            out.events
        );
        assert_eq!(ch.phase(), Phase::Closed);
    }

    // The check can be turned off for a server that negotiates no subprotocol.
    let mut cfg = ChannelConfig::new(None);
    cfg.required_subprotocol = None;
    let mut ch = Channel::new(C, cfg);
    let _ = ch.handle(Millis(0), Input::WsOpened { conn: C, protocol: None });
    assert!(ch.is_open());
}

#[test]
fn a_deadline_that_fell_due_while_the_machine_slept_waits_one_heartbeat_deadline_more() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    // A 120 s call at t = 1 s; the laptop sleeps from t = 2 s to t = 10 min.
    let (id, out) = request(&mut ch, 1_000, "prompt.submit", Timeout::After(120_000));
    let (deadline, _) = timers_set(&out).into_iter().find(|(t, _)| *t != hb).expect("its deadline");
    let woke = ch.handle(Millis(600_000), Input::TimerFired { timer: deadline });
    assert!(!woke.events.iter().any(|e| matches!(e, Event::Failed { .. })), "not failed on waking");
    assert!(woke.effects.contains(&Effect::TimerSet { timer: deadline, at: Millis(645_000) }));
    // The answer arrives after the wake: the caller gets it.
    let answer = ch.handle(Millis(601_000), text(json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}})));
    assert!(answer.events.iter().any(|e| matches!(e, Event::Response { .. })));
}

#[test]
fn a_deadline_extended_on_waking_still_ends_if_nothing_answers() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    let (_, out) = request(&mut ch, 1_000, "session.list", Timeout::After(120_000));
    let (deadline, _) = timers_set(&out).into_iter().find(|(t, _)| *t != hb).expect("its deadline");
    let _ = ch.handle(Millis(600_000), Input::TimerFired { timer: deadline });
    let later = ch.handle(Millis(645_000), Input::TimerFired { timer: deadline });
    assert!(later.events.iter().any(|e| matches!(e, Event::Failed { cause: FailCause::TimedOut { .. }, .. })));
}

#[test]
fn a_deadline_without_a_sleep_ends_on_time() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    let (_, out) = request(&mut ch, 1_000, "session.list", Timeout::After(5_000));
    let (deadline, _) = timers_set(&out).into_iter().find(|(t, _)| *t != hb).expect("its deadline");
    let fired = ch.handle(Millis(6_000), Input::TimerFired { timer: deadline });
    assert!(fired.events.iter().any(|e| matches!(e, Event::Failed { cause: FailCause::TimedOut { .. }, .. })));
}

#[test]
fn a_call_made_after_waking_keeps_its_own_deadline() {
    let (mut ch, hb) = ready_channel(true);
    let hb = hb.expect("heartbeat");
    // The machine sleeps from 15 s to 10 min; the first input after it marks the wake.
    let _ = ch.handle(Millis(15_000), Input::TimerFired { timer: hb });
    let _ = ch.handle(Millis(600_000), Input::TimerFired { timer: hb });
    let (_, out) = request(&mut ch, 602_000, "session.list", Timeout::After(5_000));
    let (deadline, _) = timers_set(&out).into_iter().find(|(t, _)| *t != hb).expect("its deadline");
    let fired = ch.handle(Millis(607_000), Input::TimerFired { timer: deadline });
    assert!(
        fired.events.iter().any(|e| matches!(e, Event::Failed { cause: FailCause::TimedOut { .. }, .. })),
        "a call that never slept times out on time"
    );
}
