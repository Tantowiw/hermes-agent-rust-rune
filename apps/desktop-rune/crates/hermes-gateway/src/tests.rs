use super::*;
use hermes_platform::{ConnId, DiscoverFailure, Effect, Input, Millis, OpId, Sensitive};
use hermes_proto::{ChannelConfig, Timeout};
use serde_json::{Value, json};

struct Harness {
    gw: Gateway,
    now: u64,
    events: Vec<GatewayEvent>,
    effects: Vec<Effect>,
}

impl Harness {
    fn new() -> Harness {
        Harness {
            gw: Gateway::new(GatewayConfig::new(ChannelConfig::new(None))),
            now: 0,
            events: vec![],
            effects: vec![],
        }
    }

    fn take(&mut self, out: Output) {
        self.effects.extend(out.effects);
        self.events.extend(out.events);
    }

    fn feed(&mut self, input: Input) {
        let out = self.gw.handle(Millis(self.now), input);
        self.take(out);
    }

    fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn drain_events(&mut self) -> Vec<GatewayEvent> {
        std::mem::take(&mut self.events)
    }

    fn start(&mut self) {
        let out = self.gw.start(Millis(self.now));
        self.take(out);
    }

    fn discover_op(&self) -> (OpId, bool) {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::Discover { op, start } => Some((*op, *start)),
                _ => None,
            })
            .expect("a Discover effect")
    }

    fn mint_op(&self) -> OpId {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::MintTicket { op, .. } => Some(*op),
                _ => None,
            })
            .expect("a MintTicket effect")
    }

    fn conn(&self) -> ConnId {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::WsOpen { conn, .. } => Some(*conn),
                _ => None,
            })
            .expect("a socket")
    }

    /// The backoff timer armed for the current `Reconnecting` status.
    fn backoff_timer(&self) -> (TimerId, Millis) {
        let Status::Reconnecting { retry_at, .. } = self.gw.status().clone() else {
            panic!("not reconnecting: {:?}", self.gw.status())
        };
        let timer = self
            .effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::TimerSet { timer, at } if *at == retry_at && timer.scope() == 0 => Some(*timer),
                _ => None,
            })
            .expect("a backoff timer");
        (timer, retry_at)
    }

    /// Advance to the backoff deadline and fire it.
    fn fire_backoff(&mut self) {
        let (timer, at) = self.backoff_timer();
        self.now = at.0;
        self.drain_effects();
        self.feed(Input::TimerFired { timer });
    }

    fn sent(&self) -> Vec<Value> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::WsSendText { text, .. } => serde_json::from_str(text).ok(),
                _ => None,
            })
            .collect()
    }

    fn sent_method(&self, method: &str) -> Option<Value> {
        self.sent().into_iter().rev().find(|f| f["method"] == method)
    }

    fn frame(&mut self, conn: ConnId, v: Value) {
        self.feed(Input::WsText { conn, text: v.to_string().into() });
    }

    fn open_socket(&mut self) -> ConnId {
        let (op, _) = self.discover_op();
        self.feed(Input::Discovered {
            op,
            url: "ws://127.0.0.1:1/api/ws".into(),
            api_origin: "http://127.0.0.1:1".into(),
            instance_id: "i".into(),
        });
        let op = self.mint_op();
        self.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
        let conn = self.conn();
        self.feed(Input::WsOpened { conn, protocol: Some("hermes-gateway-v1".into()) });
        conn
    }

    /// Discover -> ticket -> socket -> gateway.ready; returns the connection.
    fn connect(&mut self) -> ConnId {
        if !self.effects.iter().any(|e| matches!(e, Effect::Discover { .. })) {
            self.start();
        }
        let conn = self.open_socket();
        self.frame(
            conn,
            json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {}}}),
        );
        conn
    }

    /// Drop the socket and come back (backoff fired, new connection ready).
    fn reconnect(&mut self, conn: ConnId) -> ConnId {
        self.feed(Input::WsClosed { conn, code: None, reason: "blip".into() });
        self.fire_backoff();
        self.connect()
    }

    fn event(&mut self, conn: ConnId, session: &str, seq: u64, epoch: &str) {
        self.frame(
            conn,
            json!({"jsonrpc": "2.0", "method": "event", "params": {
                "type": "message.delta", "session_id": session, "seq": seq, "replay_epoch": epoch, "payload": {}
            }}),
        );
    }

    fn answer(&mut self, conn: ConnId, request: &Value, result: Value) {
        self.frame(conn, json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
    }

    fn delivered(&self, session: &str) -> Vec<(u64, bool)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GatewayEvent::Event { frame, replayed } if frame.session_id.as_deref() == Some(session) => {
                    Some((frame.seq?, *replayed))
                }
                _ => None,
            })
            .collect()
    }

    fn statuses(&self) -> Vec<Status> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GatewayEvent::Status(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    fn gaps(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, GatewayEvent::ReplayGap { .. })).count()
    }
}

fn replay_answer(events: Vec<Value>, epoch: &str) -> Value {
    json!({"events": events, "replay_epoch": epoch, "snapshot_required": false, "truncated": false})
}

fn delta(session: &str, seq: u64, epoch: &str) -> Value {
    json!({"type": "message.delta", "session_id": session, "seq": seq, "replay_epoch": epoch, "payload": {}})
}

fn ready_deadline(h: &Harness, at: u64) -> TimerId {
    h.effects
        .iter()
        .find_map(|e| match e {
            Effect::TimerSet { timer, at: Millis(a) } if *a == at && timer.scope() == 0 => Some(*timer),
            _ => None,
        })
        .expect("a ready deadline")
}

