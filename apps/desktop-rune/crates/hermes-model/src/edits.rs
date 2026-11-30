//! Changing a session: its title, whether it is archived, its model; and the model catalog.
//!
//! All three travel as `session.mutate`, fenced by the revision the client last saw
//! (`expected_revision`; a model change also fences the execution generation), exactly as
//! Electron's `CanonicalDesktopProtocol` sends them (`apps/desktop/src/api/canonical-protocol.ts`):
//!
//! - **One request per intent.** The same edit asked again while its answer is unknown (the
//!   connection dropped) reuses its request id and revision, so the owner recognises an exact
//!   retry instead of applying it twice. A typed refusal or an answer retires it. So does any
//!   other edit of the session (only the very next control may retry an ambiguous one) and a
//!   newer revision (an acknowledged edit, another client's `session.updated`): replaying a
//!   request id after that would return the owner's stale receipt for a later, equal edit.
//! - **A refusal names the current fences** (`data.revision`, `data.execution_generation`); they
//!   are adopted (never moved backwards) so the next attempt presents them.
//! - **A value pick is retried once at the fresh fences** (the model: re-applying it is harmless),
//!   a metadata edit is not (`retryableFence`: a rename or archive could overwrite another
//!   client's edit, so the user sees that it changed elsewhere and asks again).
//! - **A guarded model** (cost, data policy, large context) answers `confirmation_required` with
//!   a one-time token and writes nothing; the user's confirmation resends it with the token
//!   (`payload.confirm`). A resend that is asked to confirm again is a failure, never a loop.
//!
//! The model has no ids of its own: the app supplies each edit's request id, and the one
//! automatic retry derives its own from it.

use crate::{Command, Failure, OpenSession, State, Tag};
use hermes_wire::types::ModelOptionsResult;
use serde_json::{Value, json};

/// What the user changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Rename { title: String },
    Archive { archived: bool },
    Model { model: String, provider: String },
}

impl Edit {
    fn operation(&self) -> &'static str {
        match self {
            Edit::Rename { .. } => "rename",
            Edit::Archive { .. } => "archive",
            Edit::Model { .. } => "model",
        }
    }

    fn payload(&self) -> Value {
        match self {
            Edit::Rename { title } => json!({"title": title}),
            Edit::Archive { archived } => json!({"archived": archived}),
            Edit::Model { model, provider } => json!({"model": model, "provider": provider}),
        }
    }
}

/// Where an edit stands, for the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditState {
    /// Sent; the answer has not come.
    Working,
    /// It did not apply (the reason, in words a user can act on).
    Failed(String),
    /// It was accepted but not applied now (a pick during a turn waits for the next one).
    Deferred(String),
}

/// The edit the view shows the state of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEdit {
    pub edit: Edit,
    pub state: EditState,
}

/// A guarded model the user is asked to confirm. Nothing was applied.
#[derive(Clone, PartialEq)]
pub struct ModelConfirm {
    /// The model the gateway resolved the pick to (what the dialog names).
    pub model: String,
    pub provider: String,
    /// What the user picked: a confirmation resends this, with the token (the token is bound to
    /// the owner's resolution of exactly this selection).
    pick_model: String,
    pick_provider: String,
    /// The gateway's combined warning.
    pub message: String,
    /// `(kind, title)` of each guard that flagged the target (`cost`, `data_policy`, ...).
    pub warnings: Vec<(String, String)>,
    /// The owner's one-time token; a confirmation presents it. Never printed.
    token: String,
}

impl std::fmt::Debug for ModelConfirm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelConfirm").field("model", &self.model).field("provider", &self.provider).finish()
    }
}

/// A request sent and not settled: what an exact retry re-presents.
#[derive(Clone, PartialEq)]
pub(crate) struct Retained {
    request_id: String,
    expected_revision: i64,
    expected_generation: Option<i64>,
    edit: Edit,
    confirm: Option<String>,
    /// The one automatic retry at fresh fences was used.
    retried: bool,
    /// An exact retry may re-present it (retired by another edit or a newer revision; its answer
    /// is still read when it comes).
    replayable: bool,
}

impl std::fmt::Debug for Retained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The confirmation token is the owner's consent: it never prints.
        f.debug_struct("Retained")
            .field("request_id", &self.request_id)
            .field("expected_revision", &self.expected_revision)
            .field("confirmed", &self.confirm.is_some())
            .finish_non_exhaustive()
    }
}

