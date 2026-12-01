//! The connection picker and the connection's status.
//!
//! The picker lists the local gateway and the connections saved in the shared store; adding or
//! editing one happens in the Electron app for now (Fase 2b), and the picker says so. The status
//! says what the gateway is doing in words a user can act on: a cold start can take tens of
//! seconds, a reconnect shows its last reason, and a failure offers a retry and the Electron app.

use crate::App;
use hermes_gateway::Status;
use hermes_model::{Connection, Event, SettingsPage};
use rune::tok::{self, type_};
use rune::{Color, Cx, El, col, el, row, text};

/// What the status panel shows: a headline, the detail, and what the user can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusText {
    pub title: String,
    pub detail: Option<String>,
    pub retry: bool,
    pub open_electron: bool,
    /// Green when connected, amber while working on it, red when it needs the user.
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Busy,
    Problem,
}

/// The active connection's name (the local gateway when none is chosen).
pub fn active_label(s: &App) -> String {
    let id = s.model.active_connection.as_deref().unwrap_or("local");
    s.model
        .connections
        .iter()
        .find(|c| c.id == id)
        .map(|c| s.say(&c.label))
        .unwrap_or_else(|| if id == "local" { t!(s, "connection.this_device").into() } else { id.to_owned() })
}

/// The status panel's words for the model's state. "Try again" is offered only while a
/// connection is chosen (it retries that one).
pub fn status_text(s: &App) -> StatusText {
    let text = |title: String, detail: Option<String>, tone: Tone| StatusText {
        title,
        detail,
        retry: false,
        open_electron: false,
        tone,
    };
    let label = active_label(s);
    let chosen = s.model.connected;
    let Some(status) = &s.model.status else {
        return match chosen {
            true => text(tf!(s, "connection.connecting_to", label = label), None, Tone::Busy),
            false => text(t!(s, "connection.loading").into(), None, Tone::Busy),
        };
    };
    let mut out = match status {
        Status::Idle => text(t!(s, "connection.not_connected").into(), None, Tone::Busy),
        Status::Discovering => text(
            t!(s, "connection.starting.title").into(),
            Some(tf!(s, "connection.starting.detail", label = label)),
            Tone::Busy,
        ),
        Status::Minting | Status::Connecting => text(
            t!(s, "connection.connecting.title").into(),
            Some(tf!(s, "connection.connecting.detail", label = label)),
            Tone::Busy,
        ),
        Status::Ready => {
            let sessions = tn!(s, "connection.sessions", s.model.sessions.rows.len() as u64);
            text(tf!(s, "connection.connected", label = label), Some(sessions), Tone::Ok)
        }
        // Lost after it worked: a drop. Never connected yet: still trying (a cold start past the
        // discovery wait, a host that is down).
        Status::Reconnecting { attempt, last_error, .. } if s.model.ever_ready => StatusText {
            retry: true,
            ..text(
                tf!(s, "connection.reconnecting", attempt = s.number(u64::from(*attempt))),
                Some(tf!(s, "connection.dropped", label = label, error = last_error)),
                Tone::Busy,
            )
        },
        Status::Reconnecting { attempt, last_error, .. } => StatusText {
            retry: true,
            ..text(
                tf!(s, "connection.still_trying", label = label, attempt = s.number(u64::from(*attempt))),
                Some(tf!(s, "connection.last_error", error = last_error)),
                Tone::Busy,
            )
        },
        Status::WaitingForUpdate { reason } => {
            text(t!(s, "connection.updating").into(), Some(reason.clone()), Tone::Busy)
        }
        Status::SignInRequired { reason } => StatusText {
            retry: true,
            open_electron: true,
            ..text(
                t!(s, "connection.sign_in.title").into(),
                Some(tf!(s, "connection.sign_in.detail", reason = reason, label = label)),
                Tone::Problem,
            )
        },
        Status::Failed { reason } => StatusText {
            retry: true,
            open_electron: true,
            ..text(
                tf!(s, "connection.cannot_connect", label = label),
                Some(s.startup_failure.as_ref().map_or_else(|| reason.clone(), |why| s.say(why))),
                Tone::Problem,
            )
        },
    };
    out.retry &= chosen;
    out
}

fn tone_color(tone: Tone, dark: bool) -> Color {
    match tone {
        Tone::Ok => tok::accent(4, dark),
        Tone::Busy => tok::accent(3, dark),
        Tone::Problem => tok::accent(2, dark),
    }
}

