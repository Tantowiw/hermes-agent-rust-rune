//! `Effect::Discover` on an SSH host (`gateway-ssh-clients.md`), against a fake `ssh` that runs
//! the remote script here and forwards ports with a small proxy, and a fake `hermes` with
//! `tickets --probe`, `gateway attach` and `tickets --serve`. Unix only (the fakes are scripts).
#![cfg(unix)]

mod common;

use hermes_native::ssh::{SshEntry, SshLink};
use hermes_native::{Driver, HermesCommand};
use hermes_platform::{DiscoverFailure, Effect, Input, OpId, TicketFailure, TicketPurpose, TicketRequest, TicketScope};
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The fake `ssh`. Its state directory is the parent of the control socket's directory (each
/// test has its own), so nothing needs the environment. Flags in the state: `down` (the host is
/// unreachable), `denied` (the key is refused).
const FAKE_SSH: &str = r#"#!/bin/sh
prev=""; op=""; spec=""; master=""; ctl=""
for a; do
  case "$prev" in
    -O) op="$a" ;;
    -L) spec="$a" ;;
    -o) case "$a" in ControlPath=*) ctl="${a#ControlPath=}" ;; esac ;;
  esac
  [ "$a" = "-M" ] && master=1
  prev="$a"; last="$a"
done
d="$(dirname "$(dirname "$ctl")")"
echo "$*" >> "$d/ssh.log"
if [ -e "$d/denied" ]; then echo "ubuntu@h: Permission denied (publickey)." >&2; exit 255; fi
if [ -e "$d/down" ]; then echo "ssh: connect to host h port 22: Connection refused" >&2; exit 255; fi
if [ -n "$master" ]; then touch "$d/master"; echo M >> "$d/masters"; exit 0; fi
case "$op" in
  check) [ -e "$d/master" ] && exit 0; echo "Control socket connect: No such file or directory" >&2; exit 255 ;;
  exit) rm -f "$d/master"; for f in "$d"/fwd-*; do [ -e "$f" ] && kill "$(cat "$f")" 2>/dev/null; done; exit 0 ;;
  forward)
    l=$(echo "$spec" | cut -d: -f2); r=$(echo "$spec" | cut -d: -f4)
    python3 -I "$FAKE_PROXY" "$l" "$r" </dev/null >/dev/null 2>&1 &
    echo $! > "$d/fwd-$l"
    i=0; while [ $i -lt 50 ] && ! python3 -I -c "import socket;socket.create_connection(('127.0.0.1',$l),0.2)" 2>/dev/null; do sleep 0.05; i=$((i+1)); done
    exit 0 ;;
  cancel) l=$(echo "$spec" | cut -d: -f2); kill "$(cat "$d/fwd-$l")" 2>/dev/null; exit 0 ;;
esac
[ -e "$d/master" ] || { echo "mux_client_request_session: no master" >&2; exit 255; }
case "$last" in *attach*) if [ -e "$d/rekeyed" ]; then echo "Host key verification failed." >&2; exit 255; fi ;; esac
exec sh -c "$last"
"#;

/// A TCP forwarder: `proxy.py <listen port> <target port>`, both on 127.0.0.1.
const PROXY: &str = r#"
import socket, sys, threading
def pipe(a, b):
    try:
        while True:
            data = a.recv(65536)
            if not data:
                break
            b.sendall(data)
    except OSError:
        pass
    finally:
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", int(sys.argv[1])))
server.listen(16)
while True:
    client, _ = server.accept()
    upstream = socket.create_connection(("127.0.0.1", int(sys.argv[2])))
    threading.Thread(target=pipe, args=(client, upstream), daemon=True).start()
    threading.Thread(target=pipe, args=(upstream, client), daemon=True).start()
"#;

/// The fake `hermes` on the "host". State in `$FAKE_STATE`: `port` (the gateway's), `purposes`
/// (comma-separated, for the probe), `service` (a Windows service session), `old` (no `tickets`
/// command). Every call and every ticket request is logged.
const FAKE_HERMES: &str = r#"
import json, os, sys
state = os.environ["FAKE_STATE"]
def read(name, default=None):
    try:
        with open(os.path.join(state, name)) as f:
            return f.read().strip()
    except FileNotFoundError:
        return default
def log(line):
    with open(os.path.join(state, "log"), "a") as f:
        f.write(line + "\n")
