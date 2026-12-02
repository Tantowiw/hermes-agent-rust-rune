//! Slash commands as commands: what a typed line resolves to, what is sent (and what is never
//! sent), the catalog's life, and the popover's list.

use super::*;
use crate::composer::{CompletionKind, ItemKind};
use crate::support::{answer, call, calls, ready, refused};
use crate::transcript::Entry;
use crate::{Event, step};
use serde_json::json;

fn catalog_json() -> Value {
    json!({
        "canon": {"/compact": "/compress", "/q": "/queue"},
        "commands": {
            "/logs": {"desktop": "terminal"},
            "/hubmaster": {"desktop": "messaging"},
            "/model": {"desktop": "hidden"},
            "/goal": {"argument_mode": "text"},
            "/curator": {"desktop": "advanced", "desktop_subcommands": ["status", "run"]},
            "/work": {}
        },
        "retired": {"/set_home": "`/set-home` is now `/sethome`."},
        "skills": {"/work": {"origin": "local", "usage": 5}, "/bundled": {"origin": "bundled", "usage": 0}},
        "pairs": [["/new", "Start a new session"], ["/branch", "Branch"], ["/goal", "Set a goal"], ["/logs", "Logs"]]
    })
}

/// `s1` open and read, with its catalog answered when `catalog` is given.
fn session(catalog: Option<Value>) -> State {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "execution_generation": 8,
        "running": false, "last_sequence": 10, "replay_epoch": "e1", "info": {"title": "Awal"}, "prompts": [],
        "pending": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    if let Some(catalog) = catalog {
        let (tag, _) = call(&out, "commands.catalog");
        answer(&mut state, tag, Ok(catalog));
    }
    state
}

/// Type `text` into the session's draft and send it under `input`.
fn send(state: &mut State, text: &str, input: &str) -> Vec<Command> {
    step(state, Event::DraftChanged { session_id: "s1".into(), text: text.into() });
    step(state, Event::Send { session_id: "s1".into(), input_id: input.into() })
}

fn submits(commands: &[Command]) -> Vec<Value> {
    commands
        .iter()
        .filter_map(|c| if let Command::Submit { params, .. } = c { Some(params.clone()) } else { None })
        .collect()
}

/// The notices of the open session as `(kind, text)`.
fn notices(state: &State) -> Vec<String> {
    state
        .session("s1")
        .expect("open")
        .transcript
        .rows
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Notice { kind, text } if kind == "slash" => Some(text.english()),
            _ => None,
        })
        .collect()
}

fn resolved(text: &str) -> Resolved {
    resolve(Catalog::parse(&catalog_json()).as_ref(), text)
}

#[test]
fn only_a_slash_that_starts_a_name_is_a_command() {
    for prose in ["halo", "/usr/local/bin ada di mana", "jalankan /clean", "", "   "] {
        assert_eq!(resolved(prose), Resolved::Prompt, "{prose:?}");
    }
    assert_eq!(resolved("/"), Resolved::Empty);
    assert_eq!(resolved("/   kata"), Resolved::Empty);
    // The argument keeps what is inside it; only the space after the name is the parser's.
    assert_eq!(
        resolved("/goal  satu\n  dua"),
        Resolved::Exec { command: "goal  satu\n  dua".into(), name: "goal".into(), arg: "satu\n  dua".into() }
    );
    // Case does not matter, and neither does `_` for `-`.
    assert_eq!(resolved("/NEW baru"), Resolved::Action(Action::New, "baru".into()));
    assert_eq!(resolved("/reset"), Resolved::Action(Action::New, String::new()));
    // The catalog's alias reaches the table's row.
    assert_eq!(resolved("/compact"), Resolved::Action(Action::Compress, String::new()));
    assert_eq!(resolved("/compress fokusku"), Resolved::Action(Action::Compress, "fokusku".into()));
}

