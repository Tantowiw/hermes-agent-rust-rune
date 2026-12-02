//! Slash commands as commands, not prompt text.
//!
//! A line that starts with `/name` is a command: the composer resolves it (`/usr/local` and a
//! `/` that is not first are prose) and never sends it to the model as a message. Electron's
//! rules (`desktop-slash-commands.ts`, `use-prompt-actions/slash.ts`, `use-composer-submit.ts`),
//! carried over:
//!
//! - **A table decides, the catalog adds.** [`table`] is what the desktop carries out itself, opens
//!   a picker for, or has the gateway run; everything else is the session's `commands.catalog`
//!   (skills, plugin and quick commands) and runs through `slash.exec`, falling back to
//!   `command.dispatch` for the directives (`send`, `skill`, `alias`, `prefill`) `slash.exec` does
//!   not run. A command the catalog says has no desktop surface (`desktop`: `terminal`,
//!   `messaging`, ...), or whose first argument word is not among its `desktop_subcommands`,
//!   answers with a notice and sends nothing. A retired name answers with the catalog's notice.
//! - **Commands run at once**, also while a turn runs, and never with attachments (the draft stays
//!   and the composer says so).
//! - **The catalog is per session and owner**: it is read when a session opens, again when the
//!   gateway says a skill root moved (`skills.changed`) and after an hour; an answer for an
//!   earlier read, or for another connection, changes nothing. The gateway's `slash.exec` has no
//!   notion of what a desktop may run (it would run `/update` or `/restart`), so a command that is
//!   not in the table waits for the catalog: the line stays in the field and the composer says to
//!   press Enter again. A catalog that cannot be read (a gateway without it) leaves the decision to
//!   the gateway.
//! - **`@path` completions are cached for 15 seconds** per session and word: typing back over a
//!   word does not ask the gateway again.
//!
//! What the view owns (the window's theme, an overlay) is not done here: [`view_command`] tells the
//! view, and the model leaves such a line in the draft rather than sending it anywhere.
//!
//! The model has no clock: the hour and the 15 seconds are [`Command::After`] timers whose ids
//! carry [`TIMER`], so they are told from the Models page's.

pub mod catalog;
mod run;
pub mod table;

use crate::composer::CompletionItem;
use crate::{Command, Failure, State, Tag, Words};
use hermes_text::{Msg, Text, msg};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub use catalog::{ArgMode, Catalog, Meta, SkillInfo, Why};
pub use run::try_run;
pub use table::{Action, Picker, Spec, Surface};

/// Timer ids of this module (the pages' are small counters).
pub const TIMER: u64 = 1 << 62;
/// How long a catalog is trusted.
const CATALOG_TTL_MS: u64 = 60 * 60 * 1000;
/// How soon a failed read is tried again.
const CATALOG_RETRY_MS: u64 = 60 * 1000;
/// How long a `complete.path` answer is reused.
pub const PATH_TTL_MS: u64 = 15 * 1000;

/// What a call of this module is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// `commands.catalog`.
    Catalog { generation: u64 },
    /// `slash.exec`. `input_id`: the id the app made for this send (the ids of what it sends next
    /// derive from it).
    Exec { input_id: String, name: String, arg: Words, depth: u8 },
    /// `command.dispatch`, after `slash.exec` failed with `first`.
    Dispatch { input_id: String, name: String, arg: Words, first: Option<Words>, depth: u8 },
    /// `session.create` (`/new`), asked under `profile`.
    Create { input_id: String, profile: Option<String> },
    /// `prompt.replace_queued`: an edit saved (`edit`), or a row moved to the back of the queue.
    Replace { admission_id: String, submission_id: String, edit: bool },
}

/// How a session's catalog stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    Loading {
        generation: u64,
    },
    Loaded(Catalog),
    /// Not read; tried again later (`-32601`: the gateway has no catalog).
    Failed,
}

#[derive(Clone, PartialEq, Eq)]
enum Timer {
    /// The catalog of the session read under `generation` is old now.
    Catalog { session_id: String, generation: u64 },
    /// A cached path answer expires.
    Path { session_id: String, word: String },
}

/// The catalogs, the cached path completions and their timers.
#[derive(Clone, Default, PartialEq)]
pub struct SlashState {
    slots: BTreeMap<String, Slot>,
    /// `(session id, word)` → the items the gateway answered, for [`PATH_TTL_MS`].
    paths: BTreeMap<(String, String), Vec<CompletionItem>>,
    timers: BTreeMap<u64, Timer>,
    serial: u64,
}

