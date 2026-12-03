//! The 33 shared control-socket vectors (`apps/shared/src/node/control-socket.vectors.json`) over
//! a real socket: `tests/control_server.py` starts the gateway's own `GatewayControlServer` for
//! each vector (from this repo, configured as `tests/gateway/test_control_socket_vectors.py`
//! does), and this client finds each socket by the rendezvous rules, sends the vector's line
//! (built by this client when the vector says it builds one), and must read back the vector's
//! reply and the vector's outcome. Twice: homes short enough for `<home>/gateway.sock`, and homes
//! too long for it (the private temp socket named by `gateway.sock.path`).
//!
//! Then the rendezvous refusals, which no server can produce.
#![cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]

mod common;

use hermes_gateway::control::{ControlRequest, Outcome, classify};
use hermes_native::control::{self, ControlError};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..").canonicalize().expect("repo root")
}

/// The Python harness, stopped (and its sockets removed) on drop.
struct Harness(Child);

impl Harness {
    /// The harness serving every vector under `base`, its fallback sockets under `tmp`.
    fn start(base: &Path, tmp: &Path) -> (Harness, Vec<Value>) {
        let repo = repo();
        let home = base.join("os-home");
        std::fs::create_dir_all(&home).expect("os home");
        let mut child = Command::new("python3")
            .arg("-B") // no bytecode in the repo tree
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/control_server.py"))
            .arg(repo.join("apps/shared/src/node/control-socket.vectors.json"))
            .arg(base)
            .current_dir(base)
            // Nothing of this user's Hermes: a temporary HOME and HERMES_HOME.
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("TMPDIR", tmp)
            .env("HERMES_HOME", home.join(".hermes"))
            .env("PYTHONPATH", &repo)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3 runs the harness");
        // The manifest, or nothing within a minute (a harness that hangs fails the test).
        let stdout = child.stdout.take().expect("stdout");
        let harness = Harness(child);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send(line);
        });
        let line = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or_default();
        let manifest: Value = serde_json::from_str(&line).unwrap_or_else(|_| {
            panic!(
                "the harness printed no manifest ({line:?}): it needs python3 with the gateway's \
                 dependencies (`ruamel.yaml`), e.g. under scripts/run-in-hermes-env"
            )
        });
        (harness, manifest.as_array().expect("vectors").clone())
    }

    fn stop(mut self) {
        drop(self.0.stdin.take());
        let status = self.0.wait().expect("harness exits");
        assert!(status.success(), "the harness stopped cleanly: {status}");
    }
}

impl Drop for Harness {
    /// A failing test still lets the harness stop its servers (closing stdin), and kills it only
    /// if it does not exit within a few seconds.
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

const WILDCARDS: [&str; 3] = ["$TICKET", "$INSTALL_SHA", "$VERBS"];

/// `_matches` of the Python vector test: exact, except the server-made wildcard values.
fn matches(expected: &Value, actual: &Value) -> bool {
    match expected {
        Value::String(w) if WILDCARDS.contains(&w.as_str()) => match w.as_str() {
            "$TICKET" => actual.as_str().is_some_and(|t| !t.is_empty() && t.chars().count() <= 256),
            "$INSTALL_SHA" => actual.is_null() || actual.as_str().is_some_and(|s| !s.is_empty()),
            _ => actual.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
        },
        Value::Object(e) => actual
            .as_object()
            .is_some_and(|a| e.len() == a.len() && e.iter().all(|(k, v)| a.get(k).is_some_and(|got| matches(v, got)))),
        Value::Array(e) => {
            actual.as_array().is_some_and(|a| a.len() == e.len() && e.iter().zip(a).all(|(e, a)| matches(e, a)))
        }
        _ => expected == actual,
    }
}

/// What this client builds for the vector's `builds_request`.
fn built(args: &Value) -> ControlRequest {
    let s = |k: &str| args[k].as_str().expect(k).to_owned();
    match args["verb"].as_str() {
        Some("resolve-profile") => ControlRequest::resolve_profile(&s("home")).expect("a plain home"),
        Some("session-ticket") => ControlRequest::SessionTicket {
            profile_id: s("profile_id"),
            instance_id: s("instance_id"),
            refuse_restart_wait: args.get("refuse_restart_wait").and_then(Value::as_bool) == Some(true),
        },
        other => panic!("no builder for {other:?}"),
    }
}

/// The public request the vector's line is (for classifying a reply this client never built).
fn read_back(request: &Value) -> Option<ControlRequest> {
    let params = request.get("params")?;
    let s = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_owned);
    match request.get("verb")?.as_str()? {
        "resolve-profile" => ControlRequest::resolve_profile(&s("home")?).ok(),
        "session-ticket" => Some(ControlRequest::SessionTicket {
            profile_id: s("profile_id")?,
            instance_id: s("instance_id")?,
            refuse_restart_wait: params.get("restart_wait").is_some(),
        }),
        _ => None,
    }
}

