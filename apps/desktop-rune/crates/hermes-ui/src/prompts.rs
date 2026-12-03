//! The cards for what waits on the user: an approval to run a command, a question (clarify), a
//! sudo password, a secret. One card shows at a time (the first waiting), above the composer, with
//! a note of how many more wait. What each answer says is `hermes_model::prompts`'s.
//!
//! - **Approval**: the command and what it does; only the choices the gateway lists: Run, Allow
//!   this session, Always allow… (which asks again before it is sent), Reject.
//! - **Clarify**: the question; its choices (one, or several when it is multi-select) and a free
//!   "Other" answer; Send answer, or Skip (an empty answer, recorded by the gateway as skipped).
//! - **Sudo / secret / install**: the value goes into a hidden field and nowhere else (a Rune
//!   `secure` field: masked, no undo, no copy, wiped when dropped); Cancel and Esc reply with an
//!   empty value, never with nothing.
//!
//! Everything is reachable with the keyboard: the controls are focusable in order and Enter presses
//! the focused one. The card never takes the focus by itself (Enter in a message field must never
//! approve a command); Tab in an empty message field moves to it ([`App::prompt_focus_key`]),
//! and a hidden field is focused from the moment its request waits, since the user is asked to
//! type into it.

use crate::App;
use crate::composer::action;
use crate::widgets::{dot, muted};
use hermes_model::prompts::{self, Approval, Choice, Clarify, RequestKind, bare_choice, recommended};
use hermes_model::{Event, OpenSession, Prompt, Request};
use rune::tok::{self, type_};
use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, col, el, row, text, text_input};
use std::collections::BTreeMap;

/// How long a card that has just come in ignores presses. What waits on the user can change under
/// their pointer (the next approval takes the place of the one just answered, with the same
/// buttons), and a double click or a click meant for something else must never answer a command
/// the person has not read.
pub const SETTLE_S: f64 = 0.6;

/// The tallest the command being approved grows before it scrolls: the whole command is always
/// there to read, however long (a tail hidden by a cut would be a way to approve what was not seen).
const COMMAND_MAX_HEIGHT: f32 = 180.0;

/// What the cards hold between frames: the open confirmation, what is picked or typed in a
/// question, the hidden fields. Entries leave with the prompt (a hidden field is wiped on drop).
#[derive(Default)]
pub struct PromptUi {
    /// The approval whose "Always allow…" awaits its confirmation.
    pub confirm_always: Option<String>,
    /// Clarify picks by prompt id.
    pub picks: BTreeMap<String, Vec<String>>,
    /// Clarify "Other" answers by prompt id.
    pub other: BTreeMap<String, TextEdit>,
    /// Sudo and secret fields by request id.
    pub secrets: BTreeMap<String, TextEdit>,
}

/// The card at the front and since when it has been (on the app's clock).
#[derive(Clone, Debug, PartialEq)]
pub struct FrontCard {
    pub id: String,
    pub since: f64,
    /// The hidden field was given the focus (once per card).
    pub focused: bool,
}

impl PromptUi {
    /// Keep only what a prompt or request still waiting owns.
    pub(crate) fn retain(&mut self, prompts: &[&str], requests: &[&str]) {
        if self.confirm_always.as_deref().is_some_and(|p| !prompts.contains(&p)) {
            self.confirm_always = None;
        }
        self.picks.retain(|id, _| prompts.contains(&id.as_str()));
        self.other.retain(|id, _| prompts.contains(&id.as_str()));
        self.secrets.retain(|id, _| requests.contains(&id.as_str()));
    }
}

impl App {
    /// The prompts and requests that wait, for the housekeeping of [`PromptUi`].
    pub(crate) fn prune_prompt_ui(&mut self) {
        // A hidden field that has the focus and is about to go: Rune would hand the focus to the
        // message field, and the rest of what the user is typing would land there. The focus is
        // dropped instead ([`App::drive`]).
        let live: Vec<&str> = self.model.requests.iter().map(|r| r.id.as_str()).collect();
        if self.prompt_ui.secrets.iter().any(|(id, edit)| edit.focused && !live.contains(&id.as_str())) {
            self.blur_wanted = true;
        }
        let prompts: Vec<&str> =
            self.model.open.values().flat_map(|o| o.prompts.iter().map(|p| p.prompt_id.as_str())).collect();
        let requests: Vec<&str> = self.model.requests.iter().map(|r| r.id.as_str()).collect();
        self.prompt_ui.retain(&prompts, &requests);
        // A hidden field exists, with the focus, from the moment its request waits.
        let typed: Vec<String> =
            self.model.requests.iter().filter(|r| r.kind().is_some()).map(|r| r.id.clone()).collect();
        for id in typed {
            self.secret_mut(&id);
        }
    }

