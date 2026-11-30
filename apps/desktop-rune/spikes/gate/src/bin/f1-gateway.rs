//! Fase 1 smoke test: `hermes-gateway` + the native driver against a real, isolated gateway.
//!
//! Unlike spike S2, this binary holds no connection logic: it starts a [`Gateway`], makes calls,
//! and once cuts the socket under it mid-stream (as a network drop would). The gateway itself must
//! back off, discover again, mint a new ticket, dial, replay what the session missed, re-subscribe
//! it, and deliver every `seq` of the session exactly once, in order.
//!
//! ```text
//! cargo run -p spike-gate --bin f1-gateway -- --hermes ~/.local/bin/hermes
//! cargo run -p spike-gate --bin f1-gateway        # finds hermes like the app (resolve_hermes)
//! cargo run -p spike-gate --bin f1-gateway -- --ssh ubuntu@vps.example [--ssh-port 22] [--ssh-key PATH]
//! ```
//!
//! With `--ssh`, the gateway runs on that host, reached as the app reaches a saved SSH connection
//! (`Driver::with_ssh`: one ControlMaster channel, `tickets --probe`, `attach --start` and
//! `tickets --serve` over it, the gateway's port forwarded here). Everything on the host lives
//! under `~/hermes-rune-test-<pid>` and is removed afterwards ([`RemoteIsolation`]).

use hermes_gateway::{CallFailure, CallId, Gateway, GatewayConfig, GatewayEvent, Output, Status};
use hermes_native::Driver;
use hermes_native::ssh::{SshEntry, SshLink, SshTarget};
use hermes_platform::{ConnId, Effect, Input};
use hermes_proto::{ChannelConfig, ClientIdentity, Timeout};
use serde_json::{Value, json};
use spike_gate::isolation::{Isolation, arg};
use spike_gate::remote_isolation::RemoteIsolation;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

struct Run {
    gw: Gateway,
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    events: Vec<GatewayEvent>,
    conn: Option<ConnId>,
}

impl Run {
    fn apply(&mut self, out: Output) {
        for effect in out.effects {
            if let Effect::WsOpen { conn, .. } = &effect {
                self.conn = Some(*conn);
            }
            self.driver.execute(effect);
        }
        for event in out.events {
            if let GatewayEvent::ServerRequest { id, method, .. } = &event {
                let msg = format!("f1 does not answer {method}");
                let (_, out) = self.gw.respond(id, Err(hermes_proto::RpcError::method_not_found(&msg)));
                for e in out.effects {
                    self.driver.execute(e);
                }
            }
            self.events.push(event);
        }
    }

    async fn step(&mut self, deadline: Instant) -> R<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let input = tokio::time::timeout(left, self.rx.recv())
            .await
            .map_err(|_| format!("timed out (status {:?})", self.gw.status()))?
            .ok_or("driver channel closed")?;
        let out = self.gw.handle(self.driver.now(), input);
        self.apply(out);
        if let Status::Failed { reason } = self.gw.status() {
            return Err(format!("gateway failed: {reason}"));
        }
        Ok(())
    }

    async fn until(&mut self, from: usize, secs: u64, pred: impl Fn(&[GatewayEvent]) -> bool) -> R<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !pred(&self.events[from.min(self.events.len())..]) {
            self.step(deadline).await?;
        }
        Ok(())
    }

    async fn call(&mut self, method: &str, params: Value, secs: u64) -> R<Value> {
        let now = self.driver.now();
        let (id, out) = self.gw.call(now, method, params, Timeout::After(secs * 1000));
        let from = self.events.len();
        self.apply(out);
        let answered = |evs: &[GatewayEvent], id: CallId| {
            evs.iter().any(
                |e| matches!(e, GatewayEvent::Response { id: i, .. } | GatewayEvent::Failed { id: i, .. } if *i == id),
            )
        };
        self.until(from, secs + 5, |evs| answered(evs, id)).await?;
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

    /// The session's delivered events: (seq, kind, replayed).
    fn delivered(&self, sid: &str) -> Vec<(u64, String, bool)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GatewayEvent::Event { frame, replayed } if frame.session_id.as_deref() == Some(sid) => {
                    Some((frame.seq?, frame.kind.clone(), *replayed))
                }
                _ => None,
            })
            .collect()
    }
}

