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
//!   an incompatible gateway) stops and says so in [`Status::Failed`], and so do upgrades refused
//!   with 401/403 for longer than any restart explains ([`GatewayConfig::refusal_limit`]).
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
//!   `session.replay_gap`, a replay that failed or timed out) is reported as
//!   [`GatewayEvent::ReplayGap`]: re-read the session (it may be reported twice for one hole).
//!   Requests carry the session's profile, since one host-scope socket serves every profile.
//!
//! - **REST**: [`Gateway::request`] calls the discovered gateway's HTTP API with a fresh one-use
//!   ticket per attempt and the Electron transport's retry rule ([`rest`]). It works whenever a
//!   gateway was discovered, including while the socket reconnects.
//! - **Remote**: [`Gateway::remote`] reaches a saved remote gateway by URL instead ([`remote`]):
//!   no discovery and no ticket channel; the socket carries the session token, or a ticket minted
//!   over HTTP with the OAuth sign-in's access token ([`oauth`]). A sign-in the gateway refuses
//!   stops in [`Status::SignInRequired`] until [`Gateway::sign_in`] completes or a sign-in turns
//!   up in the machine's shared token store, which the gateway reads and writes through the driver
//!   ([`Effect::ReadSignIn`], [`Effect::WriteSignIn`]).
//!
//! - **Input journal**: [`Gateway::submit`] journals each input durably before `prompt.submit`
//!   and retires it only on its admission receipt, so a crash mid-send loses nothing and an
//!   explicit retry never admits it twice ([`journal`]).
//! - **Identity**: [`GatewayConfig::desktop`] announces the client (`client.capabilities
//!   {client: {name, version}}`) and [`Gateway::create_session`] creates sessions as `gui`.
//! - **Server requests** the UI does not handle ([`GatewayConfig::server_requests`]) are answered
//!   at once: abstained from with 4404 where the backend counts abstentions (another window may
//!   answer), refused with -32601 elsewhere. The rest reach the caller as
//!   [`GatewayEvent::ServerRequest`]. `Debug` of what the gateway reports shows JSON shapes only.
//!
//! The gateway expects the canonical session authority (`attach` checks `session-authority-v1`;
//! a remote gateway must announce `session_authority` in `gateway.ready`, else [`Status::Failed`]):
//! frames without `replay_epoch` are deduplicated by `seq` only. Like the channel, it never
//! performs IO: feed it [`Input`]s with the current time and execute the [`Effect`]s it returns.

use hermes_platform::{
    ConnId, DiscoverFailure, Effect, Input, Millis, OpId, Sensitive, TicketFailure, TicketPurpose, TicketRequest,
    TicketScope, TimerId,
};
use hermes_proto::{
    Channel, ChannelConfig, ClientIdentity, Event, FailCause, GATEWAY_SUBPROTOCOL, JsonShape, RpcError, Timeout,
};
use hermes_wire::EventFrame;
use journal::{Journal, JournalOutput};
use oauth::session::{Auth, AuthOutput, Grant, Waiter};
use rest::{Rest, RestAuth, RestOutput};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub mod control;
pub mod journal;
pub mod oauth;
pub mod remote;
pub mod rest;
pub mod update_marker;

pub use journal::{JournalEntry, SubmissionEvent};
pub use oauth::{LoginSeed, SignInEvent, TokenSet, WallClock};
pub use remote::{RemoteAuth, RemoteTarget};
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
    /// Stop ([`Status::Failed`] with the reason; [`Gateway::start`] tries again) once this many
    /// upgrades in a row were refused with 401/403 AND the refusals have lasted
    /// [`GatewayConfig::refusal_window_ms`]. Both, because a gateway that is starting, restarting
    /// or in a restart's after-turn wait refuses new sockets the same way (its 1013 reaches the
    /// client as a 403, like a bad ticket or token): only a refusal that outlasts any restart is
    /// worth stopping for.
    pub refusal_limit: u32,
    pub refusal_window_ms: u64,
    /// The server requests the UI answers. Any other is answered at once with -32601 `no handler
    /// for server request: <method>`, as Electron's channel does, so the gateway never waits on
    /// one nobody will show. `None` passes every request through (tests, tools).
    pub server_requests: Option<std::collections::BTreeSet<String>>,
}

/// The server requests the Fase 2a desktop UI answers.
pub const DESKTOP_SERVER_REQUESTS: [&str; 5] = ["approval", "clarify", "sudo", "secret", "display.install.sudo"];

/// The name this client announces (Electron announces `hermes-desktop`).
pub const CLIENT_NAME: &str = "hermes-desktop-rune";

impl GatewayConfig {
    /// The desktop app's configuration: it announces itself as [`CLIENT_NAME`] at `version`
    /// (`client.capabilities {client: {kind: "desktop", name, version}}`) on every connection.
    /// `version` keeps the characters the gateway accepts in a client label (letters, digits,
    /// `.`, `-`, `+`, `_`; at most 64).
    pub fn desktop(version: &str) -> GatewayConfig {
        let version: String = version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
            .take(64)
            .collect();
        let identity = ClientIdentity { kind: "desktop".into(), name: CLIENT_NAME.into(), version };
        GatewayConfig {
            server_requests: Some(DESKTOP_SERVER_REQUESTS.iter().map(|m| (*m).to_owned()).collect()),
            ..GatewayConfig::new(ChannelConfig::new(Some(identity)))
        }
    }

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
            refusal_limit: 20,
            refusal_window_ms: 10 * 60_000,
            server_requests: None,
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
    /// A remote OAuth gateway with no sign-in it accepts: nothing is retried until a sign-in
    /// completes ([`Gateway::sign_in`], [`Gateway::set_tokens`]) or [`Gateway::start`] is called.
    SignInRequired { reason: String },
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

/// What the gateway reports. Its `Debug` shows the shape of every JSON value it carries, never
/// the content (transcripts, prompts and answers do not belong in a log).
#[derive(Clone, PartialEq)]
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
    /// How a [`Gateway::sign_in`] goes.
    SignIn(SignInEvent),
    /// What became of a journaled input ([`Gateway::submit`]).
    Submission(SubmissionEvent),
}

