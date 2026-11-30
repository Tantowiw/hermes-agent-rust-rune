//! Sans-IO Hermes gateway client (plan Fase 1).
//!
//! [`Gateway`] keeps one live connection to a Hermes gateway and hides its interruptions:
//!
//! - **Connect**: [`Effect::Discover`] (the driver runs `hermes gateway attach`, locally or over
//!   SSH), then a host-scope `interactive` ticket, then the WebSocket, then `gateway.ready` (within
//!   a deadline) and the handshake ([`hermes_proto::Channel`] does the JSON-RPC part). Then
//!   [`Status::Ready`].
//! - **Reconnect**: when the socket goes, every pending call fails with
//!   [`CallFailure::Disconnected`], and the gateway retries with exponential backoff (0.5 s
//!   doubling to 30 s). The backoff resets only after a connection stayed ready for 5 s, so a
//!   gateway that accepts and drops at once is not hammered (`apps/shared/src/reconnect-backoff.ts`).
//!   Discovery may start a gateway at most 3 times a minute (the TS client's bounded recover);
//!   otherwise it only looks for one. A permanent discovery failure (no CLI, an install too old,
//!   an incompatible gateway) stops and says so in [`Status::Failed`].
//! - **Update gate**: while an update owns the install ([`update_marker`]), the driver answers
//!   discovery with [`DiscoverFailure::UpdateInProgress`]: [`Status::WaitingForUpdate`] shows
//!   why, discovery looks again every second without backing off, and those looks do not use up
//!   the gateway-start budget.
//! - **Replay**: sessions the caller [watches](Gateway::watch) have a cursor (last `seq` and
//!   `replay_epoch`). After a reconnect the gateway parks their live frames, asks
//!   `session.events.since` for what was missed, delivers it with `replayed: true`, releases the
//!   parked frames, and re-subscribes with `session.resume`, whatever the replay's outcome. Every
//!   `seq` reaches the caller at most once and in order. Whatever the gateway cannot replay
//!   (`snapshot_required`, `truncated`, a new epoch, a cursor the resume answer jumps, a server
//!   `session.replay_gap`) is reported as [`GatewayEvent::ReplayGap`]: re-read the session.
//!   Requests carry the session's profile, since one host-scope socket serves every profile.
//!
//! - **REST**: [`Gateway::request`] calls the discovered gateway's HTTP API with a fresh one-use
//!   ticket per attempt and the Electron transport's retry rule ([`rest`]). It works whenever a
//!   gateway was discovered, including while the socket reconnects.
//!
//! The gateway expects the canonical session authority (`attach` checks `session-authority-v1`):
//! frames without `replay_epoch` are deduplicated by `seq` only. Like the channel, it never
//! performs IO: feed it [`Input`]s with the current time and execute the [`Effect`]s it returns.

use hermes_platform::{
    ConnId, DiscoverFailure, Effect, Input, Millis, OpId, Sensitive, TicketFailure, TicketPurpose, TicketRequest,
    TicketScope, TimerId,
};
use hermes_proto::{Channel, ChannelConfig, Event, FailCause, GATEWAY_SUBPROTOCOL, RpcError, Timeout};
use hermes_wire::EventFrame;
use rest::{Rest, RestOutput};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub mod rest;
pub mod update_marker;

pub use rest::{RestError, RestId, RestRequest, RestResult};

/// Tunables.
#[derive(Clone, Debug)]
pub struct GatewayConfig {
    pub channel: ChannelConfig,
    pub backoff_initial_ms: u64,
    pub backoff_max_ms: u64,
    /// A connection that stayed ready this long resets the backoff.
    pub stable_open_ms: u64,
    /// How long a socket may stay open without `gateway.ready`.
    pub ready_timeout_ms: u64,
    /// Deadline of one `session.events.since` during a replay.
    pub replay_timeout_ms: u64,
    /// Allow discovery to start a gateway when none runs (`attach --start`).
    pub start_gateway: bool,
    /// At most this many discoveries per [`GatewayConfig::start_window_ms`] may start a gateway.
    pub max_starts: usize,
    pub start_window_ms: u64,
    /// How often to look again while an update owns the install.
    pub update_poll_ms: u64,
}

impl GatewayConfig {
    pub fn new(channel: ChannelConfig) -> GatewayConfig {
        GatewayConfig {
            channel,
            backoff_initial_ms: 500,
            backoff_max_ms: 30_000,
            stable_open_ms: 5_000,
            ready_timeout_ms: 15_000,
            replay_timeout_ms: 15_000,
            start_gateway: true,
            max_starts: 3,
            start_window_ms: 60_000,
            update_poll_ms: update_marker::UPDATE_WAIT_POLL_MS,
        }
    }
}

