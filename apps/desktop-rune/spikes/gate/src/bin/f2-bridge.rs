//! Fase 2a smoke test: the app (its `App`, its view, the bridge thread) against a real, isolated
//! gateway.
//!
//! A session is made first with a gateway client of its own (a prompt answered by the mock LLM).
//! Then the app starts as it does for a user: the bridge reads the (empty, temporary) saved
//! connections, opens this computer's gateway, and the session list must show that session. Then
//! the gateway process is killed under the app (a crash; the socket drops) and the app must
//! come back by itself: reconnecting, starting the gateway again, connected, the session still
//! listed. Everything runs in an `Isolation` (temporary `HERMES_HOME` and `HOME`, cleared
//! environment); nothing of the user's is touched.
//!
//! ```text
//! cargo run -p spike-gate --bin f2-bridge             # sessions, composer, edits
//! cargo run -p spike-gate --bin f2-bridge -- --prompts  # approvals and questions (scripted mock LLM)
//! ```

use hermes_gateway::{Gateway, GatewayConfig, GatewayEvent, Status};
use hermes_model::Event;
use hermes_native::bridge::{Bridge, BridgeConfig};
use hermes_native::store::Stores;
use hermes_native::{Driver, LocalFacts};
use hermes_proto::Timeout;
use hermes_ui::connection::status_text;
use hermes_ui::{App, Port, app_view};
use rune::{Env, Runtime};
use serde_json::{Value, json};
use spike_gate::isolation::Isolation;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

fn ok(name: &str, detail: impl std::fmt::Display) {
    println!("  PASS {name:<38} {detail}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut iso = Isolation::new("hermes-f2", None);
    println!("F2 bridge (isolated under {})", iso.root.display());
    let outcome = tokio::select! {
        r = run(&mut iso) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    iso.cleanup();
    let failed = outcome.is_err();
    if let Err(e) = outcome {
        println!("  FAIL {e}");
    }
    println!("  gate                                   {}", if failed { "FAIL" } else { "PASS" });
    std::process::exit(i32::from(failed));
}

async fn run(iso: &mut Isolation) -> R<()> {
    let (found, facts) = iso.resolve().await?;
    let facts = facts.ok_or("resolve gave no facts")?;
    ok("hermes", found);
    let prompts = std::env::args().any(|a| a == "--prompts");
    if prompts {
        // A marker in a prompt picks the turn: `[bahaya]` asks to approve a command, `[tanya]` asks a
        // question; approvals are `manual`.
        iso.start_scripted_mock(0.005).await?;
    } else {
        // Long enough (about 6 s) to send, queue, steer and stop while a turn runs.
        iso.start_mock(40, 0.15).await?;
    }
    // A token-auth URL connection can point at this isolated gateway when its deployment session
    // token is provisioned. It is written before the gateway first starts and never printed.
    let remote_token = format!("f2-{}", hermes_native::bridge::new_id());
    let env_path = iso.home().join(".env");
    let mut env_text = std::fs::read_to_string(&env_path).map_err(|e| format!("the isolated .env: {e}"))?;
    env_text.push_str(&format!("HERMES_DASHBOARD_SESSION_TOKEN={remote_token}\n"));
    std::fs::write(&env_path, env_text).map_err(|e| format!("the isolated .env: {e}"))?;
    let sid = make_session(iso, &facts).await?;
    ok("a session with a reply", &sid);
    // The rest happens on the bridge's thread; this one only drives the UI loop.
    let hermes = iso.hermes.clone();
    let root = iso.root.clone();
    let home = iso.home();
    tokio::task::spawn_blocking(move || app(hermes, facts, root, home, sid, prompts, remote_token))
        .await
        .map_err(|e| format!("the app loop panicked: {e}"))?
}

/// A session with one answered prompt, through a gateway client of its own.
async fn make_session(iso: &Isolation, facts: &LocalFacts) -> R<String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_local(iso.hermes.clone(), facts.clone());
    let mut gw = Gateway::new(GatewayConfig::desktop("0.0.0-f2"));
    let mut events: Vec<GatewayEvent> = Vec::new();
    let apply = |driver: &mut Driver, out: hermes_gateway::Output, events: &mut Vec<GatewayEvent>| {
        for effect in out.effects {
            driver.execute(effect);
        }
        events.extend(out.events);
    };
    let out = gw.start(driver.now());
    apply(&mut driver, out, &mut events);
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut step = async |gw: &mut Gateway, driver: &mut Driver, events: &mut Vec<GatewayEvent>| -> R<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let input = tokio::time::timeout(left, rx.recv()).await.map_err(|_| "timed out")?.ok_or("closed")?;
        let out = gw.handle(driver.now(), input);
        apply(driver, out, events);
        Ok(())
    };
    while !events.iter().any(|e| matches!(e, GatewayEvent::Status(Status::Ready))) {
        step(&mut gw, &mut driver, &mut events).await?;
    }
    let answer = |events: &[GatewayEvent], id| {
        events.iter().find_map(|e| match e {
            GatewayEvent::Response { id: i, result, .. } if *i == id => Some(result.clone().map_err(|e| e.message)),
            _ => None,
        })
    };
    let (id, out) = gw.call(driver.now(), "session.create", json!({"source": "gui"}), Timeout::After(60_000));
    apply(&mut driver, out, &mut events);
    let created = loop {
        if let Some(result) = answer(&events, id) {
            break result?;
        }
        step(&mut gw, &mut driver, &mut events).await?;
    };
    let sid = created["session_id"].as_str().ok_or("no session_id")?.to_owned();
    gw.watch(&sid, None, None);
    let params = json!({"session_id": sid, "text": "halo", "input_id": "f2-in-1"});
    let (_, out) = gw.call(driver.now(), "prompt.submit", params, Timeout::After(60_000));
    apply(&mut driver, out, &mut events);
    let completed = |events: &[GatewayEvent]| {
        events.iter().any(|e| {
            matches!(e, GatewayEvent::Event { frame, .. }
                if frame.kind == "message.complete" && frame.session_id.as_deref() == Some(sid.as_str()))
        })
    };
    while !completed(&events) {
        step(&mut gw, &mut driver, &mut events).await?;
    }
    let out = gw.stop(driver.now());
    apply(&mut driver, out, &mut events);
    Ok(sid)
}