impl std::fmt::Debug for GatewayEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayEvent::Status(s) => f.debug_tuple("Status").field(s).finish(),
            GatewayEvent::Event { frame, replayed } => {
                f.debug_struct("Event").field("frame", frame).field("replayed", replayed).finish()
            }
            GatewayEvent::ReplayGap { session_id, truncated } => {
                f.debug_struct("ReplayGap").field("session_id", session_id).field("truncated", truncated).finish()
            }
            GatewayEvent::Resumed { session_id, snapshot } => f
                .debug_struct("Resumed")
                .field("session_id", session_id)
                .field("snapshot", &JsonShape(snapshot))
                .finish(),
            GatewayEvent::ResumeFailed { session_id, error } => {
                f.debug_struct("ResumeFailed").field("session_id", session_id).field("error", error).finish()
            }
            GatewayEvent::SessionGone { session_id } => {
                f.debug_struct("SessionGone").field("session_id", session_id).finish()
            }
            GatewayEvent::Response { id, method, result } => {
                let result = result.as_ref().map(JsonShape);
                f.debug_struct("Response").field("id", id).field("method", method).field("result", &result).finish()
            }
            GatewayEvent::Failed { id, method, failure } => {
                f.debug_struct("Failed").field("id", id).field("method", method).field("failure", failure).finish()
            }
            GatewayEvent::ServerRequest { id, method, params, replayed } => f
                .debug_struct("ServerRequest")
                .field("id", id)
                .field("method", method)
                .field("params", &JsonShape(params))
                .field("replayed", replayed)
                .finish(),
            GatewayEvent::Rest { id, result } => {
                f.debug_struct("Rest").field("id", id).field("result", result).finish()
            }
            GatewayEvent::SignIn(e) => f.debug_tuple("SignIn").field(e).finish(),
            GatewayEvent::Submission(e) => f.debug_tuple("Submission").field(e).finish(),
        }
    }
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
    Call {
        id: CallId,
        method: String,
    },
    Replay {
        session_id: String,
    },
    Resume {
        session_id: String,
    },
    /// A journaled input's `prompt.submit`.
    Submit {
        input_id: String,
    },
}

/// The ticket mint of a remote OAuth gateway, before each dial.
#[derive(Debug)]
struct Mint {
    /// Grants for older mints are ignored.
    generation: u64,
    /// 1-based, up to [`remote::MINT_ATTEMPTS`].
    attempt: u32,
    /// The access token the gateway answered 401 to in this attempt (its one rotation is used).
    rejected: Option<Sensitive<String>>,
    step: MintStep,
}

#[derive(Debug, PartialEq)]
enum MintStep {
    /// Waiting for the access token.
    Access,
    /// `POST /api/auth/ws-ticket` in flight with this bearer.
    Posting { op: OpId, bearer: Sensitive<String> },
    /// Waiting to try again.
    Retry(TimerId),
}

