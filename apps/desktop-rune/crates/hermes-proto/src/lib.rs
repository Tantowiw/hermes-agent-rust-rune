//! Sans-IO JSON-RPC 2.0 channel for the Hermes gateway's `/api/ws` socket.
//!
//! Behaviour follows the shared TypeScript client (`apps/shared/src/json-rpc-channel.ts`), which
//! Desktop, the Webapp and the TUI all use:
//!
//! - requests get numeric ids and a deadline (120 s by default);
//! - responses settle their request; unknown ids are ignored;
//! - `{"method":"event"}` notifications are delivered as events;
//! - frames with a string id and a method are server→client requests;
//! - on `gateway.ready` the client advertises `client.capabilities {server_requests:true}` and then,
//!   once per connection, its identity in a second `client.capabilities` call;
//! - when `gateway.ready.heartbeat` is set, a `gateway.ping` goes out every 15 s, and the socket
//!   is declared dead after 45 s without liveness, with one grace probe after a local stall.
//!
//! The channel never touches a socket or a clock: it consumes [`Input`]s with the current
//! [`Millis`] and returns [`Effect`]s plus [`Event`]s for the layer above.

mod frame;

pub use frame::{Incoming, RpcError, classify};

use hermes_platform::{ConnId, Effect, Input, Millis, TimerId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

/// Tunables, defaulting to the shared TypeScript client's values.
#[derive(Clone, Debug)]
pub struct ChannelConfig {
    pub request_timeout_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub heartbeat_deadline_ms: u64,
    /// `true`: every inbound frame counts as liveness (Desktop's and the Webapp's contract).
    /// `false`: only responses and pongs do (the TUI's stricter contract).
    pub any_inbound_is_liveness: bool,
    /// Sent once per connection as `client.capabilities {client: ...}`.
    pub client_name: String,
    pub client_version: String,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        ChannelConfig {
            request_timeout_ms: 120_000,
            heartbeat_interval_ms: 15_000,
            heartbeat_deadline_ms: 45_000,
            any_inbound_is_liveness: true,
            client_name: "hermes-desktop-rune".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// Outstanding pings kept for pong matching; older ids are forgotten (TS `MAX_OUTSTANDING_PINGS`).
const MAX_OUTSTANDING_PINGS: usize = 8;

/// The heartbeat timer. Request deadlines use ids from `REQUEST_TIMER_BASE` up.
const HEARTBEAT_TIMER: TimerId = TimerId(1);
const REQUEST_TIMER_BASE: u32 = 1_000;

/// What the channel reports to the layer above.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A request this channel sent was answered.
    Response { id: u64, method: String, result: Result<Value, RpcError> },
    /// A request got no answer: its deadline passed, or the socket went away first.
    TimedOut { id: u64, method: String },
    /// A gateway event (`params` of a `{"method":"event"}` frame).
    GatewayEvent(Value),
    /// The server asks the client something (approval, clarify, sudo, ...). Answer with
    /// [`Channel::respond`] using the same string id.
    ServerRequest { id: String, method: String, params: Value },
    /// The socket is gone (closed, failed, or failed its heartbeat). Pending requests were
    /// reported as [`Event::TimedOut`] just before this.
    Disconnected { reason: String },
}

/// Effects to execute plus events to deliver, in order.
#[derive(Debug, Default, PartialEq)]
pub struct Output {
    pub effects: Vec<Effect>,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug)]
struct Pending {
    method: String,
    timer: TimerId,
}

#[derive(Debug)]
struct Heartbeat {
    sequence: u64,
    /// Oldest first.
    outstanding: VecDeque<String>,
    last_ping_at: Option<Millis>,
    last_tick_at: Millis,
    previous_tick_late: bool,
    grace_probe_sent: bool,
}

/// One JSON-RPC connection's state.
#[derive(Debug)]
pub struct Channel {
    config: ChannelConfig,
    conn: ConnId,
    open: bool,
    next_id: u64,
    pending: BTreeMap<u64, Pending>,
    announced_identity: bool,
    heartbeat: Option<Heartbeat>,
    last_liveness: Millis,
}

impl Channel {
    /// A channel for a socket the caller is opening as `conn`. Inputs for other connections are
    /// ignored.
    pub fn new(conn: ConnId, config: ChannelConfig) -> Channel {
        Channel {
            config,
            conn,
            open: false,
            next_id: 1,
            pending: BTreeMap::new(),
            announced_identity: false,
            heartbeat: None,
            last_liveness: Millis(0),
        }
    }

    pub fn conn(&self) -> ConnId {
        self.conn
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Requests sent and not yet answered.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Send a request; returns its id. Its answer arrives as [`Event::Response`] or
    /// [`Event::TimedOut`].
    pub fn request(&mut self, now: Millis, method: &str, params: Value, out: &mut Output) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let timer = TimerId(REQUEST_TIMER_BASE.saturating_add(u32::try_from(id).unwrap_or(u32::MAX)));
        self.pending.insert(id, Pending { method: method.to_owned(), timer });
        out.effects.push(self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})));
        out.effects.push(Effect::TimerSet { timer, at: now.add(self.config.request_timeout_ms) });
        id
    }

    /// Answer a server→client request.
    pub fn respond(&mut self, id: &str, result: Result<Value, RpcError>, out: &mut Output) {
        let frame = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e.to_value()}),
        };
        out.effects.push(self.send(frame));
    }

    /// Feed one driver input.
    pub fn handle(&mut self, now: Millis, input: Input) -> Output {
        let mut out = Output::default();
        match input {
            Input::WsOpened { conn, .. } if conn == self.conn => {
                self.open = true;
                self.last_liveness = now;
            }
            Input::WsText { conn, text } if conn == self.conn => self.on_text(now, &text, &mut out),
            Input::WsClosed { conn, code, reason } if conn == self.conn => {
                let reason = match code {
                    Some(code) => format!("closed {code}: {reason}"),
                    None => format!("dropped: {reason}"),
                };
                self.drop_connection(reason, false, &mut out);
            }
            Input::WsFailed { conn, message } if conn == self.conn => {
                self.drop_connection(format!("failed: {message}"), false, &mut out);
            }
            Input::TimerFired { timer } => self.on_timer(now, timer, &mut out),
            _ => {}
        }
        out
    }

    fn send(&self, frame: Value) -> Effect {
        Effect::WsSendText { conn: self.conn, text: frame.to_string() }
    }

    fn on_text(&mut self, now: Millis, text: &str, out: &mut Output) {
        let Some(incoming) = classify(text) else { return };
        if self.config.any_inbound_is_liveness {
            self.last_liveness = now;
        }
        match incoming {
            Incoming::ServerRequest { id, method, params } => {
                out.events.push(Event::ServerRequest { id, method, params });
            }
            Incoming::Response { id, result } => self.on_response(now, &id, result, out),
            Incoming::Event(params) => {
                if params.get("type").and_then(Value::as_str) == Some("gateway.ready") {
                    self.on_ready(now, &params, out);
                }
                out.events.push(Event::GatewayEvent(params));
            }
            Incoming::UncorrelatedError(_) | Incoming::Other => {}
        }
    }

    fn on_response(&mut self, now: Millis, id: &Value, result: Result<Value, RpcError>, out: &mut Output) {
        if let Some(ping) = id.as_str()
            && let Some(hb) = self.heartbeat.as_mut()
            && let Some(at) = hb.outstanding.iter().position(|p| p == ping)
        {
            hb.outstanding.remove(at);
            self.last_liveness = now;
            return;
        }
        let Some(id) = id.as_u64() else { return };
        let Some(pending) = self.pending.remove(&id) else { return };
        self.last_liveness = now;
        out.effects.push(Effect::TimerCancel { timer: pending.timer });
        out.events.push(Event::Response { id, method: pending.method, result });
    }

    fn on_ready(&mut self, now: Millis, params: &Value, out: &mut Output) {
        self.request(now, "client.capabilities", json!({"server_requests": true}), out);
        if !self.announced_identity {
            self.announced_identity = true;
            let client = json!({"name": self.config.client_name, "version": self.config.client_version});
            self.request(now, "client.capabilities", json!({"client": client}), out);
        }
        let heartbeat = params.get("payload").and_then(|p| p.get("heartbeat")).and_then(Value::as_bool);
        if heartbeat == Some(true) && self.heartbeat.is_none() {
            self.start_heartbeat(now, out);
        }
    }

    fn start_heartbeat(&mut self, now: Millis, out: &mut Output) {
        if self.config.heartbeat_interval_ms == 0 || self.config.heartbeat_deadline_ms == 0 {
            return;
        }
        self.last_liveness = now;
        self.heartbeat = Some(Heartbeat {
            sequence: 0,
            outstanding: VecDeque::new(),
            last_ping_at: None,
            last_tick_at: now,
            previous_tick_late: false,
            grace_probe_sent: false,
        });
        out.effects.push(Effect::TimerSet { timer: HEARTBEAT_TIMER, at: now.add(self.config.heartbeat_interval_ms) });
    }

    fn on_timer(&mut self, now: Millis, timer: TimerId, out: &mut Output) {
        if timer == HEARTBEAT_TIMER {
            self.heartbeat_tick(now, out);
            return;
        }
        let expired = self.pending.iter().find(|(_, p)| p.timer == timer).map(|(id, _)| *id);
        if let Some(id) = expired
            && let Some(p) = self.pending.remove(&id)
        {
            out.events.push(Event::TimedOut { id, method: p.method });
        }
    }

    /// One heartbeat tick, mirroring `startHeartbeat` in the TS client.
    fn heartbeat_tick(&mut self, now: Millis, out: &mut Output) {
        let interval = self.config.heartbeat_interval_ms;
        let deadline = self.config.heartbeat_deadline_ms;
        let last_liveness = self.last_liveness;
        let Some(hb) = self.heartbeat.as_mut() else { return };

        // A tick 1.5 intervals late ran behind a local stall (sleep, frozen process): the gap
        // says nothing about the peer, so it earns one grace probe instead of a drop.
        let late = now.since(hb.last_tick_at) * 2 >= interval * 3;
        let stalled = late && !hb.previous_tick_late;
        hb.last_tick_at = now;
        hb.previous_tick_late = late;

        let unanswered = hb.last_ping_at.is_some_and(|at| at > last_liveness);
        if !unanswered {
            hb.grace_probe_sent = false;
        }
        if unanswered && now.since(last_liveness) >= deadline {
            if !stalled || hb.grace_probe_sent {
                self.drop_connection("heartbeat acknowledgement timed out".to_owned(), true, out);
                return;
            }
            hb.grace_probe_sent = true;
        }

        hb.sequence += 1;
        let id = format!("heartbeat-{}", hb.sequence);
        hb.outstanding.push_back(id.clone());
        while hb.outstanding.len() > MAX_OUTSTANDING_PINGS {
            hb.outstanding.pop_front();
        }
        hb.last_ping_at = Some(now);
        out.effects.push(self.send(json!({"jsonrpc": "2.0", "id": id, "method": "gateway.ping", "params": {}})));
        out.effects.push(Effect::TimerSet { timer: HEARTBEAT_TIMER, at: now.add(interval) });
    }

    /// Tear the connection down. `close_socket`: we decided (heartbeat), so ask the driver to
    /// close it; when the driver reported the loss, the socket is already gone.
    fn drop_connection(&mut self, reason: String, close_socket: bool, out: &mut Output) {
        if !self.open && self.pending.is_empty() && self.heartbeat.is_none() {
            return;
        }
        self.open = false;
        if self.heartbeat.take().is_some() {
            out.effects.push(Effect::TimerCancel { timer: HEARTBEAT_TIMER });
        }
        for (id, p) in std::mem::take(&mut self.pending) {
            out.effects.push(Effect::TimerCancel { timer: p.timer });
            out.events.push(Event::TimedOut { id, method: p.method });
        }
        if close_socket {
            out.effects.push(Effect::WsClose { conn: self.conn, code: 4000, reason: reason.clone() });
        }
        out.events.push(Event::Disconnected { reason });
    }
}

#[cfg(test)]
mod tests;
