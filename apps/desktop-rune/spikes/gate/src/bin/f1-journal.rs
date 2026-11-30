//! Fase 1 durability test: the input journal against a real, isolated gateway, with the client
//! killed mid-send (`std::process::exit` from inside the event loop: no destructor, no socket
//! close, no journal step runs; the OS reclaims the rest, as after a crash) and started again.
//!
//! Two crash points, each in a fresh session:
//! - `before-send`: the input is durable in the journal, its `prompt.submit` frame never left;
//! - `after-send`: the frame went out, the client died before reading the receipt.
//!
//! The next client loads the journal, finds the input, retries it explicitly (same `input_id`), and
//! the session's transcript must hold the message exactly once: not lost before the send, not
//! admitted twice after it. The journal must be empty afterwards.
//!
//! ```text
//! cargo run -p spike-gate --bin f1-journal [-- --hermes ~/.local/bin/hermes]
//! cargo run -p spike-gate --bin f1-journal -- --ssh ubuntu@vps.example [--ssh-port 22] [--ssh-key PATH]
//! ```
//!
//! With `--ssh`, the gateway runs on that host, isolated under `~/hermes-rune-test-<pid>`
//! ([`RemoteIsolation`]); the clients that crash and recover run here, as the app would, each
//! reaching the host through the run's ControlMaster channel (`Driver::with_ssh`).

use hermes_gateway::{Gateway, GatewayConfig, GatewayEvent, Output, Status, SubmissionEvent};
use hermes_native::ssh::{SshEntry, SshLink, SshTarget};
use hermes_native::{Driver, HermesCommand};
use hermes_platform::{Effect, Input};
use hermes_proto::Timeout;
use serde_json::{Value, json};
use spike_gate::isolation::{Isolation, arg};
use spike_gate::remote_isolation::RemoteIsolation;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

const STORE: &str = "journal-local";
/// The exit status of a simulated crash (not `abort`: that would file an OS crash report).
const CRASH_EXIT: i32 = 86;

fn ok(name: &str, detail: impl std::fmt::Display) {
    println!("  PASS {name:<38} {detail}");
}

// ---------------------------------------------------------------- the client (a child process)

struct Client {
    gw: Gateway,
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    events: Vec<GatewayEvent>,
    /// Abort instead of executing the `prompt.submit` frame (`Some(false)`), or right after it
    /// (`Some(true)`).
    crash: Option<bool>,
    /// The frame was handed to the socket: die once it had time to go out.
    die_after_send: bool,
}

impl Client {
    fn new(hermes: HermesCommand, ssh: Option<(SshTarget, PathBuf)>, kv: &Path) -> Client {
        let (tx, rx) = mpsc::unbounded_channel();
        let driver = match ssh {
            // The host's gateway through the run's channel, the `hermes` there found as the app finds it.
            Some((target, control)) => {
                let entry = SshEntry { target: target.clone(), remote_hermes_path: None, remote_profile: None };
                Driver::new(tx).with_ssh(&entry, SshLink::new(target, &control), hermes)
            }
            None => Driver::new(tx).with_discovery(hermes),
        }
        .with_kv(kv);
        let gw = Gateway::new(GatewayConfig::desktop("0.0.0-f1-journal")).with_journal(STORE);
        Client { gw, driver, rx, events: Vec::new(), crash: None, die_after_send: false }
    }

    fn apply(&mut self, out: Output) {
        for effect in out.effects {
            let submit = matches!(&effect, Effect::WsSendText { text, .. } if text.contains("\"prompt.submit\""));
            if submit && self.crash == Some(false) {
                println!("CRASH before-send");
                std::process::exit(CRASH_EXIT);
            }
            self.driver.execute(effect);
            if submit && self.crash == Some(true) {
                self.die_after_send = true;
            }
        }
        self.events.extend(out.events);
    }

