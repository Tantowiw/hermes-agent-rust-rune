//! Section names: one path sets a name and saves it, backend names are adopted only when every
//! known member agrees, and a user's rename is never reverted by a poll.

use super::sim::*;
use super::*;

fn pending_read_of(sim: &Sim, profile: &str) -> u64 {
    sim.state
        .roster
        .pending
        .iter()
        .find_map(|(serial, (_, p))| match p {
            Pending::WriteRead { key, .. } if key.1 == profile => Some(*serial),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no write read for {profile}"))
}

#[test]
fn a_rename_survives_a_poll_that_still_shows_the_member_moving_out() {
    let mut sim = sectioned_sim(Some("t"));
    sim.rost(RosterEvent::MoveToSection { connection: "local".into(), profile: "default".into(), section: None });
    sim.rost(RosterEvent::RenameSection { id: "t".into(), name: "Squad".into() });
    // The poll clock fires while the move's read is still unanswered: the backend still shows
    // `default` in "Team".
    sim.run_until(POLL_MS);
    let poll = sim.take_call(Call::is_poll);
    sim.answer(poll);
    assert_eq!(sim.section_name("t").as_deref(), Some("Squad"), "the poll reverted the rename");
    sim.settle(20_000);
    assert_eq!(sim.section_name("t").as_deref(), Some("Squad"));
    assert_eq!(sim.saved_name("t"), sim.section_name("t"));
    assert!(sim.errors.is_empty(), "{:?}", sim.errors);
}

#[test]
fn a_rename_that_reaches_one_member_keeps_the_new_label_and_tells_the_user() {
    let mut server = sectioned_server(Some("s"));
    server.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    let mut sim = Sim::booted(server);
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    let scout = pending_read_of(&sim, "scout");
    let failed = sim.take_call(|c| c.serial == scout);
    sim.deliver(&failed, Err(Failure::new("boom")));
    sim.settle(20_000);
    assert_eq!(sim.servers["local"].meta("default").2.as_deref(), Some("Accounts"));
    assert_eq!(sim.servers["local"].meta("scout").2.as_deref(), Some("Clients"));
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"), "members disagree: the local name stays");
    assert_eq!(sim.saved_name("s"), sim.section_name("s"));
    assert!(sim.errors.iter().any(|e| e.starts_with("local/scout")), "the failed member was reported");
}

#[test]
fn visiting_a_connection_whose_member_still_has_the_old_name_keeps_the_rename() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), sectioned_server(Some("s")));
    let mut vps = Server::with("install-vps", &["default"]);
    vps.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(Some("vps"));
    sim.visit(None);
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    sim.settle(10_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"));
    sim.visit(Some("vps"));
    sim.settle(10_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"), "visiting the VPS reverted the rename");
    assert_eq!(sim.saved_name("s"), sim.section_name("s"));
    // The rename was owed to the VPS member: it goes out once the VPS is the connection in use.
    assert_eq!(sim.servers["vps"].meta("default").2.as_deref(), Some("Accounts"));
    assert_eq!(sim.servers["vps"].configures.len(), 1, "once");
}

#[test]
fn a_name_every_member_agrees_on_is_adopted_and_saved_without_any_backend_write() {
    let mut sim = Sim::default();
    let mut local = Server::with("install", &["default", "scout", "ops"]);
    local.file("default", json!({"sectionId": "s"}));
    local.file("scout", json!({"sectionId": "s", "sectionName": "Old"}));
    local.file("ops", json!({"sectionId": "gone", "sectionName": "Gone", "hidden": true}));
    let mut vps = Server::with("install-vps", &["default"]);
    vps.legacy = true;
    vps.file("default", json!({"sectionId": "s", "sectionName": "Other"}));
    sim.servers.insert("local".into(), local);
    sim.servers.insert("vps".into(), vps);
    let pref = json!({"version": 1, "sections": [{"id": "s", "name": "Mine"}, {"id": "empty", "name": "Empty"}],
        "deleted": ["gone"]});
    let mut values = Map::new();
    values.insert(SECTIONS_PREF.into(), json!(pref.to_string()));
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.ev(Event::PrefsLoaded { values });
    sim.status(Status::Ready);
    sim.settle(30_000);
    // The only named member says "Old": every known member agrees, so it is adopted AND saved.
    assert_eq!(sim.section_name("s").as_deref(), Some("Old"));
    assert_eq!(sim.saved_name("s"), sim.section_name("s"));
    assert!(!sim.effective().contains_key("gone"), "a tombstoned section is not adopted");
    sim.status(Status::Discovering);
    sim.settle(3_000);
    sim.status(Status::Ready);
    sim.settle(12_000);
    sim.visit(Some("vps"));
    sim.settle(30_000);
    sim.visit(None);
    sim.settle(30_000);
    // The VPS member disagrees: nothing more is adopted, and memory still equals the preference.
    assert_eq!(sim.section_name("s").as_deref(), Some("Old"));
    assert_eq!(sim.saved_name("s"), sim.section_name("s"));
    let configured: usize = sim.servers.values().map(|s| s.configures.len()).sum();
    let asked = sim.calls.iter().filter(|c| c.method == "profiles.configure").count();
    assert_eq!((configured, asked), (0, 0), "the roster wrote to a backend with no user action");
}

#[test]
fn a_rename_with_no_writable_member_is_kept_until_the_members_agree_with_it() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), Server::with("install", &["default"]));
    let mut vps = Server::with("install-vps", &["default"]);
    vps.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(Some("vps"));
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    sim.visit(None);
    // The only member is passive: the rename writes nothing, and the next polls must not revert it.
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    sim.settle(12_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"));
    assert_eq!(sim.saved_name("s").as_deref(), Some("Accounts"));
    // Another desktop re-stamps the member with the same name: they agree, nothing changes.
    sim.servers.get_mut("vps").unwrap().file("default", json!({"sectionId": "s", "sectionName": "Accounts"}));
    sim.visit(Some("vps"));
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"));
    // Now that the members confirmed it, a later rename made elsewhere is adopted again.
    sim.servers.get_mut("vps").unwrap().file("default", json!({"sectionId": "s", "sectionName": "Partners"}));
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Partners"));
    assert_eq!(sim.saved_name("s").as_deref(), Some("Partners"));
}

