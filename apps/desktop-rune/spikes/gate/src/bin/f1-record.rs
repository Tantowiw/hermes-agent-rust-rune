//! Fase 0 step 5c, `record-fixtures`: real frames from an isolated gateway, as round-trip
//! fixtures for `hermes-wire` (`crates/hermes-wire/tests/fixtures/recorded.json`, checked by
//! `crates/hermes-wire/tests/recorded.rs`).
//!
//! The gateway is the installed Hermes, isolated as the other spikes run it ([`Isolation`]: a
//! temporary `HERMES_HOME` and `HOME`, a cleared environment), with the mock LLM in its scripted
//! mode: a marker in a prompt picks reasoning, a tool call, a dangerous command (approvals
//! `manual`) or a clarify question. Every frame the socket carries both ways is kept, in order,
//! as the wire had it; only the run's temporary paths are replaced by `$ROOT`.
//!
//! ```text
//! cargo xtask record-fixtures                      # = this binary with --out <the fixture>
//! cargo run -p spike-gate --bin f1-record -- --out /tmp/recorded.json [--hermes PATH]
//! ```

use hermes_gateway::{CallId, Gateway, GatewayConfig, GatewayEvent, Output, Status};
use hermes_native::Driver;
use hermes_platform::{Effect, Input};
use hermes_proto::{ChannelConfig, ClientIdentity, Timeout};
use serde_json::{Value, json};
use spike_gate::isolation::{Isolation, arg};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

/// A 1x1 PNG.
const PNG_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
/// A one-page PDF saying "Halo PDF" (with a correct xref table).
const PDF_MINIMAL: &str = "JVBERi0xLjQKMSAwIG9iago8PC9UeXBlL0NhdGFsb2cvUGFnZXMgMiAwIFI+PgplbmRvYmoKMiAwIG9iago8PC9UeXBlL1BhZ2VzL0tpZHNbMyAwIFJdL0NvdW50IDE+PgplbmRvYmoKMyAwIG9iago8PC9UeXBlL1BhZ2UvUGFyZW50IDIgMCBSL01lZGlhQm94WzAgMCAyMDAgMjAwXS9Db250ZW50cyA0IDAgUi9SZXNvdXJjZXM8PC9Gb250PDwvRjEgNSAwIFI+Pj4+Pj4KZW5kb2JqCjQgMCBvYmoKPDwvTGVuZ3RoIDM5Pj4Kc3RyZWFtCkJUIC9GMSAyNCBUZiAyMCAxMDAgVGQgKEhhbG8gUERGKSBUaiBFVAplbmRzdHJlYW0KZW5kb2JqCjUgMCBvYmoKPDwvVHlwZS9Gb250L1N1YnR5cGUvVHlwZTEvQmFzZUZvbnQvSGVsdmV0aWNhPj4KZW5kb2JqCnhyZWYKMCA2CjAwMDAwMDAwMDAgNjU1MzUgZiAKMDAwMDAwMDAwOSAwMDAwMCBuIAowMDAwMDAwMDU0IDAwMDAwIG4gCjAwMDAwMDAxMDUgMDAwMDAgbiAKMDAwMDAwMDIxNyAwMDAwMCBuIAowMDAwMDAwMzA0IDAwMDAwIG4gCnRyYWlsZXIKPDwvU2l6ZSA2L1Jvb3QgMSAwIFI+PgpzdGFydHhyZWYKMzY3CiUlRU9GCg==";

/// Standard base64 (no padding errors expected: the inputs are this file's constants).
fn base64_decode(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let clean: Vec<u8> = text.bytes().filter(|c| *c != b'=').map(value).collect();
    clean
        .chunks(4)
        .flat_map(|q| {
            let n = q.iter().fold(0u32, |acc, v| (acc << 6) | u32::from(*v)) << (6 * (4 - q.len()));
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            bytes.into_iter().take(q.len().saturating_sub(1))
        })
        .collect()
}

struct Run {
    gw: Gateway,
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    events: Vec<GatewayEvent>,
    /// Every frame, in wire order: `("in" | "out", text)`.
    frames: Vec<(&'static str, String)>,
}

impl Run {
    fn apply(&mut self, out: Output) {
        for effect in out.effects {
            if let Effect::WsSendText { text, .. } = &effect {
                self.frames.push(("out", text.0.clone()));
            }
            self.driver.execute(effect);
        }
        self.events.extend(out.events);
    }

