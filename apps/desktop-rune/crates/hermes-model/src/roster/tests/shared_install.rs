//! Several saved connections that reach one backend (`install_id`): the collapsed row routes
//! where the window routes now, never through a passive duplicate's cached copy.

use super::sim::*;
use super::*;

/// `vps` (primary, ssh) and `box`, `box2` (remote) reach the same machine; `local` is another.
fn shared_sim(extra: bool) -> Sim {
    let mut sim = Sim::default();
    let mut server = Server::with("same-install", &["default"]);
    server.profiles.get_mut("default").unwrap().mail_at = 100.0;
    sim.servers.insert("local".into(), Server::with("install-local", &["default"]));
    let mut ids = vec!["vps", "box"];
    if extra {
        ids.push("box2");
    }
    for id in &ids {
        sim.servers.insert((*id).into(), server.clone());
    }
    let entries: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
    sim.ev(Event::ConnectionRegistryLoaded { registry: json!({"primary": "vps", "connections": entries}) });
    let mut connections = vec![conn("local", "local"), conn("vps", "ssh"), conn("box", "remote")];
    if extra {
        connections.push(conn("box2", "remote"));
    }
    sim.ev(Event::ConnectionsLoaded { connections, last_used: Some("vps".into()) });
    sim.status(Status::Ready);
    sim.settle(6_000);
    sim
}

fn shared_row(sim: &Sim) -> Row {
    merge(&sim.state).into_iter().find(|r| r.connection != "local").expect("the shared bot")
}

fn mail_everywhere(sim: &mut Sim, at: f64) {
    for id in ["vps", "box", "box2"] {
        if sim.servers.contains_key(id) {
            sim.mail(id, "default", at);
        }
    }
}

#[test]
fn the_active_connection_owns_the_row_of_a_backend_a_passive_entry_also_reaches() {
    let mut sim = shared_sim(false);
    sim.visit(Some("box"));
    mail_everywhere(&mut sim, 200.0);
    sim.settle(6_000);
    let row = shared_row(&sim);
    assert_eq!(row.connection, "box", "the passive primary shadowed the active connection");
    assert!(!row.unreachable);
    assert_eq!(row.canonical.as_ref().and_then(|c| c.last_active), Some(200.0));
    assert!(row.unread, "new mail on the connected backend raised no badge");
    sim.rost(RosterEvent::Open { connection: row.connection.clone(), profile: row.profile.clone() });
    assert_eq!(sim.state.roster.open_feedback, None);
    assert_eq!(sim.state.active_session.as_deref(), Some("c-default"));
}

#[test]
fn the_row_follows_the_active_connection_there_and_back() {
    let mut sim = shared_sim(false);
    assert_eq!(shared_row(&sim).connection, "vps");
    sim.visit(Some("box"));
    assert_eq!(shared_row(&sim).connection, "box");
    sim.visit(Some("vps"));
    let row = shared_row(&sim);
    assert_eq!((row.connection.as_str(), row.unreachable), ("vps", false));
    sim.visit(Some("box"));
    mail_everywhere(&mut sim, 300.0);
    sim.settle(6_000);
    let row = shared_row(&sim);
    assert_eq!((row.connection.as_str(), row.unreachable, row.unread), ("box", false, true));
}

#[test]
fn of_three_entries_to_one_backend_the_active_one_wins_over_the_primary() {
    let mut sim = shared_sim(true);
    sim.visit(Some("box2"));
    let rows: Vec<Row> = merge(&sim.state).into_iter().filter(|r| r.connection != "local").collect();
    assert_eq!(rows.len(), 1, "one backend, one row");
    assert_eq!(rows[0].connection, "box2");
    sim.rost(RosterEvent::Hide { connection: "box2".into(), profile: "default".into(), hidden: true });
    sim.settle(2_000);
    assert!(sim.servers["box2"].meta("default").0, "the write went through the active connection");
    assert!(sim.errors.is_empty(), "{:?}", sim.errors);
}

#[test]
fn an_active_connection_that_is_down_for_a_moment_keeps_its_row_as_unreachable() {
    let mut sim = shared_sim(false);
    sim.visit(Some("box"));
    sim.status(Status::Reconnecting { attempt: 1, retry_at: hermes_platform::Millis(0), last_error: "lost".into() });
    let row = shared_row(&sim);
    assert_eq!((row.connection.as_str(), row.unreachable), ("box", true));
    sim.rost(RosterEvent::Open { connection: "box".into(), profile: "default".into() });
    assert_eq!(sim.state.active_session, None, "a down transport opens nothing");
    sim.status(Status::Ready);
    sim.settle(1_000);
    assert_eq!((shared_row(&sim).connection.as_str(), shared_row(&sim).unreachable), ("box", false));
}