    async fn until(&mut self, from: usize, secs: u64, done: impl Fn(&[GatewayEvent]) -> bool) -> R<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !done(&self.events[from.min(self.events.len())..]) {
            let left = deadline.saturating_duration_since(Instant::now());
            let input = tokio::time::timeout(left, self.rx.recv())
                .await
                .map_err(|_| format!("timed out (status {:?})", self.gw.status()))?
                .ok_or("driver closed")?;
            let out = self.gw.handle(self.driver.now(), input);
            self.apply(out);
            if self.die_after_send {
                // Let the socket task put the frame on the wire (the runtime runs it while this
                // waits), read nothing more, die.
                tokio::time::sleep(Duration::from_millis(500)).await;
                println!("CRASH after-send");
                std::process::exit(CRASH_EXIT);
            }
            if let Status::Failed { reason } = self.gw.status() {
                return Err(format!("gateway failed: {reason}"));
            }
        }
        Ok(())
    }

    async fn ready(&mut self) -> R<()> {
        let out = self.gw.start(self.driver.now());
        self.apply(out);
        self.until(0, 300, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready)))).await
    }

    async fn call(&mut self, method: &str, params: Value) -> R<Value> {
        let (id, out) = if method == "session.create" {
            self.gw.create_session(self.driver.now(), params, Timeout::After(60_000))
        } else {
            self.gw.call(self.driver.now(), method, params, Timeout::After(60_000))
        };
        let from = self.events.len();
        self.apply(out);
        let answered = move |evs: &[GatewayEvent]| {
            evs.iter().any(
                |e| matches!(e, GatewayEvent::Response { id: i, .. } | GatewayEvent::Failed { id: i, .. } if *i == id),
            )
        };
        self.until(from, 70, answered).await?;
        for e in &self.events[from..] {
            match e {
                GatewayEvent::Response { id: i, result, .. } if *i == id => {
                    return result.clone().map_err(|e| format!("{method}: {} {}", e.code, e.message));
                }
                GatewayEvent::Failed { id: i, failure, .. } if *i == id => {
                    return Err(format!("{method}: {failure:?}"));
                }
                _ => {}
            }
        }
        Err(format!("{method}: no answer"))
    }

    async fn submission(&mut self, from: usize, input_id: &str) -> R<SubmissionEvent> {
        let id = input_id.to_owned();
        let settled =
            move |evs: &[GatewayEvent]| evs.iter().any(|e| matches!(e, GatewayEvent::Submission(s) if settles(s, &id)));
        self.until(from, 120, settled).await?;
        self.events[from..]
            .iter()
            .find_map(|e| match e {
                GatewayEvent::Submission(s) if settles(s, input_id) => Some(s.clone()),
                _ => None,
            })
            .ok_or_else(|| "no submission event".into())
    }

    /// User messages of `sid` carrying `marker`, once its admission `admission_id` is terminal.
    async fn count_after(&mut self, sid: &str, admission_id: &str, marker: &str) -> R<usize> {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let receipt = self.call("prompt.receipt", json!({"session_id": sid, "admission_id": admission_id})).await?;
            if receipt["status"] == "terminal" {
                break;
            }
            if Instant::now() > deadline {
                return Err(format!("admission never settled: {receipt}"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.count(sid, marker).await
    }

    async fn count(&mut self, sid: &str, marker: &str) -> R<usize> {
        let snapshot = self.call("session.resume", json!({"session_id": sid})).await?;
        Ok(user_messages_with(&snapshot, marker))
    }
}

fn settles(event: &SubmissionEvent, input_id: &str) -> bool {
    match event {
        SubmissionEvent::Admitted { input_id: i, .. }
        | SubmissionEvent::Uncertain { input_id: i, .. }
        | SubmissionEvent::NotSent { input_id: i, .. } => i == input_id,
        _ => false,
    }
}

/// Objects with `role: user` anywhere in `v` whose text holds `marker`.
fn user_messages_with(v: &Value, marker: &str) -> usize {
    match v {
        Value::Object(o) => {
            let own =
                usize::from(o.get("role").and_then(Value::as_str) == Some("user") && v.to_string().contains(marker));
            own + if own == 1 { 0 } else { o.values().map(|x| user_messages_with(x, marker)).sum() }
        }
        Value::Array(a) => a.iter().map(|x| user_messages_with(x, marker)).sum(),
        _ => 0,
    }
}

fn command_from(file: &Path) -> R<HermesCommand> {
    let doc: Value =
        serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let mut cmd = HermesCommand::new(text(&doc["program"]));
    cmd.prefix = doc["prefix"].as_array().into_iter().flatten().map(|v| OsString::from(text(v))).collect();
    cmd.home = doc["home"].as_str().map(PathBuf::from);
    cmd.env = doc["env"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|kv| (OsString::from(text(&kv[0])), OsString::from(text(&kv[1]))))
        .collect();
    cmd.clear_env = doc["clear_env"].as_bool().unwrap_or(true);
    Ok(cmd)
}

/// The SSH host of the command file, when the gateway runs on one.
fn ssh_from(file: &Path) -> R<Option<(SshTarget, PathBuf)>> {
    let doc: Value =
        serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let Some(ssh) = doc.get("ssh").filter(|s| s.is_object()) else { return Ok(None) };
    let port = ssh["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(22);
    let key = ssh["key"].as_str().map(PathBuf::from);
    let target = SshTarget::new(ssh["host"].as_str().unwrap_or_default(), ssh["user"].as_str(), port, key.as_deref())?;
    Ok(Some((target, PathBuf::from(ssh["control"].as_str().unwrap_or_default()))))
}

/// `crash`: create a session, submit the marked input, die at the crash point.
/// `recover`: load the journal, retry the input, report how many times the session holds it.
async fn child(mode: &str) -> R<()> {
    let cmd = PathBuf::from(arg("--cmd").ok_or("--cmd")?);
    let hermes = command_from(&cmd)?;
    let kv = PathBuf::from(arg("--kv").ok_or("--kv")?);
    let mut c = Client::new(hermes, ssh_from(&cmd)?, &kv);
    c.ready().await?;
    match mode {
        "crash" => {
            let point = arg("--point").ok_or("--point")?;
            let marker = arg("--marker").ok_or("--marker")?;
            let snap = c.call("session.create", json!({"request_id": format!("f1j-create-{marker}")})).await?;
            let sid = snap.get("session_id").and_then(Value::as_str).ok_or("no session_id")?.to_owned();
            println!("SESSION {sid}");
            c.crash = Some(point == "after-send");
            let input_id = format!("f1j-{marker}");
            let out =
                c.gw.submit(c.driver.now(), &input_id, json!({"session_id": sid, "text": format!("halo {marker}")}));
            c.apply(out);
            c.until(0, 60, |_| false).await?;
            Err("the client should have crashed".into())
        }
        "recover" => {
            let from = c.events.len();
            let out = c.gw.load_journal(c.driver.now());
            c.apply(out);
            let loaded = |evs: &[GatewayEvent]| {
                evs.iter().any(|e| matches!(e, GatewayEvent::Submission(SubmissionEvent::Loaded { .. })))
            };
            c.until(from, 30, loaded).await?;
            let entries: Vec<_> = c.gw.journal().cloned().collect();
            let [entry] = entries.as_slice() else {
                return Err(format!("the journal holds {} inputs, not 1", entries.len()));
            };
            let marker = entry.input_id.trim_start_matches("f1j-").to_owned();
            println!("LOADED {}", entry.input_id);
            // Subscribe first: the gateway admits input only from a session's viewer.
            let before = c.count(&entry.session_id, &marker).await?;
            println!("BEFORE {before}");
            let from = c.events.len();
            let (retried, out) = c.gw.retry_submission(c.driver.now(), &entry.input_id);
            c.apply(out);
            if !retried {
                return Err("nothing to retry".into());
            }
            let (input_id, sid) = (entry.input_id.clone(), entry.session_id.clone());
            match c.submission(from, &input_id).await? {
                SubmissionEvent::Admitted { admission_id: Some(admission), status, .. } => {
                    println!("ADMITTED {status}");
                    let after = c.count_after(&sid, &admission, &marker).await?;
                    println!("AFTER {after}");
                }
                other => return Err(format!("the retry was not admitted: {other:?}")),
            }
            println!("JOURNAL {}", c.gw.journal().count());
            let out = c.gw.stop(c.driver.now());
            c.apply(out);
            Ok(())
        }
        other => Err(format!("unknown child mode {other}")),
    }
}

// ---------------------------------------------------------------- the test (the parent)

/// Run this binary as a child; its stdout lines.
async fn run_child(args: &[&str]) -> R<(Option<i32>, Vec<String>)> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = tokio::time::timeout(
        Duration::from_secs(400),
        tokio::process::Command::new(exe).args(args).stdin(Stdio::null()).stderr(Stdio::inherit()).output(),
    )
    .await
    .map_err(|_| "a child client hung")?
    .map_err(|e| e.to_string())?;
    let lines = String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect();
    Ok((out.status.code(), lines))
}

fn value_of<'a>(lines: &'a [String], key: &str) -> Option<&'a str> {
    lines.iter().find_map(|l| l.strip_prefix(&format!("{key} ")))
}

