//! The Bots tab's roster: the active connection's profiles, with the registry's other
//! connections kept as passive last-known rows.
//!
//! A Bot is a Hermes profile. The roster never dials a connection of its own: every `profiles.*`
//! call is a normal gateway call on the connection the user already selected, tagged with its
//! epoch and a serial. Rows of the other saved connections are passive truth from earlier reads:
//! they stay visible when their transport is unavailable, and a connection removed from the
//! registry drops its rows, calls, writes and unread watermarks.
//!
//! The merge follows Electron's `buildAgentRoster`: names are trimmed before dedupe, rows of one
//! backend (`install_id`) collapse to the active, else primary, else kind, else earliest
//! connection, the collapsed row keeps the position where that backend was first enumerated, and
//! duplicate-name handles are counted only after that collapse. A profile is always named as the
//! gateway listed it (a registry `remoteProfile` never renames it). The user-facing activity
//! ordering is applied separately in [`merge`].
//!
//! Modules: `merge` (the rows), `transport` (polls, transport status, dial changes, unread),
//! `write` (metadata compare-and-swap chains), `sections` (the section list, its preference,
//! adoption from the backend, delete with Undo).
//!
//! Metadata writes are read-modify-write compare-and-swap over the `hermes-bots` namespace. One
//! row has one write chain at a time; a newer intent merges into a pending read or queues behind a
//! configure, conflicts re-read and rebase at most [`CAS_ATTEMPTS`] times, and a refusal without a
//! `hermes-bots` conflict is not retried.

use crate::{Command, Failure, State, Tag, Text};
use hermes_text::msg;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

mod merge;
mod sections;
mod transport;
mod write;

use merge::*;
pub use merge::{label_slug, matches_filter, matches_search, merge, merge_with, sort_rows};
use sections::*;
pub use sections::{PendingDelete, effective_sections, prefs_unreadable, row_section, sections_loaded};
use transport::*;
pub use transport::{connections_changed, dialled, passive_dial_edited, transport_status};
pub use write::WriteInFlight;
use write::*;