// ---------------------------------------------------------------- connecting

#[test]
fn connects_through_discover_ticket_socket_and_ready() {
    let mut h = Harness::new();
    h.start();
    assert!(matches!(h.effects[..], [Effect::Discover { start: true, .. }]));
    h.connect();
    let open = h
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::WsOpen { subprotocols, secret_subprotocols, .. } => {
                Some((subprotocols.clone(), secret_subprotocols.clone()))
            }
            _ => None,
        })
        .expect("WsOpen");
    assert_eq!(open.0, ["hermes-gateway-v1"]);
    assert_eq!(open.1[0].0, "hermes-gateway-ticket.tk");
    assert!(h.effects.iter().any(|e| matches!(e, Effect::MintTicket { ticket, .. }
        if ticket.purpose == TicketPurpose::Interactive && ticket.scope == TicketScope::Host)));
    assert_eq!(h.statuses(), [Status::Discovering, Status::Minting, Status::Connecting, Status::Ready]);
}

#[test]
fn a_socket_that_never_says_ready_times_out_and_backs_off() {
    let mut h = Harness::new();
    h.start();
    h.open_socket();
    let timer = ready_deadline(&h, 15_000);
    h.now = 15_000;
    h.feed(Input::TimerFired { timer });
    assert!(h.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    assert!(matches!(h.gw.status(), Status::Reconnecting { last_error, .. } if last_error.contains("gateway.ready")));
}

#[test]
fn the_ready_deadline_is_cancelled_once_ready() {
    let mut h = Harness::new();
    h.start();
    h.open_socket();
    let timer = ready_deadline(&h, 15_000);
    let conn = h.conn();
    h.frame(conn, json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {}}}));
    assert!(h.effects.contains(&Effect::TimerCancel { timer }));
    // A stale fire of it changes nothing.
    h.now = 15_000;
    h.feed(Input::TimerFired { timer });
    assert_eq!(*h.gw.status(), Status::Ready);
}

#[test]
fn a_socket_refused_before_opening_backs_off() {
    let mut h = Harness::new();
    h.start();
    let (op, _) = h.discover_op();
    h.feed(Input::Discovered { op, url: "ws://x".into(), api_origin: "http://x".into(), instance_id: "i".into() });
    let op = h.mint_op();
    h.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
    let conn = h.conn();
    h.feed(Input::WsRefused { conn, status: 403 });
    assert!(matches!(h.gw.status(), Status::Reconnecting { attempt: 1, last_error, .. } if last_error.contains("403")));
}

#[test]
fn calls_fail_fast_when_not_ready_and_route_answers_when_ready() {
    let mut h = Harness::new();
    let (id, out) = h.gw.call(Millis(0), "session.list", json!({}), Timeout::Default);
    assert!(
        matches!(&out.events[..], [GatewayEvent::Failed { id: i, failure: CallFailure::NotReady, .. }] if *i == id)
    );
    assert!(out.effects.is_empty());

    let conn = h.connect();
    h.drain_effects();
    let (id, out) = h.gw.call(Millis(1), "session.list", json!({}), Timeout::Default);
    h.take(out);
    let req = h.sent_method("session.list").expect("sent");
    h.drain_events();
    h.answer(conn, &req, json!({"sessions": []}));
    assert!(matches!(&h.events[..], [GatewayEvent::Response { id: i, result: Ok(_), .. }] if *i == id));
}

#[test]
fn stale_inputs_from_an_old_discovery_or_ticket_are_ignored() {
    let mut h = Harness::new();
    h.start();
    h.feed(Input::Discovered {
        op: OpId(999),
        url: "ws://x".into(),
        api_origin: "http://x".into(),
        instance_id: "old".into(),
    });
    assert_eq!(*h.gw.status(), Status::Discovering);
    let (op, _) = h.discover_op();
    h.feed(Input::Discovered { op, url: "ws://x".into(), api_origin: "http://x".into(), instance_id: "i".into() });
    assert_eq!(*h.gw.status(), Status::Minting);
    // A ticket from an older mint, while minting.
    h.feed(Input::TicketMinted { op: OpId(998), ticket: Sensitive("old".into()) });
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::WsOpen { .. })));
    assert_eq!(*h.gw.status(), Status::Minting);
}

// ---------------------------------------------------------------- reconnecting

#[test]
fn a_dropped_socket_fails_calls_backs_off_and_reconnects() {
    let mut h = Harness::new();
    let conn = h.connect();
    let (id, out) = h.gw.call(Millis(0), "prompt.submit", json!({}), Timeout::Default);
    h.take(out);
    h.drain_events();
    h.feed(Input::WsClosed { conn, code: Some(1006), reason: "gone".into() });
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, GatewayEvent::Failed { id: i, failure: CallFailure::Disconnected, .. } if *i == id))
    );
    assert!(matches!(h.gw.status(), Status::Reconnecting { attempt: 1, retry_at: Millis(500), .. }));
    h.fire_backoff();
    assert!(h.effects.iter().any(|e| matches!(e, Effect::Discover { .. })));
    let conn2 = h.connect();
    assert_ne!(conn, conn2, "a reconnect uses a new connection id");
    assert_eq!(*h.gw.status(), Status::Ready);
}