fn dot(color: Color) -> El {
    el().w(8.0).h(8.0).radius(4.0).fill(color)
}

fn button(key: &str, label: &str, dark: bool, press: fn(&mut App)) -> El {
    let t = tok::theme(dark);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .px(14.0)
        .h(30.0)
        .radius(8.0)
        .center()
        .fill(t.control_off)
        .hover_fill(t.hover)
        .on_press(press)
        .child(text(label).color(t.text))
}

/// The active connection, and when open the list to switch to another.
pub fn picker(s: &App, _: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let tone = status_text(s).tone;
    let current = row()
        .key("connection-picker")
        .role("button")
        .label(t!(s, "connection.picker_label"))
        .focusable(true)
        .gap(8.0)
        .px(10.0)
        .h(32.0)
        .radius(8.0)
        .align_y(rune::Align::Center)
        .hover_fill(t.hover)
        .on_press(|s: &mut App| s.picker_open = !s.picker_open)
        .child(dot(tone_color(tone, s.dark)))
        .child(text(active_label(s)).truncate().color(t.text));
    let mut out = col().key("connections").gap(4.0).child(current);
    if s.picker_open {
        let active = s.model.active_connection.as_deref().unwrap_or("local");
        let local = Connection {
            id: "local".into(),
            kind: "local".into(),
            label: hermes_text::msg!("connection.this_device").into(),
            unusable: None,
        };
        let saved = s.model.connections.iter().filter(|c| c.id != "local");
        let listed =
            std::iter::once(s.model.connections.iter().find(|c| c.id == "local").unwrap_or(&local)).chain(saved);
        for c in listed {
            out = out.child(choice(s, c, c.id == active));
        }
        out = out.child(crate::widgets::link("connection-manage", t!(s, "conn.manage"), s.dark, |s| {
            // Straight to the page, also on a narrow window (where Settings opens on its list).
            s.open_settings(SettingsPage::Connections);
        }));
    }
    out
}

fn choice(s: &App, c: &Connection, active: bool) -> El {
    let t = tok::theme(s.dark);
    let id = c.id.clone();
    let kind = match c.kind.as_str() {
        "local" => t!(s, "connection.kind.local"),
        "ssh" => t!(s, "connection.kind.ssh"),
        "cloud" => t!(s, "connection.kind.cloud"),
        _ => t!(s, "connection.kind.remote"),
    };
    let mut item = col()
        .key(format!("connection-{}", c.id))
        .role("button")
        .label(s.say(&c.label))
        .focusable(c.unusable.is_none())
        .disabled(c.unusable.is_some())
        .px(10.0)
        .py(6.0)
        .radius(8.0)
        .fill(if active { t.control_off } else { t.card })
        .child(text(s.say(&c.label)).color(if c.unusable.is_some() { t.text_secondary } else { t.text }))
        .child(text(kind).font(type_::LABEL).color(t.text_secondary));
    if let Some(why) = &c.unusable {
        item = item.child(text(s.say(why)).wrap().font(type_::LABEL).color(t.text_secondary));
    } else {
        item = item.hover_fill(t.hover).on_press(move |s: &mut App| {
            s.picker_open = false;
            let connection_id = (id != "local").then(|| id.clone());
            s.dispatch(Event::SelectConnection { connection_id });
        });
    }
    item
}

/// What the connection is doing, and what the user can do about it.
pub fn status_panel(s: &App, _: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let status = status_text(s);
    let mut panel = col().key("connection-status").role("status").label(status.title.as_str()).gap(10.0).child(
        row()
            .gap(8.0)
            .align_y(rune::Align::Center)
            .child(dot(tone_color(status.tone, s.dark)))
            .child(text(status.title.as_str()).font(type_::TITLE).color(t.text)),
    );
    if let Some(detail) = &status.detail {
        panel = panel.child(text(detail.as_str()).wrap().color(t.text_secondary));
    }
    let mut actions = row().key("connection-actions").gap(8.0);
    if status.retry {
        actions = actions.child(button("retry", t!(s, "connection.retry"), s.dark, |s| s.dispatch(Event::Reconnect)));
    }
    if status.open_electron {
        actions = actions.child(button("open-electron", t!(s, "connection.open_electron"), s.dark, App::open_electron));
    }
    panel = panel.child(actions);
    if let Some(e) = &s.electron_error {
        panel =
            panel.child(text(tf!(s, "connection.electron_failed", error = s.say(e))).wrap().color(t.text_secondary));
    }
    panel
}