pub const META_NS: &str = "hermes-bots";
pub const ACTIVE_WINDOW_S: f64 = 90.0;
pub const WORKER_WINDOW_S: f64 = 150.0;
pub const RECENT_WINDOW_S: f64 = 7.0 * 86_400.0;
pub const POLL_MS: u64 = 5_000;
pub const CAS_ATTEMPTS: u32 = 3;
pub const SECTIONS_PREF: &str = "hermes.desktop.rune.bot_sections.v1";
pub const UNDO_MS: u64 = 8_000;
/// Roster timers live in their own high-bit namespace. Slash timers use bit 62 and small serials;
/// this bit cannot collide with them (bit 63 is never set by the slash catalog).
pub const TIMER: u64 = 1 << 63;
/// The model's own cap for a roster RPC; the bridge's gateway timeout is much longer.
pub const CALL_TIMEOUT_MS: u64 = 15_000;
const RETRY_MS: [u64; 4] = [5_000, 10_000, 20_000, 40_000];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTab {
    #[default]
    Sessions,
    Bots,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RosterFilter {
    #[default]
    All,
    Active,
    Recent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BotMeta {
    pub hidden: bool,
    pub pinned: bool,
    pub section_id: Option<String>,
    pub section_name: Option<String>,
    pub title: Option<String>,
    pub created: Option<f64>,
}

impl BotMeta {
    pub fn of(ui_meta: Option<&Value>) -> BotMeta {
        let object = ui_meta.and_then(|m| m.get(META_NS)).and_then(Value::as_object);
        let Some(object) = object else { return BotMeta::default() };
        BotMeta {
            hidden: object.get("hidden").and_then(Value::as_bool).unwrap_or(false),
            pinned: object.get("pinned").and_then(Value::as_bool).unwrap_or(false),
            section_id: object.get("sectionId").and_then(Value::as_str).map(str::to_owned),
            section_name: object.get("sectionName").and_then(Value::as_str).map(str::to_owned),
            title: object.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_owned),
            created: object.get("created").and_then(Value::as_f64),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnMeta {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub primary: bool,
    /// The transport the window routes through now; every other source is passive.
    pub active: bool,
}

/// How this connection can be used by the roster right now. `Passive` and `Idle` are different
/// facts: one is not the selected transport, the other is selected but has not come up yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    /// Saved in the registry but not the active transport; the roster never dials it.
    #[default]
    Passive,
    /// The active transport has not started yet.
    Idle,
    /// The active gateway is ready.
    Ready,
    /// The active gateway is temporarily not ready (discovering, connecting, reconnecting).
    Down,
    SignInRequired,
    Failed,
}

/// One connection's slice of the roster.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    /// Rows of the last good read, kept across outages (never resurrected once the connection
    /// is removed).
    pub rows: Vec<hermes_wire::types::CanonicalProfileRow>,
    pub install_id: Option<String>,
    pub ever_ready: bool,
    /// Rows are fresh enough to paint as reachable. A failed RPC can clear this while the
    /// underlying gateway remains `Ready`; retry eligibility uses `availability`, not this flag.
    pub up: bool,
    pub availability: Availability,
    pub error: Option<Text>,
    /// Rows the wire type rejected, by profile name or position, so a malformed bot does not
    /// silently disappear.
    pub rejected: BTreeMap<String, String>,
    /// `profiles.list` itself is not served by this gateway process.
    pub unsupported: bool,
    poll: PollState,
    failures: u32,
    write_floor: u64,
}

pub type RowKey = (String, String);

/// Explicit feedback for a roster open that cannot launch a chat in this build.
#[derive(Clone, Debug, PartialEq)]
pub enum OpenFeedback {
    /// The row belongs to a passive source: cached/registry facts only, never a live dial.
    Passive(RowKey),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PollState {
    #[default]
    Idle,
    InFlight {
        serial: u64,
    },
    RetryAt {
        token: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Pending {
    Poll,
    WriteRead { key: RowKey, attempt: u32, generation: u64 },
    Write { key: RowKey, attempt: u32, generation: u64 },
}

#[derive(Clone, Debug, PartialEq)]
enum TimerKind {
    PollClock,
    Call { serial: u64 },
    Retry { connection: String },
    Undo { section: String, token: u64 },
}

/// The roster center.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roster {
    pub tab: SidebarTab,
    pub search: String,
    pub filter: RosterFilter,
    pub show_hidden: bool,
    pub sections: Vec<Section>,
    pub pending_deletes: BTreeMap<String, PendingDelete>,
    pub sources: BTreeMap<String, Source>,
    serial: u64,
    pending: BTreeMap<u64, (String, Pending)>,
    pub writes: BTreeMap<RowKey, WriteInFlight>,
    tick_token: Option<u64>,
    timers: BTreeMap<u64, TimerKind>,
    pub write_error: Option<(RowKey, Text)>,
    pub pref_error: Option<(String, Text)>,
    pref_serials: BTreeMap<String, u64>,
    /// The startup read of the preferences failed and none has succeeded since: what is stored is
    /// unknown, so a section edit is kept in memory and not written (`save_held`).
    prefs_unread: bool,
    save_held: bool,
    section_tombstones: BTreeSet<String>,
    /// Sections renamed here whose members' backend rows have not all confirmed the new name yet
    /// (saved with the sections, so a restart keeps them).
    unconfirmed_renames: BTreeMap<String, String>,
    /// Sections deleted on a connection before it listed its bots: `(connection, section)`.
    owed_clears: BTreeSet<(String, String)>,
    /// Pins re-stamped on a connection this session: `(connection, section)`.
    restamped: BTreeSet<(String, String)>,
    seen: BTreeMap<RowKey, f64>,
    unread: BTreeMap<RowKey, bool>,
    /// Per source: the newest message activity its last snapshot showed (absent: not seeded).
    watermarks: BTreeMap<String, f64>,
    metas: BTreeMap<String, ConnMeta>,
    pub open_feedback: Option<OpenFeedback>,
}

/// The event channel of this module (`Event::Roster`).
#[derive(Clone)]
pub enum RosterEvent {
    Tab(SidebarTab),
    Search(String),
    Filter(RosterFilter),
    ToggleHidden,
    Open {
        connection: String,
        profile: String,
    },
    Hide {
        connection: String,
        profile: String,
        hidden: bool,
    },
    MoveToSection {
        connection: String,
        profile: String,
        section: Option<String>,
    },
    CreateSection {
        id: String,
        name: String,
    },
    RenameSection {
        id: String,
        name: String,
    },
    MoveSection {
        id: String,
        delta: i64,
    },
    DeleteSection {
        id: String,
    },
    UndoSectionDelete {
        id: String,
    },
    /// A ui-preferences write finished. Only the newest serial of its key settles state.
    PrefSaved {
        key: String,
        serial: u64,
        result: Result<(), Text>,
    },
}

impl fmt::Debug for RosterEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RosterEvent::Tab(tab) => f.debug_tuple("Tab").field(tab).finish(),
            RosterEvent::Search(text) => {
                f.debug_tuple("Search").field(&format_args!("<{} chars>", text.len())).finish()
            }
            RosterEvent::Filter(filter) => f.debug_tuple("Filter").field(filter).finish(),
            RosterEvent::ToggleHidden => f.write_str("ToggleHidden"),
            RosterEvent::Open { connection, profile } => {
                f.debug_struct("Open").field("connection", connection).field("profile", profile).finish()
            }
            RosterEvent::Hide { connection, profile, hidden } => f
                .debug_struct("Hide")
                .field("connection", connection)
                .field("profile", profile)
                .field("hidden", hidden)
                .finish(),
            RosterEvent::MoveToSection { connection, profile, section } => f
                .debug_struct("MoveToSection")
                .field("connection", connection)
                .field("profile", profile)
                .field("section", section)
                .finish(),
            RosterEvent::CreateSection { id, name } => f
                .debug_struct("CreateSection")
                .field("id", id)
                .field("name", &format_args!("<{} chars>", name.len()))
                .finish(),
            RosterEvent::RenameSection { id, name } => f
                .debug_struct("RenameSection")
                .field("id", id)
                .field("name", &format_args!("<{} chars>", name.len()))
                .finish(),
            RosterEvent::MoveSection { id, delta } => {
                f.debug_struct("MoveSection").field("id", id).field("delta", delta).finish()
            }
            RosterEvent::DeleteSection { id } => f.debug_struct("DeleteSection").field("id", id).finish(),
            RosterEvent::UndoSectionDelete { id } => f.debug_tuple("UndoSectionDelete").field(id).finish(),
            RosterEvent::PrefSaved { key, serial, result } => f
                .debug_struct("PrefSaved")
                .field("key", key)
                .field("serial", serial)
                .field("ok", &result.is_ok())
                .finish(),
        }
    }
}

/// One merged row, as the view shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub connection: String,
    /// The trimmed name rows are grouped, keyed and shown by.
    pub profile: String,
    /// The name exactly as the gateway listed it: what a write or a profile switch sends.
    pub target_profile: String,
    pub connection_label: String,
    pub connection_kind: String,
    pub handle: String,
    pub display_name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub meta: BotMeta,
    pub canonical: Option<hermes_wire::types::ProfileCanonicalSession>,
    pub last: Option<hermes_wire::types::ProfileCanonicalSession>,
    pub worker: Option<hermes_wire::types::ProfileWorkerSession>,
    pub has_avatar: bool,
    pub is_default: bool,
    pub unreachable: bool,
    pub writing: bool,
    pub unread: bool,
}