impl Retained {
    fn params(&self, session_id: &str) -> Value {
        let mut payload = self.edit.payload();
        if let (Some(token), Some(o)) = (&self.confirm, payload.as_object_mut()) {
            o.insert("confirm".into(), json!(token));
        }
        let mut params = json!({
            "session_id": session_id,
            "request_id": self.request_id,
            "expected_revision": self.expected_revision,
            "operation": self.edit.operation(),
            "payload": payload,
        });
        if let Some(generation) = self.expected_generation {
            params["expected_generation"] = json!(generation);
        }
        params
    }
}

/// The model catalog (`model.options`): providers and their models, and the current pick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCatalog {
    pub options: Option<ModelOptionsResult>,
    pub loading: bool,
    pub error: Option<String>,
    pub(crate) generation: u64,
}

/// Ask for the catalog (for `session_id`'s own selection when given).
pub(crate) fn load_options(state: &mut State, session_id: Option<String>, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let catalog = &mut state.models;
    catalog.generation += 1;
    catalog.loading = true;
    let tag = Tag::ModelOptions { epoch, generation: catalog.generation };
    let params = session_id.map_or_else(|| json!({}), |id| json!({"session_id": id}));
    out.push(Command::Call { tag, method: "model.options", params });
}

pub(crate) fn options_answered(state: &mut State, generation: u64, result: Result<Value, Failure>) {
    let catalog = &mut state.models;
    if generation != catalog.generation {
        return;
    }
    catalog.loading = false;
    match result.and_then(|v| serde_json::from_value::<ModelOptionsResult>(v).map_err(|e| Failure::new(e.to_string())))
    {
        Ok(options) => {
            catalog.options = Some(options);
            catalog.error = None;
        }
        Err(e) => catalog.error = Some(e.message),
    }
}

/// The user asks for `edit` on `session_id`.
pub(crate) fn start(state: &mut State, session_id: &str, edit: Edit, request_id: String, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let Some(open) = state.open.get_mut(session_id) else { return };
    if matches!(edit, Edit::Model { .. }) {
        open.model_confirm = None;
    }
    let fail = |open: &mut OpenSession, why: &str| {
        open.edit = Some(PendingEdit { edit: edit.clone(), state: EditState::Failed(why.to_owned()) });
        open.version += 1;
    };
    let Some(revision) = open.revision else {
        return fail(open, "This session is still loading. Try again in a moment.");
    };
    let generation = matches!(edit, Edit::Model { .. }).then_some(open.execution_generation);
    if generation == Some(None) {
        return fail(open, "This session is not connected right now. Try again once it is.");
    }
    // Only the very next control may retry an ambiguous one: every other request of the session
    // can no longer be replayed. The same edit still unanswered keeps its request id and fences.
    for r in open.retained.iter_mut().filter(|r| !(r.edit == edit && r.confirm.is_none())) {
        r.replayable = false;
    }
    let retained = match open.retained.iter().find(|r| r.replayable && r.edit == edit && r.confirm.is_none()) {
        Some(r) => r.clone(),
        None => {
            let r = Retained {
                request_id,
                expected_revision: revision,
                expected_generation: generation.flatten(),
                edit: edit.clone(),
                confirm: None,
                retried: false,
                replayable: true,
            };
            open.retained.push(r.clone());
            r
        }
    };
    send(open, epoch, session_id, retained, out);
}

/// The user confirms the guarded model the gateway asked about.
pub(crate) fn confirm(state: &mut State, session_id: &str, request_id: String, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let Some(open) = state.open.get_mut(session_id) else { return };
    let (Some(ask), Some(revision), Some(generation)) =
        (open.model_confirm.take(), open.revision, open.execution_generation)
    else {
        return;
    };
    let edit = Edit::Model { model: ask.pick_model, provider: ask.pick_provider };
    for r in &mut open.retained {
        r.replayable = false;
    }
    let retained = Retained {
        request_id,
        expected_revision: revision,
        expected_generation: Some(generation),
        edit,
        confirm: Some(ask.token),
        retried: false,
        replayable: true,
    };
    open.retained.push(retained.clone());
    send(open, epoch, session_id, retained, out);
}

/// The user keeps the current model: nothing was applied, so nothing is undone.
pub(crate) fn decline(state: &mut State, session_id: &str) {
    if let Some(open) = state.open.get_mut(session_id) {
        open.model_confirm = None;
        open.version += 1;
    }
}

