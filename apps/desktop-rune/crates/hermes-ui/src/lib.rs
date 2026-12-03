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

pub mod bots;
pub mod chat;
pub mod composer;
pub mod connection;
pub mod forms;
pub mod look;
pub mod model_menu;
pub mod models_page;
pub mod paste;
pub mod profiles_page;
pub mod prompts;
pub mod resume;
pub mod scenes;
pub mod settings;
pub mod sidebar;
pub mod transcript;
pub mod widgets;

use hermes_model::edits::Edit;
use hermes_model::{Command, ConnectionSecrets, EditorKind, Event, Route, SettingsPage, State, step};
use hermes_text::{Text, Translator};
use rune::tok;
use rune::{Cx, El, TextEdit, col, el, row, text};
use rune_kit::MarkdownStyle;
use std::collections::{BTreeMap, BTreeSet};

const STORE_KEY_PATH: &str = "keyPath"; // i18n-ok: shared store field name
const STORE_REMOTE_HERMES_PATH: &str = "remoteHermesPath"; // i18n-ok: shared store field name
const STORE_REMOTE_PROFILE: &str = "remoteProfile"; // i18n-ok: shared store field name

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
    /// The model of the session on screen.
    Model,
    /// The main model of the profile in view (the Models page).
    MainModel,
    /// The model pinned to a profile (the profile editor).
    ProfilePin,
    /// The saved sessions `/resume` offers.
    Resume,
}

/// The title being typed.
#[derive(Clone, Debug, Default)]
pub struct RenameDraft {
    pub session_id: String,
    pub edit: TextEdit,
}

/// The compress dialog's optional focus topic.
#[derive(Clone, Debug, Default)]
pub struct CompressDraft {
    pub session_id: String,
    pub edit: TextEdit,
}

/// What the connection editor's fields hold in the view. Public fields mirror the model on every
/// change; secure values live only here (Rune zeroizes secure `TextEdit`s on drop) until Save
/// packs them into the save event.
#[derive(Default)]
pub struct ConnectionFormUi {
    pub fields: BTreeMap<String, TextEdit>,
    pub secrets: BTreeMap<String, TextEdit>,
    pub revealed: BTreeSet<String>,
    /// The editor (its serial) these fields were filled for, so a refresh does not move the caret
    /// by refilling them.
    pub editor: Option<u64>,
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
    pub compress: Option<CompressDraft>,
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
    /// The native connection editor's fields and secure values.
    pub connection_form: ConnectionFormUi,
    /// On a narrow Settings page: the subpage list, rather than the subpage, is on screen.
    pub settings_nav: bool,
    /// The form dropdown currently expanded (`forms::dropdown`).
    pub dropdown_open: Option<String>,
    /// The model picker's filter.
    pub model_filter: TextEdit,
    /// The session picker's filter (`/resume`).
    pub resume_filter: TextEdit,
    /// Why the file dialog could not show, or what it could not attach.
    pub attach_error: Option<Text>,
    /// The keys typed on the Models page.
    pub models_ui: models_page::ModelsUi,
    /// The fields of the profile dialogs and the editor.
    pub profiles_ui: profiles_page::ProfilesUi,
    /// The sidebar's profile switcher is open.
    pub profile_menu_open: bool,
    /// What the Bots pane holds: its search, open menus, a section being named, a drag.
    pub bots_ui: bots::BotsUi,
    /// The title last handed to the window shell.
    pub window_title: String,
    /// The app's clock in seconds (what [`App::tick`] was last given) and the card at the front
    /// since when: a card that has just come in ignores presses for [`prompts::SETTLE_S`].
    pub clock: f64,
    pub front_card: Option<prompts::FrontCard>,
    /// Since when (on the app's clock) the confirmation dialog has been up.
    pub dialog_since: Option<f64>,
    /// Which dialog `dialog_since` is of: another one coming up starts the wait again.
    dialog_id: Option<String>,
    /// A focused field is going away: the next [`App::drive`] drops the focus.
    pub(crate) blur_wanted: bool,
    /// The control to focus on the next [`App::drive`] (the message field after a queued prompt
    /// was opened in it).
    pub(crate) focus_wanted: Option<String>,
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
            compress: None,
            menu: Menu::Closed,
            width: 960.0,
            show_sessions: true,
            drafts: std::collections::BTreeMap::new(),
            scratch: TextEdit::default(),
            trigger: None,
            pick: 0,
            moved: false,
            prompt_ui: prompts::PromptUi::default(),
            connection_form: ConnectionFormUi::default(),
            settings_nav: true,
            dropdown_open: None,
            model_filter: TextEdit::default(),
            resume_filter: TextEdit::default(),
            attach_error: None,
            models_ui: models_page::ModelsUi::default(),
            profiles_ui: profiles_page::ProfilesUi::default(),
            profile_menu_open: false,
            bots_ui: bots::BotsUi::default(),
            window_title: String::new(),
            clock: 0.0,
            front_card: None,
            dialog_since: None,
            dialog_id: None,
            blur_wanted: false,
            focus_wanted: None,
            markdown: [MarkdownStyle::neutral(false), MarkdownStyle::neutral(true)],
            outbox: Vec::new(),
            port: None,
        }
    }
}