#[test]
fn backoff_doubles_to_its_cap() {
    let mut h = Harness::new();
    h.start();
    let mut delays = Vec::new();
    for _ in 0..9 {
        let (op, _) = h.discover_op();
        h.drain_effects();
        h.feed(Input::DiscoverFailed { op, reason: "starting".into(), failure: DiscoverFailure::Retryable });
        let (_, at) = h.backoff_timer();
        delays.push(at.0 - h.now);
        h.fire_backoff();
    }
    assert_eq!(delays, [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
}

#[test]
fn a_gateway_that_drops_right_after_ready_does_not_reset_the_backoff() {
    let mut h = Harness::new();
    let mut conn = h.connect();
    let mut attempts = Vec::new();
    for _ in 0..4 {
        h.now += 100; // ready for only 100 ms
        h.feed(Input::WsClosed { conn, code: None, reason: "dropped".into() });
        let Status::Reconnecting { attempt, .. } = h.gw.status().clone() else { panic!() };
        attempts.push(attempt);
        h.fire_backoff();
        conn = h.connect();
    }
    assert_eq!(attempts, [1, 2, 3, 4], "the ladder keeps climbing");

    // Ready for longer than stable_open_ms: the next drop starts over.
    h.now += 6_000;
    h.feed(Input::WsClosed { conn, code: None, reason: "dropped".into() });
    assert!(matches!(h.gw.status(), Status::Reconnecting { attempt: 1, .. }));
}

#[test]
fn only_a_few_discoveries_a_minute_may_start_a_gateway() {
    let mut h = Harness::new();
    h.start();
    let mut starts = Vec::new();
    for _ in 0..6 {
        let (op, start) = h.discover_op();
        starts.push(start);
        h.drain_effects();
        h.feed(Input::DiscoverFailed { op, reason: "absent".into(), failure: DiscoverFailure::Retryable });
        h.fire_backoff();
    }
    assert_eq!(starts, [true, true, true, false, false, false]);
    // A minute later it may start one again.
    h.now += 60_000;
    let (op, _) = h.discover_op();
    h.drain_effects();
    h.feed(Input::DiscoverFailed { op, reason: "absent".into(), failure: DiscoverFailure::Retryable });
    h.fire_backoff();
    assert!(h.discover_op().1);
}

#[test]
fn a_permanent_discovery_failure_stops_retrying_and_start_tries_again() {
    let mut h = Harness::new();
    h.start();
    let (op, _) = h.discover_op();
    h.drain_effects();
    h.feed(Input::DiscoverFailed { op, reason: "no hermes CLI".into(), failure: DiscoverFailure::Permanent });
    assert_eq!(*h.gw.status(), Status::Failed { reason: "no hermes CLI".into() });
    assert!(h.effects.is_empty(), "no retry timer");
    let out = h.gw.start(Millis(1));
    assert!(matches!(&out.effects[..], [Effect::Discover { .. }]));
}

/// The poll timer armed for the current `WaitingForUpdate` status.
fn update_timer(h: &Harness) -> (TimerId, Millis) {
    assert!(matches!(h.gw.status(), Status::WaitingForUpdate { .. }), "{:?}", h.gw.status());
    h.effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::TimerSet { timer, at } if timer.scope() == 0 => Some((*timer, *at)),
            _ => None,
        })
        .expect("an update poll timer")
}

#[test]
fn an_update_in_progress_waits_and_polls_without_backing_off() {
    let mut h = Harness::new();
    h.start();
    for round in 0..5 {
        let (op, _) = h.discover_op();
        h.drain_effects();
        let reason = "An update is running (process 6080)".to_owned();
        h.feed(Input::DiscoverFailed { op, reason: reason.clone(), failure: DiscoverFailure::UpdateInProgress });
        assert_eq!(*h.gw.status(), Status::WaitingForUpdate { reason }, "round {round}");
        let (timer, at) = update_timer(&h);
        assert_eq!(at, Millis(h.now + 1_000), "polls every second, round {round}");
        h.now = at.0;
        h.drain_effects();
        h.feed(Input::TimerFired { timer });
    }
    // The status stayed on the wait the whole time: no Discovering between looks.
    let statuses = h.statuses();
    assert!(!statuses.iter().skip(2).any(|s| *s == Status::Discovering), "{statuses:?}");
    // The update finished: the next failure backs off from the first step, not the sixth.
    let (op, _) = h.discover_op();
    h.drain_effects();
    h.feed(Input::DiscoverFailed { op, reason: "starting".into(), failure: DiscoverFailure::Retryable });
    assert!(matches!(h.gw.status(), Status::Reconnecting { attempt: 1, .. }), "{:?}", h.gw.status());
    assert_eq!(h.backoff_timer().1, Millis(h.now + 500));
}

#[test]
fn waiting_for_an_update_does_not_use_up_the_start_budget() {
    let mut h = Harness::new();
    h.start();
    for _ in 0..10 {
        let (op, start) = h.discover_op();
        assert!(start, "every look may still start a gateway once the update ends");
        h.drain_effects();
        h.feed(Input::DiscoverFailed { op, reason: "update".into(), failure: DiscoverFailure::UpdateInProgress });
        let (timer, at) = update_timer(&h);
        h.now = at.0;
        h.drain_effects();
        h.feed(Input::TimerFired { timer });
    }
}

#[test]
fn start_and_stop_while_waiting_for_an_update() {
    let mut h = Harness::new();
    h.start();
    let (op, _) = h.discover_op();
    h.drain_effects();
    h.feed(Input::DiscoverFailed { op, reason: "update".into(), failure: DiscoverFailure::UpdateInProgress });
    let (timer, _) = update_timer(&h);
    h.drain_effects();
    h.start();
    assert!(h.effects.contains(&Effect::TimerCancel { timer }), "start looks again now");
    let (op, _) = h.discover_op();
    h.drain_effects();
    h.feed(Input::DiscoverFailed { op, reason: "update".into(), failure: DiscoverFailure::UpdateInProgress });
    let (timer, _) = update_timer(&h);
    let out = h.gw.stop(Millis(h.now));
    assert!(out.effects.contains(&Effect::TimerCancel { timer }));
    assert_eq!(*h.gw.status(), Status::Idle);
    // A poll that fires after the stop is ignored.
    let out = h.gw.handle(Millis(h.now + 1_000), Input::TimerFired { timer });
    assert!(out.effects.is_empty());
}

