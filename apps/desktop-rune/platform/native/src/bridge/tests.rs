//! The bridge's contract: events in order, one UI wake per batch, answers matched to their tags,
//! every event stamped with its connection's epoch, and the saved connections as the picker
//! shows them.

use super::*;
use hermes_model::Tag;
use hermes_model::roster::RosterEvent;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn counting() -> (Arc<AtomicUsize>, impl Fn() + Send + Sync + 'static) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    (wakes, move || {
        w.fetch_add(1, Ordering::SeqCst);
    })
}

#[test]
fn a_batch_wakes_the_ui_once_and_more_before_the_drain_wakes_nothing() {
    let (wakes, wake) = counting();
    let queue = Queue::new(wake);
    assert!(queue.push_all([1, 2, 3]));
    assert!(!queue.push_all([4]), "the UI has not drained yet");
    assert!(!queue.push_all(Vec::<i32>::new()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(queue.drain(), [1, 2, 3, 4]);
    assert!(!queue.push_all(Vec::<i32>::new()), "an empty batch wakes nobody");
    assert!(queue.push_all([5]));
    assert_eq!((wakes.load(Ordering::SeqCst), queue.drain()), (2, vec![5]));
}

fn conn(epoch: u64) -> Conn {
    let (tx, rx) = mpsc::unbounded_channel();
    Conn {
        epoch,
        gateway: Gateway::new(GatewayConfig::desktop("0.0.0-test")),
        driver: Driver::new(tx),
        inputs: rx,
        tags: HashMap::new(),
        rest: HashMap::new(),
    }
}

/// A conn whose gateway reached `Ready` on scripted platform inputs: the driver's effects are
/// inspected, never executed, so no socket is opened and nothing leaves the machine.
fn ready_conn(epoch: u64) -> Conn {
    use hermes_platform::{Effect, Frame, Millis, Sensitive};
    let mut c = conn(epoch);
    let mut effects = Vec::new();
    let out = c.gateway.start(Millis(0));
    effects.extend(out.effects);
    let discover = effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Discover { op, .. } => Some(*op),
            _ => None,
        })
        .expect("a discover effect");
    let out = c.gateway.handle(
        Millis(0),
        Input::Discovered {
            op: discover,
            url: "ws://127.0.0.1:1/api/ws".into(),
            api_origin: "http://127.0.0.1:1".into(),
            instance_id: "i".into(),
        },
    );
    effects.extend(out.effects);
    let mint = effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::MintTicket { op, .. } => Some(*op),
            _ => None,
        })
        .expect("a mint effect");
    let out = c.gateway.handle(Millis(0), Input::TicketMinted { op: mint, ticket: Sensitive("tk".into()) });
    effects.extend(out.effects);
    let socket = effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::WsOpen { conn, .. } => Some(*conn),
            _ => None,
        })
        .expect("a socket effect");
    let out = c.gateway.handle(Millis(0), Input::WsOpened { conn: socket, protocol: Some("hermes-gateway-v1".into()) });
    effects.extend(out.effects);
    let ready = json!({
        "jsonrpc": "2.0", "method": "event",
        "params": {"type": "gateway.ready", "payload": {}}
    });
    let out = c.gateway.handle(Millis(0), Input::WsText { conn: socket, text: Frame(ready.to_string()) });
    effects.extend(out.effects);
    assert!(matches!(c.gateway.status(), Status::Ready), "{:?}", c.gateway.status());
    c
}

#[test]
fn answers_come_back_with_their_tag_and_everything_else_with_the_epoch() {
    let mut c = conn(7);
    let tag = Tag::ListSessions { epoch: 7, generation: 1, page: hermes_model::ListPage::Live };
    c.tags.insert(CallId(1), tag.clone());
    c.tags.insert(CallId(2), Tag::ListSessions { epoch: 7, generation: 2, page: hermes_model::ListPage::Live });
    let answer = GatewayEvent::Response { id: CallId(1), method: "session.list".into(), result: Ok(json!({})) };
    let refused = RpcError { code: 4001, message: "conflict".into(), data: Some(json!({"revision": 3})) };
    let refusal = GatewayEvent::Response { id: CallId(2), method: "session.list".into(), result: Err(refused) };
    let stray = GatewayEvent::Response { id: CallId(9), method: "x".into(), result: Ok(json!({})) };
    let status = GatewayEvent::Status(Status::Ready);
    let events: Vec<Event> = [answer, refusal, stray, status].into_iter().filter_map(|e| c.event(e)).collect();
    let printed = format!("{events:?}");
    assert_eq!(events.len(), 3, "{printed}");
    assert!(matches!(&events[0], Event::Answered { tag: t, result: Ok(_) } if *t == tag));
    let Event::Answered { result: Err(failure), .. } = &events[1] else { panic!("{printed}") };
    assert_eq!((failure.code, failure.data.clone()), (Some(4001), Some(json!({"revision": 3}))));
    assert!(matches!(&events[2], Event::Gateway { epoch: 7, event: GatewayEvent::Status(Status::Ready) }));
    assert!(c.tags.is_empty(), "every answered call is forgotten");

    let mut c = conn(1);
    c.tags.insert(CallId(3), tag.clone());
    let lost = GatewayEvent::Failed { id: CallId(3), method: "m".into(), failure: CallFailure::Disconnected };
    assert!(matches!(c.event(lost), Some(Event::Answered { result: Err(f), .. }) if f.code.is_none()));
}

