//! The desktop app's state as a pure state machine (plan §2.2, principle 2): `step(&mut State,
//! Event) -> Vec<Command>`. No IO, no clock, no ids of its own: the app feeds it what the user did
//! and what `hermes_gateway::Gateway` reported, and carries out the [`Command`]s it returns.
//!
//! - [`transcript`]: one session's transcript from a snapshot and live events (the React stream
//!   and hydration rules: rows with identities, the live turn, segment identity, completions,
//!   tools by call id, this client's queued inputs).
//! - [`State`]: the saved connections and the active one's status; the session list (read row by
//!   row: a malformed row is set aside, not the whole list); the sessions this client has open,
//!   each with its info (merged, never clobbered), revision, todos, usage, the prompts waiting for
//!   the user and a [`OpenSession::version`] that moves on every change; the composer's drafts;
//!   this client's journaled inputs; the server requests waiting for an answer.
//!
//! Rules carried over from `apps/desktop/ENGINEERING.md`:
//! - **merge, never clobber**: partial updates (`session.info`) merge key by key; a snapshot keeps
//!   the live turn and this client's inputs it does not hold yet;
//! - **generations reject stale answers**: every answer the model waits for is tagged ([`Tag`])
//!   with the connection epoch and the generation it was asked under; an older one changes nothing;
//! - **explicit identity**: sessions by `session_id`, inputs by the `input_id` the journal keys
//!   them with, prompts by `prompt_id`, server requests by their request id, rows by
//!   [`transcript::RowId`].
//!
//! A gap ([`GatewayEvent::ReplayGap`]) marks the session stale; the gateway's own re-subscription
//! brings the snapshot ([`GatewayEvent::Resumed`]) that clears it, and when that snapshot carries
//! no transcript (or the re-subscription failed) the model reads the session itself. A turn that
//! ends without its completion (the gateway said `running: false`) is read again, as the React
//! renderer hydrates. Events that arrive while a read is in flight are applied and kept: the
//! snapshot is older than those after its `last_sequence`, which are applied again on top of it.
//!
//! `Debug` of [`Command`], [`Event`] and [`State`] shows shapes, not content: answers to sudo and
//! secret requests, drafts and prompts never reach a log through it.

pub mod composer;
pub mod connections;
pub mod edits;
pub mod models;
pub mod pages;
pub mod profiles;
pub mod prompts;
pub mod rest;
mod scope;
pub mod sessions;
pub mod slash;
#[cfg(test)]
mod support;
pub mod transcript;
pub mod update;

use composer::{AttachItem, BusyLoad, CompletionKind, ComposeEvent, Composer, Control, FileData, SendHow};
pub use connections::{
    ConnectionCenter, ConnectionEditor, ConnectionSecrets, ConnectionTest, EditorKind, HeaderDraft,
    LOCAL_STORE_DEFAULT_LABEL, OAuthWork, Route, SecretState, SettingsPage, StoreOp,
};
use edits::{Edit, ModelCatalog, ModelConfirm, PendingEdit, Retained};
use hermes_gateway::{GatewayEvent, RestRequest, Status, SubmissionEvent};
pub use hermes_text::{Msg, Text};
use hermes_wire::EventFrame;
pub use pages::PageEvent;
pub use rest::{RestFailure, RestFailureKind, RestOutcome, RestSlot, RestState, RestTag};
use serde_json::{Map, Value, json};
pub use sessions::{ListPage, SessionList};
use std::collections::BTreeMap;
use std::fmt;
pub use transcript::Sending;
use transcript::{Transcript, UserEntry, merge};
pub use update::{Update, UpdateState};

/// A saved connection as the picker shows it (from the shared store; no secrets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    pub id: String,
    /// `local`, `ssh`, `remote` or `cloud`.
    pub kind: String,
    /// Its name: as saved, or ours when it is the name the store gives the local gateway.
    pub label: Text,
    /// Why it cannot be dialed now (a sealed `safeStorage` secret: sign in again in Electron).
    pub unusable: Option<Text>,
}

/// A prompt a running turn waits on (`approval.request`, `clarify.request`).
#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub prompt_id: String,
    /// `approval` or `clarify`.
    pub kind: String,
    pub execution_generation: Option<i64>,
    /// The request's payload, as the gateway sent it (command, choices, question, ...).
    pub payload: Value,
    /// An answer was sent; the prompt stays until the gateway settles it.
    pub answered: bool,
}

/// A server request the UI answers (`sudo`, `secret`, `display.install.sudo`, ...).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: String,
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

/// A call's failure: the gateway's error (with its `data`, e.g. a conflict's current revision)
/// or why no answer came. Its `Debug` prints only shapes: the message may quote a file name, a
/// command or what the gateway said about the user's data.
#[derive(Clone, PartialEq)]
pub struct Failure {
    /// The JSON-RPC code; `None` when no answer came (disconnected, timed out).
    pub code: Option<i64>,
    pub message: String,
    pub data: Option<Value>,
    /// A sentence of ours that says it (the app, not the gateway, found it failed): what a view
    /// shows instead of `message`, in its language.
    pub local: Option<Box<Msg>>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Failure {
        Failure { code: None, message: message.into(), data: None, local: None }
    }

    /// A failure the app itself found, said as `msg` (`english` is for logs and for text that
    /// quotes the failure).
    pub fn said(msg: Msg, english: impl Into<String>) -> Failure {
        Failure { code: None, message: english.into(), data: None, local: Some(Box::new(msg)) }
    }

    /// What a view shows for it.
    pub fn text(&self) -> Text {
        self.local.as_deref().cloned().map_or_else(|| Text::raw(self.message.clone()), Text::Msg)
    }
}

impl fmt::Debug for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Failure")
            .field("code", &self.code)
            .field("message", &format_args!("<{} chars>", self.message.chars().count()))
            .field("data", &self.data.as_ref().map(|_| "..."))
            .field("local", &self.local)
            .finish()
    }
}

/// One session this client has open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenSession {
    pub session_id: String,
    pub transcript: Transcript,
    /// `session.info`, merged.
    pub info: Map<String, Value>,
    pub revision: Option<i64>,
    /// The execution generation last seen (a model change presents it; a refusal names the
    /// current one).
    pub execution_generation: Option<i64>,
    pub running: bool,
    pub todos: Value,
    pub usage: Value,
    pub prompts: Vec<Prompt>,
    /// Events were lost: the transcript is re-read.
    pub stale: bool,
    /// Why the last read failed (cleared by the next good one).
    pub read_error: Option<Text>,
    /// Moves on every change to this session: the view redraws what moved.
    pub version: u64,
    /// The edit (rename, archive, model) the view shows the state of.
    pub edit: Option<PendingEdit>,
    /// A guarded model waiting for the user's confirmation.
    pub model_confirm: Option<ModelConfirm>,
    /// Why the last stop, cancel or steer failed (cleared by the next one that starts).
    pub control_error: Option<Text>,
    /// The profile this session lives in (`None`: the gateway's launch profile): what its calls
    /// and its watch carry. Fixed when the session is opened.
    pub profile: Option<String>,
    /// The request id of the newest speed pick (its answer is the only one that counts).
    pub(crate) speed_request: Option<String>,
    /// A committed compression's report, until the re-read it asked for lands it as a notice (a
    /// re-read rebuilds the transcript's rows; a notice pushed before it would not survive).
    pub(crate) compress_report: Option<String>,
    /// Edits sent and not settled, for an exact retry.
    retained: Vec<Retained>,
    /// The generation of the latest read; older answers are stale.
    generation: u64,
    /// A read is in flight: events applied meanwhile are kept in `since_read`.
    reading: bool,
    since_read: Vec<EventFrame>,
}

/// One prompt in the session's queue (`session.info` `pending`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub admission_id: String,
    pub status: String,
    pub text: String,
    pub input_id: Option<String>,
    /// What the gateway offers for this row (`steer`, `replace`): never assumed.
    pub controls: Vec<String>,
}

impl OpenSession {
    pub fn title(&self) -> Option<&str> {
        self.info.get("title").and_then(Value::as_str).filter(|t| !t.is_empty())
    }

    /// The session's queue, typed.
    pub fn queue(&self) -> Vec<Queued> {
        self.info
            .get("pending")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some(Queued {
                    admission_id: p.get("admission_id")?.as_str()?.to_owned(),
                    status: p.get("status").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    text: p.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    input_id: p.get("input_id").and_then(Value::as_str).map(str::to_owned),
                    controls: p
                        .get("controls")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c.as_str().map(str::to_owned))
                        .collect(),
                })
            })
            .collect()
    }
}

/// An input a crashed run left in the journal, until it is admitted or discarded.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub input_id: String,
    /// What the last retry came to (`None`: not retried yet).
    pub sending: Option<Sending>,
}

/// The user's words, kept with a request that may have to give them back: they print as their
/// length, never their content (a `Debug` of a tag or an event must not carry a message).
#[derive(Clone, PartialEq, Eq)]
pub struct Words(pub String);

impl fmt::Debug for Words {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} chars>", self.0.chars().count())
    }
}

impl From<&str> for Words {
    fn from(text: &str) -> Words {
        Words(text.to_owned())
    }
}

