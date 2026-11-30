//! The main pane: the open session, or what to do when none is.

use crate::widgets::{button, dot, link, muted};
use crate::{App, Menu, connection, model_menu, transcript};
use hermes_gateway::Status;
use hermes_model::edits::{Edit, EditState};
use hermes_model::{Event, OpenSession};
use rune::tok::{self, type_};
use rune::{Align, Cx, El, TextStyle, col, el, row, text, text_input};

pub fn main_pane(s: &App, cx: &mut Cx<App>) -> El {
    match s.active() {
        Some(open) => session_pane(s, open, cx),
        None => empty_pane(s, cx),
    }
}

/// No session on screen: the connection's state, and what to do next.
fn empty_pane(s: &App, cx: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let mut out = col().w_full().h_full().padding(24.0).gap(12.0).child(connection::status_panel(s, cx));
    if s.model.status == Some(Status::Ready) {
        out = out.child(text("Pick a session on the left to read it.").color(t.text_secondary));
    }
    out
}

fn session_pane(s: &App, open: &OpenSession, cx: &mut Cx<App>) -> El {
    let mut out = col().w_full().h_full().child(header(s, open));
    if let Some(banner) = connection_banner(s) {
        out = out.child(banner);
    }
    for banner in banners(s, open) {
        out = out.child(banner);
    }
    if s.menu == Menu::Model {
        out = out.child(model_menu::panel(s, cx));
    }
    if let Some(confirm) = model_menu::confirm_panel(s) {
        out = out.child(confirm);
    }
    if let Some(todos) = todos(s, open) {
        out = out.child(todos);
    }
    out.child(transcript::view(s, cx)).child(footer(s))
}

fn header(s: &App, open: &OpenSession) -> El {
    let t = tok::theme(s.dark);
    let mut bar = row().key("session-header").w_full().px(16.0).py(10.0).gap(8.0).items_center();
    if s.compact() {
        bar = bar.child(link("back-to-sessions", "‹ Sessions", s.dark, |s| s.show_sessions = true));
    }
    if open.running {
        bar = bar.child(dot(tok::accent(4, s.dark)));
    }
    let renaming = s.rename.as_ref().filter(|d| d.session_id == open.session_id);
    bar = match renaming {
        Some(draft) => bar
            .child(
                text_input(&draft.edit, TextStyle::new(14.0, 600.0))
                    .key("rename-field")
                    .label("Session title")
                    .placeholder("Session title", t.text_secondary)
                    .single_line()
                    .grow(1.0)
                    .on_edit(|s: &mut App| &mut s.rename.get_or_insert_with(Default::default).edit)
                    .on_submit(|s: &mut App, _| s.commit_rename()),
            )
            .child(button("rename-save", "Save", s.dark, App::commit_rename))
            .child(button("rename-cancel", "Cancel", s.dark, |s| s.rename = None)),
        None => {
            // A session not read yet has no title to show: say so rather than "New session".
            let title = match open.title() {
                Some(title) => title.to_owned(),
                None if open.revision.is_none() && open.read_error.is_none() => "Loading…".to_owned(),
                None => "New session".to_owned(),
            };
            bar.child(
                el().key("session-title")
                    .role("button")
                    .label(format!("{title}, rename"))
                    .focusable(true)
                    .px(8.0)
                    .h(28.0)
                    .radius(6.0)
                    .center_y()
                    .hover_fill(t.hover)
                    .grow(1.0)
                    .min_w(0.0)
                    .on_press(App::start_rename)
                    .child(text(title).truncate().font(type_::TITLE).color(t.text)),
            )
        }
    };
    let model = s.current_model().map_or_else(|| "Model".to_owned(), |(m, _)| m);
    bar.child(
        el().key("model-pill")
            .role("button")
            .label(format!("Model: {model}"))
            .focusable(true)
            .px(10.0)
            .h(28.0)
            .max_w(if s.compact() { 100.0 } else { 180.0 })
            .min_w(0.0)
            .radius(14.0)
            .center_y()
            .fill(t.control_off)
            .hover_fill(t.hover)
            .on_press(App::toggle_model_menu)
            .child(text(format!("{model} ▾")).truncate().font(type_::LABEL).color(t.text)),
    )
    .child(link("archive", "Archive", s.dark, App::archive_active))
    .align_y(Align::Center)
}

