//! A saved remote gateway (`kind: remote` / `cloud` in `gateway-connections.json`): reached by
//! URL, without `hermes gateway attach` (Electron `connection-config.ts`, `remote-ws-headers.ts`,
//! `oauth-rest-request.ts`).
//!
//! - **Token mode**: the WebSocket is `ws(s)://<host><prefix>/api/ws?token=<token>`
//!   (`buildGatewayWsUrl`); REST sends `X-Hermes-Session-Token`.
//! - **OAuth mode**: before every dial a one-use ticket is minted with
//!   `POST <base>/api/auth/ws-ticket` and an `Authorization: Bearer` access token, and the socket is
//!   `.../api/ws?ticket=<ticket>` (`buildGatewayWsUrlWithTicket`); REST sends the bearer. A 401 on
//!   the mint earns one forced rotation of the access token and one more mint; a second 401, or a
//!   403, means the sign-in is not accepted ([`crate::Status::SignInRequired`]). Other failures
//!   are retried twice, after 250 and 750 ms (`withTransientRetries`), then the connection backs
//!   off like any other.
//! - Either way the saved connection's extra headers ride on every request and on the upgrade,
//!   and no subprotocol is offered: the renderer opens a plain `new WebSocket(url)`, and the
//!   gateway selects none for a query credential. No `Origin` header either (the server's origin
//!   gate admits a missing one; Electron's renderer sends a non-web origin it also admits).
//!
//! The credentials never appear in a URL the core builds: they travel as
//! [`Effect::WsOpen`]'s `secret_query` and secret headers.

use crate::oauth::TokenSet;
use hermes_platform::{Effect, HttpMethod, Sensitive};
use url::Url;

/// Attempts of one ticket mint before the connection backs off (`withTransientRetries`).
pub const MINT_ATTEMPTS: u32 = 3;
/// Deadline of `POST /api/auth/ws-ticket`.
pub const MINT_TIMEOUT_MS: u64 = 8_000;
/// The header that carries a token-mode session token on REST calls.
pub const SESSION_TOKEN_HEADER: &str = "X-Hermes-Session-Token";

/// The delay before mint attempt `attempt + 1` (1-based `attempt`).
pub(crate) const fn mint_retry_delay_ms(attempt: u32) -> u64 {
    if attempt <= 1 { 250 } else { 750 }
}

/// How a remote gateway authenticates.
#[derive(Clone, Debug, PartialEq)]
pub enum RemoteAuth {
    /// A static dashboard session token.
    Token(Sensitive<String>),
    /// An OAuth sign-in of saved connection `connection`, kept in the machine's shared token store
    /// (`gateway-connection-tokens.json`). `tokens`: the set read with the target (only when this
    /// URL issued it); `None`: signed out.
    OAuth { connection: String, tokens: Option<TokenSet> },
}

/// Where and how to reach a remote gateway.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteTarget {
    /// The normalized base URL (`http(s)://host[:port][/prefix]`): everything goes here and
    /// nowhere else.
    base_url: String,
    /// The saved extra headers (such as an access proxy's service token).
    headers: Vec<(String, Sensitive<String>)>,
    auth: RemoteAuth,
}

impl RemoteTarget {
    /// `base_url` must be a normalized remote base URL (the store's `normalizeRemoteBaseUrl`):
    /// `http` or `https`, no query or fragment, no trailing slash, in its canonical spelling (lower
    /// case scheme and host), so that what is checked is what is dialed. Credentials in the URL
    /// itself are refused (Electron's `joinBackendApiUrl` refuses them too): use a header.
    pub fn new(
        base_url: &str,
        headers: Vec<(String, Sensitive<String>)>,
        auth: RemoteAuth,
    ) -> Result<RemoteTarget, String> {
        let parsed = Url::parse(base_url).map_err(|e| format!("invalid gateway URL: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
            return Err("a remote gateway URL must be http:// or https:// with a host".into());
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("a remote gateway URL must not carry credentials; save them as a header".into());
        }
        if parsed.query().is_some()
            || parsed.fragment().is_some()
            || base_url.ends_with('/')
            || parsed.as_str().trim_end_matches('/') != base_url
        {
            return Err(
                "a remote gateway URL must be normalized (canonical, no query, fragment or trailing slash)".into()
            );
        }
        if let RemoteAuth::Token(token) = &auth
            && token.0.trim().is_empty()
        {
            return Err("a token-mode remote gateway needs its session token".into());
        }
        Ok(RemoteTarget { base_url: base_url.to_owned(), headers, auth })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn auth(&self) -> &RemoteAuth {
        &self.auth
    }

    pub(crate) fn into_parts(self) -> (String, Vec<(String, Sensitive<String>)>, RemoteAuth) {
        (self.base_url, self.headers, self.auth)
    }
}

/// `ws(s)://<host><prefix>/api/ws`, without its credential.
pub(crate) fn ws_url(base_url: &str) -> String {
    match base_url.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => format!("wss://{rest}/api/ws"),
        Some((_, rest)) => format!("ws://{rest}/api/ws"),
        None => format!("{base_url}/api/ws"),
    }
}

/// The REST headers of a token-mode connection: its extra headers, then the session token.
pub(crate) fn token_headers(
    headers: &[(String, Sensitive<String>)],
    token: &Sensitive<String>,
) -> Vec<(String, Sensitive<String>)> {
    let mut all = headers.to_vec();
    all.push((SESSION_TOKEN_HEADER.into(), token.clone()));
    all
}

/// `POST <base>/api/auth/ws-ticket` with `bearer`.
pub(crate) fn mint_effect(
    op: hermes_platform::OpId,
    base_url: &str,
    headers: &[(String, Sensitive<String>)],
    bearer: &Sensitive<String>,
) -> Effect {
    let url = crate::oauth::flow::endpoint(base_url, "/api/auth/ws-ticket");
    let request = crate::oauth::json_request(HttpMethod::Post, url, headers, Some(bearer), None, MINT_TIMEOUT_MS);
    Effect::Http { op, request }
}

/// The open-socket effect for a remote gateway: credential in the query, extra headers on the
/// upgrade, no subprotocol.
pub(crate) fn open_effect(
    conn: hermes_platform::ConnId,
    base_url: &str,
    headers: &[(String, Sensitive<String>)],
    credential: (&str, Sensitive<String>),
) -> Effect {
    Effect::WsOpen {
        conn,
        url: ws_url(base_url),
        subprotocols: Vec::new(),
        secret_subprotocols: Vec::new(),
        secret_query: vec![(credential.0.to_owned(), credential.1)],
        secret_headers: headers.to_vec(),
    }
}

/// The wording for a refused sign-in (`oauthTicketFailureAuthMessage`, `gatewayTicketFailure`).
pub(crate) fn rejected_message(status: u16, rotated: bool) -> String {
    if status == 401 && rotated {
        "The gateway refused this app's sign-in even after renewing it: sign out and sign in again.".into()
    } else if status == 403 {
        "The gateway refused this sign-in (403): the account may not have access to it.".into()
    } else {
        "Your sign-in to this gateway expired: sign in again.".into()
    }
}

#[cfg(test)]
mod tests;