#[test]
fn the_picker_lists_every_saved_connection_and_opens_what_the_launch_mode_says() {
    let reg = registry::normalize(Some(&json!({
    "primary": "vps", "lastUsed": "lab", "launchMode": "primary",
    "connections": [
        {"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example"},
        {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://lab.example", "token": "tok-1234567890"},
        {"id": "sealed", "kind": "remote", "label": "Sealed", "url": "https://s.example",
         "token": {"encoding": "safeStorage", "value": "c2VhbGVk"}},
        {"id": "cloud", "kind": "remote", "label": "Cloud", "url": "https://c.example", "authMode": "oauth"}
    ]})));
    let (connections, launch) = connections_of(&reg);
    let listed: Vec<(&str, &str, bool)> =
        connections.iter().map(|c| (c.id.as_str(), c.kind.as_str(), c.unusable.is_some())).collect();
    assert!(listed.contains(&("local", "local", false)), "{listed:?}");
    assert!(listed.contains(&("vps", "ssh", false)));
    assert!(listed.contains(&("lab", "remote", false)));
    assert!(listed.contains(&("sealed", "remote", true)), "a keychain-sealed token cannot be read here");
    assert!(listed.contains(&("cloud", "remote", false)), "an OAuth sign-in is read when dialing");
    assert_eq!(launch.as_deref(), Some("vps"));
    // Why it cannot be dialed, and the local entry's stored name, are said in the user's language;
    // a name the user gave is shown as written.
    let said = |id: &str| connections.iter().find(|c| c.id == id).expect("listed");
    assert_eq!(said("sealed").unusable.as_ref().and_then(|t| t.name()), Some("connection.sealed_token"));
    assert_eq!(said("local").label.name(), Some("connection.this_device"));
    assert_eq!(said("vps").label, hermes_model::Text::raw("VPS"));
    let renamed =
        registry::normalize(Some(&json!({"connections": [{"id": "local", "kind": "local", "label": "Laptop"}]})));
    assert_eq!(connections_of(&renamed).0[0].label, hermes_model::Text::raw("Laptop"));
    let last_used = registry::normalize(Some(&json!({"primary": "vps", "lastUsed": "lab", "launchMode": "last-used",
        "connections": [{"id": "vps", "kind": "ssh", "label": "VPS", "host": "h"},
                        {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://l.example", "token": "t"}]})));
    assert_eq!(connections_of(&last_used).1.as_deref(), Some("lab"));
}

#[test]
fn settings_hears_whether_an_oauth_entry_is_signed_in_and_never_the_sign_in() {
    let root = TempRoot::new("signed-in");
    let stores = Stores::at(&root.0);
    let save = |payload: serde_json::Value| {
        stores.save_connection(payload.as_object().expect("object")).expect("saved").entry["id"]
            .as_str()
            .map(str::to_owned)
    };
    let a = save(json!({"kind": "remote", "label": "A", "url": "https://a.example", "authMode": "oauth"})).expect("A");
    save(json!({"kind": "remote", "label": "B", "url": "https://b.example", "authMode": "oauth"})).expect("B");
    save(json!({"kind": "remote", "label": "T", "url": "https://t.example", "token": "tok-1234567890"})).expect("T");
    let set =
        json!({"accessToken": "at-secret-aaaa", "refreshToken": "rt-secret-aaaa", "expiresAt": 4_102_444_800_u64});
    stores.sign_in(&a, &set, "https://a.example").expect("signed in");
    let shown = |stores: &Stores| {
        let [_, Event::ConnectionRegistryLoaded { registry }] =
            registry_events(stores, &stores.read_registry().expect("read"))
        else {
            panic!("the registry event");
        };
        registry
    };
    let registry = shown(&stores);
    let signed_in = |label: &str| {
        registry["connections"]
            .as_array()
            .expect("list")
            .iter()
            .find(|c| c["label"] == label)
            .map(|c| c["signedIn"].clone())
    };
    assert_eq!(signed_in("A"), Some(json!(true)));
    assert_eq!(signed_in("B"), Some(json!(false)));
    assert_eq!(signed_in("T"), Some(serde_json::Value::Null), "a token entry has no sign-in to show");
    assert!(!registry.to_string().contains("secret"), "{registry}");
    stores.sign_out(&a).expect("signed out");
    assert_eq!(shown(&stores)["connections"][1]["signedIn"], json!(false));
}

#[test]
fn a_journal_is_named_by_its_connection_in_the_store_alphabet() {
    assert_eq!(journal_store("local"), "journal-local");
    assert_eq!(journal_store("my lab/1"), "journal-my_lab_1");
}

/// A temporary root holding the shared stores, removed on drop.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> TempRoot {
        let dir = std::env::temp_dir().join(format!("hermes-bridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempRoot(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for(bridge: &Bridge, mut until: impl FnMut(&[Event]) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    for _ in 0..500 {
        seen.extend(bridge.drain());
        if until(&seen) {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("not seen: {seen:?}");
}

fn config(root: &TempRoot) -> BridgeConfig {
    BridgeConfig {
        version: "0.0.0-test".into(),
        stores: Stores::at(&root.0),
        // Never run: only saved connections are dialed here.
        local: HermesCommand::new(root.0.join("no-hermes")),
        facts: LocalFacts::from_process(root.0.join("home")),
        kv_root: None,
        ssh_control_dir: root.0.join("ssh"),
        browser: None,
    }
}

/// Write the saved connections as Electron would.
fn save_registry(root: &TempRoot, connections: serde_json::Value) {
    let doc = json!({"version": hermes_store::registry::REGISTRY_VERSION, "connections": connections});
    let path = Stores::at(&root.0).registry_path();
    std::fs::write(&path, serde_json::to_vec(&doc).expect("json")).expect("written");
}

fn statuses(events: &[Event]) -> Vec<(u64, Status)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Gateway { epoch, event: GatewayEvent::Status(s) } => Some((*epoch, s.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn with_no_connection_a_call_fails_an_input_is_not_sent_and_try_again_builds_it_anew() {
    let root = TempRoot::new("retry");
    // A remote gateway whose token only Electron's keychain can open.
    let sealed = json!({"encoding": "safeStorage", "value": "c2VhbGVk"});
    save_registry(
        &root,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": "http://127.0.0.1:9", "token": sealed}]),
    );
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::ConnectionsLoaded { .. })));
    bridge.send([Command::Connect { epoch: 2, connection_id: Some("lab".into()), remember: true }]);
    let failed = wait_for(&bridge, |e| !statuses(e).is_empty());
    assert!(matches!(&statuses(&failed)[..], [(2, Status::Failed { .. })]), "{failed:?}");

    let tag = Tag::ListSessions { epoch: 2, generation: 1, page: hermes_model::ListPage::Live };
    bridge.send([
        Command::Call { tag: tag.clone(), method: "session.list", params: json!({}) },
        Command::Submit { input_id: "in-1".into(), params: json!({"session_id": "s", "text": "x"}) },
    ]);
    let answered = wait_for(&bridge, |e| e.len() >= 2);
    assert!(matches!(&answered[0], Event::Answered { tag: t, result: Err(_) } if *t == tag), "{answered:?}");
    // In the user's language: a sentence of ours, not English.
    assert!(
        matches!(&answered[0], Event::Answered { result: Err(f), .. } if f.text().name() == Some("call.not_connected")),
        "{answered:?}"
    );
    assert!(
        matches!(&answered[1], Event::Gateway { epoch: 2, event: GatewayEvent::Submission(SubmissionEvent::NotSent { input_id, .. }) } if input_id == "in-1"),
        "{answered:?}"
    );

    // The token is entered again in Electron; "try again" reads it and dials.
    save_registry(
        &root,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": "http://127.0.0.1:9", "token": "tok-1234567890"}]),
    );
    bridge.send([Command::Reconnect]);
    let dialing = wait_for(&bridge, |e| !statuses(e).is_empty());
    assert!(
        statuses(&dialing).iter().all(|(epoch, s)| *epoch == 2 && !matches!(s, Status::Failed { .. })),
        "{dialing:?}"
    );
    drop(bridge);
    // It never connected: nothing was remembered.
    let reg = Stores::at(&root.0).read_registry().expect("registry");
    assert_eq!(reg["lastUsed"], "local");
}

#[test]
fn the_bridge_says_first_which_languages_the_user_wants_the_saved_one_before_the_systems() {
    let root = TempRoot::new("languages");
    Stores::at(&root.0)
        .write_prefs(&[(hermes_text::LOCALE_PREFERENCE.to_owned(), Some("ko".to_owned()))], false)
        .expect("prefs");
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    let seen = wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::LanguagesPreferred { .. })));
    let Some(Event::LanguagesPreferred { tags }) = seen.first() else { panic!("the languages come first: {seen:?}") };
    let mut wanted = vec!["ko".to_owned()];
    wanted.extend(hermes_text::system_languages());
    assert_eq!(*tags, wanted);
    drop(bridge);
    // Nothing saved: the system's alone.
    let tags = |event: Event| match event {
        Event::LanguagesPreferred { tags } => tags,
        other => panic!("{other:?}"),
    };
    assert_eq!(tags(languages(None, vec!["id-ID".into()])), ["id-ID"]);
    assert!(tags(languages(Some(" "), Vec::new())).is_empty());
}

#[test]
fn a_failed_first_read_of_the_preferences_says_so_and_a_later_good_one_delivers_them() {
    let root = TempRoot::new("prefs-unreadable");
    let stores = Stores::at(&root.0);
    // A directory where the file belongs: not "missing", unreadable.
    std::fs::create_dir(stores.prefs_path()).expect("dir");
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    let seen = wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::PrefsUnreadable)));
    assert!(
        !seen.iter().any(|e| matches!(e, Event::PrefsLoaded { .. })),
        "an unreadable file must not look like an empty one: {seen:?}"
    );
    std::fs::remove_dir(stores.prefs_path()).expect("dir removed");
    let key = hermes_model::roster::SECTIONS_PREF.to_owned();
    stores.write_prefs(&[(key.clone(), Some("{\"version\":1}".to_owned()))], false).expect("prefs");
    let later = wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::PrefsLoaded { .. })));
    let Some(Event::PrefsLoaded { values }) = later.iter().find(|e| matches!(e, Event::PrefsLoaded { .. })) else {
        unreachable!()
    };
    assert_eq!(values.get(&key).and_then(|v| v.as_str()), Some("{\"version\":1}"));
    // Delivered once: the bridge stops asking.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!bridge.drain().iter().any(|e| matches!(e, Event::PrefsLoaded { .. })));
}