/// What an answer the model waits for belongs to. `epoch`: the connection it was asked on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    ListSessions {
        epoch: u64,
        generation: u64,
        page: ListPage,
    },
    /// `model.options`.
    ModelOptions {
        epoch: u64,
        generation: u64,
    },
    /// `model.options` for the Models page (its own catalog, with the unconfigured providers).
    ProviderCatalog {
        epoch: u64,
        generation: u64,
    },
    /// `model.save_key` / `model.disconnect` (`serial` names the operation).
    ProviderKey {
        epoch: u64,
        serial: u64,
    },
    /// `profiles.list`.
    Profiles {
        epoch: u64,
        generation: u64,
    },
    /// `model.options` for the pin picker of the editor `serial`.
    PinCatalog {
        epoch: u64,
        serial: u64,
        generation: u64,
    },
    /// `profiles.describe` for the editor `serial`.
    ProfileDescribe {
        epoch: u64,
        serial: u64,
    },
    /// `profiles.configure` for the editor `serial`.
    ProfileConfigure {
        epoch: u64,
        serial: u64,
    },
    /// `session.mutate` of one edit (`request_id` names it).
    Mutate {
        epoch: u64,
        session_id: String,
        request_id: String,
    },
    /// `session.resume` for opening (or re-reading) a session.
    ReadSession {
        epoch: u64,
        session_id: String,
        generation: u64,
    },
    /// An answer to a prompt (`approval.respond`, `clarify.respond`).
    AnswerPrompt {
        epoch: u64,
        session_id: String,
        prompt_id: String,
    },
    /// `config.get` of the session's busy-input mode.
    BusyMode {
        epoch: u64,
        session_id: String,
    },
    /// Staging an attachment on the gateway (`image.attach_bytes`, `file.attach`).
    Attach {
        epoch: u64,
        session_id: String,
        id: String,
    },
    /// `complete.slash` / `complete.path`; only the latest `generation` is shown.
    Complete {
        epoch: u64,
        session_id: String,
        generation: u64,
    },
    /// Stop, cancel a queued prompt, steer one, or discard a lost turn.
    Control {
        epoch: u64,
        session_id: String,
        what: Control,
    },
    /// `config.set key=fast`: a speed pick (`request_id` names it).
    Speed {
        epoch: u64,
        session_id: String,
        request_id: String,
    },
    /// `session.steer` / `session.redirect` of a message sent while a turn runs.
    Steer {
        epoch: u64,
        session_id: String,
        input_id: String,
        text: Words,
        mode: composer::BusyMode,
    },
    /// A slash command's calls, the command catalog, a queued prompt's replacement.
    Compose {
        epoch: u64,
        session_id: String,
        op: slash::Op,
    },
}

impl Tag {
    fn epoch(&self) -> u64 {
        match self {
            Tag::ListSessions { epoch, .. }
            | Tag::ModelOptions { epoch, .. }
            | Tag::ProviderCatalog { epoch, .. }
            | Tag::ProviderKey { epoch, .. }
            | Tag::Profiles { epoch, .. }
            | Tag::PinCatalog { epoch, .. }
            | Tag::ProfileDescribe { epoch, .. }
            | Tag::ProfileConfigure { epoch, .. }
            | Tag::Mutate { epoch, .. }
            | Tag::Speed { epoch, .. }
            | Tag::ReadSession { epoch, .. }
            | Tag::AnswerPrompt { epoch, .. }
            | Tag::BusyMode { epoch, .. }
            | Tag::Attach { epoch, .. }
            | Tag::Complete { epoch, .. }
            | Tag::Control { epoch, .. }
            | Tag::Compose { epoch, .. }
            | Tag::Steer { epoch, .. } => *epoch,
        }
    }
}

/// What the app carries out.
#[derive(Clone, PartialEq)]
pub enum Command {
    /// Dial this saved connection (`None`: the local gateway). Every event of the gateway it makes
    /// comes back as [`Event::Gateway`] with this `epoch`. `remember`: the user chose it, so once
    /// it connects it is saved as the last used (the launch pick is not: it may be a fallback).
    Connect {
        epoch: u64,
        connection_id: Option<String>,
        remember: bool,
    },
    /// A gateway call whose answer comes back as [`Event::Answered`] with `tag`.
    Call {
        tag: Tag,
        method: &'static str,
        params: Value,
    },
    /// A call of the gateway's HTTP API; the answer comes back as [`Event::RestAnswered`] with
    /// `tag`. Which credential it carries is the bridge's business (see [`rest`]).
    Rest {
        tag: RestTag,
        request: RestRequest,
    },
    /// Keep this session subscribed across reconnects (`Gateway::watch`), from this cursor.
    /// `profile`: the profile it lives in (`None`: the gateway's launch profile); added by the
    /// model's [`scope`](crate::scope).
    Watch {
        session_id: String,
        profile: Option<String>,
        cursor: Option<(u64, String)>,
    },
    /// Stop tracking this session (`Gateway::unwatch`): it is no longer open.
    Unwatch {
        session_id: String,
    },
    /// Open a web page in the system browser (the sign-in page of a provider); the answer is
    /// [`Event::UrlOpened`].
    OpenUrl {
        epoch: u64,
        serial: u64,
        url: String,
    },
    /// Wake the model in `millis`: [`Event::Elapsed`] with this `id` (the model has no clock).
    After {
        epoch: u64,
        id: u64,
        millis: u64,
    },
    /// Journal and send an input (`Gateway::submit`).
    Submit {
        input_id: String,
        params: Value,
    },
    RetryInput {
        input_id: String,
    },
    DiscardInput {
        input_id: String,
    },
    /// Answer a server request (`Gateway::respond`); `Err` declines it with that message.
    Respond {
        request_id: String,
        result: Result<Value, String>,
    },
    /// Try the connection again now (`Gateway::start`: after a permanent failure, or to skip a
    /// reconnect's wait).
    Reconnect,
    /// Ask the update feed for the newest release; the answer is [`Event::UpdateChecked`].
    CheckUpdate,
    /// Open an update's download page; the answer is [`Event::DownloadOpened`].
    OpenDownload {
        url: String,
    },
    /// Open the Hermes Webapp (its Settings) in the system browser for this connection (`None`:
    /// this computer's gateway); the answer is [`Event::SettingsOpened`].
    OpenSettings {
        connection_id: Option<String>,
    },
    /// Write a connection entry to the shared store; the answer is [`Event::ConnectionStoreAnswered`].
    SaveConnection {
        generation: u64,
        payload: Map<String, Value>,
    },
    RemoveConnection {
        generation: u64,
        id: String,
    },
    SetPrimaryConnection {
        generation: u64,
        id: String,
    },
    SetLaunchMode {
        generation: u64,
        mode: String,
    },
    /// Probe a saved connection (`tickets --probe` over SSH, HTTP+WS for a remote).
    TestConnection {
        generation: u64,
        id: String,
    },
    /// Sign in or out of an OAuth remote, in the system browser / the shared token store.
    OAuthSignIn {
        id: String,
    },
    OAuthSignOut {
        id: String,
    },
    /// Stop the sign-in in progress for `id`; its [`Event::OAuthProgress`] says it stopped.
    OAuthCancel {
        id: String,
    },
    /// Read a file for an attachment (at most `max_bytes`); the answer is [`Event::FileRead`].
    ReadFile {
        session_id: String,
        id: String,
        path: String,
        max_bytes: usize,
    },
}

