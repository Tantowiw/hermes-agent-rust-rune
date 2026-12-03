#![allow(clippy::field_reassign_with_default)]

//! Behavioral tests of the roster merge, active-transport calls, writes, sections and activity.

use super::*;
use crate::{Event, PageEvent, State, step};
use hermes_gateway::{GatewayEvent, Status};
use serde_json::json;

mod activity;
mod enumeration;
mod prefs_unread;
mod restart;
mod scenarios;
mod section_names;
mod shared_install;
mod sim;

type WireRow = hermes_wire::types::CanonicalProfileRow;

fn meta(id: &str, kind: &str, label: &str) -> ConnMeta {
    ConnMeta { id: id.into(), kind: kind.into(), label: label.into(), primary: false, active: false }
}

fn row(name: &str, ui_meta: Option<Value>) -> WireRow {
    serde_json::from_value(json!({
        "name": name,
        "path": format!("/home/u/.hermes/profiles/{name}"),
        "is_default": name == "default",
        "ui_meta": ui_meta,
        "ui_meta_revisions": {"hermes-bots": 1},
    }))
    .expect("a row")
}

fn source(rows: Vec<WireRow>, install: Option<&str>) -> Source {
    Source {
        rows,
        install_id: install.map(str::to_owned),
        ever_ready: true,
        up: true,
        availability: Availability::Ready,
        ..Source::default()
    }
}

fn roster_with(sources: Vec<(&str, Source)>) -> Roster {
    let mut roster = Roster::default();
    for (id, src) in sources {
        roster.sources.insert(id.into(), src);
    }
    roster
}

fn ready_state(rows: Vec<WireRow>) -> State {
    let mut state = State::default();
    state.roster.sources.insert("local".into(), source(rows, Some("install")));
    state
}

fn roster_call(commands: &[Command]) -> (String, u64, &'static str, Value) {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: Tag::Roster { connection, serial, .. }, method, params } => {
                Some((connection.clone(), *serial, *method, params.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no roster call in {commands:?}"))
}

fn roster_calls(commands: &[Command], method: &str) -> Vec<(String, u64, Value)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { tag: Tag::Roster { connection, serial, .. }, method: m, params } if *m == method => {
                Some((connection.clone(), *serial, params.clone()))
            }
            _ => None,
        })
        .collect()
}

fn answer(state: &mut State, serial: u64, result: Value) -> Vec<Command> {
    answer_from(state, "local", serial, Ok(result))
}

fn answer_from(state: &mut State, connection: &str, serial: u64, result: Result<Value, Failure>) -> Vec<Command> {
    let tag = Tag::Roster { epoch: state.epoch(), connection: connection.into(), serial };
    step(state, Event::Answered { tag, result })
}

fn list_answer(meta: Value, revision: i64) -> Value {
    json!({
        "install_id": "install",
        "profiles": [{
            "name": "default",
            "path": "/p/default",
            "ui_meta": {"hermes-bots": meta},
            "ui_meta_revisions": {"hermes-bots": revision},
        }]
    })
}

/// `profiles.configure` as `tui_gateway/methods_profiles.py` answers it.
fn applied(ok: bool) -> Value {
    json!({"ok": ok, "applied": {"ui_meta": ok}})
}

fn conflict() -> Value {
    json!({"ok": false, "applied": {"ui_meta": false,
        "ui_meta_conflicts": {"hermes-bots": {"expected": 1, "actual": 2}},
        "ui_meta_revisions": {"hermes-bots": 2}}})
}

// ---- merge / Electron parity ----

#[test]
fn one_row_per_connection_and_profile() {
    let roster = roster_with(vec![
        ("local", source(vec![row("default", None), row("scout", None)], Some("i1"))),
        ("vps", source(vec![row("default", None)], Some("i2"))),
    ]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device"), meta("vps", "ssh", "VPS")]);
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|r| r.connection == "local" && r.profile == "scout"));
    assert!(rows.iter().any(|r| r.connection == "vps" && r.profile == "default"));
}

#[test]
fn collapsed_rows_keep_the_position_of_their_backend() {
    let roster = roster_with(vec![
        ("b", source(vec![row("default", None)], Some("same"))),
        ("a", source(vec![row("default", None)], Some("same"))),
        ("c", source(vec![row("default", None)], Some("same"))),
        ("d", source(vec![row("scout", None)], Some("other"))),
    ]);
    let rows = merge_with(
        &roster,
        &[meta("b", "remote", "B"), meta("a", "local", "A"), meta("c", "ssh", "C"), meta("d", "local", "D")],
    );
    assert_eq!(rows.iter().map(|r| r.profile.as_str()).collect::<Vec<_>>(), ["default", "scout"]);
    assert_eq!(rows[0].connection, "a", "the primary/kind winner is the local alias");
}

#[test]
fn equal_rank_collapse_keeps_the_first_row() {
    let roster = roster_with(vec![
        ("b", source(vec![row("default", None)], Some("same"))),
        ("c", source(vec![row("default", None)], Some("same"))),
    ]);
    let rows = merge_with(&roster, &[meta("b", "ssh", "B"), meta("c", "ssh", "C")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].connection, "b");
}

#[test]
fn handles_are_counted_after_the_collapse() {
    let roster = roster_with(vec![
        ("a", source(vec![row("scout", None)], Some("same"))),
        ("b", source(vec![row("scout", None)], Some("same"))),
    ]);
    let rows = merge_with(&roster, &[meta("a", "local", "A"), meta("b", "ssh", "B")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].handle, "scout", "collapsed copies are not duplicate handles");
}

