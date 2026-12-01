//! Profiles as a user drives them: switching without redialing, what each call carries, creating
//! and deleting with the answer going to the dialog that asked, and the editor's guarded pin.

use super::*;
use crate::support::{answer, call, calls, profile_rows, ready, refused, rest, rest_ok, rest_status};
use crate::{Event, PageEvent, step};
use hermes_platform::HttpMethod;
use serde_json::json;

fn page(state: &mut State, event: PageEvent) -> Vec<Command> {
    step(state, Event::Page(event))
}

/// A ready state that knows `default` and `work`.
fn with_profiles() -> State {
    let mut state = State::default();
    let out = ready(&mut state);
    let (tag, params) = call(&out, "profiles.list");
    assert_eq!(params, json!({"include_sessions": false}), "the roster's previews are not asked for");
    answer(&mut state, tag, Ok(profile_rows(&["default", "work"])));
    state
}

fn open_dialog(state: &mut State, kind: DialogKind) -> u64 {
    page(state, PageEvent::OpenProfileDialog { kind });
    state.profiles.dialog.as_ref().expect("the dialog opened").serial
}

fn submit(state: &mut State, serial: u64, name: &str) -> Vec<Command> {
    page(
        state,
        PageEvent::SubmitProfileDialog { serial, name: name.into(), description: String::new(), clone_from: None },
    )
}

#[test]
fn the_list_is_typed_and_an_older_answer_never_replaces_a_newer_one() {
    let mut state = with_profiles();
    assert_eq!(state.profiles.list.names(), ["default", "work"]);
    assert!(state.profiles.list.loaded);
    let first = page(&mut state, PageEvent::RefreshProfiles);
    let second = page(&mut state, PageEvent::RefreshProfiles);
    answer(&mut state, call(&second, "profiles.list").0, Ok(profile_rows(&["default", "work", "new"])));
    answer(&mut state, call(&first, "profiles.list").0, Ok(profile_rows(&["default"])));
    assert_eq!(state.profiles.list.names(), ["default", "new", "work"], "the older answer changed nothing");
}

#[test]
fn looking_at_another_profile_is_not_a_new_connection_and_scopes_what_is_read() {
    let mut state = with_profiles();
    let epoch = state.epoch();
    let out = page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    assert!(!out.iter().any(|c| matches!(c, Command::Connect { .. })), "no redial: {out:?}");
    assert_eq!(state.epoch(), epoch);
    assert_eq!(state.profile.as_deref(), Some("work"));
    for (_, params) in calls(&out, "session.list") {
        assert_eq!(params["profile"], "work", "the session list is the profile's own: {params}");
    }
    assert_eq!(calls(&out, "session.list").len(), 2, "the live feed and the first stored page");
    // The same profile again asks for nothing.
    assert!(page(&mut state, PageEvent::SelectProfile { name: "work".into() }).is_empty());
}

#[test]
fn the_session_list_of_the_profile_left_is_dropped_and_its_late_answers_are_ignored() {
    let mut state = State::default();
    let out = ready(&mut state);
    let (live, _) = call(&out, "session.list");
    let old = calls(&out, "session.list");
    assert_eq!(old.len(), 2);
    // The user switches before the first list comes back.
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    answer(
        &mut state,
        live,
        Ok(json!({"scope": "live", "sessions": [{"session_id": "old", "id": "old", "title": "t", "message_count": 1,
            "running": false}]})),
    );
    assert!(
        state.sessions.rows.iter().all(|r| r.session_id != "old"),
        "a session of the profile left must not show in the new one's list"
    );
}