/// What happened.
#[derive(Clone)]
pub enum Event {
    ConnectionsLoaded {
        connections: Vec<Connection>,
        last_used: Option<String>,
    },
    SelectConnection {
        connection_id: Option<String>,
    },
    /// What the gateway of [`Command::Connect`] `epoch` reported (an earlier one's is ignored).
    Gateway {
        epoch: u64,
        event: GatewayEvent,
    },
    /// The answer to a [`Command::Call`].
    Answered {
        tag: Tag,
        result: Result<Value, Failure>,
    },
    /// A page asks for REST data: `slot` names it, and its newest ask is the only one whose answer
    /// counts.
    AskRest {
        slot: RestSlot,
        request: RestRequest,
    },
    /// A page is done with this slot: its value leaves the state (a revealed credential must not
    /// outlive its page) and an answer still on its way is ignored.
    ForgetRest {
        slot: RestSlot,
    },
    /// The answer to a [`Command::Rest`].
    RestAnswered {
        tag: RestTag,
        result: RestOutcome,
    },
    OpenSession {
        session_id: String,
    },
    DraftChanged {
        session_id: String,
        text: String,
    },
    /// Send the session's draft under `input_id` (a fresh id the app made): while a turn runs,
    /// the session's busy mode decides what that means.
    Send {
        session_id: String,
        input_id: String,
    },
    /// Send behind the running turn, whatever the busy mode (Cmd+Enter).
    SendQueued {
        session_id: String,
        input_id: String,
    },
    /// Steer the running turn with the draft (the Steer button).
    Steer {
        session_id: String,
        input_id: String,
    },
    /// Stop the running turn.
    Interrupt {
        session_id: String,
    },
    /// Withdraw a queued prompt.
    CancelQueued {
        session_id: String,
        admission_id: String,
    },
    /// Hand a queued prompt to the running turn as a steer.
    SteerQueued {
        session_id: String,
        admission_id: String,
    },
    /// Discard a prompt whose turn was lost in a restart.
    ResolveUnknown {
        session_id: String,
        admission_id: String,
    },
    /// Attach files or pasted images to the session's next message.
    Attach {
        session_id: String,
        items: Vec<AttachItem>,
    },
    /// A file the model asked to read ([`Command::ReadFile`]).
    FileRead {
        session_id: String,
        id: String,
        result: Result<FileData, Text>,
    },
    RemoveAttachment {
        session_id: String,
        id: String,
    },
    /// The user asks whether a newer version exists.
    CheckUpdate,
    /// What the feed said.
    UpdateChecked {
        result: Result<Update, Text>,
    },
    /// The user opens the download page of the update on offer.
    OpenDownload,
    /// Whether the download page opened.
    DownloadOpened {
        result: Result<(), Text>,
    },
    /// The view showed the outcome: it stops showing it.
    /// The languages the user wants the app in, the most wanted first (BCP 47 tags: the saved
    /// choice, then the system's). The model keeps them; the view speaks the best match.
    LanguagesPreferred {
        tags: Vec<String>,
    },
    DismissUpdate,
    /// The user asks for the Webapp's Settings.
    OpenSettings,
    /// What opening it came to.
    SettingsOpened {
        result: Result<(), Text>,
    },
    /// The view saw why it failed: it stops showing it.
    DismissSettings,
    /// The user is typing a `/command` or `@path`: `query` is the text to complete.
    Complete {
        session_id: String,
        kind: CompletionKind,
        query: String,
    },
    CloseCompletion {
        session_id: String,
    },
    RetryInput {
        input_id: String,
    },
    DiscardInput {
        input_id: String,
    },
    AnswerApproval {
        session_id: String,
        prompt_id: String,
        choice: String,
    },
    AnswerClarify {
        session_id: String,
        prompt_id: String,
        answer: String,
    },
    AnswerRequest {
        request_id: String,
        value: Value,
    },
    DeclineRequest {
        request_id: String,
        reason: String,
    },
    /// The user asks to try the connection again.
    Reconnect,
    /// Read the next page of stored sessions.
    LoadMoreSessions,
    /// Read the session list again (after a failed read).
    RefreshSessions,
    /// Rename `session_id`. `request_id`: a fresh id the app made for this edit.
    RenameSession {
        session_id: String,
        title: String,
        request_id: String,
    },
    ArchiveSession {
        session_id: String,
        archived: bool,
        request_id: String,
    },
    /// Compress the session's context. `focus`: the raw argument string the owner parses itself
    /// (`None`: no focus), or, with `literal`, a topic typed into a field that must never be read
    /// as a flag. `request_id`: a fresh id the app made for this edit.
    CompressSession {
        session_id: String,
        focus: Option<String>,
        literal: bool,
        request_id: String,
    },
    /// Read the model catalog (`session_id`: for that session's own selection).
    LoadModelOptions {
        session_id: Option<String>,
    },
    /// Switch `session_id` to a model.
    SelectModel {
        session_id: String,
        model: String,
        provider: String,
        request_id: String,
    },
    /// The user confirms the guarded model the gateway asked about.
    ConfirmModel {
        session_id: String,
        request_id: String,
    },
    /// The user keeps the current model.
    DeclineModel {
        session_id: String,
    },
    /// The view saw an edit's outcome: it stops showing it.
    DismissEdit {
        session_id: String,
    },
    /// The sanitized shared registry changed (no secrets).
    ConnectionRegistryLoaded {
        registry: Value,
    },
    Navigate {
        route: Route,
    },
    OpenConnectionEditor {
        id: Option<String>,
        kind: EditorKind,
    },
    CloseConnectionEditor,
    ConnectionField {
        field: String,
        value: String,
    },
    /// A secure field was typed into (only which one, and whether it is empty now; the value stays
    /// in the view).
    ConnectionSecretTouched {
        field: String,
        header: Option<usize>,
        empty: bool,
    },
    ConnectionHeaderAdd,
    ConnectionHeaderName {
        index: usize,
        name: String,
    },
    ConnectionHeaderRemove {
        index: usize,
    },
    SaveConnection {
        secrets: ConnectionSecrets,
    },
    AskRemoveConnection {
        id: String,
    },
    CancelRemoveConnection,
    RemoveConnection {
        id: String,
    },
    SetPrimaryConnection {
        id: String,
    },
    SetLaunchMode {
        mode: String,
    },
    TestConnection {
        id: String,
    },
    ConnectionStoreAnswered {
        generation: u64,
        result: Result<(), Failure>,
    },
    ConnectionTested {
        generation: u64,
        id: String,
        result: Result<ConnectionTest, Failure>,
    },
    OAuthSignIn {
        id: String,
    },
    OAuthSignOut {
        id: String,
    },
    OAuthProgress {
        id: String,
        action: String,
        result: Result<(), Failure>,
    },
    OAuthCancel {
        id: String,
    },
    /// A saved connection was edited in a way that changes how it is dialed (its address, sign-in,
    /// SSH route, token or headers): if it is the one in use, it is dialed again.
    ConnectionDialChanged {
        id: String,
    },
    /// The Models and Profiles pages, the profile switcher and the model overlay.
    Page(PageEvent),
    /// The composer's keys and controls beyond sending: history, the queue, a large paste.
    Compose(ComposeEvent),
}

/// Where "Open Settings" stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SettingsState {
    #[default]
    Idle,
    /// Asked; the browser has not been opened yet (a first run builds the Webapp).
    Opening,
    /// It did not open, and why.
    Failed(Text),
}

/// The whole app state.
#[derive(Clone, Default, PartialEq)]
pub struct State {
    /// The languages the user wants, the most wanted first ([`Event::LanguagesPreferred`]).
    pub languages: Vec<String>,
    pub connections: Vec<Connection>,
    /// The connection the app dials (`None`: the local gateway).
    pub active_connection: Option<String>,
    /// A connection was chosen (the first `ConnectionsLoaded`, or the user).
    pub connected: bool,
    pub status: Option<Status>,
    /// This connection was ready at least once (a reconnect is then a drop, not a first try).
    pub ever_ready: bool,
    pub sessions: SessionList,
    /// The model catalog.
    pub models: ModelCatalog,
    pub open: BTreeMap<String, OpenSession>,
    /// The session on screen.
    pub active_session: Option<String>,
    pub drafts: BTreeMap<String, String>,
    /// Opening the Webapp's Settings in the browser.
    pub settings: SettingsState,
    /// The manual update check.
    pub update: UpdateState,
    /// Attachments and completions, per session.
    pub composers: BTreeMap<String, Composer>,
    /// Each session's busy-input mode, once asked.
    pub busy_modes: BTreeMap<String, BusyLoad>,
    /// This client's inputs not settled yet: input id → session id.
    pub inputs: BTreeMap<String, String>,
    /// What each unsettled input sent (a send that never reached the journal is sent again as it was).
    sent_params: BTreeMap<String, Value>,
    /// The attachments each unsettled input took, given back with its words if it never went.
    sent_attachments: BTreeMap<String, Vec<composer::Attachment>>,
    /// Steers and redirects awaiting their answer: input id → (session, the words).
    steering: BTreeMap<String, (String, String)>,
    /// Inputs a crashed run left in the journal, waiting for an explicit retry or discard.
    pub recovered: Vec<Recovered>,
    /// Journal keys whose entry did not parse (kept until discarded).
    pub unreadable: Vec<String>,
    pub requests: Vec<Request>,
    /// What pages asked of the gateway's HTTP API, by slot.
    pub rest: RestState,
    /// Which connection answers belong to: moves when the user picks another.
    epoch: u64,
    /// Where the window is.
    pub route: Route,
    /// The shared registry, sanitized for display (no secrets).
    pub connections_registry: Option<Value>,
    /// Managing connections in Settings.
    pub connection_center: ConnectionCenter,
    /// The profile the window looks at (`None`: the gateway's launch profile). The connection is
    /// the same whichever it is ([`profiles`]).
    pub profile: Option<String>,
    /// The profiles the gateway lists, and what the user is doing to them.
    pub profiles: profiles::ProfileCenter,
    /// The Models page.
    pub models_page: models::ModelsCenter,
    /// The command catalogs, and the `@path` answers kept for a moment.
    pub slash: slash::SlashState,
}

impl State {
    /// Something in this session waits for the user's answer: a prompt of its turn, or a request
    /// naming it. The session list marks it, so a session the user is not looking at is not missed.
    pub fn needs_you(&self, session_id: &str) -> bool {
        self.open.get(session_id).is_some_and(|o| o.prompts.iter().any(|p| !p.answered))
            || self.requests.iter().any(|r| r.session_id.as_deref() == Some(session_id))
    }

    /// Requests of no session (an app-level `display.install.sudo`): shown wherever the user is.
    pub fn app_requests(&self) -> impl Iterator<Item = &Request> {
        self.requests.iter().filter(|r| r.session_id.is_none())
    }

    pub fn session(&self, session_id: &str) -> Option<&OpenSession> {
        self.open.get(session_id)
    }

    /// The current connection's epoch (what [`Command::Connect`] carried).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

/// A JSON value's shape: `{3 keys}`, `[2 items]`, `<12 chars>`.
pub(crate) struct Shape<'a>(pub(crate) &'a Value);

impl fmt::Debug for Shape<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Value::Object(o) => write!(f, "{{{} keys}}", o.len()),
            Value::Array(a) => write!(f, "[{} items]", a.len()),
            Value::String(s) => write!(f, "<{} chars>", s.chars().count()),
            other => write!(f, "{other}"),
        }
    }
}

/// Text by its length.
struct Len<'a>(&'a str);

