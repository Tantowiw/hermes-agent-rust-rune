//! The roster model against the gateway's own `profiles.*` handlers: `tests/roster_server.py`
//! runs `tui_gateway/methods_profiles.py` from this repo under a temporary HOME/HERMES_HOME, and
//! this driver answers every roster call the model emits with what those handlers say. The shapes
//! the model reads and writes are the real ones, not fixtures.
#![cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]

mod common;

use hermes_gateway::{GatewayEvent, Status};
use hermes_model::roster::{RosterEvent, SECTIONS_PREF, merge};
use hermes_model::{Command, Connection, Event, Failure, PageEvent, State, Tag, Text, step};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};

/// The real handlers, stopped on drop.
struct Gateway {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Gateway {
    fn start(base: &Path) -> Gateway {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..").canonicalize().expect("repo root");
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".hermes")).expect("home");
        let mut child = Process::new("python3")
            .arg("-B") // no bytecode in the repo tree
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roster_server.py"))
            .current_dir(base)
            // Nothing of this user's Hermes: a temporary HOME and HERMES_HOME.
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("HERMES_HOME", home.join(".hermes"))
            .env("PYTHONPATH", &repo)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("python3 runs the harness");
        let stdin = child.stdin.take().expect("stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut line = String::new();
        stdout.read_line(&mut line).expect("the ready line");
        assert!(
            line.contains("\"ready\""),
            "the harness did not start ({line:?}): it needs python3 with the gateway's dependencies \
             (`ruamel.yaml`), e.g. under scripts/run-in-hermes-env"
        );
        Gateway { child, stdin, stdout }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        writeln!(self.stdin, "{}", json!({"method": method, "params": params})).expect("request");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("answer");
        let answer: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line:?}: {e}"));
        match answer.get("error") {
            Some(error) => Err(Failure {
                code: error["code"].as_i64(),
                ..Failure::new(error["message"].as_str().unwrap_or("error"))
            }),
            None => Ok(answer["result"].clone()),
        }
    }

    fn create(&mut self, name: &str) {
        self.call("profiles.create", json!({"name": name, "no_skills": true})).expect("a profile");
    }

    /// The `hermes-bots` namespace of `name` as the gateway lists it now.
    fn bots(&mut self, name: &str) -> Value {
        let list = self.call("profiles.list", json!({"include_sessions": false})).expect("a listing");
        let rows = list["profiles"].as_array().expect("rows").clone();
        let row = rows.into_iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("no {name}"));
        row["ui_meta"]["hermes-bots"].clone()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One App: the model, the clocks it asked for, and its roster calls answered by `gateway`.
struct App {
    state: State,
    now: u64,
    timers: Vec<(u64, u64, u64)>,
    calls: Vec<(Tag, &'static str, Value)>,
    saved: Vec<String>,
}

impl App {
    /// Started on the saved connection `vps`, whose entry names a `remoteProfile`.
    fn on_vps(gateway: &mut Gateway, remote_profile: &str) -> App {
        App::started(gateway, remote_profile, None)
    }

