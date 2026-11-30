//! The session list.
//!
//! A virtual list (only the rows near the viewport are built, however many sessions were
//! loaded): one row per session (a dot while a turn runs, its title, how many messages and
//! which model), the one on screen highlighted, and at the end a "load more" row while the
//! gateway has older sessions (Electron's `SidebarLoadMoreRow`) or the reason a read failed.
//! Pressing a row opens it: read it, watch it.

use crate::widgets::{dot, link, muted};
use crate::{App, widgets};
use hermes_model::Event;
use hermes_wire::types::CanonicalSessionListRow;
use rune::tok::{self, type_};
use rune::{Cx, El, GrowthSpec, ScrollSpec, col, row, text};
use std::borrow::Cow;

/// Row height the list estimates unvisited rows with.
const ROW_HEIGHT: f32 = 54.0;

/// What a row shows as its title: the title, else what the conversation opened with.
pub fn row_title(row: &CanonicalSessionListRow) -> String {
    let title = row.title.trim();
    if !title.is_empty() {
        return title.to_owned();
    }
    match row.preview.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(preview) => preview.chars().take(60).collect(),
        None => "New session".to_owned(),
    }
}

/// The line under the title.
pub fn row_detail(row: &CanonicalSessionListRow) -> String {
    let count = match row.message_count {
        1 => "1 message".to_owned(),
        n => format!("{n} messages"),
    };
    match row.model.as_deref().filter(|m| !m.is_empty()) {
        Some(model) => format!("{count} · {model}"),
        None => count,
    }
}

pub fn session_list(s: &App, _: &mut Cx<App>) -> El {
    let list = &s.model.sessions;
    let t = tok::theme(s.dark);
    let retry = || link("sessions-retry", "Try again", s.dark, |s| s.dispatch(Event::RefreshSessions));
    if !list.loaded {
        // A read that failed says why; before the connection is ready there is nothing to read.
        let mut out = col().key("sessions").gap(6.0);
        out = match &list.error {
            Some(why) => out
                .child(muted("Could not read your sessions.", s.dark))
                .child(muted(why.as_str(), s.dark))
                .child(retry()),
            None if s.model.status == Some(hermes_gateway::Status::Ready) => {
                out.child(muted("Loading sessions…", s.dark))
            }
            None => out.child(muted("Your sessions appear once the connection is ready.", s.dark)),
        };
        return out;
    }
    if list.rows.is_empty() {
        return match &list.error {
            Some(why) => col()
                .key("sessions")
                .gap(6.0)
                .child(muted("Could not read your sessions.", s.dark))
                .child(muted(why.as_str(), s.dark))
                .child(retry()),
            None => {
                col().key("sessions").gap(6.0).child(text("No sessions yet").font(type_::LABEL).color(t.text_secondary))
            }
        };
    }
    // A footer row while there is more to read or a read failed.
    let footer = list.more || list.loading_more || list.error.is_some();
    let count = list.rows.len() + usize::from(footer);
    col().key("sessions").w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: false }).child(
        col().key("session-rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            count,
            ROW_HEIGHT,
            |s: &App, i| match s.model.sessions.rows.get(i) {
                Some(row) => Cow::Owned(format!("session-{}", row.session_id)),
                None => Cow::Borrowed("sessions-footer"),
            },
            |s: &App, i| match s.model.sessions.rows.get(i) {
                Some(row) => session_row(s, row),
                None => footer_row(s),
            },
        ),
    )
}

fn session_row(s: &App, session: &CanonicalSessionListRow) -> El {
    let t = tok::theme(s.dark);
    let active = s.model.active_session.as_deref() == Some(session.session_id.as_str());
    let id = session.session_id.clone();
    let title = row_title(session);
    let needs_you = s.model.needs_you(&session.session_id);
    let mut heading = row().gap(8.0).items_center();
    if session.running {
        heading = heading.child(dot(tok::accent(4, s.dark)));
    }
    // Amber: it waits for the user (the row's label says so too). A row keeps its height.
    if needs_you {
        heading = heading.child(dot(tok::accent(3, s.dark)));
    }
    heading = heading.child(text(title.clone()).truncate().font(type_::TITLE).color(t.text));
    let mut item = col()
        .key(format!("session-{}", session.session_id))
        .role("button")
        .label({
            let waiting = if needs_you { ", needs your answer" } else { "" };
            match (session.running, active) {
                (true, true) => format!("{title}, running, open{waiting}"),
                (true, false) => format!("{title}, running{waiting}"),
                (false, true) => format!("{title}, open{waiting}"),
                (false, false) => format!("{title}{waiting}"),
            }
        })
        .focusable(true)
        .press_on_return()
        .w_full()
        .px(10.0)
        .py(7.0)
        .radius(8.0)
        .gap(2.0)
        .hover_fill(t.hover)
        .on_press(move |s: &mut App| s.open_session(&id))
        .child(heading)
        .child(text(row_detail(session)).truncate().font(type_::LABEL).color(t.text_secondary));
    if active {
        item = item.fill(t.control_off);
    }
    // Rows use their own padding, not the stack's gap (virtual lists measure rows alone).
    col().w_full().py(1.0).child(item)
}

