//! The composer beyond typing: what Send means while a turn runs, stopping a turn, the queue's
//! controls, completions, and attachments.
//!
//! Rules carried over from Electron (`apps/desktop/src/app/chat/composer`, `use-composer-submit`,
//! `use-prompt-actions`), pinned there by tests:
//!
//! - **Busy input** (`display.busy_input_mode`, read per session with `config.get {key:"busy"}`):
//!   `interrupt` (the default for a desktop session) redirects the running turn
//!   (`session.redirect`), `steer` steers it at the next tool boundary (`session.steer`), `queue`
//!   admits the prompt behind it (`prompt.submit` with `queued: true`). A text with attachments,
//!   or one sent while a prompt waits for an answer, is always queued. While the mode is not known
//!   the send waits (the draft stays): an unknown mode never becomes an interrupt.
//! - **A steer or redirect that was not delivered is queued instead.** A refusal whose
//!   `data.reason` is `execution_not_ready`, `stale_generation` or `unsupported_control`, or a
//!   `rejected` reply with `delivered: false`, means no running turn took it. Any other `rejected`
//!   may follow delivery and is never resent.
//! - **Controls fence on the execution generation** the model tracked from snapshots and events
//!   (`session.interrupt`, `session.steer`, `session.redirect`, `prompt.resolve_unknown`); it is
//!   never guessed.
//! - **Completion** answers are advisory and may arrive late: only the latest request's answer is
//!   shown, and only one request is in flight (the newest wanted query goes next).
//! - **Attachments** are staged on the gateway before the send: an image through
//!   `image.attach_bytes` (PNG, JPEG, GIF or WebP, up to 25 MiB), whose `path` and `mime` ride in
//!   `prompt.submit.attachments`; any other file through `file.attach`, whose `ref_text`
//!   (`@file:name`) is put in front of the prompt. A file on this computer is attached by path; for
//!   a gateway elsewhere its bytes are read here and sent as a data URL.
//!
//! Reading a file is IO: the model asks for it ([`crate::Command::ReadFile`]) and hears back
//! ([`crate::Event::FileRead`]).

use crate::{Command, Failure, State, Tag, Words};
use base64::Engine as _;
use hermes_text::{Text, msg};
use serde_json::{Value, json};

/// What a prompt sent while a turn runs does (`display.busy_input_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyMode {
    Interrupt,
    Queue,
    Steer,
}

impl BusyMode {
    /// Electron's `normalizeBusyInputMode`: case and spaces do not matter.
    fn parse(value: &str) -> Option<BusyMode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "interrupt" => Some(BusyMode::Interrupt),
            "queue" => Some(BusyMode::Queue),
            "steer" => Some(BusyMode::Steer),
            _ => None,
        }
    }
}

/// Whether the session's busy mode is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyLoad {
    Loading,
    Loaded(BusyMode),
}

/// How the user sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendHow {
    /// Enter / the Send button: the session's busy mode decides.
    Default,
    /// Cmd+Enter: behind the running turn, whatever the mode.
    Queue,
    /// The Steer button.
    Steer,
}

/// An image the gateway accepts through `image.attach_bytes` is no bigger than this.
pub const IMAGE_MAX_BYTES: usize = 25 * 1024 * 1024;
/// A file sent as a data URL (a gateway elsewhere) is no bigger than this.
pub const FILE_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachKind {
    Image,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachState {
    /// Being read from disk.
    Reading,
    /// Being staged on the gateway.
    Staging,
    Ready,
    Failed(Text),
}

/// One attachment of the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub kind: AttachKind,
    pub state: AttachState,
    /// An image's path on the gateway and its type (`prompt.submit.attachments`).
    pub path: Option<String>,
    pub mime: Option<String>,
    /// A file's reference in the prompt (`@file:name`).
    pub ref_text: Option<String>,
}

/// Where an attachment comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    /// A file the user chose or dropped.
    Path(String),
    /// Bytes the user pasted (an image).
    Bytes { name: String, bytes: Vec<u8> },
}

#[derive(Clone, PartialEq, Eq)]
pub struct AttachItem {
    /// Made by the app, unique to this attachment.
    pub id: String,
    pub source: Source,
}