async fn scenario(local: &Path, cmd_file: &Path, point: &str) -> R<()> {
    let kv = local.join(format!("app-data-{point}"));
    let marker = point.replace('-', "");
    let kv_arg = kv.display().to_string();
    let cmd_arg = cmd_file.display().to_string();
    let (code, lines) =
        run_child(&["--child", "crash", "--point", point, "--marker", &marker, "--kv", &kv_arg, "--cmd", &cmd_arg])
            .await?;
    if value_of(&lines, "CRASH") != Some(point) || code != Some(CRASH_EXIT) {
        return Err(format!("{point}: the first client did not crash there (exit {code:?}): {lines:?}"));
    }
    let journaled = std::fs::read_dir(kv.join(STORE)).map(|d| d.count()).unwrap_or(0);
    if journaled != 1 {
        return Err(format!("{point}: the crashed client left {journaled} journal files, not 1"));
    }
    let (code, lines) = run_child(&["--child", "recover", "--kv", &kv_arg, "--cmd", &cmd_arg]).await?;
    let get = |k: &str| value_of(&lines, k).unwrap_or("?").to_owned();
    if code != Some(0) {
        return Err(format!("{point}: the recovering client failed (exit {code:?}): {lines:?}"));
    }
    let (before, after) = (get("BEFORE"), get("AFTER"));
    let expected_before = if point == "before-send" { "0" } else { "1" };
    if before != expected_before || after != "1" || get("JOURNAL") != "0" {
        return Err(format!(
            "{point}: before {before} (want {expected_before}), after {after} (want 1), journal {}",
            get("JOURNAL")
        ));
    }
    ok(
        &format!("crash {point}"),
        format!(
            "journal kept it ({journaled} file), transcript {before} -> {after} after the retry ({}), journal empty",
            get("ADMITTED")
        ),
    );
    Ok(())
}

