//! Fixture states for scenes, tests and the performance budget.
//!
//! Each fixture drives the real model with real events (a gateway status, the answers to its
//! reads, wire frames), so a scene shows what the app would show for that history, not a
//! hand-built state.

use crate::App;

pub mod bots;
use hermes_gateway::{GatewayEvent, Status};
use hermes_model::{
    Command, Connection, ConnectionSecrets, ConnectionTest, EditorKind, Event, ListPage, SettingsPage, Tag, Text,
};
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
        {"slug": "anthropic", "name": "Anthropic", "models": ["claude-opus", "claude-sonnet", "claude-haiku"], "authenticated": true,
         "capabilities": {"claude-sonnet": {"reasoning": true, "fast": true, "ultrafast": false, "can_disable_reasoning": true}}},
        {"slug": "openrouter", "name": "OpenRouter", "models": ["deepseek-r1", "llama-4-maverick"], "authenticated": true},
        {"slug": "nous", "name": "Nous Portal", "models": ["hermes-4"], "authenticated": false}]});
    for command in asked {
        if let Command::Call { tag: tag @ Tag::ModelOptions { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(catalog.clone()) });
        }
    }
    take(app);
}

/// The picker with a word typed in its filter.
pub fn model_picker_filtered(app: &mut App) {
    model_picker(app);
    app.model_filter.replace_text("deep");
}

/// The picker with a filter nothing matches.
pub fn model_picker_empty(app: &mut App) {
    model_picker(app);
    app.model_filter.replace_text("zzz");
}

/// The picker's presets while one is being applied.
pub fn model_picker_applying(app: &mut App) {
    model_picker(app);
    app.set_reasoning(SESSION, "high");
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
            {"text": "help", "display": "/help", "meta": "Show available commands", "kind": "command"},
            {"text": "heartbeat", "display": "/heartbeat", "meta": "Check the gateway heartbeat", "kind": "command"},
            {"text": "help-me-write", "display": "/help-me-write", "meta": "Draft a reply in your voice", "kind": "skill"},
            {"text": "hello-notes", "display": "/hello-notes", "meta": "Summarise today's notes", "kind": "skill"}]}),
    );
}

/// A large text pasted: staged as a file, shown as "Pasted text (n characters)", with a message
/// typed beside it.
pub fn composer_paste(app: &mut App) {
    use hermes_model::composer::ComposeEvent;
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    let text = "Baris log yang panjang. ".repeat(520);
    app.dispatch(Event::Compose(ComposeEvent::PasteText { session_id: SESSION.into(), id: "p1".into(), text }));
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Attach { .. }, method: "file.attach", .. } = command {
            let staged = json!({"attached": true, "ref_text": "@file:pasted_content_p1.txt"});
            app.dispatch(Event::Answered { tag, result: Ok(staged) });
        }
    }
    take(app);
    type_text(app, "Ringkas log ini dan cari penyebab galatnya.");
    take(app);
}

/// A queued prompt open in the field: the banner says so, and Enter would save it.
pub fn queue_edit(app: &mut App) {
    use hermes_model::composer::ComposeEvent;
    queue(app);
    app.dispatch(Event::Compose(ComposeEvent::EditQueued { session_id: SESSION.into(), admission_id: None }));
    app.reconcile_drafts();
    take(app);
}

/// The save of that edit was refused: the text stays and the banner says why.
pub fn queue_edit_failed(app: &mut App) {
    queue_edit(app);
    type_text(app, "Setelah itu, jalankan tes dan lintnya");
    app.dispatch(Event::Send { session_id: SESSION.into(), input_id: "save-1".into() });
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Compose { .. }, method: "prompt.replace_queued", .. } = command {
            let why = hermes_model::Failure {
                code: Some(4001),
                message: "admission_started".into(),
                data: None,
                local: None,
            };
            app.dispatch(Event::Answered { tag, result: Err(why) });
        }
    }
    take(app);
}

/// What a command answered, written into the transcript.
pub fn slash_output(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    app.dispatch(Event::DraftChanged { session_id: SESSION.into(), text: "/status".into() });
    app.dispatch(Event::Send { session_id: SESSION.into(), input_id: "cmd-1".into() });
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Compose { .. }, method: "slash.exec", .. } = command {
            let output = json!({"output": "Model: claude-sonnet\nProvider: anthropic\nContext: 18% of 200k tokens\nUptime: 3h 12m"});
            app.dispatch(Event::Answered { tag, result: Ok(output) });
        }
    }
    take(app);
}

