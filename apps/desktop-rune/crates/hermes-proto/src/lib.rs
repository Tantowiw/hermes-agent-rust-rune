//! Sans-IO JSON-RPC 2.0 channel for the Hermes gateway's `/api/ws` socket.
//!
//! Behaviour follows the shared TypeScript client (`apps/shared/src/json-rpc-channel.ts`), which
//! Desktop, the Webapp and the TUI all use:
//!
//! - requests get numeric ids and a per-call deadline; a request can be cancelled;
//! - responses settle their request; unknown ids are ignored;
//! - `{"method":"event"}` notifications are delivered as events;
//! - frames with a string id and a method other than `event` are server→client requests,
//!   answered at most once (first answer wins);
//! - `open_requests` in a response (from `session.resume`, `session.events.since`, ...) are
//!   re-delivered as replayed server requests before the response itself;
//! - on every `gateway.ready` the channel advertises `client.capabilities {server_requests:true}`
//!   (and reads the backend's capability flags from the answer), announces the client identity
//!   once per connection, and (re)starts the heartbeat when `payload.heartbeat` is set: a
//!   `gateway.ping` every 15 s, the socket declared dead after 45 s without liveness, with one
//!   grace probe after a local stall;
//! - a request's deadline that falls due right after such a stall (the machine slept while the
//!   request waited) gets one more heartbeat deadline, in which the heartbeat settles whether the
//!   socket survived; a request sent after the wake keeps its own deadline;
//! - an upgrade the gateway refused reaches the layer above with its HTTP status
//!   ([`Event::Disconnected`]`.refused`). `Debug` of events shows JSON shapes only.
//!
//! One [`Channel`] serves one socket ([`ConnId`]) from opening to close. A reconnect is a new
//! socket and a new channel. The channel never touches a socket or a clock: it consumes
//! [`Input`]s with the current [`Millis`] and returns [`Effect`]s plus [`Event`]s.

mod frame;

pub use frame::{Incoming, JsonShape, RpcError, classify};

use hermes_platform::{ConnId, Effect, Input, Millis, TimerId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Who this client is, announced once per connection (`client.capabilities {client}`).
/// Electron Desktop sends `{kind: "desktop", name: "hermes-desktop", version}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientIdentity {
    pub kind: String,
    pub name: String,
    pub version: String,
}

/// Tunables, defaulting to the shared TypeScript channel's values.
#[derive(Clone, Debug)]
pub struct ChannelConfig {
    /// Used by [`Timeout::Default`].
    pub default_timeout_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub heartbeat_deadline_ms: u64,
    /// `true`: every inbound frame counts as liveness (Desktop's and the Webapp's contract).
    /// `false`: only responses and pongs do (the TUI's stricter contract).
    pub any_inbound_is_liveness: bool,
    /// Announced once per connection; `None` announces nothing.
    pub identity: Option<ClientIdentity>,
    /// The subprotocol the server must select. The client also offers the ticket subprotocol,
    /// and a WebSocket library only checks the pick is one of those offered, so the channel checks
    /// it is this one (`gateway-internals.md`: "check that the server selected
    /// `hermes-gateway-v1`"). `None` skips the check.
    pub required_subprotocol: Option<String>,
}

/// The gateway WebSocket's protocol name.
pub const GATEWAY_SUBPROTOCOL: &str = "hermes-gateway-v1";

impl ChannelConfig {
    pub fn new(identity: Option<ClientIdentity>) -> ChannelConfig {
        ChannelConfig {
            default_timeout_ms: 120_000,
            heartbeat_interval_ms: 15_000,
            heartbeat_deadline_ms: 45_000,
            any_inbound_is_liveness: true,
            identity,
            required_subprotocol: Some(GATEWAY_SUBPROTOCOL.to_owned()),
        }
    }
}

