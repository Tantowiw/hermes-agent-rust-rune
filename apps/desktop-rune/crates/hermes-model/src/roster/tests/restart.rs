//! What the section list promises across a restart of the app and across connections that are not
//! in use: a rename stays until the backend confirms it, a deleted section stays deleted while any
//! saved connection may still carry it, and changes made before the first listing reach the bots.

use super::sim::*;
use super::*;

fn two_hosts(local: Server, vps: Server) -> Sim {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), local);
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim
}

fn last_saved(sim: &Sim) -> Option<String> {
    sim.prefs.iter().rev().find(|(k, _)| k == SECTIONS_PREF).and_then(|(_, v)| v.clone())
}

/// A new app process on the same backends, started from the preference the old one saved last.
fn restart(old: &Sim, connections: Vec<crate::Connection>) -> Sim {
    let mut sim = Sim::default();
    sim.servers = old.servers.clone();
    sim.ev(Event::ConnectionsLoaded { connections, last_used: None });
    if let Some(saved) = last_saved(old) {
        let mut values = Map::new();
        values.insert(SECTIONS_PREF.into(), json!(saved));
        sim.ev(Event::PrefsLoaded { values });
    }
    sim.status(Status::Ready);
    sim.settle(12_000);
    sim
}

/// `field` of what the preference holds now: the app's last write, else what it was started from.
fn persisted(sim: &Sim, started_from: Option<&Sim>, field: &str) -> Value {
    let raw = last_saved(sim).or_else(|| started_from.and_then(last_saved)).expect("a preference");
    serde_json::from_str::<Value>(&raw).expect("json")[field].clone()
}

fn load_pref(sim: &mut Sim, pref: Value) {
    let mut values = Map::new();
    values.insert(SECTIONS_PREF.into(), json!(pref.to_string()));
    sim.ev(Event::PrefsLoaded { values });
}

/// The section `s` ("Clients", `scout` in it) loaded from the preference, nothing listed yet.
fn unlisted() -> Sim {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), sectioned_server(None));
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
    load_pref(&mut sim, json!({"version": 1, "sections": [{"id": "s", "name": "Clients"}], "deleted": []}));
    sim
}

fn saved_field(sim: &Sim, field: &str) -> Value {
    persisted(sim, None, field)
}

fn passive_member_host() -> Sim {
    let mut vps = Server::with("install-vps", &["default"]);
    vps.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    let mut sim = two_hosts(Server::with("install", &["default"]), vps);
    sim.visit(Some("vps"));
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    sim.visit(None);
    sim
}

#[test]
fn a_rename_with_only_passive_members_is_reported_and_survives_a_restart() {
    let mut sim = passive_member_host();
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    assert!(sim.errors.iter().any(|e| e.starts_with("vps/default")), "the skipped member is reported");
    sim.settle(12_000);
    let mut again = restart(&sim, vec![conn("local", "local"), conn("vps", "ssh")]);
    again.visit(Some("vps"));
    again.settle(12_000);
    assert_eq!(again.section_name("s").as_deref(), Some("Accounts"), "the first visit reverted the rename");
    assert_eq!(persisted(&again, Some(&sim), "sections"), json!([{"id": "s", "name": "Accounts"}]));
}

#[test]
fn a_rename_whose_write_failed_is_kept_and_sent_again_once_after_a_restart() {
    let mut sim = sectioned_sim(None);
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    let read = sim.take_call(|c| c.method == "profiles.list" && !c.is_poll());
    sim.answer(read);
    let write = sim.take_call(|c| c.method == "profiles.configure");
    sim.deliver(&write, Ok(json!({"ok": false, "applied": {"ui_meta": false}})));
    sim.settle(20_000);
    assert!(!sim.errors.is_empty(), "the refusal was said");
    assert_eq!(sim.servers["local"].meta("scout").2.as_deref(), Some("Clients"), "no retry in the same session");
    assert_eq!(saved_field(&sim, "renamed"), json!({"s": "Clients"}), "owed, with the name the bot still carries");
    let again = restart(&sim, vec![conn("local", "local")]);
    assert_eq!(again.section_name("s").as_deref(), Some("Accounts"), "a poll after the restart reverted it");
    assert_eq!(again.servers["local"].meta("scout").2.as_deref(), Some("Accounts"), "the owed rename went out once");
    assert_eq!(persisted(&again, Some(&sim), "renamed"), json!({}), "and, confirmed, the pin is gone");
}

