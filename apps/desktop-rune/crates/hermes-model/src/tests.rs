//! `step` as the app drives it: connections, the session list, opening a session, sending
//! through the journal mid-turn, prompts and server requests, gaps and stale answers.

use super::*;
use hermes_gateway::Status;
use hermes_platform::Sensitive;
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
    step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    state
}

fn session_row(id: &str) -> Value {
    json!({"session_id": id, "id": id, "title": "", "message_count": 1, "running": false})
}

/// `(kind, text)` of the open session's rows, then its queued inputs.
fn seen(state: &State) -> Vec<(String, String)> {
    let t = &state.session("s1").expect("open").transcript;
    let mut out: Vec<(String, String)> = t
        .rows
        .iter()
        .map(|r| match &r.entry {
            Entry::User(u) => ("user".into(), u.text.clone()),
            Entry::Assistant(a) => (format!("{:?}", a.state), a.text.clone()),
            Entry::Tool(tool) => ("tool".into(), tool.name.clone()),
            Entry::Notice { kind, text } => (kind.clone(), text.clone()),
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
        Connection { id: "vps".into(), kind: "ssh".into(), label: "VPS".into(), unusable: None },
        Connection { id: "sealed".into(), kind: "remote".into(), label: "S".into(), unusable: Some("sign in".into()) },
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
    let list = call_tag(&ready(&mut state), "session.list");
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "belum terkirim".into() });
    let out = step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert_eq!(out, [Command::Connect { epoch: 1, connection_id: Some("vps".into()), remember: true }]);
    assert!(state.open.is_empty() && state.status.is_none());
    assert_eq!(state.drafts["s1"], "belum terkirim");
    // The new gateway lists first; the old one's late answer (same generation 1) changes nothing.
    let new_list = call_tag(&ready(&mut state), "session.list");
    step(&mut state, Event::Answered { tag: new_list, result: Ok(json!({"sessions": [session_row("baru")]})) });
    step(&mut state, Event::Answered { tag: list, result: Ok(json!({"sessions": [session_row("lama")]})) });
    assert_eq!(state.sessions.rows.iter().map(|r| r.session_id.as_str()).collect::<Vec<_>>(), ["baru"]);
}

#[test]
fn the_list_is_read_one_at_a_time_and_again_after_a_change_meanwhile() {
    let mut state = State::default();
    let first = call_tag(&ready(&mut state), "session.list");
    // Changes while the read is in flight ask for nothing yet.
    for _ in 0..3 {
        assert!(step(&mut state, event("sessions.changed", "", None, json!({}))).is_empty());
    }
    let again = step(&mut state, Event::Answered { tag: first, result: Ok(json!({"sessions": [session_row("a")]})) });
    assert_eq!(state.sessions.rows.len(), 1, "the answer lands");
    let second = call_tag(&again, "session.list");
    let both = json!({"sessions": [session_row("a"), session_row("b")]});
    step(&mut state, Event::Answered { tag: second, result: Ok(both) });
    assert_eq!(state.sessions.rows.len(), 2);
    assert!(!state.sessions.loading);
}

#[test]
fn one_malformed_row_is_set_aside_not_the_whole_list() {
    let mut state = State::default();
    let tag = call_tag(&ready(&mut state), "session.list");
    let broken = json!({"id": "x", "title": "no session_id"});
    let answer = json!({"sessions": [session_row("a"), broken, session_row("b")]});
    step(&mut state, Event::Answered { tag, result: Ok(answer) });
    assert_eq!(state.sessions.rows.len(), 2);
    assert_eq!(state.sessions.rejected.len(), 1, "{:?}", state.sessions.rejected);
}

#[test]
fn opening_a_session_reads_it_then_watches_it_and_a_failed_read_says_why() {
    let mut state = State::default();
    ready(&mut state);
    let tag = call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    step(&mut state, Event::Answered { tag, result: Err(Failure::new("busy")) });
    assert_eq!(state.session("s1").expect("open").read_error.as_deref(), Some("busy"));

    let mut state = State::default();
    ready(&mut state);
    let tag = call_tag(&step(&mut state, Event::OpenSession { session_id: "s1".into() }), "session.resume");
    let snapshot = json!({"messages": [{"role": "user", "content": "halo"}], "last_sequence": 7,
        "replay_epoch": "e1", "revision": 4, "info": {"title": "Sapa"}});
    let out = step(&mut state, Event::Answered { tag, result: Ok(snapshot) });
    assert_eq!(out, [Command::Watch { session_id: "s1".into(), cursor: Some((7, "e1".into())) }]);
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
    let params = json!({"session_id": "s1", "text": "antre"});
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
    assert_eq!(out.last(), Some(&Command::Watch { session_id: "s1".into(), cursor: Some((10, "e1".into())) }));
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
    call_tag(&ready(&mut state), "session.list");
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