/// How long a request may wait for its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeout {
    /// [`ChannelConfig::default_timeout_ms`].
    Default,
    /// This many milliseconds.
    After(u64),
    /// No deadline (the TS channel's `timeoutMs <= 0`): only an answer, a cancel or the socket
    /// closing ends it.
    Never,
}

/// What the backend said it supports, from its `client.capabilities` answer. All `false` until
/// that answer arrives, and again on a new connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerCaps {
    /// The backend counts a `4404` decline instead of waiting out its deadline.
    pub declines_not_shown: bool,
    pub canonical_clarify_batch: bool,
    pub client_activity: bool,
}

/// Why a request ended without an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailCause {
    /// Its deadline passed.
    TimedOut { after_ms: u64 },
    /// The socket closed first. A replay layer may resend or reconcile it.
    Disconnected,
}

/// Where a [`Channel`] is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Created for a socket that has not opened yet.
    Connecting,
    Open,
    /// Ended; every later input is ignored.
    Closed,
}

/// [`Channel::request`] on a channel that is not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotOpen;

impl std::fmt::Display for NotOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("gateway not connected")
    }
}

impl std::error::Error for NotOpen {}

/// What the channel reports to the layer above. Its `Debug` shows JSON values' shapes only.
#[derive(Clone, PartialEq)]
pub enum Event {
    /// A request the caller sent was answered.
    Response { id: u64, method: String, result: Result<Value, RpcError> },
    /// A request the caller sent ended without an answer.
    Failed { id: u64, method: String, cause: FailCause },
    /// A gateway event (`params` of a `{"method":"event"}` frame), `gateway.ready` included.
    GatewayEvent(Value),
    /// The server asks the client something (approval, clarify, sudo, ...). Answer with
    /// [`Channel::respond`] or [`Channel::decline`] using the same id. `replayed`: re-delivered
    /// from a response's `open_requests` after a reconnect (it may already be on screen).
    ServerRequest { id: String, method: String, params: Value, replayed: bool },
    /// The socket is gone. Emitted exactly once per channel, also when it never opened.
    /// Pending requests were reported as [`FailCause::Disconnected`] just before this.
    Disconnected {
        /// The close code, when the peer sent one after the socket opened (4000: control taken,
        /// 1013 on an open socket). A gateway that refuses before accepting (bad ticket, wrong
        /// Origin, not ready) answers the upgrade with an HTTP status instead; the driver reports
        /// that as a failure whose `reason` names the status.
        code: Option<u16>,
        reason: String,
        /// The HTTP status the gateway refused the upgrade with (401, 403, 503, ...), when it did.
        refused: Option<u16>,
        /// Whether the socket had opened.
        was_open: bool,
        /// The channel gave up on a silent peer (and asked the driver to close the socket).
        by_heartbeat: bool,
    },
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Response { id, method, result } => f
                .debug_struct("Response")
                .field("id", id)
                .field("method", method)
                .field("result", &result.as_ref().map(JsonShape))
                .finish(),
            Event::Failed { id, method, cause } => {
                f.debug_struct("Failed").field("id", id).field("method", method).field("cause", cause).finish()
            }
            Event::GatewayEvent(params) => {
                let kind = params.get("type").and_then(Value::as_str).unwrap_or("?");
                f.debug_struct("GatewayEvent").field("type", &kind).field("params", &JsonShape(params)).finish()
            }
            Event::ServerRequest { id, method, params, replayed } => f
                .debug_struct("ServerRequest")
                .field("id", id)
                .field("method", method)
                .field("params", &JsonShape(params))
                .field("replayed", replayed)
                .finish(),
            Event::Disconnected { code, reason, refused, was_open, by_heartbeat } => f
                .debug_struct("Disconnected")
                .field("code", code)
                .field("reason", reason)
                .field("refused", refused)
                .field("was_open", was_open)
                .field("by_heartbeat", by_heartbeat)
                .finish(),
        }
    }
}

/// Effects to execute plus events to deliver, in order.
#[derive(Debug, Default, PartialEq)]
#[must_use]
pub struct Output {
    pub effects: Vec<Effect>,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug)]