fn footer_row(s: &App) -> El {
    let list = &s.model.sessions;
    let mut out = col().w_full().px(10.0).py(8.0).gap(6.0);
    if let Some(why) = &list.error {
        let what = if list.error_is_more { "Could not read more" } else { "Could not refresh the list" };
        out = out.child(muted(format!("{what}: {why}"), s.dark));
    }
    if list.loading_more {
        return out.child(muted("Loading…", s.dark));
    }
    // "Load more" while there are pages (also while a refresh runs: the page is read right after);
    // after a failed refresh with nothing more to read, try the refresh again.
    if list.more {
        out.child(
            row().child(widgets::button("sessions-more", "Load more", s.dark, |s| s.dispatch(Event::LoadMoreSessions))),
        )
    } else {
        out.child(link("sessions-retry", "Try again", s.dark, |s| s.dispatch(Event::RefreshSessions)))
    }
}

/// The foot of the sidebar: Settings, which are the Hermes Webapp in the browser for now (the
/// native settings screens are Fase 2b). While it opens the button says so; if it could not,
/// the reason shows until dismissed.
pub fn settings(s: &App) -> El {
    use hermes_model::SettingsState;
    let t = tok::theme(s.dark);
    let mut out = col().key("settings").w_full().gap(4.0);
    match &s.model.settings {
        SettingsState::Opening => {
            out = out.child(
                row()
                    .key("settings-opening")
                    .role("status")
                    .label("Opening Settings")
                    .gap(6.0)
                    .items_center()
                    .child(dot(tok::accent(3, s.dark)))
                    .child(muted("Opening Settings in your browser…", s.dark)),
            );
        }
        SettingsState::Failed(why) => {
            out = out.child(
                row()
                    .key("settings-error")
                    .role("alert")
                    .label(why.clone())
                    .gap(6.0)
                    .items_center()
                    .child(dot(tok::accent(2, s.dark)))
                    .child(text(why.clone()).wrap().font(type_::LABEL).color(t.text).grow(1.0))
                    .child(link("settings-dismiss", "Dismiss", s.dark, |s| s.dispatch(Event::DismissSettings))),
            );
        }
        SettingsState::Idle => {}
    }
    let busy = s.model.settings == SettingsState::Opening;
    let ready = s.model.status == Some(hermes_gateway::Status::Ready);
    out = out.child(update_status(s));
    let checking = s.model.update == hermes_model::UpdateState::Checking;
    out.child(
        row()
            .gap(8.0)
            .items_center()
            .child(crate::composer::action("open-settings", "Settings", s.dark, ready && !busy, |s| {
                s.dispatch(Event::OpenSettings);
            }))
            .child(link("check-update", "Check for updates", s.dark, move |s| {
                if !checking {
                    s.dispatch(Event::CheckUpdate);
                }
            })),
    )
}

/// What the last update check found: up to date, a newer version with its download page, or why
/// it could not be told. Nothing is downloaded or installed (Fase 2a): the page is opened in the
/// browser.
fn update_status(s: &App) -> El {
    use hermes_model::UpdateState;
    let t = tok::theme(s.dark);
    match &s.model.update {
        UpdateState::Idle => col().key("update-idle"),
        UpdateState::Checking => row()
            .key("update-checking")
            .role("status")
            .label("Checking for updates")
            .gap(6.0)
            .items_center()
            .child(dot(tok::accent(3, s.dark)))
            .child(muted("Checking for updates…", s.dark)),
        UpdateState::UpToDate { current } => row()
            .key("update-current")
            .role("status")
            .label(format!("Up to date, version {current}"))
            .gap(6.0)
            .items_center()
            .child(dot(tok::accent(4, s.dark)))
            .child(muted(format!("Up to date (version {current})."), s.dark).grow(1.0))
            .child(link("update-dismiss", "Dismiss", s.dark, |s| s.dispatch(Event::DismissUpdate))),
        UpdateState::Available(u) => col()
            .key("update-available")
            .role("group")
            .label(format!("Version {} is available", u.latest))
            .gap(4.0)
            .child(
                row().gap(6.0).items_center().child(dot(tok::accent(3, s.dark))).child(
                    text(format!("Version {} is available (you have {}).", u.latest, u.current))
                        .wrap()
                        .font(type_::LABEL)
                        .color(t.text),
                ),
            )
            .child(row().child(crate::composer::action("update-download", "Open download page", s.dark, true, |s| {
                s.dispatch(Event::OpenDownload);
            }))),
        UpdateState::Failed(why) => row()
            .key("update-error")
            .role("alert")
            .label(why.clone())
            .gap(6.0)
            .items_center()
            .child(dot(tok::accent(2, s.dark)))
            .child(text(why.clone()).wrap().font(type_::LABEL).color(t.text).grow(1.0))
            .child(link("update-dismiss", "Dismiss", s.dark, |s| s.dispatch(Event::DismissUpdate))),
    }
}
