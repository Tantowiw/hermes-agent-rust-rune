//! Behaviour contract of [`crate::Gateway::request`]: one fresh ticket per attempt, never reused,
//! the Electron transport's retry rule, and `fetchJson`'s reading of responses.

use crate::{Gateway, GatewayConfig, GatewayEvent, Output, RestError, RestId, RestRequest};
use hermes_platform::{
    DiscoverFailure, Effect, HttpFailure, HttpMethod, HttpRequest, HttpResponse, Input, Millis, OpId, Sensitive,
    TicketFailure, TicketPurpose, TicketRequest, TicketScope, TimerId,
};
use hermes_proto::ChannelConfig;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const ORIGIN: &str = "http://127.0.0.1:41234";

struct H {
    gw: Gateway,
    now: u64,
    effects: Vec<Effect>,
    events: Vec<GatewayEvent>,
    minted: u32,
    /// Every ticket handed to the core.
    issued: Vec<String>,
}

impl H {
    /// A gateway that discovered `ORIGIN` (its socket is still being set up).
    fn discovered() -> H {
        let mut h = H {
            gw: Gateway::new(GatewayConfig::new(ChannelConfig::new(None))),
            now: 0,
            effects: vec![],
            events: vec![],
            minted: 0,
            issued: vec![],
        };
        let out = h.gw.start(Millis(0));
        h.take(out);
        let op = h.discover().0;
        h.feed(Input::Discovered {
            op,
            url: format!("{}/api/ws", ORIGIN.replace("http", "ws")),
            api_origin: ORIGIN.into(),
            instance_id: "i1".into(),
        });
        h.effects.clear();
        h
    }

    fn take(&mut self, out: Output) {
        self.effects.extend(out.effects);
        self.events.extend(out.events);
    }

    fn feed(&mut self, input: Input) {
        let out = self.gw.handle(Millis(self.now), input);
        self.take(out);
    }

    fn request(&mut self, request: RestRequest) -> RestId {
        let (id, out) = self.gw.request(Millis(self.now), request);
        self.take(out);
        id
    }

    fn discover(&self) -> (OpId, bool) {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::Discover { op, start } => Some((*op, *start)),
                _ => None,
            })
            .expect("a Discover effect")
    }

    /// The newest unanswered mint.
    fn mint(&mut self) -> (OpId, TicketRequest) {
        let found = self.effects.iter().rev().find_map(|e| match e {
            Effect::MintTicket { op, ticket } => Some((*op, ticket.clone())),
            _ => None,
        });
        self.effects.retain(|e| !matches!(e, Effect::MintTicket { .. }));
        found.expect("a MintTicket effect")
    }

    /// Answer the newest mint with a new ticket.
    fn mint_ok(&mut self) -> String {
        let (op, _) = self.mint();
        self.minted += 1;
        let ticket = format!("tk-{}", self.minted);
        self.issued.push(ticket.clone());
        self.feed(Input::TicketMinted { op, ticket: Sensitive(ticket.clone()) });
        ticket
    }

    /// The newest HTTP effect, taken.
    fn http(&mut self) -> (OpId, HttpRequest) {
        let found = self.effects.iter().rev().find_map(|e| match e {
            Effect::Http { op, request } => Some((*op, request.clone())),
            _ => None,
        });
        self.effects.retain(|e| !matches!(e, Effect::Http { .. }));
        found.expect("an Http effect")
    }

    fn timer(&mut self) -> (TimerId, Millis) {
        let found = self.effects.iter().rev().find_map(|e| match e {
            Effect::TimerSet { timer, at } => Some((*timer, *at)),
            _ => None,
        });
        self.effects.retain(|e| !matches!(e, Effect::TimerSet { .. }));
        found.expect("a TimerSet effect")
    }

    fn fire(&mut self, (timer, at): (TimerId, Millis)) {
        self.now = at.0;
        self.feed(Input::TimerFired { timer });
    }

    fn result(&self, id: RestId) -> Option<Result<Value, RestError>> {
        self.events.iter().find_map(|e| match e {
            GatewayEvent::Rest { id: i, result } if *i == id => Some(result.clone().map(|v| v.0)),
            _ => None,
        })
    }

    fn sent_tickets(&self) -> Vec<String> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Http { request, .. } => Some(ticket_of(request)),
                _ => None,
            })
            .collect()
    }

    fn has_effect(&self, f: impl Fn(&Effect) -> bool) -> bool {
        self.effects.iter().any(f)
    }
}