#[test]
fn a_rename_made_elsewhere_is_adopted_once_every_member_carries_it() {
    let mut sim = sectioned_sim(Some("s"));
    let prefs_before = sim.prefs.len();
    sim.servers.get_mut("local").unwrap().file("default", json!({"sectionId": "s", "sectionName": "Accounts"}));
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Clients"), "members disagree while the re-stamp is under way");
    assert_eq!(sim.prefs.len(), prefs_before, "nothing changed, nothing is saved");
    sim.servers.get_mut("local").unwrap().file("scout", json!({"sectionId": "s", "sectionName": "Accounts"}));
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Accounts"));
    assert_eq!(sim.saved_name("s").as_deref(), Some("Accounts"));
}

// ---- undo and tombstones ----

#[test]
fn undo_refiles_a_member_moved_to_no_section_but_not_one_moved_to_another_section() {
    for (moved_to, want) in [(None, Some("t")), (Some("s"), Some("s"))] {
        let mut sim = sectioned_sim(Some("t"));
        sim.rost(RosterEvent::DeleteSection { id: "t".into() });
        sim.settle(500);
        sim.rost(RosterEvent::MoveToSection {
            connection: "local".into(),
            profile: "default".into(),
            section: moved_to.map(str::to_owned),
        });
        sim.settle(500);
        sim.rost(RosterEvent::UndoSectionDelete { id: "t".into() });
        sim.settle(20_000);
        assert_eq!(sim.servers["local"].meta("default").1.as_deref(), want, "moved to {moved_to:?}");
    }
}

#[test]
fn a_restart_inside_the_undo_window_keeps_the_deleted_section_deleted() {
    let mut sim = sectioned_sim(Some("t"));
    sim.rost(RosterEvent::DeleteSection { id: "t".into() });
    let saved = sim.prefs.last().and_then(|(_, v)| v.clone()).expect("the delete was saved");
    // The app quits before the member clear reached the backend; a new app starts from the
    // saved preference.
    let mut again = Sim::booted(sim.servers["local"].clone());
    let mut values = Map::new();
    values.insert(SECTIONS_PREF.into(), json!(saved));
    again.ev(Event::PrefsLoaded { values });
    again.settle(20_000);
    assert!(!again.effective().contains_key("t"), "the deleted section came back after a restart");
    assert_eq!(again.servers["local"].configures.len(), 0, "no automatic write after the restart");
    // Once its last member leaves it, the tombstone is no longer needed and leaves the preference.
    again.rost(RosterEvent::MoveToSection { connection: "local".into(), profile: "default".into(), section: None });
    again.settle(6_000);
    let saved: Value = serde_json::from_str(again.prefs.last().and_then(|(_, v)| v.as_deref()).unwrap()).unwrap();
    assert_eq!(saved["deleted"], json!([]), "{saved}");
}

#[test]
fn an_undo_after_the_window_closed_restores_nothing_even_while_the_clear_is_still_owed() {
    let mut sim = sectioned_sim(Some("t"));
    sim.rost(RosterEvent::DeleteSection { id: "t".into() });
    // The clear's read stays unanswered past the undo window (the call cap is longer).
    sim.run_until(UNDO_MS + 1);
    assert!(sim.state.roster.pending_deletes.contains_key("t"), "the grave waits for the owed clear");
    let prefs_before = sim.prefs.len();
    sim.rost(RosterEvent::UndoSectionDelete { id: "t".into() });
    assert_eq!(sim.prefs.len(), prefs_before, "a late Undo saved a restored section");
    sim.settle(30_000);
    assert!(!sim.effective().contains_key("t"));
    assert_eq!(sim.servers["local"].meta("default").1, None, "the late Undo refiled the member");
}

#[test]
fn a_section_known_only_from_the_backend_is_saved_when_the_user_first_edits_it() {
    let mut server = Server::with("install", &["default"]);
    server.file("default", json!({"sectionId": "x", "sectionName": "Ops"}));
    let mut sim = Sim::booted(server);
    assert!(sim.state.roster.sections.is_empty() && sim.effective().contains_key("x"), "adopted, not yet local");
    // Moving it (here past the end, so nothing moves) makes it a local record, and that is saved.
    sim.rost(RosterEvent::MoveSection { id: "x".into(), delta: 1 });
    assert_eq!(sim.section_name("x").as_deref(), Some("Ops"));
    assert_eq!(sim.saved_name("x"), sim.section_name("x"), "memory holds a section the preference lacks");
}

#[test]
fn deleting_a_renamed_section_drops_its_pin_from_the_preference() {
    let mut sim = sectioned_sim(None);
    sim.rost(RosterEvent::RenameSection { id: "t".into(), name: "Squad".into() });
    sim.rost(RosterEvent::DeleteSection { id: "t".into() });
    let (_, saved) = sim.prefs.iter().rev().find(|(k, _)| k == SECTIONS_PREF).expect("saved");
    let saved: Value = serde_json::from_str(saved.as_deref().expect("a value")).expect("json");
    assert_eq!(saved["renamed"], json!({}), "a deleted section owes its members no rename: {saved}");
}