/// What a file read brought.
#[derive(Clone, PartialEq, Eq)]
pub struct FileData {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for FileData {
    /// A file's content is the user's: only its name and size print.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileData").field("name", &self.name).field("bytes", &self.bytes.len()).finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    /// `/command` (`complete.slash`).
    Slash,
    /// `@path` (`complete.path`).
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    /// What replaces the typed token.
    pub text: String,
    pub display: String,
    pub meta: String,
}

/// The popover's content for the latest request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub kind: CompletionKind,
    /// The text the request was made for.
    pub query: String,
    pub items: Vec<CompletionItem>,
    /// Slash arguments: the length of the command prefix the items replace after (`replace_from`).
    pub replace_from: Option<usize>,
    /// The latest request has not been answered; `items` are the previous answer's.
    pub loading: bool,
}

/// What a control (a call that is not a prompt) is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    Interrupt,
    Cancel { admission_id: String },
    SteerQueued { admission_id: String },
    ResolveUnknown { admission_id: String },
}

/// One session's composer state beyond its draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Composer {
    pub attachments: Vec<Attachment>,
    pub completion: Option<Completion>,
    /// The newest request not sent yet (one is in flight).
    wanted: Option<(CompletionKind, String)>,
    in_flight: bool,
    generation: u64,
}

impl Composer {
    /// Every attachment is staged or failed (nothing is still being read or uploaded).
    pub fn settled(&self) -> bool {
        self.attachments.iter().all(|a| matches!(a.state, AttachState::Ready | AttachState::Failed(_)))
    }

    fn ready(&self) -> impl Iterator<Item = &Attachment> {
        self.attachments.iter().filter(|a| a.state == AttachState::Ready)
    }
}

fn composer_mut<'a>(state: &'a mut State, session_id: &str) -> &'a mut Composer {
    state.composers.entry(session_id.to_owned()).or_default()
}

// ── busy mode ───────────────────────────────────────────────────────────────

/// Read the session's busy mode unless it is known or being read.
pub(crate) fn load_busy_mode(state: &mut State, session_id: &str, out: &mut Vec<Command>) {
    if state.busy_modes.contains_key(session_id) {
        return;
    }
    state.busy_modes.insert(session_id.to_owned(), BusyLoad::Loading);
    let tag = Tag::BusyMode { epoch: state.epoch, session_id: session_id.to_owned() };
    out.push(Command::Call { tag, method: "config.get", params: json!({"key": "busy", "session_id": session_id}) });
}

pub(crate) fn busy_mode_answered(state: &mut State, session_id: &str, result: Result<Value, Failure>) {
    match result {
        // A word the gateway gave that is none of the three is read as Electron reads it: the
        // default, `interrupt`. (Only a mode that was never learnt is never an interrupt.)
        Ok(v) => {
            let mode = v.get("value").and_then(Value::as_str).and_then(BusyMode::parse).unwrap_or(BusyMode::Interrupt);
            state.busy_modes.insert(session_id.to_owned(), BusyLoad::Loaded(mode));
        }
        // A gateway without the setting: never interrupt on a guess.
        Err(e) if e.code == Some(-32601) => {
            state.busy_modes.insert(session_id.to_owned(), BusyLoad::Loaded(BusyMode::Queue));
        }
        // Asked again by the next send that needs it.
        Err(_) => {
            state.busy_modes.remove(session_id);
        }
    }
}

// ── sending ─────────────────────────────────────────────────────────────────

/// Why a send did nothing, for the view to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// Attachments are still being read or staged.
    Attachments,
    /// The turn is running and the busy mode is not known yet.
    BusyMode,
}

/// The session's draft with its attachments, as one send.
struct Outgoing {
    text: String,
    params: Value,
    /// Attachments ride along: the send is always queued behind a running turn.
    has_attachments: bool,
}

