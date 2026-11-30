//! `Effect::Discover` against a fake `hermes` CLI (a Python script), on Unix: the update gate,
//! the CLI's `update_paused` fence, and the stale-owner (`code_sha`) restart rule.
#![cfg(unix)]

mod common;

use hermes_native::{Driver, HermesCommand};
use hermes_platform::{DiscoverFailure, Effect, Input, OpId, TicketFailure, TicketPurpose, TicketRequest, TicketScope};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc;

/// State lives in `$FAKE_STATE` (plain files, so tests never write an executable):
/// `instance`, `sha` (the owner's code), `client` (this CLI's code), and the flags `paused`
/// (the CLI's update fence), `old_runtime` (rejects `--detach`), `pinned` (a restart does not
/// move the owner), `slow_restart` (the restart takes a while), `restart_wait` (while restarting,
/// the old owner hands out its endpoint in its after-turn wait), `slow_attach` (seconds `attach`
/// takes), `tickets_die` (`tickets --serve` exits after that many tickets). Every call is logged
/// to `log`.
const FAKE: &str = r#"
import json, os, sys, time
state = os.environ["FAKE_STATE"]
def read(name, default=None):
    try:
        with open(os.path.join(state, name)) as f:
            return f.read().strip()
    except FileNotFoundError:
        return default
def write(name, value):
    with open(os.path.join(state, name), "w") as f:
        f.write(value)
args = sys.argv[1:]
with open(os.path.join(state, "log"), "a") as f:
    f.write(" ".join(args) + "\n")
profile = None
if args[:1] == ["--profile"]:
    profile, args = args[1], args[2:]
home = os.environ.get("HERMES_HOME", "")
def endpoint():
    return {"api_origin": "http://127.0.0.1:1", "instance_id": read("instance", "i1"), "runtime_protocol": 1,
            "capabilities": ["session-authority-v1"], "code_sha": read("sha", "aaa"),
            "profile_id": os.path.join(home, "profiles", "work"), "control_home": read("control_home")}
if args == ["--version"]:
    print("Hermes Agent v0.0.0-fake")
    sys.exit(0)
if args[:2] == ["gateway", "attach"]:
    if read("slow_attach"):
        time.sleep(float(read("slow_attach")))
    if read("paused"):
        print(json.dumps({"state": "draining", "reason_code": "update_paused", "endpoint": None,
                          "message": "gateway draining: update_paused"}))
        sys.exit(6)
    if read("restarting") and read("restart_wait"):
        print(json.dumps({"state": "draining", "reason_code": "restart_wait", "endpoint": endpoint(),
                          "client_code_sha": read("client", "aaa"), "url": "ws://127.0.0.1:1/api/ws",
                          "ticket": "tk-wait", "protocols": ["hermes-gateway-v1", "hermes-gateway-ticket.tk-wait"]}))
        sys.exit(6)
    if read("restarting"):
        print(json.dumps({"state": "starting", "reason_code": "boot", "endpoint": None, "message": "starting"}))
        sys.exit(5)
    print(json.dumps({"state": "ready", "endpoint": endpoint(), "client_code_sha": read("client", "aaa"),
                      "url": "ws://127.0.0.1:1/api/ws", "ticket": "tk-attach",
                      "protocols": ["hermes-gateway-v1", "hermes-gateway-ticket.tk-attach"]}))
    sys.exit(0)
if args[:2] == ["gateway", "restart"]:
    if read("old_runtime") and "--detach" in args:
        sys.stderr.write("usage: hermes\nhermes: error: unrecognized arguments: --detach\n")
        sys.exit(2)
    if read("pinned"):
        sys.exit(0)
    if read("slow_restart"):
        write("restarting", "1")
        time.sleep(float(read("slow_restart")))
        os.remove(os.path.join(state, "restarting"))
    write("instance", read("instance", "i1") + "-new")
    write("sha", read("client", "aaa"))
    sys.exit(0)
if args[:3] == ["gateway", "tickets", "--serve"]:
    print(json.dumps({"type": "hello", "protocol": 1, "endpoint": endpoint()}), flush=True)
    for n, line in enumerate(sys.stdin, 1):
        req = json.loads(line)
        print(json.dumps({"id": req["id"], "ok": True, "ticket": "tk-%d" % n}), flush=True)
        if read("tickets_die") and n >= int(read("tickets_die")):
            sys.exit(1)
    sys.exit(0)
sys.stderr.write("fake hermes: unexpected %r\n" % args)
sys.exit(9)
"#;

