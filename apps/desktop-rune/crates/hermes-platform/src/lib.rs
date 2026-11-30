//! The contract between Hermes' portable core and its per-platform drivers.
//!
//! The core (`crates/*`) never performs IO and never runs an async runtime. Its state machines
//! take an [`Input`] plus the current [`Millis`] and return [`Effect`]s. A driver
//! (`platform/native` on desktop, `platform/web` in the browser, later mobile) executes each
//! effect with whatever the platform offers (tokio + tungstenite, `web_sys::WebSocket`, ...) and
//! feeds what happens back in as inputs.
//!
//! Keeping async out of the core sidesteps the `Send` / `!Send` split between tokio and
//! `web_sys`, and makes every protocol rule testable with plain values and a fake clock.
//!
//! Fase 0 defined the WebSocket, timer and ticket effects the gateway channel needs; Fase 1 adds
//! HTTP ([`http`]), what an OAuth sign-in needs from the platform (a loopback listener for the
//! redirect and the system browser, RFC 8252, and the shared sign-in store), and a small durable
//! key-value store of the app's own (`KvPut` / `KvDelete` / `KvList`: files natively, IndexedDB
//! on the web) for state that must survive a crash, such as the input journal. Audio and PTY
//! effects join as their phases start (plan §2.4).
//!
//! # Ids
//!
//! [`ConnId`], [`TimerId`] and [`OpId`] are chosen by the core and **never reused**. A reconnect
//! opens a new [`ConnId`], so inputs that a driver reports late for a dead socket can be told
//! apart. Drivers may deliver a [`Input::TimerFired`] that was already queued when the timer was
//! cancelled or re-armed; owners must ignore fires for timers they no longer hold.

use std::fmt;

pub mod http;

pub use http::{HttpFailure, HttpMethod, HttpRequest, HttpResponse};

/// Time in milliseconds, supplied by the driver with every input.
///
/// The core never reads a clock itself: `std::time::Instant` panics on
/// `wasm32-unknown-unknown`, and a supplied clock keeps tests deterministic.
///
/// The clock must be monotonic **and keep advancing while the machine sleeps**, so that a gap
/// after a laptop wakes up is visible (the gateway heartbeat's stall detection depends on it).
/// `std::time::Instant` does not qualify everywhere: it stops during sleep on macOS
/// (`CLOCK_UPTIME_RAW`) and Linux (`CLOCK_MONOTONIC`). Drivers use a suspend-aware source:
/// Darwin's `CLOCK_MONOTONIC` on Apple platforms (unlike Linux's, it counts sleep),
/// `CLOCK_BOOTTIME` on Linux and Android, `QueryPerformanceCounter` (what `Instant` is there) or
/// `QueryInterruptTime` on Windows, and `performance.now()` in browsers. The native driver's is
/// `hermes_native::Clock`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Millis(pub u64);

impl Millis {
    /// `self` plus `ms`, saturating.
    pub const fn plus(self, ms: u64) -> Millis {
        Millis(self.0.saturating_add(ms))
    }

    /// Milliseconds since `earlier`, or zero if `earlier` is in the future.
    pub const fn since(self, earlier: Millis) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

/// One WebSocket connection. Owners allocate these from 1 up and never reuse one; 0 is reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnId(pub u32);

/// One timer.
///
/// The high 32 bits name the owner's namespace: a gateway channel uses its [`ConnId`] there
/// (see [`TimerId::scoped`]), so timers of different connections can never collide. Owners that
/// are not tied to a connection use namespace 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimerId(pub u64);

impl TimerId {
    /// Timer `seq` in the namespace of `scope`.
    pub const fn scoped(scope: u32, seq: u32) -> TimerId {
        TimerId(((scope as u64) << 32) | seq as u64)
    }

    /// The namespace half.
    pub const fn scope(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

/// One asynchronous operation the core asked a driver for (a discovery, a ticket mint, an HTTP
/// request). Not a JSON-RPC request id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpId(pub u64);

impl fmt::Display for ConnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "conn#{}", self.0)
    }
}

/// A value that must never appear in logs: `Debug` and `Display` print `<redacted>`.
///
/// Gateway tickets are single-use, but they grant a session while they live, and effects and
/// inputs get logged.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Sensitive<T>(pub T);

impl<T> fmt::Debug for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<T> fmt::Display for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The text of one WebSocket frame. It prints as its length only: frames carry prompts,
/// transcripts, approvals and answers, and effects and inputs get logged. Read it through
/// `Deref` (`&frame` is a `&str`) or `.0`.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Frame(pub String);

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Frame(<{} bytes>)", self.0.len())
    }
}