impl std::fmt::Debug for SlashState {
    /// Counts: a cached word is a path the user typed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlashState")
            .field("catalogs", &self.slots.len())
            .field("cached_paths", &self.paths.len())
            .field("timers", &self.timers.len())
            .finish()
    }
}

impl SlashState {
    /// The catalog of the session was answered, or could not be (the gateway decides then).
    pub(crate) fn decided(&self, session_id: &str) -> bool {
        matches!(self.slots.get(session_id), Some(Slot::Loaded(_) | Slot::Failed))
    }

    fn next_timer(&mut self, timer: Timer) -> u64 {
        self.serial += 1;
        let id = TIMER | self.serial;
        self.timers.insert(id, timer);
        id
    }

    /// The catalog of a session, once read.
    pub fn catalog(&self, session_id: &str) -> Option<&Catalog> {
        match self.slots.get(session_id) {
            Some(Slot::Loaded(catalog)) => Some(catalog),
            _ => None,
        }
    }

    pub(crate) fn path_items(&self, session_id: &str, word: &str) -> Option<&[CompletionItem]> {
        self.paths.get(&(session_id.to_owned(), word.to_owned())).map(Vec::as_slice)
    }
}

/// Where a typed line goes.
#[derive(Clone, PartialEq)]
pub enum Resolved {
    /// Not a command: an ordinary prompt.
    Prompt,
    /// `/` with no name: nothing to run.
    Empty,
    /// Answered with a sentence, nothing sent (retired, no desktop surface, not here yet).
    Said(Text),
    Action(Action, String),
    Picker(Picker, String),
    /// Run by the gateway. `command` is what `slash.exec` takes (no leading `/`, the name as the
    /// session's catalog registered it, the argument verbatim).
    Exec {
        command: String,
        name: String,
        arg: String,
    },
}

/// `/` at the very start, then a name with no further `/` and then white space or the end:
/// `/usr/local` and `run /clean` are prose (`SLASH_COMMAND_RE`).
fn is_command_line(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('/') else { return false };
    let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    !rest[..token_end].contains('/')
}

fn said(msg: Msg) -> Resolved {
    Resolved::Said(msg.into())
}

fn unavailable(why: Why, name: &str) -> Resolved {
    said(match why {
        Why::Advanced => msg!("slash.no_surface.advanced", name = name),
        Why::ComposerVoice => msg!("slash.no_surface.voice"),
        Why::Messaging => msg!("slash.no_surface.messaging", name = name),
        Why::Settings => msg!("slash.no_surface.settings", name = name),
        Why::Terminal => msg!("slash.no_surface.terminal", name = name),
    })
}

/// Where `line` goes, given the session's catalog (`None` while unknown).
pub fn resolve(catalog: Option<&Catalog>, line: &str) -> Resolved {
    let line = line.trim();
    if !is_command_line(line) {
        return Resolved::Prompt;
    }
    let body = line.trim_start_matches('/');
    let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
    let (typed, rest) = body.split_at(name_end);
    if typed.is_empty() {
        return Resolved::Empty;
    }
    let arg = rest.trim().to_owned();
    let slash_name = format!("/{}", typed.to_lowercase());
    if let Some(notice) = catalog.and_then(|c| c.retired(&slash_name)) {
        return Resolved::Said(Text::raw(notice));
    }
    let canonical = catalog.map_or_else(|| slash_name.clone(), |c| c.canonical(&slash_name));
    let spec = table::find(&slash_name).or_else(|| table::find(&canonical));
    match spec.map(|s| s.surface) {
        Some(Surface::Action(action)) => return Resolved::Action(action, arg),
        Some(Surface::Picker(picker)) => return Resolved::Picker(picker, arg),
        Some(Surface::Later) => return said(msg!("slash.later", name = slash_name)),
        Some(Surface::Exec) | None => {}
    }
    let meta = catalog.and_then(|c| c.meta(&canonical).or_else(|| c.meta(&slash_name)));
    // The words of the argument the gateway may be sent: the table's, else the catalog's.
    let allowed: Option<Vec<String>> = spec
        .and_then(|s| s.subcommands.map(|subs| subs.iter().map(|s| (*s).to_owned()).collect()))
        .or_else(|| meta.and_then(|m| m.subcommands.clone()));
    let first = arg.split_whitespace().next().unwrap_or_default().to_lowercase();
    let terminal_only = spec.is_none() && table::TERMINAL_ONLY.iter().any(|t| same_name(t, &slash_name));
    if let Some(why) = meta.and_then(|m| m.unavailable).or(terminal_only.then_some(Why::Terminal)) {
        // A command with no surface of its own may still forward the subcommands it names.
        if !allowed.as_ref().is_some_and(|subs| subs.iter().any(|s| s.to_lowercase() == first)) {
            return unavailable(why, &slash_name);
        }
    }
    if let Some(subs) = allowed {
        if subs.is_empty() {
            return said(msg!("slash.no_subcommands", name = slash_name));
        }
        if first.is_empty() {
            return said(msg!("slash.needs_subcommand", name = slash_name, options = subs.join(", ")));
        }
        if !subs.iter().any(|s| s.to_lowercase() == first) {
            return said(msg!("slash.subcommand_refused", name = slash_name, sub = first, options = subs.join(", ")));
        }
    }
    let submitted = catalog.map_or_else(|| slash_name.clone(), |c| c.submitted(&slash_name));
    let name = submitted.trim_start_matches('/').to_owned();
    // The argument stays verbatim: only the separator after the name is trimmed.
    let command = format!("{name}{}", rest.trim_end());
    Resolved::Exec { command, name, arg }
}