/// `/resume` opened over the session list.
pub fn resume_menu(app: &mut App) {
    connected(app, 14, true);
    open(app, messages(4), json!({}));
    app.open_resume("");
    take(app);
}

/// `/resume ses` with a few words typed after it.
pub fn resume_menu_filtered(app: &mut App) {
    connected(app, 14, true);
    open(app, messages(4), json!({}));
    app.open_resume("2");
    take(app);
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

/// A sanitized shared registry as the bridge publishes it: local, one SSH entry, one remote
/// token entry (one sealed in Electron's keychain), one OAuth entry and one read-only cloud entry.
pub fn connections_registry() -> Value {
    json!({
        "version": 2,
        "primary": "vps",
        "launchMode": "primary",
        "lastUsed": "vps",
        "secureTokenStorage": true,
        "connections": [
            {"id": "local", "kind": "local", "label": "This device", "tokenSet": false, "headerNames": []},
            {"id": "vps", "kind": "ssh", "label": "VPS", "host": "vps.example", "user": "ubuntu", "port": 22,
             "keyPath": "~/.ssh/id_ed25519", "remoteProfile": "default", "tokenSet": false, "headerNames": []},
            {"id": "lab", "kind": "remote", "label": "Lab", "url": "https://lab.example", "authMode": "token",
             "tokenSet": true, "tokenPreview": "...123456", "headerNames": ["X-Proxy"]},
            {"id": "sealed", "kind": "remote", "label": "Sealed lab", "url": "https://sealed.example", "authMode": "token",
             "tokenSet": false, "tokenSealed": true, "headerNames": []},
            {"id": "oauth", "kind": "remote", "label": "OAuth lab", "url": "https://oauth.example", "authMode": "oauth",
             "tokenSet": false, "headerNames": []},
            {"id": "cloud", "kind": "cloud", "label": "Awan", "url": "https://cloud.example", "authMode": "oauth",
             "tokenSet": false, "headerNames": []}
        ],
        "quarantined": []
    })
}

/// A connected app on Settings → Connections.
pub fn settings_connections(app: &mut App) {
    connected(app, 4, false);
    app.dispatch(Event::ConnectionRegistryLoaded { registry: connections_registry() });
    app.open_settings(SettingsPage::Connections);
}

/// Settings → Connections with the new SSH form open.
pub fn settings_new_ssh(app: &mut App) {
    settings_connections(app);
    app.open_connection_editor(None, EditorKind::Ssh);
}

/// Settings → Connections with the new URL/token form open.
pub fn settings_new_remote(app: &mut App) {
    settings_connections(app);
    app.open_connection_editor(None, EditorKind::Remote);
}

/// The validation errors of an empty new SSH form.
pub fn settings_form_errors(app: &mut App) {
    settings_new_ssh(app);
    app.dispatch(Event::SaveConnection { secrets: ConnectionSecrets::default() });
}

/// The OAuth form of the saved OAuth entry.
pub fn settings_oauth(app: &mut App) {
    settings_connections(app);
    app.open_connection_editor(Some("oauth".into()), EditorKind::Remote);
}

/// The saved remote entry's form with its stored header, a second header the store does not admit
/// (refused on Save, on its row) and the token kept.
pub fn settings_edit_headers(app: &mut App) {
    settings_connections(app);
    app.open_connection_editor(Some("lab".into()), EditorKind::Remote);
    app.dispatch(Event::ConnectionHeaderAdd);
    let mut name = rune::TextEdit::default();
    name.replace_text("Authorization");
    app.connection_form.fields.insert("header-name-1".into(), name);
    app.dispatch(Event::ConnectionHeaderName { index: 1, name: "Authorization".into() });
    app.save_connection_editor();
}

/// A connection test in flight.
pub fn settings_test_running(app: &mut App) {
    settings_connections(app);
    app.dispatch(Event::TestConnection { id: "vps".into() });
}

/// Answer the running test of `id` in a fixture that has just asked for it.
fn answer_test(app: &mut App, id: &str, result: Result<ConnectionTest, hermes_model::Failure>) {
    let generation = app
        .outbox()
        .iter()
        .find_map(|c| match c {
            Command::TestConnection { generation, id: tested } if tested == id => Some(*generation),
            _ => None,
        })
        .expect("the test was asked");
    take(app);
    app.dispatch(Event::ConnectionTested { generation, id: id.to_owned(), result });
}

/// A connection test that passed.
pub fn settings_test_ok(app: &mut App) {
    settings_test_running(app);
    answer_test(
        app,
        "vps",
        Ok(ConnectionTest {
            transport: "ssh".into(),
            detail: Some(hermes_text::msg!("conn.test.tickets_protocol", protocol = "1").into()),
        }),
    );
}

/// A connection test that failed with its reason.
pub fn settings_test_failed(app: &mut App) {
    settings_test_running(app);
    answer_test(app, "vps", Err(hermes_model::Failure::new("the SSH channel failed: permission denied")));
}

/// The destructive delete confirmation, with the safe choice focused.
pub fn settings_delete_confirm(app: &mut App) {
    settings_connections(app);
    app.dispatch(Event::AskRemoveConnection { id: "lab".into() });
}

/// A settings page that is not native yet, with the browser fallback.
pub fn settings_fallback(app: &mut App) {
    settings_connections(app);
    app.open_settings(SettingsPage::General);
}

/// The narrow-window settings navigation list.
pub fn settings_narrow_nav(app: &mut App) {
    settings_connections(app);
    app.width = 520.0;
    app.settings_nav = true;
}

// ---- the Models page, the Profiles page and the profile switcher ----

/// The providers the Models page lists: one signed in, a key one, an account one, a terminal one.
fn providers_catalog() -> Value {
    json!({"model": "claude-sonnet", "provider": "anthropic", "providers": [
        {"slug": "anthropic", "name": "Anthropic", "models": ["claude-opus", "claude-sonnet", "claude-haiku"],
         "authenticated": true, "is_current": true},
        {"slug": "openrouter", "name": "OpenRouter", "models": [], "authenticated": false, "auth_type": "api_key",
         "key_env": "OPENROUTER_API_KEY"},
        {"slug": "nous", "name": "Nous Portal", "models": [], "authenticated": false, "auth_type": "oauth_device_code"},
        {"slug": "bedrock", "name": "AWS Bedrock", "models": [], "authenticated": false, "auth_type": "aws_sdk"}]})
}

/// What `/api/providers/oauth` lists.
fn accounts_list() -> Value {
    json!({"providers": [
        {"id": "nous", "name": "Nous Portal", "flow": "device_code", "cli_command": "hermes auth add nous",
         "status": {"logged_in": false}}]})
}

/// Answer the Models page's reads in a fixture that has just opened it.
fn answer_models_page(app: &mut App) {
    for command in take(app) {
        match command {
            Command::Call { tag: tag @ Tag::ProviderCatalog { .. }, .. } => {
                app.dispatch(Event::Answered { tag, result: Ok(providers_catalog()) });
            }
            Command::Rest { tag, .. } => {
                app.dispatch(Event::RestAnswered { tag, result: Ok(hermes_platform::Sensitive(accounts_list())) });
            }
            _ => {}
        }
    }
    take(app);
}

/// A connected app on Settings → Models.
pub fn settings_models(app: &mut App) {
    connected(app, 4, false);
    answer_profiles(app, &["default", "work", "research"]);
    app.open_settings(SettingsPage::Models);
    answer_models_page(app);
}

/// A key typed (it shows as dots) and a provider's last save.
pub fn settings_models_key(app: &mut App) {
    settings_models(app);
    let mut typed = rune::TextEdit::default();
    typed.replace_text("sk-or-not-a-real-key");
    app.models_ui.keys.insert("openrouter".into(), typed);
}

/// A key the gateway refused, said on its provider.
pub fn settings_models_outcomes(app: &mut App) {
    settings_models(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::SaveProviderKey {
        slug: "anthropic".into(),
        key: hermes_platform::Sensitive("sk-ant-not-a-real-key".into()),
    }));
    let key = take(app).into_iter().find_map(|c| match c {
        Command::Call { tag: tag @ Tag::ProviderKey { .. }, .. } => Some(tag),
        _ => None,
    });
    if let Some(tag) = key {
        let refusal = hermes_model::Failure {
            code: Some(4006),
            message: "managed install — credentials are read-only".into(),
            data: None,
            local: None,
        };
        app.dispatch(Event::Answered { tag, result: Err(refusal) });
    }
}

