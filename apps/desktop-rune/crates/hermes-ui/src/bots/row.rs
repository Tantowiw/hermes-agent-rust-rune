//! One bot row and its options menu.
//!
//! The row opens the bot's chat (Return, or a click); its options button (or a secondary click)
//! opens a menu to hide or show it and to move it into a section, the keyboard's way to do what a
//! drag does. Dragging the row onto a section header moves it there; Escape cancels the drag.

use crate::App;
use crate::widgets::{dot, link, muted};
use hermes_model::roster::{self, OpenFeedback, Row, RowKey, effective_sections, row_section};
use rune::tok::{self, type_};
use rune::{Drag, El, Phase, Tx, col, el, row as hrow, text};

/// The row's key: what tests and the a11y tree find it by.
pub fn key_of(key: &RowKey) -> String {
    format!("bot-{}-{}", key.0, key.1)
}

/// Up to two initials of the bot's name (ASCII letters and digits only: other scripts would
/// fall back to a system font), `?` when there are none.
pub fn initials(name: &str) -> String {
    let letters: String = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter_map(|word| word.chars().find(char::is_ascii_alphanumeric))
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase();
    if letters.is_empty() { "?".to_owned() } else { letters }
}

/// The row's accessible name: the name, then what is true of it.
fn label(s: &App, row: &Row, passive: bool) -> String {
    let mut label = row.name().to_owned();
    if row.unread {
        label.push_str(t!(s, "bots.state.unread"));
    }
    if row.meta.hidden {
        label.push_str(t!(s, "bots.state.hidden"));
    }
    if passive {
        label.push_str(&tf!(s, "bots.state.passive", connection = super::connection_label(s, row)));
    } else if row.unreachable {
        label.push_str(t!(s, "bots.state.unreachable"));
    }
    if row.writing {
        label.push_str(t!(s, "bots.state.writing"));
    }
    label
}

fn avatar(s: &App, row: &Row) -> El {
    let t = tok::theme(s.dark);
    el().w(32.0)
        .h(32.0)
        .radius(16.0)
        .center()
        .fill(crate::look::look(s.dark).well)
        .child(text(initials(row.name())).font(type_::LABEL).color(t.text))
}

/// The second line: the last message's preview and when, or why the bot cannot be reached.
fn detail(s: &App, row: &Row, passive: bool) -> El {
    let t = tok::theme(s.dark);
    let preview = row.preview_session().and_then(|p| p.preview.clone()).filter(|p| !p.trim().is_empty());
    let when = row.preview_session().and_then(|p| p.last_active).map(|at| super::ago(s, at));
    let mut line = hrow().gap(6.0).items_center().w_full();
    // The `@handle` when the name is shared with a bot on another connection; the name keeps the
    // first line to itself.
    if row.handle != row.profile {
        let handle = text(format!("@{}", row.handle)) // i18n-ok: a handle's prefix
            .truncate()
            .font(type_::LABEL)
            .color(t.text_secondary)
            .min_w(0.0)
            .max_w(110.0);
        line = line.child(handle);
    }
    let words = match (&preview, row.unreachable && !passive) {
        (_, true) => t!(s, "bots.unreachable").to_owned(),
        (Some(p), false) => p.clone(),
        (None, false) => row.description.clone().unwrap_or_default(),
    };
    line = line.child(text(words).truncate().font(type_::LABEL).color(t.text_secondary).grow(1.0).min_w(0.0));
    if let Some(when) = when {
        line = line.child(text(when).font(type_::LABEL).color(t.text_secondary));
    }
    line
}

/// The name and the unread dot. (The connection is named by the bucket the row is in.)
fn heading(s: &App, row: &Row) -> El {
    let t = tok::theme(s.dark);
    let mut heading = hrow().gap(6.0).items_center().w_full();
    heading = heading.child(text(row.name().to_owned()).truncate().font(type_::TITLE).color(t.text).min_w(0.0));
    heading = heading.child(el().grow(1.0));
    if row.unread {
        heading = heading.child(dot(tok::accent(4, s.dark)));
    }
    heading
}

/// Three dots drawn as shapes (an ellipsis glyph would fall back to a system font).
fn dots(dark: bool) -> El {
    let t = tok::theme(dark);
    let d = || el().w(3.0).h(3.0).radius(1.5).fill(t.text_secondary);
    hrow().gap(2.0).child(d()).child(d()).child(d())
}

