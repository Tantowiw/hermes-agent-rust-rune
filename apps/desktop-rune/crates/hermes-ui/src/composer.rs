//! The composer: a text field per session (its draft survives switching sessions), the popover
//! that completes `/commands` and `@paths` at the caret, the attachments, and the buttons that
//! send, queue, steer or stop. What each of them does is `hermes_model::composer`'s: this is the
//! view and the keys.
//!
//! Keys (Electron's composer): Enter sends and Shift+Enter breaks the line (the field does both;
//! IME composition never sends), Cmd+Enter queues behind a running turn, Esc stops a running turn
//! (or closes the popover), and while the popover is open Up/Down move, Tab accepts and Enter
//! accepts (a slash command's free-text argument sends instead). With the popover closed, Up in an
//! empty field opens the newest queued prompt for editing (Enter saves it, Esc stops), and Up and
//! Down otherwise walk the messages sent before (a typed draft is not taken away: Up only walks
//! once it is walking); Cmd+Shift+K takes the next queued prompt.
//!
//! A line that starts with a command is run, not sent (see [`hermes_model::slash`]); the theme and
//! the pickers (`/skin`, `/model`, `/resume`) are the view's. A paste of a large text is an
//! attachment, a pasted link is an `@url:` reference ([`crate::paste`]), and the paperclip opens
//! the system's file dialog.

use crate::widgets::{dot, link, muted};
use crate::{App, Menu};
use hermes_gateway::Status;
use hermes_model::composer::queue::{self, EditState};
use hermes_model::composer::{
    AttachItem, AttachKind, AttachState, BusyLoad, BusyMode, CompletionItem, CompletionKind, ComposeEvent, Held,
    ItemKind, SendHow, Source, held, history, is_large_paste,
};
use hermes_model::slash::{self, ArgMode, ViewCommand};
use hermes_model::{Event, OpenSession, Text};
use hermes_text::msg;
use rune::tok::{self, type_};
use rune::{
    ClipboardContent, Cx, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text,
    text_input,
};
use std::path::PathBuf;

/// How many completions the popover shows at once.
const POPOVER_ROWS: usize = 8;
/// The height of a group heading in the popover.
const HEADING_ROW: f32 = 22.0;

/// One session's text field, and the draft text the model last held for it (when the model's
/// differs from this, the model changed it: a send emptied it, a refused send gave it back).
#[derive(Default)]
pub struct Draft {
    pub edit: TextEdit,
    pub synced: String,
}

/// The token the popover completes: where it starts in the text and what to ask the gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub kind: CompletionKind,
    /// Byte offset of the token's start.
    pub start: usize,
    /// The text to complete (`complete.slash`'s `text`, `complete.path`'s `word`).
    pub query: String,
}

/// What the text before the caret asks to complete, if anything: an `@path` token anywhere, or a
/// `/command` at the very start of the draft (Electron's `detectTrigger`).
pub fn detect_trigger(text: &str, caret: usize) -> Option<Trigger> {
    let mut caret = caret.min(text.len());
    while !text.is_char_boundary(caret) {
        caret -= 1;
    }
    let before = &text[..caret];
    let token_start =
        before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let token = &before[token_start..];
    if token.starts_with('@') && !token[1..].contains('@') {
        return Some(Trigger { kind: CompletionKind::Path, start: token_start, query: token.to_owned() });
    }
    (before.starts_with('/') && !before.contains('\n')).then(|| Trigger {
        kind: CompletionKind::Slash,
        start: 0,
        query: before.to_owned(),
    })
}

/// The draft after accepting `item` for `trigger`, and where the caret goes.
pub fn accept(
    text: &str,
    caret: usize,
    trigger: &Trigger,
    item: &CompletionItem,
    replace_from: Option<usize>,
) -> (String, usize) {
    let mut caret = caret.min(text.len());
    while !text.is_char_boundary(caret) {
        caret -= 1;
    }
    let (head, insert) = match trigger.kind {
        // Command arguments replace what follows the command; a command replaces the whole token.
        CompletionKind::Slash => match replace_from {
            Some(n) if n > 0 => {
                let mut n = n.min(text.len());
                while !text.is_char_boundary(n) {
                    n -= 1;
                }
                (text[..n].to_owned(), item.text.clone())
            }
            _ => (String::new(), format!("/{}", item.text.trim_start_matches('/'))),
        },
        CompletionKind::Path => (text[..trigger.start].to_owned(), item.text.clone()),
    };
    // A folder is entered (its children are listed next); anything else is finished with a space,
    // unless one already follows.
    let tail = &text[caret..];
    let enters = trigger.kind == CompletionKind::Path && insert.ends_with('/');
    let space = if enters || tail.starts_with(char::is_whitespace) { "" } else { " " };
    let new = format!("{head}{insert}{space}{tail}");
    let new_caret = head.len() + insert.len() + space.len();
    (new, new_caret)
}