args = sys.argv[1:]
log(" ".join(args) + " HOME=" + os.environ.get("HERMES_HOME", "-"))
if args[:1] == ["--profile"]:
    args = args[2:]
port = read("port", "1")
endpoint = {"api_origin": "http://127.0.0.1:" + port, "instance_id": read("instance", "i1"), "runtime_protocol": 1,
            "capabilities": ["session-authority-v1"], "code_sha": read("sha", "aaa")}
if args[:2] == ["gateway", "restart"]:
    with open(os.path.join(state, "sha"), "w") as f:
        f.write("aaa")
    with open(os.path.join(state, "instance"), "w") as f:
        f.write("i2")
    sys.exit(0)
if args[:3] == ["gateway", "tickets", "--probe"]:
    if read("old"):
        sys.stderr.write("hermes: error: invalid choice: 'tickets'\n")
        sys.exit(2)
    purposes = read("purposes", "native-http,native-profile-create,native-profile-registry,interactive").split(",")
    print(json.dumps({"protocol": 1, "purposes": purposes, "windows_service_session": bool(read("service"))}))
    sys.exit(0)
if args[:2] == ["gateway", "attach"]:
    print(json.dumps({"state": "ready", "endpoint": endpoint, "client_code_sha": "aaa",
                      "url": "ws://127.0.0.1:" + port + "/api/ws", "ticket": "tk-attach",
                      "protocols": ["hermes-gateway-v1", "hermes-gateway-ticket.tk-attach"]}))
    sys.exit(0)
if args[:3] == ["gateway", "tickets", "--serve"]:
    print(json.dumps({"type": "hello", "protocol": 1, "endpoint": endpoint}), flush=True)
    for n, line in enumerate(sys.stdin, 1):
        log("request " + line.strip())
        req = json.loads(line)
        print(json.dumps({"id": req["id"], "ok": True, "ticket": "tk-%d" % n}), flush=True)
    sys.exit(0)
sys.stderr.write("fake hermes: unexpected %r\n" % args)
sys.exit(9)
"#;

struct Programs {
    ssh: PathBuf,
    hermes: PathBuf,
    proxy: PathBuf,
}

/// The fakes, written once per test process (an executable written while another thread forks
/// makes Linux refuse the exec with "Text file busy").
fn programs() -> &'static Programs {
    static PROGRAMS: OnceLock<Programs> = OnceLock::new();
    PROGRAMS.get_or_init(|| {
        let dir = common::process_dir("hermes-native-ssh");
        let executable = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).expect("write");
            let mut perms = std::fs::metadata(&path).expect("meta").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
            std::fs::set_permissions(&path, perms).expect("chmod");
            path
        };
        let proxy = dir.join("proxy.py");
        std::fs::write(&proxy, PROXY).expect("write proxy");
        std::fs::write(dir.join("fake.py"), FAKE_HERMES).expect("write fake");
        let hermes =
            executable("hermes", &format!("#!/bin/sh\nexec python3 -I {} \"$@\"\n", dir.join("fake.py").display()));
        // The proxy's path is baked in: the fake ssh reads nothing from the environment.
        let ssh = executable("ssh", &FAKE_SSH.replace("$FAKE_PROXY", &proxy.display().to_string()));
        Programs { ssh, hermes, proxy }
    })
}

/// One test's "host": its state, the control directory, and a gateway listening on `port`.
struct Host {
    dir: common::TempDir,
    gateway_port: u16,
}