#[test]
fn trimming_dedupes_names_before_grouping() {
    let mut spaced = row(" scout ", None);
    spaced.display_name = Some("Scout".into());
    let roster = roster_with(vec![("local", source(vec![row("scout", None), spaced], Some("i")))]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    assert_eq!(rows.len(), 1);
}

#[test]
fn slug_matches_electron_for_non_ascii_labels_and_truncation() {
    assert_eq!(label_slug("Büro VPS"), "b-ro-vps");
    assert_eq!(label_slug("日本"), "");
    assert_eq!(slug_or_default("日本"), "connection");
    let long = format!("{}-bbbb", "a".repeat(47));
    assert!(label_slug(&long).ends_with('-'), "the cut may retain the pre-cut trailing dash");
}

#[test]
fn a_never_reached_ssh_with_a_real_error_seeds_nothing() {
    let failed = Source { error: Some(Text::raw("permission denied (publickey)")), ..Source::default() };
    let roster = roster_with(vec![("vps", failed)]);
    assert!(merge_with(&roster, &[meta("vps", "ssh", "VPS")]).is_empty());
    let idle = roster_with(vec![("vps", Source::default())]);
    let rows = merge_with(&idle, &[meta("vps", "ssh", "VPS")]);
    assert_eq!(rows.len(), 1, "connect-on-demand still seeds the bare default");
}

// ---- transport on the active connection ----

#[test]
fn ready_polls_once_on_the_active_socket_with_the_epoch_tag() {
    let mut state = State::default();
    step(
        &mut state,
        Event::ConnectionsLoaded {
            connections: vec![crate::Connection {
                id: "local".into(),
                kind: "local".into(),
                label: Text::raw("This device"),
                unusable: None,
            }],
            last_used: None,
        },
    );
    let epoch = state.epoch();
    let out = step(&mut state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
    let calls = roster_calls(&out, "profiles.list");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1 > 0);
    assert!(out.iter().any(|c| matches!(c, Command::After { epoch: 0, id, .. } if id & TIMER != 0)));
}

#[test]
fn loading_the_connections_arms_the_roster_clock_and_never_calls_or_dials_for_it() {
    let mut state = State::default();
    let vps = crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None };
    let out = step(&mut state, Event::ConnectionsLoaded { connections: vec![vps], last_used: Some("vps".into()) });
    assert!(out.iter().any(|c| matches!(c, Command::After { epoch: 0, millis: POLL_MS, .. })), "{out:?}");
    assert!(out.iter().all(|c| !matches!(c, Command::Call { tag: Tag::Roster { .. }, .. })), "{out:?}");
    assert_eq!(out.iter().filter(|c| matches!(c, Command::Connect { .. })).count(), 1, "one dial: the user's pick");

    let mut state = State::default();
    step(&mut state, Event::ConnectionsLoaded { connections: vec![], last_used: None });
    assert!(state.roster.sources.contains_key("local"), "an empty registry still means this device");
}

#[test]
fn elapsed_poll_clock_reaches_the_roster() {
    let mut state = State::default();
    let first = step(&mut state, Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    let timer = first
        .iter()
        .find_map(|c| match c {
            Command::After { id, .. } if id & TIMER != 0 => Some(*id),
            _ => None,
        })
        .expect("the roster clock");
    state.roster.sources.insert("local".into(), source(vec![], Some("i")));
    let out = elapsed_page(&mut state, timer);
    assert_eq!(roster_calls(&out, "profiles.list").len(), 1);
}

#[test]
fn a_transport_down_status_polls_nothing_and_ready_recovers() {
    let mut state = State::default();
    state.roster.sources.insert("local".into(), source(vec![row("default", None)], Some("i")));
    let out = step(
        &mut state,
        Event::Gateway {
            epoch: 0,
            event: GatewayEvent::Status(Status::Reconnecting {
                attempt: 1,
                last_error: "x".into(),
                retry_at: hermes_platform::Millis(0),
            }),
        },
    );
    assert!(roster_calls(&out, "profiles.list").is_empty());
    assert_eq!(state.roster.sources["local"].availability, Availability::Down);
    assert!(!state.roster.sources["local"].up);
    let out = step(&mut state, Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Ready) });
    assert_eq!(roster_calls(&out, "profiles.list").len(), 1);
}

#[test]
fn a_poll_answer_late_across_reconnecting_never_marks_the_transport_up() {
    let mut state = ready_state(vec![row("default", None)]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let mut down = Vec::new();
    transport_status(
        &mut state,
        &Status::Reconnecting { attempt: 1, retry_at: hermes_platform::Millis(1000), last_error: "lost".into() },
        &mut down,
    );
    let late = answer(&mut state, serial, json!({"profiles": []}));
    assert!(!state.roster.sources["local"].up);
    assert_eq!(state.roster.sources["local"].availability, Availability::Down);
    assert!(roster_calls(&late, "profiles.list").is_empty(), "the stale answer starts no replacement poll");

    let mut ready = Vec::new();
    transport_status(&mut state, &Status::Ready, &mut ready);
    assert_eq!(roster_calls(&ready, "profiles.list").len(), 1, "Ready reads the new authoritative roster");
}

#[test]
fn leaving_ready_settles_an_in_flight_write_and_a_late_answer_cannot_revive_it() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    assert!(state.roster.writes.contains_key(&("local".into(), "default".into())));
    let epoch = state.epoch();
    step(
        &mut state,
        Event::Gateway {
            epoch,
            event: GatewayEvent::Status(Status::Reconnecting {
                attempt: 1,
                last_error: "lost".into(),
                retry_at: hermes_platform::Millis(1000),
            }),
        },
    );
    assert!(state.roster.writes.is_empty(), "the old transport's write settled as failed");
    assert!(state.roster.write_error.is_some());
    assert!(!state.roster.pending.contains_key(&serial));
    let out = answer_from(&mut state, "local", serial, Ok(list_answer(json!({}), 1)));
    assert!(out.is_empty() || !out.iter().any(|c| matches!(c, Command::Call { tag: Tag::Roster { .. }, .. })));
    assert!(state.roster.writes.is_empty(), "the late answer did not recreate the write");
}

#[test]
fn rpc_failure_gets_one_bounded_retry_while_the_socket_stays_ready() {
    let mut state = State::default();
    state.roster.sources.insert("local".into(), source(vec![], Some("i")));
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let out = answer_from(&mut state, "local", serial, Err(Failure::said(hermes_text::msg!("roster.timeout"), "x")));
    assert!(roster_calls(&out, "profiles.list").is_empty(), "the retry is delayed");
    let retry_timer = out
        .iter()
        .find_map(|c| match c {
            Command::After { id, millis, .. } if id & TIMER != 0 => Some((*id, *millis)),
            _ => None,
        })
        .expect("retry clock");
    assert_eq!(retry_timer.1, 5_000);
    let commands = elapsed_page(&mut state, retry_timer.0);
    assert_eq!(roster_calls(&commands, "profiles.list").len(), 1);
}