impl App {
    /// The field of the session on screen (before any session is open, a scratch one).
    pub fn draft_mut(&mut self) -> &mut TextEdit {
        match self.model.active_session.clone() {
            Some(id) => &mut self.drafts.entry(id).or_default().edit,
            None => &mut self.scratch,
        }
    }

    fn active_id(&self) -> Option<String> {
        self.model.active_session.clone()
    }

    /// The field's text changed: the model's draft follows, and the popover too.
    pub fn draft_changed(&mut self) {
        let Some(id) = self.active_id() else { return };
        let d = self.drafts.entry(id.clone()).or_default();
        let (text, caret) = (d.edit.text.clone(), d.edit.focus);
        d.synced.clone_from(&text);
        self.dispatch(Event::DraftChanged { session_id: id.clone(), text: text.clone() });
        match detect_trigger(&text, caret) {
            Some(trigger) => {
                if self.trigger.as_ref() != Some(&trigger) {
                    self.pick = 0;
                    self.moved = false;
                    self.dispatch(Event::Complete { session_id: id, kind: trigger.kind, query: trigger.query.clone() });
                }
                self.trigger = Some(trigger);
            }
            None => self.close_popover(),
        }
    }

    pub fn close_popover(&mut self) {
        if self.trigger.take().is_some()
            && let Some(id) = self.active_id()
        {
            self.dispatch(Event::CloseCompletion { session_id: id });
        }
    }

    /// Where the model changed the draft behind the field's back, the field follows.
    pub(crate) fn reconcile_drafts(&mut self) {
        let Some(id) = self.active_id() else { return };
        let model = self.model.drafts.get(&id).cloned().unwrap_or_default();
        let d = self.drafts.entry(id).or_default();
        if d.synced != model {
            d.edit.replace_text(&model);
            let end = d.edit.text.len();
            d.edit.anchor = end;
            d.edit.focus = end;
            d.synced = model;
        }
    }

    /// Send the draft: Enter, the Send button, Cmd+Enter or the Steer button.
    pub fn send(&mut self, how: SendHow) {
        let Some(session_id) = self.active_id() else { return };
        self.close_popover();
        // The theme and the pickers are the window's, not the gateway's. (A queued prompt being
        // edited is text, never a command.)
        if queue::editing(&self.model, &session_id).is_none()
            && let Some(command) = slash::view_command(&self.model, &session_id)
        {
            return self.run_view_command(&session_id, command);
        }
        let input_id = self.new_id();
        self.dispatch(match how {
            SendHow::Default => Event::Send { session_id, input_id },
            SendHow::Queue => Event::SendQueued { session_id, input_id },
            SendHow::Steer => Event::Steer { session_id, input_id },
        });
        self.reconcile_drafts();
    }

    /// Stop the running turn.
    pub fn stop(&mut self) {
        if let Some(session_id) = self.active_id() {
            self.dispatch(Event::Interrupt { session_id });
        }
    }

    /// Files dropped on the composer.
    pub fn attach_paths(&mut self, paths: &[PathBuf]) {
        if let Some(session_id) = self.active_id() {
            self.attach_paths_to(&session_id, paths);
        }
    }

    /// Files for the next message of `session_id`: the session the dialog was opened for, not the
    /// one on screen when the user finally chooses.
    pub fn attach_paths_to(&mut self, session_id: &str, paths: &[PathBuf]) {
        let session_id = session_id.to_owned();
        let items = paths
            .iter()
            .map(|p| AttachItem { id: self.new_id(), source: Source::Path(p.to_string_lossy().into_owned()) })
            .collect();
        self.dispatch(Event::Attach { session_id, items });
    }

    /// An image pasted from the clipboard (PNG bytes).
    pub fn attach_image(&mut self, png: &[u8]) {
        let Some(session_id) = self.active_id() else { return };
        let item = AttachItem {
            id: self.new_id(),
            source: Source::Bytes { name: "pasted-image.png".into(), bytes: png.to_vec() },
        };
        self.dispatch(Event::Attach { session_id, items: vec![item] });
    }

    /// The system's file dialog, for files to attach to the session on screen.
    pub fn choose_files(&mut self, tx: &mut Tx) {
        let Some(session_id) = self.active_id() else { return };
        self.attach_error = None;
        let options = FileDialogOptions { title: t!(self, "attach.choose_title").to_owned(), ..Default::default() };
        tx.open_files(options, move |s: &mut App, result, _: &mut Tx| match result {
            Ok(Some(paths)) => s.attach_paths_to(&session_id, &paths),
            Ok(None) => {}
            Err(why) => s.attach_error = Some(Text::raw(why.0)),
        });
    }

    /// What the field does with a paste: an image or files become attachments, a large text is an
    /// attachment too, a link is written as a reference; anything else the field pastes itself.
    fn paste(&mut self, content: &ClipboardContent) -> bool {
        if let Some(image) = content.image() {
            self.attach_image(image.png());
            return true;
        }
        if !content.files().is_empty() {
            self.attach_paths(content.files());
            return true;
        }
        let pasted = content.text();
        if pasted.is_empty() {
            return false;
        }
        let Some(session_id) = self.active_id() else { return false };
        if is_large_paste(pasted) {
            let id = self.new_id();
            self.dispatch(Event::Compose(ComposeEvent::PasteText { session_id, id, text: pasted.to_owned() }));
            return true;
        }
        let linked = crate::paste::linkify(pasted);
        if linked == pasted {
            return false;
        }
        self.draft_mut().insert(&linked);
        self.draft_changed();
        true
    }