struct BridgePort(Bridge);

impl Port for BridgePort {
    fn send(&self, commands: Vec<hermes_model::Command>) {
        self.0.send(commands);
    }
    fn drain(&self) -> Vec<Event> {
        self.0.drain()
    }
    fn open_electron(&self) -> Result<(), hermes_model::Text> {
        Err(hermes_model::Text::raw("not in a test"))
    }
    fn new_id(&self) -> String {
        hermes_native::bridge::new_id()
    }
}

/// Run frames until Settings' save is answered: the form closed with "saved", or its errors.
fn settings_saved(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    what: &str,
) -> R<()> {
    let t = Instant::now();
    loop {
        let center = &rt.state.model.connection_center;
        if center.editor.is_none() {
            return match &center.banner {
                Some((true, _)) => Ok(()),
                other => Err(format!("{what} was not saved: {:?}", other.as_ref().map(|(_, t)| t.english()))),
            };
        }
        if let Some(editor) = center.editor.as_ref().filter(|e| !e.errors.is_empty() && !center.saving()) {
            let errors: Vec<String> =
                editor.errors.values().map(|m| hermes_model::Text::from(m.clone()).english()).collect();
            return Err(format!("{what} was refused: {errors:?}"));
        }
        if t.elapsed() > Duration::from_secs(20) {
            return Err(format!("{what} was never answered"));
        }
        frame(rt, seen);
    }
}

