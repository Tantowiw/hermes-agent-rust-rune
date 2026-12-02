//! `step` as the app drives it: connections, the session list, opening a session, sending
//! through the journal mid-turn, prompts and server requests, gaps and stale answers.

use super::*;
use crate::edits::EditState;
use hermes_gateway::Status;
use hermes_platform::{Millis, Sensitive};
use serde_json::json;
use transcript::{AssistantState, Entry};

fn event(kind: &str, session: &str, admission: Option<&str>, payload: Value) -> Event {
    let frame: EventFrame = serde_json::from_value(json!({"type": kind, "session_id": session,
        "admission_id": admission, "execution_generation": 3, "payload": payload}))
    .expect("an envelope");
    gw(GatewayEvent::Event { frame, replayed: false })
}

/// A gateway event of the first connection (epoch 0).
fn gw(event: GatewayEvent) -> Event {
    Event::Gateway { epoch: 0, event }
}

fn call_tag(commands: &[Command], method: &str) -> Tag {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag, method: m, .. } if *m == method => Some(tag.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {method} in {commands:?}"))
}

fn ready(state: &mut State) -> Vec<Command> {
    let epoch = state.epoch();
    step(state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) })
}

fn submission(state: &mut State, e: SubmissionEvent) {
    let epoch = state.epoch();
    step(state, Event::Gateway { epoch, event: GatewayEvent::Submission(e) });
}

fn admitted(input: &str, admission: &str) -> SubmissionEvent {
    SubmissionEvent::Admitted {
        input_id: input.into(),
        admission_id: Some(admission.into()),
        status: "queued".into(),
        receipt: Sensitive(json!({})),
    }
}

/// A state with `s1` open and read (an empty transcript, revision 2).
fn with_open_session() -> State {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let tag = call_tag(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 2, "running": false,
        "last_sequence": 10, "replay_epoch": "e1", "info": {"title": "Awal"}, "prompts": []});
    let out = step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    // The session's busy mode is read right after: these tests send behind a running turn.
    let busy = call_tag(&out, "config.get");
    step(&mut state, Event::Answered { tag: busy, result: Ok(json!({"key": "busy", "value": "queue"})) });
    state
}

fn session_row(id: &str) -> Value {
    json!({"session_id": id, "id": id, "title": "", "message_count": 1, "running": false})
}

/// A listed session with a title and the time of its last activity.
fn listed(id: &str, title: &str, active: f64) -> Value {
    json!({"session_id": id, "id": id, "title": title, "message_count": 3, "running": false,
        "last_active_at": active})
}

/// The call that reads `page` of the session list.
fn list_call(commands: &[Command], page: ListPage) -> (Tag, Value) {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::ListSessions { page: p, .. }, params, .. } if *p == page => {
                Some((tag.clone(), params.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {page:?} list call in {commands:?}"))
}

/// Answer a refresh: the live feed, then the first stored page. The commands it led to.
fn answer_refresh(
    state: &mut State,
    asked: &[Command],
    live: Vec<Value>,
    stored: Vec<Value>,
    next: Option<&str>,
) -> Vec<Command> {
    let (live_tag, _) = list_call(asked, ListPage::Live);
    let (first_tag, _) = list_call(asked, ListPage::First);
    let mut out =
        step(state, Event::Answered { tag: live_tag, result: Ok(json!({"sessions": live, "scope": "live"})) });
    let answer = json!({"sessions": stored, "scope": "stored", "next_cursor": next});
    out.extend(step(state, Event::Answered { tag: first_tag, result: Ok(answer) }));
    out
}

/// `(kind, text)` of the open session's rows, then its queued inputs.
fn seen(state: &State) -> Vec<(String, String)> {
    let t = &state.session("s1").expect("open").transcript;
    let mut out: Vec<(String, String)> = t
        .rows
        .iter()
        .map(|r| match &r.entry {
            Entry::User(u) => ("user".into(), u.text.clone()),
            Entry::Assistant(a) => (state_name(&a.state), a.text.clone()),
            Entry::Tool(tool) => ("tool".into(), tool.name.clone()),
            Entry::Notice { kind, text } => (kind.clone(), text.english()),
        })
        .collect();
    out.extend(t.queued.iter().map(|u| ("queued".to_owned(), u.text.clone())));
    out
}

fn pair(kind: &str, text: &str) -> (String, String) {
    (kind.to_owned(), text.to_owned())
}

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
    let mut state = State::default();
    assert_eq!(
        step(&mut state, loaded("vps")),
        [Command::Connect { epoch: 0, connection_id: Some("vps".into()), remember: false }]
    );
    assert!(step(&mut state, loaded("vps")).is_empty(), "a reload connects nothing");

    let mut state = State::default();
    assert_eq!(
        step(&mut state, loaded("sealed")),
        [Command::Connect { epoch: 0, connection_id: None, remember: false }]
    );
    // Nothing saved at all: the local gateway, once.
    let mut state = State::default();
    let none = Event::ConnectionsLoaded { connections: vec![], last_used: None };
    assert_eq!(step(&mut state, none.clone()).len(), 1);
    assert!(step(&mut state, none).is_empty());
}

#[test]
fn switching_gateways_carries_only_the_drafts_and_the_old_ones_answers_are_ignored() {
    let mut state = State::default();
    let (list, _) = list_call(&ready(&mut state), ListPage::First);
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "belum terkirim".into() });
    let out = step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert_eq!(out, [Command::Connect { epoch: 1, connection_id: Some("vps".into()), remember: true }]);
    assert!(state.open.is_empty() && state.status.is_none());
    assert_eq!(state.drafts["s1"], "belum terkirim");
    // The new gateway lists first; the old one's late answer (same generation 1) changes nothing.
    let new_asked = ready(&mut state);
    let (new_list, _) = list_call(&new_asked, ListPage::First);
    step(&mut state, Event::Answered { tag: new_list, result: Ok(json!({"sessions": [session_row("baru")]})) });
    step(&mut state, Event::Answered { tag: list, result: Ok(json!({"sessions": [session_row("lama")]})) });
    assert_eq!(state.sessions.rows.iter().map(|r| r.session_id.as_str()).collect::<Vec<_>>(), ["baru"]);
}

#[test]
fn the_list_is_read_one_refresh_at_a_time_and_again_after_a_change_meanwhile() {
    let mut state = State::default();
    let asked = ready(&mut state);
    // The live feed and the first stored page are read together.
    let (_, live) = list_call(&asked, ListPage::Live);
    let (_, first) = list_call(&asked, ListPage::First);
    assert_eq!(live, json!({"scope": "live", "picker": true}));
    assert_eq!(first, json!({"scope": "stored", "picker": true, "limit": 40}));
    // Changes while the refresh is in flight ask for nothing yet.
    for _ in 0..3 {
        assert!(step(&mut state, event("sessions.changed", "", None, json!({}))).is_empty());
    }
    let again = answer_refresh(&mut state, &asked, vec![], vec![listed("a", "A", 1.0)], None);
    assert_eq!(state.sessions.rows.len(), 1, "the answer lands");
    // The change meanwhile is read once now, as one refresh.
    assert_eq!(again.len(), 2);
    let both = vec![listed("a", "A", 1.0), listed("b", "B", 2.0)];
    answer_refresh(&mut state, &again, vec![], both, None);
    assert_eq!(state.sessions.rows.len(), 2);
    assert!(!state.sessions.loading);
}

#[test]
fn the_live_feed_and_the_stored_page_are_merged_pinned_first_then_by_recent_activity() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let mut pinned = listed("pin", "Disematkan", 1.0);
    pinned["pinned"] = json!(true);
    let stored =
        vec![listed("lama", "Lama", 10.0), pinned, listed("baru", "Baru", 30.0), listed("tengah", "Tengah", 20.0)];
    // `tengah` runs a turn now; `kilat` was just made and is not stored yet.
    let mut running = session_row("tengah");
    running["running"] = json!(true);
    running["model"] = json!("m-1");
    let mut fresh = session_row("kilat");
    fresh["started_at"] = json!(25.0);
    answer_refresh(&mut state, &asked, vec![running, fresh], stored, None);
    let ids: Vec<&str> = state.sessions.rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(ids, ["pin", "baru", "kilat", "tengah", "lama"]);
    let row = state.sessions.row("tengah").expect("listed");
    assert_eq!((row.running, row.model.as_deref(), row.title.as_str()), (true, Some("m-1"), "Tengah"));
    assert!(!state.sessions.more);
}

#[test]
fn more_stored_pages_are_read_by_cursor_and_a_refresh_keeps_what_was_loaded() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let page: Vec<Value> = (0..40).map(|i| listed(&format!("s{i}"), "t", 1000.0 - f64::from(i))).collect();
    answer_refresh(&mut state, &asked, vec![], page, Some("cur-1"));
    assert!(state.sessions.more);

    let out = step(&mut state, Event::LoadMoreSessions);
    let (tag, params) = list_call(&out, ListPage::More);
    assert_eq!(params, json!({"scope": "stored", "picker": true, "limit": 40, "cursor": "cur-1"}));
    assert!(state.sessions.loading_more);
    assert!(step(&mut state, Event::LoadMoreSessions).is_empty(), "one page at a time");
    let next: Vec<Value> = (35..80).map(|i| listed(&format!("s{i}"), "t", 1000.0 - f64::from(i))).collect();
    step(&mut state, Event::Answered { tag, result: Ok(json!({"sessions": next, "next_cursor": null})) });
    assert_eq!(state.sessions.rows.len(), 80, "rows already shown are not doubled");
    assert!(!state.sessions.more && !state.sessions.loading_more);
    assert!(step(&mut state, Event::LoadMoreSessions).is_empty(), "nothing left to read");

    // The list changes: the refresh reads as many stored rows as are shown, so none vanish.
    let out = step(&mut state, event("sessions.changed", "", None, json!({})));
    let (_, first) = list_call(&out, ListPage::First);
    assert_eq!(first["limit"], 80);
}

#[test]
fn a_refresh_that_fails_keeps_the_rows_and_says_why_and_a_late_page_of_an_old_refresh_is_ignored() {
    let mut state = State::default();
    let asked = ready(&mut state);
    answer_refresh(&mut state, &asked, vec![], vec![listed("a", "A", 1.0)], Some("c"));
    let more = step(&mut state, Event::LoadMoreSessions);
    let (late, _) = list_call(&more, ListPage::More);

    let out = step(&mut state, Event::RefreshSessions);
    let (live, _) = list_call(&out, ListPage::Live);
    let (first, _) = list_call(&out, ListPage::First);
    step(&mut state, Event::Answered { tag: live, result: Err(Failure::new("busy")) });
    step(&mut state, Event::Answered { tag: first, result: Ok(json!({"sessions": [listed("a", "A", 1.0)]})) });
    assert_eq!(state.sessions.error.as_ref().map(hermes_text::Text::english).as_deref(), Some("busy"));
    assert_eq!(state.sessions.rows.len(), 1, "a failed half is not an empty list");
    assert!(!state.sessions.loading);

    // The page asked before the refresh answers after it: it changes nothing.
    step(&mut state, Event::Answered { tag: late, result: Ok(json!({"sessions": [listed("z", "Z", 9.0)]})) });
    assert_eq!(state.sessions.rows.len(), 1);

    let out = step(&mut state, Event::RefreshSessions);
    answer_refresh(&mut state, &out, vec![], vec![listed("a", "A", 1.0)], None);
    assert_eq!(state.sessions.error, None, "a good refresh clears it");
}

#[test]
fn one_malformed_row_is_set_aside_not_the_whole_list() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let broken = json!({"id": "x", "title": "no session_id"});
    let stored = vec![session_row("a"), broken, session_row("b")];
    answer_refresh(&mut state, &asked, vec![], stored, None);
    assert_eq!(state.sessions.rows.len(), 2);
    assert_eq!(state.sessions.rejected.len(), 1, "{:?}", state.sessions.rejected);
}

#[test]
fn opening_a_session_reads_it_then_watches_it_and_a_failed_read_says_why() {
    let mut state = State::default();
    ready(&mut state);
    let tag = call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("busy")) });
    assert_eq!(
        state.session("s1").expect("open").read_error.as_ref().map(hermes_text::Text::english).as_deref(),
        Some("busy")
    );

    let mut state = State::default();
    ready(&mut state);
    let tag = call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    let snapshot = json!({"messages": [{"role": "user", "content": "halo"}], "last_sequence": 7,
        "replay_epoch": "e1", "revision": 4, "info": {"title": "Sapa"}});
    let out = step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    // Watched from its cursor, its busy-input mode asked for, and its command catalog.
    assert_eq!(out.len(), 3);
    call_tag(&out, "config.get");
    call_tag(&out, "commands.catalog");
    assert!(out.contains(&Command::Watch { session_id: "s1".into(), profile: None, cursor: Some((7, "e1".into())) }));
    let open = state.session("s1").expect("open");
    assert_eq!((open.title(), open.revision, open.transcript.rows.len()), (Some("Sapa"), Some(4), 1));
    assert!(step(&mut state, Event::OpenSession { session_id: "s1".into() }).is_empty(), "open already");
}

#[test]
fn an_input_sent_while_a_turn_streams_waits_below_it_and_joins_when_its_turn_starts() {
    let mut state = with_open_session();
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    let d = |text: &str, offset: u64| json!({"text": text, "turn_id": "t1", "segment": 0, "offset": offset});
    step(&mut state, event("message.delta", "s1", Some("run"), d("Halo", 0)));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "  antre  ".into() });
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-1".into() });
    // Behind the running turn: admitted as queued.
    let params = json!({"session_id": "s1", "text": "antre", "queued": true});
    assert_eq!(out, [Command::Submit { input_id: "in-1".into(), params }]);
    assert!(!state.drafts.contains_key("s1"));
    submission(&mut state, admitted("in-1", "adm-q"));
    // The running reply goes on, above the queued input.
    step(&mut state, event("message.delta", "s1", Some("run"), d(" dunia", 4)));
    step(&mut state, event("message.complete", "s1", Some("run"), json!({"text": "Halo dunia"})));
    step(&mut state, event("session.info", "s1", None, json!({"running": false})));
    assert_eq!(seen(&state), [pair("Complete { outcome: None }", "Halo dunia"), pair("queued", "antre")]);
    // Its turn starts: it moves in, settled.
    step(&mut state, event("message.start", "s1", Some("adm-q"), json!({})));
    assert_eq!(seen(&state), [pair("Complete { outcome: None }", "Halo dunia"), pair("user", "antre")]);
    assert!(state.inputs.is_empty());
    let open = state.session("s1").expect("open");
    let Entry::User(user) = &open.transcript.rows[1].entry else { panic!("a user row") };
    assert_eq!((user.sending.as_ref(), user.admission_id.as_deref()), (None, Some("adm-q")));
}

#[test]
fn a_queued_input_cancelled_before_it_ran_leaves() {
    let mut state = with_open_session();
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "antre".into() });
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-1".into() });
    submission(&mut state, admitted("in-1", "adm-q"));
    step(&mut state, event("message.complete", "s1", Some("adm-q"), json!({"text": "", "outcome": "cancelled"})));
    assert!(seen(&state).is_empty() && state.inputs.is_empty());
    assert!(state.session("s1").expect("open").transcript.live.is_some(), "the running turn goes on");
}

#[test]
fn an_input_that_was_never_sent_gives_its_text_back() {
    let mut state = with_open_session();
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "penting".into() });
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-1".into() });
    submission(&mut state, SubmissionEvent::NotSent { input_id: "in-1".into(), reason: "disk full".into() });
    assert!(seen(&state).is_empty() && state.inputs.is_empty());
    assert_eq!(state.drafts["s1"], "penting");

    // The user typed something new meanwhile: neither text is lost. The unsent one stays, to send
    // again (as new: the journal never had it) or drop.
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-2".into() });
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "baru".into() });
    submission(&mut state, SubmissionEvent::NotSent { input_id: "in-2".into(), reason: "disk full".into() });
    assert_eq!(seen(&state), [pair("queued", "penting")]);
    assert_eq!(state.drafts["s1"], "baru");
    let out = step(&mut state, Event::RetryInput { input_id: "in-2".into() });
    let params = json!({"session_id": "s1", "text": "penting"});
    assert_eq!(out, [Command::Submit { input_id: "in-2".into(), params }]);
    submission(&mut state, SubmissionEvent::NotSent { input_id: "in-2".into(), reason: "disk full".into() });
    assert!(step(&mut state, Event::DiscardInput { input_id: "in-2".into() }).is_empty(), "nothing journaled");
    assert!(seen(&state).is_empty() && state.inputs.is_empty());
}