#[test]
fn a_host_that_cannot_mint_the_socket_ticket_fails_instead_of_looping() {
    let mut h = Harness::new();
    h.start();
    let (op, _) = h.discover_op();
    h.feed(Input::Discovered { op, url: "ws://x".into(), api_origin: "http://x".into(), instance_id: "i".into() });
    let op = h.mint_op();
    h.feed(Input::TicketFailed {
        op,
        reason: "unsupported_purpose: interactive".into(),
        failure: hermes_platform::TicketFailure::Refused,
    });
    assert!(matches!(h.gw.status(), Status::Failed { .. }));
}

#[test]
fn start_while_waiting_retries_now() {
    let mut h = Harness::new();
    let conn = h.connect();
    h.feed(Input::WsClosed { conn, code: None, reason: "x".into() });
    let (timer, _) = h.backoff_timer();
    h.drain_effects();
    h.start();
    assert!(h.effects.contains(&Effect::TimerCancel { timer }));
    assert!(h.effects.iter().any(|e| matches!(e, Effect::Discover { .. })));
}

#[test]
fn stop_closes_the_socket_and_fails_pending_calls_without_reconnecting() {
    let mut h = Harness::new();
    h.connect();
    let (id, out) = h.gw.call(Millis(0), "session.list", json!({}), Timeout::Default);
    h.take(out);
    let out = h.gw.stop(Millis(1));
    assert!(out.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    assert!(!out.effects.iter().any(|e| matches!(e, Effect::TimerSet { .. })), "no backoff after stop");
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e, GatewayEvent::Failed { id: i, failure: CallFailure::Disconnected, .. } if *i == id))
    );
    assert_eq!(*h.gw.status(), Status::Idle);
}

// ---------------------------------------------------------------- replay

#[test]
fn live_events_of_a_watched_session_are_delivered_once_in_seq_order() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.drain_events();
    for seq in [1, 2, 2, 3, 1] {
        h.event(conn, "s", seq, "e1");
    }
    assert_eq!(h.delivered("s"), [(1, false), (2, false), (3, false)]);
}

/// The heart of it: a reconnect replays what a session missed, parks live frames meanwhile,
/// delivers every seq once, and re-subscribes without re-sending the transcript.
#[test]
fn reconnect_replays_the_gap_and_releases_parked_frames_without_duplicates() {
    let mut h = Harness::new();
    h.gw.watch("s", Some("work"), None);
    let conn = h.connect();
    for seq in 1..=3 {
        h.event(conn, "s", seq, "e1");
    }
    h.drain_effects();
    let conn2 = h.reconnect(conn);

    let since = h.sent_method("session.events.since").expect("replay request");
    assert_eq!(since["params"], json!({"session_id": "s", "last_seen": 3, "replay_epoch": "e1", "profile": "work"}));

    // A live frame races the replay answer: parked, not delivered.
    h.event(conn2, "s", 7, "e1");
    assert_eq!(h.delivered("s").last(), Some(&(3, false)));

    h.answer(conn2, &since, replay_answer((4..=7).map(|s| delta("s", s, "e1")).collect(), "e1"));
    assert_eq!(h.delivered("s"), [(1, false), (2, false), (3, false), (4, true), (5, true), (6, true), (7, true)]);
    h.event(conn2, "s", 8, "e1");
    assert_eq!(h.delivered("s").last(), Some(&(8, false)));

    let resume = h.sent_method("session.resume").expect("re-subscribed");
    assert_eq!(resume["params"], json!({"session_id": "s", "profile": "work", "omit_messages": true}));
    assert_eq!(h.gaps(), 0);
}

#[test]
fn two_sessions_replay_independently() {
    let mut h = Harness::new();
    h.gw.watch("a", None, None);
    h.gw.watch("b", None, None);
    let conn = h.connect();
    h.event(conn, "a", 1, "ea");
    h.event(conn, "b", 10, "eb");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let sinces: Vec<Value> = h.sent().into_iter().filter(|f| f["method"] == "session.events.since").collect();
    assert_eq!(sinces.len(), 2);
    let a = sinces.iter().find(|f| f["params"]["session_id"] == "a").expect("a");
    let b = sinces.iter().find(|f| f["params"]["session_id"] == "b").expect("b");
    // b answers first; a's live frame stays parked until a's own answer.
    h.answer(conn2, b, replay_answer(vec![delta("b", 11, "eb")], "eb"));
    h.event(conn2, "a", 3, "ea");
    assert_eq!(h.delivered("a"), [(1, false)]);
    h.answer(conn2, a, replay_answer(vec![delta("a", 2, "ea")], "ea"));
    assert_eq!(h.delivered("a"), [(1, false), (2, true), (3, false)]);
    assert_eq!(h.delivered("b"), [(10, false), (11, true)]);
}

