//! Settings' connection manager below the UI: probing one saved connection
//! (`connection_test::test`), OAuth sign-in refusals, and the store commands the bridge answers
//! (`Command::SaveConnection` and its siblings), against local stand-ins only.
//!
//! - SSH: a fake `ssh` that runs the "remote" command here and keeps its ControlMaster as a file,
//!   and a fake `hermes` answering `tickets --probe`. `connection_test::test` runs the `ssh` on
//!   `PATH` (Settings has no other), and this crate forbids `unsafe` (so no `set_var`): each SSH
//!   case therefore runs in a child process of this test binary whose `PATH` starts with the fakes
//!   (`ssh_cases::in_child`). The child cases are `#[ignore]`d so a plain run never executes them
//!   outside that wrapper; run by hand they skip, never reaching a real `ssh`.
//! - Remote: a local HTTP/WebSocket stand-in admitting one session token.
//! - Store commands go through a real `Bridge`, the edit flow through `hermes_model::step` as the
//!   app runs it.

// tungstenite fixes the handshake callback's error type (a full HTTP response).
#![allow(clippy::result_large_err)]

mod common;

use common::TempDir;
use futures_util::{SinkExt, StreamExt};
use hermes_model::{Command, ConnectionSecrets, ConnectionTest, EditorKind, Event, Failure};
use hermes_native::bridge::{Bridge, BridgeConfig};
use hermes_native::connection_test;
use hermes_native::store::Stores;
use hermes_native::{HermesCommand, LocalFacts};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

// ---------------------------------------------------------------- shared rig

