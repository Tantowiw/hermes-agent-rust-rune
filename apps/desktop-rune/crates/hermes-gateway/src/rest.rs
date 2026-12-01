//! REST against the gateway's HTTP API (`hermes_cli/web_routers`).
//!
//! How a request is authenticated depends on the gateway ([`RestAuth`]): a local one (or one
//! reached over SSH) takes a one-use ticket per attempt; a remote one in token mode its session
//! token (`X-Hermes-Session-Token`); a remote one in OAuth mode the sign-in's access token
//! (`Authorization: Bearer`, see [`crate::oauth`]). Remote requests also carry the connection's
//! extra headers. Everything below about tickets applies to local gateways only.
//!
//! A bearer the auth gate refuses (its structured `{error: unauthenticated | session_expired,
//! reason}` 401, emitted before any route runs) is rotated once: the gate never rotates one
//! itself. The request is sent again with the new token only when that is provably safe, as
//! Electron's `shouldReplayAfterCookie401` decides: the refusal is the gate's and the request is a
//! `GET` or `HEAD`. Otherwise the 401 is the answer, and the next call uses the rotated token. A
//! route's own 401 (a gateway connection that is not signed in, a peer refusing) is just the
//! answer: it says nothing about this app's sign-in.
//!
//! A remote path may not leave the saved URL's path prefix (`/hermes/../other` on the same host is
//! another application).
//!
//! Every attempt mints its own ticket ([`Effect::MintTicket`], purpose and profile from
//! [`grant`]) and sends it once, in `X-Hermes-Gateway-Ticket`: a ticket authenticates exactly one
//! request (`gateway-ssh-clients.md` § Using an HTTP ticket). Nothing else ever holds it.
//!
//! The retry rule is the Electron transport's (`apps/desktop/electron/api-transport.ts`
//! `withRetry` / `shouldRetryRequest`), so nothing is ever submitted twice:
//!
//! - at most [`MAX_RETRIES`] retries, after 200 ms, then 400 ms (doubling, at most 2 s);
//! - a request that provably never reached the server ([`HttpFailure::Unreachable`]) is retried
//!   whatever its verb;
//! - a connection lost once the request may have gone out ([`HttpFailure::Dropped`]) is retried
//!   only for `GET`, `HEAD` and `OPTIONS`;
//! - a timeout, a TLS failure, and every HTTP status are never retried (a `401` may come from the
//!   route itself, after it ran).
//!
//! A ticket that cannot be minted because the ticket channel failed (or the gateway behind it was
//! replaced) is the Electron app's stale-descriptor case (`redialLocalGateway`): discover once
//! more, without starting a gateway, and try again. Nothing was sent, so any verb may. Calls that
//! need this share one discovery, the connection's own when one is in flight. A profile the
//! gateway does not serve yet (just created or renamed) is asked for again after the retry delay,
//! within the same budget. A ticket is only sent to the origin that was current when it was
//! asked for; if the gateway moved meanwhile, it is dropped and a new one minted.
//!
//! `Debug` never prints a request body, a response body or a ticket. `RestError`'s `Display`
//! carries the server's error text, for the user.
//!
//! Responses are read like Electron's `fetchJson`: a status of 400 or more, a redirect (never
//! followed: a one-use ticket must not reach another target), an HTML page (the SPA fallback for
//! a route this gateway lacks) and a body that is not JSON are errors; an empty body is `null`.

pub(crate) mod grant;