#[test]
fn what_the_desktop_cannot_run_answers_with_a_notice_and_sends_nothing() {
    let name_of = |text: &str| match resolved(text) {
        Resolved::Said(t) => t.name().map(str::to_owned),
        other => panic!("{text}: {other:?}"),
    };
    assert_eq!(name_of("/logs").as_deref(), Some("slash.no_surface.terminal"));
    assert_eq!(name_of("/density").as_deref(), Some("slash.no_surface.terminal"), "terminal-only, in no registry");
    assert_eq!(name_of("/hubmaster").as_deref(), Some("slash.no_surface.messaging"));
    assert_eq!(name_of("/branch").as_deref(), Some("slash.later"));
    assert_eq!(resolved("/set-home"), Resolved::Said(Text::raw("`/set-home` is now `/sethome`.")));
    // A command with a subcommand list forwards only those, even with no surface of its own; any
    // other use of it says why it has none.
    assert_eq!(name_of("/curator").as_deref(), Some("slash.no_surface.advanced"));
    assert_eq!(name_of("/curator purge").as_deref(), Some("slash.no_surface.advanced"));
    assert!(matches!(resolved("/curator status"), Resolved::Exec { .. }));
    assert_eq!(name_of("/skills").as_deref(), Some("slash.needs_subcommand"));
    assert_eq!(name_of("/skills install x").as_deref(), Some("slash.subcommand_refused"));
    assert!(matches!(resolved("/skills pending"), Resolved::Exec { .. }));
    // Not in the catalog at all: the gateway's (a skill, a quick command).
    assert!(matches!(resolved("/some-skill do it"), Resolved::Exec { .. }));
}

#[test]
fn a_command_is_run_not_sent_as_a_prompt() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/work perbaiki bocor", "i1");
    assert!(submits(&out).is_empty(), "a command is never a prompt: {out:?}");
    let (tag, params) = call(&out, "slash.exec");
    assert_eq!(params, json!({"session_id": "s1", "command": "work perbaiki bocor"}));
    assert_eq!(state.drafts.get("s1"), None, "the draft is cleared once the command runs");
    // Its output is a line of the transcript, under the command's name.
    answer(&mut state, tag, Ok(json!({"output": "selesai"})));
    assert_eq!(notices(&state), ["/work\nselesai"]);
    // Ordinary words are a prompt, and `/usr/local` is words.
    let out = send(&mut state, "lihat /usr/local", "i2");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "lihat /usr/local"})]);
}

#[test]
fn a_command_runs_at_once_while_a_turn_runs_and_never_with_attachments() {
    let mut state = session(Some(catalog_json()));
    let running = json!({"type": "session.info", "session_id": "s1", "payload": {"running": true}});
    let frame: hermes_wire::EventFrame = serde_json::from_value(running).expect("a frame");
    step(
        &mut state,
        Event::Gateway { epoch: 0, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } },
    );
    assert!(state.session("s1").is_some_and(|o| o.running));
    let out = send(&mut state, "/status", "i1");
    assert_eq!(calls(&out, "slash.exec").len(), 1, "not queued behind the turn");
    assert!(submits(&out).is_empty());

    // With an attachment: nothing runs, the words and the file stay, and the composer says why.
    state.composers.entry("s1".into()).or_default().attachments.push(crate::composer::Attachment {
        id: "a1".into(),
        name: "x.txt".into(),
        kind: crate::composer::AttachKind::File,
        state: crate::composer::AttachState::Ready,
        path: None,
        mime: None,
        ref_text: Some("@file:x.txt".into()),
        pasted: None,
        preview: None,
    });
    let out = send(&mut state, "/status", "i2");
    assert!(calls(&out, "slash.exec").is_empty() && submits(&out).is_empty());
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("/status"));
    assert_eq!(
        state.session("s1").and_then(|o| o.control_error.as_ref()).and_then(Text::name),
        Some("slash.attachments")
    );
}

