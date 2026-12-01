//! Rune views for the Hermes client.
//!
//! Views are pure functions of state (`view(&App, &mut Cx) -> El`). They never touch the network
//! or the OS: [`App`] holds the `hermes_model` state and a [`Port`] the platform plugs in (the
//! desktop's bridge thread); [`App::poll`] drains the port's events into `hermes_model::step` and
//! hands the commands that returns back to it.
//!
//! - [`connection`]: the connection picker and the connection's status (finding or starting the
//!   gateway, reconnecting with the last reason, an update holding the install, a sign-in needed,
//!   a permanent failure with what to do about it).
//! - [`sidebar`]: the session list (a virtual list, "load more" pages, running sessions marked).
//! - [`chat`]: the open session: its header (title, rename, archive, model), banners (lost events,
//!   a failed edit), the transcript and the turn's status.
//! - [`transcript`]: the rows of a transcript (a virtual list in a bottom-sticking scroll:
//!   Markdown replies, tool pills, collapsible reasoning, notices, queued inputs).
//! - [`composer`]: the message field (a draft per session), completions at the caret, attachments
//!   and the send / queue / steer / stop buttons.
//! - [`model_menu`]: the model picker and the confirmation a guarded model asks for.

/// The message `name` in the app's language, as `&'static str`: `t!(s, "sidebar.new_session")`.
/// The name is checked when the program is built (and, in a test build, that it has no
/// placeholder left empty).
macro_rules! t {
    ($s:expr, $name:literal) => {
        hermes_text::text(&$s.i18n, hermes_text::key!($name))
    };
}

/// The message `name` with its `{{placeholders}}` filled: `tf!(s, "connection.connecting_to", label = x)`.
/// A number is passed through `s.i18n.integer` so it shows in the language's digits.
macro_rules! tf {
    ($s:expr, $name:literal, $($arg:ident = $value:expr),+ $(,)?) => {
        hermes_text::format(&$s.i18n, hermes_text::key!($name), &[$((stringify!($arg), &$value as &dyn std::fmt::Display)),+])
    };
}

/// The counted message `name` (`name.one`, `name.other`, ...) for `count`: `{{count}}` is filled in,
/// and so is `{{n}}` with the count in the language's digits and grouping.
macro_rules! tn {
    ($s:expr, $name:literal, $count:expr $(, $arg:ident = $value:expr)* $(,)?) => {{
        let count: u64 = $count;
        let n = $s.i18n.integer(i64::try_from(count).unwrap_or(i64::MAX));
        hermes_text::plural_format(&$s.i18n, hermes_text::plural!($name), count, &[("n", &n as &dyn std::fmt::Display) $(, (stringify!($arg), &$value as &dyn std::fmt::Display))*])
    }};
}

pub mod chat;
pub mod composer;
pub mod connection;
pub mod model_menu;
pub mod prompts;
pub mod scenes;
pub mod sidebar;
pub mod transcript;
pub mod widgets;

use hermes_model::edits::Edit;
use hermes_model::{Command, Event, State, step};
use hermes_text::{Text, Translator};
use rune::tok;
use rune::{Cx, El, TextEdit, col, row, text};
use rune_kit::MarkdownStyle;
use std::collections::BTreeSet;

/// Where the model's commands go and its events come from (the desktop's bridge; a fake in
/// tests and scenes).
pub trait Port {
    fn send(&self, commands: Vec<Command>);
    fn drain(&self) -> Vec<Event>;
    /// Bring up the Electron app, where connections are added and sign-ins happen for now.
    fn open_electron(&self) -> Result<(), Text>;
    /// An id no other request of any run has had. An edit's request id names it to the gateway,
    /// which treats a repeated id as a retry of the earlier request (never a new one).
    fn new_id(&self) -> String;
}

/// Below this width the session list and the open session take turns (a 280-point list beside a
/// session needs about 720 points).
pub const COMPACT_WIDTH: f32 = 720.0;

/// What the header is editing or showing a menu for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Menu {
    #[default]
    Closed,
    Model,
}

/// The title being typed.
#[derive(Clone, Debug, Default)]
pub struct RenameDraft {
    pub session_id: String,
    pub edit: TextEdit,
}

