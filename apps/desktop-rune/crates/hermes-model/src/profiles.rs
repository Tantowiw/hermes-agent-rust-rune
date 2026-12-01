//! Profiles: the list, the switcher, create / rename / delete, and the editor of one profile.
//!
//! A profile is a Hermes home of its own (config, keys, skills, sessions); one gateway serves
//! several of them. The window looks at one at a time ([`State::profile`]): its session list, its
//! model catalog and its settings. Looking at another is not a new connection: nothing is dialed
//! again, the sessions already open keep their own profile and keep streaming, and the answers of
//! what was asked about the profile left are dropped by the generation counters (the lists are
//! reset, never replaced by an older generation).
//!
//! - **The list** is `profiles.list` (typed rows; the roster's session previews are not asked for).
//! - **Create, rename, delete** are REST (`POST /api/profiles`, `PATCH`/`DELETE
//!   /api/profiles/<name>`; the gateway client picks the `native-profile-create` /
//!   `native-profile-registry` ticket from the path). Each intent has its own slot, and an answer
//!   settles the dialog that asked (its serial) and no other: the user may have closed it and
//!   opened another meanwhile. Creation seeds bundled skills and runs a preflight, so its deadline
//!   is the server's own (`PROFILE_CREATE_TIMEOUT_MS`, 300 s).
//! - **The editor** reads `profiles.describe` and writes `profiles.configure` (the description and
//!   the model pin; a guarded model asks first, as the chat's menu does).
//!
//! The names follow `hermes_constants.PROFILE_ID_RE` (`^[a-z0-9][a-z0-9_-]{0,63}$`), checked before
//! anything is sent; whatever else the server refuses lands on the field or the dialog in its own
//! words.

use crate::rest::{self, RestFailure, RestSlot};
use crate::{Command, Failure, State, Tag};
use hermes_gateway::RestRequest;
use hermes_platform::HttpMethod;
use hermes_text::{Msg, Text, msg};
use hermes_wire::types::CanonicalProfileRow;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The profile every gateway has.
pub const DEFAULT_PROFILE: &str = "default";
/// The deadline of a creation (`PROFILE_CREATE_TIMEOUT_MS`).
pub const CREATE_TIMEOUT_MS: u64 = 300_000;
const NAME_MAX: usize = 64;
/// The prefix of the REST slots of this module's writes.
const OP_SLOT: &str = "profile-op:";
/// The slot of the launch profile's name.
const LAUNCH_SLOT: &str = "profile-launch";

/// What a profile dialog does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogKind {
    Create,
    Rename { from: String },
    Delete { name: String },
}

/// A create / rename / delete dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileDialog {
    /// Which opening this is: an answer settles the dialog that asked.
    pub serial: u64,
    pub kind: DialogKind,
    /// The request is in flight.
    pub working: bool,
    /// Why the request failed (the server's words, or ours).
    pub error: Option<Text>,
    /// A field name → what is wrong with it.
    pub field_errors: BTreeMap<&'static str, Msg>,
}

/// What a write of this module did, kept until its answer comes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    Create { name: String },
    Rename { from: String, to: String },
    Delete { name: String },
}

/// The profiles the gateway lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileList {
    pub rows: Vec<CanonicalProfileRow>,
    /// Rows that did not parse (left out; the app logs them).
    pub rejected: Vec<String>,
    pub loading: bool,
    /// Why the last read failed (the rows it had stay).
    pub error: Option<Text>,
    /// A read answered at least once: no rows before that means "not read".
    pub loaded: bool,
    pub(crate) generation: u64,
}

impl ProfileList {
    pub fn row(&self, name: &str) -> Option<&CanonicalProfileRow> {
        self.rows.iter().find(|r| r.name == name)
    }

    /// The names, the default first.
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.rows.iter().map(|r| r.name.as_str()).collect();
        names.sort_by_key(|n| (*n != DEFAULT_PROFILE, *n));
        names
    }
}

/// What `profiles.describe` told about one profile, for its editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Described {
    pub description: String,
    pub provider: String,
    pub model: String,
    pub skills: usize,
    pub toolsets: usize,
    pub mcp_servers: usize,
    /// The SOUL.md's length in characters (its text is the bot editor's business).
    pub soul_chars: usize,
}

/// A guarded model the gateway asked about before pinning it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinConfirm {
    pub provider: String,
    pub model: String,
    pub message: String,
}

