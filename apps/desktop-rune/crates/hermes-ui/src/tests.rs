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
    fn open_electron(&self) -> Result<(), hermes_model::Text> {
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
        unusable: unusable.map(hermes_model::Text::from),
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
    let app = crate::App::default();
    let row = |v: serde_json::Value| serde_json::from_value(v).expect("a row");
    let titled = row(json!({"session_id": "a", "id": "a", "title": " Rencana ", "message_count": 1, "running": false}));
    assert_eq!((row_title(&app, &titled).as_str(), row_detail(&app, &titled).as_str()), ("Rencana", "1 message"));
    let preview =
        row(json!({"session_id": "b", "id": "b", "title": "", "preview": "Halo, tolong bantu", "message_count": 9,
        "running": false, "model": "m1"}));
    assert_eq!(
        (row_title(&app, &preview).as_str(), row_detail(&app, &preview).as_str()),
        ("Halo, tolong bantu", "9 messages · m1")
    );
    let blank = row(json!({"session_id": "c", "id": "c", "title": "", "message_count": 0, "running": false}));
    assert_eq!(row_title(&app, &blank), "New session");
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
    scenes::busy_mode(app, scenes::SESSION, "queue");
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
                    local: None,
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
    assert_eq!(rt.state.model.sessions.error.as_ref().map(hermes_model::Text::english).as_deref(), Some("timed out"));
    press(&mut rt, "sessions-retry");
    let commands = sent(&mut rt, &fake);
    assert_eq!(commands.len(), 2, "a refresh reads the live feed and the first stored page: {commands:?}");
}

// ── the composer ────────────────────────────────────────────────────────────

use rune::{Key, KeyEvent, Mods};

fn key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn chord(rt: &mut Runtime<App>, k: Key, mods: Mods) {
    rt.key(KeyEvent { key: k, mods });
    rt.frame(1.0 / 60.0);
}

fn typed(rt: &mut Runtime<App>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
}

/// Let the clock run past a card's settle time (and give a hidden field its focus).
fn settle_card(rt: &mut Runtime<App>) {
    let now = rt.state.clock + 100.0;
    rt.update(move |s, tx| {
        s.drive(now, tx);
        s.drive(now + 1.0, tx);
    });
    rt.frame(1.0 / 60.0);
}

/// An open session with the composer focused.
fn composing(build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let (mut rt, fake) = scene(build);
    rt.frame(0.0);
    rt.update(|s, _| s.draft_mut().focused = true);
    rt.frame(1.0 / 60.0);
    (rt, fake)
}

fn idle_session(app: &mut App) {
    scenes::connected(app, 6, false);
    scenes::open(app, scenes::messages(2), json!({}));
}

fn running_session(app: &mut App) {
    scenes::connected(app, 6, false);
    scenes::open(app, scenes::messages(2), json!({"running": true}));
}

fn call_of(commands: &[Command], method: &str) -> Option<serde_json::Value> {
    commands.iter().find_map(|c| match c {
        Command::Call { method: m, params, .. } if *m == method => Some(params.clone()),
        _ => None,
    })
}

fn submits_of(commands: &[Command]) -> Vec<serde_json::Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Submit { params, .. } => Some(params.clone()),
            _ => None,
        })
        .collect()
}

/// Hand the app an answer to the call `method` among `commands`.
fn answer(rt: &mut Runtime<App>, fake: &Fake, commands: &[Command], method: &str, result: serde_json::Value) {
    let tag = commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag, method: m, .. } if *m == method => Some(tag.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {method} in {commands:?}"));
    fake.events.borrow_mut().push(Event::Answered { tag, result: Ok(result) });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn typing_and_enter_send_and_shift_enter_breaks_the_line() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "halo");
    chord(&mut rt, Key::Enter, Mods { shift: true, ..Mods::default() });
    typed(&mut rt, "dunia");
    assert_eq!(rt.state.model.drafts.get(scenes::SESSION).map(String::as_str), Some("halo\ndunia"));
    assert!(sent(&mut rt, &fake).is_empty(), "Shift+Enter sends nothing");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(submits_of(&out), [json!({"session_id": scenes::SESSION, "text": "halo\ndunia"})]);
    // The field emptied, and the transcript shows the message waiting.
    assert!(rt.state.drafts[scenes::SESSION].edit.text.is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("send").is_some());
}

#[test]
fn a_message_the_journal_refused_goes_back_into_the_field() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "jangan hilang");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    let Some(Command::Submit { input_id, .. }) = out.iter().find(|c| matches!(c, Command::Submit { .. })) else {
        panic!("{out:?}")
    };
    let epoch = rt.state.model.epoch();
    let event = GatewayEvent::Submission(hermes_gateway::SubmissionEvent::NotSent {
        input_id: input_id.clone(),
        reason: "the journal is full".into(),
    });
    fake.events.borrow_mut().push(Event::Gateway { epoch, event });
    rt.state.poll();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "jangan hilang");
}

#[test]
fn while_a_turn_runs_the_button_and_the_keys_follow_the_busy_mode() {
    // `interrupt` (the default): Enter redirects, the button says so, Esc stops.
    let (mut rt, fake) = composing(running_session);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        crate::composer::primary(&rt.state, rt.state.active().expect("open"), false, false).label(&rt.state),
        "Stop"
    );
    typed(&mut rt, "lebih singkat");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        crate::composer::primary(&rt.state, rt.state.active().expect("open"), true, false).label(&rt.state),
        "Redirect"
    );
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    let redirect = call_of(&out, "session.redirect").expect("redirected");
    assert_eq!(redirect["text"], "lebih singkat");
    assert_eq!(redirect["execution_generation"], 8);

    // Cmd+Enter queues whatever the mode is.
    typed(&mut rt, "nanti saja");
    chord(&mut rt, Key::Enter, Mods { cmd: true, ..Mods::default() });
    let out = sent(&mut rt, &fake);
    assert_eq!(submits_of(&out), [json!({"session_id": scenes::SESSION, "text": "nanti saja", "queued": true})]);

    // Esc with a running turn stops it.
    key(&mut rt, Key::Escape);
    let out = sent(&mut rt, &fake);
    assert_eq!(
        call_of(&out, "session.interrupt"),
        Some(json!({"session_id": scenes::SESSION, "execution_generation": 8}))
    );

    // The Steer button is its own while another mode is the default.
    typed(&mut rt, "pakai tabel");
    rt.frame(1.0 / 60.0);
    press(&mut rt, "steer");
    let out = sent(&mut rt, &fake);
    assert!(call_of(&out, "session.steer").is_some(), "{out:?}");
}