/// Where the connection stands, for the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not started, or stopped by the caller.
    Idle,
    /// Finding (or starting) the gateway.
    Discovering,
    /// Getting a ticket for the socket.
    Minting,
    /// Opening the socket and waiting for `gateway.ready`.
    Connecting,
    /// Connected; calls go through.
    Ready,
    /// Lost; trying again at `retry_at` (attempt 1, 2, ...). [`Gateway::start`] retries now.
    Reconnecting { attempt: u32, retry_at: Millis, last_error: String },
    /// An update owns the Hermes install: nothing is started until it finishes, and discovery
    /// looks again every [`GatewayConfig::update_poll_ms`]. `reason` is the text to show.
    WaitingForUpdate { reason: String },
    /// Gave up: retrying cannot help until something changes (see the reason).
    Failed { reason: String },
}

/// A call's handle, stable for the gateway's lifetime (unlike JSON-RPC ids, which restart per
/// socket).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u64);

/// Why a call ended without an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallFailure {
    /// Not connected when it was made; nothing was sent.
    NotReady,
    /// The socket closed before the answer; the request may or may not have run.
    Disconnected,
    TimedOut {
        after_ms: u64,
    },
}

/// What the gateway reports.
#[derive(Clone, Debug, PartialEq)]
pub enum GatewayEvent {
    Status(Status),
    /// A gateway event. `replayed`: delivered by a reconnect replay rather than live.
    Event {
        frame: EventFrame,
        replayed: bool,
    },
    /// Events of this watched session were lost (the server could not replay them, or its
    /// numbering restarted): re-read it.
    ReplayGap {
        session_id: String,
        truncated: bool,
    },
    /// A watched session was re-subscribed after a (re)connect; `snapshot` is `session.resume`'s
    /// answer.
    Resumed {
        session_id: String,
        snapshot: Value,
    },
    /// Re-subscribing a watched session failed; it stays watched and is tried again on the next
    /// reconnect. Live events for it may be missing until then.
    ResumeFailed {
        session_id: String,
        error: String,
    },
    /// The server says the session no longer exists (deleted, pruned): it is no longer watched.
    SessionGone {
        session_id: String,
    },
    Response {
        id: CallId,
        method: String,
        result: Result<Value, RpcError>,
    },
    Failed {
        id: CallId,
        method: String,
        failure: CallFailure,
    },
    /// The server asks something (approval, clarify, sudo, ...); answer with
    /// [`Gateway::respond`] / [`Gateway::decline`].
    ServerRequest {
        id: String,
        method: String,
        params: Value,
        replayed: bool,
    },
    /// A [`Gateway::request`] ended.
    Rest {
        id: RestId,
        result: RestResult,
    },
}

/// Effects to execute plus events to deliver, in order.
#[derive(Debug, Default, PartialEq)]
#[must_use]
pub struct Output {
    pub effects: Vec<Effect>,
    pub events: Vec<GatewayEvent>,
}

impl Output {
    fn absorb(&mut self, effects: Vec<Effect>) {
        self.effects.extend(effects);
    }

    fn absorb_rest(&mut self, rest: RestOutput) {
        self.effects.extend(rest.effects);
        self.events.extend(rest.done.into_iter().map(|(id, result)| GatewayEvent::Rest { id, result }));
    }
}

/// Operation and timer ids, shared by everything the gateway runs so none collide.
#[derive(Debug)]
pub(crate) struct Ids {
    next_op: u64,
    next_timer: u32,
}

impl Ids {
    fn new() -> Ids {
        Ids { next_op: 1, next_timer: 1 }
    }

    pub(crate) fn op(&mut self) -> OpId {
        let op = OpId(self.next_op);
        self.next_op += 1;
        op
    }

    /// A gateway-owned timer id (namespace 0), never reused.
    pub(crate) fn timer(&mut self) -> TimerId {
        let seq = self.next_timer;
        self.next_timer = self.next_timer.wrapping_add(1).max(1);
        TimerId::scoped(0, seq)
    }
}

/// One watched session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Watch {
    /// The profile it lives in (`None`: the gateway's launch profile).
    profile: Option<String>,
    /// Last delivered `seq` and its `replay_epoch`; `None` until known.
    cursor: Option<Cursor>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Cursor {
    last_seq: u64,
    epoch: Option<String>,
}

/// What an internal JSON-RPC request is for.
#[derive(Clone, Debug)]
enum Purpose {
    Call { id: CallId, method: String },
    Replay { session_id: String },
    Resume { session_id: String },
}