fn options_button(s: &App, row: &Row, key: &RowKey) -> El {
    let t = tok::theme(s.dark);
    let open = s.bots_ui.menu.as_ref() == Some(key);
    let toggle = key.clone();
    el().key(format!("{}-options", key_of(key)))
        .role("button")
        .label(tf!(s, "bots.row_options", name = row.name()))
        .expanded(open)
        .has_popup(rune::HasPopup::Menu)
        .focusable(true)
        .press_on_return()
        .w(26.0)
        .h(26.0)
        .radius(6.0)
        .center()
        .hover_fill(t.hover)
        .on_press(move |s: &mut App| s.toggle_bot_menu(&toggle))
        .on_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut Tx| close_on_escape(&mut s.bots_ui.menu, ev))
        .child(dots(s.dark))
}

/// A row being dragged follows nothing (the drop target lights up instead); on release over a
/// section header the bot moves there. A cancelled drag (Escape) moves nothing.
fn on_drag(key: RowKey) -> impl Fn(&mut App, &mut Drag, &mut Tx) + 'static {
    move |s: &mut App, d: &mut Drag, _: &mut Tx| match d.phase {
        Phase::Down => {
            s.bots_ui.drag = None;
            // Only headers on screen now are targets (a deleted section's rect stays behind).
            let drawn = super::drawn_zones(s);
            s.bots_ui.zones.retain(|zone, _| drawn.contains(zone));
        }
        Phase::Move => {
            if (d.dx.abs() + d.dy.abs()) < 6.0 {
                return;
            }
            let [x, y] = d.window_point();
            let over = s
                .bots_ui
                .zones
                .iter()
                .find(|(_, [zx, zy, zw, zh])| x >= *zx && x <= zx + zw && y >= *zy && y <= zy + zh)
                .map(|(id, _)| id.clone());
            s.bots_ui.drag = Some((key.clone(), over));
        }
        Phase::Up => {
            let Some((dragged, over)) = s.bots_ui.drag.take() else { return };
            if d.cancelled() {
                return;
            }
            if let Some(zone) = over {
                let section = zone.split_once(':').map_or("", |(_, id)| id).to_owned();
                s.move_bot(&dragged, (!section.is_empty()).then_some(section));
                s.focus_wanted = Some(key_of(&dragged));
            }
        }
    }
}

/// One bot.
pub fn view(s: &App, row: &Row) -> El {
    let t = tok::theme(s.dark);
    let key = (row.connection.clone(), row.profile.clone());
    let passive = row.connection != roster::active_connection_id(&s.model);
    let open_key = key.clone();
    let menu_key = key.clone();
    let dragged = s.bots_ui.drag.as_ref().is_some_and(|(k, _)| *k == key);
    let active = s
        .model
        .active_session
        .as_deref()
        .is_some_and(|id| !passive && row.canonical.as_ref().is_some_and(|c| c.resolved_id == id || c.id == id));
    let mut item = hrow()
        .key(key_of(&key))
        .role("button")
        .label(label(s, row, passive))
        .focusable(true)
        .press_on_return()
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(8.0)
        .radius(8.0)
        .items_center()
        .hover_fill(t.hover)
        .opacity(if dragged || row.meta.hidden { 0.55 } else { 1.0 })
        .on_press(move |s: &mut App| s.open_bot(&open_key))
        .on_secondary_press(move |s: &mut App, _, _: &mut Tx| {
            s.bots_ui.menu = None;
            s.toggle_bot_menu(&menu_key);
        })
        .on_drag(on_drag(key.clone()))
        .child(avatar(s, row))
        .child(col().grow(1.0).min_w(0.0).gap(2.0).child(heading(s, row)).child(detail(s, row, passive)))
        .child(options_button(s, row, &key));
    if active {
        item = item.fill(crate::look::look(s.dark).selected);
    }
    let mut out = col().w_full().py(1.0).gap(4.0).child(item);
    if s.bots_ui.menu.as_ref() == Some(&key) {
        out = out.child(menu(s, row, &key));
    }
    if let Some(note) = note(s, row, &key, passive) {
        out = out.child(note);
    }
    out
}