#[test]
fn the_stop_button_stops_and_an_unknown_busy_mode_holds_the_send() {
    let (mut rt, fake) = composing(running_session);
    press(&mut rt, "send");
    let out = sent(&mut rt, &fake);
    assert!(call_of(&out, "session.interrupt").is_some(), "{out:?}");

    // The mode is not known yet: the button is off and says why, and Enter sends nothing.
    let (mut rt, fake) = composing(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        app.model.busy_modes.clear();
    });
    typed(&mut rt, "halo");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(submits_of(&out).is_empty() && call_of(&out, "session.redirect").is_none(), "{out:?}");
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "halo", "the words stay");
}

#[test]
fn slash_completion_opens_at_the_caret_and_tab_or_enter_takes_the_highlighted_item() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "/he");
    // One request at a time: the first asks for what was typed first, the newest goes next.
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "complete.slash"), Some(json!({"text": "/", "session_id": scenes::SESSION})));
    answer(
        &mut rt,
        &fake,
        &out,
        "complete.slash",
        json!({"items": [{"text": "help", "display": "/help", "meta": ""}]}),
    );
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "complete.slash"), Some(json!({"text": "/he", "session_id": scenes::SESSION})));
    let items = json!({"items": [
        {"text": "help", "display": "/help", "meta": "Show available commands"},
        {"text": "heartbeat", "display": "/heartbeat", "meta": ""}]});
    answer(&mut rt, &fake, &out, "complete.slash", items);
    assert!(rt.find("completion-popover").is_some() && rt.find("completion-1").is_some());

    // Down moves, Tab takes it: the token becomes the command and a space.
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Tab);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "/heartbeat ");
    assert!(rt.state.model.drafts.get(scenes::SESSION).is_some_and(|d| d == "/heartbeat "));
    // Enter with the popover closed sends.
    rt.frame(1.0 / 60.0);
    let out = sent(&mut rt, &fake);
    assert!(submits_of(&out).is_empty());
    key(&mut rt, Key::Enter);
    assert_eq!(submits_of(&sent(&mut rt, &fake)).len(), 1);
}

#[test]
fn path_completion_replaces_only_the_token_enters_folders_and_escape_closes() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "lihat @sr");
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "complete.path"), Some(json!({"word": "@", "session_id": scenes::SESSION})));
    answer(&mut rt, &fake, &out, "complete.path", json!({"items": []}));
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "complete.path"), Some(json!({"word": "@sr", "session_id": scenes::SESSION})));
    let items = json!({"items": [
        {"text": "@folder:src/", "display": "src/", "meta": "dir"},
        {"text": "@file:srv.md", "display": "srv.md", "meta": ""}]});
    answer(&mut rt, &fake, &out, "complete.path", items);
    // A click takes an item; a folder is entered: no space, and its children are asked next.
    press(&mut rt, "completion-0");
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "lihat @folder:src/");
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "complete.path").map(|p| p["word"].clone()), Some(json!("@folder:src/")));

    // Escape closes the popover and leaves the text.
    answer(
        &mut rt,
        &fake,
        &out,
        "complete.path",
        json!({"items": [{"text": "@file:src/a.rs", "display": "a.rs", "meta": ""}]}),
    );
    assert!(rt.find("completion-popover").is_some());
    key(&mut rt, Key::Escape);
    assert!(rt.find("completion-popover").is_none());
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "lihat @folder:src/");
    assert_eq!(rt.state.model.composers[scenes::SESSION].completion, None);
}

#[test]
fn each_session_keeps_its_own_draft_while_the_user_looks_elsewhere() {
    let (mut rt, _fake) = composing(|app| {
        scenes::connected(app, 6, false);
        scenes::open(app, scenes::messages(2), json!({}));
    });
    typed(&mut rt, "separuh pesan");
    rt.update(|s, _| scenes::open_other(s, "s-3", scenes::messages(2)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drafts.get("s-3").is_none_or(|d| d.edit.text.is_empty()));
    rt.update(|s, _| s.open_session(scenes::SESSION));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "separuh pesan");
    assert_eq!(rt.state.model.drafts.get(scenes::SESSION).map(String::as_str), Some("separuh pesan"));
}

