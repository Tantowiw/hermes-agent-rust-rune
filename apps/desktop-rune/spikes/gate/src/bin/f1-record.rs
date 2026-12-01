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
//! Two recordings: the Fase 1/2a flows (`recorded.json`), and with `--part 2b` the families Fase 2b
//! builds on (`recorded-2b.json`: onboarding, setup, profiles, vault, skills, tools, MCP, projects,
//! subagents, usage and the session operations) together with the gateway's HTTP API answers
//! (`recorded-rest.json`, via `--rest-out`: what the Settings pages read).
//!
//! ```text
//! cargo xtask record-fixtures                      # both parts, each into its own fixture
//! cargo run -p spike-gate --bin f1-record -- --out /tmp/recorded.json [--hermes PATH]
//! cargo run -p spike-gate --bin f1-record -- --part 2b --out /tmp/2b.json --rest-out /tmp/rest.json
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
    /// The HTTP API calls made (`--part 2b`): request and what came back.
    rest: Vec<Value>,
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

    /// One HTTP API read through the gateway client (a ticket of its own), kept as it came back.
    async fn get(&mut self, path: &str) -> R<()> {
        use hermes_gateway::RestRequest;
        let (id, out) = self.gw.request(self.driver.now(), RestRequest::get(path));
        let from = self.events.len();
        self.apply(out);
        self.until(from, 70, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Rest { id: i, .. } if *i == id)))
            .await?;
        let result = self.events[from..].iter().find_map(|e| match e {
            GatewayEvent::Rest { id: i, result } if *i == id => Some(result.clone()),
            _ => None,
        });
        let record = match result.ok_or("no REST answer")? {
            Ok(body) => {
                let mut body = body.0;
                if path == "/api/status" {
                    anonymize_status(&mut body);
                }
                json!({"method": "GET", "path": path, "status": 200, "body": body})
            }
            Err(hermes_gateway::RestError::Status { status, body }) => {
                let body = serde_json::from_str::<Value>(&body).unwrap_or(Value::String(body));
                json!({"method": "GET", "path": path, "status": status, "body": body})
            }
            Err(e) => return Err(format!("GET {path}: {e}")),
        };
        println!("  GET {path:<34} {}", record["status"]);
        self.rest.push(record);
        Ok(())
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
        eprintln!(
            "usage: f1-record --out <recorded.json> [--part 2b [--rest-out <recorded-rest.json>]] [--hermes PATH]"
        );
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
    let rest_out = arg("--rest-out").map(PathBuf::from);
    let written = outcome.and_then(|(found, frames, rest)| {
        if let Some(path) = rest_out {
            write_rest(&path, &root, &found, &rest)?;
        }
        write(&out, &root, &found, frames)
    });
    match written {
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

async fn run(iso: &mut Isolation) -> R<(String, Vec<(&'static str, String)>, Vec<Value>)> {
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
        rest: Vec::new(),
    };
    let out = r.gw.start(r.driver.now());
    r.apply(out);
    r.until(0, 300, |evs| evs.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready)))).await?;
    if arg("--part").as_deref() == Some("2b") {
        scenario_2b(&mut r, &iso.home()).await?;
    } else {
        scenario(&mut r, &iso.home()).await?;
    }
    let out = r.gw.stop(r.driver.now());
    r.apply(out);
    Ok((found, r.frames, r.rest))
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