/// A remote gateway's address and static credentials.
#[derive(Debug)]
struct Remote {
    base_url: String,
    headers: Vec<(String, Sensitive<String>)>,
    /// Token mode's session token; `None` in OAuth mode.
    token: Option<Sensitive<String>>,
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
    /// A remote OAuth gateway: getting the socket's ticket.
    Authorizing(Mint),
    /// A remote OAuth gateway refused the sign-in (or there is none).
    SignInRequired,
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
    /// Consecutive upgrades refused with 401/403 (any other outcome ends the streak), and when the
    /// streak began.
    refusals: u32,
    refused_since: Option<Millis>,
    /// When recent discoveries were allowed to start a gateway.
    starts: VecDeque<Millis>,
    /// JSON-RPC id on the current channel -> purpose.
    requests: BTreeMap<u64, Purpose>,
    watched: BTreeMap<String, Watch>,
    /// Sessions whose replay is in flight, with the live frames parked meanwhile.
    parked: BTreeMap<String, Vec<EventFrame>>,
    rest: Rest,
    /// Set for a remote gateway ([`Gateway::remote`]).
    remote: Option<Remote>,
    /// A remote OAuth gateway's sign-in.
    auth: Option<Auth>,
    mint_generation: u64,
    /// The input journal ([`Gateway::with_journal`]).
    journal: Option<Journal>,
    /// Watched sessions not re-subscribed yet on the current socket (replay or resume in flight):
    /// the gateway refuses input to them until then, so journal sends wait.
    resuming: std::collections::BTreeSet<String>,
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
            refusals: 0,
            refused_since: None,
            starts: VecDeque::new(),
            requests: BTreeMap::new(),
            watched: BTreeMap::new(),
            parked: BTreeMap::new(),
            rest: Rest::default(),
            remote: None,
            auth: None,
            mint_generation: 0,
            journal: None,
            resuming: std::collections::BTreeSet::new(),
        }
    }

    /// Journal inputs in the durable store `store` ([`hermes_platform::Effect::KvPut`]), one per
    /// connection (its saved connection's id makes a good name).
    pub fn with_journal(mut self, store: impl Into<String>) -> Gateway {
        self.journal = Some(Journal::new(store));
        self
    }

    /// Read the journal: inputs an earlier run left uncertain arrive as
    /// [`SubmissionEvent::Loaded`], to retry or discard.
    pub fn load_journal(&mut self, now: Millis) -> Output {
        let mut out = Output::default();
        let op = self.ids.op();
        let mut j = JournalOutput::default();
        match &mut self.journal {
            Some(journal) => journal.load(op, &mut j),
            None => {
                j.events.push(SubmissionEvent::LoadFailed { reason: "no input journal (Gateway::with_journal)".into() })
            }
        }
        self.journal_output(now, j, &mut out);
        out
    }

    /// The inputs the journal holds (sending, uncertain, or loaded from an earlier run).
    pub fn journal(&self) -> impl Iterator<Item = &JournalEntry> {
        self.journal.iter().flat_map(Journal::entries)
    }

    /// Send one input through the journal: `params` are `prompt.submit`'s (`session_id`, `text`,
    /// and any of `profile`, `attachments`, `queued`, ...); `input_id` is its identity, fresh for a
    /// new message (a UUID from the platform). It is written durably first, sent once durable, and
    /// retired by its receipt; what happens arrives as [`GatewayEvent::Submission`].
    pub fn submit(&mut self, now: Millis, input_id: &str, params: Value) -> Output {
        let mut out = Output::default();
        let op = self.ids.op();
        let mut j = JournalOutput::default();
        match &mut self.journal {
            Some(journal) => journal.submit(op, input_id.to_owned(), params, &mut j),
            None => j.events.push(SubmissionEvent::NotSent {
                input_id: input_id.to_owned(),
                reason: "no input journal (Gateway::with_journal)".into(),
            }),
        }
        self.journal_output(now, j, &mut out);
        out
    }

    /// Send a kept input again, exactly as journaled (the gateway admits an input once, so this
    /// never duplicates one). `false` when there is no such input waiting.
    pub fn retry_submission(&mut self, now: Millis, input_id: &str) -> (bool, Output) {
        let mut out = Output::default();
        let mut j = JournalOutput::default();
        let ok = self.journal.as_mut().is_some_and(|journal| journal.retry(input_id, &mut j));
        self.journal_output(now, j, &mut out);
        (ok, out)
    }

    /// Remove a kept input without sending it. `false` when there is no such input waiting.
    pub fn discard_submission(&mut self, now: Millis, input_id: &str) -> (bool, Output) {
        let mut out = Output::default();
        let op = self.ids.op();
        let mut j = JournalOutput::default();
        let ok = self.journal.as_mut().is_some_and(|journal| journal.discard(op, input_id, &mut j));
        self.journal_output(now, j, &mut out);
        (ok, out)
    }

    /// Create a session as this desktop client does: `source: "gui"` (not `cli`), whatever
    /// `params` say, with `request_id` (the create intent's identity, kept by the caller across
    /// an uncertain answer) required.
    pub fn create_session(&mut self, now: Millis, mut params: Value, timeout: Timeout) -> (CallId, Output) {
        if let Some(object) = params.as_object_mut() {
            object.insert("source".into(), json!("gui"));
        }
        let has_request = params.get("request_id").and_then(Value::as_str).is_some_and(|r| !r.is_empty());
        if !has_request {
            let id = CallId(self.next_call);
            self.next_call += 1;
            let mut out = Output::default();
            out.events.push(GatewayEvent::Response {
                id,
                method: "session.create".into(),
                result: Err(RpcError {
                    code: -32602,
                    message: "session.create needs a request_id (the create intent's identity)".into(),
                    data: None,
                }),
            });
            return (id, out);
        }
        self.call(now, "session.create", params, timeout)
    }

    /// Route what the journal produced; its sends go out on the current socket.
    fn journal_output(&mut self, now: Millis, j: JournalOutput, out: &mut Output) {
        out.effects.extend(j.effects);
        for event in &j.events {
            tracing::info!(event = ?event, "input journal");
        }
        out.events.extend(j.events.into_iter().map(GatewayEvent::Submission));
        for (input_id, params) in j.send {
            let session = params.0.get("session_id").and_then(Value::as_str).unwrap_or_default().to_owned();
            let held = if self.resuming.contains(&session) {
                Some("its session is being re-subscribed after a reconnect: it goes out right after")
            } else {
                None
            };
            let sent = match (&mut self.phase, held) {
                (Phase::Ready { channel, .. }, None) => {
                    let mut wire = hermes_proto::Output::default();
                    match channel.request(now, "prompt.submit", params.0, Timeout::Default, &mut wire) {
                        Ok(rpc) => {
                            self.requests.insert(rpc, Purpose::Submit { input_id: input_id.clone() });
                            out.absorb(wire.effects);
                            true
                        }
                        Err(_) => false,
                    }
                }
                _ => false,
            };
            if !sent {
                // It never left: it goes out by itself once it can.
                let reason = held.unwrap_or("not connected: it goes out once connected").to_owned();
                let mut j = JournalOutput::default();
                if let Some(journal) = &mut self.journal {
                    journal.unsent(&input_id, reason, &mut j);
                }
                out.events.extend(j.events.into_iter().map(GatewayEvent::Submission));
            }
        }
    }

    /// Send the journaled inputs that never left, for sessions that admit input now.
    fn flush_unsent(&mut self, now: Millis, out: &mut Output) {
        if !matches!(self.phase, Phase::Ready { .. }) {
            return;
        }
        let mut j = JournalOutput::default();
        let resuming = &self.resuming;
        if let Some(journal) = &mut self.journal {
            journal.take_unsent(|session| !resuming.contains(session), &mut j);
        }
        self.journal_output(now, j, out);
    }

    /// A watched session's re-subscription settled (or it is no longer watched): input for it may
    /// go out.
    fn resumed_or_dropped(&mut self, now: Millis, session_id: &str, out: &mut Output) {
        if self.resuming.remove(session_id) {
            self.flush_unsent(now, out);
        }
    }

    fn submit_answered(&mut self, now: Millis, input_id: &str, result: Result<Value, RpcError>, out: &mut Output) {
        let op = self.ids.op();
        let mut j = JournalOutput::default();
        if let Some(journal) = &mut self.journal {
            journal.answered(op, input_id, result, &mut j);
        }
        self.journal_output(now, j, out);
    }

    fn submit_unanswered(&mut self, now: Millis, input_id: &str, reason: String, out: &mut Output) {
        let mut j = JournalOutput::default();
        if let Some(journal) = &mut self.journal {
            journal.unanswered(input_id, reason, &mut j);
        }
        self.journal_output(now, j, out);
    }

    /// A client for a saved remote gateway. `wall` maps the driver's clock to Unix time, for the
    /// OAuth tokens' expiry.
    pub fn remote(config: GatewayConfig, target: RemoteTarget, wall: WallClock) -> Gateway {
        let mut gateway = Gateway::new(config);
        let (base_url, headers, auth) = target.into_parts();
        let token = match auth {
            RemoteAuth::Token(token) => {
                gateway.rest.auth = RestAuth::Static(remote::token_headers(&headers, &token));
                Some(token)
            }
            RemoteAuth::OAuth { connection, tokens } => {
                gateway.rest.auth = RestAuth::Bearer(headers.clone());
                gateway.auth = Some(Auth::new(base_url.clone(), headers.clone(), connection, tokens, wall));
                None
            }
        };
        gateway.rest.origin = Some(base_url.clone());
        gateway.remote = Some(Remote { base_url, headers, token });
        gateway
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
            Phase::Idle | Phase::Failed | Phase::SignInRequired => {
                self.attempt = 0;
                self.end_refusals();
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
        self.halt(now, "client stopped", &mut out);
        // A sign-in must not outlive the client that would use it (its listener, its deadline).
        if let Some(auth) = &mut self.auth {
            let mut a = AuthOutput::default();
            auth.cancel_sign_in(&mut a);
            self.auth_output(now, a, &mut out);
        }
        let mut rest = RestOutput::default();
        self.rest.stop(&mut rest);
        self.rest_output(now, rest, &mut out);
        self.set_status(Status::Idle, &mut out);
        out
    }

    /// Leave the current phase for `Idle` without reconnecting: close the socket, disarm timers,
    /// fail pending calls.
    fn halt(&mut self, now: Millis, reason: &str, out: &mut Output) {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Connecting { mut channel, ready_timer } => {
                out.effects.push(Effect::TimerCancel { timer: ready_timer });
                let closed = channel.close(reason);
                self.channel_output(now, closed, out);
            }
            Phase::Ready { mut channel, .. } => {
                let closed = channel.close(reason);
                self.channel_output(now, closed, out);
            }
            Phase::Backoff { timer } | Phase::UpdateWait { timer } => {
                out.effects.push(Effect::TimerCancel { timer });
            }
            Phase::Authorizing(Mint { step: MintStep::Retry(timer), .. }) => {
                out.effects.push(Effect::TimerCancel { timer });
            }
            _ => {}
        }
        self.phase = Phase::Idle;
        self.fail_requests(out);
        self.parked.clear();
        self.resuming.clear();
    }

    // ── remote OAuth sign-in ────────────────────────────────────────────────

    /// Sign in to this remote OAuth gateway in the system browser (one already running is
    /// abandoned). `seed`: fresh randomness from the platform. Progress arrives as
    /// [`GatewayEvent::SignIn`], the tokens to store as [`GatewayEvent::Auth`]; a connection
    /// waiting for a sign-in then connects. Not an OAuth gateway: `false`, nothing happens.
    pub fn sign_in(&mut self, now: Millis, seed: &LoginSeed, provider: Option<&str>) -> (bool, Output) {
        let mut out = Output::default();
        let Some(auth) = &mut self.auth else { return (false, out) };
        let mut a = AuthOutput::default();
        auth.sign_in(&mut self.ids, seed, provider.map(str::to_owned), &mut a);
        self.auth_output(now, a, &mut out);
        (true, out)
    }

    /// Abandon a sign-in in progress (one whose tokens are already being stored still lands).
    pub fn cancel_sign_in(&mut self, now: Millis) -> Output {
        let mut out = Output::default();
        if let Some(auth) = &mut self.auth {
            let mut a = AuthOutput::default();
            auth.cancel_sign_in(&mut a);
            self.auth_output(now, a, &mut out);
        }
        out
    }

    /// Whether a sign-in is in progress.
    pub fn signing_in(&self) -> bool {
        self.auth.as_ref().is_some_and(Auth::signing_in)
    }

    /// Whether this is a remote OAuth gateway holding a sign-in.
    pub fn signed_in(&self) -> bool {
        self.auth.as_ref().is_some_and(Auth::signed_in)
    }

    /// Forget the sign-in (here and in the shared store) and disconnect. A stopped client stays
    /// stopped.
    pub fn sign_out(&mut self, now: Millis) -> Output {
        let mut out = Output::default();
        if self.auth.is_none() {
            return out;
        }
        let active = !matches!(self.phase, Phase::Idle);
        self.halt(now, "signed out", &mut out);
        if let Some(auth) = &mut self.auth {
            let mut a = AuthOutput::default();
            auth.sign_out(&mut self.ids, &mut a);
            self.auth_output(now, a, &mut out);
        }
        if active {
            self.sign_in_required("Signed out of this gateway: sign in to connect.".into(), &mut out);
        }
        out
    }

    /// Adopt the sign-in the shared store holds now, as the caller read it (`None`: it is gone),
    /// for a caller that watches the store. The set already held changes nothing. A connection
    /// waiting for a sign-in connects when one arrives.
    pub fn set_tokens(&mut self, now: Millis, tokens: Option<TokenSet>) -> Output {
        let mut out = Output::default();
        let Some(auth) = &mut self.auth else { return out };
        let mut a = AuthOutput::default();
        auth.set_tokens(tokens, &mut a);
        self.auth_output(now, a, &mut out);
        out
    }

    /// Re-anchor the Unix time of the driver's clock (token expiries are Unix times).
    pub fn set_wall_clock(&mut self, now: Millis, unix_ms: u64) {
        if let Some(auth) = &mut self.auth {
            auth.set_wall_clock(WallClock { at: now, unix_ms });
        }
    }

    fn resume_after_sign_in(&mut self, now: Millis, out: &mut Output) {
        if matches!(self.phase, Phase::SignInRequired) {
            self.attempt = 0;
            self.end_refusals();
            self.discover(now, out);
        }
    }

    /// Route what the sign-in produced: effects, progress, and the access tokens (or refusals) it
    /// hands out.
    fn auth_output(&mut self, now: Millis, a: AuthOutput, out: &mut Output) {
        out.effects.extend(a.effects);
        for event in &a.sign_in {
            tracing::info!(event = ?event, "sign-in");
        }
        out.events.extend(a.sign_in.into_iter().map(GatewayEvent::SignIn));
        let signed_in = a.signed_in;
        for (waiter, grant) in a.grants {
            match waiter {
                Waiter::Connect(generation) => self.mint_granted(now, generation, grant, out),
                Waiter::Rest(id) => {
                    let mut rest = RestOutput::default();
                    self.rest.granted(id, grant, &mut self.ids, &mut rest);
                    self.rest_output(now, rest, out);
                }
            }
        }
        if signed_in {
            self.resume_after_sign_in(now, out);
        }
    }

    /// Route what the REST calls produced, handing their access requests to the sign-in.
    fn rest_output(&mut self, now: Millis, rest: RestOutput, out: &mut Output) {
        out.effects.extend(rest.effects);
        out.events.extend(rest.done.into_iter().map(|(id, result)| GatewayEvent::Rest { id, result }));
        for (id, rejected) in rest.access {
            self.request_access(now, Waiter::Rest(id), rejected, out);
        }
    }

    fn request_access(&mut self, now: Millis, waiter: Waiter, rejected: Option<Sensitive<String>>, out: &mut Output) {
        let Some(auth) = &mut self.auth else { return };
        let mut a = AuthOutput::default();
        auth.access(now, &mut self.ids, waiter, rejected.as_ref(), &mut a);
        self.auth_output(now, a, out);
    }

    fn sign_in_required(&mut self, reason: String, out: &mut Output) {
        self.phase = Phase::SignInRequired;
        self.set_status(Status::SignInRequired { reason }, out);
    }

    /// Start minting the socket's ticket (remote OAuth).
    fn begin_mint(&mut self, now: Millis, out: &mut Output) {
        self.mint_generation += 1;
        let generation = self.mint_generation;
        self.phase = Phase::Authorizing(Mint { generation, attempt: 1, rejected: None, step: MintStep::Access });
        self.set_status(Status::Minting, out);
        self.request_access(now, Waiter::Connect(generation), None, out);
    }

    /// The sign-in answered the mint's request for an access token.
    fn mint_granted(&mut self, now: Millis, generation: u64, grant: Grant, out: &mut Output) {
        let Phase::Authorizing(mint) = &mut self.phase else { return };
        if mint.generation != generation || mint.step != MintStep::Access {
            return;
        }
        match grant {
            Grant::Access(bearer) => {
                // The rotation a 401 asked for handed back the token that was refused.
                if mint.rejected.as_ref() == Some(&bearer) {
                    return self.sign_in_required(remote::rejected_message(401, true), out);
                }
                let Some(remote) = &self.remote else { return };
                let op = self.ids.op();
                out.effects.push(remote::mint_effect(op, &remote.base_url, &remote.headers, &bearer));
                mint.step = MintStep::Posting { op, bearer };
            }
            Grant::SignedOut(reason) => self.sign_in_required(reason, out),
            Grant::Failed(reason) => self.mint_transient(now, reason, out),
        }
    }

    /// `POST /api/auth/ws-ticket` answered (or failed).
    fn mint_answered(&mut self, now: Millis, input: Input, out: &mut Output) {
        let Phase::Authorizing(mint) = &mut self.phase else { return };
        let MintStep::Posting { bearer, .. } = &mint.step else { return };
        let bearer = bearer.clone();
        let response = match input {
            Input::HttpDone { response, .. } => response,
            Input::HttpFailed { message, .. } => {
                return self.mint_transient(now, format!("ws-ticket: {message}"), out);
            }
            _ => return,
        };
        match rest::read_response(&response) {
            Ok(body) => match body.0.get("ticket").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                Some(ticket) => {
                    let ticket = Sensitive(ticket.to_owned());
                    self.dial_remote(now, ("ticket", ticket), out);
                }
                None => self.mint_transient(now, "Gateway did not return a WS ticket.".into(), out),
            },
            Err(RestError::Status { status: 401, .. }) if mint.rejected.is_none() => {
                // The gate never rotates a bearer itself: rotate once, then mint again.
                mint.rejected = Some(bearer.clone());
                mint.step = MintStep::Access;
                let generation = mint.generation;
                self.request_access(now, Waiter::Connect(generation), Some(bearer), out);
            }
            Err(RestError::Status { status: status @ (401 | 403), .. }) => {
                let rotated = mint.rejected.is_some();
                self.sign_in_required(remote::rejected_message(status, rotated), out);
            }
            Err(e) => self.mint_transient(now, format!("ws-ticket: {}", rest::brief(&e)), out),
        }
    }

    /// A mint failure that may pass: try again shortly, at most [`remote::MINT_ATTEMPTS`] times,
    /// then back off like any failed connection.
    fn mint_transient(&mut self, now: Millis, reason: String, out: &mut Output) {
        let Phase::Authorizing(mint) = &mut self.phase else { return };
        if mint.attempt >= remote::MINT_ATTEMPTS {
            return self.back_off(now, reason, out);
        }
        let timer = self.ids.timer();
        out.effects.push(Effect::TimerSet { timer, at: now.plus(remote::mint_retry_delay_ms(mint.attempt)) });
        mint.attempt += 1;
        mint.step = MintStep::Retry(timer);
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
    pub fn unwatch(&mut self, now: Millis, session_id: &str) -> Output {
        let mut out = Output::default();
        self.watched.remove(session_id);
        // Input for it no longer waits for a re-subscription this client will not make.
        if self.resuming.remove(session_id) {
            self.flush_unsent(now, &mut out);
        }
        // Parked frames are still live events of a session the caller had open: let them through.
        if let Some(frames) = self.parked.remove(session_id) {
            for frame in frames {
                out.events.push(GatewayEvent::Event { frame, replayed: false });
            }
        }
        out
    }

    /// Send a request. The answer arrives as [`GatewayEvent::Response`] or [`GatewayEvent::Failed`]
    /// (immediately, with [`CallFailure::NotReady`], when not connected). User input goes through
    /// [`Gateway::submit`] (journaled), and sessions are created with [`Gateway::create_session`]
    /// (`source: "gui"`), not through this.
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
    pub fn request(&mut self, now: Millis, request: RestRequest) -> (RestId, Output) {
        let mut rest = RestOutput::default();
        let id = self.rest.request(&mut self.ids, request, &mut rest);
        let mut out = Output::default();
        self.rest_output(now, rest, &mut out);
        (id, out)
    }

    /// Answer a server request on the current socket (first answer wins). Returns whether a
    /// frame was sent.
    pub fn respond(&mut self, id: &str, result: Result<Value, RpcError>) -> (bool, Output) {
        let mut out = Output::default();
        let Some(channel) = self.channel_mut() else { return (false, out) };
        let mut sent = hermes_proto::Output::default();
        let ok = channel.respond(id, result, &mut sent);
        out.absorb(sent.effects);
        (ok, out)
    }

    /// Decline a server request because its session is not shown (see `Channel::decline`).
    pub fn decline(&mut self, id: &str, message: &str) -> (bool, Output) {
        let mut out = Output::default();
        let Some(channel) = self.channel_mut() else { return (false, out) };
        let mut sent = hermes_proto::Output::default();
        let ok = channel.decline(id, message, &mut sent);
        out.absorb(sent.effects);
        (ok, out)
    }

    /// The open (or opening) socket's channel: server requests can arrive, and be answered,
    /// before `gateway.ready`.
    fn channel(&self) -> Option<&Channel> {
        match &self.phase {
            Phase::Ready { channel, .. } | Phase::Connecting { channel, .. } => Some(channel),
            _ => None,
        }
    }

    fn channel_mut(&mut self) -> Option<&mut Channel> {
        match &mut self.phase {
            Phase::Ready { channel, .. } | Phase::Connecting { channel, .. } => Some(channel),
            _ => None,
        }
    }

    /// Feed one driver input.
    pub fn handle(&mut self, now: Millis, input: Input) -> Output {
        let mut out = Output::default();
        if let Some(journal) = self.journal.as_mut().filter(|j| j.owns(&input)) {
            let mut j = JournalOutput::default();
            journal.handle(input, &mut j);
            self.journal_output(now, j, &mut out);
            return out;
        }
        if let Some(auth) = self.auth.as_mut().filter(|a| a.owns(&input)) {
            let mut a = AuthOutput::default();
            auth.handle(now, &mut self.ids, input, &mut a);
            self.auth_output(now, a, &mut out);
            return out;
        }
        if self.mint_waits_for(&input) {
            if let Input::TimerFired { .. } = input {
                self.mint_retry(now, &mut out);
            } else {
                self.mint_answered(now, input, &mut out);
            }
            return out;
        }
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
            self.rest_output(now, rest, &mut out);
        }
        out
    }

    /// Whether the remote ticket mint waits for this input (its HTTP answer or retry timer).
    fn mint_waits_for(&self, input: &Input) -> bool {
        let Phase::Authorizing(mint) = &self.phase else { return false };
        match (&mint.step, input) {
            (MintStep::Posting { op, .. }, Input::HttpDone { op: o, .. } | Input::HttpFailed { op: o, .. }) => op == o,
            (MintStep::Retry(timer), Input::TimerFired { timer: t }) => timer == t,
            _ => false,
        }
    }

    /// The mint's retry delay passed: a fresh attempt, with its own rotation allowance.
    fn mint_retry(&mut self, now: Millis, out: &mut Output) {
        let Phase::Authorizing(mint) = &mut self.phase else { return };
        mint.rejected = None;
        mint.step = MintStep::Access;
        let generation = mint.generation;
        self.request_access(now, Waiter::Connect(generation), None, out);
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
            // The core logs through the `tracing` facade only; the platform installs the writer.
            tracing::info!(status = ?status, "gateway");
            self.status = status.clone();
            out.events.push(GatewayEvent::Status(status));
        }
    }

    fn fail(&mut self, reason: String, out: &mut Output) {
        self.phase = Phase::Failed;
        let mut rest = RestOutput::default();
        self.rest.stop(&mut rest);
        // Nothing waits on the sign-in once every call ended.
        out.effects.extend(rest.effects);
        out.events.extend(rest.done.into_iter().map(|(id, result)| GatewayEvent::Rest { id, result }));
        self.set_status(Status::Failed { reason }, out);
    }

    fn discover(&mut self, now: Millis, out: &mut Output) {
        let Some(remote) = &self.remote else {
            self.look(now, out);
            self.set_status(Status::Discovering, out);
            return;
        };
        // A remote gateway is not discovered: its address is saved.
        self.rest.origin = Some(remote.base_url.clone());
        match remote.token.clone() {
            Some(token) => self.dial_remote(now, ("token", token), out),
            None => self.begin_mint(now, out),
        }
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

    fn next_conn(&mut self) -> ConnId {
        let conn = ConnId(self.next_conn);
        self.next_conn = self.next_conn.wrapping_add(1).max(1);
        conn
    }

    /// Open a local gateway's socket with its ticket subprotocol.
    fn dial(&mut self, now: Millis, url: String, ticket: Sensitive<String>, out: &mut Output) {
        let conn = self.next_conn();
        out.effects.push(Effect::WsOpen {
            conn,
            url,
            subprotocols: vec![GATEWAY_SUBPROTOCOL.to_owned()],
            secret_subprotocols: vec![Sensitive(format!("hermes-gateway-ticket.{}", ticket.0))],
            secret_query: Vec::new(),
            secret_headers: Vec::new(),
        });
        self.connecting(now, conn, self.config.channel.clone(), out);
    }

    /// Open a remote gateway's socket with `credential` (`token` or `ticket`) in its query. The
    /// server selects no subprotocol for it, so none is required.
    fn dial_remote(&mut self, now: Millis, credential: (&str, Sensitive<String>), out: &mut Output) {
        if self.remote.is_none() {
            return;
        }
        let conn = self.next_conn();
        let Some(remote) = &self.remote else { return };
        out.effects.push(remote::open_effect(conn, &remote.base_url, &remote.headers, credential));
        let mut channel = self.config.channel.clone();
        channel.required_subprotocol = None;
        self.connecting(now, conn, channel, out);
    }

    fn connecting(&mut self, now: Millis, conn: ConnId, config: ChannelConfig, out: &mut Output) {
        let ready_timer = self.ids.timer();
        out.effects.push(Effect::TimerSet { timer: ready_timer, at: now.plus(self.config.ready_timeout_ms) });
        let channel = Box::new(Channel::new(conn, config));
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

    /// Fail every outstanding caller request (replay and resume requests just vanish; a
    /// journaled input becomes uncertain).
    fn fail_requests(&mut self, out: &mut Output) {
        for (_, purpose) in std::mem::take(&mut self.requests) {
            match purpose {
                Purpose::Call { id, method } => {
                    out.events.push(GatewayEvent::Failed { id, method, failure: CallFailure::Disconnected });
                }
                Purpose::Submit { input_id } => {
                    let mut j = JournalOutput::default();
                    if let Some(journal) = &mut self.journal {
                        journal.unanswered(&input_id, "the connection was lost before its receipt".into(), &mut j);
                    }
                    out.events.extend(j.events.into_iter().map(GatewayEvent::Submission));
                }
                Purpose::Replay { .. } | Purpose::Resume { .. } => {}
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
                        // A local or SSH gateway was checked by `attach` (`session-authority-v1`).
                        // A remote one says so here: without the session authority (a standalone
                        // dashboard's legacy dispatcher) nothing honours `input_id`, so a retry
                        // would run a prompt twice. Refuse it instead of misbehaving.
                        if self.remote.is_some() && frame.payload.get("session_authority") != Some(&json!(true)) {
                            let reason = "this gateway does not run the session authority (a standalone \
                                          `hermes dashboard`?): this client needs `hermes gateway`"
                                .to_owned();
                            self.halt(now, &reason, out);
                            self.fail(reason, out);
                            return;
                        }
                        self.became_ready(now, out);
                    }
                    self.deliver_live(now, frame, out);
                }
                Event::Response { id, result, .. } => self.on_response(now, id, result, out),
                Event::Failed { id, cause, .. } => self.on_failed(now, id, cause, out),
                Event::ServerRequest { id, method, params, replayed } => {
                    if self.config.server_requests.as_ref().is_some_and(|handled| !handled.contains(&method)) {
                        // Another window attached to the session (Electron) may answer it: abstain
                        // with 4404 where the backend counts abstentions (it settles the request
                        // only once every viewer abstained); an older backend gets -32601, as
                        // Electron's channel answers a request it has no handler for.
                        let message = format!("no handler for server request: {method}");
                        tracing::warn!(method = %method, "no handler for this server request: declined");
                        let abstains = self.channel().is_some_and(|c| c.server_caps().declines_not_shown);
                        let (_, declined) = if abstains {
                            self.decline(&id, &message)
                        } else {
                            let error = RpcError { code: RpcError::METHOD_NOT_FOUND, message, data: None };
                            self.respond(&id, Err(error))
                        };
                        out.absorb(declined.effects);
                        continue;
                    }
                    out.events.push(GatewayEvent::ServerRequest { id, method, params, replayed });
                }
                Event::Disconnected { reason, by_heartbeat, code, refused, was_open } => {
                    match refused {
                        Some(401 | 403) if !was_open => {
                            self.refusals = self.refusals.saturating_add(1);
                            self.refused_since.get_or_insert(now);
                        }
                        _ => self.end_refusals(),
                    }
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
                    self.resuming.clear();
                    if let Some(verdict) = self.refused_for_good(now, refused) {
                        self.fail(verdict, out);
                    } else if !matches!(self.phase, Phase::Idle) {
                        self.back_off(now, reason, out);
                    }
                }
            }
        }
    }

    fn end_refusals(&mut self) {
        self.refusals = 0;
        self.refused_since = None;
    }

    /// The reason to stop, once the refusals in a row reach their count and have lasted long
    /// enough that no restart explains them.
    fn refused_for_good(&self, now: Millis, refused: Option<u16>) -> Option<String> {
        let status = refused?;
        let lasted = self.refused_since.map_or(0, |since| now.since(since));
        if self.refusals < self.config.refusal_limit.max(1) || lasted < self.config.refusal_window_ms {
            return None;
        }
        let minutes = lasted / 60_000;
        let token = self.remote.as_ref().is_some_and(|r| r.token.is_some());
        Some(if token {
            format!(
                "the gateway refused this connection {} times over {minutes} minutes (HTTP {status}): \
                 the saved token may be wrong (update it in the Electron app), then connect again",
                self.refusals
            )
        } else {
            format!(
                "the gateway refused this client {} times over {minutes} minutes (HTTP {status}): \
                 connect again",
                self.refusals
            )
        })
    }

    fn became_ready(&mut self, now: Millis, out: &mut Output) {
        let Phase::Connecting { channel, ready_timer } = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        out.effects.push(Effect::TimerCancel { timer: ready_timer });
        self.end_refusals();
        self.phase = Phase::Ready { channel, since: now };
        self.set_status(Status::Ready, out);
        let sessions: Vec<(String, Watch)> = self.watched.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        self.resuming = sessions.iter().map(|(s, _)| s.clone()).collect();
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
        // Input journaled while disconnected goes out now (for sessions not being re-subscribed).
        self.flush_unsent(now, out);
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
                // Unsubscribed until the resume answers: input for it waits (the gateway admits
                // input only from a session's viewer).
                self.resuming.insert(session_id.clone());
                self.resume(now, session_id, false, out);
                return;
            }
            if frame.seq.is_some()
                && let Some(parked) = self.parked.get_mut(&session_id)
            {
                parked.push(frame);
                return;
            }
            // The session's numbering restarted (the backend restarted): `dispatch` reports the
            // gap; re-subscribe for the full snapshot, as after any other gap. (Even with a resume
            // in flight: that one may be a caught-up one, without the transcript.)
            let restarted = frame.seq.is_some()
                && self.watched.get(&session_id).and_then(|w| w.cursor.as_ref()).is_some_and(
                    |c| matches!((&c.epoch, &frame.replay_epoch), (Some(known), Some(now)) if known != now),
                );
            self.dispatch(frame, false, out);
            if restarted {
                self.resuming.insert(session_id.clone());
                self.resume(now, session_id, false, out);
            }
            return;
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

    fn gone(&mut self, now: Millis, session_id: &str, out: &mut Output) {
        self.watched.remove(session_id);
        // Input journaled for it no longer waits: the gateway's answer to it is final.
        self.resumed_or_dropped(now, session_id, out);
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
            Purpose::Submit { input_id } => self.submit_answered(now, &input_id, result, out),
            Purpose::Replay { session_id } => {
                if !self.watched.contains_key(&session_id) {
                    return; // unwatched meanwhile
                }
                match result {
                    Err(e) if is_not_found(&e) => self.gone(now, &session_id, out),
                    Err(_) => {
                        // Replay is best effort: what was missed is unknown, so say so (the
                        // caller re-reads the session from the full snapshot the resume brings),
                        // let parked frames through, and still subscribe.
                        out.events.push(GatewayEvent::ReplayGap { session_id: session_id.clone(), truncated: false });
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
            Purpose::Resume { session_id } => {
                match result {
                    Ok(snapshot) => self.on_resumed(session_id.clone(), snapshot, out),
                    Err(e) if is_not_found(&e) => self.gone(now, &session_id, out),
                    Err(e) => out.events.push(GatewayEvent::ResumeFailed {
                        session_id: session_id.clone(),
                        error: format!("{} {}", e.code, e.message),
                    }),
                }
                self.resumed_or_dropped(now, &session_id, out);
            }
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
            // A replay that timed out, like one refused, leaves what was missed unknown: say so (the
            // caller re-reads the session from the full snapshot the resume brings), let the
            // parked frames through, and still re-subscribe. On a disconnect the whole connection
            // is being torn down; the next one replays.
            Purpose::Replay { session_id } => {
                if matches!(cause, FailCause::TimedOut { .. }) && self.watched.contains_key(&session_id) {
                    out.events.push(GatewayEvent::ReplayGap { session_id: session_id.clone(), truncated: false });
                    self.release(&session_id, out);
                    self.resume(now, session_id, false, out);
                }
            }
            Purpose::Resume { session_id } => {
                if matches!(cause, FailCause::TimedOut { .. }) && self.watched.contains_key(&session_id) {
                    out.events.push(GatewayEvent::ResumeFailed {
                        session_id: session_id.clone(),
                        error: format!("{cause:?}"),
                    });
                }
                self.resumed_or_dropped(now, &session_id, out);
            }
            Purpose::Submit { input_id } => {
                let reason = match cause {
                    FailCause::TimedOut { after_ms } => format!("no receipt within {} s", after_ms / 1000),
                    FailCause::Disconnected => "the connection was lost before its receipt".into(),
                };
                self.submit_unanswered(now, &input_id, reason, out);
            }
        }
    }
}

#[cfg(test)]
mod tests;
