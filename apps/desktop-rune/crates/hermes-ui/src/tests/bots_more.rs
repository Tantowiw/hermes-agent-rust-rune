//! The Bots pane where a section shows in two connections' buckets, where the focus goes after an
//! action, and the smaller promises of the pane (no chat yet, the eye's dot, "Active now" for the
//! bot whose turn is on screen, the Undo bar's lifetime).

use super::*;
use crate::scenes::bots::{self as fixtures, NOW, bot};
use hermes_model::roster::{RosterEvent, SidebarTab};
use hermes_model::{Connection, Tag, Text};
use rune::{Key, Mods};
use serde_json::Value;

fn connections() -> Vec<Connection> {
    vec![
        Connection {
            id: "local".into(),
            kind: "local".into(),
            label: hermes_text::msg!("connection.this_device").into(),
            unusable: None,
        },
        Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ]
}

fn take_out(app: &mut App) -> Vec<Command> {
    let out = app.outbox().to_vec();
    app.drain_outbox();
    out
}

fn answer_reads(app: &mut App, install: &str, profiles: &[Value]) {
    for command in take_out(app) {
        let Command::Call { tag, .. } = command else { continue };
        let result = match &tag {
            Tag::ListSessions { .. } => json!({"sessions": [], "scope": "stored"}),
            Tag::Roster { .. } => json!({"install_id": install, "profiles": profiles}),
            _ => continue,
        };
        app.dispatch(Event::Answered { tag, result: Ok(result) });
    }
    take_out(app);
}

fn ready(app: &mut App) {
    let e = app.model.epoch();
    app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Status(Status::Ready) });
}

fn work(id: &str) -> Value {
    json!({"sectionId": id, "sectionName": "Work"})
}