/// A sign-in under way: the code, the page, and how to cancel.
pub fn settings_models_login(app: &mut App) {
    settings_models(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::StartProviderLogin { id: "nous".into() }));
    for command in take(app) {
        if let Command::Rest { tag, .. } = command {
            let device = json!({"session_id": "sess-1", "flow": "device_code", "user_code": "ABCD-EFGH",
                "verification_url": "https://portal.example/device?user_code=ABCD-EFGH&state=0123456789abcdef0123456789abcdef", "expires_in": 600, "poll_interval": 5});
            app.dispatch(Event::RestAnswered { tag, result: Ok(hermes_platform::Sensitive(device)) });
        }
    }
    take(app);
}

/// The question before a provider's credentials are removed.
pub fn settings_models_disconnect(app: &mut App) {
    settings_models(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::AskDisconnectProvider { slug: "anthropic".into() }));
}

/// A guarded main model asking to be confirmed.
pub fn settings_models_main_confirm(app: &mut App) {
    settings_models(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::SetMainModel {
        provider: "anthropic".into(),
        model: "claude-opus".into(),
    }));
    for command in take(app) {
        if let Command::Rest { tag, .. } = command {
            let ask = json!({"ok": false, "confirm_required": true,
                "confirm_message": "claude-opus costs about 5x more per token than claude-sonnet."});
            app.dispatch(Event::RestAnswered { tag, result: Ok(hermes_platform::Sensitive(ask)) });
        }
    }
    take(app);
}

