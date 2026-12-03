//! A startup read of the preferences that failed says nothing about what is stored. Section edits
//! made meanwhile are held in memory and written once a read succeeds, merged with what it found;
//! they never replace a stored list that was not seen.

use super::sim::*;
use super::*;

fn stored(sections: Value) -> Map<String, Value> {
    let pref = json!({"version": 1, "sections": sections, "deleted": []});
    let mut values = Map::new();
    values.insert(SECTIONS_PREF.into(), json!(pref.to_string()));
    values
}

fn writes(sim: &Sim) -> Vec<Option<String>> {
    sim.prefs.iter().filter(|(k, _)| k == SECTIONS_PREF).map(|(_, v)| v.clone()).collect()
}

fn names(raw: &str) -> Vec<String> {
    let value: Value = serde_json::from_str(raw).expect("json");
    value["sections"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_owned()).collect()
}

fn unreadable() -> Sim {
    let mut sim = Sim::default();
    sim.servers.insert("local".into(), Server::with("one", &["default"]));
    sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
    sim.ev(Event::PrefsUnreadable);
    sim
}

#[test]
fn an_edit_made_while_the_read_failed_is_not_written() {
    let mut sim = unreadable();
    sim.rost(RosterEvent::CreateSection { id: "n".into(), name: "New".into() });
    assert!(writes(&sim).is_empty(), "nothing may replace a stored list that was never read: {:?}", writes(&sim));
    assert!(sim.state.roster.pref_error.is_some(), "the user is told the sections are not being saved");
}

#[test]
fn the_held_edit_is_written_with_the_stored_list_once_a_read_succeeds() {
    let mut sim = unreadable();
    sim.rost(RosterEvent::CreateSection { id: "n".into(), name: "New".into() });
    assert!(writes(&sim).is_empty(), "the write that would replace the stored list must not go out first");
    sim.ev(Event::PrefsLoaded { values: stored(json!([{"id": "s", "name": "Clients"}])) });
    assert_eq!(writes(&sim).len(), 1, "written once, after the read");
    let last = writes(&sim).pop().flatten().expect("the merged list is written");
    assert_eq!(names(&last), ["Clients", "New"]);
    assert!(sim.state.roster.pref_error.is_none(), "the warning goes with the hold");
}

#[test]
fn a_late_read_that_finds_nothing_writes_the_held_edit_alone() {
    let mut sim = unreadable();
    sim.rost(RosterEvent::CreateSection { id: "n".into(), name: "New".into() });
    assert!(writes(&sim).is_empty());
    sim.ev(Event::PrefsLoaded { values: Map::new() });
    assert_eq!(writes(&sim).len(), 1, "written once, after the read");
    let last = writes(&sim).pop().flatten().expect("the held edit is written");
    assert_eq!(names(&last), ["New"]);
}

#[test]
fn a_late_read_with_nothing_held_writes_nothing() {
    let mut sim = unreadable();
    sim.ev(Event::PrefsLoaded { values: stored(json!([{"id": "s", "name": "Clients"}])) });
    assert!(writes(&sim).is_empty());
    assert!(sim.effective().contains_key("s"), "the stored section is shown");
}

#[test]
fn edits_after_the_read_recovered_are_written_at_once() {
    let mut sim = unreadable();
    sim.ev(Event::PrefsLoaded { values: stored(json!([{"id": "s", "name": "Clients"}])) });
    sim.rost(RosterEvent::CreateSection { id: "n".into(), name: "New".into() });
    let last = writes(&sim).pop().flatten().expect("written");
    assert_eq!(names(&last), ["Clients", "New"]);
}