#[test]
fn a_command_the_worker_cannot_run_goes_to_the_dispatcher_and_keeps_the_real_failure() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/work x", "i1");
    let (tag, _) = call(&out, "slash.exec");
    let out = answer(&mut state, tag, Err(refused("worker crashed")));
    let (tag, params) = call(&out, "command.dispatch");
    assert_eq!(params, json!({"session_id": "s1", "name": "work", "arg": "x"}));
    // The dispatcher only says it is no quick command: the worker's failure is the one shown.
    answer(&mut state, tag, Err(refused("not a quick/plugin/bundle/skill command: work")));
    assert_eq!(notices(&state), ["/work failed: worker crashed"]);

    // Any other failure of the dispatcher is its own.
    let out = send(&mut state, "/work y", "i2");
    let (tag, _) = call(&out, "slash.exec");
    let out = answer(&mut state, tag, Err(refused("worker crashed")));
    let (tag, _) = call(&out, "command.dispatch");
    answer(&mut state, tag, Err(refused("boom")));
    assert_eq!(notices(&state).last().map(String::as_str), Some("boom"));
}

#[test]
fn a_directive_that_sends_shows_what_the_gateway_says_and_sends_what_it_says() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/work bocor", "i1");
    let (tag, _) = call(&out, "slash.exec");
    let out = answer(&mut state, tag, Err(refused("not run here")));
    let (tag, _) = call(&out, "command.dispatch");
    // The skill's expanded body is for the model; the transcript shows the invocation.
    let dispatch = json!({"type": "skill", "name": "work", "message": "BODY of the skill", "display": "/work bocor"});
    let out = answer(&mut state, tag, Ok(dispatch));
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "BODY of the skill"})]);
    let shown = &state.session("s1").expect("open").transcript.queued[0].text;
    assert_eq!(shown, "/work bocor");

    // `prefill` puts words in the draft (when it is empty) and says its notice.
    let out = send(&mut state, "/work lagi", "i2");
    let (tag, _) = call(&out, "slash.exec");
    let reply = json!({"type": "prefill", "message": "tulis tes untuk", "notice": "isi dulu"});
    answer(&mut state, tag, Ok(reply));
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("tulis tes untuk"));
    assert_eq!(notices(&state).last().map(String::as_str), Some("/work\nisi dulu"));
}

#[test]
fn an_alias_directive_runs_its_target_and_a_loop_ends() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/work a", "i1");
    let (tag, _) = call(&out, "slash.exec");
    let out = answer(&mut state, tag, Ok(json!({"type": "alias", "target": "goal"})));
    let (tag, params) = call(&out, "slash.exec");
    assert_eq!(params["command"], "goal a", "the target runs with the same argument");
    // A target that answers with an alias again and again is stopped.
    let mut tag = tag;
    for _ in 0..6 {
        let out = answer(&mut state, tag.clone(), Ok(json!({"type": "alias", "target": "goal"})));
        match calls(&out, "slash.exec").pop() {
            Some((next, _)) => tag = next,
            None => break,
        }
    }
    assert!(notices(&state).last().is_some_and(|n| !n.is_empty()), "{:?}", notices(&state));
}

#[test]
fn new_creates_a_session_and_opens_it() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/new refactor", "i1");
    let (tag, params) = call(&out, "session.create");
    assert_eq!(params, json!({"source": "gui", "request_id": "i1", "title": "refactor"}));
    let snapshot = json!({"session_id": "n1", "stored_session_id": "n1", "messages": [], "revision": 0,
        "execution_generation": 0, "running": false, "last_sequence": 0, "replay_epoch": "e9", "info": {},
        "prompts": [], "pending": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    assert_eq!(state.active_session.as_deref(), Some("n1"));
    assert!(state.session("n1").is_some_and(|o| o.revision == Some(0)));
    assert!(out.iter().any(|c| matches!(c, Command::Watch { session_id, .. } if session_id == "n1")));
    assert_eq!(calls(&out, "commands.catalog").len(), 1, "the new session reads its own catalog");

    // A refusal says so in the session it was typed in.
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/new", "i2");
    let (tag, _) = call(&out, "session.create");
    answer(&mut state, tag, Err(refused("no room")));
    assert_eq!(state.active_session.as_deref(), Some("s1"));
    assert_eq!(notices(&state), ["/new failed: no room"]);
}

#[test]
fn title_stop_queue_and_steer_are_done_here() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/title Judul Baru", "i1");
    let (_, params) = call(&out, "session.mutate");
    assert_eq!(params["operation"], "rename");
    assert_eq!(params["request_id"], "i1", "the send's id names the edit");
    assert_eq!(params["payload"]["title"], "Judul Baru");
    send(&mut state, "/title", "i2");
    assert_eq!(notices(&state), ["Usage: /title <name>"]);

    // /queue sends its text as a prompt behind a turn; with nothing running it is an ordinary send.
    let out = send(&mut state, "/queue nanti saja", "i3");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "nanti saja"})]);
    // /stop with nothing running does nothing (no generation to fence on).
    let out = send(&mut state, "/stop", "i4");
    assert!(calls(&out, "session.interrupt").is_empty());
}

