//! Spike S2 (go/no-go, plan D13): the Rust client against a real Hermes gateway.
//!
//! Isolation (nothing of the user's is written):
//! - a temporary `HERMES_HOME` and a temporary `HOME`, and an environment cleared down to `PATH`,
//!   `TMPDIR` and the locale, so the gateway (a launchd job on macOS) records no user secrets;
//! - a private `HERMES_GATEWAY_LOCK_DIR`, so `attach` cannot join the user's host gateway;
//! - a local mock LLM (`spikes/gate/tools/mock_llm.py`), so no API key and no token cost. The
//!   fresh home installs its Python dependencies on first use (network, most of the cold start).
//!
//! Cleanup runs on every path (success, failure, panic, Ctrl-C): `hermes gateway stop --yes`, a
//! kill of the pid in the temporary home if the gateway is still up, removal of the launchd job
//! whose plist sits in the temporary home, and removal of the temporary directories.
//!
//! Steps, each timed and checked; the process exits 1 if any fails:
//! 1. `attach --start`, `tickets --probe`, `tickets --serve` (same instance), host-scope ticket;
//! 2. WebSocket (`hermes-gateway-v1` verified), `gateway.ready`, handshake;
//! 3. `runtime.describe`, `session.list`, `session.create`, parsed with the generated types;
//! 4. one full turn, every `message.delta` payload typed;
//! 5. a second turn: after N of its deltas the socket is closed, a new socket replays with
//!    `session.events.since` (which must contain deltas) and follows with `session.resume`;
//!    every `seq` of the session must be seen exactly once, with no gap, to `message.complete`.
//!
//! ```text
//! cargo run -p spike-gate --bin s2-gateway -- --hermes ~/.local/bin/hermes
//! ```

use hermes_native::{Driver, HermesCommand, TicketServer, attach_within};
use hermes_platform::{ConnId, Effect, Input, Sensitive, TicketPurpose};
use hermes_proto::{Channel, ChannelConfig, ClientIdentity, Event, GATEWAY_SUBPROTOCOL, Output, Phase, Timeout};
use hermes_wire::types::{CanonicalEventsResult, CanonicalListResult, CanonicalSnapshot, CanonicalSubmitResult};
use hermes_wire::{EventFrame, Method, canonical, events};
use serde_json::{Value, json};
use spike_gate::isolation::{Isolation, arg};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

/// Deltas of turn 2 to see before dropping the socket.
const DROP_AFTER_DELTAS: usize = 5;
/// How long the client stays offline after the drop (the mock streams a word every 30 ms).
const OFFLINE: Duration = Duration::from_millis(1500);

struct Conn {
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    ch: Channel,
    /// Event frames, in arrival order.
    frames: Vec<EventFrame>,
}

impl Conn {
    fn apply(&mut self, out: Output) -> Vec<Event> {
        for e in out.effects {
            self.driver.execute(e);
        }
        out.events
    }

    /// Feed one input; collect event frames; refuse server requests (approvals are off).
    async fn step(&mut self, deadline: Instant) -> R<Vec<Event>> {
        let left = deadline.saturating_duration_since(Instant::now());
        let input = tokio::time::timeout(left, self.rx.recv())
            .await
            .map_err(|_| "timed out waiting for the gateway".to_owned())?
            .ok_or("driver channel closed")?;
        let out = self.ch.handle(self.driver.now(), input);
        let events = self.apply(out);
        for ev in &events {
            match ev {
                Event::GatewayEvent(params) => {
                    if let Ok(frame) = serde_json::from_value::<EventFrame>(params.clone()) {
                        self.frames.push(frame);
                    }
                }
                Event::ServerRequest { id, method, .. } => {
                    let mut out = Output::default();
                    let msg = format!("spike S2 does not answer {method}");
                    self.ch.respond(id, Err(hermes_proto::RpcError::method_not_found(&msg)), &mut out);
                    self.apply(out);
                }
                Event::Disconnected { code, reason, .. } => {
                    return Err(format!("disconnected ({code:?}): {reason}"));
                }
                _ => {}
            }
        }
        Ok(events)
    }