impl Row {
    pub fn name(&self) -> &str {
        self.title
            .as_deref()
            .or(self.display_name.as_deref())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(self.profile.as_str())
    }

    pub fn preview_session(&self) -> Option<&hermes_wire::types::ProfileCanonicalSession> {
        self.canonical.as_ref().or(self.last.as_ref())
    }

    /// Display/activity-filter time: message activity, worker heartbeat and creation floor.
    pub fn activity(&self) -> f64 {
        let worker = self.worker.as_ref().and_then(|s| s.last_active).unwrap_or(0.0);
        let created = self.meta.created.unwrap_or(0.0) / 1_000.0;
        self.message_activity().max(worker).max(created)
    }

    /// Unread means a message session moved; worker heartbeats and creation time are not mail.
    pub fn message_activity(&self) -> f64 {
        let canon = self.canonical.as_ref().and_then(|s| s.last_active).unwrap_or(0.0);
        let last = self.last.as_ref().and_then(|s| s.last_active).unwrap_or(0.0);
        canon.max(last)
    }

    pub fn working(&self, now_s: f64) -> bool {
        self.worker.as_ref().and_then(|w| w.last_active).is_some_and(|t| now_s - t < WORKER_WINDOW_S)
    }

    pub fn active_now(&self, now_s: f64) -> bool {
        self.working(now_s) || (self.activity() > 0.0 && now_s - self.activity() < ACTIVE_WINDOW_S)
    }
}