    /// As [`App::on_vps`], with the sections preference a previous run saved (`prefs`).
    fn started(gateway: &mut Gateway, remote_profile: &str, prefs: Option<&str>) -> App {
        let mut app = App { state: State::default(), now: 0, timers: Vec::new(), calls: Vec::new(), saved: Vec::new() };
        if let Some(saved) = prefs {
            let mut values = serde_json::Map::new();
            values.insert(SECTIONS_PREF.into(), json!(saved));
            app.ev(Event::PrefsLoaded { values });
        }
        let registry = json!({"primary": "vps", "connections": [{"id": "vps", "remoteProfile": remote_profile}]});
        app.ev(Event::ConnectionRegistryLoaded { registry });
        let vps = Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None };
        app.ev(Event::ConnectionsLoaded { connections: vec![vps], last_used: Some("vps".into()) });
        let epoch = app.state.epoch();
        app.ev(Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) });
        app.settle(gateway, 1_000);
        app
    }

    fn ev(&mut self, event: Event) {
        for command in step(&mut self.state, event) {
            match command {
                Command::After { epoch, id, millis } => self.timers.push((self.now + millis, id, epoch)),
                Command::Call { tag: tag @ Tag::Roster { .. }, method, params } => {
                    self.calls.push((tag, method, params))
                }
                Command::SavePref { key, value: Some(value), .. } if key == SECTIONS_PREF => self.saved.push(value),
                _ => {}
            }
        }
    }

    fn roster(&mut self, gateway: &mut Gateway, event: RosterEvent) {
        self.ev(Event::Roster(event));
        self.settle(gateway, 1_000);
    }

    fn answer_all(&mut self, gateway: &mut Gateway) {
        while !self.calls.is_empty() {
            let (tag, method, params) = self.calls.remove(0);
            let result = gateway.call(method, params);
            self.ev(Event::Answered { tag, result });
        }
    }

    /// Every call answered by the real handlers, every clock due within `millis` delivered.
    fn settle(&mut self, gateway: &mut Gateway, millis: u64) {
        let until = self.now + millis;
        self.answer_all(gateway);
        while let Some(at) =
            (0..self.timers.len()).filter(|i| self.timers[*i].0 <= until).min_by_key(|i| self.timers[*i])
        {
            let (due, id, epoch) = self.timers.remove(at);
            self.now = self.now.max(due);
            self.ev(Event::Page(PageEvent::Elapsed { epoch, id }));
            self.answer_all(gateway);
        }
        self.now = until;
    }

    fn rows(&self) -> Vec<(String, String)> {
        merge(&self.state).into_iter().map(|r| (r.profile, r.target_profile)).collect()
    }

    fn hide(&mut self, gateway: &mut Gateway, profile: &str) {
        let event = RosterEvent::Hide { connection: "vps".into(), profile: profile.into(), hidden: true };
        self.roster(gateway, event);
    }

    fn error(&self) -> Option<String> {
        self.state.roster.write_error.as_ref().map(|(k, why)| format!("{k:?}: {why:?}"))
    }
}

fn tagged(name: &str) -> common::TempDir {
    common::TempDir::new(&format!("hermes-roster-{name}"))
}

#[test]
fn a_remote_profile_the_host_lacks_never_renames_the_profile_the_gateway_lists() {
    let base = tagged("remote-profile");
    let mut gateway = Gateway::start(base.path());
    let mut app = App::on_vps(&mut gateway, "backend");
    assert_eq!(app.rows(), [("default".to_owned(), "default".to_owned())]);
    app.hide(&mut gateway, "default");
    assert_eq!(app.error(), None);
    assert_eq!(gateway.bots("default")["hidden"], true, "the write landed on the listed profile");
}

#[test]
fn every_listed_profile_is_written_under_its_own_name() {
    let base = tagged("two-profiles");
    let mut gateway = Gateway::start(base.path());
    gateway.create("backend");
    let mut app = App::on_vps(&mut gateway, "backend");
    let mut rows = app.rows();
    rows.sort();
    assert_eq!(rows, [("backend".into(), "backend".into()), ("default".into(), "default".into())]);
    app.hide(&mut gateway, "default");
    app.hide(&mut gateway, "backend");
    assert_eq!(app.error(), None);
    assert_eq!(
        (gateway.bots("default")["hidden"].clone(), gateway.bots("backend")["hidden"].clone()),
        (json!(true), json!(true))
    );
}

#[test]
fn a_real_compare_and_swap_conflict_is_rebased_and_keeps_the_other_writers_field() {
    let base = tagged("conflict");
    let mut gateway = Gateway::start(base.path());
    let mut app = App::on_vps(&mut gateway, "default");
    app.ev(Event::Roster(RosterEvent::Hide { connection: "vps".into(), profile: "default".into(), hidden: true }));
    // The write's read is answered; before its configure lands, another desktop writes.
    let (tag, method, params) = app.calls.remove(0);
    let read = gateway.call(method, params);
    app.ev(Event::Answered { tag, result: read });
    let other = json!({"name": "default", "ui_meta": {"hermes-bots": {"title": "Theirs"}},
        "ui_meta_expected_revisions": {"hermes-bots": 0}});
    gateway.call("profiles.configure", other).expect("the other writer");
    app.settle(&mut gateway, 1_000);
    assert_eq!(app.error(), None);
    let bots = gateway.bots("default");
    assert_eq!((bots["hidden"].clone(), bots["title"].clone()), (json!(true), json!("Theirs")), "{bots}");
}

