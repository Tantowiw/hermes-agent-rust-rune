//! The connection UI as a user drives it: what each status says and offers, and that the picker
//! and the buttons reach the model (and through it the bridge).

use super::*;
use crate::connection::{Tone, status_text};
use hermes_gateway::{GatewayEvent, Status};
use hermes_model::Connection;
use rune::{Env, Runtime};
use std::cell::RefCell;
use std::rc::Rc;

/// A port that records what it was sent and hands out queued events.
#[derive(Clone, Default)]
struct Fake {
    sent: Rc<RefCell<Vec<Command>>>,
    events: Rc<RefCell<Vec<Event>>>,
    opened: Rc<RefCell<u32>>,
    ids: Rc<std::cell::Cell<u32>>,
}

impl Port for Fake {
    fn send(&self, commands: Vec<Command>) {
        self.sent.borrow_mut().extend(commands);
    }
    fn drain(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
    fn open_electron(&self) -> Result<(), String> {
        *self.opened.borrow_mut() += 1;
        Ok(())
    }
    fn new_id(&self) -> String {
        let n = self.ids.get() + 1;
        self.ids.set(n);
        format!("id-{n}")
    }
}

fn connections() -> Event {
    let c = |id: &str, kind: &str, label: &str, unusable: Option<&str>| Connection {
        id: id.into(),
        kind: kind.into(),
        label: label.into(),
        unusable: unusable.map(str::to_owned),
    };
    Event::ConnectionsLoaded {
        connections: vec![
            c("local", "local", "This device", None),
            c("vps", "ssh", "VPS", None),
            c("sealed", "remote", "Lab", Some("its token is kept in the Electron app's keychain")),
        ],
        last_used: Some("vps".into()),
    }
}

fn app_with(status: Option<Status>) -> (App, Fake) {
    let fake = Fake::default();
    let mut app = App::default();
    app.set_port(Box::new(fake.clone()));
    app.dispatch(connections());
    if let Some(status) = status {
        let epoch = app.model.epoch();
        app.dispatch(Event::Gateway { epoch, event: GatewayEvent::Status(status) });
    }
    app.poll();
    fake.sent.borrow_mut().clear();
    (app, fake)
}

fn press(rt: &mut Runtime<App>, key: &str) {
    rt.frame(0.0);
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn runtime(app: App) -> Runtime<App> {
    Runtime::new(app, app_view, (960.0, 640.0), Env { system_dark: false, scale: 1.0 })
}

#[test]
fn the_launch_connection_opens_and_says_what_it_is_doing() {
    let (app, _) = app_with(None);
    assert_eq!(app.model.active_connection.as_deref(), Some("vps"));
    // Chosen, not reporting yet: it says which.
    assert_eq!(status_text(&app).title, "Connecting to VPS…");
    assert_eq!(status_text(&App::default()).title, "Loading saved connections…");
    let (app, _) = app_with(Some(Status::Discovering));
    let s = status_text(&app);
    assert_eq!((s.title.as_str(), s.tone, s.retry), ("Starting Hermes…", Tone::Busy, false));
    assert!(s.detail.unwrap_or_default().contains("can take a minute"), "a cold start is explained");
}

#[test]
fn a_reconnect_shows_its_last_reason_and_can_be_hurried() {
    let reconnecting =
        || Status::Reconnecting { attempt: 3, retry_at: Default::default(), last_error: "connection reset".into() };
    // Never connected yet (a cold start past the wait, a host that is down): not a "drop".
    let (app, _) = app_with(Some(reconnecting()));
    let s = status_text(&app);
    assert_eq!(s.title, "Still trying to reach VPS… (attempt 3)");
    assert!(s.detail.unwrap_or_default().contains("connection reset"));
    // Connected before: the connection dropped.
    let (mut app, fake) = app_with(Some(Status::Ready));
    let epoch = app.model.epoch();
    app.dispatch(Event::Gateway { epoch, event: GatewayEvent::Status(reconnecting()) });
    app.poll();
    fake.sent.borrow_mut().clear();
    let s = status_text(&app);
    assert_eq!(s.title, "Reconnecting… (attempt 3)");
    assert!(s.detail.unwrap_or_default().contains("dropped: connection reset"));
    let mut rt = runtime(app);
    press(&mut rt, "retry");
    rt.state.poll();
    assert_eq!(*fake.sent.borrow(), [Command::Reconnect]);
}

#[test]
fn a_permanent_failure_and_a_lost_sign_in_offer_a_retry_and_the_hermes_app() {
    for status in
        [Status::Failed { reason: "no hermes found".into() }, Status::SignInRequired { reason: "Expired.".into() }]
    {
        let (app, fake) = app_with(Some(status));
        let s = status_text(&app);
        assert_eq!((s.tone, s.retry, s.open_electron), (Tone::Problem, true, true), "{s:?}");
        let mut rt = runtime(app);
        press(&mut rt, "open-electron");
        assert_eq!(*fake.opened.borrow(), 1);
    }
    let (app, _) = app_with(Some(Status::WaitingForUpdate { reason: "An update is installing.".into() }));
    let s = status_text(&app);
    assert_eq!((s.title.as_str(), s.retry), ("Hermes is updating", false));
    // No connection could be chosen at all (no Hermes home): nothing to retry, the app still opens.
    let mut app = App::default();
    let reason = "No Hermes home was found.".to_owned();
    app.dispatch(Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Failed { reason }) });
    let s = status_text(&app);
    assert_eq!((s.retry, s.open_electron), (false, true));
}