#[test]
fn the_journal_states_show_on_the_queued_input_and_survive_a_re_read() {
    let mut state = with_open_session();
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "apa kabar".into() });
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-1".into() });
    let sending = |state: &State| state.session("s1").expect("open").transcript.queued[0].sending.clone();
    assert_eq!(sending(&state), Some(Sending::Journaling));
    submission(&mut state, SubmissionEvent::Deferred { input_id: "in-1".into(), reason: "not connected".into() });
    assert_eq!(sending(&state), Some(Sending::Deferred("not connected".into())));
    // A snapshot without it keeps it; one holding it (by input id) takes over.
    let resumed = |snapshot: Value| gw(GatewayEvent::Resumed { session_id: "s1".into(), snapshot });
    step(&mut state, resumed(json!({"messages": [{"role": "user", "content": "lama"}]})));
    assert_eq!(seen(&state), [pair("user", "lama"), pair("queued", "apa kabar")]);
    submission(&mut state, SubmissionEvent::Uncertain { input_id: "in-1".into(), reason: "lost".into() });
    let retry = step(&mut state, Event::RetryInput { input_id: "in-1".into() });
    assert_eq!(retry, [Command::RetryInput { input_id: "in-1".into() }]);
    assert_eq!(sending(&state), Some(Sending::Journaling));
    let held = json!({"messages": [{"role": "user", "content": "apa kabar",
        "display_metadata": {"submission_id": "in-1"}}]});
    step(&mut state, resumed(held));
    assert_eq!(seen(&state), [pair("user", "apa kabar")]);
}

#[test]
fn what_a_crashed_run_left_is_listed_until_admitted_or_discarded() {
    let mut state = with_open_session();
    let loaded =
        SubmissionEvent::Loaded { input_ids: vec!["old-1".into(), "old-2".into()], unreadable: vec!["rusak".into()] };
    submission(&mut state, loaded);
    let listed = |state: &State| -> Vec<(String, Option<Sending>)> {
        state.recovered.iter().map(|r| (r.input_id.clone(), r.sending.clone())).collect()
    };
    assert_eq!(listed(&state), [("old-1".into(), None), ("old-2".into(), None)]);
    assert_eq!(state.unreadable, ["rusak"]);
    // A retry the gateway refuses stays listed, with why.
    let out = step(&mut state, Event::RetryInput { input_id: "old-1".into() });
    assert_eq!(out, [Command::RetryInput { input_id: "old-1".into() }]);
    submission(&mut state, SubmissionEvent::Refused { input_id: "old-1".into(), reason: "busy".into() });
    assert_eq!(listed(&state)[0], ("old-1".into(), Some(Sending::Refused("busy".into()))));
    step(&mut state, Event::RetryInput { input_id: "old-1".into() });
    submission(&mut state, admitted("old-1", "adm-1"));
    submission(&mut state, SubmissionEvent::Discarded { input_id: "old-2".into() });
    submission(&mut state, SubmissionEvent::Discarded { input_id: "rusak".into() });
    assert!(state.recovered.is_empty() && state.unreadable.is_empty());
}

#[test]
fn a_prompt_is_answered_once_and_stays_while_another_admission_completes() {
    let mut state = with_open_session();
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    step(&mut state, event("tool.start", "s1", Some("run"), json!({"tool_call_id": "c1", "tool_name": "terminal"})));
    let request = json!({"prompt_id": "p1", "command": "rm -rf x", "choices": ["once", "deny"]});
    step(&mut state, event("approval.request", "s1", Some("run"), request.clone()));
    step(&mut state, event("approval.request", "s1", Some("run"), request));
    assert_eq!(state.session("s1").expect("open").prompts.len(), 1, "a replayed copy is not a second card");
    // A queued prompt is cancelled meanwhile: the approval still waits.
    step(&mut state, event("message.complete", "s1", Some("queued"), json!({"text": "", "outcome": "cancelled"})));
    assert_eq!(state.session("s1").expect("open").prompts.len(), 1);

    let answer = || Event::AnswerApproval { session_id: "s1".into(), prompt_id: "p1".into(), choice: "deny".into() };
    let out = step(&mut state, answer());
    let Command::Call { tag, method, params } = &out[0] else { panic!("{out:?}") };
    assert_eq!(*method, "approval.respond");
    assert_eq!(params, &json!({"session_id": "s1", "prompt_id": "p1", "choice": "deny", "execution_generation": 3}));
    assert!(step(&mut state, answer()).is_empty(), "answered once");
    step(&mut state, Event::Answered { tag: tag.clone(), result: Err(Failure::new("stale")) });
    assert_eq!(step(&mut state, answer()).len(), 1, "a refused answer can be given again");
    step(&mut state, event("approval.settled", "s1", Some("run"), json!({"prompt_id": "p1"})));
    assert!(state.session("s1").expect("open").prompts.is_empty());
}

#[test]
fn the_turn_ending_closes_its_prompts_and_a_turn_that_never_completed_is_read_again() {
    let mut state = with_open_session();
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    step(&mut state, event("message.delta", "s1", Some("run"), json!({"text": "setengah"})));
    step(&mut state, event("clarify.request", "s1", Some("run"), json!({"prompt_id": "q1", "question": "?"})));
    let out = step(&mut state, event("session.info", "s1", None, json!({"running": false})));
    let open = state.session("s1").expect("open");
    assert!(open.prompts.is_empty() && !open.running && open.transcript.live.is_none());
    assert!(matches!(&open.transcript.rows[0].entry, Entry::Assistant(a) if a.state == AssistantState::Settled));
    call_tag(&out, "session.resume");
    // A second not-running heartbeat with nothing live reads nothing.
    assert!(step(&mut state, event("session.info", "s1", None, json!({"running": false}))).is_empty());
}

#[test]
fn a_server_request_waits_until_answered_declined_withdrawn_or_its_session_goes() {
    let mut state = with_open_session();
    let request = |id: &str| {
        gw(GatewayEvent::ServerRequest {
            id: id.into(),
            method: "secret".into(),
            params: json!({"session_id": "s1", "prompt": "API key"}),
            replayed: false,
        })
    };
    step(&mut state, request("r1"));
    step(&mut state, request("r1"));
    assert_eq!(state.requests.len(), 1);
    let out = step(&mut state, Event::AnswerRequest { request_id: "r1".into(), value: json!({"value": "x"}) });
    assert_eq!(out, [Command::Respond { request_id: "r1".into(), result: Ok(json!({"value": "x"})) }]);
    assert!(step(&mut state, Event::AnswerRequest { request_id: "r1".into(), value: json!({}) }).is_empty());

    step(&mut state, request("r2"));
    let out = step(&mut state, Event::DeclineRequest { request_id: "r2".into(), reason: "not now".into() });
    assert_eq!(out, [Command::Respond { request_id: "r2".into(), result: Err("not now".into()) }]);

    step(&mut state, request("r3"));
    step(
        &mut state,
        event("request.cancel", "s1", None, json!({"id": "r3", "method": "secret", "reason": "interrupted"})),
    );
    step(&mut state, request("r4"));
    step(&mut state, request("r5"));
    // After a reconnect the gateway still waits on r5 only.
    let snapshot = json!({"open_requests": [{"id": "r5", "method": "secret"}]});
    step(&mut state, gw(GatewayEvent::Resumed { session_id: "s1".into(), snapshot }));
    assert_eq!(state.requests.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r5"]);
    step(&mut state, gw(GatewayEvent::SessionGone { session_id: "s1".into() }));
    assert!(state.requests.is_empty() && state.open.is_empty() && state.active_session.is_none());
}

#[test]
fn a_gap_marks_the_session_stale_until_a_snapshot_with_its_transcript() {
    let gap = || gw(GatewayEvent::ReplayGap { session_id: "s1".into(), truncated: false });
    let resumed = |snapshot: Value| gw(GatewayEvent::Resumed { session_id: "s1".into(), snapshot });
    let mut state = with_open_session();
    assert!(step(&mut state, gap()).is_empty(), "the gateway re-subscribes; the model does not read twice");
    assert!(state.session("s1").expect("open").stale);
    let out = step(&mut state, resumed(json!({"messages": [{"role": "user", "content": "a"}]})));
    assert!(out.is_empty() && !state.session("s1").expect("open").stale);

    // A caught-up snapshot (no transcript) leaves what was lost unread: the model reads it.
    step(&mut state, gap());
    let read = call_tag(&step(&mut state, resumed(json!({"running": false}))), "session.resume");
    let snapshot = json!({"messages": [{"role": "user", "content": "b"}], "last_sequence": 20, "replay_epoch": "e2"});
    step(&mut state, Event::Answered { tag: read, result: Ok(snapshot) });
    assert!(!state.session("s1").expect("open").stale);
    assert_eq!(seen(&state), [pair("user", "b")]);

    // So does a re-subscription that failed.
    step(&mut state, gap());
    let failed = gw(GatewayEvent::ResumeFailed { session_id: "s1".into(), error: "timeout".into() });
    call_tag(&step(&mut state, failed), "session.resume");
}

#[test]
fn an_older_session_update_changes_nothing_and_info_merges() {
    let mut state = with_open_session();
    step(&mut state, event("session.updated", "s1", None, json!({"revision": 5, "title": "Baru"})));
    step(&mut state, event("session.updated", "s1", None, json!({"revision": 3, "title": "Lama"})));
    step(&mut state, event("session.info", "s1", None, json!({"model": "m1"})));
    let open = state.session("s1").expect("open");
    assert_eq!((open.title(), open.revision, open.info["model"].as_str()), (Some("Baru"), Some(5), Some("m1")));
}

#[test]
fn every_change_moves_the_sessions_version() {
    let mut state = with_open_session();
    let before = state.session("s1").expect("open").version;
    step(&mut state, event("message.delta", "s1", Some("a"), json!({"text": "x"})));
    assert!(state.session("s1").expect("open").version > before);
}

#[test]
fn the_queue_reads_typed() {
    let mut state = with_open_session();
    let pending = json!({"pending": [
        {"admission_id": "a1", "status": "started", "text": "satu", "input_id": "in-1"},
        {"admission_id": "a2", "status": "queued", "text": "dua"}]});
    step(&mut state, event("session.info", "s1", None, pending));
    let queue = state.session("s1").expect("open").queue();
    let ids: Vec<(&str, &str)> = queue.iter().map(|q| (q.admission_id.as_str(), q.status.as_str())).collect();
    assert_eq!(ids, [("a1", "started"), ("a2", "queued")]);
}

/// A frame with the canonical stamps: `seq` in replay epoch `e1`, the owner's authority epoch.
fn stamped(kind: &str, seq: u64, admission: Option<&str>, generation: Option<i64>, payload: Value) -> Event {
    let frame: EventFrame = serde_json::from_value(json!({"type": kind, "session_id": "s1", "seq": seq,
        "replay_epoch": "e1", "authority_epoch": 1, "admission_id": admission,
        "execution_generation": generation, "payload": payload}))
    .expect("an envelope");
    gw(GatewayEvent::Event { frame, replayed: false })
}

/// `s1` opened, its read still in flight: the read's tag.
fn opening() -> (State, Tag) {
    let mut state = State::default();
    ready(&mut state);
    let tag = call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    (state, tag)
}

#[test]
fn events_after_the_snapshot_survive_its_late_answer() {
    // The server attaches, then finishes the answer: a turn starts and asks meanwhile, and the
    // snapshot (taken before, idle and empty) arrives last.
    let (mut state, tag) = opening();
    let pending =
        json!({"pending": [{"admission_id": "a1", "status": "started", "text": "hapus", "input_id": "web-1"}]});
    step(&mut state, stamped("session.info", 11, None, Some(1), pending));
    step(&mut state, stamped("message.start", 12, Some("a1"), Some(1), json!({"turn_id": "t1"})));
    let d = json!({"text": "Saya hapus", "turn_id": "t1", "segment": 0, "offset": 0});
    step(&mut state, stamped("message.delta", 13, Some("a1"), Some(1), d));
    let ask = json!({"prompt_id": "p1", "command": "rm x", "choices": ["once", "deny"]});
    step(&mut state, stamped("approval.request", 14, Some("a1"), Some(1), ask));
    let snapshot = json!({"messages": [], "running": false, "last_sequence": 10, "replay_epoch": "e1", "prompts": []});
    let out = step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    assert_eq!(
        out.last(),
        Some(&Command::Watch { session_id: "s1".into(), profile: None, cursor: Some((10, "e1".into())) })
    );
    let open = state.session("s1").expect("open");
    assert!(open.running && open.transcript.live.is_some());
    assert_eq!(open.prompts.len(), 1, "the approval the turn waits on stays");
    assert_eq!(seen(&state), [pair("user", "hapus"), pair("Streaming", "Saya hapus")]);

    // The other order: a running snapshot, and the turn finished before its answer came.
    let (mut state, tag) = opening();
    step(&mut state, stamped("message.start", 11, Some("a1"), Some(1), json!({"turn_id": "t1"})));
    let d = |text: &str, offset: u64| json!({"text": text, "turn_id": "t1", "segment": 0, "offset": offset});
    step(&mut state, stamped("message.delta", 12, Some("a1"), Some(1), d("Halo", 0)));
    step(&mut state, stamped("message.delta", 13, Some("a1"), Some(1), d(" dunia", 4)));
    step(&mut state, stamped("message.complete", 14, Some("a1"), Some(1), json!({"text": "Halo dunia"})));
    step(&mut state, stamped("session.info", 15, None, Some(1), json!({"running": false})));
    let user = json!({"role": "user", "content": "sapa", "message_id": "a1"});
    let snapshot = json!({"messages": [user], "running": true, "last_sequence": 12, "replay_epoch": "e1",
        "pending": [{"admission_id": "a1", "status": "started"}]});
    let out = step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    let open = state.session("s1").expect("open");
    assert!(!open.running && open.transcript.live.is_none(), "not left running");
    assert_eq!(seen(&state), [pair("user", "sapa"), pair(COMPLETE_STATE, "Halo dunia")]);
    assert!(out.iter().any(|c| matches!(c, Command::Watch { .. })));
}

const COMPLETE_STATE: &str = "Complete { outcome: None }";

#[test]
fn a_queued_prompt_withdrawn_between_turns_ends_no_turn() {
    let mut state = with_open_session();
    step(&mut state, stamped("message.start", 11, Some("a1"), Some(1), json!({})));
    step(&mut state, stamped("message.complete", 12, Some("a1"), Some(1), json!({"text": "Selesai."})));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "nanti".into() });
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "in-1".into() });
    submission(&mut state, admitted("in-1", "a2"));
    // The owner withdraws it before it runs (`_refuse_head`): admission only, no execution.
    step(&mut state, stamped("message.complete", 13, Some("a2"), None, json!({"text": "", "outcome": "cancelled"})));
    assert_eq!(seen(&state), [pair(COMPLETE_STATE, "Selesai.")], "the finished reply is untouched");
    assert!(state.inputs.is_empty());
}

#[test]
fn an_earlier_executions_idle_report_does_not_end_the_turn_running_now() {
    let mut state = with_open_session();
    step(&mut state, stamped("message.start", 11, Some("a2"), Some(2), json!({"turn_id": "t2"})));
    let d = json!({"text": "Dua", "turn_id": "t2", "segment": 0, "offset": 0});
    step(&mut state, stamped("message.delta", 12, Some("a2"), Some(2), d));
    step(&mut state, stamped("approval.request", 13, Some("a2"), Some(2), json!({"prompt_id": "p2"})));
    let out = step(&mut state, stamped("session.info", 14, None, Some(1), json!({"running": false})));
    assert!(out.is_empty());
    let open = state.session("s1").expect("open");
    assert!(open.running && open.transcript.live.is_some() && open.prompts.len() == 1);
}

#[test]
fn an_earlier_gateways_events_change_nothing_after_a_switch() {
    let mut state = with_open_session();
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    // The old gateway (epoch 0) reports late: not the new one's status, not its requests.
    assert!(step(&mut state, gw(GatewayEvent::Status(Status::Ready))).is_empty());
    let sudo =
        GatewayEvent::ServerRequest { id: "r1".into(), method: "sudo".into(), params: json!({}), replayed: false };
    step(&mut state, gw(sudo));
    assert!(state.status.is_none() && state.requests.is_empty());
    list_call(&ready(&mut state), ListPage::Live);
}

#[test]
fn a_failed_read_is_tried_again_by_opening_or_reconnecting() {
    let (mut state, tag) = opening();
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("timed out")) });
    call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    assert!(step(&mut state, Event::OpenSession { session_id: "s1".into() }).is_empty(), "one read at a time");
}

