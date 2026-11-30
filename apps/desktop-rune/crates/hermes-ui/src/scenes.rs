//! Fixture states for scenes, tests and the performance budget.
//!
//! Each fixture drives the real model with real events (a gateway status, the answers to its
//! reads, wire frames), so a scene shows what the app would show for that history, not a
//! hand-built state.

use crate::App;
use hermes_gateway::{GatewayEvent, Status};
use hermes_model::{Command, Connection, Event, ListPage, Tag};
use hermes_wire::EventFrame;
use serde_json::{Value, json};

/// The session every fixture opens.
pub const SESSION: &str = "s-open";

fn epoch(app: &App) -> u64 {
    app.model.epoch()
}

/// Take the commands the model made so far.
fn take(app: &mut App) -> Vec<Command> {
    let out = app.outbox().to_vec();
    app.drain_outbox();
    out
}

/// A listed session.
pub fn listed(id: &str, title: &str, active: f64, running: bool, model: &str) -> Value {
    json!({"session_id": id, "id": id, "title": title, "message_count": 12, "running": running,
        "last_active_at": active, "model": model, "preview": ""})
}

/// A connected app with a list of `n` sessions (the first one running), `SESSION` among them.
pub fn connected(app: &mut App, n: usize, more: bool) {
    app.dispatch(Event::ConnectionsLoaded {
        connections: vec![
            Connection { id: "local".into(), kind: "local".into(), label: "This device".into(), unusable: None },
            Connection { id: "vps".into(), kind: "ssh".into(), label: "VPS".into(), unusable: None },
        ],
        last_used: Some("vps".into()),
    });
    let e = epoch(app);
    app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Status(Status::Ready) });
    let asked = take(app);
    let id_of = |i: usize| if i == 1 { SESSION.to_owned() } else { format!("s-{i}") };
    let title = |i: usize| format!("Session {i}: notes on the gateway");
    // The stored listing never says a session runs; the live feed does (session 0 runs a turn).
    let stored: Vec<Value> =
        (0..n).map(|i| listed(&id_of(i), &title(i), 10_000.0 - i as f64, false, "claude-sonnet")).collect();
    let live: Vec<Value> =
        (0..n.min(1)).map(|i| listed(&id_of(i), &title(i), 10_000.0, true, "claude-sonnet")).collect();
    for command in asked {
        let Command::Call { tag: tag @ Tag::ListSessions { page, .. }, .. } = command else { continue };
        let answer = match page {
            ListPage::Live => json!({"sessions": live, "scope": "live"}),
            _ => json!({"sessions": stored, "scope": "stored", "next_cursor": more.then_some("next")}),
        };
        app.dispatch(Event::Answered { tag, result: Ok(answer) });
    }
    take(app);
}

/// Open `SESSION` with `snapshot` fields laid over a base snapshot.
pub fn open(app: &mut App, messages: Vec<Value>, extra: Value) {
    app.open_session(SESSION);
    let asked = take(app);
    let mut snapshot = json!({"session_id": SESSION, "messages": messages, "revision": 4, "execution_generation": 8,
        "running": false, "last_sequence": 100, "replay_epoch": "e1", "prompts": [],
        "info": {"title": "Notes on the gateway", "model": "claude-sonnet", "provider": "anthropic"}});
    if let (Some(base), Some(extra)) = (snapshot.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    for command in asked {
        if let Command::Call { tag: tag @ Tag::ReadSession { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(snapshot.clone()) });
        }
    }
    // Reading the session asks for how it takes messages while it works: `interrupt`, the
    // desktop's default, unless a scene says otherwise (`busy_mode`).
    busy_mode(app, SESSION, "interrupt");
}

/// The busy-input mode (`interrupt`, `queue` or `steer`) the gateway says `session` has: the
/// answer to the `config.get` that reading it asked.
pub fn busy_mode(app: &mut App, session: &str, mode: &str) {
    take(app);
    let tag = Tag::BusyMode { epoch: epoch(app), session_id: session.to_owned() };
    app.dispatch(Event::Answered { tag, result: Ok(json!({"key": "busy", "value": mode})) });
    take(app);
}

/// A live frame of `SESSION`.
pub fn frame(app: &mut App, kind: &str, admission: &str, payload: Value) {
    let frame: EventFrame = serde_json::from_value(json!({"type": kind, "session_id": SESSION,
        "admission_id": admission, "execution_generation": 8, "payload": payload}))
    .expect("an envelope");
    let e = epoch(app);
    app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Event { frame, replayed: false } });
    take(app);
}

const REPLY: &str = "## Ringkasan\n\nGateway menerima prompt, membangun konteks, lalu menjalankan **turn** agen. \
Setiap langkah melaporkan `tool.start` dan `tool.complete` lewat event stream.\n\n1. Klien memanggil `prompt.submit`.\n\
2. Gateway membalas *receipt*.\n3. Delta mengalir sebagai `message.delta`.\n\n```rust\nfn drain(queue: &Queue) -> bool {\n    \
let batch = queue.drain();\n    !batch.is_empty()\n}\n```\n";