/// Move every positional connection-header field after `removed` up one row.
fn shift_connection_header_fields(form: &mut ConnectionFormUi, removed: usize) {
    fn shift(map: &mut BTreeMap<String, TextEdit>, prefix: &str, removed: usize) {
        let mut moved = Vec::new();
        map.retain(|key, _| {
            key.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok()).is_none_or(|index| index != removed)
        });
        for (key, edit) in std::mem::take(map) {
            if let Some(index) = key.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok()) {
                let index = if index > removed { index - 1 } else { index };
                moved.push((format!("{prefix}{index}"), edit));
            } else {
                moved.push((key, edit));
            }
        }
        map.extend(moved);
    }
    shift(&mut form.fields, "header-name-", removed);
    shift(&mut form.secrets, "header-secret-", removed);
    form.revealed = form
        .revealed
        .iter()
        .filter_map(|key| {
            let index = key.strip_prefix("header-secret-")?.parse::<usize>().ok()?;
            (index != removed).then(|| format!("header-secret-{}", if index > removed { index - 1 } else { index }))
        })
        .collect();
}

impl App {
    pub fn set_port(&mut self, port: Box<dyn Port>) {
        self.port = Some(port);
    }

    /// Apply what happened; its commands go out on the next [`App::poll`].
    pub fn dispatch(&mut self, event: Event) {
        let languages = matches!(event, Event::LanguagesPreferred { .. });
        // Rows below a removed header move up one position. Their view fields carry the user's
        // typing and the secure values, so they move with the row instead of being reassigned to
        // the wrong header name.
        if let Event::ConnectionHeaderRemove { index } = &event {
            shift_connection_header_fields(&mut self.connection_form, *index);
        }
        let commands = step(&mut self.model, event);
        if languages {
            let tags = self.model.languages.clone();
            self.prefer_languages(tags.iter().map(String::as_str));
        }
        self.outbox.extend(commands);
        self.prune_prompt_ui();
        self.note_front();
        self.sync_connection_form();
        self.models_ui.sync(&self.model);
        self.profiles_ui.sync(&self.model);
        self.prune_compress();
        self.note_dialog();
    }

    /// The compress dialog goes when what it asks can no longer be done: its session is gone (a
    /// connection change), a turn started (the owner refuses it then) or it is not read.
    fn prune_compress(&mut self) {
        let Some(draft) = &self.compress else { return };
        if self.model.session(&draft.session_id).is_none_or(|o| o.running || o.revision.is_none()) {
            self.compress = None;
        }
    }