#[test]
fn the_picker_switches_connections_but_not_to_one_it_cannot_dial() {
    let (app, fake) = app_with(Some(Status::Ready));
    assert_eq!(status_text(&app).title, "Connected to VPS");
    let mut rt = runtime(app);
    press(&mut rt, "connection-picker");
    assert!(rt.state.picker_open);
    press(&mut rt, "connection-sealed");
    rt.state.poll();
    assert!(fake.sent.borrow().is_empty(), "a sealed connection is not dialed");
    press(&mut rt, "connection-local");
    rt.state.poll();
    assert_eq!(*fake.sent.borrow(), [Command::Connect { epoch: 1, connection_id: None, remember: true }]);
    assert!(!rt.state.picker_open);
    assert_eq!(status_text(&rt.state).title, "Connecting to This device…");
}

#[test]
fn the_ports_events_reach_the_model_and_its_commands_reach_the_port() {
    let (mut app, fake) = app_with(None);
    let epoch = app.model.epoch();
    fake.events.borrow_mut().push(Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
    assert!(app.poll());
    // The live feed and the first stored page are read together.
    assert!(matches!(
        &fake.sent.borrow()[..],
        [Command::Call { method: "session.list", .. }, Command::Call { method: "session.list", .. }]
    ));
    assert!(!app.poll(), "nothing new");
}

// ── Fase 2a prompt 4: the session list, the transcript, the header and the model menu ──────────

use crate::scenes;
use hermes_model::{ListPage, Tag};
use serde_json::json;

fn scene(build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let fake = Fake::default();
    let mut app = App::default();
    app.set_port(Box::new(fake.clone()));
    build(&mut app);
    app.poll();
    fake.sent.borrow_mut().clear();
    (runtime(app), fake)
}

/// The commands the app handed the port since the last look.
fn sent(rt: &mut Runtime<App>, fake: &Fake) -> Vec<Command> {
    rt.state.poll();
    std::mem::take(&mut *fake.sent.borrow_mut())
}

fn mutate(commands: &[Command]) -> serde_json::Value {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { method: "session.mutate", params, .. } => Some(params.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no session.mutate in {commands:?}"))
}

fn mounted(rt: &Runtime<App>, prefix: &str, n: usize) -> usize {
    (0..n).filter(|i| rt.find(&format!("{prefix}{i}")).is_some()).count()
}

#[test]
fn the_sidebar_lists_sessions_opens_one_and_reads_more_pages() {
    let (mut rt, fake) = scene(|app| scenes::connected(app, 120, true));
    rt.frame(0.0);
    // A virtual list: the rows near the top are built, the 120th is not.
    assert!(rt.find("session-s-0").is_some() && rt.find("session-s-119").is_none());
    let built = (0..120).filter(|i| rt.find(&format!("session-s-{i}")).is_some()).count();
    assert!((5..60).contains(&built), "{built} rows mounted");

    press(&mut rt, "session-s-2");
    let commands = sent(&mut rt, &fake);
    assert!(matches!(&commands[..], [Command::Call { method: "session.resume", .. }]), "{commands:?}");
    assert_eq!(rt.state.model.active_session.as_deref(), Some("s-2"));

    // Scrolled to the end, the footer reads the next stored page.
    for _ in 0..40 {
        rt.wheel(100.0, 300.0, -400.0);
        rt.frame(1.0 / 60.0);
    }
    press(&mut rt, "sessions-more");
    let commands = sent(&mut rt, &fake);
    let Some(Command::Call { tag: Tag::ListSessions { page: ListPage::More, .. }, params, .. }) = commands.first()
    else {
        panic!("{commands:?}")
    };
    assert_eq!(params["cursor"], "next");
}

#[test]
fn a_session_row_shows_its_title_or_what_it_opened_with() {
    use crate::sidebar::{row_detail, row_title};
    let row = |v: serde_json::Value| serde_json::from_value(v).expect("a row");
    let titled = row(json!({"session_id": "a", "id": "a", "title": " Rencana ", "message_count": 1, "running": false}));
    assert_eq!((row_title(&titled).as_str(), row_detail(&titled).as_str()), ("Rencana", "1 message"));
    let preview =
        row(json!({"session_id": "b", "id": "b", "title": "", "preview": "Halo, tolong bantu", "message_count": 9,
        "running": false, "model": "m1"}));
    assert_eq!(
        (row_title(&preview).as_str(), row_detail(&preview).as_str()),
        ("Halo, tolong bantu", "9 messages · m1")
    );
    let blank = row(json!({"session_id": "c", "id": "c", "title": "", "message_count": 0, "running": false}));
    assert_eq!(row_title(&blank), "New session");
}

#[test]
fn a_long_transcript_mounts_only_the_rows_near_the_viewport() {
    let (mut rt, _) = scene(|app| scenes::long_session(app, 2_000));
    rt.frame(0.0);
    let rows = rt.state.active().map(|o| o.transcript.rows.len());
    assert_eq!(rows, Some(2_000));
    // Pinned to the bottom: the newest rows are built, the oldest are not.
    assert!(rt.find("row-1999").is_some() && rt.find("row-0").is_none());
    let built = mounted(&rt, "row-", 2_000);
    assert!((3..80).contains(&built), "{built} of 2000 rows mounted");

    // The work does not grow with the length: 2,000 rows build what 200 do. (The time budget,
    // 16 ms a frame in a release build, is `f2-transcript`'s gate: no clock in this crate.)
    let (mut short, _) = scene(|app| scenes::long_session(app, 200));
    short.frame(0.0);
    let base = mounted(&short, "row-", 200);
    assert!(built <= base + 8, "2000 rows built {built}, 200 rows built {base}");

    // Jumped to the top, the oldest rows are built and the newest are not.
    rt.update(|_, tx| tx.scroll_into_view("row-0"));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("row-0").is_some() && rt.find("row-1999").is_none());
}

#[test]
fn a_tool_pill_opens_to_its_arguments_and_a_thinking_block_folds_open() {
    let (mut rt, _) = scene(scenes::tools);
    // The scene opens everything; close the first tool and the reasoning, then open them again.
    rt.state.opened.clear();
    rt.frame(0.0);
    let session = scenes::SESSION.to_owned();
    let ids: Vec<(u64, &'static str)> = rt
        .state
        .active()
        .map(|o| {
            o.transcript
                .rows
                .iter()
                .filter_map(|r| match &r.entry {
                    hermes_model::transcript::Entry::Tool(_) => Some((r.id, "tool-")),
                    hermes_model::transcript::Entry::Assistant(a) if !a.reasoning.is_empty() => {
                        Some((r.id, "thinking-"))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(ids.len() >= 4, "{ids:?}");
    for (id, prefix) in
        ids.iter().filter(|(_, p)| *p == "tool-").take(1).chain(ids.iter().filter(|(_, p)| *p == "thinking-").take(1))
    {
        assert!(!rt.state.is_open(&session, *id));
        press(&mut rt, &format!("{prefix}{id}"));
        assert!(rt.state.is_open(&session, *id), "{prefix}{id} opens");
    }
    let (reasoning, _) = ids.iter().find(|(_, p)| *p == "thinking-").copied().expect("a reasoning row");
    assert!(rt.find(&format!("reasoning-{reasoning}")).is_some(), "its text shows once open");
    press(&mut rt, &format!("thinking-{reasoning}"));
    assert!(rt.find(&format!("reasoning-{reasoning}")).is_none(), "and folds away again");
}

#[test]
fn the_turn_shows_what_it_does_and_what_it_waits_for() {
    let (rt, _) = scene(scenes::streaming);
    assert_eq!(crate::transcript::status_line(&rt.state).as_deref(), Some("Working…"));
    // A tool being prepared, then a status the gateway printed, then a prompt waiting on the user.
    let mut app = App::default();
    scenes::streaming(&mut app);
    scenes::frame(&mut app, "tool.generating", "a1", json!({"name": "terminal"}));
    assert_eq!(crate::transcript::status_line(&app).as_deref(), Some("Preparing terminal…"));
    scenes::frame(&mut app, "tool.start", "a1", json!({"tool_call_id": "c9", "tool_name": "terminal"}));
    scenes::frame(&mut app, "status.update", "a1", json!({"text": "Reading the file…"}));
    assert_eq!(crate::transcript::status_line(&app).as_deref(), Some("Reading the file…"));
    scenes::frame(&mut app, "approval.request", "a1", json!({"prompt_id": "p1", "command": "rm -rf x"}));
    assert!(crate::transcript::status_line(&app).is_some_and(|l| l.starts_with("Waiting for your answer")));
}

#[test]
fn lost_events_and_a_failed_read_are_said_and_the_read_can_be_tried_again() {
    let (mut rt, fake) = scene(scenes::replay_gap);
    rt.frame(0.0);
    assert!(rt.find("stale-banner").is_some(), "the gap is said");
    // A read that failed: its reason and a way to try again.
    let (mut rt, fake2) = scene(|app| {
        scenes::connected(app, 4, false);
        app.open_session(scenes::SESSION);
        let asked = app.outbox().to_vec();
        app.drain_outbox();
        for c in asked {
            if let Command::Call { tag: tag @ Tag::ReadSession { .. }, .. } = c {
                app.dispatch(Event::Answered { tag, result: Err(hermes_model::Failure::new("timed out")) });
            }
        }
    });
    rt.frame(0.0);
    assert!(rt.find("read-error").is_some());
    press(&mut rt, "read-retry");
    let commands = sent(&mut rt, &fake2);
    assert!(matches!(&commands[..], [Command::Call { method: "session.resume", .. }]), "{commands:?}");
    drop(fake);
}

#[test]
fn the_title_is_renamed_in_place_and_the_session_archived() {
    let (mut rt, fake) = scene(scenes::empty_session);
    rt.frame(0.0);
    press(&mut rt, "session-title");
    assert!(rt.state.rename.is_some());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("rename-field").is_some() && rt.find("session-title").is_none());
    if let Some(draft) = rt.state.rename.as_mut() {
        draft.edit.replace_text("  Judul baru  ");
    }
    press(&mut rt, "rename-save");
    let params = mutate(&sent(&mut rt, &fake));
    assert_eq!(params["operation"], "rename");
    assert_eq!(params["payload"], json!({"title": "Judul baru"}));
    assert_eq!(params["request_id"], "id-1", "the platform's own id");
    assert_eq!(params["expected_revision"], 4);

    // Unchanged or empty: nothing is sent.
    rt.update(|s, _| s.start_rename());
    press(&mut rt, "rename-cancel");
    assert!(rt.state.rename.is_none() && sent(&mut rt, &fake).is_empty());

    press(&mut rt, "archive");
    let params = mutate(&sent(&mut rt, &fake));
    assert_eq!((params["operation"].as_str(), &params["payload"]), (Some("archive"), &json!({"archived": true})));
    assert_eq!(params["request_id"], "id-2");
}

#[test]
fn the_model_menu_lists_the_catalog_and_picks_a_model_only_where_signed_in() {
    let (mut rt, fake) = scene(scenes::empty_session);
    rt.frame(0.0);
    press(&mut rt, "model-pill");
    let commands = sent(&mut rt, &fake);
    assert!(matches!(&commands[..], [Command::Call { method: "model.options", .. }]), "{commands:?}");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("model-menu").is_some(), "the menu shows while it reads");

    let (mut rt, fake) = scene(scenes::model_picker);
    rt.frame(0.0);
    assert!(rt.state.menu == crate::Menu::Model);
    // Anthropic (signed in) first: its models are rows 1..=3; OpenRouter next; Nous (not signed in) last.
    assert!(rt.find("model-0-1").is_some(), "claude-sonnet is listed");
    press(&mut rt, "model-0-2");
    let params = mutate(&sent(&mut rt, &fake));
    assert_eq!(params["operation"], "model");
    assert_eq!(params["payload"], json!({"model": "claude-haiku", "provider": "anthropic"}));
    assert_eq!(params["expected_generation"], 8);
    assert!(rt.state.menu == crate::Menu::Closed);

    // A provider the user is not signed in to cannot be picked.
    rt.update(|s, _| {
        s.toggle_model_menu();
        s.drain_outbox();
    });
    press(&mut rt, "model-2-0");
    assert!(sent(&mut rt, &fake).is_empty(), "no pick for a provider needing sign-in");
}

#[test]
fn a_guarded_model_asks_in_the_window_and_the_choice_reaches_the_gateway() {
    let (mut rt, fake) = scene(scenes::model_confirm);
    rt.frame(0.0);
    assert!(rt.find("model-confirm").is_some());
    press(&mut rt, "model-confirm-yes");
    let params = mutate(&sent(&mut rt, &fake));
    assert_eq!(params["payload"], json!({"model": "claude-opus", "provider": "anthropic", "confirm": "token"}));

    let (mut rt, fake) = scene(scenes::model_confirm);
    press(&mut rt, "model-confirm-no");
    assert!(sent(&mut rt, &fake).is_empty(), "keeping the model sends nothing");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("model-confirm").is_none());
}

/// `in-7` was sent while a turn runs, and the journal is not sure it arrived.
fn uncertain_input(app: &mut App) {
    use hermes_gateway::SubmissionEvent;
    scenes::connected(app, 4, false);
    scenes::open(app, scenes::messages(2), json!({"running": true}));
    app.dispatch(Event::DraftChanged { session_id: scenes::SESSION.into(), text: "antre".into() });
    app.dispatch(Event::Send { session_id: scenes::SESSION.into(), input_id: "in-7".into() });
    let epoch = app.model.epoch();
    let event = GatewayEvent::Submission(SubmissionEvent::Uncertain { input_id: "in-7".into(), reason: "lost".into() });
    app.dispatch(Event::Gateway { epoch, event });
    app.drain_outbox();
}

#[test]
fn a_queued_input_that_was_not_sent_offers_to_send_again_or_discard() {
    let (mut rt, fake) = scene(uncertain_input);
    rt.frame(0.0);
    assert!(rt.find("queued-in-7").is_some());
    press(&mut rt, "retry-in-7");
    assert_eq!(sent(&mut rt, &fake), [Command::RetryInput { input_id: "in-7".into() }]);
    // Once it is being sent again the buttons go.
    rt.frame(1.0 / 60.0);
    assert!(rt.find("retry-in-7").is_none());

    let (mut rt, fake) = scene(uncertain_input);
    press(&mut rt, "discard-in-7");
    assert_eq!(sent(&mut rt, &fake), [Command::DiscardInput { input_id: "in-7".into() }]);
}

#[test]
fn an_edit_that_failed_or_waits_is_said_and_can_be_dismissed() {
    let (mut rt, fake) = scene(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({}));
        app.dispatch(Event::RenameSession {
            session_id: scenes::SESSION.into(),
            title: "X".into(),
            request_id: "r1".into(),
        });
        let asked = app.outbox().to_vec();
        app.drain_outbox();
        for c in asked {
            if let Command::Call { tag: tag @ Tag::Mutate { .. }, .. } = c {
                let refusal = hermes_model::Failure {
                    code: Some(4001),
                    message: "revision_conflict".into(),
                    data: Some(json!({"reason": "revision_conflict", "revision": 9})),
                };
                app.dispatch(Event::Answered { tag, result: Err(refusal) });
            }
        }
    });
    rt.frame(0.0);
    assert!(rt.find("edit-failed").is_some());
    press(&mut rt, "edit-dismiss");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("edit-failed").is_none());
    drop(fake);
}

#[test]
fn another_session_opens_at_its_own_end_not_where_the_last_was_scrolled() {
    let (mut rt, _) = scene(|app| scenes::long_session(app, 400));
    rt.frame(0.0);
    // Session A (the open one) scrolled far up.
    rt.update(|_, tx| tx.scroll_into_view("row-5"));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("row-5").is_some() && rt.find("row-399").is_none());
    // Session B opens (its own 400 rows): it shows its newest rows.
    rt.update(|s, _| scenes::open_other(s, "s-3", scenes::messages(400)));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("row-399").is_some(), "B starts at its end");
    assert!(rt.find("row-5").is_none());
}