fn same_name(a: &str, b: &str) -> bool {
    catalog::hyphenated(a) == catalog::hyphenated(b)
}

/// `name` is another spelling of a command rather than the command itself.
fn is_alias(catalog: Option<&Catalog>, name: &str) -> bool {
    table::is_alias(name) || catalog.is_some_and(|c| !same_name(&c.canonical(name), name))
}

impl std::fmt::Debug for Resolved {
    /// What was typed after the command is the user's: only its length prints.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = |s: &str| format!("<{} chars>", s.chars().count());
        match self {
            Resolved::Prompt => f.write_str("Prompt"),
            Resolved::Empty => f.write_str("Empty"),
            Resolved::Said(text) => f.debug_tuple("Said").field(&text.name()).finish(),
            Resolved::Action(action, arg) => f.debug_tuple("Action").field(action).field(&len(arg)).finish(),
            Resolved::Picker(picker, arg) => f.debug_tuple("Picker").field(picker).field(&len(arg)).finish(),
            Resolved::Exec { name, arg, .. } => {
                f.debug_struct("Exec").field("name", name).field("arg", &len(arg)).finish()
            }
        }
    }
}

/// What the view carries out for a line in the draft (it owns the theme and the overlays).
#[derive(Clone, PartialEq, Eq)]
pub enum ViewCommand {
    /// `/skin [list|next|<name>]`.
    Skin(String),
    /// `/model`: the model overlay.
    Model,
    /// `/resume [query]`: the session picker, filtered by the query.
    Resume(String),
}

impl std::fmt::Debug for ViewCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewCommand::Skin(arg) => {
                f.debug_tuple("Skin").field(&format_args!("<{} chars>", arg.chars().count())).finish()
            }
            ViewCommand::Model => f.write_str("Model"),
            ViewCommand::Resume(q) => {
                f.debug_tuple("Resume").field(&format_args!("<{} chars>", q.chars().count())).finish()
            }
        }
    }
}

/// The draft of `session_id` as a command only the view can carry out.
pub fn view_command(state: &State, session_id: &str) -> Option<ViewCommand> {
    let draft = state.drafts.get(session_id)?;
    match resolve(state.slash.catalog(session_id), draft) {
        Resolved::Action(Action::Skin, arg) => Some(ViewCommand::Skin(arg)),
        Resolved::Picker(Picker::Model, _) => Some(ViewCommand::Model),
        Resolved::Picker(Picker::Session, arg) => Some(ViewCommand::Resume(arg)),
        _ => None,
    }
}

/// How the text after the command reads, for the popover's Enter: `text` sends it, `options`
/// accepts the highlighted one.
pub fn argument_mode(state: &State, session_id: &str, query: &str) -> Option<ArgMode> {
    let body = query.trim_start().trim_start_matches('/');
    let name = format!("/{}", body.split_whitespace().next().unwrap_or_default().to_lowercase());
    let catalog = state.slash.catalog(session_id);
    let canonical = catalog.map_or_else(|| name.clone(), |c| c.canonical(&name));
    table::find(&name)
        .or_else(|| table::find(&canonical))
        .and_then(|s| s.args)
        .or_else(|| catalog.and_then(|c| c.meta(&canonical).or_else(|| c.meta(&name))).and_then(|m| m.arg_mode))
}