    /// Notice which question is on screen (a destructive one, or none), starting its wait when a
    /// different one comes up. Everything that opens or closes one calls this, not only
    /// [`App::dispatch`]: a dialog opened by a press has no event to be noticed by, and one closed
    /// and opened again must wait again.
    fn note_dialog(&mut self) {
        let dialog = self.confirming();
        if dialog != self.dialog_id {
            self.dialog_since = dialog.is_some().then_some(self.clock);
            self.dialog_id = dialog;
        }
    }

    /// The question on screen whose yes the user must not give by accident, by what it is about: a
    /// destructive one, or the consent to a guarded (costly) model.
    fn confirming(&self) -> Option<String> {
        if self.compress.is_some() {
            return Some("compress".into());
        }
        if let Some(id) = &self.model.connection_center.confirm_remove {
            return Some(format!("connection:{id}"));
        }
        if let Some(ask) = &self.model.models_page.disconnect {
            return Some(format!("provider:{}", ask.slug));
        }
        if let Some(ask) = &self.model.models_page.main.confirm {
            return Some(format!("main-model:{}:{}", ask.provider, ask.model));
        }
        if let Some(detail) = self.model.profiles.detail.as_ref().filter(|d| d.confirm.is_some()) {
            return Some(format!("pin:{}", detail.serial));
        }
        if let Some(open) = self.active()
            && let Some(ask) = &open.model_confirm
        {
            return Some(format!("model:{}:{}", open.session_id, ask.model));
        }
        let dialog = self.model.profiles.dialog.as_ref()?;
        matches!(dialog.kind, hermes_model::profiles::DialogKind::Delete { .. })
            .then(|| format!("profile:{}", dialog.serial))
    }