#[test]
fn a_session_that_is_still_being_read_says_so() {
    let (mut rt, _) = scene(|app| {
        scenes::connected(app, 4, false);
        app.open_session(scenes::SESSION);
        app.drain_outbox();
    });
    rt.frame(0.0);
    assert!(rt.find("transcript-reading").is_some() && rt.find("transcript-empty").is_none());
    let title = rt.state.active().and_then(|o| o.title().map(str::to_owned));
    assert_eq!(title, None, "no title to show yet");
}

/// A runtime of the given window width, as a user's narrow window.
fn narrow(width: f32, build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let fake = Fake::default();
    let mut app = App::default();
    app.set_port(Box::new(fake.clone()));
    build(&mut app);
    app.poll();
    fake.sent.borrow_mut().clear();
    let rt = Runtime::new(app, app_view, (width, 640.0), Env { system_dark: false, scale: 1.0 });
    (rt, fake)
}

/// Run frames until the transitions (an element leaving) are over.
fn settle(rt: &mut Runtime<App>) {
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn on_a_narrow_window_the_list_and_the_session_take_turns_and_everything_stays_reachable() {
    let (mut rt, _) = narrow(360.0, scenes::model_confirm);
    settle(&mut rt);
    assert!(rt.state.compact());
    // The session fills the window: no sidebar, a way back, and every control inside 360 points.
    assert!(rt.find("sidebar").is_none() && rt.find("back-to-sessions").is_some());
    for key in ["model-pill", "archive", "model-confirm-yes", "model-confirm-no"] {
        let (x, _) = rt.find(key).unwrap_or_else(|| panic!("{key} on screen"));
        assert!((0.0..360.0).contains(&x), "{key} is at x = {x}");
    }
    press(&mut rt, "back-to-sessions");
    settle(&mut rt);
    assert!(rt.find("sidebar").is_some() && rt.find("main").is_none(), "the list alone");
    press(&mut rt, "session-s-3");
    settle(&mut rt);
    assert!(rt.find("main").is_some() && rt.find("sidebar").is_none(), "and a pressed row opens its session");

    // A wide window shows both.
    let (mut rt, _) = narrow(960.0, scenes::empty_session);
    settle(&mut rt);
    assert!(rt.find("sidebar").is_some() && rt.find("main").is_some());
}

#[test]
fn the_list_says_why_it_is_empty_and_can_be_read_again() {
    let (mut rt, fake) = scene(|app| {
        scenes::connected(app, 0, false);
        // The next refresh fails.
        app.dispatch(Event::RefreshSessions);
        let asked = app.outbox().to_vec();
        app.drain_outbox();
        for c in asked {
            if let Command::Call { tag: tag @ Tag::ListSessions { .. }, .. } = c {
                app.dispatch(Event::Answered { tag, result: Err(hermes_model::Failure::new("timed out")) });
            }
        }
    });
    rt.frame(0.0);
    assert_eq!(rt.state.model.sessions.error.as_deref(), Some("timed out"));
    press(&mut rt, "sessions-retry");
    let commands = sent(&mut rt, &fake);
    assert_eq!(commands.len(), 2, "a refresh reads the live feed and the first stored page: {commands:?}");
}