/// The editor of one profile.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileDetail {
    /// Which opening this is: an answer belongs to the editor that asked.
    pub serial: u64,
    pub name: String,
    pub loading: bool,
    pub error: Option<Text>,
    pub described: Option<Described>,
    pub saving: bool,
    /// What the last save came to (shown once).
    pub saved: Option<Result<(), Text>>,
    pub confirm: Option<PinConfirm>,
    /// The pin the last save carried (a guarded one is resent with the user's consent).
    pin_sent: Option<(String, String)>,
    /// The description the last save carried (what the profile holds once it is applied).
    description_sent: Option<String>,
    /// The catalog the pin is picked from: the edited profile's own, not the one in view.
    pub catalog: crate::models::Catalog,
}

/// The profiles page and the switcher.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileCenter {
    pub list: ProfileList,
    pub dialog: Option<ProfileDialog>,
    /// A success or failure to show once (a delete that finished while its dialog was closed).
    pub banner: Option<(bool, Text)>,
    pub detail: Option<ProfileDetail>,
    /// The profile the gateway itself was launched as (`GET /api/profiles/active`, `current`):
    /// what an omitted `profile` means to it. `None` until it said (then `default` is assumed).
    pub launch: Option<String>,
    ops: BTreeMap<u64, Op>,
    next: u64,
}