#[test]
fn the_turn_ending_withdraws_its_server_requests_and_a_read_reconciles_them() {
    let mut state = with_open_session();
    let request = |id: &str| {
        gw(GatewayEvent::ServerRequest {
            id: id.into(),
            method: "sudo".into(),
            params: json!({"session_id": "s1"}),
            replayed: false,
        })
    };
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    step(&mut state, request("r1"));
    step(&mut state, event("message.complete", "s1", Some("run"), json!({"text": "ok"})));
    assert!(state.requests.is_empty());

    // A read's snapshot says which the gateway still waits on.
    let (mut state, tag) = opening();
    step(&mut state, request("r2"));
    step(&mut state, request("r3"));
    let snapshot = json!({"messages": [], "open_requests": [{"id": "r3", "method": "sudo"}]});
    step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    assert_eq!(state.requests.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r3"]);
}

#[test]
fn debug_output_carries_no_answers_drafts_or_prompts() {
    let mut state = with_open_session();
    let request = GatewayEvent::ServerRequest {
        id: "r1".into(),
        method: "sudo".into(),
        params: json!({"session_id": "s1"}),
        replayed: false,
    };
    step(&mut state, gw(request));
    let answer = Event::AnswerRequest { request_id: "r1".into(), value: json!({"password": "hunter2"}) };
    let printed = format!("{answer:?}");
    let out = step(&mut state, answer);
    let draft = Event::DraftChanged { session_id: "s1".into(), text: "rahasia kecil".into() };
    let printed = format!("{printed} {out:?} {draft:?}");
    step(&mut state, draft);
    let clarify = Event::AnswerClarify { session_id: "s1".into(), prompt_id: "q".into(), answer: "biru".into() };
    let printed = format!("{printed} {clarify:?} {state:?}");
    for secret in ["hunter2", "password", "rahasia", "biru"] {
        assert!(!printed.contains(secret), "{secret} in {printed}");
    }
}

/// `s1` open at revision 4, execution generation 8, and `tengah` listed.
fn open_for_edits() -> State {
    let mut state = State::default();
    let asked = ready(&mut state);
    answer_refresh(&mut state, &asked, vec![], vec![listed("s1", "Awal", 5.0)], None);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let tag = call_tag(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "execution_generation": 8,
        "running": false, "last_sequence": 10, "replay_epoch": "e1", "info": {"title": "Awal"}, "prompts": []});
    step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    state
}

/// The `session.mutate` the commands made: its tag and params.
fn mutate_call(commands: &[Command]) -> (Tag, Value) {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::Mutate { .. }, method: "session.mutate", params } => {
                Some((tag.clone(), params.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no session.mutate in {commands:?}"))
}

fn refusal(reason: &str, revision: i64, generation: i64) -> Failure {
    Failure {
        local: None,
        code: Some(4001),
        message: reason.into(),
        data: Some(json!({"reason": reason, "revision": revision, "execution_generation": generation})),
    }
}

fn rename(state: &mut State, title: &str, request_id: &str) -> Vec<Command> {
    step(state, Event::RenameSession { session_id: "s1".into(), title: title.into(), request_id: request_id.into() })
}

fn edit_state(state: &State) -> Option<EditState> {
    state.session("s1").and_then(|o| o.edit.as_ref()).map(|e| e.state.clone())
}

#[test]
fn a_rename_is_fenced_by_the_revision_and_lands_in_the_session_and_the_list() {
    let mut state = open_for_edits();
    let out = rename(&mut state, "Judul baru", "req-1");
    let (tag, params) = mutate_call(&out);
    assert_eq!(
        params,
        json!({"session_id": "s1", "request_id": "req-1", "expected_revision": 4, "operation": "rename",
            "payload": {"title": "Judul baru"}}),
        "a metadata edit fences the revision, not the generation"
    );
    assert_eq!(edit_state(&state), Some(EditState::Working));
    step(
        &mut state,
        Event::Answered { tag, result: Ok(json!({"operation": "rename", "session_id": "s1", "revision": 5})) },
    );
    let open = state.session("s1").expect("open");
    assert_eq!((open.title(), open.revision, open.edit.is_none()), (Some("Judul baru"), Some(5), true));
    assert_eq!(state.sessions.row("s1").map(|r| r.title.as_str()), Some("Judul baru"));
}

#[test]
fn an_edit_whose_answer_is_unknown_is_retried_as_the_same_request_until_something_supersedes_it() {
    let mut state = open_for_edits();
    let (tag, first) = mutate_call(&rename(&mut state, "Judul", "req-1"));
    // The connection dropped: no answer. Whether it applied is unknown.
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("the connection dropped")) });
    assert!(matches!(edit_state(&state), Some(EditState::Failed(_))));
    // The user asks again at once: the owner sees an exact retry, whatever id the app made.
    let (tag, again) = mutate_call(&rename(&mut state, "Judul", "req-2"));
    assert_eq!(again, first, "same request id, same revision");
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("dropped again")) });

    // Another client's edit lands meanwhile (a newer revision): the old request can only be
    // refused or already applied, and replaying its id would return a stale receipt.
    step(&mut state, event("session.updated", "s1", None, json!({"revision": 6, "title": "Lain"})));
    let (_, fresh) = mutate_call(&rename(&mut state, "Judul", "req-3"));
    assert_eq!((fresh["request_id"].as_str(), fresh["expected_revision"].as_i64()), (Some("req-3"), Some(6)));
}

#[test]
fn only_the_very_next_edit_may_retry_an_ambiguous_one() {
    let mut state = open_for_edits();
    // A is sent and its answer is lost; B is a different edit and applies; then A is asked again.
    let (tag_a, a) = mutate_call(&rename(&mut state, "A", "req-a"));
    step(&mut state, Event::Answered { tag: tag_a, result: Err(Failure::new("dropped")) });
    let (tag_b, _) = mutate_call(&rename(&mut state, "B", "req-b"));
    step(
        &mut state,
        Event::Answered { tag: tag_b, result: Ok(json!({"operation": "rename", "session_id": "s1", "revision": 5})) },
    );
    let (_, again) = mutate_call(&rename(&mut state, "A", "req-a2"));
    assert_ne!(again["request_id"], a["request_id"], "the owner would answer the old receipt and write nothing");
    assert_eq!((again["request_id"].as_str(), again["expected_revision"].as_i64()), (Some("req-a2"), Some(5)));
}

#[test]
fn the_receipt_is_what_the_session_adopts() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&rename(&mut state, "  Judul   rapi ", "req-1"));
    let receipt = json!({"operation": "rename", "session_id": "s1", "revision": 5, "title": "Judul rapi",
        "execution_generation": 9});
    step(&mut state, Event::Answered { tag, result: Ok(receipt) });
    let open = state.session("s1").expect("open");
    assert_eq!((open.title(), open.execution_generation), (Some("Judul rapi"), Some(9)));
    assert_eq!(state.sessions.row("s1").map(|r| r.title.as_str()), Some("Judul rapi"));
}

#[test]
fn a_refused_rename_adopts_the_fences_the_owner_names_and_is_not_applied_again_by_itself() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&rename(&mut state, "Judul", "req-1"));
    let out = step(&mut state, Event::Answered { tag, result: Err(refusal("revision_conflict", 7, 9)) });
    assert!(out.is_empty(), "a rename is never retried for the user: it could overwrite another client's edit");
    let open = state.session("s1").expect("open");
    assert_eq!((open.revision, open.execution_generation), (Some(7), Some(9)));
    let Some(EditState::Failed(why)) = edit_state(&state) else { panic!("{:?}", open.edit) };
    assert!(why.english().contains("changed somewhere else"), "{why:?}");
    assert_eq!(why.name(), Some("edit.revision_conflict"), "a sentence of ours, said in the user's language");
    // The next attempt is a new request at the revision the owner named.
    let (_, next) = mutate_call(&rename(&mut state, "Judul", "req-2"));
    assert_eq!((next["request_id"].as_str(), next["expected_revision"].as_i64()), (Some("req-2"), Some(7)));
    // An older refusal arriving late never moves the fences back.
    let (tag, _) = mutate_call(&rename(&mut state, "Judul", "req-2"));
    step(&mut state, Event::Answered { tag, result: Err(refusal("revision_conflict", 3, 1)) });
    assert_eq!(state.session("s1").map(|o| o.revision), Some(Some(7)));
}

#[test]
fn archiving_removes_the_row_and_an_unarchive_leaves_the_list_to_the_next_refresh() {
    let mut state = open_for_edits();
    let out =
        step(&mut state, Event::ArchiveSession { session_id: "s1".into(), archived: true, request_id: "a-1".into() });
    let (tag, params) = mutate_call(&out);
    assert_eq!((params["operation"].as_str(), &params["payload"]), (Some("archive"), &json!({"archived": true})));
    step(
        &mut state,
        Event::Answered { tag, result: Ok(json!({"operation": "archive", "session_id": "s1", "revision": 5})) },
    );
    assert!(state.sessions.row("s1").is_none());
}

#[test]
fn an_edit_needs_a_session_that_has_been_read() {
    let mut state = State::default();
    ready(&mut state);
    step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let out = rename(&mut state, "Judul", "req-1");
    assert!(out.is_empty(), "no revision to fence yet: {out:?}");
    assert!(matches!(edit_state(&state), Some(EditState::Failed(why)) if why.name() == Some("edit.loading")));
    // The model also needs the execution generation.
    let mut state = open_for_edits();
    state.open.get_mut("s1").expect("open").execution_generation = None;
    let pick = Event::SelectModel {
        session_id: "s1".into(),
        model: "m".into(),
        provider: "p".into(),
        request_id: "m-1".into(),
    };
    assert!(step(&mut state, pick).is_empty());
    assert!(matches!(edit_state(&state), Some(EditState::Failed(_))));
}

fn pick(state: &mut State, model: &str, id: &str) -> Vec<Command> {
    let event = Event::SelectModel {
        session_id: "s1".into(),
        model: model.into(),
        provider: "anthropic".into(),
        request_id: id.into(),
    };
    step(state, event)
}

#[test]
fn a_model_pick_fences_the_generation_too_and_is_retried_once_at_fresh_fences() {
    let mut state = open_for_edits();
    let (tag, params) = mutate_call(&pick(&mut state, "claude-x", "m-1"));
    assert_eq!(params["expected_generation"], 8);
    assert_eq!(params["payload"], json!({"model": "claude-x", "provider": "anthropic"}));
    // The owner moved on: it names its fences, and re-applying the same model is harmless.
    let out = step(&mut state, Event::Answered { tag, result: Err(refusal("stale_generation", 6, 9)) });
    let (retry_tag, retry) = mutate_call(&out);
    assert_eq!(
        (retry["request_id"].as_str(), retry["expected_revision"].as_i64(), retry["expected_generation"].as_i64()),
        (Some("m-1-retry"), Some(6), Some(9))
    );
    assert_eq!(edit_state(&state), Some(EditState::Working));
    // Refused again: no loop.
    let out = step(&mut state, Event::Answered { tag: retry_tag, result: Err(refusal("stale_generation", 7, 10)) });
    assert!(out.is_empty());
    assert!(matches!(edit_state(&state), Some(EditState::Failed(_))));
}

#[test]
fn a_guarded_model_asks_first_and_only_the_users_confirmation_applies_it() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&pick(&mut state, "claude-big", "m-1"));
    let ask = json!({"status": "confirmation_required", "confirm_required": true, "confirm": "tok-abc",
        "target_model": "claude-big", "target_provider": "anthropic", "confirm_message": "This model costs more.",
        "warnings": [{"kind": "cost", "title": "Costs more", "message": "10x"}], "revision": 4});
    step(&mut state, Event::Answered { tag, result: Ok(ask.clone()) });
    let open = state.session("s1").expect("open");
    let confirm = open.model_confirm.as_ref().expect("asks");
    assert_eq!((confirm.model.as_str(), confirm.message.as_str()), ("claude-big", "This model costs more."));
    assert_eq!(confirm.warnings, [("cost".to_owned(), "Costs more".to_owned())]);
    assert!(open.edit.is_none(), "nothing was applied, nothing is pending");
    assert!(open.info.get("model").is_none());
    assert!(!format!("{confirm:?} {state:?}").contains("tok-abc"), "the token never prints");

    // The user confirms: the same target, with the owner's token, as a new request.
    let out = step(&mut state, Event::ConfirmModel { session_id: "s1".into(), request_id: "m-2".into() });
    let (tag, params) = mutate_call(&out);
    assert_eq!(params["payload"], json!({"model": "claude-big", "provider": "anthropic", "confirm": "tok-abc"}));
    assert_eq!(params["request_id"], "m-2");
    assert!(!format!("{out:?}").contains("tok-abc"), "nor in a command's Debug");
    step(
        &mut state,
        Event::Answered { tag, result: Ok(json!({"operation": "model", "session_id": "s1", "revision": 5})) },
    );
    let open = state.session("s1").expect("open");
    assert_eq!(open.info["model"], "claude-big");
    assert!(open.model_confirm.is_none() && open.edit.is_none());

    // Declining keeps the model: nothing was applied, so nothing is undone.
    let (tag, _) = mutate_call(&pick(&mut state, "claude-big", "m-3"));
    step(&mut state, Event::Answered { tag, result: Ok(ask.clone()) });
    step(&mut state, Event::DeclineModel { session_id: "s1".into() });
    assert!(state.session("s1").expect("open").model_confirm.is_none());

    // A confirmation the gateway answers with another request to confirm is a failure.
    let (tag, _) = mutate_call(&pick(&mut state, "claude-big", "m-4"));
    step(&mut state, Event::Answered { tag, result: Ok(ask.clone()) });
    let (tag, _) =
        mutate_call(&step(&mut state, Event::ConfirmModel { session_id: "s1".into(), request_id: "m-5".into() }));
    step(&mut state, Event::Answered { tag, result: Ok(ask) });
    let open = state.session("s1").expect("open");
    assert!(open.model_confirm.is_none(), "never a loop");
    assert!(
        matches!(&open.edit, Some(e) if matches!(&e.state, EditState::Failed(why) if why.name() == Some("edit.confirm_again")))
    );
}

#[test]
fn a_pick_made_during_a_turn_is_said_to_wait_for_the_next_one() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&pick(&mut state, "claude-x", "m-1"));
    let answer = json!({"operation": "model", "session_id": "s1", "status": "deferred", "revision": 5});
    step(&mut state, Event::Answered { tag, result: Ok(answer) });
    let open = state.session("s1").expect("open");
    assert!(
        matches!(&open.edit, Some(e) if matches!(&e.state, EditState::Deferred(note) if note.name() == Some("edit.deferred") && note.english().contains("claude-x")))
    );
    assert!(open.info.get("model").is_none(), "the model in use has not changed");
    step(&mut state, Event::DismissEdit { session_id: "s1".into() });
    assert!(state.session("s1").expect("open").edit.is_none());
}

#[test]
fn the_model_catalog_is_typed_and_a_failed_read_keeps_what_was_read() {
    let mut state = State::default();
    ready(&mut state);
    let out = step(&mut state, Event::LoadModelOptions { session_id: Some("s1".into()) });
    let Command::Call { tag, method: "model.options", params } = &out[0] else { panic!("{out:?}") };
    assert_eq!(params, &json!({"session_id": "s1"}));
    let catalog = json!({"model": "m1", "provider": "p1", "providers": [
        {"slug": "p1", "name": "Provider 1", "models": ["m1", "m2"], "is_current": true}]});
    step(&mut state, Event::Answered { tag: tag.clone(), result: Ok(catalog) });
    let options = state.models.options.as_ref().expect("read");
    assert_eq!(
        (options.model.as_deref(), options.providers[0].models.as_deref()),
        (Some("m1"), Some(&["m1".to_owned(), "m2".to_owned()][..]))
    );

    let out = step(&mut state, Event::LoadModelOptions { session_id: None });
    let Command::Call { tag, .. } = &out[0] else { panic!("{out:?}") };
    step(&mut state, Event::Answered { tag: tag.clone(), result: Err(Failure::new("busy")) });
    assert_eq!(
        (state.models.error.as_ref().map(hermes_text::Text::english).as_deref(), state.models.options.is_some()),
        (Some("busy"), true)
    );
}

#[test]
fn a_pick_made_during_a_turn_is_decided_at_the_boundary_and_the_outcome_reaches_the_user() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&pick(&mut state, "claude-big", "m-1"));
    step(
        &mut state,
        Event::Answered {
            tag,
            result: Ok(json!({"operation": "model", "session_id": "s1", "status": "deferred", "revision": 5})),
        },
    );
    assert!(matches!(edit_state(&state), Some(EditState::Deferred(_))));
    // At the boundary the gateway asks (a guarded target), through a session.updated.
    let ask = json!({"revision": 6, "operation": "model", "status": "confirmation_required", "confirm": "tok-late",
        "payload": {"model": "claude-big", "provider": "anthropic"}, "target_model": "claude-big-2025",
        "target_provider": "anthropic", "confirm_message": "Costs more.", "committed_model": "claude-sonnet"});
    step(&mut state, event("session.updated", "s1", None, ask));
    let open = state.session("s1").expect("open");
    assert!(open.edit.is_none(), "the promise to use it next turn is replaced by the question");
    let confirm = open.model_confirm.as_ref().expect("asks");
    assert_eq!((confirm.model.as_str(), confirm.message.as_str()), ("claude-big-2025", "Costs more."));
    // Confirming resends the user's own pick with the owner's token (not the resolved name).
    let out = step(&mut state, Event::ConfirmModel { session_id: "s1".into(), request_id: "m-2".into() });
    let (_, params) = mutate_call(&out);
    assert_eq!(params["payload"], json!({"model": "claude-big", "provider": "anthropic", "confirm": "tok-late"}));

    // A refused pick says so.
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&pick(&mut state, "claude-x", "m-1"));
    step(
        &mut state,
        Event::Answered {
            tag,
            result: Ok(json!({"operation": "model", "session_id": "s1", "status": "deferred", "revision": 5})),
        },
    );
    let refused = json!({"revision": 6, "operation": "model", "status": "refused", "reason": "no_credentials",
        "target_model": "claude-x", "model": "claude-sonnet"});
    step(&mut state, event("session.updated", "s1", None, refused));
    assert!(
        matches!(edit_state(&state), Some(EditState::Failed(why)) if why.name() == Some("edit.model_refused") && why.english().contains("claude-x") && why.english().contains("no_credentials"))
    );
}