struct Pending {
    method: String,
    timer: Option<(TimerId, u64)>,
    /// Its deadline already got the one extension a wake from sleep earns.
    extended: bool,
    /// When it was sent: only a request that was waiting through the sleep earns the extension.
    sent_at: Millis,
    /// Sent by the channel itself (handshake); its answer never reaches the caller.
    internal: Internal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Internal {
    No,
    ServerRequests,
    Identity,
}

#[derive(Debug)]
struct Heartbeat {
    timer: TimerId,
    sequence: u64,
    /// Oldest first.
    outstanding: VecDeque<String>,
    last_ping_at: Option<Millis>,
    last_tick_at: Millis,
    previous_tick_late: bool,
    grace_probe_sent: bool,
}

/// Outstanding pings kept for pong matching; older ids are forgotten (TS `MAX_OUTSTANDING_PINGS`).
const MAX_OUTSTANDING_PINGS: usize = 8;

/// One JSON-RPC connection's state.
#[derive(Debug)]
pub struct Channel {
    config: ChannelConfig,
    conn: ConnId,
    phase: Phase,
    next_id: u64,
    next_timer: u32,
    pending: BTreeMap<u64, Pending>,
    /// Timer -> request id, for deadlines.
    deadlines: BTreeMap<TimerId, u64>,
    /// Server requests delivered and not yet answered.
    open_server_requests: BTreeSet<String>,
    /// The HTTP status of a refused upgrade, for the `Disconnected` it ends in.
    refused: Option<u16>,
    /// When the channel last handled an input, and when it last woke from a local stall (a gap
    /// of 1.5 heartbeat intervals without any input on an open socket: sleep, a frozen process).
    last_input_at: Millis,
    woke_at: Option<Millis>,
    announced_identity: bool,
    caps: ServerCaps,
    heartbeat: Option<Heartbeat>,
    last_liveness: Millis,
}

impl Channel {
    /// A channel for a socket the caller is opening as `conn` (allocated once, never reused).
    /// Inputs for other connections are ignored.
    pub fn new(conn: ConnId, config: ChannelConfig) -> Channel {
        Channel {
            config,
            conn,
            phase: Phase::Connecting,
            next_id: 1,
            next_timer: 1,
            pending: BTreeMap::new(),
            deadlines: BTreeMap::new(),
            open_server_requests: BTreeSet::new(),
            refused: None,
            last_input_at: Millis(0),
            woke_at: None,
            announced_identity: false,
            caps: ServerCaps::default(),
            heartbeat: None,
            last_liveness: Millis(0),
        }
    }