/// A config whose stores, control sockets and homes all live under `root`. The local `hermes`
/// does not exist: nothing here dials this machine's gateway.
fn config_at(root: &Path) -> BridgeConfig {
    BridgeConfig {
        version: "0.0.0-test".into(),
        stores: Stores::at(root.join("stores")),
        local: HermesCommand::new(root.join("no-hermes")),
        facts: LocalFacts::from_process(root.join("home")),
        kv_root: None,
        ssh_control_dir: root.join("ctl"),
        browser: None,
    }
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

/// Save through the Stores API (what the bridge's `SaveConnection` runs); the new id.
fn save(stores: &Stores, payload: Value) -> String {
    let saved = stores.save_connection(&object(payload)).expect("saved");
    saved.entry["id"].as_str().expect("id").to_owned()
}

/// The registry file exactly as written on disk.
fn raw_registry(stores: &Stores) -> Value {
    serde_json::from_slice(&std::fs::read(stores.registry_path()).expect("registry file")).expect("json")
}

fn raw_entry(stores: &Stores, id: &str) -> Value {
    raw_registry(stores)["connections"]
        .as_array()
        .and_then(|list| list.iter().find(|c| c["id"] == id).cloned())
        .unwrap_or_else(|| panic!("{id} is not saved"))
}

/// Write the saved connections as Electron would (a sealed token cannot be saved any other way).
fn write_registry(stores: &Stores, connections: Value) {
    std::fs::create_dir_all(stores.root()).expect("root");
    let doc = json!({"version": hermes_store::registry::REGISTRY_VERSION, "connections": connections});
    std::fs::write(stores.registry_path(), serde_json::to_vec(&doc).expect("json")).expect("written");
}

/// How long a bridge answer may take: generous, since a loaded machine (a parallel build, the
/// SSH children) can stall a fresh bridge thread for seconds.
const BRIDGE_WAIT: Duration = Duration::from_secs(30);

/// The app's side of a running bridge: every event it reported so far, kept in order.
struct App {
    bridge: Bridge,
    seen: Vec<Event>,
    next_generation: u64,
}

impl App {
    fn start(config: BridgeConfig) -> App {
        let mut app =
            App { bridge: Bridge::start(config, || {}).expect("started"), seen: Vec::new(), next_generation: 100 };
        app.until("the saved connections", BRIDGE_WAIT, |e| matches!(e, Event::ConnectionRegistryLoaded { .. }));
        app
    }

    /// Drain until an event matches `found`; that event.
    fn until(&mut self, what: &str, within: Duration, found: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + within;
        loop {
            self.seen.extend(self.bridge.drain());
            if let Some(event) = self.seen.iter().rev().find(|e| found(e)) {
                return event.clone();
            }
            assert!(Instant::now() < deadline, "no {what} within {within:?}: {:?}", self.seen);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }

    /// Send a store command and wait for the answer that carries its generation.
    fn store(&mut self, command: Command) -> Result<(), Failure> {
        let generation = match &command {
            Command::SaveConnection { generation, .. }
            | Command::RemoveConnection { generation, .. }
            | Command::SetPrimaryConnection { generation, .. }
            | Command::SetLaunchMode { generation, .. } => *generation,
            other => panic!("not a store command: {other:?}"),
        };
        self.bridge.send([command]);
        match self.until(
            "the store's answer",
            BRIDGE_WAIT,
            |e| matches!(e, Event::ConnectionStoreAnswered { generation: g, .. } if *g == generation),
        ) {
            Event::ConnectionStoreAnswered { result, .. } => result,
            other => panic!("{other:?}"),
        }
    }

    fn save(&mut self, payload: Value) -> Result<(), Failure> {
        let generation = self.generation();
        self.store(Command::SaveConnection { generation, payload: object(payload) })
    }

    fn test(&mut self, id: &str) -> Result<ConnectionTest, Failure> {
        let generation = self.generation();
        self.bridge.send([Command::TestConnection { generation, id: id.to_owned() }]);
        self.tested(generation, id)
    }

    fn tested(&mut self, generation: u64, id: &str) -> Result<ConnectionTest, Failure> {
        match self.until(
            "the test's answer",
            Duration::from_secs(60),
            |e| matches!(e, Event::ConnectionTested { generation: g, .. } if *g == generation),
        ) {
            Event::ConnectionTested { id: answered, result, .. } => {
                assert_eq!(answered, id, "the answer names the connection it tested");
                result
            }
            other => panic!("{other:?}"),
        }
    }

    fn oauth(&mut self, command: Command) -> (String, Result<(), Failure>) {
        let id = match &command {
            Command::OAuthSignIn { id } | Command::OAuthSignOut { id } => id.clone(),
            other => panic!("not an OAuth command: {other:?}"),
        };
        self.bridge.send([command]);
        match self.until(
            "the OAuth answer",
            BRIDGE_WAIT,
            |e| matches!(e, Event::OAuthProgress { id: i, .. } if *i == id),
        ) {
            Event::OAuthProgress { action, result, .. } => (action, result),
            other => panic!("{other:?}"),
        }
    }
}

// ---------------------------------------------------------------- store commands (bridge)

#[test]
fn the_bridge_saves_refuses_a_duplicate_name_removes_and_sets_primary_and_launch_mode() {
    let dir = TempDir::new("hermes-native-conn-store");
    let config = config_at(dir.path());
    let stores = config.stores.clone();
    let mut app = App::start(config);

    let lab = json!({"kind": "remote", "label": "Lab", "url": "http://127.0.0.1:9", "authMode": "token",
        "token": "tok-0123456789", "headers": {}});
    app.save(lab.clone()).expect("a valid connection is saved");
    let id = raw_registry(&stores)["connections"]
        .as_array()
        .and_then(|list| list.iter().find(|c| c["label"] == "Lab"))
        .and_then(|c| c["id"].as_str())
        .expect("saved under its name")
        .to_owned();
    // The model hears of it the way it hears of Electron's writes.
    app.until(
        "the registry with Lab",
        BRIDGE_WAIT,
        |e| matches!(e, Event::ConnectionRegistryLoaded { registry } if registry.to_string().contains("\"Lab\"")),
    );

    // Same name in another case, another address: refused, nothing written.
    let before = std::fs::read(stores.registry_path()).expect("registry");
    let duplicate = json!({"kind": "remote", "label": "lab", "url": "http://127.0.0.1:10", "authMode": "token",
        "token": "tok-abcdefghij", "headers": {}});
    let refused = app.save(duplicate).expect_err("a duplicate name is refused");
    assert!(refused.message.contains("already exists"), "{}", refused.message);
    assert_eq!(std::fs::read(stores.registry_path()).expect("registry"), before, "a refused save writes nothing");

    let generation = app.generation();
    app.store(Command::SetPrimaryConnection { generation, id: id.clone() }).expect("primary");
    assert_eq!(raw_registry(&stores)["primary"], json!(id));
    let generation = app.generation();
    let unknown = app.store(Command::SetPrimaryConnection { generation, id: "gone".into() });
    assert!(unknown.is_err(), "an unknown connection cannot be primary");
    assert_eq!(raw_registry(&stores)["primary"], json!(id));

    let generation = app.generation();
    app.store(Command::SetLaunchMode { generation, mode: "last-used".into() }).expect("launch mode");
    assert_eq!(raw_registry(&stores)["launchMode"], "last-used");
    let generation = app.generation();
    let bad = app.store(Command::SetLaunchMode { generation, mode: "sometimes".into() });
    assert!(bad.is_err_and(|f| f.message.contains("sometimes")), "an unknown launch mode is refused");
    assert_eq!(raw_registry(&stores)["launchMode"], "last-used");

    let generation = app.generation();
    app.store(Command::RemoveConnection { generation, id: id.clone() }).expect("removed");
    let reg = raw_registry(&stores);
    assert!(reg["connections"].as_array().expect("list").iter().all(|c| c["id"] != json!(id)), "{reg}");
    assert_eq!(reg["primary"], "local", "the primary it named falls back to this device");
    let generation = app.generation();
    assert!(app.store(Command::RemoveConnection { generation, id }).is_err(), "removing it twice says so");
}

#[test]
fn editing_a_sealed_token_entry_without_typing_a_token_keeps_its_secrets_byte_for_byte() {
    let dir = TempDir::new("hermes-native-conn-sealed-edit");
    let config = config_at(dir.path());
    let stores = config.stores.clone();
    let sealed = json!({"encoding": "safeStorage", "value": "c2VhbGVkLXRva2Vu"});
    let sealed_header = json!({"encoding": "safeStorage", "value": "c2VhbGVkLWhlYWRlcg=="});
    write_registry(
        &stores,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": "https://lab.example", "authMode": "token",
            "token": sealed, "headers": {"X-Edge-Key": sealed_header}}]),
    );
    let mut app = App::start(config);

    // The app's own loop: the sanitized registry in, the editor, a renamed label, Save with no
    // secret typed. Only the store command the model asks for goes to the bridge.
    let mut state = hermes_model::State::default();
    let registry = app.until("the registry", BRIDGE_WAIT, |e| matches!(e, Event::ConnectionRegistryLoaded { .. }));
    let Event::ConnectionRegistryLoaded { registry: public } = &registry else { unreachable!() };
    let public_text = public.to_string();
    assert!(registry_marks_sealed(&registry), "the view is told the token is sealed: {public_text}");
    assert!(!public_text.contains("c2VhbGVk"), "the sealed values never reach the model: {public_text}");
    let mut commands = hermes_model::step(&mut state, registry);
    commands.extend(hermes_model::step(
        &mut state,
        Event::OpenConnectionEditor { id: Some("lab".into()), kind: EditorKind::Remote },
    ));
    commands.extend(hermes_model::step(
        &mut state,
        Event::ConnectionField { field: "label".into(), value: "Lab 2".into() },
    ));
    commands.extend(hermes_model::step(&mut state, Event::SaveConnection { secrets: ConnectionSecrets::default() }));
    let save = commands
        .into_iter()
        .find(|c| matches!(c, Command::SaveConnection { .. }))
        .unwrap_or_else(|| panic!("the editor saves: {:?}", state.connection_center.editor));
    app.store(save).expect("the edit is saved");

    // The store rewrites the whole file, so "byte for byte" is the envelopes: the same keys and
    // the very same strings, nothing re-encoded, unwrapped or dropped.
    let entry = raw_entry(&stores, "lab");
    assert_eq!(entry["label"], "Lab 2");
    assert_eq!(entry["token"], sealed);
    assert_eq!(entry["headers"], json!({"X-Edge-Key": sealed_header}));
}

fn registry_marks_sealed(event: &Event) -> bool {
    let Event::ConnectionRegistryLoaded { registry } = event else { return false };
    registry["connections"]
        .as_array()
        .is_some_and(|list| list.iter().any(|c| c["id"] == "lab" && c["tokenSealed"] == true))
}

// ---------------------------------------------------------------- OAuth