#[test]
fn dropped_files_and_a_pasted_image_become_attachments_that_hold_the_send_until_staged() {
    use hermes_model::composer::AttachState;
    let (mut rt, fake) = composing(idle_session);
    let at = rt.find("composer");
    rt.drop_files(
        vec![std::path::PathBuf::from("/Users/me/titik.png"), std::path::PathBuf::from("/Users/me/notes.txt")],
        at,
    );
    rt.frame(1.0 / 60.0);
    let out = sent(&mut rt, &fake);
    // The scene's gateway is the VPS: it cannot read this computer's disk, so both are read here.
    let reads: Vec<&str> = out
        .iter()
        .filter_map(|c| match c {
            Command::ReadFile { path, .. } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reads, ["/Users/me/titik.png", "/Users/me/notes.txt"], "{out:?}");
    assert!(call_of(&out, "file.attach").is_none());
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert!(rt.find("attachments").is_some());

    typed(&mut rt, "lihat");
    key(&mut rt, Key::Enter);
    assert!(submits_of(&sent(&mut rt, &fake)).is_empty(), "held while they are read and uploaded");
    assert!(rt.state.model.composers[scenes::SESSION].attachments.iter().any(|a| a.state != AttachState::Ready));
    // The first attachment can be removed.
    let id = rt.state.model.composers[scenes::SESSION].attachments[0].id.clone();
    press(&mut rt, &format!("remove-attachment-{id}"));
    assert_eq!(rt.state.model.composers[scenes::SESSION].attachments.len(), 1);

    // A pasted image goes to the gateway as base64.
    let (mut rt, fake) = composing(idle_session);
    let image = rune::ClipboardImage::from_rgba(2, 2, &[255u8; 16]).expect("an image");
    rt.paste_content(rune::ClipboardContent::new("").with_image(image));
    rt.frame(1.0 / 60.0);
    let out = sent(&mut rt, &fake);
    let params = call_of(&out, "image.attach_bytes").expect("staged");
    assert_eq!(params["filename"], "pasted-image.png");
}

fn lost_and_queued(app: &mut App) {
    scenes::connected(app, 4, false);
    let pending = json!([
        {"admission_id": "adm-q", "status": "queued", "text": "nanti", "input_id": "in-q", "controls": ["steer", "replace"]},
        {"admission_id": "adm-x", "status": "queued", "text": "dari jendela lain", "controls": []},
        {"admission_id": "adm-lost", "status": "unknown", "text": "hilang", "input_id": "in-l"}]);
    scenes::open(app, scenes::messages(2), json!({"running": true, "pending": pending}));
}

#[test]
fn queued_prompts_can_be_withdrawn_steered_when_offered_or_a_lost_turn_discarded() {
    let (mut rt, fake) = scene(lost_and_queued);
    rt.frame(0.0);
    // The queue lists what waits behind the running turn, from any client; steer only where the
    // gateway offers it for that row.
    assert!(rt.find("queue").is_some() && rt.find("queue-row-adm-x").is_some());
    assert!(rt.find("steer-queued-adm-q").is_some() && rt.find("steer-queued-adm-x").is_none());
    press(&mut rt, "cancel-queued-adm-q");
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "prompt.cancel"), Some(json!({"session_id": scenes::SESSION, "admission_id": "adm-q"})));
    press(&mut rt, "steer-queued-adm-q");
    assert!(call_of(&sent(&mut rt, &fake), "prompt.steer_queued").is_some());
    // The lost turn says so and is discarded, not cancelled.
    assert!(rt.find("cancel-queued-adm-lost").is_none());
    press(&mut rt, "discard-lost-adm-lost");
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "prompt.resolve_unknown").map(|p| p["admission_id"].clone()), Some(json!("adm-lost")));
}