/// The app as a user runs it, headless: the view renders every frame, `poll` drains the bridge.
fn app(
    hermes: hermes_native::HermesCommand,
    facts: LocalFacts,
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    sid: String,
    prompts: bool,
    remote_token: String,
) -> R<()> {
    let config = BridgeConfig {
        version: "0.0.0-f2".into(),
        // No saved connections: the app opens this computer's gateway.
        stores: Stores::at(root.join("stores")),
        local: hermes.clone(),
        facts,
        kv_root: Some(root.join("kv")),
        ssh_control_dir: root.join("ssh"),
    };
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let w = woken.clone();
    let bridge = Bridge::start(config, move || {
        w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    })
    .map_err(|e| e.to_string())?;
    let mut app = App::default();
    app.set_port(Box::new(BridgePort(bridge)));
    let mut rt = Runtime::new(app, app_view, (960.0, 640.0), Env { system_dark: false, scale: 1.0 });
    let mut seen: Vec<String> = Vec::new();
    let frames = std::cell::Cell::new(0u64);
    let frame = |rt: &mut Runtime<App>, seen: &mut Vec<String>| {
        frames.set(frames.get() + 1);
        rt.update_if(|s, _| s.poll());
        rt.frame(1.0 / 60.0);
        let title = status_text(&rt.state).title;
        if seen.last() != Some(&title) {
            println!("       status: {title}");
            seen.push(title);
        }
        std::thread::sleep(Duration::from_millis(16));
    };
    let listed = |rt: &Runtime<App>| rt.state.model.sessions.rows.iter().any(|r| r.session_id == sid);
    let ready = |rt: &Runtime<App>| rt.state.model.status == Some(Status::Ready);

    let t = Instant::now();
    while !(ready(&rt) && listed(&rt)) {
        if t.elapsed() > Duration::from_secs(300) {
            return Err(format!("not connected with the session listed: {seen:?}"));
        }
        frame(&mut rt, &mut seen);
    }
    rt.find("connection-status").ok_or("no status panel on screen")?;
    ok(
        "app connected, session listed",
        format!("{:.1} s, {} sessions", t.elapsed().as_secs_f64(), rt.state.model.sessions.rows.len()),
    );
    let first_title = status_text(&rt.state).title;
    if first_title != "Connected to This device" {
        return Err(format!("the status says {first_title:?}"));
    }

    // Settings can add a URL+token connection to the shared store and make it the active one.
    // The token is this isolated gateway's own Webapp credential; the URL is its attach endpoint.
    let mut attach_cmd = std::process::Command::new(&hermes.program);
    attach_cmd.args(&hermes.prefix).args(["gateway", "attach", "--json"]).stdin(std::process::Stdio::null());
    if hermes.clear_env {
        attach_cmd.env_clear();
    }
    if let Some(home) = &hermes.home {
        attach_cmd.env("HERMES_HOME", home);
    }
    attach_cmd.envs(hermes.env.iter().map(|(k, v)| (k, v)));
    let attached = attach_cmd.output().map_err(|e| format!("attach for the URL connection: {e}"))?;
    if !attached.status.success() {
        return Err("attach for the URL connection failed".into());
    }
    let attached: hermes_native::Attach =
        serde_json::from_slice(&attached.stdout).map_err(|e| format!("attach json: {e}"))?;
    let origin = attached.endpoint.ok_or("attach gave no endpoint")?.api_origin;
    // Added through Settings' own form, as a person does: the model validates it, the bridge
    // writes it and hands the registry back before its answer.
    rt.update(move |s, _| {
        s.open_settings(hermes_model::SettingsPage::Connections);
        s.open_connection_editor(None, hermes_model::EditorKind::Remote);
        s.dispatch(Event::ConnectionField { field: "label".into(), value: "Isolated URL".into() });
        s.dispatch(Event::ConnectionField { field: "url".into(), value: origin });
        let mut edit = rune::TextEdit::default().secure();
        edit.replace_text(&remote_token);
        s.connection_form.secrets.insert("token".into(), edit);
        s.dispatch(Event::ConnectionSecretTouched { field: "token".into(), header: None, empty: false });
        s.save_connection_editor();
    });
    settings_saved(&mut rt, &mut seen, &frame, "the isolated URL connection")?;
    let saved_id = rt
        .state
        .model
        .connections_registry
        .as_ref()
        .and_then(|r| r["connections"].as_array()?.iter().find(|c| c["label"] == "Isolated URL")?["id"].as_str())
        .map(str::to_owned)
        .ok_or("the saved URL connection is not in Settings' list at its answer")?;
    rt.update({
        let id = saved_id.clone();
        move |s, _| s.dispatch(Event::SelectConnection { connection_id: Some(id) })
    });
    let t = Instant::now();
    while status_text(&rt.state).title != "Connected to Isolated URL" {
        if t.elapsed() > Duration::from_secs(120) {
            return Err(format!("the app did not use the URL connection: {seen:?}"));
        }
        frame(&mut rt, &mut seen);
    }
    // "Connected" is the status; the list is a call after it, so it gets its own deadline.
    let t = Instant::now();
    while !(ready(&rt) && listed(&rt)) {
        if t.elapsed() > Duration::from_secs(30) {
            return Err("the isolated URL connection is connected but never lists the session".into());
        }
        frame(&mut rt, &mut seen);
    }
    ok("Settings adds a URL connection and Use now reaches it", "form + registry + reconnect");

    // Renaming the connection in use keeps it as it is.
    let epoch = rt.state.model.epoch();
    rt.update({
        let id = saved_id.clone();
        move |s, _| {
            s.open_connection_editor(Some(id), hermes_model::EditorKind::Remote);
            s.dispatch(Event::ConnectionField { field: "label".into(), value: "Isolated URL 2".into() });
            s.save_connection_editor();
        }
    });
    settings_saved(&mut rt, &mut seen, &frame, "the rename")?;
    for _ in 0..60 {
        frame(&mut rt, &mut seen);
    }
    if rt.state.model.epoch() != epoch || !ready(&rt) {
        return Err(format!("a rename dialed the connection in use again: {seen:?}"));
    }
    // A new header changes how it is dialed: the app dials it again, and it works.
    rt.update(move |s, _| {
        s.open_connection_editor(Some(saved_id), hermes_model::EditorKind::Remote);
        s.dispatch(Event::ConnectionHeaderAdd);
        let mut name = rune::TextEdit::default();
        name.replace_text("X-F2-Probe");
        s.connection_form.fields.insert("header-name-0".into(), name);
        s.dispatch(Event::ConnectionHeaderName { index: 0, name: "X-F2-Probe".into() });
        let mut value = rune::TextEdit::default().secure();
        value.replace_text("1");
        s.connection_form.secrets.insert("header-secret-0".into(), value);
        s.dispatch(Event::ConnectionSecretTouched { field: "header".into(), header: Some(0), empty: false });
        s.save_connection_editor();
    });
    settings_saved(&mut rt, &mut seen, &frame, "the new header")?;
    let t = Instant::now();
    while !(rt.state.model.epoch() == epoch + 1 && ready(&rt) && listed(&rt)) {
        if t.elapsed() > Duration::from_secs(120) {
            return Err(format!("editing the connection in use did not dial it again: {seen:?}"));
        }
        frame(&mut rt, &mut seen);
    }
    if status_text(&rt.state).title != "Connected to Isolated URL 2" {
        return Err(format!("the status says {:?}", status_text(&rt.state).title));
    }
    ok("editing the connection in use", "a rename keeps it, a header change dials it again");
    rt.update(|s, _| s.dispatch(Event::SelectConnection { connection_id: None }));
    let t = Instant::now();
    while status_text(&rt.state).title != "Connected to This device" {
        if t.elapsed() > Duration::from_secs(120) {
            return Err("the app did not switch back to this device".into());
        }
        frame(&mut rt, &mut seen);
    }

    // The gateway dies under the app.
    let pid = std::fs::read_to_string(home.join("gateway.pid")).map_err(|e| format!("gateway.pid: {e}"))?;
    let pid: String = match serde_json::from_str::<Value>(&pid) {
        Ok(v) => v["pid"].as_u64().map(|p| p.to_string()).unwrap_or_default(),
        Err(_) => pid.chars().filter(char::is_ascii_digit).collect(),
    };
    if pid.is_empty() {
        return Err("no gateway pid".into());
    }
    // Forget the list: being listed again proves the app read it again once it was back.
    rt.state.model.sessions.rows.clear();
    let killed = std::process::Command::new("kill").args(["-9", &pid]).status().map_err(|e| e.to_string())?;
    if !killed.success() {
        return Err(format!("kill {pid} failed"));
    }
    let t = Instant::now();
    let from = seen.len();
    while ready(&rt) {
        if t.elapsed() > Duration::from_secs(60) {
            return Err("the app never noticed the gateway died".into());
        }
        frame(&mut rt, &mut seen);
    }
    ok("the drop is shown", seen.last().cloned().unwrap_or_default());
    while !(ready(&rt) && listed(&rt)) {
        if t.elapsed() > Duration::from_secs(300) {
            return Err(format!("did not recover: {:?}", &seen[from..]));
        }
        frame(&mut rt, &mut seen);
    }
    ok("recovered by itself", format!("{:.1} s via {:?}", t.elapsed().as_secs_f64(), &seen[from..]));
    rest_through_the_app(&mut rt, &mut seen, &frame)?;
    if prompts {
        answer_prompts(&mut rt, &mut seen, &frame, &sid)?;
    } else {
        operate(&mut rt, &mut seen, &frame, &sid)?;
    }
    // One wake per batch: far fewer than the frames drawn, never one per event.
    let (wakes, frames) = (woken.load(std::sync::atomic::Ordering::Relaxed), frames.get());
    if wakes == 0 || wakes >= frames {
        return Err(format!("{wakes} wakes for {frames} frames"));
    }
    ok("ui woken once per batch", format!("{wakes} wakes, {frames} frames"));
    // Dropping the runtime drops the app, its port and the bridge (which stops the connection).
    drop(rt);
    Ok(())
}