#[test]
fn oauth_sign_in_on_a_token_connection_is_refused_with_its_reason() {
    let dir = TempDir::new("hermes-native-conn-oauth-refused");
    let config = config_at(dir.path());
    let id = save(
        &config.stores,
        json!({"kind": "remote", "label": "Tok", "url": "http://127.0.0.1:9", "authMode": "token",
            "token": "tok-0123456789"}),
    );
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let (_stop, stopped) = tokio::sync::oneshot::channel();
    let direct =
        runtime.block_on(connection_test::oauth_sign_in(&config, &id, stopped)).expect_err("not an OAuth entry");
    assert!(direct.message.contains("does not use OAuth"), "{}", direct.message);
    let (_stop, stopped) = tokio::sync::oneshot::channel();
    let gone = runtime.block_on(connection_test::oauth_sign_in(&config, "gone", stopped)).expect_err("not saved");
    assert!(gone.message.contains("gone"), "{}", gone.message);

    let mut app = App::start(config);
    let (action, result) = app.oauth(Command::OAuthSignIn { id });
    assert_eq!(action, "sign-in");
    assert!(result.is_err_and(|f| f.message.contains("does not use OAuth")));
}

#[test]
fn oauth_sign_out_forgets_that_connections_sign_in_in_the_shared_store_and_keeps_the_others() {
    let dir = TempDir::new("hermes-native-conn-oauth-out");
    let config = config_at(dir.path());
    let stores = config.stores.clone();
    let (a_url, b_url) = ("http://127.0.0.1:9/a", "http://127.0.0.1:9/b");
    let a = save(&stores, json!({"kind": "remote", "label": "A", "url": a_url, "authMode": "oauth"}));
    let b = save(&stores, json!({"kind": "remote", "label": "B", "url": b_url, "authMode": "oauth"}));
    let set = |access: &str| {
        json!({"accessToken": access, "refreshToken": format!("{access}-rt"), "expiresAt": 4_102_444_800_u64,
            "provider": "mock", "userId": "u1"})
    };
    stores.sign_in(&a, &set("at-aaaa"), a_url).expect("A signed in");
    stores.sign_in(&b, &set("at-bbbb"), b_url).expect("B signed in");
    let access = |id: &str| {
        stores.dial_snapshot(id).expect("snapshot").tokens.0.and_then(|t| t["accessToken"].as_str().map(str::to_owned))
    };
    assert_eq!(access(&a).as_deref(), Some("at-aaaa"));

    let mut app = App::start(config.clone());
    let (action, result) = app.oauth(Command::OAuthSignOut { id: a.clone() });
    assert_eq!(action, "sign-out");
    result.expect("signed out");
    assert_eq!(access(&a), None, "A's sign-in is gone");
    let file = std::fs::read_to_string(stores.tokens_path()).expect("tokens file");
    assert!(!file.contains("at-aaaa") && !file.contains("at-aaaa-rt"), "nothing of A's set is left: {file}");
    assert_eq!(access(&b).as_deref(), Some("at-bbbb"), "B is still signed in");
}

// ---------------------------------------------------------------- remote (URL + token)

const GOOD_TOKEN: &str = "tok-good-0123456789";

/// A remote gateway's stand-in: `/api/status` answers, `/api/ws` admits `?token=<GOOD_TOKEN>`
/// (and says `gateway.ready`), anything else on the socket is refused with 401. Every request
/// target is kept.
struct FakeGateway {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FakeGateway {
    async fn start() -> FakeGateway {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(serve(tcp, log.clone()));
            }
        });
        FakeGateway { base, seen }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen").clone()
    }
}

