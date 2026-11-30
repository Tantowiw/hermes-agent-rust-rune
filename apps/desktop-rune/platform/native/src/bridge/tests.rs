//! The bridge's contract: events in order, one UI wake per batch, answers matched to their tags,
//! every event stamped with its connection's epoch, and the saved connections as the picker
//! shows them.

use super::*;
use hermes_model::Tag;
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
    }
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
    let last_used = registry::normalize(Some(&json!({"primary": "vps", "lastUsed": "lab", "launchMode": "last-used",
        "connections": [{"id": "vps", "kind": "ssh", "label": "VPS", "host": "h"},
                        {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://l.example", "token": "t"}]})));
    assert_eq!(connections_of(&last_used).1.as_deref(), Some("lab"));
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
fn a_connection_added_in_electron_reaches_the_picker() {
    let root = TempRoot::new("refresh");
    let bridge = Bridge::start(config(&root), || {}).expect("started");
    let first = wait_for(&bridge, |e| !e.is_empty());
    let Event::ConnectionsLoaded { connections, .. } = &first[0] else { panic!("{first:?}") };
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
    let loaded = wait_for(&bridge, |e| !e.is_empty());
    assert!(matches!(&loaded[0], Event::ConnectionsLoaded { last_used: Some(id), .. } if id == "local"), "{loaded:?}");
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
    assert!(why.contains("catatan.txt is over"), "{why}");

    let missing = read_capped(dir.join("nope.txt").to_str().expect("path"), 1024).expect_err("missing");
    assert!(missing.contains("nope.txt could not be read"), "{missing}");
    let not_a_file = read_capped(dir.to_str().expect("path"), 1024).expect_err("a directory");
    assert!(not_a_file.contains("is not a file"), "{not_a_file}");
    let _ = std::fs::remove_dir_all(dir);
}