/// Run frames until `done` says so (or `what` took too long); a failed edit ends it at once.
fn until<F>(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    what: &str,
    done: F,
) -> R<()>
where
    F: Fn(&App) -> bool,
{
    let t = Instant::now();
    while !done(&rt.state) {
        if t.elapsed() > Duration::from_secs(60) {
            return Err(format!("timed out: {what}"));
        }
        if let Some(open) = rt.state.active()
            && let Some(hermes_model::edits::PendingEdit { state: hermes_model::edits::EditState::Failed(why), .. }) =
                &open.edit
        {
            return Err(format!("{what}: the gateway refused it: {}", why.english()));
        }
        frame(rt, seen);
    }
    Ok(())
}

/// The gateway's HTTP API through the model and the bridge, as a Settings page asks for it: a read
/// of the status and of the config, several reads at once (each takes a ticket of its own: a
/// ticket used twice is a 401), a read scoped to a profile, and a route this gateway does not
/// serve.
fn rest_through_the_app(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
) -> R<()> {
    use hermes_gateway::RestRequest;
    use hermes_model::RestSlot;
    let ask = |rt: &mut Runtime<App>, slot: &str, path: &str| {
        let (slot, request) = (RestSlot::new(slot), RestRequest::get(path));
        rt.update(move |s, _| s.dispatch(Event::AskRest { slot, request }));
    };
    let settled = |s: &App, slot: &str| {
        s.model
            .rest
            .slot(&RestSlot::new(slot))
            .is_some_and(|st| !st.loading && (st.value.is_some() || st.failure.is_some()))
    };
    // Six reads in flight together: three paths, twice each under their own slots.
    let reads = [
        ("status", "/api/status"),
        ("config", "/api/config"),
        ("config:default", "/api/config?profile=default"),
        ("status-b", "/api/status"),
        ("config-b", "/api/config"),
        ("profiles", "/api/profiles"),
    ];
    let started = Instant::now();
    for (slot, path) in reads {
        ask(rt, slot, path);
    }
    until(rt, seen, frame, "the REST reads answer", |s| reads.iter().all(|(slot, _)| settled(s, slot)))?;
    for (slot, path) in reads {
        let state = rt.state.model.rest.slot(&RestSlot::new(slot)).ok_or("slot missing")?;
        if let Some(failure) = &state.failure {
            return Err(format!("GET {path} failed: {failure:?} ({})", failure.message));
        }
        let value = &state.value.as_ref().ok_or("no value")?.0;
        if !(value.is_object() || value.is_array()) {
            return Err(format!("GET {path} answered {value}"));
        }
    }
    ok("REST reads (6 at once, 3 profiles' routes)", format!("{:.1} s", started.elapsed().as_secs_f64()));
    let config_keys = rt
        .state
        .model
        .rest
        .slot(&RestSlot::new("config"))
        .and_then(|s| s.value.as_ref())
        .map_or(0, |v| v.0.as_object().map_or(0, serde_json::Map::len));
    ok("GET /api/config", format!("{config_keys} keys"));

    // A route the gateway lacks: the page can tell, and say so.
    ask(rt, "missing", "/api/this-route-does-not-exist");
    until(rt, seen, frame, "the missing route answers", |s| settled(s, "missing"))?;
    let missing = rt.state.model.rest.slot(&RestSlot::new("missing")).and_then(|s| s.failure.clone());
    match missing {
        Some(f) if f.is_unserved() => ok("a missing route is 'unserved'", format!("{:?} {:?}", f.kind, f.status)),
        other => {
            let words = other.as_ref().map(|f| f.message.clone());
            return Err(format!("a missing route should be unserved, got {other:?} {words:?}"));
        }
    }
    Ok(())
}