/// The fake CLI, written once per test process (an executable written while another thread
/// forks makes Linux refuse the exec with "Text file busy").
fn fake_program() -> &'static PathBuf {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let dir = common::process_dir("hermes-native-discover");
        let script = dir.join("fake.py");
        std::fs::write(&script, FAKE).expect("write script");
        let wrapper = dir.join("hermes");
        std::fs::write(&wrapper, format!("#!/bin/sh\nexec python3 -I {} \"$@\"\n", script.display()))
            .expect("write wrapper");
        let mut perms = std::fs::metadata(&wrapper).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&wrapper, perms).expect("chmod");
        wrapper
    })
}

struct Fake {
    state: PathBuf,
    home: PathBuf,
    _dir: common::TempDir,
}

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = common::TempDir::new(&format!("hermes-native-discover-case-{name}"));
        let state = dir.path().join("state");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&state).expect("mkdir state");
        std::fs::create_dir_all(&home).expect("mkdir home");
        Fake { state, home, _dir: dir }
    }

    fn set(&self, name: &str, value: &str) -> &Fake {
        std::fs::write(self.state.join(name), value).expect("write state");
        self
    }

    fn command(&self) -> HermesCommand {
        let mut cmd = HermesCommand::new(fake_program().clone());
        cmd.home = Some(self.home.clone());
        cmd.clear_env = true;
        cmd.env = vec![
            (OsString::from("FAKE_STATE"), self.state.clone().into_os_string()),
            (OsString::from("PATH"), std::env::var_os("PATH").unwrap_or_default()),
        ];
        cmd
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.state.join("log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn calls(&self, prefix: &str) -> Vec<String> {
        self.log().into_iter().filter(|l| l.starts_with(prefix)).collect()
    }
}

async fn discover(driver: &mut Driver, rx: &mut mpsc::UnboundedReceiver<Input>, op: u64) -> Input {
    driver.execute(Effect::Discover { op: OpId(op), start: true });
    tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("discovery answered").expect("input")
}

fn instance(input: &Input) -> &str {
    match input {
        Input::Discovered { instance_id, .. } => instance_id,
        other => panic!("not discovered: {other:?}"),
    }
}

#[tokio::test]
async fn a_current_owner_is_attached_without_a_restart() {
    let fake = Fake::new("current");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1");
    assert!(fake.calls("--profile").is_empty(), "{:?}", fake.log());
}

#[tokio::test]
async fn a_stale_owner_is_restarted_once_with_detach_then_attached() {
    let fake = Fake::new("stale");
    fake.set("sha", "OLD").set("client", "new");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1-new");
    // `profile_id` is `<home>/profiles/work` and no control home: that profile owns it.
    assert_eq!(fake.calls("--profile"), ["--profile work gateway restart --detach"]);
    // The replacement runs the client's code: later discoveries just attach.
    assert_eq!(instance(&discover(&mut driver, &mut rx, 2).await), "i1-new");
    assert_eq!(fake.calls("--profile").len(), 1);
}

#[tokio::test]
async fn code_shas_compare_without_case() {
    let fake = Fake::new("case");
    fake.set("sha", "ABC123").set("client", "abc123");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1");
    assert!(fake.calls("--profile").is_empty());
}

#[tokio::test]
async fn a_served_profile_restarts_the_multiplexer_root() {
    let fake = Fake::new("served");
    fake.set("sha", "old").set("client", "new").set("control_home", "/srv/hermes");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    discover(&mut driver, &mut rx, 1).await;
    assert_eq!(fake.calls("--profile"), ["--profile default gateway restart --detach"]);
}

#[tokio::test]
async fn an_owner_a_restart_cannot_move_is_attached_as_is_afterwards() {
    let fake = Fake::new("pinned");
    fake.set("sha", "old").set("client", "new").set("pinned", "1");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    // The restart ran and moved nothing: once it exited, whatever answers is final.
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1");
    assert_eq!(instance(&discover(&mut driver, &mut rx, 2).await), "i1");
    assert_eq!(fake.calls("--profile").len(), 1, "one restart per (owner, gateway code, client code)");
}

#[tokio::test]
async fn an_older_runtime_without_detach_gets_the_plain_restart() {
    let fake = Fake::new("old-runtime");
    fake.set("sha", "old").set("client", "new").set("old_runtime", "1");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1-new");
    assert_eq!(fake.calls("--profile"), ["--profile work gateway restart --detach", "--profile work gateway restart"]);
}

#[tokio::test]
async fn discovery_waits_out_a_restart_that_takes_a_while() {
    let fake = Fake::new("slow");
    fake.set("sha", "old").set("client", "new").set("slow_restart", "1.5");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1-new");
    assert!(fake.calls("gateway attach").len() >= 2, "re-attached while restarting: {:?}", fake.log());
}