#[test]
fn a_failed_stop_says_why() {
    let (mut rt, fake) = composing(running_session);
    key(&mut rt, Key::Escape);
    let out = sent(&mut rt, &fake);
    let tag = out
        .iter()
        .find_map(|c| match c {
            Command::Call { tag, method: "session.interrupt", .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("interrupt");
    fake.events.borrow_mut().push(Event::Answered {
        tag,
        result: Err(hermes_model::Failure::new("Session execution identity unavailable")),
    });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("control-error").is_some());
}

// ── prompt cards ────────────────────────────────────────────────────────────

fn responds(commands: &[Command]) -> Vec<(String, Result<serde_json::Value, String>)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Respond { request_id, result } => Some((request_id.clone(), result.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn an_approval_offers_only_what_the_gateway_lists_and_always_asks_twice() {
    let (mut rt, fake) = scene(scenes::approval);
    rt.frame(0.0);
    for key in ["approval-once", "approval-session", "approval-always", "approval-deny"] {
        assert!(rt.find(key).is_some(), "{key} is offered");
    }
    // "Run" answers once, fenced by the generation the prompt carried.
    press(&mut rt, "approval-once");
    let out = sent(&mut rt, &fake);
    assert_eq!(
        call_of(&out, "approval.respond"),
        Some(json!({"session_id": scenes::SESSION, "prompt_id": "ap1", "choice": "once", "execution_generation": 8}))
    );
    // Sent: the buttons go, the card says it waits.
    rt.frame(1.0 / 60.0);
    assert!(rt.find("approval-once").is_none() && rt.find("prompt-sent").is_some());

    // "Always allow…" sends nothing until it is confirmed.
    let (mut rt, fake) = scene(scenes::approval);
    press(&mut rt, "approval-always");
    assert!(sent(&mut rt, &fake).is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("approval-always-confirm").is_some() && rt.find("approval-once").is_none());
    // The confirmation fades in: let it finish before pressing it.
    rt.frame(0.5);
    press(&mut rt, "approval-always-cancel");
    assert!(sent(&mut rt, &fake).is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("approval-once").is_some(), "cancelled: the choices are back");
    press(&mut rt, "approval-always");
    rt.frame(0.5);
    press(&mut rt, "approval-always-confirm");
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "approval.respond").map(|p| p["choice"].clone()), Some(json!("always")));

    let (mut rt, fake) = scene(scenes::approval);
    press(&mut rt, "approval-deny");
    assert_eq!(call_of(&sent(&mut rt, &fake), "approval.respond").map(|p| p["choice"].clone()), Some(json!("deny")));

    // A gateway that lists fewer choices gets fewer buttons.
    let (mut rt, _fake) = scene(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        scenes::frame(
            app,
            "approval.request",
            "a1",
            json!({"kind": "approval", "prompt_id": "p", "command": "ls", "choices": ["once", "deny"]}),
        );
    });
    rt.frame(0.0);
    assert!(rt.find("approval-session").is_none() && rt.find("approval-always").is_none());
}

#[test]
fn a_question_takes_a_pick_or_typed_text_and_skipping_sends_nothing() {
    let (mut rt, fake) = scene(scenes::clarify);
    rt.frame(0.0);
    // `hijau` is picked already; choosing another replaces it.
    press(&mut rt, "clarify-choice-0");
    press(&mut rt, "clarify-send");
    let out = sent(&mut rt, &fake);
    // The recommendation's suffix is for show: the answer is the bare choice.
    assert_eq!(
        call_of(&out, "clarify.respond"),
        Some(json!({"session_id": scenes::SESSION, "prompt_id": "cl1", "answer": "biru", "execution_generation": 8}))
    );

    let (mut rt, fake) = scene(scenes::clarify);
    press(&mut rt, "clarify-skip");
    assert_eq!(call_of(&sent(&mut rt, &fake), "clarify.respond").map(|p| p["answer"].clone()), Some(json!("")));

    // Typed text replaces the pick, and Enter in the field sends it.
    let (mut rt, fake) = scene(scenes::clarify);
    press(&mut rt, "clarify-other");
    typed(&mut rt, "ungu tua");
    key(&mut rt, Key::Enter);
    assert_eq!(call_of(&sent(&mut rt, &fake), "clarify.respond").map(|p| p["answer"].clone()), Some(json!("ungu tua")));

    // Several picks go as one JSON list, in the choices' order.
    let (mut rt, fake) = scene(scenes::clarify_multi);
    rt.frame(0.0);
    press(&mut rt, "clarify-choice-1");
    press(&mut rt, "clarify-send");
    let answer = call_of(&sent(&mut rt, &fake), "clarify.respond").map(|p| p["answer"].clone());
    assert_eq!(answer, Some(json!(r#"["Voice","Bot Mode","Preview"]"#)));
}

#[test]
fn a_password_goes_to_the_gateway_only_and_cancelling_sends_an_empty_value() {
    let (mut rt, fake) = scene(scenes::sudo);
    rt.frame(0.0);
    settle_card(&mut rt);
    assert!(rt.find("secret-input-srq-1").is_some() && rt.find("prompt-command").is_some());
    // Nothing typed: Enter sends nothing (an empty value would read as a cancel).
    key(&mut rt, Key::Enter);
    assert!(responds(&sent(&mut rt, &fake)).is_empty());
    typed(&mut rt, "hunter2");
    assert!(rt.state.prompt_ui.secrets["srq-1"].is_secure(), "the field is a hidden one");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(responds(&out), [("srq-1".to_owned(), Ok(json!({"value": "hunter2"})))]);
    // The state keeps nothing of it, and nothing prints it.
    assert!(rt.state.prompt_ui.secrets.is_empty());
    assert!(!format!("{out:?}").contains("hunter2"));
    assert!(!format!("{:?}", rt.state.model).contains("hunter2"));

    // Cancel (and Esc) reply with an empty value: a decision, never silence.
    let (mut rt, fake) = scene(scenes::sudo);
    settle_card(&mut rt);
    press(&mut rt, "secret-cancel");
    assert_eq!(responds(&sent(&mut rt, &fake)), [("srq-1".to_owned(), Ok(json!({"value": ""})))]);
    let (mut rt, fake) = scene(scenes::secret);
    rt.frame(0.0);
    settle_card(&mut rt);
    key(&mut rt, Key::Escape);
    assert_eq!(responds(&sent(&mut rt, &fake)), [("srq-2".to_owned(), Ok(json!({"value": ""})))]);
}

#[test]
fn an_app_level_request_shows_in_whatever_session_is_open_and_a_missing_command_is_warned() {
    let (mut rt, fake) = scene(scenes::install_sudo);
    rt.frame(0.0);
    settle_card(&mut rt);
    assert!(rt.find("secret-input-srq-3").is_some());
    typed(&mut rt, "pw");
    key(&mut rt, Key::Enter);
    assert_eq!(responds(&sent(&mut rt, &fake)), [("srq-3".to_owned(), Ok(json!({"value": "pw"})))]);

    let (mut rt, _fake) = scene(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        let e = app.model.epoch();
        let event = GatewayEvent::ServerRequest {
            id: "srq-5".into(),
            method: "sudo".into(),
            params: json!({"session_id": scenes::SESSION, "command": ""}),
            replayed: false,
        };
        app.dispatch(Event::Gateway { epoch: e, event });
    });
    rt.frame(0.0);
    assert!(rt.find("sudo-no-command").is_some(), "no command: the card warns, it does not guess");
}

#[test]
fn a_session_waiting_on_you_is_marked_in_the_list_and_the_card_follows_the_session() {
    let (mut rt, _fake) = scene(scenes::waiting_elsewhere);
    rt.frame(0.0);
    assert!(rt.state.model.needs_you("s-3") && rt.state.model.needs_you(scenes::SESSION));
    assert!(rt.find("approval").is_some());
    // The other session's own card shows when it is opened.
    rt.update(|s, _| s.open_session("s-3"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("approval-once").is_some());
    assert!(rt.find("approval-session").is_none(), "its prompt lists once and deny only");
}

#[test]
fn a_card_does_not_take_the_focus_from_a_message_being_typed() {
    let (mut rt, _fake) = composing(scenes::approval);
    typed(&mut rt, "separuh");
    rt.frame(1.0 / 60.0);
    // Enter sends the message (queued behind the blocked turn); it never answers the approval.
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &_fake);
    assert!(call_of(&out, "approval.respond").is_none(), "{out:?}");
    assert_eq!(submits_of(&out).len(), 1);
    assert_eq!(submits_of(&out)[0]["queued"], json!(true));
}

// ── Settings, accessibility, keyboard ───────────────────────────────────────

fn settings_command(commands: &[Command]) -> Option<Option<String>> {
    commands.iter().find_map(|c| match c {
        Command::OpenSettings { connection_id } => Some(connection_id.clone()),
        _ => None,
    })
}

#[test]
fn settings_open_the_webapp_for_the_connection_in_use_say_when_they_cannot_and_open_once() {
    let (mut rt, fake) = scene(|app| scenes::connected(app, 4, false));
    rt.frame(0.0);
    // The scene's connection is the VPS (an SSH host): the command names it.
    press(&mut rt, "open-settings");
    assert_eq!(settings_command(&sent(&mut rt, &fake)), Some(Some("vps".to_owned())));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-opening").is_some());
    // While it opens, a second press does nothing.
    press(&mut rt, "open-settings");
    assert!(settings_command(&sent(&mut rt, &fake)).is_none());

    // It could not: the reason shows until dismissed, and Settings can be asked for again.
    fake.events.borrow_mut().push(Event::SettingsOpened {
        result: Err(
            "Settings cannot be opened for an SSH host yet. Open the Hermes Webapp on that host's own address.".into(),
        ),
    });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-error").is_some() && rt.find("settings-opening").is_none());
    press(&mut rt, "settings-dismiss");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-error").is_none());
    press(&mut rt, "open-settings");
    assert!(settings_command(&sent(&mut rt, &fake)).is_some());

    // Opened: nothing left on screen.
    fake.events.borrow_mut().push(Event::SettingsOpened { result: Ok(()) });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-error").is_none() && rt.find("settings-opening").is_none());
}

#[test]
fn settings_are_off_until_the_connection_is_ready() {
    let (mut rt, fake) = scene(|app| {
        scenes::connected(app, 0, false);
        let e = app.model.epoch();
        app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Status(Status::Connecting) });
    });
    rt.frame(0.0);
    press(&mut rt, "open-settings");
    assert!(settings_command(&sent(&mut rt, &fake)).is_none());
}

/// The nodes of an accessibility tree, depth first.
fn a11y_nodes<'a>(node: &'a serde_json::Value, out: &mut Vec<&'a serde_json::Value>) {
    out.push(node);
    for child in node["children"].as_array().into_iter().flatten() {
        a11y_nodes(child, out);
    }
}