/// What a user does with a session: open it, rename it, look at the models, archive it. Every
/// request goes to the real gateway, which answers or refuses it by its own rules.
fn operate(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    sid: &str,
) -> R<()> {
    let id = sid.to_owned();
    rt.update(move |s, _| s.open_session(&id));
    until(rt, seen, frame, "the session reads", |s| {
        s.active().is_some_and(|o| o.revision.is_some() && o.read_error.is_none() && !o.transcript.rows.is_empty())
    })?;
    let rows = rt.state.active().map_or(0, |o| o.transcript.rows.len());
    ok("a stored session opens", format!("{rows} rows, revision {:?}", rt.state.active().and_then(|o| o.revision)));

    compose(rt, seen, frame)?;

    rt.update(|s, _| {
        s.start_rename();
        if let Some(draft) = s.rename.as_mut() {
            draft.edit.replace_text("Judul dari Rune");
        }
        s.commit_rename();
    });
    until(rt, seen, frame, "the rename lands", |s| {
        s.active().is_some_and(|o| o.title() == Some("Judul dari Rune") && o.edit.is_none())
    })?;
    ok("rename", "the gateway took session.mutate with the revision it gave");

    // The title is the gateway's now: a fresh listing says so too.
    rt.update(|s, _| s.dispatch(hermes_model::Event::RefreshSessions));
    until(rt, seen, frame, "the list shows the new title", |s| {
        !s.model.sessions.loading && s.model.sessions.rows.iter().any(|r| r.title == "Judul dari Rune")
    })?;
    ok("the list reads the new title", format!("{} rows", rt.state.model.sessions.rows.len()));

    rt.update(|s, _| s.toggle_model_menu());
    until(rt, seen, frame, "the model catalog", |s| {
        s.model.models.options.is_some() || s.model.models.error.is_some()
    })?;
    if let Some(why) = &rt.state.model.models.error {
        return Err(format!("model.options: {}", why.english()));
    }
    let catalog = rt.state.model.models.options.clone().unwrap_or_else(|| unreachable!());
    ok(
        "model.options",
        format!(
            "{} providers, current {:?}/{:?}",
            catalog.providers.len(),
            catalog.provider.as_deref(),
            catalog.model.as_deref()
        ),
    );

    // Picking the model already in use: whatever the gateway says, it must not call it invalid.
    if let (Some(model), Some(provider)) = (catalog.model.clone(), catalog.provider.clone()) {
        rt.update(move |s, _| s.select_model(&model, &provider));
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8)
            && rt
                .state
                .active()
                .is_some_and(|o| matches!(&o.edit, Some(e) if e.state == hermes_model::edits::EditState::Working))
        {
            frame(rt, seen);
        }
        let outcome = rt.state.active().and_then(|o| o.edit.as_ref().map(|e| format!("{:?}", e.state)));
        if let Some(outcome) = &outcome
            && outcome.contains("invalid_params")
        {
            return Err(format!("the model pick was refused as invalid: {outcome}"));
        }
        ok("model pick (the current model)", outcome.unwrap_or_else(|| "applied".into()));
    }

    rt.update(|s, _| s.archive_active());
    until(rt, seen, frame, "the archive lands", |s| {
        s.model.sessions.rows.iter().all(|r| r.title != "Judul dari Rune")
    })?;
    rt.update(|s, _| s.dispatch(hermes_model::Event::RefreshSessions));
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        frame(rt, seen);
    }
    if rt.state.model.sessions.rows.iter().any(|r| r.title == "Judul dari Rune") {
        return Err("the archived session is listed again after a refresh".into());
    }
    ok("archive", "gone from the list, and still gone after a refresh");
    Ok(())
}