    /// A command the window carries out: the draft is cleared the way a send clears it.
    fn run_view_command(&mut self, session_id: &str, command: ViewCommand) {
        self.dispatch(Event::DraftChanged { session_id: session_id.to_owned(), text: String::new() });
        self.reconcile_drafts();
        match command {
            ViewCommand::Skin(arg) => {
                let text = self.skin(&arg);
                self.dispatch(Event::Compose(ComposeEvent::Say { session_id: session_id.to_owned(), text }));
            }
            ViewCommand::Model => self.open_model_menu(Menu::Model),
            ViewCommand::Resume(query) => self.open_resume(&query),
        }
    }

    /// `/skin [list|next|light|dark]`: the window's theme (it is not kept between runs yet).
    fn skin(&mut self, arg: &str) -> Text {
        const SKINS: [&str; 2] = ["light", "dark"];
        let names = SKINS.join(", ");
        let current = if self.dark { SKINS[1] } else { SKINS[0] };
        let choice = match arg.trim().to_lowercase().as_str() {
            "" | "list" => return msg!("skin.list", names = names, current = current).into(),
            "next" => SKINS[usize::from(!self.dark)].to_owned(),
            other => other.to_owned(),
        };
        match SKINS.iter().position(|s| *s == choice) {
            Some(i) => {
                self.dark = i == 1;
                msg!("skin.set", name = choice).into()
            }
            None => msg!("skin.unknown", name = choice, names = names).into(),
        }
    }

    /// Open a queued prompt in the field (the newest the gateway lets be edited when `None`).
    pub fn edit_queued(&mut self, admission_id: Option<String>) {
        let Some(session_id) = self.active_id() else { return };
        self.close_popover();
        self.dispatch(Event::Compose(ComposeEvent::EditQueued { session_id, admission_id }));
        self.reconcile_drafts();
        self.focus_wanted = Some("composer".into());
    }

    pub fn cancel_queue_edit(&mut self) {
        if let Some(session_id) = self.active_id() {
            self.dispatch(Event::Compose(ComposeEvent::CancelQueueEdit { session_id }));
            self.reconcile_drafts();
        }
    }

    pub fn move_queued_to_back(&mut self, admission_id: &str) {
        let Some(session_id) = self.active_id() else { return };
        let submission_id = self.new_id();
        self.dispatch(Event::Compose(ComposeEvent::MoveQueuedToBack {
            session_id,
            admission_id: admission_id.to_owned(),
            submission_id,
        }));
    }

    /// Up, Down, Cmd+Shift+K and Esc of the field when no popover is open. Whether the key was
    /// taken.
    fn walk_key(&mut self, ev: &KeyEvent) -> bool {
        let Some(id) = self.active_id() else { return false };
        let plain = !(ev.mods.shift || ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.logo);
        let editing = queue::editing(&self.model, &id).is_some();
        let event = match ev.key {
            Key::Escape if editing => ComposeEvent::CancelQueueEdit { session_id: id },
            Key::Up if plain && editing => ComposeEvent::StepQueueEdit { session_id: id, newer: false },
            Key::Down if plain && editing => ComposeEvent::StepQueueEdit { session_id: id, newer: true },
            // An empty field with a queued prompt: open the newest for editing, as Electron's pencil.
            Key::Up if plain && !self.draft_has_text() && self.newest_editable(&id) => {
                ComposeEvent::EditQueued { session_id: id, admission_id: None }
            }
            // A typed draft is not taken away by Up: it only walks once it is walking.
            Key::Up if plain && (!self.draft_has_text() || history::browsing(&self.model, &id)) => {
                ComposeEvent::HistoryOlder { session_id: id }
            }
            Key::Down if plain && history::browsing(&self.model, &id) => ComposeEvent::HistoryNewer { session_id: id },
            _ if ev.is_command('k') && ev.mods.shift && !ev.mods.alt => ComposeEvent::TakeNextQueued { session_id: id },
            _ => return false,
        };
        self.dispatch(Event::Compose(event));
        self.reconcile_drafts();
        true
    }

    fn newest_editable(&self, session_id: &str) -> bool {
        self.model
            .session(session_id)
            .is_some_and(|o| o.queue().iter().any(|q| queue::can_edit(&self.model, session_id, &q.admission_id)))
    }

    /// The completions on offer for the token being typed.
    pub fn completions(&self) -> &[CompletionItem] {
        let (Some(id), Some(_)) = (self.model.active_session.as_deref(), self.trigger.as_ref()) else { return &[] };
        self.model.composers.get(id).and_then(|c| c.completion.as_ref()).map_or(&[], |c| c.items.as_slice())
    }