fn ok(name: &str, detail: impl std::fmt::Display) {
    println!("  PASS {name:<38} {detail}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Some(dest) = arg("--ssh") {
        return ssh_main(&dest).await;
    }
    let mut iso = Isolation::new("hermes-f1", arg("--hermes").map(PathBuf::from));
    println!("F1 gateway (isolated under {})", iso.root.display());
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

async fn run(iso: &mut Isolation) -> R<()> {
    let (found, facts) = iso.resolve().await?;
    ok("hermes", found);
    iso.start_mock(200, 0.03).await?;
    let (tx, rx) = mpsc::unbounded_channel();
    // Without --hermes, discovery resolves the CLI itself each time, as the app does.
    let driver = match facts {
        Some(facts) => Driver::new(tx).with_local(iso.hermes.clone(), facts),
        None => Driver::new(tx).with_discovery(iso.hermes.clone()),
    };
    scenario(driver, rx).await
}

/// F1 against a gateway on an SSH host.
async fn ssh_main(dest: &str) {
    let (user, host) = match dest.split_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, dest),
    };
    let port = arg("--ssh-port").and_then(|p| p.parse().ok()).unwrap_or(22);
    let key = arg("--ssh-key").map(PathBuf::from);
    let target = match SshTarget::new(host, user, port, key.as_deref()) {
        Ok(t) => t,
        Err(e) => {
            println!("  FAIL {e}");
            std::process::exit(2);
        }
    };
    // A short control directory of this run's own (sun_path is 104 bytes on macOS).
    let control = PathBuf::from(format!("/tmp/hermes-rune-f1-ssh-{}", std::process::id()));
    let link = || SshLink::new(target.clone(), &control);
    println!("F1 gateway over SSH to {}", target.destination());
    let explicit = arg("--remote-hermes");
    let iso = match RemoteIsolation::new(link(), explicit.as_deref()).await {
        Ok(iso) => iso,
        Err(e) => {
            println!("  FAIL {e}");
            let _ = std::fs::remove_dir_all(&control);
            std::process::exit(1);
        }
    };
    println!("  (isolated under {} on the host)", iso.root);
    let outcome = tokio::select! {
        r = ssh_run(&iso, target.clone(), link()) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    let cleaned = iso.cleanup().await;
    let _ = std::fs::remove_dir_all(&control);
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

async fn ssh_run(iso: &RemoteIsolation, target: SshTarget, link: SshLink) -> R<()> {
    let entry = SshEntry { target, remote_hermes_path: arg("--remote-hermes"), remote_profile: None };
    ok("hermes on the host", iso.hermes.program.display());
    iso.start_mock(200, 0.03).await?;
    // A brand-new home installs its dependencies on first use: give that one generous run before
    // the app's own (bounded) discovery, as a user's long-lived home would already have.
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
    let (tx, rx) = mpsc::unbounded_channel();
    // The driver finds `hermes` itself, as the app does.
    let driver = Driver::new(tx).with_ssh(&entry, link, iso.hermes.clone());
    scenario(driver, rx).await
}

async fn scenario(driver: Driver, rx: mpsc::UnboundedReceiver<Input>) -> R<()> {
    let identity =
        ClientIdentity { kind: "desktop".into(), name: "hermes-desktop-rune".into(), version: "0.0.0-f1".into() };
    let mut r = Run {
        gw: Gateway::new(GatewayConfig::new(ChannelConfig::new(Some(identity)))),
        driver,
        rx,
        events: Vec::new(),
        conn: None,
    };

    // 1. Start: discover (attach --start), ticket, socket, ready.
    let t = Instant::now();
    let out = r.gw.start(r.driver.now());
    r.apply(out);
    r.until(0, 300, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready)))).await?;
    ok("start -> Ready", format!("{:.1} s", t.elapsed().as_secs_f64()));

    // 2. A session, watched.
    let snap = r.call("session.create", json!({"source": "gui", "request_id": "f1-create"}), 30).await?;
    let sid = snap.get("session_id").and_then(Value::as_str).ok_or("no session_id")?.to_owned();
    r.gw.watch(&sid, None, None);
    let mine = |evs: &[GatewayEvent], kind: &str, sid: &str| {
        evs.iter()
            .filter(|e| {
                matches!(e, GatewayEvent::Event { frame, .. }
            if frame.session_id.as_deref() == Some(sid) && frame.kind == kind)
            })
            .count()
    };

    // 3. Turn 1, uninterrupted.
    let from = r.events.len();
    r.call("prompt.submit", json!({"session_id": sid, "text": "halo", "input_id": "f1-in-1"}), 60).await?;
    r.until(from, 120, |evs| mine(evs, "message.complete", &sid) > 0).await?;
    ok("turn 1", format!("{} deltas", mine(&r.events[from..], "message.delta", &sid)));

    // 4. Turn 2, with the socket cut under the gateway after a few deltas.
    let from = r.events.len();
    r.call("prompt.submit", json!({"session_id": sid, "text": "lagi", "input_id": "f1-in-2"}), 60).await?;
    r.until(from, 60, |evs| mine(evs, "message.delta", &sid) >= 5).await?;
    let conn = r.conn.ok_or("no socket")?;
    let dropped_at = Instant::now();
    let drop_index = r.events.len();
    r.driver.execute(Effect::WsClose { conn, code: 1000, reason: "f1 simulates a network drop".into() });
    let out = r.gw.handle(r.driver.now(), Input::WsFailed { conn, message: "simulated network drop".into() });
    r.apply(out);
    // A call while reconnecting fails fast instead of hanging.
    let (_, out) = r.gw.call(r.driver.now(), "session.list", json!({}), Timeout::Default);
    let refused = out.events.iter().any(|e| matches!(e, GatewayEvent::Failed { failure: CallFailure::NotReady, .. }));
    r.apply(out);
    r.until(drop_index, 120, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready)))).await?;
    let reconnect = dropped_at.elapsed();
    r.until(drop_index, 120, |evs| mine(evs, "message.complete", &sid) > 0).await?;

    let statuses: Vec<String> = r.events[drop_index..]
        .iter()
        .filter_map(|e| match e {
            GatewayEvent::Status(s) => Some(
                match s {
                    Status::Reconnecting { attempt, .. } => format!("Reconnecting#{attempt}"),
                    other => format!("{other:?}"),
                }
                .chars()
                .take_while(|c| *c != '{' && *c != ' ')
                .collect(),
            ),
            _ => None,
        })
        .collect();
    ok("drop -> automatic reconnect", format!("{} ms, {}", reconnect.as_millis(), statuses.join(" -> ")));
    if !refused {
        return Err("a call during the reconnect was not refused with NotReady".into());
    }

    // 5. Exactly-once, in order, with a real replay.
    let delivered = r.delivered(&sid);
    let seqs: Vec<u64> = delivered.iter().map(|(s, _, _)| *s).collect();
    if seqs.windows(2).any(|w| w[1] <= w[0]) {
        return Err(format!("seqs not strictly increasing: {seqs:?}"));
    }
    let set: BTreeSet<u64> = seqs.iter().copied().collect();
    let (lo, hi) = (*set.first().unwrap_or(&0), *set.last().unwrap_or(&0));
    let gaps: Vec<u64> = (lo..=hi).filter(|s| !set.contains(s)).collect();
    if !gaps.is_empty() {
        return Err(format!("gaps in seq {lo}..={hi}: {gaps:?}"));
    }
    let replayed_deltas = delivered.iter().filter(|(_, k, rep)| *rep && k == "message.delta").count();
    let resumed = r.events[drop_index..]
        .iter()
        .any(|e| matches!(e, GatewayEvent::Resumed { session_id, .. } if *session_id == sid));
    let gap_reported = r.events.iter().any(|e| matches!(e, GatewayEvent::ReplayGap { .. }));
    // The re-subscription must carry the rest of the turn live, not only the replay.
    let resumed_at = r.events[drop_index..]
        .iter()
        .position(|e| matches!(e, GatewayEvent::Resumed { session_id, .. } if *session_id == sid))
        .map_or(r.events.len(), |i| drop_index + i);
    let live_after = r.events[resumed_at..]
        .iter()
        .filter(|e| {
            matches!(e, GatewayEvent::Event { frame, replayed: false }
                if frame.session_id.as_deref() == Some(sid.as_str()) && frame.kind == "message.delta")
        })
        .count();
    ok(
        "every seq once, in order",
        format!(
            "seq {lo}..={hi}; {replayed_deltas} deltas replayed; {live_after} live after resume; replay gap {gap_reported}"
        ),
    );
    if live_after == 0 {
        return Err("no live delta arrived after the session was re-subscribed".into());
    }
    if replayed_deltas == 0 {
        return Err("nothing was replayed: the drop did not cost any events".into());
    }
    if !resumed {
        return Err("the watched session was not re-subscribed".into());
    }
    if gap_reported {
        return Err("a replay gap was reported on a healthy gateway".into());
    }
    let out = r.gw.stop(r.driver.now());
    r.apply(out);
    Ok(())
}