#[test]
fn a_connection_added_in_electron_reaches_the_picker() {
    let root = TempRoot::new("refresh");
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    let first = wait_for(&bridge, |e| e.len() >= 2);
    let Event::ConnectionsLoaded { connections, .. } = &first[1] else { panic!("{first:?}") };
    assert_eq!(connections.len(), 1, "this device only");
    save_registry(&root, json!([{"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example"}]));
    let again = wait_for(&bridge, |e| !e.is_empty());
    let Event::ConnectionsLoaded { connections, .. } = &again[0] else { panic!("{again:?}") };
    assert!(connections.iter().any(|c| c.id == "vps"), "{connections:?}");
    // Unchanged, it is not read (nor sent) again.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(bridge.drain().is_empty());
}

#[test]
fn the_bridge_lists_the_connections_then_reports_a_connection_it_cannot_dial_under_its_epoch() {
    let root = TempRoot::new("list");
    let (wakes, wake) = counting();
    let bridge = Bridge::start(config(&root), wake).expect("started");
    // One batch, one wake: the languages to speak, then the connections.
    let loaded = wait_for(&bridge, |e| e.len() >= 2);
    assert!(matches!(&loaded[0], Event::LanguagesPreferred { .. }), "{loaded:?}");
    assert!(matches!(&loaded[1], Event::ConnectionsLoaded { last_used: Some(id), .. } if id == "local"), "{loaded:?}");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    bridge.send([Command::Connect { epoch: 3, connection_id: Some("gone".into()), remember: true }]);
    let failed = wait_for(&bridge, |e| !e.is_empty());
    assert!(
        matches!(&failed[..], [Event::Gateway { epoch: 3, event: GatewayEvent::Status(Status::Failed { .. }) }]),
        "{failed:?}"
    );
    drop(bridge);
}

