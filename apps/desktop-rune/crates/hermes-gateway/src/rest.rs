//! REST against the local gateway's HTTP API (`hermes_cli/web_routers`), authenticated with a
//! one-use ticket per attempt.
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

// Bodies may carry secrets (saved API keys): never print them.
impl fmt::Debug for RestRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestRequest")
            .field("method", &self.method)
            .field("path", &self.path)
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
            RestError::Status { status, body } => write!(f, "{status}: {body}"),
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
    /// Waiting for a discovery (REST's own, or the connection's).
    Rediscovering(OpId),
    Waiting(TimerId),
}

impl Step {
    fn op(&self) -> Option<OpId> {
        match self {
            Step::Minting { op, .. } | Step::Sending(op) | Step::Rediscovering(op) => Some(*op),
            Step::Waiting(_) => None,
        }
    }
}

#[derive(Debug)]
struct Call {
    request: RestRequest,
    ticket: TicketRequest,
    /// Retries used.
    retries: u32,
    rediscovered: bool,
    step: Step,
}

/// What the REST calls produced.
#[derive(Debug, Default)]
pub(crate) struct RestOutput {
    pub effects: Vec<Effect>,
    pub done: Vec<(RestId, RestResult)>,
}

/// The REST calls in flight.
#[derive(Debug, Default)]
pub(crate) struct Rest {
    /// The HTTP API of the gateway last discovered.
    pub origin: Option<String>,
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
        let ticket = match self.url(&request.path) {
            Ok(url) => {
                grant::ticket_for(request.method, &url, request.body.as_ref()).map_err(RestError::InvalidRequest)
            }
            Err(e) => Err(e),
        };
        match ticket {
            Ok(ticket) => {
                let step = Step::Waiting(TimerId(0));
                self.calls.insert(id, Call { request, ticket, retries: 0, rediscovered: false, step });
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
                    self.calls.remove(&id);
                    out.done.push((id, read_response(&response)));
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
        Ok(joined)
    }

    fn url(&self, path: &str) -> Result<Url, RestError> {
        Rest::url_on(self.origin.as_deref().ok_or(RestError::NotReady)?, path)
    }

    /// Ask for a ticket for the current origin.
    fn mint(&mut self, id: RestId, ids: &mut Ids, out: &mut RestOutput) {
        let Some(origin) = self.origin.clone() else {
            self.calls.remove(&id);
            out.done.push((id, Err(RestError::NotReady)));
            return;
        };
        let Some(call) = self.calls.get_mut(&id) else { return };
        let op = ids.op();
        call.step = Step::Minting { op, origin };
        out.effects.push(Effect::MintTicket { op, ticket: call.ticket.clone() });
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
        let url = match Rest::url_on(minted_on, &call.request.path) {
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
            secret_headers: vec![(TICKET_HEADER.into(), ticket)],
            body: request.body.as_ref().map(|b| b.to_string().into_bytes()),
            timeout_ms: request.timeout_ms.filter(|t| *t > 0).unwrap_or(DEFAULT_TIMEOUT_MS),
        };
        out.effects.push(Effect::Http { op, request });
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

/// `fetchJson`'s reading of a response.
fn read_response(response: &HttpResponse) -> RestResult {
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