#[test]
fn a_newer_pick_is_not_undone_by_the_answers_to_an_older_one() {
    let mut state = open_for_edits();
    let (tag_a, _) = mutate_call(&pick(&mut state, "model-a", "m-a"));
    let (_tag_b, _) = mutate_call(&pick(&mut state, "model-b", "m-b"));
    // A is refused at old fences: it must not retry (B replaced it) nor clobber B's state.
    let out = step(&mut state, Event::Answered { tag: tag_a, result: Err(refusal("stale_generation", 6, 9)) });
    assert!(out.is_empty());
    assert_eq!(edit_state(&state), Some(EditState::Working));
    // A guarded answer for A would ask to confirm the older pick: ignored, B is the one on screen.
    let ask = json!({"status": "confirmation_required", "confirm": "t", "target_model": "model-a", "target_provider": "anthropic"});
    let (tag_a, _) = mutate_call(&pick(&mut state, "model-a", "m-a2"));
    let (tag_b, _) = mutate_call(&pick(&mut state, "model-b", "m-b2"));
    step(&mut state, Event::Answered { tag: tag_a, result: Ok(ask) });
    assert!(state.session("s1").is_some_and(|o| o.model_confirm.is_none()));
    assert_eq!(edit_state(&state), Some(EditState::Working));
    step(
        &mut state,
        Event::Answered { tag: tag_b, result: Ok(json!({"operation": "model", "session_id": "s1", "revision": 7})) },
    );
    assert!(state.session("s1").is_some_and(|o| o.edit.is_none()));
}

#[test]
fn the_confirmation_token_never_prints_not_even_through_an_open_session() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&pick(&mut state, "claude-big", "m-1"));
    let ask = json!({"status": "confirmation_required", "confirm": "tok-secret", "target_model": "claude-big",
        "target_provider": "anthropic", "confirm_message": "x"});
    step(&mut state, Event::Answered { tag, result: Ok(ask) });
    step(&mut state, Event::ConfirmModel { session_id: "s1".into(), request_id: "m-2".into() });
    let open = state.session("s1").expect("open");
    let printed = format!("{open:?}");
    assert!(!printed.contains("tok-secret"), "{printed}");
}

#[test]
fn a_session_that_went_away_or_was_renamed_stays_that_way_after_the_next_merge() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let stored = vec![listed("a", "A", 3.0), listed("b", "B", 2.0), listed("c", "C", 1.0)];
    answer_refresh(&mut state, &asked, vec![], stored, Some("more"));
    // `a` is open and renamed elsewhere; `b` is deleted.
    let read = step(&mut state, Event::OpenSession { session_id: "a".into() });
    let snapshot = json!({"session_id": "a", "messages": [], "revision": 2, "info": {}, "prompts": []});
    step(&mut state, Event::Answered { tag: call_tag(&read, "session.resume"), result: Ok(snapshot) });
    step(&mut state, event("session.updated", "a", None, json!({"revision": 3, "title": "Nama baru"})));
    step(&mut state, gw(GatewayEvent::SessionGone { session_id: "b".into() }));
    // The next page arrives: the merge is rebuilt from what was read, and must not undo either.
    let out = step(&mut state, Event::LoadMoreSessions);
    let (tag, _) = list_call(&out, ListPage::More);
    step(
        &mut state,
        Event::Answered { tag, result: Ok(json!({"sessions": [listed("d", "D", 0.5)], "next_cursor": null})) },
    );
    let ids: Vec<&str> = state.sessions.rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(ids, ["a", "c", "d"]);
    assert_eq!(state.sessions.row("a").map(|r| r.title.as_str()), Some("Nama baru"));
}

#[test]
fn the_list_counts_as_read_only_when_both_listings_answered_and_says_what_failed() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let (live, _) = list_call(&asked, ListPage::Live);
    let (first, _) = list_call(&asked, ListPage::First);
    step(&mut state, Event::Answered { tag: live, result: Ok(json!({"sessions": []})) });
    assert!(!state.sessions.loaded, "the stored page is still to come: not 'no sessions yet'");
    step(&mut state, Event::Answered { tag: first, result: Err(Failure::new("busy")) });
    assert!(state.sessions.loaded && state.sessions.rows.is_empty());
    assert_eq!(
        (state.sessions.error.as_ref().map(hermes_text::Text::english).as_deref(), state.sessions.error_is_more),
        (Some("busy"), false)
    );

    // A failed next page is said as that, and the next good one clears it.
    let out = step(&mut state, Event::RefreshSessions);
    answer_refresh(&mut state, &out, vec![], vec![listed("a", "A", 1.0)], Some("c"));
    let out = step(&mut state, Event::LoadMoreSessions);
    let (tag, _) = list_call(&out, ListPage::More);
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("timed out")) });
    assert_eq!(
        (state.sessions.error.as_ref().map(hermes_text::Text::english).as_deref(), state.sessions.error_is_more),
        (Some("timed out"), true)
    );
    let out = step(&mut state, Event::LoadMoreSessions);
    let (tag, _) = list_call(&out, ListPage::More);
    step(&mut state, Event::Answered { tag, result: Ok(json!({"sessions": [listed("b", "B", 0.5)]})) });
    assert_eq!(state.sessions.error, None);
}

#[test]
fn the_list_shows_conversations_not_empty_sessions_or_cron_runs() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let mut empty = listed("kosong", "Kosong", 5.0);
    empty["message_count"] = json!(0);
    let mut cron = listed("cron", "Job malam", 6.0);
    cron["source"] = json!("cron");
    let mut fresh = session_row("baru");
    fresh["message_count"] = json!(0);
    answer_refresh(&mut state, &asked, vec![fresh], vec![listed("a", "A", 1.0), empty, cron], None);
    let ids: Vec<&str> = state.sessions.rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(ids, ["a", "baru"], "a session open in the gateway is listed even before its first message");
}

#[test]
fn a_refresh_never_shortens_the_list_and_a_page_asked_during_it_is_read_after_it() {
    let mut state = State::default();
    let asked = ready(&mut state);
    let first: Vec<Value> = (0..40).map(|i| listed(&format!("s{i}"), "t", 1000.0 - f64::from(i))).collect();
    answer_refresh(&mut state, &asked, vec![], first, Some("c1"));
    // Load 250 rows in pages of 40 (the last 10 short of the sixth page).
    let mut at = 40;
    while state.sessions.more {
        let out = step(&mut state, Event::LoadMoreSessions);
        let (tag, _) = list_call(&out, ListPage::More);
        let n = (250 - at).min(40);
        let page: Vec<Value> = (at..at + n).map(|i| listed(&format!("s{i}"), "t", 1000.0 - i as f64)).collect();
        at += n;
        let next = (at < 250).then(|| format!("c{at}"));
        step(&mut state, Event::Answered { tag, result: Ok(json!({"sessions": page, "next_cursor": next})) });
    }
    assert_eq!(state.sessions.rows.len(), 250);
    // A change: the refresh reads one gateway page (200), the rows past it stay.
    let out = step(&mut state, event("sessions.changed", "", None, json!({})));
    let (_, params) = list_call(&out, ListPage::First);
    assert_eq!(params["limit"], 200);
    let page: Vec<Value> = (0..200).map(|i| listed(&format!("s{i}"), "t", 1000.0 - f64::from(i))).collect();
    answer_refresh(&mut state, &out, vec![], page, Some("c200"));
    assert_eq!(state.sessions.rows.len(), 250, "the rows past the window stay");
    assert!(!state.sessions.more, "and the list still ends where it did");

    // The next page is asked for while a refresh is in flight: not lost, read right after.
    let mut state = State::default();
    let asked = ready(&mut state);
    answer_refresh(&mut state, &asked, vec![], vec![listed("a", "A", 1.0)], Some("c1"));
    let out = step(&mut state, event("sessions.changed", "", None, json!({})));
    assert!(step(&mut state, Event::LoadMoreSessions).is_empty());
    let after = answer_refresh(&mut state, &out, vec![], vec![listed("a", "A", 1.0)], Some("c1"));
    list_call(&after, ListPage::More);
    // And a page in flight when the refresh starts is asked again after it.
    let mut state = State::default();
    let asked = ready(&mut state);
    answer_refresh(&mut state, &asked, vec![], vec![listed("a", "A", 1.0)], Some("c1"));
    step(&mut state, Event::LoadMoreSessions);
    let out = step(&mut state, event("sessions.changed", "", None, json!({})));
    let after = answer_refresh(&mut state, &out, vec![], vec![listed("a", "A", 1.0)], Some("c1"));
    list_call(&after, ListPage::More);
}

// ── the composer: busy input, controls, completion, attachments ─────────────

use crate::composer::{AttachItem, AttachKind, AttachState, BusyLoad, CompletionKind, Held, Source};

/// `s1` open with a turn running (execution generation 3) and its busy mode `mode`.
fn running_with(mode: &str) -> State {
    let mut state = with_open_session();
    let epoch = state.epoch();
    let tag = Tag::BusyMode { epoch, session_id: "s1".into() };
    step(&mut state, Event::Answered { tag, result: Ok(json!({"key": "busy", "value": mode})) });
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    assert!(state.session("s1").is_some_and(|o| o.running && o.execution_generation == Some(3)));
    state
}

fn draft(state: &mut State, text: &str) {
    step(state, Event::DraftChanged { session_id: "s1".into(), text: text.into() });
}

fn send(state: &mut State, input: &str) -> Vec<Command> {
    step(state, Event::Send { session_id: "s1".into(), input_id: input.into() })
}

fn call(commands: &[Command], method: &str) -> Value {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { method: m, params, .. } if *m == method => Some(params.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {method} in {commands:?}"))
}

fn submits(commands: &[Command]) -> Vec<Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Submit { params, .. } => Some(params.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_prompt_sent_while_a_turn_runs_does_what_the_sessions_busy_mode_says() {
    // interrupt (the desktop default): redirect the running turn, fenced by its generation.
    let mut state = running_with("interrupt");
    draft(&mut state, "  lebih singkat ");
    let out = send(&mut state, "in-1");
    assert_eq!(
        call(&out, "session.redirect"),
        json!({"session_id": "s1", "text": "lebih singkat", "execution_generation": 3})
    );
    assert!(submits(&out).is_empty() && !state.drafts.contains_key("s1"));

    // steer: at the next tool boundary.
    let mut state = running_with("steer");
    draft(&mut state, "pakai bahasa Indonesia");
    let out = send(&mut state, "in-1");
    assert_eq!(call(&out, "session.steer")["execution_generation"], 3);

    // queue: admitted behind the turn.
    let mut state = running_with("queue");
    draft(&mut state, "nanti");
    let out = send(&mut state, "in-1");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "nanti", "queued": true})]);

    // The buttons override the mode.
    let mut state = running_with("interrupt");
    draft(&mut state, "a");
    let out = step(&mut state, Event::SendQueued { session_id: "s1".into(), input_id: "in-1".into() });
    assert_eq!(submits(&out).len(), 1);
    draft(&mut state, "b");
    let out = step(&mut state, Event::Steer { session_id: "s1".into(), input_id: "in-2".into() });
    call(&out, "session.steer");
}

#[test]
fn an_unknown_busy_mode_never_becomes_an_interrupt() {
    let mut state = with_open_session();
    state.busy_modes.clear();
    step(&mut state, event("message.start", "s1", Some("run"), json!({})));
    draft(&mut state, "halo");
    let out = send(&mut state, "in-1");
    // Nothing is sent and the draft stays; the mode is asked for, once.
    assert!(submits(&out).is_empty());
    assert_eq!(call(&out, "config.get"), json!({"key": "busy", "session_id": "s1"}));
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("halo"));
    assert_eq!(crate::composer::held(&state, "s1"), Some(Held::BusyMode));
    assert!(send(&mut state, "in-1").is_empty(), "asked once while the answer is awaited");
    // A gateway without the setting: queue, never interrupt.
    let epoch = state.epoch();
    let tag = Tag::BusyMode { epoch, session_id: "s1".into() };
    step(
        &mut state,
        Event::Answered {
            tag,
            result: Err(Failure { code: Some(-32601), message: "no".into(), data: None, local: None }),
        },
    );
    assert_eq!(state.busy_modes.get("s1"), Some(&BusyLoad::Loaded(crate::composer::BusyMode::Queue)));
    assert_eq!(submits(&send(&mut state, "in-1")).len(), 1);
}

#[test]
fn an_idle_send_is_a_plain_submit_and_a_prompt_or_request_waiting_forces_the_queue() {
    let mut state = with_open_session();
    draft(&mut state, "halo");
    let out = send(&mut state, "in-1");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "halo"})]);

    // An approval waits for an answer: typed text cannot be it, so even `interrupt` queues.
    let mut state = running_with("interrupt");
    step(&mut state, event("approval.request", "s1", Some("run"), json!({"prompt_id": "p1", "command": "ls"})));
    draft(&mut state, "sambil menunggu");
    let out = send(&mut state, "in-1");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "sambil menunggu", "queued": true})]);
}

#[test]
fn a_steer_that_was_not_delivered_is_queued_and_one_that_may_have_been_is_never_resent() {
    let tag = |state: &State| Tag::Steer {
        epoch: state.epoch(),
        session_id: "s1".into(),
        input_id: "in-1".into(),
        text: "lebih singkat".into(),
        mode: crate::composer::BusyMode::Steer,
    };
    let rows = |state: &State| state.session("s1").map(|o| o.transcript.rows.len()).unwrap_or(0);
    let answer = |state: &mut State, result: Result<Value, Failure>| {
        let tag = tag(state);
        step(state, Event::Answered { tag, result })
    };

    // Accepted: a note, nothing else.
    let mut state = running_with("steer");
    let before = rows(&state);
    let out = answer(&mut state, Ok(json!({"status": "queued", "text": "lebih singkat"})));
    assert!(out.is_empty() && rows(&state) == before + 1);

    // No agent was live: it is a new prompt, queued.
    let mut state = running_with("steer");
    let out = answer(&mut state, Ok(json!({"status": "rejected", "delivered": false})));
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "lebih singkat", "queued": true})]);

    // Refused as not delivered (the generation moved): queued too.
    let mut state = running_with("steer");
    let stale = Failure {
        code: Some(4001),
        message: "stale".into(),
        data: Some(json!({"reason": "stale_generation"})),
        local: None,
    };
    assert_eq!(submits(&answer(&mut state, Err(stale))).len(), 1);

    // `rejected` without `delivered: false` may follow delivery: noted, never resent.
    let mut state = running_with("steer");
    let out = answer(&mut state, Ok(json!({"status": "rejected"})));
    assert!(out.is_empty());
    assert!(!state.drafts.contains_key("s1"));

    // Any other failure gives the words back and says why.
    let mut state = running_with("steer");
    let out = answer(&mut state, Err(Failure::new("not connected")));
    assert!(out.is_empty());
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("lebih singkat"));
    assert_eq!(
        state.session("s1").and_then(|o| o.control_error.as_ref()).map(hermes_text::Text::english).as_deref(),
        Some("not connected")
    );
}

#[test]
fn stopping_cancelling_and_discarding_fence_on_the_generation_the_model_tracked() {
    let mut state = running_with("queue");
    let out = step(&mut state, Event::Interrupt { session_id: "s1".into() });
    assert_eq!(call(&out, "session.interrupt"), json!({"session_id": "s1", "execution_generation": 3}));
    let tag = call_tag(&out, "session.interrupt");
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("not connected")) });
    assert_eq!(
        state.session("s1").and_then(|o| o.control_error.as_ref()).map(hermes_text::Text::english).as_deref(),
        Some("not connected")
    );

    // Nothing runs: nothing to stop. And the generation is never invented.
    let mut idle = with_open_session();
    assert!(step(&mut idle, Event::Interrupt { session_id: "s1".into() }).is_empty());

    // A queued prompt withdrawn: gone from the queue once the gateway agrees.
    let mut state = running_with("queue");
    draft(&mut state, "antre");
    send(&mut state, "in-1");
    submission(&mut state, admitted("in-1", "adm-q"));
    let out = step(&mut state, Event::CancelQueued { session_id: "s1".into(), admission_id: "adm-q".into() });
    assert_eq!(call(&out, "prompt.cancel"), json!({"session_id": "s1", "admission_id": "adm-q"}));
    let tag = call_tag(&out, "prompt.cancel");
    step(&mut state, Event::Answered { tag, result: Ok(json!({"status": "terminal", "outcome": "cancelled"})) });
    assert!(seen(&state).is_empty() && state.inputs.is_empty());

    // A lost turn is discarded with the lost row's own generation.
    let mut state = running_with("queue");
    step(
        &mut state,
        event(
            "session.info",
            "s1",
            None,
            json!({"pending": [{"admission_id": "adm-lost", "status": "unknown", "text": "x", "execution_generation": 9}]}),
        ),
    );
    let out = step(&mut state, Event::ResolveUnknown { session_id: "s1".into(), admission_id: "adm-lost".into() });
    assert_eq!(call(&out, "prompt.resolve_unknown")["execution_generation"], 9);
}