fn send(open: &mut OpenSession, epoch: u64, session_id: &str, retained: Retained, out: &mut Vec<Command>) {
    open.edit = Some(PendingEdit { edit: retained.edit.clone(), state: EditState::Working });
    open.version += 1;
    let tag = Tag::Mutate { epoch, session_id: session_id.to_owned(), request_id: retained.request_id.clone() };
    out.push(Command::Call { tag, method: "session.mutate", params: retained.params(session_id) });
}

/// A mutation's answer.
pub(crate) fn answered(
    state: &mut State,
    session_id: &str,
    request_id: &str,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let epoch = state.epoch();
    let Some(open) = state.open.get_mut(session_id) else { return };
    let Some(index) = open.retained.iter().position(|r| r.request_id == request_id) else {
        return; // retired already (a newer attempt answered)
    };
    open.version += 1;
    match result {
        Ok(answer) => {
            let retained = open.retained.remove(index);
            applied(state, session_id, retained, &answer);
        }
        // The owner answered with a typed refusal: the request is over, and it names the fences.
        Err(Failure { code: Some(_), data, message }) => {
            let retained = open.retained.remove(index);
            adopt_fences(open, data.as_ref());
            let reason = data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str).unwrap_or_default();
            let fenced = matches!(reason, "revision_conflict" | "stale_generation");
            let has_fresh = data.as_ref().is_some_and(|d| d.get("revision").is_some());
            // Only the pick the view still shows may retry: a newer pick replaced it.
            let current = open.edit.as_ref().is_some_and(|p| p.edit == retained.edit);
            if fenced && has_fresh && !retained.retried && current && matches!(retained.edit, Edit::Model { .. }) {
                // Re-applying the same model is harmless: once, at the fences the owner named.
                let (Some(revision), generation) = (open.revision, open.execution_generation) else { return };
                let again = Retained {
                    request_id: format!("{}-retry", retained.request_id),
                    expected_revision: revision,
                    expected_generation: generation,
                    retried: true,
                    replayable: true,
                    ..retained
                };
                open.retained.push(again.clone());
                send(open, epoch, session_id, again, out);
                return;
            }
            // A refusal of an edit the view no longer shows (a newer one replaced it) says nothing.
            if current {
                let why = refusal_text(reason, &message);
                open.edit = Some(PendingEdit { edit: retained.edit, state: EditState::Failed(why) });
            }
        }
        // No answer: whether it applied is unknown, so the request stays for an exact retry.
        Err(Failure { code: None, message, .. }) => {
            let edit = open.retained[index].edit.clone();
            let current = open.edit.as_ref().is_some_and(|p| p.edit == edit);
            if !open.retained[index].replayable {
                open.retained.remove(index); // nothing may replay it any more
            }
            if current {
                let why = format!("No answer from the gateway ({message}). Try again; nothing is applied twice.");
                open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
            }
        }
    }
}

/// The owner's current fences from a refusal, never moved backwards.
fn adopt_fences(open: &mut OpenSession, data: Option<&Value>) {
    let number = |key| data.and_then(|d| d.get(key)).and_then(Value::as_i64);
    if let Some(revision) = number("revision") {
        open.revision = open.revision.max(Some(revision));
    }
    if let Some(generation) = number("execution_generation") {
        open.execution_generation = open.execution_generation.max(Some(generation));
    }
}

fn refusal_text(reason: &str, message: &str) -> String {
    match reason {
        "revision_conflict" => "This session was changed somewhere else, so your change was not applied. Try again.",
        "stale_generation" => "The session moved on while you were choosing. Try again.",
        "session_busy" => "The session is busy right now. Try again when it is idle.",
        _ if !message.is_empty() => return message.to_owned(),
        _ => "The gateway refused the change.",
    }
    .to_owned()
}

