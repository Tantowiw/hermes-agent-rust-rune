//! Managing saved gateway connections: the settings screen's forms as pure state. The public
//! registry the view edits is sanitized (no token or header value); a typed secret lives only in
//! the save event that carries it to the bridge, never in this state.
//!
//! - An editor has a serial: a store answer is applied to the editor that asked for it and to no
//!   other (the user may have closed it and opened another meanwhile); any other answer is a
//!   banner.
//! - A secret field is `Typed` only while it holds something: emptied again, it is back to what
//!   the store holds (kept, sealed or nothing).
//! - A stored header keeps its value only under its stored name: a renamed one needs its value
//!   typed again, since the store keeps values by name.
//! - The shared store is the authority on names, addresses and header names; its pure validation
//!   runs before a write, so its answer lands on the field it is about.

use crate::{Command, Event, Msg, State, Text};
use hermes_platform::Sensitive;
use hermes_store::StoreError;
use hermes_store::address::valid_header_name;
use hermes_store::registry::{LABEL_MAX, label_key};
use hermes_text::msg;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The built-in label the shared store gives the managed local entry.
pub const LOCAL_STORE_DEFAULT_LABEL: &str = hermes_store::registry::LOCAL_DEFAULT_LABEL;

/// A settings subpage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum SettingsPage {
    #[default]
    Connections,
    General,
    Appearance,
    Config,
    Environment,
    Models,
    Profiles,
    Capabilities,
    Vault,
    About,
}

/// Where the app is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    Chat,
    Settings(SettingsPage),
}

/// The kind of editor open: only SSH and remote entries are edited here (this device has nothing
/// to edit, a cloud entry is Electron's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorKind {
    Ssh,
    Remote,
}

/// What a secret field holds, never the secret itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecretState {
    #[default]
    Empty,
    /// A value is being typed in the view's secure field.
    Typed,
    /// The store's plaintext-readable secret stays as it is.
    Kept,
    /// Electron's `safeStorage` envelope stays sealed unless the user types a replacement.
    Sealed,
}

/// One additional header in the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderDraft {
    pub name: String,
    pub secret: SecretState,
    /// The stored header this row was opened from (`None`: a row the user added).
    pub stored: Option<String>,
}

impl HeaderDraft {
    /// What the row holds when nothing is typed: the stored value, only under its stored name.
    fn untyped(&self) -> SecretState {
        if self.stored.as_deref() == Some(self.name.trim()) { SecretState::Kept } else { SecretState::Empty }
    }
}

/// The connection form. Only public metadata is here; the secure fields are owned by the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionEditor {
    /// Which opening of an editor this is: a store answer names the one that asked.
    pub serial: u64,
    pub id: Option<String>,
    pub kind: EditorKind,
    pub label: String,
    pub host: String,
    pub user: String,
    pub port: String,
    pub key_path: String,
    pub remote_hermes_path: String,
    pub remote_profile: String,
    pub url: String,
    pub auth_mode: String,
    pub token: SecretState,
    /// What the store holds for the token (what an emptied field goes back to).
    pub token_stored: SecretState,
    pub headers: Vec<HeaderDraft>,
    /// A malformed field name → the message to show (catalog messages; no user content).
    pub errors: BTreeMap<String, Msg>,
}

impl ConnectionEditor {
    fn new(serial: u64, kind: EditorKind) -> ConnectionEditor {
        ConnectionEditor {
            serial,
            id: None,
            kind,
            label: String::new(),
            host: String::new(),
            user: String::new(),
            port: "22".into(),
            key_path: String::new(),
            remote_hermes_path: String::new(),
            remote_profile: String::new(),
            url: String::new(),
            auth_mode: "token".into(),
            token: SecretState::Empty,
            token_stored: SecretState::Empty,
            headers: Vec::new(),
            errors: BTreeMap::new(),
        }
    }
}

/// One operation the shared store is carrying out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreOp {
    /// A save asked by the editor `serial`, of entry `id` (`None`: a new one).
    Save {
        serial: u64,
        id: Option<String>,
    },
    Remove {
        id: String,
    },
    Primary,
    LaunchMode,
}

/// OAuth work in flight for one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OAuthWork {
    SignIn,
    SignOut,
    /// A sign-in the user asked to stop, until it says it stopped.
    Cancelling,
}