    async fn step(&mut self, deadline: Instant) -> R<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let input = tokio::time::timeout(left, self.rx.recv())
            .await
            .map_err(|_| {
                let tail: Vec<String> = self
                    .events
                    .iter()
                    .rev()
                    .take(12)
                    .map(|e| match e {
                        GatewayEvent::Event { frame, .. } => format!("{}#{:?}", frame.kind, frame.seq),
                        other => format!("{:.60}", format!("{other:?}")),
                    })
                    .collect();
                format!("timed out (status {:?}); last events: {tail:?}", self.gw.status())
            })?
            .ok_or("driver channel closed")?;
        if let Input::WsText { text, .. } = &input {
            self.frames.push(("in", text.0.clone()));
        }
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

    /// Call `method`; its result, or the error as text (recorded either way).
    async fn call(&mut self, method: &str, params: Value) -> R<Result<Value, String>> {
        let (id, out) = self.gw.call(self.driver.now(), method, params, Timeout::After(60_000));
        let from = self.events.len();
        self.apply(out);
        let answered = |evs: &[GatewayEvent], id: CallId| {
            evs.iter().any(
                |e| matches!(e, GatewayEvent::Response { id: i, .. } | GatewayEvent::Failed { id: i, .. } if *i == id),
            )
        };
        self.until(from, 70, |evs| answered(evs, id)).await?;
        for e in &self.events[from..] {
            match e {
                GatewayEvent::Response { id: i, result, .. } if *i == id => {
                    let answer = result.clone().map_err(|e| format!("{} {}", e.code, e.message));
                    println!(
                        "  {method:<24} {}",
                        answer.as_ref().map_or_else(|e| format!("error {e}"), |_| "ok".into())
                    );
                    return Ok(answer);
                }
                GatewayEvent::Failed { id: i, failure, .. } if *i == id => {
                    return Err(format!("{method}: {failure:?}"));
                }
                _ => {}
            }
        }
        Err(format!("{method}: no answer"))
    }

    /// The latest frame of `sid` of kind `kind` after `from`.
    fn frame(&self, from: usize, sid: &str, kind: &str) -> Option<hermes_wire::EventFrame> {
        self.events[from..].iter().rev().find_map(|e| match e {
            GatewayEvent::Event { frame, .. } if frame.session_id.as_deref() == Some(sid) && frame.kind == kind => {
                Some(frame.clone())
            }
            _ => None,
        })
    }

    fn generation(&self, sid: &str) -> i64 {
        self.events
            .iter()
            .rev()
            .find_map(|e| match e {
                GatewayEvent::Event { frame, .. } if frame.session_id.as_deref() == Some(sid) => {
                    frame.execution_generation
                }
                _ => None,
            })
            .unwrap_or(0)
    }

    /// Submit `text` and wait for its turn to end (`message.complete`, or `error` for a turn the
    /// provider refused), answering what it asks, or with `interrupt`, interrupting the turn at
    /// its first approval prompt instead.
    async fn turn(&mut self, sid: &str, text: &str, input_id: &str, interrupt: bool) -> R<Value> {
        let from = self.events.len();
        let submitted =
            self.call("prompt.submit", json!({"session_id": sid, "text": text, "input_id": input_id})).await??;
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut answered = std::collections::BTreeSet::new();
        while self.frame(from, sid, "message.complete").is_none() && self.frame(from, sid, "error").is_none() {
            self.step(deadline).await?;
            if interrupt && let Some(prompt) = self.frame(from, sid, "approval.request") {
                if answered.insert("interrupted".to_owned()) {
                    let generation = prompt.execution_generation.unwrap_or_else(|| self.generation(sid));
                    self.call("session.interrupt", json!({"session_id": sid, "execution_generation": generation}))
                        .await?
                        .ok();
                }
                continue;
            }
            self.answer_prompts(from, sid, &mut answered).await?;
        }
        Ok(submitted)
    }