    pub fn answer_approval(&mut self, session_id: &str, prompt_id: &str, choice: Choice) {
        if !self.card_settled() {
            return;
        }
        self.prompt_ui.confirm_always = None;
        self.dispatch(Event::AnswerApproval {
            session_id: session_id.to_owned(),
            prompt_id: prompt_id.to_owned(),
            choice: choice.wire().to_owned(),
        });
    }

    pub fn ask_always(&mut self, prompt_id: &str) {
        if !self.card_settled() {
            return;
        }
        self.prompt_ui.confirm_always = Some(prompt_id.to_owned());
    }

    pub fn cancel_always(&mut self) {
        self.prompt_ui.confirm_always = None;
    }

    /// Pick (or unpick, in a multi-select) a choice of a question.
    pub fn pick(&mut self, prompt_id: &str, choice: &str, multi: bool) {
        if !self.card_settled() {
            return;
        }
        let picks = self.prompt_ui.picks.entry(prompt_id.to_owned()).or_default();
        match (picks.iter().position(|c| c == choice), multi) {
            (Some(i), true) => {
                picks.remove(i);
            }
            (None, true) => picks.push(choice.to_owned()),
            (_, false) => *picks = vec![choice.to_owned()],
        }
    }

    pub(crate) fn other_mut(&mut self, prompt_id: &str) -> &mut TextEdit {
        self.prompt_ui.other.entry(prompt_id.to_owned()).or_default()
    }

    /// Answer the question (`skip`: with nothing, which the gateway records as skipped).
    pub fn answer_clarify(&mut self, session_id: &str, prompt_id: &str, skip: bool) {
        if !self.card_settled() {
            return;
        }
        let Some(clarify) = self
            .model
            .session(session_id)
            .and_then(|o| o.prompts.iter().find(|p| p.prompt_id == prompt_id))
            .and_then(Prompt::clarify)
        else {
            return;
        };
        let answer = if skip {
            String::new()
        } else {
            let picks = self.prompt_ui.picks.get(prompt_id).cloned().unwrap_or_default();
            let other = self.prompt_ui.other.get(prompt_id).map(|e| e.text.clone()).unwrap_or_default();
            prompts::clarify_answer(&clarify, &picks, &other)
        };
        // Nothing picked or typed is "skip", which is its own button: Enter in an empty field is not it.
        if answer.is_empty() && !skip {
            return;
        }
        self.dispatch(Event::AnswerClarify {
            session_id: session_id.to_owned(),
            prompt_id: prompt_id.to_owned(),
            answer,
        });
    }

    /// The hidden field of a request. It is made unfocused: it takes the focus only through
    /// [`App::tick`] (when nothing else is being typed into) or by the user's own Tab or click, so
    /// it can never receive keys meant for a message.
    pub(crate) fn secret_mut(&mut self, request_id: &str) -> &mut TextEdit {
        self.prompt_ui.secrets.entry(request_id.to_owned()).or_insert_with(|| TextEdit::default().secure())
    }

    /// Send the typed value, or (`cancel`) an empty one. The field is dropped, which wipes it.
    pub fn submit_secret(&mut self, request_id: &str, cancel: bool) {
        if !self.card_settled() {
            return;
        }
        let value = match self.prompt_ui.secrets.get(request_id) {
            Some(edit) if !cancel => edit.text.clone(),
            _ => String::new(),
        };
        // Nothing typed is a cancel only when the user cancels: Enter on an empty field sends nothing.
        if cancel || !value.is_empty() {
            self.prompt_ui.secrets.remove(request_id);
            self.dispatch(Event::AnswerRequest { request_id: request_id.to_owned(), value: prompts::reply(&value) });
        }
    }