impl fmt::Debug for Len<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} chars>", self.0.chars().count())
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::Connect { epoch, connection_id, remember } => f
                .debug_struct("Connect")
                .field("epoch", epoch)
                .field("connection_id", connection_id)
                .field("remember", remember)
                .finish(),
            Command::Call { tag, method, params } => f
                .debug_struct("Call")
                .field("tag", tag)
                .field("method", method)
                .field("params", &Shape(params))
                .finish(),
            Command::Rest { tag, request } => {
                f.debug_struct("Rest").field("tag", tag).field("request", request).finish()
            }
            Command::Unwatch { session_id } => f.debug_struct("Unwatch").field("session_id", session_id).finish(),
            Command::Watch { session_id, profile, cursor } => f
                .debug_struct("Watch")
                .field("session_id", session_id)
                .field("profile", profile)
                .field("cursor", cursor)
                .finish(),
            // The page of a sign-in carries the user's code in its URL on some providers: it is
            // never printed, only its length.
            Command::OpenUrl { epoch, serial, url } => {
                f.debug_struct("OpenUrl").field("epoch", epoch).field("serial", serial).field("url", &Len(url)).finish()
            }
            Command::After { epoch, id, millis } => {
                f.debug_struct("After").field("epoch", epoch).field("id", id).field("millis", millis).finish()
            }
            Command::Submit { input_id, params } => {
                f.debug_struct("Submit").field("input_id", input_id).field("params", &Shape(params)).finish()
            }
            Command::RetryInput { input_id } => f.debug_struct("RetryInput").field("input_id", input_id).finish(),
            Command::DiscardInput { input_id } => f.debug_struct("DiscardInput").field("input_id", input_id).finish(),
            Command::Reconnect => f.write_str("Reconnect"),
            Command::CheckUpdate => f.write_str("CheckUpdate"),
            Command::OpenDownload { url } => f.debug_struct("OpenDownload").field("url", url).finish(),
            Command::OpenSettings { connection_id } => {
                f.debug_struct("OpenSettings").field("connection_id", connection_id).finish()
            }
            Command::SaveConnection { generation, payload } => f
                .debug_struct("SaveConnection")
                .field("generation", generation)
                .field("payload", &Shape(&Value::Object(payload.clone())))
                .finish(),
            Command::RemoveConnection { generation, id } => {
                f.debug_struct("RemoveConnection").field("generation", generation).field("id", id).finish()
            }
            Command::SetPrimaryConnection { generation, id } => {
                f.debug_struct("SetPrimaryConnection").field("generation", generation).field("id", id).finish()
            }
            Command::SetLaunchMode { generation, mode } => {
                f.debug_struct("SetLaunchMode").field("generation", generation).field("mode", mode).finish()
            }
            Command::TestConnection { generation, id } => {
                f.debug_struct("TestConnection").field("generation", generation).field("id", id).finish()
            }
            Command::OAuthSignIn { id } => f.debug_struct("OAuthSignIn").field("id", id).finish(),
            Command::OAuthSignOut { id } => f.debug_struct("OAuthSignOut").field("id", id).finish(),
            Command::OAuthCancel { id } => f.debug_struct("OAuthCancel").field("id", id).finish(),
            Command::ReadFile { session_id, id, max_bytes, .. } => f
                .debug_struct("ReadFile")
                .field("session_id", session_id)
                .field("id", id)
                .field("max_bytes", max_bytes)
                .finish(),
            Command::Respond { request_id, result } => f
                .debug_struct("Respond")
                .field("request_id", request_id)
                .field("result", &result.as_ref().map(Shape).map_err(|e| Len(e)))
                .finish(),
        }
    }
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::ConnectionsLoaded { connections, last_used } => f
                .debug_struct("ConnectionsLoaded")
                .field("connections", connections)
                .field("last_used", last_used)
                .finish(),
            Event::SelectConnection { connection_id } => {
                f.debug_struct("SelectConnection").field("connection_id", connection_id).finish()
            }
            Event::Gateway { epoch, event } => {
                f.debug_struct("Gateway").field("epoch", epoch).field("event", event).finish()
            }
            Event::Answered { tag, result } => f
                .debug_struct("Answered")
                .field("tag", tag)
                .field("result", &result.as_ref().map(Shape).map_err(|e| (e.code, Len(&e.message))))
                .finish(),
            Event::AskRest { slot, request } => {
                f.debug_struct("AskRest").field("slot", slot).field("request", request).finish()
            }
            Event::ForgetRest { slot } => f.debug_struct("ForgetRest").field("slot", slot).finish(),
            Event::RestAnswered { tag, result } => f
                .debug_struct("RestAnswered")
                .field("tag", tag)
                .field("result", &result.as_ref().map(|v| Shape(&v.0)))
                .finish(),
            Event::OpenSession { session_id } => f.debug_struct("OpenSession").field("session_id", session_id).finish(),
            Event::DraftChanged { session_id, text } => {
                f.debug_struct("DraftChanged").field("session_id", session_id).field("text", &Len(text)).finish()
            }
            Event::Send { session_id, input_id } => {
                f.debug_struct("Send").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::SendQueued { session_id, input_id } => {
                f.debug_struct("SendQueued").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::Steer { session_id, input_id } => {
                f.debug_struct("Steer").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::Interrupt { session_id } => f.debug_struct("Interrupt").field("session_id", session_id).finish(),
            Event::CancelQueued { session_id, admission_id } => f
                .debug_struct("CancelQueued")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::SteerQueued { session_id, admission_id } => f
                .debug_struct("SteerQueued")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::ResolveUnknown { session_id, admission_id } => f
                .debug_struct("ResolveUnknown")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::Attach { session_id, items } => {
                f.debug_struct("Attach").field("session_id", session_id).field("items", &items.len()).finish()
            }
            Event::FileRead { session_id, id, result } => f
                .debug_struct("FileRead")
                .field("session_id", session_id)
                .field("id", id)
                .field("result", &result.as_ref().map(|d| d.bytes.len()))
                .finish(),
            Event::CheckUpdate => f.write_str("CheckUpdate"),
            Event::UpdateChecked { result } => {
                f.debug_struct("UpdateChecked").field("result", &result.as_ref().map(|u| &u.latest)).finish()
            }
            Event::OpenDownload => f.write_str("OpenDownload"),
            Event::DownloadOpened { result } => f.debug_struct("DownloadOpened").field("result", result).finish(),
            Event::DismissUpdate => f.write_str("DismissUpdate"),
            Event::LanguagesPreferred { tags } => f.debug_struct("LanguagesPreferred").field("tags", tags).finish(),
            Event::OpenSettings => f.write_str("OpenSettings"),
            Event::SettingsOpened { result } => f.debug_struct("SettingsOpened").field("result", result).finish(),
            Event::DismissSettings => f.write_str("DismissSettings"),
            Event::RemoveAttachment { session_id, id } => {
                f.debug_struct("RemoveAttachment").field("session_id", session_id).field("id", id).finish()
            }
            Event::Complete { session_id, kind, query } => f
                .debug_struct("Complete")
                .field("session_id", session_id)
                .field("kind", kind)
                .field("query", &Len(query))
                .finish(),
            Event::CloseCompletion { session_id } => {
                f.debug_struct("CloseCompletion").field("session_id", session_id).finish()
            }
            Event::RetryInput { input_id } => f.debug_struct("RetryInput").field("input_id", input_id).finish(),
            Event::DiscardInput { input_id } => f.debug_struct("DiscardInput").field("input_id", input_id).finish(),
            Event::AnswerApproval { session_id, prompt_id, choice } => f
                .debug_struct("AnswerApproval")
                .field("session_id", session_id)
                .field("prompt_id", prompt_id)
                .field("choice", choice)
                .finish(),
            Event::AnswerClarify { session_id, prompt_id, answer } => f
                .debug_struct("AnswerClarify")
                .field("session_id", session_id)
                .field("prompt_id", prompt_id)
                .field("answer", &Len(answer))
                .finish(),
            Event::AnswerRequest { request_id, value } => {
                f.debug_struct("AnswerRequest").field("request_id", request_id).field("value", &Shape(value)).finish()
            }
            Event::DeclineRequest { request_id, reason } => {
                f.debug_struct("DeclineRequest").field("request_id", request_id).field("reason", &Len(reason)).finish()
            }
            Event::Reconnect => f.write_str("Reconnect"),
            Event::LoadMoreSessions => f.write_str("LoadMoreSessions"),
            Event::RefreshSessions => f.write_str("RefreshSessions"),
            Event::RenameSession { session_id, title, request_id } => f
                .debug_struct("RenameSession")
                .field("session_id", session_id)
                .field("title", &Len(title))
                .field("request_id", request_id)
                .finish(),
            Event::ArchiveSession { session_id, archived, request_id } => f
                .debug_struct("ArchiveSession")
                .field("session_id", session_id)
                .field("archived", archived)
                .field("request_id", request_id)
                .finish(),
            Event::CompressSession { session_id, focus, literal, request_id } => f
                .debug_struct("CompressSession")
                .field("session_id", session_id)
                .field("focus", &focus.as_ref().map(|f| Len(f)))
                .field("literal", literal)
                .field("request_id", request_id)
                .finish(),
            Event::LoadModelOptions { session_id } => {
                f.debug_struct("LoadModelOptions").field("session_id", session_id).finish()
            }
            Event::SelectModel { session_id, model, provider, request_id } => f
                .debug_struct("SelectModel")
                .field("session_id", session_id)
                .field("model", model)
                .field("provider", provider)
                .field("request_id", request_id)
                .finish(),
            Event::ConfirmModel { session_id, request_id } => {
                f.debug_struct("ConfirmModel").field("session_id", session_id).field("request_id", request_id).finish()
            }
            Event::DeclineModel { session_id } => {
                f.debug_struct("DeclineModel").field("session_id", session_id).finish()
            }
            Event::DismissEdit { session_id } => f.debug_struct("DismissEdit").field("session_id", session_id).finish(),
            Event::ConnectionRegistryLoaded { registry } => {
                f.debug_struct("ConnectionRegistryLoaded").field("registry", &Shape(registry)).finish()
            }
            Event::Navigate { route } => f.debug_struct("Navigate").field("route", route).finish(),
            Event::OpenConnectionEditor { id, kind } => {
                f.debug_struct("OpenConnectionEditor").field("id", id).field("kind", kind).finish()
            }
            Event::CloseConnectionEditor => f.write_str("CloseConnectionEditor"),
            Event::ConnectionField { field, value } => {
                f.debug_struct("ConnectionField").field("field", field).field("value", &Len(value)).finish()
            }
            Event::ConnectionSecretTouched { field, header, empty } => f
                .debug_struct("ConnectionSecretTouched")
                .field("field", field)
                .field("header", header)
                .field("empty", empty)
                .finish(),
            Event::ConnectionHeaderAdd => f.write_str("ConnectionHeaderAdd"),
            Event::ConnectionHeaderName { index, name } => {
                f.debug_struct("ConnectionHeaderName").field("index", index).field("name", &Len(name)).finish()
            }
            Event::ConnectionHeaderRemove { index } => {
                f.debug_struct("ConnectionHeaderRemove").field("index", index).finish()
            }
            Event::SaveConnection { secrets } => f.debug_struct("SaveConnection").field("secrets", secrets).finish(),
            Event::AskRemoveConnection { id } => f.debug_struct("AskRemoveConnection").field("id", id).finish(),
            Event::CancelRemoveConnection => f.write_str("CancelRemoveConnection"),
            Event::RemoveConnection { id } => f.debug_struct("RemoveConnection").field("id", id).finish(),
            Event::SetPrimaryConnection { id } => f.debug_struct("SetPrimaryConnection").field("id", id).finish(),
            Event::SetLaunchMode { mode } => f.debug_struct("SetLaunchMode").field("mode", mode).finish(),
            Event::TestConnection { id } => f.debug_struct("TestConnection").field("id", id).finish(),
            Event::ConnectionStoreAnswered { generation, result } => f
                .debug_struct("ConnectionStoreAnswered")
                .field("generation", generation)
                .field("result", &result.as_ref().map(|_| ()).map_err(|e| (e.code, Len(&e.message))))
                .finish(),
            Event::ConnectionTested { generation, id, result } => f
                .debug_struct("ConnectionTested")
                .field("generation", generation)
                .field("id", id)
                .field("ok", &result.is_ok())
                .finish(),
            Event::OAuthSignIn { id } => f.debug_struct("OAuthSignIn").field("id", id).finish(),
            Event::OAuthSignOut { id } => f.debug_struct("OAuthSignOut").field("id", id).finish(),
            Event::OAuthProgress { id, action, result } => f
                .debug_struct("OAuthProgress")
                .field("id", id)
                .field("action", action)
                .field("ok", &result.is_ok())
                .finish(),
            Event::OAuthCancel { id } => f.debug_struct("OAuthCancel").field("id", id).finish(),
            Event::ConnectionDialChanged { id } => f.debug_struct("ConnectionDialChanged").field("id", id).finish(),
            Event::Page(event) => f.debug_tuple("Page").field(event).finish(),
            Event::Compose(event) => f.debug_tuple("Compose").field(event).finish(),
        }
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let drafts: BTreeMap<&str, Len<'_>> = self.drafts.iter().map(|(k, v)| (k.as_str(), Len(v))).collect();
        let open: Vec<(&str, usize, bool)> =
            self.open.values().map(|o| (o.session_id.as_str(), o.transcript.rows.len(), o.running)).collect();
        let requests: Vec<(&str, &str)> = self.requests.iter().map(|r| (r.id.as_str(), r.method.as_str())).collect();
        f.debug_struct("State")
            .field("active_connection", &self.active_connection)
            .field("epoch", &self.epoch)
            .field("status", &self.status)
            .field("sessions", &self.sessions.rows.len())
            .field("open (id, rows, running)", &open)
            .field("active_session", &self.active_session)
            .field("drafts", &drafts)
            .field("inputs", &self.inputs)
            .field("recovered", &self.recovered)
            .field("requests", &requests)
            .field("rest", &self.rest)
            .finish()
    }
}

