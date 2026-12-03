//! The main pane: the open session, or what to do when none is.

use crate::forms::{input_control, modal_overlay};
use crate::widgets::{button, dot, link, primary};
use crate::{App, composer, connection, model_menu, transcript};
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
        let hint = match s.model.roster.tab {
            hermes_model::roster::SidebarTab::Sessions => t!(s, "chat.pick_session"),
            hermes_model::roster::SidebarTab::Bots => t!(s, "bots.pick_bot"),
        };
        out = out.child(text(hint).color(t.text_secondary));
    }
    out
}

fn session_pane(s: &App, open: &OpenSession, cx: &mut Cx<App>) -> El {
    let mut out = col().w_full().h_full().child(header(s, open));
    if s.compact() {
        out = out.child(
            row().key("session-actions").w_full().px(16.0).pb(6.0).justify_end().child(compress_control(s, open)),
        );
    }
    if let Some(banner) = connection_banner(s) {
        out = out.child(banner);
    }
    for banner in banners(s, open) {
        out = out.child(banner);
    }
    if let Some(confirm) = model_menu::confirm_panel(s) {
        out = out.child(confirm);
    }
    if let Some(todos) = todos(s, open) {
        out = out.child(todos);
    }
    out.child(transcript::view(s, cx)).child(composer::view(s, open))
}