#[test]
fn a_session_keeps_its_profile_and_every_call_about_it_carries_it() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, params) = call(&read, "session.resume");
    assert_eq!(params["profile"], "work");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "execution_generation": 8,
        "running": false, "last_sequence": 10, "replay_epoch": "e1", "info": {}, "prompts": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    assert!(
        out.iter().any(|c| matches!(c, Command::Watch { profile: Some(p), .. } if p == "work")),
        "the watch replays from the profile's store: {out:?}"
    );

    // Looking at the default profile again does not move the session.
    page(&mut state, PageEvent::SelectProfile { name: "default".into() });
    let out = step(
        &mut state,
        Event::RenameSession { session_id: "s1".into(), title: "Baru".into(), request_id: "r1".into() },
    );
    let (_, params) = call(&out, "session.mutate");
    assert_eq!(params["profile"], "work", "the session lives in work whatever the window looks at");
    // A call about no session is about the profile the window looks at.
    let out = page(&mut state, PageEvent::RefreshProfiles);
    assert!(call(&out, "profiles.list").1.get("profile").is_none(), "the roster lists every profile");
    let out = step(&mut state, Event::LoadModelOptions { session_id: None });
    assert_eq!(call(&out, "model.options").1["profile"], "default");
    // And what is on screen belongs to the profile that was left.
    assert_eq!(state.active_session, None);
}

#[test]
fn the_launch_profile_names_nothing_so_the_gateway_reads_its_own() {
    let mut state = State::default();
    let out = ready(&mut state);
    for (_, params) in calls(&out, "session.list") {
        assert!(params.get("profile").is_none(), "{params}");
    }
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    assert!(call(&read, "session.resume").1.get("profile").is_none());
}

#[test]
fn leaving_the_connection_forgets_the_profile() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    step(&mut state, Event::SelectConnection { connection_id: Some("other".into()) });
    assert_eq!(state.profile, None, "another gateway has other profiles");
    assert!(state.profiles.list.rows.is_empty());
}

#[test]
fn a_profile_is_created_through_rest_with_the_servers_own_deadline() {
    let mut state = with_profiles();
    let serial = open_dialog(&mut state, DialogKind::Create);
    let out = page(
        &mut state,
        PageEvent::SubmitProfileDialog {
            serial,
            name: " research ".into(),
            description: " For papers ".into(),
            clone_from: Some("default".into()),
        },
    );
    let (tag, request) = rest(&out);
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Post, "/api/profiles"));
    assert_eq!(request.body, Some(json!({"name": "research", "clone_from": "default", "description": "For papers"})));
    assert_eq!(request.timeout_ms, Some(CREATE_TIMEOUT_MS), "creation seeds skills: the server's 300 s");
    assert!(state.profiles.dialog.as_ref().expect("still open").working);
    // The same dialog cannot send twice.
    assert!(submit(&mut state, serial, "research").is_empty());

    let out = rest_ok(&mut state, &tag, json!({"ok": true, "name": "research"}));
    assert!(state.profiles.dialog.is_none(), "the dialog that asked is done");
    assert!(matches!(&state.profiles.banner, Some((true, t)) if t.name() == Some("profiles.done.created")));
    assert_eq!(calls(&out, "profiles.list").len(), 1, "the list is read again");
    assert!(state.rest.slot(&tag.slot).is_none(), "the slot of a finished write is dropped");
}

#[test]
fn a_name_the_server_would_refuse_is_refused_before_anything_is_sent() {
    let mut state = with_profiles();
    let serial = open_dialog(&mut state, DialogKind::Create);
    for (name, key) in [
        ("", "profiles.err.name_required"),
        ("Has Caps", "profiles.err.name_invalid"),
        ("-lead", "profiles.err.name_invalid"),
        ("a b", "profiles.err.name_invalid"),
        (&"x".repeat(65), "profiles.err.name_invalid"),
        ("work", "profiles.err.name_taken"),
    ] {
        let out = submit(&mut state, serial, name);
        assert!(out.is_empty(), "{name:?} sent {out:?}");
        let dialog = state.profiles.dialog.as_ref().expect("open");
        assert_eq!(dialog.field_errors.get("name").map(|m| m.name()), Some(key), "{name:?}");
        assert!(!dialog.working);
    }
    assert!(valid_name("a") && valid_name("0day") && valid_name("my_work-2") && valid_name(&"x".repeat(64)));
}

