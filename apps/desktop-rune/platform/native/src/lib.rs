//! Desktop driver for the Hermes portable core (plan §2.4, `platform/native`).
//!
//! - [`bridge`] runs the active connection's `Driver` + `Gateway` on a thread of its own for the
//!   app: model commands in, model events out, one UI wake per batch.
//! - [`Driver`] executes core [`Effect`]s with tokio: WebSockets (tokio-tungstenite), HTTP
//!   (reqwest, system trust store, no proxy, no redirects), timers and ticket mints, and reports
//!   what happens as [`Input`]s on a channel.
//! - [`attach`] runs `hermes gateway attach --json` to find (or start) the local gateway.
//! - [`TicketServer`] keeps `hermes gateway tickets --serve --json` open and mints tickets over
//!   it, including the host-scope `interactive` ticket the WebSocket needs (one socket serves
//!   every profile, which Bot Mode relies on).
//! - [`store::Stores`] reads and writes the machine's shared stores (saved connections, their
//!   OAuth sign-ins, UI preferences) under the lock contract Electron and the Python server use.
//!
//! - [`resolve_hermes_home`] and [`resolve_hermes`] find the machine's Hermes home and the
//!   `hermes` to run, the way Electron does; [`update_gate`] keeps discovery from starting
//!   anything while an update owns the install.
//! - [`Clock`] supplies `Millis` that keep counting while the machine sleeps.
//! - [`kv`] is the app's durable key-value store (the input journal lives there).
//! - [`logging`] writes `desktop.log` (rotated, redacted, never the WebSocket upgrade's trace) and
//!   records panics there.
//! - [`remote`] turns a saved remote connection into a `hermes_gateway::RemoteTarget`; the driver
//!   reads and writes its OAuth sign-in in the shared token store ([`Driver::with_stores`]), serves
//!   the sign-in's loopback redirect listener and opens the system browser ([`system_browser`]).
//!
//! The same commands run unchanged over SSH for a VPS ([`ssh`], `website/docs/developer-guide/
//! gateway-ssh-clients.md`, [`Driver::with_ssh`]): only how the process is spawned differs, plus
//! the probe of what the host supports and the forward of the gateway's loopback port.

mod attach;
pub mod bridge;
mod browser;
mod clock;
pub mod connection_test;
/// The gateway's local control socket (POSIX hosts with peer credentials).
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
pub mod control;
mod driver;
mod home;
mod http;
pub mod kv;
pub mod logging;
mod loopback;
pub mod remote;
mod resolve;
pub mod ssh;
pub mod store;
mod tickets;
pub mod update_check;
pub mod update_gate;
pub mod webapp;

pub use attach::{ATTACH_TIMEOUT, Attach, AttachError, Endpoint, HermesCommand, attach, attach_within};
pub use browser::{BrowserOpener, system_browser};
pub use clock::Clock;
pub use driver::{CONNECT_TIMEOUT, Driver};
pub use home::resolve_hermes_home;
pub use http::HTTP_CONNECT_TIMEOUT;
pub use resolve::{HermesSource, LocalFacts, ResolveError, ResolvedHermes, resolve_hermes, user_bin_launchers};
pub use tickets::{HELLO_TIMEOUT, MINT_TIMEOUT, Probe, TicketError, TicketServer};

pub use hermes_platform::{Effect, Input};