/// `n` stored messages: a prompt, then a Markdown reply of varied length.
pub fn messages(n: usize) -> Vec<Value> {
    let sections: Vec<&str> = REPLY.split("\n\n").collect();
    (0..n)
        .map(|i| {
            if i % 2 == 0 {
                json!({"role": "user", "content": format!("Pertanyaan #{i}: bagaimana gateway menangani reconnect saat laptop tidur?"),
                    "row_id": i})
            } else {
                let take = 1 + (i * 7) % sections.len();
                json!({"role": "assistant", "content": sections[..take].join("\n\n"), "row_id": i})
            }
        })
        .collect()
}

/// An open session with no messages.
pub fn empty_session(app: &mut App) {
    connected(app, 8, false);
    open(app, vec![], json!({}));
}

/// An open session with `n` messages (the performance budget's transcript is 2,000).
pub fn long_session(app: &mut App, n: usize) {
    connected(app, 40, true);
    open(app, messages(n), json!({}));
}

/// A reply streaming in the middle of a sentence, with reasoning above it.
pub fn streaming(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({"running": true, "pending": [{"admission_id": "a1", "status": "started"}]}));
    frame(app, "message.start", "a1", json!({"turn_id": "t1"}));
    frame(
        app,
        "reasoning.delta",
        "a1",
        json!({"text": "Pengguna bertanya tentang reconnect; cek dulu bagaimana driver menangani tidur."}),
    );
    let d = |text: &str, offset: u64| json!({"text": text, "turn_id": "t1", "segment": 0, "offset": offset});
    frame(
        app,
        "message.delta",
        "a1",
        d("Gateway menyimpan kursor `seq` terakhir per sesi, lalu saat sambungan kembali ia ", 0),
    );
    frame(app, "message.delta", "a1", d("meminta `session.events.since` dan melanjutkan dari sana", 82));
}

/// A tool running, one that failed, one finished, and reasoning folded open.
pub fn tools(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(2), json!({"running": true, "pending": [{"admission_id": "a1", "status": "started"}]}));
    frame(app, "message.start", "a1", json!({"turn_id": "t1"}));
    frame(app, "reasoning.delta", "a1", json!({"text": "Jalankan tes dulu, lalu baca log."}));
    frame(
        app,
        "message.delta",
        "a1",
        json!({"text": "Saya jalankan tesnya.", "turn_id": "t1", "segment": 0, "offset": 0}),
    );
    let args = json!({"command": "cargo test -p hermes-model", "cwd": "/work/hermes"});
    frame(
        app,
        "tool.start",
        "a1",
        json!({"tool_call_id": "c1", "tool_name": "terminal", "context": "cargo test", "args": args}),
    );
    frame(
        app,
        "tool.complete",
        "a1",
        json!({"tool_call_id": "c1", "tool_name": "terminal", "args": args,
        "result": "running 61 tests\n...\ntest result: ok. 61 passed", "is_error": false}),
    );
    frame(
        app,
        "tool.start",
        "a1",
        json!({"tool_call_id": "c2", "tool_name": "read_file", "context": "log/gateway.log",
        "args": {"path": "log/gateway.log"}}),
    );
    frame(
        app,
        "tool.complete",
        "a1",
        json!({"tool_call_id": "c2", "tool_name": "read_file", "is_error": true,
        "result": "No such file: log/gateway.log"}),
    );
    frame(
        app,
        "tool.start",
        "a1",
        json!({"tool_call_id": "c3", "tool_name": "web_search", "context": "tokio sleep clock",
        "args": {"query": "tokio sleep clock"}}),
    );
    // The terminal pill and the reasoning are open.
    let session = SESSION.to_owned();
    if let Some(t) = app.active() {
        let ids: Vec<u64> = t.transcript.rows.iter().map(|r| r.id).collect();
        for id in ids {
            app.opened.insert((session.clone(), id));
        }
    }
}

/// Lost events: the session is stale and being read again.
pub fn replay_gap(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(6), json!({}));
    let e = epoch(app);
    app.dispatch(Event::Gateway {
        epoch: e,
        event: GatewayEvent::ReplayGap { session_id: SESSION.to_owned(), truncated: false },
    });
    take(app);
}

/// The model menu open, the catalog read.
pub fn model_picker(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    app.toggle_model_menu();
    let asked = take(app);
    let catalog = json!({"model": "claude-sonnet", "provider": "anthropic", "providers": [
        {"slug": "anthropic", "name": "Anthropic", "models": ["claude-opus", "claude-sonnet", "claude-haiku"], "authenticated": true},
        {"slug": "openrouter", "name": "OpenRouter", "models": ["deepseek-r1", "llama-4-maverick"], "authenticated": true},
        {"slug": "nous", "name": "Nous Portal", "models": ["hermes-4"], "authenticated": false}]});
    for command in asked {
        if let Command::Call { tag: tag @ Tag::ModelOptions { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(catalog.clone()) });
        }
    }
    take(app);
}

