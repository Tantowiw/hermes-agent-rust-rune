//! `TicketServer` against a fake `hermes` CLI (a Python script), on Unix.
#![cfg(unix)]

use hermes_native::{HermesCommand, TicketServer};
use hermes_platform::TicketPurpose;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

const FAKE: &str = r#"
import json, os, sys, time
args = sys.argv[1:]
mode = os.environ.get("FAKE_MODE", "ok")
if mode == "old":
    sys.stderr.write("hermes: error: invalid choice: 'tickets'\n")
    sys.exit(2)
if args[:3] == ["gateway", "tickets", "--probe"]:
    print(json.dumps({"protocol": 1, "purposes": ["native-http", "interactive"], "windows_service_session": False}))
    sys.exit(0)
print(json.dumps({"type": "hello", "protocol": 1,
                  "endpoint": {"api_origin": "http://127.0.0.1:1", "instance_id": "fake"}}), flush=True)
n = 0
for line in sys.stdin:
    n += 1
    req = json.loads(line)
    if mode == "desync":
        print(json.dumps({"id": req["id"] + 100, "ok": True, "ticket": "x"}), flush=True)
    elif mode == "hang" and n > 1:
        time.sleep(60)
    else:
        print(json.dumps({"id": req["id"], "ok": True, "ticket": "tk-%d" % n, "expires_in": 30}), flush=True)
"#;

/// The fake CLI, written once per test process. Writing an executable while another test thread
/// forks makes Linux refuse the exec ("Text file busy"): every test waits on this one write
/// before it spawns anything, and the mode travels in `FAKE_MODE` instead of a file per test.
fn fake_program() -> &'static PathBuf {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hermes-native-fake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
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

fn fake(mode: &str) -> HermesCommand {
    HermesCommand {
        program: fake_program().clone(),
        home: None,
        env: vec![
            (OsString::from("FAKE_MODE"), OsString::from(mode)),
            (OsString::from("PATH"), std::env::var_os("PATH").unwrap_or_default()),
        ],
        clear_env: true,
    }
}

#[tokio::test]
async fn mints_in_order_and_refuses_profile_on_interactive() {
    let hermes = fake("ok");
    let probe = TicketServer::probe(&hermes).await.expect("probe");
    assert!(probe.purposes.iter().any(|p| p == "interactive"));
    let mut server = TicketServer::start(&hermes).await.expect("hello");
    assert_eq!(server.endpoint.instance_id, "fake");
    assert_eq!(server.mint(TicketPurpose::Interactive, None).await.expect("ticket").0, "tk-1");
    assert_eq!(server.mint(TicketPurpose::NativeHttp, Some("work")).await.expect("ticket").0, "tk-2");
    let refused = server.mint(TicketPurpose::Interactive, Some("work")).await.expect_err("refused locally");
    assert_eq!(refused.code, "invalid_request");
    assert!(!server.is_poisoned());
    server.shutdown().await;
}

#[tokio::test]
async fn an_out_of_order_reply_poisons_the_channel() {
    let mut server = TicketServer::start(&fake("desync")).await.expect("hello");
    assert_eq!(server.mint(TicketPurpose::NativeHttp, None).await.expect_err("desync").code, "io");
    assert!(server.is_poisoned());
    assert_eq!(server.mint(TicketPurpose::NativeHttp, None).await.expect_err("poisoned").code, "ticket_unavailable");
    server.shutdown().await;
}

#[tokio::test]
async fn a_silent_channel_times_out_and_is_poisoned() {
    let mut server = TicketServer::start(&fake("hang")).await.expect("hello");
    assert!(server.mint(TicketPurpose::NativeHttp, None).await.is_ok());
    let t = std::time::Instant::now();
    let e = server.mint(TicketPurpose::NativeHttp, None).await.expect_err("timeout");
    assert_eq!(e.code, "timeout");
    assert!(t.elapsed() < std::time::Duration::from_secs(15));
    assert!(server.is_poisoned());
    server.shutdown().await;
}

#[tokio::test]
async fn an_old_cli_is_reported_as_unsupported() {
    let hermes = fake("old");
    assert_eq!(TicketServer::probe(&hermes).await.expect_err("old").code, "unsupported");
    let e = TicketServer::start(&hermes).await.err().expect("old");
    assert_eq!(e.code, "unsupported");
    assert!(e.message.contains("invalid choice"), "{e}");
}
