//! The queue behind a running turn: editing a row, moving it to the back, and taking the next one.
//!
//! The queue lives in the gateway's FIFO (`session.info` `pending`), where every client sees it.
//! What the gateway offers for a row is in its `controls`, never assumed:
//!
//! - **Edit** (`replace`): `prompt.replace_queued` cancels the row and admits the edited text as a
//!   new admission at the back, in one write bound to the replaced admission. The edit stays open
//!   until the owner accepts it: a refusal (`admission_started`, `admission_conflict`,
//!   `queue_full`, `unsupported_control`, `not_found`) or a lost answer keeps what was typed, and
//!   saving again reuses the same `submission_id` for the same text (the owner replays a committed
//!   one instead of admitting it twice). Another text is another submission.
//! - **Move to the back** is the same call with the text unchanged: the gateway has no verb that
//!   moves a row up or reorders the FIFO, and this client has no queue of its own to reorder (a
//!   message sent while a turn runs is admitted by the gateway at once).
//! - **A row that started meanwhile** cannot be replaced: the edit ends with its text in the field,
//!   to be sent as a message of its own.
//! - **Take the next** (Cmd+Shift+K): hand the first row that offers `steer` to the running turn,
//!   or, with no turn to steer, send again the first of this client's messages that never reached
//!   the gateway.

use super::Control;
use crate::slash::Op;
use crate::transcript::Sending;
use crate::{Command, Failure, Queued, State, Tag, Words};
use hermes_text::{Text, msg};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditState {
    Editing,
    /// Sent; the owner has not said.
    Saving,
    /// Refused or not confirmed, with why; the text stays to save again.
    Failed(Text),
}

/// A queued prompt open for editing in the message field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEdit {
    pub admission_id: String,
    pub state: EditState,
    /// What was typed before the edit began: it comes back when the edit ends.
    stash: Words,
    /// The identity and the text of the save in flight or last tried.
    sent: Option<(String, Words)>,
}

/// Why the owner refused a replacement, in words (the gateway names it: `data.reason`, or the
/// message when it carries no data). A refusal it does not name is shown as it came.
fn refusal(failure: &Failure) -> Text {
    let named = failure.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str).unwrap_or(&failure.message);
    match named {
        "admission_started" => msg!("queue.refused.started").into(),
        "admission_conflict" => msg!("queue.refused.conflict").into(),
        "queue_full" => msg!("queue.refused.full").into(),
        "unsupported_control" => msg!("queue.refused.unsupported").into(),
        "not_found" => msg!("queue.refused.not_found").into(),
        _ => failure.text(),
    }
}

/// The rows an edit can take: queued, not running, and the owner serves `replace` for them.
fn editable(state: &State, session_id: &str) -> Vec<Queued> {
    state
        .open
        .get(session_id)
        .map(|o| {
            o.queue()
                .into_iter()
                .filter(|q| q.status != "started" && q.status != "unknown" && q.controls.iter().any(|c| c == "replace"))
                .collect()
        })
        .unwrap_or_default()
}

pub fn editing<'a>(state: &'a State, session_id: &str) -> Option<&'a QueueEdit> {
    state.composers.get(session_id)?.queue_edit.as_ref()
}

/// Whether a queued prompt can be opened for editing (the view offers Edit and Up opens the
/// newest).
pub fn can_edit(state: &State, session_id: &str, admission_id: &str) -> bool {
    editable(state, session_id).iter().any(|q| q.admission_id == admission_id)
}

/// Open `admission_id` (the newest editable row when `None`) in the message field.
pub(crate) fn begin(state: &mut State, session_id: &str, admission_id: Option<String>) {
    if editing(state, session_id).is_some() {
        return;
    }
    let rows = editable(state, session_id);
    let Some(row) = (match admission_id {
        Some(id) => rows.into_iter().find(|q| q.admission_id == id),
        None => rows.into_iter().last(),
    }) else {
        return;
    };
    let stash = Words(state.drafts.get(session_id).cloned().unwrap_or_default());
    super::history::reset(state, session_id);
    state.drafts.insert(session_id.to_owned(), row.text);
    let composer = state.composers.entry(session_id.to_owned()).or_default();
    composer.queue_edit =
        Some(QueueEdit { admission_id: row.admission_id, state: EditState::Editing, stash, sent: None });
    bump(state, session_id);
}

fn bump(state: &mut State, session_id: &str) {
    if let Some(open) = state.open.get_mut(session_id) {
        open.version += 1;
    }
}

/// End the edit, putting back what was typed before it.
fn finish(state: &mut State, session_id: &str) {
    let Some(edit) = state.composers.get_mut(session_id).and_then(|c| c.queue_edit.take()) else { return };
    state.drafts.insert(session_id.to_owned(), edit.stash.0);
    bump(state, session_id);
}

pub(crate) fn cancel(state: &mut State, session_id: &str) {
    if editing(state, session_id).is_some_and(|e| e.state != EditState::Saving) {
        finish(state, session_id);
    }
}

/// Up (older) and Down (newer) walk the rows being edited; Down past the newest ends the edit. The
/// text of the row left is not kept: only a save replaces a row.
pub(crate) fn step(state: &mut State, session_id: &str, newer: bool) {
    let Some(edit) = editing(state, session_id) else { return };
    if edit.state == EditState::Saving {
        return;
    }
    let rows = editable(state, session_id);
    let at = rows.iter().position(|q| q.admission_id == edit.admission_id);
    let next = match (at, newer) {
        (Some(i), true) if i + 1 < rows.len() => Some(i + 1),
        (Some(i), false) if i > 0 => Some(i - 1),
        (Some(_), false) => return,
        // The row is gone (it started): the neighbour in the direction asked, or the end.
        (None, _) => (!newer).then(|| rows.len().checked_sub(1)).flatten(),
        (Some(_), true) => None,
    };
    let Some(row) = next.and_then(|i| rows.into_iter().nth(i)) else {
        return finish(state, session_id);
    };
    state.drafts.insert(session_id.to_owned(), row.text);
    if let Some(edit) = state.composers.get_mut(session_id).and_then(|c| c.queue_edit.as_mut()) {
        edit.admission_id = row.admission_id;
        edit.state = EditState::Editing;
        edit.sent = None;
    }
    bump(state, session_id);
}