    /// One turn of the app's loop, given the clock and the frame's `Tx`: what the port reported is
    /// applied, the clock moves on, and the focus is dropped where it must not move on its own.
    /// Whether anything changed on screen.
    pub fn drive(&mut self, now: f64, tx: &mut rune::Tx) -> bool {
        let title = self.window_title();
        if self.window_title != title {
            self.window_title = title.clone();
            tx.set_title(title);
        }
        self.sync_bot_search();
        let polled = self.poll();
        let (ticked, wake) = self.tick(now);
        if let Some(due) = wake {
            // A card that has just come in settles at a known time: wake then.
            tx.wake_at(due);
        }
        if std::mem::take(&mut self.blur_wanted) {
            tx.blur();
        }
        if let Some(key) = self.focus_wanted.take() {
            tx.focus(key, false);
        }
        polled || ticked
    }

    /// The app's clock moves on. Returns whether something changed on screen and when to be woken
    /// next (a card that has just come in settles at a known time). The card at the front is
    /// noticed here, which starts its settle time; and a hidden field is given the focus once its
    /// card has settled, if nothing else is being typed into: the focus is dropped from the message
    /// fields first, so what the user was typing does not end up in it.
    pub fn tick(&mut self, now: f64) -> (bool, Option<f64>) {
        self.clock = now;
        let mut changed = false;
        // A dialog that has just come up settles at a known time too: wake then, so its yes does
        // not wait for the pointer to move.
        let dialog_due = self.dialog_since.map(|since| since + SETTLE_S).filter(|due| now < *due);
        let sooner = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let front = self.front_id();
        if self.front_card.as_ref().map(|c| &c.id) != front.as_ref() {
            self.front_card = front.clone().map(|id| FrontCard { id, since: now, focused: false });
            changed = true;
        }
        let Some(card) = self.front_card.clone() else { return (changed, dialog_due) };
        let due = card.since + SETTLE_S;
        if now < due {
            return (changed, sooner(Some(due), dialog_due));
        }
        if !card.focused {
            if let Some(edit) = self.prompt_ui.secrets.get(&card.id)
                && !edit.focused
                && !self.message_field_focused()
            {
                for d in self.drafts.values_mut() {
                    d.edit.focused = false;
                }
                self.scratch.focused = false;
                self.secret_mut(&card.id).focused = true;
            }
            if let Some(c) = self.front_card.as_mut() {
                c.focused = true;
            }
            // The card's buttons come alive when it settles.
            changed = true;
        }
        (changed, dialog_due)
    }

    fn message_field_focused(&self) -> bool {
        self.scratch.focused || self.drafts.values().any(|d| d.edit.focused)
    }

    /// The id of the card at the front: a prompt of the open session's turn, else a typed request.
    fn front_id(&self) -> Option<String> {
        let open = self.active()?;
        match waiting(self, open).0? {
            Front::Prompt(p) => Some(p.prompt_id.clone()),
            Front::Request(r, _) => Some(r.id.clone()),
        }
    }

    /// Whether the card at the front has been there long enough to be pressed. Before the clock
    /// has ever run (a scene, a snapshot) there is nothing to wait for.
    pub fn card_settled(&self) -> bool {
        match (&self.front_card, self.front_id()) {
            (Some(card), Some(id)) if card.id == id => self.clock - card.since >= SETTLE_S,
            // A card the clock has not met yet is new: it is not settled.
            (Some(_), Some(_)) => false,
            _ => true,
        }
    }

    /// The card at the front changed (an answer sent, another one coming in): its settle time
    /// starts now, before anything else can press it. Only once the clock runs (a snapshot
    /// has nothing to wait for).
    pub(crate) fn note_front(&mut self) {
        if self.front_card.is_none() {
            return;
        }
        let front = self.front_id();
        if self.front_card.as_ref().map(|c| &c.id) != front.as_ref() {
            self.front_card = front.map(|id| FrontCard { id, since: self.clock, focused: false });
        }
    }
}