#[test]
fn every_control_of_every_scene_has_a_role_and_a_name() {
    // D12: what can be clicked or focused is announced as what it is and by name.
    let mut offenders = Vec::new();
    let mut checked = 0;
    for (name, build) in scenes::SCENES {
        let (mut rt, _fake) = scene(*build);
        rt.frame(0.0);
        rt.frame(0.5);
        let tree = rt.accessibility_json();
        let mut nodes = Vec::new();
        a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
        for n in nodes {
            let actions: Vec<&str> = n["actions"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).collect();
            if !actions.iter().any(|a| matches!(*a, "click" | "focus")) {
                continue;
            }
            checked += 1;
            let role = n["role"].as_str().unwrap_or_default();
            let named = n["name"].as_str().is_some_and(|s| !s.trim().is_empty());
            if role.is_empty() || !named {
                offenders.push(format!("{name}: {role} key={} name={:?}", n["key"], n["name"]));
            }
        }
    }
    assert!(checked > 200, "the scenes were not looked at ({checked} controls)");
    offenders.sort();
    offenders.dedup();
    assert!(offenders.is_empty(), "controls without a role or a name:\n{}", offenders.join("\n"));
}

#[test]
fn an_approval_is_answered_with_the_keyboard_alone() {
    let (mut rt, fake) = composing(scenes::approval);
    // Typing nothing, Tab leaves the message field for the card; it never answers it by itself.
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("approval-once"));
    assert!(call_of(&sent(&mut rt, &fake), "approval.respond").is_none());
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("approval-session"));
    key(&mut rt, Key::Tab);
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("approval-deny"));
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "approval.respond").map(|p| p["choice"].clone()), Some(json!("deny")));
}

#[test]
fn a_question_is_answered_with_the_keyboard_alone() {
    let (mut rt, fake) = composing(scenes::clarify);
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("clarify-choice-0"));
    // Enter picks it; Tab through the other choices and the free field to Send.
    key(&mut rt, Key::Enter);
    for _ in 0..8 {
        if rt.presented_focus_key() == Some("clarify-send") {
            break;
        }
        key(&mut rt, Key::Tab);
    }
    assert_eq!(rt.presented_focus_key(), Some("clarify-send"));
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(call_of(&out, "clarify.respond").map(|p| p["answer"].clone()), Some(json!("biru")));
}

#[test]
fn tab_goes_to_the_card_only_while_the_message_is_empty() {
    let (mut rt, _fake) = composing(scenes::approval);
    typed(&mut rt, "separuh");
    key(&mut rt, Key::Tab);
    assert_ne!(rt.presented_focus_key(), Some("approval-once"), "a message being typed keeps Tab");
}

// ── the update check ────────────────────────────────────────────────────────

#[test]
fn the_update_check_says_what_it_found_and_opens_the_download_page_on_request() {
    let (mut rt, fake) = scene(|app| scenes::connected(app, 4, false));
    rt.frame(0.0);
    press(&mut rt, "check-update");
    assert!(sent(&mut rt, &fake).contains(&Command::CheckUpdate));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-checking").is_some());
    // Pressing again while it checks asks nothing more.
    press(&mut rt, "check-update");
    assert!(!sent(&mut rt, &fake).contains(&Command::CheckUpdate));

    // Up to date.
    let current =
        hermes_model::Update { current: "0.1.0".into(), latest: "0.1.0".into(), newer: false, page: String::new() };
    fake.events.borrow_mut().push(Event::UpdateChecked { result: Ok(current) });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-current").is_some());
    press(&mut rt, "update-dismiss");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("update-current").is_none());

    // A newer version: its page opens only when asked for.
    let (mut rt, fake) = scene(scenes::update_available);
    rt.frame(0.0);
    assert!(rt.find("update-available").is_some());
    assert!(sent(&mut rt, &fake).is_empty(), "offering it opens nothing");
    press(&mut rt, "update-download");
    let out = sent(&mut rt, &fake);
    assert!(
        out.iter().any(|c| matches!(c, Command::OpenDownload { url } if url.ends_with("desktop-rune-v0.2.0"))),
        "{out:?}"
    );
}

// ── fixes from the review: a card that changes under the pointer, keys that must not move ──────

/// Two approvals of the same shape waiting in `SESSION`.
fn two_approvals(app: &mut App) {
    scenes::approval(app);
    scenes::frame(
        app,
        "approval.request",
        "a1",
        json!({"kind": "approval", "prompt_id": "ap2", "execution_generation": 8, "command": "rm -rf ./segera",
            "description": "recursive delete", "choices": ["once", "session", "always", "deny"]}),
    );
}

fn tick_to(rt: &mut Runtime<App>, now: f64) {
    rt.update(move |s, tx| {
        s.drive(now, tx);
    });
    rt.frame(1.0 / 60.0);
}

