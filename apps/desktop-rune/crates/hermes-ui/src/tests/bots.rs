//! The Bots tab as a user drives it: switching tabs, search, the "Active now" filter with an
//! injected clock, hiding, sections (create, rename, reorder, delete with Undo), moving a bot by
//! its menu and by dragging (Escape cancels), a bot of the connection not in use, a narrow window.

use super::*;
use crate::scenes::bots::{self as fixtures, NOW, bot};
use hermes_model::Tag;
use hermes_model::roster::SidebarTab;
use rune::{Key, Mods};

fn press_key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_in(rt: &mut Runtime<App>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
}

/// Run the app's per-frame work (the platform's poll): the focus it wants, the search it follows.
fn drive(rt: &mut Runtime<App>) {
    rt.update(|s, tx| {
        let now = s.clock;
        s.drive(now, tx);
    });
    rt.frame(1.0 / 60.0);
}

/// Press `key` once what just appeared (a menu, a note) has finished coming in.
fn press_settled(rt: &mut Runtime<App>, key: &str) {
    rt.frame(0.5);
    press(rt, key);
}

fn shown(rt: &Runtime<App>, profile: &str) -> bool {
    rt.find(&format!("bot-local-{profile}")).is_some()
}

/// The roster calls among `commands`: (method, params).
fn roster_calls(commands: &[Command]) -> Vec<(&'static str, serde_json::Value)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { tag: Tag::Roster { .. }, method, params } => Some((*method, params.clone())),
            _ => None,
        })
        .collect()
}

fn saved_prefs(commands: &[Command]) -> Vec<serde_json::Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::SavePref { value: Some(v), .. } => serde_json::from_str(v).ok(),
            _ => None,
        })
        .collect()
}

#[test]
fn the_sidebar_switches_between_sessions_and_bots() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
        app.dispatch(Event::Roster(hermes_model::roster::RosterEvent::Tab(SidebarTab::Sessions)));
    });
    rt.frame(0.0);
    assert!(rt.find("bots").is_none() && rt.find("sessions").is_some());
    press(&mut rt, "sidebar-tab-bots");
    assert!(rt.find("bots").is_some() && shown(&rt, "scout"));
    press(&mut rt, "sidebar-tab-sessions");
    assert!(rt.find("bots").is_none());
}

#[test]
fn typing_in_the_search_filters_by_name_handle_and_preview() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
    });
    press(&mut rt, "bots-search");
    type_in(&mut rt, "flight");
    rt.frame(1.0 / 60.0);
    assert!(shown(&rt, "scout"), "the preview matches");
    assert!(!shown(&rt, "writer") && !shown(&rt, "default"));
    let mut rt = rt;
    rt.update(|s, tx| {
        s.drive(1.0, tx);
    });
    assert_eq!(rt.state.model.roster.search, "flight", "the model follows the field");
}

#[test]
fn active_now_shows_bots_that_wrote_within_ninety_seconds_by_the_injected_clock() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
    });
    press(&mut rt, "bots-filter-active");
    // `default` wrote 30 s before NOW; nothing else is that recent.
    assert!(shown(&rt, "default") && !shown(&rt, "scout") && !shown(&rt, "ledger"));
    // 61 seconds later it is no longer "now".
    rt.update(|s, _| s.bots_ui.now = NOW + 61.0);
    rt.frame(1.0 / 60.0);
    assert!(!shown(&rt, "default"));
    press(&mut rt, "bots-filter-all");
    assert!(shown(&rt, "default") && shown(&rt, "scout"));
}

#[test]
fn hiding_a_bot_is_a_metadata_write_and_the_eye_shows_hidden_bots_with_their_activity() {
    let (mut rt, fake) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
    });
    press(&mut rt, "bot-local-writer-options");
    press_settled(&mut rt, "bot-local-writer-hide");
    let calls = roster_calls(&sent(&mut rt, &fake));
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!((calls[0].0, calls[0].1["include_sessions"].clone()), ("profiles.list", json!(false)), "the CAS read");

    // A hidden bot with new mail: off the list, a dot on the eye, back when shown.
    let (mut rt, _) = scene(fixtures::bots_hidden);
    rt.frame(0.0);
    press(&mut rt, "bots-hidden");
    assert!(!shown(&rt, "ops") && !rt.state.model.roster.show_hidden);
    let eye = super::settings::a11y_node(&rt, "bots-hidden").expect("the eye");
    assert_eq!(eye["name"], "Show hidden bots (some have new activity)", "{eye}");
    press(&mut rt, "bots-hidden");
    assert!(shown(&rt, "ops"), "shown again");
}

