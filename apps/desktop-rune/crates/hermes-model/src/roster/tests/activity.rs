//! Unread marks against a backend that changes under the roster, and sources that leave.

use super::sim::*;
use super::*;

fn history_server() -> Server {
    let mut server = Server::with("install", &["default", "scout"]);
    server.profiles.get_mut("default").unwrap().mail_at = 100.0;
    server.profiles.get_mut("scout").unwrap().mail_at = 90.0;
    server
}

#[test]
fn a_row_missing_from_one_poll_returns_without_a_badge_and_with_its_mail() {
    let mut sim = Sim::booted(history_server());
    let scout = sim.servers.get_mut("local").unwrap().profiles.remove("scout").unwrap();
    sim.settle(6_000);
    sim.servers.get_mut("local").unwrap().profiles.insert("scout".into(), scout);
    sim.settle(6_000);
    assert!(!sim.unread("local", "scout"), "old history became unread mail");
    sim.mail("local", "scout", 150.0);
    sim.settle(6_000);
    assert!(sim.unread("local", "scout"), "real mail after the return raised no badge");
}

#[test]
fn a_profile_that_appears_later_badges_only_mail_newer_than_what_the_source_showed() {
    let mut sim = Sim::booted(history_server());
    let server = sim.servers.get_mut("local").unwrap();
    server.profiles.insert("imported".into(), Profile { mail_at: 50.0, ..Profile::default() });
    sim.settle(6_000);
    assert!(!sim.unread("local", "imported"), "a profile imported with old history is not mail");
    let server = sim.servers.get_mut("local").unwrap();
    server.profiles.insert("fresh".into(), Profile { mail_at: 120.0, ..Profile::default() });
    sim.settle(6_000);
    assert!(sim.unread("local", "fresh"), "a new bot's first message after the last poll is mail");
}

#[test]
fn a_redialled_active_endpoint_seeds_again_instead_of_badging_its_history() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), Server::with("install", &["default"]));
    sim.servers.insert("vps".into(), history_server());
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(Some("vps"));
    // Another machine behind the same id, with newer history; the dial fields of the ACTIVE
    // connection were edited, so it is dialled again.
    let mut other = Server::with("install-other", &["default", "scout"]);
    other.profiles.get_mut("default").unwrap().mail_at = 5_000.0;
    other.profiles.get_mut("scout").unwrap().mail_at = 5_000.0;
    sim.servers.insert("vps".into(), other);
    sim.ev(Event::ConnectionDialChanged { id: "vps".into() });
    sim.status(Status::Ready);
    sim.settle(6_000);
    assert!(!sim.unread("vps", "default") && !sim.unread("vps", "scout"), "the new endpoint's history was badged");
    sim.mail("vps", "scout", 6_000.0);
    sim.settle(6_000);
    assert!(sim.unread("vps", "scout"));
}

#[test]
fn leaving_a_connection_already_removed_from_the_registry_drops_its_source_at_once() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), history_server());
    let mut vps = history_server();
    vps.install = "install-vps".into();
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(Some("vps"));
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
    sim.settle(6_000);
    assert_eq!(merge(&sim.state).iter().filter(|r| r.connection == "vps").count(), 2, "still connected");
    sim.visit(None);
    assert!(!sim.state.roster.sources.contains_key("vps"), "the removed connection's source lingered");
    assert!(merge(&sim.state).iter().all(|r| r.connection != "vps"));
}

#[test]
fn mail_on_a_row_older_than_the_sources_newest_is_still_mail() {
    let mut sim = Sim::booted(history_server());
    // `scout` (90) gets a message at 95, still older than `default` (100).
    sim.mail("local", "scout", 95.0);
    sim.settle(6_000);
    assert!(sim.unread("local", "scout"), "a known row is judged by its own watermark, not the source's");
    assert!(!sim.unread("local", "default"));
}

#[test]
fn the_open_chat_of_the_launch_profile_is_not_badged() {
    let mut sim = Sim::booted(history_server());
    sim.rost(RosterEvent::Open { connection: "local".into(), profile: "default".into() });
    assert_eq!(sim.state.active_session.as_deref(), Some("c-default"));
    assert_eq!(sim.state.profile, None, "the launch profile is in view without a switch");
    sim.mail("local", "default", 200.0);
    sim.settle(6_000);
    assert!(!sim.unread("local", "default"), "the chat on screen raised a badge");
}