    async fn call(&mut self, method: &str, params: Value, secs: u64) -> R<Value> {
        let mut out = Output::default();
        let now = self.driver.now();
        let id = self
            .ch
            .request(now, method, params, Timeout::After(secs * 1000), &mut out)
            .map_err(|e| format!("{method}: {e}"))?;
        self.apply(out);
        let deadline = Instant::now() + Duration::from_secs(secs + 5);
        loop {
            for ev in self.step(deadline).await? {
                match ev {
                    Event::Response { id: rid, result, .. } if rid == id => {
                        return result.map_err(|e| format!("{method} failed: {} {}", e.code, e.message));
                    }
                    Event::Failed { id: rid, cause, .. } if rid == id => return Err(format!("{method}: {cause:?}")),
                    _ => {}
                }
            }
        }
    }

    /// Pump until `pred` holds for the frames that arrived from index `from` on.
    async fn until(&mut self, from: usize, secs: u64, pred: impl Fn(&[EventFrame]) -> bool) -> R<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !pred(&self.frames[from.min(self.frames.len())..]) {
            self.step(deadline).await?;
        }
        Ok(())
    }

    /// Close from our side and let the driver send the Close.
    fn close(&mut self, reason: &str) {
        let out = self.ch.close(reason);
        self.apply(out);
    }
}

fn identity() -> ClientIdentity {
    ClientIdentity { kind: "desktop".into(), name: "hermes-desktop-rune".into(), version: "0.0.0-s2".into() }
}