#[test]
fn a_replay_that_times_out_still_releases_and_resubscribes() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let deadline = h
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::TimerSet { timer, at } if timer.scope() == conn2.0 && at.0 == h.now + 15_000 => Some((*timer, *at)),
            _ => None,
        })
        .expect("the replay deadline");
    h.event(conn2, "s", 2, "e1");
    assert_eq!(h.delivered("s"), [(1, false)], "parked during the replay");
    h.now = deadline.1.0;
    h.drain_effects();
    h.feed(Input::TimerFired { timer: deadline.0 });
    assert_eq!(h.delivered("s"), [(1, false), (2, false)], "released after the timeout");
    assert!(h.sent_method("session.resume").is_some(), "still re-subscribed");
}

#[test]
fn a_replay_error_still_releases_and_resubscribes() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    // A live frame arrives while the replay is in flight: it is parked, not delivered yet.
    h.drain_events();
    h.event(conn2, "s", 3, "e1");
    assert!(h.delivered("s").is_empty(), "parked during the replay");
    h.frame(conn2, json!({"jsonrpc": "2.0", "id": since["id"], "error": {"code": 4001, "message": "busy"}}));
    // The replay failed: what lay between is unknown (a gap), the parked frame is released, and
    // the session is subscribed again.
    assert_eq!(h.delivered("s"), [(3, false)], "the parked frame is released once");
    assert!(h.gaps() >= 1, "the lost range is reported");
    assert!(h.sent_method("session.resume").is_some());
}

#[test]
fn snapshot_required_reports_a_gap_and_resubscribes_with_the_transcript() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    h.drain_events();
    h.answer(conn2, &since, json!({"snapshot_required": true, "events": []}));
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, GatewayEvent::ReplayGap { session_id, truncated: false } if session_id == "s"))
    );
    let resume = h.sent_method("session.resume").expect("resume");
    assert!(resume["params"].get("omit_messages").is_none(), "the caller needs the snapshot after a gap");
}

#[test]
fn a_truncated_replay_skips_to_the_head_and_reports_a_gap() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    h.drain_events();
    h.answer(conn2, &since, json!({"truncated": true, "latest_seq": 40, "events": [], "snapshot_required": false}));
    assert!(h.events.iter().any(|e| matches!(e, GatewayEvent::ReplayGap { truncated: true, .. })));
    h.event(conn2, "s", 40, "e1");
    h.event(conn2, "s", 41, "e1");
    assert_eq!(h.delivered("s"), [(41, false)]);
}

#[test]
fn a_new_replay_epoch_resets_the_cursor_with_a_gap() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 9, "e1");
    h.drain_events();
    h.event(conn, "s", 1, "e2");
    assert_eq!(h.gaps(), 1);
    assert_eq!(h.delivered("s"), [(1, false)], "seq 1 of the new epoch is delivered, not dropped as old");
    h.event(conn, "s", 2, "e2");
    assert_eq!(h.delivered("s"), [(1, false), (2, false)]);
}

#[test]
fn the_server_dropping_a_subscription_reports_a_gap_and_resubscribes() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 5, "e1");
    h.drain_effects();
    h.drain_events();
    h.frame(
        conn,
        json!({"jsonrpc": "2.0", "method": "event", "params": {
        "type": "session.replay_gap", "session_id": "s", "payload": {}}}),
    );
    assert_eq!(h.gaps(), 1);
    assert!(h.sent_method("session.resume").is_some());
}

// ---------------------------------------------------------------- resume answers

#[test]
fn a_watched_session_without_a_cursor_is_resumed_on_connect_and_adopts_its_cursor() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    let resume = h.sent_method("session.resume").expect("resume");
    h.drain_events();
    h.answer(conn, &resume, json!({"session_id": "s", "last_sequence": 12, "replay_epoch": "e1", "messages": []}));
    assert!(h.events.iter().any(|e| matches!(e, GatewayEvent::Resumed { session_id, .. } if session_id == "s")));
    assert_eq!(h.gaps(), 0, "a fresh subscription is no gap");
    h.event(conn, "s", 12, "e1");
    h.event(conn, "s", 13, "e1");
    assert_eq!(h.delivered("s"), [(13, false)]);
}

#[test]
fn a_resume_answer_with_a_new_epoch_resets_the_cursor_and_reports_a_gap() {
    let mut h = Harness::new();
    h.gw.watch("s", None, Some((500, "e1".into())));
    let conn = h.connect();
    let since = h.sent_method("session.events.since").expect("replay");
    h.frame(conn, json!({"jsonrpc": "2.0", "id": since["id"], "error": {"code": 4001, "message": "busy"}}));
    let resume = h.sent_method("session.resume").expect("resume");
    h.drain_events();
    h.answer(conn, &resume, json!({"session_id": "s", "last_sequence": 3, "replay_epoch": "e2"}));
    assert_eq!(h.gaps(), 1);
    for seq in 4..=6 {
        h.event(conn, "s", seq, "e2");
    }
    assert_eq!(h.delivered("s"), [(4, false), (5, false), (6, false)], "the new epoch's frames flow");
}

#[test]
fn a_resume_answer_ahead_of_the_cursor_reports_a_gap() {
    let mut h = Harness::new();
    h.gw.watch("s", None, Some((3, "e1".into())));
    let conn = h.connect();
    let since = h.sent_method("session.events.since").expect("replay");
    h.frame(conn, json!({"jsonrpc": "2.0", "id": since["id"], "error": {"code": 4001, "message": "busy"}}));
    let resume = h.sent_method("session.resume").expect("resume");
    h.drain_events();
    h.answer(conn, &resume, json!({"session_id": "s", "last_sequence": 10, "replay_epoch": "e1"}));
    assert_eq!(h.gaps(), 1, "seq 4..=10 will never come");
}

