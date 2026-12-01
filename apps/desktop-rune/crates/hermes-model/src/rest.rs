//! The gateway's HTTP API as the model sees it (`Command::Rest`, `Event::RestAnswered`): Settings,
//! profiles, capabilities and the like are REST in Electron (`apps/desktop/src/api/*.ts`,
//! `hermes_cli/web_routers`), so every native page asks through here.
//!
//! The model never sends anything itself and holds no ticket, header or token: the bridge's
//! gateway client picks the authentication of the connection (a one-use ticket per attempt on a
//! local or SSH gateway, the session token or the OAuth bearer on a remote one), retries, and
//! rotates a refused bearer (`hermes_gateway::rest`). What comes back is the parsed JSON or a
//! [`RestFailure`] that says why not, with the HTTP status when the server answered.
//!
//! A page asks for one [`RestSlot`] of data ("the config of profile `work`"). The newest ask of a
//! slot wins (the generation counter, `ENGINEERING.md`): an answer to an older ask of that slot,
//! or to one made on a connection the user has left, changes nothing. A slot keeps the value it
//! last had while it is read again or fails (merge, never clobber): the page shows the old value
//! with the failure beside it. Writes (`PUT`, `POST`, `DELETE`) take a slot of their own per
//! intent, so two saves in a row are not each other's stale answer.
//!
//! A page that asked for something secret (`POST /api/env/reveal`) forgets the slot when done
//! (`Event::ForgetRest`), so the value does not outlive the page; the same bounds the growth of
//! per-intent write slots.
//!
//! The JSON is [`Sensitive`]: `GET /api/env` and `POST /api/env/reveal` answer with credentials,
//! so `Debug` of the state, the event and the slot print shapes only.

use crate::{Command, Shape, State};
use hermes_gateway::{RestError, RestRequest};
use hermes_platform::{HttpFailure, Sensitive};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// What a page asks for: the name of one piece of data (`config`, `config:work`), so the newest
/// ask of it is the only one whose answer counts. A name says which data, never carries a value
/// (it is printed in logs).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RestSlot(String);

impl RestSlot {
    pub fn new(name: impl Into<String>) -> RestSlot {
        RestSlot(name.into())
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

/// What an answer belongs to: the connection (`epoch`), the slot and the ask of it
/// (`generation`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestTag {
    pub epoch: u64,
    pub generation: u64,
    pub slot: RestSlot,
}

/// Why a call has no JSON answer, in the terms a page acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestFailureKind {
    /// No gateway is connected (or the connection was left): nothing was sent.
    NotConnected,
    /// The path cannot be sent (it names a profile no gateway serves): nothing was sent.
    InvalidRequest,
    /// No ticket could be minted for it: nothing was sent.
    Ticket,
    /// An OAuth gateway with no usable sign-in: nothing was sent.
    SignIn,
    /// The gateway answered with an error status (see [`RestFailure::status`]).
    Status,
    /// The gateway redirected (never followed: a ticket must not reach another target).
    Redirected,
    /// A success whose body is an HTML page: the route does not exist on this gateway.
    NotServed,
    /// A success whose body is not JSON.
    InvalidJson,
    /// No answer within the deadline (not retried: it may have run).
    TimedOut,
    /// The gateway could not be reached, or the connection dropped.
    Network,
}

/// A call's failure.
#[derive(Clone, PartialEq, Eq)]
pub struct RestFailure {
    pub kind: RestFailureKind,
    /// The HTTP status, when the gateway answered.
    pub status: Option<u16>,
    /// For the user: the server's own message when it sent one.
    pub message: String,
    /// The answer is FastAPI's own for a route this gateway does not have (`404 Not Found`,
    /// `405 Method Not Allowed`), not a handler saying that its thing is missing.
    route_missing: bool,
}

impl RestFailure {
    pub fn new(kind: RestFailureKind, message: impl Into<String>) -> RestFailure {
        RestFailure { kind, status: None, message: message.into(), route_missing: false }
    }

    /// The gateway does not serve this route (FastAPI's bare `404 Not Found` / `405 Method Not
    /// Allowed`, the dashboard's "No such API endpoint", or the SPA's HTML page where the route
    /// should be): the feature hides with an
    /// explanation instead of an error (`ENGINEERING.md`, plan §2.2.9). A handler's own 404
    /// ("Session not found") is not this: that thing is missing, the feature is there.
    pub fn is_unserved(&self) -> bool {
        self.kind == RestFailureKind::NotServed || self.route_missing
    }

    /// The gateway refused the credentials: `401` (a ticket or bearer it does not take; a route's
    /// own 401 too) or `403`.
    pub fn is_refused(&self) -> bool {
        self.kind == RestFailureKind::Status && matches!(self.status, Some(401 | 403))
    }

    /// The user must sign in again before anything is sent.
    pub fn needs_sign_in(&self) -> bool {
        self.kind == RestFailureKind::SignIn
    }

    /// A write lost to another writer (`409`), or the server's 4xx for a stale revision.
    pub fn is_conflict(&self) -> bool {
        self.kind == RestFailureKind::Status && matches!(self.status, Some(409 | 412))
    }
}