#[test]
fn sign_in_required_has_no_roster_retry() {
    let mut state = State::default();
    let out = step(
        &mut state,
        Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::SignInRequired { reason: "sign in".into() }) },
    );
    assert!(roster_calls(&out, "profiles.list").is_empty());
}

// ---- write compare-and-swap ----

fn begin_hide(state: &mut State) -> (u64, Vec<Command>) {
    let out = step(
        state,
        Event::Roster(RosterEvent::Hide { connection: "local".into(), profile: "default".into(), hidden: true }),
    );
    let (_, serial, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list");
    (serial, out)
}

#[test]
fn a_write_reads_configures_and_echoes_the_logical_row() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, serial, list_answer(json!({"x": 1}), 4));
    let (_, write_serial, method, params) = roster_call(&out);
    assert_eq!(method, "profiles.configure");
    assert_eq!(params["name"], "default");
    assert_eq!(params["ui_meta"]["hermes-bots"]["hidden"], true);
    assert_eq!(params["ui_meta"]["hermes-bots"]["x"], 1);
    assert_eq!(params["ui_meta_expected_revisions"]["hermes-bots"], 4);
    let out = answer(&mut state, write_serial, applied(true));
    assert!(!state.roster.writes.contains_key(&("local".into(), "default".into())));
    let meta = BotMeta::of(state.roster.sources["local"].rows[0].ui_meta.as_ref());
    assert!(meta.hidden);
    assert_eq!(roster_calls(&out, "profiles.list").len(), 1, "a fresh poll follows the ack");
}

#[test]
fn intents_merge_during_the_read_into_exactly_one_configure() {
    let mut state = ready_state(vec![row("default", None)]);
    step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "sec".into(), name: "Sec".into() }));
    let (serial, first) = begin_hide(&mut state);
    step(
        &mut state,
        Event::Roster(RosterEvent::MoveToSection {
            connection: "local".into(),
            profile: "default".into(),
            section: Some("sec".into()),
        }),
    );
    assert_eq!(roster_calls(&first, "profiles.list").len(), 1);
    assert_eq!(state.roster.writes.values().count(), 1);
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].2["ui_meta"]["hermes-bots"]["hidden"], true);
    assert_eq!(configs[0].2["ui_meta"]["hermes-bots"]["sectionId"], "sec");
}

#[test]
fn writes_serialize_while_configure_is_outstanding() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    let (_, write_serial, _, _) = roster_call(&out);
    step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "local".into(), profile: "default".into(), hidden: false }),
    );
    let out = answer(&mut state, write_serial, applied(true));
    assert!(roster_calls(&out, "profiles.configure").is_empty(), "the queued delta starts with a fresh read");
    let (_, serial, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list");
    let out = answer(&mut state, serial, list_answer(json!({"hidden": true}), 2));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].2["ui_meta"]["hermes-bots"]["hidden"], false);
}

#[test]
fn conflicts_retry_three_times_and_a_non_conflict_refusal_does_not() {
    let mut state = ready_state(vec![row("default", None)]);
    let (mut serial, _) = begin_hide(&mut state);
    for attempt in 1..=CAS_ATTEMPTS {
        let out = answer(&mut state, serial, list_answer(json!({}), attempt as i64));
        let (_, write_serial, method, _) = roster_call(&out);
        assert_eq!(method, "profiles.configure");
        let out = answer(&mut state, write_serial, conflict());
        if attempt == CAS_ATTEMPTS {
            assert!(roster_calls(&out, "profiles.list").is_empty(), "no fourth CAS retry");
            assert!(state.roster.write_error.is_some());
        } else {
            let (_, next, method, _) = roster_call(&out);
            assert_eq!(method, "profiles.list");
            serial = next;
        }
    }

    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    let (_, write_serial, _, _) = roster_call(&out);
    let refusal = json!({"ok": false, "applied": {"ui_meta": false,
        "ui_meta_conflicts": {"other-ns": {"expected": 1, "actual": 2}}, "ui_meta_revisions": {"other-ns": 2}}});
    let out = answer(&mut state, write_serial, refusal);
    assert!(roster_calls(&out, "profiles.list").is_empty(), "no conflict means no rebase retry");
    assert!(state.roster.write_error.is_some());
}

#[test]
fn a_wrong_connection_answer_does_not_eat_the_pending_call() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer_from(&mut state, "vps", serial, Ok(list_answer(json!({}), 1)));
    assert!(out.is_empty());
    assert!(state.roster.writes.contains_key(&("local".into(), "default".into())));
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    assert_eq!(roster_calls(&out, "profiles.configure").len(), 1);
}

#[test]
fn a_call_timeout_settles_the_write_and_a_late_answer_is_ignored() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let _ = elapsed_page(&mut state, TIMER | serial);
    assert!(state.roster.writes.is_empty());
    assert!(state.roster.write_error.is_some());
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    assert!(out.is_empty());
}

#[test]
fn stale_pre_write_poll_cannot_regress_the_acknowledged_metadata() {
    let mut state = ready_state(vec![row("default", None)]);
    let (read_serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, read_serial, list_answer(json!({}), 1));
    let (_, write_serial, _, _) = roster_call(&out);
    let mut manual = Vec::new();
    poll(&mut state, "local", &mut manual);
    let (_, stale_serial, _, _) = roster_call(&manual);
    answer(&mut state, write_serial, applied(true));
    assert!(BotMeta::of(state.roster.sources["local"].rows[0].ui_meta.as_ref()).hidden);
    let out = answer(&mut state, stale_serial, list_answer(json!({"hidden": false}), 1));
    assert!(
        BotMeta::of(state.roster.sources["local"].rows[0].ui_meta.as_ref()).hidden,
        "the stale snapshot was rejected whole"
    );
    assert_eq!(roster_calls(&out, "profiles.list").len(), 1, "a fresh poll is scheduled instead");
}

// ---- sections and preferences ----

