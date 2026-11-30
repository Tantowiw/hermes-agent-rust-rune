//! OAuth sign-in to a remote gateway, the system-browser way (RFC 8252: loopback redirect + PKCE),
//! and the access token's upkeep.
//!
//! - [`flow`]: the pure rules (PKCE S256, `state`, URLs, the loopback callback, token sets);
//! - [`login`]: one sign-in as a state machine (status probe, loopback listener, browser, code
//!   exchange);
//! - [`session`]: the sign-in a gateway holds: one renewal at a time, read from the machine's
//!   shared token store first, a forced rotation for an access token the gateway rejected, and
//!   conditional writes back to the store ([`hermes_platform::Effect::WriteSignIn`]).
//!
//! Electron's references are `native-oauth.ts`, `native-oauth-login.ts`, `native-access-token.ts`
//! and `oauth-rest-request.ts`; the Python twin is `hermes_cli/gateway_connections_oauth.py`. The
//! embedded login window and its cookie jar have no counterpart here (plan §1.3, §8): the system
//! browser is the only way to sign in, so a gateway that does not advertise `native_pkce` cannot
//! be signed in to from this client.
//!
//! Tokens and the refresh token only ever go to the gateway that issued them: every request built
//! here targets [`session::Auth`]'s base URL, which a sign-in is bound to for its whole life.

pub mod flow;
pub(crate) mod login;
pub(crate) mod session;

pub use flow::{LoginSeed, TokenSet};

use hermes_platform::{HttpMethod, HttpRequest, Millis, Sensitive};
use serde_json::Value;

/// Maps the driver's [`Millis`] to Unix time, for token expiries (`expiresAt` is Unix seconds).
/// The driver's clock keeps counting through sleep, so one anchor stays right; re-anchor with
/// [`crate::Gateway::set_wall_clock`] when the system clock is known to have been adjusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallClock {
    /// A moment on the driver's clock...
    pub at: Millis,
    /// ...and the Unix time then, in milliseconds.
    pub unix_ms: u64,
}

impl WallClock {
    /// Unix seconds at `now`.
    pub fn unix_secs(&self, now: Millis) -> f64 {
        self.unix_ms.saturating_add(now.since(self.at)) as f64 / 1000.0
    }
}

/// How a sign-in went, for the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInEvent {
    /// The system browser shows the gateway's sign-in page; the app waits for its redirect.
    BrowserOpened,
    /// Signed in, and the sign-in landed in the shared token store.
    Done,
    /// The sign-in ended without tokens, or the store refused them (the connection was re-pointed
    /// meanwhile). The message is for the user.
    Failed { reason: String },
}

/// A JSON request to the gateway at `base_url` with the connection's extra headers (and a bearer
/// when given). `Content-Type: application/json` goes on every request, body or not, as
/// Electron's `fetchJson` sends it.
pub(crate) fn json_request(
    method: HttpMethod,
    url: String,
    headers: &[(String, Sensitive<String>)],
    bearer: Option<&Sensitive<String>>,
    body: Option<&Value>,
    timeout_ms: u64,
) -> HttpRequest {
    let mut secret_headers = headers.to_vec();
    if let Some(bearer) = bearer {
        secret_headers.push(("Authorization".into(), Sensitive(format!("Bearer {}", bearer.0))));
    }
    HttpRequest {
        method,
        url,
        headers: vec![("Content-Type".into(), "application/json".into())],
        secret_headers,
        body: body.map(|b| b.to_string().into_bytes()),
        timeout_ms,
    }
}