/// Apply `event`; the commands to carry out, in order.
pub fn step(state: &mut State, event: Event) -> Vec<Command> {
    let mut out = Vec::new();
    match event {
        Event::ConnectionsLoaded { connections, last_used } => {
            state.connections = connections;
            if !state.connected {
                state.connected = true;
                // Open what was used last, if it is still there and usable; else the local one.
                let usable = |id: &String| state.connections.iter().any(|c| &c.id == id && c.unusable.is_none());
                let pick = last_used.filter(usable).filter(|id| id != "local");
                state.active_connection = pick.clone();
                out.push(Command::Connect { epoch: state.epoch, connection_id: pick, remember: false });
            }
        }
        Event::SelectConnection { connection_id } => {
            if connection_id != state.active_connection || !state.connected {
                dial(state, connection_id, true, &mut out);
            }
        }
        // The gateway the app talks to is not where the entry points any more (Electron recycles
        // its sockets on the same edit, `connectionDialFieldsChanged`).
        Event::ConnectionDialChanged { id } => {
            if state.connected && state.active_connection.as_deref() == Some(id.as_str()) {
                dial(state, Some(id), false, &mut out);
            }
        }
        Event::Gateway { epoch, event } => {
            if epoch == state.epoch {
                gateway(state, event, &mut out);
            }
        }
        Event::Answered { tag, result } => {
            if tag.epoch() == state.epoch {
                answered(state, tag, result, &mut out);
            }
        }
        Event::AskRest { slot, request } => rest::ask(state, slot, request, &mut out),
        Event::ForgetRest { slot } => rest::forget(state, &slot),
        Event::RestAnswered { tag, result } => {
            if tag.epoch == state.epoch && rest::answered(state, &tag, result) {
                // The pages whose writes and sign-ins these slots are act on what came.
                models::settled(state, &tag.slot, &mut out);
                profiles::settled(state, &tag.slot, &mut out);
            }
        }
        Event::Page(event) => pages::step(state, event, &mut out),
        Event::Compose(event) => composer::step(state, event, &mut out),
        Event::Navigate { route } => {
            connections::step(state, Event::Navigate { route }, &mut out);
            pages::navigated(state, &mut out);
        }
        Event::OpenSession { session_id } => {
            state.active_session = Some(session_id.clone());
            // The same id in another profile is another session, but the window holds one by id: the
            // one open is closed and this is read under the profile in view (its messages must go
            // to the session the user sees).
            if state.open.get(&session_id).is_some_and(|o| o.profile != state.profile) {
                let active = state.active_session.take();
                forget_session(state, &session_id);
                state.active_session = active;
                out.push(Command::Unwatch { session_id: session_id.clone() });
            }
            match state.open.get(&session_id) {
                None => {
                    // It lives in the profile the window looks at now, whatever it looks at later.
                    let open = OpenSession {
                        session_id: session_id.clone(),
                        profile: state.profile.clone(),
                        ..OpenSession::default()
                    };
                    state.open.insert(session_id.clone(), open);
                    read_session(state, &session_id, &mut out);
                }
                // Opening it again tries the read that failed again.
                Some(open) if open.read_error.is_some() && !open.reading => read_session(state, &session_id, &mut out),
                Some(_) => {}
            }
        }
        Event::DraftChanged { session_id, text } => {
            state.drafts.insert(session_id, text);
        }
        Event::Send { session_id, input_id } => {
            composer::send(state, session_id, input_id, SendHow::Default, &mut out);
        }
        Event::SendQueued { session_id, input_id } => {
            composer::send(state, session_id, input_id, SendHow::Queue, &mut out);
        }
        Event::Steer { session_id, input_id } => composer::send(state, session_id, input_id, SendHow::Steer, &mut out),
        Event::Interrupt { session_id } => composer::control(state, &session_id, Control::Interrupt, &mut out),
        Event::CancelQueued { session_id, admission_id } => {
            composer::control(state, &session_id, Control::Cancel { admission_id }, &mut out);
        }
        Event::SteerQueued { session_id, admission_id } => {
            composer::control(state, &session_id, Control::SteerQueued { admission_id }, &mut out);
        }
        Event::ResolveUnknown { session_id, admission_id } => {
            composer::control(state, &session_id, Control::ResolveUnknown { admission_id }, &mut out);
        }
        Event::Attach { session_id, items } => composer::attach(state, &session_id, items, &mut out),
        Event::FileRead { session_id, id, result } => composer::file_read(state, &session_id, id, result, &mut out),
        Event::RemoveAttachment { session_id, id } => composer::remove_attachment(state, &session_id, &id),
        Event::Complete { session_id, kind, query } => composer::complete(state, &session_id, kind, query, &mut out),
        Event::CloseCompletion { session_id } => composer::close_completion(state, &session_id),
        Event::RetryInput { input_id } => retry(state, input_id, &mut out),
        Event::DiscardInput { input_id } => {
            if matches!(queued_sending(state, &input_id), Some(Sending::NotSent(_))) {
                // Never journaled: nothing to discard but the row.
                take_back(state, &input_id, false);
            } else {
                out.push(Command::DiscardInput { input_id });
            }
        }
        Event::AnswerApproval { session_id, prompt_id, choice } => {
            answer_prompt(state, &session_id, &prompt_id, "approval.respond", json!({"choice": choice}), &mut out);
        }
        Event::AnswerClarify { session_id, prompt_id, answer } => {
            answer_prompt(state, &session_id, &prompt_id, "clarify.respond", json!({"answer": answer}), &mut out);
        }
        Event::AnswerRequest { request_id, value } => respond(state, request_id, Ok(value), &mut out),
        Event::DeclineRequest { request_id, reason } => respond(state, request_id, Err(reason), &mut out),
        Event::Reconnect => {
            if state.connected {
                out.push(Command::Reconnect);
            }
        }
        Event::LoadMoreSessions => sessions::load_more(state, &mut out),
        Event::RefreshSessions => sessions::refresh(state, &mut out),
        Event::RenameSession { session_id, title, request_id } => {
            edits::start(state, &session_id, Edit::Rename { title }, request_id, &mut out);
        }
        Event::ArchiveSession { session_id, archived, request_id } => {
            edits::start(state, &session_id, Edit::Archive { archived }, request_id, &mut out);
        }
        Event::CompressSession { session_id, focus, literal, request_id } => {
            edits::compress(state, &session_id, focus, literal, request_id, &mut out);
        }
        Event::LoadModelOptions { session_id } => edits::load_options(state, session_id, &mut out),
        Event::SelectModel { session_id, model, provider, request_id } => {
            edits::start(state, &session_id, Edit::Model { model, provider }, request_id, &mut out);
        }
        Event::ConfirmModel { session_id, request_id } => edits::confirm(state, &session_id, request_id, &mut out),
        Event::DeclineModel { session_id } => edits::decline(state, &session_id),
        Event::CheckUpdate => {
            if state.update != UpdateState::Checking {
                state.update = UpdateState::Checking;
                out.push(Command::CheckUpdate);
            }
        }
        Event::UpdateChecked { result } => {
            state.update = match result {
                Ok(u) if u.newer => UpdateState::Available(u),
                Ok(u) => UpdateState::UpToDate { current: u.current },
                Err(why) => UpdateState::Failed(why),
            };
        }
        // Only the page of the update the user was shown is ever opened.
        Event::OpenDownload => {
            if let UpdateState::Available(u) = &state.update {
                out.push(Command::OpenDownload { url: u.page.clone() });
            }
        }
        Event::DownloadOpened { result } => {
            if let Err(why) = result {
                state.update = UpdateState::Failed(why);
            }
        }
        Event::LanguagesPreferred { tags } => state.languages = tags,
        Event::DismissUpdate => {
            if !matches!(state.update, UpdateState::Available(_) | UpdateState::Checking) {
                state.update = UpdateState::Idle;
            }
        }
        Event::OpenSettings => {
            // One at a time: a second press while it opens does nothing.
            if state.connected && state.settings != SettingsState::Opening {
                state.settings = SettingsState::Opening;
                out.push(Command::OpenSettings { connection_id: state.active_connection.clone() });
            }
        }
        Event::SettingsOpened { result } => {
            state.settings = match result {
                Ok(()) => SettingsState::Idle,
                Err(why) => SettingsState::Failed(why),
            };
        }
        Event::DismissSettings => state.settings = SettingsState::Idle,
        Event::DismissEdit { session_id } => {
            if let Some(open) = state.open.get_mut(&session_id) {
                open.edit = None;
                open.version += 1;
            }
        }
        event => connections::step(state, event, &mut out),
    }
    scope::apply(state, &mut out);
    out
}