#[test]
fn completion_asks_one_at_a_time_shows_only_the_latest_and_forgets_what_was_closed() {
    let mut state = with_open_session();
    let ask = |state: &mut State, q: &str| {
        step(state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: q.into() })
    };
    let first = ask(&mut state, "/h");
    assert_eq!(call(&first, "complete.slash"), json!({"text": "/h", "session_id": "s1"}));
    // Typing on: the newer query waits for the one in flight.
    assert!(ask(&mut state, "/he").is_empty() && ask(&mut state, "/hel").is_empty());
    let items = |names: &[&str]| json!({"items": names.iter().map(|n| json!({"text": n, "display": format!("/{n}")})).collect::<Vec<_>>()});
    let next =
        step(&mut state, Event::Answered { tag: call_tag(&first, "complete.slash"), result: Ok(items(&["help"])) });
    // Only the newest wanted query goes out, and the popover keeps the old list meanwhile.
    assert_eq!(call(&next, "complete.slash")["text"], "/hel");
    let completion = state.composers["s1"].completion.clone().expect("open");
    assert!(completion.loading && completion.items.len() == 1);
    step(&mut state, Event::Answered { tag: call_tag(&next, "complete.slash"), result: Ok(items(&["help", "hello"])) });
    let completion = state.composers["s1"].completion.clone().expect("open");
    assert!(!completion.loading && completion.query == "/hel" && completion.items.len() == 2);

    // Closed while a request is out: its late answer shows nothing.
    let out = ask(&mut state, "/x");
    step(&mut state, Event::CloseCompletion { session_id: "s1".into() });
    step(&mut state, Event::Answered { tag: call_tag(&out, "complete.slash"), result: Ok(items(&["x"])) });
    assert!(state.composers["s1"].completion.is_none());

    // Advisory: a failure shows an empty list, not an error.
    let out =
        step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Path, query: "@fi".into() });
    assert_eq!(call(&out, "complete.path"), json!({"word": "@fi", "session_id": "s1"}));
    step(&mut state, Event::Answered { tag: call_tag(&out, "complete.path"), result: Err(Failure::new("nope")) });
    assert!(state.composers["s1"].completion.as_ref().is_some_and(|c| c.items.is_empty() && !c.loading));
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn attach(state: &mut State, id: &str, source: Source) -> Vec<Command> {
    step(state, Event::Attach { session_id: "s1".into(), items: vec![AttachItem { id: id.into(), source }] })
}

fn attachment(state: &State, id: &str) -> crate::composer::Attachment {
    state.composers["s1"].attachments.iter().find(|a| a.id == id).cloned().expect("attached")
}

#[test]
fn an_image_is_read_staged_and_rides_in_the_prompts_attachments() {
    let mut state = with_open_session();
    let out = attach(&mut state, "a1", Source::Path("/Users/me/Desktop/titik.PNG".into()));
    assert!(
        matches!(&out[..], [Command::ReadFile { id, max_bytes, .. }] if id == "a1" && *max_bytes == 25 * 1024 * 1024)
    );
    assert_eq!(attachment(&state, "a1").state, AttachState::Reading);
    assert_eq!(crate::composer::held(&state, "s1"), Some(Held::Attachments));

    let read = Event::FileRead {
        session_id: "s1".into(),
        id: "a1".into(),
        result: Ok(crate::composer::FileData { name: "titik.PNG".into(), bytes: PNG.to_vec() }),
    };
    let out = step(&mut state, read);
    let params = call(&out, "image.attach_bytes");
    assert_eq!(params["filename"], "titik.PNG");
    assert!(params["content_base64"].as_str().is_some_and(|b| b.starts_with("iVBORw0KGgo")));
    // Held while staging: a send does nothing yet.
    draft(&mut state, "lihat ini");
    assert!(send(&mut state, "in-1").is_empty());

    let tag = call_tag(&out, "image.attach_bytes");
    let staged = json!({"attached": true, "path": "/h/cache/images/up_1.png", "mime": "image/png", "name": "up_1.png"});
    step(&mut state, Event::Answered { tag, result: Ok(staged) });
    assert_eq!(attachment(&state, "a1").state, AttachState::Ready);
    let out = send(&mut state, "in-1");
    assert_eq!(
        submits(&out),
        [
            json!({"session_id": "s1", "text": "lihat ini", "attachments": [{"path": "/h/cache/images/up_1.png", "mime": "image/png"}]})
        ]
    );
    assert!(state.composers["s1"].attachments.is_empty(), "sent attachments leave the composer");

    // An image alone gets the question Electron asks.
    let out = attach(&mut state, "a2", Source::Bytes { name: "paste.png".into(), bytes: PNG.to_vec() });
    let tag = call_tag(&out, "image.attach_bytes");
    let staged = json!({"attached": true, "path": "/p.png", "mime": "image/png"});
    step(&mut state, Event::Answered { tag, result: Ok(staged) });
    let out = send(&mut state, "in-2");
    assert_eq!(submits(&out)[0]["text"], "What do you see in this image?");
}

#[test]
fn a_file_is_attached_by_path_here_and_by_its_bytes_for_a_gateway_elsewhere() {
    // The gateway runs on this computer: it reads the path itself.
    let mut state = with_open_session();
    let out = attach(&mut state, "f1", Source::Path("/Users/me/catatan.txt".into()));
    assert_eq!(
        call(&out, "file.attach"),
        json!({"session_id": "s1", "path": "/Users/me/catatan.txt", "name": "catatan.txt"})
    );
    let tag = call_tag(&out, "file.attach");
    step(&mut state, Event::Answered { tag, result: Ok(json!({"attached": true, "ref_text": "@file:catatan.txt"})) });
    draft(&mut state, "ringkas");
    assert_eq!(submits(&send(&mut state, "in-1")), [json!({"session_id": "s1", "text": "@file:catatan.txt ringkas"})]);

    // A VPS cannot read this computer's disk: the bytes go as a data URL.
    let mut state = with_open_session();
    state.connections =
        vec![Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None }];
    state.active_connection = Some("vps".into());
    let out = attach(&mut state, "f1", Source::Path("/Users/me/catatan.txt".into()));
    assert!(matches!(&out[..], [Command::ReadFile { max_bytes, .. }] if *max_bytes == 16 * 1024 * 1024));
    let read = Event::FileRead {
        session_id: "s1".into(),
        id: "f1".into(),
        result: Ok(crate::composer::FileData { name: "catatan.txt".into(), bytes: b"halo".to_vec() }),
    };
    let out = step(&mut state, read);
    let params = call(&out, "file.attach");
    assert_eq!(params["name"], "catatan.txt");
    assert!(params["data_url"].as_str().is_some_and(|u| u.starts_with("data:application/octet-stream;base64,aGFsbw")));
    assert!(params.get("path").is_none(), "the gateway elsewhere gets no path of this computer");
}

#[test]
fn attachments_that_cannot_be_staged_say_why_and_a_removed_one_ignores_late_answers() {
    let mut state = with_open_session();
    // Not an image the gateway takes.
    attach(&mut state, "bad", Source::Bytes { name: "paste".into(), bytes: b"%PDF-1.4".to_vec() });
    assert!(
        matches!(attachment(&state, "bad").state, AttachState::Failed(why) if why.name() == Some("attach.image_kind"))
    );
    // An image over the gateway's limit, said in the user's language.
    let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
    big.resize(composer::IMAGE_MAX_BYTES + 1, 0);
    attach(&mut state, "big", Source::Bytes { name: "big.png".into(), bytes: big });
    assert!(
        matches!(attachment(&state, "big").state, AttachState::Failed(why) if why.name() == Some("attach.image_too_big"))
    );
    // The disk read failed.
    attach(&mut state, "gone", Source::Path("/nope/x.png".into()));
    step(
        &mut state,
        Event::FileRead { session_id: "s1".into(), id: "gone".into(), result: Err(Text::raw("no such file")) },
    );
    assert_eq!(attachment(&state, "gone").state, AttachState::Failed(Text::raw("no such file")));
    // A failed attachment is not sent, and does not hold the send.
    draft(&mut state, "tetap kirim");
    assert_eq!(submits(&send(&mut state, "in-1")), [json!({"session_id": "s1", "text": "tetap kirim"})]);

    // Removed while it was being read: the read's answer changes nothing.
    let mut state = with_open_session();
    attach(&mut state, "r1", Source::Path("/x/y.png".into()));
    step(&mut state, Event::RemoveAttachment { session_id: "s1".into(), id: "r1".into() });
    let read = Event::FileRead {
        session_id: "s1".into(),
        id: "r1".into(),
        result: Ok(crate::composer::FileData { name: "y.png".into(), bytes: PNG.to_vec() }),
    };
    assert!(step(&mut state, read).is_empty());
    assert!(state.composers["s1"].attachments.is_empty());
    assert_eq!(AttachKind::Image, AttachKind::Image);
}

#[test]
fn an_input_that_never_reached_the_journal_is_sent_again_with_its_attachments() {
    let mut state = with_open_session();
    let out = attach(&mut state, "a1", Source::Bytes { name: "p.png".into(), bytes: PNG.to_vec() });
    let tag = call_tag(&out, "image.attach_bytes");
    step(&mut state, Event::Answered { tag, result: Ok(json!({"path": "/p.png", "mime": "image/png"})) });
    draft(&mut state, "lihat");
    let first = submits(&send(&mut state, "in-1"));
    // The user typed something new meanwhile, so the refused input stays queued as not sent.
    draft(&mut state, "yang baru");
    submission(&mut state, SubmissionEvent::NotSent { input_id: "in-1".into(), reason: "offline".into() });
    let out = step(&mut state, Event::RetryInput { input_id: "in-1".into() });
    assert_eq!(submits(&out), first, "the same message, attachments included");
}

// ── prompts that wait for the user ──────────────────────────────────────────

fn server_request(state: &mut State, id: &str, method: &str, params: Value) {
    let epoch = state.epoch();
    let event = GatewayEvent::ServerRequest { id: id.into(), method: method.into(), params, replayed: false };
    step(state, Event::Gateway { epoch, event });
}

#[test]
fn a_sudo_password_is_the_reply_and_a_cancel_is_an_empty_one_never_a_failure() {
    let mut state = with_open_session();
    server_request(&mut state, "srq-1", "sudo", json!({"session_id": "s1", "command": "apt install x"}));
    assert!(state.needs_you("s1"));
    let out =
        step(&mut state, Event::AnswerRequest { request_id: "srq-1".into(), value: prompts::reply("hunter2-secret") });
    assert_eq!(out, [Command::Respond { request_id: "srq-1".into(), result: Ok(json!({"value": "hunter2-secret"})) }]);
    // Whatever prints the command or the event never prints the password.
    assert!(!format!("{out:?}").contains("hunter2"), "{out:?}");
    let event = Event::AnswerRequest { request_id: "srq-1".into(), value: prompts::reply("hunter2-secret") };
    assert!(!format!("{event:?}").contains("hunter2"));
    assert!(!state.needs_you("s1"), "answered, the request is gone");

    // Cancelling replies with "": the gateway reads that as declined, and nothing waits.
    server_request(
        &mut state,
        "srq-2",
        "secret",
        json!({"session_id": "s1", "env_var": "OPENAI_API_KEY", "prompt": "p"}),
    );
    let out = step(&mut state, Event::AnswerRequest { request_id: "srq-2".into(), value: prompts::reply("") });
    assert_eq!(out, [Command::Respond { request_id: "srq-2".into(), result: Ok(json!({"value": ""})) }]);
}

#[test]
fn an_app_level_request_belongs_to_no_session_and_outlives_one_going() {
    let mut state = with_open_session();
    server_request(&mut state, "srq-9", "display.install.sudo", json!({"session_id": "", "profile_key": "p"}));
    assert_eq!(state.app_requests().count(), 1);
    assert!(!state.needs_you("s1"), "it is not s1's");
    step(&mut state, gw(GatewayEvent::SessionGone { session_id: "s1".into() }));
    assert_eq!(state.app_requests().count(), 1, "a session going does not drop an app-level request");
}

#[test]
fn a_session_with_a_prompt_waiting_needs_you_until_it_is_answered_or_settled() {
    let mut state = with_open_session();
    assert!(!state.needs_you("s1"));
    step(
        &mut state,
        event(
            "approval.request",
            "s1",
            Some("run"),
            json!({"prompt_id": "p1", "command": "ls", "choices": ["once", "deny"]}),
        ),
    );
    assert!(state.needs_you("s1"));
    let open = state.session("s1").expect("open");
    assert_eq!(open.prompts[0].approval().map(|a| a.choices.len()), Some(2));
    // Answered: Hermes is told, and the card waits for the gateway to settle it.
    let out = step(
        &mut state,
        Event::AnswerApproval { session_id: "s1".into(), prompt_id: "p1".into(), choice: "once".into() },
    );
    assert_eq!(
        call(&out, "approval.respond"),
        json!({"session_id": "s1", "prompt_id": "p1", "choice": "once", "execution_generation": 3})
    );
    assert!(!state.needs_you("s1"));
    step(&mut state, event("approval.settled", "s1", Some("run"), json!({"prompt_id": "p1"})));
    assert!(state.session("s1").is_some_and(|o| o.prompts.is_empty()));
}

#[test]
fn a_prompt_delivered_again_after_a_reconnect_is_one_card_and_remembers_it_was_answered() {
    let mut state = with_open_session();
    let request = json!({"prompt_id": "p1", "command": "ls", "choices": ["once", "deny"], "execution_generation": 3});
    step(&mut state, event("approval.request", "s1", Some("run"), request.clone()));
    step(&mut state, Event::AnswerApproval { session_id: "s1".into(), prompt_id: "p1".into(), choice: "once".into() });
    // The connection dropped and came back: the same prompt arrives again (replay, then the
    // snapshot's `prompts`). It is still one card, still answered: it is never asked twice.
    let replayed = Event::Gateway {
        epoch: state.epoch(),
        event: GatewayEvent::Event {
            frame: serde_json::from_value(
                json!({"type": "approval.request", "session_id": "s1", "admission_id": "run",
                "execution_generation": 3, "payload": request}),
            )
            .expect("an envelope"),
            replayed: true,
        },
    };
    step(&mut state, replayed);
    let resumed = json!({"session_id": "s1", "revision": 3, "running": true,
        "prompts": [{"kind": "approval", "prompt_id": "p1", "command": "ls", "choices": ["once", "deny"], "execution_generation": 3}]});
    step(&mut state, gw(GatewayEvent::Resumed { session_id: "s1".into(), snapshot: resumed }));
    let prompts = &state.session("s1").expect("open").prompts;
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].answered, "answered stays answered");
    let out = step(
        &mut state,
        Event::AnswerApproval { session_id: "s1".into(), prompt_id: "p1".into(), choice: "deny".into() },
    );
    assert!(out.is_empty(), "a second answer is never sent: {out:?}");
}

#[test]
fn settings_open_for_the_connection_in_use_one_at_a_time_and_say_why_they_did_not() {
    let mut state = State::default();
    // Not connected to anything yet: nothing to open.
    assert!(step(&mut state, Event::OpenSettings).is_empty());
    step(&mut state, Event::ConnectionsLoaded { connections: Vec::new(), last_used: None });
    ready(&mut state);
    let out = step(&mut state, Event::OpenSettings);
    assert_eq!(out, [Command::OpenSettings { connection_id: None }]);
    assert_eq!(state.settings, SettingsState::Opening);
    assert!(step(&mut state, Event::OpenSettings).is_empty(), "one at a time");
    step(&mut state, Event::SettingsOpened { result: Err(Text::raw("no browser")) });
    assert_eq!(state.settings, SettingsState::Failed(Text::raw("no browser")));
    step(&mut state, Event::DismissSettings);
    assert_eq!(state.settings, SettingsState::Idle);
    // The connection the user chose is the one named.
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    let out = step(&mut state, Event::OpenSettings);
    assert_eq!(out, [Command::OpenSettings { connection_id: Some("vps".into()) }]);
    step(&mut state, Event::SettingsOpened { result: Ok(()) });
    assert_eq!(state.settings, SettingsState::Idle);
}