#[test]
fn the_view_owns_the_theme_and_the_overlays() {
    let mut state = session(Some(catalog_json()));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "/skin dark".into() });
    assert_eq!(view_command(&state, "s1"), Some(ViewCommand::Skin("dark".into())));
    // The model does not send it anywhere, and leaves it for the view to clear.
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("/skin dark"));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "/model".into() });
    assert_eq!(view_command(&state, "s1"), Some(ViewCommand::Model));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "/resume bug".into() });
    assert_eq!(view_command(&state, "s1"), Some(ViewCommand::Resume("bug".into())));
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "/new".into() });
    assert_eq!(view_command(&state, "s1"), None);
}

#[test]
fn the_catalog_is_read_once_per_session_and_again_when_it_is_old() {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "last_sequence": 1, "replay_epoch": "e", "info": {}, "prompts": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    let (catalog_tag, params) = call(&out, "commands.catalog");
    assert_eq!(params, json!({"session_id": "s1"}));
    // Typing a slash while it is being read does not ask again.
    let typed =
        step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: "/".into() });
    assert!(calls(&typed, "commands.catalog").is_empty());

    let out = answer(&mut state, catalog_tag.clone(), Ok(catalog_json()));
    let after =
        out.iter().find_map(|c| if let Command::After { id, millis, .. } = c { Some((*id, *millis)) } else { None });
    let (timer, millis) = after.expect("an hour's timer");
    assert_eq!(millis, 60 * 60 * 1000);
    assert!(timer & TIMER != 0);
    assert!(state.slash.catalog("s1").is_some());
    // An answer for a read that was replaced changes nothing.
    answer(&mut state, catalog_tag, Ok(json!({"commands": {}})));
    assert!(state.slash.catalog("s1").is_some_and(|c| c.meta("/logs").is_some()));

    // The hour passes: the next slash asks again (and only once).
    let epoch = state.epoch();
    step(&mut state, Event::Page(crate::PageEvent::Elapsed { epoch, id: timer }));
    assert!(state.slash.catalog("s1").is_none());
    let typed =
        step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: "/".into() });
    assert_eq!(calls(&typed, "commands.catalog").len(), 1);
    let typed =
        step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: "/s".into() });
    assert!(calls(&typed, "commands.catalog").is_empty());
}

#[test]
fn a_skill_that_moved_makes_every_catalog_old() {
    let mut state = session(Some(catalog_json()));
    assert!(state.slash.catalog("s1").is_some());
    let frame: hermes_wire::EventFrame =
        serde_json::from_value(json!({"type": "skills.changed", "payload": {}})).expect("a frame");
    let out = step(
        &mut state,
        Event::Gateway { epoch: 0, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } },
    );
    assert!(state.slash.catalog("s1").is_none());
    assert_eq!(calls(&out, "commands.catalog").len(), 1, "the open session reads its catalog again");
}

#[test]
fn a_catalog_that_failed_is_tried_again_by_its_timer_and_not_by_every_key() {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "last_sequence": 1, "replay_epoch": "e", "info": {}, "prompts": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    let (catalog_tag, _) = call(&out, "commands.catalog");
    let out = answer(
        &mut state,
        catalog_tag,
        Err(Failure { code: Some(-32601), message: "no method".into(), data: None, local: None }),
    );
    let timer = out
        .iter()
        .find_map(|c| if let Command::After { id, millis, .. } = c { Some((*id, *millis)) } else { None })
        .expect("a retry timer");
    assert!(timer.1 < 5 * 60 * 1000);
    let typed =
        step(&mut state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Slash, query: "/".into() });
    assert!(calls(&typed, "commands.catalog").is_empty(), "no storm of reads against a gateway without it");
    // Without a catalog the gateway still decides: the line runs.
    let out = send(&mut state, "/anything", "i1");
    assert_eq!(calls(&out, "slash.exec").len(), 1);
}