fn responded(commands: &[Command]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { method: "approval.respond", params, .. } => params["prompt_id"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

#[test]
fn a_double_click_on_run_answers_one_command_and_never_the_next_unseen() {
    let (mut rt, fake) = scene(two_approvals);
    rt.frame(0.0);
    tick_to(&mut rt, 10.0);
    // The card has just come in: presses wait.
    press(&mut rt, "approval-once");
    assert!(responded(&sent(&mut rt, &fake)).is_empty(), "a new card ignores a press");
    tick_to(&mut rt, 10.7);
    press(&mut rt, "approval-once");
    // The next approval took its place, with the same buttons under the same pointer: the second
    // click of a double click lands on it and does nothing.
    press(&mut rt, "approval-once");
    assert_eq!(responded(&sent(&mut rt, &fake)), ["ap1"], "only the command that was read");
    assert!(rt.state.model.needs_you(scenes::SESSION), "the other one still waits");
    // Later, on purpose, it is answered.
    tick_to(&mut rt, 11.5);
    press(&mut rt, "approval-once");
    assert_eq!(responded(&sent(&mut rt, &fake)), ["ap2"]);
}

#[test]
fn a_hidden_field_never_takes_keys_meant_for_a_message_or_gives_them_to_another() {
    // A message is being typed when the request comes in: the field does not take the focus.
    let (mut rt, fake) = composing(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
    });
    typed(&mut rt, "ringkas ");
    let epoch = rt.state.model.epoch();
    rt.update(move |s, _| {
        let event = GatewayEvent::ServerRequest {
            id: "srq-1".into(),
            method: "sudo".into(),
            params: json!({"session_id": scenes::SESSION, "command": "apt install x"}),
            replayed: false,
        };
        s.dispatch(Event::Gateway { epoch, event });
    });
    settle_card(&mut rt);
    typed(&mut rt, "ini");
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "ringkas ini", "the message kept its keys");
    assert!(rt.state.prompt_ui.secrets["srq-1"].text.is_empty());
    key(&mut rt, Key::Enter);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "Enter sent the message, not a password");

    // Nothing was being typed: the field takes the focus once the card has settled, and the
    // message fields give theirs up.
    let (mut rt, fake) = scene(scenes::sudo);
    rt.frame(0.0);
    tick_to(&mut rt, 5.0);
    typed(&mut rt, "early");
    assert!(rt.state.prompt_ui.secrets["srq-1"].text.is_empty(), "before it settles nothing is typed into it");
    tick_to(&mut rt, 6.0);
    typed(&mut rt, "hunt");
    assert_eq!(rt.state.prompt_ui.secrets["srq-1"].text, "hunt");
    // The request leaves while the user is typing (it timed out): the rest goes nowhere, not into
    // the message field.
    let epoch = rt.state.model.epoch();
    rt.update(move |s, tx| {
        let frame =
            serde_json::from_value(json!({"type": "request.cancel", "payload": {"id": "srq-1"}})).expect("a frame");
        s.dispatch(Event::Gateway { epoch, event: GatewayEvent::Event { frame, replayed: false } });
        let now = s.clock;
        s.drive(now, tx);
    });
    rt.frame(1.0 / 60.0);
    typed(&mut rt, "er2");
    assert!(
        rt.state.drafts.get(scenes::SESSION).is_none_or(|d| !d.edit.text.contains("er2")),
        "the tail of a password never lands in a message"
    );
    assert!(responds(&sent(&mut rt, &fake)).is_empty());
}

#[test]
fn tab_in_an_empty_message_field_reaches_a_hidden_field_too() {
    let (mut rt, _fake) = composing(scenes::sudo);
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("secret-input-srq-1"));
}

#[test]
fn the_whole_command_is_there_to_read_in_a_block_that_scrolls() {
    let tail = "FINAL-HIDDEN-TAIL";
    let command = format!("echo {} {tail}", "x".repeat(6_000));
    let (mut rt, _fake) = scene(move |app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        scenes::frame(
            app,
            "approval.request",
            "a1",
            json!({"kind": "approval", "prompt_id": "p", "command": command, "choices": ["once", "deny"]}),
        );
    });
    rt.frame(0.0);
    rt.frame(0.5);
    let (rect, _) = rt.presented("prompt-command").expect("the command block");
    assert!(rect[3] <= 181.0, "a tall command scrolls inside {} pt", rect[3]);
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains(tail), "the end of the command is in the tree: nothing was cut");
}

#[test]
fn esc_does_not_stop_a_turn_that_waits_for_an_answer_and_enter_in_an_empty_field_skips_nothing() {
    let (mut rt, fake) = composing(scenes::approval);
    key(&mut rt, Key::Escape);
    assert!(call_of(&sent(&mut rt, &fake), "session.interrupt").is_none(), "Reject or Skip is how it moves on");
    // The main button queues and Steer is not offered while something waits.
    assert_eq!(
        crate::composer::primary(&rt.state, rt.state.active().expect("open"), true, false).label(&rt.state),
        "Queue"
    );

    let (mut rt, fake) = scene(scenes::clarify);
    rt.frame(0.0);
    rt.update(|s, _| s.prompt_ui.picks.clear());
    press(&mut rt, "clarify-other");
    key(&mut rt, Key::Enter);
    assert!(call_of(&sent(&mut rt, &fake), "clarify.respond").is_none(), "an empty answer is Skip, which has a button");
}

#[test]
fn other_sessions_requests_stay_out_and_the_buttons_that_cannot_work_are_off() {
    // A sudo request of another session never shows in this one.
    let (mut rt, _fake) = scene(|app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        let e = app.model.epoch();
        let event = GatewayEvent::ServerRequest {
            id: "srq-7".into(),
            method: "sudo".into(),
            params: json!({"session_id": "s-3", "command": "apt install y"}),
            replayed: false,
        };
        app.dispatch(Event::Gateway { epoch: e, event });
    });
    rt.frame(0.0);
    assert!(
        rt.find("secret").is_none() && rt.find("prompt-command").is_none(),
        "another session's card is not shown here"
    );

    // Send answer is off with nothing chosen, on with a pick.
    let (mut rt, _fake) = scene(scenes::clarify);
    rt.frame(0.0);
    rt.update(|s, _| s.prompt_ui.picks.clear());
    rt.frame(1.0 / 60.0);
    let disabled = |rt: &Runtime<App>| {
        let tree = rt.accessibility_json();
        let mut nodes = Vec::new();
        a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
        nodes
            .iter()
            .find(|n| n["key"] == "clarify-send")
            .map(|n| n["disabled"] == true || n["actions"].as_array().is_none_or(|a| a.is_empty()))
    };
    assert_eq!(disabled(&rt), Some(true));
    rt.update(|s, _| s.pick("cl1", "hijau", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(disabled(&rt), Some(false));

    // Steer is its own button only for a text-only message while another mode is the default.
    let (mut rt, _fake) = composing(running_session);
    assert!(rt.find("steer").is_none(), "nothing typed: no Steer");
    typed(&mut rt, "pakai tabel");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("steer").is_some());
}