impl App {
    /// Enter and Escape for the card at the front, given to the window when nothing has the focus
    /// (Electron's `handleApprovalKey`): Enter runs a command once, Escape rejects it or skips a
    /// question or cancels a hidden-field request. Never a key typed in a field: a field, and a
    /// button that has the focus, take their own keys first, so an Enter in the message field sends
    /// the message and can never approve anything. Not while an input method composes, not with a
    /// modifier, and not when the key is held down (the next card would be answered by the same
    /// press). A card that has just come in ignores it ([`SETTLE_S`]), as it ignores a click.
    pub fn card_key(&mut self, ev: &KeyEvent, repeating: bool) -> bool {
        let plain = !(ev.mods.shift || ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.logo);
        if !plain || repeating || self.composing() || !matches!(ev.key, Key::Enter | Key::Escape) {
            return false;
        }
        // Only a card the user can see: on a Settings page, in a narrow window showing the list, or
        // under an overlay the card is not in front of anyone, and a key must not answer it.
        if !self.cards_in_view() {
            return false;
        }
        let Some(open) = self.active() else { return false };
        let session_id = open.session_id.clone();
        let (front, _, _) = waiting(self, open);
        let enter = ev.key == Key::Enter;
        // "Always allow…" asks again before it is sent: Escape is "no" to that question, not a
        // rejection of the command, and Enter is not a "yes" to it.
        if self.prompt_ui.confirm_always.is_some() && matches!(front, Some(Front::Prompt(_))) {
            if !enter {
                self.cancel_always();
            }
            return !enter;
        }
        match front {
            Some(Front::Prompt(p)) => {
                let prompt_id = p.prompt_id.clone();
                match (p.approval(), p.clarify()) {
                    (Some(a), _) => {
                        let wanted = if enter { Choice::Once } else { Choice::Deny };
                        if !a.choices.contains(&wanted) {
                            return false;
                        }
                        self.answer_approval(&session_id, &prompt_id, wanted);
                        true
                    }
                    (None, Some(_)) => {
                        self.answer_clarify(&session_id, &prompt_id, !enter);
                        true
                    }
                    (None, None) => false,
                }
            }
            Some(Front::Request(r, _)) if !enter => {
                let id = r.id.clone();
                self.submit_secret(&id, true);
                true
            }
            _ => false,
        }
    }

    /// The cards are on screen: the chat route, its session pane showing (a narrow window takes
    /// turns with the list), and no popup of the sidebar open over the window. (A modal dialog or
    /// menu keeps its keys to itself: they never reach the window's handler.)
    pub fn cards_in_view(&self) -> bool {
        let session_shown = !self.compact() || !(self.show_sessions || self.active().is_none());
        matches!(self.model.route, hermes_model::Route::Chat)
            && session_shown
            && !self.picker_open
            && !self.profile_menu_open
    }

    /// The window's key handler (`AppSpec::on_key`): Rune gives it a key when nothing has the focus,
    /// or after the focused control passed it on. Only the first case is the card's: a key a field
    /// or a button took, or one pressed while something has the focus, is theirs.
    pub fn global_key(&mut self, ev: &KeyEvent, tx: &mut rune::Tx) -> bool {
        tx.focused().is_none() && self.card_key(ev, tx.key_repeat())
    }

    /// The control of the card at the front that a keyboard user lands on (Tab in an empty message
    /// field): an approval's first choice, a question's first choice or its free field, a hidden
    /// field. `None` when nothing waits.
    pub fn prompt_focus_key(&self) -> Option<String> {
        let open = self.active()?;
        let (front, _, _) = waiting(self, open);
        match front? {
            Front::Prompt(p) => match (p.approval(), p.clarify()) {
                (Some(a), _) => Some(
                    match a.choices.first()? {
                        Choice::Once => "approval-once",
                        Choice::Session => "approval-session",
                        Choice::Always => "approval-always",
                        Choice::Deny => "approval-deny",
                    }
                    .to_owned(),
                ),
                (None, Some(c)) if c.choices.is_empty() => Some("clarify-other".to_owned()),
                (None, Some(_)) => Some("clarify-choice-0".to_owned()),
                (None, None) => None,
            },
            Front::Request(r, _) => Some(format!("secret-input-{}", r.id)),
        }
    }
}

/// What waits at the front: a prompt of the open session's turn, else a request it or the app owns.
enum Front<'a> {
    Prompt(&'a Prompt),
    Request(&'a Request, RequestKind),
}

fn waiting<'a>(s: &'a App, open: &'a OpenSession) -> (Option<Front<'a>>, usize, bool) {
    let prompts = open.prompts.iter().filter(|p| !p.answered);
    let requests = s
        .model
        .requests
        .iter()
        .filter(|r| r.session_id.as_deref() == Some(open.session_id.as_str()) || r.session_id.is_none());
    let requests: Vec<(&Request, RequestKind)> = requests.filter_map(|r| Some((r, r.kind()?))).collect();
    let total = prompts.clone().count() + requests.len();
    let front = prompts
        .clone()
        .next()
        .map(Front::Prompt)
        .or_else(|| requests.into_iter().next().map(|(r, k)| Front::Request(r, k)));
    let sent = open.prompts.iter().any(|p| p.answered);
    (front, total, sent)
}