#[test]
fn a_section_is_created_for_a_bot_renamed_reordered_and_deleted_with_undo() {
    let (mut rt, fake) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
    });
    press(&mut rt, "bot-local-scout-options");
    press_settled(&mut rt, "bot-local-scout-new-section");
    drive(&mut rt);
    type_in(&mut rt, "Travel");
    press_key(&mut rt, Key::Enter);
    let commands = sent(&mut rt, &fake);
    let saved = saved_prefs(&commands);
    assert_eq!(saved.last().map(|p| p["sections"][0]["name"].clone()), Some(json!("Travel")), "{commands:?}");
    assert_eq!(roster_calls(&commands).len(), 1, "scout's move into it starts its write");
    let id = rt.state.model.roster.sections[0].id.clone();

    press(&mut rt, &format!("bots-section-0-{id}-options"));
    press_settled(&mut rt, &format!("bots-section-0-{id}-rename"));
    drive(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.model.roster.sections[0].name, "Travel", "Escape cancels the rename");

    rt.update(|s, _| {
        s.dispatch(Event::Roster(hermes_model::roster::RosterEvent::CreateSection {
            id: "work".into(),
            name: "Work".into(),
        }))
    });
    press(&mut rt, "bots-section-0-work-options");
    press_settled(&mut rt, "bots-section-0-work-up");
    assert_eq!(rt.state.model.roster.sections[0].id, "work", "moved up");

    press(&mut rt, "bots-section-0-work-options");
    press_settled(&mut rt, "bots-section-0-work-delete");
    assert!(rt.find("bots-undo-work").is_some(), "the undo bar");
    press_settled(&mut rt, "bots-undo-work-button");
    assert_eq!(rt.state.model.roster.sections.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["work", &id]);
}

#[test]
fn the_options_menu_is_the_keyboards_way_to_move_a_bot_and_escape_closes_it() {
    let (mut rt, fake) = scene(fixtures::bots_sections);
    rt.frame(0.0);
    press(&mut rt, "bot-local-ledger-options");
    assert!(rt.find("bot-local-ledger-menu").is_some());
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.bots_ui.menu, None, "Escape closes it");
    sent(&mut rt, &fake);
    press(&mut rt, "bot-local-ledger-options");
    press_settled(&mut rt, "bot-local-ledger-move-travel");
    let calls = roster_calls(&sent(&mut rt, &fake));
    assert_eq!(calls.len(), 1, "a move is one write: {calls:?}");
    assert_eq!(rt.state.bots_ui.menu, None, "the menu closed");
    let write = rt.state.model.roster.writes.get(&("local".into(), "ledger".into())).expect("a write chain");
    assert_eq!(write.target, "ledger");
}

/// Drag `profile`'s row onto the header keyed `target`, pressing Escape first when `cancel`.
fn drag(rt: &mut Runtime<App>, profile: &str, target: &str, cancel: bool) {
    rt.frame(0.0);
    let (x, y) = rt.find(&format!("bot-local-{profile}")).expect("the row");
    let (tx, ty) = rt.find(target).expect("the header");
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let f = step as f32 / 6.0;
        rt.pointer_move(x + (tx - x) * f, y + (ty - y) * f);
        rt.frame(1.0 / 60.0);
    }
    if cancel {
        press_key(rt, Key::Escape);
    }
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
}

#[test]
fn dragging_a_bot_onto_a_section_header_moves_it_and_escape_cancels_the_drag() {
    let (mut rt, fake) = scene(fixtures::bots_sections);
    rt.frame(0.0);
    sent(&mut rt, &fake);
    drag(&mut rt, "default", "bots-section-0-travel", true);
    assert!(roster_calls(&sent(&mut rt, &fake)).is_empty(), "a cancelled drag moves nothing");
    assert!(rt.state.bots_ui.drag.is_none());

    drag(&mut rt, "default", "bots-section-0-travel", false);
    let calls = roster_calls(&sent(&mut rt, &fake));
    assert_eq!(calls.len(), 1, "the drop writes the move: {calls:?}");
    let write = rt.state.model.roster.writes.get(&("local".into(), "default".into())).expect("a write chain");
    assert_eq!(write.target, "default");
}

#[test]
fn a_bot_of_a_connection_not_in_use_says_how_to_reach_it_and_never_dials_by_itself() {
    let (mut rt, fake) = scene(fixtures::bots_two_connections);
    rt.frame(0.0);
    sent(&mut rt, &fake);
    press(&mut rt, "bot-local-writer");
    assert!(rt.find("bot-local-writer-passive").is_some(), "the note");
    let commands = sent(&mut rt, &fake);
    assert!(!commands.iter().any(|c| matches!(c, Command::Connect { .. })), "{commands:?}");
    press_settled(&mut rt, "bot-local-writer-switch");
    let commands = sent(&mut rt, &fake);
    assert!(
        commands.iter().any(|c| matches!(c, Command::Connect { connection_id: None, .. })),
        "the user's switch dials this device: {commands:?}"
    );
}

#[test]
fn on_a_narrow_window_the_bots_list_and_a_bots_chat_take_turns() {
    let (mut rt, _) = narrow(360.0, |app| {
        fixtures::on_local(app, &[bot("default", "Hermes", Some(30.0), "Morning summary is ready.", json!({}))]);
    });
    settle(&mut rt);
    assert!(rt.find("bots").is_some() && rt.find("main").is_none(), "the list alone");
    press(&mut rt, "bot-local-default");
    settle(&mut rt);
    assert_eq!(rt.state.model.active_session.as_deref(), Some("c-default"));
    assert!(rt.find("main").is_some() && rt.find("sidebar").is_none(), "the bot's chat alone");
    press(&mut rt, "back-to-sessions");
    settle(&mut rt);
    assert!(rt.find("bots").is_some(), "and back to the bots");
}

#[test]
fn initials_take_two_ascii_words_and_never_an_empty_circle() {
    use crate::bots::row::initials;
    assert_eq!(initials("Research Assistant"), "RA");
    assert_eq!(initials("scout"), "S");
    assert_eq!(initials("ops-bot_two"), "OB");
    assert_eq!(initials("日本"), "?");
}
