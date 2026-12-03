//! The transcript of the open session.
//!
//! One virtual list in a bottom-sticking scroll (the pattern spike S3 measured): only the rows
//! near the viewport are built, so a 2,000-message session costs what a short one does. Its items
//! are the transcript's rows, then this client's inputs still queued, then (while a turn runs or
//! waits on the user) a status line. Rows keep their identity (`row-<id>`), so a streaming reply
//! grows in place and the reader's place holds when older rows load above.
//!
//! What each row shows follows Electron's chat components (`apps/desktop/src/components/chat`):
//! the reader's prompt as a bubble; the reply as Markdown (code blocks highlighted by the kit,
//! streaming text held back at the tail), with its reasoning folded under a "Thinking" toggle;
//! a tool as a pill with its state and, opened, its arguments and result; the gateway's own rows
//! (model switch, a failed turn) as quiet notices.

use crate::App;
use crate::widgets::{button, dot, muted};
use hermes_model::Event;
use hermes_model::transcript::{AssistantEntry, AssistantState, Entry, Row, Sending, ToolEntry, UserEntry};
use rune::tok::{self, type_};
use rune::{Cx, El, GrowthSpec, ScrollSpec, col, el, row, text};
use rune_kit::Markdown;
use std::borrow::Cow;

/// Height the list estimates unvisited rows with.
pub const ROW_ESTIMATE: f32 = 96.0;
/// A tool's arguments or result is shown up to this many characters.
const DETAIL_LIMIT: usize = 4_000;
/// The transcript never shrinks below this under a tall card and composer (a short window): the
/// composer bar scrolls instead, so the conversation stays in sight.
pub const MIN_HEIGHT: f32 = 72.0;

/// What the list's items are, for the session on screen.
pub fn item_count(s: &App) -> usize {
    let Some(open) = s.active() else { return 0 };
    let t = &open.transcript;
    t.rows.len() + t.queued.len() + usize::from(status_line(s).is_some())
}

/// The line under the rows while the turn is not over: what it does, or what it waits for.
pub fn status_line(s: &App) -> Option<String> {
    let open = s.active()?;
    let t = &open.transcript;
    if s.model.needs_you(&open.session_id) {
        return Some(t!(s, "transcript.waiting").to_owned());
    }
    if let Some(tool) = t.live.as_ref().and_then(|l| l.generating.as_deref()) {
        return Some(tf!(s, "transcript.preparing", tool = tool));
    }
    if let Some(status) = &t.status {
        return Some(status.clone());
    }
    (t.live.is_some() || open.running).then(|| t!(s, "transcript.working").to_owned())
}

