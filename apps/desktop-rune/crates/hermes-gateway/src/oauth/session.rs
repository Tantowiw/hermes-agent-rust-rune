//! The sign-in a remote gateway connection holds (Electron `createNativeAccessTokenCoordinator`,
//! Python `ensure_access_token`).
//!
//! - **Access**: a caller (the connection's ticket mint, a REST call) asks for the access token. A
//!   token at or near its expiry is renewed first; every caller arriving meanwhile joins that one
//!   flight instead of racing a second rotation (refresh tokens rotate and are reuse-detected:
//!   replaying a rotated-out one makes the provider revoke the whole session).
//! - **Rejected**: a caller whose token the gateway answered 401 asks again naming it: if it is
//!   still the current one, it is renewed even though it looks unexpired (the gate never rotates a
//!   bearer by itself); if a renewal already replaced it, the replacement is handed out.
//! - **The store first**: other apps (Electron, the Python server's Webapp) sign in to and renew
//!   the same saved connection in the machine's shared token store. So a renewal starts by reading
//!   the store ([`Effect::ReadSignIn`]), as the Python twin does: when the store no longer holds
//!   the set this client last knew to be there, another writer moved it on, and its set is adopted
//!   (and used as is when still good) instead of replaying a refresh token that may be dead.
//! - **Renewal outcomes**: `POST /auth/native/refresh` answering a new set replaces the old; a 401
//!   means the refresh token is dead, so the sign-in is dropped; anything else (unreachable, 503, a
//!   malformed answer) keeps it, and the caller's attempt fails transiently. A set that needs
//!   renewing but has no refresh token is dropped too.
//! - **Writes** ([`Effect::WriteSignIn`]) are conditional where other writers race: a rotation or a
//!   drop lands only while the store still holds the set this client last knew there, and
//!   otherwise the store's set is adopted. A write that fails leaves that knowledge unchanged, so
//!   the next one still replaces what the store holds. A completed sign-in counts only once its
//!   write landed: the store refuses it when the connection was re-pointed meanwhile.
//! - **Explicit changes** (a landed sign-in, a sign-out, adopted tokens) end the flight in progress:
//!   its late answer is ignored, and its waiters are answered from the new state (Electron's
//!   per-host auth epochs).
//!
//! Every request goes to the gateway the sign-in belongs to; the store hands a set out only while
//! the connection names the URL that issued it.

use super::flow::{self, LoginSeed, REFRESH_TIMEOUT_MS, TokenSet};
use super::login::{Login, Outcome, Target};
use super::{SignInEvent, WallClock, json_request};
use crate::Ids;
use crate::rest::{RestError, RestId, brief, read_response};
use hermes_platform::{Effect, HttpMethod, Input, Millis, OpId, Sensitive, SignInStored, SignInWrite};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Who asked for the access token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waiter {
    /// The connection's ticket mint (its generation: stale answers are ignored).
    Connect(u64),
    Rest(RestId),
}

/// The answer to an access request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    Access(Sensitive<String>),
    /// No usable sign-in: the user must sign in.
    SignedOut(String),
    /// The renewal failed in a way that may pass; the sign-in is kept.
    Failed(String),
}

#[derive(Debug, Default)]
pub(crate) struct AuthOutput {
    pub effects: Vec<Effect>,
    pub grants: Vec<(Waiter, Grant)>,
    pub sign_in: Vec<SignInEvent>,
    /// A sign-in arrived (a landed login, or one adopted from the store): a connection waiting for
    /// one goes on.
    pub signed_in: bool,
}

#[derive(Debug)]
enum FlightStep {
    /// Reading the store before renewing.
    Reading(OpId),
    /// `POST /auth/native/refresh` replacing the set whose access token is `from`.
    Refreshing { op: OpId, from: Sensitive<String> },
}

#[derive(Debug)]
struct Flight {
    step: FlightStep,
    /// The access token a waiter reported rejected (the renewal is forced for it).
    rejected: Option<Sensitive<String>>,
    waiters: Vec<Waiter>,
}