/// The app's whole state: the model and what only the view needs.
pub struct App {
    pub model: State,
    pub dark: bool,
    pub picker_open: bool,
    /// Why the last "open the Electron app" failed.
    pub electron_error: Option<Text>,
    /// Why the app could not start talking to any gateway (no Hermes home, no bridge thread): said
    /// in the language the window speaks now, not the one it spoke at startup.
    pub startup_failure: Option<Text>,
    /// The language every view speaks (see `hermes_text`); its locale is this window's own.
    pub i18n: Translator,
    /// Rows the user opened (a tool's details, a reply's reasoning): `(session id, row id)`.
    pub opened: BTreeSet<(String, u64)>,
    pub rename: Option<RenameDraft>,
    pub menu: Menu,
    /// The window's width in points, as layout last reported it.
    pub width: f32,
    /// On a narrow window the session list and the open session take turns: which is shown.
    pub show_sessions: bool,
    /// Each session's message field.
    pub drafts: std::collections::BTreeMap<String, composer::Draft>,
    /// The field before a session is open.
    pub scratch: TextEdit,
    /// The token the completion popover is for, and which of its items is highlighted.
    pub trigger: Option<composer::Trigger>,
    pub pick: usize,
    /// The user moved the highlight (Enter then takes it).
    pub moved: bool,
    /// What the prompt cards hold: picks, typed answers, hidden fields.
    pub prompt_ui: prompts::PromptUi,
    /// The app's clock in seconds (what [`App::tick`] was last given) and the card at the front
    /// since when: a card that has just come in ignores presses for [`prompts::SETTLE_S`].
    pub clock: f64,
    pub front_card: Option<prompts::FrontCard>,
    /// A focused field is going away: the next [`App::drive`] drops the focus.
    pub(crate) blur_wanted: bool,
    markdown: [MarkdownStyle; 2],
    outbox: Vec<Command>,
    port: Option<Box<dyn Port>>,
}

impl Default for App {
    fn default() -> App {
        App {
            model: State::default(),
            dark: false,
            picker_open: false,
            electron_error: None,
            startup_failure: None,
            i18n: hermes_text::translator(),
            opened: BTreeSet::new(),
            rename: None,
            menu: Menu::Closed,
            width: 960.0,
            show_sessions: true,
            drafts: std::collections::BTreeMap::new(),
            scratch: TextEdit::default(),
            trigger: None,
            pick: 0,
            moved: false,
            prompt_ui: prompts::PromptUi::default(),
            clock: 0.0,
            front_card: None,
            blur_wanted: false,
            markdown: [MarkdownStyle::neutral(false), MarkdownStyle::neutral(true)],
            outbox: Vec::new(),
            port: None,
        }
    }
}

impl App {
    pub fn set_port(&mut self, port: Box<dyn Port>) {
        self.port = Some(port);
    }

    /// Apply what happened; its commands go out on the next [`App::poll`].
    pub fn dispatch(&mut self, event: Event) {
        let languages = matches!(event, Event::LanguagesPreferred { .. });
        let commands = step(&mut self.model, event);
        if languages {
            let tags = self.model.languages.clone();
            self.prefer_languages(tags.iter().map(String::as_str));
        }
        self.outbox.extend(commands);
        self.prune_prompt_ui();
        self.note_front();
    }

    /// Commands not handed to the port yet (tests read them).
    pub fn outbox(&self) -> &[Command] {
        &self.outbox
    }

    /// Forget the commands not handed to the port (fixtures and tests that look at them).
    pub fn drain_outbox(&mut self) {
        self.outbox.clear();
    }

    /// The Markdown style for the current theme.
    pub fn markdown(&self) -> &MarkdownStyle {
        &self.markdown[usize::from(self.dark)]
    }

    /// The port's events into the model, the model's commands out. Whether anything changed.
    pub fn poll(&mut self) -> bool {
        let events = self.port.as_ref().map(|p| p.drain()).unwrap_or_default();
        let changed = !events.is_empty();
        for event in events {
            self.dispatch(event);
        }
        // A refused send gave the words back, or the model changed the draft some other way.
        self.reconcile_drafts();
        if let Some(port) = &self.port
            && !self.outbox.is_empty()
        {
            port.send(std::mem::take(&mut self.outbox));
        }
        changed
    }