#[test]
fn sections_create_rename_reorder_delete_undo_and_expire() {
    let mut state = ready_state(vec![]);
    step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "sec-1".into(), name: "Clients".into() }));
    step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "sec-2".into(), name: "Customers".into() }));
    assert_eq!(state.roster.sections.len(), 2);
    step(&mut state, Event::Roster(RosterEvent::RenameSection { id: "sec-2".into(), name: "Customers!".into() }));
    assert_eq!(state.roster.sections[1].name, "Customers!");
    step(&mut state, Event::Roster(RosterEvent::MoveSection { id: "sec-2".into(), delta: -1 }));
    assert_eq!(state.roster.sections[0].id, "sec-2");

    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec-1".into() }));
    assert!(!state.roster.sections.iter().any(|s| s.id == "sec-1"));
    assert!(state.roster.pending_deletes.contains_key("sec-1"));
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec-1".into() }));
    assert!(state.roster.sections.iter().any(|s| s.id == "sec-1"));

    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec-1".into() }));
    let token = state.roster.pending_deletes["sec-1"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec-1".into() }));
    assert!(!state.roster.sections.iter().any(|s| s.id == "sec-1"), "an expired undo cannot resurrect it");

    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec-2".into() }));
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec-2".into() }));
    let token = state.roster.pending_deletes["sec-2"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    assert!(!state.roster.pending_deletes.contains_key("sec-2"), "an empty completed undo leaves its slot at expiry");
}

#[test]
fn undone_delete_with_members_leaves_its_slot_once_restore_is_complete_and_expired() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec".into() }));
    // The restore writes have completed when their tracked write entries are gone; pending calls
    // from this scripted shortcut are irrelevant to the grave bookkeeping being tested here.
    state.roster.writes.clear();
    state.roster.pending.clear();
    let token = state.roster.pending_deletes["sec"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    assert!(!state.roster.pending_deletes.contains_key("sec"));
}

#[test]
fn sections_are_adopted_and_deleted_sections_stay_shielded() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let roster = roster_with(vec![("local", source(vec![row("default", Some(bots))], Some("i")))]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    let sections = effective_sections(&roster, &rows);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].name, "Clients");
    let mut shielded = roster.clone();
    shielded.pending_deletes.insert(
        "sec".into(),
        PendingDelete {
            section: sections[0].clone(),
            index: 0,
            members: vec![],
            expiry_token: 9,
            undo_expired: false,
            undone: false,
        },
    );
    assert!(effective_sections(&shielded, &rows).is_empty());
}

#[test]
fn preference_writes_are_serialized_submissions_and_failures_are_generation_fenced() {
    let mut state = ready_state(vec![]);
    let a = step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "a".into(), name: "A".into() }));
    let b = step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "b".into(), name: "B".into() }));
    let serials: Vec<u64> = a
        .iter()
        .chain(&b)
        .filter_map(|c| match c {
            Command::SavePref { serial, .. } => Some(*serial),
            _ => None,
        })
        .collect();
    assert_eq!(serials.len(), 2);
    assert!(serials[1] > serials[0]);
    step(
        &mut state,
        Event::Roster(RosterEvent::PrefSaved {
            key: SECTIONS_PREF.into(),
            serial: serials[0],
            result: Err(Text::raw("old failure")),
        }),
    );
    assert!(state.roster.pref_error.is_none(), "an older generation cannot report over the newer write");
    step(
        &mut state,
        Event::Roster(RosterEvent::PrefSaved {
            key: SECTIONS_PREF.into(),
            serial: serials[1],
            result: Err(Text::raw("disk full")),
        }),
    );
    assert_eq!(state.roster.pref_error.as_ref().map(|(_, t)| t.english()), Some("disk full".to_owned()));
}

#[test]
fn startup_sections_merge_local_order_and_deletion_tombstones_without_membership() {
    let mut state = ready_state(vec![]);
    state.roster.sections.push(Section { id: "local".into(), name: "Local".into() });
    state.roster.section_tombstones.insert("deleted".into());
    let stored = json!({
        "version": 1,
        "sections": [
            {"id": "stored", "name": "Stored"},
            {"id": "deleted", "name": "Deleted"},
            {"id": "local", "name": "Older stored duplicate"}
        ],
        "deleted": ["deleted"]
    })
    .to_string();
    let mut values = Map::new();
    values.insert(SECTIONS_PREF.into(), json!(stored));
    sections_loaded(&mut state, &values, &mut Vec::new());
    let ids: Vec<&str> = state.roster.sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["stored", "local"], "previously known ids keep the loaded order");
    assert_eq!(state.roster.sections[1].name, "Local", "the local edit wins its own id");
    let payload = sections_payload(&state.roster);
    assert!(payload.contains("\"deleted\""));
    assert!(!payload.contains("sectionId"), "backend-derived row membership is not local preference state: {payload}");
}

// ---- rows, activity, lifecycle ----

#[test]
fn malformed_rows_expose_a_rejected_reason_and_legacy_last_session_is_filled() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let payload = json!({
        "install_id": "i",
        "profiles": [
            {"name": "bad"},
            {"name": "ok", "path": "/p/ok", "last_session": {"id": "s", "last_active": 10.0}}
        ]
    });
    answer(&mut state, serial, payload);
    assert!(state.roster.sources["local"].rejected.contains_key("bad"));
    assert_eq!(state.roster.sources["local"].rows[0].last_session.as_ref().unwrap().resolved_id, "s");
}