#[test]
fn an_attached_file_is_read_whole_unless_it_is_too_big_missing_or_not_a_file() {
    let dir = std::env::temp_dir().join(format!("hermes-readfile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let small = dir.join("catatan.txt");
    std::fs::write(&small, b"halo").expect("file");
    let read = read_capped(small.to_str().expect("utf-8 path"), 1024).expect("read");
    assert_eq!((read.name.as_str(), read.bytes.as_slice()), ("catatan.txt", &b"halo"[..]));

    // Exactly the cap is fine; one byte over is refused (by name, in words).
    assert!(read_capped(small.to_str().expect("path"), 4).is_ok());
    let why = read_capped(small.to_str().expect("path"), 3).expect_err("over the cap");
    assert!(why.english().contains("catatan.txt is over"), "{why:?}");
    assert_eq!(why.name(), Some("file.too_big"));

    let missing = read_capped(dir.join("nope.txt").to_str().expect("path"), 1024).expect_err("missing");
    assert!(missing.english().contains("nope.txt could not be read"), "{missing:?}");
    assert_eq!(missing.name(), Some("file.unreadable"));
    let not_a_file = read_capped(dir.to_str().expect("path"), 1024).expect_err("a directory");
    assert!(not_a_file.english().contains("is not a file"), "{not_a_file:?}");
    let _ = std::fs::remove_dir_all(dir);
}

// ── REST ────────────────────────────────────────────────────────────────────────────────────

/// One request as the fake gateway read it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    /// Lower-cased header lines.
    head: String,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}:");
        self.head.lines().find_map(|l| l.strip_prefix(prefix.as_str())).map(str::trim)
    }
}