    /// The app cannot reach any gateway, for `why`: the connection panel says so (and the model
    /// hears a failed status, with the English for its logs).
    pub fn failed_to_start(&mut self, why: Text) {
        let reason = why.english();
        self.startup_failure = Some(why);
        self.dispatch(Event::Gateway {
            epoch: 0,
            event: hermes_gateway::GatewayEvent::Status(hermes_gateway::Status::Failed { reason }),
        });
    }

    pub fn open_electron(&mut self) {
        self.electron_error = match &self.port {
            Some(port) => port.open_electron().err(),
            None => Some(hermes_text::msg!("app.no_platform").into()),
        };
    }

    /// Speak `locale` (an id of the catalog, such as `en`); an unknown one changes nothing.
    pub fn set_locale(&mut self, locale: &str) -> bool {
        self.i18n.find_locale(locale).is_some_and(|index| {
            self.i18n.set_locale(index);
            true
        })
    }

    /// Speak the language that best matches `preferred` (BCP 47 tags, the most wanted first: the
    /// saved choice, then the system's), `en` when none does.
    pub fn prefer_languages<'a>(&mut self, preferred: impl IntoIterator<Item = &'a str>) {
        let index = self.i18n.negotiate(preferred);
        self.i18n.set_locale(index);
    }

    /// Whether an input method is composing in any field (only the focused one can be).
    pub fn composing(&self) -> bool {
        let composing = |e: &TextEdit| e.preedit().is_some();
        self.drafts.values().any(|d| composing(&d.edit))
            || composing(&self.scratch)
            || self.rename.as_ref().is_some_and(|r| composing(&r.edit))
            || self.prompt_ui.other.values().any(composing)
            || self.prompt_ui.secrets.values().any(composing)
    }

    /// Rune keeps Enter and Esc for the input method while a field composes; the keys it moves
    /// through its candidates and its marked text with are its own too. Without this, Tab would
    /// move the focus mid-word (to a card, whose Enter then answers it) and the arrows would move
    /// a completion's highlight.
    fn held_by_input_method(&self, ev: &rune::KeyEvent) -> bool {
        use rune::Key;
        self.composing()
            && matches!(
                ev.key,
                Key::Tab
                    | Key::Up
                    | Key::Down
                    | Key::Left
                    | Key::Right
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
            )
    }

    /// A count or a size in the digits and grouping of the app's language.
    pub fn number(&self, n: u64) -> String {
        self.i18n.integer(i64::try_from(n).unwrap_or(i64::MAX))
    }

    /// A `Text` as the app's language says it.
    pub fn say(&self, text: &Text) -> String {
        text.render(&self.i18n)
    }

    fn new_id(&self) -> String {
        self.port.as_ref().map_or_else(|| "no-port".to_owned(), |p| p.new_id())
    }

    /// A window too narrow for the list beside a session.
    pub fn compact(&self) -> bool {
        self.width < COMPACT_WIDTH
    }

    /// The session on screen.
    pub fn active(&self) -> Option<&hermes_model::OpenSession> {
        self.model.active_session.as_deref().and_then(|id| self.model.session(id))
    }

    /// Show a session: read it, watch it.
    pub fn open_session(&mut self, session_id: &str) {
        self.close_popover();
        self.rename = None;
        self.menu = Menu::Closed;
        self.show_sessions = false;
        self.dispatch(Event::OpenSession { session_id: session_id.to_owned() });
        self.reconcile_drafts();
    }

    /// Open or close a transcript row's details.
    pub fn toggle_row(&mut self, session_id: &str, row: u64) {
        let key = (session_id.to_owned(), row);
        if !self.opened.remove(&key) {
            self.opened.insert(key);
        }
    }

    pub fn is_open(&self, session_id: &str, row: u64) -> bool {
        self.opened.contains(&(session_id.to_owned(), row))
    }

    /// Start renaming the session on screen.
    pub fn start_rename(&mut self) {
        let Some(open) = self.active() else { return };
        let mut edit = TextEdit::default();
        let title = open.title().unwrap_or_default().to_owned();
        edit.replace_text(&title);
        self.rename = Some(RenameDraft { session_id: open.session_id.clone(), edit });
    }

    /// Send the new title; an empty or unchanged one only closes the field.
    pub fn commit_rename(&mut self) {
        let Some(draft) = self.rename.take() else { return };
        let title = draft.edit.text.trim().to_owned();
        let unchanged = self.model.session(&draft.session_id).and_then(|o| o.title()).unwrap_or_default() == title;
        if title.is_empty() || unchanged {
            return;
        }
        let request_id = self.new_id();
        self.dispatch(Event::RenameSession { session_id: draft.session_id, title, request_id });
    }

    pub fn archive_active(&mut self) {
        let Some(session_id) = self.model.active_session.clone() else { return };
        let request_id = self.new_id();
        self.dispatch(Event::ArchiveSession { session_id, archived: true, request_id });
    }

    /// Open the model menu (reading the catalog the first time).
    pub fn toggle_model_menu(&mut self) {
        self.menu = if self.menu == Menu::Model { Menu::Closed } else { Menu::Model };
        if self.menu == Menu::Model && self.model.models.options.is_none() && !self.model.models.loading {
            let session_id = self.model.active_session.clone();
            self.dispatch(Event::LoadModelOptions { session_id });
        }
    }

    pub fn select_model(&mut self, model: &str, provider: &str) {
        self.menu = Menu::Closed;
        let Some(session_id) = self.model.active_session.clone() else { return };
        let request_id = self.new_id();
        self.dispatch(Event::SelectModel {
            session_id,
            model: model.to_owned(),
            provider: provider.to_owned(),
            request_id,
        });
    }

    pub fn confirm_model(&mut self) {
        let Some(session_id) = self.model.active_session.clone() else { return };
        let request_id = self.new_id();
        self.dispatch(Event::ConfirmModel { session_id, request_id });
    }

    pub fn decline_model(&mut self) {
        if let Some(session_id) = self.model.active_session.clone() {
            self.dispatch(Event::DeclineModel { session_id });
        }
    }

    /// The model the active session uses, as its own info says.
    pub fn current_model(&self) -> Option<(String, Option<String>)> {
        let info = &self.active()?.info;
        let model = info.get("model").and_then(|v| v.as_str()).filter(|m| !m.is_empty())?;
        Some((model.to_owned(), info.get("provider").and_then(|v| v.as_str()).map(str::to_owned)))
    }

    /// Whether `edit` is the one the view shows the state of.
    pub fn editing(&self, edit: &Edit) -> bool {
        self.active().and_then(|o| o.edit.as_ref()).is_some_and(|p| &p.edit == edit)
    }
}