#[test]
fn the_update_check_offers_a_newer_version_once_and_opens_only_the_page_it_found() {
    let mut state = State::default();
    let found = |newer: bool| Update {
        current: "0.1.0".into(),
        latest: if newer { "0.2.0" } else { "0.1.0" }.into(),
        newer,
        page: "https://github.com/o/r/releases/tag/desktop-rune-v0.2.0".into(),
    };
    // Nothing to open before a check found something.
    assert!(step(&mut state, Event::OpenDownload).is_empty());
    assert_eq!(step(&mut state, Event::CheckUpdate), [Command::CheckUpdate]);
    assert!(step(&mut state, Event::CheckUpdate).is_empty(), "one check at a time");
    assert_eq!(state.update, UpdateState::Checking);
    step(&mut state, Event::UpdateChecked { result: Ok(found(false)) });
    assert_eq!(state.update, UpdateState::UpToDate { current: "0.1.0".into() });
    step(&mut state, Event::DismissUpdate);
    assert_eq!(state.update, UpdateState::Idle);

    step(&mut state, Event::CheckUpdate);
    step(&mut state, Event::UpdateChecked { result: Ok(found(true)) });
    assert!(matches!(&state.update, UpdateState::Available(u) if u.latest == "0.2.0"));
    // An offer stays until acted on: dismissing is for outcomes, not offers.
    step(&mut state, Event::DismissUpdate);
    assert!(matches!(state.update, UpdateState::Available(_)));
    let out = step(&mut state, Event::OpenDownload);
    assert_eq!(out, [Command::OpenDownload { url: "https://github.com/o/r/releases/tag/desktop-rune-v0.2.0".into() }]);
    // The page did not open: it says why.
    step(&mut state, Event::DownloadOpened { result: Err(Text::raw("no browser")) });
    assert_eq!(state.update, UpdateState::Failed(Text::raw("no browser")));
    step(&mut state, Event::CheckUpdate);
    step(&mut state, Event::UpdateChecked { result: Err(Text::raw("offline")) });
    assert_eq!(state.update, UpdateState::Failed(Text::raw("offline")));
}

// ── fixes from the review: steer fallbacks, attachments, completion kinds, fences ──────────────

fn steer_answer(state: &mut State, text: &str, result: Result<Value, Failure>) -> Vec<Command> {
    let tag = Tag::Steer {
        epoch: state.epoch(),
        session_id: "s1".into(),
        input_id: "in-1".into(),
        text: text.into(),
        mode: crate::composer::BusyMode::Interrupt,
    };
    step(state, Event::Answered { tag, result })
}

fn stage_image(state: &mut State, id: &str) {
    let out = attach(state, id, Source::Bytes { name: "p.png".into(), bytes: PNG.to_vec() });
    let tag = call_tag(&out, "image.attach_bytes");
    step(state, Event::Answered { tag, result: Ok(json!({"path": "/p.png", "mime": "image/png"})) });
}

#[test]
fn a_redirect_that_was_not_delivered_is_queued_without_touching_what_was_typed_since() {
    let mut state = running_with("interrupt");
    draft(&mut state, "pertama");
    send(&mut state, "in-1");
    // While it was in flight the user composed the next message and staged an image for it.
    draft(&mut state, "kedua");
    stage_image(&mut state, "a1");
    let out = steer_answer(&mut state, "pertama", Ok(json!({"status": "rejected", "delivered": false})));
    assert_eq!(
        submits(&out),
        [json!({"session_id": "s1", "text": "pertama", "queued": true})],
        "no attachments of the new message"
    );
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("kedua"), "the new draft stays");
    assert_eq!(state.composers["s1"].attachments.len(), 1, "and so does its image");
    assert_eq!(state.session("s1").map(|o| o.transcript.queued.len()), Some(1));
}

#[test]
fn a_redirect_that_failed_never_loses_its_words_even_when_the_draft_is_taken() {
    // Draft empty: the words go back into it.
    let mut state = running_with("interrupt");
    draft(&mut state, "pertama");
    send(&mut state, "in-1");
    steer_answer(&mut state, "pertama", Err(Failure::new("no answer")));
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("pertama"));
    assert!(state.session("s1").is_some_and(|o| o.transcript.queued.is_empty()));

    // Draft taken: the words wait as a row that can be sent again or dropped.
    let mut state = running_with("interrupt");
    draft(&mut state, "pertama");
    send(&mut state, "in-1");
    draft(&mut state, "kedua");
    steer_answer(&mut state, "pertama", Err(Failure::new("no answer")));
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("kedua"));
    assert_eq!(seen(&state), [pair("queued", "pertama")]);
    // Dropped (it never reached the journal, so there is nothing to discard but the row).
    let mut dropped = state.clone();
    step(&mut dropped, Event::DiscardInput { input_id: "in-1".into() });
    assert!(seen(&dropped).is_empty() && dropped.inputs.is_empty());
    // Or sent again, as it was composed.
    let out = step(&mut state, Event::RetryInput { input_id: "in-1".into() });
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "pertama", "queued": true})]);
}

#[test]
fn a_steer_in_flight_when_the_connection_changes_gives_its_words_back() {
    let mut state = running_with("interrupt");
    draft(&mut state, "pertama");
    send(&mut state, "in-1");
    assert!(!state.drafts.contains_key("s1"));
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("pertama"));
    // Words already in the draft of that session are kept, with these in front.
    let mut state = running_with("interrupt");
    draft(&mut state, "pertama");
    send(&mut state, "in-1");
    draft(&mut state, "kedua");
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("pertama\nkedua"));
}

#[test]
fn a_send_the_journal_never_took_gives_its_image_back_with_its_words() {
    let mut state = with_open_session();
    stage_image(&mut state, "a1");
    draft(&mut state, "lihat");
    send(&mut state, "in-1");
    assert!(state.composers["s1"].attachments.is_empty(), "it went with the message");
    submission(&mut state, SubmissionEvent::NotSent { input_id: "in-1".into(), reason: "offline".into() });
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("lihat"));
    let back = &state.composers["s1"].attachments;
    assert_eq!((back.len(), back[0].state.clone()), (1, AttachState::Ready), "the staged image is back");
    // And sent again, it carries the image.
    let out = send(&mut state, "in-2");
    assert_eq!(submits(&out)[0]["attachments"][0]["path"], "/p.png");
}

#[test]
fn completion_items_never_carry_over_to_another_kind_of_token() {
    let mut state = with_open_session();
    let first = step(
        &mut state,
        Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: "/model ".into() },
    );
    step(
        &mut state,
        Event::Answered {
            tag: call_tag(&first, "complete.slash"),
            result: Ok(json!({"items": [{"text": "gpt-5", "display": "gpt-5"}], "replace_from": 7})),
        },
    );
    step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Path, query: "@sr".into() });
    let shown = state.composers["s1"].completion.clone().expect("loading");
    assert!(shown.loading && shown.items.is_empty() && shown.replace_from.is_none(), "{shown:?}");
}

#[test]
fn the_busy_mode_is_read_as_electron_reads_it() {
    let mut state = with_open_session();
    let epoch = state.epoch();
    let answer = |state: &mut State, value: &str| {
        let tag = Tag::BusyMode { epoch, session_id: "s1".into() };
        step(state, Event::Answered { tag, result: Ok(json!({"key": "busy", "value": value})) });
        state.busy_modes.get("s1").copied()
    };
    assert_eq!(answer(&mut state, " Steer "), Some(BusyLoad::Loaded(crate::composer::BusyMode::Steer)));
    assert_eq!(answer(&mut state, "QUEUE"), Some(BusyLoad::Loaded(crate::composer::BusyMode::Queue)));
    // A word that is none of them is the default; it is not asked for again on every Enter.
    assert_eq!(answer(&mut state, "whatever"), Some(BusyLoad::Loaded(crate::composer::BusyMode::Interrupt)));
}

#[test]
fn a_busy_mode_that_could_not_be_read_is_asked_again_when_the_gateway_is_ready_again() {
    let mut state = with_open_session();
    let epoch = state.epoch();
    state.busy_modes.clear();
    let out = step(&mut state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
    // It was ready already: no transition, nothing asked. Down and up again:
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "config.get", .. })));
    step(
        &mut state,
        Event::Gateway {
            epoch,
            event: GatewayEvent::Status(Status::Reconnecting {
                attempt: 1,
                retry_at: Millis(0),
                last_error: "x".into(),
            }),
        },
    );
    let out = step(&mut state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
    assert_eq!(call(&out, "config.get"), json!({"key": "busy", "session_id": "s1"}));
}

#[test]
fn the_fences_and_the_cleanup_that_make_controls_safe() {
    // Only a running turn is stopped, even when its generation is known.
    let mut idle = with_open_session();
    step(&mut idle, event("session.info", "s1", None, json!({"running": false, "execution_generation": 5})));
    assert!(step(&mut idle, Event::Interrupt { session_id: "s1".into() }).is_empty());

    // The generation only ever goes up: a frame of an earlier execution never lowers it.
    let mut state = running_with("queue");
    let mut old: EventFrame = serde_json::from_value(json!({"type": "message.delta", "session_id": "s1",
        "execution_generation": 1, "payload": {"text": "x", "turn_id": "t", "segment": 0, "offset": 0}}))
    .expect("an envelope");
    old.authority_epoch = None;
    step(&mut state, gw(GatewayEvent::Event { frame: old, replayed: true }));
    let out = step(&mut state, Event::Interrupt { session_id: "s1".into() });
    assert_eq!(call(&out, "session.interrupt")["execution_generation"], 3);

    // Without a known generation a redirect cannot be fenced, so the message is queued instead.
    let mut state = with_open_session();
    let epoch = state.epoch();
    step(
        &mut state,
        Event::Answered {
            tag: Tag::BusyMode { epoch, session_id: "s1".into() },
            result: Ok(json!({"value": "interrupt"})),
        },
    );
    step(
        &mut state,
        Event::Gateway {
            epoch,
            event: GatewayEvent::Event {
                frame: serde_json::from_value(
                    json!({"type": "message.start", "session_id": "s1", "admission_id": "run", "payload": {}}),
                )
                .expect("an envelope"),
                replayed: false,
            },
        },
    );
    assert!(state.session("s1").is_some_and(|o| o.running && o.execution_generation.is_none()));
    draft(&mut state, "halo");
    assert_eq!(submits(&send(&mut state, "in-1")), [json!({"session_id": "s1", "text": "halo", "queued": true})]);

    // A session that is gone takes its composer and its busy mode with it.
    let mut state = with_open_session();
    stage_image(&mut state, "a1");
    assert!(state.composers.contains_key("s1") && state.busy_modes.contains_key("s1"));
    step(&mut state, gw(GatewayEvent::SessionGone { session_id: "s1".into() }));
    assert!(!state.composers.contains_key("s1") && !state.busy_modes.contains_key("s1"));

    // A file that arrives for an attachment that is no longer being read changes nothing.
    let mut state = with_open_session();
    stage_image(&mut state, "a1");
    let read = Event::FileRead {
        session_id: "s1".into(),
        id: "a1".into(),
        result: Ok(crate::composer::FileData { name: "p.png".into(), bytes: PNG.to_vec() }),
    };
    assert!(step(&mut state, read).is_empty());
}

#[test]
fn the_words_of_a_steer_never_print() {
    let tag = Tag::Steer {
        epoch: 0,
        session_id: "s1".into(),
        input_id: "in-1".into(),
        text: "rahasia kantor".into(),
        mode: crate::composer::BusyMode::Steer,
    };
    let event = Event::Answered { tag: tag.clone(), result: Ok(json!({})) };
    let command = Command::Call { tag, method: "session.steer", params: json!({"text": "rahasia kantor"}) };
    for printed in [format!("{event:?}"), format!("{command:?}")] {
        assert!(!printed.contains("rahasia"), "{printed}");
    }
}

/// An assistant row's state as the tests name it (a failure with its words in English).
fn state_name(state: &AssistantState) -> String {
    match state {
        AssistantState::Failed { error } => format!("Failed {{ error: {:?} }}", error.english()),
        other => format!("{other:?}"),
    }
}

#[test]
fn a_failure_the_app_found_is_said_in_the_users_language_and_a_log_gets_only_its_shape() {
    let found =
        Failure::said(hermes_text::msg!("file.unreadable", name = "rahasia.txt", error = "boom"), "rahasia.txt: boom");
    assert_eq!(found.text().name(), Some("file.unreadable"));
    let theirs = Failure { code: Some(4001), message: "the gateway's words".into(), data: None, local: None };
    assert_eq!(theirs.text(), Text::raw("the gateway's words"));
    // The message may quote a file, a command or what the gateway said about the user's data.
    for shown in [format!("{found:?}"), format!("{theirs:?}")] {
        assert!(!shown.contains("rahasia") && !shown.contains("boom") && !shown.contains("words"), "{shown}");
    }
}

// ── settings: connection management ─────────────────────────────────────────

fn connections_registry() -> Value {
    json!({
        "version": 2, "primary": "vps", "launchMode": "primary", "lastUsed": "vps",
        "connections": [
            {"id": "local", "kind": "local", "label": "This device", "tokenSet": false, "headerNames": []},
            {"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example", "user": "ubuntu", "port": 22,
             "tokenSet": false, "headerNames": []},
            {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://lab.example", "authMode": "token",
             "tokenSet": true, "tokenPreview": "...123456", "headerNames": ["X-Proxy"]},
            {"id": "sealed", "kind": "remote", "label": "Sealed", "url": "https://sealed.example", "authMode": "token",
             "tokenSet": false, "tokenSealed": true, "headerNames": []},
            {"id": "cloud", "kind": "cloud", "label": "Awan", "url": "https://cloud.example", "authMode": "oauth",
             "tokenSet": false, "headerNames": []}
        ],
        "quarantined": []
    })
}

fn registry_state() -> State {
    let mut state = State::default();
    step(&mut state, Event::ConnectionRegistryLoaded { registry: connections_registry() });
    state
}

fn field(state: &mut State, field: &str, value: &str) {
    step(state, Event::ConnectionField { field: field.into(), value: value.into() });
}

fn touch(state: &mut State, header: Option<usize>, empty: bool) {
    let field = if header.is_some() { "header" } else { "token" };
    step(state, Event::ConnectionSecretTouched { field: field.into(), header, empty });
}

fn open(state: &mut State, id: &str) {
    let kind = if id == "vps" { EditorKind::Ssh } else { EditorKind::Remote };
    step(state, Event::OpenConnectionEditor { id: Some(id.into()), kind });
}

/// Save with `secrets`; the one store command it asks for, or a panic naming the form's errors.
fn save_command(state: &mut State, secrets: ConnectionSecrets) -> (u64, Map<String, Value>) {
    let out = step(state, Event::SaveConnection { secrets });
    match out.as_slice() {
        [Command::SaveConnection { generation, payload }] => (*generation, payload.clone()),
        _ => panic!("no save: {out:?} errors={:?}", state.connection_center.editor.as_ref().map(|e| e.errors.clone())),
    }
}

fn form_errors(state: &State) -> Vec<String> {
    state.connection_center.editor.as_ref().map(|e| e.errors.keys().cloned().collect()).unwrap_or_default()
}

/// The shared store with real secrets behind `connections_registry`'s VPS and Lab entries: what a
/// payload does is judged by the store's own save, as the bridge runs it.
fn stored_registry() -> Value {
    hermes_store::registry::normalize(Some(&json!({"version": 2, "primary": "local", "connections": [
        {"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example", "user": "ubuntu", "port": 22,
         "keyPath": "~/.ssh/old_key", "remoteHermesPath": "/opt/hermes", "remoteProfile": "ops"},
        {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://lab.example", "authMode": "token",
         "token": {"encoding": "plain", "value": "tok-0123456789"},
         "headers": {"X-Proxy": {"encoding": "plain", "value": "proxy-secret"}}}
    ]})))
}

fn stored_state(raw: &Value) -> State {
    let mut state = State::default();
    let registry = hermes_store::connection::public_registry(raw);
    step(&mut state, Event::ConnectionRegistryLoaded { registry });
    state
}

#[test]
fn navigation_to_settings_and_back_is_model_state_and_leaves_no_banner_behind() {
    let mut state = registry_state();
    assert_eq!(state.route, Route::Chat);
    step(&mut state, Event::Navigate { route: Route::Settings(SettingsPage::Connections) });
    assert_eq!(state.route, Route::Settings(SettingsPage::Connections));
    let out = step(&mut state, Event::SetPrimaryConnection { id: "lab".into() });
    let [Command::SetPrimaryConnection { generation, .. }] = out.as_slice() else { panic!("{out:?}") };
    step(&mut state, Event::ConnectionStoreAnswered { generation: *generation, result: Ok(()) });
    assert!(state.connection_center.banner.is_some());
    step(&mut state, Event::Navigate { route: Route::Chat });
    assert_eq!(state.route, Route::Chat);
    step(&mut state, Event::Navigate { route: Route::Settings(SettingsPage::Connections) });
    assert!(state.connection_center.banner.is_none(), "a banner is said once, not on every return");
}