/// The card for what waits on the user in the open session, if anything does.
pub fn view(s: &App, open: &OpenSession) -> Option<El> {
    let (front, total, sent) = waiting(s, open);
    let more = total.saturating_sub(1);
    match front {
        Some(Front::Prompt(p)) => match (p.approval(), p.clarify()) {
            (Some(a), _) => Some(approval_card(s, open, p, &a, more)),
            (None, Some(c)) => Some(clarify_card(s, open, p, &c, more)),
            (None, None) => None,
        },
        Some(Front::Request(r, kind)) => Some(secret_card(s, r, &kind, more)),
        None if sent => Some(
            row()
                .key("prompt-sent")
                .role("status")
                .label(t!(s, "prompt.sent_label"))
                .gap(8.0)
                .items_center()
                .child(dot(tok::accent(4, s.dark)))
                .child(muted(t!(s, "prompt.sent"), s.dark)),
        ),
        None => None,
    }
}

fn card(s: &App, key: &str, label: &str, title: &str, more: usize) -> El {
    let t = tok::theme(s.dark);
    let mut head = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(dot(tok::accent(3, s.dark)))
        .child(text(title.to_owned()).wrap().font(type_::TITLE).color(t.text).grow(1.0));
    if more > 0 {
        head = head.child(muted(tf!(s, "prompt.more_waiting", more = s.number(more as u64)), s.dark));
    }
    col()
        .key(key.to_owned())
        .role("group")
        .label(label.to_owned())
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.card)
        .child(head)
}

fn command_block(s: &App, command: &str) -> El {
    let t = tok::theme(s.dark);
    // The whole command, in a block that scrolls when it is tall.
    col()
        .key("prompt-command")
        .role("group")
        .label(t!(s, "prompt.command"))
        .w_full()
        .max_h(COMMAND_MAX_HEIGHT)
        .scroll(ScrollSpec { stick_bottom: false })
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(crate::look::look(s.dark).well)
        .child(text(command.to_owned()).wrap().font(type_::MONO_CAPTION.mono()).color(t.text))
}

fn timeout_note(s: &App, seconds: Option<u64>) -> Option<El> {
    let seconds = seconds?;
    let wait = if seconds >= 120 {
        tf!(s, "prompt.minutes", n = s.number(seconds.div_ceil(60)))
    } else {
        tf!(s, "prompt.seconds", n = s.number(seconds))
    };
    Some(muted(tf!(s, "prompt.timeout", wait = wait), s.dark))
}

fn approval_card(s: &App, open: &OpenSession, p: &Prompt, a: &Approval, more: usize) -> El {
    let t = tok::theme(s.dark);
    let live = s.card_settled();
    let mut out = card(s, "approval", t!(s, "prompt.approval"), t!(s, "prompt.approval"), more);
    if !a.command.is_empty() {
        out = out.child(command_block(s, &a.command));
    }
    out = out
        .child(text(s.say(&a.description)).key("prompt-description").wrap().font(type_::LABEL).color(t.text_secondary));
    if let Some(note) = timeout_note(s, a.timeout_s) {
        out = out.child(note);
    }
    let (session, prompt) = (open.session_id.clone(), p.prompt_id.clone());
    if s.prompt_ui.confirm_always.as_deref() == Some(prompt.as_str()) {
        let (yes_session, yes_prompt) = (session.clone(), prompt.clone());
        return out
            .child(text(t!(s, "prompt.always_title")).font(type_::TITLE).color(t.text))
            .child(muted(t!(s, "prompt.always_detail"), s.dark))
            .child(
                row()
                    .gap(8.0)
                    .child(danger_action(
                        "approval-always-confirm",
                        t!(s, "prompt.always_confirm"),
                        s.dark,
                        live,
                        move |s| {
                            s.answer_approval(&yes_session, &yes_prompt, Choice::Always);
                        },
                    ))
                    .child(action("approval-always-cancel", t!(s, "prompt.cancel"), s.dark, live, |s| {
                        s.cancel_always()
                    })),
            );
    }
    let mut buttons = row().gap(8.0).flex_wrap();
    for choice in &a.choices {
        let (session, prompt) = (session.clone(), prompt.clone());
        buttons = buttons.child(match choice {
            Choice::Once => primary_action("approval-once", t!(s, "prompt.run"), s.dark, live, move |s| {
                s.answer_approval(&session, &prompt, Choice::Once);
            }),
            Choice::Session => action("approval-session", t!(s, "prompt.allow_session"), s.dark, live, move |s| {
                s.answer_approval(&session, &prompt, Choice::Session);
            }),
            Choice::Always => {
                action("approval-always", t!(s, "prompt.always"), s.dark, live, move |s| s.ask_always(&prompt))
            }
            Choice::Deny => action("approval-deny", t!(s, "prompt.reject"), s.dark, live, move |s| {
                s.answer_approval(&session, &prompt, Choice::Deny);
            }),
        });
    }
    out.child(buttons)
}