/// The answer to a call of this module.
pub(crate) fn answered(
    state: &mut State,
    session_id: &str,
    op: Op,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    match &op {
        Op::Catalog { generation } => catalog_answered(state, session_id, *generation, result, out),
        Op::Exec { .. } => run::exec_answered(state, session_id, op, result, out),
        Op::Dispatch { .. } => run::dispatch_answered(state, session_id, op, result, out),
        Op::Create { profile, .. } => run::create_answered(state, session_id, profile.clone(), result, out),
        Op::Replace { admission_id, edit, .. } => {
            crate::composer::queue::replaced(state, session_id, admission_id, *edit, result);
        }
    }
}

// ── the catalog ─────────────────────────────────────────────────────────────

/// Read the session's catalog unless it is known, being read, or failed (that is retried by its
/// timer, not by every keystroke).
pub(crate) fn ensure_catalog(state: &mut State, session_id: &str, out: &mut Vec<Command>) {
    if !state.open.contains_key(session_id) || state.slash.slots.contains_key(session_id) {
        return;
    }
    let generation = state.slash.serial + 1;
    state.slash.serial = generation;
    state.slash.slots.insert(session_id.to_owned(), Slot::Loading { generation });
    let tag = Tag::Compose { epoch: state.epoch(), session_id: session_id.to_owned(), op: Op::Catalog { generation } };
    out.push(Command::Call { tag, method: "commands.catalog", params: json!({"session_id": session_id}) });
}

pub(crate) fn catalog_answered(
    state: &mut State,
    session_id: &str,
    generation: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    if state.slash.slots.get(session_id) != Some(&Slot::Loading { generation }) {
        return; // the catalog was dropped or read again since
    }
    let epoch = state.epoch();
    let parsed = result.ok().and_then(|v| Catalog::parse(&v));
    let (slot, millis) = match parsed {
        Some(catalog) => (Slot::Loaded(catalog), CATALOG_TTL_MS),
        None => (Slot::Failed, CATALOG_RETRY_MS),
    };
    state.slash.slots.insert(session_id.to_owned(), slot);
    let id = state.slash.next_timer(Timer::Catalog { session_id: session_id.to_owned(), generation });
    out.push(Command::After { epoch, id, millis });
}

/// A timer of this module ran out.
pub(crate) fn elapsed(state: &mut State, id: u64) {
    match state.slash.timers.remove(&id) {
        // Old now (or to try again): the next use reads it.
        Some(Timer::Catalog { session_id, generation }) => {
            let current = match state.slash.slots.get(&session_id) {
                Some(Slot::Loaded(_) | Slot::Failed) => true,
                Some(Slot::Loading { generation: g }) => *g == generation,
                None => false,
            };
            // A read made after this timer was set has its own timer.
            if current && !matches!(state.slash.slots.get(&session_id), Some(Slot::Loading { .. })) {
                state.slash.slots.remove(&session_id);
            }
        }
        Some(Timer::Path { session_id, word }) => {
            state.slash.paths.remove(&(session_id, word));
        }
        None => {}
    }
}

/// A skill root moved: every catalog is old, and the sessions open read theirs again.
pub(crate) fn invalidate_all(state: &mut State, out: &mut Vec<Command>) {
    state.slash.slots.clear();
    state.slash.timers.retain(|_, t| !matches!(t, Timer::Catalog { .. }));
    let ids: Vec<String> = state.open.keys().cloned().collect();
    for id in ids {
        ensure_catalog(state, &id, out);
    }
}

/// Nothing of a session stays.
pub(crate) fn forget(state: &mut State, session_id: &str) {
    state.slash.slots.remove(session_id);
    state.slash.paths.retain(|(s, _), _| s != session_id);
    state.slash.timers.retain(|_, t| match t {
        Timer::Catalog { session_id: s, .. } | Timer::Path { session_id: s, .. } => s != session_id,
    });
}