#[derive(Debug)]
enum Phase {
    Idle,
    /// `start`: this discovery used one of the gateway-start budget's slots.
    Discovering {
        op: OpId,
        start: bool,
    },
    Minting {
        op: OpId,
        url: String,
    },
    Connecting {
        channel: Box<Channel>,
        ready_timer: TimerId,
    },
    Ready {
        channel: Box<Channel>,
        since: Millis,
    },
    Backoff {
        timer: TimerId,
    },
    /// An update owns the install; look again when the timer fires.
    UpdateWait {
        timer: TimerId,
    },
    Failed,
}

/// The connection manager.
#[derive(Debug)]
pub struct Gateway {
    config: GatewayConfig,
    phase: Phase,
    status: Status,
    next_conn: u32,
    ids: Ids,
    next_call: u64,
    /// Consecutive connection attempts without a stable `Ready`.
    attempt: u32,
    /// When recent discoveries were allowed to start a gateway.
    starts: VecDeque<Millis>,
    /// JSON-RPC id on the current channel -> purpose.
    requests: BTreeMap<u64, Purpose>,
    watched: BTreeMap<String, Watch>,
    /// Sessions whose replay is in flight, with the live frames parked meanwhile.
    parked: BTreeMap<String, Vec<EventFrame>>,
    rest: Rest,
}

fn is_not_found(e: &RpcError) -> bool {
    e.reason() == Some("not_found") || e.message == "not_found"
}