/// A guarded model asking to be confirmed.
pub fn model_confirm(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    app.select_model("claude-opus", "anthropic");
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Mutate { .. }, .. } = command {
            let ask = json!({"status": "confirmation_required", "confirm_required": true, "confirm": "token",
                "target_model": "claude-opus", "target_provider": "anthropic",
                "confirm_message": "claude-opus costs about 5x more per token than claude-sonnet.",
                "warnings": [{"kind": "cost", "title": "Higher cost", "message": "5x"},
                             {"kind": "large_context", "title": "This session already has a large context", "message": ""}]});
            app.dispatch(Event::Answered { tag, result: Ok(ask) });
        }
    }
    take(app);
}

/// Open the session `id` (another one) with `messages`, as `open` does `SESSION`.
pub fn open_other(app: &mut App, id: &str, messages: Vec<Value>) {
    app.open_session(id);
    let asked = take(app);
    let snapshot = json!({"session_id": id, "messages": messages, "revision": 2, "execution_generation": 1,
        "running": false, "last_sequence": 5, "replay_epoch": "e1", "prompts": [], "info": {"title": id}});
    for command in asked {
        if let Command::Call { tag: tag @ Tag::ReadSession { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(snapshot.clone()) });
        }
    }
    busy_mode(app, id, "interrupt");
}

/// Put `text` in the open session's field, the caret at its end, as typing it would.
fn type_text(app: &mut App, text: &str) {
    let edit = app.draft_mut();
    edit.replace_text(text);
    edit.anchor = edit.text.len();
    edit.focus = edit.text.len();
    edit.focused = true;
    app.draft_changed();
}

/// Answer the completion the typing asked for.
fn completed(app: &mut App, answer: Value) {
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Complete { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(answer.clone()) });
        }
    }
    take(app);
}

/// An idle session with a message half typed.
pub fn composer(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    type_text(app, "Tolong ringkas bagian reconnect di gateway, lalu bandingkan dengan Electron.");
    take(app);
}

/// A turn running and a message typed: the main button redirects, and Steer is a button of its own.
pub fn composer_busy(app: &mut App) {
    streaming(app);
    type_text(app, "Singkat saja, tanpa kode.");
    take(app);
}

/// `/he` typed, its completions on offer above the caret.
pub fn composer_slash(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    type_text(app, "/he");
    completed(
        app,
        json!({"items": [
            {"text": "help", "display": "/help", "meta": "Show available commands"},
            {"text": "heartbeat", "display": "/heartbeat", "meta": "Check the gateway heartbeat"},
            {"text": "history", "display": "/history", "meta": "Show this session's history"}]}),
    );
}

/// A path being completed in the middle of a message.
pub fn composer_path(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    type_text(app, "Baca @src/");
    completed(
        app,
        json!({"items": [
            {"text": "@file:src/lib.rs", "display": "src/lib.rs", "meta": ""},
            {"text": "@file:src/main.rs", "display": "src/main.rs", "meta": ""},
            {"text": "@folder:src/bin/", "display": "src/bin/", "meta": "dir"}]}),
    );
}

/// Attachments: one staged, one still being read, one the gateway cannot take.
pub fn composer_attachments(app: &mut App) {
    use hermes_model::composer::{AttachItem, Source};
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    let item = |id: &str, source: Source| AttachItem { id: id.into(), source };
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    app.dispatch(Event::Attach {
        session_id: SESSION.into(),
        items: vec![
            item("a1", Source::Bytes { name: "layar-error.png".into(), bytes: png }),
            item("a2", Source::Bytes { name: "dokumen.pdf".into(), bytes: b"%PDF-1.4".to_vec() }),
            item("a3", Source::Path("/Users/me/Desktop/catatan-rapat.txt".into())),
        ],
    });
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Attach { .. }, method: "image.attach_bytes", .. } = command {
            let staged = json!({"attached": true, "path": "/cache/images/up_1.png", "mime": "image/png"});
            app.dispatch(Event::Answered { tag, result: Ok(staged) });
        }
    }
    take(app);
    type_text(app, "Apa yang salah di layar ini?");
    take(app);
}

/// The queue behind a running turn: two waiting prompts (one steerable) and a lost one.
pub fn queue(app: &mut App) {
    connected(app, 12, false);
    let pending = json!([
        {"admission_id": "adm-q", "status": "queued", "text": "Setelah itu, jalankan tesnya", "controls": ["steer", "replace"]},
        {"admission_id": "adm-x", "status": "queued", "text": "Dari jendela lain: ringkas hasilnya", "controls": []},
        {"admission_id": "adm-lost", "status": "unknown", "text": "Turn yang hilang saat restart"}]);
    open(app, messages(4), json!({"running": true, "pending": pending}));
    take(app);
}