#[test]
fn every_button_says_what_it_is_by_role_and_name() {
    // The a11y walk above finds a control by its actions; this one pins the roles of the buttons
    // the cards and the composer are made of, so a control cannot lose its role unnoticed.
    let (mut rt, _fake) = scene(scenes::approval);
    rt.frame(0.0);
    rt.frame(0.5);
    let tree = rt.accessibility_json();
    let mut nodes = Vec::new();
    a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
    for (key, name) in [("approval-once", "Run"), ("approval-deny", "Reject"), ("send", "Stop")] {
        let node = nodes.iter().find(|n| n["key"] == key).unwrap_or_else(|| panic!("{key} is on screen"));
        assert_eq!((node["role"].as_str(), node["name"].as_str()), (Some("button"), Some(name)), "{key}");
    }
    let (mut rt, _fake) = scene(scenes::clarify);
    rt.frame(0.0);
    rt.frame(0.5);
    let tree = rt.accessibility_json();
    let mut nodes = Vec::new();
    a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
    let choice = nodes.iter().find(|n| n["key"] == "clarify-choice-1").expect("a choice");
    assert_eq!((choice["role"].as_str(), choice["name"].as_str()), (Some("radio-button"), Some("hijau")));
}

// ── languages ───────────────────────────────────────────────────────────────────────────────

/// Text in `rt` (already laid out, in a window of `size`) that does not fit where it is drawn: a
/// text element not meant to be cut (`truncate()`) whose laid-out text is wider (or taller) than
/// its box, or is clipped by an ancestor on the sides, or sticks out of the window.
fn unfit<S: 'static>(rt: &Runtime<S>, size: (f32, f32)) -> Vec<String> {
    let mut out = Vec::new();
    for e in rt.elements() {
        let (Some(shown), Some(laid_out)) = (&e.text, e.text_size) else { continue };
        if e.truncate || e.exiting || e.virtual_extent || shown.trim().is_empty() {
            continue;
        }
        let room_w = e.rect[2] - e.inset[0] - e.inset[2];
        let room_h = e.rect[3] - e.inset[1] - e.inset[3];
        let too_wide = laid_out[0] > room_w + 1.0;
        let too_tall = laid_out[1] > room_h + 1.0;
        let clipped_sideways = e.visible[2] < e.rect[2] - 1.0 && e.visible[3] > 0.0;
        let off_window = e.rect[0] + e.rect[2] > size.0 + 1.0;
        if too_wide || too_tall || clipped_sideways || off_window {
            out.push(format!(
                "{} {:?}: text {:.0}x{:.0} in {:.0}x{:.0} (visible {:.0} wide)",
                e.key.clone().unwrap_or(e.path.clone()),
                shown.chars().take(40).collect::<String>(),
                laid_out[0],
                laid_out[1],
                room_w,
                room_h,
                e.visible[2]
            ));
        }
    }
    out
}

/// A scene rendered in `locale` at `size`, judged by [`unfit`].
fn text_that_does_not_fit(build: fn(&mut App), locale: &str, size: (f32, f32)) -> Vec<String> {
    let fake = Fake::default();
    let mut app = App::default();
    assert!(app.set_locale(locale), "the {locale} locale exists");
    app.set_port(Box::new(fake));
    build(&mut app);
    app.poll();
    let mut rt = Runtime::new(app, app_view, size, Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    rt.frame(0.5);
    unfit(&rt, size)
}

#[test]
fn the_fit_check_sees_text_that_is_cut_and_leaves_alone_what_wraps_or_truncates_on_purpose() {
    use rune::{col, text};
    const LONG: &str = "a sentence much too long for the box it is in";
    let view = |wrap: bool, truncate: bool| -> Vec<String> {
        let mut rt = Runtime::new(
            (wrap, truncate),
            |(wrap, truncate): &(bool, bool), _| {
                let mut t = text(LONG);
                if *wrap {
                    t = t.wrap();
                }
                if *truncate {
                    t = t.truncate();
                }
                col().w(60.0).child(t)
            },
            (200.0, 200.0),
            Env { system_dark: false, scale: 1.0 },
        );
        rt.frame(0.0);
        unfit(&rt, (200.0, 200.0))
    };
    assert!(!view(false, false).is_empty(), "text that is neither wrapped nor truncated and does not fit");
    assert!(view(true, false).is_empty(), "wrapped text grows downward");
    assert!(view(false, true).is_empty(), "truncated on purpose");
}

#[test]
fn the_scenes_hold_their_text_in_english_and_in_a_language_forty_percent_longer() {
    // The same judgement twice: what already overflows in English is a layout the test lets be
    // (and names); what overflows only in the long language is the layout that cannot take a
    // language with longer words.
    let mut worse = Vec::new();
    let mut looked = 0;
    for size in [(960.0, 640.0), (390.0, 700.0)] {
        for (name, build) in scenes::SCENES {
            if *name == "long-session" {
                continue; // 2,000 rows: the transcript's own tests judge it
            }
            let english = text_that_does_not_fit(*build, "en", size);
            let pseudo = text_that_does_not_fit(*build, "pseudo", size);
            looked += 1;
            // Compare by element: the pseudo text is longer, so its numbers differ, not its keys.
            let key = |line: &String| line.split(' ').next().unwrap_or_default().to_owned();
            let already: std::collections::BTreeSet<String> = english.iter().map(key).collect();
            for line in pseudo.iter().filter(|l| !already.contains(&key(l))) {
                worse.push(format!("{name} @{}x{}: {line}", size.0, size.1));
            }
        }
    }
    assert!(looked >= 60, "the scenes were not rendered ({looked})");
    assert!(worse.is_empty(), "text that no longer fits in a language 40% longer:\n{}", worse.join("\n"));
}

#[test]
fn every_view_speaks_the_language_of_its_app_and_a_language_change_reaches_what_is_on_screen() {
    let (mut app, _) = app_with(Some(Status::Ready));
    let english = status_text(&app).title;
    assert_eq!(english, "Connected to VPS");
    assert!(app.set_locale("pseudo"));
    let pseudo = status_text(&app).title;
    assert!(pseudo.starts_with('[') && pseudo.contains("VPS"), "{pseudo}");
    // What the model holds as a message is rendered in the language the view speaks now.
    let said = hermes_model::Text::from(hermes_text::msg!("edit.busy"));
    assert!(app.say(&said).starts_with('['), "{}", app.say(&said));
    assert!(app.set_locale("en") && app.say(&said) == said.english());
    // An unknown language changes nothing; two apps speak their own.
    assert!(!app.set_locale("zz"));
    let mut other = App::default();
    other.set_locale("pseudo");
    assert!(app.say(&said).starts_with('T') && other.say(&said).starts_with('['));
    // The preference order: the saved choice first, then the system's.
    app.prefer_languages(["xx", "en-GB"]);
    assert_eq!(app.say(&said), said.english());
    // The test locale is never what a system language or a saved choice negotiates to.
    app.set_locale("pseudo");
    app.prefer_languages(["en-XA", "en"]);
    assert_eq!(app.say(&said), said.english());
}

// ── input methods: Japanese, Mandarin (pinyin) and Korean (Hangul) ──────────────────────────

use rune::Ime;

/// What an input method does for a word: the preedit steps it shows (marked text at the caret, not
/// part of the field's text), then the text it commits.
struct Composition {
    language: &'static str,
    steps: &'static [&'static str],
    committed: &'static str,
}