async fn serve(mut tcp: TcpStream, seen: Arc<Mutex<Vec<String>>>) {
    use tokio::io::AsyncWriteExt;
    let mut buf = [0u8; 8192];
    let head = loop {
        let Ok(n) = tcp.peek(&mut buf).await else { return };
        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
        if head.contains("\r\n\r\n") || n == 0 {
            break head;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    if head.to_ascii_lowercase().contains("upgrade: websocket") {
        return websocket(tcp, seen).await;
    }
    let target = head.lines().next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
    seen.lock().expect("seen").push(target.clone());
    let (status, body) =
        if target.starts_with("/api/status") { (200, "{}") } else { (404, r#"{"detail":"Not Found"}"#) };
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut drain = vec![0u8; head.len()];
    let _ = tokio::io::AsyncReadExt::read(&mut tcp, &mut drain).await;
    let _ = tcp.write_all(reply.as_bytes()).await;
    let _ = tcp.shutdown().await;
}

async fn websocket(tcp: TcpStream, seen: Arc<Mutex<Vec<String>>>) {
    let ws = tokio_tungstenite::accept_hdr_async(tcp, move |req: &Request, resp: Response| {
        let target = req.uri().to_string();
        seen.lock().expect("seen").push(target.clone());
        if target == format!("/api/ws?token={GOOD_TOKEN}") {
            Ok(resp)
        } else {
            let mut refused = ErrorResponse::new(Some("unauthorized".into()));
            *refused.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED;
            Err(refused)
        }
    })
    .await;
    let Ok(ws) = ws else { return };
    let (mut sink, mut source) = ws.split();
    let ready = json!({"jsonrpc": "2.0", "method": "event",
        "params": {"type": "gateway.ready", "payload": {"session_authority": true}}});
    if sink.send(Message::text(ready.to_string())).await.is_err() {
        return;
    }
    while let Some(Ok(msg)) = source.next().await {
        let Message::Text(text) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
        if frame.get("id").is_some() && frame.get("method").is_some() {
            let answer = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}});
            let _ = sink.send(Message::text(answer.to_string())).await;
        }
    }
}

fn remote_entry(stores: &Stores, label: &str, url: &str, token: &str) -> String {
    save(stores, json!({"kind": "remote", "label": label, "url": url, "authMode": "token", "token": token}))
}

#[tokio::test]
async fn a_remote_token_connection_is_reached_over_its_websocket() {
    let dir = TempDir::new("hermes-native-conn-remote-ok");
    let config = config_at(dir.path());
    let gateway = FakeGateway::start().await;
    let id = remote_entry(&config.stores, "Lab", &gateway.base, GOOD_TOKEN);
    let ok = connection_test::test(&config, &id).await.expect("reached");
    assert_eq!(ok, ConnectionTest { transport: "remote".into(), detail: None });
    assert!(gateway.seen().contains(&format!("/api/ws?token={GOOD_TOKEN}")), "{:?}", gateway.seen());
}

#[tokio::test]
async fn a_refused_token_fails_the_test_and_never_reports_it_reached() {
    let dir = TempDir::new("hermes-native-conn-remote-401");
    let config = config_at(dir.path());
    let gateway = FakeGateway::start().await;
    let id = remote_entry(&config.stores, "Lab", &gateway.base, "tok-wrong-0123456789");
    let started = Instant::now();
    let failed = connection_test::test(&config, &id).await.expect_err("a refused token is not a working connection");
    assert!(started.elapsed() < Duration::from_secs(25), "bounded: {:?}", started.elapsed());
    assert!(!failed.message.is_empty());
    assert!(!failed.message.contains("tok-wrong"), "the token is never echoed: {}", failed.message);
    assert!(gateway.seen().iter().any(|t| t.starts_with("/api/ws?token=")), "it was asked: {:?}", gateway.seen());
}

/// A 401 on the upgrade ends Settings' test at once, naming the token: the app's own connection
/// retries refusals for minutes (`refusal_limit`, `refusal_window_ms`), which a test must not
/// wait out.
#[tokio::test]
async fn a_refused_token_is_named_as_refused_promptly() {
    let dir = TempDir::new("hermes-native-conn-remote-401-reason");
    let config = config_at(dir.path());
    let gateway = FakeGateway::start().await;
    let id = remote_entry(&config.stores, "Lab", &gateway.base, "tok-wrong-0123456789");
    let started = Instant::now();
    let failed = connection_test::test(&config, &id).await.expect_err("refused");
    let said = failed.message.to_ascii_lowercase();
    assert!(said.contains("401") && said.contains("token") && said.contains("refused"), "{}", failed.message);
    assert!(!said.contains("tok-wrong"), "the token is never echoed: {}", failed.message);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

#[tokio::test]
async fn an_unreachable_gateway_fails_the_test_within_a_bounded_time() {
    let dir = TempDir::new("hermes-native-conn-remote-down");
    let config = config_at(dir.path());
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", closed.local_addr().expect("addr"));
    drop(closed);
    let id = remote_entry(&config.stores, "Down", &url, GOOD_TOKEN);
    let started = Instant::now();
    let failed = connection_test::test(&config, &id).await.expect_err("nothing listens there");
    assert!(started.elapsed() < Duration::from_secs(25), "bounded: {:?}", started.elapsed());
    assert!(!failed.message.is_empty(), "{}", failed.message);
}

#[tokio::test]
async fn a_sealed_token_is_reported_unusable_and_nothing_is_dialed() {
    let dir = TempDir::new("hermes-native-conn-remote-sealed");
    let config = config_at(dir.path());
    let gateway = FakeGateway::start().await;
    write_registry(
        &config.stores,
        json!([{"id": "sealed", "kind": "remote", "label": "Sealed", "url": gateway.base, "authMode": "token",
            "token": {"encoding": "safeStorage", "value": "c2VhbGVkLXRva2Vu"}}]),
    );
    let failed = connection_test::test(&config, "sealed").await.expect_err("a sealed token cannot be used here");
    assert!(failed.message.contains("keychain"), "{}", failed.message);
    assert!(!failed.message.contains("c2VhbGVk"), "the sealed value is never read out: {}", failed.message);
    assert!(gateway.seen().is_empty(), "nothing was dialed: {:?}", gateway.seen());
}

/// A store answer comes after the registry it wrote, so the list never lags behind "saved"; and
/// the poll does not hand the same registry over again.
#[test]
fn a_store_answer_follows_the_registry_it_wrote_and_the_poll_does_not_repeat_it() {
    let dir = TempDir::new("hermes-native-conn-fresh");
    let config = config_at(dir.path());
    let mut app = App::start(config);
    let lab = json!({"kind": "remote", "label": "Lab", "url": "http://127.0.0.1:9", "authMode": "token",
        "token": "tok-0123456789", "headers": {}});
    let has_lab = |e: &Event| matches!(e, Event::ConnectionRegistryLoaded { registry } if registry.to_string().contains("\"Lab\""));
    let before = app.seen.len();
    app.save(lab).expect("saved");
    let answered = app.seen.iter().rposition(|e| matches!(e, Event::ConnectionStoreAnswered { .. })).expect("answer");
    let fresh = app.seen[before..answered].iter().position(has_lab);
    assert!(fresh.is_some(), "the registry with Lab came before \"saved\": {:?}", &app.seen[before..]);
    let id = raw_registry(&config_at(dir.path()).stores)["connections"][1]["id"].as_str().expect("id").to_owned();
    let generation = app.generation();
    app.store(Command::SetPrimaryConnection { generation, id }).expect("primary");
    let answered = app.seen.iter().rposition(|e| matches!(e, Event::ConnectionStoreAnswered { .. })).expect("answer");
    assert!(
        matches!(&app.seen[answered - 1], Event::ConnectionRegistryLoaded { registry } if registry["primary"] != "local"),
        "the new primary came before its answer"
    );
    // Two poll ticks later nothing more came: the poll knows that registry has been handed over.
    let count = app.seen.len();
    std::thread::sleep(Duration::from_millis(4500));
    app.seen.extend(app.bridge.drain());
    let again: Vec<&Event> =
        app.seen[count..].iter().filter(|e| matches!(e, Event::ConnectionRegistryLoaded { .. })).collect();
    assert!(again.is_empty(), "the poll handed the same registry over again: {again:?}");
}

/// The app's own loop over a real bridge: events into `hermes_model::step`, its commands back.
struct Loop {
    app: App,
    state: hermes_model::State,
    /// Every command the model asked for, in order.
    asked: Vec<Command>,
}

impl Loop {
    fn start(config: BridgeConfig) -> Loop {
        let mut this = Loop { app: App::start(config), state: hermes_model::State::default(), asked: Vec::new() };
        let seen = std::mem::take(&mut this.app.seen);
        for event in seen {
            this.apply(event);
        }
        this
    }

    fn apply(&mut self, event: Event) {
        let commands = hermes_model::step(&mut self.state, event);
        self.asked.extend(commands.iter().cloned());
        self.app.bridge.send(commands);
    }

    /// Run the loop until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&hermes_model::State) -> bool) {
        let deadline = Instant::now() + BRIDGE_WAIT;
        while !done(&self.state) {
            assert!(Instant::now() < deadline, "no {what}: status {:?}", self.state.status);
            for event in self.app.bridge.drain() {
                self.apply(event);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn connects(&self) -> Vec<(u64, Option<String>)> {
        self.asked
            .iter()
            .filter_map(|c| match c {
                Command::Connect { epoch, connection_id, .. } => Some((*epoch, connection_id.clone())),
                _ => None,
            })
            .collect()
    }

    /// Edit saved entry `id` as Settings does: open it, change `fields`, save, until it is saved.
    fn edit(&mut self, id: &str, fields: &[(&str, &str)]) {
        self.apply(Event::OpenConnectionEditor { id: Some(id.into()), kind: EditorKind::Remote });
        for (field, value) in fields {
            self.apply(Event::ConnectionField { field: (*field).into(), value: (*value).into() });
        }
        self.apply(Event::SaveConnection { secrets: ConnectionSecrets::default() });
        assert!(self.state.connection_center.saving(), "saved: {:?}", self.state.connection_center.editor);
        self.until("the save's answer", |s| s.connection_center.editor.is_none());
    }
}

fn ready_on(state: &hermes_model::State) -> bool {
    matches!(state.status, Some(hermes_gateway::Status::Ready))
}

#[test]
fn editing_where_the_connection_in_use_points_dials_it_again_and_a_rename_does_not() {
    let dir = TempDir::new("hermes-native-conn-redial");
    let config = config_at(dir.path());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        runtime.block_on(async move {
            tx.send((FakeGateway::start().await, FakeGateway::start().await)).expect("sent");
            std::future::pending::<()>().await;
        });
    });
    let (a, b) = rx.recv().expect("gateways");
    let id = remote_entry(&config.stores, "Lab", &a.base, GOOD_TOKEN);
    let mut app = Loop::start(config);
    app.until("the saved connections", |s| s.connections_registry.is_some() && s.connected);
    app.apply(Event::SelectConnection { connection_id: Some(id.clone()) });
    app.until("ready on A", ready_on);
    let epoch = app.state.epoch();
    assert!(a.seen().iter().any(|t| t.starts_with("/api/ws")), "{:?}", a.seen());

    // A rename: the connection in use stays as it is.
    app.edit(&id, &[("label", "Lab renamed")]);
    std::thread::sleep(Duration::from_millis(500));
    app.until("still ready", ready_on);
    assert_eq!(app.state.epoch(), epoch, "a rename did not dial again: {:?}", app.connects());

    // Pointed at B: the app dials B under a new epoch and the old gateway's events are ignored.
    app.edit(&id, &[("url", &b.base)]);
    app.until("dialed again", |s| s.epoch() == epoch + 1);
    app.until("ready on B", ready_on);
    assert_eq!(app.connects().last(), Some(&(epoch + 1, Some(id.clone()))));
    assert!(b.seen().iter().any(|t| t == &format!("/api/ws?token={GOOD_TOKEN}")), "B was dialed: {:?}", b.seen());
}

/// A server that answers every connection with `reply` and closes.
async fn answering(reply: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        while let Ok((mut tcp, _)) = listener.accept().await {
            let _ = tcp.write_all(reply).await;
            let _ = tcp.shutdown().await;
        }
    });
    addr.to_string()
}

