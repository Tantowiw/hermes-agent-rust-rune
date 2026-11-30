//! The input journal: a sent message survives the app crashing mid-send, and is never admitted
//! twice (`apps/desktop/docs/canonical-gateway-protocol.md` § Session and input identities;
//! Electron's `prepared-submissions.ts` and its native atomic-file store).
//!
//! - **Journal first**: every `prompt.submit` gets its own `input_id`, and the exact request
//!   (that id included) is written to a durable store ([`Effect::KvPut`]) before it is sent. Only
//!   once the store says it is durable does it go on the wire; a write that fails sends nothing.
//! - **Retired only by its receipt**: the entry is removed once the gateway answers with a receipt
//!   that is this input's admission (an `admission_id`, the requested session in `ref`, a status
//!   `queued` / `started` / `terminal` / `unknown`), or, on a retry, says this id was already
//!   admitted with another payload (`admission_conflict` on `request_id`: the original stands).
//!   Anything else keeps it: a lost connection or a timeout ([`SubmissionEvent::Uncertain`]: it
//!   may have been admitted), a refusal the gateway gave before admitting
//!   ([`SubmissionEvent::Refused`]: it was not), a receipt that does not match.
//! - **Not an outbox for what may have been sent**: an uncertain input is never sent again by
//!   itself. It is listed (the entries left by a crash are [loaded](crate::Gateway::load_journal)
//!   at start) and only an explicit [retry](crate::Gateway::retry_submission) sends it again,
//!   byte for byte with the same `input_id`. The gateway keeps every admission's identity durably
//!   (principal, session, request id) and compares the payload: a retry of an input it already
//!   admitted answers that admission's receipt and starts nothing. So a message is never lost and
//!   never admitted twice, whether the crash came before the send, during it, or before its
//!   receipt was read.
//! - **What provably never left goes out when it can**: an input journaled while disconnected (or
//!   while its session is being re-subscribed after a reconnect) has not been sent; it is sent
//!   once the connection (and the session's subscription) is back ([`SubmissionEvent::Deferred`]).
//! - A failed removal (a full disk) only leaves an entry a retry would settle harmlessly
//!   ([`SubmissionEvent::StoreFailed`]).
//!
//! Each entry is one key of the store (the `input_id`), so writers of different entries never
//! touch each other's.

use hermes_platform::{Effect, Input, OpId, Sensitive};
use hermes_proto::RpcError;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The longest input id (the store's key limit).
pub const INPUT_ID_MAX: usize = 64;

/// One journaled input.
#[derive(Clone, PartialEq)]
pub struct JournalEntry {
    pub input_id: String,
    pub session_id: String,
    pub profile: Option<String>,
    /// The exact `prompt.submit` params, `input_id` included: a retry sends them unchanged.
    pub params: Sensitive<Value>,
    /// Typed order across this journal's runs: inputs go out (and are listed) by it, never by id.
    /// An entry written before it existed reads as 0.
    pub seq: u64,
}

impl fmt::Debug for JournalEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JournalEntry")
            .field("input_id", &self.input_id)
            .field("session_id", &self.session_id)
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl JournalEntry {
    fn to_bytes(&self) -> Vec<u8> {
        json!({"version": 1, "input_id": self.input_id, "seq": self.seq, "params": self.params.0})
            .to_string()
            .into_bytes()
    }

    fn from_bytes(key: &str, bytes: &[u8]) -> Option<JournalEntry> {
        let doc: Value = serde_json::from_slice(bytes).ok()?;
        if doc.get("version").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        let params = doc.get("params")?.clone();
        let input_id = doc.get("input_id")?.as_str()?.to_owned();
        // The gateway reads `submission_id` before `input_id`: an entry carrying one would retry
        // under another identity than its key.
        if input_id != key
            || params.get("input_id").and_then(Value::as_str) != Some(key)
            || params.get("submission_id").is_some()
        {
            return None;
        }
        let session_id = params.get("session_id")?.as_str()?.to_owned();
        params.get("text")?.as_str()?;
        let profile = params.get("profile").and_then(Value::as_str).map(str::to_owned);
        let seq = doc.get("seq").and_then(Value::as_u64).unwrap_or(0);
        Some(JournalEntry { input_id, session_id, profile, params: Sensitive(params), seq })
    }
}

/// What became of a journaled input, for the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum SubmissionEvent {
    /// The journal was read: these inputs of an earlier run (a crash, a lost receipt) wait for an
    /// explicit retry or discard. `unreadable`: keys whose entry did not parse (kept as they are
    /// until discarded).
    Loaded { input_ids: Vec<String>, unreadable: Vec<String> },
    /// The journal could not be read.
    LoadFailed { reason: String },
    /// Not journaled, so not sent: nothing happened. The text is still the caller's.
    NotSent { input_id: String, reason: String },
    /// Journaled but not sent yet (not connected, or its session is being re-subscribed): it goes
    /// out by itself when it can.
    Deferred { input_id: String, reason: String },
    /// The gateway admitted it (or had admitted it before: an exact retry answers the same
    /// admission). `receipt` is the gateway's answer; the entry is retired.
    Admitted { input_id: String, admission_id: Option<String>, status: String, receipt: Sensitive<Value> },
    /// The gateway refused it before admitting anything (`reason` is its `data.reason` and
    /// message): kept, to retry once the cause is fixed or to discard.
    Refused { input_id: String, reason: String },
    /// Whether it was admitted is unknown (it may have been): kept for an explicit retry.
    Uncertain { input_id: String, reason: String },
    /// Removed by the caller without being admitted (as far as this client knows).
    Discarded { input_id: String },
    /// The store could not remove a settled entry; it may come back on a later load, where a
    /// retry settles it as the admission it is.
    StoreFailed { input_id: String, reason: String },
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    /// Being written to the store.
    Journaling(OpId),
    /// Journaled, never on the wire: goes out when it can.
    Unsent,
    /// Journaled; `prompt.submit` in flight.
    Sending,
    /// Journaled; no receipt (uncertain, or refused).
    Waiting,
    /// Settled; its removal from the store is in flight.
    Retiring(OpId),
}