    pub fn popover_open(&self) -> bool {
        !self.completions().is_empty()
    }

    /// Take completion `index` into the draft.
    pub fn accept_completion(&mut self, index: usize) {
        let (Some(id), Some(trigger)) = (self.active_id(), self.trigger.clone()) else { return };
        let Some(item) = self.completions().get(index).cloned() else { return };
        let replace_from =
            self.model.composers.get(&id).and_then(|c| c.completion.as_ref()).and_then(|c| c.replace_from);
        let d = self.drafts.entry(id).or_default();
        let (text, caret) = accept(&d.edit.text, d.edit.focus, &trigger, &item, replace_from);
        d.edit.replace_text(&text);
        d.edit.anchor = caret;
        d.edit.focus = caret;
        // A click on the popover took the focus: typing goes on in the field.
        d.edit.focused = true;
        // Accepting is typing: the model's draft follows, and a folder lists its children next.
        self.trigger = None;
        self.draft_changed();
    }

    /// A key the composer's field offers before it edits: the popover's, Cmd+Enter, Esc.
    fn composer_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let n = self.completions().len();
        if self.popover_open() {
            match ev.key {
                Key::Down => {
                    self.pick = (self.pick + 1) % n;
                    self.moved = true;
                    return true;
                }
                Key::Up => {
                    self.pick = (self.pick + n - 1) % n;
                    self.moved = true;
                    return true;
                }
                Key::Tab if !ev.mods.shift => {
                    self.accept_completion(self.pick.min(n - 1));
                    return true;
                }
                Key::Enter if !ev.mods.shift && !ev.mods.cmd && self.enter_accepts() => {
                    self.accept_completion(self.pick.min(n - 1));
                    return true;
                }
                Key::Escape => {
                    self.close_popover();
                    return true;
                }
                _ => {}
            }
        }
        if self.walk_key(ev) {
            return true;
        }
        match ev.key {
            // Something waits for an answer and nothing is typed: Tab goes to it. It is never
            // Enter that answers it, so a message sent with Enter cannot approve a command.
            Key::Tab if !ev.mods.shift && !ev.mods.cmd && !self.draft_has_text() => match self.prompt_focus_key() {
                Some(key) => {
                    tx.focus(key, true);
                    true
                }
                None => false,
            },
            Key::Enter if ev.mods.cmd => {
                self.send(SendHow::Queue);
                true
            }
            // A turn parked on a question or an approval is not stopped with Esc (Electron: only
            // when it is not waiting for input): Reject or Skip is how it moves on.
            Key::Escape if self.active().is_some_and(|o| o.running && !self.model.needs_you(&o.session_id)) => {
                self.stop();
                true
            }
            // Escape is the field's while a card waits: unhandled it would drop the focus, and then
            // Enter, which answers a card only when nothing has the focus, would run a command the
            // user did not mean to run.
            Key::Escape if self.active().is_some_and(|o| self.model.needs_you(&o.session_id)) => true,
            _ => false,
        }
    }

    fn draft_has_text(&self) -> bool {
        self.model
            .active_session
            .as_ref()
            .and_then(|id| self.drafts.get(id))
            .is_some_and(|d| !d.edit.text.trim().is_empty())
    }

    /// A slash command's argument is free text: Enter sends it unless the user chose an item.
    fn enter_accepts(&self) -> bool {
        match self.trigger.as_ref() {
            Some(t) if t.kind == CompletionKind::Slash => {
                if !t.query.contains(char::is_whitespace) {
                    return true;
                }
                let mode =
                    self.model.active_session.as_deref().and_then(|id| slash::argument_mode(&self.model, id, &t.query));
                match mode {
                    // Prose: Enter sends it, unless the user chose an item.
                    Some(ArgMode::Text) => self.moved,
                    Some(ArgMode::Options) => true,
                    Some(ArgMode::Mixed) | None => self.moved || self.completion_replace_from().is_some(),
                }
            }
            _ => true,
        }
    }

    fn completion_replace_from(&self) -> Option<usize> {
        let id = self.model.active_session.as_deref()?;
        self.model.composers.get(id)?.completion.as_ref()?.replace_from
    }

    /// The mode a text sent now would use: what the Send button says.
    fn busy_mode(&self, open: &OpenSession) -> Option<BusyMode> {
        match self.model.busy_modes.get(&open.session_id) {
            Some(BusyLoad::Loaded(mode)) => Some(*mode),
            _ => None,
        }
    }
}

/// What the main button does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    Send,
    /// Save the queued prompt open in the field.
    Save,
    Queue,
    Redirect,
    Steer,
    Stop,
}

impl Primary {
    pub fn label(self, s: &App) -> &'static str {
        match self {
            Primary::Send => t!(s, "composer.send"),
            Primary::Save => t!(s, "queue.save"),
            Primary::Queue => t!(s, "composer.queue"),
            Primary::Redirect => t!(s, "composer.redirect"),
            Primary::Steer => t!(s, "composer.steer"),
            Primary::Stop => t!(s, "composer.stop"),
        }
    }
}