/// A remote test ends at the first failure, with its reason, instead of waiting out the deadline
/// the app's own reconnects take; the reason never carries the token or a header value.
#[tokio::test]
async fn a_remote_test_ends_at_its_first_failure_with_the_reason_and_no_secret() {
    let dir = TempDir::new("hermes-native-conn-remote-first-failure");
    let config = config_at(dir.path());
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let down = format!("http://{}", closed.local_addr().expect("addr"));
    drop(closed);
    let broken = answering(b"HTTP/1.1 500 Oops\r\ncontent-length: 0\r\n\r\n").await;
    let not_tls = answering(b"this is not TLS\r\n").await;
    let cases = [
        ("Down", down, "refused"),
        ("Broken", format!("http://{broken}"), "500"),
        ("NoHost", "http://no-such-host.invalid:9".to_owned(), ""),
        ("NotTls", format!("https://{not_tls}"), ""),
    ];
    for (label, url, says) in cases {
        let id = save(
            &config.stores,
            json!({"kind": "remote", "label": label, "url": url, "authMode": "token",
            "token": "tok-SECRET-0123456789", "headers": {"X-Proxy": "hdr-SECRET-987"}}),
        );
        let started = Instant::now();
        let failed = connection_test::test(&config, &id).await.expect_err("fails");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(8), "{label}: the test waited {took:?} (deadline 15 s)");
        assert!(!failed.message.trim().is_empty(), "{label}: no reason");
        assert!(failed.message.to_ascii_lowercase().contains(says), "{label}: {}", failed.message);
        assert_eq!(failed.text().name(), Some("conn.test.unreachable"), "{label}: said as ours");
        assert!(!failed.message.contains("SECRET"), "{label}: {}", failed.message);
        assert!(!failed.text().english().contains("SECRET"));
    }
}

// ---------------------------------------------------------------- SSH

#[cfg(unix)]
mod ssh_cases {
    use super::*;
    use std::sync::OnceLock;

    /// Set only in the child process `in_child` starts: the directory holding the fakes, which is
    /// also the first entry of that child's `PATH`.
    const FAKES_ENV: &str = "HERMES_NATIVE_TEST_CONNECTION_FAKES";

    /// The fake `ssh`. Its state directory is the parent of the control socket's directory, so
    /// it needs nothing from the environment; it exports `FAKE_STATE` to the "remote" command.
    /// Flags there: `denied` (the key is refused), `slow-exit` (seconds `-O exit` takes to land),
    /// `slow-exec` (seconds every command over the channel takes to start).
    /// `masters` gets a line per master started, `exits` one per `-O exit` (written before the
    /// master goes, so a test that saw it gone also sees the exit counted).
    const FAKE_SSH: &str = r#"#!/bin/sh
prev=""; op=""; master=""; ctl=""; last=""
for a; do
  case "$prev" in
    -O) op="$a" ;;
    -o) case "$a" in ControlPath=*) ctl="${a#ControlPath=}" ;; esac ;;
  esac
  [ "$a" = "-M" ] && master=1
  prev="$a"; last="$a"