impl Host {
    async fn new(name: &str) -> Host {
        let dir = common::TempDir::new(&format!("hermes-native-ssh-{name}"));
        std::fs::create_dir_all(dir.path().join("state")).expect("state");
        // The "gateway": answers every connection with a line.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let gateway_port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let _ = tcp.write_all(b"gateway\n").await;
            }
        });
        let host = Host { dir, gateway_port };
        host.set("port", &gateway_port.to_string());
        host
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.path().join("state").join(name), value).expect("state");
    }

    fn flag(&self, name: &str, on: bool) {
        let path = self.path().join(name);
        if on {
            std::fs::write(path, "").expect("flag");
        } else {
            let _ = std::fs::remove_file(path);
        }
    }

    fn ssh_log(&self) -> String {
        std::fs::read_to_string(self.path().join("ssh.log")).unwrap_or_default()
    }

    fn hermes_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path().join("state/log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn masters(&self) -> usize {
        std::fs::read_to_string(self.path().join("masters")).unwrap_or_default().lines().count()
    }

    fn entry(&self, extra: serde_json::Value) -> SshEntry {
        let mut entry = json!({"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example", "user": "ubuntu",
            "remoteHermesPath": programs().hermes.display().to_string()});
        entry.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        SshEntry::from_entry(&entry).expect("entry")
    }

    fn driver(&self, entry: &SshEntry) -> (Driver, mpsc::UnboundedReceiver<Input>) {
        let link = SshLink::new(entry.target.clone(), &self.path().join("ctl")).with_program(&programs().ssh);
        let mut template = HermesCommand::new("");
        template.home = Some(self.path().join("remote-home"));
        template.clear_env = true;
        template.env = vec![
            (OsString::from("FAKE_STATE"), self.path().join("state").into_os_string()),
            (OsString::from("PATH"), std::env::var_os("PATH").unwrap_or_default()),
        ];
        let (tx, rx) = mpsc::unbounded_channel();
        (Driver::new(tx).with_ssh(entry, link, template), rx)
    }
}

impl Drop for Host {
    /// The forwards the fake `ssh` started (a driver's own `-O exit` may land after the directory
    /// is gone).
    fn drop(&mut self) {
        if let Ok(entries) = std::fs::read_dir(self.path()) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("fwd-")
                    && let Ok(pid) = std::fs::read_to_string(entry.path())
                {
                    let _ = std::process::Command::new("kill").arg(pid.trim()).status();
                }
            }
        }
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Input>) -> Input {
    tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("an input in time").expect("input")
}

async fn discover(driver: &mut Driver, rx: &mut mpsc::UnboundedReceiver<Input>, op: u64, start: bool) -> Input {
    driver.execute(Effect::Discover { op: OpId(op), start });
    next(rx).await
}

async fn mint(driver: &mut Driver, rx: &mut mpsc::UnboundedReceiver<Input>, op: u64, ticket: TicketRequest) -> Input {
    driver.execute(Effect::MintTicket { op: OpId(op), ticket });
    next(rx).await
}

fn host_scope() -> TicketRequest {
    TicketRequest { purpose: TicketPurpose::Interactive, scope: TicketScope::Host }
}

