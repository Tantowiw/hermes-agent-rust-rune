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
//! - **Presets** are the model's reasoning effort and speed. The effort is the `reasoning`
//!   operation of the same mutation (`payload.effort`, fenced like a model pick: re-applying a
//!   level is harmless, so it too is retried once at the fences a refusal names). The speed has
//!   no mutation: it is `config.set key=fast` on the session (`applyModelPreset` in
//!   `store/model-presets.ts`), answered once, with no revision to fence; the newest pick of a
//!   session is the only one whose answer counts.
//!
//! The model has no ids of its own: the app supplies each edit's request id, and the one
//! automatic retry derives its own from it.

use crate::{Command, Failure, OpenSession, State, Tag};
use hermes_text::{Msg, Text, msg};
use hermes_wire::types::ModelOptionsResult;
use serde_json::{Value, json};

/// What the user changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Rename {
        title: String,
    },
    Archive {
        archived: bool,
    },
    Model {
        model: String,
        provider: String,
    },
    /// The reasoning effort (`none` turns thinking off; `reset` gives the level back to the
    /// profile).
    Reasoning {
        effort: String,
    },
    /// The speed tier (`normal`, `fast`, `ultrafast`): not a mutation, see the module docs.
    Speed {
        tier: String,
    },
    /// Compress the session's context. `focus` is the raw `/compress` argument string, which the
    /// owner parses the way every native surface does (`--preview` stays read-only, `here [N]` is
    /// a boundary), unless `literal`: then it is a topic typed into a field, which must never be
    /// read as a flag or a boundary. The one sanctioned exception to the cached-prefix rule.
    Compress {
        focus: Option<String>,
        literal: bool,
    },
}

impl Edit {
    fn operation(&self) -> &'static str {
        match self {
            Edit::Rename { .. } => "rename",
            Edit::Archive { .. } => "archive",
            Edit::Model { .. } => "model",
            Edit::Reasoning { .. } => "reasoning",
            // Never sent as a mutation (`start` answers it as `config.set`).
            Edit::Speed { .. } => "speed",
            Edit::Compress { .. } => "compress",
        }
    }

    fn is_compress(&self) -> bool {
        matches!(self, Edit::Compress { .. })
    }

    /// Re-applying it is harmless, so the owner's fence refusal is retried once at fresh fences.
    fn is_value_pick(&self) -> bool {
        matches!(self, Edit::Model { .. } | Edit::Reasoning { .. })
    }

    /// Whether the owner fences it on the execution generation too (a pick that changes what the
    /// next turn runs with; a compression, which the owner refuses while a turn runs).
    fn fences_generation(&self) -> bool {
        self.is_value_pick() || self.is_compress()
    }

    fn payload(&self) -> Value {
        match self {
            Edit::Rename { title } => json!({"title": title}),
            Edit::Archive { archived } => json!({"archived": archived}),
            Edit::Model { model, provider } => json!({"model": model, "provider": provider}),
            Edit::Reasoning { effort } => json!({"effort": effort}),
            Edit::Speed { tier } => json!({"tier": tier}),
            // A `focus`-only payload is the raw `/compress` argument string (`compress_request`
            // parses it the way Ink and Electron send it). A topic from a field names the other
            // options too, which makes the owner take `focus` as the literal topic.
            Edit::Compress { focus, literal } => match focus {
                Some(focus) if !focus.is_empty() && *literal => {
                    json!({"focus": focus, "preview": false, "partial": false, "keep_last": 2})
                }
                Some(focus) if !focus.is_empty() => json!({"focus": focus}),
                _ => json!({}),
            },
        }
    }
}

/// Where an edit stands, for the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditState {
    /// Sent; the answer has not come.
    Working,
    /// It did not apply (the reason, in words a user can act on).
    Failed(Text),
    /// It was accepted but not applied now (a pick during a turn waits for the next one).
    Deferred(Text),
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
    /// Sent and not answered yet.
    in_flight: bool,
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
    pub error: Option<Text>,
    pub(crate) generation: u64,
}

impl ModelCatalog {
    /// Nothing read (another profile's catalog is another catalog); the generation keeps moving.
    pub(crate) fn reset(&mut self) {
        *self = ModelCatalog { generation: self.generation + 1, ..ModelCatalog::default() };
    }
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
        Err(e) => catalog.error = Some(e.text()),
    }
}