use crate::Ids;
use crate::oauth::session::Grant;
use hermes_platform::{
    Effect, HttpFailure, HttpMethod, HttpRequest, HttpResponse, Input, Millis, OpId, Sensitive, TicketFailure,
    TicketRequest, TimerId,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use url::Url;

/// Retries after the first attempt (`withRetry`'s `maxRetries`).
pub const MAX_RETRIES: u32 = 2;
/// The default deadline of one attempt (`DEFAULT_FETCH_TIMEOUT_MS`).
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// The header that carries the ticket.
pub const TICKET_HEADER: &str = "X-Hermes-Gateway-Ticket";

/// The delay before retry `attempt` (0-based): 200 ms doubling, at most 2 s.
const fn retry_delay_ms(attempt: u32) -> u64 {
    let ms = 200u64 << if attempt > 4 { 4 } else { attempt };
    if ms > 2_000 { 2_000 } else { ms }
}

/// Whether a failed attempt may be sent again.
const fn may_retry(failure: HttpFailure, method: HttpMethod) -> bool {
    match failure {
        HttpFailure::Unreachable => true,
        HttpFailure::Dropped => method.is_idempotent(),
        HttpFailure::TimedOut | HttpFailure::Other => false,
    }
}

/// One REST call.
#[derive(Clone, PartialEq)]
pub struct RestRequest {
    pub method: HttpMethod,
    /// Path and query on the gateway's API, starting with a single `/` (`/api/profiles`).
    pub path: String,
    /// A JSON body.
    pub body: Option<Value>,
    /// Deadline of each attempt; [`DEFAULT_TIMEOUT_MS`] when absent or zero.
    pub timeout_ms: Option<u64>,
}

impl RestRequest {
    pub fn new(method: HttpMethod, path: &str) -> RestRequest {
        RestRequest { method, path: path.to_owned(), body: None, timeout_ms: None }
    }

    pub fn get(path: &str) -> RestRequest {
        RestRequest::new(HttpMethod::Get, path)
    }

    pub fn with_body(mut self, body: Value) -> RestRequest {
        self.body = Some(body);
        self
    }
}

// Bodies may carry secrets (saved API keys), and so may a query (`?key=...`): the path is printed
// up to the `?`, the query by its length.
impl fmt::Debug for RestRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (path, query) = self.path.split_once('?').unwrap_or((self.path.as_str(), ""));
        f.debug_struct("RestRequest")
            .field("method", &self.method)
            .field("path", &path)
            .field("query", &Len(query.len()))
            .field("body", &self.body.as_ref().map(|_| "<json>"))
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// A REST call's handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RestId(pub u64);

/// Why a REST call has no JSON answer.
#[derive(Clone, PartialEq, Eq)]
pub enum RestError {
    /// No gateway was discovered yet (or the client was stopped): nothing was sent.
    NotReady,
    /// The path or its profile selector cannot be sent; nothing was minted.
    InvalidRequest(String),
    /// No ticket could be minted (after one fresh discovery when the channel had failed);
    /// nothing was sent.
    Ticket(String),
    /// An OAuth gateway with no usable sign-in: sign in. Nothing was sent.
    SignInRequired(String),
    /// The sign-in could not be renewed just now (unreachable, a server error); it is kept.
    /// Nothing was sent.
    SignInUnavailable(String),
    /// The gateway answered with an error status. `401`: the ticket was refused (or the gateway
    /// drains); `403` with `profile_scope_mismatch`: the request selects another profile than its
    /// ticket's. `body` is the response text.
    Status { status: u16, body: String },
    /// A redirect, which is never followed.
    Redirected { status: u16, location: Option<String> },
    /// A success whose body is an HTML page: the route is likely missing on this gateway.
    Html { status: u16 },
    /// A success whose body is not JSON; `snippet` is its start.
    InvalidJson { status: u16, snippet: String },
    /// No response, after the retries the rule allows.
    Transport { failure: HttpFailure, message: String },
}

impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestError::NotReady => f.write_str("no gateway discovered"),
            RestError::InvalidRequest(why) => write!(f, "invalid request: {why}"),
            RestError::Ticket(why) => write!(f, "no ticket: {why}"),
            RestError::SignInRequired(why) | RestError::SignInUnavailable(why) => f.write_str(why),
            // The server's own message, not the body (which Debug hides too: it may echo what was
            // sent, credentials included).
            RestError::Status { status, body } => match server_message(body) {
                Some(message) => write!(f, "{status}: {message}"),
                None => write!(f, "HTTP {status}"),
            },
            RestError::Redirected { status, location } => {
                write!(f, "redirected (status {status})")?;
                location.as_ref().map_or(Ok(()), |l| write!(f, " to {l}"))
            }
            RestError::Html { status } => {
                write!(f, "expected JSON but got HTML (status {status}): the endpoint is likely missing")
            }
            RestError::InvalidJson { status, snippet } => write!(f, "invalid JSON (status {status}): {snippet}"),
            RestError::Transport { failure, message } => write!(f, "{failure:?}: {message}"),
        }
    }
}