fn profile_rows_json(names: &[&str]) -> Value {
    let rows: Vec<Value> = names
        .iter()
        .map(|n| {
            json!({"name": n, "path": format!("/home/u/.hermes/profiles/{n}"), "is_default": *n == "default",
                "model": "claude-sonnet", "provider": "anthropic", "skill_count": 24,
                "description": if *n == "research" { "Reads papers and keeps notes" } else { "" }})
        })
        .collect();
    json!({"profiles": rows})
}

/// Read the profile list and answer it with `names`.
fn answer_profiles(app: &mut App, names: &[&str]) {
    app.dispatch(Event::Page(hermes_model::PageEvent::RefreshProfiles));
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Profiles { .. }, .. } = command {
            app.dispatch(Event::Answered { tag, result: Ok(profile_rows_json(names)) });
        }
    }
    take(app);
}

/// Settings → Profiles with three profiles, `work` in view.
pub fn settings_profiles(app: &mut App) {
    connected(app, 4, false);
    app.open_settings(SettingsPage::Profiles);
    // The last name is as long as a profile's name may be (64 characters).
    let long = "a-profile-named-with-all-of-the-sixty-four-characters-allowed-0123";
    answer_profiles(app, &["default", "work", "research", long]);
    app.dispatch(Event::Page(hermes_model::PageEvent::SelectProfile { name: "work".into() }));
    take(app);
}

/// The create dialog.
pub fn settings_profile_create(app: &mut App) {
    settings_profiles(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::OpenProfileDialog {
        kind: hermes_model::profiles::DialogKind::Create,
    }));
}

/// The create dialog refusing a name.
pub fn settings_profile_create_error(app: &mut App) {
    settings_profile_create(app);
    let serial = app.model.profiles.dialog.as_ref().map_or(0, |d| d.serial);
    app.profiles_ui.name.replace_text("Has Caps");
    app.dispatch(Event::Page(hermes_model::PageEvent::SubmitProfileDialog {
        serial,
        name: "Has Caps".into(),
        description: String::new(),
        clone_from: None,
    }));
}

/// The destructive question before a profile is deleted.
pub fn settings_profile_delete(app: &mut App) {
    settings_profiles(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::OpenProfileDialog {
        kind: hermes_model::profiles::DialogKind::Delete { name: "research".into() },
    }));
}

/// The editor of a profile.
pub fn settings_profile_edit(app: &mut App) {
    settings_profiles(app);
    app.dispatch(Event::Page(hermes_model::PageEvent::OpenProfileDetail { name: "research".into() }));
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::ProfileDescribe { .. }, .. } = command {
            let described = json!({"name": "research", "description": "Reads papers and keeps notes", "soul": "Be brief.",
                "model": {"provider": "anthropic", "default": "claude-opus"},
                "skills": [{"name": "arxiv", "enabled": true}, {"name": "notes", "enabled": true}],
                "toolsets": [{"name": "web"}], "mcp_servers": []});
            app.dispatch(Event::Answered { tag, result: Ok(described) });
        }
    }
    take(app);
}

/// The sidebar's profile switcher, open, with chat on screen.
pub fn profile_switcher(app: &mut App) {
    connected(app, 8, false);
    answer_profiles(app, &["default", "work", "research"]);
    app.profile_menu_open = true;
}

/// The compress dialog over a session, a focus topic typed.
pub fn compress_dialog(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    app.start_compress();
    if let Some(draft) = app.compress.as_mut() {
        draft.edit.replace_text("bagian reconnect");
    }
    take(app);
}