impl std::ops::Deref for Frame {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Frame {
    fn from(text: String) -> Frame {
        Frame(text)
    }
}

impl From<&str> for Frame {
    fn from(text: &str) -> Frame {
        Frame(text.to_owned())
    }
}

/// The bytes of one binary WebSocket frame; prints as its length only, like [`Frame`].
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct FrameBytes(pub Vec<u8>);

impl fmt::Debug for FrameBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FrameBytes(<{} bytes>)", self.0.len())
    }
}

impl std::ops::Deref for FrameBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for FrameBytes {
    fn from(bytes: Vec<u8>) -> FrameBytes {
        FrameBytes(bytes)
    }
}

/// What a gateway ticket may be used for (`gateway/runtime_bootstrap.py`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TicketPurpose {
    /// The WebSocket on `/api/ws`.
    Interactive,
    /// One local REST request (`X-Hermes-Gateway-Ticket`).
    NativeHttp,
    /// `POST /api/profiles`.
    NativeProfileCreate,
    /// `PATCH` / `DELETE /api/profiles/<name>`.
    NativeProfileRegistry,
}

impl TicketPurpose {
    /// The purpose's wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            TicketPurpose::Interactive => "interactive",
            TicketPurpose::NativeHttp => "native-http",
            TicketPurpose::NativeProfileCreate => "native-profile-create",
            TicketPurpose::NativeProfileRegistry => "native-profile-registry",
        }
    }
}

/// Which profiles a ticket opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TicketScope {
    /// The profile the ticket issuer runs in (`tickets --serve` asked without a `profile`).
    Launch,
    /// The named profile (as `GET /api/profiles` lists it; the root profile is `default`).
    Profile(String),
    /// Every profile the gateway serves; each frame then names its profile. Bot Mode needs this
    /// (minted by `hermes gateway tickets --serve`).
    Host,
}

/// A ticket the core asks the driver to mint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TicketRequest {
    pub purpose: TicketPurpose,
    pub scope: TicketScope,
}

/// Something the core asks the driver to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Open a WebSocket offering `subprotocols` followed by `secret_subprotocols` (such as
    /// `hermes-gateway-ticket.<ticket>`), with `secret_query` appended to `url`'s query
    /// (form-encoded, such as a remote gateway's `?token=` / `?ticket=`) and `secret_headers` on
    /// the upgrade request (a saved connection's extra headers). `url` itself never carries a
    /// credential. No `Origin` header. Answer with [`Input::WsOpened`], or with
    /// [`Input::WsFailed`] / [`Input::WsRefused`] / [`Input::WsClosed`] if it never opens.
    WsOpen {
        conn: ConnId,
        url: String,
        subprotocols: Vec<String>,
        secret_subprotocols: Vec<Sensitive<String>>,
        secret_query: Vec<(String, Sensitive<String>)>,
        secret_headers: Vec<(String, Sensitive<String>)>,
    },
    /// Send one text frame on an open socket.
    WsSendText { conn: ConnId, text: Frame },
    /// Close a socket. No further input is expected for this connection; any that arrives is
    /// ignored.
    WsClose { conn: ConnId, code: u16, reason: String },
    /// Fire [`Input::TimerFired`] at `at` (or as soon as possible after).
    TimerSet { timer: TimerId, at: Millis },
    /// Disarm a timer. A fire already queued may still arrive; owners ignore it.
    TimerCancel { timer: TimerId },
    /// Mint a gateway ticket. Answer with [`Input::TicketMinted`] or [`Input::TicketFailed`].
    MintTicket { op: OpId, ticket: TicketRequest },
    /// Find the gateway to dial (natively `hermes gateway attach --json`, locally or over SSH;
    /// in a browser, the page's own origin). `start`: start one when none is running. Answer with
    /// [`Input::Discovered`] or [`Input::DiscoverFailed`]; drivers also open their ticket channel
    /// here, since a ticket must come from the instance that was discovered.
    Discover { op: OpId, start: bool },
    /// Send one HTTP request (see [`http`]). Answer with [`Input::HttpDone`] or
    /// [`Input::HttpFailed`].
    Http { op: OpId, request: HttpRequest },
    /// Listen on an ephemeral port of `127.0.0.1` for an OAuth redirect (RFC 8252 §7.3). Answer
    /// with [`Input::LoopbackListening`] (or [`Input::LoopbackFailed`]), then one
    /// [`Input::LoopbackRequest`] per request the browser sends, each answered with a page that
    /// only says the sign-in may continue in the app, until [`Effect::LoopbackClose`].
    LoopbackListen { op: OpId },
    /// Stop listening. No further input arrives for this listener.
    LoopbackClose { op: OpId },
    /// Open `url` in the system browser (a sign-in page; it carries the sign-in's `state`).
    /// Answer only on failure, with [`Input::BrowserFailed`].
    OpenBrowser { op: OpId, url: Sensitive<String> },
    /// Read saved connection `connection`'s OAuth sign-in from the machine's shared token store,
    /// only as issued by the URL the connection names now. Answer with [`Input::SignInRead`].
    ReadSignIn { op: OpId, connection: String },
    /// Change saved connection `connection`'s sign-in in the shared store. Answer with
    /// [`Input::SignInWritten`]. Writes of one connection land in the order they were asked for.
    WriteSignIn { op: OpId, connection: String, write: SignInWrite },
    /// Store `value` under `key` in the app's durable store `store`, replacing what was there.
    /// Answer with [`Input::KvDone`] only once the value is durable (it survives the app being
    /// killed right after). Operations on one store complete in the order they were asked for.
    KvPut { op: OpId, store: String, key: String, value: Sensitive<Vec<u8>> },
    /// Remove `key` from `store` (absent is fine). Answer with [`Input::KvDone`].
    KvDelete { op: OpId, store: String, key: String },
    /// Every key and value of `store`. Answer with [`Input::KvListed`].
    KvList { op: OpId, store: String },
}