// Response text may echo what was sent (FastAPI's 422 repeats the offending value): `Debug`,
// which logs see, prints its length only.
impl fmt::Debug for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestError::NotReady => f.write_str("NotReady"),
            RestError::InvalidRequest(why) => f.debug_tuple("InvalidRequest").field(why).finish(),
            RestError::Ticket(why) => f.debug_tuple("Ticket").field(why).finish(),
            RestError::SignInRequired(why) => f.debug_tuple("SignInRequired").field(why).finish(),
            RestError::SignInUnavailable(why) => f.debug_tuple("SignInUnavailable").field(why).finish(),
            RestError::Status { status, body } => {
                f.debug_struct("Status").field("status", status).field("body", &Len(body.len())).finish()
            }
            RestError::Redirected { status, location } => f
                .debug_struct("Redirected")
                .field("status", status)
                .field("location", &location.as_ref().map(|l| Len(l.len())))
                .finish(),
            RestError::Html { status } => f.debug_struct("Html").field("status", status).finish(),
            RestError::InvalidJson { status, snippet } => {
                f.debug_struct("InvalidJson").field("status", status).field("snippet", &Len(snippet.len())).finish()
            }
            RestError::Transport { failure, message } => {
                f.debug_struct("Transport").field("failure", failure).field("message", message).finish()
            }
        }
    }
}

struct Len(usize);

impl fmt::Debug for Len {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

/// What a REST call reports. The JSON is [`Sensitive`] (answers carry secrets: `GET /api/env`,
/// `POST /api/env/reveal`); read it with `.0`.
pub type RestResult = Result<Sensitive<Value>, RestError>;

/// Where one call stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Waiting for a ticket asked for while `origin` was current.
    Minting {
        op: OpId,
        origin: String,
    },
    Sending(OpId),
    /// Waiting for the sign-in's access token.
    Authorizing,
    /// Waiting for a discovery (REST's own, or the connection's).
    Rediscovering(OpId),
    Waiting(TimerId),
}

impl Step {
    fn op(&self) -> Option<OpId> {
        match self {
            Step::Minting { op, .. } | Step::Sending(op) | Step::Rediscovering(op) => Some(*op),
            Step::Waiting(_) | Step::Authorizing => None,
        }
    }
}

#[derive(Debug)]
struct Call {
    request: RestRequest,
    /// The ticket a local gateway wants (`None` for a remote one).
    ticket: Option<TicketRequest>,
    /// Retries used.
    retries: u32,
    rediscovered: bool,
    /// The bearer the attempt in flight carries (OAuth only).
    bearer: Option<Sensitive<String>>,
    /// A 401 already earned this call its one rotation.
    rotated: bool,
    /// While that rotation is pending: the bearer refused, and the 401 that stands if the rotation
    /// hands it back.
    refused: Option<(Sensitive<String>, RestError)>,
    step: Step,
}

/// How requests are authenticated.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum RestAuth {
    /// A one-use ticket per attempt (a local gateway, or one over SSH).
    #[default]
    Ticket,
    /// These headers on every attempt (a remote gateway in token mode).
    Static(Vec<(String, Sensitive<String>)>),
    /// The sign-in's access token, plus these headers (a remote gateway in OAuth mode).
    Bearer(Vec<(String, Sensitive<String>)>),
}

/// What the REST calls produced.
#[derive(Debug, Default)]
pub(crate) struct RestOutput {
    pub effects: Vec<Effect>,
    pub done: Vec<(RestId, RestResult)>,
    /// Calls asking for the access token (and the one the gateway rejected, if any).
    pub access: Vec<(RestId, Option<Sensitive<String>>)>,
}

/// The REST calls in flight.
#[derive(Debug, Default)]
pub(crate) struct Rest {
    /// The HTTP API of the gateway last discovered (a remote gateway's base URL).
    pub origin: Option<String>,
    pub auth: RestAuth,
    next_id: u64,
    calls: BTreeMap<RestId, Call>,
    /// REST's own discovery in flight, shared by every call waiting for one.
    rediscovery: Option<OpId>,
}