/// A gateway's HTTP side for the tests: `/api/t/<status>` answers with that status (a JSON body,
/// except `200`, which answers what the test asked for in the path's tail), `/api/t/slow` never
/// answers, `/api/t/html` is the single-page fallback, `/api/t/moved` redirects. Anything else
/// (the WebSocket the connection also tries) is refused with 404. Every request it reads is kept.
struct FakeGateway {
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeGateway {
    fn start() -> FakeGateway {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let log = seen.clone();
        // How many times the sign-in of the mock OAuth provider was polled.
        let polls = Arc::new(AtomicUsize::new(0));
        let device = format!(
            r#"{{"session_id":"mock-sess","flow":"device_code","user_code":"MOCK-CODE","verification_url":"{origin}/device","expires_in":600,"poll_interval":5}}"#
        );
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(mut tcp) = tcp else { return };
                let (log, polls, device) = (log.clone(), polls.clone(), device.clone());
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let end = loop {
                        let Ok(n) = tcp.read(&mut chunk) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap_or(0));
                    let mut body = buf[end..].to_vec();
                    while body.len() < len {
                        let Ok(n) = tcp.read(&mut chunk) else { return };
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&chunk[..n]);
                    }
                    let mut first = head.lines().next().unwrap_or_default().split(' ');
                    let (method, path) =
                        (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
                    let reply = match path.split('?').next().unwrap_or_default() {
                        "/api/t/slow" => {
                            log.lock().unwrap_or_else(PoisonError::into_inner).push(Seen { method, path, head, body });
                            std::thread::sleep(Duration::from_secs(5));
                            return;
                        }
                        "/api/t/late" => {
                            std::thread::sleep(Duration::from_millis(500));
                            reply(200, "application/json", r#"{"which":"late"}"#, &[])
                        }
                        "/api/t/early" => reply(200, "application/json", r#"{"which":"early"}"#, &[]),
                        "/api/t/html" => reply(200, "text/html", "<!doctype html><html></html>", &[]),
                        "/api/t/moved" => reply(302, "application/json", "", &[("Location", "http://127.0.0.1:1/x")]),
                        "/api/t/200" => reply(200, "application/json", r#"{"ok":true,"n":1}"#, &[]),
                        "/api/t/401" => reply(401, "application/json", r#"{"detail":"Unauthorized"}"#, &[]),
                        "/api/t/403" => reply(403, "application/json", r#"{"detail":"profile_scope_mismatch"}"#, &[]),
                        "/api/t/404" => reply(404, "application/json", r#"{"detail":"Not Found"}"#, &[]),
                        "/api/t/500" => reply(500, "application/json", r#"{"detail":"boom"}"#, &[]),
                        "/api/t/503" => reply(503, "application/json", r#"{"detail":"draining"}"#, &[]),
                        // A mock account provider: a device-code sign-in that is pending once and
                        // then approved, as the gateway's `oauth.py` answers.
                        "/api/providers/oauth" => reply(
                            200,
                            "application/json",
                            r#"{"providers":[{"id":"mock","name":"Mock","flow":"device_code","cli_command":"","status":{"logged_in":false}}]}"#,
                            &[],
                        ),
                        "/api/providers/oauth/mock/start" => reply(200, "application/json", &device, &[]),
                        "/api/providers/oauth/mock/poll/mock-sess" => {
                            let status = if polls.fetch_add(1, Ordering::SeqCst) == 0 { "pending" } else { "approved" };
                            reply(
                                200,
                                "application/json",
                                &format!(r#"{{"session_id":"mock-sess","status":"{status}"}}"#),
                                &[],
                            )
                        }
                        "/api/providers/oauth/sessions/mock-sess" => {
                            reply(200, "application/json", r#"{"ok":true,"session_id":"mock-sess"}"#, &[])
                        }
                        _ => reply(404, "application/json", r#"{"detail":"Not Found"}"#, &[]),
                    };
                    log.lock().unwrap_or_else(PoisonError::into_inner).push(Seen { method, path, head, body });
                    let _ = tcp.write_all(reply.as_bytes());
                });
            }
        });
        FakeGateway { origin, seen }
    }

    /// The requests that reached `path`, in order.
    fn hits(&self, path: &str) -> Vec<Seen> {
        let all = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter().filter(|s| s.path.split('?').next() == Some(path)).cloned().collect()
    }
}

fn reply(status: u16, content_type: &str, body: &str, extra: &[(&str, &str)]) -> String {
    let extra: String = extra.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A bridge connected (epoch 5) to a saved remote gateway in token mode at `origin`, with an extra
/// header the connection carries.
fn bridge_to(root: &TempRoot, origin: &str) -> Bridge {
    save_registry(
        root,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": origin, "token": "tok-0123456789",
            "headers": {"X-Edge-Key": "edge-1"}}]),
    );
    let bridge = Bridge::start(config(root), || {}).expect("started");
    wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::ConnectionsLoaded { .. })));
    bridge.send([Command::Connect { epoch: 5, connection_id: Some("lab".into()), remember: false }]);
    bridge
}

fn rest_tag(epoch: u64, generation: u64, slot: &str) -> hermes_model::RestTag {
    hermes_model::RestTag { epoch, generation, slot: hermes_model::RestSlot::new(slot) }
}

/// Ask `request` and wait for its answer.
fn rest(bridge: &Bridge, generation: u64, request: hermes_gateway::RestRequest) -> hermes_model::RestOutcome {
    let tag = rest_tag(5, generation, "t");
    bridge.send([Command::Rest { tag: tag.clone(), request }]);
    let seen = wait_for(bridge, |e| e.iter().any(|e| matches!(e, Event::RestAnswered { .. })));
    let answered: Vec<_> = seen
        .into_iter()
        .filter_map(|e| match e {
            Event::RestAnswered { tag, result } => Some((tag, result)),
            _ => None,
        })
        .collect();
    let [(got, result)] = &answered[..] else { panic!("one answer expected: {answered:?}") };
    assert_eq!(*got, tag, "the answer carries the tag it was asked with");
    result.clone()
}

#[test]
fn a_rest_call_carries_the_connections_credentials_and_answers_with_its_tag() {
    let root = TempRoot::new("rest-ok");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    let ok = rest(&bridge, 1, hermes_gateway::RestRequest::get("/api/t/200?profile=work")).expect("answered");
    assert_eq!(ok.0, json!({"ok": true, "n": 1}));
    let hits = gateway.hits("/api/t/200");
    assert_eq!(hits.len(), 1, "sent once");
    let seen = &hits[0];
    assert_eq!((seen.method.as_str(), seen.path.as_str()), ("get", "/api/t/200?profile=work"));
    assert_eq!(seen.header("x-hermes-session-token"), Some("tok-0123456789"), "{}", seen.head);
    assert_eq!(seen.header("x-edge-key"), Some("edge-1"), "the connection's extra headers go along");
    assert!(seen.header("x-hermes-gateway-ticket").is_none(), "tickets are for local gateways: {}", seen.head);
    assert!(seen.header("origin").is_none(), "{}", seen.head);

    // A write carries its JSON body, and is sent once.
    let body = json!({"key": "OPENAI_API_KEY"});
    let write =
        hermes_gateway::RestRequest::new(hermes_platform::HttpMethod::Post, "/api/t/200").with_body(body.clone());
    rest(&bridge, 2, write).expect("answered");
    let hits = gateway.hits("/api/t/200");
    assert_eq!(hits.len(), 2);
    assert_eq!(serde_json::from_slice::<Value>(&hits[1].body).expect("json"), body);
    drop(bridge);
}

#[test]
fn every_way_a_gateway_can_answer_comes_back_as_a_failure_the_page_can_act_on() {
    use hermes_model::RestFailureKind as Kind;
    let root = TempRoot::new("rest-failures");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    let mut generation = 0;
    let mut failure = |path: &str| {
        generation += 1;
        rest(&bridge, generation, hermes_gateway::RestRequest::get(path)).expect_err(path)
    };

    for (status, message) in [(401, "401: Unauthorized"), (403, "403: profile_scope_mismatch"), (404, "404: Not Found")]
    {
        let f = failure(&format!("/api/t/{status}"));
        assert_eq!((f.kind, f.status, f.message.as_str()), (Kind::Status, Some(status), message));
    }
    assert!(failure("/api/t/401").is_refused() && failure("/api/t/403").is_refused());
    assert!(failure("/api/t/404").is_unserved(), "a route this gateway lacks hides its feature");
    let server = failure("/api/t/500");
    assert_eq!((server.kind, server.status, server.message.as_str()), (Kind::Status, Some(500), "500: boom"));

    let html = failure("/api/t/html");
    assert_eq!((html.kind, html.is_unserved()), (Kind::NotServed, true), "the SPA's fallback page");
    let moved = failure("/api/t/moved");
    assert_eq!((moved.kind, moved.status), (Kind::Redirected, Some(302)), "never followed");

    // A status is never retried: the gateway saw each request once.
    for path in ["/api/t/401", "/api/t/403", "/api/t/404", "/api/t/500", "/api/t/html", "/api/t/moved"] {
        let expected = if matches!(path, "/api/t/401" | "/api/t/403" | "/api/t/404") { 2 } else { 1 };
        assert_eq!(gateway.hits(path).len(), expected, "{path} asked {expected} time(s)");
    }
    drop(bridge);
}

#[test]
fn a_call_with_no_answer_in_time_fails_once_and_is_never_sent_again() {
    let root = TempRoot::new("rest-timeout");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    let mut slow = hermes_gateway::RestRequest::new(hermes_platform::HttpMethod::Post, "/api/t/slow");
    slow.timeout_ms = Some(300);
    let started = std::time::Instant::now();
    let f = rest(&bridge, 1, slow).expect_err("no answer");
    assert_eq!(f.kind, hermes_model::RestFailureKind::TimedOut, "{f:?}");
    assert!(started.elapsed() < Duration::from_secs(4), "the deadline is the call's own");
    // It may have run: not sent a second time (not even a read is replayed after a timeout).
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(gateway.hits("/api/t/slow").len(), 1);
    drop(bridge);
}

#[test]
fn a_call_asked_under_another_epoch_or_with_no_connection_is_refused_unsent() {
    use hermes_model::RestFailureKind as Kind;
    let root = TempRoot::new("rest-epoch");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    // The user moved to another gateway (epoch 6) while a write meant for the old one was queued.
    let stale = rest_tag(4, 1, "t");
    bridge.send([Command::Rest {
        tag: stale.clone(),
        request: hermes_gateway::RestRequest::new(hermes_platform::HttpMethod::Post, "/api/t/200")
            .with_body(json!({"key": "meant for another gateway"})),
    }]);
    let seen = wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::RestAnswered { .. })));
    let answered = seen.iter().find_map(|e| match e {
        Event::RestAnswered { tag, result } => Some((tag.clone(), result.clone())),
        _ => None,
    });
    let (tag, result) = answered.expect("answered");
    assert_eq!(tag, stale);
    assert_eq!(result.expect_err("refused").kind, Kind::NotConnected);
    // A request on its way would have reached the server by now.
    std::thread::sleep(Duration::from_millis(300));
    assert!(gateway.hits("/api/t/200").is_empty(), "it never left this app");
    drop(bridge);

    // No connection at all: the model still hears back, so nothing waits.
    let root = TempRoot::new("rest-none");
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::ConnectionsLoaded { .. })));
    bridge.send([Command::Connect { epoch: 1, connection_id: Some("gone".into()), remember: false }]);
    wait_for(&bridge, |e| !statuses(e).is_empty());
    let tag = rest_tag(1, 1, "t");
    bridge.send([Command::Rest { tag: tag.clone(), request: hermes_gateway::RestRequest::get("/api/status") }]);
    let seen = wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::RestAnswered { .. })));
    assert!(
        seen.iter().any(|e| matches!(e, Event::RestAnswered { tag: t, result: Err(f) }
            if *t == tag && f.kind == Kind::NotConnected)),
        "{seen:?}"
    );
    drop(bridge);
}