fn outgoing(state: &mut State, session_id: &str) -> Result<Option<Outgoing>, Held> {
    let draft = state.drafts.get(session_id).map(|t| t.trim().to_owned()).unwrap_or_default();
    let composer = state.composers.get(session_id);
    if composer.is_some_and(|c| !c.settled()) {
        return Err(Held::Attachments);
    }
    let ready: Vec<&Attachment> = composer.map(|c| c.ready().collect()).unwrap_or_default();
    if draft.is_empty() && ready.is_empty() {
        return Ok(None);
    }
    let refs: Vec<&str> = ready.iter().filter_map(|a| a.ref_text.as_deref()).collect();
    let images: Vec<Value> = ready
        .iter()
        .filter(|a| a.kind == AttachKind::Image)
        .filter_map(|a| Some(json!({"path": a.path.as_deref()?, "mime": a.mime.as_deref()?})))
        .collect();
    let mut text = draft;
    if text.is_empty() && !images.is_empty() && refs.is_empty() {
        // What the model is asked, not what the user reads: never translated, because the gateway
        // knows these exact words (tui_gateway/session_history.py hides them as a caption) and
        // Electron sends the same.
        text = "What do you see in this image?".to_owned();
    }
    if !refs.is_empty() {
        text = format!("{} {text}", refs.join(" ")).trim().to_owned();
    }
    let has_attachments = !images.is_empty() || !refs.is_empty();
    let mut params = json!({"session_id": session_id, "text": text});
    if !images.is_empty() {
        params["attachments"] = Value::Array(images);
    }
    Ok(Some(Outgoing { text, params, has_attachments }))
}

/// Something is waiting for the user's answer in this session (a prompt or a request): a typed
/// message cannot answer it, so it queues.
fn blocked_on_prompt(state: &State, session_id: &str) -> bool {
    state.open.get(session_id).is_some_and(|o| o.prompts.iter().any(|p| !p.answered))
        || state.requests.iter().any(|r| r.session_id.as_deref() == Some(session_id))
}

pub(crate) fn send(state: &mut State, session_id: String, input_id: String, how: SendHow, out: &mut Vec<Command>) {
    if state.inputs.contains_key(&input_id) || !state.open.contains_key(&session_id) {
        return;
    }
    let sent = match outgoing(state, &session_id) {
        Ok(Some(sent)) => sent,
        Ok(None) | Err(_) => return,
    };
    let busy = state.open.get(&session_id).is_some_and(|o| o.running);
    let queue = |state: &mut State, mut sent: Outgoing, out: &mut Vec<Command>| {
        if busy {
            sent.params["queued"] = json!(true);
        }
        submit_input(state, &session_id, input_id.clone(), sent, out);
    };
    if !busy || how == SendHow::Queue {
        return queue(state, sent, out);
    }
    if sent.has_attachments || blocked_on_prompt(state, &session_id) {
        return queue(state, sent, out);
    }
    let mode = match (how, state.busy_modes.get(&session_id)) {
        (SendHow::Steer, _) => BusyMode::Steer,
        (_, Some(BusyLoad::Loaded(mode))) => *mode,
        // Unknown: keep the draft, learn the mode, and let the user press again.
        _ => return load_busy_mode(state, &session_id, out),
    };
    let generation = state.open.get(&session_id).and_then(|o| o.execution_generation);
    match (mode, generation) {
        (BusyMode::Queue, _) | (_, None) => queue(state, sent, out),
        (mode, Some(generation)) => redirect(state, &session_id, input_id, mode, generation, sent.text, out),
    }
}

/// Why a send would do nothing right now (the view disables the button and says why).
pub fn held(state: &State, session_id: &str) -> Option<Held> {
    if state.composers.get(session_id).is_some_and(|c| !c.settled()) {
        return Some(Held::Attachments);
    }
    let busy = state.open.get(session_id).is_some_and(|o| o.running);
    let unknown = !matches!(state.busy_modes.get(session_id), Some(BusyLoad::Loaded(_)));
    let queued_anyway = state.composers.get(session_id).is_some_and(|c| c.ready().next().is_some())
        || blocked_on_prompt(state, session_id);
    (busy && unknown && !queued_anyway).then_some(Held::BusyMode)
}