/// The normalized connection identity used by the roster (`None` and `local` are this device).
pub fn active_connection_id(state: &State) -> String {
    state.active_connection.clone().filter(|id| id != "local").unwrap_or_else(|| "local".into())
}

/// The connections the roster enumerates. An empty registry still means this device.
pub fn conn_metas(state: &State) -> Vec<ConnMeta> {
    let primary =
        state.connections_registry.as_ref().and_then(|r| r.get("primary")).and_then(Value::as_str).map(str::to_owned);
    let active = active_connection_id(state);
    let mut out: Vec<ConnMeta> = state
        .connections
        .iter()
        .map(|c| ConnMeta {
            id: c.id.clone(),
            kind: c.kind.clone(),
            label: c.label.english(),
            primary: primary.as_deref() == Some(c.id.as_str()),
            active: c.id == active,
        })
        .collect();
    if out.is_empty() {
        out.push(ConnMeta {
            id: "local".into(),
            kind: "local".into(),
            label: "This device".into(),
            primary: primary.as_deref().is_none() || primary.as_deref() == Some("local"),
            active: active == "local",
        });
    }
    // The selected transport may lose its registry row while still connected; keep its last known
    // identity rather than fabricating a local one. Every other removed entry clears below.
    if state.connected
        && !out.iter().any(|m| m.id == active)
        && let Some(meta) = state.roster.metas.get(&active)
    {
        out.push(meta.clone());
    }
    out
}

fn key(connection: &str, profile: &str) -> RowKey {
    (connection.to_owned(), profile.to_owned())
}

fn next_serial(roster: &mut Roster) -> u64 {
    roster.serial += 1;
    roster.serial
}

fn arm_timer(roster: &mut Roster, millis: u64, kind: TimerKind, out: &mut Vec<Command>) -> u64 {
    let token = next_serial(roster);
    roster.timers.insert(token, kind);
    out.push(Command::After { epoch: 0, id: TIMER | token, millis });
    token
}

fn ensure_tick(state: &mut State, out: &mut Vec<Command>) {
    if state.roster.tick_token.is_none() {
        let token = arm_timer(&mut state.roster, POLL_MS, TimerKind::PollClock, out);
        state.roster.tick_token = Some(token);
    }
}

/// Handle the tagged roster answer routed through `Event::Answered`.
pub fn answered(
    state: &mut State,
    connection: &str,
    serial: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    // A wrong-connection answer is evidence of misaddressing, never the fate of the pending entry.
    let Some((expected, pending)) = state.roster.pending.get(&serial).cloned() else { return };
    if expected != connection {
        return;
    }
    state.roster.pending.remove(&serial);
    state.roster.timers.remove(&serial);
    finish_answer(state, connection, serial, pending, result, out);
}

fn finish_answer(
    state: &mut State,
    connection: &str,
    serial: u64,
    pending: Pending,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    finish_answer_inner(state, connection, serial, pending, result, out);
    prune_settled_deletes(&mut state.roster);
}

fn finish_answer_inner(
    state: &mut State,
    connection: &str,
    serial: u64,
    pending: Pending,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    match pending {
        Pending::Poll => finish_poll(state, connection, serial, result, out),
        Pending::WriteRead { key, attempt, generation } => {
            finish_write_read(state, connection, &key, attempt, generation, result, out)
        }
        Pending::Write { key, attempt, generation } => {
            finish_configure(state, connection, &key, attempt, generation, result, out)
        }
    }
}