#[test]
fn a_refused_create_lands_on_its_dialog_in_the_servers_words_and_keeps_it_open() {
    let mut state = with_profiles();
    let serial = open_dialog(&mut state, DialogKind::Create);
    let (tag, _) = rest(&submit(&mut state, serial, "research"));
    rest_status(&mut state, &tag, 400, "Profile name 'research' is reserved");
    let dialog = state.profiles.dialog.as_ref().expect("stays open to correct");
    assert!(!dialog.working);
    let said = dialog.error.as_ref().map(|e| e.english()).unwrap_or_default();
    assert!(said.contains("Profile name 'research' is reserved"), "the server's own words: {said}");
    // A gateway without the route hides the feature with an explanation, not a raw 404.
    let (tag, _) = rest(&submit(&mut state, serial, "research"));
    rest_status(&mut state, &tag, 404, "Not Found");
    let why = state.profiles.dialog.as_ref().and_then(|d| d.error.clone()).expect("a reason");
    assert_eq!(why.name(), Some("profiles.err.unserved"));
}

#[test]
fn an_answer_settles_the_dialog_that_asked_and_no_other() {
    let mut state = with_profiles();
    let first = open_dialog(&mut state, DialogKind::Create);
    let (tag, _) = rest(&submit(&mut state, first, "research"));
    // The user closes it and opens another while the request is out.
    page(&mut state, PageEvent::CloseProfileDialog);
    let second = open_dialog(&mut state, DialogKind::Create);
    assert_ne!(first, second);
    rest_status(&mut state, &tag, 500, "boom");
    let dialog = state.profiles.dialog.as_ref().expect("the second dialog is untouched");
    assert_eq!((dialog.serial, dialog.working, dialog.error.is_none()), (second, false, true));
    assert!(
        matches!(&state.profiles.banner, Some((false, why)) if why.english().contains("boom")),
        "but the user still hears that it did not happen"
    );
    // And a success of an abandoned dialog does not close the new one.
    let (tag, _) = rest(&submit(&mut state, second, "other"));
    page(&mut state, PageEvent::CloseProfileDialog);
    let third = open_dialog(&mut state, DialogKind::Create);
    rest_ok(&mut state, &tag, json!({"ok": true}));
    assert_eq!(state.profiles.dialog.as_ref().map(|d| d.serial), Some(third));
}

#[test]
fn a_rename_follows_the_profile_the_window_and_its_open_sessions_are_in() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    crate::support::open_session(&mut state, "s1");
    let serial = open_dialog(&mut state, DialogKind::Rename { from: "work".into() });
    let (tag, request) = rest(&submit(&mut state, serial, "office"));
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Patch, "/api/profiles/work"));
    assert_eq!(request.body, Some(json!({"new_name": "office"})));
    rest_ok(&mut state, &tag, json!({"ok": true, "name": "office"}));
    assert_eq!(state.profile.as_deref(), Some("office"));
    assert_eq!(state.session("s1").and_then(|o| o.profile.clone()).as_deref(), Some("office"));
    let out =
        step(&mut state, Event::RenameSession { session_id: "s1".into(), title: "T".into(), request_id: "r".into() });
    assert_eq!(call(&out, "session.mutate").1["profile"], "office");
}

#[test]
fn deleting_the_profile_in_view_goes_back_to_the_default_and_default_is_never_offered() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let serial = open_dialog(&mut state, DialogKind::Delete { name: "work".into() });
    let (tag, request) = rest(&submit(&mut state, serial, ""));
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Delete, "/api/profiles/work"));
    assert_eq!(request.body, None);
    let out = rest_ok(&mut state, &tag, json!({"ok": true}));
    assert_eq!(state.profile.as_deref(), Some("default"), "the window cannot look at what is gone");
    assert!(calls(&out, "session.list").iter().all(|(_, p)| p["profile"] == "default"));

    for kind in [DialogKind::Delete { name: "default".into() }, DialogKind::Rename { from: "default".into() }] {
        page(&mut state, PageEvent::OpenProfileDialog { kind });
        assert!(state.profiles.dialog.is_none(), "the default profile is not renamed here nor deleted");
    }
}