/// The user asks for `edit` on `session_id`.
pub(crate) fn start(state: &mut State, session_id: &str, edit: Edit, request_id: String, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let Some(open) = state.open.get_mut(session_id) else { return };
    if matches!(edit, Edit::Model { .. }) {
        open.model_confirm = None;
    }
    let fail = |open: &mut OpenSession, why: Msg| {
        open.edit = Some(PendingEdit { edit: edit.clone(), state: EditState::Failed(why.into()) });
        open.version += 1;
    };
    if let Edit::Speed { tier } = &edit {
        return speed(open, epoch, session_id, tier, request_id, out);
    }
    let Some(revision) = open.revision else {
        return fail(open, msg!("edit.loading"));
    };
    if edit.is_compress() {
        // One compression at a time: a second request while one is unanswered would summarise the
        // summary (or be refused, the owner being busy with the first).
        if open.retained.iter().any(|r| r.edit.is_compress() && r.in_flight) {
            return;
        }
        // The owner refuses it while a turn runs: say so rather than send what cannot work.
        if open.running {
            return fail(open, msg!("edit.busy"));
        }
    }
    let generation = edit.fences_generation().then_some(open.execution_generation);
    if generation == Some(None) {
        return fail(open, msg!("edit.not_connected"));
    }
    // Only the very next control may retry an ambiguous one: every other request of the session
    // can no longer be replayed. The same edit still unanswered keeps its request id and fences.
    // A compression waiting for an exact retry stays: another edit does not say it did not apply.
    for r in open.retained.iter_mut().filter(|r| !(r.edit == edit && r.confirm.is_none()) && !r.edit.is_compress()) {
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
                in_flight: false,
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
        in_flight: false,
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
    if let Some(r) = open.retained.iter_mut().find(|r| r.request_id == retained.request_id) {
        r.in_flight = true;
    }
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
            applied(state, session_id, retained, &answer, out);
        }
        // The owner answered with a typed refusal: the request is over, and it names the fences.
        Err(Failure { code: Some(_), data, message, .. }) => {
            let retained = open.retained.remove(index);
            adopt_fences(open, data.as_ref());
            let reason = data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str).unwrap_or_default();
            let fenced = matches!(reason, "revision_conflict" | "stale_generation");
            let has_fresh = data.as_ref().is_some_and(|d| d.get("revision").is_some());
            // Only the pick the view still shows may retry: a newer pick replaced it.
            let current = open.edit.as_ref().is_some_and(|p| p.edit == retained.edit);
            if fenced && has_fresh && !retained.retried && current && retained.edit.is_value_pick() {
                // Re-applying the same model is harmless: once, at the fences the owner named.
                let (Some(revision), generation) = (open.revision, open.execution_generation) else { return };
                let again = Retained {
                    request_id: format!("{}-retry", retained.request_id),
                    expected_revision: revision,
                    expected_generation: generation,
                    retried: true,
                    replayable: true,
                    in_flight: false,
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
        Err(failure @ Failure { code: None, .. }) => {
            open.retained[index].in_flight = false;
            let edit = open.retained[index].edit.clone();
            let current = open.edit.as_ref().is_some_and(|p| p.edit == edit);
            if !open.retained[index].replayable {
                open.retained.remove(index); // nothing may replay it any more
            }
            if current {
                // Why no answer came, in the language of the sentence around it.
                let why: Text = msg!("edit.no_answer", message = failure.text()).into();
                open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
            }
        }
    }
}

/// The speed tier as `config.set key=fast` takes it: `priority` is its `fast`.
fn speed_value(tier: &str) -> &str {
    if tier == "priority" { "fast" } else { tier }
}

/// A speed pick: one call, no revision to fence. The pick the view shows when the answer comes is
/// the only one it settles.
fn speed(open: &mut OpenSession, epoch: u64, session_id: &str, tier: &str, request_id: String, out: &mut Vec<Command>) {
    open.edit = Some(PendingEdit { edit: Edit::Speed { tier: tier.to_owned() }, state: EditState::Working });
    open.version += 1;
    open.speed_request = Some(request_id.clone());
    let tag = Tag::Speed { epoch, session_id: session_id.to_owned(), request_id };
    let params = json!({"session_id": session_id, "key": "fast", "value": speed_value(tier)});
    out.push(Command::Call { tag, method: "config.set", params });
}

/// The answer to a speed pick.
pub(crate) fn speed_answered(state: &mut State, session_id: &str, request_id: &str, result: Result<Value, Failure>) {
    let Some(open) = state.open.get_mut(session_id) else { return };
    let Some(PendingEdit { edit: edit @ Edit::Speed { .. }, .. }) = open.edit.clone() else { return };
    // Only the newest pick's answer counts: the id of the call it sent is the id it is shown under.
    if open.speed_request.as_deref() != Some(request_id) {
        return;
    }
    open.version += 1;
    let Edit::Speed { tier } = &edit else { return };
    match result {
        Ok(_) => {
            open.info.insert("service_tier".into(), json!(if tier == "normal" { "" } else { tier.as_str() }));
            open.info.insert("fast".into(), json!(tier != "normal"));
            open.edit = None;
        }
        Err(failure) => {
            // The gateway refused it (its words, but for the code it uses when the model has no
            // fast mode), or no answer came.
            let why: Text = if failure.message == "fast_unavailable" {
                msg!("edit.fast_unavailable").into()
            } else if failure.code.is_some() && !failure.message.is_empty() {
                Text::raw(failure.message)
            } else {
                msg!("edit.no_answer", message = failure.text()).into()
            };
            open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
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

/// Why the owner refused an edit: its typed reason in our words, else what it said.
fn refusal_text(reason: &str, message: &str) -> Text {
    match reason {
        "revision_conflict" => msg!("edit.revision_conflict").into(),
        "stale_generation" => msg!("edit.stale_generation").into(),
        "session_busy" => msg!("edit.busy").into(),
        "unsupported_compress_options" => msg!("edit.compress_unsupported").into(),
        _ if !message.is_empty() => Text::raw(message),
        _ => msg!("edit.refused").into(),
    }
}

/// The report a compress receipt carries (`summary.headline` / `token_line` / `note`, or a
/// preview's `lines`): the owner's own words, shown as a transcript notice. Empty when the
/// receipt says nothing displayable.
fn compress_lines(answer: &Value) -> Vec<String> {
    if let Some(lines) = answer.get("lines").and_then(Value::as_array) {
        return lines.iter().filter_map(|l| l.as_str().map(str::to_owned)).collect();
    }
    let summary = answer.get("summary");
    let line =
        |key| summary.and_then(|s| s.get(key)).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    [line("headline"), line("token_line"), line("note")].into_iter().flatten().collect()
}

/// What a compress answer means for the transcript. A committed compression replaces the stored
/// history, so the session is re-read and the report rides `open.compress_report` until the read
/// lands it as a notice (a re-read rebuilds the rows; a notice pushed now would not survive it).
/// `preview` and `noop` write nothing: their report is a notice at once. An aborted compression
/// (the owner answers `noop` with `summary.aborted`) changed nothing and is a failure, with the
/// owner's own reason (Electron renders it as an error too).
fn compress_applied(state: &mut State, session_id: &str, answer: &Value, shown: Option<Edit>, out: &mut Vec<Command>) {
    let status = answer.get("status").and_then(Value::as_str).unwrap_or_default();
    let aborted = answer.get("summary").and_then(|s| s.get("aborted")).and_then(Value::as_bool) == Some(true)
        || status == "aborted";
    let committed =
        answer.get("revision").and_then(Value::as_i64).is_some() && !matches!(status, "preview" | "noop" | "aborted");
    let report = compress_lines(answer).join("\n");
    let Some(open) = state.open.get_mut(session_id) else { return };
    if aborted {
        // Only the compression the view still shows is failed by it; the owner's words say why.
        if let Some(edit) = shown {
            let why = if report.is_empty() { msg!("edit.refused").into() } else { Text::raw(report) };
            open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
        }
        open.version += 1;
        return;
    }
    if report.is_empty() && !committed {
        return;
    }
    open.version += 1;
    if committed {
        if !report.is_empty() {
            open.compress_report = Some(report);
        }
        crate::read_session(state, session_id, out);
    } else {
        open.transcript.notice("compress", Text::raw(report));
    }
}

/// Compress `session_id`'s context, optionally focused on `focus` (the raw `/compress` argument
/// string). THE single entry point: the slash runner, the header dialog and Fase 3's Bot Chat all
/// start here, so there is exactly one compress path (the one allowed exception to the rule that
/// nothing rewrites past context mid-conversation).
pub(crate) fn compress(
    state: &mut State,
    session_id: &str,
    focus: Option<String>,
    literal: bool,
    request_id: String,
    out: &mut Vec<Command>,
) {
    start(state, session_id, Edit::Compress { focus, literal }, request_id, out);
}

fn applied(state: &mut State, session_id: &str, retained: Retained, answer: &Value, out: &mut Vec<Command>) {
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
        Edit::Reasoning { effort } => match answer.get("status").and_then(Value::as_str) {
            // Picked during a turn: it is committed at the turn's boundary (`apply_pending_reasoning`).
            Some("deferred") if shown => {
                let note: Text = msg!("edit.reasoning_deferred", effort = crate::models::effort_text(&effort)).into();
                open.edit = Some(PendingEdit { edit: Edit::Reasoning { effort }, state: EditState::Deferred(note) });
            }
            Some("deferred") => {}
            _ => {
                open.info.insert("reasoning_effort".into(), json!(effort));
                // The route's own level is unknown until the next `session.info` says it.
                open.info.insert("reasoning_effort_wire".into(), json!(""));
            }
        },
        // Answered by `speed_answered`, never as a mutation.
        Edit::Speed { .. } => {}
        Edit::Compress { focus, literal } => {
            compress_applied(state, session_id, answer, shown.then_some(Edit::Compress { focus, literal }), out);
        }
        Edit::Model { model, provider } => match answer.get("status").and_then(Value::as_str) {
            // The answer to a pick a newer one replaced: confirming or waiting on it would undo
            // the newer pick.
            Some("confirmation_required" | "deferred") if !shown => {}
            Some("confirmation_required") => {
                model_asked(open, retained.confirm.is_some(), answer, (model.clone(), provider.clone()));
            }
            Some("deferred") => {
                let note: Text = msg!("edit.deferred", model = &model).into();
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
        let why: Text = msg!("edit.confirm_again").into();
        open.edit = Some(PendingEdit { edit, state: EditState::Failed(why) });
        return;
    }
    let Some(token) = answer.get("confirm").and_then(Value::as_str).map(str::to_owned) else {
        let edit = Edit::Model { model: text("target_model"), provider: text("target_provider") };
        let why: Text = msg!("edit.confirm_unsupported").into();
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
/// replaying its id would return a stale receipt for a later, equal edit. A compression is the
/// exception: it is not idempotent (a second one summarises the summary), and the owner publishes
/// its own commit's `session.updated` before it answers, so a newer revision may be that very
/// commit. Only the same id makes the owner answer from its receipt instead of compressing again;
/// Electron keeps a compression for an exact retry the same way.
pub(crate) fn supersede(open: &mut OpenSession, revision: i64) {
    for r in open.retained.iter_mut().filter(|r| r.expected_revision < revision && !r.edit.is_compress()) {
        r.replayable = false;
    }
}

/// A compression was committed at `revision` (its `session.updated`). A compression this client
/// is still asking about as failed (no answer came) is over: the commit either is that one or
/// moved the session past it, so "try again" would only summarise the summary.
pub(crate) fn compress_committed(open: &mut OpenSession, revision: i64) {
    let failed = matches!(&open.edit, Some(PendingEdit { edit, state: EditState::Failed(_) }) if edit.is_compress());
    if failed && open.retained.iter().any(|r| r.edit.is_compress() && r.expected_revision < revision) {
        open.edit = None;
        open.retained.retain(|r| !r.edit.is_compress());
        open.version += 1;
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
            let why: Text = match text("reason") {
                Some(reason) => msg!("edit.model_refused", model = &model, reason = reason).into(),
                None => msg!("edit.model_refused_no_reason", model = &model).into(),
            };
            open.edit = Some(PendingEdit {
                edit: Edit::Model { model, provider: text("provider").unwrap_or_default() },
                state: EditState::Failed(why),
            });
        }
        _ => {}
    }
}