/// Put `sent` in the transcript as this client's input of the session, waiting to be journaled, and
/// return the command that sends it. `take_composer`: it is the message the user composed (its
/// draft and staged attachments go with it); a message sent again after a refused steer is not, and
/// leaves what the user has typed since untouched.
fn enqueue(
    state: &mut State,
    session_id: &str,
    input_id: String,
    sent: Outgoing,
    take_composer: bool,
) -> Option<Command> {
    use crate::transcript::{Sending, UserEntry};
    let open = state.open.get_mut(session_id)?;
    if take_composer {
        state.drafts.remove(session_id);
        if let Some(c) = state.composers.get_mut(session_id) {
            let (ready, rest): (Vec<Attachment>, Vec<Attachment>) =
                std::mem::take(&mut c.attachments).into_iter().partition(|a| a.state == AttachState::Ready);
            c.attachments = rest;
            // Kept until the gateway has it, so a refused send gives them back with the words.
            state.sent_attachments.insert(input_id.clone(), ready);
        }
    }
    state.inputs.insert(input_id.clone(), session_id.to_owned());
    state.sent_params.insert(input_id.clone(), sent.params.clone());
    open.version += 1;
    open.transcript.queue(UserEntry {
        text: sent.text,
        input_id: Some(input_id.clone()),
        admission_id: None,
        sending: Some(Sending::Journaling),
    });
    Some(Command::Submit { input_id, params: sent.params })
}

fn submit_input(state: &mut State, session_id: &str, input_id: String, sent: Outgoing, out: &mut Vec<Command>) {
    out.extend(enqueue(state, session_id, input_id, sent, true));
}

fn redirect(
    state: &mut State,
    session_id: &str,
    input_id: String,
    mode: BusyMode,
    generation: i64,
    text: String,
    out: &mut Vec<Command>,
) {
    state.drafts.remove(session_id);
    // Held until the answer: if the connection changes first, the words go back to the draft.
    state.steering.insert(input_id.clone(), (session_id.to_owned(), text.clone()));
    let method = if mode == BusyMode::Steer { "session.steer" } else { "session.redirect" };
    let tag =
        Tag::Steer { epoch: state.epoch, session_id: session_id.to_owned(), input_id, text: Words(text.clone()), mode };
    out.push(Command::Call {
        tag,
        method,
        params: json!({"session_id": session_id, "text": text, "execution_generation": generation}),
    });
}

/// The answer to a steer or redirect.
pub(crate) fn steer_answered(
    state: &mut State,
    session_id: &str,
    input_id: String,
    text: String,
    mode: BusyMode,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    state.steering.remove(&input_id);
    // The message as it was composed, queued behind the turn: on its own, so what the user has
    // typed (and attached) since stays where it is.
    let queued_params = || json!({"session_id": session_id, "text": text, "queued": true});
    let queue_instead = |state: &mut State, out: &mut Vec<Command>| {
        let sent = Outgoing { text: text.clone(), params: queued_params(), has_attachments: false };
        out.extend(enqueue(state, session_id, input_id.clone(), sent, false));
    };
    let note = |state: &mut State, line: Text| {
        if let Some(open) = state.open.get_mut(session_id) {
            open.transcript.notice("steer", line);
            open.version += 1;
        }
    };
    match result {
        Ok(v) => match v.get("status").and_then(Value::as_str) {
            Some("queued") | Some("redirected") => {
                let line = match mode {
                    BusyMode::Steer => msg!("note.steering", text = text),
                    _ => msg!("note.redirected", text = text),
                };
                note(state, line.into());
            }
            // No agent was live: nothing took it, so it is a new prompt.
            Some("rejected") if v.get("delivered").and_then(Value::as_bool) == Some(false) => queue_instead(state, out),
            // May follow delivery: never resent.
            _ => note(state, msg!("note.not_taken", text = text).into()),
        },
        Err(e) => {
            let undelivered = e
                .data
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str)
                .is_some_and(|r| matches!(r, "execution_not_ready" | "stale_generation" | "unsupported_control"));
            if undelivered {
                queue_instead(state, out);
            } else {
                // Not sent, and the words are the user's: back into the draft when it is empty,
                // else kept as a row to send again or drop, exactly as a send the journal
                // refused.
                let sent = Outgoing { text: text.clone(), params: queued_params(), has_attachments: false };
                let _ = enqueue(state, session_id, input_id.clone(), sent, false);
                crate::not_sent(state, &input_id, e.message.clone());
                if let Some(open) = state.open.get_mut(session_id) {
                    open.control_error = Some(e.text());
                    open.version += 1;
                }
            }
        }
    }
}