#[test]
fn a_path_answer_is_reused_for_fifteen_seconds() {
    let mut state = session(Some(catalog_json()));
    let ask = |state: &mut State, word: &str| {
        step(state, Event::Complete { session_id: "s1".into(), kind: CompletionKind::Path, query: word.into() })
    };
    let out = ask(&mut state, "@src/");
    let (tag, _) = call(&out, "complete.path");
    let out = answer(&mut state, tag, Ok(json!({"items": [{"text": "@file:src/a.rs", "display": "a.rs"}]})));
    let (timer, millis) = out
        .iter()
        .find_map(|c| if let Command::After { id, millis, .. } = c { Some((*id, *millis)) } else { None })
        .expect("a 15 s timer");
    assert_eq!(millis, 15_000);
    // The same word again: shown at once, nothing asked.
    let out = ask(&mut state, "@src/");
    assert!(calls(&out, "complete.path").is_empty(), "{out:?}");
    let shown = state.composers["s1"].completion.as_ref().expect("a completion");
    assert!(!shown.loading && shown.items.len() == 1);
    // Another word is asked.
    let out = ask(&mut state, "@docs/");
    let (docs_tag, _) = call(&out, "complete.path");
    answer(&mut state, docs_tag, Ok(json!({"items": []})));
    // Fifteen seconds later the first is asked again.
    let epoch = state.epoch();
    step(&mut state, Event::Page(crate::PageEvent::Elapsed { epoch, id: timer }));
    assert_eq!(calls(&ask(&mut state, "@src/"), "complete.path").len(), 1);
}

fn item(text: &str, kind: ItemKind) -> crate::composer::CompletionItem {
    crate::composer::CompletionItem { text: text.into(), display: format!("/{text}"), meta: String::new(), kind }
}

#[test]
fn the_popover_lists_what_this_client_runs_and_what_is_used_first() {
    let catalog = Catalog::parse(&catalog_json()).expect("a catalog");
    let items = vec![
        item("new", ItemKind::Command),
        item("reset", ItemKind::Command),
        item("branch", ItemKind::Command),
        item("logs", ItemKind::Command),
        item("model", ItemKind::Command),
        item("bundled", ItemKind::Skill),
        item("alpha", ItemKind::Skill),
        item("work", ItemKind::Skill),
        item("q", ItemKind::Command),
    ];
    let names = |v: Vec<crate::composer::CompletionItem>| v.into_iter().map(|i| i.text).collect::<Vec<_>>();
    // Browsing `/`: no aliases, nothing Electron does that this client does not, nothing without a
    // desktop surface, nothing hidden; skills by how much they are used, and the bundled skill
    // nobody has used left out.
    assert_eq!(names(offer(Some(&catalog), "/", items.clone(), false)), ["new", "work", "alpha"]);
    // A typed query is a search: it never hides a match, and an alias typed in full shows.
    assert_eq!(names(offer(Some(&catalog), "/bund", vec![item("bundled", ItemKind::Skill)], false)), ["bundled"]);
    assert_eq!(names(offer(Some(&catalog), "/reset", vec![item("reset", ItemKind::Command)], false)), ["reset"]);
    // Without a catalog the table alone cuts the list.
    assert_eq!(names(offer(None, "/", items, false)), ["new", "alpha", "bundled", "work"]);
}