/// The main button for the open session: Send when idle; while a turn runs, Stop with nothing
/// typed, else what the busy mode makes of a text (a queue for attachments).
pub fn primary(s: &App, open: &OpenSession, has_text: bool, has_attachments: bool) -> Primary {
    if queue::editing(&s.model, &open.session_id).is_some() {
        return Primary::Save;
    }
    if !open.running {
        return Primary::Send;
    }
    if !has_text && !has_attachments {
        return Primary::Stop;
    }
    // With attachments, or while something waits for an answer, a message is queued.
    if has_attachments || s.model.needs_you(&open.session_id) {
        return Primary::Queue;
    }
    match s.busy_mode(open) {
        Some(BusyMode::Interrupt) => Primary::Redirect,
        Some(BusyMode::Steer) => Primary::Steer,
        Some(BusyMode::Queue) | None => Primary::Queue,
    }
}

pub(crate) fn action(key: &str, label: &str, dark: bool, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    let t = tok::theme(dark);
    let mut b = el()
        .key(key.to_owned())
        .role("button")
        .label(label)
        .focusable(enabled)
        .press_on_return()
        .px(14.0)
        .h(30.0)
        .radius(8.0)
        .center()
        .fill(if enabled { t.control_off } else { t.card })
        .child(text(label).color(if enabled { t.text } else { t.text_secondary }));
    if enabled {
        b = b.hover_fill(t.hover).on_press(press);
    } else {
        b = b.disabled(true);
    }
    b
}

/// A quiet button whose press needs the frame's `Tx` (the file dialog is shown through it): it
/// takes little room, so it never pushes Send out of a narrow window.
fn action_tx(key: &str, label: &str, help: &str, dark: bool, press: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    let t = tok::theme(dark);
    el().key(key.to_owned())
        .role("button")
        .label(help)
        .focusable(true)
        .press_on_return()
        .px(8.0)
        .h(30.0)
        .radius(8.0)
        .center()
        .hover_fill(t.hover)
        .focus_fill(t.hover)
        .on_press_tx(press)
        .help(help)
        .child(text(label).color(t.text_secondary))
}

fn chips(s: &App, open: &OpenSession) -> Option<El> {
    let t = tok::theme(s.dark);
    let composer = s.model.composers.get(&open.session_id).filter(|c| !c.attachments.is_empty())?;
    let mut bar =
        row().key("attachments").role("group").label(t!(s, "composer.attachments")).w_full().gap(8.0).flex_wrap();
    for a in &composer.attachments {
        let (state, color) = match &a.state {
            AttachState::Reading => (t!(s, "attach.reading").to_owned(), t.text_secondary),
            AttachState::Staging => (t!(s, "attach.uploading").to_owned(), t.text_secondary),
            AttachState::Ready => (String::new(), t.text_secondary),
            AttachState::Failed(why) => (s.say(why), tok::accent(2, s.dark)),
        };
        let icon = if a.kind == AttachKind::Image { "🖼" } else { "📄" };
        // A pasted text is "Pasted text (12,345 characters)", not the file name it is staged under.
        let shown = match a.pasted {
            Some(chars) => tn!(s, "attach.pasted", chars as u64),
            None => a.name.clone(),
        };
        let (id, name) = (a.id.clone(), shown.clone());
        let label = if state.is_empty() { shown.clone() } else { tf!(s, "attach.label", name = shown, state = state) };
        let session = open.session_id.clone();
        let mut reason = text(state.clone()).truncate().min_w(0.0).shrink().font(type_::LABEL).color(color);
        if !state.is_empty() {
            reason = reason.help_when_truncated(state);
        }
        bar = bar.child(
            row()
                .key(format!("attachment-{}", a.id))
                .role("group")
                .label(label.clone())
                .px(8.0)
                .h(28.0)
                .radius(14.0)
                .gap(6.0)
                .items_center()
                .fill(t.control_off)
                // A chip never runs past the bar: the name and a long failure reason give way (the
                // reason in full is the chip's label and the reason's tooltip), the ✕ stays.
                .min_w(0.0)
                .shrink()
                .child(text(format!("{icon} {name}")).truncate().font(type_::LABEL).color(t.text)) // i18n-ok: an icon and a file name
                .child(reason)
                .child(link(format!("remove-attachment-{id}"), "✕", s.dark, move |s| {
                    s.dispatch(Event::RemoveAttachment { session_id: session.clone(), id: id.clone() });
                }))
                .help(tf!(s, "attach.remove", name = name)),
        );
    }
    Some(bar)
}