impl ProfileCenter {
    fn serial(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// A write of this module is in flight.
    pub fn busy(&self) -> bool {
        !self.ops.is_empty()
    }
}

/// Whether `name` is a profile id the server accepts (`^[a-z0-9][a-z0-9_-]{0,63}$`).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= NAME_MAX
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// What the window looks at: the profile it was switched to, else the one the gateway was launched
/// as, else `default` (as Electron's `canonicalProfile` reads an omitted one).
pub fn viewing(state: &State) -> &str {
    state.profile.as_deref().or(state.profiles.launch.as_deref()).unwrap_or(DEFAULT_PROFILE)
}

/// Ask which profile the gateway was launched as.
pub(crate) fn ask_launch(state: &mut State, out: &mut Vec<Command>) {
    rest::ask(state, RestSlot::new(LAUNCH_SLOT), RestRequest::get("/api/profiles/active"), out);
}

/// Read the list of profiles.
pub(crate) fn refresh(state: &mut State, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let list = &mut state.profiles.list;
    list.generation += 1;
    list.loading = true;
    let tag = Tag::Profiles { epoch, generation: list.generation };
    out.push(Command::Call { tag, method: "profiles.list", params: json!({"include_sessions": false}) });
}

pub(crate) fn list_answered(state: &mut State, generation: u64, result: Result<Value, Failure>) {
    let list = &mut state.profiles.list;
    if generation != list.generation {
        return;
    }
    list.loading = false;
    match result {
        // A roster that is not a list is not an empty one.
        Ok(answer) if !answer.get("profiles").is_some_and(Value::is_array) => {
            list.error = Some(msg!("profiles.err.bad_answer").into());
        }
        Ok(answer) => {
            let read = hermes_wire::rows::<CanonicalProfileRow>(&answer, "/profiles");
            list.rejected = read.rejected.into_iter().map(|(i, _, why)| format!("row {i}: {why}")).collect();
            list.rows = read.rows;
            list.error = None;
            list.loaded = true;
        }
        Err(e) => list.error = Some(e.text()),
    }
}

/// Look at another profile. The connection is the same; what was read about the one left is
/// dropped, and the lists are read for the new one.
pub(crate) fn select(state: &mut State, name: String, out: &mut Vec<Command>) {
    if viewing(state) == name {
        return;
    }
    state.profile = Some(name.clone());
    state.sessions.reset();
    state.models.reset();
    crate::models::forget_slots(state);
    crate::models::reset_page(state, out);
    state.profiles.detail = None;
    // What is on screen belongs to the profile left.
    if state.active_session.as_ref().is_some_and(|id| state.open.get(id).is_some_and(|o| o.profile != state.profile)) {
        state.active_session = None;
    }
    crate::sessions::refresh(state, out);
}

/// Open a dialog (one at a time).
pub(crate) fn open_dialog(state: &mut State, kind: DialogKind) {
    let center = &mut state.profiles;
    // `default` is not renamed here (its label is presentation only) and never deleted.
    let refused = match &kind {
        DialogKind::Rename { from } => from == DEFAULT_PROFILE,
        DialogKind::Delete { name } => name == DEFAULT_PROFILE,
        DialogKind::Create => false,
    };
    if refused || center.dialog.as_ref().is_some_and(|d| d.working) {
        return;
    }
    center.banner = None;
    let serial = center.serial();
    center.dialog = Some(ProfileDialog { serial, kind, working: false, error: None, field_errors: BTreeMap::new() });
}

pub(crate) fn close_dialog(state: &mut State) {
    // A request already sent finishes either way; closing only stops showing it.
    state.profiles.dialog = None;
}

/// The dialog `serial` is submitted with what its fields hold.
pub(crate) fn submit(
    state: &mut State,
    serial: u64,
    name: &str,
    description: &str,
    clone_from: Option<String>,
    out: &mut Vec<Command>,
) {
    let epoch = state.epoch();
    let taken = |state: &State, name: &str| state.profiles.list.rows.iter().any(|r| r.name == name);
    let Some(dialog) = state.profiles.dialog.as_ref().filter(|d| d.serial == serial && !d.working) else { return };
    let kind = dialog.kind.clone();
    let name = name.trim();
    let (op, request) = match &kind {
        DialogKind::Delete { name } => {
            (Op::Delete { name: name.clone() }, RestRequest::new(HttpMethod::Delete, &format!("/api/profiles/{name}")))
        }
        DialogKind::Create | DialogKind::Rename { .. } => {
            // Renaming to the name it has is closing the dialog.
            if matches!(&kind, DialogKind::Rename { from } if from == name) {
                state.profiles.dialog = None;
                return;
            }
            let problem = if name.is_empty() {
                Some(msg!("profiles.err.name_required"))
            } else if !valid_name(name) {
                Some(msg!("profiles.err.name_invalid"))
            } else if taken(state, name) {
                Some(msg!("profiles.err.name_taken", name = name))
            } else {
                None
            };
            if let Some(problem) = problem {
                if let Some(dialog) = &mut state.profiles.dialog {
                    dialog.field_errors.insert("name", problem);
                }
                return;
            }
            match &kind {
                DialogKind::Rename { from } => (
                    Op::Rename { from: from.clone(), to: name.to_owned() },
                    RestRequest::new(HttpMethod::Patch, &format!("/api/profiles/{from}"))
                        .with_body(json!({"new_name": name})),
                ),
                _ => {
                    let mut body = Map::new();
                    body.insert("name".into(), json!(name));
                    if let Some(source) = clone_from.filter(|s| !s.is_empty()) {
                        body.insert("clone_from".into(), json!(source));
                    }
                    let description = description.trim();
                    if !description.is_empty() {
                        body.insert("description".into(), json!(description));
                    }
                    let mut request =
                        RestRequest::new(HttpMethod::Post, "/api/profiles").with_body(Value::Object(body));
                    request.timeout_ms = Some(CREATE_TIMEOUT_MS);
                    (Op::Create { name: name.to_owned() }, request)
                }
            }
        }
    };
    if let Some(dialog) = &mut state.profiles.dialog {
        dialog.working = true;
        dialog.error = None;
        dialog.field_errors.clear();
    }
    state.profiles.ops.insert(serial, op);
    let slot = RestSlot::new(format!("{OP_SLOT}{serial}"));
    rest::ask(state, slot, request, out);
    let _ = epoch;
}

/// The answer to one of this module's writes (called when the generic slot has applied it).
pub(crate) fn settled(state: &mut State, slot: &RestSlot, out: &mut Vec<Command>) {
    if slot.name() == LAUNCH_SLOT {
        let current = state
            .rest
            .slot(slot)
            .and_then(|s| s.value.as_ref())
            .and_then(|v| v.0.get("current")?.as_str().map(str::to_owned));
        // `custom` is what the gateway answers when it cannot name its own home.
        state.profiles.launch = current.filter(|c| !c.is_empty() && c != "custom");
        rest::forget(state, slot);
        return;
    }
    let Some(serial) = slot.name().strip_prefix(OP_SLOT).and_then(|n| n.parse::<u64>().ok()) else { return };
    let Some(op) = state.profiles.ops.remove(&serial) else { return };
    let failure = state.rest.slot(slot).and_then(|s| s.failure.clone());
    let answer = state.rest.slot(slot).and_then(|s| s.value.as_ref()).map(|v| v.0.clone());
    rest::forget(state, slot);
    if let Some(failure) = failure {
        let why = failure_text(&failure);
        match state.profiles.dialog.as_mut().filter(|d| d.serial == serial) {
            Some(dialog) => {
                dialog.working = false;
                dialog.error = Some(why);
            }
            // Its dialog is gone: the user still hears that it did not happen.
            None => state.profiles.banner = Some((false, why)),
        }
        return;
    }
    if state.profiles.dialog.as_ref().is_some_and(|d| d.serial == serial) {
        state.profiles.dialog = None;
    }
    let done: Msg = match &op {
        Op::Create { name } => msg!("profiles.done.created", name = name),
        Op::Rename { from, to } => msg!("profiles.done.renamed", from = from, to = to),
        // The folder is gone but the gateway has not finished with the profile's identity: the
        // command that finishes it is the user's to run (`settlement_pending`).
        Op::Delete { name } => match answer.as_ref().filter(|a| a["settlement_pending"] == true) {
            Some(pending) => {
                let command = pending["retry_command"].as_str().unwrap_or_default();
                msg!("profiles.done.deleted_pending", name = name, command = command)
            }
            None => msg!("profiles.done.deleted", name = name),
        },
    };
    state.profiles.banner = Some((true, done.into()));
    match op {
        Op::Create { .. } => {}
        Op::Rename { from, to } => {
            // What lives under the old name lives under the new one: its sessions' route too, and
            // the gateway's watch of them (it re-subscribes by the name it holds).
            let moved: Vec<String> = state
                .open
                .values_mut()
                .filter(|o| o.profile.as_deref() == Some(from.as_str()))
                .map(|open| {
                    open.profile = Some(to.clone());
                    open.session_id.clone()
                })
                .collect();
            for session_id in moved {
                out.push(Command::Watch { session_id, profile: None, cursor: None });
            }
            if state.profile.as_deref() == Some(from.as_str()) {
                state.profile = Some(to);
            }
        }
        Op::Delete { name } => {
            // Its sessions are gone with it: no longer open, no longer watched.
            let gone: Vec<String> = state
                .open
                .values()
                .filter(|o| o.profile.as_deref() == Some(name.as_str()))
                .map(|o| o.session_id.clone())
                .collect();
            for session_id in gone {
                crate::forget_session(state, &session_id);
                out.push(Command::Unwatch { session_id });
            }
            if state.profile.as_deref() == Some(name.as_str()) {
                select(state, DEFAULT_PROFILE.to_owned(), out);
                // Whatever page is on screen now reads its data for the profile it fell back to.
                crate::pages::load_open_page(state, out);
            }
        }
    }
    refresh(state, out);
}

/// What the user is told of a refused write.
fn failure_text(failure: &RestFailure) -> Text {
    if failure.is_unserved() {
        return msg!("profiles.err.unserved").into();
    }
    if failure.message.is_empty() { msg!("profiles.err.refused").into() } else { Text::raw(failure.message.clone()) }
}

pub(crate) fn dismiss_banner(state: &mut State) {
    state.profiles.banner = None;
}

// ---- the editor ------------------------------------------------------------------------------

/// Open the editor of `name` and read it.
pub(crate) fn open_detail(state: &mut State, name: String, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let serial = state.profiles.serial();
    state.profiles.detail = Some(ProfileDetail {
        serial,
        name: name.clone(),
        loading: true,
        error: None,
        described: None,
        saving: false,
        saved: None,
        confirm: None,
        pin_sent: None,
        description_sent: None,
        catalog: crate::models::Catalog::default(),
    });
    let tag = Tag::ProfileDescribe { epoch, serial };
    out.push(Command::Call { tag, method: "profiles.describe", params: json!({"name": name}) });
}

/// Read the catalog the editor's pin is picked from, for the profile edited.
pub(crate) fn load_pin_catalog(state: &mut State, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let Some(detail) = state.profiles.detail.as_mut() else { return };
    let catalog = &mut detail.catalog;
    catalog.generation += 1;
    catalog.loading = true;
    let tag = Tag::PinCatalog { epoch, serial: detail.serial, generation: catalog.generation };
    out.push(Command::Call { tag, method: "model.options", params: json!({"profile": detail.name}) });
}

pub(crate) fn pin_catalog_answered(state: &mut State, serial: u64, generation: u64, result: Result<Value, Failure>) {
    let Some(detail) = state.profiles.detail.as_mut().filter(|d| d.serial == serial) else { return };
    detail.catalog.apply(generation, result);
}

pub(crate) fn close_detail(state: &mut State) {
    state.profiles.detail = None;
}

pub(crate) fn describe_answered(state: &mut State, serial: u64, result: Result<Value, Failure>) {
    let Some(detail) = state.profiles.detail.as_mut().filter(|d| d.serial == serial) else { return };
    detail.loading = false;
    match result {
        Ok(answer) => {
            let count = |key: &str| answer.get(key).and_then(Value::as_array).map_or(0, Vec::len);
            let text = |pointer: &str| answer.pointer(pointer).and_then(Value::as_str).unwrap_or_default().to_owned();
            detail.described = Some(Described {
                description: text("/description"),
                provider: text("/model/provider"),
                model: text("/model/default"),
                skills: count("skills"),
                toolsets: count("toolsets"),
                mcp_servers: count("mcp_servers"),
                soul_chars: text("/soul").chars().count(),
            });
            detail.error = None;
        }
        Err(e) => detail.error = Some(e.text()),
    }
}

/// Save what the editor changed: the description when it differs from what the profile holds, and
/// the model pin when one was picked (sections are independent on the gateway, and writing one that
/// did not change would, for the description, turn off its automatic wording). `confirm`: the user
/// said yes to the guarded model the gateway asked about.
pub(crate) fn save_detail(
    state: &mut State,
    serial: u64,
    description: &str,
    pin: Option<(String, String)>,
    confirm: bool,
    out: &mut Vec<Command>,
) {
    let epoch = state.epoch();
    let Some(detail) = state.profiles.detail.as_mut().filter(|d| d.serial == serial && !d.saving) else { return };
    let description = description.trim();
    let changed = detail.described.as_ref().is_some_and(|d| d.description.trim() != description);
    // The pin that is the profile's already is not one to write.
    let pin = pin.filter(|(model, provider)| {
        detail.described.as_ref().is_none_or(|d| &d.model != model || &d.provider != provider)
    });
    detail.saved = None;
    detail.confirm = None;
    if !changed && pin.is_none() {
        detail.saved = Some(Ok(()));
        return;
    }
    detail.saving = true;
    detail.pin_sent.clone_from(&pin);
    detail.description_sent = changed.then(|| description.to_owned());
    let mut params = Map::new();
    params.insert("name".into(), json!(detail.name));
    if changed {
        params.insert("description".into(), json!(description));
    }
    if let Some((model, provider)) = pin {
        params.insert("model".into(), json!(model));
        params.insert("provider".into(), json!(provider));
        if confirm {
            params.insert("confirm_expensive_model".into(), json!(true));
        }
    }
    let tag = Tag::ProfileConfigure { epoch, serial };
    out.push(Command::Call { tag, method: "profiles.configure", params: Value::Object(params) });
}

pub(crate) fn configure_answered(
    state: &mut State,
    serial: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let Some(detail) = state.profiles.detail.as_mut().filter(|d| d.serial == serial) else { return };
    detail.saving = false;
    match result {
        Err(e) => {
            detail.saved = Some(Err(e.text()));
            detail.description_sent = None;
        }
        Ok(answer) if answer.get("confirm_required").and_then(Value::as_bool) == Some(true) => {
            // Nothing was written: the user decides, and a yes sends the same pick with consent.
            let message = answer.get("confirm_message").and_then(Value::as_str).unwrap_or_default().to_owned();
            let (model, provider) = detail.pin_sent.clone().unwrap_or_default();
            detail.confirm = Some(PinConfirm { provider, model, message });
        }
        Ok(answer) => {
            // Each section is applied on its own: say which one was not.
            let applied = answer.get("applied").and_then(Value::as_object);
            let failed = applied.is_some_and(|a| a.values().any(|v| v.as_bool() == Some(false)));
            if failed || answer.get("ok").and_then(Value::as_bool) == Some(false) {
                detail.saved = Some(Err(msg!("profiles.err.partly_saved").into()));
            } else {
                detail.saved = Some(Ok(()));
                // What the profile holds now is what was sent: the next save compares with it.
                if let Some(described) = &mut detail.described {
                    if let Some(description) = detail.description_sent.take() {
                        described.description = description;
                    }
                    if let Some((model, provider)) = detail.pin_sent.take() {
                        described.model = model;
                        described.provider = provider;
                    }
                }
                refresh(state, out);
            }
        }
    }
}

/// The user confirms the guarded pin: the same pick is sent again, with consent. The description
/// goes along (the gateway writes each section on its own, so the first write may have taken it).
pub(crate) fn confirm_pin(state: &mut State, serial: u64, description: &str, out: &mut Vec<Command>) {
    let Some(detail) = state.profiles.detail.as_mut().filter(|d| d.serial == serial) else { return };
    let (Some(_), Some(pin)) = (detail.confirm.take(), detail.pin_sent.clone()) else { return };
    save_detail(state, serial, description, Some(pin), true, out);
}

pub(crate) fn dismiss_confirm(state: &mut State) {
    if let Some(detail) = &mut state.profiles.detail {
        detail.confirm = None;
        detail.pin_sent = None;
    }
}

#[cfg(test)]
mod tests;