fn header(s: &App, open: &OpenSession) -> El {
    let t = tok::theme(s.dark);
    let mut bar = row().key("session-header").w_full().px(16.0).py(10.0).gap(8.0).items_center();
    if s.compact() {
        bar = bar.child(link("back-to-sessions", t!(s, "chat.back"), s.dark, |s| s.show_sessions = true));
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
                    .label(t!(s, "chat.title_label"))
                    .placeholder(t!(s, "chat.title_label"), t.text_secondary)
                    .single_line()
                    .grow(1.0)
                    .on_edit(|s: &mut App| &mut s.rename.get_or_insert_with(Default::default).edit)
                    .on_submit(|s: &mut App, _| s.commit_rename()),
            )
            .child(primary("rename-save", t!(s, "chat.save"), s.dark, App::commit_rename))
            .child(button("rename-cancel", t!(s, "chat.cancel"), s.dark, |s| s.rename = None)),
        None => {
            // A session not read yet has no title to show: say so rather than "New session".
            let title = match open.title() {
                Some(title) => title.to_owned(),
                None if open.revision.is_none() && open.read_error.is_none() => t!(s, "chat.loading").to_owned(),
                None => t!(s, "chat.new_session").to_owned(),
            };
            bar.child(
                el().key("session-title")
                    .role("button")
                    .label(tf!(s, "chat.title_rename", title = title))
                    .focusable(true)
                    .press_on_return()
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
    let model = s.current_model().map_or_else(|| t!(s, "chat.model").to_owned(), |(m, _)| m);
    let bar = bar
        .child(
            el().key("model-pill")
                .role("button")
                .label(tf!(s, "chat.model_label", model = model))
                .focusable(true)
                .press_on_return()
                .px(10.0)
                .h(28.0)
                .max_w(if s.compact() { 100.0 } else { 180.0 })
                // It gives way before the title's room is gone (its name truncates).
                .min_w(0.0)
                .shrink()
                .radius(14.0)
                .center_y()
                .fill(crate::look::look(s.dark).button)
                .border(1.0, crate::look::look(s.dark).button_border)
                .hover_fill(t.hover)
                .on_press(App::toggle_model_menu)
                .child(text(tf!(s, "chat.model_pill", model = model)).truncate().font(type_::LABEL).color(t.text)),
        )
        .child(link("archive", t!(s, "chat.archive"), s.dark, App::archive_active))
        .align_y(Align::Center);
    // Narrow, the header has no room left for another action (the title is what gives way, down
    // to nothing): the compress action gets a row of its own below it, see `session_pane`.
    if s.compact() { bar } else { bar.child(compress_control(s, open)) }
}

/// The header's compress action. Compression rewrites the session's stored history, so it is
/// only offered when the session stands still: while a turn runs (the owner refuses it then
/// anyway) or before the session is read, the action is a muted label that says why, never a
/// button that would fail.
fn compress_control(s: &App, open: &OpenSession) -> El {
    let t = tok::theme(s.dark);
    let compressing =
        matches!(&open.edit, Some(p) if matches!(p.edit, Edit::Compress { .. }) && p.state == EditState::Working);
    let unavailable = if compressing {
        Some(t!(s, "chat.compress_disabled_working"))
    } else if open.running {
        Some(t!(s, "chat.compress_disabled_busy"))
    } else if open.revision.is_none() {
        Some(t!(s, "chat.compress_disabled_loading"))
    } else {
        None
    };
    // Narrow headers are crowded: the control gives way (its text truncates) rather than pushing
    // the archive action out; the accessible label always carries the whole reason.
    match unavailable {
        Some(why) => el()
            .key("compress")
            .role("button")
            .label(why)
            .disabled(true)
            .px(8.0)
            .h(24.0)
            .radius(6.0)
            .center()
            .min_w(0.0)
            .shrink()
            .child(text(why).truncate().font(type_::LABEL).color(t.text_secondary)),
        None => el()
            .key("compress")
            .role("button")
            .label(t!(s, "chat.compress"))
            .focusable(true)
            .press_on_return()
            .px(8.0)
            .h(24.0)
            .radius(6.0)
            .center()
            .min_w(0.0)
            .shrink()
            .hover_fill(t.hover)
            .on_press(App::start_compress)
            .child(text(t!(s, "chat.compress")).truncate().font(type_::LABEL).color(t.text_secondary)),
    }
}

/// The compress dialog: an optional focus topic, then the explicit yes. Compression is the one
/// action that rewrites past context, so it is asked for; the yes ignores presses until the
/// dialog has been up long enough to read ([`App::dialog_settled`]), opening as it does under
/// the pointer that asked for it.
pub fn compress_overlay(s: &App) -> Option<El> {
    let draft = s.compress.as_ref()?;
    let t = tok::theme(s.dark);
    let session = draft.session_id.clone();
    let title = s.model.session(&session).and_then(|o| o.title().map(str::to_owned)).unwrap_or_else(|| session.clone());
    let input = input_control(&draft.edit, "compress-focus", t!(s, "chat.compress_focus_label"), s.dark)
        .placeholder(t!(s, "chat.compress_focus_label"), t.text_secondary)
        .autofocus()
        .on_edit(|s: &mut App| &mut s.compress.get_or_insert_with(Default::default).edit)
        .on_submit(|s: &mut App, _| {
            if s.dialog_settled() {
                s.commit_compress();
            }
        });
    let dialog = col()
        .key("compress-dialog")
        .role("alertdialog")
        .label(t!(s, "chat.compress_dialog_title"))
        .modal(true, App::close_compress)
        .w_full()
        .max_w(360.0)
        .padding(18.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.card)
        .child(text(t!(s, "chat.compress_dialog_title")).font(type_::TITLE).color(t.text).wrap().w_full())
        .child(text(title).wrap().w_full().color(t.text_secondary))
        .child(text(t!(s, "chat.compress_dialog_body")).wrap().w_full().max_w(320.0).color(t.text_secondary))
        .child(input)
        .child(
            row()
                .gap(8.0)
                .flex_wrap()
                .justify_end()
                .child(button("compress-cancel", t!(s, "chat.cancel"), s.dark, App::close_compress))
                .child(primary("compress-confirm", t!(s, "chat.compress_confirm"), s.dark, |s: &mut App| {
                    if s.dialog_settled() {
                        s.commit_compress();
                    }
                })),
        );
    Some(modal_overlay(dialog))
}

/// A slim notice while the connection is not ready (the session stays readable).
fn connection_banner(s: &App) -> Option<El> {
    if s.model.status == Some(Status::Ready) {
        return None;
    }
    let status = connection::status_text(s);
    let mut text = status.title;
    if let Some(detail) = status.detail {
        text = tf!(s, "chat.banner_join", title = text, detail = detail);
    }
    Some(banner("connection-banner", &text, s.dark, tok::accent(3, s.dark), None))
}

fn banners(s: &App, open: &OpenSession) -> Vec<El> {
    let mut out = Vec::new();
    if open.stale {
        out.push(banner("stale-banner", t!(s, "chat.stale"), s.dark, tok::accent(3, s.dark), None));
    }
    if let Some(why) = &open.read_error {
        let id = open.session_id.clone();
        let retry = button("read-retry", t!(s, "chat.retry"), s.dark, move |s| s.open_session(&id));
        out.push(banner(
            "read-error",
            &tf!(s, "chat.read_failed", why = s.say(why)),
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
                    Edit::Rename { .. } => t!(s, "chat.saving_title").to_owned(),
                    Edit::Archive { .. } => t!(s, "chat.archiving").to_owned(),
                    Edit::Model { model, .. } => tf!(s, "chat.switching", model = model),
                    Edit::Reasoning { effort } => {
                        tf!(s, "chat.setting_effort", effort = s.say(&hermes_model::models::effort_text(effort)))
                    }
                    Edit::Speed { tier } => {
                        tf!(s, "chat.setting_speed", tier = s.say(&hermes_model::models::tier_text(tier)))
                    }
                    Edit::Compress { .. } => t!(s, "chat.compress_running").to_owned(),
                };
                out.push(banner("edit-working", &what, s.dark, tok::accent(3, s.dark), None));
            }
            EditState::Failed(why) => out.push(banner(
                "edit-failed",
                &s.say(why),
                s.dark,
                tok::accent(2, s.dark),
                Some(link("edit-dismiss", t!(s, "chat.dismiss"), s.dark, dismiss)),
            )),
            EditState::Deferred(note) => out.push(banner(
                "edit-deferred",
                &s.say(note),
                s.dark,
                tok::accent(4, s.dark),
                Some(link("edit-dismiss", t!(s, "chat.dismiss"), s.dark, dismiss)),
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
    panel = panel.child(text(t!(s, "chat.plan")).font(type_::SECTION).color(t.text_secondary));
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