impl Gateway {
    pub fn new(config: GatewayConfig) -> Gateway {
        Gateway {
            config,
            phase: Phase::Idle,
            status: Status::Idle,
            next_conn: 1,
            ids: Ids::new(),
            next_call: 1,
            attempt: 0,
            starts: VecDeque::new(),
            requests: BTreeMap::new(),
            watched: BTreeMap::new(),
            parked: BTreeMap::new(),
            rest: Rest::default(),
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The HTTP API origin of the gateway last discovered (REST goes there), until stopped.
    pub fn api_origin(&self) -> Option<&str> {
        self.rest.origin.as_deref()
    }

    /// Start connecting. Idle or failed: from scratch. Waiting to reconnect: right now.
    /// Otherwise a no-op.
    pub fn start(&mut self, now: Millis) -> Output {
        let mut out = Output::default();
        match &self.phase {
            Phase::Idle | Phase::Failed => {
                self.attempt = 0;
                self.discover(now, &mut out);
            }
            Phase::Backoff { timer } | Phase::UpdateWait { timer } => {
                out.effects.push(Effect::TimerCancel { timer: *timer });
                self.discover(now, &mut out);
            }
            _ => {}
        }
        out
    }

    /// Disconnect and stay disconnected. Pending calls fail with [`CallFailure::Disconnected`].
    pub fn stop(&mut self, now: Millis) -> Output {
        let mut out = Output::default();
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Connecting { mut channel, ready_timer } => {
                out.effects.push(Effect::TimerCancel { timer: ready_timer });
                let closed = channel.close("client stopped");
                self.channel_output(now, closed, &mut out);
            }
            Phase::Ready { mut channel, .. } => {
                let closed = channel.close("client stopped");
                self.channel_output(now, closed, &mut out);
            }
            Phase::Backoff { timer } | Phase::UpdateWait { timer } => {
                out.effects.push(Effect::TimerCancel { timer });
            }
            _ => {}
        }
        self.phase = Phase::Idle;
        let mut rest = RestOutput::default();
        self.rest.stop(&mut rest);
        out.absorb_rest(rest);
        self.fail_requests(&mut out);
        self.parked.clear();
        self.set_status(Status::Idle, &mut out);
        out
    }

    /// Track a session living in `profile` (`None`: the launch profile): replay what it misses
    /// across reconnects and re-subscribe it with `session.resume`. `cursor` is the caller's
    /// `(last_sequence, replay_epoch)` when it already holds one (from a `session.resume`
    /// answer); it never moves an existing cursor backwards within the same epoch.
    pub fn watch(&mut self, session_id: &str, profile: Option<&str>, cursor: Option<(u64, String)>) {
        let watch = self.watched.entry(session_id.to_owned()).or_default();
        watch.profile = profile.map(str::to_owned);
        if let Some((last_seq, epoch)) = cursor {
            let keep =
                watch.cursor.as_ref().is_some_and(|c| c.epoch.as_deref() == Some(&epoch) && c.last_seq > last_seq);
            if !keep {
                watch.cursor = Some(Cursor { last_seq, epoch: Some(epoch) });
            }
        }
    }

    /// Stop tracking a session. A replay in flight for it is ignored when it answers.
    pub fn unwatch(&mut self, session_id: &str) -> Output {
        let mut out = Output::default();
        self.watched.remove(session_id);
        // Parked frames are still live events of a session the caller had open: let them through.
        if let Some(frames) = self.parked.remove(session_id) {
            for frame in frames {
                out.events.push(GatewayEvent::Event { frame, replayed: false });
            }
        }
        out
    }

    /// Send a request. The answer arrives as [`GatewayEvent::Response`] or [`GatewayEvent::Failed`]
    /// (immediately, with [`CallFailure::NotReady`], when not connected).
    pub fn call(&mut self, now: Millis, method: &str, params: Value, timeout: Timeout) -> (CallId, Output) {
        let id = CallId(self.next_call);
        self.next_call += 1;
        let mut out = Output::default();
        let Phase::Ready { channel, .. } = &mut self.phase else {
            out.events.push(GatewayEvent::Failed { id, method: method.to_owned(), failure: CallFailure::NotReady });
            return (id, out);
        };
        let mut sent = hermes_proto::Output::default();
        match channel.request(now, method, params, timeout, &mut sent) {
            Ok(rpc) => {
                self.requests.insert(rpc, Purpose::Call { id, method: method.to_owned() });
                out.absorb(sent.effects);
            }
            Err(_) => {
                out.events.push(GatewayEvent::Failed { id, method: method.to_owned(), failure: CallFailure::NotReady });
            }
        }
        (id, out)
    }

    /// Call the gateway's HTTP API. The answer arrives as [`GatewayEvent::Rest`] (immediately,
    /// with [`RestError::NotReady`], when no gateway was discovered yet).
    pub fn request(&mut self, request: RestRequest) -> (RestId, Output) {
        let mut rest = RestOutput::default();
        let id = self.rest.request(&mut self.ids, request, &mut rest);
        let mut out = Output::default();
        out.absorb_rest(rest);
        (id, out)
    }

    /// Answer a server request on the current socket (first answer wins). Returns whether a
    /// frame was sent.
    pub fn respond(&mut self, id: &str, result: Result<Value, RpcError>) -> (bool, Output) {
        let mut out = Output::default();
        let Phase::Ready { channel, .. } = &mut self.phase else { return (false, out) };
        let mut sent = hermes_proto::Output::default();
        let ok = channel.respond(id, result, &mut sent);
        out.absorb(sent.effects);
        (ok, out)
    }

    /// Decline a server request because its session is not shown (see `Channel::decline`).
    pub fn decline(&mut self, id: &str, message: &str) -> (bool, Output) {
        let mut out = Output::default();
        let Phase::Ready { channel, .. } = &mut self.phase else { return (false, out) };
        let mut sent = hermes_proto::Output::default();
        let ok = channel.decline(id, message, &mut sent);
        out.absorb(sent.effects);
        (ok, out)
    }

    /// Feed one driver input.
    pub fn handle(&mut self, now: Millis, input: Input) -> Output {
        let mut out = Output::default();
        let connection_discovery = match self.phase {
            Phase::Discovering { op, .. } => Some(op),
            _ => None,
        };
        // REST calls waiting on the connection's discovery see it after the connection did (its
        // `Discovered` records the origin they mint for); REST's own discovery is REST's alone.
        let rest_input = self.rest.waits_for(&input).then(|| input.clone());
        let discovery = match &input {
            Input::Discovered { op, .. } | Input::DiscoverFailed { op, .. } => Some(*op),
            _ => None,
        };
        // Ops and timers are never shared, except a connection discovery REST calls joined.
        let rest_discovery = discovery.is_some_and(|op| self.rest.owns_discovery(op));
        if !rest_discovery && (rest_input.is_none() || discovery.is_some()) {
            self.handle_connection(now, input, &mut out);
        }
        if let Some(rest_input) = rest_input {
            let mut rest = RestOutput::default();
            self.rest.handle(now, &mut self.ids, rest_input, connection_discovery, &mut rest);
            out.absorb_rest(rest);
        }
        out
    }

    /// An input for the connection itself.
    fn handle_connection(&mut self, now: Millis, input: Input, out: &mut Output) {
        match input {
            Input::Discovered { op, url, api_origin, .. } => {
                if matches!(self.phase, Phase::Discovering { op: o, .. } if o == op) {
                    self.rest.origin = Some(api_origin);
                    let op = self.ids.op();
                    out.effects.push(Effect::MintTicket {
                        op,
                        ticket: TicketRequest { purpose: TicketPurpose::Interactive, scope: TicketScope::Host },
                    });
                    self.phase = Phase::Minting { op, url };
                    self.set_status(Status::Minting, out);
                }
            }
            Input::DiscoverFailed { op, reason, failure } => {
                if let Phase::Discovering { op: o, start } = self.phase
                    && o == op
                {
                    match failure {
                        DiscoverFailure::Permanent => self.fail(reason, out),
                        DiscoverFailure::Retryable => self.back_off(now, reason, out),
                        DiscoverFailure::UpdateInProgress => self.wait_for_update(now, start, reason, out),
                    }
                }
            }
            Input::TicketMinted { op, ticket } => {
                if let Phase::Minting { op: o, url } = &self.phase
                    && *o == op
                {
                    let url = url.clone();
                    self.dial(now, url, ticket, out);
                }
            }
            Input::TicketFailed { op, reason, failure } => {
                if matches!(&self.phase, Phase::Minting { op: o, .. } if *o == op) {
                    if failure == TicketFailure::Refused {
                        // This host cannot mint the host-scope socket ticket: retrying will not
                        // change that.
                        self.fail(format!("ticket: {reason}"), out);
                    } else {
                        // A ticket channel that failed needs a fresh discovery (attach again).
                        self.back_off(now, format!("ticket: {reason}"), out);
                    }
                }
            }
            Input::TimerFired { timer } => {
                enum Fired {
                    Backoff,
                    UpdatePoll,
                    ReadyDeadline,
                    Channel,
                    Stale,
                }
                let fired = match &self.phase {
                    Phase::Backoff { timer: t } if *t == timer => Fired::Backoff,
                    Phase::UpdateWait { timer: t } if *t == timer => Fired::UpdatePoll,
                    Phase::Connecting { ready_timer, .. } if *ready_timer == timer => Fired::ReadyDeadline,
                    Phase::Connecting { channel, .. } | Phase::Ready { channel, .. }
                        if timer.scope() == channel.conn().0 =>
                    {
                        Fired::Channel
                    }
                    _ => Fired::Stale,
                };
                match fired {
                    Fired::Backoff => self.discover(now, out),
                    // Each look keeps showing the wait, so the UI does not flicker once a second.
                    Fired::UpdatePoll => self.look(now, out),
                    Fired::ReadyDeadline => {
                        let secs = self.config.ready_timeout_ms / 1000;
                        if let Phase::Connecting { channel, .. } = &mut self.phase {
                            let closed = channel.close(&format!("no gateway.ready within {secs} s"));
                            self.channel_output(now, closed, out);
                        }
                    }
                    Fired::Channel => {
                        if let Phase::Connecting { channel, .. } | Phase::Ready { channel, .. } = &mut self.phase {
                            let produced = channel.handle(now, input);
                            self.channel_output(now, produced, out);
                        }
                    }
                    Fired::Stale => {}
                }
            }
            other => {
                let channel = match &mut self.phase {
                    Phase::Connecting { channel, .. } | Phase::Ready { channel, .. } => channel,
                    _ => return,
                };
                let produced = channel.handle(now, other);
                self.channel_output(now, produced, out);
            }
        }
    }

    fn set_status(&mut self, status: Status, out: &mut Output) {
        if self.status != status {
            self.status = status.clone();
            out.events.push(GatewayEvent::Status(status));
        }
    }

    fn fail(&mut self, reason: String, out: &mut Output) {
        self.phase = Phase::Failed;
        let mut rest = RestOutput::default();
        self.rest.stop(&mut rest);
        out.absorb_rest(rest);
        self.set_status(Status::Failed { reason }, out);
    }

    fn discover(&mut self, now: Millis, out: &mut Output) {
        self.look(now, out);
        self.set_status(Status::Discovering, out);
    }

    /// Issue a discovery without changing the status.
    fn look(&mut self, now: Millis, out: &mut Output) {
        // Bounded recover: only a few discoveries a minute may start a gateway.
        while self.starts.front().is_some_and(|t| now.since(*t) >= self.config.start_window_ms) {
            self.starts.pop_front();
        }
        let start = self.config.start_gateway && self.starts.len() < self.config.max_starts;
        if start {
            self.starts.push_back(now);
        }
        let op = self.ids.op();
        out.effects.push(Effect::Discover { op, start });
        self.phase = Phase::Discovering { op, start };
    }

    fn dial(&mut self, now: Millis, url: String, ticket: Sensitive<String>, out: &mut Output) {
        let conn = ConnId(self.next_conn);
        self.next_conn = self.next_conn.wrapping_add(1).max(1);
        out.effects.push(Effect::WsOpen {
            conn,
            url,
            subprotocols: vec![GATEWAY_SUBPROTOCOL.to_owned()],
            secret_subprotocols: vec![Sensitive(format!("hermes-gateway-ticket.{}", ticket.0))],
        });
        let ready_timer = self.ids.timer();
        out.effects.push(Effect::TimerSet { timer: ready_timer, at: now.plus(self.config.ready_timeout_ms) });
        let channel = Box::new(Channel::new(conn, self.config.channel.clone()));
        self.phase = Phase::Connecting { channel, ready_timer };
        self.set_status(Status::Connecting, out);
    }

    /// An update owns the install. Waiting is not a failed attempt: the backoff stays where it
    /// was, and a discovery that could have started a gateway gives its start back.
    fn wait_for_update(&mut self, now: Millis, started: bool, reason: String, out: &mut Output) {
        if started {
            self.starts.pop_back();
        }
        let timer = self.ids.timer();
        out.effects.push(Effect::TimerSet { timer, at: now.plus(self.config.update_poll_ms) });
        self.phase = Phase::UpdateWait { timer };
        self.set_status(Status::WaitingForUpdate { reason }, out);
    }

    fn back_off(&mut self, now: Millis, reason: String, out: &mut Output) {
        self.attempt = self.attempt.saturating_add(1);
        let exp = self.attempt.saturating_sub(1).min(16);
        let delay = self.config.backoff_initial_ms.saturating_mul(1u64 << exp).min(self.config.backoff_max_ms);
        let retry_at = now.plus(delay);
        let timer = self.ids.timer();
        out.effects.push(Effect::TimerSet { timer, at: retry_at });
        self.phase = Phase::Backoff { timer };
        self.set_status(Status::Reconnecting { attempt: self.attempt, retry_at, last_error: reason }, out);
    }

    /// Fail every outstanding caller request (replay and resume requests just vanish).
    fn fail_requests(&mut self, out: &mut Output) {
        for (_, purpose) in std::mem::take(&mut self.requests) {
            if let Purpose::Call { id, method } = purpose {
                out.events.push(GatewayEvent::Failed { id, method, failure: CallFailure::Disconnected });
            }
        }
    }

    /// Route what the channel produced.
    fn channel_output(&mut self, now: Millis, produced: hermes_proto::Output, out: &mut Output) {
        out.absorb(produced.effects);
        for event in produced.events {
            match event {
                Event::GatewayEvent(params) => {
                    let Ok(frame) = serde_json::from_value::<EventFrame>(params) else { continue };
                    if frame.kind == "gateway.ready" && matches!(self.phase, Phase::Connecting { .. }) {
                        self.became_ready(now, out);
                    }
                    self.deliver_live(now, frame, out);
                }
                Event::Response { id, result, .. } => self.on_response(now, id, result, out),
                Event::Failed { id, cause, .. } => self.on_failed(now, id, cause, out),
                Event::ServerRequest { id, method, params, replayed } => {
                    out.events.push(GatewayEvent::ServerRequest { id, method, params, replayed });
                }
                Event::Disconnected { reason, by_heartbeat, code, .. } => {
                    let reason = match (by_heartbeat, code) {
                        (true, _) => format!("heartbeat: {reason}"),
                        (false, Some(code)) => format!("closed {code}: {reason}"),
                        (false, None) => reason,
                    };
                    // A connection that stayed ready long enough proves the gateway healthy:
                    // start the backoff over. One that dropped at once keeps climbing.
                    match &self.phase {
                        Phase::Ready { since, .. } if now.since(*since) >= self.config.stable_open_ms => {
                            self.attempt = 0;
                        }
                        Phase::Connecting { ready_timer, .. } => {
                            out.effects.push(Effect::TimerCancel { timer: *ready_timer });
                        }
                        _ => {}
                    }
                    self.fail_requests(out);
                    self.parked.clear();
                    if !matches!(self.phase, Phase::Idle) {
                        self.back_off(now, reason, out);
                    }
                }
            }
        }
    }

    fn became_ready(&mut self, now: Millis, out: &mut Output) {
        let Phase::Connecting { channel, ready_timer } = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        out.effects.push(Effect::TimerCancel { timer: ready_timer });
        self.phase = Phase::Ready { channel, since: now };
        self.set_status(Status::Ready, out);
        let sessions: Vec<(String, Watch)> = self.watched.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (session_id, watch) in sessions {
            match watch.cursor {
                Some(cursor) => {
                    self.parked.insert(session_id.clone(), Vec::new());
                    let mut params = json!({"session_id": session_id, "last_seen": cursor.last_seq});
                    if let Some(epoch) = &cursor.epoch {
                        params["replay_epoch"] = json!(epoch);
                    }
                    if let Some(profile) = &watch.profile {
                        params["profile"] = json!(profile);
                    }
                    let timeout = Timeout::After(self.config.replay_timeout_ms);
                    let purpose = Purpose::Replay { session_id };
                    self.internal_request(now, "session.events.since", params, timeout, purpose, out);
                }
                // Nothing to replay yet: subscribe with the full snapshot.
                None => self.resume(now, session_id, false, out),
            }
        }
    }

    fn internal_request(
        &mut self,
        now: Millis,
        method: &str,
        params: Value,
        timeout: Timeout,
        purpose: Purpose,
        out: &mut Output,
    ) {
        let Phase::Ready { channel, .. } = &mut self.phase else { return };
        let mut sent = hermes_proto::Output::default();
        if let Ok(rpc) = channel.request(now, method, params, timeout, &mut sent) {
            self.requests.insert(rpc, purpose);
            out.absorb(sent.effects);
        }
    }

    /// Re-subscribe a watched session. `caught_up`: the replay delivered what was missed, so
    /// the transcript need not travel again (Desktop re-attaches with `omit_messages` too).
    fn resume(&mut self, now: Millis, session_id: String, caught_up: bool, out: &mut Output) {
        let Some(watch) = self.watched.get(&session_id) else { return };
        let mut params = json!({"session_id": session_id});
        if let Some(profile) = &watch.profile {
            params["profile"] = json!(profile);
        }
        if caught_up {
            params["omit_messages"] = json!(true);
        }
        self.internal_request(now, "session.resume", params, Timeout::Default, Purpose::Resume { session_id }, out);
    }

    /// A live frame: park it during its session's replay, otherwise dispatch it.
    fn deliver_live(&mut self, now: Millis, frame: EventFrame, out: &mut Output) {
        if let Some(session_id) = frame.session_id.clone() {
            if frame.kind == "session.replay_gap" && self.watched.contains_key(&session_id) {
                // The server dropped this viewer's subscription (overflow): what follows is
                // unknown until a fresh resume.
                if let Some(w) = self.watched.get_mut(&session_id) {
                    w.cursor = None;
                }
                self.parked.remove(&session_id);
                out.events.push(GatewayEvent::ReplayGap { session_id: session_id.clone(), truncated: false });
                self.resume(now, session_id, false, out);
                return;
            }
            if frame.seq.is_some()
                && let Some(parked) = self.parked.get_mut(&session_id)
            {
                parked.push(frame);
                return;
            }
        }
        self.dispatch(frame, false, out);
    }

    /// Deliver a frame; for watched sessions, drop a `seq` already delivered and advance the
    /// cursor.
    fn dispatch(&mut self, frame: EventFrame, replayed: bool, out: &mut Output) {
        if let (Some(session_id), Some(seq)) = (frame.session_id.as_deref(), frame.seq)
            && let Some(watch) = self.watched.get_mut(session_id)
        {
            match (&mut watch.cursor, &frame.replay_epoch) {
                (Some(cursor), Some(epoch)) if cursor.epoch.as_ref().is_some_and(|known| known != epoch) => {
                    // The session's numbering restarted (backend restart): what lay between is
                    // unknown.
                    *cursor = Cursor { last_seq: seq, epoch: Some(epoch.clone()) };
                    out.events.push(GatewayEvent::ReplayGap { session_id: session_id.to_owned(), truncated: false });
                }
                (Some(cursor), _) if seq <= cursor.last_seq => return,
                (Some(cursor), epoch) => {
                    cursor.last_seq = seq;
                    if cursor.epoch.is_none() {
                        cursor.epoch.clone_from(epoch);
                    }
                }
                (None, epoch) => watch.cursor = Some(Cursor { last_seq: seq, epoch: epoch.clone() }),
            }
        }
        out.events.push(GatewayEvent::Event { frame, replayed });
    }

    /// Release a session's parked live frames (in order, deduped against the replay).
    fn release(&mut self, session_id: &str, out: &mut Output) {
        if let Some(frames) = self.parked.remove(session_id) {
            for frame in frames {
                self.dispatch(frame, false, out);
            }
        }
    }

    fn gone(&mut self, session_id: &str, out: &mut Output) {
        self.watched.remove(session_id);
        if let Some(frames) = self.parked.remove(session_id) {
            for frame in frames {
                out.events.push(GatewayEvent::Event { frame, replayed: false });
            }
        }
        out.events.push(GatewayEvent::SessionGone { session_id: session_id.to_owned() });
    }

    fn on_response(&mut self, now: Millis, rpc: u64, result: Result<Value, RpcError>, out: &mut Output) {
        let Some(purpose) = self.requests.remove(&rpc) else { return };
        match purpose {
            Purpose::Call { id, method } => out.events.push(GatewayEvent::Response { id, method, result }),
            Purpose::Replay { session_id } => {
                if !self.watched.contains_key(&session_id) {
                    return; // unwatched meanwhile
                }
                match result {
                    Err(e) if is_not_found(&e) => self.gone(&session_id, out),
                    Err(_) => {
                        // Replay is best effort: keep the cursor, let parked frames through,
                        // and still subscribe.
                        self.release(&session_id, out);
                        self.resume(now, session_id, false, out);
                    }
                    Ok(answer) => {
                        let caught_up = self.on_replay(&session_id, &answer, out);
                        self.release(&session_id, out);
                        self.resume(now, session_id, caught_up, out);
                    }
                }
            }
            Purpose::Resume { session_id } => match result {
                Ok(snapshot) => self.on_resumed(session_id, snapshot, out),
                Err(e) if is_not_found(&e) => self.gone(&session_id, out),
                Err(e) => out
                    .events
                    .push(GatewayEvent::ResumeFailed { session_id, error: format!("{} {}", e.code, e.message) }),
            },
        }
    }

    /// Apply a replay answer; returns whether the session is now caught up.
    fn on_replay(&mut self, session_id: &str, answer: &Value, out: &mut Output) -> bool {
        if answer.get("snapshot_required").and_then(Value::as_bool) == Some(true) {
            if let Some(w) = self.watched.get_mut(session_id) {
                w.cursor = None;
            }
            out.events.push(GatewayEvent::ReplayGap { session_id: session_id.to_owned(), truncated: false });
            return false;
        }
        if answer.get("truncated").and_then(Value::as_bool) == Some(true) {
            // The ring lost part of the window: never paint the tail as the gap. Skip to the
            // server's head and let the caller re-read.
            if let (Some(head), Some(w)) =
                (answer.get("latest_seq").and_then(Value::as_u64), self.watched.get_mut(session_id))
            {
                let cursor = w.cursor.get_or_insert_with(Cursor::default);
                cursor.last_seq = cursor.last_seq.max(head);
            }
            out.events.push(GatewayEvent::ReplayGap { session_id: session_id.to_owned(), truncated: true });
            return false;
        }
        for event in answer.get("events").and_then(Value::as_array).into_iter().flatten() {
            if let Ok(frame) = serde_json::from_value::<EventFrame>(event.clone()) {
                self.dispatch(frame, true, out);
            }
        }
        true
    }

    /// Adopt the cursor a `session.resume` answer continues from, reporting any events it
    /// implies were skipped.
    fn on_resumed(&mut self, session_id: String, snapshot: Value, out: &mut Output) {
        let last = snapshot.get("last_sequence").and_then(Value::as_u64);
        let epoch = snapshot.get("replay_epoch").and_then(Value::as_str).map(str::to_owned);
        if let (Some(last), Some(epoch), Some(watch)) = (last, epoch, self.watched.get_mut(&session_id)) {
            let gap = match &watch.cursor {
                // A fresh subscription: the snapshot is the starting point.
                None => false,
                Some(c) if c.epoch.as_deref() != Some(epoch.as_str()) => true,
                // The server is ahead of what we delivered: those events will not come.
                Some(c) => last > c.last_seq,
            };
            if gap {
                out.events.push(GatewayEvent::ReplayGap { session_id: session_id.clone(), truncated: false });
            }
            let keep = matches!(&watch.cursor, Some(c) if !gap && c.last_seq >= last);
            if !keep {
                watch.cursor = Some(Cursor { last_seq: last, epoch: Some(epoch) });
            }
        }
        out.events.push(GatewayEvent::Resumed { session_id, snapshot });
    }

    fn on_failed(&mut self, now: Millis, rpc: u64, cause: FailCause, out: &mut Output) {
        let Some(purpose) = self.requests.remove(&rpc) else { return };
        match purpose {
            Purpose::Call { id, method } => {
                let failure = match cause {
                    FailCause::TimedOut { after_ms } => CallFailure::TimedOut { after_ms },
                    FailCause::Disconnected => CallFailure::Disconnected,
                };
                out.events.push(GatewayEvent::Failed { id, method, failure });
            }
            // A replay that timed out keeps its cursor (the next reconnect asks again), lets the
            // parked frames through, and still re-subscribes. On a disconnect the whole
            // connection is being torn down; the next one replays.
            Purpose::Replay { session_id } => {
                if matches!(cause, FailCause::TimedOut { .. }) && self.watched.contains_key(&session_id) {
                    self.release(&session_id, out);
                    self.resume(now, session_id, false, out);
                }
            }
            Purpose::Resume { session_id } => {
                if matches!(cause, FailCause::TimedOut { .. }) && self.watched.contains_key(&session_id) {
                    out.events.push(GatewayEvent::ResumeFailed { session_id, error: format!("{cause:?}") });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