#[test]
fn an_empty_ssh_form_is_validated_per_field_and_saves_nothing() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh });
    let out = step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() });
    assert!(out.is_empty(), "{out:?}");
    let editor = state.connection_center.editor.as_ref().expect("the form stays open");
    assert_eq!(editor.errors["label"].name(), "conn.error.label_required");
    assert_eq!(editor.errors["host"].name(), "conn.error.host_required");
}

#[test]
fn a_valid_ssh_save_is_one_store_command_and_success_closes_the_form() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh });
    field(&mut state, "label", "Work VPS");
    field(&mut state, "host", "work.example");
    field(&mut state, "user", "ubuntu");
    field(&mut state, "port", "2222");
    field(&mut state, "keyPath", "~/.ssh/work");
    field(&mut state, "remoteHermesPath", "~/bin/hermes");
    field(&mut state, "remoteProfile", "ops");
    let (generation, payload) = save_command(&mut state, ConnectionSecrets::default());
    assert_eq!(payload["kind"], json!("ssh"));
    assert_eq!(payload["host"], json!("work.example"));
    assert_eq!(payload["port"], json!(2222));
    assert!(!payload.contains_key("token"));
    assert!(state.connection_center.editor.is_some(), "the answer closes it, not the ask");
    let out = step(&mut state, Event::ConnectionStoreAnswered { generation, result: Ok(()) });
    assert!(out.is_empty());
    assert!(state.connection_center.editor.is_none());
    assert_eq!(state.connection_center.banner.as_ref().map(|(ok, _)| *ok), Some(true));
}

#[test]
fn clearing_an_optional_ssh_field_clears_it_in_the_store() {
    let raw = stored_registry();
    let mut state = stored_state(&raw);
    open(&mut state, "vps");
    for f in ["user", "keyPath", "remoteHermesPath", "remoteProfile"] {
        field(&mut state, f, "");
    }
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    let (_, entry) = hermes_store::connection::save(&raw, &payload).expect("saved");
    for f in ["user", "keyPath", "remoteHermesPath", "remoteProfile"] {
        assert_eq!(entry.get(f), None, "the user cleared {f}: {entry}");
    }
    assert_eq!(entry["host"], "vps.example");
}

#[test]
fn a_store_refusal_lands_on_the_field_it_is_about() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh });
    field(&mut state, "label", "vps");
    field(&mut state, "host", "other.example");
    assert!(step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }).is_empty());
    assert_eq!(state.connection_center.editor.as_ref().unwrap().errors["label"].name(), "conn.error.duplicate_label");

    // Another name, the same host: the address is what collides.
    field(&mut state, "label", "Second VPS");
    field(&mut state, "host", "vps.example");
    field(&mut state, "user", "ubuntu");
    assert!(step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }).is_empty());
    let errors = &state.connection_center.editor.as_ref().unwrap().errors;
    assert_eq!(errors.keys().collect::<Vec<_>>(), ["host"], "{errors:?}");
    assert_eq!(errors["host"].name(), "conn.error.duplicate_address");

    // A name over the store's limit is about the name, not the address.
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Remote });
    field(&mut state, "label", &"x".repeat(80));
    field(&mut state, "url", "https://new.example");
    touch(&mut state, None, false);
    let secrets = ConnectionSecrets { token: Some(Sensitive("tok-abcdefghij".into())), headers: vec![] };
    assert!(step(&mut state, Event::SaveConnection { secrets }).is_empty());
    assert_eq!(form_errors(&state), ["label"]);
}

#[test]
fn a_store_write_failure_stays_on_the_form_that_asked() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh });
    field(&mut state, "label", "Other VPS");
    field(&mut state, "host", "other.example");
    let (generation, _) = save_command(&mut state, ConnectionSecrets::default());
    step(&mut state, Event::ConnectionStoreAnswered { generation, result: Err(Failure::new("the store is locked")) });
    let editor = state.connection_center.editor.as_ref().expect("the form stays open");
    assert_eq!(editor.errors["form"].name(), "conn.error.save_failed");
}

#[test]
fn a_save_answer_reaches_only_the_editor_that_asked() {
    let raw = stored_registry();
    // Saved: it does not close another entry's editor the user opened meanwhile.
    let mut state = stored_state(&raw);
    open(&mut state, "vps");
    let (generation, _) = save_command(&mut state, ConnectionSecrets::default());
    step(&mut state, Event::CloseConnectionEditor);
    open(&mut state, "lab");
    field(&mut state, "label", "Lab renamed");
    step(&mut state, Event::ConnectionStoreAnswered { generation, result: Ok(()) });
    let editor = state.connection_center.editor.as_ref().expect("the Lab editor stays open");
    assert_eq!(editor.label, "Lab renamed", "and keeps what was typed");
    assert_eq!(state.connection_center.banner.as_ref().map(|(ok, _)| *ok), Some(true), "it is said, as a banner");

    // Failed: the failure is not shown on that other form.
    let mut state = stored_state(&raw);
    open(&mut state, "vps");
    let (generation, _) = save_command(&mut state, ConnectionSecrets::default());
    step(&mut state, Event::CloseConnectionEditor);
    open(&mut state, "lab");
    step(&mut state, Event::ConnectionStoreAnswered { generation, result: Err(Failure::new("disk full")) });
    assert!(form_errors(&state).is_empty(), "{:?}", form_errors(&state));
    assert_eq!(state.connection_center.banner.as_ref().map(|(ok, _)| *ok), Some(false));

    // The same entry opened again is another editor too.
    let mut state = stored_state(&raw);
    open(&mut state, "vps");
    let (generation, _) = save_command(&mut state, ConnectionSecrets::default());
    step(&mut state, Event::CloseConnectionEditor);
    open(&mut state, "vps");
    step(&mut state, Event::ConnectionStoreAnswered { generation, result: Ok(()) });
    assert!(state.connection_center.editor.is_some());
}

#[test]
fn a_second_save_while_one_is_written_asks_nothing() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh });
    field(&mut state, "label", "New");
    field(&mut state, "host", "new.example");
    let (generation, _) = save_command(&mut state, ConnectionSecrets::default());
    assert!(state.connection_center.saving());
    assert!(step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }).is_empty());
    step(&mut state, Event::ConnectionStoreAnswered { generation, result: Err(Failure::new("busy")) });
    assert!(!state.connection_center.saving());
    save_command(&mut state, ConnectionSecrets::default());
}

#[test]
fn secrets_reach_only_the_save_payload_and_never_print_or_stay_in_state() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Remote });
    field(&mut state, "label", "Remote");
    field(&mut state, "url", "https://remote.example");
    touch(&mut state, None, false);
    step(&mut state, Event::ConnectionHeaderAdd);
    step(&mut state, Event::ConnectionHeaderName { index: 0, name: "X-Edge".into() });
    touch(&mut state, Some(0), false);
    let secrets = ConnectionSecrets {
        token: Some(Sensitive("super-secret-token".into())),
        headers: vec![(0, Sensitive("edge-secret-value".into()))],
    };
    let event = Event::SaveConnection { secrets: secrets.clone() };
    let printed = format!("{event:?}");
    for leak in ["super-secret-token", "edge-secret-value", "18", "17"] {
        assert!(!printed.contains(leak), "neither a secret nor its length: {printed}");
    }
    let (_, payload) = save_command(&mut state, secrets);
    assert_eq!(payload["token"], json!("super-secret-token"));
    assert_eq!(payload["headers"], json!({"X-Edge": "edge-secret-value"}));
    let printed = format!("{:?}", Command::SaveConnection { generation: 1, payload });
    assert!(!printed.contains("super-secret-token") && !printed.contains("edge-secret-value"), "{printed}");
    let printed = format!("{state:?}");
    assert!(!printed.contains("super-secret-token"), "{printed}");
}

#[test]
fn a_sealed_token_is_never_rewritten_and_a_typed_one_replaces_it() {
    let mut state = registry_state();
    open(&mut state, "sealed");
    assert_eq!(state.connection_center.editor.as_ref().unwrap().token, SecretState::Sealed);
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    assert!(
        !payload.contains_key("token"),
        "leaving the field empty preserves the sealed envelope verbatim: {payload:?}"
    );

    let mut state = registry_state();
    open(&mut state, "sealed");
    touch(&mut state, None, false);
    let secrets = ConnectionSecrets { token: Some(Sensitive("replacement".into())), headers: Vec::new() };
    let (_, payload) = save_command(&mut state, secrets);
    assert_eq!(payload["token"], json!("replacement"));
}

#[test]
fn a_token_field_typed_into_and_emptied_again_keeps_the_saved_token() {
    for id in ["sealed", "lab"] {
        let mut state = registry_state();
        open(&mut state, id);
        field(&mut state, "label", "Renamed");
        // One character typed and deleted again: the field is empty, the saved token still there.
        touch(&mut state, None, false);
        touch(&mut state, None, true);
        let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
        assert!(!payload.contains_key("token"), "{id}: {payload:?}");
    }
    // With nothing saved, an emptied field is still a missing token.
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Remote });
    field(&mut state, "label", "New");
    field(&mut state, "url", "https://new.example");
    touch(&mut state, None, false);
    touch(&mut state, None, true);
    assert!(step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }).is_empty());
    assert_eq!(form_errors(&state), ["token"]);
}

#[test]
fn headers_keep_replace_and_drop_through_the_shared_store_contract() {
    let mut state = registry_state();
    open(&mut state, "lab");
    assert_eq!(state.connection_center.editor.as_ref().unwrap().headers.len(), 1);
    // Untouched: null for the same name means keep the stored envelope.
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    assert_eq!(payload["headers"], json!({"X-Proxy": null}));

    let mut state = registry_state();
    open(&mut state, "lab");
    touch(&mut state, Some(0), false);
    let secrets = ConnectionSecrets { token: None, headers: vec![(0, Sensitive("new-header".into()))] };
    let (_, payload) = save_command(&mut state, secrets);
    assert_eq!(payload["headers"], json!({"X-Proxy": "new-header"}));

    let mut state = registry_state();
    open(&mut state, "lab");
    step(&mut state, Event::ConnectionHeaderRemove { index: 0 });
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    assert_eq!(payload["headers"], json!({}), "a missing name clears the stored header");
}

#[test]
fn a_renamed_stored_header_needs_its_value_again_and_keeps_it_when_renamed_back() {
    let raw = stored_registry();
    let mut state = stored_state(&raw);
    open(&mut state, "lab");
    step(&mut state, Event::ConnectionHeaderName { index: 0, name: "X-Proxy-Token".into() });
    assert!(step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }).is_empty());
    let editor = state.connection_center.editor.as_ref().unwrap();
    assert_eq!(editor.errors["header-0"].name(), "conn.error.header_retype");

    // Typed again: saved under the new name, with the new value.
    touch(&mut state, Some(0), false);
    let secrets = ConnectionSecrets { token: None, headers: vec![(0, Sensitive("proxy-secret-2".into()))] };
    let (_, payload) = save_command(&mut state, secrets);
    let (_, entry) = hermes_store::connection::save(&raw, &payload).expect("saved");
    assert_eq!(entry["headers"], json!({"X-Proxy-Token": {"encoding": "plain", "value": "proxy-secret-2"}}));

    // Renamed back to its stored name: the stored value is kept again.
    let mut state = stored_state(&raw);
    open(&mut state, "lab");
    step(&mut state, Event::ConnectionHeaderName { index: 0, name: "X-Other".into() });
    step(&mut state, Event::ConnectionHeaderName { index: 0, name: "X-Proxy".into() });
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    let (_, entry) = hermes_store::connection::save(&raw, &payload).expect("saved");
    assert_eq!(entry["headers"]["X-Proxy"]["value"], "proxy-secret");
}

#[test]
fn a_header_name_the_store_does_not_admit_is_refused_on_its_row_before_anything_is_saved() {
    for name in ["Authorization", "Cookie", "My Header", "x-hermes-session-token"] {
        let mut state = registry_state();
        open(&mut state, "lab");
        step(&mut state, Event::ConnectionHeaderAdd);
        step(&mut state, Event::ConnectionHeaderName { index: 1, name: name.into() });
        touch(&mut state, Some(1), false);
        let secrets = ConnectionSecrets { token: None, headers: vec![(1, Sensitive("header-value".into()))] };
        assert!(step(&mut state, Event::SaveConnection { secrets }).is_empty(), "{name} was saved");
        let errors = &state.connection_center.editor.as_ref().unwrap().errors;
        assert_eq!(errors.get("header-1").map(Msg::name), Some("conn.error.header_invalid"), "{name}: {errors:?}");
    }
}

#[test]
fn a_blank_header_row_is_left_out_and_a_value_without_a_name_is_refused() {
    let mut state = registry_state();
    step(&mut state, Event::OpenConnectionEditor { id: None, kind: EditorKind::Remote });
    field(&mut state, "label", "OAuth box");
    field(&mut state, "url", "https://oauth-box.example");
    step(&mut state, Event::ConnectionHeaderAdd);
    field(&mut state, "authMode", "oauth");
    let (_, payload) = save_command(&mut state, ConnectionSecrets::default());
    assert_eq!(payload["headers"], json!({}));

    let mut state = registry_state();
    open(&mut state, "lab");
    step(&mut state, Event::ConnectionHeaderAdd);
    touch(&mut state, Some(1), false);
    let secrets = ConnectionSecrets { token: None, headers: vec![(1, Sensitive("orphan-value".into()))] };
    assert!(step(&mut state, Event::SaveConnection { secrets }).is_empty());
    assert_eq!(form_errors(&state), ["header-1"]);
}

#[test]
fn an_oauth_remote_keeps_and_sends_its_headers() {
    let raw = stored_registry();
    let mut state = stored_state(&raw);
    open(&mut state, "lab");
    field(&mut state, "authMode", "oauth");
    step(&mut state, Event::ConnectionHeaderAdd);
    step(&mut state, Event::ConnectionHeaderName { index: 1, name: "CF-Access-Client-Id".into() });
    touch(&mut state, Some(1), false);
    let secrets = ConnectionSecrets { token: None, headers: vec![(1, Sensitive("client-id".into()))] };
    let (_, payload) = save_command(&mut state, secrets);
    let (_, entry) = hermes_store::connection::save(&raw, &payload).expect("saved");
    assert_eq!(entry["authMode"], "oauth");
    assert_eq!(entry.get("token"), None, "an OAuth entry holds no session token");
    let mut names: Vec<&String> = entry["headers"].as_object().expect("headers").keys().collect();
    names.sort();
    assert_eq!(names, ["CF-Access-Client-Id", "X-Proxy"]);
}

#[test]
fn cloud_and_this_device_open_no_editor() {
    let mut state = registry_state();
    for id in ["cloud", "local", "gone"] {
        step(&mut state, Event::OpenConnectionEditor { id: Some(id.into()), kind: EditorKind::Remote });
        assert!(state.connection_center.editor.is_none(), "{id} opened an editor");
    }
}

#[test]
fn remove_primary_launch_mode_and_tests_have_generations_and_stale_answers_are_ignored() {
    let mut state = registry_state();
    step(&mut state, Event::AskRemoveConnection { id: "lab".into() });
    assert_eq!(state.connection_center.confirm_remove.as_deref(), Some("lab"));
    step(&mut state, Event::CancelRemoveConnection);
    assert!(state.connection_center.confirm_remove.is_none());

    step(&mut state, Event::AskRemoveConnection { id: "lab".into() });
    let out = step(&mut state, Event::RemoveConnection { id: "lab".into() });
    let [Command::RemoveConnection { generation: removed, id }] = out.as_slice() else { panic!("{out:?}") };
    let removed = *removed;
    assert_eq!(id, "lab");
    assert!(state.connection_center.confirm_remove.is_none());
    step(&mut state, Event::ConnectionStoreAnswered { generation: removed, result: Ok(()) });
    assert!(state.connection_center.banner.is_some());

    let out = step(&mut state, Event::SetPrimaryConnection { id: "vps".into() });
    assert!(matches!(out.as_slice(), [Command::SetPrimaryConnection { .. }]));
    let out = step(&mut state, Event::SetLaunchMode { mode: "last-used".into() });
    assert!(matches!(out.as_slice(), [Command::SetLaunchMode { .. }]));

    let passed = || Ok(ConnectionTest { transport: "ssh".into(), detail: None });
    let out = step(&mut state, Event::TestConnection { id: "vps".into() });
    let [Command::TestConnection { generation, id }] = out.as_slice() else { panic!("{out:?}") };
    let generation = *generation;
    assert_eq!(id, "vps");
    // A generation that was issued, but for the store (its answer came already), is no test's.
    step(&mut state, Event::ConnectionTested { generation: removed, id: "vps".into(), result: passed() });
    assert!(!state.connection_center.tests.contains_key("vps"), "another operation's generation changes nothing");
    step(&mut state, Event::ConnectionTested { generation, id: "vps".into(), result: passed() });
    assert!(state.connection_center.tests.contains_key("vps"));
    // The same answer again (its generation is spent) changes nothing either.
    let failed = Err(Failure::new("late"));
    step(&mut state, Event::ConnectionTested { generation, id: "vps".into(), result: failed });
    assert!(state.connection_center.tests["vps"].is_ok(), "a spent generation changes nothing");
}