/// The transcript list for the session on screen.
pub fn view(s: &App, _: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let session = s.model.active_session.clone().unwrap_or_default();
    if s.active().is_some_and(|o| o.revision.is_none() && o.read_error.is_none()) {
        return col()
            .key("transcript-reading")
            .w_full()
            .grow(1.0)
            .center()
            .child(muted(t!(s, "transcript.reading"), s.dark));
    }
    if item_count(s) == 0 {
        return col()
            .key("transcript-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .child(text(t!(s, "transcript.empty_title")).font(type_::TITLE).color(t.text))
            .child(muted(t!(s, "transcript.empty_detail"), s.dark));
    }
    // The list is keyed by its session: another session starts at its own end, not where the last
    // one was scrolled (and does not inherit its rows' measured heights).
    col()
        .key(format!("transcript-{session}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(MIN_HEIGHT)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(col().key(format!("transcript-rows-{session}")).w_full().growth(GrowthSpec::default()).virtual_rows(
            item_count(s),
            ROW_ESTIMATE,
            |s: &App, i| Cow::Owned(item_key(s, i)),
            item_view,
        ))
}

enum Item<'a> {
    Row(&'a Row),
    Queued(&'a UserEntry),
    Status(String),
}

fn item(s: &App, i: usize) -> Option<Item<'_>> {
    let t = &s.active()?.transcript;
    if let Some(row) = t.rows.get(i) {
        return Some(Item::Row(row));
    }
    let i = i - t.rows.len();
    if let Some(queued) = t.queued.get(i) {
        return Some(Item::Queued(queued));
    }
    status_line(s).map(Item::Status)
}

fn item_key(s: &App, i: usize) -> String {
    match item(s, i) {
        Some(Item::Row(row)) => format!("row-{}", row.id),
        Some(Item::Queued(u)) => {
            format!("queued-{}", u.input_id.as_deref().or(u.admission_id.as_deref()).unwrap_or("?"))
        }
        Some(Item::Status(_)) | None => "turn-status".to_owned(),
    }
}

fn item_view(s: &App, i: usize) -> El {
    let Some(session) = s.model.active_session.clone() else { return el() };
    // Rows use their own padding, not the stack's gap (virtual lists measure rows alone).
    let body = match item(s, i) {
        Some(Item::Row(row)) => match &row.entry {
            Entry::User(u) => user_bubble(s, u, None),
            Entry::Assistant(a) => assistant(s, &session, row.id, a),
            Entry::Tool(tool) => tool_pill(s, &session, row.id, tool),
            Entry::Notice { text, .. } => notice(s, &s.say(text)),
        },
        Some(Item::Queued(u)) => queued(s, u),
        Some(Item::Status(line)) => status_row(s, &line),
        None => el(),
    };
    col().w_full().px(24.0).py(6.0).child(body)
}

fn user_bubble(s: &App, user: &UserEntry, caption: Option<El>) -> El {
    let t = tok::theme(s.dark);
    let bubble = col()
        .max_w(640.0)
        .px(14.0)
        .py(10.0)
        .radius(14.0)
        .fill(crate::look::look(s.dark).selected)
        .child(text(user.text.clone()).wrap().color(t.text));
    let mut out = col().w_full().gap(4.0).items_end().child(bubble);
    if let Some(caption) = caption {
        out = out.child(caption);
    }
    out
}

/// This client's input that has not started yet, with where it is.
fn queued(s: &App, user: &UserEntry) -> El {
    let t = tok::theme(s.dark);
    let id = user.input_id.clone().or_else(|| user.admission_id.clone()).unwrap_or_default();
    let (what, needs_user) = match &user.sending {
        None | Some(Sending::Admitted { .. }) => (t!(s, "transcript.queued.waiting").to_owned(), false),
        Some(Sending::Journaling) => (t!(s, "transcript.queued.sending").to_owned(), false),
        Some(Sending::Deferred(_)) => (t!(s, "transcript.queued.deferred").to_owned(), false),
        Some(Sending::Uncertain(_)) => (t!(s, "transcript.queued.uncertain").to_owned(), true),
        Some(Sending::Refused(why)) => (tf!(s, "transcript.queued.refused", why = why), true),
        Some(Sending::NotSent(_)) => (t!(s, "transcript.queued.not_sent").to_owned(), true),
    };
    let mut caption = row().gap(8.0).items_center().child(text(what).font(type_::LABEL).color(t.text_secondary));
    if needs_user {
        let (retry, discard) = (id.clone(), id.clone());
        caption = caption
            .child(button(format!("retry-{id}"), t!(s, "transcript.send_again"), s.dark, move |s| {
                s.dispatch(Event::RetryInput { input_id: retry.clone() });
            }))
            .child(button(format!("discard-{id}"), t!(s, "transcript.discard"), s.dark, move |s| {
                s.dispatch(Event::DiscardInput { input_id: discard.clone() });
            }));
    }
    user_bubble(s, user, Some(caption)).opacity(0.75)
}

fn assistant(s: &App, session: &str, row_id: u64, reply: &AssistantEntry) -> El {
    let t = tok::theme(s.dark);
    let mut out = col().w_full().gap(6.0);
    if !reply.reasoning.is_empty() {
        let open = s.is_open(session, row_id);
        let id = session.to_owned();
        let arrow = if open { "▾" } else { "▸" };
        let label = if reply.text.is_empty() && reply.state == AssistantState::Streaming {
            t!(s, "transcript.thinking_now")
        } else {
            t!(s, "transcript.thinking")
        };
        out = out.child(
            el().key(format!("thinking-{row_id}"))
                .role("button")
                .label(label)
                .expanded(open)
                .focusable(true)
                .px(8.0)
                .h(24.0)
                .radius(6.0)
                .center_y()
                .hover_fill(t.hover)
                .on_press(move |s: &mut App| s.toggle_row(&id, row_id))
                .child(text(format!("{arrow} {label}")).font(type_::LABEL).color(t.text_secondary)), // i18n-ok: a mark and a label
        );
        if open {
            out = out.child(
                col()
                    .key(format!("reasoning-{row_id}"))
                    .px(12.0)
                    .py(6.0)
                    .child(text(reply.reasoning.clone()).wrap().font(type_::LABEL).color(t.text_secondary)),
            );
        }
    }
    if !reply.text.is_empty() {
        let streaming = reply.state == AssistantState::Streaming;
        out = out.child(Markdown::new(reply.text.as_str()).streaming(streaming).render(s.markdown()));
    }
    match &reply.state {
        AssistantState::Failed { error } => {
            let said = s.say(error);
            let message = if said.is_empty() { t!(s, "transcript.turn_failed").to_owned() } else { said };
            out = out.child(
                col()
                    .key(format!("failed-{row_id}"))
                    .role("alert")
                    .px(12.0)
                    .py(8.0)
                    .radius(8.0)
                    .border(1.0, tok::accent(2, s.dark))
                    .child(text(message.to_owned()).wrap().font(type_::LABEL).color(t.text)),
            );
        }
        AssistantState::Complete { outcome: Some(outcome) } if outcome == "interrupted" || outcome == "cancelled" => {
            out = out.child(muted(t!(s, "transcript.stopped"), s.dark));
        }
        _ => {}
    }
    out
}

/// What a tool's state is called, and the colour of its dot.
fn tool_state(s: &App, tool: &ToolEntry) -> (&'static str, rune::Color) {
    if tool.running {
        (t!(s, "tool.running"), tok::accent(3, s.dark))
    } else if tool.error {
        (t!(s, "tool.failed"), tok::accent(2, s.dark))
    } else if tool.stopped {
        (t!(s, "tool.stopped"), tok::theme(s.dark).text_secondary)
    } else {
        (t!(s, "tool.done"), tok::accent(4, s.dark))
    }
}

fn tool_pill(s: &App, session: &str, row_id: u64, tool: &ToolEntry) -> El {
    let t = tok::theme(s.dark);
    let (state, color) = tool_state(s, tool);
    let open = s.is_open(session, row_id);
    let id = session.to_owned();
    let name = if tool.name.is_empty() { t!(s, "tool.unnamed").to_owned() } else { tool.name.clone() };
    let mut head = row()
        .gap(8.0)
        .items_center()
        .child(dot(color))
        .child(text(name.clone()).font(type_::TITLE).color(t.text))
        .child(text(state).font(type_::LABEL).color(t.text_secondary));
    if let Some(context) = tool.context.as_deref().filter(|c| !c.is_empty()) {
        head = head.child(text(context.to_owned()).truncate().font(type_::LABEL).color(t.text_secondary).grow(1.0));
    }
    head = head.child(text(if open { "▾" } else { "▸" }).font(type_::LABEL).color(t.text_secondary));
    let mut pill = col()
        .key(format!("tool-{row_id}"))
        .role("button")
        .label(tf!(s, "tool.label", name = name, state = state))
        .expanded(open)
        .focusable(true)
        .w_full()
        .px(12.0)
        .py(8.0)
        .radius(10.0)
        .gap(8.0)
        .fill(t.card)
        .border(1.0, t.separator)
        .hover_fill(t.hover)
        .on_press(move |s: &mut App| s.toggle_row(&id, row_id))
        .child(head);
    if open {
        pill = pill.child(tool_details(s, tool));
    }
    pill
}

fn tool_details(s: &App, tool: &ToolEntry) -> El {
    let t = tok::theme(s.dark);
    let mut out = col().gap(6.0);
    if !tool.args.is_null() {
        let args = serde_json::to_string_pretty(&tool.args).unwrap_or_default();
        out = out
            .child(text(t!(s, "tool.arguments")).font(type_::SECTION).color(t.text_secondary))
            .child(text(clip(s, &args)).wrap().font(type_::MONO_CAPTION.mono()).color(t.text));
    }
    if let Some(result) = &tool.result {
        let heading = if tool.error { t!(s, "tool.error") } else { t!(s, "tool.result") };
        out = out
            .child(text(heading).font(type_::SECTION).color(t.text_secondary))
            .child(text(clip(s, result)).wrap().font(type_::MONO_CAPTION.mono()).color(t.text));
    }
    out
}

/// `text` up to the detail limit, saying how much was left out.
pub fn clip(s: &App, text: &str) -> String {
    match text.char_indices().nth(DETAIL_LIMIT) {
        None => text.to_owned(),
        Some((end, _)) => {
            let left = text[end..].chars().count();
            format!("{}\n{}", &text[..end], tn!(s, "tool.clipped", left as u64))
        }
    }
}

fn notice(s: &App, content: &str) -> El {
    col().w_full().items_center().child(muted(content.to_owned(), s.dark))
}

fn status_row(s: &App, line: &str) -> El {
    let t = tok::theme(s.dark);
    row()
        .key("turn-status-line")
        .role("status")
        .label(line)
        .gap(8.0)
        .items_center()
        .child(dot(tok::accent(3, s.dark)))
        .child(text(line.to_owned()).wrap().font(type_::LABEL).color(t.text_secondary))
}