#[test]
fn the_editor_reads_and_saves_and_a_guarded_pin_asks_before_anything_is_written() {
    let mut state = with_profiles();
    let out = page(&mut state, PageEvent::OpenProfileDetail { name: "work".into() });
    let (tag, params) = call(&out, "profiles.describe");
    assert_eq!(params["name"], "work");
    answer(
        &mut state,
        tag,
        Ok(json!({"name": "work", "description": "Day job", "soul": "be brief", "model": {"provider": "anthropic",
            "default": "claude-x"}, "skills": [{"name": "a", "enabled": true}], "toolsets": [], "mcp_servers": []})),
    );
    let detail = state.profiles.detail.as_ref().expect("open");
    let described = detail.described.as_ref().expect("read");
    assert_eq!(
        (described.description.as_str(), described.model.as_str(), described.skills),
        ("Day job", "claude-x", 1)
    );
    assert_eq!(described.soul_chars, 8);
    let serial = detail.serial;

    let out = page(
        &mut state,
        PageEvent::SaveProfileDetail {
            serial,
            description: " Night shift ".into(),
            pin: Some(("claude-big".into(), "anthropic".into())),
        },
    );
    let (tag, params) = call(&out, "profiles.configure");
    assert_eq!(
        params,
        json!({"name": "work", "description": "Night shift", "model": "claude-big", "provider": "anthropic"}),
        "the pin carries no consent until the user gives it"
    );
    assert!(state.profiles.detail.as_ref().expect("open").saving);
    answer(
        &mut state,
        tag,
        Ok(json!({"ok": true, "applied": {"description": true}, "confirm_required": true,
            "confirm_message": "Costs 10x."})),
    );
    let detail = state.profiles.detail.as_ref().expect("open");
    assert!(!detail.saving && detail.saved.is_none(), "nothing was saved yet");
    let ask = detail.confirm.as_ref().expect("asks");
    assert_eq!(
        (ask.model.as_str(), ask.provider.as_str(), ask.message.as_str()),
        ("claude-big", "anthropic", "Costs 10x.")
    );

    let out = page(&mut state, PageEvent::ConfirmProfilePin { serial, description: "Night shift".into() });
    let (tag, params) = call(&out, "profiles.configure");
    assert_eq!(params["confirm_expensive_model"], true);
    assert_eq!(params["model"], "claude-big");
    answer(&mut state, tag, Ok(json!({"ok": true, "applied": {"description": true, "model": true}})));
    assert_eq!(state.profiles.detail.as_ref().and_then(|d| d.saved.clone()), Some(Ok(())));

    // A section that did not apply is said, never reported as saved.
    let out = page(&mut state, PageEvent::SaveProfileDetail { serial, description: "x".into(), pin: None });
    answer(&mut state, call(&out, "profiles.configure").0, Ok(json!({"ok": false, "applied": {"description": false}})));
    assert!(matches!(state.profiles.detail.as_ref().and_then(|d| d.saved.clone()), Some(Err(_))));
}

#[test]
fn an_answer_for_an_editor_that_was_closed_or_replaced_changes_nothing() {
    let mut state = with_profiles();
    let out = page(&mut state, PageEvent::OpenProfileDetail { name: "work".into() });
    let (stale, _) = call(&out, "profiles.describe");
    page(&mut state, PageEvent::CloseProfileDetail);
    let out = page(&mut state, PageEvent::OpenProfileDetail { name: "default".into() });
    let (fresh, _) = call(&out, "profiles.describe");
    answer(&mut state, stale, Ok(json!({"name": "work", "description": "WRONG", "model": {}})));
    assert!(state.profiles.detail.as_ref().expect("open").described.is_none());
    answer(&mut state, fresh, Err(refused("no such profile")));
    assert!(state.profiles.detail.as_ref().and_then(|d| d.error.as_ref()).is_some());
}

#[test]
fn what_the_pages_print_carries_no_descriptions() {
    let event = PageEvent::SubmitProfileDialog {
        serial: 1,
        name: "work".into(),
        description: "PRIVATE-NOTES".into(),
        clone_from: None,
    };
    let printed = format!(
        "{event:?} {:?}",
        PageEvent::SaveProfileDetail { serial: 1, description: "PRIVATE-NOTES".into(), pin: None }
    );
    assert!(!printed.contains("PRIVATE-NOTES"), "{printed}");
}