#[test]
fn unread_uses_newest_message_activity_strictly_and_focus_acks() {
    let mut canonical = row("default", None);
    canonical.canonical_session =
        serde_json::from_value(json!({"id": "c", "resolved_id": "c", "last_active": 10.0})).ok();
    let mut state = ready_state(vec![canonical.clone()]);
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!rows[0].unread, "first sight seeds the watermark");

    canonical.canonical_session =
        serde_json::from_value(json!({"id": "c", "resolved_id": "c", "last_active": 10.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![canonical.clone()];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!state.roster.unread.values().any(|u| *u), "equal activity is not unread");

    canonical.canonical_session =
        serde_json::from_value(json!({"id": "c", "resolved_id": "c", "last_active": 11.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![canonical];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(state.roster.unread.values().any(|u| *u));

    state.profile = Some("default".into());
    state.active_session = Some("c".into());
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!state.roster.unread.values().any(|u| *u), "the focused canonical chat acknowledges itself");
}

#[test]
fn the_first_snapshot_watermark_includes_zero_and_a_later_row_is_mail_above_the_source_watermark() {
    let mut state = ready_state(vec![row("default", None)]);
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);

    let mut wire = row("default", None);
    wire.canonical_session = serde_json::from_value(json!({"id": "c", "resolved_id": "c", "last_active": 5.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![wire];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert_eq!(
        state.roster.unread.get(&("local".into(), "default".into())),
        Some(&true),
        "zero was seeded, so new mail counts"
    );

    state.roster.unread.clear();
    let mut later = row("newbot", None);
    later.canonical_session = serde_json::from_value(json!({"id": "n", "resolved_id": "n", "last_active": 6.0})).ok();
    let mut rows_now = state.roster.sources["local"].rows.clone();
    rows_now.push(later);
    state.roster.sources.get_mut("local").unwrap().rows = rows_now;
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert_eq!(
        state.roster.unread.get(&("local".into(), "newbot".into())),
        Some(&true),
        "a new row newer than everything the source showed is mail"
    );
}

#[test]
fn active_windows_are_strictly_less_than() {
    let mut row = row("default", None);
    row.worker_session = serde_json::from_value(json!({"id": "w", "last_active": 100.0})).ok();
    let roster = roster_with(vec![("local", source(vec![row], Some("i")))]);
    let merged = merge_with(&roster, &[meta("local", "local", "This device")]);
    assert!(!merged[0].active_now(100.0 + WORKER_WINDOW_S));
    assert!(merged[0].active_now(100.0 + WORKER_WINDOW_S - 0.1));
}

#[test]
fn registry_removal_drops_rows_pending_writes_and_unread() {
    let mut state = State::default();
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i")));
    state.roster.unread.insert(("vps".into(), "default".into()), true);
    state.roster.writes.insert(
        ("vps".into(), "default".into()),
        WriteInFlight {
            target: "default".into(),
            generation: 1,
            phase: WritePhase::Read,
            edits: vec![MetaEdit::Hidden(true)],
            queued: Vec::new(),
            sent_fields: None,
        },
    );
    state.roster.pending.insert(77, ("vps".into(), Pending::Poll));
    state.connections.retain(|c| c.id != "vps");
    let mut out = Vec::new();
    connections_changed(&mut state, &mut out);
    assert!(!state.roster.sources.contains_key("vps"));
    assert!(state.roster.pending.values().all(|(c, _)| c != "vps"));
    assert!(state.roster.writes.keys().all(|(c, _)| c != "vps"));
    assert!(state.roster.unread.keys().all(|(c, _)| c != "vps"));
}

#[test]
fn changing_the_active_dial_clears_that_source_and_late_answers_cannot_claim_the_replacement() {
    let mut state = State::default();
    state.connected = true;
    state.connections =
        vec![crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None }];
    state.active_connection = Some("vps".into());
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i")));
    let epoch_before = state.epoch();
    let out = step(&mut state, Event::ConnectionDialChanged { id: "vps".into() });
    assert!(out.iter().any(|c| matches!(c, Command::Connect { .. })));
    assert!(state.roster.sources.get("vps").is_some_and(|s| s.rows.is_empty() && s.availability == Availability::Idle));
    assert!(state.epoch() > epoch_before);
}

#[test]
fn debug_format_is_explicit_and_does_not_recurse() {
    let event = RosterEvent::Search("secret search".into());
    let shown = format!("{event:?}");
    assert!(shown.contains("Search"));
    assert!(!shown.contains("secret search"));
}

#[test]
fn one_poll_per_source_is_in_flight_and_a_transport_down_tick_polls_nothing() {
    let mut state = ready_state(vec![]);
    let mut first = Vec::new();
    poll(&mut state, "local", &mut first);
    assert_eq!(roster_calls(&first, "profiles.list").len(), 1);
    let mut second = Vec::new();
    poll(&mut state, "local", &mut second);
    assert!(roster_calls(&second, "profiles.list").is_empty(), "the first poll is still in flight");

    let mut down = ready_state(vec![]);
    down.roster.sources.get_mut("local").unwrap().availability = Availability::Down;
    let first = step(&mut down, Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    let timer = first
        .iter()
        .find_map(|c| match c {
            Command::After { id, .. } if id & TIMER != 0 => Some(*id),
            _ => None,
        })
        .expect("clock");
    let out = elapsed_page(&mut down, timer);
    assert!(roster_calls(&out, "profiles.list").is_empty(), "transport-down is not an RPC failure to retry");
}

#[test]
fn a_ready_transport_clears_the_failed_poll_cooldown() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let failure = Failure::said(hermes_text::msg!("call.not_connected"), "lost");
    let mut failed = Vec::new();
    answered(&mut state, "local", serial, Err(failure), &mut failed);
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 5_000, .. })), "{failed:?}");

    let mut ready = Vec::new();
    transport_status(&mut state, &hermes_gateway::Status::Ready, &mut ready);
    assert_eq!(
        roster_calls(&ready, "profiles.list").len(),
        1,
        "a new transport generation is not held to the old socket's cooldown"
    );
}

#[test]
fn dialing_away_drops_the_leaving_transports_pending_write_and_keeps_preferences() {
    let mut state = ready_state(vec![row("default", None)]);
    begin_hide(&mut state);
    state.roster.sections.push(Section { id: "sec".into(), name: "Keep".into() });
    let out = step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert!(out.iter().any(|c| matches!(c, Command::Connect { .. })));
    assert!(state.roster.writes.is_empty(), "the old transport's write cannot settle on the new one");
    assert!(
        state.roster.pending.values().all(|(c, _)| c != "local"),
        "the old transport's pending calls are dropped with it: {:?}",
        state.roster.pending
    );
    assert_eq!(state.roster.sections[0].id, "sec", "local preferences survive the dial");
}

/// A connection whose registry entry names a `remoteProfile` the host does not have: the real
/// gateway lists only `default` (review harness g5a against `methods_profiles.py`).
fn remote_profile_state() -> State {
    let mut state = State::default();
    state.active_connection = Some("vps".into());
    state.connections =
        vec![crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None }];
    state.connections_registry = Some(json!({
        "primary": "vps",
        "connections": [{"id": "vps", "remoteProfile": "backend"}]
    }));
    state.roster.sources.insert(
        "vps".into(),
        Source { availability: Availability::Ready, up: true, ever_ready: true, ..Source::default() },
    );
    state
}

