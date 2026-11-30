//! Desktop driver for the Hermes portable core (plan §2.4, `platform/native`).
//!
//! - [`Driver`] executes core [`Effect`]s with tokio: WebSockets (tokio-tungstenite), timers and
//!   ticket mints, and reports what happens as [`Input`]s on a channel.
//! - [`attach`] runs `hermes gateway attach --json` to find (or start) the local gateway.
//! - [`TicketServer`] keeps `hermes gateway tickets --serve --json` open and mints tickets over
//!   it, including the host-scope `interactive` ticket the WebSocket needs (one socket serves
//!   every profile, which Bot Mode relies on).
//! - [`store::Stores`] reads and writes the machine's shared stores (saved connections, their
//!   OAuth sign-ins, UI preferences) under the lock contract Electron and the Python server use.
//!
//! The same commands run unchanged over SSH for a VPS (`website/docs/developer-guide/
//! gateway-ssh-clients.md`); only how the process is spawned differs. That comes in Fase 1.
//!
//! Fase 0 caveat: [`Driver::now`] uses `std::time::Instant`, which stops while macOS and Linux
//! sleep; the suspend-aware clock `hermes_platform::Millis` asks for arrives with Fase 1.

mod attach;
mod driver;
pub mod store;
mod tickets;

pub use attach::{ATTACH_TIMEOUT, Attach, AttachError, Endpoint, HermesCommand, attach, attach_within};
pub use driver::{CONNECT_TIMEOUT, Driver};
pub use tickets::{HELLO_TIMEOUT, MINT_TIMEOUT, Probe, TicketError, TicketServer};

pub use hermes_platform::{Effect, Input};