/// A unique roster timer fired. `epoch` is deliberately not connection identity: these are
/// model-local clocks (`epoch 0`), and token identity decides whether the timer still means anything.
pub fn elapsed(state: &mut State, id: u64, out: &mut Vec<Command>) {
    if id & TIMER == 0 {
        return;
    }
    let token = id & !TIMER;
    let Some(kind) = state.roster.timers.remove(&token) else { return };
    match kind {
        TimerKind::PollClock => {
            if state.roster.tick_token == Some(token) {
                state.roster.tick_token = None;
            }
            let active = active_connection_id(state);
            poll(state, &active, out);
            ensure_tick(state, out);
        }
        TimerKind::Call { serial } => timeout_call(state, serial, out),
        TimerKind::Retry { connection } => {
            if let Some(source) = state.roster.sources.get_mut(&connection)
                && matches!(source.poll, PollState::RetryAt { token: due } if due == token)
            {
                source.poll = PollState::Idle;
            }
            poll(state, &connection, out);
        }
        TimerKind::Undo { section, token } => {
            if state.roster.pending_deletes.get(&section).is_some_and(|d| d.expiry_token == token) {
                expire_delete(state, &section, out);
            }
        }
    }
}

/// This module's events: dispatch first, then one handler per concern.
pub fn step(state: &mut State, event: RosterEvent, out: &mut Vec<Command>) {
    match &event {
        RosterEvent::CreateSection { .. }
        | RosterEvent::RenameSection { .. }
        | RosterEvent::MoveSection { .. }
        | RosterEvent::DeleteSection { .. }
        | RosterEvent::UndoSectionDelete { .. } => section_step(state, event, out),
        RosterEvent::PrefSaved { .. } => pref_saved(state, event),
        _ => simple_step(state, event, out),
    }
}

fn simple_step(state: &mut State, event: RosterEvent, out: &mut Vec<Command>) {
    match event {
        RosterEvent::Tab(tab) => {
            state.roster.tab = tab;
            ensure_tick(state, out);
        }
        RosterEvent::Search(text) => state.roster.search = text,
        RosterEvent::Filter(filter) => state.roster.filter = filter,
        RosterEvent::ToggleHidden => state.roster.show_hidden = !state.roster.show_hidden,
        RosterEvent::Open { connection, profile } => {
            if connection != active_connection_id(state) {
                state.roster.open_feedback = Some(OpenFeedback::Passive(key(&connection, &profile)));
                return;
            }
            let rows = merge_with(&state.roster, &conn_metas(state));
            let Some(row) = rows.iter().find(|r| r.connection == connection && r.profile == profile) else {
                return;
            };
            // The badge clears only when the click really opens a canonical chat on a usable
            // transport; a passive or stale row keeps its unread mark.
            let usable = state.roster.sources.get(&connection).is_some_and(|s| s.availability == Availability::Ready);
            if !usable || row.canonical.is_none() {
                return;
            }
            state.roster.unread.insert(key(&row.connection, &row.profile), false);
            state.roster.open_feedback = None;
            open(state, &connection, &profile, out);
        }
        RosterEvent::Hide { connection, profile, hidden } => {
            write_intent(state, &connection, &profile, MetaEdit::Hidden(hidden), out);
        }
        RosterEvent::MoveToSection { connection, profile, section } => {
            move_to_section(state, connection, profile, section, out);
        }
        _ => {}
    }
}

/// Open the bot's canonical chat. Only the active connection's bots open in F3-1.
fn open(state: &mut State, connection: &str, profile: &str, out: &mut Vec<Command>) {
    let rows = merge_with(&state.roster, &conn_metas(state));
    let Some(row) = rows.iter().find(|r| r.connection == connection && r.profile == profile) else { return };
    let Some(canonical) = &row.canonical else { return };
    if connection != active_connection_id(state) {
        return;
    }
    if crate::profiles::viewing(state) != row.target_profile {
        crate::profiles::select(state, row.target_profile.clone(), out);
    }
    crate::open_session(state, canonical.resolved_id.clone(), out);
}

#[cfg(test)]
mod tests;