fn default_listing(revision: i64, meta: Value) -> Value {
    json!({
        "install_id": "i",
        "profiles": [{"name": "default", "path": "/p/default", "ui_meta_revisions": {"hermes-bots": revision},
            "ui_meta": {"hermes-bots": meta}}]
    })
}

#[test]
fn a_write_names_the_profile_exactly_as_the_same_gateway_listed_it() {
    let mut state = remote_profile_state();
    let mut out = Vec::new();
    poll(&mut state, "vps", &mut out);
    let (_, poll_serial, _, _) = roster_call(&out);
    answer_from(&mut state, "vps", poll_serial, Ok(default_listing(1, json!({}))));
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert_eq!((rows[0].profile.as_str(), rows[0].target_profile.as_str()), ("default", "default"));

    let out = step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "vps".into(), profile: "default".into(), hidden: true }),
    );
    let (_, read_serial, _, _) = roster_call(&out);
    let out = answer_from(&mut state, "vps", read_serial, Ok(default_listing(2, json!({}))));
    let (_, write_serial, _, params) = roster_call(&out);
    assert_eq!(params["name"], "default", "never the registry's remoteProfile");
    assert_eq!(params["ui_meta_expected_revisions"]["hermes-bots"], 2);
    answer_from(&mut state, "vps", write_serial, Ok(applied(true)));
    assert!(BotMeta::of(state.roster.sources["vps"].rows[0].ui_meta.as_ref()).hidden);
    assert_eq!(state.roster.write_error, None);
}

#[test]
fn a_write_whose_profile_left_the_listing_is_refused_with_a_message() {
    let mut state = remote_profile_state();
    let mut out = Vec::new();
    poll(&mut state, "vps", &mut out);
    let (_, poll_serial, _, _) = roster_call(&out);
    answer_from(&mut state, "vps", poll_serial, Ok(default_listing(1, json!({}))));
    let out = step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "vps".into(), profile: "default".into(), hidden: true }),
    );
    let (_, read_serial, _, _) = roster_call(&out);
    // The only profile the gateway lists now is another one, even though it is a lone row.
    let other = json!({
        "install_id": "i",
        "profiles": [{"name": "backend", "path": "/p/backend", "ui_meta_revisions": {"hermes-bots": 2}}]
    });
    let out = answer_from(&mut state, "vps", read_serial, Ok(other));
    assert!(roster_calls(&out, "profiles.configure").is_empty(), "no configure is sent: {out:?}");
    assert_eq!(state.roster.write_error.as_ref().and_then(|(_, why)| why.name()), Some("roster.write_refused"));
    assert!(state.roster.writes.is_empty());
}

#[test]
fn a_write_answer_of_the_wrong_generation_or_phase_is_ignored() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    state.roster.writes.get_mut(&("local".into(), "default".into())).unwrap().generation += 100;
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    assert!(roster_calls(&out, "profiles.configure").is_empty());
}

#[test]
fn a_refusal_still_serializes_the_delta_queued_behind_the_refused_configure() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    let (_, write_serial, _, _) = roster_call(&out);
    step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "local".into(), profile: "default".into(), hidden: false }),
    );
    let refusal = json!({"ok": false, "applied": {"ui_meta": false}});
    let out = answer(&mut state, write_serial, refusal);
    assert!(state.roster.write_error.is_some());
    let (_, next_read, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list", "the queued user intent is not silently dropped");
    let out = answer(&mut state, next_read, list_answer(json!({"hidden": true}), 2));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].2["ui_meta"]["hermes-bots"]["hidden"], false);
}

#[test]
fn undo_while_the_clear_is_in_flights_restores_after_that_clear_settles() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    let out = step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    let (_, read_serial, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list");
    let out = answer(&mut state, read_serial, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 1));
    let (_, clear_serial, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.configure");
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec".into() }));
    let out = answer(&mut state, clear_serial, applied(true));
    assert!(state.roster.sections.iter().any(|s| s.id == "sec"));
    assert!(
        roster_calls(&out, "profiles.list").iter().any(|(_, _, params)| params["include_sessions"] == false),
        "a restore read is queued after the clear settles: {out:?}"
    );
}

#[test]
fn worker_activity_alone_is_not_unread_mail() {
    let mut wire = row("default", None);
    wire.canonical_session = serde_json::from_value(json!({"id": "c", "resolved_id": "c", "last_active": 10.0})).ok();
    let mut state = ready_state(vec![wire.clone()]);
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    wire.worker_session = serde_json::from_value(json!({"id": "w", "last_active": 99.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![wire];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!state.roster.unread.values().any(|u| *u));
}

#[test]
fn a_configure_answer_of_the_wrong_generation_neither_echoes_nor_settles() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, serial, list_answer(json!({}), 1));
    let (_, write_serial, _, _) = roster_call(&out);
    state.roster.writes.get_mut(&("local".into(), "default".into())).unwrap().generation += 100;
    let out = answer(&mut state, write_serial, applied(true));
    assert!(out.is_empty());
    assert!(state.roster.writes.contains_key(&("local".into(), "default".into())));
    assert!(!BotMeta::of(state.roster.sources["local"].rows[0].ui_meta.as_ref()).hidden);
}

#[test]
fn a_duplicate_answer_cannot_apply_the_same_read_twice() {
    let mut state = ready_state(vec![row("default", None)]);
    let (serial, _) = begin_hide(&mut state);
    let first = answer(&mut state, serial, list_answer(json!({}), 1));
    assert_eq!(roster_calls(&first, "profiles.configure").len(), 1);
    let second = answer(&mut state, serial, list_answer(json!({}), 1));
    assert!(second.is_empty(), "the serial was consumed by the first answer");
}