fn clarify_card(s: &App, open: &OpenSession, p: &Prompt, c: &Clarify, more: usize) -> El {
    let t = tok::theme(s.dark);
    let live = s.card_settled();
    let mut out = card(s, "clarify", t!(s, "prompt.question"), t!(s, "prompt.question"), more);
    out = out.child(text(c.question.clone()).wrap().color(t.text));
    let prompt = p.prompt_id.clone();
    let picked = s.prompt_ui.picks.get(&prompt).cloned().unwrap_or_default();
    if c.multi_select {
        out = out.child(muted(t!(s, "prompt.multi"), s.dark));
    }
    let mut list = col().key("clarify-choices").role("group").label(t!(s, "prompt.choices")).w_full().gap(4.0);
    for (i, choice) in c.choices.iter().enumerate() {
        let on = picked.contains(choice);
        let (prompt, name, multi) = (prompt.clone(), choice.clone(), c.multi_select);
        // Drawn, not typed: a glyph such as ☑ comes from whichever fallback font the system has, and
        // would look (and render) differently from one Mac to the next.
        let mark = choice_mark(s, c.multi_select, on);
        let mut line = row()
            .key(format!("clarify-choice-{i}"))
            .role(if c.multi_select { "checkbox" } else { "radio" })
            .label(bare_choice(choice).to_owned())
            .checked(on)
            .focusable(true)
            .press_on_return()
            .w_full()
            .px(10.0)
            .h(32.0)
            .radius(8.0)
            .gap(8.0)
            .items_center()
            .hover_fill(t.hover)
            .on_press(move |s: &mut App| s.pick(&prompt, &name, multi))
            .child(mark)
            .child(text(bare_choice(choice).to_owned()).wrap().color(t.text).grow(1.0));
        if on {
            line = line.fill(crate::look::look(s.dark).selected);
        }
        if recommended(choice) {
            line = line.child(muted(t!(s, "prompt.recommended"), s.dark));
        }
        list = list.child(line);
    }
    if !c.choices.is_empty() {
        out = out.child(list);
    }
    let empty = TextEdit::default();
    let other = s.prompt_ui.other.get(&prompt).unwrap_or(&empty);
    let placeholder = if c.choices.is_empty() { t!(s, "prompt.type_answer") } else { t!(s, "prompt.other_answer") };
    let lens_prompt = prompt.clone();
    let submit_prompt = prompt.clone();
    let submit_session = open.session_id.clone();
    out = out.child(
        text_input(other, type_::BODY)
            .key("clarify-other")
            .label(placeholder)
            .placeholder(placeholder, t.text_secondary)
            .w_full()
            .min_h(36.0)
            .max_h(120.0)
            .padding(8.0)
            .radius(8.0)
            .fill(crate::look::look(s.dark).field)
            .border(1.0, crate::look::look(s.dark).field_border)
            .color(t.text)
            .on_edit(move |s: &mut App| s.other_mut(&lens_prompt))
            .on_submit(move |s: &mut App, _| s.answer_clarify(&submit_session, &submit_prompt, false)),
    );
    let can_send = live && (!picked.is_empty() || !other.text.trim().is_empty());
    let (send_session, send_prompt) = (open.session_id.clone(), prompt.clone());
    let (skip_session, skip_prompt) = (open.session_id.clone(), prompt);
    out = out.child(
        row()
            .gap(8.0)
            .child(primary_action("clarify-send", t!(s, "prompt.send_answer"), s.dark, can_send, move |s| {
                s.answer_clarify(&send_session, &send_prompt, false);
            }))
            .child(action("clarify-skip", t!(s, "prompt.skip"), s.dark, live, move |s| {
                s.answer_clarify(&skip_session, &skip_prompt, true)
            })),
    );
    if let Some(note) = timeout_note(s, c.timeout_s) {
        out = out.child(note);
    }
    out
}