/// A write in flight, with the set it carries.
#[derive(Debug)]
enum Pending {
    SignedIn(TokenSet),
    /// A rotation, the access token it replaces in the store, and how many times it was asked
    /// for (a write that fails is asked again, unchanged).
    Rotated(TokenSet, Sensitive<String>, u8),
    Dropped,
    SignedOut,
}

/// One gateway's sign-in.
#[derive(Debug)]
pub(crate) struct Auth {
    base_url: String,
    headers: Vec<(String, Sensitive<String>)>,
    /// The saved connection whose sign-in this is.
    connection: String,
    tokens: Option<TokenSet>,
    /// The access token the store holds as far as this client knows (what it read or landed).
    landed: Option<Sensitive<String>>,
    wall: WallClock,
    flight: Option<Flight>,
    login: Option<Login>,
    writes: BTreeMap<OpId, Pending>,
}

/// How many times a rotation's write is asked for before giving up (each waits out a busy lock).
const ROTATION_WRITE_TRIES: u8 = 3;

const NOT_SIGNED_IN: &str = "This gateway uses OAuth and you are not signed in: sign in to connect.";
const EXPIRED: &str = "Your sign-in to this gateway expired: sign in again.";

fn parse_stored(text: Option<&String>) -> Option<TokenSet> {
    text.and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| TokenSet::from_stored(&v).ok())
}

fn stored_text(set: &TokenSet) -> Sensitive<String> {
    Sensitive(set.to_stored().0.to_string())
}

impl Auth {
    pub fn new(
        base_url: String,
        headers: Vec<(String, Sensitive<String>)>,
        connection: String,
        tokens: Option<TokenSet>,
        wall: WallClock,
    ) -> Auth {
        let landed = tokens.as_ref().map(|t| t.access_token.clone());
        Auth { base_url, headers, connection, tokens, landed, wall, flight: None, login: None, writes: BTreeMap::new() }
    }

    pub fn signed_in(&self) -> bool {
        self.tokens.is_some()
    }

    pub fn set_wall_clock(&mut self, wall: WallClock) {
        self.wall = wall;
    }