/// Every vector against its live server; how many sockets were found through a pointer.
async fn replay(manifest: &[Value]) -> usize {
    let mut pointers = 0;
    for v in manifest {
        let name = v["name"].as_str().expect("name");
        let home = PathBuf::from(v["home"].as_str().expect("home"));
        let socket = control::socket_for(&home).expect("the rendezvous checks pass").expect("a socket");
        if socket.file_name().is_some_and(|n| n == "control.sock") {
            pointers += 1;
        }
        let client = &v["client"];
        let request = match client.get("builds_request") {
            Some(args) => {
                let request = built(args);
                let id = v["request"]["id"].as_u64().expect("id");
                assert_eq!(request.to_value(id), v["request"], "{name}: this client's line");
                Some(request)
            }
            None => None,
        };
        let line = match &request {
            Some(r) => r.to_line(v["request"]["id"].as_u64().expect("id")),
            None => v["raw"].as_str().expect("raw").to_owned(),
        };
        let reply = control::exchange(&socket, &line).await.unwrap_or_else(|e| panic!("{name}: {e}")).0;
        assert!(reply.ends_with('\n') && reply.matches('\n').count() == 1, "{name}: one line");
        let original: Value = serde_json::from_str(&reply).expect("JSON");
        let mut reply = original.clone();
        let mut expected = v["reply"].clone();
        if let Some(prefix) = expected.as_object_mut().and_then(|e| e.remove("error_prefix")) {
            let error = reply.as_object_mut().and_then(|r| r.remove("error"));
            let error = error.as_ref().and_then(Value::as_str).unwrap_or_default();
            assert!(error.starts_with(prefix.as_str().expect("prefix")), "{name}: {error}");
        }
        assert!(matches(&expected, &reply), "{name}: {reply:#}");
        if let Some(outcome) = client.get("outcome").and_then(Value::as_str) {
            let request = request.or_else(|| read_back(&v["request"])).expect("a request to classify against");
            let id = v["request"]["id"].as_u64().expect("id");
            let got = classify(&request, id, &original);
            assert_eq!(got.label(), outcome, "{name}: {got:?}");
            // The driver's own sequence reaches the same verdict for a resolve this client builds.
            if let ControlRequest::ResolveProfile { home: asked } = &request
                && control::candidates(Path::new(asked)).contains(&home)
            {
                let (_, via) = control::resolve(Path::new(asked)).await.expect("resolved");
                assert_eq!(via.label(), outcome, "{name}: resolve()");
            }
        }
    }
    pointers
}

/// The tests that spawn the harness or bind a socket run one at a time: a child spawned while
/// another test's listener is being made can inherit it before its close-on-exec flag is set
/// (macOS sets it after `socket()`), and keep a "dead" socket listening.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

#[test]
fn all_33_vectors_pass_over_the_gateways_own_socket() {
    let _serial = serial();
    // Short homes: `<home>/gateway.sock` (/tmp is short on every Unix this runs on).
    let short = short_dir("hcv");
    let cleanup = Cleanup(short.clone());
    let (harness, manifest) = Harness::start(&short, &short);
    assert_eq!(manifest.len(), 33, "every vector");
    let pointers = runtime().block_on(replay(&manifest));
    harness.stop();
    assert_eq!(pointers, 0, "short homes hold their socket");
    assert!(no_sockets_left(&short), "the harness removed its sockets");
    drop(cleanup);

    // Homes past `sun_path`: the private temp-dir socket behind `gateway.sock.path`, in a
    // `TMPDIR` of this test's own (removed with everything in it, on failure too).
    let long = common::TempDir::new("hermes-control-vectors");
    let base = long.path().canonicalize().expect("temp").join("d".repeat(100));
    std::fs::create_dir_all(&base).expect("long base");
    let tmp = short_dir("hct");
    let _tmp = Cleanup(tmp.clone());
    let (harness, manifest) = Harness::start(&base, &tmp);
    let pointers = runtime().block_on(replay(&manifest));
    let sockets: Vec<PathBuf> =
        manifest.iter().filter_map(|v| control::socket_for(Path::new(v["home"].as_str()?)).ok().flatten()).collect();
    harness.stop();
    assert_eq!(pointers, 33, "every long home is reached through its pointer");
    for socket in &sockets {
        assert!(socket.starts_with(&tmp), "{} is under the harness's TMPDIR", socket.display());
        assert!(!socket.exists(), "the harness removed {}", socket.display());
    }
}