async fn run(iso: &mut Isolation) -> R<()> {
    let (found, _) = iso.resolve().await?;
    ok("hermes", found);
    iso.start_mock(40, 0.02).await?;
    let cmd_file = iso.root.join("hermes-command.json");
    std::fs::write(&cmd_file, command_doc(&iso.hermes, None).to_string()).map_err(|e| e.to_string())?;
    for point in ["before-send", "after-send"] {
        scenario(&iso.root, &cmd_file, point).await?;
    }
    Ok(())
}

/// The command file the child clients read: the `hermes` command, and the SSH host if any.
fn command_doc(h: &HermesCommand, ssh: Option<Value>) -> Value {
    json!({
        "program": h.program.to_string_lossy(),
        "prefix": h.prefix.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        "home": h.home.as_ref().map(|p| p.to_string_lossy()),
        "env": h.env.iter().map(|(k, v)| [k.to_string_lossy(), v.to_string_lossy()]).collect::<Vec<_>>(),
        "clear_env": h.clear_env,
        "ssh": ssh,
    })
}

/// The journal test with the gateway on an SSH host.
async fn ssh_main(dest: &str) {
    let (user, host) = match dest.split_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, dest),
    };
    let port = arg("--ssh-port").and_then(|p| p.parse().ok()).unwrap_or(22u16);
    let key = arg("--ssh-key").map(PathBuf::from);
    let target = match SshTarget::new(host, user, port, key.as_deref()) {
        Ok(t) => t,
        Err(e) => {
            println!("  FAIL {e}");
            std::process::exit(2);
        }
    };
    // Short (sun_path), and the clients' app data beside it: all of this run's local state.
    let local = PathBuf::from(format!("/tmp/hermes-rune-f1j-ssh-{}", std::process::id()));
    let control = local.join("ssh");
    let _ = std::fs::create_dir_all(&local);
    println!("F1 journal over SSH to {}", target.destination());
    let iso =
        match RemoteIsolation::new(SshLink::new(target.clone(), &control), arg("--remote-hermes").as_deref()).await {
            Ok(iso) => iso,
            Err(e) => {
                println!("  FAIL {e}");
                let _ = std::fs::remove_dir_all(&local);
                std::process::exit(1);
            }
        };
    println!("  (isolated under {} on the host)", iso.root);
    let ssh = json!({"host": host, "user": user, "port": port, "key": key.as_ref().map(|k| k.to_string_lossy()),
        "control": control.to_string_lossy()});
    let outcome = tokio::select! {
        r = ssh_run(&iso, &local, ssh) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    let cleaned = iso.cleanup().await;
    let _ = std::fs::remove_dir_all(&local);
    let mut failed = outcome.is_err();
    if let Err(e) = &outcome {
        println!("  FAIL {e}");
    }
    match cleaned {
        Ok(problems) if problems.is_empty() => ok("host left as it was", "no unit, process or directory of this run"),
        Ok(problems) => {
            failed = true;
            for p in problems {
                println!("  FAIL cleanup: {p}");
            }
        }
        Err(e) => {
            failed = true;
            println!("  FAIL cleanup: {e}");
        }
    }
    println!("  gate                                   {}", if failed { "FAIL" } else { "PASS" });
    std::process::exit(i32::from(failed));
}