/// Type `text` into the open session's field, as a user would, and leave the caret at its end.
fn type_into(rt: &mut Runtime<App>, text: &str) {
    let text = text.to_owned();
    rt.update(move |s, _| {
        let edit = s.draft_mut();
        edit.replace_text(&text);
        edit.anchor = edit.text.len();
        edit.focus = edit.text.len();
        edit.focused = true;
        s.draft_changed();
    });
}

fn control_error(s: &App) -> Option<String> {
    s.active().and_then(|o| o.control_error.as_ref()).map(hermes_model::Text::english)
}

fn queue_texts(s: &App) -> Vec<String> {
    s.active().map(|o| o.queue().into_iter().map(|q| q.text).collect()).unwrap_or_default()
}

/// What a user does in the composer, against the real gateway: send, redirect, queue and withdraw,
/// steer, stop, complete, attach. The gateway's own rules answer each one.
fn compose(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
) -> R<()> {
    use hermes_model::composer::{AttachItem, AttachState, BusyLoad, SendHow, Source};
    let running = |s: &App| s.active().is_some_and(|o| o.running);
    let idle_with = |s: &App, text: &str| {
        s.active().is_some_and(|o| {
            !o.running
                && o.transcript
                    .rows
                    .iter()
                    .any(|r| matches!(&r.entry, hermes_model::transcript::Entry::User(u) if u.text.contains(text)))
        })
    };
    let sid = rt.state.model.active_session.clone().ok_or("no session on screen")?;

    // How this session takes messages while it works: asked once the session was read.
    until(rt, seen, frame, "the busy mode", |s| matches!(s.model.busy_modes.get(&sid), Some(BusyLoad::Loaded(_))))?;
    let mode = rt.state.model.busy_modes.get(&sid).copied();
    ok("busy mode read (config.get busy)", format!("{mode:?}"));

    // 1. A plain send, through the journal, starts a turn.
    type_into(rt, "halo lagi");
    rt.update(|s, _| s.send(SendHow::Default));
    until(rt, seen, frame, "the turn starts", |s| running(s))?;
    ok("send while idle", "journaled, admitted, the turn runs");

    // 2. A message while it runs: redirected (the desktop default), accepted by the gateway.
    type_into(rt, "lebih singkat");
    rt.update(|s, _| s.send(SendHow::Default));
    until(rt, seen, frame, "the redirect or its refusal", |s| {
        control_error(s).is_some()
            || s.active().is_some_and(|o| {
                o.transcript.rows.iter().any(|r| {
                    matches!(&r.entry, hermes_model::transcript::Entry::Notice { text, .. } if text.english().contains("lebih singkat"))
                }) || o.transcript.queued.iter().any(|u| u.text == "lebih singkat")
            })
    })?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("the redirect failed: {why}"));
    }
    ok("send while running (the busy mode)", format!("{mode:?} accepted by the gateway"));

    // 3. Queue behind the turn with Cmd+Enter, see it in the gateway's queue, withdraw it.
    until(rt, seen, frame, "a turn is running", |s| running(s))?;
    type_into(rt, "antre satu");
    rt.update(|s, _| s.send(SendHow::Queue));
    until(rt, seen, frame, "the queued prompt shows in the queue", |s| {
        queue_texts(s).iter().any(|t| t == "antre satu")
    })?;
    let admission = rt
        .state
        .active()
        .and_then(|o| o.queue().into_iter().find(|q| q.text == "antre satu"))
        .map(|q| q.admission_id)
        .ok_or("no admission for the queued prompt")?;
    let id = sid.clone();
    rt.update(move |s, _| s.dispatch(hermes_model::Event::CancelQueued { session_id: id, admission_id: admission }));
    until(rt, seen, frame, "the queued prompt is withdrawn", |s| !queue_texts(s).iter().any(|t| t == "antre satu"))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("prompt.cancel failed: {why}"));
    }
    ok("queue, then cancel (prompt.cancel)", "it reached the gateway's queue and left it");

    // 4. Steer the running turn with the button.
    until(rt, seen, frame, "a turn is running", |s| running(s))?;
    type_into(rt, "pakai bahasa Indonesia");
    rt.update(|s, _| s.send(SendHow::Steer));
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        frame(rt, seen);
    }
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("the steer failed: {why}"));
    }
    ok("steer (session.steer)", "accepted at the generation the app tracked");

    // 5. Stop with Esc-equivalent: the turn ends.
    until(rt, seen, frame, "a turn is running", |s| running(s))?;
    rt.update(|s, _| s.stop());
    until(rt, seen, frame, "the turn stops", |s| !running(s))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("session.interrupt failed: {why}"));
    }
    ok("stop (session.interrupt)", "the turn ended");

    // 6. Completions from the gateway: a slash command and a path.
    type_into(rt, "/he");
    until(rt, seen, frame, "slash completions", |s| s.completions().iter().any(|i| i.display == "/help"))?;
    ok("slash completion (complete.slash)", format!("{} items", rt.state.completions().len()));
    type_into(rt, "lihat @");
    until(rt, seen, frame, "path completions", |s| !s.completions().is_empty())?;
    ok("path completion (complete.path)", format!("{} items", rt.state.completions().len()));
    type_into(rt, "");
    rt.update(|s, _| s.close_popover());

    // 7. Attachments: an image from the clipboard, a file by path; both staged by the gateway, and
    // both ride in the next message.
    let png = base64_png();
    /// The attached file's directory goes on every path out, a failed check included.
    struct Dir(std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!("hermes-f2-attach-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _cleanup = Dir(dir.clone());
    let note = dir.join("catatan.txt");
    std::fs::write(&note, "isi catatan").map_err(|e| e.to_string())?;
    let (id, note_path) = (sid.clone(), note.to_string_lossy().into_owned());
    rt.update(move |s, _| {
        let items = vec![
            AttachItem { id: "img".into(), source: Source::Bytes { name: "titik.png".into(), bytes: png } },
            AttachItem { id: "txt".into(), source: Source::Path(note_path) },
        ];
        s.dispatch(hermes_model::Event::Attach { session_id: id, items });
    });
    until(rt, seen, frame, "the attachments are staged", |s| {
        s.model.composers.get(&sid).is_some_and(|c| {
            c.attachments.len() == 2
                && c.attachments.iter().all(|a| matches!(a.state, AttachState::Ready | AttachState::Failed(_)))
        })
    })?;
    let states: Vec<String> = rt
        .state
        .model
        .composers
        .get(&sid)
        .map(|c| c.attachments.iter().map(|a| format!("{} {:?}", a.name, a.state)).collect())
        .unwrap_or_default();
    if rt.state.model.composers.get(&sid).is_none_or(|c| c.attachments.iter().any(|a| a.state != AttachState::Ready)) {
        return Err(format!("an attachment was not staged: {states:?}"));
    }
    ok("attachments staged by the gateway", states.join(", "));
    type_into(rt, "apa isi lampiran ini?");
    rt.update(|s, _| s.send(SendHow::Default));
    until(rt, seen, frame, "the message with attachments is answered", |s| {
        idle_with(s, "apa isi lampiran") && !running(s)
    })?;
    let text = rt
        .state
        .active()
        .and_then(|o| {
            o.transcript.rows.iter().rev().find_map(|r| match &r.entry {
                hermes_model::transcript::Entry::User(u) if u.text.contains("apa isi lampiran") => Some(u.text.clone()),
                _ => None,
            })
        })
        .unwrap_or_default();
    // The gateway names the file by the path it stored it under.
    if !(text.contains("@file:") && text.contains("catatan.txt")) {
        return Err(format!("the file reference is not in the message: {text:?}"));
    }
    ok("send with attachments", format!("the message carries {:?}", text.lines().next().unwrap_or_default()));
    Ok(())
}

/// A 1x1 PNG.
fn base64_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00,
        0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xfc, 0xcf, 0xc0, 0x50, 0x0f, 0x00, 0x04, 0x85, 0x01, 0x80,
        0x84, 0xa9, 0x8c, 0x21, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ]
}