#[derive(Debug)]
struct Tracked {
    entry: JournalEntry,
    state: State,
    /// Created by this run and never answered yet: an `admission_conflict` to its first attempt
    /// means the id was reused for another message, not that this one was admitted.
    fresh: bool,
}

#[derive(Debug)]
enum Op {
    List,
    Put(String),
    Delete(String),
}

/// What the journal asks the gateway to do.
#[derive(Debug, Default)]
pub(crate) struct JournalOutput {
    pub effects: Vec<Effect>,
    pub events: Vec<SubmissionEvent>,
    /// Send `prompt.submit` with these params for this input.
    pub send: Vec<(String, Sensitive<Value>)>,
}

/// The journal of one gateway connection (one store).
#[derive(Debug)]
pub(crate) struct Journal {
    store: String,
    entries: BTreeMap<String, Tracked>,
    /// Keys a load found but could not read (removable with a discard).
    unreadable: BTreeSet<String>,
    ops: BTreeMap<OpId, Op>,
    /// The next input's [`JournalEntry::seq`]: past every entry this journal has seen.
    next_seq: u64,
}

/// The receipt fields that make it this input's admission.
fn receipt_matches(receipt: &Value, session_id: &str) -> Option<(Option<String>, String)> {
    if receipt.get("voice_stopped").and_then(Value::as_bool) == Some(true) && receipt.get("admission_id").is_none() {
        // A typed stop phrase ended the session's voice chat: settled, nothing admitted.
        return Some((None, "voice_stopped".into()));
    }
    let admission_id = receipt.get("admission_id")?.as_str()?.to_owned();
    if receipt.get("ref").and_then(|r| r.get("session_id")).and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    let status = receipt.get("status")?.as_str()?;
    matches!(status, "queued" | "started" | "terminal" | "unknown").then(|| (Some(admission_id), status.to_owned()))
}

/// `admission_conflict` on `request_id`: this id was admitted earlier with another payload.
fn admitted_elsewhere(error: &RpcError) -> bool {
    error.reason() == Some("admission_conflict")
        && error.data.as_ref().and_then(|d| d.get("field")).and_then(Value::as_str) == Some("request_id")
}

impl Journal {
    pub fn new(store: impl Into<String>) -> Journal {
        Journal {
            store: store.into(),
            entries: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            ops: BTreeMap::new(),
            next_seq: 1,
        }
    }

    /// The inputs held (not those being removed), in typed order.
    pub fn entries(&self) -> impl Iterator<Item = &JournalEntry> {
        let mut held: Vec<&JournalEntry> =
            self.entries.values().filter(|t| !matches!(t.state, State::Retiring(_))).map(|t| &t.entry).collect();
        held.sort_by_key(|e| e.seq);
        held.into_iter()
    }

    pub fn owns(&self, input: &Input) -> bool {
        match input {
            Input::KvDone { op, .. } | Input::KvListed { op, .. } => self.ops.contains_key(op),
            _ => false,
        }
    }

    pub fn load(&mut self, op: OpId, out: &mut JournalOutput) {
        self.ops.insert(op, Op::List);
        out.effects.push(Effect::KvList { op, store: self.store.clone() });
    }