// ── controls ────────────────────────────────────────────────────────────────

pub(crate) fn control(state: &mut State, session_id: &str, what: Control, out: &mut Vec<Command>) {
    let Some(open) = state.open.get_mut(session_id) else { return };
    let generation = open.execution_generation;
    let (method, params) = match &what {
        Control::Interrupt => {
            let Some(generation) = generation.filter(|_| open.running) else { return };
            ("session.interrupt", json!({"session_id": session_id, "execution_generation": generation}))
        }
        Control::Cancel { admission_id } => {
            ("prompt.cancel", json!({"session_id": session_id, "admission_id": admission_id}))
        }
        Control::SteerQueued { admission_id } => {
            ("prompt.steer_queued", json!({"session_id": session_id, "admission_id": admission_id}))
        }
        Control::ResolveUnknown { admission_id } => {
            // The lost row's own generation, else the one last seen.
            let lost = open
                .info
                .get("pending")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|p| p.get("admission_id").and_then(Value::as_str) == Some(admission_id))
                .and_then(|p| p.get("execution_generation").and_then(Value::as_i64));
            let Some(generation) = lost.or(generation) else { return };
            (
                "prompt.resolve_unknown",
                json!({"session_id": session_id, "admission_id": admission_id, "execution_generation": generation}),
            )
        }
    };
    open.control_error = None;
    open.version += 1;
    let tag = Tag::Control { epoch: state.epoch, session_id: session_id.to_owned(), what };
    out.push(Command::Call { tag, method, params });
}

pub(crate) fn control_answered(state: &mut State, session_id: &str, what: Control, result: Result<Value, Failure>) {
    let Some(open) = state.open.get_mut(session_id) else { return };
    open.version += 1;
    match result {
        Ok(_) => {
            // A prompt withdrawn (or a lost turn discarded) is not waiting any more; the events
            // that follow confirm it.
            if let Control::Cancel { admission_id } | Control::ResolveUnknown { admission_id } = &what {
                open.transcript.cancel_queued(admission_id);
                crate::prune_inputs(state, session_id);
            }
        }
        Err(e) => open.control_error = Some(e.text()),
    }
}

// ── completion ──────────────────────────────────────────────────────────────

/// The newest wanted completion for the session: sent now, or after the one in flight.
pub(crate) fn complete(
    state: &mut State,
    session_id: &str,
    kind: CompletionKind,
    query: String,
    out: &mut Vec<Command>,
) {
    if !state.open.contains_key(session_id) {
        return;
    }
    let composer = composer_mut(state, session_id);
    composer.wanted = Some((kind, query));
    if !composer.in_flight {
        issue(state, session_id, out);
    }
}

fn issue(state: &mut State, session_id: &str, out: &mut Vec<Command>) {
    let epoch = state.epoch;
    let composer = composer_mut(state, session_id);
    let Some((kind, query)) = composer.wanted.take() else { return };
    composer.generation += 1;
    composer.in_flight = true;
    let generation = composer.generation;
    // The previous list stays while the new one loads, but only for the same kind of token: a
    // `/command`'s items must never be taken for an `@path`'s.
    let previous =
        composer.completion.take().filter(|c| c.kind == kind).map(|c| (c.items, c.replace_from)).unwrap_or_default();
    composer.completion =
        Some(Completion { kind, query: query.clone(), items: previous.0, replace_from: previous.1, loading: true });
    let (method, params) = match kind {
        CompletionKind::Slash => ("complete.slash", json!({"text": query, "session_id": session_id})),
        CompletionKind::Path => ("complete.path", json!({"word": query, "session_id": session_id})),
    };
    let tag = Tag::Complete { epoch, session_id: session_id.to_owned(), generation };
    out.push(Command::Call { tag, method, params });
}

pub(crate) fn close_completion(state: &mut State, session_id: &str) {
    if let Some(c) = state.composers.get_mut(session_id) {
        c.completion = None;
        c.wanted = None;
        // An answer still on its way is stale now.
        c.generation += 1;
    }
}