fn prompt_ids(s: &App) -> Vec<String> {
    s.active().map(|o| o.prompts.iter().map(|p| p.prompt_id.clone()).collect()).unwrap_or_default()
}

/// Send `text` as the user would, in the open session.
fn say(rt: &mut Runtime<App>, text: &str) {
    type_into(rt, text);
    rt.update(|s, _| s.send(hermes_model::composer::SendHow::Default));
}

/// What the gateway asks of a user mid-turn, answered through the app's own calls: a command
/// to approve (denied, then the turn goes on), a question (answered), and a turn stopped while it
/// waits. The gateway settles each prompt by its own rules.
fn answer_prompts(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    sid: &str,
) -> R<()> {
    use hermes_model::prompts::Choice;
    let idle = |s: &App| s.active().is_some_and(|o| !o.running && o.prompts.is_empty());
    let id = sid.to_owned();
    rt.update(move |s, _| s.open_session(&id));
    until(rt, seen, frame, "the session reads", |s| s.active().is_some_and(|o| o.revision.is_some()))?;
    until(rt, seen, frame, "the busy mode", |s| s.model.busy_modes.contains_key(sid))?;

    // 1. A dangerous command: the turn stops to ask, the card says what it would run.
    say(rt, "[bahaya] hapus folder");
    until(rt, seen, frame, "the approval", |s| !prompt_ids(s).is_empty())?;
    let approval = rt
        .state
        .active()
        .and_then(|o| o.prompts.first().and_then(|p| p.approval()))
        .ok_or("the prompt is not an approval")?;
    if !approval.command.contains("rm -rf") {
        return Err(format!("the approval does not show the command: {:?}", approval.command));
    }
    frame(rt, seen);
    rt.find("approval-deny").ok_or("no Reject button on screen")?;
    if !rt.state.model.needs_you(sid) {
        return Err("the session does not say it needs the user".into());
    }
    let (s_id, p_id) = (sid.to_owned(), rt.state.active().map(|o| o.prompts[0].prompt_id.clone()).unwrap_or_default());
    rt.update(move |s, _| s.answer_approval(&s_id, &p_id, Choice::Deny));
    until(rt, seen, frame, "the approval is settled and the turn ends", |s| idle(s))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("approval.respond failed: {why}"));
    }
    ok("approval: card, Reject, settled", format!("{:?} choices, turn ended", approval.choices));

    // 2. A question: pick the first choice and send it.
    say(rt, "[tanya] warna tema");
    until(rt, seen, frame, "the question", |s| !prompt_ids(s).is_empty())?;
    let clarify = rt
        .state
        .active()
        .and_then(|o| o.prompts.first().and_then(|p| p.clarify()))
        .ok_or("the prompt is not a question")?;
    let choice = clarify.choices.first().cloned().ok_or("the question has no choices")?;
    let (s_id, p_id) = (sid.to_owned(), rt.state.active().map(|o| o.prompts[0].prompt_id.clone()).unwrap_or_default());
    let pick = choice.clone();
    rt.update(move |s, _| {
        s.pick(&p_id, &pick, false);
        s.answer_clarify(&s_id, &p_id, false);
    });
    until(rt, seen, frame, "the question is settled and the turn ends", |s| idle(s))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("clarify.respond failed: {why}"));
    }
    ok("question: choice sent, settled", format!("{:?}", hermes_model::prompts::bare_choice(&choice)));

    // 3. Stop the turn while it waits: the card goes with it.
    say(rt, "[bahaya] sekali lagi");
    until(rt, seen, frame, "the approval again", |s| !prompt_ids(s).is_empty())?;
    rt.update(|s, _| s.stop());
    until(rt, seen, frame, "stopped with the prompt open", |s| idle(s))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("session.interrupt failed: {why}"));
    }
    ok("stop while an approval waits", "the prompt left with the turn");
    Ok(())
}