impl From<&RestError> for RestFailure {
    fn from(error: &RestError) -> RestFailure {
        let message = error.to_string();
        let (kind, status) = match error {
            RestError::NotReady => (RestFailureKind::NotConnected, None),
            RestError::InvalidRequest(_) => (RestFailureKind::InvalidRequest, None),
            RestError::Ticket(_) => (RestFailureKind::Ticket, None),
            RestError::SignInRequired(_) | RestError::SignInUnavailable(_) => (RestFailureKind::SignIn, None),
            RestError::Status { status, .. } => (RestFailureKind::Status, Some(*status)),
            RestError::Redirected { status, .. } => (RestFailureKind::Redirected, Some(*status)),
            RestError::Html { status } => (RestFailureKind::NotServed, Some(*status)),
            RestError::InvalidJson { status, .. } => (RestFailureKind::InvalidJson, Some(*status)),
            RestError::Transport { failure: HttpFailure::TimedOut, .. } => (RestFailureKind::TimedOut, None),
            RestError::Transport { .. } => (RestFailureKind::Network, None),
        };
        // The router's own answers for a route that does not exist, and the dashboard's catch-all
        // for an unknown `/api/...` path (`web_server_dashboard.py`).
        let route_missing = match error {
            RestError::Status { status: 404, body } => {
                detail_is(body, |d| d == "Not Found" || d.starts_with("No such API endpoint"))
            }
            RestError::Status { status: 405, body } => detail_is(body, |d| d == "Method Not Allowed"),
            _ => false,
        };
        RestFailure { kind, status, message, route_missing }
    }
}

/// Whether the body is `{"detail": <text>}` and the text is what `said` accepts.
fn detail_is(body: &str, said: impl Fn(&str) -> bool) -> bool {
    serde_json::from_str::<Value>(body).is_ok_and(|v| v["detail"].as_str().is_some_and(said))
}

// The message may echo what was sent (a 422 repeats the offending value): only its length is
// printed, as `RestError`'s `Debug` does.
impl fmt::Debug for RestFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestFailure")
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("message", &format_args!("<{} chars>", self.message.chars().count()))
            .finish()
    }
}

/// What the bridge reports for a [`Command::Rest`].
pub type RestOutcome = Result<Sensitive<Value>, RestFailure>;

/// One slot's state.
#[derive(Clone, Default, PartialEq)]
pub struct SlotState {
    /// The newest ask; an answer to any other is stale.
    generation: u64,
    /// An ask is waiting for its answer.
    pub loading: bool,
    /// The last good answer, kept while it is read again or the read fails.
    pub value: Option<Sensitive<Value>>,
    /// Why the newest ask failed (cleared by the next ask).
    pub failure: Option<RestFailure>,
}

impl fmt::Debug for SlotState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shape = self.value.as_ref().map(|v| Shape(&v.0));
        f.debug_struct("SlotState")
            .field("generation", &self.generation)
            .field("loading", &self.loading)
            .field("value", &shape)
            .field("failure", &self.failure)
            .finish()
    }
}

/// The slots the app has asked for. Leaving the connection drops them all.
#[derive(Clone, Default, PartialEq)]
pub struct RestState {
    slots: BTreeMap<RestSlot, SlotState>,
    /// The last generation handed out, across all slots (a slot asked again gets a newer one).
    last: u64,
}

impl RestState {
    pub fn slot(&self, slot: &RestSlot) -> Option<&SlotState> {
        self.slots.get(slot)
    }
}

impl fmt::Debug for RestState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let slots: BTreeMap<&str, &SlotState> = self.slots.iter().map(|(k, v)| (k.name(), v)).collect();
        f.debug_struct("RestState").field("slots", &slots).finish()
    }
}

/// A page asks for `slot`: the newest ask replaces an earlier one, whose answer will be stale.
pub(crate) fn ask(state: &mut State, slot: RestSlot, request: RestRequest, out: &mut Vec<Command>) {
    state.rest.last += 1;
    let generation = state.rest.last;
    let entry = state.rest.slots.entry(slot.clone()).or_default();
    entry.generation = generation;
    entry.loading = true;
    entry.failure = None;
    out.push(Command::Rest { tag: RestTag { epoch: state.epoch, generation, slot }, request });
}

/// The answer to an ask; one to an older ask of its slot changes nothing. Whether it was applied
/// (the page that asked is told so, and only then).
pub(crate) fn answered(state: &mut State, tag: &RestTag, outcome: RestOutcome) -> bool {
    let Some(entry) = state.rest.slots.get_mut(&tag.slot) else { return false };
    if entry.generation != tag.generation {
        return false;
    }
    entry.loading = false;
    match outcome {
        Ok(value) => entry.value = Some(value),
        Err(failure) => entry.failure = Some(failure),
    }
    true
}

/// Forget every slot whose name starts with `prefix` (a page whose data belongs to what the user
/// has left: another profile).
pub(crate) fn forget_prefix(state: &mut State, prefix: &str) {
    state.rest.slots.retain(|slot, _| !slot.name().starts_with(prefix));
}

/// A page is done with `slot`: its value (a revealed credential, say) leaves the state, and an
/// answer still on its way finds no slot.
pub(crate) fn forget(state: &mut State, slot: &RestSlot) {
    state.rest.slots.remove(slot);
}

#[cfg(test)]
mod tests;