const COMPOSITIONS: [Composition; 3] = [
    Composition { language: "Japanese", steps: &["に", "にほ", "にほん"], committed: "日本" },
    Composition { language: "Mandarin (pinyin)", steps: &["n", "ni", "ni h", "ni hao"], committed: "你好" },
    // Hangul syllables are built jamo by jamo: the preedit changes under the caret as each arrives.
    Composition { language: "Korean (Hangul)", steps: &["ㅎ", "하", "한", "한ㄱ"], committed: "한" },
];

fn preedit(rt: &mut Runtime<App>, text: &str) {
    rt.ime(Ime::Preedit(text.to_owned(), Some((0, text.len())), Vec::new()));
    rt.frame(1.0 / 60.0);
}

fn commit(rt: &mut Runtime<App>, text: &str) {
    rt.ime(Ime::Commit(text.to_owned()));
    rt.frame(1.0 / 60.0);
}

/// Compose `c` in whatever field is focused: the preedit never lands in `text_of`, Enter and Esc
/// during the composition belong to the input method (nothing is sent, answered or stopped), and
/// the commit lands in the text.
fn compose_in(rt: &mut Runtime<App>, c: &Composition, text_of: fn(&App) -> String, before: &str) {
    for step in c.steps {
        preedit(rt, step);
        assert_eq!(
            text_of(&rt.state),
            before,
            "{}: the preedit {step:?} is marked text, not the field's text",
            c.language
        );
    }
    // The input method owns Enter (it picks the candidate) and Esc (it cancels the composition).
    key(rt, Key::Enter);
    assert_eq!(text_of(&rt.state), before, "{}: Enter during a composition does not submit", c.language);
    key(rt, Key::Escape);
    commit(rt, c.committed);
}

fn draft_text(s: &App) -> String {
    s.model.active_session.as_ref().and_then(|id| s.drafts.get(id)).map(|d| d.edit.text.clone()).unwrap_or_default()
}

#[test]
fn composing_in_the_message_field_never_sends_or_stops_and_the_commit_lands() {
    for c in &COMPOSITIONS {
        let (mut rt, fake) = composing(running_session);
        compose_in(&mut rt, c, draft_text, "");
        // Esc during the composition did not stop the running turn, Enter did not send.
        let out = sent(&mut rt, &fake);
        assert!(submits_of(&out).is_empty(), "{}: {out:?}", c.language);
        assert!(call_of(&out, "session.interrupt").is_none(), "{}: Esc stopped the turn: {out:?}", c.language);
        assert_eq!(draft_text(&rt.state), c.committed, "{}: the commit is the text", c.language);

        // Not vacuous: with the composition over, Esc does stop the turn.
        key(&mut rt, Key::Escape);
        let out = sent(&mut rt, &fake);
        assert!(call_of(&out, "session.interrupt").is_some(), "{}: Esc after the commit stops: {out:?}", c.language);
    }
}

#[test]
fn what_was_committed_goes_out_whole_and_a_second_word_composes_after_it() {
    let (mut rt, fake) = composing(idle_session);
    for c in &COMPOSITIONS {
        for step in c.steps {
            preedit(&mut rt, step);
        }
        commit(&mut rt, c.committed);
    }
    let all: String = COMPOSITIONS.iter().map(|c| c.committed).collect();
    assert_eq!(draft_text(&rt.state), all);
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(submits_of(&out).first().map(|p| p["text"].clone()), Some(json!(all)), "{out:?}");
}

fn other_text(s: &App) -> String {
    s.prompt_ui.other.get("cl1").map(|e| e.text.clone()).unwrap_or_default()
}

#[test]
fn composing_in_the_other_answer_of_a_question_does_not_answer_it_until_the_commit_is_entered() {
    for c in &COMPOSITIONS {
        let (mut rt, fake) = scene(scenes::clarify);
        press(&mut rt, "clarify-other");
        compose_in(&mut rt, c, other_text, "");
        assert!(
            call_of(&sent(&mut rt, &fake), "clarify.respond").is_none(),
            "{}: answered mid-composition",
            c.language
        );
        assert_eq!(other_text(&rt.state), c.committed, "{}", c.language);
        // Enter after the commit answers with exactly what was committed.
        key(&mut rt, Key::Enter);
        let answered = call_of(&sent(&mut rt, &fake), "clarify.respond").map(|p| p["answer"].clone());
        assert_eq!(answered, Some(json!(c.committed)), "{}", c.language);
    }
}

fn rename_text(s: &App) -> String {
    s.rename.as_ref().map(|d| d.edit.text.clone()).unwrap_or_default()
}

#[test]
fn composing_a_new_title_does_not_save_it_until_the_commit_is_entered() {
    for c in &COMPOSITIONS {
        let (mut rt, fake) = scene(scenes::empty_session);
        rt.frame(0.0);
        press(&mut rt, "session-title");
        rt.update(|s, _| {
            if let Some(draft) = s.rename.as_mut() {
                draft.edit.replace_text("");
            }
        });
        press(&mut rt, "rename-field");
        compose_in(&mut rt, c, rename_text, "");
        let out = sent(&mut rt, &fake);
        assert!(rt.state.rename.is_some(), "{}: the field closed mid-composition", c.language);
        assert!(
            !out.iter().any(|c| matches!(c, Command::Call { method: "session.mutate", .. })),
            "{}: {out:?}",
            c.language
        );
        assert_eq!(rename_text(&rt.state), c.committed, "{}", c.language);
        key(&mut rt, Key::Enter);
        let params = mutate(&sent(&mut rt, &fake));
        assert_eq!(params["payload"], json!({"title": c.committed}), "{}", c.language);
    }
}
