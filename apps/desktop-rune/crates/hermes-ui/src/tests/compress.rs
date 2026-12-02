//! The header's compress action and its dialog, driven the way a user does (the review of Prompt 8a
//! found the yes dead in an idle app and the settle wait skippable by closing and reopening).

use super::settings::{a11y_node, clock, element, sized};
use super::*;

fn idle(app: &mut App) {
    scenes::connected(app, 12, false);
    scenes::open(app, scenes::messages(4), json!({}));
}

fn mutates(commands: &[Command]) -> Vec<serde_json::Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { method: "session.mutate", params, .. } => Some(params.clone()),
            _ => None,
        })
        .collect()
}

/// The user opens the dialog, reads it for five seconds, presses Compress. Nothing else happens in
/// the app meanwhile (an idle session: no gateway event).
#[test]
fn the_confirm_works_in_an_idle_app() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    clock(&mut rt, 1.0);
    press(&mut rt, "compress");
    assert!(rt.state.compress.is_some(), "the dialog is open");
    clock(&mut rt, 5.0);
    press(&mut rt, "compress-confirm");
    let out = sent(&mut rt, &fake);
    assert_eq!(mutates(&out).len(), 1, "the yes did nothing: dialog still open = {}", rt.state.compress.is_some());
}

/// Same, by keyboard: Enter in the focus field after five seconds.
#[test]
fn enter_in_the_focus_field_works_in_an_idle_app() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    clock(&mut rt, 1.0);
    press(&mut rt, "compress");
    clock(&mut rt, 5.0);
    assert_eq!(rt.presented_focus_key(), Some("compress-focus"));
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(mutates(&out).len(), 1, "Enter did nothing: dialog still open = {}", rt.state.compress.is_some());
}

/// The dialog was up once (and noticed by an event), cancelled, and is opened again: the second
/// opening must wait its settle time again. Here Enter is pressed at once.
#[test]
fn a_reopened_dialog_waits_its_settle_time_again() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    clock(&mut rt, 1.0);
    press(&mut rt, "compress");
    // Any event of the app (here: the session's usage) lets the app notice the dialog.
    let epoch = rt.state.model.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "session.usage",
        "session_id": scenes::SESSION, "payload": {"total": 1}}))
    .expect("an envelope");
    rt.update(move |s, _| {
        s.dispatch(Event::Gateway { epoch, event: GatewayEvent::Event { frame, replayed: false } });
    });
    clock(&mut rt, 5.0);
    press(&mut rt, "compress-cancel");
    assert!(rt.state.compress.is_none());
    let _ = sent(&mut rt, &fake);
    // Opened again and confirmed within the same instant (a double press of Return on the header
    // action: the second one lands in the autofocused field).
    press(&mut rt, "compress");
    clock(&mut rt, 0.05);
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(mutates(&out).is_empty(), "a compression went out {}s after the dialog opened: {out:?}", 0.05);
}

/// While a compression is working the header must not offer another one (Electron: `pending`).
#[test]
fn the_action_is_not_offered_while_a_compression_works() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.dispatch(Event::CompressSession {
            session_id: scenes::SESSION.into(),
            focus: None,
            literal: false,
            request_id: "c-1".into(),
        });
    });
    rt.frame(1.0 / 60.0);
    let _ = sent(&mut rt, &fake);
    press(&mut rt, "compress");
    assert!(rt.state.compress.is_none(), "the dialog opens over a compression that is still working");
}

/// The dialog is for the session it was opened on; the session's turn starts while it is up.
#[test]
fn a_turn_that_starts_under_the_dialog_closes_it() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    press(&mut rt, "compress");
    assert!(rt.state.compress.is_some());
    let epoch = rt.state.model.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "session.info",
        "session_id": scenes::SESSION, "payload": {"running": true}}))
    .expect("an envelope");
    rt.update(move |s, _| {
        s.dispatch(Event::Gateway { epoch, event: GatewayEvent::Event { frame, replayed: false } });
    });
    clock(&mut rt, 5.0);
    assert!(rt.state.compress.is_none(), "the owner refuses a compression while a turn runs: the dialog goes");
    let out = sent(&mut rt, &fake);
    assert!(mutates(&out).is_empty(), "sent to a session whose turn runs: {out:?}");
}

/// What the dialog's "focus topic" becomes on the wire.
#[test]
fn a_topic_that_starts_with_here_is_sent_as_the_literal_topic() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    press(&mut rt, "compress");
    let epoch = rt.state.model.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "session.usage",
        "session_id": scenes::SESSION, "payload": {"total": 1}}))
    .expect("an envelope");
    rt.update(move |s, _| {
        s.dispatch(Event::Gateway { epoch, event: GatewayEvent::Event { frame, replayed: false } });
    });
    typed(&mut rt, "here is what we decided about reconnect");
    clock(&mut rt, 5.0);
    press(&mut rt, "compress-confirm");
    let out = sent(&mut rt, &fake);
    let sent = mutates(&out);
    assert_eq!(sent.len(), 1, "{out:?}");
    assert_eq!(
        sent[0]["payload"],
        json!({"focus": "here is what we decided about reconnect", "preview": false, "partial": false, "keep_last": 2}),
        "a topic field's text is the topic, never the slash command's `here` boundary"
    );
}