#[test]
fn a_section_rename_reaches_every_member_and_memory_is_the_saved_preference() {
    let base = tagged("sections");
    let mut gateway = Gateway::start(base.path());
    gateway.create("scout");
    let mut app = App::on_vps(&mut gateway, "default");
    app.roster(&mut gateway, RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    for profile in ["default", "scout"] {
        let event =
            RosterEvent::MoveToSection { connection: "vps".into(), profile: profile.into(), section: Some("s".into()) };
        app.roster(&mut gateway, event);
    }
    app.roster(&mut gateway, RosterEvent::RenameSection { id: "s".into(), name: "Accounts".into() });
    app.settle(&mut gateway, 12_000);
    assert_eq!(app.error(), None);
    for profile in ["default", "scout"] {
        let bots = gateway.bots(profile);
        assert_eq!(
            (bots["sectionId"].clone(), bots["sectionName"].clone()),
            (json!("s"), json!("Accounts")),
            "{profile}"
        );
    }
    let memory: Vec<(String, String)> =
        app.state.roster.sections.iter().map(|s| (s.id.clone(), s.name.clone())).collect();
    let saved: Value = serde_json::from_str(app.saved.last().expect("a saved preference")).expect("json");
    assert_eq!(memory, [("s".to_owned(), "Accounts".to_owned())]);
    assert_eq!(saved["sections"], json!([{"id": "s", "name": "Accounts"}]));
}

/// What the roster shows of `profile`: (hidden, section id, section name).
fn shown(app: &App, profile: &str) -> (bool, Option<String>, Option<String>) {
    let rows = merge(&app.state);
    let row = rows.iter().find(|r| r.profile == profile).unwrap_or_else(|| panic!("{profile} is listed"));
    let section = hermes_model::roster::row_section(&app.state.roster, row);
    let sections = hermes_model::roster::effective_sections(&app.state.roster, &rows);
    let name = section.as_ref().and_then(|id| sections.iter().find(|s| &s.id == id)).map(|s| s.name.clone());
    (row.meta.hidden, section, name)
}

#[test]
fn two_test_profiles_hidden_and_filed_survive_a_restart_and_a_second_desktop_sees_the_same() {
    let base = tagged("two-apps");
    let mut gateway = Gateway::start(base.path());
    gateway.create("alpha");
    gateway.create("beta");
    let mut first = App::on_vps(&mut gateway, "default");
    let mut names: Vec<String> = merge(&first.state).into_iter().map(|r| r.profile).collect();
    names.sort();
    assert_eq!(names, ["alpha", "beta", "default"], "both test profiles are listed");
    first.hide(&mut gateway, "alpha");
    first.roster(&mut gateway, RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    let event =
        RosterEvent::MoveToSection { connection: "vps".into(), profile: "beta".into(), section: Some("s".into()) };
    first.roster(&mut gateway, event);
    first.settle(&mut gateway, 6_000);
    assert_eq!(first.error(), None);
    assert!(shown(&first, "alpha").0);
    assert_eq!(shown(&first, "beta"), (false, Some("s".into()), Some("Clients".into())));

    // The app is closed and opened again: the bots' state comes from the backend, the section
    // list from the preference it saved.
    let saved = first.saved.last().cloned().expect("the sections were saved");
    drop(first);
    let again = App::started(&mut gateway, "default", Some(&saved));
    assert!(shown(&again, "alpha").0, "the hide is the backend's");
    assert_eq!(shown(&again, "beta"), (false, Some("s".into()), Some("Clients".into())));

    // A second desktop with no preference of its own sees the same hide, and rebuilds the
    // section from what its member carries.
    let other = App::on_vps(&mut gateway, "default");
    assert!(shown(&other, "alpha").0, "the second desktop sees the hide");
    assert_eq!(shown(&other, "beta"), (false, Some("s".into()), Some("Clients".into())));
    assert_eq!(shown(&other, "default"), (false, None, None));
}