#[test]
fn a_commands_argument_completions_are_cut_to_the_subcommands_it_may_forward() {
    let catalog = Catalog::parse(&catalog_json()).expect("a catalog");
    let items =
        || vec![item("pending", ItemKind::Other), item("approve", ItemKind::Other), item("install", ItemKind::Other)];
    let names = |v: Vec<crate::composer::CompletionItem>| v.into_iter().map(|i| i.text).collect::<Vec<_>>();
    assert_eq!(names(offer(Some(&catalog), "/skills ", items(), true)), ["pending", "approve"]);
    // Once an allowed word is complete the gateway owns what follows; a refused word offers nothing.
    assert_eq!(names(offer(Some(&catalog), "/skills pending ", items(), true)).len(), 3);
    assert!(offer(Some(&catalog), "/skills install ", items(), true).is_empty());
    // A command with no list is not cut.
    assert_eq!(names(offer(Some(&catalog), "/goal ", items(), true)).len(), 3);
}

#[test]
fn the_argument_mode_says_whether_enter_sends_or_accepts() {
    let state = session(Some(catalog_json()));
    assert_eq!(argument_mode(&state, "s1", "/goal tulis"), Some(ArgMode::Text), "the catalog's");
    assert_eq!(argument_mode(&state, "s1", "/title x"), Some(ArgMode::Text), "the table's");
    assert_eq!(argument_mode(&state, "s1", "/skin da"), Some(ArgMode::Options));
    assert_eq!(argument_mode(&state, "s1", "/resume "), Some(ArgMode::Mixed));
    assert_eq!(argument_mode(&state, "s1", "/work "), None);
}

fn running(state: &mut State) {
    let frame: hermes_wire::EventFrame =
        serde_json::from_value(json!({"type": "session.info", "session_id": "s1", "payload": {"running": true}}))
            .expect("a frame");
    step(state, Event::Gateway { epoch: 0, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } });
}

#[test]
fn a_skills_message_while_a_turn_runs_is_queued_never_a_redirect_and_the_draft_stays() {
    let mut state = session(Some(catalog_json()));
    running(&mut state);
    // Busy mode `interrupt`: a typed message would redirect the turn; a command's message must not.
    let mode = state.busy_modes.get("s1").cloned();
    let _ = mode;
    let out = send(&mut state, "/work bocor", "i1");
    let (tag, _) = call(&out, "slash.exec");
    let out = answer(&mut state, tag, Err(refused("not run here")));
    let (tag, _) = call(&out, "command.dispatch");
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "pesan berikutnya".into() });
    let dispatch = json!({"type": "skill", "name": "work", "message": "BODY of the skill", "display": "/work bocor"});
    let out = answer(&mut state, tag, Ok(dispatch));
    assert!(calls(&out, "session.redirect").is_empty() && calls(&out, "session.steer").is_empty(), "{out:?}");
    assert_eq!(submits(&out), [json!({"session_id": "s1", "text": "BODY of the skill", "queued": true})]);
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("pesan berikutnya"), "what is typed stays");
}

#[test]
fn new_is_made_in_the_profile_in_view_and_a_late_answer_does_not_take_the_window() {
    let mut state = session(Some(catalog_json()));
    state.profile = Some("work".into());
    let out = send(&mut state, "/new", "i1");
    let (tag, params) = call(&out, "session.create");
    assert_eq!(params["profile"], "work", "the profile rides, as every session call's does");
    // The user looks at another profile and another session before the answer.
    state.profile = None;
    let snapshot = json!({"session_id": "n1", "messages": [], "revision": 0, "execution_generation": 0,
        "running": false, "last_sequence": 0, "replay_epoch": "e9", "info": {}, "prompts": []});
    step(&mut state, Event::OpenSession { session_id: "s1".into() });
    state.active_session = Some("s2".into());
    answer(&mut state, tag, Ok(snapshot));
    assert_eq!(state.active_session.as_deref(), Some("s2"), "the window is not taken back");
    assert_eq!(
        state.session("n1").and_then(|o| o.profile.clone()).as_deref(),
        Some("work"),
        "the session lives where it was made"
    );
}

#[test]
fn an_answer_that_runs_another_command_does_not_clear_what_was_typed_since() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/work a", "i1");
    let (tag, _) = call(&out, "slash.exec");
    step(&mut state, Event::DraftChanged { session_id: "s1".into(), text: "pesan berikutnya".into() });
    answer(&mut state, tag, Ok(json!({"type": "alias", "target": "/goal"})));
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("pesan berikutnya"));
}