/// What the settings screen is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnectionCenter {
    pub editor: Option<ConnectionEditor>,
    pub confirm_remove: Option<String>,
    /// Store operations in flight by generation.
    pub pending: BTreeMap<u64, StoreOp>,
    /// Connection tests in flight by generation: generation → connection id.
    pub testing: BTreeMap<u64, String>,
    /// Latest connection test, by connection id: what it reached, or why it failed.
    pub tests: BTreeMap<String, Result<ConnectionTest, Text>>,
    /// OAuth work in flight by connection id.
    pub oauth: BTreeMap<String, OAuthWork>,
    /// Success or failure to show once; failures of fields land on the editor instead.
    pub banner: Option<(bool, Text)>,
    next: u64,
}

impl ConnectionCenter {
    fn generation(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// The open editor's save is in flight.
    pub fn saving(&self) -> bool {
        let Some(editor) = &self.editor else { return false };
        self.pending.values().any(|op| matches!(op, StoreOp::Save { serial, .. } if *serial == editor.serial))
    }

    pub fn testing_id(&self, id: &str) -> bool {
        self.testing.values().any(|testing| testing == id)
    }

    /// Forget what is known about `id`'s reachability: a test passed or in flight was of other
    /// settings.
    fn forget_tests(&mut self, id: &str) {
        self.tests.remove(id);
        self.testing.retain(|_, testing| testing != id);
    }
}

/// A successful connection probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionTest {
    /// `ssh`, `remote` or `local`.
    pub transport: String,
    /// What was reached (the tickets protocol of an SSH host), when known.
    pub detail: Option<Text>,
}

/// Typed secrets for one save. `Debug` never prints them, nor their length.
#[derive(Clone, Default, PartialEq)]
pub struct ConnectionSecrets {
    pub token: Option<Sensitive<String>>,
    /// `(header row, typed value)`; absent rows keep or clear as their editor state says.
    pub headers: Vec<(usize, Sensitive<String>)>,
}

impl std::fmt::Debug for ConnectionSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rows: Vec<usize> = self.headers.iter().map(|(row, _)| *row).collect();
        f.debug_struct("ConnectionSecrets").field("token", &self.token.is_some()).field("header_rows", &rows).finish()
    }
}

