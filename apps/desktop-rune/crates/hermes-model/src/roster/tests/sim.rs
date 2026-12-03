//! A black-box driver for roster scenarios: it feeds `step` only public events, delivers a timer
//! only when the model asked for it with `Command::After` and simulated time reaches it, and
//! answers roster calls from a fake backend shaped like `tui_gateway/methods_profiles.py`.

use super::*;
use std::collections::BTreeMap;

/// One roster call the model emitted and the driver has not answered yet.
#[derive(Clone, Debug)]
pub(super) struct Call {
    pub epoch: u64,
    pub connection: String,
    pub serial: u64,
    pub method: &'static str,
    pub params: Value,
}

impl Call {
    pub fn is_poll(&self) -> bool {
        self.method == "profiles.list" && self.params["include_sessions"] == true
    }
}

/// One profile on a fake backend.
#[derive(Clone, Debug, Default)]
pub(super) struct Profile {
    /// The `hermes-bots` namespace object.
    pub meta: Map<String, Value>,
    pub revision: i64,
    /// The canonical session's `last_active` (0: no session).
    pub mail_at: f64,
}

/// One backend. `profiles.configure` replaces the namespace object whole, bumps its revision and
/// refuses a CAS mismatch with `{"expected", "actual"}`, as the real handler does; an unknown
/// name is error 4064. A legacy backend has no revision contract at all.
#[derive(Clone, Debug, Default)]
pub(super) struct Server {
    pub install: String,
    pub profiles: BTreeMap<String, Profile>,
    pub legacy: bool,
    pub configures: Vec<Value>,
}

impl Server {
    pub fn with(install: &str, names: &[&str]) -> Server {
        let mut server = Server { install: install.into(), ..Server::default() };
        for name in names {
            server.profiles.insert((*name).into(), Profile::default());
        }
        server
    }

    pub fn file(&mut self, name: &str, meta: Value) {
        let profile = self.profiles.get_mut(name).expect("a known profile");
        profile.meta = meta.as_object().cloned().expect("a namespace object");
        profile.revision += 1;
    }

    pub fn list(&self, sessions: bool) -> Value {
        let rows: Vec<Value> = self
            .profiles
            .iter()
            .map(|(name, p)| {
                let mut row = json!({"name": name, "path": format!("/p/{name}"), "is_default": name == "default"});
                if !self.legacy {
                    row["ui_meta_revisions"] = if p.revision > 0 { json!({META_NS: p.revision}) } else { json!({}) };
                }
                if !p.meta.is_empty() {
                    row["ui_meta"] = json!({META_NS: p.meta, "other-ns": {"keep": 1}});
                }
                if sessions && p.mail_at > 0.0 {
                    row["canonical_session"] =
                        json!({"id": format!("c-{name}"), "resolved_id": format!("c-{name}"), "last_active": p.mail_at});
                }
                row
            })
            .collect();
        json!({"profiles": rows, "bot_mode_protocol": true, "install_id": self.install})
    }

    pub fn configure(&mut self, params: &Value) -> Result<Value, Failure> {
        self.configures.push(params.clone());
        let name = params["name"].as_str().unwrap_or_default().to_owned();
        let Some(profile) = self.profiles.get_mut(&name) else {
            return Err(Failure { code: Some(4064), ..Failure::new(format!("profile '{name}' not found")) });
        };
        let incoming = params["ui_meta"][META_NS].as_object().cloned().unwrap_or_default();
        if let Some(expected) = params.get("ui_meta_expected_revisions") {
            assert!(!self.legacy, "a legacy gateway was sent a CAS revision: {params}");
            let wanted = expected.get(META_NS).and_then(Value::as_i64);
            if wanted != Some(profile.revision) {
                return Ok(json!({"ok": false, "applied": {"ui_meta": false,
                    "ui_meta_conflicts": {META_NS: {"expected": wanted, "actual": profile.revision}},
                    "ui_meta_revisions": {META_NS: profile.revision}}}));
            }
        }
        profile.meta = incoming;
        profile.revision += 1;
        Ok(json!({"ok": true, "applied": {"ui_meta": true, "ui_meta_revisions": {META_NS: profile.revision}}}))
    }