#[test]
fn a_command_outside_the_table_waits_for_the_catalog_and_is_never_guessed() {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    let snapshot = json!({"session_id": "s1", "messages": [], "revision": 4, "last_sequence": 1, "replay_epoch": "e", "info": {}, "prompts": []});
    let out = answer(&mut state, tag, Ok(snapshot));
    let (catalog_tag, _) = call(&out, "commands.catalog");
    // The catalog is still being read: the gateway would run `/update`, so nothing is sent.
    let out = send(&mut state, "/update", "i1");
    assert!(calls(&out, "slash.exec").is_empty() && submits(&out).is_empty(), "{out:?}");
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("/update"), "the line stays");
    assert_eq!(
        state.session("s1").and_then(|o| o.control_error.as_ref()).and_then(Text::name),
        Some("slash.catalog_loading")
    );
    // The table's own commands do not need it.
    assert_eq!(calls(&send(&mut state, "/status", "i2"), "slash.exec").len(), 1);
    // Once it is known, a command the desktop may not run says so and sends nothing.
    let catalog = json!({"commands": {"/update": {"desktop": "terminal"}}});
    answer(&mut state, catalog_tag, Ok(catalog));
    let out = send(&mut state, "/update", "i3");
    assert!(calls(&out, "slash.exec").is_empty());
    assert!(notices(&state).last().is_some_and(|n| n.contains("terminal")), "{:?}", notices(&state));
}

#[test]
fn a_typed_compress_is_a_fenced_mutation_never_a_prompt() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/compress fokus ringkasan", "i1");
    assert!(submits(&out).is_empty(), "a command is never a prompt: {out:?}");
    let (_, params) = call(&out, "session.mutate");
    assert_eq!(
        params,
        json!({"session_id": "s1", "request_id": "i1", "expected_revision": 4, "expected_generation": 8,
            "operation": "compress", "payload": {"focus": "fokus ringkasan"}}),
        "fenced by revision AND generation, the focus is the raw argument string"
    );
    assert_eq!(state.drafts.get("s1"), None, "the draft is cleared once the command runs");
}

#[test]
fn a_compress_without_a_focus_and_its_alias_send_an_empty_payload() {
    let mut state = session(Some(catalog_json()));
    let out = send(&mut state, "/compress", "i1");
    let (_, params) = call(&out, "session.mutate");
    assert_eq!((params["operation"].as_str(), &params["payload"]), (Some("compress"), &json!({})));
    let edit = crate::edits::Edit::Compress { focus: None, literal: false };
    assert!(state.session("s1").expect("open").edit.as_ref().is_some_and(|p| p.edit == edit));
    // The alias is the same command: while the first is unanswered a second one sends nothing
    // (it would summarise the summary), whichever name it comes by.
    let out = send(&mut state, "/compact", "i2");
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.mutate", .. })), "{out:?}");
}

#[test]
fn a_compress_that_cannot_be_sent_keeps_the_line_the_user_typed() {
    let mut state = session(Some(catalog_json()));
    state.open.get_mut("s1").expect("open").running = true;
    let out = send(&mut state, "/compress fokus ringkasan", "i1");
    assert!(out.iter().all(|c| !matches!(c, Command::Call { method: "session.mutate", .. })), "{out:?}");
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("/compress fokus ringkasan"));
}

#[test]
fn a_compress_is_not_run_with_attachments() {
    let mut state = session(Some(catalog_json()));
    // An attachment in the composer: the line stays, nothing is sent (Prompt 9's rule).
    state.composers.entry("s1".into()).or_default().attachments.push(crate::composer::Attachment {
        id: "a1".into(),
        name: "tempel".into(),
        kind: crate::composer::AttachKind::File,
        state: crate::composer::AttachState::Ready,
        path: None,
        mime: None,
        ref_text: Some("@file:tempel".into()),
        pasted: None,
        preview: None,
    });
    let out = send(&mut state, "/compress", "i1");
    assert!(calls(&out, "session.mutate").is_empty(), "attachments stay with the draft: {out:?}");
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("/compress"));
}