#[test]
fn a_failed_poll_marks_the_source_down_without_erasing_last_known_rows() {
    let mut state = ready_state(vec![row("default", None)]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer_from(&mut state, "local", serial, Err(Failure::said(hermes_text::msg!("roster.timeout"), "offline")));
    let source = &state.roster.sources["local"];
    assert!(!source.up);
    assert_eq!(source.rows.len(), 1, "last-known rows survive the outage");
}

#[test]
fn every_poll_refreshes_the_install_id_used_for_collapse() {
    let mut state = ready_state(vec![row("default", None)]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer(
        &mut state,
        serial,
        json!({
            "install_id": "new-install",
            "profiles": [{"name": "default", "path": "/p/default"}]
        }),
    );
    assert_eq!(state.roster.sources["local"].install_id.as_deref(), Some("new-install"));
}

#[test]
fn redialing_the_same_unchanged_connection_keeps_last_known_rows_but_marks_them_down() {
    let mut state = State::default();
    state.connected = false;
    state.connections =
        vec![crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None }];
    state.active_connection = Some("vps".into());
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i")));
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    let source = &state.roster.sources["vps"];
    assert_eq!(source.rows.len(), 1, "an unchanged endpoint's last-known rows survive the redial");
    assert!(!source.up);
    assert_eq!(source.availability, Availability::Idle);
}

#[test]
fn undo_restores_only_the_requested_section() {
    let mut state = ready_state(vec![]);
    step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "z-first".into(), name: "First".into() }));
    step(&mut state, Event::Roster(RosterEvent::CreateSection { id: "a-second".into(), name: "Second".into() }));
    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "z-first".into() }));
    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "a-second".into() }));
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "a-second".into() }));
    assert!(state.roster.sections.iter().any(|s| s.id == "a-second"));
    assert!(!state.roster.sections.iter().any(|s| s.id == "z-first"));
}

#[test]
fn a_guard_mismatch_drops_only_section_fields_and_still_applies_hide() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    let out = step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    let (_, read_serial, _, _) = roster_call(&out);
    step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "local".into(), profile: "default".into(), hidden: true }),
    );
    let moved = list_answer(json!({"sectionId": "other", "sectionName": "Other"}), 2);
    let out = answer(&mut state, read_serial, moved);
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], true);
    assert_eq!(
        meta["sectionId"], "other",
        "the server membership is copied through unchanged rather than cleared: {meta}"
    );
}

#[test]
fn a_newer_explicit_section_move_replaces_an_older_clear_guard() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    state.roster.sections.push(Section { id: "other".into(), name: "Other".into() });
    let out = step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    let (_, read_serial, _, _) = roster_call(&out);
    let out = answer(&mut state, read_serial, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 1));
    let (_, clear_serial, _, _) = roster_call(&out);
    step(
        &mut state,
        Event::Roster(RosterEvent::MoveToSection {
            connection: "local".into(),
            profile: "default".into(),
            section: Some("other".into()),
        }),
    );
    let out = answer(&mut state, clear_serial, applied(true));
    let (_, next_read, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list");
    let out = answer(&mut state, next_read, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 2));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].2["ui_meta"]["hermes-bots"]["sectionId"], "other");
}

#[test]
fn a_successful_write_carries_the_queued_section_guard_into_the_next_write() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    let (read_serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, read_serial, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 1));
    let (_, hide_serial, _, _) = roster_call(&out);
    step(&mut state, Event::Roster(RosterEvent::RenameSection { id: "sec".into(), name: "Renamed".into() }));
    let out = answer(&mut state, hide_serial, applied(true));
    let (_, next_read, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list");
    let write = state.roster.writes.get(&("local".into(), "default".into())).expect("queued rename write");
    assert!(
        write.edits.iter().any(|e| matches!(e, MetaEdit::Rename { .. })),
        "settlement carried the queued rename: {write:?}"
    );
    // Another writer moved the bot while the hide was in flight. The carried guard must stop the
    // older rename instead of writing that section's name into the new membership.
    let out = answer(&mut state, next_read, list_answer(json!({"sectionId": "other", "sectionName": "Other"}), 2));
    assert!(
        roster_calls(&out, "profiles.configure").is_empty(),
        "guard mismatch settled without a section write: {out:?}"
    );
}

#[test]
fn a_cas_rebase_carries_the_queued_section_guard() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    let (read_serial, _) = begin_hide(&mut state);
    let out = answer(&mut state, read_serial, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 1));
    let (_, hide_serial, _, _) = roster_call(&out);
    step(&mut state, Event::Roster(RosterEvent::RenameSection { id: "sec".into(), name: "Renamed".into() }));
    let out = answer(&mut state, hide_serial, conflict());
    let (_, reread, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list", "conflict reread: {out:?}");
    let write = state.roster.writes.get(&("local".into(), "default".into())).expect("write");
    assert!(
        write.edits.iter().any(|e| matches!(e, MetaEdit::Hidden(true)))
            && write.edits.iter().any(|e| matches!(e, MetaEdit::Rename { .. })),
        "queued rename survived CAS in order: {write:?}"
    );
    let out = answer(&mut state, reread, list_answer(json!({"sectionId": "sec", "sectionName": "Clients"}), 2));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["sectionName"], "Renamed");
    assert_eq!(meta["hidden"], true);
}

#[test]
fn duplicate_exact_identity_is_absorbed_by_grouping_and_the_first_metadata_wins() {
    let mut first = row("default", None);
    first.display_name = Some("First".into());
    let mut second = row("default", None);
    second.display_name = Some("Second".into());
    let roster = roster_with(vec![("local", source(vec![first, second], Some("i")))]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].display_name.as_deref(), Some("First"));
}

#[test]
fn opening_a_row_selects_the_profile_the_gateway_listed_not_the_registrys_remote_profile() {
    let mut state = remote_profile_state();
    let mut wire = row("logical", None);
    wire.canonical_session =
        serde_json::from_value(json!({"id": "canonical", "resolved_id": "resolved"})).expect("a session");
    state.roster.sources.insert("vps".into(), source(vec![wire], Some("i")));
    step(&mut state, Event::Roster(RosterEvent::Open { connection: "vps".into(), profile: "logical".into() }));
    assert_eq!(state.profile.as_deref(), Some("logical"));
    assert_eq!(state.open["resolved"].profile.as_deref(), Some("logical"));
}

#[test]
fn unusable_saved_connections_remain_passive_roster_sources() {
    let mut state = State::default();
    state.connections = vec![crate::Connection {
        id: "sealed".into(),
        kind: "remote".into(),
        label: Text::raw("Sealed"),
        unusable: Some(Text::raw("sealed")),
    }];
    let metas = conn_metas(&state);
    assert!(metas.iter().any(|m| m.id == "sealed"));
}