fn editor_from(entry: &Value, serial: u64, kind: EditorKind) -> ConnectionEditor {
    let s = |k: &str| entry.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let token = if entry.get("tokenSealed").and_then(Value::as_bool) == Some(true) {
        SecretState::Sealed
    } else if entry.get("tokenSet").and_then(Value::as_bool) == Some(true) {
        SecretState::Kept
    } else {
        SecretState::Empty
    };
    let headers = entry
        .get("headerNames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|name| HeaderDraft { name: name.to_owned(), secret: SecretState::Kept, stored: Some(name.to_owned()) })
        .collect();
    ConnectionEditor {
        id: entry.get("id").and_then(Value::as_str).map(str::to_owned),
        label: s("label"),
        host: s("host"),
        user: s("user"),
        port: entry.get("port").map_or_else(|| "22".into(), hermes_store::js::string),
        key_path: s("keyPath"),
        remote_hermes_path: s("remoteHermesPath"),
        remote_profile: s("remoteProfile"),
        url: s("url"),
        auth_mode: if s("authMode") == "oauth" { "oauth".into() } else { "token".into() },
        token,
        token_stored: token,
        headers,
        ..ConnectionEditor::new(serial, kind)
    }
}

/// The entry `id` in the sanitized registry.
pub fn registry_entry(registry: &Value, id: &str) -> Option<Value> {
    registry.get("connections")?.as_array()?.iter().find(|e| e.get("id").and_then(Value::as_str) == Some(id)).cloned()
}

/// The editor kind of a saved entry; `None` for one this app does not edit (this device, cloud).
pub fn editable_kind(entry: &Value) -> Option<EditorKind> {
    match entry.get("kind").and_then(Value::as_str) {
        Some("ssh") => Some(EditorKind::Ssh),
        Some("remote") => Some(EditorKind::Remote),
        _ => None,
    }
}

/// Open an editor for saved entry `id`, or for a new entry of `kind`. An entry that is not saved
/// (any more) or that this app does not edit opens nothing.
pub fn open_editor(state: &mut State, id: Option<String>, kind: EditorKind) {
    let serial = state.connection_center.generation();
    let editor = match id {
        Some(id) => {
            let Some(entry) = state.connections_registry.as_ref().and_then(|r| registry_entry(r, &id)) else { return };
            let Some(kind) = editable_kind(&entry) else { return };
            state.connection_center.tests.remove(&id);
            editor_from(&entry, serial, kind)
        }
        None => ConnectionEditor::new(serial, kind),
    };
    state.connection_center.editor = Some(editor);
    state.connection_center.banner = None;
}

fn validate(editor: &ConnectionEditor, registry: Option<&Value>, secrets: &ConnectionSecrets) -> BTreeMap<String, Msg> {
    let mut errors = BTreeMap::new();
    let label = editor.label.trim();
    if label.is_empty() {
        errors.insert("label".into(), msg!("conn.error.label_required"));
    } else if label.chars().count() > LABEL_MAX {
        errors.insert("label".into(), msg!("conn.error.label_too_long", max = LABEL_MAX));
    }
    match editor.kind {
        EditorKind::Ssh => {
            if editor.host.trim().is_empty() {
                errors.insert("host".into(), msg!("conn.error.host_required"));
            }
            if !editor.port.trim().is_empty() && editor.port.trim().parse::<u16>().ok().filter(|p| *p != 0).is_none() {
                errors.insert("port".into(), msg!("conn.error.port_invalid"));
            }
        }
        EditorKind::Remote => {
            if editor.url.trim().is_empty() {
                errors.insert("url".into(), msg!("conn.error.url_required"));
            }
            let token_missing = secrets.token.as_ref().is_none_or(|t| t.0.trim().is_empty());
            if editor.auth_mode != "oauth"
                && !matches!(editor.token, SecretState::Kept | SecretState::Sealed)
                && token_missing
            {
                errors.insert("token".into(), msg!("conn.error.token_required"));
            }
            header_errors(editor, secrets, &mut errors);
        }
    }
    if errors.is_empty()
        && let Some(registry) = registry
    {
        // The shared store is the authority on duplicate names and addresses. Its validation is
        // pure, so the same answer the write would give is available before touching the disk.
        if let Err(e) = hermes_store::connection::normalize_input(&payload_for(editor, secrets), registry) {
            let (field, message) = store_error(editor, registry, e);
            errors.insert(field.into(), message);
        }
    }
    errors
}

/// The typed value of header row `row`, when one is typed.
fn typed_header(secrets: &ConnectionSecrets, row: usize) -> Option<&str> {
    secrets.headers.iter().find(|(r, _)| *r == row).map(|(_, v)| v.0.trim()).filter(|v| !v.is_empty())
}

/// What is wrong with each header row (`header-<row>`). A row with neither a name nor a value is
/// left out, as Electron leaves it out.
fn header_errors(editor: &ConnectionEditor, secrets: &ConnectionSecrets, errors: &mut BTreeMap<String, Msg>) {
    let mut seen = BTreeSet::new();
    for (i, h) in editor.headers.iter().enumerate() {
        let name = h.name.trim();
        let typed = h.secret == SecretState::Typed && typed_header(secrets, i).is_some();
        let error = if name.is_empty() {
            typed.then(|| msg!("conn.error.header_name"))
        } else if !valid_header_name(name) {
            Some(msg!("conn.error.header_invalid", name = name))
        } else if !seen.insert(name.to_ascii_lowercase()) {
            Some(msg!("conn.error.header_duplicate"))
        } else if typed || h.untyped() == SecretState::Kept {
            None
        } else if h.stored.is_some() {
            Some(msg!("conn.error.header_retype"))
        } else {
            Some(msg!("conn.error.header_value"))
        };
        if let Some(error) = error {
            errors.insert(format!("header-{i}"), error);
        }
    }
}

/// Which field a store refusal is about, and how to say it.
fn store_error(editor: &ConnectionEditor, registry: &Value, e: StoreError) -> (&'static str, Msg) {
    let address = if editor.kind == EditorKind::Remote { "url" } else { "host" };
    match e {
        StoreError::Duplicate { label, .. } => {
            let name_taken = registry
                .get("connections")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|c| c.get("id").and_then(Value::as_str) != editor.id.as_deref())
                .any(|c| {
                    label_key(c.get("label").and_then(Value::as_str).unwrap_or_default()) == label_key(&editor.label)
                });
            if name_taken {
                ("label", msg!("conn.error.duplicate_label", label = label))
            } else {
                (address, msg!("conn.error.duplicate_address", label = label))
            }
        }
        other => (address, msg!("conn.store_refused", error = other.to_string())),
    }
}