/// A change to a saved connection's OAuth sign-in. Sets are the store's JSON text (camelCase
/// `NativeTokenSet`); `issued_by` is the gateway URL they came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInWrite {
    /// A completed sign-in: refused when the connection names another URL now.
    SignedIn { tokens: Sensitive<String>, issued_by: String },
    /// A rotation of the set whose access token is `replaces`: lands only while the store holds
    /// that one (other apps write the same store).
    Rotated { tokens: Sensitive<String>, replaces: Sensitive<String>, issued_by: String },
    /// The gateway ended the sign-in whose access token is `rejected`: forgotten only while the
    /// store holds that one.
    Dropped { rejected: Sensitive<String> },
    /// The user signed out.
    SignedOut,
}

/// A store's keys and values, as [`Input::KvListed`] reports them.
pub type KvEntries = Vec<(String, Sensitive<Vec<u8>>)>;

/// What a [`SignInWrite`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInStored {
    Landed,
    /// The store holds another set (or none) than the write expected: nothing was written. The
    /// store's set, as JSON text.
    Superseded(Sensitive<Option<String>>),
}

/// Why discovery failed, as far as retrying is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoverFailure {
    /// Worth trying again later (gateway starting, draining, timed out, briefly unreachable).
    Retryable,
    /// Retrying will not help until something changes (no `hermes` CLI, an install too old for
    /// the protocol, a conflicting supervisor): tell the user.
    Permanent,
    /// An update owns the Hermes install (`.hermes-update-in-progress`, or the CLI's own
    /// `update_paused` fence): nothing may start or restart a local gateway until it finishes.
    /// Look again soon, without backing off; the reason is the text to show while waiting.
    UpdateInProgress,
}

/// Why a ticket was not minted, as far as asking again is concerned (the error codes of
/// `hermes gateway tickets --serve`, `gateway-ssh-clients.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketFailure {
    /// The request itself is refused (`invalid_request`, `unsupported_purpose`,
    /// `unknown_profile`): asking again will not help.
    Refused,
    /// The profile exists but the gateway does not serve it (`profile_not_served`); right after a
    /// profile is created or renamed, it may shortly. The ticket channel is still good.
    ProfileNotServed,
    /// The ticket channel failed or has none, or the gateway behind it stopped or was replaced
    /// (`ticket_unavailable`, a broken or silent channel): discover the gateway again.
    Unavailable,
}