/// A slim notice while the connection is not ready (the session stays readable).
fn connection_banner(s: &App) -> Option<El> {
    if s.model.status == Some(Status::Ready) {
        return None;
    }
    let status = connection::status_text(s);
    let mut text = status.title;
    if let Some(detail) = status.detail {
        text = format!("{text} {detail}");
    }
    Some(banner("connection-banner", &text, s.dark, tok::accent(3, s.dark), None))
}

fn banners(s: &App, open: &OpenSession) -> Vec<El> {
    let mut out = Vec::new();
    if open.stale {
        out.push(banner(
            "stale-banner",
            "Some updates were missed while the connection was down. Reading the session again…",
            s.dark,
            tok::accent(3, s.dark),
            None,
        ));
    }
    if let Some(why) = &open.read_error {
        let id = open.session_id.clone();
        let retry = button("read-retry", "Try again", s.dark, move |s| s.open_session(&id));
        out.push(banner(
            "read-error",
            &format!("Could not read this session: {why}"),
            s.dark,
            tok::accent(2, s.dark),
            Some(retry),
        ));
    }
    if let Some(pending) = &open.edit {
        let dismiss = |s: &mut App| {
            if let Some(id) = s.model.active_session.clone() {
                s.dispatch(Event::DismissEdit { session_id: id });
            }
        };
        match &pending.state {
            EditState::Working => {
                let what = match &pending.edit {
                    Edit::Rename { .. } => "Saving the new title…",
                    Edit::Archive { .. } => "Archiving…",
                    Edit::Model { model, .. } => &format!("Switching to {model}…"),
                };
                out.push(banner("edit-working", what, s.dark, tok::accent(3, s.dark), None));
            }
            EditState::Failed(why) => out.push(banner(
                "edit-failed",
                why,
                s.dark,
                tok::accent(2, s.dark),
                Some(link("edit-dismiss", "Dismiss", s.dark, dismiss)),
            )),
            EditState::Deferred(note) => out.push(banner(
                "edit-deferred",
                note,
                s.dark,
                tok::accent(4, s.dark),
                Some(link("edit-dismiss", "Dismiss", s.dark, dismiss)),
            )),
        }
    }
    out
}

fn banner(key: &str, message: &str, dark: bool, color: rune::Color, action: Option<El>) -> El {
    // What needs the user (a failure, a read that failed) is an alert; the rest is a status.
    let role = if color == tok::accent(2, dark) { "alert" } else { "status" };
    let t = tok::theme(dark);
    let mut bar = row()
        .key(key)
        .role(role)
        .label(message)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .fill(t.card)
        .child(dot(color))
        .child(text(message.to_owned()).wrap().font(type_::LABEL).color(t.text).grow(1.0));
    if let Some(action) = action {
        bar = bar.child(action);
    }
    bar
}

/// The session's todo list, while it has one.
fn todos(s: &App, open: &OpenSession) -> Option<El> {
    let items = open.todos.as_array().filter(|a| !a.is_empty())?;
    let t = tok::theme(s.dark);
    let mut panel = col().key("todos").w_full().px(16.0).py(8.0).gap(4.0).fill(t.card);
    panel = panel.child(text("Plan").font(type_::SECTION).color(t.text_secondary));
    for (i, item) in items.iter().enumerate() {
        let content = item.get("content").and_then(|v| v.as_str()).unwrap_or_default();
        let (mark, color) = match item.get("status").and_then(|v| v.as_str()) {
            Some("completed") => ("☑", t.text_secondary),
            Some("in_progress") => ("▸", t.text),
            Some("cancelled") => ("☒", t.text_secondary),
            _ => ("☐", t.text),
        };
        panel = panel.child(
            row()
                .key(format!("todo-{i}"))
                .gap(8.0)
                .child(text(mark).font(type_::LABEL).color(color))
                .child(text(content.to_owned()).wrap().font(type_::LABEL).color(color).grow(1.0)),
        );
    }
    Some(panel)
}

/// Where the composer will be.
fn footer(s: &App) -> El {
    col()
        .key("composer-placeholder")
        .w_full()
        .px(16.0)
        .py(12.0)
        .child(muted("Sending messages comes next. For now, reply in the Hermes app.", s.dark))
}