#[test]
fn answers_find_their_own_tag_whatever_order_they_arrive_in() {
    let root = TempRoot::new("rest-order");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    // The first ask is the slow one: its answer comes last. Each must land in its own slot.
    let (slow, fast) = (rest_tag(5, 1, "slow"), rest_tag(5, 2, "fast"));
    bridge.send([
        Command::Rest { tag: slow.clone(), request: hermes_gateway::RestRequest::get("/api/t/late") },
        Command::Rest { tag: fast.clone(), request: hermes_gateway::RestRequest::get("/api/t/early") },
    ]);
    let seen = wait_for(&bridge, |e| e.iter().filter(|e| matches!(e, Event::RestAnswered { .. })).count() == 2);
    let answers: Vec<(String, Value)> = seen
        .iter()
        .filter_map(|e| match e {
            Event::RestAnswered { tag, result: Ok(body) } => Some((tag.slot.name().to_owned(), body.0.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        [("fast".to_owned(), json!({"which": "early"})), ("slow".to_owned(), json!({"which": "late"}))],
        "in the order they arrived, each with its own tag"
    );
    drop(bridge);
}

#[test]
fn a_request_that_cannot_be_sent_is_answered_at_once_to_its_own_tag() {
    let root = TempRoot::new("rest-invalid");
    let gateway = FakeGateway::start();
    let bridge = bridge_to(&root, &gateway.origin);
    // A path that leaves the gateway ("//host") is refused before anything is sent; the answer is
    // already there when the call is registered, and still reaches the model.
    let f = rest(&bridge, 1, hermes_gateway::RestRequest::get("//elsewhere.example/x")).expect_err("refused");
    assert_eq!(f.kind, hermes_model::RestFailureKind::InvalidRequest, "{f:?}");
    drop(bridge);
}

#[test]
fn a_connection_dialed_again_under_the_same_epoch_answers_what_it_still_owed() {
    use hermes_model::RestFailureKind as Kind;
    let root = TempRoot::new("rest-rebuild");
    let queue = Arc::new(Queue::new(|| {}));
    let mut worker = Worker::new(config(&root), queue, mpsc::unbounded_channel().0);
    let mut c = conn(7);
    let call = Tag::ListSessions { epoch: 7, generation: 1, page: hermes_model::ListPage::Live };
    c.tags.insert(CallId(1), call.clone());
    let slot = rest_tag(7, 3, "config");
    c.rest.insert(RestId(1), slot.clone());
    worker.conn = Some(c);

    // The model left it for another epoch: it hears nothing.
    let mut elsewhere = Worker::new(config(&root), Arc::new(Queue::new(|| {})), mpsc::unbounded_channel().0);
    let mut old = conn(7);
    let roster_tag = Tag::Roster { epoch: 7, connection: "lab".into(), serial: 9 };
    old.tags.insert(CallId(9), roster_tag.clone());
    elsewhere.conn = Some(old);
    let owed_elsewhere = elsewhere.disconnect(Some(8));
    assert!(
        owed_elsewhere.iter().any(|e| matches!(e, Event::Answered { tag, result: Err(_) } if *tag == roster_tag)),
        "a roster call is answered even when its old epoch makes the model ignore it: {owed_elsewhere:?}"
    );

    // The same epoch dialed again (the user's "try again"): nothing may wait for good.
    let owed = worker.disconnect(Some(7));
    assert!(worker.conn.is_none());
    assert!(
        owed.iter().any(|e| matches!(e, Event::Answered { tag, result: Err(f) }
            if *tag == call && f.text().name() == Some("call.rebuilt"))),
        "the call: {owed:?}"
    );
    assert!(
        owed.iter().any(|e| matches!(e, Event::RestAnswered { tag, result: Err(f) }
            if *tag == slot && f.kind == Kind::NotConnected)),
        "the slot: {owed:?}"
    );
}

fn not_connected_answer(events: &[Event], wanted: &Tag) -> bool {
    events.iter().any(|e| {
        matches!(e, Event::Answered { tag, result: Err(f) }
        if tag == wanted && f.text().name() == Some("call.not_connected"))
    })
}

#[test]
fn on_a_ready_socket_a_roster_call_of_another_connection_or_epoch_is_answered_unsent() {
    let root = TempRoot::new("roster-fence-ready");
    let queue = Arc::new(Queue::new(|| {}));
    let mut worker = Worker::new(config(&root), queue.clone(), mpsc::unbounded_channel().0);
    worker.wanted = Some(Wanted { epoch: 7, connection_id: Some("lab".into()), remember: false });
    worker.conn = Some(ready_conn(7));
    let wrong_connection = Tag::Roster { epoch: 7, connection: "other".into(), serial: 1 };
    let wrong_epoch = Tag::Roster { epoch: 6, connection: "lab".into(), serial: 2 };
    let current = Tag::Roster { epoch: 7, connection: "lab".into(), serial: 3 };
    let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    for tag in [wrong_connection.clone(), wrong_epoch.clone(), current.clone()] {
        rt.block_on(worker.command(Command::Call { tag, method: "profiles.list", params: json!({}) }));
    }
    let events = queue.drain();
    assert!(not_connected_answer(&events, &wrong_connection), "{events:?}");
    assert!(not_connected_answer(&events, &wrong_epoch), "{events:?}");
    let sent: Vec<&Tag> = worker.conn.as_ref().map(|c| c.tags.values().collect()).unwrap_or_default();
    assert_eq!(sent, [&current], "only the call of the current connection and epoch reached the gateway");
}

#[test]
fn with_no_connection_a_roster_call_is_answered_not_dropped() {
    let root = TempRoot::new("roster-unconnected");
    let queue = Arc::new(Queue::new(|| {}));
    let mut worker = Worker::new(config(&root), queue.clone(), mpsc::unbounded_channel().0);
    let tag = Tag::Roster { epoch: 0, connection: "local".into(), serial: 4 };
    let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    rt.block_on(worker.command(Command::Call { tag: tag.clone(), method: "profiles.list", params: json!({}) }));
    let events = queue.drain();
    assert!(not_connected_answer(&events, &tag), "{events:?}");
}

#[test]
fn switching_connections_answers_the_roster_calls_the_old_gateway_still_owed() {
    let root = TempRoot::new("roster-switch");
    let queue = Arc::new(Queue::new(|| {}));
    let mut worker = Worker::new(config(&root), queue.clone(), mpsc::unbounded_channel().0);
    worker.wanted = Some(Wanted { epoch: 7, connection_id: Some("lab".into()), remember: false });
    let mut old = ready_conn(7);
    let owed = Tag::Roster { epoch: 7, connection: "lab".into(), serial: 9 };
    old.tags.insert(CallId(9), owed.clone());
    worker.conn = Some(old);
    // The user picks another saved connection (one this store cannot dial: the switch still
    // leaves the old gateway first).
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    rt.block_on(worker.command(Command::Connect { epoch: 8, connection_id: Some("gone".into()), remember: false }));
    let events = queue.drain();
    assert!(
        events.iter().any(|e| matches!(e, Event::Answered { tag, result: Err(f) }
            if *tag == owed && f.text().name() == Some("call.rebuilt"))),
        "the owed roster call was answered through the command path: {events:?}"
    );
    assert!(events.iter().any(|e| matches!(e, Event::Gateway { epoch: 8, .. })), "{events:?}");
}

#[test]
fn a_save_pref_command_reaches_the_writer_and_answers_its_serial() {
    let root = TempRoot::new("save-pref");
    let queue = Arc::new(Queue::new(|| {}));
    let mut worker = Worker::new(config(&root), queue.clone(), mpsc::unbounded_channel().0);
    let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    rt.block_on(worker.command(Command::SavePref {
        key: "hermes.desktop.rune.test".into(),
        value: Some("v".into()),
        serial: 7,
    }));
    let mut seen = Vec::new();
    for _ in 0..200 {
        seen.extend(queue.drain());
        if seen.iter().any(|e| matches!(e, Event::Roster(RosterEvent::PrefSaved { serial: 7, .. }))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        seen.iter().any(|e| matches!(e, Event::Roster(RosterEvent::PrefSaved { key, serial: 7, result: Ok(()) })
            if key == "hermes.desktop.rune.test")),
        "{seen:?}"
    );
}

#[test]
fn preference_writes_reach_the_store_in_submission_order_and_answer_their_serials() {
    let root = TempRoot::new("pref-writer");
    let queue = Arc::new(Queue::new(|| {}));
    let writer = PrefWriter::start(Stores::at(&root.0), queue.clone());
    writer.send("hermes.desktop.rune.bot_sections.v1".into(), Some("first".into()), 1);
    writer.send("hermes.desktop.rune.bot_sections.v1".into(), Some("second".into()), 2);
    let mut seen = Vec::new();
    for _ in 0..200 {
        seen.extend(queue.drain());
        if seen.iter().filter(|e| matches!(e, Event::Roster(RosterEvent::PrefSaved { .. }))).count() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let serials: Vec<u64> = seen
        .iter()
        .filter_map(|e| match e {
            Event::Roster(RosterEvent::PrefSaved { serial, result: Ok(()), .. }) => Some(*serial),
            _ => None,
        })
        .collect();
    assert_eq!(serials, [1, 2], "{seen:?}");
    let prefs = Stores::at(&root.0).read_prefs().expect("prefs");
    assert_eq!(prefs.values["hermes.desktop.rune.bot_sections.v1"], json!("second"));
    drop(writer);
}

/// The page's model and the bridge, wired as the app does: what the bridge says goes through
/// `step`, and what `step` asks goes to the bridge.
struct Wired {
    bridge: Bridge,
    state: hermes_model::State,
}

impl Wired {
    fn to(bridge: Bridge) -> Wired {
        Wired { bridge, state: hermes_model::State::default() }
    }

    fn page(&mut self, event: hermes_model::PageEvent) {
        let commands = hermes_model::step(&mut self.state, Event::Page(event));
        self.bridge.send(commands);
    }

    /// Run until `done` holds of the state (what the bridge says is fed to the model meanwhile).
    fn until(&mut self, what: &str, mut done: impl FnMut(&hermes_model::State) -> bool) {
        for _ in 0..800 {
            for event in self.bridge.drain() {
                let commands = hermes_model::step(&mut self.state, event);
                self.bridge.send(commands);
            }
            if done(&self.state) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never: {what}; {:?}", self.state);
    }
}

fn recording_browser(opened: &Arc<Mutex<Vec<String>>>) -> crate::BrowserOpener {
    let opened = opened.clone();
    Arc::new(move |url: String| {
        opened.lock().unwrap_or_else(PoisonError::into_inner).push(url);
        Box::pin(async { Ok(()) })
    })
}

#[test]
fn a_provider_sign_in_runs_against_a_mock_oauth_server_and_ends_when_it_approves() {
    let root = TempRoot::new("oauth-mock");
    let gateway = FakeGateway::start();
    save_registry(
        &root,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": gateway.origin, "token": "tok-0123456789"}]),
    );
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut config = config(&root);
    config.browser = Some(recording_browser(&opened));
    let mut wired = Wired::to(Bridge::start(config, || {}).expect("started"));
    wired.until("the saved connections loaded", |s| s.connected);
    // The user's gateway is the saved one, and the Models page is open.
    let commands = hermes_model::step(&mut wired.state, Event::SelectConnection { connection_id: Some("lab".into()) });
    wired.bridge.send(commands);
    let route = hermes_model::Route::Settings(hermes_model::SettingsPage::Models);
    let commands = hermes_model::step(&mut wired.state, Event::Navigate { route });
    wired.bridge.send(commands);
    wired.until("the account providers were listed", |s| !hermes_model::models::accounts(s).is_empty());

    wired.page(hermes_model::PageEvent::StartProviderLogin { id: "mock".into() });
    wired.until("the sign-in waits on the provider", |s| {
        s.models_page
            .login
            .as_ref()
            .is_some_and(|l| matches!(l.stage, hermes_model::models::LoginStage::Waiting { .. }))
    });
    wired
        .until("the provider's page was opened", |_| !opened.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
    assert_eq!(*opened.lock().unwrap_or_else(PoisonError::into_inner), [format!("{}/device", gateway.origin)]);
    // The first poll is pending, the next (after the gap) approves it.
    wired.until("the provider approved", |s| s.models_page.login.is_none());
    assert_eq!(wired.state.models_page.outcomes.get("mock"), Some(&hermes_model::models::Outcome::SignedIn));
    let polls = gateway.hits("/api/providers/oauth/mock/poll/mock-sess");
    assert_eq!(polls.len(), 2, "pending once, then approved");
    assert!(polls[0].path.contains("wait=25"), "{}", polls[0].path);
    assert_eq!(polls[0].header("x-hermes-session-token"), Some("tok-0123456789"));
    assert!(gateway.hits("/api/providers/oauth/sessions/mock-sess").is_empty(), "nothing was cancelled");
    let printed = format!("{:?}", wired.state);
    assert!(!printed.contains("MOCK-CODE"), "the code reached a Debug");
}

#[test]
fn cancelling_a_sign_in_closes_its_session_on_the_server_and_stops_asking() {
    let root = TempRoot::new("oauth-cancel");
    let gateway = FakeGateway::start();
    save_registry(
        &root,
        json!([{"id": "lab", "kind": "remote", "label": "Lab", "url": gateway.origin, "token": "tok-0123456789"}]),
    );
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut config = config(&root);
    config.browser = Some(recording_browser(&opened));
    let mut wired = Wired::to(Bridge::start(config, || {}).expect("started"));
    wired.until("the saved connections loaded", |s| s.connected);
    let commands = hermes_model::step(&mut wired.state, Event::SelectConnection { connection_id: Some("lab".into()) });
    wired.bridge.send(commands);
    wired.page(hermes_model::PageEvent::StartProviderLogin { id: "mock".into() });
    wired.until("the sign-in waits on the provider", |s| {
        s.models_page
            .login
            .as_ref()
            .is_some_and(|l| matches!(l.stage, hermes_model::models::LoginStage::Waiting { .. }))
    });
    wired.page(hermes_model::PageEvent::CancelProviderLogin);
    wired.until("the server was told", |_| !gateway.hits("/api/providers/oauth/sessions/mock-sess").is_empty());
    assert_eq!(gateway.hits("/api/providers/oauth/sessions/mock-sess")[0].method, "delete");
    // Whatever poll was out answers now: nothing is signed in by it, and nothing polls again.
    std::thread::sleep(Duration::from_millis(1_500));
    wired.until("quiet", |_| true);
    assert!(wired.state.models_page.login.is_none() && wired.state.models_page.outcomes.is_empty());
    assert!(gateway.hits("/api/providers/oauth/mock/poll/mock-sess").len() <= 1, "no poll after the cancel");
}

#[test]
fn the_browser_is_asked_only_for_web_pages_and_a_timer_wakes_the_model_once() {
    let root = TempRoot::new("open-url");
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut config = config(&root);
    config.browser = Some(recording_browser(&opened));
    let bridge = Bridge::start(config, || {}).expect("started");
    wait_for(&bridge, |e| e.iter().any(|e| matches!(e, Event::ConnectionsLoaded { .. })));
    bridge.send([
        Command::OpenUrl { epoch: 0, serial: 1, url: "file:///etc/passwd".into() },
        Command::OpenUrl { epoch: 0, serial: 2, url: "HTTPS://provider.example/device".into() },
        Command::After { epoch: 0, id: 9, millis: 30 },
    ]);
    let seen = wait_for(&bridge, |e| {
        e.iter().filter(|e| matches!(e, Event::Page(hermes_model::PageEvent::UrlOpened { .. }))).count() == 2
            && e.iter().any(|e| matches!(e, Event::Page(hermes_model::PageEvent::Elapsed { id: 9, .. })))
    });
    assert_eq!(*opened.lock().unwrap_or_else(PoisonError::into_inner), ["HTTPS://provider.example/device"]);
    let results: Vec<(u64, bool)> = seen
        .iter()
        .filter_map(|e| match e {
            Event::Page(hermes_model::PageEvent::UrlOpened { serial, result, .. }) => Some((*serial, result.is_ok())),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    assert!(results.contains(&(1, false)) && results.contains(&(2, true)), "{results:?}");
}

#[test]
fn only_a_compression_waits_the_long_timeout_and_it_waits_as_long_as_electron_and_the_cli() {
    let compress = json!({"operation": "compress", "payload": {}});
    assert_eq!(call_timeout("session.mutate", &compress), Timeout::After(660_000));
    assert_eq!(call_timeout("session.mutate", &json!({"operation": "rename"})), Timeout::Default);
    assert_eq!(call_timeout("session.resume", &compress), Timeout::Default);
}

#[test]
fn shutdown_forwards_the_roster_answer_the_stopped_gateway_owed() {
    let root = TempRoot::new("roster-shutdown");
    let queue = Arc::new(Queue::new(|| {}));
    let (settled_tx, settled_rx) = mpsc::unbounded_channel();
    drop(settled_tx);
    let mut worker = Worker::new(config(&root), queue.clone(), mpsc::unbounded_channel().0);
    let mut old = conn(7);
    let roster_tag = Tag::Roster { epoch: 7, connection: "lab".into(), serial: 9 };
    old.tags.insert(CallId(9), roster_tag.clone());
    worker.conn = Some(old);
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    drop(commands_tx);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    rt.block_on(worker.run(commands_rx, settled_rx));
    let events = queue.drain();
    assert!(
        events.iter().any(|e| matches!(e, Event::Answered { tag, result: Err(_) } if *tag == roster_tag)),
        "shutdown forwarded the stopped gateway's roster answer: {events:?}"
    );
}