/// Something that happened, reported by the driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// The socket opened; `protocol` is the subprotocol the server selected.
    WsOpened { conn: ConnId, protocol: Option<String> },
    /// One text frame arrived.
    WsText { conn: ConnId, text: Frame },
    /// One binary frame arrived (the gateway may send UTF-8 JSON in binary frames).
    WsBinary { conn: ConnId, bytes: FrameBytes },
    /// The peer closed the socket, or it dropped; `code` is absent when no close frame arrived.
    /// May arrive before [`Input::WsOpened`] when the handshake is refused.
    WsClosed { conn: ConnId, code: Option<u16>, reason: String },
    /// Opening or using the socket failed without a close frame.
    WsFailed { conn: ConnId, message: String },
    /// The gateway refused the upgrade with this HTTP status (it refuses before accepting, so its
    /// close code, 4403 or 1013, arrives as a 403).
    WsRefused { conn: ConnId, status: u16 },
    /// A timer the core set is due (or was, before it was cancelled: see the module docs).
    TimerFired { timer: TimerId },
    /// A ticket was minted.
    TicketMinted { op: OpId, ticket: Sensitive<String> },
    /// A ticket could not be minted.
    TicketFailed { op: OpId, reason: String, failure: TicketFailure },
    /// The gateway was found: its WebSocket URL, the origin of its HTTP API, and the identity of
    /// the instance behind it.
    Discovered { op: OpId, url: String, api_origin: String, instance_id: String },
    /// No gateway could be found (or started).
    DiscoverFailed { op: OpId, reason: String, failure: DiscoverFailure },
    /// An HTTP request got a response (any status).
    HttpDone { op: OpId, response: HttpResponse },
    /// An HTTP request got no response.
    HttpFailed { op: OpId, failure: HttpFailure, message: String },
    /// The loopback listener is up on `127.0.0.1:<port>`.
    LoopbackListening { op: OpId, port: u16 },
    /// A request reached the loopback listener: its request target (path and query), which may
    /// carry an authorization code.
    LoopbackRequest { op: OpId, target: Sensitive<String> },
    /// The loopback listener could not start, or stopped by itself.
    LoopbackFailed { op: OpId, message: String },
    /// The system browser could not be opened.
    BrowserFailed { op: OpId, message: String },
    /// The stored sign-in (JSON text; `None`: none for the URL the connection names), or why it
    /// could not be read.
    SignInRead {
        op: OpId,
        result: Result<Sensitive<Option<String>>, String>,
        /// Why the store cannot take a write now (a newer Hermes wrote it), if it cannot: a renewal
        /// must not spend the refresh token then, because its rotation could not be saved and the
        /// other apps would replay the dead one.
        read_only: Option<String>,
    },
    /// What a [`Effect::WriteSignIn`] found, or why nothing was written (the message is for the
    /// user: a re-pointed connection, a busy store).
    SignInWritten { op: OpId, result: Result<SignInStored, String> },
    /// A [`Effect::KvPut`] or [`Effect::KvDelete`] is durable, or why it is not.
    KvDone { op: OpId, result: Result<(), String> },
    /// What a [`Effect::KvList`] found.
    KvListed { op: OpId, result: Result<KvEntries, String> },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purposes_use_the_gateway_wire_names() {
        let names: Vec<_> = [
            TicketPurpose::Interactive,
            TicketPurpose::NativeHttp,
            TicketPurpose::NativeProfileCreate,
            TicketPurpose::NativeProfileRegistry,
        ]
        .iter()
        .map(|p| p.as_str())
        .collect();
        assert_eq!(names, ["interactive", "native-http", "native-profile-create", "native-profile-registry"]);
    }

    #[test]
    fn millis_saturate_instead_of_wrapping() {
        assert_eq!(Millis(5).since(Millis(9)), 0);
        assert_eq!(Millis(u64::MAX).plus(1), Millis(u64::MAX));
    }

    #[test]
    fn scoped_timer_ids_never_collide_across_scopes() {
        assert_ne!(TimerId::scoped(1, 7), TimerId::scoped(2, 7));
        assert_eq!(TimerId::scoped(3, 9).scope(), 3);
    }

    #[test]
    fn tickets_never_reach_debug_output() {
        let input = Input::TicketMinted { op: OpId(1), ticket: Sensitive("t0p-secret".into()) };
        let effect = Effect::WsOpen {
            conn: ConnId(1),
            url: "ws://127.0.0.1/api/ws".into(),
            subprotocols: vec!["hermes-gateway-v1".into()],
            secret_subprotocols: vec![Sensitive("hermes-gateway-ticket.t0p-secret".into())],
            secret_query: vec![("token".into(), Sensitive("t0p-secret".into()))],
            secret_headers: vec![("CF-Access-Client-Secret".into(), Sensitive("t0p-secret".into()))],
        };
        let callback = Input::LoopbackRequest { op: OpId(2), target: Sensitive("/callback?code=t0p-secret".into()) };
        for text in [format!("{input:?}"), format!("{effect:?}"), format!("{callback:?}")] {
            assert!(!text.contains("t0p-secret"), "{text}");
            assert!(text.contains("<redacted>"));
        }
    }
}