    /// `(hidden, sectionId, sectionName)` as stored.
    pub fn meta(&self, name: &str) -> (bool, Option<String>, Option<String>) {
        let m = &self.profiles[name].meta;
        let text = |field: &str| m.get(field).and_then(Value::as_str).map(str::to_owned);
        (m.get("hidden").and_then(Value::as_bool).unwrap_or(false), text("sectionId"), text("sectionName"))
    }
}

pub(super) fn conn(id: &str, kind: &str) -> crate::Connection {
    crate::Connection { id: id.into(), kind: kind.into(), label: Text::raw(id.to_uppercase()), unusable: None }
}

#[derive(Default)]
pub(super) struct Sim {
    pub state: State,
    pub now: u64,
    /// Undelivered `Command::After`: (due, order, id, epoch).
    timers: Vec<(u64, u64, u64, u64)>,
    order: u64,
    pub calls: Vec<Call>,
    pub servers: BTreeMap<String, Server>,
    /// (time, connection) of every poll the model emitted.
    pub polls: Vec<(u64, String)>,
    /// Every `SavePref` in emission order: (key, value).
    pub prefs: Vec<(String, Option<String>)>,
    /// Every distinct write error the model showed, as `connection/profile: message-name`.
    pub errors: Vec<String>,
}

impl Sim {
    /// A started app on `local` whose first poll has been answered.
    pub fn booted(server: Server) -> Sim {
        let mut sim = Sim::default();
        sim.servers.insert("local".into(), server);
        sim.ev(Event::ConnectionsLoaded { connections: vec![conn("local", "local")], last_used: None });
        sim.status(Status::Ready);
        sim.answer_all();
        sim
    }

    pub fn ev(&mut self, event: Event) -> Vec<Command> {
        let out = step(&mut self.state, event);
        for command in &out {
            self.take(command);
        }
        if let Some((k, why)) = &self.state.roster.write_error {
            let line = format!("{}/{}: {}", k.0, k.1, why.name().unwrap_or("raw"));
            if self.errors.last() != Some(&line) {
                self.errors.push(line);
            }
        }
        out
    }

    fn take(&mut self, command: &Command) {
        match command {
            Command::After { epoch, id, millis } => {
                self.order += 1;
                self.timers.push((self.now + millis, self.order, *id, *epoch));
            }
            Command::Call { tag: Tag::Roster { epoch, connection, serial }, method, params } => {
                let call = Call {
                    epoch: *epoch,
                    connection: connection.clone(),
                    serial: *serial,
                    method,
                    params: params.clone(),
                };
                if call.is_poll() {
                    self.polls.push((self.now, connection.clone()));
                }
                self.calls.push(call);
            }
            Command::SavePref { key, value, .. } => self.prefs.push((key.clone(), value.clone())),
            _ => {}
        }
    }

    pub fn rost(&mut self, event: RosterEvent) -> Vec<Command> {
        self.ev(Event::Roster(event))
    }

    pub fn status(&mut self, status: Status) -> Vec<Command> {
        let epoch = self.state.epoch();
        self.ev(Event::Gateway { epoch, event: GatewayEvent::Status(status) })
    }

    /// Make `connection` the active, ready transport and let its first answers land.
    pub fn visit(&mut self, connection: Option<&str>) {
        self.ev(Event::SelectConnection { connection_id: connection.map(str::to_owned) });
        self.status(Status::Ready);
        self.settle(1_000);
    }

    /// Deliver the earliest due timer, advancing time. `false` when none is armed.
    pub fn fire_next(&mut self) -> bool {
        let Some(i) = (0..self.timers.len()).min_by_key(|i| (self.timers[*i].0, self.timers[*i].1)) else {
            return false;
        };
        let (due, _, id, epoch) = self.timers.remove(i);
        self.now = self.now.max(due);
        self.ev(Event::Page(PageEvent::Elapsed { epoch, id }));
        true
    }

    /// Advance to `until` (absolute), firing every timer due on the way, answering nothing.
    pub fn run_until(&mut self, until: u64) {
        while self.timers.iter().any(|t| t.0 <= until) {
            self.fire_next();
        }
        self.now = self.now.max(until);
    }