/// Read the greeting through a forwarded port.
async fn through(port: u16) -> String {
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect through the forward");
    let mut buf = vec![0u8; 8];
    let n = tokio::time::timeout(Duration::from_secs(5), tcp.read(&mut buf)).await.expect("in time").expect("read");
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

fn local_port(input: &Input) -> u16 {
    match input {
        Input::Discovered { url, api_origin, .. } => {
            let port: u16 = api_origin.rsplit(':').next().and_then(|p| p.parse().ok()).expect("port");
            assert_eq!(url, &format!("ws://127.0.0.1:{port}/api/ws"));
            port
        }
        other => panic!("not discovered: {other:?}"),
    }
}

#[tokio::test]
async fn discovery_runs_the_contract_over_one_ssh_channel_and_forwards_the_gateway_port() {
    let host = Host::new("contract").await;
    let entry = host.entry(json!({"remoteProfile": "work", "port": 2222}));
    let (mut driver, mut rx) = host.driver(&entry);
    let found = discover(&mut driver, &mut rx, 1, true).await;
    let port = local_port(&found);
    assert_ne!(port, host.gateway_port, "the URL names the local end of the forward");
    assert_eq!(through(port).await, "gateway\n");

    let log = host.hermes_log();
    let calls: Vec<&str> = log.iter().map(|l| l.split(" HOME=").next().unwrap_or_default()).collect();
    assert_eq!(
        calls,
        [
            "--profile work gateway tickets --probe --json",
            "--profile work gateway attach --json --start",
            "--profile work gateway tickets --serve --json"
        ]
    );
    assert!(log[0].ends_with(&format!("HOME={}", host.path().join("remote-home").display())), "{}", log[0]);
    let ssh = host.ssh_log();
    assert!(ssh.contains("BatchMode=yes") && ssh.contains("-p 2222") && ssh.contains("-- ubuntu@vps.example"), "{ssh}");
    assert!(ssh.contains(&format!("-L 127.0.0.1:{port}:127.0.0.1:{}", host.gateway_port)), "{ssh}");
    assert_eq!(host.masters(), 1, "one master for every exec and forward");

    // The host-scope socket ticket comes from the same channel.
    match mint(&mut driver, &mut rx, 2, host_scope()).await {
        Input::TicketMinted { ticket, .. } => assert_eq!(ticket.0, "tk-1"),
        other => panic!("{other:?}"),
    }
    // A second discovery reuses the channel, the probe and the forward.
    let again = discover(&mut driver, &mut rx, 3, true).await;
    assert_eq!(local_port(&again), port);
    assert_eq!(host.hermes_log().iter().filter(|l| l.contains("--probe")).count(), 1);
    assert_eq!(host.masters(), 1);
}

#[tokio::test]
async fn a_host_without_interactive_tickets_dials_with_the_attach_ticket_and_sends_no_profile() {
    let host = Host::new("old-purposes").await;
    host.set("purposes", "native-http");
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    assert!(matches!(discover(&mut driver, &mut rx, 1, true).await, Input::Discovered { .. }));
    match mint(&mut driver, &mut rx, 2, host_scope()).await {
        Input::TicketMinted { ticket, .. } => assert_eq!(ticket.0, "tk-attach"),
        other => panic!("{other:?}"),
    }
    // Single use: the next socket needs a new discovery, which brings attach's next ticket even
    // though the ticket channel itself is kept.
    assert!(matches!(
        mint(&mut driver, &mut rx, 3, host_scope()).await,
        Input::TicketFailed { failure: TicketFailure::Unavailable, .. }
    ));
    assert!(matches!(discover(&mut driver, &mut rx, 5, true).await, Input::Discovered { .. }));
    match mint(&mut driver, &mut rx, 6, host_scope()).await {
        Input::TicketMinted { ticket, .. } => assert_eq!(ticket.0, "tk-attach"),
        other => panic!("a reconnect on this host must get a socket ticket: {other:?}"),
    }
    let rest = TicketRequest { purpose: TicketPurpose::NativeHttp, scope: TicketScope::Profile("work".into()) };
    assert!(matches!(mint(&mut driver, &mut rx, 4, rest).await, Input::TicketMinted { .. }));
    let requests: Vec<String> = host.hermes_log().into_iter().filter(|l| l.starts_with("request")).collect();
    assert!(requests.iter().all(|r| !r.contains("profile")), "{requests:?}");
}

#[tokio::test]
async fn a_windows_service_session_only_attaches() {
    let host = Host::new("service").await;
    host.set("service", "1");
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    assert!(matches!(discover(&mut driver, &mut rx, 1, true).await, Input::Discovered { .. }));
    assert!(host.hermes_log().iter().any(|l| l.starts_with("gateway attach --json HOME")), "{:?}", host.hermes_log());
    assert!(!host.hermes_log().iter().any(|l| l.contains("--start")));
}

#[tokio::test]
async fn a_host_whose_hermes_predates_tickets_is_told_to_update() {
    let host = Host::new("old").await;
    host.set("old", "1");
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    match discover(&mut driver, &mut rx, 1, true).await {
        Input::DiscoverFailed { failure: DiscoverFailure::Permanent, reason, .. } => {
            assert!(reason.contains("hermes update"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!host.hermes_log().iter().any(|l| l.contains("attach")), "nothing is attached on the old path");
}

#[tokio::test]
async fn a_lost_channel_is_reopened_by_the_next_discovery_with_a_new_forward() {
    let host = Host::new("lost").await;
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    let first = local_port(&discover(&mut driver, &mut rx, 1, true).await);

    // The network goes: the master and its forward die with it.
    let _ = std::fs::remove_file(host.path().join("master"));
    if let Ok(pid) = std::fs::read_to_string(host.path().join(format!("fwd-{first}"))) {
        let _ = std::process::Command::new("kill").arg(pid.trim()).status();
    }
    host.flag("down", true);
    match discover(&mut driver, &mut rx, 2, true).await {
        Input::DiscoverFailed { failure: DiscoverFailure::Retryable, reason, .. } => {
            assert!(reason.contains("Could not reach"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    // Back: a new master, a new forward, and a fresh ticket channel.
    host.flag("down", false);
    let second = local_port(&discover(&mut driver, &mut rx, 3, true).await);
    assert_eq!(host.masters(), 2);
    assert_eq!(through(second).await, "gateway\n");
    assert!(matches!(mint(&mut driver, &mut rx, 4, host_scope()).await, Input::TicketMinted { .. }));
    let serves = host.hermes_log().iter().filter(|l| l.contains("tickets --serve")).count();
    assert_eq!(serves, 2, "a new master gets a new ticket channel, not the one the old master carried");
}

#[tokio::test]
async fn ssh_failing_under_a_remembered_hermes_is_the_transport_not_a_stale_hermes() {
    let host = Host::new("rekeyed").await;
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    local_port(&discover(&mut driver, &mut rx, 1, true).await);
    // The remembered `hermes` is fine; `ssh` itself fails (exit 255) under `gateway attach`: the
    // host's key changed, which needs the user, not another resolve and retry.
    host.flag("rekeyed", true);
    match discover(&mut driver, &mut rx, 2, true).await {
        Input::DiscoverFailed { failure: DiscoverFailure::Permanent, reason, .. } => {
            assert!(reason.to_ascii_lowercase().contains("host key"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_refused_key_or_a_missing_hermes_needs_the_user() {
    let host = Host::new("denied").await;
    host.flag("denied", true);
    let entry = host.entry(json!({}));
    let (mut driver, mut rx) = host.driver(&entry);
    match discover(&mut driver, &mut rx, 1, true).await {
        Input::DiscoverFailed { failure: DiscoverFailure::Permanent, reason, .. } => {
            assert!(reason.contains("ssh-agent"), "{reason}");
        }
        other => panic!("{other:?}"),
    }

    let host = Host::new("no-hermes").await;
    let entry = host.entry(json!({"remoteHermesPath": "/nonexistent/hermes"}));
    let (mut driver, mut rx) = host.driver(&entry);
    match discover(&mut driver, &mut rx, 1, true).await {
        Input::DiscoverFailed { failure: DiscoverFailure::Permanent, reason, .. } => {
            assert!(reason.contains("/nonexistent/hermes"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    let _ = &programs().proxy;
}

#[tokio::test]
async fn a_stale_owner_is_restarted_for_its_own_profile_not_the_connections() {
    let host = Host::new("stale").await;
    host.set("sha", "bbb");
    let entry = host.entry(json!({"remoteProfile": "work"}));
    let (mut driver, mut rx) = host.driver(&entry);
    assert!(matches!(discover(&mut driver, &mut rx, 1, true).await, Input::Discovered { .. }));
    let restarts: Vec<String> = host.hermes_log().into_iter().filter(|l| l.contains("gateway restart")).collect();
    assert_eq!(restarts.len(), 1, "{restarts:?}");
    assert!(restarts[0].starts_with("--profile default gateway restart --detach"), "{restarts:?}");
    assert!(!restarts[0].contains("work"), "{restarts:?}");
}

#[tokio::test]
async fn two_connections_to_one_host_share_the_master_without_stranding_each_other() {
    let host = Host::new("shared").await;
    let entry_a = host.entry(json!({}));
    let entry_b = host.entry(json!({"remoteProfile": "work"}));
    let (mut a, mut rx_a) = host.driver(&entry_a);
    let (mut b, mut rx_b) = host.driver(&entry_b);
    let a_port = local_port(&discover(&mut a, &mut rx_a, 1, true).await);
    let b_port = local_port(&discover(&mut b, &mut rx_b, 1, true).await);
    assert_eq!(host.masters(), 1, "one master serves both");

    // The master is lost; A comes back first and starts a new one.
    let _ = std::fs::remove_file(host.path().join("master"));
    for port in [a_port, b_port] {
        if let Ok(pid) = std::fs::read_to_string(host.path().join(format!("fwd-{port}"))) {
            let _ = std::process::Command::new("kill").arg(pid.trim()).status();
        }
    }
    let a_again = local_port(&discover(&mut a, &mut rx_a, 2, true).await);
    assert_eq!(through(a_again).await, "gateway\n");
    // B finds the new master alive, but its remembered forward is gone: it forwards again.
    let b_again = local_port(&discover(&mut b, &mut rx_b, 2, true).await);
    assert_eq!(through(b_again).await, "gateway\n");

    // A connection that ends does not take the master from the other.
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(host.path().join("master").exists(), "B still holds the master");
    assert_eq!(through(b_again).await, "gateway\n");
}