/// "Work" has a member on each connection; this device is the one in use.
fn work_on_both(app: &mut App) {
    let local = vec![
        bot("default", "Hermes", Some(30.0), "Morning summary is ready.", json!({})),
        bot("writer", "Writer", Some(7_200.0), "Draft two.", work("work")),
    ];
    let vps = vec![bot("scout", "Scout", Some(5_000.0), "Watching the deploy.", work("work"))];
    app.bots_ui.now = NOW;
    app.dispatch(Event::ConnectionsLoaded { connections: connections(), last_used: None });
    ready(app);
    answer_reads(app, "install-local", &local);
    app.dispatch(Event::SelectConnection { connection_id: Some("vps".into()) });
    ready(app);
    answer_reads(app, "install-vps", &vps);
    app.dispatch(Event::SelectConnection { connection_id: None });
    ready(app);
    answer_reads(app, "install-local", &local);
    app.dispatch(Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    app.dispatch(Event::Roster(RosterEvent::CreateSection { id: "work".into(), name: "Work".into() }));
    take_out(app);
}

fn roster_calls(commands: &[Command]) -> usize {
    commands.iter().filter(|c| matches!(c, Command::Call { tag: Tag::Roster { .. }, .. })).count()
}

fn nodes_keyed(rt: &Runtime<App>, key: &str) -> usize {
    let tree = rt.accessibility_json();
    let mut nodes = Vec::new();
    a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
    nodes.iter().filter(|n| n["key"] == key).count()
}

fn drive(rt: &mut Runtime<App>) {
    rt.update(|s, tx| {
        let now = s.clock;
        s.drive(now, tx);
    });
    rt.frame(1.0 / 60.0);
}

fn drag(rt: &mut Runtime<App>, from: &str, to: &str) {
    rt.frame(0.0);
    let (x, y) = rt.find(from).unwrap_or_else(|| panic!("{from} on screen"));
    let (tx, ty) = rt.find(to).unwrap_or_else(|| panic!("{to} on screen"));
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let f = step as f32 / 6.0;
        rt.pointer_move(x + (tx - x) * f, y + (ty - y) * f);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
}

fn press_settled(rt: &mut Runtime<App>, key: &str) {
    rt.frame(0.5);
    press(rt, key);
}

#[test]
fn a_section_shown_in_two_buckets_has_unique_keys_one_name_field_and_both_headers_take_a_drop() {
    let (mut rt, _) = scene(work_on_both);
    rt.frame(0.0);
    for key in ["bots-section-0-work-options", "bots-section-1-work-options"] {
        assert_eq!(nodes_keyed(&rt, key), 1, "{key}");
    }
    press(&mut rt, "bots-section-0-work-options");
    press_settled(&mut rt, "bots-section-0-work-rename");
    assert_eq!(nodes_keyed(&rt, "bots-section-name"), 1, "one name field");

    // The bot in use's own bucket header, then the other bucket's: both are drop targets.
    let (mut rt, fake) = scene(work_on_both);
    rt.frame(0.0);
    sent(&mut rt, &fake);
    for header in ["bots-section-0-work", "bots-section-1-work"] {
        drag(&mut rt, "bot-local-default", header);
        assert_eq!(roster_calls(&sent(&mut rt, &fake)), 1, "a drop on {header} writes the move");
        rt.update(|s, _| {
            s.model.roster.writes.clear();
        });
    }
}

/// Delete section `first` (its undo window closes), then drop a bot on `second`, which took its
/// place. Returns how many roster writes the drop made.
fn drop_after_delete(first: &'static str, second: &'static str) -> usize {
    let (mut rt, fake) = scene(move |app| {
        let filed = |id: &str, name: &str| json!({"sectionId": id, "sectionName": name});
        let mut profiles = fixtures::team();
        profiles[1] = bot("scout", "Scout", Some(400.0), "Found flights.", filed(first, "First"));
        profiles[2] = bot("writer", "Writer", Some(7_200.0), "Draft two.", filed(second, "Second"));
        fixtures::on_local(app, &profiles);
        for (id, name) in [(first, "First"), (second, "Second")] {
            app.dispatch(Event::Roster(RosterEvent::CreateSection { id: id.into(), name: name.into() }));
        }
        take_out(app);
    });
    rt.frame(0.0);
    rt.frame(0.5);
    sent(&mut rt, &fake);
    rt.update(move |s, _| {
        s.delete_section(first);
        let token = s.model.roster.pending_deletes[first].expiry_token;
        s.dispatch(Event::Page(hermes_model::PageEvent::Elapsed { epoch: 0, id: hermes_model::roster::TIMER | token }));
    });
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    sent(&mut rt, &fake);
    drag(&mut rt, "bot-local-ledger", &format!("bots-section-0-{second}"));
    assert_eq!(rt.state.model.roster.write_error, None, "{first} then {second}");
    roster_calls(&sent(&mut rt, &fake))
}

#[test]
fn a_deleted_sections_old_place_is_no_drop_target_whatever_the_ids_sort_order() {
    assert_eq!(drop_after_delete("sec-b", "sec-a"), 1);
    assert_eq!(drop_after_delete("sec-a", "sec-b"), 1);
}

#[test]
fn after_a_menu_action_or_naming_the_focus_goes_back_to_what_opened_it() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &fixtures::team()[..3]);
        app.dispatch(Event::Roster(RosterEvent::CreateSection { id: "travel".into(), name: "Travel".into() }));
        take_out(app);
    });
    rt.frame(0.0);
    press(&mut rt, "bot-local-writer-options");
    drive(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("bot-local-writer-hide"), "the menu opens on its first item");
    press_settled(&mut rt, "bot-local-writer-move-travel");
    drive(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("bot-local-writer"), "back to the bot");

    press(&mut rt, "bots-new-section");
    drive(&mut rt);
    for ch in "Clients".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    press_key(&mut rt, Key::Enter);
    drive(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("bots-new-section"), "back to the link that opened it");
    let hidden = rt.state.model.roster.show_hidden;
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.model.roster.show_hidden, hidden, "a second Return changed something else");
}

#[test]
fn a_menu_opened_by_a_secondary_click_closes_when_the_user_clicks_elsewhere() {
    let (mut rt, _) = scene(fixtures::bots_sections);
    rt.frame(0.0);
    let (x, y) = rt.find("bot-local-ledger").expect("the row");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
    drive(&mut rt);
    assert!(rt.state.bots_ui.menu.is_some(), "the menu opened");
    press(&mut rt, "bots-search");
    drive(&mut rt);
    assert_eq!(rt.state.bots_ui.menu, None, "the menu stayed open");
}