#[test]
fn a_gateway_launched_as_another_profile_is_viewed_as_that_one_and_the_default_can_still_be_chosen() {
    let mut state = State::default();
    let out = ready(&mut state);
    let (tag, request) = rest(&out);
    assert_eq!(request.path, "/api/profiles/active", "which profile an omitted `profile` means is asked");
    rest_ok(&mut state, &tag, json!({"active": "default", "current": "work"}));
    assert_eq!(viewing(&state), "work");
    // Looking at what is in view asks for nothing; the default is another profile now.
    assert!(page(&mut state, PageEvent::SelectProfile { name: "work".into() }).is_empty());
    let out = page(&mut state, PageEvent::SelectProfile { name: "default".into() });
    assert!(calls(&out, "session.list").iter().all(|(_, p)| p["profile"] == "default"));
    assert_eq!(viewing(&state), "default");
    // A gateway that cannot name its own home says `custom`: nothing is assumed from it.
    let mut state = State::default();
    let out = ready(&mut state);
    let (tag, _) = rest(&out);
    rest_ok(&mut state, &tag, json!({"active": "default", "current": "custom"}));
    assert_eq!(state.profiles.launch, None);
}

#[test]
fn a_rename_moves_the_watch_of_the_sessions_and_a_delete_closes_and_unwatches_them() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    crate::support::open_session(&mut state, "s1");
    let serial = open_dialog(&mut state, DialogKind::Rename { from: "work".into() });
    let (tag, _) = rest(&submit(&mut state, serial, "office"));
    let out = rest_ok(&mut state, &tag, json!({"ok": true}));
    assert!(
        out.iter().any(
            |c| matches!(c, Command::Watch { session_id, profile: Some(p), .. } if session_id == "s1" && p == "office")
        ),
        "the gateway re-subscribes by the name it holds: {out:?}"
    );
    let serial = open_dialog(&mut state, DialogKind::Delete { name: "office".into() });
    let (tag, _) = rest(&submit(&mut state, serial, ""));
    let out = rest_ok(&mut state, &tag, json!({"ok": true}));
    assert!(out.iter().any(|c| matches!(c, Command::Unwatch { session_id } if session_id == "s1")), "{out:?}");
    assert!(state.session("s1").is_none(), "a session of a deleted profile is not open any more");
}

#[test]
fn a_delete_that_settles_on_another_page_reads_that_page_for_the_profile_it_fell_back_to() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let serial = open_dialog(&mut state, DialogKind::Delete { name: "work".into() });
    let (tag, _) = rest(&submit(&mut state, serial, ""));
    // The delete takes a while: the user goes to the Models page meanwhile.
    step(&mut state, Event::Navigate { route: crate::Route::Settings(crate::SettingsPage::Models) });
    let out = rest_ok(&mut state, &tag, json!({"ok": true}));
    assert!(!calls(&out, "model.options").is_empty(), "the page is read for the default profile: {out:?}");
}

#[test]
fn the_same_session_id_in_another_profile_is_read_again_under_the_profile_in_view() {
    let mut state = with_profiles();
    crate::support::open_session(&mut state, "s1");
    assert_eq!(state.session("s1").and_then(|o| o.profile.clone()), None);
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let out = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (_, params) = call(&out, "session.resume");
    assert_eq!(params["profile"], "work", "it is read from the profile the user is looking at");
    assert_eq!(state.session("s1").and_then(|o| o.profile.clone()).as_deref(), Some("work"));
    // And what is typed goes to that one.
    let out = step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "halo".into() });
    drop(out);
    let sent = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i-1".into() });
    assert!(
        sent.iter().any(|c| matches!(c, Command::Submit { params, .. } if params["profile"] == "work")),
        "{sent:?}"
    );
}