    /// Journal a new input; it is sent once durable. `params` must name `session_id` and `text`.
    pub fn submit(&mut self, op: OpId, input_id: String, mut params: Value, out: &mut JournalOutput) {
        let not_sent = |reason: &str| SubmissionEvent::NotSent { input_id: input_id.clone(), reason: reason.into() };
        if input_id.is_empty() || input_id.len() > INPUT_ID_MAX {
            return out.events.push(not_sent("an input id must be 1 to 64 bytes"));
        }
        if self.entries.contains_key(&input_id) || self.unreadable.contains(&input_id) {
            return out.events.push(not_sent("this input id is already journaled: retry or discard it"));
        }
        let Some(object) = params.as_object_mut() else {
            return out.events.push(not_sent("prompt.submit params must be an object"));
        };
        let (Some(session_id), Some(_)) = (
            object.get("session_id").and_then(Value::as_str).map(str::to_owned),
            object.get("text").and_then(Value::as_str),
        ) else {
            return out.events.push(not_sent("prompt.submit needs session_id and text"));
        };
        // One identity: the journal's key is the wire's.
        object.remove("submission_id");
        object.insert("input_id".into(), json!(input_id));
        let profile = object.get("profile").and_then(Value::as_str).map(str::to_owned);
        let seq = self.next_seq;
        self.next_seq += 1;
        let entry = JournalEntry { input_id: input_id.clone(), session_id, profile, params: Sensitive(params), seq };
        out.effects.push(Effect::KvPut {
            op,
            store: self.store.clone(),
            key: input_id.clone(),
            value: Sensitive(entry.to_bytes()),
        });
        self.ops.insert(op, Op::Put(input_id.clone()));
        self.entries.insert(input_id, Tracked { entry, state: State::Journaling(op), fresh: true });
    }

    /// Send a kept input again, unchanged. `false` when there is nothing to retry under that id
    /// (unknown, being written, sent or removed).
    pub fn retry(&mut self, input_id: &str, out: &mut JournalOutput) -> bool {
        let Some(tracked) =
            self.entries.get_mut(input_id).filter(|t| matches!(t.state, State::Waiting | State::Unsent))
        else {
            return false;
        };
        tracked.state = State::Sending;
        out.send.push((input_id.to_owned(), tracked.entry.params.clone()));
        true
    }

    /// Remove a kept (or unreadable) input without sending it.
    pub fn discard(&mut self, op: OpId, input_id: &str, out: &mut JournalOutput) -> bool {
        let kept = self.entries.get(input_id).is_some_and(|t| matches!(t.state, State::Waiting | State::Unsent));
        if !kept && !self.unreadable.remove(input_id) {
            return false;
        }
        self.retire(op, input_id, out);
        out.events.push(SubmissionEvent::Discarded { input_id: input_id.to_owned() });
        true
    }

    /// Remove `input_id` from the store; it stays known (and out of a racing load) until done.
    fn retire(&mut self, op: OpId, input_id: &str, out: &mut JournalOutput) {
        if let Some(tracked) = self.entries.get_mut(input_id) {
            tracked.state = State::Retiring(op);
        }
        self.ops.insert(op, Op::Delete(input_id.to_owned()));
        out.effects.push(Effect::KvDelete { op, store: self.store.clone(), key: input_id.to_owned() });
    }

    /// Unsent inputs whose session `ready` admits now, marked as sending, in typed order (a
    /// session's messages must reach it as they were typed).
    pub fn take_unsent(&mut self, ready: impl Fn(&str) -> bool, out: &mut JournalOutput) {
        let mut due: Vec<(&String, &mut Tracked)> =
            self.entries.iter_mut().filter(|(_, t)| t.state == State::Unsent && ready(&t.entry.session_id)).collect();
        due.sort_by_key(|(_, t)| t.entry.seq);
        for (id, tracked) in due {
            tracked.state = State::Sending;
            out.send.push((id.clone(), tracked.entry.params.clone()));
        }
    }