/// What Fase 2b reads and writes, as the pages will: every call is answered by the real gateway
/// (an error answer is recorded as well). Nothing here needs a password or a real credential:
/// `vault.add`, `vault.unlock`, `vault.preview.fill`, `mcp.servers.set_api_key` and the MCP OAuth
/// flow are left to the prompts that build their cards (the recording test lists them).
async fn scenario_2b(r: &mut Run, home: &std::path::Path) -> R<()> {
    // The Settings pages' reads over HTTP.
    for path in [
        "/api/status",
        "/api/config",
        "/api/config/defaults",
        "/api/config/schema",
        "/api/env",
        "/api/model/info",
        "/api/model/options",
        "/api/providers/oauth",
        "/api/providers/custom-endpoints",
        "/api/delegation/routing",
        "/api/skills",
        "/api/tools/toolsets",
        "/api/mcp/servers",
        "/api/mcp/catalog",
        "/api/profiles",
    ] {
        r.get(path).await?;
    }

    // A session with one answered turn, for the session operations.
    r.call("runtime.describe", json!({})).await?.ok();
    let snap = r.call("session.create", json!({"source": "gui", "request_id": "rec2b-create", "cwd": home})).await??;
    let sid = snap.get("session_id").and_then(Value::as_str).ok_or("no session_id")?.to_owned();
    r.gw.watch(&sid, None, None);
    r.turn(&sid, "[pikir] halo", "rec2b-in-1", false).await?;
    r.turn(&sid, "[pikir] sekali lagi", "rec2b-in-2", false).await?;

    // Onboarding and setup.
    r.call("onboarding.state", json!({"assume_fresh": true})).await?.ok();
    r.call("setup.status", json!({})).await?.ok();
    r.call("setup.runtime_check", json!({})).await?.ok();

    // Profiles.
    r.call("profiles.describe", json!({})).await?.ok();
    r.call("profiles.create", json!({"name": "rec-kerja", "description": "profil rekaman"})).await?.ok();
    r.call("profiles.describe", json!({"name": "rec-kerja"})).await?.ok();
    r.call("profiles.configure", json!({"name": "rec-kerja", "description": "profil rekaman, diubah"})).await?.ok();

    // Capabilities: vault (read-only), skills, tools, MCP.
    r.call("vault.sources", json!({})).await?.ok();
    r.call("vault.list", json!({})).await?.ok();
    r.call("vault.lock", json!({})).await?.ok();
    r.call("skills.manage", json!({"action": "list"})).await?.ok();
    r.call("skills.reload", json!({"session_id": sid})).await?.ok();
    r.call("toolsets.list", json!({"session_id": sid})).await?.ok();
    r.call("tools.list", json!({"session_id": sid})).await?.ok();
    r.call("tools.show", json!({"session_id": sid})).await?.ok();
    // Without `session_id`: the legacy handlers do not know the authority's sessions.
    r.call("tools.configure", json!({"action": "disable", "names": ["rec-tidak-ada"]})).await?.ok();
    r.call("mcp.catalog", json!({})).await?.ok();
    r.call("mcp.servers.list", json!({})).await?.ok();
    r.call("mcp.servers.add", json!({"name": "rec-stdio", "config": {"command": "false", "args": []}})).await?.ok();
    r.call("mcp.servers.list", json!({})).await?.ok();
    r.call("mcp.servers.status", json!({})).await?.ok();
    r.call("mcp.servers.test", json!({"name": "rec-stdio"})).await?.ok();
    r.call("mcp.servers.remove", json!({"name": "rec-stdio"})).await?.ok();

    // Projects, over a folder of the isolated home.
    let folder = home.join("proyek-rekaman");
    std::fs::create_dir_all(folder.join("sub")).map_err(|e| e.to_string())?;
    let created = r.call("projects.create", json!({"name": "Rekaman", "folders": [folder]})).await?.ok();
    let id = created
        .as_ref()
        .and_then(|c| c.pointer("/project/id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default();
    r.call("projects.list", json!({})).await?.ok();
    r.call("projects.get", json!({"id": id})).await?.ok();
    r.call("projects.update", json!({"id": id, "description": "diubah"})).await?.ok();
    r.call("projects.add_folder", json!({"id": id, "path": folder.join("sub")})).await?.ok();
    r.call("projects.set_primary", json!({"id": id, "path": folder.join("sub")})).await?.ok();
    r.call("projects.remove_folder", json!({"id": id, "path": folder.join("sub")})).await?.ok();
    r.call("projects.set_active", json!({"id": id})).await?.ok();
    r.call("projects.tree", json!({})).await?.ok();
    r.call("projects.for_cwd", json!({"cwd": folder})).await?.ok();
    r.call("projects.project_sessions", json!({"project_id": id})).await?.ok();
    r.call("projects.discover_repos", json!({"scan": false})).await?.ok();
    r.call("projects.record_repos", json!({"repos": []})).await?.ok();
    r.call("project.facts", json!({"cwd": folder})).await?.ok();
    r.call("projects.archive", json!({"id": id})).await?.ok();
    r.call("projects.archive", json!({"id": id, "restore": true})).await?.ok();
    r.call("projects.delete", json!({"id": id})).await?.ok();

    // Subagents (none run: the calls and their answers), usage and insights.
    r.call("subagent.list", json!({"session_id": sid})).await?.ok();
    r.call("subagent.roster", json!({})).await?.ok();
    r.call("subagent.tail", json!({"session_id": sid, "subagent_id": "rec-tidak-ada"})).await?.ok();
    r.call("subagent.steer", json!({"session_id": sid, "subagent_id": "rec-tidak-ada", "text": "arah"})).await?.ok();
    r.call("subagent.interrupt", json!({"session_id": sid, "subagent_id": "rec-tidak-ada"})).await?.ok();
    r.call("usage.bars", json!({})).await?.ok();
    r.call("insights.get", json!({"days": 7})).await?.ok();
    r.call("session.account_usage", json!({"session_id": sid})).await?.ok();

    // Session operations: the authority serves them as `session.mutate` operations (the legacy
    // names are answered -32601: recorded as such, so the allowlist keeps them out).
    r.call("session.context_breakdown", json!({"session_id": sid})).await?.ok();
    for legacy in ["session.branch", "session.branch_whole", "session.compress", "session.cwd.set"] {
        r.call(legacy, json!({"session_id": sid, "cwd": home})).await?.ok();
    }
    let moved = home.join("proyek-rekaman").join("sub");
    r.call("session.workspace.move", json!({"session_key": sid, "cwd": home})).await?.ok();
    mutate(r, &sid, "branch", json!({})).await?;
    mutate(r, &sid, "compress", json!({"focus": "halo"})).await?;
    mutate(r, &sid, "workspace", json!({"cwd": moved})).await?;
    // Rewind to the first user message of the transcript.
    let rows = r.call("session.transcript", json!({"session_id": sid, "limit": 50})).await?.ok().unwrap_or_default();
    let first_user = rows
        .get("rows")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|row| row["role"] == "user"))
        .and_then(|row| row.get("row_id"))
        .cloned();
    if let Some(target) = first_user {
        mutate(r, &sid, "rewind", json!({"target_message_id": target})).await?;
    }

    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle {
        if r.step(settle).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// One `session.mutate` as the desktop sends it: the session's current revision and execution
/// generation fence it, and it carries a request id of its own.
async fn mutate(r: &mut Run, sid: &str, operation: &str, payload: Value) -> R<()> {
    // The snapshot a resume answers carries both fences.
    let snapshot =
        r.call("session.resume", json!({"session_id": sid, "source": "gui"})).await?.ok().unwrap_or_default();
    let revision = snapshot.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let generation = snapshot.get("execution_generation").and_then(Value::as_i64).unwrap_or_else(|| r.generation(sid));
    r.call(
        "session.mutate",
        json!({"session_id": sid, "operation": operation, "payload": payload, "expected_revision": revision,
            "expected_generation": generation, "request_id": format!("rec2b-{operation}")}),
    )
    .await?
    .ok();
    Ok(())
}

/// The HTTP API answers, scrubbed like the frames.
fn write_rest(out: &std::path::Path, root: &std::path::Path, found: &str, rest: &[Value]) -> R<()> {
    let records: Vec<Value> = rest
        .iter()
        .map(|r| serde_json::from_str(&scrub(&r.to_string(), root)).map_err(|e| format!("a REST record: {e}")))
        .collect::<R<_>>()?;
    let doc = json!({"format": 1, "recorded_by": "cargo xtask record-fixtures (spikes/gate/src/bin/f1-record.rs --part 2b)",
        "hermes": found, "requests": records});
    // One request per line, as the frames are: a re-recording diffs readably.
    let head = json!({"format": 1, "recorded_by": doc["recorded_by"], "hermes": doc["hermes"]}).to_string();
    let lines: Vec<String> = records.iter().map(|r| format!("  {r}")).collect();
    let text = format!("{},\n\"requests\": [\n{}\n]}}", &head[..head.len() - 1], lines.join(",\n"));
    serde_json::from_str::<Value>(&text).map_err(|e| format!("the REST fixture is not JSON: {e}"))?;
    if text.contains(root.to_string_lossy().as_ref()) {
        return Err("a temporary path survived the scrub in the REST recording".into());
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| h.len() > 1)
        && text.contains(home.to_string_lossy().as_ref())
    {
        return Err("the user's home directory appears in the REST recording".into());
    }
    std::fs::write(out, format!("{text}\n")).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("  wrote {} REST answers to {}", records.len(), out.display());
    Ok(())
}

/// Replace this run's temporary paths (and the mock's key and port) so the fixture names nothing
/// local and a re-recording differs only where the gateway did.
fn scrub(text: &str, root: &std::path::Path) -> String {
    let root = root.to_string_lossy();
    let json_root = serde_json::to_string(root.as_ref()).unwrap_or_default();
    let json_root = json_root.trim_matches('"');
    let text = text.replace(&format!("/private{json_root}"), "$ROOT").replace(json_root, "$ROOT");
    ephemeral_ports(&text.replace("s2-mock-key", "$KEY"))
}

/// `127.0.0.1:<port>` with an ephemeral port (the mock LLM's, chosen per run) as `127.0.0.1:$PORT`.
fn ephemeral_ports(text: &str) -> String {
    const HOST: &str = "127.0.0.1:";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(HOST) {
        let (head, tail) = rest.split_at(at + HOST.len());
        out.push_str(head);
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        match tail[..digits].parse::<u32>() {
            Ok(port) if port >= 49152 => out.push_str("$PORT"),
            _ => out.push_str(&tail[..digits]),
        }
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

/// What `/api/status` says about this machine and this run, fixed so the recording carries no fact
/// of the recording host (disk space, process id, install id, boot and update times).
fn anonymize_status(body: &mut Value) {
    let Some(status) = body.as_object_mut() else { return };
    let epoch = json!("1970-01-01T00:00:00+00:00");
    if status.contains_key("gateway_updated_at") {
        status.insert("gateway_updated_at".into(), epoch.clone());
    }
    if status.contains_key("gateway_pid") {
        status.insert("gateway_pid".into(), json!(0));
    }
    if status.contains_key("install_id") {
        status.insert("install_id".into(), json!("$INSTALL_ID"));
    }
    if let Some(disk) = status.get_mut("disk").and_then(Value::as_object_mut) {
        for key in ["total_mb", "free_mb"] {
            if disk.contains_key(key) {
                disk.insert(key.into(), json!(0));
            }
        }
        if disk.contains_key("used_percent") {
            disk.insert("used_percent".into(), json!(0.0));
        }
    }
    if let Some(memory) = status.get_mut("memory").and_then(Value::as_object_mut)
        && memory.contains_key("boot_id")
    {
        memory.insert("boot_id".into(), epoch);
    }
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