#[test]
fn the_open_chat_of_a_launch_profile_other_than_default_is_not_badged_and_default_still_is() {
    let mut server = Server::with("install", &["default", "scout"]);
    server.profiles.get_mut("scout").unwrap().mail_at = 100.0;
    server.profiles.get_mut("default").unwrap().mail_at = 90.0;
    let mut sim = Sim::booted(server);
    sim.state.profiles.launch = Some("scout".into());
    sim.rost(RosterEvent::Open { connection: "local".into(), profile: "scout".into() });
    assert_eq!(sim.state.active_session.as_deref(), Some("c-scout"));
    assert_eq!(sim.state.profile, None, "the launch profile is already in view: no switch");
    sim.mail("local", "scout", 200.0);
    sim.mail("local", "default", 201.0);
    sim.settle(6_000);
    assert!(!sim.unread("local", "scout"), "the chat on screen raised a badge");
    assert!(sim.unread("local", "default"), "the other bot's mail is a badge");
}

#[test]
fn the_focused_chat_is_known_by_its_canonical_id_too() {
    // The window holds the chat by its canonical id; the listing resolves it to another session.
    let listing = |at: f64| {
        json!({"install_id": "install", "profiles": [{"name": "default", "path": "/p/default",
            "canonical_session": {"id": "canon", "resolved_id": "resolved", "last_active": at}}]})
    };
    let mut sim = Sim::booted(Server::with("install", &["default"]));
    sim.state.active_session = Some("canon".into());
    for at in [100.0, 200.0] {
        sim.run_until(sim.now + POLL_MS);
        let poll = sim.take_call(Call::is_poll);
        sim.deliver(&poll, Ok(listing(at)));
    }
    assert!(!sim.unread("local", "default"), "the chat on screen raised a badge");
}

#[test]
fn a_new_profile_is_judged_against_the_newest_row_not_the_last_listed() {
    // `default` (100) is the newest, `scout` (90) is listed last.
    let mut sim = Sim::booted(history_server());
    sim.servers
        .get_mut("local")
        .unwrap()
        .profiles
        .insert("imported".into(), Profile { mail_at: 95.0, ..Profile::default() });
    sim.settle(6_000);
    assert!(!sim.unread("local", "imported"), "older than the newest row the source showed");
}

#[test]
fn another_connections_cached_rows_do_not_move_this_ones_watermark() {
    let mut vps = history_server();
    vps.install = "install-vps".into();
    vps.profiles.get_mut("default").unwrap().mail_at = 500.0;
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), history_server());
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(None);
    sim.visit(Some("vps"));
    sim.visit(None);
    sim.servers
        .get_mut("local")
        .unwrap()
        .profiles
        .insert("fresh".into(), Profile { mail_at: 300.0, ..Profile::default() });
    sim.settle(6_000);
    assert!(sim.unread("local", "fresh"), "the VPS's newer history hid this device's new mail");
}

#[test]
fn a_connection_removed_and_added_again_seeds_again() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), Server::with("install", &["default"]));
    sim.servers.insert("vps".into(), history_server());
    let both = vec![conn("local", "local"), conn("vps", "ssh")];
    sim.ev(Event::ConnectionsLoaded { connections: both.clone(), last_used: None });
    sim.visit(Some("vps"));
    sim.visit(None);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
    // Back, now another machine with newer history than anything seen before.
    let mut other = Server::with("install-other", &["default", "scout"]);
    other.profiles.get_mut("scout").unwrap().mail_at = 5_000.0;
    sim.servers.insert("vps".into(), other);
    sim.ev(Event::ConnectionsLoaded { connections: both, last_used: None });
    sim.visit(Some("vps"));
    sim.settle(6_000);
    assert!(!sim.unread("vps", "scout"), "the re-added connection's history was badged");
}

#[test]
fn the_note_about_a_passive_bot_does_not_come_back_after_a_switch() {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), history_server());
    let mut vps = history_server();
    vps.install = "install-vps".into();
    sim.servers.insert("vps".into(), vps);
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local"), conn("vps", "ssh")], last_used: None });
    sim.visit(Some("vps"));
    sim.visit(None);
    sim.rost(RosterEvent::Open { connection: "vps".into(), profile: "scout".into() });
    assert!(sim.state.roster.open_feedback.is_some(), "the note");
    sim.visit(Some("vps"));
    sim.visit(None);
    assert_eq!(sim.state.roster.open_feedback, None, "the note came back by itself");
}