fn applied(state: &mut State, session_id: &str, retained: Retained, answer: &Value) {
    let Some(open) = state.open.get_mut(session_id) else { return };
    if let Some(revision) = answer.get("revision").and_then(Value::as_i64) {
        open.revision = open.revision.max(Some(revision));
        supersede(open, revision);
    }
    adopt_fences(open, Some(answer));
    // Only the edit the view shows is settled by this answer; a newer one stays on screen.
    let shown = open.edit.as_ref().is_some_and(|p| p.edit == retained.edit);
    if shown {
        open.edit = None;
    }
    match retained.edit {
        Edit::Rename { title } => {
            // The receipt's title is the stored one (the owner may have tidied it).
            let title = answer.get("title").and_then(Value::as_str).map_or(title, str::to_owned);
            open.info.insert("title".into(), json!(title));
            state.sessions.set_title(session_id, &title);
        }
        Edit::Archive { archived: true } => {
            state.sessions.remove(session_id);
            // An archived session leaves the screen (Electron leaves it too); its row is gone.
            if state.active_session.as_deref() == Some(session_id) {
                state.active_session = None;
            }
        }
        Edit::Archive { archived: false } => {}
        Edit::Model { model, provider } => match answer.get("status").and_then(Value::as_str) {
            // The answer to a pick a newer one replaced: confirming or waiting on it would undo
            // the newer pick.
            Some("confirmation_required" | "deferred") if !shown => {}
            Some("confirmation_required") => {
                model_asked(open, retained.confirm.is_some(), answer, (model.clone(), provider.clone()));
            }
            Some("deferred") => {
                let note = format!("{model} will be used from the next turn.");
                open.edit =
                    Some(PendingEdit { edit: Edit::Model { model, provider }, state: EditState::Deferred(note) });
            }
            _ => {
                open.info.insert("model".into(), json!(model));
                open.info.insert("provider".into(), json!(provider));
            }
        },
    }
}

/// The gateway asks before it applies a flagged model.
fn model_asked(open: &mut OpenSession, was_confirmed: bool, answer: &Value, pick: (String, String)) {
    let text = |key| answer.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    if was_confirmed {
        // Asked twice: something is wrong. Never loop.
        let edit = Edit::Model { model: text("target_model"), provider: text("target_provider") };
        let why = "The gateway asked for confirmation again, so the model was not changed.".to_owned();
        open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
        return;
    }
    let Some(token) = answer.get("confirm").and_then(Value::as_str).map(str::to_owned) else {
        let edit = Edit::Model { model: text("target_model"), provider: text("target_provider") };
        let why = "The gateway wants a confirmation this app cannot give.".to_owned();
        open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
        return;
    };
    let warnings = answer
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|w| {
            let field = |k| w.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
            (field("kind"), field("title"))
        })
        .collect();
    open.model_confirm = Some(ModelConfirm {
        model: text("target_model"),
        provider: text("target_provider"),
        pick_model: pick.0,
        pick_provider: pick.1,
        message: text("confirm_message"),
        warnings,
        token,
    });
}

/// A newer revision settles every older request: it applied before, or can only be refused, and
/// replaying its id would return a stale receipt for a later, equal edit.
pub(crate) fn supersede(open: &mut OpenSession, revision: i64) {
    for r in open.retained.iter_mut().filter(|r| r.expected_revision < revision) {
        r.replayable = false;
    }
}

/// A pick made during a turn is decided at the turn's boundary, and the outcome arrives as a
/// `session.updated` (`deferred-pick.ts`): a guarded target asks the user then, a refused one says
/// so. Whatever the view promised ("used from the next turn") is replaced by the outcome.
pub(crate) fn deferred_outcome(open: &mut OpenSession, update: &Value) {
    if update.get("operation").and_then(Value::as_str) != Some("model") {
        return;
    }
    let text = |key| update.get(key).and_then(Value::as_str).map(str::to_owned);
    let pick = update.get("payload");
    let pick_field = |key| pick.and_then(|p| p.get(key)).and_then(Value::as_str).map(str::to_owned);
    let waiting =
        open.edit.as_ref().is_some_and(|p| matches!((&p.edit, &p.state), (Edit::Model { .. }, EditState::Deferred(_))));
    match update.get("status").and_then(Value::as_str) {
        Some("confirmation_required") if update.get("confirm").and_then(Value::as_str).is_some() => {
            let (model, provider) = match (pick_field("model"), pick_field("provider")) {
                (Some(m), p) => (m, p.unwrap_or_default()),
                (None, _) => (text("target_model").unwrap_or_default(), text("target_provider").unwrap_or_default()),
            };
            let answer = json!({
                "confirm": update["confirm"], "target_model": text("target_model").unwrap_or_else(|| model.clone()),
                "target_provider": text("target_provider").unwrap_or_else(|| provider.clone()),
                "confirm_message": update.get("confirm_message"), "warnings": update.get("warnings"),
            });
            model_asked(open, false, &answer, (model, provider));
            if waiting {
                open.edit = None;
            }
        }
        Some("refused") => {
            let model = text("target_model").unwrap_or_default();
            let reason = text("reason").unwrap_or_else(|| "refused".to_owned());
            let why = format!("{model} was not applied: {reason}");
            open.edit = Some(PendingEdit {
                edit: Edit::Model { model, provider: text("provider").unwrap_or_default() },
                state: EditState::Failed(why),
            });
        }
        _ => {}
    }
}