#[tokio::test]
async fn a_restarts_after_turn_wait_is_attached_while_it_drains() {
    // The old owner may hold a turn parked on an approval only this client can answer (#139041).
    let fake = Fake::new("restart-wait");
    fake.set("sha", "old").set("client", "new").set("slow_restart", "3").set("restart_wait", "1");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    let started = std::time::Instant::now();
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1", "the draining owner, not its replacement");
    assert!(started.elapsed() < Duration::from_secs(3), "did not wait for the restart to finish");
}

#[tokio::test]
async fn concurrent_discoveries_share_one_restart() {
    let fake = Fake::new("concurrent");
    fake.set("sha", "old").set("client", "new").set("slow_restart", "1.5");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    driver.execute(Effect::Discover { op: OpId(1), start: true });
    driver.execute(Effect::Discover { op: OpId(2), start: true });
    for _ in 0..2 {
        let input = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("answer").expect("input");
        assert!(matches!(input, Input::Discovered { .. }), "{input:?}");
    }
    assert_eq!(fake.calls("--profile").len(), 1, "{:?}", fake.log());
}

fn is_update_wait(input: &Input) -> bool {
    matches!(input, Input::DiscoverFailed { failure: DiscoverFailure::UpdateInProgress, .. })
}

#[tokio::test]
async fn the_clis_update_fence_is_an_update_wait_and_is_not_re_asked_every_second() {
    let fake = Fake::new("fence");
    fake.set("paused", "1");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    match discover(&mut driver, &mut rx, 1).await {
        Input::DiscoverFailed { failure: DiscoverFailure::UpdateInProgress, reason, .. } => {
            assert!(reason.contains("update"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    // The next looks (the core polls every second) believe that answer for a while.
    assert!(is_update_wait(&discover(&mut driver, &mut rx, 2).await));
    assert!(is_update_wait(&discover(&mut driver, &mut rx, 3).await));
    assert_eq!(fake.calls("gateway attach").len(), 1, "{:?}", fake.log());
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs_f64()
}

#[tokio::test]
async fn a_v2_marker_holds_while_its_owner_is_that_same_process() {
    let fake = Fake::new("v2");
    let born = unix_now();
    let mut updater = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
    let pid = updater.id();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    let marker = fake.home.join(".hermes-update-in-progress");
    // Started long ago (past the v1 ceiling): a v2 owner is live for as long as it runs.
    let old = born as u64 - 2_000;
    std::fs::write(&marker, format!("{pid}\n{old}\nct:{born:.3}\n")).expect("marker");
    let live = discover(&mut driver, &mut rx, 1).await;
    // The same pid with another creation time is a reused pid: not the updater.
    std::fs::write(&marker, format!("{pid}\n{old}\nct:{:.3}\n", born - 100.0)).expect("marker");
    let reused = discover(&mut driver, &mut rx, 2).await;
    updater.kill().expect("kill");
    updater.wait().expect("reap");
    assert!(is_update_wait(&live), "{live:?}");
    assert_eq!(instance(&reused), "i1");
}

#[tokio::test]
async fn an_empty_marker_being_written_holds_until_its_grace_ends() {
    let fake = Fake::new("claiming");
    std::fs::write(fake.home.join(".hermes-update-in-progress"), "").expect("marker");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    assert!(is_update_wait(&discover(&mut driver, &mut rx, 1).await));
    assert!(fake.log().is_empty());

    // Still empty after its grace (an updater that died before writing its owner): not an update.
    let marker = fake.home.join(".hermes-update-in-progress");
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&marker).expect("marker").set_modified(past).expect("mtime");
    let after = discover(&mut driver, &mut rx, 2).await;
    assert_eq!(instance(&after), "i1", "discovery goes ahead once the grace ended: {after:?}");
}

/// A canonical install under `fake.home` whose staged launcher is the fake CLI.
fn install(fake: &Fake) -> hermes_native::LocalFacts {
    let root = fake.home.join("hermes-agent");
    std::fs::create_dir_all(root.join("hermes_cli")).expect("mkdir");
    std::fs::write(root.join("hermes_cli/main.py"), "").expect("main.py");
    std::fs::create_dir_all(root.join(".hermes/bin")).expect("mkdir");
    std::os::unix::fs::symlink(fake_program(), root.join(".hermes/bin/hermes")).expect("symlink");
    facts(fake)
}

fn facts(fake: &Fake) -> hermes_native::LocalFacts {
    hermes_native::LocalFacts {
        vars: vec![],
        user_home: fake.state.join("no-user-home"),
        hermes_home: fake.home.clone(),
        windows: false,
        wsl: false,
        own_exe: None,
    }
}

#[tokio::test]
async fn a_resolved_hermes_is_remembered_across_discoveries() {
    let fake = Fake::new("memo");
    let facts = install(&fake);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_local(fake.command(), facts);
    assert_eq!(instance(&discover(&mut driver, &mut rx, 1).await), "i1");
    assert_eq!(instance(&discover(&mut driver, &mut rx, 2).await), "i1");
    assert_eq!(fake.calls("--version").len(), 1, "{:?}", fake.log());
}

#[tokio::test]
async fn no_install_is_permanent_unless_an_update_marker_is_present() {
    let fake = Fake::new("no-install");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_local(fake.command(), facts(&fake));
    let answer = discover(&mut driver, &mut rx, 1).await;
    assert!(matches!(answer, Input::DiscoverFailed { failure: DiscoverFailure::Permanent, .. }), "{answer:?}");
    // A dead marker (its updater is gone) does not hold, but the checkout may still be mid-rewrite.
    std::fs::write(fake.home.join(".hermes-update-in-progress"), "1\n1\nct:1.000\n").expect("marker");
    let answer = discover(&mut driver, &mut rx, 2).await;
    assert!(matches!(answer, Input::DiscoverFailed { failure: DiscoverFailure::Retryable, .. }), "{answer:?}");
}

fn write_marker(home: &Path, pid: u32) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs();
    // A v1 marker (no creation time): live while its pid runs, within the 20-minute ceiling.
    std::fs::write(home.join(".hermes-update-in-progress"), format!("{pid}\n{now}\n")).expect("marker");
}

#[tokio::test]
async fn a_live_update_marker_keeps_the_cli_from_running_at_all() {
    let fake = Fake::new("marker");
    let mut updater = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
    write_marker(&fake.home, updater.id());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    match discover(&mut driver, &mut rx, 1).await {
        Input::DiscoverFailed { failure: DiscoverFailure::UpdateInProgress, reason, .. } => {
            assert!(reason.contains(&updater.id().to_string()), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert!(fake.log().is_empty(), "the CLI ran during the update: {:?}", fake.log());

    // The updater exits; its marker stays behind (this client never deletes it) and no longer holds.
    updater.kill().expect("kill");
    updater.wait().expect("reap");
    assert_eq!(instance(&discover(&mut driver, &mut rx, 2).await), "i1");
    assert!(fake.home.join(".hermes-update-in-progress").exists());
}

#[tokio::test]
async fn a_profile_home_is_gated_by_its_roots_marker() {
    let fake = Fake::new("profile");
    let mut updater = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
    write_marker(&fake.home, updater.id());
    let mut cmd = fake.command();
    let profile = fake.home.join("profiles").join("work");
    std::fs::create_dir_all(&profile).expect("mkdir profile");
    cmd.home = Some(profile);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(cmd);
    let answer = discover(&mut driver, &mut rx, 1).await;
    updater.kill().expect("kill");
    updater.wait().expect("reap");
    assert!(matches!(answer, Input::DiscoverFailed { failure: DiscoverFailure::UpdateInProgress, .. }), "{answer:?}");
}

async fn mint(driver: &mut Driver, rx: &mut mpsc::UnboundedReceiver<Input>, op: u64) -> Input {
    let ticket = TicketRequest { purpose: TicketPurpose::NativeHttp, scope: TicketScope::Launch };
    driver.execute(Effect::MintTicket { op: OpId(op), ticket });
    tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("mint answered").expect("input")
}

#[tokio::test]
async fn every_discovery_that_says_discovered_leaves_a_working_ticket_channel() {
    let fake = Fake::new("overlap");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_discovery(fake.command());
    instance(&discover(&mut driver, &mut rx, 1).await);
    // The channel breaks: the next mint poisons it.
    fake.set("tickets_die", "1");
    assert!(matches!(mint(&mut driver, &mut rx, 10).await, Input::TicketMinted { .. }));
    let broken = mint(&mut driver, &mut rx, 11).await;
    assert!(matches!(broken, Input::TicketFailed { failure: TicketFailure::Unavailable, .. }), "{broken:?}");
    std::fs::remove_file(fake.state.join("tickets_die")).expect("clear flag");

    // Two discoveries overlap; the older one (op 2) answers first.
    fake.set("slow_attach", "1.5");
    driver.execute(Effect::Discover { op: OpId(3), start: false });
    tokio::time::sleep(Duration::from_millis(500)).await;
    std::fs::remove_file(fake.state.join("slow_attach")).expect("clear flag");
    driver.execute(Effect::Discover { op: OpId(2), start: false });
    let first = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("answer").expect("input");
    assert!(matches!(first, Input::Discovered { op: OpId(2), .. }), "{first:?}");
    let minted = mint(&mut driver, &mut rx, 12).await;
    assert!(matches!(minted, Input::TicketMinted { .. }), "the older discovery's channel serves: {minted:?}");
    let second = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("answer").expect("input");
    assert!(matches!(second, Input::Discovered { op: OpId(3), .. }), "{second:?}");
    assert!(matches!(mint(&mut driver, &mut rx, 13).await, Input::TicketMinted { .. }));
}