/// The session's queue (what the gateway holds behind the running turn, from any client): each
/// prompt can be withdrawn, handed to the running turn as a steer when the gateway offers that for
/// it, or, if its turn was lost in a restart, discarded. The row that is running now is no queue row.
fn queue_panel(s: &App, open: &OpenSession) -> Option<El> {
    let t = tok::theme(s.dark);
    let rows: Vec<_> = open.queue().into_iter().filter(|q| q.status != "started").collect();
    if rows.is_empty() {
        return None;
    }
    let lost = rows.iter().any(|q| q.status == "unknown");
    let title = if lost {
        tn!(s, "composer.queued_paused", rows.len() as u64)
    } else {
        tn!(s, "composer.queued", rows.len() as u64)
    };
    let mut panel = col().key("queue").role("group").label(title.clone()).w_full().gap(4.0).child(muted(title, s.dark));
    let editable: Vec<bool> =
        rows.iter().map(|q| queue::can_edit(&s.model, &open.session_id, &q.admission_id)).collect();
    let open_edit = queue::editing(&s.model, &open.session_id).map(|e| e.admission_id.clone());
    for (at, q) in rows.into_iter().enumerate() {
        let (session, admission) = (open.session_id.clone(), q.admission_id.clone());
        let being_edited = open_edit.as_deref() == Some(q.admission_id.as_str());
        let shown: String = q.text.chars().take(120).collect();
        let mut line = row()
            .key(format!("queue-row-{}", q.admission_id))
            .role("group")
            .label(shown.clone())
            .w_full()
            .px(10.0)
            .py(4.0)
            .gap(8.0)
            .items_center()
            .radius(8.0)
            .fill(if being_edited { t.hover } else { t.control_off })
            .child(text(shown).truncate().font(type_::LABEL).color(t.text).grow(1.0));
        if q.status == "unknown" {
            line = line
                .child(text(t!(s, "composer.turn_lost")).font(type_::LABEL).color(tok::accent(2, s.dark)))
                .child(link(format!("discard-lost-{admission}"), t!(s, "composer.discard"), s.dark, move |s| {
                    s.dispatch(Event::ResolveUnknown { session_id: session.clone(), admission_id: admission.clone() });
                }));
        } else {
            // What the gateway lets be done with the row: edit it in the field (`replace`), and
            // send it to the back when another that can be moved follows it.
            if editable[at] && !being_edited {
                let id = q.admission_id.clone();
                line = line.child(link(format!("edit-queued-{id}"), t!(s, "queue.edit"), s.dark, move |s| {
                    s.edit_queued(Some(id.clone()));
                }));
                if editable[at + 1..].iter().any(|e| *e) {
                    let id = q.admission_id.clone();
                    line = line.child(link(format!("move-back-{id}"), t!(s, "queue.move_back"), s.dark, move |s| {
                        s.move_queued_to_back(&id);
                    }));
                }
            }
            if q.controls.iter().any(|c| c == "steer") {
                let (session, admission) = (open.session_id.clone(), q.admission_id.clone());
                line = line.child(link(
                    format!("steer-queued-{admission}"),
                    t!(s, "composer.steer_now"),
                    s.dark,
                    move |s| {
                        s.dispatch(Event::SteerQueued { session_id: session.clone(), admission_id: admission.clone() });
                    },
                ));
            }
            line = line.child(link(format!("cancel-queued-{admission}"), t!(s, "composer.cancel"), s.dark, move |s| {
                s.dispatch(Event::CancelQueued { session_id: session.clone(), admission_id: admission.clone() });
            }));
        }
        panel = panel.child(line);
    }
    Some(panel)
}

fn placeholder(s: &App) -> &'static str {
    match s.model.status {
        Some(Status::Ready) => t!(s, "composer.placeholder.ready"),
        _ => t!(s, "composer.placeholder.waiting"),
    }
}

/// The completion popover, anchored above the caret. It is a child of the window (its position is
/// in window coordinates, which is what the caret is in), not of the composer.
pub(crate) fn popover(s: &App, cx: &mut Cx<App>) -> Option<El> {
    if s.menu != Menu::Closed {
        return None;
    }
    let items = s.completions();
    if items.is_empty() {
        return None;
    }
    let t = tok::theme(s.dark);
    let caret = cx.caret("composer")?;
    let shown = items.len().min(POPOVER_ROWS);
    let first = s.pick.min(items.len() - 1).saturating_sub(POPOVER_ROWS - 1).min(items.len() - shown);
    // Commands and skills are listed under their own headings (the gateway tags each row); a list
    // of paths has none.
    let grouped = items.iter().any(|i| i.kind != ItemKind::Other);
    let heading_of = |kind: ItemKind| match kind {
        ItemKind::Skill => Some(t!(s, "composer.group.skills")),
        ItemKind::Command => Some(t!(s, "composer.group.commands")),
        ItemKind::Other => None,
    };
    let mut headings = 0;
    let mut before = None;
    for item in items.iter().skip(first).take(shown) {
        if grouped && before != Some(item.kind) && heading_of(item.kind).is_some() {
            headings += 1;
        }
        before = Some(item.kind);
    }
    let height = 8.0 + 30.0 * shown as f32 + HEADING_ROW * headings as f32;
    let mut list = col().key("completions").role("listbox").label(t!(s, "composer.suggestions")).gap(0.0).padding(4.0);
    let mut before = None;
    for (i, item) in items.iter().enumerate().skip(first).take(shown) {
        if grouped
            && before != Some(item.kind)
            && let Some(heading) = heading_of(item.kind)
        {
            list = list.child(
                text(heading)
                    .key(format!("completion-heading-{i}"))
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .px(8.0)
                    .h(HEADING_ROW),
            );
        }
        before = Some(item.kind);
        let on = i == s.pick.min(items.len() - 1);
        let hint = (!item.meta.is_empty()).then(|| item.meta.chars().take(48).collect::<String>());
        let mut line = row()
            .key(format!("completion-{i}"))
            .role("option")
            .label(item.display.clone())
            .checked(on)
            .px(8.0)
            .h(30.0)
            .radius(6.0)
            .gap(10.0)
            .items_center()
            .hover_fill(t.hover)
            .on_press(move |s: &mut App| s.accept_completion(i))
            .child(text(item.display.clone()).truncate().font(type_::LABEL).color(t.text));
        if on {
            line = line.fill(t.control_off);
        }
        if let Some(hint) = hint {
            line = line.child(text(hint).truncate().font(type_::LABEL).color(t.text_secondary));
        }
        list = list.child(line);
    }
    Some(
        el().key("completion-popover")
            .absolute(caret[0].max(8.0), (caret[1] - height - 8.0).max(0.0))
            .size(360.0, height)
            .radius(8.0)
            .fill(t.card)
            .child(list),
    )
}

