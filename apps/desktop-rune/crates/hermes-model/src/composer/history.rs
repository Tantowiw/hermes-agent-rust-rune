//! Up and Down in the message field walk the messages this session has sent (Electron's
//! `composer-input-history`): the ring is read from the transcript each time (never mirrored), the
//! newest first; what was typed when browsing began is kept and comes back when Down passes the
//! newest.

use crate::transcript::Entry;
use crate::{State, Words};

/// Where the walk is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browse {
    /// 0 is the newest message.
    cursor: usize,
    /// The draft before the walk began.
    snapshot: Words,
}

/// The session's sent messages, newest first: the transcript's, then this client's still queued.
fn ring(state: &State, session_id: &str) -> Vec<String> {
    let Some(open) = state.open.get(session_id) else { return Vec::new() };
    let queued = open.transcript.queued.iter().map(|u| u.text.as_str());
    let sent = open.transcript.rows.iter().filter_map(|r| match &r.entry {
        Entry::User(u) => Some(u.text.as_str()),
        _ => None,
    });
    let mut all: Vec<&str> = sent.chain(queued).map(str::trim).filter(|t| !t.is_empty()).collect();
    all.reverse();
    all.into_iter().map(str::to_owned).collect()
}

pub fn browsing(state: &State, session_id: &str) -> bool {
    state.composers.get(session_id).is_some_and(|c| c.history.is_some())
}

/// Step to the next older message. False when there is none (the ring is empty, or the oldest is
/// showing).
pub(crate) fn older(state: &mut State, session_id: &str) -> bool {
    let ring = ring(state, session_id);
    if ring.is_empty() {
        return false;
    }
    let draft = state.drafts.get(session_id).cloned().unwrap_or_default();
    let composer = state.composers.entry(session_id.to_owned()).or_default();
    let cursor = match composer.history.as_mut() {
        None => {
            composer.history = Some(Browse { cursor: 0, snapshot: Words(draft) });
            0
        }
        Some(b) if b.cursor + 1 < ring.len() => {
            b.cursor += 1;
            b.cursor
        }
        Some(_) => return false,
    };
    state.drafts.insert(session_id.to_owned(), ring[cursor].clone());
    true
}

/// Step toward the present; past the newest, the draft that was there comes back. False when not
/// browsing.
pub(crate) fn newer(state: &mut State, session_id: &str) -> bool {
    let ring = ring(state, session_id);
    let Some(composer) = state.composers.get_mut(session_id) else { return false };
    let Some(browse) = composer.history.as_mut() else { return false };
    if browse.cursor > 0 && browse.cursor - 1 < ring.len() {
        browse.cursor -= 1;
        let text = ring[browse.cursor].clone();
        state.drafts.insert(session_id.to_owned(), text);
        return true;
    }
    let snapshot = composer.history.take().map(|b| b.snapshot.0).unwrap_or_default();
    state.drafts.insert(session_id.to_owned(), snapshot);
    true
}

/// A send (or another session) ends the walk.
pub(crate) fn reset(state: &mut State, session_id: &str) {
    if let Some(composer) = state.composers.get_mut(session_id) {
        composer.history = None;
    }
}
