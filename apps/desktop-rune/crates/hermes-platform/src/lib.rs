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
//! Fase 0 defines the WebSocket, timer and ticket effects the gateway channel needs. HTTP,
//! shared stores, secrets, audio and PTY effects join as their phases start (plan §2.4).

use std::fmt;

/// Monotonic time in milliseconds, supplied by the driver with every input.
///
/// The core never reads a clock itself: `std::time::Instant` panics on
/// `wasm32-unknown-unknown`, and a supplied clock keeps tests deterministic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Millis(pub u64);

impl Millis {
    pub const fn add(self, ms: u64) -> Millis {
        Millis(self.0.saturating_add(ms))
    }

    /// Milliseconds since `earlier`, or zero if `earlier` is in the future.
    pub const fn since(self, earlier: Millis) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u32);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}#{}", stringify!($name), self.0)
            }
        }
    };
}

id_type!(
    /// One WebSocket connection, chosen by the core. A reconnect uses a new id, so late inputs
    /// from a dead socket can be told apart and ignored.
    ConnId
);
id_type!(
    /// One timer, chosen by the core.
    TimerId
);
id_type!(
    /// One ticket mint (and later one HTTP request), chosen by the core.
    RequestId
);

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
    /// One profile, as `hermes gateway attach` mints.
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
    /// Open a WebSocket. Answer with [`Input::WsOpened`] or [`Input::WsFailed`].
    WsOpen { conn: ConnId, url: String, subprotocols: Vec<String> },
    /// Send one text frame on an open socket.
    WsSendText { conn: ConnId, text: String },
    /// Close a socket. No input follows for this connection.
    WsClose { conn: ConnId, code: u16, reason: String },
    /// Fire [`Input::TimerFired`] at `at` (or as soon as possible after). Setting an id that is
    /// already armed re-arms it.
    TimerSet { timer: TimerId, at: Millis },
    /// Disarm a timer. A cancelled timer never fires.
    TimerCancel { timer: TimerId },
    /// Mint a gateway ticket. Answer with [`Input::TicketMinted`] or [`Input::TicketFailed`].
    MintTicket { request: RequestId, ticket: TicketRequest },
}

/// Something that happened, reported by the driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// The socket opened; `protocol` is the subprotocol the server selected.
    WsOpened { conn: ConnId, protocol: Option<String> },
    /// One text frame arrived.
    WsText { conn: ConnId, text: String },
    /// The peer closed the socket (or it dropped); `code` is absent when no close frame arrived.
    WsClosed { conn: ConnId, code: Option<u16>, reason: String },
    /// Opening or using the socket failed before or without a close frame.
    WsFailed { conn: ConnId, message: String },
    /// A timer the core set is due.
    TimerFired { timer: TimerId },
    /// A ticket was minted.
    TicketMinted { request: RequestId, ticket: String },
    /// A ticket could not be minted.
    TicketFailed { request: RequestId, reason: String },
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
        assert_eq!(Millis(u64::MAX).add(1), Millis(u64::MAX));
    }
}