#[test]
fn a_malformed_poll_is_a_failure_and_keeps_last_known_rows() {
    let mut state = ready_state(vec![row("default", None)]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer(&mut state, serial, json!({"install_id": "i"}));
    assert_eq!(state.roster.sources["local"].rows.len(), 1);
    assert!(!state.roster.sources["local"].up);
    assert!(state.roster.sources["local"].error.is_some());
}

#[test]
fn visual_sort_puts_default_first_then_pinned_activity() {
    let mut other = row("zzz", None);
    other.ui_meta = Some(json!({"hermes-bots": {"pinned": true}}));
    let roster = roster_with(vec![("local", source(vec![other, row("default", None)], Some("i")))]);
    let mut rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    sort_rows(&mut rows);
    assert_eq!(rows[0].profile, "default");
}

fn elapsed_page(state: &mut State, id: u64) -> Vec<Command> {
    step(state, Event::Page(PageEvent::Elapsed { epoch: 0, id }))
}

fn timer_id(commands: &[Command], millis: u64) -> u64 {
    commands
        .iter()
        .find_map(|c| match c {
            Command::After { id, millis: m, .. } if *m == millis => Some(*id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {millis} ms timer in {commands:?}"))
}

#[test]
fn the_normal_poll_clock_cannot_jump_a_failed_polls_retry_window() {
    let mut state = State::default();
    let armed = step(&mut state, Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    let tick = timer_id(&armed, POLL_MS);
    state.roster.sources.insert("local".into(), source(vec![], Some("i")));

    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer_from(&mut state, "local", serial, Err(Failure::new("boom")));

    let early = elapsed_page(&mut state, tick);
    assert!(roster_calls(&early, "profiles.list").is_empty(), "the 5 s poll clock is not the 5 s retry clock");
    assert!(matches!(state.roster.sources["local"].poll, PollState::RetryAt { .. }));
}

#[test]
fn a_stale_poll_rejected_while_a_retry_is_owed_starts_a_fresh_poll() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, first, _, _) = roster_call(&out);
    let failed = answer_from(&mut state, "local", first, Err(Failure::new("boom")));

    let retry_timer = timer_id(&failed, 5_000);
    let retried = elapsed_page(&mut state, retry_timer);
    let (_, retry_serial, _, _) = roster_call(&retried);
    assert_ne!(retry_serial, first);

    // A configure ack moves the write floor past this in-flight snapshot: the whole stale answer
    // is refused, the backoff is dropped, and a fresh poll is sent instead of stranding the row.
    state.roster.sources.get_mut("local").unwrap().write_floor = retry_serial;
    let stale = answer(&mut state, retry_serial, json!({"install_id": "i", "profiles": []}));
    let fresh = roster_calls(&stale, "profiles.list");
    assert_eq!(fresh.len(), 1, "the rejected snapshot starts one replacement poll: {stale:?}");
    assert_ne!(fresh[0].1, retry_serial);
    assert!(state.roster.sources["local"].failures == 0);
}

#[test]
fn failed_poll_backoff_doubles_5_10_20_40() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, first, _, _) = roster_call(&out);
    let failed = answer_from(&mut state, "local", first, Err(Failure::new("boom")));
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 5_000, .. })));

    let retried = elapsed_page(&mut state, timer_id(&failed, 5_000));
    let (_, second, _, _) = roster_call(&retried);
    let failed = answer_from(&mut state, "local", second, Err(Failure::new("boom")));
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 10_000, .. })), "{failed:?}");

    let retried = elapsed_page(&mut state, timer_id(&failed, 10_000));
    let (_, third, _, _) = roster_call(&retried);
    let failed = answer_from(&mut state, "local", third, Err(Failure::new("boom")));
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 20_000, .. })), "{failed:?}");
}

#[test]
fn the_unread_watermark_never_moves_backwards() {
    let mut wire = row("default", None);
    wire.last_session = serde_json::from_value(json!({"id": "l", "resolved_id": "l", "last_active": 10.0})).ok();
    let mut state = ready_state(vec![wire.clone()]);
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!state.roster.unread.values().any(|u| *u));

    wire.last_session = serde_json::from_value(json!({"id": "l", "resolved_id": "l", "last_active": 5.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![wire.clone()];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    wire.last_session = serde_json::from_value(json!({"id": "l", "resolved_id": "l", "last_active": 7.0})).ok();
    state.roster.sources.get_mut("local").unwrap().rows = vec![wire];
    let rows = merge_with(&state.roster, &conn_metas(&state));
    track(&mut state, "local", &rows);
    assert!(!state.roster.unread.values().any(|u| *u), "7 is still older than the seeded 10");
}

#[test]
fn a_stale_undo_timer_cannot_expire_a_newer_delete_window() {
    let bots = json!({"hermes-bots": {"sectionId": "sec", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    state.roster.sections.push(Section { id: "sec".into(), name: "Clients".into() });
    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    let first_token = state.roster.pending_deletes["sec"].expiry_token;
    step(&mut state, Event::Roster(RosterEvent::UndoSectionDelete { id: "sec".into() }));
    state.roster.writes.clear();
    state.roster.pending.clear();
    step(&mut state, Event::Roster(RosterEvent::DeleteSection { id: "sec".into() }));
    let second_token = state.roster.pending_deletes["sec"].expiry_token;
    assert_ne!(first_token, second_token);
    let _ = elapsed_page(&mut state, TIMER | first_token);
    assert!(!state.roster.pending_deletes["sec"].undo_expired, "the old token fenced the new window");
}

#[test]
fn a_write_names_the_profile_as_listed_even_where_the_roster_trims_it() {
    let mut state = ready_state(vec![row(" scout ", None)]);
    let out = step(
        &mut state,
        Event::Roster(RosterEvent::Hide { connection: "local".into(), profile: "scout".into(), hidden: true }),
    );
    let (_, read, _, _) = roster_call(&out);
    let listing = json!({"install_id": "install", "profiles": [{"name": " scout ", "path": "/p/scout",
        "ui_meta_revisions": {"hermes-bots": 1}}]});
    let out = answer(&mut state, read, listing);
    let (_, _, method, params) = roster_call(&out);
    assert_eq!((method, params["name"].clone()), ("profiles.configure", json!(" scout ")));
}