    pub fn deliver(&mut self, call: &Call, result: Result<Value, Failure>) -> Vec<Command> {
        let tag = Tag::Roster { epoch: call.epoch, connection: call.connection.clone(), serial: call.serial };
        self.ev(Event::Answered { tag, result })
    }

    /// What the backend of `call.connection` answers right now.
    pub fn serve(&mut self, call: &Call) -> Result<Value, Failure> {
        let Some(server) = self.servers.get_mut(&call.connection) else {
            return Err(Failure::new("no such backend"));
        };
        match call.method {
            "profiles.list" => Ok(server.list(call.params["include_sessions"] == true)),
            "profiles.configure" => server.configure(&call.params),
            other => Err(Failure { code: Some(-32601), ..Failure::new(format!("unknown method {other}")) }),
        }
    }

    /// Remove the oldest outstanding call matching `pick`.
    pub fn take_call(&mut self, pick: impl Fn(&Call) -> bool) -> Call {
        let at = self.calls.iter().position(pick).unwrap_or_else(|| panic!("no such call in {:?}", self.calls));
        self.calls.remove(at)
    }

    /// Answer `call` truthfully from its backend.
    pub fn answer(&mut self, call: Call) {
        let result = self.serve(&call);
        self.deliver(&call, result);
    }

    /// Answer the oldest outstanding call truthfully. `false` when none is outstanding.
    pub fn answer_one(&mut self) -> bool {
        if self.calls.is_empty() {
            return false;
        }
        let call = self.calls.remove(0);
        self.answer(call);
        true
    }

    pub fn answer_all(&mut self) {
        for _ in 0..10_000 {
            if !self.answer_one() {
                return;
            }
        }
        panic!("the model keeps issuing calls without time passing: {:?}", self.calls);
    }

    /// A healthy world for `millis`: every call answered at once, every due timer fired.
    pub fn settle(&mut self, millis: u64) {
        let until = self.now + millis;
        self.answer_all();
        while self.timers.iter().any(|t| t.0 <= until) {
            self.fire_next();
            self.answer_all();
        }
        self.now = until;
    }

    pub fn section_name(&self, id: &str) -> Option<String> {
        self.state.roster.sections.iter().find(|s| s.id == id).map(|s| s.name.clone())
    }

    /// The name the last sections preference write saved for `id`.
    pub fn saved_name(&self, id: &str) -> Option<String> {
        let (_, value) = self.prefs.iter().rev().find(|(k, _)| k == SECTIONS_PREF)?;
        let parsed: Value = serde_json::from_str(value.as_deref()?).ok()?;
        let sections = parsed["sections"].as_array()?;
        sections.iter().find(|s| s["id"] == id).and_then(|s| s["name"].as_str()).map(str::to_owned)
    }

    /// The effective sections the roster would draw, as `id -> name`.
    pub fn effective(&self) -> BTreeMap<String, String> {
        let rows = merge(&self.state);
        effective_sections(&self.state.roster, &rows).into_iter().map(|s| (s.id, s.name)).collect()
    }

    pub fn unread(&self, connection: &str, profile: &str) -> bool {
        merge(&self.state).iter().any(|r| r.connection == connection && r.profile == profile && r.unread)
    }

    pub fn mail(&mut self, connection: &str, profile: &str, at: f64) {
        let server = self.servers.get_mut(connection).expect("a backend");
        server.profiles.get_mut(profile).expect("a profile").mail_at = at;
    }
}

/// `default` filed in `first` (if any), `scout` in `s` ("Clients"); both sections exist locally.
pub(super) fn sectioned_server(first: Option<&'static str>) -> Server {
    let mut server = Server::with("install", &["default", "scout"]);
    if let Some(id) = first {
        let name = if id == "s" { "Clients" } else { "Team" };
        server.file("default", json!({"sectionId": id, "sectionName": name, "pinned": true}));
    }
    server.file("scout", json!({"sectionId": "s", "sectionName": "Clients", "created": 5}));
    server
}

pub(super) fn sectioned_sim(first: Option<&'static str>) -> Sim {
    let mut sim = Sim::booted(sectioned_server(first));
    sim.rost(RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    sim.rost(RosterEvent::CreateSection { id: "t".into(), name: "Team".into() });
    sim
}