#[test]
fn a_resume_failure_is_reported_and_retried_on_the_next_reconnect() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    let resume = h.sent_method("session.resume").expect("resume");
    h.drain_events();
    h.frame(conn, json!({"jsonrpc": "2.0", "id": resume["id"], "error": {"code": 4001, "message": "busy"}}));
    assert!(h.events.iter().any(|e| matches!(e, GatewayEvent::ResumeFailed { session_id, .. } if session_id == "s")));
    h.drain_effects();
    h.reconnect(conn);
    assert!(h.sent_method("session.resume").is_some(), "still watched, resumed again");
}

#[test]
fn a_session_that_is_gone_is_reported_and_forgotten() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    h.drain_effects();
    h.drain_events();
    h.frame(
        conn2,
        json!({"jsonrpc": "2.0", "id": since["id"],
        "error": {"code": 4404, "message": "not_found", "data": {"reason": "not_found"}}}),
    );
    assert!(h.events.iter().any(|e| matches!(e, GatewayEvent::SessionGone { session_id } if session_id == "s")));
    assert!(h.sent_method("session.resume").is_none(), "a deleted session is not resumed");
    h.drain_effects();
    h.reconnect(conn2);
    assert!(h.sent_method("session.events.since").is_none(), "nor replayed next time");
}

// ---------------------------------------------------------------- watch edges

#[test]
fn unwatching_during_a_replay_ignores_its_answer() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    let out = h.gw.unwatch(Millis(h.now), "s");
    h.take(out);
    h.drain_effects();
    h.answer(conn2, &since, replay_answer(vec![delta("s", 2, "e1")], "e1"));
    assert!(h.sent_method("session.resume").is_none());
    h.drain_effects();
    h.reconnect(conn2);
    assert!(h.sent_method("session.events.since").is_none(), "no cursor came back");
}

#[test]
fn watch_never_moves_a_cursor_backwards_within_an_epoch() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 5, "e1");
    h.gw.watch("s", None, Some((2, "e1".into())));
    h.drain_effects();
    h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay");
    assert_eq!(since["params"]["last_seen"], 5);
}

#[test]
fn unwatched_sessions_pass_through_without_cursors() {
    let mut h = Harness::new();
    let conn = h.connect();
    h.event(conn, "other", 1, "e1");
    h.drain_effects();
    h.reconnect(conn);
    assert!(h.sent_method("session.events.since").is_none(), "nothing replayed for unwatched sessions");
    assert_eq!(h.delivered("other"), [(1, false)]);
}

#[test]
fn a_server_request_is_surfaced_answered_once_and_answered_again_after_a_reconnect() {
    let mut h = Harness::new();
    let conn = h.connect();
    let request = |id: &str| {
        json!({"jsonrpc": "2.0", "id": id, "method": "approval",
               "params": {"session_id": "s1", "command": "rm -rf x", "description": "dangerous"}})
    };
    h.frame(conn, request("req-1"));
    let surfaced: Vec<(String, String)> = h
        .drain_events()
        .into_iter()
        .filter_map(|e| match e {
            GatewayEvent::ServerRequest { id, method, .. } => Some((id, method)),
            _ => None,
        })
        .collect();
    assert_eq!(surfaced, [("req-1".to_owned(), "approval".to_owned())]);

    h.drain_effects();
    let (ok, out) = h.gw.respond("req-1", Ok(json!({"choice": "deny"})));
    h.take(out);
    assert!(ok);
    let answer = h.sent().pop().expect("the answer frame");
    assert_eq!((answer["id"].clone(), answer["result"]["choice"].clone()), (json!("req-1"), json!("deny")));
    let (again, out) = h.gw.respond("req-1", Ok(json!({"choice": "once"})));
    assert!(!again && out.effects.is_empty(), "a request is answered once");

    // A request still open when the socket drops is sent again by the server on the new one, and
    // is answered there; while disconnected nothing can be answered.
    h.frame(conn, request("req-2"));
    h.feed(Input::WsClosed { conn, code: None, reason: "blip".into() });
    let (ok, out) = h.gw.respond("req-2", Ok(json!({"choice": "deny"})));
    assert!(!ok && out.effects.is_empty(), "no answer without a socket");
    h.fire_backoff();
    let conn = h.connect();
    h.drain_events();
    h.frame(conn, request("req-2"));
    assert!(h.drain_events().iter().any(|e| matches!(e, GatewayEvent::ServerRequest { id, .. } if id == "req-2")));
    h.drain_effects();
    let (ok, out) = h.gw.respond("req-2", Ok(json!({"choice": "deny"})));
    h.take(out);
    assert!(ok && h.sent().iter().any(|f| f["id"] == "req-2"));
}

impl Harness {
    /// Discover, mint, dial, and have the gateway refuse the upgrade with `status`.
    fn refused(&mut self, status: u16) {
        let (op, _) = self.discover_op();
        self.feed(Input::Discovered {
            op,
            url: "ws://127.0.0.1:1/api/ws".into(),
            api_origin: "http://127.0.0.1:1".into(),
            instance_id: "i".into(),
        });
        let op = self.mint_op();
        self.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
        let conn = self.conn();
        self.feed(Input::WsRefused { conn, status });
    }
}