/// What the last action on this row could not do, how to reach a passive bot, or that it has no
/// chat to open yet.
fn note(s: &App, row: &Row, key: &RowKey, passive: bool) -> Option<El> {
    if s.bots_ui.no_chat.as_ref() == Some(key) && row.canonical.is_none() {
        return Some(
            muted(t!(s, "bots.no_chat"), s.dark).key(format!("{}-no-chat", key_of(key))).role("status").px(8.0),
        );
    }
    if let Some((k, why)) = &s.model.roster.write_error
        && k == key
    {
        return Some(crate::forms::alert(&format!("{}-error", key_of(key)), s.say(why), s.dark));
    }
    let asked = matches!(&s.model.roster.open_feedback, Some(OpenFeedback::Passive(k)) if k == key);
    if asked && passive {
        let connection = row.connection.clone();
        let name = super::connection_label(s, row);
        return Some(
            col()
                .key(format!("{}-passive", key_of(key)))
                .role("status")
                .gap(4.0)
                .px(8.0)
                .child(muted(tf!(s, "bots.passive_note", connection = name), s.dark))
                .child(hrow().child(link(
                    format!("{}-switch", key_of(key)),
                    &tf!(s, "bots.switch", connection = name),
                    s.dark,
                    move |s: &mut App| s.switch_to(&connection),
                ))),
        );
    }
    None
}

/// The options: hide or show, move into each section or out of its own, a new section for it.
fn menu(s: &App, row: &Row, key: &RowKey) -> El {
    let t = tok::theme(s.dark);
    let mut menu = col()
        .key(format!("{}-menu", key_of(key)))
        .role("menu")
        .label(t!(s, "bots.menu"))
        .focus_group()
        .gap(2.0)
        .px(8.0)
        .py(4.0)
        .radius(8.0)
        .fill(t.card)
        .on_focus_within_change(|s: &mut App, within, _: &mut Tx| {
            if !within {
                s.bots_ui.menu = None;
            }
        })
        .on_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut Tx| close_on_escape(&mut s.bots_ui.menu, ev));
    let hidden = row.meta.hidden;
    let k = key.clone();
    let hide_label = if hidden { t!(s, "bots.unhide") } else { t!(s, "bots.hide") };
    menu = menu.child(item(format!("{}-hide", key_of(key)), hide_label, s.dark, move |s| s.hide_bot(&k, !hidden)));
    let current = row_section(&s.model.roster, row);
    let all = roster::merge(&s.model);
    for section in effective_sections(&s.model.roster, &all) {
        if current.as_deref() == Some(section.id.as_str()) {
            continue;
        }
        let (k, id) = (key.clone(), section.id.clone());
        let words = tf!(s, "bots.move_to", section = section.name);
        menu = menu.child(item(format!("{}-move-{}", key_of(key), section.id), &words, s.dark, move |s| {
            s.move_bot(&k, Some(id.clone()))
        }));
    }
    if current.is_some() {
        let k = key.clone();
        menu = menu.child(item(format!("{}-move-none", key_of(key)), t!(s, "bots.move_to_none"), s.dark, move |s| {
            s.move_bot(&k, None)
        }));
    }
    let k = key.clone();
    menu.child(item(format!("{}-new-section", key_of(key)), t!(s, "bots.new_section_with"), s.dark, move |s| {
        s.start_new_section(Some(k.clone()))
    }))
}

impl App {
    /// Open the bot's options with the focus on the first of them (so leaving the menu closes it),
    /// or close them.
    pub fn toggle_bot_menu(&mut self, key: &RowKey) {
        if self.bots_ui.menu.as_ref() == Some(key) {
            self.bots_ui.menu = None;
            return;
        }
        self.bots_ui.menu = Some(key.clone());
        self.focus_wanted = Some(format!("{}-hide", key_of(key)));
    }
}

/// Escape closes an open menu (on its button or inside it).
pub fn close_on_escape<T>(open: &mut Option<T>, ev: &rune::KeyEvent) -> bool {
    if ev.key == rune::Key::Escape && open.is_some() {
        *open = None;
        return true;
    }
    false
}

/// A menu item.
pub fn item(key: String, label: &str, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    let t = tok::theme(dark);
    hrow()
        .key(key)
        .role("menuitem")
        .label(label)
        .focusable(true)
        .press_on_return()
        .w_full()
        .px(8.0)
        .h(28.0)
        .radius(6.0)
        .items_center()
        .hover_fill(t.hover)
        .on_press(press)
        .child(text(label).font(type_::LABEL).color(t.text))
}
