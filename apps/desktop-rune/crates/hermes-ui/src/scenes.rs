//! Fixture states for scenes, tests and the performance budget.
//!
//! Each fixture drives the real model with real events (a gateway status, the answers to its
//! reads, wire frames), so a scene shows what the app would show for that history, not a
//! hand-built state.

use crate::App;
use hermes_gateway::{GatewayEvent, Status};
use hermes_model::{Command, Connection, Event, ListPage, Tag, Text};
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
            Connection {
                id: "local".into(),
                kind: "local".into(),
                label: hermes_text::msg!("connection.this_device").into(),
                unusable: None,
            },
            Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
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

/// A newer version, with its download page on offer.
pub fn update_available(app: &mut App) {
    connected(app, 12, false);
    app.dispatch(Event::CheckUpdate);
    let update = hermes_model::Update {
        current: "0.1.0".into(),
        latest: "0.2.0".into(),
        newer: true,
        page: "https://github.com/Tantowiw/hermes-agent-rust-rune/releases/tag/desktop-rune-v0.2.0".into(),
    };
    app.dispatch(Event::UpdateChecked { result: Ok(update) });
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

/// A server request of `SESSION` (or of no session when `session` is empty), as the gateway sends it.
fn server_request(app: &mut App, id: &str, method: &str, params: Value) {
    let e = epoch(app);
    let event = GatewayEvent::ServerRequest { id: id.into(), method: method.into(), params, replayed: false };
    app.dispatch(Event::Gateway { epoch: e, event });
    take(app);
}

/// A turn that stops to ask whether a command may run.
pub fn approval(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({"running": true, "pending": [{"admission_id": "a1", "status": "started"}]}));
    frame(app, "message.start", "a1", json!({"turn_id": "t1"}));
    frame(
        app,
        "approval.request",
        "a1",
        json!({"kind": "approval", "prompt_id": "ap1", "execution_generation": 8,
            "command": "rm -rf ./hermes-rune-record-tidak-ada", "description": "recursive delete",
            "choices": ["once", "session", "always", "deny"], "timeout_s": 300}),
    );
}

/// "Always allow…" asking to be confirmed.
pub fn approval_always(app: &mut App) {
    approval(app);
    app.ask_always("ap1");
}

/// A question with choices (one recommended) and room for another answer.
pub fn clarify(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({"running": true, "pending": [{"admission_id": "a1", "status": "started"}]}));
    frame(app, "message.start", "a1", json!({"turn_id": "t1"}));
    frame(
        app,
        "clarify.request",
        "a1",
        json!({"kind": "clarify", "prompt_id": "cl1", "execution_generation": 8,
            "question": "Pilih warna untuk tema?", "choices": ["biru (Recommended)", "hijau", "oranye"],
            "multi_select": false, "timeout_s": 90}),
    );
    app.pick("cl1", "hijau", false);
}

/// A multi-select question with two picked.
pub fn clarify_multi(app: &mut App) {
    clarify(app);
    frame(
        app,
        "clarify.request",
        "a1",
        json!({"kind": "clarify", "prompt_id": "cl1", "execution_generation": 8,
            "question": "Fitur mana yang dinyalakan?", "choices": ["Voice", "Bot Mode", "Preview (Recommended)"],
            "multi_select": true}),
    );
    app.prompt_ui.picks.clear();
    app.pick("cl1", "Voice", true);
    app.pick("cl1", "Preview (Recommended)", true);
}

/// The agent asks for the sudo password of a command.
pub fn sudo(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({"running": true}));
    server_request(app, "srq-1", "sudo", json!({"session_id": SESSION, "command": "apt install -y ripgrep"}));
}

/// A secret the agent needs, with a value half typed.
pub fn secret(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({"running": true}));
    server_request(
        app,
        "srq-2",
        "secret",
        json!({"session_id": SESSION, "env_var": "OPENAI_API_KEY", "prompt": "Paste the key Hermes should use for OpenAI."}),
    );
    app.secret_mut("srq-2").replace_text("sk-abcdef0123456789");
}

/// The Bot Screen install's sudo password: an app-level request, shown in whatever session is open.
pub fn install_sudo(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    server_request(app, "srq-3", "display.install.sudo", json!({"session_id": "", "profile_key": "default"}));
}

/// Two things wait: the front one shows, and the session list marks the other session.
pub fn waiting_elsewhere(app: &mut App) {
    approval(app);
    open_other(app, "s-3", messages(2));
    let e = epoch(app);
    let frame: EventFrame = serde_json::from_value(json!({"type": "approval.request", "session_id": "s-3",
        "execution_generation": 1, "payload": {"kind": "approval", "prompt_id": "ap9", "command": "ls", "choices": ["once", "deny"]}}))
    .expect("an envelope");
    app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Event { frame, replayed: false } });
    app.open_session(SESSION);
    take(app);
}

/// A named state for `--scene`, a golden and the accessibility check.
pub type Scene = (&'static str, fn(&mut App));

/// The saved connections, the VPS chosen, then `status`.
fn fixture(app: &mut App, status: Option<Status>) {
    connected(app, 0, false);
    // `connected` made it Ready; a scene about another status says so.
    if let Some(status) = status {
        let epoch = app.model.epoch();
        app.dispatch(Event::Gateway { epoch, event: GatewayEvent::Status(status) });
    }
}

pub const SCENES: &[Scene] = &[
    ("light", |s| s.dark = false),
    ("dark", |s| s.dark = true),
    ("loading", |s| {
        connected(s, 0, false);
        s.model.status = None;
    }),
    ("starting", |s| fixture(s, Some(Status::Discovering))),
    ("connecting", |s| fixture(s, Some(Status::Connecting))),
    ("ready", |s| connected(s, 14, true)),
    ("reconnecting", |s| {
        let last_error = "the connection was reset".to_owned();
        fixture(s, Some(Status::Reconnecting { attempt: 2, retry_at: Default::default(), last_error }));
    }),
    ("updating", |s| {
        let reason = "Hermes is installing an update; it connects again when that finishes.".to_owned();
        fixture(s, Some(Status::WaitingForUpdate { reason }));
    }),
    ("sign-in", |s| {
        fixture(s, Some(Status::SignInRequired { reason: "The sign-in for Lab expired.".into() }));
    }),
    ("failed", |s| {
        fixture(s, Some(Status::Failed { reason: "No hermes command was found on this computer.".into() }));
    }),
    ("picker", |s| {
        connected(s, 14, true);
        s.picker_open = true;
    }),
    ("empty-session", empty_session),
    ("long-session", |s| long_session(s, 2_000)),
    ("streaming", streaming),
    ("tools", tools),
    ("replay-gap", replay_gap),
    ("model-picker", model_picker),
    ("model-confirm", model_confirm),
    ("composer", composer),
    ("composer-busy", composer_busy),
    ("composer-slash", composer_slash),
    ("composer-path", composer_path),
    ("composer-attachments", composer_attachments),
    ("queue", queue),
    ("update-available", update_available),
    ("approval", approval),
    ("approval-always", approval_always),
    ("clarify", clarify),
    ("clarify-multi", clarify_multi),
    ("sudo", sudo),
    ("secret", secret),
    ("install-sudo", install_sudo),
    ("waiting-elsewhere", waiting_elsewhere),
    ("streaming-dark", |s| {
        s.dark = true;
        streaming(s);
    }),
];