    /// The confirmation dialog has been up long enough for its destructive choice to be pressed
    /// ([`prompts::SETTLE_S`], the cards' settle time).
    pub fn dialog_settled(&self) -> bool {
        self.dialog_since.is_some_and(|since| self.clock - since >= prompts::SETTLE_S)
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

    /// Fill the editor's view fields when a different editor opens. Existing typing is never
    /// overwritten by a store refresh. A closed editor takes its typing (secrets wiped on drop)
    /// and its open dropdown with it.
    pub fn sync_connection_form(&mut self) {
        let Some(editor) = &self.model.connection_center.editor else {
            if self.connection_form.editor.take().is_some() {
                self.connection_form.fields.clear();
                self.connection_form.secrets.clear();
                self.connection_form.revealed.clear();
                self.dropdown_open = None;
            }
            return;
        };
        if self.connection_form.editor == Some(editor.serial) {
            return;
        }
        self.connection_form.editor = Some(editor.serial);
        self.dropdown_open = None;
        self.connection_form.fields.clear();
        self.connection_form.secrets.clear();
        self.connection_form.revealed.clear();
        let mut put = |name: &str, value: &str| {
            let mut edit = TextEdit::default();
            edit.replace_text(value);
            self.connection_form.fields.insert(name.to_owned(), edit);
        };
        put("label", &editor.label);
        put("host", &editor.host);
        put("user", &editor.user);
        put("port", &editor.port);
        put(STORE_KEY_PATH, &editor.key_path);
        put(STORE_REMOTE_HERMES_PATH, &editor.remote_hermes_path);
        put(STORE_REMOTE_PROFILE, &editor.remote_profile);
        put("url", &editor.url);
        for (i, header) in editor.headers.iter().enumerate() {
            put(&format!("header-name-{i}"), &header.name);
        }
    }

    pub fn open_connection_editor(&mut self, id: Option<String>, kind: EditorKind) {
        self.dispatch(Event::OpenConnectionEditor { id, kind });
    }

    /// The secure values currently typed, by reference only: the model receives them in the save
    /// event and does not retain them.
    pub fn connection_secrets(&self) -> ConnectionSecrets {
        let token = self
            .connection_form
            .secrets
            .get("token")
            .map(|e| e.text.trim().to_owned())
            .filter(|t| !t.is_empty())
            .map(hermes_platform::Sensitive);
        let headers = self
            .connection_form
            .secrets
            .iter()
            .filter_map(|(key, edit)| {
                let index = key.strip_prefix("header-secret-")?.parse::<usize>().ok()?;
                let value = edit.text.trim().to_owned();
                (!value.is_empty()).then_some((index, hermes_platform::Sensitive(value)))
            })
            .collect();
        ConnectionSecrets { token, headers }
    }

    pub fn save_connection_editor(&mut self) {
        let secrets = self.connection_secrets();
        self.dispatch(Event::SaveConnection { secrets });
    }

    pub fn navigate(&mut self, route: Route) {
        self.picker_open = false;
        self.dropdown_open = None;
        self.profile_menu_open = false;
        self.close_model_menu();
        self.dispatch(Event::Navigate { route });
    }

    pub fn open_settings(&mut self, page: SettingsPage) {
        self.settings_nav = false;
        self.navigate(Route::Settings(page));
    }

    /// The window shell's title for the route.
    pub fn window_title(&self) -> String {
        match self.model.route {
            Route::Chat => "Hermes".to_owned(), // i18n-ok: the product's name
            Route::Settings(page) => {
                format!("{} — {} — Hermes", crate::settings::page_name(self, page), t!(self, "settingspage.title")) // i18n-ok: window-title punctuation
            }
        }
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
            || self.compress.as_ref().is_some_and(|c| composing(&c.edit))
            || composing(&self.model_filter)
            || composing(&self.resume_filter)
            || self.prompt_ui.other.values().any(composing)
            || self.prompt_ui.secrets.values().any(composing)
            || self.connection_form.fields.values().any(composing)
            || self.connection_form.secrets.values().any(composing)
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
        self.attach_error = None;
        self.rename = None;
        self.close_compress();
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

    /// Open the compress dialog for the session on screen. Not while a turn runs or before the
    /// session is read: the button says so instead of opening this.
    pub fn start_compress(&mut self) {
        let Some(open) = self.active() else { return };
        if open.running || open.revision.is_none() {
            return;
        }
        self.compress = Some(CompressDraft { session_id: open.session_id.clone(), edit: TextEdit::default() });
        self.note_dialog();
    }

    /// Close the compress dialog without sending anything.
    pub fn close_compress(&mut self) {
        self.compress = None;
        self.note_dialog();
    }

    /// Send the compression; the focus is a topic typed into the field, so it goes as the literal
    /// topic: text like "--preview" or "here" must not be read as the slash command's options.
    pub fn commit_compress(&mut self) {
        let Some(draft) = self.compress.take() else { return };
        let focus = draft.edit.text.trim().to_owned();
        let request_id = self.new_id();
        self.dispatch(Event::CompressSession {
            session_id: draft.session_id,
            focus: (!focus.is_empty()).then_some(focus),
            literal: true,
            request_id,
        });
    }

    /// Open or close the chat's model picker (reading the catalog the first time).
    pub fn toggle_model_menu(&mut self) {
        if self.menu == Menu::Model {
            self.close_model_menu();
        } else {
            self.open_model_menu(Menu::Model);
        }
    }

    /// Open the picker for `menu`, reading the catalog it shows when it has not been read.
    pub fn open_model_menu(&mut self, menu: Menu) {
        self.menu = menu;
        self.model_filter = TextEdit::default();
        match menu {
            Menu::Model if self.model.models.options.is_none() && !self.model.models.loading => {
                let session_id = self.model.active_session.clone();
                self.dispatch(Event::LoadModelOptions { session_id });
            }
            Menu::MainModel
                if self.model.models_page.catalog.options.is_none() && !self.model.models_page.catalog.loading =>
            {
                self.dispatch(Event::Page(hermes_model::PageEvent::RefreshModels));
            }
            Menu::ProfilePin
                if self
                    .model
                    .profiles
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.catalog.options.is_none() && !d.catalog.loading) =>
            {
                self.dispatch(Event::Page(hermes_model::PageEvent::LoadPinCatalog));
            }
            _ => {}
        }
    }

    pub fn close_model_menu(&mut self) {
        self.menu = Menu::Closed;
        self.model_filter = TextEdit::default();
    }

    /// Set the reasoning effort of `session_id` (`level` is one of the picker's).
    pub fn set_reasoning(&mut self, session_id: &str, level: &str) {
        let request_id = self.new_id();
        self.dispatch(Event::Page(hermes_model::PageEvent::SetReasoning {
            session_id: session_id.to_owned(),
            effort: level.to_owned(),
            request_id,
        }));
    }

    /// Set the speed of `session_id` (`normal`, `fast` or `ultrafast`).
    pub fn set_speed(&mut self, session_id: &str, tier: &str) {
        let request_id = self.new_id();
        self.dispatch(Event::Page(hermes_model::PageEvent::SetSpeed {
            session_id: session_id.to_owned(),
            tier: tier.to_owned(),
            request_id,
        }));
    }

    pub fn select_model(&mut self, model: &str, provider: &str) {
        self.close_model_menu();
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

/// What the leading column leaves free at its top for the macOS traffic lights (14 pt buttons
/// 6 pt from the top), on top of its own padding.
const TITLEBAR_CLEARANCE: f32 = 16.0;

/// The window: the sidebar (connection picker, session list) beside the main pane; on a narrow
/// window one of the two, with a way back from the session to the list.
pub fn app_view(s: &App, cx: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let in_settings = matches!(s.model.route, Route::Settings(_));
    let list_only = !in_settings && s.compact() && (s.show_sessions || s.active().is_none());
    let session_only = !in_settings && s.compact() && !list_only;
    // The window's content runs under a transparent titlebar: the column at the window's leading
    // edge starts below the traffic lights, which would sit on its first line otherwise.
    let clear_lights = || el().key("titlebar-clearance").w_full().h(TITLEBAR_CLEARANCE).window_drag();
    let lights = cx.titlebar_inset() > 0.0;
    let sidebar = col()
        .key("sidebar")
        .role("navigation")
        .label(t!(s, "app.sidebar"))
        .h_full()
        .padding(12.0)
        .gap(8.0)
        .fill(t.card)
        .children(lights.then(clear_lights))
        .child(text(t!(s, "app.name")).font(tok::type_::TITLE).color(t.text))
        .child(connection::picker(s, cx))
        .children(profiles_page::switcher(s))
        .child(bots::tabs(s))
        .child(match s.model.roster.tab {
            hermes_model::roster::SidebarTab::Sessions => sidebar::session_list(s, cx),
            hermes_model::roster::SidebarTab::Bots => bots::pane(s),
        })
        .child(sidebar::settings(s));
    let sidebar = if list_only { sidebar.w_full() } else { sidebar.w(280.0) };
    let content = if in_settings { settings::main_pane(s, cx) } else { chat::main_pane(s, cx) };
    let main = col()
        .key("main")
        .role("main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .children((lights && (session_only || in_settings)).then(clear_lights))
        .child(content);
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
    if !session_only && !in_settings {
        root = root.child(sidebar);
    }
    if !list_only {
        root = root.child(main);
    }
    // After everything else, so it is above it.
    if let Some(popover) = composer::popover(s, cx) {
        root = root.child(popover);
    }
    // The destructive questions, and the dialogs of the profile pages.
    for dialog in [
        settings::confirm_remove_overlay(s),
        models_page::disconnect_overlay(s),
        profiles_page::dialog_overlay(s),
        model_menu::overlay(s, cx),
        resume::overlay(s),
        crate::chat::compress_overlay(s),
    ]
    .into_iter()
    .flatten()
    {
        root = root.child(dialog);
    }
    root
}

#[cfg(test)]
mod tests;