    fn target(&self) -> Target<'_> {
        Target { base_url: &self.base_url, headers: &self.headers }
    }

    fn write(&mut self, ids: &mut Ids, write: SignInWrite, pending: Pending, out: &mut AuthOutput) {
        let op = ids.op();
        out.effects.push(Effect::WriteSignIn { op, connection: self.connection.clone(), write });
        self.writes.insert(op, pending);
    }

    /// Ask for the access token for `waiter`; `rejected`: the one the gateway just answered 401 to.
    /// The answer may come at once or when the renewal ends.
    pub fn access(
        &mut self,
        now: Millis,
        ids: &mut Ids,
        waiter: Waiter,
        rejected: Option<&Sensitive<String>>,
        out: &mut AuthOutput,
    ) {
        if let Some(flight) = &mut self.flight {
            flight.waiters.push(waiter);
            return;
        }
        let Some(tokens) = &self.tokens else {
            out.grants.push((waiter, Grant::SignedOut(NOT_SIGNED_IN.into())));
            return;
        };
        let forced = rejected.is_some_and(|r| *r == tokens.access_token);
        if !forced && !tokens.needs_refresh(self.wall.unix_secs(now)) {
            out.grants.push((waiter, Grant::Access(tokens.access_token.clone())));
            return;
        }
        let op = ids.op();
        out.effects.push(Effect::ReadSignIn { op, connection: self.connection.clone() });
        self.flight = Some(Flight {
            step: FlightStep::Reading(op),
            rejected: forced.then(|| tokens.access_token.clone()),
            waiters: vec![waiter],
        });
    }

    fn reading_op(&self) -> Option<OpId> {
        match &self.flight {
            Some(Flight { step: FlightStep::Reading(op), .. }) => Some(*op),
            _ => None,
        }
    }

    fn refreshing_op(&self) -> Option<OpId> {
        match &self.flight {
            Some(Flight { step: FlightStep::Refreshing { op, .. }, .. }) => Some(*op),
            _ => None,
        }
    }

    /// Whether `input` belongs to the renewal, a store write, or the sign-in.
    pub fn owns(&self, input: &Input) -> bool {
        let mine = match input {
            Input::SignInRead { op, .. } => self.reading_op() == Some(*op),
            Input::HttpDone { op, .. } | Input::HttpFailed { op, .. } => self.refreshing_op() == Some(*op),
            Input::SignInWritten { op, .. } => self.writes.contains_key(op),
            _ => false,
        };
        mine || self.login.as_ref().is_some_and(|l| l.owns(input))
    }

    pub fn handle(&mut self, now: Millis, ids: &mut Ids, input: Input, out: &mut AuthOutput) {
        let (reading, refreshing) = (self.reading_op(), self.refreshing_op());
        match input {
            Input::SignInRead { op, result, read_only } if Some(op) == reading => {
                self.read(now, ids, result, read_only, out);
            }
            Input::HttpDone { op, response } if Some(op) == refreshing => {
                let result = read_response(&response);
                self.refreshed(ids, result, out);
            }
            Input::HttpFailed { op, message, .. } if Some(op) == refreshing => {
                let message = format!("Could not reach {} to renew the sign-in: {message}", self.base_url);
                let failure = hermes_platform::HttpFailure::Other;
                self.refreshed(ids, Err(RestError::Transport { failure, message }), out);
            }
            Input::SignInWritten { op, result } => self.written(ids, op, result, out),
            other => self.login_input(now, ids, other, out),
        }
    }

    /// The store answered the renewal's read.
    fn read(
        &mut self,
        now: Millis,
        ids: &mut Ids,
        result: Result<Sensitive<Option<String>>, String>,
        read_only: Option<String>,
        out: &mut AuthOutput,
    ) {
        if let Ok(stored) = result {
            let stored = parse_stored(stored.0.as_ref());
            let stored_access = stored.as_ref().map(|t| t.access_token.clone());
            if stored_access != self.landed {
                // Another writer moved the sign-in on: its set wins over what this client holds.
                self.landed = stored_access;
                self.tokens = stored;
                let rejected = self.flight.as_ref().and_then(|f| f.rejected.clone());
                let usable = self.tokens.as_ref().map(|t| {
                    (
                        !t.needs_refresh(self.wall.unix_secs(now)) && rejected.as_ref() != Some(&t.access_token),
                        t.access_token.clone(),
                    )
                });
                match usable {
                    None => return self.answer(Grant::SignedOut(NOT_SIGNED_IN.into()), out),
                    Some((true, access)) => return self.answer(Grant::Access(access), out),
                    Some((false, _)) => {}
                }
            }
        }
        // A rotation this client could not save would leave the store's refresh token dead for
        // every other app: do not renew. The access token serves until it really expires.
        if let Some(reason) = read_only {
            let rejected = self.flight.as_ref().and_then(|f| f.rejected.clone());
            let now_secs = self.wall.unix_secs(now);
            let grant = match &self.tokens {
                Some(t) if t.expires_at > now_secs && rejected.as_ref() != Some(&t.access_token) => {
                    Grant::Access(t.access_token.clone())
                }
                Some(_) => Grant::Failed(format!("the sign-in cannot be renewed: {reason}")),
                None => Grant::SignedOut(NOT_SIGNED_IN.into()),
            };
            return self.answer(grant, out);
        }
        // The store still holds what this client knew (or could not be read): renew.
        self.renew(ids, out);
    }

    fn renew(&mut self, ids: &mut Ids, out: &mut AuthOutput) {
        let Some(tokens) = &self.tokens else {
            return self.answer(Grant::SignedOut(NOT_SIGNED_IN.into()), out);
        };
        if tokens.refresh_token.0.is_empty() {
            let rejected = self.landed.clone().unwrap_or_else(|| tokens.access_token.clone());
            self.tokens = None;
            self.write(ids, SignInWrite::Dropped { rejected }, Pending::Dropped, out);
            return self.answer(Grant::SignedOut(EXPIRED.into()), out);
        }
        let op = ids.op();
        let body = json!({"refresh_token": tokens.refresh_token.0, "provider": tokens.provider});
        let url = flow::endpoint(&self.base_url, "/auth/native/refresh");
        let request = json_request(HttpMethod::Post, url, &self.headers, None, Some(&body), REFRESH_TIMEOUT_MS);
        out.effects.push(Effect::Http { op, request });
        let from = tokens.access_token.clone();
        if let Some(flight) = &mut self.flight {
            flight.step = FlightStep::Refreshing { op, from };
        }
    }

    /// End the flight, answering every waiter with `grant`.
    fn answer(&mut self, grant: Grant, out: &mut AuthOutput) {
        if let Some(flight) = self.flight.take() {
            for waiter in flight.waiters {
                out.grants.push((waiter, grant.clone()));
            }
        }
    }

    fn refreshed(&mut self, ids: &mut Ids, result: Result<Sensitive<Value>, RestError>, out: &mut AuthOutput) {
        let Some(Flight { step: FlightStep::Refreshing { from, .. }, .. }) = &self.flight else { return };
        // The store holds what this client last knew there: that is what the write replaces.
        let replaces = self.landed.clone().unwrap_or_else(|| from.clone());
        let grant = match result {
            Ok(body) => match TokenSet::from_response(&body.0) {
                Ok(set) => {
                    let write = SignInWrite::Rotated {
                        tokens: stored_text(&set),
                        replaces: replaces.clone(),
                        issued_by: self.base_url.clone(),
                    };
                    let access = set.access_token.clone();
                    self.tokens = Some(set.clone());
                    self.write(ids, write, Pending::Rotated(set, replaces, 1), out);
                    Grant::Access(access)
                }
                Err(e) => Grant::Failed(e),
            },
            Err(RestError::Status { status: 401, .. }) => {
                self.tokens = None;
                self.write(ids, SignInWrite::Dropped { rejected: replaces }, Pending::Dropped, out);
                Grant::SignedOut(EXPIRED.into())
            }
            Err(RestError::Transport { message, .. }) => Grant::Failed(message),
            Err(e) => Grant::Failed(format!("{} could not renew the sign-in: {}", self.base_url, brief(&e))),
        };
        self.answer(grant, out);
    }

    /// A store write ended.
    fn written(&mut self, ids: &mut Ids, op: OpId, result: Result<SignInStored, String>, out: &mut AuthOutput) {
        let Some(pending) = self.writes.remove(&op) else { return };
        match (pending, result) {
            (Pending::SignedIn(set), Ok(_)) => {
                self.landed = Some(set.access_token.clone());
                self.replace(Some(set), out);
                out.sign_in.push(SignInEvent::Done);
                out.signed_in = true;
            }
            (Pending::SignedIn(_), Err(reason)) => out.sign_in.push(SignInEvent::Failed { reason }),
            (Pending::Rotated(set, ..), Ok(SignInStored::Landed)) => self.landed = Some(set.access_token),
            (Pending::Dropped | Pending::SignedOut, Ok(SignInStored::Landed)) => self.landed = None,
            // Another writer got there first: its set wins, unless this client moved on since.
            (Pending::Rotated(set, ..), Ok(SignInStored::Superseded(current))) => {
                if self.tokens.as_ref().map(|t| &t.access_token) == Some(&set.access_token) {
                    self.adopt(parse_stored(current.0.as_ref()), out);
                }
            }
            (Pending::Dropped, Ok(SignInStored::Superseded(current))) => {
                if self.tokens.is_none() {
                    self.adopt(parse_stored(current.0.as_ref()), out);
                }
            }
            (Pending::SignedOut, Ok(SignInStored::Superseded(_))) => {}
            // Nothing was written, and the store still holds the refresh token the provider just
            // retired: other apps would replay it. Ask again (a busy lock passes) while this set is
            // still the current one.
            (Pending::Rotated(set, replaces, tries), Err(reason)) => {
                let current = self.tokens.as_ref().is_some_and(|t| t.access_token == set.access_token);
                if current && tries < ROTATION_WRITE_TRIES {
                    let write = SignInWrite::Rotated {
                        tokens: stored_text(&set),
                        replaces: replaces.clone(),
                        issued_by: self.base_url.clone(),
                    };
                    self.write(ids, write, Pending::Rotated(set, replaces, tries + 1), out);
                } else if current {
                    tracing::warn!(reason = %reason, "a renewed sign-in could not be saved");
                }
            }
            // Nothing was written: the store still holds what `landed` says, so the next write
            // replaces that.
            (Pending::Dropped | Pending::SignedOut, Err(_)) => {}
        }
    }

    fn adopt(&mut self, tokens: Option<TokenSet>, out: &mut AuthOutput) {
        self.landed = tokens.as_ref().map(|t| t.access_token.clone());
        out.signed_in |= tokens.is_some();
        self.replace(tokens, out);
    }

    /// Replace the sign-in from outside the renewal; the flight in progress is abandoned and its
    /// waiters answered from the new state.
    fn replace(&mut self, tokens: Option<TokenSet>, out: &mut AuthOutput) {
        self.tokens = tokens;
        let grant = match &self.tokens {
            Some(set) => Grant::Access(set.access_token.clone()),
            None => Grant::SignedOut(NOT_SIGNED_IN.into()),
        };
        self.answer(grant, out);
    }

    /// Adopt the sign-in the store holds now (the caller read it). The set already held changes
    /// nothing, and leaves a renewal in flight alone.
    pub fn set_tokens(&mut self, tokens: Option<TokenSet>, out: &mut AuthOutput) {
        if tokens.as_ref().map(|t| &t.access_token) == self.tokens.as_ref().map(|t| &t.access_token) {
            return;
        }
        self.adopt(tokens, out);
    }

    /// Start a sign-in; one already running is abandoned (its listener closes, its result would be
    /// ignored).
    pub fn sign_in(&mut self, ids: &mut Ids, seed: &LoginSeed, provider: Option<String>, out: &mut AuthOutput) {
        self.cancel_sign_in(out);
        let login = Login::start(&self.target(), seed, provider, ids, &mut out.effects);
        self.login = Some(login);
    }

    /// Whether a sign-in runs (or its tokens are being stored).
    pub fn signing_in(&self) -> bool {
        self.login.is_some() || self.writes.values().any(|p| matches!(p, Pending::SignedIn(_)))
    }

    /// Abandon a sign-in in progress (one whose tokens are already being stored still lands).
    pub fn cancel_sign_in(&mut self, out: &mut AuthOutput) {
        if let Some(login) = self.login.take() {
            login.cancel(&mut out.effects);
        }
    }

    /// Forget the sign-in (and abandon one in progress).
    pub fn sign_out(&mut self, ids: &mut Ids, out: &mut AuthOutput) {
        self.cancel_sign_in(out);
        // A sign-in still being stored must not count once the sign-out is answered.
        self.writes.retain(|_, p| !matches!(p, Pending::SignedIn(_)));
        self.replace(None, out);
        self.write(ids, SignInWrite::SignedOut, Pending::SignedOut, out);
    }

    fn login_input(&mut self, now: Millis, ids: &mut Ids, input: Input, out: &mut AuthOutput) {
        let Some(mut login) = self.login.take() else { return };
        let outcome = login.handle(now, &self.target(), ids, input, &mut out.effects, &mut out.sign_in);
        match outcome {
            Outcome::Continue => self.login = Some(login),
            Outcome::Failed(reason) => out.sign_in.push(SignInEvent::Failed { reason }),
            Outcome::Done(set) => {
                let write = SignInWrite::SignedIn { tokens: stored_text(&set), issued_by: self.base_url.clone() };
                self.write(ids, write, Pending::SignedIn(set), out);
            }
        }
    }
}