pub(crate) fn complete_answered(
    state: &mut State,
    session_id: &str,
    generation: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let Some(composer) = state.composers.get_mut(session_id) else { return };
    // An answer to a request that was closed or replaced after it was sent.
    let current = generation == composer.generation;
    composer.in_flight = false;
    if current && let Some(completion) = composer.completion.as_mut() {
        completion.loading = false;
        // Advisory: a failure shows nothing.
        let items = result.ok().map(|v| items_of(&v));
        completion.replace_from = items.as_ref().and_then(|(_, from)| *from);
        completion.items = items.map(|(items, _)| items).unwrap_or_default();
    }
    if composer.wanted.is_some() {
        issue(state, session_id, out);
    }
}

fn items_of(v: &Value) -> (Vec<CompletionItem>, Option<usize>) {
    let items = v
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let text = i.get("text")?.as_str()?.to_owned();
            let display = i.get("display").and_then(Value::as_str).unwrap_or(&text).to_owned();
            let meta = i.get("meta").and_then(Value::as_str).unwrap_or_default().to_owned();
            Some(CompletionItem { text, display, meta })
        })
        .collect();
    let from = v.get("replace_from").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    (items, from)
}

// ── attachments ─────────────────────────────────────────────────────────────

/// An image type the gateway's `image.attach_bytes` takes, from its leading bytes.
fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// The extensions of images the gateway takes (others go as files).
fn is_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp"].iter().any(|e| lower.rsplit_once('.').is_some_and(|(_, x)| x == *e))
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(path).to_owned()
}

/// This computer runs the gateway: it can read a path the user chose.
fn gateway_is_local(state: &State) -> bool {
    match state.active_connection.as_deref() {
        None => true,
        Some(id) => state.connections.iter().any(|c| c.id == id && c.kind == "local"),
    }
}

pub(crate) fn attach(state: &mut State, session_id: &str, items: Vec<AttachItem>, out: &mut Vec<Command>) {
    if !state.open.contains_key(session_id) {
        return;
    }
    for AttachItem { id, source } in items {
        if state.composers.get(session_id).is_some_and(|c| c.attachments.iter().any(|a| a.id == id)) {
            continue;
        }
        match source {
            Source::Bytes { name, bytes } => stage_image(state, session_id, id, name, bytes, out),
            Source::Path(path) => {
                let name = file_name(&path);
                if is_image_name(&name) {
                    push(state, session_id, id.clone(), name, AttachKind::Image, AttachState::Reading);
                    out.push(Command::ReadFile {
                        session_id: session_id.to_owned(),
                        id,
                        path,
                        max_bytes: IMAGE_MAX_BYTES,
                    });
                } else if gateway_is_local(state) {
                    push(state, session_id, id.clone(), name.clone(), AttachKind::File, AttachState::Staging);
                    let params = json!({"session_id": session_id, "path": path, "name": name});
                    call_attach(state, session_id, id, "file.attach", params, out);
                } else {
                    push(state, session_id, id.clone(), name, AttachKind::File, AttachState::Reading);
                    out.push(Command::ReadFile {
                        session_id: session_id.to_owned(),
                        id,
                        path,
                        max_bytes: FILE_MAX_BYTES,
                    });
                }
            }
        }
    }
}

fn push(state: &mut State, session_id: &str, id: String, name: String, kind: AttachKind, st: AttachState) {
    composer_mut(state, session_id).attachments.push(Attachment {
        id,
        name,
        kind,
        state: st,
        path: None,
        mime: None,
        ref_text: None,
    });
    if let Some(open) = state.open.get_mut(session_id) {
        open.version += 1;
    }
}

fn set_state(state: &mut State, session_id: &str, id: &str, st: AttachState) {
    if let Some(a) = state.composers.get_mut(session_id).and_then(|c| c.attachments.iter_mut().find(|a| a.id == id)) {
        a.state = st;
    }
    if let Some(open) = state.open.get_mut(session_id) {
        open.version += 1;
    }
}

fn call_attach(
    state: &mut State,
    session_id: &str,
    id: String,
    method: &'static str,
    params: Value,
    out: &mut Vec<Command>,
) {
    let tag = Tag::Attach { epoch: state.epoch, session_id: session_id.to_owned(), id };
    out.push(Command::Call { tag, method, params });
}

