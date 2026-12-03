//! The shape-only debug output: what it must never print, and that every event still says what it is.

use crate::{Command, Event};

#[test]
fn a_saved_preference_prints_its_key_and_serial_never_its_value() {
    let command =
        Command::SavePref { key: "hermes.desktop.rune.x".into(), value: Some("the user's sections".into()), serial: 4 };
    let printed = format!("{command:?}");
    assert!(printed.contains("hermes.desktop.rune.x") && printed.contains('4'), "{printed}");
    assert!(!printed.contains("the user's sections"), "{printed}");
}

#[test]
fn events_and_commands_without_fields_print_their_own_names() {
    let events = [
        (Event::CheckUpdate, "CheckUpdate"),
        (Event::OpenDownload, "OpenDownload"),
        (Event::DismissUpdate, "DismissUpdate"),
        (Event::OpenSettings, "OpenSettings"),
        (Event::DismissSettings, "DismissSettings"),
        (Event::Reconnect, "Reconnect"),
        (Event::LoadMoreSessions, "LoadMoreSessions"),
        (Event::RefreshSessions, "RefreshSessions"),
        (Event::CloseConnectionEditor, "CloseConnectionEditor"),
        (Event::ConnectionHeaderAdd, "ConnectionHeaderAdd"),
        (Event::CancelRemoveConnection, "CancelRemoveConnection"),
    ];
    for (event, name) in events {
        assert_eq!(format!("{event:?}"), name);
    }
    assert_eq!(format!("{:?}", Command::Reconnect), "Reconnect");
    assert_eq!(format!("{:?}", Command::CheckUpdate), "CheckUpdate");
}