async fn connect(url: &str, ticket: Sensitive<String>, conn: ConnId) -> R<(Conn, Duration)> {
    let (tx, rx) = mpsc::unbounded_channel();
    let ch = Channel::new(conn, ChannelConfig::new(Some(identity())));
    let mut c = Conn { driver: Driver::new(tx), rx, ch, frames: Vec::new() };
    let t = Instant::now();
    c.driver.execute(Effect::WsOpen {
        conn,
        url: url.to_owned(),
        subprotocols: vec![GATEWAY_SUBPROTOCOL.into()],
        secret_subprotocols: vec![Sensitive(format!("hermes-gateway-ticket.{}", ticket.0))],
        secret_query: Vec::new(),
        secret_headers: Vec::new(),
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !c.frames.iter().any(|f| f.kind == "gateway.ready") {
        c.step(deadline).await?;
    }
    if c.ch.phase() != Phase::Open {
        return Err("socket not open after gateway.ready".into());
    }
    Ok((c, t.elapsed()))
}

fn ok(name: &str, detail: impl std::fmt::Display) {
    println!("  PASS {name:<38} {detail}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut iso = Isolation::new("hermes-s2", arg("--hermes").map(PathBuf::from));
    println!("S2 gateway (isolated under {})", iso.root.display());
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
    let (found, _) = iso.resolve().await?;
    ok("hermes", found);
    // Mock LLM: 120 words, 30 ms apart (about 3.6 s of streaming per turn).
    iso.start_mock(120, 0.03).await?;
    steps(&iso.hermes).await
}

async fn steps(hermes: &HermesCommand) -> R<()> {
    // 1. attach + tickets.
    let t = Instant::now();
    // Generous: a never-started profile installs its Python dependencies first.
    let att = attach_within(hermes, true, Duration::from_secs(300)).await.map_err(|e| e.to_string())?;
    let endpoint = att.endpoint.clone().ok_or("attach returned no endpoint")?;
    let url = att.ws_url().ok_or("no WebSocket URL")?;
    ok("attach --start", format!("{:.1} s, {url}, stale {}", t.elapsed().as_secs_f64(), att.is_stale()));
    let probe = TicketServer::probe(hermes).await.map_err(|e| format!("tickets --probe: {e}"))?;
    if !probe.purposes.iter().any(|p| p == "interactive") {
        return Err(format!("host does not mint interactive tickets: {:?}", probe.purposes));
    }
    let mut tickets = TicketServer::start(hermes).await.map_err(|e| format!("tickets --serve: {e}"))?;
    if tickets.endpoint.instance_id != endpoint.instance_id {
        return Err("tickets --serve reached a different gateway instance".into());
    }
    let ticket =
        tickets.mint(TicketPurpose::Interactive, None).await.map_err(|e| format!("interactive ticket: {e}"))?;
    ok("tickets probe + serve, host ticket", format!("purposes {}", probe.purposes.join(",")));

    // 2. socket + handshake.
    let (mut c, ready) = connect(&url, ticket, ConnId(1)).await?;
    ok("WebSocket (hermes-gateway-v1) + ready", format!("{} ms", ready.as_millis()));

    // 3. describe, list, create.
    let describe = c.call(<canonical::RuntimeDescribe as Method>::NAME, json!({}), 15).await?;
    let caps = describe.get("capabilities").and_then(Value::as_array).map_or(0, Vec::len);
    serde_json::from_value::<<canonical::RuntimeDescribe as Method>::Result>(describe)
        .map_err(|e| format!("runtime.describe does not fit the generated type: {e}"))?;
    ok("runtime.describe (typed)", format!("{caps} capabilities, server caps {:?}", c.ch.server_caps()));

    let list = c.call("session.list", json!({}), 15).await?;
    let parsed: CanonicalListResult =
        serde_json::from_value(list).map_err(|e| format!("session.list does not fit: {e}"))?;
    ok("session.list (typed)", format!("{} sessions", parsed.sessions.len()));

    let snap = c.call("session.create", json!({"source": "gui", "request_id": "s2-create-1"}), 30).await?;
    let snapshot: CanonicalSnapshot =
        serde_json::from_value(snap.clone()).map_err(|e| format!("session.create does not fit: {e}"))?;
    let sid = snap.get("session_id").and_then(Value::as_str).ok_or("no session_id")?.to_owned();
    ok("session.create (typed)", format!("replay_epoch {}", snapshot.replay_epoch));
    let mine = |f: &EventFrame| f.session_id.as_deref() == Some(sid.as_str());

    // 4. one full turn.
    let t = Instant::now();
    let from = c.frames.len();
    let receipt =
        c.call("prompt.submit", json!({"session_id": sid, "text": "halo", "input_id": "s2-in-1"}), 60).await?;
    let receipt: CanonicalSubmitResult =
        serde_json::from_value(receipt).map_err(|e| format!("prompt.submit does not fit: {e}"))?;
    if !matches!(receipt, CanonicalSubmitResult::AdmissionStatus(_)) {
        return Err(format!("prompt.submit receipt has an unexpected shape: {receipt:?}"));
    }
    c.until(from, 60, |fs| fs.iter().any(|f| mine(f) && f.kind == "message.delta")).await?;
    let first_delta = t.elapsed();
    c.until(from, 120, |fs| fs.iter().any(|f| mine(f) && f.kind == "message.complete")).await?;
    let turn: Vec<&EventFrame> = c.frames[from..].iter().filter(|f| mine(f)).collect();
    let deltas = turn.iter().filter(|f| f.is::<events::MessageDelta>()).count();
    let untyped = turn.iter().filter(|f| f.payload_as::<events::MessageDelta>().is_some_and(|p| p.is_err())).count();
    if untyped > 0 {
        return Err(format!("{untyped} of {deltas} message.delta payloads do not fit the generated type"));
    }
    ok(
        "turn 1: submit -> message.complete",
        format!(
            "first delta {} ms, total {} ms, {deltas} typed deltas",
            first_delta.as_millis(),
            t.elapsed().as_millis()
        ),
    );

    // 5. turn 2, dropped mid-stream, replayed on a new socket.
    let from = c.frames.len();
    c.call("prompt.submit", json!({"session_id": sid, "text": "lagi", "input_id": "s2-in-2"}), 60).await?;
    c.until(from, 60, |fs| fs.iter().filter(|f| mine(f) && f.kind == "message.delta").count() >= DROP_AFTER_DELTAS)
        .await?;
    if c.frames[from..].iter().any(|f| mine(f) && f.kind == "message.complete") {
        return Err("turn 2 finished before the drop; lengthen the mock stream".into());
    }
    let epoch =
        c.frames.iter().rev().filter(|f| mine(f)).find_map(|f| f.replay_epoch.clone()).ok_or("no replay_epoch")?;
    let mut seen: Vec<u64> = c.frames.iter().filter(|f| mine(f)).filter_map(|f| f.seq).collect();
    let last = *seen.iter().max().ok_or("no seq seen")?;
    let deltas_before = c.frames[from..].iter().filter(|f| mine(f) && f.kind == "message.delta").count();
    c.close("spike S2 drops the socket mid-turn");
    drop(c);
    // Stay away long enough for deltas to pile up on the server, as a network blip would.
    tokio::time::sleep(OFFLINE).await;

    let ticket = tickets.mint(TicketPurpose::Interactive, None).await.map_err(|e| format!("second ticket: {e}"))?;
    let t = Instant::now();
    let (mut c2, _) = connect(&url, ticket, ConnId(2)).await?;
    let replay = c2
        .call("session.events.since", json!({"session_id": sid, "last_sequence": last, "replay_epoch": epoch}), 15)
        .await?;
    let replay: CanonicalEventsResult =
        serde_json::from_value(replay).map_err(|e| format!("session.events.since does not fit: {e}"))?;
    if replay.snapshot_required {
        return Err("replay asked for a snapshot (the ring lost the gap)".into());
    }
    let replay_frames: Vec<EventFrame> =
        replay.events.iter().filter_map(|e| serde_json::from_value(serde_json::to_value(e).ok()?).ok()).collect();
    let replayed_deltas = replay_frames.iter().filter(|f| f.kind == "message.delta").count();
    let resume = c2.call("session.resume", json!({"session_id": sid}), 30).await?;
    serde_json::from_value::<<canonical::SessionResume as Method>::Result>(resume)
        .map_err(|e| format!("session.resume does not fit: {e}"))?;
    let reconnect = t.elapsed();
    let completed_in_replay = replay_frames.iter().any(|f| f.kind == "message.complete");
    if !completed_in_replay {
        c2.until(0, 120, |fs| fs.iter().any(|f| mine(f) && f.kind == "message.complete")).await?;
    }
    let live: Vec<u64> = c2.frames.iter().filter(|f| mine(f)).filter_map(|f| f.seq).collect();
    let replayed: Vec<u64> = replay_frames.iter().filter_map(|f| f.seq).collect();
    ok(
        "drop mid-turn, replay, resume",
        format!(
            "{} ms; {deltas_before} deltas before the drop (seq {last}), replayed {} ({replayed_deltas} deltas), \
             live after resume {}",
            reconnect.as_millis(),
            replayed.len(),
            live.len()
        ),
    );

    seen.extend(&replayed);
    seen.extend(&live);
    let unique: BTreeSet<u64> = seen.iter().copied().collect();
    let dupes = seen.len() - unique.len();
    let (lo, hi) = (*unique.first().unwrap_or(&0), *unique.last().unwrap_or(&0));
    let gaps: Vec<u64> = (lo..=hi).filter(|s| !unique.contains(s)).collect();
    if dupes > 0 || !gaps.is_empty() {
        return Err(format!("seq {lo}..={hi}: {dupes} duplicates, gaps {gaps:?}"));
    }
    ok("every seq exactly once", format!("seq {lo}..={hi}, {} events", unique.len()));
    if replayed_deltas == 0 {
        return Err("the replay held no message.delta: nothing was missed while offline".into());
    }
    if live.is_empty() && !completed_in_replay {
        return Err("nothing arrived live after session.resume".into());
    }
    c2.close("done");
    tickets.shutdown().await;
    Ok(())
}