#[test]
fn on_a_narrow_window_pressing_the_bot_whose_chat_is_open_shows_it_again() {
    let (mut rt, _) = narrow(360.0, |app| {
        fixtures::on_local(app, &[bot("default", "Hermes", Some(30.0), "Morning summary is ready.", json!({}))]);
    });
    settle(&mut rt);
    press(&mut rt, "bot-local-default");
    settle(&mut rt);
    press(&mut rt, "back-to-sessions");
    settle(&mut rt);
    press(&mut rt, "bot-local-default");
    settle(&mut rt);
    assert!(rt.find("main").is_some() && rt.find("sidebar").is_none(), "the chat came back");
}

#[test]
fn pressing_a_bot_that_has_no_chat_yet_says_so() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &fixtures::team());
    });
    press(&mut rt, "bot-local-coach");
    rt.frame(0.5);
    assert!(rt.find("bot-local-coach-no-chat").is_some(), "nothing was said");
    assert_eq!(rt.state.model.active_session, None);
}

#[test]
fn the_eye_lights_for_hidden_activity_only() {
    let hidden = |meta: Value| bot("ops", "Ops", Some(90_000.0), "Disk usage.", meta);
    // A shown bot at work does not light it.
    let (rt, _) = scene(|app| {
        fixtures::on_local(
            app,
            &[bot("default", "Hermes", Some(10.0), "Busy.", json!({})), hidden(json!({"hidden": true}))],
        );
    });
    assert!(!rt.state.hidden_activity());
    // A hidden bot with new mail does.
    let (rt, _) = scene(|app| {
        let clock = fixtures::on_local(app, &[hidden(json!({"hidden": true}))]);
        if let Some(id) = clock {
            app.dispatch(Event::Page(hermes_model::PageEvent::Elapsed { epoch: 0, id }));
        }
        answer_reads(app, "install-local", &[bot("ops", "Ops", Some(80_000.0), "New.", json!({"hidden": true}))]);
    });
    assert!(rt.state.hidden_activity(), "hidden unread mail");
}

#[test]
fn active_now_includes_the_bot_whose_turn_is_on_screen_however_old_its_last_message() {
    let (mut rt, _) = scene(|app| {
        fixtures::on_local(app, &[bot("ops", "Ops", Some(90_000.0), "Disk usage.", json!({}))]);
    });
    press(&mut rt, "bots-filter-active");
    assert!(rt.find("bot-local-ops").is_none(), "an old message is not now");
    rt.update(|s, _| {
        s.open_bot(&("local".into(), "ops".into()));
        let open = s.model.open.get_mut("c-ops").expect("the chat is open");
        open.running = true;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("bot-local-ops").is_some(), "its turn is live on screen");
}

#[test]
fn an_unread_bot_says_so_to_assistive_technology() {
    let (mut rt, _) = scene(fixtures::bots_many);
    rt.frame(0.0);
    let scout = super::settings::a11y_node(&rt, "bot-local-scout").expect("scout");
    assert!(scout["name"].as_str().is_some_and(|n| n.contains("new messages")), "{scout}");
}

#[test]
fn the_undo_bar_leaves_when_its_window_closes() {
    let (mut rt, _) = scene(fixtures::bots_sections);
    rt.frame(0.0);
    assert!(rt.find("bots-undo-later").is_some());
    rt.update(|s, _| {
        let token = s.model.roster.pending_deletes["later"].expiry_token;
        s.dispatch(Event::Page(hermes_model::PageEvent::Elapsed { epoch: 0, id: hermes_model::roster::TIMER | token }));
    });
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(rt.find("bots-undo-later").is_none());
}

#[test]
fn move_out_of_its_section_takes_the_bot_out() {
    let (mut rt, fake) = scene(fixtures::bots_sections);
    rt.frame(0.0);
    press(&mut rt, "bot-local-ledger-options");
    press_settled(&mut rt, "bot-local-ledger-move-none");
    assert_eq!(roster_calls(&sent(&mut rt, &fake)), 1);
    let write = rt.state.model.roster.writes.get(&("local".into(), "ledger".into())).expect("a write");
    assert_eq!(write.target, "ledger");
    let row = hermes_model::roster::merge(&rt.state.model).into_iter().find(|r| r.profile == "ledger").unwrap();
    assert_eq!(hermes_model::roster::row_section(&rt.state.model.roster, &row), None, "it was moved out");
}

fn press_key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}