#[test]
fn only_what_changed_is_saved_and_what_is_saved_becomes_what_the_profile_holds() {
    let mut state = with_profiles();
    let out = page(&mut state, PageEvent::OpenProfileDetail { name: "work".into() });
    answer(
        &mut state,
        call(&out, "profiles.describe").0,
        Ok(json!({"name": "work", "description": "Day job", "soul": "", "model": {"provider": "anthropic",
            "default": "claude-x"}, "skills": [], "toolsets": [], "mcp_servers": []})),
    );
    let serial = state.profiles.detail.as_ref().expect("open").serial;
    // Nothing differs: nothing is sent (a description sent turns its automatic wording off).
    let out = page(
        &mut state,
        PageEvent::SaveProfileDetail {
            serial,
            description: " Day job ".into(),
            pin: Some(("claude-x".into(), "anthropic".into())),
        },
    );
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(state.profiles.detail.as_ref().and_then(|d| d.saved.clone()), Some(Ok(())));
    // Only the pin differs: only the pin goes.
    let out = page(
        &mut state,
        PageEvent::SaveProfileDetail {
            serial,
            description: "Day job".into(),
            pin: Some(("claude-y".into(), "anthropic".into())),
        },
    );
    let (tag, params) = call(&out, "profiles.configure");
    assert_eq!(params, json!({"name": "work", "model": "claude-y", "provider": "anthropic"}));
    let out = answer(&mut state, tag, Ok(json!({"ok": true, "applied": {"model": true}})));
    assert_eq!(calls(&out, "profiles.list").len(), 1, "the list shows what was saved");
    let described = state.profiles.detail.as_ref().and_then(|d| d.described.clone()).expect("read");
    assert_eq!(described.model, "claude-y", "the next save compares with what the profile holds now");
    // The same pin again is not written again.
    let out = page(
        &mut state,
        PageEvent::SaveProfileDetail {
            serial,
            description: "Day job".into(),
            pin: Some(("claude-y".into(), "anthropic".into())),
        },
    );
    assert!(out.is_empty());
}

#[test]
fn the_pin_is_picked_from_the_catalog_of_the_profile_edited_not_the_one_in_view() {
    let mut state = with_profiles();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    page(&mut state, PageEvent::OpenProfileDetail { name: "research".into() });
    let out = page(&mut state, PageEvent::LoadPinCatalog);
    let (tag, params) = call(&out, "model.options");
    assert_eq!(params, json!({"profile": "research"}), "its own profile, and only what it can use");
    let catalog = json!({"model": "m", "provider": "p", "providers": [{"slug": "p", "name": "P", "models": ["m"]}]});
    answer(&mut state, tag, Ok(catalog));
    let detail = state.profiles.detail.as_ref().expect("open");
    assert!(detail.catalog.options.is_some());
    assert!(state.models_page.catalog.options.is_none(), "the Models page's own catalog is not touched");
    // An answer for an editor that was closed changes nothing.
    page(&mut state, PageEvent::CloseProfileDetail);
    assert!(state.profiles.detail.is_none());
}

#[test]
fn a_delete_the_gateway_has_not_finished_says_what_finishes_it() {
    let mut state = with_profiles();
    let serial = open_dialog(&mut state, DialogKind::Delete { name: "work".into() });
    let (tag, _) = rest(&submit(&mut state, serial, ""));
    rest_ok(
        &mut state,
        &tag,
        json!({"ok": true, "settlement_pending": true, "retry_command": "hermes profile settle work"}),
    );
    let said = state.profiles.banner.as_ref().map(|(_, t)| t.english()).unwrap_or_default();
    assert!(said.contains("hermes profile settle work"), "{said}");
}

#[test]
fn a_roster_that_is_not_a_list_is_an_error_and_a_rename_to_the_same_name_only_closes() {
    let mut state = State::default();
    let out = ready(&mut state);
    answer(&mut state, call(&out, "profiles.list").0, Ok(json!({"profiles": null})));
    assert!(state.profiles.list.error.is_some() && !state.profiles.list.loaded);
    let mut state = with_profiles();
    let serial = open_dialog(&mut state, DialogKind::Rename { from: "work".into() });
    assert!(submit(&mut state, serial, "work").is_empty());
    assert!(state.profiles.dialog.is_none());
}