impl Rest {
    /// Start a call. Errors that need no IO come back at once in `done`.
    pub fn request(&mut self, ids: &mut Ids, request: RestRequest, out: &mut RestOutput) -> RestId {
        self.next_id += 1;
        let id = RestId(self.next_id);
        let ticket = match (self.url(&request.path), &self.auth) {
            (Ok(url), RestAuth::Ticket) => grant::ticket_for(request.method, &url, request.body.as_ref())
                .map(Some)
                .map_err(RestError::InvalidRequest),
            (Ok(_), RestAuth::Static(_) | RestAuth::Bearer(_)) => Ok(None),
            (Err(e), _) => Err(e),
        };
        match ticket {
            Ok(ticket) => {
                let step = Step::Waiting(TimerId(0));
                let call = Call {
                    request,
                    ticket,
                    retries: 0,
                    rediscovered: false,
                    bearer: None,
                    rotated: false,
                    refused: None,
                    step,
                };
                self.calls.insert(id, call);
                self.mint(id, ids, out);
            }
            Err(e) => out.done.push((id, Err(e))),
        }
        id
    }

    /// Whether some call waits for this op or timer.
    pub fn waits_for(&self, input: &Input) -> bool {
        let (op, timer) = match input {
            Input::TicketMinted { op, .. }
            | Input::TicketFailed { op, .. }
            | Input::HttpDone { op, .. }
            | Input::HttpFailed { op, .. }
            | Input::Discovered { op, .. }
            | Input::DiscoverFailed { op, .. } => (Some(*op), None),
            Input::TimerFired { timer } => (None, Some(*timer)),
            _ => return false,
        };
        self.calls.values().any(|c| match &c.step {
            Step::Waiting(t) => Some(*t) == timer,
            step => step.op() == op,
        })
    }

    /// Whether this discovery is REST's own (the connection must not act on it).
    pub fn owns_discovery(&self, op: OpId) -> bool {
        self.rediscovery == Some(op)
    }

    /// Feed an input some call [waits for](Rest::waits_for). `connection_discovery`: the
    /// connection's discovery in flight, which a call needing one joins.
    pub fn handle(
        &mut self,
        now: Millis,
        ids: &mut Ids,
        input: Input,
        connection_discovery: Option<OpId>,
        out: &mut RestOutput,
    ) {
        match input {
            Input::TicketMinted { op, ticket } => {
                if let Some(id) = self.find(|s| matches!(s, Step::Minting { op: o, .. } if *o == op)) {
                    self.send(id, ids, ticket, out);
                }
            }
            Input::TicketFailed { op, reason, failure } => {
                if let Some(id) = self.find(|s| matches!(s, Step::Minting { op: o, .. } if *o == op)) {
                    self.ticket_failed(id, now, ids, reason, failure, connection_discovery, out);
                }
            }
            Input::HttpDone { op, response } => {
                if let Some(id) = self.find(|s| *s == Step::Sending(op)) {
                    self.answered(id, &response, out);
                }
            }
            Input::HttpFailed { op, failure, message } => {
                if let Some(id) = self.find(|s| *s == Step::Sending(op)) {
                    self.http_failed(id, now, ids, failure, message, out);
                }
            }
            Input::Discovered { op, api_origin, .. } => {
                if self.rediscovery == Some(op) {
                    self.rediscovery = None;
                    self.origin = Some(api_origin);
                }
                for id in self.all(|s| *s == Step::Rediscovering(op)) {
                    self.mint(id, ids, out);
                }
            }
            Input::DiscoverFailed { op, reason, .. } => {
                if self.rediscovery == Some(op) {
                    self.rediscovery = None;
                }
                for id in self.all(|s| *s == Step::Rediscovering(op)) {
                    self.calls.remove(&id);
                    let error = RestError::Ticket(format!("discovering the gateway again: {reason}"));
                    out.done.push((id, Err(error)));
                }
            }
            Input::TimerFired { timer } => {
                if let Some(id) = self.find(|s| *s == Step::Waiting(timer)) {
                    self.mint(id, ids, out);
                }
            }
            _ => {}
        }
    }