/// The mark of a choice: a ring (radio) or a rounded square (checkbox), filled when chosen.
fn choice_mark(s: &App, multi: bool, on: bool) -> El {
    let t = tok::theme(s.dark);
    let (size, radius) = if multi { (16.0, 4.0) } else { (16.0, 8.0) };
    let (outer, inner) = if on { (tok::accent(4, s.dark), t.card) } else { (t.text_secondary, t.card) };
    let mut mark = el().w(size).h(size).radius(radius).fill(outer).center();
    // Off: a hollow (a ring); on: filled, with a small centre in the card's own colour.
    mark = mark.child(if on {
        el().w(6.0).h(6.0).radius(if multi { 1.5 } else { 3.0 }).fill(inner)
    } else {
        el().w(size - 4.0).h(size - 4.0).radius(radius - 2.0).fill(inner)
    });
    mark
}

fn secret_card(s: &App, r: &Request, kind: &RequestKind, more: usize) -> El {
    let t = tok::theme(s.dark);
    let (title, detail) = match kind {
        RequestKind::Sudo { .. } => (t!(s, "prompt.sudo_title").to_owned(), None),
        RequestKind::Secret { env_var, prompt } => (env_var.clone(), Some(prompt.clone())),
        RequestKind::InstallSudo => {
            (t!(s, "prompt.sudo_title").to_owned(), Some(t!(s, "prompt.install_sudo").to_owned()))
        }
    };
    let live = s.card_settled();
    let label = if matches!(kind, RequestKind::Secret { .. }) {
        t!(s, "prompt.secret_label")
    } else {
        t!(s, "prompt.sudo_label")
    };
    let mut out = card(s, "secret", label, &title, more);
    if let RequestKind::Sudo { command } = kind {
        if command.is_empty() {
            out = out.child(
                row()
                    .key("sudo-no-command")
                    .role("alert")
                    .label(t!(s, "prompt.no_command_label"))
                    .gap(8.0)
                    .items_center()
                    .child(dot(tok::accent(2, s.dark)))
                    .child(text(t!(s, "prompt.no_command")).wrap().font(type_::LABEL).color(t.text).grow(1.0)),
            );
        } else {
            out = out.child(command_block(s, command));
        }
    }
    if let Some(detail) = detail.filter(|d| !d.is_empty()) {
        out = out.child(text(detail).wrap().font(type_::LABEL).color(t.text_secondary));
    }
    let empty = TextEdit::default().secure();
    let edit = s.prompt_ui.secrets.get(&r.id).unwrap_or(&empty);
    let (lens, submit, escape, send, cancel) = (r.id.clone(), r.id.clone(), r.id.clone(), r.id.clone(), r.id.clone());
    out = out.child(
        text_input(edit, type_::BODY)
            .key(format!("secret-input-{}", r.id))
            .label(label)
            .placeholder(label, t.text_secondary)
            .secure()
            .single_line()
            .w_full()
            .min_h(36.0)
            .padding(8.0)
            .radius(8.0)
            .fill(crate::look::look(s.dark).field)
            .border(1.0, crate::look::look(s.dark).field_border)
            .color(t.text)
            .on_edit(move |s: &mut App| s.secret_mut(&lens))
            .on_submit(move |s: &mut App, _| s.submit_secret(&submit, false))
            // Esc cancels with an empty reply, as the Cancel button does.
            .on_input_key(move |s: &mut App, ev: &KeyEvent, _| {
                if ev.key == Key::Escape {
                    s.submit_secret(&escape, true);
                    return true;
                }
                false
            }),
    );
    out.child(
        row()
            .gap(8.0)
            .child(primary_action(
                "secret-send",
                t!(s, "prompt.send"),
                s.dark,
                live && !edit.text.is_empty(),
                move |s| {
                    s.submit_secret(&send, false);
                },
            ))
            .child(action("secret-cancel", t!(s, "prompt.cancel"), s.dark, live, move |s| {
                s.submit_secret(&cancel, true)
            })),
    )
}

fn primary_action(key: &str, label: &str, dark: bool, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    crate::widgets::styled(key.to_owned(), label, crate::widgets::Kind::Primary, dark, enabled, press)
}

/// "Always allow" lets every later run of the command through unasked: it is marked as the risk.
fn danger_action(key: &str, label: &str, dark: bool, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    crate::widgets::styled(key.to_owned(), label, crate::widgets::Kind::Danger, dark, enabled, press)
}