fn stage_image(state: &mut State, session_id: &str, id: String, name: String, bytes: Vec<u8>, out: &mut Vec<Command>) {
    let known = state.composers.get(session_id).is_some_and(|c| c.attachments.iter().any(|a| a.id == id));
    if !known {
        push(state, session_id, id.clone(), name.clone(), AttachKind::Image, AttachState::Staging);
    }
    if bytes.len() > IMAGE_MAX_BYTES {
        return set_state(state, session_id, &id, AttachState::Failed(msg!("attach.image_too_big").into()));
    }
    if image_mime(&bytes).is_none() {
        return set_state(state, session_id, &id, AttachState::Failed(msg!("attach.image_kind").into()));
    }
    set_state(state, session_id, &id, AttachState::Staging);
    let content = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let params = json!({"session_id": session_id, "filename": name, "content_base64": content});
    call_attach(state, session_id, id, "image.attach_bytes", params, out);
}

/// A file read for an attachment came back.
pub(crate) fn file_read(
    state: &mut State,
    session_id: &str,
    id: String,
    result: Result<FileData, Text>,
    out: &mut Vec<Command>,
) {
    let Some(kind) = state
        .composers
        .get(session_id)
        .and_then(|c| c.attachments.iter().find(|a| a.id == id && a.state == AttachState::Reading))
        .map(|a| a.kind)
    else {
        return; // removed meanwhile
    };
    match (result, kind) {
        (Err(why), _) => set_state(state, session_id, &id, AttachState::Failed(why)),
        (Ok(data), AttachKind::Image) => stage_image(state, session_id, id, data.name, data.bytes, out),
        (Ok(data), AttachKind::File) => {
            set_state(state, session_id, &id, AttachState::Staging);
            let content = base64::engine::general_purpose::STANDARD.encode(&data.bytes);
            let data_url = format!("data:application/octet-stream;base64,{content}");
            let params = json!({"session_id": session_id, "name": data.name, "data_url": data_url});
            call_attach(state, session_id, id, "file.attach", params, out);
        }
    }
}

pub(crate) fn attach_answered(state: &mut State, session_id: &str, id: &str, result: Result<Value, Failure>) {
    let Some(kind) =
        state.composers.get(session_id).and_then(|c| c.attachments.iter().find(|a| a.id == id)).map(|a| a.kind)
    else {
        return; // removed while it was being staged
    };
    match result {
        Ok(v) => {
            if let Some(a) =
                state.composers.get_mut(session_id).and_then(|c| c.attachments.iter_mut().find(|a| a.id == id))
            {
                match kind {
                    AttachKind::Image => {
                        a.path = v.get("path").and_then(Value::as_str).map(str::to_owned);
                        a.mime = v.get("mime").and_then(Value::as_str).map(str::to_owned);
                    }
                    AttachKind::File => a.ref_text = v.get("ref_text").and_then(Value::as_str).map(str::to_owned),
                }
            }
            let usable =
                state.composers.get(session_id).and_then(|c| c.attachments.iter().find(|a| a.id == id)).is_some_and(
                    |a| match kind {
                        AttachKind::Image => a.path.is_some() && a.mime.is_some(),
                        AttachKind::File => a.ref_text.is_some(),
                    },
                );
            let st = if usable { AttachState::Ready } else { AttachState::Failed(msg!("attach.no_reference").into()) };
            set_state(state, session_id, id, st);
        }
        Err(e) => set_state(state, session_id, id, AttachState::Failed(e.text())),
    }
}

pub(crate) fn remove_attachment(state: &mut State, session_id: &str, id: &str) {
    if let Some(c) = state.composers.get_mut(session_id) {
        c.attachments.retain(|a| a.id != id);
    }
    if let Some(open) = state.open.get_mut(session_id) {
        open.version += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_told_by_their_bytes_files_by_their_names() {
        assert_eq!(image_mime(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(image_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime(b"%PDF-1.4"), None);
        assert!(is_image_name("Photo.JPG") && !is_image_name("notes.txt") && !is_image_name("png"));
        assert_eq!(file_name("/a/b/c.txt"), "c.txt");
        assert_eq!(file_name("C:\\a\\b.png"), "b.png");
    }
}