fn replace_call(
    state: &State,
    session_id: &str,
    admission_id: &str,
    submission_id: &str,
    text: &str,
    edit: bool,
) -> Command {
    let tag = Tag::Compose {
        epoch: state.epoch(),
        session_id: session_id.to_owned(),
        op: Op::Replace { admission_id: admission_id.to_owned(), submission_id: submission_id.to_owned(), edit },
    };
    Command::Call {
        tag,
        method: "prompt.replace_queued",
        params: json!({"session_id": session_id, "admission_id": admission_id, "submission_id": submission_id, "text": text}),
    }
}

/// Save the edit: Enter in the field, or its Save button. `submission_id` is a fresh id the app
/// made; a retry of the same text keeps the one it had.
pub(crate) fn save(state: &mut State, session_id: &str, submission_id: String, out: &mut Vec<Command>) {
    let Some(edit) = editing(state, session_id).cloned() else { return };
    if edit.state == EditState::Saving {
        return;
    }
    let text = state.drafts.get(session_id).map(|t| t.trim().to_owned()).unwrap_or_default();
    if text.is_empty() {
        return;
    }
    let Some(row) = editable(state, session_id).into_iter().find(|q| q.admission_id == edit.admission_id) else {
        // It started (or was withdrawn) meanwhile: the edit ends and its text stays in the field, so
        // the next Enter sends it as a message of its own. What was typed before the edit is kept
        // after it.
        let stash = edit.stash.0;
        if let Some(c) = state.composers.get_mut(session_id) {
            c.queue_edit = None;
        }
        let draft = if stash.trim().is_empty() { text } else { format!("{text}\n{stash}") };
        state.drafts.insert(session_id.to_owned(), draft);
        if let Some(open) = state.open.get_mut(session_id) {
            open.control_error = Some(msg!("queue.gone").into());
            open.version += 1;
        }
        return;
    };
    if row.text.trim() == text {
        return finish(state, session_id);
    }
    let id = match &edit.sent {
        Some((id, sent)) if sent.0 == text => id.clone(),
        _ => submission_id,
    };
    if let Some(e) = state.composers.get_mut(session_id).and_then(|c| c.queue_edit.as_mut()) {
        e.state = EditState::Saving;
        e.sent = Some((id.clone(), Words(text.clone())));
    }
    bump(state, session_id);
    out.push(replace_call(state, session_id, &edit.admission_id, &id, &text, true));
}

fn fail(state: &mut State, session_id: &str, why: Text) {
    if let Some(e) = state.composers.get_mut(session_id).and_then(|c| c.queue_edit.as_mut()) {
        e.state = EditState::Failed(why);
    }
    bump(state, session_id);
}

/// Send the row to the back of the queue, unchanged.
pub(crate) fn move_to_back(
    state: &mut State,
    session_id: &str,
    admission_id: String,
    submission_id: String,
    out: &mut Vec<Command>,
) {
    let Some(row) = editable(state, session_id).into_iter().find(|q| q.admission_id == admission_id) else { return };
    // One move at a time: a second press while the first is out would be refused as a row that
    // already started, and say so.
    if !state.composers.entry(session_id.to_owned()).or_default().moving.insert(admission_id.clone()) {
        return;
    }
    if let Some(open) = state.open.get_mut(session_id) {
        open.control_error = None;
        open.version += 1;
    }
    out.push(replace_call(state, session_id, &admission_id, &submission_id, &row.text, false));
}

/// The owner answered a replacement.
pub(crate) fn replaced(
    state: &mut State,
    session_id: &str,
    admission_id: &str,
    edit: bool,
    result: Result<Value, Failure>,
) {
    if !edit {
        if let Some(c) = state.composers.get_mut(session_id) {
            c.moving.remove(admission_id);
        }
        if let Err(e) = result
            && let Some(open) = state.open.get_mut(session_id)
        {
            open.control_error = Some(refusal(&e));
            open.version += 1;
        }
        return;
    }
    // Only the edit that sent it is settled by the answer.
    let mine =
        editing(state, session_id).is_some_and(|e| e.admission_id == admission_id && e.state == EditState::Saving);
    if !mine {
        return;
    }
    match result {
        Ok(_) => finish(state, session_id),
        Err(e) => fail(state, session_id, refusal(&e)),
    }
}

/// Cmd+Shift+K.
pub(crate) fn drain_next(state: &mut State, session_id: &str, out: &mut Vec<Command>) {
    let Some(open) = state.open.get(session_id) else { return };
    let steerable = open
        .running
        .then(|| open.queue().into_iter().find(|q| q.status == "queued" && q.controls.iter().any(|c| c == "steer")))
        .flatten();
    if let Some(row) = steerable {
        return super::control(state, session_id, Control::SteerQueued { admission_id: row.admission_id }, out);
    }
    // A message that never reached the gateway is the client's own queue: the first is sent again.
    let unsent = open
        .transcript
        .queued
        .iter()
        .find(|u| matches!(u.sending, Some(Sending::NotSent(_) | Sending::Deferred(_))))
        .and_then(|u| u.input_id.clone());
    if let Some(input_id) = unsent {
        crate::retry(state, input_id, out);
    }
}