/// A `complete.path` answer is reused for [`PATH_TTL_MS`].
pub(crate) fn remember_paths(
    state: &mut State,
    session_id: &str,
    word: &str,
    items: &[CompletionItem],
    out: &mut Vec<Command>,
) {
    let key = (session_id.to_owned(), word.to_owned());
    if state.slash.paths.insert(key, items.to_vec()).is_none() {
        let id = state.slash.next_timer(Timer::Path { session_id: session_id.to_owned(), word: word.to_owned() });
        out.push(Command::After { epoch: state.epoch(), id, millis: PATH_TTL_MS });
    }
}

// ── the popover's list ──────────────────────────────────────────────────────

/// The commands the popover offers for what is typed: the gateway's answer cut down to what this
/// client runs. A browsing `/` lists what is of use first and leaves out the bundled skills nobody
/// has used; a typed query never hides a match.
pub(crate) fn offer(
    catalog: Option<&Catalog>,
    query: &str,
    items: Vec<CompletionItem>,
    arg_stage: bool,
) -> Vec<CompletionItem> {
    if arg_stage {
        return offer_arguments(catalog, query, items);
    }
    let browsing = query.trim() == "/";
    let mut kept: Vec<CompletionItem> = items
        .into_iter()
        .filter(|item| {
            let name = format!("/{}", item.text.trim_start_matches('/'));
            let listed_exactly = query.trim().eq_ignore_ascii_case(&name);
            // Aliases are not listed beside their command (but one typed in full is shown, or the
            // empty popover reads as "no such command" while Enter still runs it).
            if is_alias(catalog, &name) && !listed_exactly {
                return false;
            }
            match table::find(&name).map(|s| (s.surface, s.hidden)) {
                Some((Surface::Later, _)) => false,
                Some((_, hidden)) => !hidden,
                None if table::TERMINAL_ONLY.iter().any(|t| same_name(t, &name)) => false,
                None => catalog.and_then(|c| c.meta(&name)).is_none_or(|m| m.unavailable.is_none() && !m.hidden),
            }
        })
        .collect();
    let usage = |item: &CompletionItem| {
        catalog.and_then(|c| c.skill(&format!("/{}", item.text.trim_start_matches('/')))).map_or(0, |s| s.usage)
    };
    if browsing {
        kept.retain(|item| {
            let name = format!("/{}", item.text.trim_start_matches('/'));
            !(item.kind == crate::composer::ItemKind::Skill
                && catalog.and_then(|c| c.skill(&name)).is_some_and(|s| s.bundled && s.usage == 0))
        });
    }
    // Skills by how much they are used, then by name; commands keep the gateway's order.
    let mut skills: Vec<CompletionItem> =
        kept.iter().filter(|i| i.kind == crate::composer::ItemKind::Skill).cloned().collect();
    skills.sort_by(|a, b| usage(b).cmp(&usage(a)).then_with(|| a.text.cmp(&b.text)));
    let mut skills = skills.into_iter();
    kept.into_iter()
        .map(|item| if item.kind == crate::composer::ItemKind::Skill { skills.next().unwrap_or(item) } else { item })
        .collect()
}

/// The arguments of a command: only those its subcommand list lets through.
fn offer_arguments(catalog: Option<&Catalog>, query: &str, items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    let name = format!(
        "/{}",
        query.trim_start().trim_start_matches('/').split_whitespace().next().unwrap_or_default().to_lowercase()
    );
    let canonical = catalog.map_or_else(|| name.clone(), |c| c.canonical(&name));
    let spec = table::find(&name).or_else(|| table::find(&canonical));
    let allowed: Option<Vec<String>> =
        spec.and_then(|s| s.subcommands.map(|subs| subs.iter().map(|s| (*s).to_owned()).collect())).or_else(|| {
            catalog.and_then(|c| c.meta(&canonical).or_else(|| c.meta(&name))).and_then(|m| m.subcommands.clone())
        });
    let Some(allowed) = allowed else { return items };
    // Once an allowed first word is complete the gateway owns what follows it.
    let argument = query.trim_start().trim_start_matches('/');
    let argument = argument.split_once(char::is_whitespace).map_or("", |(_, rest)| rest.trim_start());
    if let Some((first, _)) = argument.split_once(char::is_whitespace) {
        return if allowed.iter().any(|s| s.eq_ignore_ascii_case(first)) { items } else { Vec::new() };
    }
    items
        .into_iter()
        .filter(|i| {
            let sub = i.text.split_whitespace().next().unwrap_or_default();
            allowed.iter().any(|s| s.eq_ignore_ascii_case(sub))
        })
        .collect()
}

#[cfg(test)]
mod tests;