/// The save payload. Every field the form shows is sent, empty ones too: the store keeps a field
/// an edit leaves out, so leaving out a field the user cleared would keep its old value.
pub fn payload_for(editor: &ConnectionEditor, secrets: &ConnectionSecrets) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(id) = &editor.id {
        out.insert("id".into(), json!(id));
    }
    out.insert("label".into(), json!(editor.label.trim()));
    match editor.kind {
        EditorKind::Ssh => {
            out.insert("kind".into(), json!("ssh"));
            out.insert("host".into(), json!(editor.host.trim()));
            out.insert("user".into(), json!(editor.user.trim()));
            out.insert("keyPath".into(), json!(editor.key_path.trim()));
            out.insert("remoteHermesPath".into(), json!(editor.remote_hermes_path.trim()));
            out.insert("remoteProfile".into(), json!(editor.remote_profile.trim()));
            if let Ok(port) = editor.port.trim().parse::<u16>() {
                out.insert("port".into(), json!(port));
            }
        }
        EditorKind::Remote => {
            out.insert("kind".into(), json!("remote"));
            out.insert("url".into(), json!(editor.url.trim()));
            out.insert("authMode".into(), json!(editor.auth_mode));
            if editor.auth_mode == "token"
                && editor.token == SecretState::Typed
                && let Some(token) = &secrets.token
            {
                out.insert("token".into(), json!(token.0));
            }
            // The whole set: a typed value replaces, `null` keeps the stored value of that name,
            // a stored name left out is cleared.
            let mut headers = Map::new();
            for (i, h) in editor.headers.iter().enumerate() {
                let name = h.name.trim();
                if name.is_empty() {
                    continue;
                }
                let value = match typed_header(secrets, i) {
                    Some(value) if h.secret == SecretState::Typed => json!(value),
                    _ => Value::Null,
                };
                headers.insert(name.to_owned(), value);
            }
            out.insert("headers".into(), Value::Object(headers));
        }
    }
    out
}

