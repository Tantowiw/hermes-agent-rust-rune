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
    assert!(matches!(&fake.sent.borrow()[..], [Command::Call { method: "session.list", .. }]));
    assert!(!app.poll(), "nothing new");
}