#[test]
fn a_gateway_that_keeps_refusing_the_upgrade_stops_retrying_and_says_why() {
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig {
        refusal_limit: 4,
        refusal_window_ms: 0,
        ..GatewayConfig::new(ChannelConfig::new(None))
    });
    h.start();
    for _ in 0..3 {
        h.refused(403);
        assert!(matches!(h.gw.status(), Status::Reconnecting { last_error, .. } if last_error.contains("HTTP 403")));
        h.fire_backoff();
    }
    // A network failure in between ends the streak: what counts is refusals in a row.
    let (op, _) = h.discover_op();
    h.feed(Input::Discovered {
        op,
        url: "ws://127.0.0.1:1/api/ws".into(),
        api_origin: "http://127.0.0.1:1".into(),
        instance_id: "i".into(),
    });
    let op = h.mint_op();
    h.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
    let conn = h.conn();
    h.feed(Input::WsFailed { conn, message: "connection reset".into() });
    h.fire_backoff();
    for _ in 0..3 {
        h.refused(403);
        assert!(matches!(h.gw.status(), Status::Reconnecting { .. }), "{:?}", h.gw.status());
        h.fire_backoff();
    }
    h.refused(403);
    assert!(
        matches!(h.gw.status(), Status::Failed { reason } if reason.contains("4 times") && reason.contains("HTTP 403")),
        "{:?}",
        h.gw.status()
    );
    // Nothing more is scheduled; `start` tries again from scratch.
    h.drain_effects();
    h.start();
    assert!(h.effects.iter().any(|e| matches!(e, Effect::Discover { .. })));
}

#[test]
fn a_gateway_refusing_while_it_restarts_is_waited_out_not_given_up_on() {
    // A restart's after-turn wait refuses new sockets (1013 before accepting: an HTTP 403 here)
    // for as long as the turn runs: many refusals in a few minutes are no reason to stop.
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig { refusal_limit: 3, ..GatewayConfig::new(ChannelConfig::new(None)) });
    h.start();
    for _ in 0..8 {
        h.refused(403);
        assert!(matches!(h.gw.status(), Status::Reconnecting { .. }), "{:?} at {} ms", h.gw.status(), h.now);
        h.fire_backoff();
    }
    assert!(h.now < 10 * 60_000, "still inside the window: {} ms", h.now);
    // The gateway comes back: the streak is over.
    let conn = h.open_socket();
    h.frame(conn, json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {}}}));
    assert_eq!(*h.gw.status(), Status::Ready);

    // Refusing past the window (30 s apart at the backoff's cap): now it stops.
    h.feed(Input::WsClosed { conn, code: None, reason: "blip".into() });
    h.fire_backoff();
    let mut stopped = false;
    for _ in 0..40 {
        h.refused(403);
        if matches!(h.gw.status(), Status::Failed { .. }) {
            stopped = true;
            break;
        }
        h.fire_backoff();
    }
    assert!(stopped, "it stops once the refusals outlast any restart");
    assert!(matches!(h.gw.status(), Status::Failed { reason } if reason.contains("minutes")));
}

#[test]
fn a_refusal_that_is_not_401_or_403_never_counts() {
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig { refusal_limit: 2, ..GatewayConfig::new(ChannelConfig::new(None)) });
    h.start();
    for _ in 0..5 {
        h.refused(503);
        assert!(matches!(h.gw.status(), Status::Reconnecting { .. }), "{:?}", h.gw.status());
        h.fire_backoff();
    }
}

#[test]
fn a_server_request_no_screen_answers_is_declined_at_once_like_electron() {
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig::desktop("1.0.0"));
    let conn = h.connect();
    h.drain_events();
    h.drain_effects();
    h.frame(conn, json!({"jsonrpc": "2.0", "id": "r-theme", "method": "theme.pick", "params": {}}));
    assert!(
        !h.drain_events().iter().any(|e| matches!(e, GatewayEvent::ServerRequest { .. })),
        "nothing for the UI to show"
    );
    let answer = h.sent().into_iter().find(|f| f["id"] == "r-theme").expect("answered at once");
    assert_eq!(answer["error"]["code"], -32601);
    assert_eq!(answer["error"]["message"], "no handler for server request: theme.pick");

    // What the UI answers still reaches it.
    for method in crate::DESKTOP_SERVER_REQUESTS {
        h.frame(conn, json!({"jsonrpc": "2.0", "id": format!("r-{method}"), "method": method, "params": {}}));
        assert!(
            h.drain_events().iter().any(|e| matches!(e, GatewayEvent::ServerRequest { method: m, .. } if m == method)),
            "{method}"
        );
    }
}

#[test]
fn debug_output_shows_the_shape_of_frames_and_events_never_their_text() {
    let mut h = Harness::new();
    let conn = h.connect();
    h.drain_events();
    h.drain_effects();
    let (_, out) = h.gw.call(Millis(0), "prompt.submit", json!({"text": "rahasia-prompt-123"}), Timeout::Default);
    h.take(out);
    let call = h.sent_method("prompt.submit").expect("sent");
    h.frame(conn, json!({"jsonrpc": "2.0", "id": call["id"], "result": {"echo": "rahasia-jawaban-456"}}));
    h.frame(
        conn,
        json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "message.delta", "session_id": "s1", "seq": 1,
            "payload": {"text": "rahasia-delta-789"}}}),
    );
    h.frame(
        conn,
        json!({"jsonrpc": "2.0", "id": "r1", "method": "approval", "params": {"command": "rahasia-perintah-000"}}),
    );
    let printed = format!("{:?} {:?}", h.effects, h.events);
    for secret in ["rahasia-prompt-123", "rahasia-jawaban-456", "rahasia-delta-789", "rahasia-perintah-000"] {
        assert!(!printed.contains(secret), "{secret} printed: {printed}");
    }
    assert!(printed.contains("message.delta") && printed.contains("prompt.submit"), "{printed}");
    assert!(printed.contains("Frame(<"), "{printed}");
}