/// Dial `connection_id` under a new epoch. Another gateway, or the same entry pointing elsewhere:
/// nothing of the old one carries over, and its late answers are recognised by their epoch. The
/// words of a steer still awaiting its answer are the user's: they go back into their session's
/// draft. `remember`: the user chose it.
fn dial(state: &mut State, connection_id: Option<String>, remember: bool, out: &mut Vec<Command>) {
    // A typed answer whose reply will never come is the user's words too.
    let typed = composer::take_typed(state);
    for (session_id, text) in std::mem::take(&mut state.steering).into_values().chain(typed) {
        let draft = state.drafts.entry(session_id).or_default();
        *draft = if draft.trim().is_empty() { text } else { format!("{text}\n{draft}") };
    }
    *state = State {
        connections: std::mem::take(&mut state.connections),
        active_connection: connection_id.clone(),
        connected: true,
        drafts: std::mem::take(&mut state.drafts),
        route: state.route,
        connections_registry: state.connections_registry.take(),
        connection_center: std::mem::take(&mut state.connection_center),
        epoch: state.epoch + 1,
        ..State::default()
    };
    out.push(Command::Connect { epoch: state.epoch, connection_id, remember });
}

fn retry(state: &mut State, input_id: String, out: &mut Vec<Command>) {
    if let Some(r) = state.recovered.iter_mut().find(|r| r.input_id == input_id) {
        // Listed until the gateway admits it or it is discarded.
        r.sending = Some(Sending::Journaling);
        out.push(Command::RetryInput { input_id });
        return;
    }
    let Some(session_id) = state.inputs.get(&input_id).cloned() else { return };
    let kept = state.sent_params.get(&input_id).cloned();
    let Some(user) = queued_mut(state, &input_id) else { return };
    let never_sent = matches!(user.sending, Some(Sending::NotSent(_)));
    user.sending = Some(Sending::Journaling);
    if never_sent {
        // Not in the journal: send it as new, under the same id, as it was (its attachments too).
        let params = kept.unwrap_or_else(|| json!({"session_id": session_id, "text": user.text}));
        out.push(Command::Submit { input_id, params });
    } else {
        out.push(Command::RetryInput { input_id });
    }
}

fn queued_sending(state: &State, input_id: &str) -> Option<Sending> {
    let session_id = state.inputs.get(input_id)?;
    let open = state.open.get(session_id)?;
    open.transcript.queued.iter().find(|u| u.input_id.as_deref() == Some(input_id))?.sending.clone()
}

fn respond(state: &mut State, request_id: String, result: Result<Value, String>, out: &mut Vec<Command>) {
    if let Some(i) = state.requests.iter().position(|r| r.id == request_id) {
        state.requests.remove(i);
        out.push(Command::Respond { request_id, result });
    }
}

fn read_session(state: &mut State, session_id: &str, out: &mut Vec<Command>) {
    let epoch = state.epoch;
    let Some(open) = state.open.get_mut(session_id) else { return };
    open.generation += 1;
    open.reading = true;
    open.since_read.clear();
    let tag = Tag::ReadSession { epoch, session_id: session_id.to_owned(), generation: open.generation };
    let params = json!({"session_id": session_id, "source": "gui"});
    out.push(Command::Call { tag, method: "session.resume", params });
}

/// A session is gone (the gateway says so, or its profile was deleted): nothing of it stays open.
pub(crate) fn forget_session(state: &mut State, session_id: &str) {
    state.open.remove(session_id);
    state.composers.remove(session_id);
    state.busy_modes.remove(session_id);
    slash::forget(state, session_id);
    if state.active_session.as_deref() == Some(session_id) {
        state.active_session = None;
    }
    state.sessions.remove(session_id);
    state.requests.retain(|r| r.session_id.as_deref() != Some(session_id));
}

fn gateway(state: &mut State, event: GatewayEvent, out: &mut Vec<Command>) {
    match event {
        GatewayEvent::Status(status) => {
            let ready = status == Status::Ready && state.status.as_ref() != Some(&Status::Ready);
            state.ever_ready |= status == Status::Ready;
            state.status = Some(status);
            if ready {
                sessions::refresh(state, out);
                // The switcher lists the profiles, and the page on screen reads its data.
                profiles::refresh(state, out);
                profiles::ask_launch(state, out);
                pages::load_open_page(state, out);
                // Sessions opened before the gateway came up are read now (watched ones the
                // gateway re-subscribes by itself).
                let unread: Vec<String> = state
                    .open
                    .values()
                    .filter(|o| o.revision.is_none() || o.read_error.is_some())
                    .map(|o| o.session_id.clone())
                    .collect();
                for session_id in unread {
                    read_session(state, &session_id, out);
                }
                // A busy mode that could not be read before is asked for again.
                let open_ids: Vec<String> = state.open.keys().cloned().collect();
                for session_id in open_ids {
                    composer::load_busy_mode(state, &session_id, out);
                }
            }
        }
        GatewayEvent::Event { frame, .. } => live(state, frame, out),
        GatewayEvent::ReplayGap { session_id, .. } => {
            // The gateway re-subscribes the session and its snapshot (`Resumed`) clears this.
            if let Some(open) = state.open.get_mut(&session_id) {
                open.stale = true;
                open.version += 1;
            }
        }
        GatewayEvent::Resumed { session_id, snapshot } => {
            let Some(open) = state.open.get_mut(&session_id) else { return };
            adopt_snapshot(open, &snapshot);
            let unread = open.stale && !open.reading;
            settle_requests(state, &session_id, &snapshot);
            prune_inputs(state, &session_id);
            // A snapshot without the transcript (`omit_messages`) leaves what was lost unread.
            if unread {
                read_session(state, &session_id, out);
            }
        }
        GatewayEvent::ResumeFailed { session_id, .. } => {
            if state.open.get(&session_id).is_some_and(|o| o.stale && !o.reading) {
                read_session(state, &session_id, out);
            }
        }
        GatewayEvent::SessionGone { session_id } => forget_session(state, &session_id),
        GatewayEvent::ServerRequest { id, method, params, .. } => {
            if !state.requests.iter().any(|r| r.id == id) {
                // `display.install.sudo` is app-level: its empty `session_id` names no session.
                let session_id =
                    params.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
                state.requests.push(Request { id, method, params, session_id });
            }
        }
        GatewayEvent::Submission(event) => submission(state, event),
        _ => {}
    }
}