/// A compression committed: the re-read landed and its report is a transcript notice.
pub fn compress_result(app: &mut App) {
    connected(app, 12, false);
    open(app, messages(4), json!({}));
    app.dispatch(Event::CompressSession {
        session_id: SESSION.into(),
        focus: None,
        literal: false,
        request_id: "c-1".into(),
    });
    let mut read_tag = None;
    for command in take(app) {
        if let Command::Call { tag: tag @ Tag::Mutate { .. }, method: "session.mutate", .. } = command {
            let answer = json!({"operation": "compress", "session_id": SESSION, "revision": 5, "execution_generation": 8,
                "summary": {"noop": false, "aborted": false, "refused_would_grow": false, "fallback_used": false,
                    "headline": "Compressed: 12 → 4 messages", "token_line": "Approx request size: ~11,028 → ~2,140 tokens",
                    "note": null}});
            for command in app.outbox().to_vec() {
                if let Command::Call { tag: t @ Tag::ReadSession { .. }, .. } = command {
                    read_tag = Some(t);
                }
            }
            app.dispatch(Event::Answered { tag, result: Ok(answer) });
        }
    }
    for command in take(app) {
        if let Command::Call { tag: t @ Tag::ReadSession { .. }, .. } = command {
            read_tag = Some(t);
        }
    }
    if let Some(tag) = read_tag {
        let snapshot = json!({"session_id": SESSION, "messages": [
                {"role": "assistant", "content": "Ringkasan percakapan sejauh ini.", "row_id": 1,
                    "display_metadata": {"compressed_summary": true}}],
            "revision": 5, "execution_generation": 8, "running": false, "last_sequence": 101, "replay_epoch": "e1",
            "prompts": [], "pending": [], "info": {"title": "Notes on the gateway"}});
        app.dispatch(Event::Answered { tag, result: Ok(snapshot) });
    }
    take(app);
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
    ("model-picker-filtered", model_picker_filtered),
    ("model-picker-empty", model_picker_empty),
    ("model-picker-applying", model_picker_applying),
    ("model-confirm", model_confirm),
    ("composer", composer),
    ("composer-busy", composer_busy),
    ("composer-slash", composer_slash),
    ("composer-path", composer_path),
    ("composer-attachments", composer_attachments),
    ("composer-paste", composer_paste),
    ("queue", queue),
    ("queue-edit", queue_edit),
    ("queue-edit-failed", queue_edit_failed),
    ("slash-output", slash_output),
    ("compress-dialog", compress_dialog),
    ("compress-result", compress_result),
    ("resume-menu", resume_menu),
    ("resume-menu-filtered", resume_menu_filtered),
    ("update-available", update_available),
    ("approval", approval),
    ("approval-always", approval_always),
    ("clarify", clarify),
    ("clarify-multi", clarify_multi),
    ("sudo", sudo),
    ("secret", secret),
    ("install-sudo", install_sudo),
    ("waiting-elsewhere", waiting_elsewhere),
    ("settings-connections", settings_connections),
    ("settings-new-ssh", settings_new_ssh),
    ("settings-new-remote", settings_new_remote),
    ("settings-form-errors", settings_form_errors),
    ("settings-oauth", settings_oauth),
    ("settings-edit-headers", settings_edit_headers),
    ("settings-test-running", settings_test_running),
    ("settings-test-ok", settings_test_ok),
    ("settings-test-failed", settings_test_failed),
    ("settings-delete-confirm", settings_delete_confirm),
    ("settings-fallback", settings_fallback),
    ("settings-models", settings_models),
    ("settings-models-key", settings_models_key),
    ("settings-models-outcomes", settings_models_outcomes),
    ("settings-models-login", settings_models_login),
    ("settings-models-disconnect", settings_models_disconnect),
    ("settings-models-main-confirm", settings_models_main_confirm),
    ("settings-profiles", settings_profiles),
    ("settings-profile-create", settings_profile_create),
    ("settings-profile-create-error", settings_profile_create_error),
    ("settings-profile-delete", settings_profile_delete),
    ("settings-profile-edit", settings_profile_edit),
    ("profile-switcher", profile_switcher),
    ("settings-narrow-nav", settings_narrow_nav),
    ("bots-empty", bots::bots_empty),
    ("bots-many", bots::bots_many),
    ("bots-two-connections", bots::bots_two_connections),
    ("bots-hidden", bots::bots_hidden),
    ("bots-sections", bots::bots_sections),
    ("bots-menu", bots::bots_menu),
    ("bots-naming", bots::bots_naming),
    ("bots-passive", bots::bots_passive),
    ("streaming-dark", |s| {
        s.dark = true;
        streaming(s);
    }),
];