/// The window: the sidebar (connection picker, session list) beside the main pane; on a narrow
/// window one of the two, with a way back from the session to the list.
pub fn app_view(s: &App, cx: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let list_only = s.compact() && (s.show_sessions || s.active().is_none());
    let session_only = s.compact() && !list_only;
    let sidebar = col()
        .key("sidebar")
        .role("navigation")
        .label(t!(s, "app.sidebar"))
        .h_full()
        .padding(12.0)
        .gap(8.0)
        .fill(t.card)
        .child(text(t!(s, "app.name")).font(tok::type_::TITLE).color(t.text))
        .child(connection::picker(s, cx))
        .child(sidebar::session_list(s, cx))
        .child(sidebar::settings(s));
    let sidebar = if list_only { sidebar.w_full() } else { sidebar.w(280.0) };
    let main = col().key("main").role("main").grow(1.0).min_w(0.0).h_full().fill(t.bg).child(chat::main_pane(s, cx));
    let mut root = row()
        .key("window")
        .w_full()
        .h_full()
        .fill(t.bg)
        .on_layout(|s: &mut App, [_, _, w, _]| {
            if (s.width - w).abs() > 0.5 {
                s.width = w;
            }
        })
        .on_key_preview(|s: &mut App, ev, _| s.held_by_input_method(ev));
    if !session_only {
        root = root.child(sidebar);
    }
    if !list_only {
        root = root.child(main);
    }
    // After everything else, so it is above it.
    if let Some(popover) = composer::popover(s, cx) {
        root = root.child(popover);
    }
    root
}

#[cfg(test)]
mod tests;