/// Apply a connection-center event. Commands returned in `out`.
pub fn step(state: &mut State, event: Event, out: &mut Vec<Command>) {
    let center = &mut state.connection_center;
    match event {
        Event::ConnectionRegistryLoaded { registry } => state.connections_registry = Some(registry),
        Event::Navigate { route } => {
            state.route = route;
            center.banner = None;
            if !matches!(route, Route::Settings(SettingsPage::Connections)) {
                center.editor = None;
                center.confirm_remove = None;
            }
        }
        Event::OpenConnectionEditor { id, kind } => open_editor(state, id, kind),
        Event::CloseConnectionEditor => center.editor = None,
        Event::ConnectionField { field, value } => {
            if let Some(editor) = &mut center.editor {
                match field.as_str() {
                    "label" => editor.label = value,
                    "host" => editor.host = value,
                    "user" => editor.user = value,
                    "port" => editor.port = value,
                    "keyPath" => editor.key_path = value,
                    "remoteHermesPath" => editor.remote_hermes_path = value,
                    "remoteProfile" => editor.remote_profile = value,
                    "url" => editor.url = value,
                    "authMode" => editor.auth_mode = value,
                    _ => {}
                }
                editor.errors.remove(&field);
            }
        }
        Event::ConnectionSecretTouched { field, header, empty } => {
            if let Some(editor) = &mut center.editor {
                if field == "token" {
                    editor.token = if empty { editor.token_stored } else { SecretState::Typed };
                    editor.errors.remove("token");
                }
                if let Some(row) = header
                    && let Some(h) = editor.headers.get_mut(row)
                {
                    h.secret = if empty { h.untyped() } else { SecretState::Typed };
                    editor.errors.remove(&format!("header-{row}"));
                }
            }
        }
        Event::ConnectionHeaderAdd => {
            if let Some(editor) = &mut center.editor {
                editor.headers.push(HeaderDraft { name: String::new(), secret: SecretState::Empty, stored: None });
            }
        }
        Event::ConnectionHeaderName { index, name } => {
            if let Some(editor) = &mut center.editor
                && let Some(h) = editor.headers.get_mut(index)
            {
                h.name = name;
                if h.secret != SecretState::Typed {
                    h.secret = h.untyped();
                }
                editor.errors.remove(&format!("header-{index}"));
            }
        }
        Event::ConnectionHeaderRemove { index } => {
            if let Some(editor) = &mut center.editor
                && index < editor.headers.len()
            {
                editor.headers.remove(index);
                // Errors are by row: the rows below moved up.
                editor.errors.retain(|key, _| !key.starts_with("header-"));
            }
        }
        Event::SaveConnection { secrets } => {
            // One save per editor at a time: a second press while it is written asks nothing.
            if center.saving() {
                return;
            }
            let Some(editor) = center.editor.clone() else { return };
            let errors = validate(&editor, state.connections_registry.as_ref(), &secrets);
            let center = &mut state.connection_center;
            if !errors.is_empty() {
                if let Some(e) = &mut center.editor {
                    e.errors = errors;
                }
                return;
            }
            let payload = payload_for(&editor, &secrets);
            let generation = center.generation();
            center.pending.insert(generation, StoreOp::Save { serial: editor.serial, id: editor.id.clone() });
            center.banner = None;
            out.push(Command::SaveConnection { generation, payload });
        }
        Event::AskRemoveConnection { id } => center.confirm_remove = Some(id),
        Event::CancelRemoveConnection => center.confirm_remove = None,
        Event::RemoveConnection { id } => {
            let generation = center.generation();
            center.pending.insert(generation, StoreOp::Remove { id: id.clone() });
            center.confirm_remove = None;
            out.push(Command::RemoveConnection { generation, id });
        }
        Event::SetPrimaryConnection { id } => {
            let generation = center.generation();
            center.pending.insert(generation, StoreOp::Primary);
            out.push(Command::SetPrimaryConnection { generation, id });
        }
        Event::SetLaunchMode { mode } => {
            let generation = center.generation();
            center.pending.insert(generation, StoreOp::LaunchMode);
            out.push(Command::SetLaunchMode { generation, mode });
        }
        Event::TestConnection { id } => {
            if !center.testing_id(&id) {
                let generation = center.generation();
                center.testing.insert(generation, id.clone());
                out.push(Command::TestConnection { generation, id });
            }
        }
        Event::OAuthSignIn { id } => {
            if !center.oauth.contains_key(&id) {
                center.oauth.insert(id.clone(), OAuthWork::SignIn);
                center.banner = None;
                out.push(Command::OAuthSignIn { id });
            }
        }
        Event::OAuthSignOut { id } => {
            if !center.oauth.contains_key(&id) {
                center.oauth.insert(id.clone(), OAuthWork::SignOut);
                center.banner = None;
                out.push(Command::OAuthSignOut { id });
            }
        }
        Event::OAuthCancel { id } => {
            if let Some(work @ OAuthWork::SignIn) = center.oauth.get_mut(&id) {
                *work = OAuthWork::Cancelling;
                out.push(Command::OAuthCancel { id });
            }
        }
        Event::ConnectionStoreAnswered { generation, result } => {
            let Some(op) = center.pending.remove(&generation) else { return };
            let banner = match (op, result) {
                (StoreOp::Save { serial, id }, result) => {
                    let ours = center.editor.as_ref().is_some_and(|e| e.serial == serial);
                    match result {
                        Ok(()) => {
                            if let Some(id) = &id {
                                center.forget_tests(id);
                            }
                            if ours {
                                center.editor = None;
                            }
                            Some((true, msg!("conn.saved").into()))
                        }
                        Err(e) => {
                            let message = msg!("conn.error.save_failed", error = e.text());
                            match center.editor.as_mut().filter(|_| ours) {
                                Some(editor) => {
                                    editor.errors.insert("form".into(), message);
                                    None
                                }
                                None => Some((false, message.into())),
                            }
                        }
                    }
                }
                (StoreOp::Remove { id }, Ok(())) => {
                    center.forget_tests(&id);
                    Some((true, msg!("conn.removed").into()))
                }
                (StoreOp::Primary, Ok(())) => Some((true, msg!("conn.primary_set").into())),
                (StoreOp::LaunchMode, Ok(())) => Some((true, msg!("conn.launch_mode_set").into())),
                (_, Err(e)) => Some((false, e.text())),
            };
            if banner.is_some() {
                center.banner = banner;
            }
        }
        Event::ConnectionTested { generation, id, result } => {
            if center.testing.remove(&generation).is_some() {
                center.tests.insert(id, result.map_err(|e| e.text()));
            }
        }
        Event::OAuthProgress { id, action, result } => {
            center.oauth.remove(&id);
            center.banner = Some(match result {
                Ok(()) if action == "sign-in" => (true, msg!("conn.oauth_signed_in").into()),
                Ok(()) => (true, msg!("conn.oauth_signed_out").into()),
                Err(e) => (false, e.text()),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