done
d="$(dirname "$(dirname "$ctl")")"
echo "$*" >> "$d/ssh.log"
if [ -e "$d/denied" ]; then echo "ubuntu@fake-host.invalid: Permission denied (publickey)." >&2; exit 255; fi
if [ -n "$master" ]; then touch "$d/master"; echo M >> "$d/masters"; exit 0; fi
case "$op" in
  check) [ -e "$d/master" ] && exit 0; echo "Control socket connect: No such file or directory" >&2; exit 255 ;;
  exit) [ -e "$d/slow-exit" ] && sleep "$(cat "$d/slow-exit")"; echo X >> "$d/exits"; rm -f "$d/master"; exit 0 ;;
esac
[ -e "$d/master" ] || { echo "mux_client_request_session: no master" >&2; exit 255; }
[ -e "$d/slow-exec" ] && sleep "$(cat "$d/slow-exec")"
FAKE_STATE="$d/state" exec sh -c "$last"
"#;

    /// The fake `hermes` on the "host": `tickets --probe` only. State in `$FAKE_STATE`:
    /// `protocol`, `hang` (the probe never answers), `probe-delay` (seconds; afterwards a master
    /// torn down meanwhile cuts the session, as `ssh -O exit` does). Every call is logged.
    const FAKE_HERMES: &str = r#"
import json, os, sys, time
state = os.environ["FAKE_STATE"]
root = os.path.dirname(state)
def read(name, default=None):
    try:
        with open(os.path.join(state, name)) as f:
            return f.read().strip()
    except FileNotFoundError:
        return default
with open(os.path.join(state, "log"), "a") as f:
    f.write(" ".join(sys.argv[1:]) + "\n")
args = sys.argv[1:]
if args[:1] == ["--profile"]:
    args = args[2:]
if args[:3] == ["gateway", "tickets", "--probe"]:
    if read("hang"):
        time.sleep(45)
        sys.exit(0)
    delay = read("probe-delay")
    if delay:
        time.sleep(float(delay))
        if not os.path.exists(os.path.join(root, "master")):
            sys.stderr.write("Shared connection to fake-host.invalid closed.\n")
            sys.exit(255)
    print(json.dumps({"protocol": int(read("protocol", "1")), "purposes": ["interactive"],
                      "windows_service_session": False}))
    sys.exit(0)