/// The disabled action: what assistive technology is told.
#[test]
fn the_unavailable_action_is_announced_as_disabled() {
    let (mut rt, _) = scene(|app| {
        scenes::connected(app, 12, false);
        scenes::open(app, scenes::messages(4), json!({"running": true}));
    });
    rt.frame(0.0);
    let node = a11y_node(&rt, "compress").expect("the compress control is in the tree");
    assert_eq!(node["states"], json!(["disabled"]), "announced as disabled, not as a live button: {node}");
}

/// 390 pt: what the header shows of the action and of its reason.
#[test]
fn narrow_header_keeps_the_title_and_the_action_readable() {
    for (name, extra) in [("idle", json!({})), ("busy", json!({"running": true}))] {
        let (mut rt, _) = sized((390.0, 700.0), |app| {
            scenes::connected(app, 12, false);
            scenes::open(app, scenes::messages(4), extra.clone());
        });
        rt.frame(0.0);
        rt.frame(0.5);
        let rect = |key: &str| element(&rt, key).unwrap_or_else(|| panic!("{name}: no {key}")).rect;
        let [_, _, title_w, _] = rect("session-title");
        assert!(title_w >= 80.0, "{name}: the title is the part of the header worth reading: {title_w} pt wide");
        let [x, y, w, h] = rect("compress");
        assert!(x >= 0.0 && x + w <= 390.0 && y >= 0.0 && y + h <= 700.0, "{name}: off screen");
        let header = rect("session-header");
        assert!(y >= header[1] + header[3], "{name}: the action has a row of its own below the header");
        if name == "busy" {
            let node = a11y_node(&rt, "compress").expect("in the tree");
            assert_eq!(node["name"], json!("Compress · busy"), "the reason is the name");
            assert!(w >= 90.0, "the reason is readable on the row: {w} pt");
        }
    }
}

/// Opened by keyboard, closed by Escape: where the focus goes back to.
#[test]
fn escape_closes_and_the_focus_returns_to_the_action() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    super::settings::tab_to(&mut rt, "compress");
    key(&mut rt, Key::Enter);
    rt.frame(0.5);
    assert!(rt.state.compress.is_some(), "Return on the action opens the dialog");
    key(&mut rt, Key::Escape);
    rt.frame(0.5);
    assert!(rt.state.compress.is_none(), "Escape closes it");
    assert!(sent(&mut rt, &fake).iter().all(|c| !matches!(c, Command::Call { method: "session.mutate", .. })));
    assert_eq!(rt.presented_focus_key(), Some("compress"), "the focus returns to what opened the dialog");
}

/// The dialog's nodes as assistive technology sees them, and what a sighted user is told about
/// the empty field.
#[test]
fn the_empty_field_shows_what_it_is_for() {
    let (mut rt, _) = scene(idle);
    rt.frame(0.0);
    press(&mut rt, "compress");
    rt.frame(0.5);
    let node = a11y_node(&rt, "compress-focus").expect("the field");
    assert!(
        node.get("placeholder").is_some(),
        "an empty field says what to type (not only to assistive technology): {node}"
    );
}

/// The dialog outlives the session it is about leaving the screen.
#[test]
fn the_dialog_closes_when_its_session_leaves_the_screen() {
    let (mut rt, _) = scene(idle);
    rt.frame(0.0);
    press(&mut rt, "compress");
    assert!(rt.state.compress.is_some());
    rt.update(|s, _| s.dispatch(Event::SelectConnection { connection_id: None }));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.compress.is_none(), "the dialog is still up over another connection");
}

/// A double press of Return on the header action (the second lands in the autofocused field).
#[test]
fn a_double_return_on_the_action_does_not_compress() {
    let (mut rt, fake) = scene(idle);
    rt.frame(0.0);
    clock(&mut rt, 1.0);
    super::settings::tab_to(&mut rt, "compress");
    key(&mut rt, Key::Enter);
    clock(&mut rt, 0.05);
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(mutates(&out).is_empty(), "{out:?}");
    assert!(rt.state.compress.is_some(), "the dialog stays for the user to read");
}

/// A very long focus (pasted text) at 390 pt: the dialog and its buttons stay on screen.
#[test]
fn a_long_focus_at_390_keeps_the_buttons_on_screen() {
    let (mut rt, _) = sized((390.0, 700.0), idle);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.start_compress();
        if let Some(d) = s.compress.as_mut() {
            d.edit.replace_text("fokus yang sangat panjang sekali ".repeat(40));
        }
    });
    rt.frame(0.5);
    let confirm = element(&rt, "compress-confirm").expect("the yes is laid out");
    let [x, y, w, h] = confirm.rect;
    assert!(x >= 0.0 && x + w <= 390.0 && y >= 0.0 && y + h <= 700.0, "the yes is off screen: {:?}", confirm.rect);
}