    pub fn conn(&self) -> ConnId {
        self.conn
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The backend's capability flags (see [`ServerCaps`]).
    pub fn server_caps(&self) -> ServerCaps {
        self.caps
    }

    /// Caller requests sent and not yet settled (handshake requests excluded).
    pub fn pending_count(&self) -> usize {
        self.pending.values().filter(|p| p.internal == Internal::No).count()
    }

    /// Send a request; returns its id. It settles as [`Event::Response`] or [`Event::Failed`],
    /// unless [`Channel::cancel`]led.
    pub fn request(
        &mut self,
        now: Millis,
        method: &str,
        params: Value,
        timeout: Timeout,
        out: &mut Output,
    ) -> Result<u64, NotOpen> {
        if self.phase != Phase::Open {
            return Err(NotOpen);
        }
        Ok(self.send_request(now, method, params, timeout, Internal::No, out))
    }

    /// Drop a pending request without waiting for its answer; no event follows. Returns whether
    /// it was pending. (Server-side cancellation, where it exists, is a separate RPC.)
    pub fn cancel(&mut self, id: u64, out: &mut Output) -> bool {
        match self.pending.get(&id) {
            Some(p) if p.internal == Internal::No => {}
            _ => return false,
        }
        if let Some(p) = self.pending.remove(&id) {
            self.disarm(p.timer, out);
        }
        true
    }

    /// Answer a server→client request. Only the first answer to a delivered request is sent;
    /// returns whether this one was.
    pub fn respond(&mut self, id: &str, result: Result<Value, RpcError>, out: &mut Output) -> bool {
        if self.phase != Phase::Open || !self.open_server_requests.remove(id) {
            return false;
        }
        let frame = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e.to_value()}),
        };
        out.effects.push(self.send(frame));
        true
    }

    /// Decline a server request because its session is not on screen. Sent as `4404` only to a
    /// backend that counts declines ([`ServerCaps::declines_not_shown`]); an older backend gets
    /// nothing and withdraws the request itself. Returns whether a frame was sent.
    pub fn decline(&mut self, id: &str, message: &str, out: &mut Output) -> bool {
        if !self.caps.declines_not_shown {
            self.open_server_requests.remove(id);
            return false;
        }
        let error = RpcError { code: RpcError::SESSION_NOT_SHOWN, message: message.to_owned(), data: None };
        self.respond(id, Err(error), out)
    }

    /// Close the socket from this side. Emits [`Event::Disconnected`] like a peer close would.
    pub fn close(&mut self, reason: &str) -> Output {
        let mut out = Output::default();
        if self.phase == Phase::Closed {
            return out;
        }
        out.effects.push(Effect::WsClose { conn: self.conn, code: 1000, reason: reason.to_owned() });
        self.finish(None, reason.to_owned(), false, &mut out);
        out
    }

    /// Feed one driver input.
    pub fn handle(&mut self, now: Millis, input: Input) -> Output {
        let mut out = Output::default();
        if self.phase == Phase::Closed {
            return out;
        }
        // An open socket hears from its heartbeat every interval: a longer silence was ours.
        if self.phase == Phase::Open
            && self.heartbeat.is_some()
            && now.since(self.last_input_at) * 2 >= self.config.heartbeat_interval_ms * 3
        {
            self.woke_at = Some(now);
        }
        self.last_input_at = now;
        match input {
            Input::WsOpened { conn, protocol } if conn == self.conn => {
                if self.phase != Phase::Connecting {
                    return out;
                }
                if let Some(required) = &self.config.required_subprotocol
                    && protocol.as_deref() != Some(required.as_str())
                {
                    // Opened, but not as the gateway protocol: count it as open so the close is
                    // reported with `was_open`, then refuse it.
                    self.phase = Phase::Open;
                    let reason = format!("server selected subprotocol {protocol:?}, expected {required:?}");
                    out.effects.push(Effect::WsClose { conn: self.conn, code: 1002, reason: reason.clone() });
                    self.finish(None, reason, false, &mut out);
                    return out;
                }
                self.phase = Phase::Open;
                self.last_liveness = now;
            }
            Input::WsText { conn, text } if conn == self.conn && self.phase == Phase::Open => {
                self.on_text(now, &text, &mut out);
            }
            Input::WsBinary { conn, bytes } if conn == self.conn && self.phase == Phase::Open => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    self.on_text(now, text, &mut out);
                }
            }
            Input::WsClosed { conn, code, reason } if conn == self.conn => {
                self.finish(code, reason, false, &mut out);
            }
            Input::WsFailed { conn, message } if conn == self.conn => {
                self.finish(None, message, false, &mut out);
            }
            Input::WsRefused { conn, status } if conn == self.conn => {
                self.refused = Some(status);
                self.finish(None, format!("upgrade refused: HTTP {status}"), false, &mut out);
            }
            Input::TimerFired { timer } if timer.scope() == self.conn.0 => self.on_timer(now, timer, &mut out),
            _ => {}
        }
        out
    }

    fn send(&self, frame: Value) -> Effect {
        Effect::WsSendText { conn: self.conn, text: frame.to_string().into() }
    }

    fn new_timer(&mut self) -> TimerId {
        let seq = self.next_timer;
        // 2^32 timers on one connection is far beyond any session; skip 0 if it ever wraps.
        self.next_timer = self.next_timer.wrapping_add(1).max(1);
        TimerId::scoped(self.conn.0, seq)
    }

    fn disarm(&mut self, timer: Option<(TimerId, u64)>, out: &mut Output) {
        if let Some((timer, _)) = timer {
            self.deadlines.remove(&timer);
            out.effects.push(Effect::TimerCancel { timer });
        }
    }

    fn send_request(
        &mut self,
        now: Millis,
        method: &str,
        params: Value,
        timeout: Timeout,
        internal: Internal,
        out: &mut Output,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let after = match timeout {
            Timeout::Default => Some(self.config.default_timeout_ms),
            Timeout::After(ms) => Some(ms),
            Timeout::Never => None,
        }
        .filter(|ms| *ms > 0);
        let timer = after.map(|ms| (self.new_timer(), ms));
        self.pending.insert(id, Pending { method: method.to_owned(), timer, internal, extended: false, sent_at: now });
        out.effects.push(self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})));
        if let Some((timer, ms)) = timer {
            self.deadlines.insert(timer, id);
            out.effects.push(Effect::TimerSet { timer, at: now.plus(ms) });
        }
        id
    }

    fn on_text(&mut self, now: Millis, text: &str, out: &mut Output) {
        let Some(incoming) = classify(text) else { return };
        if self.config.any_inbound_is_liveness {
            self.last_liveness = now;
        }
        match incoming {
            Incoming::ServerRequest { id, method, params } => self.deliver(id, method, params, false, out),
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

    fn deliver(&mut self, id: String, method: String, params: Value, replayed: bool, out: &mut Output) {
        self.open_server_requests.insert(id.clone());
        out.events.push(Event::ServerRequest { id, method, params, replayed });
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
        self.disarm(pending.timer, out);
        match pending.internal {
            Internal::ServerRequests => {
                if let Ok(caps) = &result {
                    let flag = |k: &str| caps.get(k).and_then(Value::as_bool) == Some(true);
                    self.caps = ServerCaps {
                        declines_not_shown: flag("declines_not_shown"),
                        canonical_clarify_batch: flag("canonical_clarify_batch"),
                        client_activity: flag("client_activity"),
                    };
                }
            }
            // An older backend refuses the identity call; that is expected and ignored.
            Internal::Identity => {}
            Internal::No => {
                // Reconnect contract: requests still open on this session ride the answer of
                // `session.resume` / `session.events.since` and are re-delivered before it.
                if let Ok(value) = &result
                    && let Some(open) = value.get("open_requests").and_then(Value::as_array)
                {
                    for entry in open {
                        if let (Some(rid), Some(m)) =
                            (entry.get("id").and_then(Value::as_str), entry.get("method").and_then(Value::as_str))
                        {
                            let params = entry.get("params").filter(|p| p.is_object()).cloned().unwrap_or(json!({}));
                            self.deliver(rid.to_owned(), m.to_owned(), params, true, out);
                        }
                    }
                }
                out.events.push(Event::Response { id, method: pending.method, result });
            }
        }
    }

    fn on_ready(&mut self, now: Millis, params: &Value, out: &mut Output) {
        self.caps = ServerCaps::default();
        self.send_request(
            now,
            "client.capabilities",
            json!({"server_requests": true}),
            Timeout::Default,
            Internal::ServerRequests,
            out,
        );
        if !self.announced_identity
            && let Some(id) = self.config.identity.clone()
        {
            self.announced_identity = true;
            let client = json!({"kind": id.kind, "name": id.name, "version": id.version});
            self.send_request(
                now,
                "client.capabilities",
                json!({"client": client}),
                Timeout::Default,
                Internal::Identity,
                out,
            );
        }
        // Every gateway.ready restarts the keepalive (TS: startHeartbeat stops the old one first),
        // so a fresh ready also resets liveness.
        self.stop_heartbeat(out);
        let heartbeat = params.get("payload").and_then(|p| p.get("heartbeat")).and_then(Value::as_bool);
        if heartbeat == Some(true) {
            self.start_heartbeat(now, out);
        }
    }

    fn start_heartbeat(&mut self, now: Millis, out: &mut Output) {
        if self.config.heartbeat_interval_ms == 0 || self.config.heartbeat_deadline_ms == 0 {
            return;
        }
        self.last_liveness = now;
        let timer = self.new_timer();
        self.heartbeat = Some(Heartbeat {
            timer,
            sequence: 0,
            outstanding: VecDeque::new(),
            last_ping_at: None,
            last_tick_at: now,
            previous_tick_late: false,
            grace_probe_sent: false,
        });
        out.effects.push(Effect::TimerSet { timer, at: now.plus(self.config.heartbeat_interval_ms) });
    }

    fn stop_heartbeat(&mut self, out: &mut Output) {
        if let Some(hb) = self.heartbeat.take() {
            out.effects.push(Effect::TimerCancel { timer: hb.timer });
        }
    }

    fn on_timer(&mut self, now: Millis, timer: TimerId, out: &mut Output) {
        if self.heartbeat.as_ref().is_some_and(|hb| hb.timer == timer) {
            self.heartbeat_tick(now, out);
            return;
        }
        // A fire for a timer we no longer hold (settled, cancelled, re-armed) is stale: ignore it.
        let Some(id) = self.deadlines.remove(&timer) else { return };
        // A deadline that fell due while this machine slept says nothing about the request: give it
        // one more heartbeat deadline, in which the heartbeat (with its own grace probe) settles
        // whether the socket survived. A dead one ends the channel and fails it as disconnected.
        let woke = self.woke_at.filter(|at| now.since(*at) < self.config.heartbeat_interval_ms);
        if let Some(woke) = woke
            && let Some(p) = self.pending.get_mut(&id).filter(|p| !p.extended && p.sent_at < woke)
        {
            p.extended = true;
            self.deadlines.insert(timer, id);
            out.effects.push(Effect::TimerSet { timer, at: now.plus(self.config.heartbeat_deadline_ms) });
            return;
        }
        let Some(p) = self.pending.remove(&id) else { return };
        if p.internal == Internal::No {
            let after_ms = p.timer.map_or(0, |(_, ms)| ms);
            out.events.push(Event::Failed { id, method: p.method, cause: FailCause::TimedOut { after_ms } });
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
                out.effects.push(Effect::WsClose {
                    conn: self.conn,
                    code: 4000,
                    reason: "heartbeat acknowledgement timed out".to_owned(),
                });
                self.finish(None, "heartbeat acknowledgement timed out".to_owned(), true, out);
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
        let timer = hb.timer;
        out.effects.push(self.send(json!({"jsonrpc": "2.0", "id": id, "method": "gateway.ping", "params": {}})));
        out.effects.push(Effect::TimerSet { timer, at: now.plus(interval) });
    }

    /// End the channel: fail pending requests, disarm timers, report once.
    fn finish(&mut self, code: Option<u16>, reason: String, by_heartbeat: bool, out: &mut Output) {
        if self.phase == Phase::Closed {
            return;
        }
        let was_open = self.phase == Phase::Open;
        self.phase = Phase::Closed;
        self.stop_heartbeat(out);
        for (id, p) in std::mem::take(&mut self.pending) {
            if let Some((timer, _)) = p.timer {
                out.effects.push(Effect::TimerCancel { timer });
            }
            if p.internal == Internal::No {
                out.events.push(Event::Failed { id, method: p.method, cause: FailCause::Disconnected });
            }
        }
        self.deadlines.clear();
        self.open_server_requests.clear();
        let refused = self.refused.take();
        out.events.push(Event::Disconnected { code, reason, refused, was_open, by_heartbeat });
    }
}

#[cfg(test)]
mod tests;
