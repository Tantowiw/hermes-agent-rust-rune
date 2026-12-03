//! Which saved connection the app dials when the list first arrives.

use crate::{Command, Connection, Event, State, Text, step};

#[test]
fn the_last_used_connection_opens_unless_it_cannot_be_used_and_only_once() {
    let connections = vec![
        Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
        Connection {
            id: "sealed".into(),
            kind: "remote".into(),
            label: Text::raw("S"),
            unusable: Some(Text::raw("sign in")),
        },
    ];
    let loaded =
        |last: &str| Event::ConnectionsLoaded { connections: connections.clone(), last_used: Some(last.into()) };
    // The roster's model-local clock may ride along; the dial is the contract here.
    let connects = |out: Vec<Command>| -> Vec<Command> {
        out.into_iter().filter(|c| matches!(c, Command::Connect { .. })).collect()
    };
    let mut state = State::default();
    assert_eq!(
        connects(step(&mut state, loaded("vps"))),
        [Command::Connect { epoch: 0, connection_id: Some("vps".into()), remember: false }]
    );
    assert!(step(&mut state, loaded("vps")).is_empty(), "a reload connects nothing");

    let mut state = State::default();
    assert_eq!(
        connects(step(&mut state, loaded("sealed"))),
        [Command::Connect { epoch: 0, connection_id: None, remember: false }]
    );
    // Nothing saved at all: the local gateway, once.
    let mut state = State::default();
    let none = Event::ConnectionsLoaded { connections: vec![], last_used: None };
    assert_eq!(connects(step(&mut state, none.clone())).len(), 1);
    assert!(step(&mut state, none).is_empty());
}