#[test]
fn an_owed_rename_gives_way_to_a_newer_name_every_member_carries() {
    let mut sim = sectioned_sim(Some("s"));
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    while sim.calls.iter().any(|c| c.method == "profiles.list" && !c.is_poll()) {
        let read = sim.take_call(|c| c.method == "profiles.list" && !c.is_poll());
        sim.deliver(&read, Err(Failure::new("boom")));
    }
    sim.settle(20_000);
    // Another desktop renames the section since, and stamps every member.
    for name in ["default", "scout"] {
        sim.servers.get_mut("local").unwrap().file(name, json!({"sectionId": "s", "sectionName": "Partners"}));
    }
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Partners"));
    assert_eq!(saved_field(&sim, "renamed"), json!({}));
}

#[test]
fn an_undone_delete_made_before_the_first_listing_clears_nothing() {
    let mut sim = unlisted();
    sim.rost(RosterEvent::DeleteSection { id: "s".into() });
    sim.rost(RosterEvent::UndoSectionDelete { id: "s".into() });
    sim.status(Status::Ready);
    sim.settle(UNDO_MS + 30_000);
    assert_eq!(sim.servers["local"].meta("scout").1.as_deref(), Some("s"), "the restored section was emptied");
    assert!(sim.servers["local"].configures.is_empty());
}

#[test]
fn a_rename_made_before_any_listing_reaches_each_connection_when_it_lists_and_survives_a_restart() {
    let mut local = Server::with("install", &["default"]);
    local.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    let mut vps = Server::with("install-vps", &["default"]);
    vps.file("default", json!({"sectionId": "s", "sectionName": "Clients"}));
    let mut sim = two_hosts(local, vps);
    load_pref(&mut sim, json!({"version": 1, "sections": [{"id": "s", "name": "Clients"}], "deleted": []}));
    sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    // Quit before anything listed, then start again and visit both.
    let mut again = restart(&sim, vec![conn("local", "local"), conn("vps", "ssh")]);
    again.visit(Some("vps"));
    again.settle(6_000);
    for host in ["local", "vps"] {
        assert_eq!(again.servers[host].meta("default").2.as_deref(), Some("Accounts"), "{host}");
    }
    assert_eq!(again.section_name("s").as_deref(), Some("Accounts"));
}

#[test]
fn a_pin_of_a_section_the_list_no_longer_has_is_dropped_at_load() {
    let mut sim = Sim::booted(Server::with("install", &["default"]));
    load_pref(
        &mut sim,
        json!({"version": 1, "sections": [{"id": "a", "name": "A"}], "deleted": [],
        "renamed": {"a": "Old", "ghost": "Gone"}}),
    );
    sim.rost(RosterEvent::CreateSection { id: "b".into(), name: "B".into() });
    assert_eq!(saved_field(&sim, "renamed"), json!({"a": "Old"}), "`ghost` is unknown");
    sim.settle(6_000);
    assert_eq!(saved_field(&sim, "renamed"), json!({}), "`a` has no carrier left to confirm it");
}

#[test]
fn only_the_backend_confirms_a_rename_not_the_roster_own_pending_edits() {
    let mut ends = Vec::new();
    for poll_in_between in [false, true] {
        let mut sim = sectioned_sim(Some("s"));
        sim.rost(RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
        if poll_in_between {
            sim.run_until(POLL_MS);
            let poll = sim.take_call(Call::is_poll);
            sim.answer(poll);
        }
        while sim.calls.iter().any(|c| c.method == "profiles.list" && !c.is_poll()) {
            let read = sim.take_call(|c| c.method == "profiles.list" && !c.is_poll());
            sim.deliver(&read, Err(Failure::new("boom")));
        }
        sim.settle(20_000);
        ends.push(sim.section_name("s"));
    }
    assert_eq!(ends, [Some("Accounts".to_owned()), Some("Accounts".to_owned())]);
}

#[test]
fn a_rename_and_a_delete_made_before_the_first_listing_reach_the_bots() {
    for delete in [false, true] {
        let mut sim = Sim::default();
        sim.servers.insert("local".into(), sectioned_server(None));
        sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
        let pref = json!({"version": 1, "sections": [{"id": "s", "name": "Clients"}], "deleted": []});
        let mut values = Map::new();
        values.insert(SECTIONS_PREF.into(), json!(pref.to_string()));
        sim.ev(Event::PrefsLoaded { values });
        let event = if delete {
            RosterEvent::DeleteSection { id: "s".into() }
        } else {
            RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() }
        };
        sim.rost(event);
        sim.status(Status::Ready);
        sim.settle(UNDO_MS + 30_000);
        let scout = sim.servers["local"].meta("scout");
        if delete {
            assert_eq!(scout.1, None, "the delete cleared the member once it was listed");
        } else {
            assert_eq!(scout.2.as_deref(), Some("Accounts"), "the rename reached the member once it was listed");
            assert_eq!(saved_field(&sim, "renamed"), json!({}), "and the confirmed pin is gone");
        }
    }
}