    /// The client stopped: every call not on the wire ends with [`RestError::NotReady`]. One on
    /// the wire reports its response, but is not retried.
    pub fn stop(&mut self, out: &mut RestOutput) {
        self.origin = None;
        self.rediscovery = None;
        for id in self.all(|s| !matches!(s, Step::Sending(_))) {
            self.calls.remove(&id);
            out.done.push((id, Err(RestError::NotReady)));
        }
    }

    fn find(&self, pred: impl Fn(&Step) -> bool) -> Option<RestId> {
        self.calls.iter().find(|(_, c)| pred(&c.step)).map(|(id, _)| *id)
    }

    fn all(&self, pred: impl Fn(&Step) -> bool) -> Vec<RestId> {
        self.calls.iter().filter(|(_, c)| pred(&c.step)).map(|(id, _)| *id).collect()
    }

    /// The request's absolute URL on `origin` (`joinBackendApiUrl`: a single leading slash, so
    /// `//host` or `@host` cannot retarget it, and the joined URL must stay on the origin).
    fn url_on(origin: &str, path: &str) -> Result<Url, RestError> {
        let invalid = |why: &str| RestError::InvalidRequest(format!("{why}: {path:?}"));
        if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
            return Err(invalid("the path must be relative, starting with a single \"/\""));
        }
        let base = origin.trim_end_matches('/');
        let joined = Url::parse(&format!("{base}{path}")).map_err(|e| invalid(&e.to_string()))?;
        let base = Url::parse(base).map_err(|e| invalid(&format!("bad gateway origin {base:?}: {e}")))?;
        if !matches!(joined.scheme(), "http" | "https") || joined.origin() != base.origin() {
            return Err(invalid("the path leaves the gateway's origin"));
        }
        let prefix = base.path().trim_end_matches('/');
        if !joined.path().starts_with(&format!("{prefix}/")) {
            return Err(invalid("the path leaves the gateway's path prefix"));
        }
        Ok(joined)
    }

    fn url(&self, path: &str) -> Result<Url, RestError> {
        Rest::url_on(self.origin.as_deref().ok_or(RestError::NotReady)?, path)
    }

    /// Get the attempt's credential: a ticket for the current origin, the session token at once,
    /// or the sign-in's access token.
    fn mint(&mut self, id: RestId, ids: &mut Ids, out: &mut RestOutput) {
        let Some(origin) = self.origin.clone() else {
            self.calls.remove(&id);
            out.done.push((id, Err(RestError::NotReady)));
            return;
        };
        let Some(call) = self.calls.get_mut(&id) else { return };
        match (&self.auth, &call.ticket) {
            (RestAuth::Ticket, Some(ticket)) => {
                let op = ids.op();
                out.effects.push(Effect::MintTicket { op, ticket: ticket.clone() });
                call.step = Step::Minting { op, origin };
            }
            (RestAuth::Static(headers), _) => {
                let headers = headers.clone();
                self.dispatch(id, ids, &origin, headers, out);
            }
            (RestAuth::Bearer(_), _) => {
                call.step = Step::Authorizing;
                out.access.push((id, None));
            }
            // A call made for another kind of gateway than the current one: it cannot be sent.
            (RestAuth::Ticket, None) => {
                self.calls.remove(&id);
                out.done.push((id, Err(RestError::NotReady)));
            }
        }
    }

    /// The sign-in answered call `id`'s request for its access token.
    pub fn granted(&mut self, id: RestId, grant: Grant, ids: &mut Ids, out: &mut RestOutput) {
        let Some(call) = self.calls.get_mut(&id) else { return };
        if call.step != Step::Authorizing {
            return;
        }
        let (RestAuth::Bearer(headers), Some(origin)) = (&self.auth, self.origin.clone()) else {
            self.calls.remove(&id);
            out.done.push((id, Err(RestError::NotReady)));
            return;
        };
        match grant {
            Grant::Access(token) => {
                // The rotation a 401 asked for handed back the refused token: that 401 stands.
                if let Some((refused, error)) = call.refused.take()
                    && refused == token
                {
                    self.calls.remove(&id);
                    out.done.push((id, Err(error)));
                    return;
                }
                let mut secret = headers.clone();
                secret.push(("Authorization".into(), Sensitive(format!("Bearer {}", token.0))));
                call.bearer = Some(token);
                self.dispatch(id, ids, &origin, secret, out);
            }
            Grant::SignedOut(why) => {
                self.calls.remove(&id);
                out.done.push((id, Err(RestError::SignInRequired(why))));
            }
            Grant::Failed(why) => {
                self.calls.remove(&id);
                out.done.push((id, Err(RestError::SignInUnavailable(why))));
            }
        }
    }

    /// Spend `ticket` on one attempt. It moves into the effect: the core keeps no copy. A ticket
    /// asked for on another origin than the current one belongs to another gateway: it is dropped.
    fn send(&mut self, id: RestId, ids: &mut Ids, ticket: Sensitive<String>, out: &mut RestOutput) {
        let Some(call) = self.calls.get(&id) else { return };
        let Step::Minting { origin: minted_on, .. } = &call.step else { return };
        if self.origin.as_ref() != Some(minted_on) {
            drop(ticket);
            return self.mint(id, ids, out);
        }
        let minted_on = minted_on.clone();
        self.dispatch(id, ids, &minted_on, vec![(TICKET_HEADER.into(), ticket)], out);
    }

    /// Send one attempt of call `id` to `origin` with these credentials.
    fn dispatch(
        &mut self,
        id: RestId,
        ids: &mut Ids,
        origin: &str,
        secret_headers: Vec<(String, Sensitive<String>)>,
        out: &mut RestOutput,
    ) {
        let Some(call) = self.calls.get(&id) else { return };
        let url = match Rest::url_on(origin, &call.request.path) {
            Ok(url) => url,
            Err(e) => {
                self.calls.remove(&id);
                out.done.push((id, Err(e)));
                return;
            }
        };
        let Some(call) = self.calls.get_mut(&id) else { return };
        let op = ids.op();
        call.step = Step::Sending(op);
        let request = &call.request;
        let request = HttpRequest {
            method: request.method,
            url: url.into(),
            // Electron sends this on every request, body or not; the gateway reads a JSON body's
            // `profile` to check the ticket's scope.
            headers: vec![("Content-Type".into(), "application/json".into())],
            secret_headers,
            body: request.body.as_ref().map(|b| b.to_string().into_bytes()),
            timeout_ms: request.timeout_ms.filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS),
        };
        out.effects.push(Effect::Http { op, request });
    }

    /// A response arrived for call `id`. A bearer's first 401 asks for a rotation, and the call
    /// waits for it when it may be sent again; otherwise the response is the answer.
    fn answered(&mut self, id: RestId, response: &HttpResponse, out: &mut RestOutput) {
        let Some(call) = self.calls.get_mut(&id) else { return };
        let result = read_response(response);
        if let (Err(error @ RestError::Status { status: 401, .. }), Some(bearer)) = (&result, &call.bearer)
            && !call.rotated
            && gate_refusal(&response.body)
        {
            call.rotated = true;
            out.access.push((id, Some(bearer.clone())));
            if matches!(call.request.method, HttpMethod::Get | HttpMethod::Head) {
                call.refused = Some((bearer.clone(), error.clone()));
                call.step = Step::Authorizing;
                return;
            }
            // Not safe to send again: the rotation serves the next call (this one's grant finds no
            // call and is dropped).
        }
        self.calls.remove(&id);
        out.done.push((id, result));
    }

    #[allow(clippy::too_many_arguments)]
    fn ticket_failed(
        &mut self,
        id: RestId,
        now: Millis,
        ids: &mut Ids,
        reason: String,
        failure: TicketFailure,
        connection_discovery: Option<OpId>,
        out: &mut RestOutput,
    ) {
        let Some(call) = self.calls.get_mut(&id) else { return };
        match failure {
            // The channel is fine; the gateway rescans what it serves after a profile change.
            TicketFailure::ProfileNotServed if call.retries < MAX_RETRIES => {
                self.wait(id, now, ids, out);
                return;
            }
            TicketFailure::Unavailable if !call.rediscovered => {}
            TicketFailure::Refused | TicketFailure::ProfileNotServed | TicketFailure::Unavailable => {
                self.calls.remove(&id);
                out.done.push((id, Err(RestError::Ticket(reason))));
                return;
            }
        }
        call.rediscovered = true;
        let op = match connection_discovery.or(self.rediscovery) {
            Some(op) => op,
            None => {
                let op = ids.op();
                self.rediscovery = Some(op);
                // Never start a gateway for a REST call: if it is gone, the connection's own
                // recovery (bounded starts, backoff) owns bringing it back.
                out.effects.push(Effect::Discover { op, start: false });
                op
            }
        };
        call.step = Step::Rediscovering(op);
    }

    /// Try again after the retry delay, using one retry.
    fn wait(&mut self, id: RestId, now: Millis, ids: &mut Ids, out: &mut RestOutput) {
        let Some(call) = self.calls.get_mut(&id) else { return };
        let timer = ids.timer();
        out.effects.push(Effect::TimerSet { timer, at: now.plus(retry_delay_ms(call.retries)) });
        call.retries += 1;
        call.step = Step::Waiting(timer);
    }

    fn http_failed(
        &mut self,
        id: RestId,
        now: Millis,
        ids: &mut Ids,
        failure: HttpFailure,
        message: String,
        out: &mut RestOutput,
    ) {
        let Some(call) = self.calls.get(&id) else { return };
        if call.retries < MAX_RETRIES && may_retry(failure, call.request.method) {
            return self.wait(id, now, ids, out);
        }
        self.calls.remove(&id);
        out.done.push((id, Err(RestError::Transport { failure, message })));
    }
}