#[test]
fn opening_or_saving_an_entry_invalidates_its_test_passed_or_in_flight() {
    let passed = || Ok(ConnectionTest { transport: "ssh".into(), detail: None });
    let mut state = registry_state();
    let out = step(&mut state, Event::TestConnection { id: "vps".into() });
    let [Command::TestConnection { generation, .. }] = out.as_slice() else { panic!("{out:?}") };
    step(&mut state, Event::ConnectionTested { generation: *generation, id: "vps".into(), result: passed() });
    assert!(state.connection_center.tests.contains_key("vps"));
    open(&mut state, "vps");
    assert!(
        !state.connection_center.tests.contains_key("vps"),
        "a pass for the old payload is not claimed for the edit"
    );

    // A test of the old settings still running when the edit is saved: its answer is not shown.
    let mut state = registry_state();
    let out = step(&mut state, Event::TestConnection { id: "vps".into() });
    let [Command::TestConnection { generation: tested, .. }] = out.as_slice() else { panic!("{out:?}") };
    let tested = *tested;
    open(&mut state, "vps");
    field(&mut state, "host", "other.example");
    let (saved, _) = save_command(&mut state, ConnectionSecrets::default());
    step(&mut state, Event::ConnectionStoreAnswered { generation: saved, result: Ok(()) });
    assert!(!state.connection_center.testing_id("vps"));
    step(&mut state, Event::ConnectionTested { generation: tested, id: "vps".into(), result: passed() });
    assert!(!state.connection_center.tests.contains_key("vps"), "a pass for the old host is not shown for the new one");
}

#[test]
fn oauth_work_is_one_at_a_time_per_connection_and_a_sign_in_can_be_cancelled() {
    let mut state = registry_state();
    let out = step(&mut state, Event::OAuthSignIn { id: "lab".into() });
    assert!(matches!(out.as_slice(), [Command::OAuthSignIn { id }] if id == "lab"));
    assert_eq!(state.connection_center.oauth["lab"], OAuthWork::SignIn);
    assert!(step(&mut state, Event::OAuthSignIn { id: "lab".into() }).is_empty(), "one sign-in at a time");
    assert!(step(&mut state, Event::OAuthSignOut { id: "lab".into() }).is_empty());
    let out = step(&mut state, Event::OAuthCancel { id: "lab".into() });
    assert!(matches!(out.as_slice(), [Command::OAuthCancel { id }] if id == "lab"));
    assert_eq!(state.connection_center.oauth["lab"], OAuthWork::Cancelling);
    assert!(step(&mut state, Event::OAuthCancel { id: "lab".into() }).is_empty(), "asked once");
    let cancelled = Failure::said(hermes_text::msg!("conn.oauth.cancelled"), "the sign-in was cancelled");
    step(&mut state, Event::OAuthProgress { id: "lab".into(), action: "sign-in".into(), result: Err(cancelled) });
    assert!(!state.connection_center.oauth.contains_key("lab"));
    let (ok, said) = state.connection_center.banner.clone().expect("said");
    assert!(!ok && said.name() == Some("conn.oauth.cancelled"));
    // Nothing to cancel once it ended.
    assert!(step(&mut state, Event::OAuthCancel { id: "lab".into() }).is_empty());
}

#[test]
fn an_edit_that_changes_how_the_connection_in_use_is_dialed_dials_it_again() {
    let mut state = registry_state();
    step(&mut state, Event::ConnectionsLoaded { connections: Vec::new(), last_used: None });
    step(&mut state, Event::SelectConnection { connection_id: Some("lab".into()) });
    ready(&mut state);
    let epoch = state.epoch();
    open(&mut state, "lab");

    // Another entry's dial material: the gateway in use stays.
    assert!(step(&mut state, Event::ConnectionDialChanged { id: "vps".into() }).is_empty());
    assert_eq!(state.epoch(), epoch);

    let out = step(&mut state, Event::ConnectionDialChanged { id: "lab".into() });
    let [Command::Connect { epoch: dialed, connection_id, remember }] = out.as_slice() else { panic!("{out:?}") };
    assert_eq!((*dialed, connection_id.as_deref(), *remember), (epoch + 1, Some("lab"), false));
    assert_eq!(state.epoch(), epoch + 1, "the old gateway's late answers are ignored");
    assert_eq!(state.status, None, "the status is the new dial's");
    assert!(state.connection_center.editor.is_some(), "Settings carries over");
    assert!(state.connections_registry.is_some());
    // An event of the gateway it left changes nothing.
    step(&mut state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
    assert_eq!(state.status, None);
}

// ── compress ────────────────────────────────────────────────────────────────

fn compress(state: &mut State, focus: Option<&str>, request_id: &str) -> Vec<Command> {
    step(
        state,
        Event::CompressSession {
            session_id: "s1".into(),
            focus: focus.map(str::to_owned),
            literal: false,
            request_id: request_id.into(),
        },
    )
}

fn committed_compress() -> Value {
    json!({"operation": "compress", "session_id": "s1", "revision": 5, "execution_generation": 9,
        "summary": {"noop": false, "aborted": false, "refused_would_grow": false, "fallback_used": false,
            "headline": "Compressed: 12 → 4 messages", "token_line": "Approx request size: ~11,028 → ~2,140 tokens",
            "note": null}})
}

fn compress_notices(state: &State) -> Vec<String> {
    state
        .session("s1")
        .expect("open")
        .transcript
        .rows
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Notice { kind, text } if kind == "compress" => Some(text.english()),
            _ => None,
        })
        .collect()
}

#[test]
fn compress_is_fenced_by_revision_and_generation_and_a_commit_re_reads_then_reports() {
    let mut state = open_for_edits();
    let out = compress(&mut state, Some("bagian awal"), "req-c1");
    let (tag, params) = mutate_call(&out);
    assert_eq!(
        params,
        json!({"session_id": "s1", "request_id": "req-c1", "expected_revision": 4, "expected_generation": 8,
            "operation": "compress", "payload": {"focus": "bagian awal"}}),
        "compress fences the generation too: the owner refuses it while a turn runs"
    );
    assert_eq!(edit_state(&state), Some(EditState::Working));

    // The commit rewrites the stored history: the transcript is re-read, and the report rides
    // along until the read lands it (a notice pushed before the read would not survive it).
    let out = step(&mut state, Event::Answered { tag, result: Ok(committed_compress()) });
    assert_eq!(edit_state(&state), None, "answered: the banner is done");
    assert!(compress_notices(&state).is_empty(), "nothing shown before the re-read lands");
    let (read_tag, _) = call_tag_pair(&out, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [
            {"role": "assistant", "content": "Ringkasan percakapan.", "row_id": 1}],
        "revision": 5, "execution_generation": 8, "running": false, "last_sequence": 11,
        "replay_epoch": "e1", "info": {"title": "Awal"}, "prompts": [], "pending": []});
    step(&mut state, Event::Answered { tag: read_tag, result: Ok(snapshot) });
    let notices = compress_notices(&state);
    assert_eq!(notices.len(), 1, "the report is a transcript notice after the re-read");
    assert!(notices[0].contains("Compressed: 12 → 4 messages"), "{:?}", notices[0]);
    assert!(notices[0].contains("~2,140 tokens"), "the token line rides along: {:?}", notices[0]);
    assert_eq!(state.session("s1").map(|o| o.revision), Some(Some(5)));
}

/// The `session.resume` of a read the compress commit asked for: tag and params.
fn call_tag_pair(commands: &[Command], method: &str) -> (Tag, Value) {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag, method: m, params } if *m == method => Some((tag.clone(), params.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {method} in {commands:?}"))
}

#[test]
fn compress_noop_and_preview_report_without_a_re_read_and_write_nothing() {
    for (answer, want) in [
        (
            json!({"operation": "compress", "session_id": "s1", "status": "noop",
            "summary": {"noop": true, "aborted": false, "refused_would_grow": false, "fallback_used": false,
                "headline": "No changes from compression: 4 messages",
                "token_line": "Approx request size: ~11,028 tokens (unchanged)", "note": null}}),
            "No changes from compression",
        ),
        (
            json!({"operation": "compress", "session_id": "s1", "status": "preview",
            "lines": ["4 messages would be compressed", "head 2, tail 2"], "head_count": 2, "tail_count": 2,
            "message_count": 4}),
            "would be compressed",
        ),
    ] {
        let mut state = open_for_edits();
        let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
        let out = step(&mut state, Event::Answered { tag, result: Ok(answer) });
        assert!(
            out.iter().all(|c| !matches!(c, Command::Call { method: "session.resume", .. })),
            "nothing was written, so nothing is re-read: {out:?}"
        );
        let notices = compress_notices(&state);
        assert!(notices.iter().any(|n| n.contains(want)), "{want}: {notices:?}");
        assert_eq!(state.session("s1").map(|o| o.revision), Some(Some(4)), "the revision did not move");
    }
}

#[test]
fn compress_whose_answer_is_unknown_retries_as_the_same_request_never_twice() {
    let mut state = open_for_edits();
    let (tag, first) = mutate_call(&compress(&mut state, None, "req-c1"));
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("the connection dropped")) });
    // Asked again while unknown: an exact retry — compressing twice would cost a second summary.
    let (_, again) = mutate_call(&compress(&mut state, None, "req-c2"));
    assert_eq!(again["request_id"], first["request_id"], "same request id, same fences");
    assert_eq!(again["expected_revision"], first["expected_revision"]);
}

#[test]
fn compress_refused_is_not_retried_for_the_user_and_explains_in_words() {
    for (reason, name) in [("session_busy", "edit.busy"), ("revision_conflict", "edit.revision_conflict")] {
        let mut state = open_for_edits();
        let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
        let out = step(&mut state, Event::Answered { tag, result: Err(refusal(reason, 7, 9)) });
        assert!(out.is_empty(), "re-running a compression is a second summary: never automatic. {out:?}");
        let Some(EditState::Failed(why)) = edit_state(&state) else { panic!("{reason}: no failure shown") };
        assert_eq!(why.name(), Some(name), "{reason}");
    }
    // The fences the refusal named are adopted: the user's next attempt presents them.
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
    step(&mut state, Event::Answered { tag, result: Err(refusal("revision_conflict", 7, 9)) });
    let (_, next) = mutate_call(&compress(&mut state, None, "req-c2"));
    assert_eq!((next["expected_revision"].as_i64(), next["expected_generation"].as_i64()), (Some(7), Some(9)));
}

#[test]
fn a_compress_committed_elsewhere_re_reads_the_open_session() {
    let mut state = open_for_edits();
    let out = step(&mut state, event("session.updated", "s1", None, json!({"revision": 5, "operation": "compress"})));
    call_tag_pair(&out, "session.resume");
    // Any other operation does not.
    let out = step(&mut state, event("session.updated", "s1", None, json!({"revision": 6, "operation": "rename"})));
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.resume", .. })), "{out:?}");
}

#[test]
fn an_aborted_compress_is_a_failure_with_the_owners_reason_and_no_re_read() {
    // The shape the owner really sends: a `noop` whose summary says it was aborted.
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
    let answer = json!({"operation": "compress", "session_id": "s1", "status": "noop",
        "summary": {"noop": true, "aborted": true, "refused_would_grow": false, "fallback_used": false,
            "headline": "Compression aborted: 12 messages preserved", "token_line": null,
            "note": "the summary could not be written"}});
    let out = step(&mut state, Event::Answered { tag, result: Ok(answer) });
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.resume", .. })), "{out:?}");
    let Some(EditState::Failed(why)) = edit_state(&state) else { panic!("an aborted compression is a failure") };
    let said = why.english();
    assert!(said.contains("aborted") && said.contains("could not be written"), "the owner's reason: {said}");
    assert!(compress_notices(&state).is_empty(), "it is not a result to report");
}

/// A `session.updated` frame of a compression committed at `revision`.
fn compress_commit_event(revision: i64) -> Event {
    event("session.updated", "s1", None, json!({"revision": revision, "operation": "compress"}))
}

#[test]
fn a_lost_answer_after_the_owners_own_commit_event_still_retries_as_the_same_request() {
    // The owner publishes its commit's `session.updated` before it answers: when the answer is
    // lost, the event has already moved the revision. Electron keeps a compression for an exact
    // retry; a new request id here would compress the summary a second time.
    let mut state = open_for_edits();
    let (tag, first) = mutate_call(&compress(&mut state, None, "req-c1"));
    step(&mut state, compress_commit_event(5));
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("the connection dropped")) });
    let (_, again) = mutate_call(&compress(&mut state, None, "req-c2"));
    assert_eq!(again["request_id"], first["request_id"], "the same request: the owner answers from its receipt");
    assert_eq!(again["expected_revision"], first["expected_revision"]);
}

#[test]
fn a_lost_answer_replayed_commit_event_settles_the_failed_banner() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c1"));
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("the connection dropped")) });
    assert!(matches!(edit_state(&state), Some(EditState::Failed(_))));
    // The commit arrives afterwards (a replay after the reconnect): "try again" would only
    // summarise the summary, so the banner goes.
    step(&mut state, compress_commit_event(5));
    assert_eq!(edit_state(&state), None);
    let (_, next) = mutate_call(&compress(&mut state, None, "req-c3"));
    assert_eq!(next["request_id"], "req-c3", "a deliberate new compression is a new request");
}

#[test]
fn a_second_compress_while_one_is_unanswered_sends_nothing() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c1"));
    for (focus, id) in [(None, "req-c2"), (Some("otro"), "req-c3")] {
        let out = compress(&mut state, focus, id);
        assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.mutate", .. })), "{out:?}");
    }
    step(&mut state, Event::Answered { tag, result: Ok(committed_compress()) });
    mutate_call(&compress(&mut state, None, "req-c4"));
}

#[test]
fn a_compress_is_not_sent_while_a_turn_runs() {
    let mut state = open_for_edits();
    state.open.get_mut("s1").expect("open").running = true;
    let out = compress(&mut state, None, "req-c");
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.mutate", .. })), "{out:?}");
    let Some(EditState::Failed(why)) = edit_state(&state) else { panic!("the user is told why") };
    assert_eq!(why.name(), Some("edit.busy"));
}

#[test]
fn a_topic_from_a_field_is_sent_as_the_literal_topic_and_a_slash_argument_as_the_raw_string() {
    let literal = |focus: &str| {
        let mut state = open_for_edits();
        let out = step(
            &mut state,
            Event::CompressSession {
                session_id: "s1".into(),
                focus: Some(focus.into()),
                literal: true,
                request_id: "req-c".into(),
            },
        );
        mutate_call(&out).1["payload"].clone()
    };
    // Text the owner's parser would take as options stays a topic.
    for topic in ["here is what we decided", "the --preview flag bug", "why --aggressive failed"] {
        assert_eq!(
            literal(topic),
            json!({"focus": topic, "preview": false, "partial": false, "keep_last": 2}),
            "{topic}"
        );
    }
    let mut state = open_for_edits();
    let (_, params) = mutate_call(&compress(&mut state, Some("--preview"), "req-c"));
    assert_eq!(params["payload"], json!({"focus": "--preview"}), "the slash command's argument stays raw");
}

#[test]
fn the_commits_own_event_after_its_read_does_not_re_read_and_lose_the_report() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
    let out = step(&mut state, Event::Answered { tag, result: Ok(committed_compress()) });
    let (read_tag, _) = call_tag_pair(&out, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [
            {"role": "assistant", "content": "Ringkasan.", "row_id": 1}],
        "revision": 5, "execution_generation": 8, "running": false, "last_sequence": 11,
        "replay_epoch": "e1", "info": {}, "prompts": [], "pending": []});
    step(&mut state, Event::Answered { tag: read_tag, result: Ok(snapshot) });
    assert_eq!(compress_notices(&state).len(), 1);
    // The owner's announcement of that same commit arrives after all (or again on a replay).
    let out = step(&mut state, compress_commit_event(5));
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.resume", .. })), "{out:?}");
    assert_eq!(compress_notices(&state).len(), 1, "the report survives");
}

#[test]
fn a_snapshot_without_messages_leaves_the_report_for_the_read_that_carries_them() {
    let mut state = open_for_edits();
    let (tag, _) = mutate_call(&compress(&mut state, None, "req-c"));
    let out = step(&mut state, Event::Answered { tag, result: Ok(committed_compress()) });
    let (read_tag, _) = call_tag_pair(&out, "session.resume");
    let bare = json!({"session_id": "s1", "revision": 5, "execution_generation": 8, "running": false,
        "last_sequence": 11, "replay_epoch": "e1", "info": {}, "prompts": [], "pending": []});
    step(&mut state, Event::Answered { tag: read_tag, result: Ok(bare) });
    assert!(compress_notices(&state).is_empty(), "no rows were rebuilt, so nothing to land on yet");
    assert!(state.session("s1").expect("open").compress_report.is_some(), "kept for the next read");
}