#[test]
fn where_the_backend_counts_abstentions_an_unhandled_request_is_left_to_other_windows() {
    // Electron, attached to the same session, may show `theme.pick`: abstain (4404) instead of
    // refusing (-32601), which would settle it for everyone.
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig::desktop("1.0.0"));
    let conn = h.connect();
    for caps in h.sent().into_iter().filter(|f| f["method"] == "client.capabilities") {
        h.answer(conn, &caps, json!({"declines_not_shown": true}));
    }
    h.drain_effects();
    h.frame(conn, json!({"jsonrpc": "2.0", "id": "r-theme", "method": "theme.pick", "params": {}}));
    let answer = h.sent().into_iter().find(|f| f["id"] == "r-theme").expect("answered");
    assert_eq!(answer["error"]["code"], 4404, "{answer}");
}

#[test]
fn a_request_arriving_before_gateway_ready_is_answered_too() {
    let mut h = Harness::new();
    h.gw = Gateway::new(GatewayConfig::desktop("1.0.0"));
    h.start();
    let conn = h.open_socket();
    h.drain_effects();
    h.frame(conn, json!({"jsonrpc": "2.0", "id": "early", "method": "theme.pick", "params": {}}));
    assert!(!matches!(h.gw.status(), Status::Ready), "still connecting");
    assert!(h.sent().iter().any(|f| f["id"] == "early"), "declined while connecting");
}

#[test]
fn a_replay_that_times_out_reports_the_gap_and_releases_what_it_parked() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    h.event(conn, "s", 1, "e1");
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    h.sent_method("session.events.since").expect("replay");
    h.drain_events();
    h.event(conn2, "s", 5, "e1");
    // The replay's deadline passes (the gateway's default replay timeout is 15 s).
    let deadline = h
        .effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::TimerSet { timer, at } if timer.scope() == conn2.0 && at.0 >= h.now + 10_000 => Some((*timer, *at)),
            _ => None,
        })
        .expect("the replay's deadline");
    h.now = deadline.1.0;
    h.feed(Input::TimerFired { timer: deadline.0 });
    assert!(h.gaps() >= 1, "seq 2..4 are unknown: reported");
    assert_eq!(h.delivered("s"), [(5, false)]);
    assert!(h.sent_method("session.resume").is_some());
}

#[test]
fn debug_output_hides_an_errors_data_and_the_channels_own_events() {
    let mut h = Harness::new();
    let conn = h.connect();
    h.drain_events();
    let (_, out) = h.gw.call(Millis(0), "session.list", json!({}), Timeout::Default);
    h.take(out);
    let call = h.sent_method("session.list").expect("sent");
    h.frame(
        conn,
        json!({"jsonrpc": "2.0", "id": call["id"], "error": {"code": 4001, "message": "invalid_params",
            "data": {"text": "rahasia-data-111"}}}),
    );
    let printed = format!("{:?}", h.events);
    assert!(!printed.contains("rahasia-data-111"), "{printed}");
    assert!(printed.contains("invalid_params"), "the message stays: {printed}");

    // The channel's own events (what the gateway is built on) print shapes too.
    let mut channel = hermes_proto::Channel::new(ConnId(9), ChannelConfig::new(None));
    let _ = channel.handle(Millis(0), Input::WsOpened { conn: ConnId(9), protocol: Some("hermes-gateway-v1".into()) });
    let delta = json!({"jsonrpc": "2.0", "method": "event",
        "params": {"type": "message.delta", "payload": {"text": "rahasia-delta-222"}}});
    let out = channel.handle(Millis(1), Input::WsText { conn: ConnId(9), text: delta.to_string().into() });
    let printed = format!("{out:?}");
    assert!(!printed.contains("rahasia-delta-222") && printed.contains("message.delta"), "{printed}");
}

#[test]
fn a_restarted_numbering_re_subscribes_the_session_for_its_snapshot() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    let first = h.sent_method("session.resume").expect("subscribed on ready");
    h.answer(conn, &first, json!({"session_id": "s", "last_sequence": 6, "replay_epoch": "e1"}));
    h.event(conn, "s", 7, "e1");
    h.drain_effects();
    h.drain_events();
    // The backend restarted: the same session numbers from 1 under a new epoch.
    h.event(conn, "s", 1, "e2");
    assert!(h.gaps() >= 1, "the gap is reported");
    let resume = h.sent_method("session.resume").expect("a fresh subscription");
    assert!(resume["params"].get("omit_messages").is_none(), "with the transcript, to re-read");
    h.drain_effects();
    h.event(conn, "s", 2, "e2");
    assert!(h.sent_method("session.resume").is_none(), "once");
}

#[test]
fn a_restart_during_a_caught_up_re_subscription_still_asks_for_the_transcript() {
    let mut h = Harness::new();
    h.gw.watch("s", None, None);
    let conn = h.connect();
    let first = h.sent_method("session.resume").expect("subscribed on ready");
    h.answer(conn, &first, json!({"session_id": "s", "last_sequence": 3, "replay_epoch": "e1"}));
    h.drain_effects();
    let conn2 = h.reconnect(conn);
    let since = h.sent_method("session.events.since").expect("replay request");
    h.answer(conn2, &since, replay_answer(Vec::new(), "e1"));
    let caught_up = h.sent_method("session.resume").expect("re-subscribed");
    assert_eq!(caught_up["params"]["omit_messages"], json!(true));
    h.drain_effects();
    // Before that answers, the backend restarts: the caught-up snapshot will carry no transcript.
    h.event(conn2, "s", 1, "e2");
    let full = h.sent_method("session.resume").expect("a full re-subscription");
    assert!(full["params"].get("omit_messages").is_none());
}