/// The server requests the gateway still waits on for this session (a snapshot's
/// `open_requests`): the others are over.
fn settle_requests(state: &mut State, session_id: &str, snapshot: &Value) {
    if let Some(open_requests) = snapshot.get("open_requests").and_then(Value::as_array) {
        let waiting: Vec<&str> = open_requests.iter().filter_map(|r| r.get("id")?.as_str()).collect();
        state.requests.retain(|r| r.session_id.as_deref() != Some(session_id) || waiting.contains(&r.id.as_str()));
    }
}

/// This client's inputs of `session_id` that its transcript no longer shows queued are settled.
fn prune_inputs(state: &mut State, session_id: &str) {
    let Some(open) = state.open.get(session_id) else { return };
    let queued: Vec<&str> = open.transcript.queued.iter().filter_map(|u| u.input_id.as_deref()).collect();
    state.inputs.retain(|id, s| s != session_id || queued.contains(&id.as_str()));
    let inputs = &state.inputs;
    state.sent_params.retain(|id, _| inputs.contains_key(id));
    state.sent_attachments.retain(|id, _| inputs.contains_key(id));
}

/// A live event: the session's transcript and state, or the connection's own events.
fn live(state: &mut State, frame: EventFrame, out: &mut Vec<Command>) {
    match frame.kind.as_str() {
        "sessions.changed" => return sessions::refresh(state, out),
        // A skill root moved: the commands the catalogs list are old.
        "skills.changed" => return slash::invalidate_all(state, out),
        // A server request timed out or was withdrawn (interrupt, close): its card goes.
        "request.cancel" => {
            if let Some(id) = frame.payload.get("id").and_then(Value::as_str) {
                state.requests.retain(|r| r.id != id);
            }
            return;
        }
        _ => {}
    }
    let Some(session_id) = frame.session_id.clone().filter(|s| !s.is_empty()) else { return };
    let Some(open) = state.open.get_mut(&session_id) else { return };
    open.version += 1;
    // The generation controls fence on (monotonic: an earlier execution's frame never lowers it).
    open.execution_generation = open.execution_generation.max(frame.execution_generation);
    if open.reading {
        open.since_read.push(frame.clone());
    }
    let payload = &frame.payload;
    let mut reread = false;
    let mut ended = false;
    match frame.kind.as_str() {
        "session.info" => {
            merge(&mut open.info, payload);
            if let Some(revision) = payload.get("revision").and_then(Value::as_i64) {
                open.revision = open.revision.max(Some(revision));
            }
            // An earlier execution's report says nothing about the turn running now.
            let generation = payload.get("execution_generation").and_then(Value::as_i64).or(frame.execution_generation);
            let live_generation = open.transcript.live.as_ref().and_then(|l| l.execution_generation);
            open.execution_generation = open.execution_generation.max(generation);
            let older = matches!((generation, live_generation), (Some(g), Some(l)) if g < l);
            if let Some(running) = payload.get("running").and_then(Value::as_bool)
                && !older
            {
                open.running = running;
                // Not running is the turn's last word: a turn that ended without its completion
                // is over, and read again for what this client never saw.
                if !running && open.transcript.settle() {
                    ended = true;
                    reread = true;
                }
            }
        }
        "session.updated" => {
            let revision = payload.get("revision").and_then(Value::as_i64);
            // An update older than what this client already has changes nothing.
            if revision.is_none() || revision >= open.revision {
                // A compression's own commit is announced before its answer and again on a replay:
                // only a revision this client has not seen yet is news (a read for one it has
                // already read would rebuild the rows and drop the report's notice).
                let newer = revision.is_some_and(|r| open.revision.is_none_or(|have| r > have));
                open.revision = revision.or(open.revision);
                if let Some(revision) = revision {
                    // Another client's (or the boundary's) edit at a newer revision settles every
                    // request this client kept for an exact retry.
                    edits::supersede(open, revision);
                }
                if let Some(title) = payload.get("title") {
                    open.info.insert("title".into(), title.clone());
                    if let Some(title) = title.as_str() {
                        state.sessions.set_title(&session_id, title);
                    }
                }
                // A model picked during a turn is decided at its boundary.
                edits::deferred_outcome(open, payload);
                // A compression committed anywhere rewrites the stored history: re-read. The
                // mutation's own answer asks for the same read; a second one is cheap and the
                // ordering (event before answer, answer lost) stays correct either way.
                if payload.get("operation").and_then(Value::as_str) == Some("compress") {
                    if let Some(revision) = revision {
                        edits::compress_committed(open, revision);
                    }
                    reread = newer;
                }
            }
        }
        "session.usage" => open.usage = payload.clone(),
        "todo.updated" => open.todos = payload.get("todos").cloned().unwrap_or(Value::Null),
        "approval.request" | "clarify.request" => {
            let Some(prompt_id) = payload.get("prompt_id").and_then(Value::as_str) else { return };
            let generation = payload.get("execution_generation").and_then(Value::as_i64).or(frame.execution_generation);
            match open.prompts.iter_mut().find(|p| p.prompt_id == prompt_id) {
                // A re-delivery (replay) keeps what this client already did with it.
                Some(existing) => existing.payload = payload.clone(),
                None => open.prompts.push(Prompt {
                    prompt_id: prompt_id.to_owned(),
                    kind: frame.kind.trim_end_matches(".request").to_owned(),
                    execution_generation: generation,
                    payload: payload.clone(),
                    answered: false,
                }),
            }
        }
        "approval.settled" | "clarify.settled" => {
            if let Some(prompt_id) = payload.get("prompt_id").and_then(Value::as_str) {
                open.prompts.retain(|p| p.prompt_id != prompt_id);
            }
        }
        "message.start" => {
            let pending = open.info.get("pending").and_then(Value::as_array).cloned().unwrap_or_default();
            let admission = frame.admission_id.as_deref();
            open.transcript.start(admission, payload, frame.execution_generation, &pending);
            open.running = true;
        }
        // An admission-only completion (the owner's epoch and a queued row's admission, no
        // execution): that prompt was withdrawn before it ran. It is no turn's end.
        "message.complete"
            if frame.authority_epoch.is_some()
                && frame.execution_generation.is_none()
                && frame.admission_id.is_some() =>
        {
            open.transcript.cancel_queued(frame.admission_id.as_deref().unwrap_or_default());
        }
        kind => ended = open.transcript.apply(kind, payload, frame.admission_id.as_deref()),
    }
    if ended {
        // The turn ended: nothing it asked can still be answered.
        open.prompts.clear();
        state.requests.retain(|r| r.session_id.as_deref() != Some(session_id.as_str()));
    }
    if matches!(frame.kind.as_str(), "message.start" | "message.complete") {
        // This client's input that just started is in the transcript now; one cancelled before
        // it ran is not waiting any more.
        prune_inputs(state, &session_id);
    }
    if reread {
        read_session(state, &session_id, out);
    }
}

fn answered(state: &mut State, tag: Tag, result: Result<Value, Failure>, out: &mut Vec<Command>) {
    match tag {
        Tag::ListSessions { generation, page, .. } => sessions::answered(state, page, generation, result, out),
        Tag::ModelOptions { generation, .. } => edits::options_answered(state, generation, result),
        Tag::ProviderCatalog { generation, .. } => models::catalog_answered(state, generation, result),
        Tag::ProviderKey { serial, .. } => models::key_answered(state, serial, result, out),
        Tag::Profiles { generation, .. } => profiles::list_answered(state, generation, result),
        Tag::ProfileDescribe { serial, .. } => profiles::describe_answered(state, serial, result),
        Tag::PinCatalog { serial, generation, .. } => profiles::pin_catalog_answered(state, serial, generation, result),
        Tag::ProfileConfigure { serial, .. } => profiles::configure_answered(state, serial, result, out),
        Tag::Mutate { session_id, request_id, .. } => edits::answered(state, &session_id, &request_id, result, out),
        Tag::Speed { session_id, request_id, .. } => edits::speed_answered(state, &session_id, &request_id, result),
        Tag::ReadSession { session_id, generation, .. } => {
            let Some(open) = state.open.get_mut(&session_id) else { return };
            if generation != open.generation {
                return;
            }
            open.version += 1;
            open.reading = false;
            let since = std::mem::take(&mut open.since_read);
            match result {
                Ok(snapshot) => {
                    adopt_snapshot(open, &snapshot);
                    open.read_error = None;
                    let seq = snapshot.get("last_sequence").and_then(Value::as_u64);
                    let epoch = snapshot.get("replay_epoch").and_then(Value::as_str).map(str::to_owned);
                    settle_requests(state, &session_id, &snapshot);
                    prune_inputs(state, &session_id);
                    // The snapshot was taken before the events numbered after it: those this
                    // client already applied are applied again on top of it.
                    if let Some(last) = seq {
                        for frame in since {
                            let newer = frame.seq.is_some_and(|s| s > last)
                                && (epoch.is_none() || frame.replay_epoch.is_none() || frame.replay_epoch == epoch);
                            if newer {
                                live(state, frame, out);
                            }
                        }
                    }
                    let cursor = seq.zip(epoch);
                    composer::load_busy_mode(state, &session_id, out);
                    slash::ensure_catalog(state, &session_id, out);
                    out.push(Command::Watch { session_id, profile: None, cursor });
                }
                Err(e) => open.read_error = Some(e.text()),
            }
        }
        Tag::BusyMode { session_id, .. } => composer::busy_mode_answered(state, &session_id, result),
        Tag::Attach { session_id, id, .. } => composer::attach_answered(state, &session_id, &id, result),
        Tag::Complete { session_id, generation, .. } => {
            composer::complete_answered(state, &session_id, generation, result, out);
        }
        Tag::Control { session_id, what, .. } => composer::control_answered(state, &session_id, what, result),
        Tag::Steer { session_id, input_id, text, mode, .. } => {
            composer::steer_answered(state, &session_id, input_id, text.0, mode, result, out);
        }
        Tag::AnswerPrompt { session_id, prompt_id, .. } => {
            // A refused answer leaves the prompt open to answer again.
            if result.is_err()
                && let Some(p) = state
                    .open
                    .get_mut(&session_id)
                    .and_then(|o| o.prompts.iter_mut().find(|p| p.prompt_id == prompt_id))
            {
                p.answered = false;
            }
            composer::typed_answer_settled(state, &session_id, &prompt_id, result.as_ref().err());
        }
        Tag::Compose { session_id, op, .. } => slash::answered(state, &session_id, op, result, out),
    }
}