    /// Answer the turn's approval and clarify prompts (an event the client answers with a
    /// method, or a server request answered in place).
    async fn answer_prompts(
        &mut self,
        from: usize,
        sid: &str,
        answered: &mut std::collections::BTreeSet<String>,
    ) -> R<()> {
        let pending: Vec<GatewayEvent> = self.events[from..]
            .iter()
            .filter(|e| match e {
                GatewayEvent::ServerRequest { .. } => true,
                GatewayEvent::Event { frame, .. } => {
                    frame.kind == "approval.request" || frame.kind == "clarify.request"
                }
                _ => false,
            })
            .cloned()
            .collect();
        for e in pending {
            match e {
                GatewayEvent::ServerRequest { id, method, .. } => {
                    let key = format!("req:{id:?}");
                    if !answered.insert(key) {
                        continue;
                    }
                    let result = match method.as_str() {
                        "approval" => Ok(json!({"choice": "deny", "reason": "fixture recorder"})),
                        "clarify" => Ok(json!({"answers": {"0": "biru"}, "outcome": "submitted"})),
                        other => {
                            Err(hermes_proto::RpcError::method_not_found(&format!("recorder does not answer {other}")))
                        }
                    };
                    let (_, out) = self.gw.respond(&id, result);
                    self.apply(out);
                }
                GatewayEvent::Event { frame, .. } => {
                    let prompt_id = frame
                        .payload
                        .get("prompt_id")
                        .or_else(|| frame.payload.get("request_id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if !answered.insert(format!("{}:{prompt_id}", frame.kind)) {
                        continue;
                    }
                    let generation = frame.execution_generation.unwrap_or_else(|| self.generation(sid));
                    if frame.kind == "approval.request" {
                        self.call("approval.respond", json!({"session_id": sid, "prompt_id": prompt_id, "choice": "deny", "execution_generation": generation})).await?.ok();
                    } else {
                        let question = frame
                            .payload
                            .pointer("/questions/0/id")
                            .or_else(|| frame.payload.get("question_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("0")
                            .to_owned();
                        self.call(
                            "clarify.lock",
                            json!({"request_id": prompt_id, "question_id": question, "answer": "biru"}),
                        )
                        .await?
                        .ok();
                        self.call("clarify.respond", json!({"session_id": sid, "prompt_id": prompt_id, "answer": "biru", "execution_generation": generation})).await?.ok();
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let Some(out) = arg("--out").map(PathBuf::from) else {
        eprintln!("usage: f1-record --out <recorded.json> [--hermes PATH]");
        std::process::exit(2);
    };
    let mut iso = Isolation::new("hermes-record", arg("--hermes").map(PathBuf::from));
    println!("record-fixtures (isolated under {})", iso.root.display());
    let outcome = tokio::select! {
        r = run(&mut iso) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    let root = iso.root.clone();
    iso.cleanup();
    match outcome.and_then(|(found, frames)| write(&out, &root, &found, frames)) {
        Ok(summary) => {
            println!("{summary}");
            std::process::exit(0);
        }
        Err(e) => {
            println!("  FAIL {e}");
            std::process::exit(1);
        }
    }
}

async fn run(iso: &mut Isolation) -> R<(String, Vec<(&'static str, String)>)> {
    let (_, facts) = iso.resolve().await?;
    let version = iso
        .hermes
        .command(["--version"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let found = String::from_utf8_lossy(&version.stdout).lines().next().unwrap_or_default().trim().to_owned();
    println!("  hermes {found}");
    iso.start_scripted_mock(0.005).await?;
    let (tx, rx) = mpsc::unbounded_channel();
    let driver = match facts {
        Some(facts) => Driver::new(tx).with_local(iso.hermes.clone(), facts),
        None => Driver::new(tx).with_discovery(iso.hermes.clone()),
    };
    let identity =
        ClientIdentity { kind: "desktop".into(), name: "hermes-desktop-rune".into(), version: "0.0.0-record".into() };
    let mut r = Run {
        gw: Gateway::new(GatewayConfig::new(ChannelConfig::new(Some(identity)))),
        driver,
        rx,
        events: Vec::new(),
        frames: Vec::new(),
    };
    let out = r.gw.start(r.driver.now());
    r.apply(out);
    r.until(0, 300, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready)))).await?;
    scenario(&mut r, &iso.home()).await?;
    let out = r.gw.stop(r.driver.now());
    r.apply(out);
    Ok((found, r.frames))
}

async fn scenario(r: &mut Run, home: &std::path::Path) -> R<()> {
    // Connection-level reads.
    r.call("runtime.describe", json!({})).await?.ok();
    r.call("profiles.list", json!({"include_sessions": true})).await?.ok();
    r.call("session.list", json!({})).await?.ok();
    r.call("config.get", json!({"key": "skin"})).await?.ok();
    r.call("model.options", json!({})).await?.ok();
    r.call("commands.catalog", json!({})).await?.ok();
    r.call("complete.slash", json!({"text": "/he"})).await?.ok();

    // A session, watched, and its turns.
    // Rooted in the isolated home, whose entries (`config.yaml`, `logs/`, ...) path completion lists.
    let snap = r.call("session.create", json!({"source": "gui", "request_id": "rec-create", "cwd": home})).await??;
    let sid = snap.get("session_id").and_then(Value::as_str).ok_or("no session_id")?.to_owned();
    r.gw.watch(&sid, None, None);
    r.call("session.info", json!({"session_id": sid})).await?.ok();
    r.call("config.get", json!({"key": "reasoning", "session_id": sid})).await?.ok();
    r.call("config.get", json!({"key": "busy", "session_id": sid})).await?.ok();
    r.call("complete.path", json!({"word": "./", "session_id": sid})).await?.ok();
    // Attachments, as the composer sends them: bytes for any gateway, a path for a local one.
    std::fs::write(home.join("titik.png"), base64_decode(PNG_1X1)).map_err(|e| e.to_string())?;
    std::fs::write(home.join("catatan.txt"), "catatan untuk fixture\n").map_err(|e| e.to_string())?;
    r.call("image.attach_bytes", json!({"session_id": sid, "filename": "titik.png", "content_base64": PNG_1X1}))
        .await?
        .ok();
    r.call("image.attach", json!({"session_id": sid, "path": home.join("titik.png")})).await?.ok();
    r.call("file.attach", json!({"session_id": sid, "path": home.join("catatan.txt")})).await?.ok();
    r.call("pdf.attach", json!({"session_id": sid, "filename": "halo.pdf", "content_base64": PDF_MINIMAL})).await?.ok();
    r.call("config.set", json!({"key": "show_reasoning", "value": true, "session_id": sid})).await?.ok();

    let submitted = r.turn(&sid, "[pikir] halo", "rec-in-1", false).await?;
    if let Some(admission) = submitted.get("admission_id").and_then(Value::as_str) {
        r.call("prompt.receipt", json!({"session_id": sid, "admission_id": admission, "include_result": true}))
            .await?
            .ok();
        let generation = r.generation(&sid);
        r.call(
            "prompt.resolve_unknown",
            json!({"session_id": sid, "admission_id": admission, "execution_generation": generation}),
        )
        .await?
        .ok();
    }
    r.turn(&sid, "[todo] catat langkahnya", "rec-in-2", false).await?;
    r.turn(&sid, "[terminal] jalankan perintahnya", "rec-in-3", false).await?;
    r.turn(&sid, "[bahaya] hapus folder itu", "rec-in-4", false).await?;
    r.turn(&sid, "[bahaya] hapus lagi, lalu batal", "rec-in-4b", true).await?;
    r.turn(&sid, "[tanya] pilih warna", "rec-in-5", false).await?;
    r.turn(&sid, "[galat] coba", "rec-in-5b", false).await?;

    // A long turn: steer it, queue another behind it and cancel that, then interrupt.
    let from = r.events.len();
    r.call("prompt.submit", json!({"session_id": sid, "text": "[panjang] cerita", "input_id": "rec-in-6"})).await??;
    r.until(from, 60, |evs| {
        evs.iter().filter(|e| matches!(e, GatewayEvent::Event { frame, .. } if frame.kind == "message.delta")).count()
            >= 1
    })
    .await?;
    let generation = r.generation(&sid);
    r.call("session.steer", json!({"session_id": sid, "text": "lebih singkat", "execution_generation": generation}))
        .await?
        .ok();
    let queued = r.call("prompt.submit", json!({"session_id": sid, "text": "antre", "input_id": "rec-in-7"})).await?;
    if let Some(admission) = queued.ok().as_ref().and_then(|q| q.get("admission_id")).and_then(Value::as_str) {
        r.call("prompt.cancel", json!({"session_id": sid, "admission_id": admission})).await?.ok();
    }
    r.call("session.interrupt", json!({"session_id": sid, "execution_generation": generation})).await?.ok();
    r.until(from, 60, |evs| {
        evs.iter().any(|e| matches!(e, GatewayEvent::Event { frame, .. } if frame.kind == "message.complete"))
    })
    .await?;

    r.call("session.title", json!({"session_id": sid})).await?.ok();
    // Reads of what happened, a rename, then resume and detach.
    // From the start (past the replay window: a snapshot is required), then from a recent seq.
    r.call("session.events.since", json!({"session_id": sid, "last_sequence": 0})).await?.ok();
    let (latest, epoch) = r
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            GatewayEvent::Event { frame, .. } if frame.session_id.as_deref() == Some(sid.as_str()) => {
                Some((frame.seq?, frame.replay_epoch.clone()?))
            }
            _ => None,
        })
        .unwrap_or_default();
    r.call(
        "session.events.since",
        json!({"session_id": sid, "last_sequence": latest.saturating_sub(12), "replay_epoch": epoch}),
    )
    .await?
    .ok();
    // The list once the session has rows.
    r.call("session.list", json!({})).await?.ok();
    r.call("session.transcript", json!({"session_id": sid, "limit": 50})).await?.ok();
    let info = r.call("session.info", json!({"session_id": sid})).await?.ok().unwrap_or_default();
    let mut revision =
        info.pointer("/revision").or_else(|| info.pointer("/session/revision")).and_then(Value::as_i64).unwrap_or(0);
    for attempt in 0..2 {
        let renamed = r.call("session.mutate", json!({"session_id": sid, "operation": "rename", "payload": {"title": "Rekaman fixture"}, "expected_revision": revision, "request_id": format!("rec-rename-{attempt}")})).await?;
        match renamed {
            // A conflict names the current revision: the client's retry.
            Err(e) if e.contains("revision_conflict") => {
                revision = r
                    .events
                    .iter()
                    .rev()
                    .find_map(|e| match e {
                        GatewayEvent::Response { result: Err(err), .. } => err.data.as_ref()?.get("revision")?.as_i64(),
                        _ => None,
                    })
                    .unwrap_or(revision);
            }
            _ => break,
        }
    }
    let resumed = r.call("session.resume", json!({"session_id": sid, "source": "gui"})).await?;
    if let Some(sub) = resumed.ok().as_ref().and_then(|s| s.get("subscription_id")).and_then(Value::as_str) {
        r.call("session.detach", json!({"session_id": sid, "subscription_id": sub})).await?.ok();
    }
    // Let the last events land.
    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle {
        if r.step(settle).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// Replace this run's temporary paths (and the mock's key) so the fixture names nothing local.
fn scrub(text: &str, root: &std::path::Path) -> String {
    let root = root.to_string_lossy();
    let json_root = serde_json::to_string(root.as_ref()).unwrap_or_default();
    let json_root = json_root.trim_matches('"');
    text.replace(&format!("/private{json_root}"), "$ROOT").replace(json_root, "$ROOT").replace("s2-mock-key", "$KEY")
}

fn write(out: &std::path::Path, root: &std::path::Path, found: &str, frames: Vec<(&'static str, String)>) -> R<String> {
    // One frame per line: diffs of a re-recording stay readable.
    let mut lines = Vec::new();
    for (dir, text) in &frames {
        let frame: Value = serde_json::from_str(&scrub(text, root)).map_err(|e| format!("a frame is not JSON: {e}"))?;
        lines.push(format!("  {}", json!({"dir": dir, "frame": frame})));
    }
    let head = json!({"format": 1, "recorded_by": "cargo xtask record-fixtures (spikes/gate/src/bin/f1-record.rs)", "hermes": found});
    let head = head.to_string();
    let text = format!("{},\n\"frames\": [\n{}\n]}}\n", &head[..head.len() - 1], lines.join(",\n"));
    serde_json::from_str::<Value>(&text).map_err(|e| format!("the fixture is not JSON: {e}"))?;
    if text.contains(root.to_string_lossy().as_ref()) {
        return Err("a temporary path survived the scrub".into());
    }
    // Nothing of the user's own: their home directory (and so their name) never appears.
    if let Some(home) = std::env::var_os("HOME").filter(|h| h.len() > 1)
        && text.contains(home.to_string_lossy().as_ref())
    {
        return Err("the user's home directory appears in the recording".into());
    }
    std::fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(format!("  wrote {} frames to {}", frames.len(), out.display()))
}