/// A fresh `/tmp/<prefix>-<pid>` (canonical, short enough for any socket under it).
fn short_dir(prefix: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").canonicalize().expect("/tmp").join(format!("{prefix}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("short dir");
    mode(&dir, 0o700);
    dir
}

/// A listener on `socket` (0600) answering one connection per entry of `replies` with that
/// reply; joins to the request lines it read.
fn serve(socket: &Path, replies: Vec<Value>) -> std::thread::JoinHandle<Vec<Value>> {
    let listener = std::os::unix::net::UnixListener::bind(socket).expect("bind");
    mode(socket, 0o600);
    std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut peer, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(peer.try_clone().expect("clone")).read_line(&mut line).expect("request");
            requests.push(serde_json::from_str(&line).expect("a JSON request"));
            writeln!(peer, "{reply}").expect("reply");
        }
        requests
    })
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn no_sockets_left(dir: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else { return true };
    entries.flatten().all(|e| {
        let Ok(kind) = e.file_type() else { return true };
        if kind.is_dir() {
            no_sockets_left(&e.path())
        } else {
            !kind.is_socket() && e.file_name() != "gateway.sock.path"
        }
    })
}

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn a_rendezvous_that_fails_a_check_is_refused_not_skipped() {
    let _serial = serial();
    // Short enough to bind a socket in (a macOS TMPDIR path may not be).
    let base = short_dir("hcf");
    let _cleanup = Cleanup(base.clone());
    let home = base.join("home");
    std::fs::create_dir(&home).expect("home");
    mode(&home, 0o700);
    // Nothing there: no gateway, the next candidate.
    assert_eq!(control::socket_for(&home), Ok(None));
    assert_eq!(control::socket_for(&home.join("absent")), Ok(None));

    let refused = |what: &str| match control::socket_for(&home) {
        Err(ControlError::Refused(_)) => {}
        other => panic!("{what}: {other:?}"),
    };
    // A home another user could write; one its group could, which only the CLI can judge.
    mode(&home, 0o702);
    refused("an other-writable home");
    mode(&home, 0o720);
    assert!(matches!(control::socket_for(&home), Err(ControlError::NeedsCli(_))), "a group-writable home");
    mode(&home, 0o700);

    // `gateway.sock` that is not a private socket of this user.
    let direct = home.join("gateway.sock");
    std::fs::write(&direct, "").expect("file");
    refused("a regular file as gateway.sock");
    std::fs::remove_file(&direct).expect("rm");
    let listener = std::os::unix::net::UnixListener::bind(&direct).expect("bind");
    mode(&direct, 0o644);
    refused("a socket others may connect to");
    mode(&direct, 0o600);
    assert_eq!(control::socket_for(&home), Ok(Some(direct.clone())));
    drop(listener);
    std::fs::remove_file(&direct).expect("rm");
    std::os::unix::fs::symlink(base.join("elsewhere.sock"), &direct).expect("link");
    refused("gateway.sock as a symlink");
    std::fs::remove_file(&direct).expect("rm");

    // A pointer that is a link, too open, or names another home's socket.
    let pointer = home.join("gateway.sock.path");
    std::os::unix::fs::symlink("/etc/hosts", &pointer).expect("link");
    refused("a pointer that is a symlink");
    std::fs::remove_file(&pointer).expect("rm");
    let target = base.clone().join("hermes-gw-0000000000000000/control.sock");
    std::fs::write(&pointer, format!("{}\n", target.display())).expect("pointer");
    mode(&pointer, 0o644);
    refused("a readable pointer");
    mode(&pointer, 0o600);
    refused("a pointer to another home's socket");
    std::fs::write(&pointer, "relative/hermes-gw-x/control.sock").expect("pointer");
    refused("a relative pointer");
    std::fs::write(&pointer, "/".repeat(5000)).expect("pointer");
    refused("an oversized pointer");
    std::fs::remove_file(&pointer).expect("rm");
    // A FIFO is refused at once, never waited on for a writer.
    assert!(Command::new("mkfifo").arg(&pointer).status().expect("mkfifo").success());
    refused("a FIFO as the pointer");
    std::fs::remove_file(&pointer).expect("rm");

    // The right name in a directory others can enter is still refused.
    use sha2::{Digest, Sha256};
    let hash: String =
        Sha256::digest(home.to_string_lossy().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let fallback = base.clone().join(format!("hermes-gw-{hash}"));
    std::fs::create_dir(&fallback).expect("fallback dir");
    mode(&fallback, 0o755);
    std::fs::write(&pointer, format!("{}\n", fallback.join("control.sock").display())).expect("pointer");
    mode(&pointer, 0o600);
    refused("a fallback directory others can enter");
    mode(&fallback, 0o700);
    assert_eq!(control::socket_for(&home), Ok(None), "a private directory without its socket: no gateway yet");
}

#[test]
fn a_home_keeps_the_spelling_the_gateway_reserved() {
    let dir = common::TempDir::new("hermes-control-spelling");
    let real = dir.path().canonicalize().expect("c").join("Real");
    std::fs::create_dir(&real).expect("dir");
    let link = dir.path().canonicalize().expect("c").join("link");
    std::os::unix::fs::symlink(&real, &link).expect("link");
    // Symlinks are followed; `.`/`..` and a missing tail are kept as Python's resolve keeps them.
    assert_eq!(control::reserved_home(&link).expect("r"), real);
    assert_eq!(control::reserved_home(&link.join("./a/../b")).expect("r"), real.join("b"));
    // On a case-insensitive volume (macOS's default), another spelling of the same directory
    // stays that spelling: the gateway reserved its home as given, realpath(3) would not.
    let other = dir.path().canonicalize().expect("c").join("real");
    if other.exists() {
        assert_eq!(control::reserved_home(&other).expect("r"), other);
        assert_eq!(control::candidates(&other)[0], other);
        assert_ne!(other.canonicalize().expect("c"), other, "realpath answers the stored case");
    }
}

#[test]
fn a_profile_its_own_socket_disowns_is_resolved_by_its_root() {
    let _serial = serial();
    let base = short_dir("hcp");
    let _cleanup = Cleanup(base.clone());
    let root = base.join("root");
    let work = root.join("profiles").join("work");
    std::fs::create_dir_all(&work).expect("profile");
    for d in [&root, &work] {
        mode(d, 0o700);
    }
    let mismatch = json!({"ok": true, "protocol": 1, "id": 1, "result": {"resolve_protocol": 1,
        "state": "unknown", "attachable": false, "reason_code": "profile_mismatch"}});
    let endpoint = json!({"ok": true, "protocol": 1, "id": 1, "result": {"resolve_protocol": 1, "state": "ready",
        "attachable": true, "control": "host", "endpoint": {"profile_id": work, "instance_id": "i"}}});
    let own = serve(&work.join("gateway.sock"), vec![mismatch]);
    let host = serve(&root.join("gateway.sock"), vec![endpoint]);
    let (socket, outcome) = runtime().block_on(control::resolve(&work)).expect("resolved");
    assert_eq!(socket, root.join("gateway.sock"), "the root's multiplexer answers, and mints the ticket");
    assert_eq!(outcome.label(), "endpoint");
    for asked in [own.join().expect("own"), host.join().expect("host")] {
        assert_eq!(asked[0]["params"]["home"], json!(work), "both asked for the profile's home");
    }
}

#[test]
fn an_owner_older_than_restart_wait_is_asked_again_without_it() {
    let _serial = serial();
    let home = short_dir("hcr");
    let _cleanup = Cleanup(home.clone());
    let socket = home.join("gateway.sock");
    let refused =
        json!({"ok": false, "protocol": 1, "id": 1, "error": "PermissionError: invalid bootstrap parameters"});
    let grant = json!({"ok": true, "protocol": 1, "id": 1, "result": {"ticket": "tk-0123", "expires_in_seconds": 30,
        "instance_id": "i", "profile_id": "/p", "runtime_protocol": 1}});
    let server = serve(&socket, vec![refused, grant]);
    let got = runtime().block_on(control::ticket(&socket, "/p", "i", true)).expect("an answer");
    let asked = server.join().expect("server");
    assert_eq!(got.label(), "grant");
    assert!(!format!("{got:?}").contains("tk-0123"), "the ticket never prints");
    assert_eq!(asked[0]["params"]["restart_wait"], "refuse");
    assert!(asked[1]["params"].get("restart_wait").is_none(), "{}", asked[1]);
}

#[test]
fn a_leftover_socket_means_no_gateway_and_a_foreign_reply_is_never_believed() {
    let _serial = serial();
    let home = short_dir("hcl");
    let _cleanup = Cleanup(home.clone());
    let socket = home.join("gateway.sock");
    // A crashed gateway's socket: bound once, nobody listening.
    drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
    mode(&socket, 0o600);
    let rt = runtime();
    assert_eq!(rt.block_on(control::resolve(&home)).map(|_| ()), Err(ControlError::NoGateway));

    // A listener that answers another request's id: the reply is read, never believed.
    std::fs::remove_file(&socket).expect("rm");
    let reply = json!({"ok": true, "protocol": 1, "id": 99, "result": {"ticket": "t", "instance_id": "i",
        "profile_id": "/p", "runtime_protocol": 1}});
    let server = serve(&socket, vec![reply]);
    let got = rt.block_on(control::ticket(&socket, "/p", "i", false)).expect("an answer");
    server.join().expect("server");
    assert!(matches!(got, Outcome::Invalid(_)), "{got:?}");
}