/// A session `session.create` made is opened from its snapshot (no second read) and shown.
///
/// `profile` is the one the create was asked under (the session lives there, whatever the window
/// looks at when the answer comes). `show`: the window still looks at the session `/new` was typed
/// in; one that moved on meanwhile is not taken back.
pub(crate) fn adopt_new_session(
    state: &mut State,
    session_id: &str,
    snapshot: &Value,
    profile: Option<String>,
    show: bool,
    out: &mut Vec<Command>,
) {
    let mut open = OpenSession { session_id: session_id.to_owned(), profile, ..OpenSession::default() };
    adopt_snapshot(&mut open, snapshot);
    open.version += 1;
    state.open.insert(session_id.to_owned(), open);
    if show {
        state.active_session = Some(session_id.to_owned());
    }
    let seq = snapshot.get("last_sequence").and_then(Value::as_u64);
    let epoch = snapshot.get("replay_epoch").and_then(Value::as_str).map(str::to_owned);
    composer::load_busy_mode(state, session_id, out);
    slash::ensure_catalog(state, session_id, out);
    out.push(Command::Watch { session_id: session_id.to_owned(), profile: None, cursor: seq.zip(epoch) });
    // The list shows it once it has a message; `sessions.changed` says when.
    sessions::refresh(state, out);
}

/// Take a snapshot (`session.resume`/`session.create`): its transcript when it carries messages
/// (keeping the live turn and this client's queued inputs), its info, revision, queue, prompts.
fn adopt_snapshot(open: &mut OpenSession, snapshot: &Value) {
    let running = snapshot.get("running").and_then(Value::as_bool);
    if let Some(messages) = snapshot.get("messages").and_then(Value::as_array) {
        let started = snapshot
            .get("pending")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|p| p.get("status").and_then(Value::as_str) == Some("started"))
            .and_then(|p| p.get("admission_id")?.as_str());
        open.transcript.adopt(messages, running == Some(true), started);
        open.stale = false;
        // A committed compression's report lands with the read that rebuilt the rows: a snapshot
        // without messages (a resume while a turn runs) leaves it for the next one.
        if let Some(report) = open.compress_report.take() {
            open.version += 1;
            open.transcript.notice("compress", Text::raw(report));
        }
    }
    if let Some(info) = snapshot.get("info") {
        merge(&mut open.info, info);
    }
    if let Some(pending) = snapshot.get("pending") {
        open.info.insert("pending".into(), pending.clone());
    }
    if let Some(revision) = snapshot.get("revision").and_then(Value::as_i64) {
        open.revision = open.revision.max(Some(revision));
    }
    if let Some(generation) = snapshot.get("execution_generation").and_then(Value::as_i64) {
        open.execution_generation = open.execution_generation.max(Some(generation));
    }
    if let Some(running) = running {
        open.running = running;
    }
    if let Some(todos) = snapshot.get("todo_state").and_then(|t| t.get("todos")) {
        open.todos = todos.clone();
    }
    if let Some(prompts) = snapshot.get("prompts").and_then(Value::as_array) {
        let previous = std::mem::take(&mut open.prompts);
        open.prompts = prompts
            .iter()
            .filter_map(|p| {
                let prompt_id = p.get("prompt_id")?.as_str()?.to_owned();
                // What this client already did with it stays.
                let answered = previous.iter().any(|q| q.prompt_id == prompt_id && q.answered);
                Some(Prompt {
                    prompt_id,
                    kind: p.get("kind").and_then(Value::as_str).unwrap_or("approval").to_owned(),
                    execution_generation: p.get("execution_generation").and_then(Value::as_i64),
                    payload: p.clone(),
                    answered,
                })
            })
            .collect();
    }
}

/// This client's queued input `input_id`.
fn queued_mut<'a>(state: &'a mut State, input_id: &str) -> Option<&'a mut UserEntry> {
    let session_id = state.inputs.get(input_id)?;
    let open = state.open.get_mut(session_id)?;
    open.version += 1;
    open.transcript.queued_mut(input_id)
}

/// What became of an input: on its queued row, or on its recovered entry.
fn set_sending(state: &mut State, input_id: &str, sending: Sending) {
    if let Some(r) = state.recovered.iter_mut().find(|r| r.input_id == input_id) {
        r.sending = Some(sending);
    } else if let Some(user) = queued_mut(state, input_id) {
        user.sending = Some(sending);
    }
}

/// Take a queued input out; `restore_draft`: never sent, so its text goes back to the draft
/// (when the draft is empty).
fn take_back(state: &mut State, input_id: &str, restore_draft: bool) {
    let Some(session_id) = state.inputs.remove(input_id) else { return };
    state.sent_params.remove(input_id);
    let attachments = state.sent_attachments.remove(input_id).unwrap_or_default();
    let Some(open) = state.open.get_mut(&session_id) else { return };
    open.version += 1;
    if let Some(user) = open.transcript.unqueue(input_id)
        && restore_draft
        && state.drafts.get(&session_id).is_none_or(|d| d.trim().is_empty())
    {
        state.drafts.insert(session_id.clone(), user.text);
        // The staged attachments come back with the words.
        state.composers.entry(session_id).or_default().attachments.extend(attachments);
    }
}

/// Nothing was journaled or sent: the text is the user's again. Into the draft when that is
/// empty; otherwise (the user typed something new) it stays queued as not sent, to send again or
/// drop, so neither text is lost.
fn not_sent(state: &mut State, input_id: &str, reason: String) {
    let Some(session_id) = state.inputs.get(input_id) else { return };
    if state.drafts.get(session_id).is_none_or(|d| d.trim().is_empty()) {
        take_back(state, input_id, true);
    } else {
        set_sending(state, input_id, Sending::NotSent(reason));
    }
}

fn submission(state: &mut State, event: SubmissionEvent) {
    match event {
        SubmissionEvent::Loaded { input_ids, unreadable } => {
            for input_id in input_ids {
                if !state.recovered.iter().any(|r| r.input_id == input_id) {
                    state.recovered.push(Recovered { input_id, sending: None });
                }
            }
            for key in unreadable {
                if !state.unreadable.contains(&key) {
                    state.unreadable.push(key);
                }
            }
        }
        SubmissionEvent::LoadFailed { .. } | SubmissionEvent::StoreFailed { .. } => {}
        SubmissionEvent::NotSent { input_id, reason } => not_sent(state, &input_id, reason),
        SubmissionEvent::Deferred { input_id, reason } => set_sending(state, &input_id, Sending::Deferred(reason)),
        SubmissionEvent::Admitted { input_id, admission_id, status, .. } => {
            state.recovered.retain(|r| r.input_id != input_id);
            if let Some(user) = queued_mut(state, &input_id) {
                user.admission_id = admission_id;
                user.sending = Some(Sending::Admitted { status });
            }
        }
        SubmissionEvent::Refused { input_id, reason } => set_sending(state, &input_id, Sending::Refused(reason)),
        SubmissionEvent::Uncertain { input_id, reason } => set_sending(state, &input_id, Sending::Uncertain(reason)),
        SubmissionEvent::Discarded { input_id } => {
            state.recovered.retain(|r| r.input_id != input_id);
            state.unreadable.retain(|k| k != &input_id);
            take_back(state, &input_id, false);
        }
    }
}

fn answer_prompt(
    state: &mut State,
    session_id: &str,
    prompt_id: &str,
    method: &'static str,
    answer: Value,
    out: &mut Vec<Command>,
) {
    let epoch = state.epoch;
    let Some(prompt) = state
        .open
        .get_mut(session_id)
        .and_then(|o| o.prompts.iter_mut().find(|p| p.prompt_id == prompt_id && !p.answered))
    else {
        return;
    };
    prompt.answered = true;
    let mut params = Map::new();
    params.insert("session_id".into(), json!(session_id));
    params.insert("prompt_id".into(), json!(prompt_id));
    merge(&mut params, &answer);
    if let Some(generation) = prompt.execution_generation {
        params.insert("execution_generation".into(), json!(generation));
    }
    let tag = Tag::AnswerPrompt { epoch, session_id: session_id.to_owned(), prompt_id: prompt_id.to_owned() };
    out.push(Command::Call { tag, method, params: Value::Object(params) });
}

#[cfg(test)]
mod tests;