async fn ssh_run(iso: &RemoteIsolation, local: &Path, ssh: Value) -> R<()> {
    ok("hermes on the host", iso.hermes.program.display());
    iso.start_mock(40, 0.02).await?;
    // A brand-new home installs its dependencies on first use: one generous start first.
    let t = Instant::now();
    let first = tokio::time::timeout(
        Duration::from_secs(600),
        iso.hermes
            .command(["gateway", "attach", "--json", "--start"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await
    .map_err(|_| "the first start on the host took over 10 minutes")?
    .map_err(|e| e.to_string())?;
    ok("first start on the host", format!("{:.1} s (exit {:?})", t.elapsed().as_secs_f64(), first.code()));
    let mut host = iso.hermes.clone();
    host.ssh = None;
    let cmd_file = local.join("hermes-command.json");
    std::fs::write(&cmd_file, command_doc(&host, Some(ssh)).to_string()).map_err(|e| e.to_string())?;
    for point in ["before-send", "after-send"] {
        scenario(local, &cmd_file, point).await?;
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Some(mode) = arg("--child") {
        if let Err(e) = child(&mode).await {
            println!("ERROR {e}");
            eprintln!("child {mode}: {e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
    if let Some(dest) = arg("--ssh") {
        return ssh_main(&dest).await;
    }
    let mut iso = Isolation::new("hermes-f1j", arg("--hermes").map(PathBuf::from));
    println!("F1 journal (isolated under {})", iso.root.display());
    let outcome = tokio::select! {
        r = run(&mut iso) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    iso.cleanup();
    match outcome {
        Ok(()) => {
            println!("  gate                                   PASS");
            std::process::exit(0);
        }
        Err(e) => {
            println!("  FAIL {e}");
            println!("  gate                                   FAIL");
            std::process::exit(1);
        }
    }
}