/// The line above the field while a queued prompt is open in it: what it is, how it ends, and why
/// a save did not go through.
fn editing_bar(s: &App, edit: &queue::QueueEdit) -> El {
    let t = tok::theme(s.dark);
    let saving = edit.state == EditState::Saving;
    let mut bar = col().key("queue-edit").role("group").label(t!(s, "queue.editing")).w_full().gap(4.0).child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(
                text(if saving { t!(s, "queue.saving") } else { t!(s, "queue.editing") })
                    .wrap()
                    .min_w(0.0)
                    .font(type_::LABEL)
                    .color(t.text)
                    .grow(1.0),
            )
            .child(link("queue-stop-editing", t!(s, "queue.cancel_edit"), s.dark, |s| s.cancel_queue_edit())),
    );
    if let EditState::Failed(why) = &edit.state {
        let said = tf!(s, "queue.failed", why = s.say(why));
        bar = bar.child(
            row()
                .key("queue-edit-error")
                .role("alert")
                .label(said.clone())
                .gap(8.0)
                .items_center()
                .child(dot(tok::accent(2, s.dark)))
                .child(text(said).wrap().font(type_::LABEL).color(t.text).grow(1.0)),
        );
    }
    bar
}

/// The composer for the open session.
pub fn view(s: &App, open: &OpenSession) -> El {
    let t = tok::theme(s.dark);
    let empty = TextEdit::default();
    let edit = s.drafts.get(&open.session_id).map_or(&empty, |d| &d.edit);
    let has_text = !edit.text.trim().is_empty();
    let composer = s.model.composers.get(&open.session_id);
    let has_attachments = composer.is_some_and(|c| c.attachments.iter().any(|a| a.state == AttachState::Ready));
    let primary = primary(s, open, has_text, has_attachments);
    let hold = held(&s.model, &open.session_id);
    let saving = queue::editing(&s.model, &open.session_id).is_some_and(|e| e.state == EditState::Saving);
    let can_send = match primary {
        Primary::Stop => true,
        Primary::Save => has_text && !saving,
        _ => (has_text || has_attachments) && hold.is_none(),
    };

    let field = text_input(edit, type_::BODY)
        .key("composer")
        .label(t!(s, "composer.label"))
        .placeholder(placeholder(s), t.text_secondary)
        .w_full()
        .min_h(44.0)
        .max_h(200.0)
        .padding(12.0)
        .radius(12.0)
        .fill(t.card)
        .color(t.text)
        .on_edit(|s: &mut App| s.draft_mut())
        .on_input_change(|s: &mut App, _| s.draft_changed())
        .on_submit(|s: &mut App, _| s.send(SendHow::Default))
        .on_input_key(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| s.composer_key(ev, tx))
        .on_input_paste(|s: &mut App, content: &ClipboardContent, _| s.paste(content))
        .on_drop_files(|s: &mut App, paths: &[PathBuf], _| s.attach_paths(paths));

    // In a window too short for the transcript's least height plus a card and the field, the bar
    // scrolls (the card first, the field at its end) rather than squeezing the transcript away.
    let mut out = col()
        .key("composer-bar")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .px(16.0)
        .py(12.0)
        .gap(8.0);
    // What waits on the user comes first: it blocks the turn.
    if let Some(card) = crate::prompts::view(s, open) {
        out = out.child(card);
    }
    if let Some(why) = &open.control_error {
        out = out.child(
            row()
                .key("control-error")
                .role("alert")
                .label(s.say(why))
                .gap(8.0)
                .items_center()
                .child(dot(tok::accent(2, s.dark)))
                .child(text(s.say(why)).wrap().font(type_::LABEL).color(t.text).grow(1.0)),
        );
    }
    if let Some(queue) = queue_panel(s, open) {
        out = out.child(queue);
    }
    if let Some(chips) = chips(s, open) {
        out = out.child(chips);
    }
    if let Some(why) = &s.attach_error {
        out = out.child(
            row()
                .key("attach-error")
                .role("alert")
                .label(s.say(why))
                .gap(8.0)
                .items_center()
                .child(dot(tok::accent(2, s.dark)))
                .child(text(s.say(why)).wrap().font(type_::LABEL).color(t.text).grow(1.0)),
        );
    }
    if let Some(edit) = queue::editing(&s.model, &open.session_id) {
        out = out.child(editing_bar(s, edit));
    }
    out = out.child(field);

    let hint = match hold {
        _ if queue::editing(&s.model, &open.session_id).is_some() => t!(s, "queue.hint"),
        Some(Held::Attachments) => t!(s, "composer.hint.attachments"),
        Some(Held::BusyMode) => t!(s, "composer.hint.busy_mode"),
        None if s.model.needs_you(&open.session_id) => t!(s, "composer.hint.needs_you"),
        None if open.running => t!(s, "composer.hint.running"),
        None => t!(s, "composer.hint.idle"),
    };
    let mut buttons = row().gap(8.0).items_center();
    buttons =
        buttons.child(action_tx("attach", t!(s, "attach.choose"), t!(s, "attach.choose_help"), s.dark, |s, tx| {
            s.choose_files(tx)
        }));
    // Steer is a button of its own while another mode is the default, for a text-only message.
    let waiting = s.model.needs_you(&open.session_id);
    if open.running
        && has_text
        && !has_attachments
        && !waiting
        && s.busy_mode(open) != Some(BusyMode::Steer)
        && hold.is_none()
    {
        buttons = buttons.child(action("steer", t!(s, "composer.steer"), s.dark, true, |s| s.send(SendHow::Steer)));
    }
    let press = move |s: &mut App| match primary {
        Primary::Stop => s.stop(),
        _ => s.send(SendHow::Default),
    };
    buttons = buttons.child(action("send", primary.label(s), s.dark, can_send, press));
    // On a narrow window the buttons go under the hint rather than past the edge.
    out = out
        .child(row().w_full().gap(8.0).items_center().flex_wrap().child(muted(hint, s.dark).grow(1.0)).child(buttons));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> CompletionItem {
        CompletionItem { text: text.into(), display: text.into(), meta: String::new(), kind: ItemKind::Other }
    }

    #[test]
    fn the_token_before_the_caret_picks_what_to_complete() {
        let at = |text: &str| detect_trigger(text, text.len());
        assert_eq!(
            at("lihat @src/ma"),
            Some(Trigger { kind: CompletionKind::Path, start: 6, query: "@src/ma".into() })
        );
        assert_eq!(at("@"), Some(Trigger { kind: CompletionKind::Path, start: 0, query: "@".into() }));
        assert_eq!(at("/he"), Some(Trigger { kind: CompletionKind::Slash, start: 0, query: "/he".into() }));
        // A command's argument stage keeps asking with the whole text.
        assert_eq!(at("/model gp").map(|t| t.query), Some("/model gp".into()));
        // Nothing to complete: prose, an email, a slash that is not first, a second line.
        assert_eq!(at("halo dunia"), None);
        assert_eq!(at("a@b.com sudah"), None);
        assert_eq!(at("lihat /tmp"), None);
        assert_eq!(at("/help\nlalu"), None);
        // The caret decides: text after it is not the token.
        assert_eq!(detect_trigger("@sr dan lainnya", 3).map(|t| t.query), Some("@sr".into()));
        // Not inside a character.
        assert!(detect_trigger("é@x", 1).is_none());
    }

    #[test]
    fn accepting_replaces_the_token_and_enters_folders() {
        let path = |text: &str, it: &str| {
            let t = detect_trigger(text, text.len()).expect("a trigger");
            accept(text, text.len(), &t, &item(it), None)
        };
        assert_eq!(path("lihat @sr", "@file:src/main.rs"), ("lihat @file:src/main.rs ".to_owned(), 24));
        // A folder: no space, so its children are listed next.
        assert_eq!(path("@sr", "@folder:src/").0, "@folder:src/");
        // A command replaces the whole token, with a space after.
        let t = detect_trigger("/he", 3).expect("slash");
        assert_eq!(accept("/he", 3, &t, &item("help"), None), ("/help ".to_owned(), 6));
        // An argument replaces what follows the command (`replace_from`).
        let t = detect_trigger("/model gp", 9).expect("slash");
        assert_eq!(accept("/model gp", 9, &t, &item("gpt-5"), Some(7)).0, "/model gpt-5 ");
        // Text after the caret stays, and no second space is added before whitespace.
        let t = detect_trigger("@sr ke", 3).expect("path");
        assert_eq!(accept("@sr ke", 3, &t, &item("@file:src"), None).0, "@file:src ke");
    }
}