#[test]
fn a_deleted_section_with_a_passive_carrier_stays_deleted_across_a_restart_and_a_dial_edit() {
    let mut sim = passive_member_host();
    sim.rost(RosterEvent::DeleteSection { id: "s".into() });
    sim.settle(UNDO_MS + 30_000);
    assert_eq!(saved_field(&sim, "deleted"), json!(["s"]));
    let mut again = restart(&sim, vec![conn("local", "local"), conn("vps", "ssh")]);
    assert_eq!(persisted(&again, Some(&sim), "deleted"), json!(["s"]), "an unread connection may still carry it");
    again.visit(Some("vps"));
    again.settle(12_000);
    assert!(!again.effective().contains_key("s"), "the deleted section came back after a restart");

    // The same host's passive cache dropped by a dial edit, no restart.
    sim.ev(Event::ConnectionDialChanged { id: "vps".into() });
    sim.settle(12_000);
    sim.visit(Some("vps"));
    sim.settle(12_000);
    assert!(!sim.effective().contains_key("s"), "the deleted section came back after a dial edit");
}

#[test]
fn an_open_grave_keeps_its_tombstone_and_undo_removes_it_from_the_preference() {
    let mut sim = sectioned_sim(Some("t"));
    sim.rost(RosterEvent::DeleteSection { id: "t".into() });
    // The clear lands and a poll shows no carrier while the undo window is still open.
    sim.settle(POLL_MS + 100);
    assert_eq!(sim.servers["local"].meta("default").1, None);
    assert_eq!(saved_field(&sim, "deleted"), json!(["t"]), "the grave holds the tombstone");
    sim.rost(RosterEvent::UndoSectionDelete { id: "t".into() });
    assert_eq!(saved_field(&sim, "deleted"), json!([]), "Undo takes the tombstone out of the preference");
    sim.settle(20_000);
    assert_eq!(sim.servers["local"].meta("default").1.as_deref(), Some("t"));
}

#[test]
fn a_member_with_an_id_and_no_name_makes_no_section_and_a_blank_name_is_no_vote() {
    let mut server = Server::with("install", &["default", "scout", "ops"]);
    server.file("default", json!({"sectionId": "legacy"}));
    server.file("scout", json!({"sectionId": "s", "sectionName": "Clients"}));
    server.file("ops", json!({"sectionId": "s", "sectionName": "   "}));
    let mut sim = Sim::booted(server);
    assert_eq!(sim.effective().keys().collect::<Vec<_>>(), ["s"], "no section is invented for `legacy`");
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Old".into() });
    sim.servers.get_mut("local").unwrap().file("scout", json!({"sectionId": "s", "sectionName": "Clients"}));
    sim.settle(6_000);
    assert_eq!(sim.section_name("s").as_deref(), Some("Clients"), "the blank name does not block agreement");
}

#[test]
fn undo_through_another_entry_of_the_same_backend_refiles_the_members_there() {
    let mut sim = Sim::default();
    let mut server = Server::with("same-install", &["default"]);
    server.file("default", json!({"sectionId": "t", "sectionName": "Team"}));
    sim.servers.insert("vps".into(), server.clone());
    sim.servers.insert("box".into(), server);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("vps", "ssh"), conn("box", "remote")], last_used: None });
    sim.visit(Some("vps"));
    sim.rost(RosterEvent::CreateSection { id: "t".into(), name: "Team".into() });
    sim.rost(RosterEvent::DeleteSection { id: "t".into() });
    sim.settle(1_000);
    assert_eq!(sim.servers["vps"].meta("default").1, None);
    // Both entries reach one machine: what vps wrote, box reads.
    let written = sim.servers["vps"].clone();
    sim.servers.insert("box".into(), written);
    sim.visit(Some("box"));
    sim.rost(RosterEvent::UndoSectionDelete { id: "t".into() });
    sim.settle(6_000);
    assert!(sim.effective().contains_key("t"));
    assert_eq!(sim.servers["box"].meta("default").1.as_deref(), Some("t"), "the member is refiled through box");
}