/// The auth gate's own structured 401 (`shouldReplayAfterCookie401`'s pre-effect evidence: the
/// gate runs before any route handler).
fn gate_refusal(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|b| {
        matches!(b.get("error").and_then(Value::as_str), Some("unauthenticated" | "session_expired"))
            && b.get("reason").and_then(Value::as_str).is_some_and(|r| !r.is_empty())
    })
}

/// A failed answer, said without its body (an error page may echo what was sent, credentials
/// included): for messages built from auth endpoints' answers.
/// The message a JSON error body names (`detail`, `error`, `error.message`, `message`), at most
/// 300 characters.
fn server_message(body: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(body).ok()?;
    let text =
        [doc.get("detail"), doc.get("error").and_then(|e| e.get("message")), doc.get("error"), doc.get("message")]
            .into_iter()
            .flatten()
            .find_map(Value::as_str)?;
    Some(text.chars().take(300).collect())
}

pub(crate) fn brief(error: &RestError) -> String {
    match error {
        RestError::Status { status, .. } => format!("HTTP {status}"),
        RestError::Redirected { status, .. } => format!("a redirect (HTTP {status})"),
        RestError::Html { status } => format!("an HTML page (HTTP {status})"),
        RestError::InvalidJson { status, .. } => format!("a body that is not JSON (HTTP {status})"),
        RestError::Transport { failure, message } => format!("{failure:?}: {message}"),
        other => other.to_string(),
    }
}

/// `fetchJson`'s reading of a response.
pub(crate) fn read_response(response: &HttpResponse) -> RestResult {
    let status = response.status;
    let text = String::from_utf8_lossy(&response.body);
    if status >= 400 {
        return Err(RestError::Status { status, body: text.into_owned() });
    }
    if status >= 300 {
        let location = response.header("location").map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned);
        return Err(RestError::Redirected { status, location });
    }
    if text.is_empty() {
        return Ok(Sensitive(Value::Null));
    }
    let start: String = text.trim_start().chars().take(9).collect::<String>().to_ascii_lowercase();
    let html = start.starts_with("<!doctype") || start.starts_with("<html");
    if html || response.header("content-type").is_some_and(|t| t.to_ascii_lowercase().contains("text/html")) {
        return Err(RestError::Html { status });
    }
    serde_json::from_str(&text)
        .map(Sensitive)
        .map_err(|_| RestError::InvalidJson { status, snippet: text.chars().take(200).collect() })
}

#[cfg(test)]
mod tests;