fn ticket_of(request: &HttpRequest) -> String {
    let found = request.secret_headers.iter().find(|(n, _)| n == "X-Hermes-Gateway-Ticket");
    found.map(|(_, v)| v.0.clone()).expect("the ticket header")
}

fn response(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
        body: body.as_bytes().to_vec(),
    }
}

fn fail(h: &mut H, failure: HttpFailure) {
    let (op, _) = h.http();
    h.feed(Input::HttpFailed { op, failure, message: format!("{failure:?}") });
}

#[test]
fn a_get_spends_one_fresh_ticket_on_one_request() {
    let mut h = H::discovered();
    let id = h.request(RestRequest::get("/api/profiles"));
    let (op, ticket) = h.mint();
    assert_eq!(ticket, TicketRequest { purpose: TicketPurpose::NativeHttp, scope: TicketScope::Launch });
    h.feed(Input::TicketMinted { op, ticket: Sensitive("tk-1".into()) });
    let (op, req) = h.http();
    assert_eq!(req.method, HttpMethod::Get);
    assert_eq!(req.url, format!("{ORIGIN}/api/profiles"));
    assert_eq!(ticket_of(&req), "tk-1");
    assert!(req.headers.iter().all(|(n, _)| !n.eq_ignore_ascii_case("origin")), "no Origin header");
    assert_eq!(req.timeout_ms, 30_000);
    h.feed(Input::HttpDone { op, response: response(200, &[], r#"{"profiles":[{"name":"default"}]}"#) });
    assert_eq!(h.result(id), Some(Ok(json!({"profiles": [{"name": "default"}]}))));
}

#[test]
fn every_retry_mints_a_new_ticket_and_no_ticket_is_sent_twice() {
    let mut h = H::discovered();
    let id = h.request(RestRequest::get("/api/config?profile=work"));
    let mut tickets = vec![];
    for delay in [Some(200), Some(400), None] {
        h.mint_ok();
        let (op, req) = h.http();
        tickets.push(ticket_of(&req));
        h.feed(Input::HttpFailed { op, failure: HttpFailure::Dropped, message: "reset".into() });
        match delay {
            Some(ms) => {
                let (timer, at) = h.timer();
                assert_eq!(at, Millis(h.now + ms));
                assert!(!h.has_effect(|e| matches!(e, Effect::MintTicket { .. })), "no mint before the delay");
                h.fire((timer, at));
            }
            None => assert!(!h.has_effect(|e| matches!(e, Effect::TimerSet { .. }))),
        }
    }
    assert_eq!(tickets, h.issued, "each attempt carries the ticket minted for it");
    assert_eq!(tickets.iter().collect::<BTreeSet<_>>().len(), 3, "three distinct tickets");
    assert!(matches!(h.result(id), Some(Err(RestError::Transport { failure: HttpFailure::Dropped, .. }))));
}

#[test]
fn a_late_or_repeated_mint_answer_is_never_spent() {
    let mut h = H::discovered();
    h.request(RestRequest::get("/api/status"));
    let (op, _) = h.mint();
    h.feed(Input::TicketMinted { op, ticket: Sensitive("first".into()) });
    h.feed(Input::TicketMinted { op, ticket: Sensitive("again".into()) });
    assert_eq!(h.sent_tickets(), ["first"]);
    // The attempt fails and is retried: a mint answer for the first attempt's op is still ignored.
    fail(&mut h, HttpFailure::Unreachable);
    let timer = h.timer();
    h.fire(timer);
    h.feed(Input::TicketMinted { op, ticket: Sensitive("stale".into()) });
    assert!(h.sent_tickets().is_empty());
    let t = h.mint_ok();
    assert_eq!(h.sent_tickets(), [t]);
}

#[test]
fn writes_are_retried_only_when_they_never_reached_the_server() {
    // Unreachable: provably not sent, so even a POST goes again (with a new ticket).
    let mut h = H::discovered();
    let id = h.request(RestRequest::new(HttpMethod::Post, "/api/cron/jobs").with_body(json!({"profile": "work"})));
    h.mint_ok();
    fail(&mut h, HttpFailure::Unreachable);
    let timer = h.timer();
    h.fire(timer);
    let t2 = h.mint_ok();
    let (op, req) = h.http();
    assert_eq!(ticket_of(&req), t2);
    assert_eq!(req.body.as_deref(), Some(br#"{"profile":"work"}"#.as_slice()));
    h.feed(Input::HttpDone { op, response: response(200, &[], r#"{"ok":true}"#) });
    assert_eq!(h.result(id), Some(Ok(json!({"ok": true}))));

    // Dropped after it may have gone out: never again for POST, PUT, PATCH, DELETE.
    for method in [HttpMethod::Post, HttpMethod::Put, HttpMethod::Patch, HttpMethod::Delete] {
        let mut h = H::discovered();
        let id = h.request(RestRequest::new(method, "/api/config"));
        h.mint_ok();
        fail(&mut h, HttpFailure::Dropped);
        assert!(!h.has_effect(|e| matches!(e, Effect::TimerSet { .. } | Effect::MintTicket { .. })), "{method}");
        assert!(matches!(h.result(id), Some(Err(RestError::Transport { failure: HttpFailure::Dropped, .. }))));
    }
}

#[test]
fn timeouts_and_tls_failures_are_never_retried() {
    for failure in [HttpFailure::TimedOut, HttpFailure::Other] {
        let mut h = H::discovered();
        let id = h.request(RestRequest::get("/api/status"));
        h.mint_ok();
        fail(&mut h, failure);
        assert!(!h.has_effect(|e| matches!(e, Effect::TimerSet { .. })));
        assert_eq!(h.result(id), Some(Err(RestError::Transport { failure, message: format!("{failure:?}") })));
    }
}

#[test]
fn responses_are_read_like_fetch_json() {
    let cases: Vec<(HttpResponse, Result<Value, RestError>)> = vec![
        (response(200, &[], ""), Ok(Value::Null)),
        (response(204, &[], ""), Ok(Value::Null)),
        (
            response(401, &[], r#"{"detail":"Unauthorized"}"#),
            Err(RestError::Status { status: 401, body: r#"{"detail":"Unauthorized"}"#.into() }),
        ),
        (
            response(403, &[], r#"{"detail":"profile_scope_mismatch"}"#),
            Err(RestError::Status { status: 403, body: r#"{"detail":"profile_scope_mismatch"}"#.into() }),
        ),
        (
            response(503, &[], "Restart required"),
            Err(RestError::Status { status: 503, body: "Restart required".into() }),
        ),
        (
            response(302, &[("location", " http://evil.example/login ")], ""),
            Err(RestError::Redirected { status: 302, location: Some("http://evil.example/login".into()) }),
        ),
        (response(307, &[], "{}"), Err(RestError::Redirected { status: 307, location: None })),
        (response(200, &[], "  <!DOCTYPE html><html></html>"), Err(RestError::Html { status: 200 })),
        (response(200, &[("content-type", "text/html; charset=utf-8")], "hi"), Err(RestError::Html { status: 200 })),
        (response(200, &[], "not json"), Err(RestError::InvalidJson { status: 200, snippet: "not json".into() })),
    ];
    for (resp, expected) in cases {
        let mut h = H::discovered();
        let id = h.request(RestRequest::get("/api/status"));
        h.mint_ok();
        let (op, _) = h.http();
        h.feed(Input::HttpDone { op, response: resp.clone() });
        assert_eq!(h.result(id), Some(expected), "{resp:?}");
        // No status is ever retried: a 401 may come from a route that already ran.
        assert!(!h.has_effect(|e| matches!(e, Effect::MintTicket { .. } | Effect::TimerSet { .. })));
    }
}

#[test]
fn a_failed_ticket_channel_is_rediscovered_once_without_starting_a_gateway() {
    let mut h = H::discovered();
    let id = h.request(RestRequest::new(HttpMethod::Delete, "/api/profiles/work"));
    let (op, ticket) = h.mint();
    assert_eq!(
        ticket,
        TicketRequest { purpose: TicketPurpose::NativeProfileRegistry, scope: TicketScope::Profile("work".into()) }
    );
    h.feed(Input::TicketFailed {
        op,
        reason: "ticket_unavailable: the gateway was replaced".into(),
        failure: TicketFailure::Unavailable,
    });
    let (op, start) = h.discover();
    assert!(!start, "a REST call never starts a gateway");
    // The gateway came back on another port: the retry goes there, with a ticket from it.
    h.feed(Input::Discovered {
        op,
        url: "ws://127.0.0.1:50000/api/ws".into(),
        api_origin: "http://127.0.0.1:50000".into(),
        instance_id: "i2".into(),
    });
    let t = h.mint_ok();
    let (op, req) = h.http();
    assert_eq!((req.url.as_str(), ticket_of(&req)), ("http://127.0.0.1:50000/api/profiles/work", t));
    h.feed(Input::HttpDone { op, response: response(200, &[], r#"{"ok":true}"#) });
    assert_eq!(h.result(id), Some(Ok(json!({"ok": true}))));

    // A second channel failure for the same call ends it.
    let id = h.request(RestRequest::get("/api/status"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed {
        op,
        reason: "io: tickets --serve closed".into(),
        failure: TicketFailure::Unavailable,
    });
    let (op, _) = h.discover();
    h.feed(Input::Discovered {
        op,
        url: "ws://x".into(),
        api_origin: "http://127.0.0.1:50000".into(),
        instance_id: "i2".into(),
    });
    let (op, _) = h.mint();
    h.effects.clear();
    h.feed(Input::TicketFailed { op, reason: "timeout: no reply".into(), failure: TicketFailure::Unavailable });
    assert!(!h.has_effect(|e| matches!(e, Effect::Discover { .. })));
    assert_eq!(h.result(id), Some(Err(RestError::Ticket("timeout: no reply".into()))));
}

#[test]
fn a_refusal_naming_the_request_is_final_and_a_failed_rediscovery_too() {
    let mut h = H::discovered();
    let id = h.request(RestRequest::get("/api/config?profile=ghost"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed {
        op,
        reason: "unknown_profile: no profile ghost".into(),
        failure: TicketFailure::Refused,
    });
    assert!(!h.has_effect(|e| matches!(e, Effect::Discover { .. })));
    assert_eq!(h.result(id), Some(Err(RestError::Ticket("unknown_profile: no profile ghost".into()))));

    let id = h.request(RestRequest::get("/api/status"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed {
        op,
        reason: "no ticket channel: discover the gateway first".into(),
        failure: TicketFailure::Unavailable,
    });
    let (op, _) = h.discover();
    h.feed(Input::DiscoverFailed { op, reason: "absent".into(), failure: DiscoverFailure::Retryable });
    assert!(matches!(h.result(id), Some(Err(RestError::Ticket(r))) if r.contains("absent")));
}

#[test]
fn nothing_is_minted_before_discovery_or_for_a_path_off_the_origin() {
    let mut gw = Gateway::new(GatewayConfig::new(ChannelConfig::new(None)));
    let (id, out) = gw.request(Millis(0), RestRequest::get("/api/status"));
    assert!(out.effects.is_empty());
    assert_eq!(out.events, [GatewayEvent::Rest { id, result: Err(RestError::NotReady) }]);

    let mut h = H::discovered();
    for path in ["api/status", "//evil.example/api", "/\\evil.example", "@evil", "http://evil.example/api", ""] {
        let id = h.request(RestRequest::get(path));
        assert!(matches!(h.result(id), Some(Err(RestError::InvalidRequest(_)))), "{path:?}");
    }
    let id = h.request(RestRequest::get("/api/config?profile=../../etc"));
    assert!(matches!(h.result(id), Some(Err(RestError::InvalidRequest(_)))));
    assert!(!h.has_effect(|e| matches!(e, Effect::MintTicket { .. })));
}

#[test]
fn stopping_ends_every_call_not_on_the_wire_and_sends_no_more() {
    let mut h = H::discovered();
    // One call on the wire, one minting, one waiting to retry, one rediscovering.
    let sending = h.request(RestRequest::get("/api/status"));
    h.mint_ok();
    let (sending_op, _) = h.http();
    let minting = h.request(RestRequest::get("/api/config"));
    let (mint_op, _) = h.mint();
    let waiting = h.request(RestRequest::get("/api/skills"));
    h.mint_ok();
    let (wait_op, _) = h.http();
    h.feed(Input::HttpFailed { op: wait_op, failure: HttpFailure::Unreachable, message: "refused".into() });
    let timer = h.timer();
    let rediscovering = h.request(RestRequest::get("/api/tools/toolsets"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed { op, reason: "ticket_unavailable".into(), failure: TicketFailure::Unavailable });
    let (rest_discovery, _) = h.discover();

    let out = h.gw.stop(Millis(h.now));
    h.take(out);
    for id in [minting, waiting, rediscovering] {
        assert_eq!(h.result(id), Some(Err(RestError::NotReady)), "{id:?}");
    }
    assert_eq!(h.result(sending), None, "a call on the wire reports its own outcome");
    assert_eq!(h.gw.api_origin(), None);

    // Late answers revive nothing: no ticket is spent, no origin comes back.
    h.effects.clear();
    h.feed(Input::TicketMinted { op: mint_op, ticket: Sensitive("late".into()) });
    h.fire(timer);
    let url = "ws://127.0.0.1:1/api/ws".into();
    h.feed(Input::Discovered { op: rest_discovery, url, api_origin: ORIGIN.into(), instance_id: "i".into() });
    assert!(h.effects.is_empty(), "{:?}", h.effects);
    assert_eq!(h.gw.api_origin(), None);
    let (id, out) = h.gw.request(Millis(0), RestRequest::get("/api/status"));
    assert_eq!(out.events, [GatewayEvent::Rest { id, result: Err(RestError::NotReady) }]);

    // The call on the wire still ends, and is not retried.
    h.feed(Input::HttpFailed { op: sending_op, failure: HttpFailure::Unreachable, message: "refused".into() });
    let timer = h.timer();
    h.fire(timer);
    assert!(!h.has_effect(|e| matches!(e, Effect::MintTicket { .. } | Effect::Http { .. })));
    assert_eq!(h.result(sending), Some(Err(RestError::NotReady)));
}

#[test]
fn rest_and_the_socket_share_one_id_space() {
    let mut gw = Gateway::new(GatewayConfig::new(ChannelConfig::new(None)));
    let mut out = gw.start(Millis(0));
    let Some(Effect::Discover { op, .. }) = out.effects.pop() else { panic!("no discovery") };
    let api_origin = ORIGIN.to_owned();
    let mut out = gw
        .handle(Millis(0), Input::Discovered { op, url: "ws://x/api/ws".into(), api_origin, instance_id: "i".into() });
    let Some(Effect::MintTicket { op: socket_op, .. }) = out.effects.pop() else { panic!("no socket mint") };
    let (_, mut out2) = gw.request(Millis(0), RestRequest::get("/api/status"));
    let Some(Effect::MintTicket { op: rest_op, .. }) = out2.effects.pop() else { panic!("no REST mint") };
    assert_ne!(rest_op, socket_op);
    // Each answer feeds only its owner.
    out = gw.handle(Millis(0), Input::TicketMinted { op: socket_op, ticket: Sensitive("socket".into()) });
    assert!(matches!(out.effects.as_slice(), [Effect::WsOpen { .. }, Effect::TimerSet { .. }]), "{out:?}");
    out = gw.handle(Millis(0), Input::TicketMinted { op: rest_op, ticket: Sensitive("rest".into()) });
    match out.effects.as_slice() {
        [Effect::Http { request, .. }] => assert_eq!(ticket_of(request), "rest"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn tickets_never_reach_debug_output() {
    let mut h = H::discovered();
    h.request(RestRequest::get("/api/status").with_body(json!({"secret": "sk-body"})));
    h.mint_ok();
    let text = format!("{:?} {:?}", h.effects, h.events);
    assert!(!text.contains("tk-1") && !text.contains("sk-body"), "{text}");
}

/// A harness whose connection is discovering again (its socket ticket failed, the backoff fired),
/// with REST still pointed at the origin discovered before. Returns the connection's discovery.
fn rediscovering_connection() -> (H, OpId) {
    let mut h = H::discovered();
    let out = h.gw.start(Millis(0));
    h.take(out);
    // `discovered()` cleared the socket's mint: ids are allocated in order, and it is the second
    // (after the first discovery).
    let socket_mint = OpId(2);
    h.feed(Input::TicketFailed { op: socket_mint, reason: "io".into(), failure: TicketFailure::Unavailable });
    let timer = h.timer();
    h.fire(timer);
    let (op, start) = h.discover();
    assert!(start, "the connection's own discovery");
    h.effects.clear();
    (h, op)
}

#[test]
fn calls_needing_a_discovery_share_one() {
    let mut h = H::discovered();
    let ids: Vec<RestId> = (0..3).map(|i| h.request(RestRequest::get(&format!("/api/status?n={i}")))).collect();
    let mints: Vec<OpId> = h
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::MintTicket { op, .. } => Some(*op),
            _ => None,
        })
        .collect();
    h.effects.clear();
    for op in mints {
        h.feed(Input::TicketFailed { op, reason: "ticket_unavailable".into(), failure: TicketFailure::Unavailable });
    }
    let discoveries = h.effects.iter().filter(|e| matches!(e, Effect::Discover { .. })).count();
    assert_eq!(discoveries, 1, "{:?}", h.effects);
    let (op, _) = h.discover();
    h.effects.clear();
    h.feed(Input::Discovered { op, url: "ws://x".into(), api_origin: ORIGIN.into(), instance_id: "i1".into() });
    let remints = h.effects.iter().filter(|e| matches!(e, Effect::MintTicket { .. })).count();
    assert_eq!(remints, 3);
    // REST's own discovery is not the connection's: it neither mints a socket ticket nor moves
    // the connection's status.
    assert!(!h.has_effect(
        |e| matches!(e, Effect::MintTicket { ticket, .. } if ticket.purpose == TicketPurpose::Interactive)
    ));
    assert!(ids.iter().all(|id| h.result(*id).is_none()));
}

#[test]
fn a_call_joins_the_connections_discovery_in_flight() {
    let (mut h, connection) = rediscovering_connection();
    let id = h.request(RestRequest::get("/api/status"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed { op, reason: "ticket_unavailable".into(), failure: TicketFailure::Unavailable });
    assert!(!h.has_effect(|e| matches!(e, Effect::Discover { .. })), "no second discovery");
    // The connection's answer serves both: the socket mints, and so does the call, for the new origin.
    let new = "http://127.0.0.1:50001";
    h.feed(Input::Discovered {
        op: connection,
        url: "ws://x".into(),
        api_origin: new.into(),
        instance_id: "i2".into(),
    });
    let interactive = h
        .effects
        .iter()
        .any(|e| matches!(e, Effect::MintTicket { ticket, .. } if ticket.purpose == TicketPurpose::Interactive));
    assert!(interactive, "the connection carried on");
    let (rest_mint, ticket) = h
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::MintTicket { op, ticket } if ticket.purpose == TicketPurpose::NativeHttp => {
                Some((*op, ticket.clone()))
            }
            _ => None,
        })
        .expect("the call minted again");
    assert_eq!(ticket.scope, TicketScope::Launch);
    h.effects.clear();
    h.feed(Input::TicketMinted { op: rest_mint, ticket: Sensitive("t2".into()) });
    let (_, req) = h.http();
    assert_eq!(req.url, format!("{new}/api/status"));
    let _ = id;

    // Its failure ends the calls that joined it.
    let (mut h, connection) = rediscovering_connection();
    let id = h.request(RestRequest::get("/api/status"));
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed { op, reason: "ticket_unavailable".into(), failure: TicketFailure::Unavailable });
    h.feed(Input::DiscoverFailed { op: connection, reason: "absent".into(), failure: DiscoverFailure::Retryable });
    assert!(matches!(h.result(id), Some(Err(RestError::Ticket(r))) if r.contains("absent")));
    assert!(h.has_effect(|e| matches!(e, Effect::TimerSet { .. })), "the connection backs off as before");
}

#[test]
fn a_ticket_asked_for_on_a_gateway_that_moved_is_dropped_unspent() {
    let (mut h, connection) = rediscovering_connection();
    let id = h.request(RestRequest::get("/api/status"));
    let (old_mint, _) = h.mint();
    let new = "http://127.0.0.1:50002";
    h.feed(Input::Discovered {
        op: connection,
        url: "ws://x".into(),
        api_origin: new.into(),
        instance_id: "i2".into(),
    });
    h.effects
        .retain(|e| !matches!(e, Effect::MintTicket { ticket, .. } if ticket.purpose == TicketPurpose::Interactive));
    h.feed(Input::TicketMinted { op: old_mint, ticket: Sensitive("old-instance".into()) });
    assert!(h.sent_tickets().is_empty(), "the old instance's ticket never leaves");
    let t = h.mint_ok();
    let (op, req) = h.http();
    assert_eq!((req.url.clone(), ticket_of(&req)), (format!("{new}/api/status"), t));
    h.feed(Input::HttpDone { op, response: response(200, &[], "{}") });
    assert_eq!(h.result(id), Some(Ok(json!({}))));
}

#[test]
fn a_profile_not_served_yet_is_asked_for_again_without_discovering() {
    let mut h = H::discovered();
    let id = h.request(RestRequest::get("/api/config?profile=fresh"));
    for delay in [200, 400] {
        let (op, _) = h.mint();
        h.feed(Input::TicketFailed {
            op,
            reason: "profile_not_served".into(),
            failure: TicketFailure::ProfileNotServed,
        });
        assert!(!h.has_effect(|e| matches!(e, Effect::Discover { .. })));
        let (timer, at) = h.timer();
        assert_eq!(at, Millis(h.now + delay));
        h.fire((timer, at));
    }
    let (op, _) = h.mint();
    h.feed(Input::TicketFailed { op, reason: "profile_not_served".into(), failure: TicketFailure::ProfileNotServed });
    assert_eq!(h.result(id), Some(Err(RestError::Ticket("profile_not_served".into()))));
}

#[test]
fn response_bodies_and_headers_never_reach_debug_output() {
    let cases = [
        response(200, &[("set-cookie", "s=c00kie")], r#"{"OPENAI_API_KEY":"sk-l3ak"}"#),
        response(422, &[], r#"{"detail":[{"input":"sk-l3ak"}]}"#),
        response(200, &[], "sk-l3ak not json"),
        response(302, &[("location", "http://x/cb?code=sk-l3ak")], ""),
    ];
    for resp in cases {
        let mut h = H::discovered();
        h.request(RestRequest::get("/api/env"));
        h.mint_ok();
        let (op, _) = h.http();
        h.feed(Input::HttpDone { op, response: resp.clone() });
        let text = format!("{:?} {resp:?}", h.events);
        assert!(!text.contains("l3ak") && !text.contains("c00kie"), "{text}");
    }
}

#[test]
fn a_zero_timeout_means_the_default() {
    let mut h = H::discovered();
    h.request(RestRequest { timeout_ms: Some(0), ..RestRequest::get("/api/status") });
    h.mint_ok();
    assert_eq!(h.http().1.timeout_ms, 30_000);
}

#[test]
fn a_status_error_shows_the_servers_message_never_the_body() {
    let echo = RestError::Status {
        status: 400,
        body: r#"{"detail":"bad request","echo":{"refresh_token":"rt-s3cret"}}"#.into(),
    };
    assert_eq!(echo.to_string(), "400: bad request");
    let raw = RestError::Status { status: 502, body: "upstream said rt-s3cret".into() };
    assert_eq!(raw.to_string(), "HTTP 502");
    let nested = RestError::Status { status: 403, body: r#"{"error":{"message":"forbidden"}}"#.into() };
    assert_eq!(nested.to_string(), "403: forbidden");
}