    pub fn handle(&mut self, input: Input, out: &mut JournalOutput) {
        match input {
            Input::KvListed { op, result } => {
                if !matches!(self.ops.remove(&op), Some(Op::List)) {
                    return;
                }
                match result {
                    Ok(listed) => {
                        let mut loaded = Vec::new();
                        let mut unreadable = Vec::new();
                        for (key, bytes) in listed {
                            // This run's own (sending, or being removed) stay as they are.
                            if self.entries.contains_key(&key) {
                                continue;
                            }
                            match JournalEntry::from_bytes(&key, &bytes.0) {
                                Some(entry) => {
                                    self.next_seq = self.next_seq.max(entry.seq + 1);
                                    loaded.push((entry.seq, key.clone()));
                                    let tracked = Tracked { entry, state: State::Waiting, fresh: false };
                                    self.entries.insert(key, tracked);
                                }
                                None => {
                                    self.unreadable.insert(key.clone());
                                    unreadable.push(key);
                                }
                            }
                        }
                        loaded.sort();
                        let input_ids = loaded.into_iter().map(|(_, key)| key).collect();
                        out.events.push(SubmissionEvent::Loaded { input_ids, unreadable });
                    }
                    Err(reason) => out.events.push(SubmissionEvent::LoadFailed { reason }),
                }
            }
            Input::KvDone { op, result } => match self.ops.remove(&op) {
                Some(Op::Put(input_id)) => {
                    let Some(tracked) = self.entries.get_mut(&input_id) else { return };
                    if tracked.state != State::Journaling(op) {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            tracked.state = State::Sending;
                            out.send.push((input_id, tracked.entry.params.clone()));
                        }
                        Err(reason) => {
                            self.entries.remove(&input_id);
                            out.events.push(SubmissionEvent::NotSent {
                                input_id,
                                reason: format!("the input journal could not be written: {reason}"),
                            });
                        }
                    }
                }
                Some(Op::Delete(input_id)) => {
                    if self.entries.get(&input_id).is_some_and(|t| t.state == State::Retiring(op)) {
                        self.entries.remove(&input_id);
                    }
                    if let Err(reason) = result {
                        out.events.push(SubmissionEvent::StoreFailed { input_id, reason });
                    }
                }
                Some(Op::List) | None => {}
            },
            _ => {}
        }
    }

    /// `prompt.submit` for `input_id` answered.
    pub fn answered(&mut self, op: OpId, input_id: &str, result: Result<Value, RpcError>, out: &mut JournalOutput) {
        let Some(tracked) = self.entries.get_mut(input_id).filter(|t| t.state == State::Sending) else { return };
        let fresh = std::mem::replace(&mut tracked.fresh, false);
        let id = input_id.to_owned();
        match result {
            Ok(receipt) => match receipt_matches(&receipt, &tracked.entry.session_id) {
                Some((admission_id, status)) => {
                    self.retire(op, input_id, out);
                    out.events.push(SubmissionEvent::Admitted {
                        input_id: id,
                        admission_id,
                        status,
                        receipt: Sensitive(receipt),
                    });
                }
                None => {
                    tracked.state = State::Waiting;
                    let reason = "the gateway's answer is not this input's admission receipt".into();
                    out.events.push(SubmissionEvent::Uncertain { input_id: id, reason });
                }
            },
            Err(error) if admitted_elsewhere(&error) && !fresh => {
                // A retry of an input admitted before (with a payload that differs now): the
                // original admission stands.
                self.retire(op, input_id, out);
                out.events.push(SubmissionEvent::Admitted {
                    input_id: id,
                    admission_id: None,
                    status: "terminal".into(),
                    receipt: Sensitive(Value::Null),
                });
            }
            Err(error) if admitted_elsewhere(&error) => {
                tracked.state = State::Waiting;
                let reason = "this input id was already used for another message: discard it and send anew".into();
                out.events.push(SubmissionEvent::Refused { input_id: id, reason });
            }
            // A refusal the authority gave (it names a reason) is raised before anything is
            // written: nothing was admitted.
            Err(error) if error.reason().is_some() => {
                tracked.state = State::Waiting;
                let reason = format!("{}: {}", error.reason().unwrap_or_default(), error.message);
                out.events.push(SubmissionEvent::Refused { input_id: id, reason });
            }
            Err(error) => {
                tracked.state = State::Waiting;
                out.events.push(SubmissionEvent::Uncertain {
                    input_id: id,
                    reason: format!("{} {}", error.code, error.message),
                });
            }
        }
    }

    /// `prompt.submit` for `input_id` went out and got no answer (the socket went, a timeout).
    pub fn unanswered(&mut self, input_id: &str, reason: String, out: &mut JournalOutput) {
        let Some(tracked) = self.entries.get_mut(input_id).filter(|t| t.state == State::Sending) else { return };
        tracked.state = State::Waiting;
        tracked.fresh = false;
        out.events.push(SubmissionEvent::Uncertain { input_id: input_id.to_owned(), reason });
    }

    /// `prompt.submit` for `input_id` could not go out now (it never left): it goes when it can.
    pub fn unsent(&mut self, input_id: &str, reason: String, out: &mut JournalOutput) {
        let Some(tracked) = self.entries.get_mut(input_id).filter(|t| t.state == State::Sending) else { return };
        tracked.state = State::Unsent;
        out.events.push(SubmissionEvent::Deferred { input_id: input_id.to_owned(), reason });
    }
}

#[cfg(test)]
mod tests;