sys.stderr.write("fake hermes: unexpected %r\n" % args)
sys.exit(9)
"#;

    struct Fakes {
        dir: PathBuf,
        hermes: PathBuf,
    }

    /// The parent writes the fakes once per process (an executable written while another thread
    /// forks makes Linux refuse the exec); a child only finds them.
    fn fakes() -> &'static Fakes {
        static FAKES: OnceLock<Fakes> = OnceLock::new();
        FAKES.get_or_init(|| {
            if let Some(dir) = std::env::var_os(FAKES_ENV) {
                let dir = PathBuf::from(dir);
                return Fakes { hermes: dir.join("hermes"), dir };
            }
            let dir = common::process_dir("hermes-native-conn-fakes");
            let executable = |name: &str, text: &str| {
                let path = dir.join(name);
                std::fs::write(&path, text).expect("write");
                let mut perms = std::fs::metadata(&path).expect("meta").permissions();
                std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
                std::fs::set_permissions(&path, perms).expect("chmod");
                path
            };
            std::fs::write(dir.join("fake.py"), FAKE_HERMES).expect("write fake");
            let hermes =
                executable("hermes", &format!("#!/bin/sh\nexec python3 -I {} \"$@\"\n", dir.join("fake.py").display()));
            executable("ssh", FAKE_SSH);
            Fakes { dir, hermes }
        })
    }

    /// Run the `#[ignore]`d case `inner::<name>` in a child of this test binary whose `PATH`
    /// starts with the fakes, so the `ssh` Settings runs is the fake one.
    fn in_child(name: &str) {
        let fakes = fakes();
        let mut path = vec![fakes.dir.clone()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        let exact = format!("ssh_cases::inner::{name}");
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([exact.as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env("PATH", std::env::join_paths(path).expect("PATH"))
            .env(FAKES_ENV, &fakes.dir)
            .output()
            .expect("the child test ran");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{exact} failed in its child:\n{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{exact} did not run in its child:\n{stdout}\n{stderr}");
    }

    macro_rules! in_children {
        ($($name:ident),* $(,)?) => {
            $(
                #[test]
                fn $name() {
                    in_child(stringify!($name));
                }
            )*
        };
    }

    in_children!(
        a_saved_ssh_entry_is_probed_over_its_channel_and_the_master_is_closed_afterwards,
        a_refused_key_fails_the_test_with_the_reason_and_starts_no_master,
        a_missing_hermes_on_the_host_fails_the_test_with_the_path_and_closes_the_master,
        a_probe_that_never_answers_fails_the_test_and_closes_the_master,
        two_entries_on_one_host_each_reopen_the_channel_the_other_closed,
        two_entries_on_one_host_tested_together_share_the_channel_and_both_succeed,
        two_entries_on_one_host_tested_together_start_one_master,
        a_teardown_that_lands_late_does_not_cut_the_next_test_on_the_same_host,
        an_ssh_test_that_outlasts_its_deadline_fails_and_closes_the_master,
        a_passive_rejecting_ssh_entry_is_never_executed_across_refresh_and_shutdown,
    );

    mod inner {
        use super::*;

        const CHILD_ONLY: &str = "a child case: run it through its wrapper so `ssh` is the fake";

        /// One test's "host" and the app's stores, all under one directory.
        struct Host {
            dir: TempDir,
        }

        impl Host {
            /// `None` outside the wrapper's child: never run a real `ssh`.
            fn new(name: &str) -> Option<Host> {
                let dir = PathBuf::from(std::env::var_os(FAKES_ENV)?);
                let first = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).next();
                assert_eq!(first.as_deref(), Some(dir.as_path()), "the fakes come first on PATH");
                assert_eq!(fakes().dir, dir);
                let dir = TempDir::new(&format!("hermes-native-conn-ssh-{name}"));
                std::fs::create_dir_all(dir.path().join("state")).expect("state");
                Some(Host { dir })
            }

            fn path(&self) -> &Path {
                self.dir.path()
            }

            fn config(&self) -> BridgeConfig {
                config_at(self.path())
            }

            fn set(&self, name: &str, value: &str) {
                std::fs::write(self.path().join("state").join(name), value).expect("state");
            }

            fn flag(&self, name: &str, value: &str) {
                std::fs::write(self.path().join(name), value).expect("flag");
            }

            fn lines(&self, name: &str) -> usize {
                std::fs::read_to_string(self.path().join(name)).unwrap_or_default().lines().count()
            }

            fn masters(&self) -> usize {
                self.lines("masters")
            }

            fn probes(&self) -> Vec<String> {
                std::fs::read_to_string(self.path().join("state/log"))
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| l.contains("--probe"))
                    .map(str::to_owned)
                    .collect()
            }

            /// Whether the master is gone within a few seconds (a link's last drop asks it to
            /// exit without waiting).
            fn master_closed(&self) -> bool {
                let deadline = Instant::now() + Duration::from_secs(20);
                while self.path().join("master").exists() {
                    if Instant::now() > deadline {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                true
            }

            fn save(&self, label: &str, extra: Value) -> String {
                let mut payload = json!({"kind": "ssh", "label": label, "host": "fake-host.invalid", "user": "ubuntu",
                    "remoteHermesPath": fakes().hermes.display().to_string()});
                payload.as_object_mut().expect("object").extend(object(extra));
                save(&self.config().stores, payload)
            }
        }

        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn a_saved_ssh_entry_is_probed_over_its_channel_and_the_master_is_closed_afterwards() {
            let Some(host) = Host::new("ok") else { return eprintln!("{CHILD_ONLY}") };
            host.set("protocol", "3");
            let id = host.save("VPS", json!({"remoteProfile": "work", "port": 2222}));
            let ok = connection_test::test(&host.config(), &id).await.expect("probed");
            assert_eq!(ok.transport, "ssh");
            assert_eq!(ok.detail.map(|d| d.english()).as_deref(), Some("Hermes answered (tickets protocol 3)."));
            assert_eq!(host.probes(), ["--profile work gateway tickets --probe --json"]);
            let log = std::fs::read_to_string(host.path().join("ssh.log")).unwrap_or_default();
            assert!(
                log.contains("BatchMode=yes") && log.contains("-p 2222") && log.contains("ubuntu@fake-host.invalid")
            );
            assert_eq!(host.masters(), 1);
            assert!(host.master_closed(), "a test leaves no ControlMaster running");
        }

        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn a_refused_key_fails_the_test_with_the_reason_and_starts_no_master() {
            let Some(host) = Host::new("denied") else { return eprintln!("{CHILD_ONLY}") };
            host.flag("denied", "");
            let id = host.save("VPS", json!({}));
            let failed = connection_test::test(&host.config(), &id).await.expect_err("the key is refused");
            assert!(failed.message.contains("ssh-agent"), "{}", failed.message);
            assert!(failed.message.contains("Permission denied"), "{}", failed.message);
            assert_eq!(host.masters(), 0);
            assert!(host.probes().is_empty());
        }

        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn a_missing_hermes_on_the_host_fails_the_test_with_the_path_and_closes_the_master() {
            let Some(host) = Host::new("no-hermes") else { return eprintln!("{CHILD_ONLY}") };
            let id = host.save("VPS", json!({"remoteHermesPath": "/nonexistent/hermes"}));
            let failed = connection_test::test(&host.config(), &id).await.expect_err("no hermes there");
            assert!(failed.message.contains("/nonexistent/hermes"), "{}", failed.message);
            assert!(failed.message.contains("not an executable"), "{}", failed.message);
            assert_eq!(host.masters(), 1);
            assert!(host.master_closed(), "a failed test leaves no ControlMaster running");
        }

        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn a_probe_that_never_answers_fails_the_test_and_closes_the_master() {
            let Some(host) = Host::new("hang") else { return eprintln!("{CHILD_ONLY}") };
            host.set("hang", "1");
            let id = host.save("VPS", json!({}));
            let started = Instant::now();
            let failed = connection_test::test(&host.config(), &id).await.expect_err("no answer");
            // `tickets --probe` has `HELLO_TIMEOUT` (30 s), inside the test's own deadline.
            assert!(
                started.elapsed() < connection_test::SSH_TEST_TIMEOUT + Duration::from_secs(5),
                "{:?}",
                started.elapsed()
            );
            assert!(failed.message.contains("did not answer"), "{}", failed.message);
            assert!(host.master_closed(), "a timed-out test leaves no ControlMaster running");
        }

        /// The same user, host and port under two names and two remote profiles: one control
        /// socket. A's test tears the master down when it ends; B's test must open a new one, not
        /// find A's closed channel.
        #[test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        fn two_entries_on_one_host_each_reopen_the_channel_the_other_closed() {
            let Some(host) = Host::new("same-host") else { return eprintln!("{CHILD_ONLY}") };
            let mut app = App::start(host.config());
            let hermes = fakes().hermes.display().to_string();
            let entry = |label: &str, profile: Option<&str>| {
                let mut e = json!({"kind": "ssh", "label": label, "host": "fake-host.invalid", "user": "ubuntu",
                    "port": 22, "remoteHermesPath": hermes});
                if let Some(p) = profile {
                    e["remoteProfile"] = json!(p);
                }
                e
            };
            app.save(entry("VPS default", None)).expect("A saved");
            app.save(entry("VPS work", Some("work"))).expect("B saved, though it shares A's host");
            let reg = raw_registry(&host.config().stores);
            let id_of = |label: &str| {
                reg["connections"].as_array().and_then(|l| l.iter().find(|c| c["label"] == label)).expect(label)["id"]
                    .as_str()
                    .expect("id")
                    .to_owned()
            };
            let (a, b) = (id_of("VPS default"), id_of("VPS work"));

            // ensure (A) -> A ends: `-O exit` -> ensure (B).
            assert_eq!(app.test(&a).expect("A").transport, "ssh");
            assert!(host.master_closed(), "A's channel is torn down when its test ends");
            assert_eq!(host.lines("exits"), 1);
            let b_test = app.test(&b).expect("B reopens the channel A closed");
            assert_eq!(b_test.detail.map(|d| d.english()).as_deref(), Some("Hermes answered (tickets protocol 1)."));
            assert_eq!(host.masters(), 2, "B started its own master after A's was gone");
            assert!(host.master_closed());
            assert_eq!(
                host.probes(),
                ["gateway tickets --probe --json", "--profile work gateway tickets --probe --json"]
            );

            // And A again after B: the order does not matter.
            app.test(&a).expect("A again");
            assert_eq!(host.masters(), 3);
            assert!(host.master_closed());
        }

        #[test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        fn two_entries_on_one_host_tested_together_share_the_channel_and_both_succeed() {
            let Some(host) = Host::new("together") else { return eprintln!("{CHILD_ONLY}") };
            // Each probe takes a while, so the two tests overlap.
            host.set("probe-delay", "0.8");
            let a = host.save("VPS default", json!({}));
            let b = host.save("VPS work", json!({"remoteProfile": "work"}));
            let mut app = App::start(host.config());
            let (ga, gb) = (app.generation(), app.generation());
            app.bridge.send([
                Command::TestConnection { generation: ga, id: a.clone() },
                Command::TestConnection { generation: gb, id: b.clone() },
            ]);
            app.tested(ga, &a).expect("A, while B runs");
            app.tested(gb, &b).expect("B, while A runs: A's end did not cut B's session");
            assert!(host.master_closed(), "the last one out closes it");
            assert_eq!(host.lines("exits"), 1, "only the last holder asked the master to exit");
        }

        /// Two links to one host ensure at once: one starts the master, the other waits for it
        /// and adopts it. (Were the lock per link, both would start one, and with OpenSSH the
        /// second `ensure` would unlink the first master's socket, leaving that master running
        /// where `-O exit` cannot reach it.)
        #[test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        fn two_entries_on_one_host_tested_together_start_one_master() {
            let Some(host) = Host::new("together-one") else { return eprintln!("{CHILD_ONLY}") };
            host.set("probe-delay", "0.8");
            let a = host.save("VPS default", json!({}));
            let b = host.save("VPS work", json!({"remoteProfile": "work"}));
            let mut app = App::start(host.config());
            let (ga, gb) = (app.generation(), app.generation());
            app.bridge.send([
                Command::TestConnection { generation: ga, id: a.clone() },
                Command::TestConnection { generation: gb, id: b.clone() },
            ]);
            app.tested(ga, &a).expect("A");
            app.tested(gb, &b).expect("B");
            assert_eq!(host.masters(), 1, "one master serves both; a second one is orphaned with OpenSSH");
        }

        /// `SshLink`'s last drop fires `ssh -O exit` without waiting; a test started right after
        /// must not find the dying master still answering `-O check`, adopt it, and lose its
        /// session when the exit lands. Modelled by an `-O exit` that takes 0.4 s to land and a
        /// probe that takes 1 s (a master torn down meanwhile cuts it).
        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn a_teardown_that_lands_late_does_not_cut_the_next_test_on_the_same_host() {
            let Some(host) = Host::new("late-exit") else { return eprintln!("{CHILD_ONLY}") };
            let a = host.save("VPS default", json!({}));
            let b = host.save("VPS work", json!({"remoteProfile": "work"}));
            host.set("probe-delay", "1.0");
            host.flag("slow-exit", "0.4");
            let config = host.config();
            connection_test::test(&config, &a).await.expect("A");
            let b_test = connection_test::test(&config, &b).await;
            if let Err(f) = b_test {
                panic!("B, started right after A's teardown was asked for: {}", f.message);
            }
            assert_eq!(host.masters(), 2, "B waited for A's teardown and started its own master");
            assert!(host.master_closed());
        }

        /// A saved SSH entry the user has not chosen is roster-passive only. Even with its key
        /// refused, a registry refresh and bridge shutdown must never execute the fake `ssh`.
        #[test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        fn a_passive_rejecting_ssh_entry_is_never_executed_across_refresh_and_shutdown() {
            let Some(host) = Host::new("passive-denied") else { return eprintln!("{CHILD_ONLY}") };
            host.flag("denied", "");
            host.save("Rejecting VPS", json!({}));
            let mut app = Loop::start(host.config());
            app.until("the model saw the saved connections", |s| s.connected);

            // Two registry polls cross the rewrite below and the bridge shutdown. The roster may
            // show the entry passively, but it has no transport of its own to dial or probe.
            for _ in 0..2 {
                let path = host.config().stores.registry_path();
                let bytes = std::fs::read(&path).expect("registry");
                std::fs::write(&path, bytes).expect("registry refresh");
                let deadline = Instant::now() + Duration::from_millis(2400);
                while Instant::now() < deadline {
                    for event in app.app.bridge.drain() {
                        app.apply(event);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            drop(app);
            assert!(
                !host.path().join("ssh.log").exists(),
                "a passive rejecting entry executed ssh: {}",
                std::fs::read_to_string(host.path().join("ssh.log")).unwrap_or_default()
            );
            assert_eq!(host.masters(), 0);
        }

        /// Every step within its own deadline, all three together past `SSH_TEST_TIMEOUT`: the
        /// test still ends on time, and the channel it opened is closed.
        #[tokio::test]
        #[ignore = "a child case: run through ssh_cases::<name>"]
        async fn an_ssh_test_that_outlasts_its_deadline_fails_and_closes_the_master() {
            let Some(host) = Host::new("deadline") else { return eprintln!("{CHILD_ONLY}") };
            // uname, the hermes lookup and the probe: 3 x 16 s, each under its own 20-30 s limit.
            host.flag("slow-exec", "16");
            let id = host.save("VPS", json!({}));
            let started = Instant::now();
            let failed = connection_test::test(&host.config(), &id).await.expect_err("too slow in all");
            let took = started.elapsed();
            assert!(took >= connection_test::SSH_TEST_TIMEOUT - Duration::from_secs(1), "{took:?}");
            assert!(took < connection_test::SSH_TEST_TIMEOUT + Duration::from_secs(5), "{took:?}");
            assert!(failed.message.contains("did not finish within 45 s"), "{}", failed.message);
            assert!(host.master_closed(), "the channel the test opened is closed");
        }
    }
}
