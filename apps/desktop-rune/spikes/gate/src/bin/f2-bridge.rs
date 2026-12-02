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
//! cargo run -p spike-gate --bin f2-bridge             # sessions, composer, edits, slash commands, queue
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
        browser: None,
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
        providers_and_profiles(&mut rt, &mut seen, &frame, &home, &sid)?;
        operate(&mut rt, &mut seen, &frame, &sid, &root)?;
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

/// The Models page, the presets and the profiles, as a user drives them, against the isolated
/// gateway: a fake API key saved and removed (`.env` of the temporary home is read back), the
/// account providers listed (no sign-in is started: that would reach a real provider), the main
/// model written, a session's reasoning and speed set, a profile created, looked at (its session
/// list is its own and the connection is the same), edited, renamed and deleted (its folder is
/// read back). Nothing outside the temporary home is touched.
fn providers_and_profiles(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    home: &std::path::Path,
    sid: &str,
) -> R<()> {
    use hermes_model::models::{self, Auth, Outcome};
    use hermes_model::{PageEvent, SettingsPage};
    let env_text = || std::fs::read_to_string(home.join(".env")).unwrap_or_default();

    // ---- the Models page ----
    rt.update(|s, _| s.open_settings(SettingsPage::Models));
    until(rt, seen, frame, "the Models page reads", |s| {
        let page = &s.model.models_page;
        (page.catalog.options.is_some() || page.catalog.error.is_some())
            && s.model.rest.slot(&hermes_model::RestSlot::new("oauth-list")).is_some_and(|slot| !slot.loading)
    })?;
    if let Some(why) = &rt.state.model.models_page.catalog.error {
        return Err(format!("model.options (include_unconfigured): {}", why.english()));
    }
    let rows = models::rows(&rt.state.model);
    let key_provider = rows
        .iter()
        .find(|r| r.auth == Auth::ApiKey && !r.connected && r.key_env.is_some())
        .cloned()
        .ok_or("the gateway lists no API-key provider that is not connected")?;
    let accounts = models::accounts(&rt.state.model);
    ok(
        "the Models page reads providers",
        format!("{} providers, {} account providers, {} to key", rows.len(), accounts.len(), key_provider.slug),
    );
    if accounts.is_empty() {
        return Err(format!("/api/providers/oauth listed nothing: {:?}", models::accounts_failure(&rt.state.model)));
    }

    let fake_key = "sk-f2-FAKE-key-not-real-0000";
    let env_var = key_provider.key_env.clone().unwrap_or_default();
    let slug = key_provider.slug.clone();
    rt.update({
        let slug = slug.clone();
        move |s, _| {
            let mut typed = rune::TextEdit::default().secure();
            typed.replace_text(fake_key);
            s.models_ui.keys.insert(slug.clone(), typed);
            s.save_provider_key(&slug);
        }
    });
    until(rt, seen, frame, "the key is saved", |s| s.model.models_page.outcomes.contains_key(&slug))?;
    match rt.state.model.models_page.outcomes.get(&slug) {
        Some(Outcome::Saved) => {}
        other => return Err(format!("saving the fake key for {slug} came to {other:?}")),
    }
    if !env_text().contains(&format!("{env_var}={fake_key}")) {
        return Err(format!("{env_var} is not in the isolated .env after the save"));
    }
    if rt.state.models_ui.keys.get(&slug).is_some_and(|typed| !typed.text.is_empty()) {
        return Err("the typed key stays in the field after it was saved".into());
    }
    if !models::rows(&rt.state.model).iter().any(|r| r.slug == slug && r.connected) {
        return Err(format!("{slug} is not connected after its key was saved"));
    }
    ok("a fake API key is saved (model.save_key)", format!("{env_var} in the isolated .env"));

    // Disconnect: the question, then its yes.
    rt.update({
        let slug = slug.clone();
        move |s, _| {
            s.dispatch(Event::Page(PageEvent::AskDisconnectProvider { slug: slug.clone() }));
            s.dispatch(Event::Page(PageEvent::DisconnectProvider { slug }));
        }
    });
    until(rt, seen, frame, "the provider is disconnected", |s| {
        matches!(s.model.models_page.outcomes.get(&slug), Some(Outcome::Disconnected | Outcome::Failed(_)))
    })?;
    if let Some(Outcome::Failed(why)) = rt.state.model.models_page.outcomes.get(&slug) {
        return Err(format!("model.disconnect: {}", why.english()));
    }
    if env_text().contains(fake_key) {
        return Err("the fake key is still in the isolated .env after the disconnect".into());
    }
    ok("the provider is disconnected (model.disconnect)", "the key is gone from the isolated .env");

    // The main model, the same one: written for the profile, asked about first when guarded.
    if let Some((model, provider)) = models::main_model(&rt.state.model) {
        rt.update({
            let (model, provider) = (model.clone(), provider.clone());
            move |s, _| s.dispatch(Event::Page(PageEvent::SetMainModel { provider, model }))
        });
        until(rt, seen, frame, "the main model is answered", |s| {
            let main = &s.model.models_page.main;
            main.working.is_none() && (main.applied.is_some() || main.error.is_some() || main.confirm.is_some())
        })?;
        if rt.state.model.models_page.main.confirm.is_some() {
            rt.update(|s, _| s.dispatch(Event::Page(PageEvent::ConfirmMainModel)));
            until(rt, seen, frame, "the confirmed main model is answered", |s| {
                let main = &s.model.models_page.main;
                main.working.is_none() && (main.applied.is_some() || main.error.is_some())
            })?;
        }
        if let Some(why) = &rt.state.model.models_page.main.error {
            return Err(format!("POST /api/model/set: {}", why.english()));
        }
        ok("the main model is written", format!("{model} ({provider})"));
    }

    // ---- the presets of the session ----
    let id = sid.to_owned();
    rt.update(move |s, _| s.open_session(&id));
    until(rt, seen, frame, "the session reads", |s| s.active().is_some_and(|o| o.revision.is_some()))?;
    let id = sid.to_owned();
    rt.update(move |s, _| s.set_reasoning(&id, "high"));
    until(rt, seen, frame, "the reasoning pick is answered", |s| {
        s.active().is_some_and(|o| o.edit.as_ref().is_none_or(|e| e.state != hermes_model::edits::EditState::Working))
    })?;
    let outcome = rt.state.active().and_then(|o| o.edit.as_ref().map(|e| format!("{:?}", e.state)));
    let effort = rt.state.active().map(|o| models::effort_of(&o.info)).unwrap_or_default();
    match (&outcome, effort.as_str()) {
        (None, "high") => ok("the reasoning effort is set (session.mutate)", "applied, session.info says high"),
        (Some(deferred), _) if deferred.contains("Deferred") => {
            ok("the reasoning effort is set (session.mutate)", "deferred to the next turn")
        }
        _ => return Err(format!("setting the reasoning effort came to {outcome:?}, effort {effort:?}")),
    }
    // The mock model has no fast mode: the gateway refuses, and the refusal is shown in words.
    let id = sid.to_owned();
    rt.update(move |s, _| s.set_speed(&id, "fast"));
    let t = Instant::now();
    while rt
        .state
        .active()
        .is_some_and(|o| o.edit.as_ref().is_some_and(|e| e.state == hermes_model::edits::EditState::Working))
    {
        if t.elapsed() > Duration::from_secs(60) {
            return Err("the speed pick was never answered".into());
        }
        frame(rt, seen);
    }
    match rt.state.active().and_then(|o| o.edit.as_ref().map(|e| e.state.clone())) {
        Some(hermes_model::edits::EditState::Failed(why)) if why.name() == Some("edit.fast_unavailable") => {
            ok("the speed pick is refused for a model with no fast mode (config.set fast)", why.english());
        }
        None => ok("the speed is set (config.set fast)", "applied"),
        other => return Err(format!("the speed pick came to {other:?}")),
    }
    rt.update(|s, _| {
        if let Some(id) = s.model.active_session.clone() {
            s.dispatch(Event::DismissEdit { session_id: id });
        }
    });

    // ---- profiles ----
    let listed = |s: &App, name: &str| s.model.profiles.list.rows.iter().any(|r| r.name == name);
    rt.update(|s, _| s.open_settings(SettingsPage::Profiles));
    until(rt, seen, frame, "the profiles are listed", |s| s.model.profiles.list.loaded)?;
    let epoch = rt.state.model.epoch();
    rt.update(|s, _| {
        s.dispatch(Event::Page(PageEvent::OpenProfileDialog { kind: hermes_model::profiles::DialogKind::Create }));
        let serial = s.model.profiles.dialog.as_ref().map_or(0, |d| d.serial);
        s.dispatch(Event::Page(PageEvent::SubmitProfileDialog {
            serial,
            name: "f2-work".into(),
            description: "made by f2-bridge".into(),
            clone_from: None,
        }));
    });
    until(rt, seen, frame, "the profile is created", |s| {
        s.model.profiles.dialog.as_ref().is_none_or(|d| d.error.is_some()) && listed(s, "f2-work")
            || s.model.profiles.dialog.as_ref().is_some_and(|d| d.error.is_some())
    })?;
    if let Some(why) = rt.state.model.profiles.dialog.as_ref().and_then(|d| d.error.as_ref()) {
        return Err(format!("POST /api/profiles: {}", why.english()));
    }
    if !home.join("profiles").join("f2-work").is_dir() {
        return Err("the profile's folder is not in the isolated home".into());
    }
    ok("a profile is created (native-profile-create)", "the folder is in the isolated home");

    // Looking at it: the connection stays, the session list is the profile's own.
    rt.update(|s, _| s.select_profile("f2-work"));
    until(rt, seen, frame, "the profile's own session list", |s| s.model.sessions.loaded)?;
    if rt.state.model.epoch() != epoch || rt.state.model.status != Some(Status::Ready) {
        return Err("looking at another profile redialed the connection".into());
    }
    if rt.state.model.sessions.rows.iter().any(|r| r.session_id == sid) {
        return Err("the new profile's session list shows the default profile's session".into());
    }
    ok("looking at the profile keeps the connection", "its session list does not hold the default's session");
    rt.update(|s, _| s.select_profile("default"));
    until(rt, seen, frame, "the default's list is back", |s| {
        s.model.sessions.loaded && s.model.sessions.rows.iter().any(|r| r.session_id == sid)
    })?;
    ok("looking at the default again lists its session", "same connection");

    // The editor.
    rt.update(|s, _| s.dispatch(Event::Page(PageEvent::OpenProfileDetail { name: "f2-work".into() })));
    until(rt, seen, frame, "the editor reads", |s| {
        s.model.profiles.detail.as_ref().is_some_and(|d| d.described.is_some() || d.error.is_some())
    })?;
    let described =
        rt.state.model.profiles.detail.as_ref().and_then(|d| d.described.clone()).ok_or("profiles.describe failed")?;
    if described.description != "made by f2-bridge" {
        return Err(format!("the description read back is {:?}", described.description));
    }
    rt.update(|s, _| {
        let serial = s.model.profiles.detail.as_ref().map_or(0, |d| d.serial);
        s.dispatch(Event::Page(PageEvent::SaveProfileDetail { serial, description: "edited".into(), pin: None }));
    });
    until(rt, seen, frame, "the editor saves", |s| {
        s.model.profiles.detail.as_ref().is_some_and(|d| !d.saving && d.saved.is_some())
    })?;
    if !matches!(rt.state.model.profiles.detail.as_ref().and_then(|d| d.saved.clone()), Some(Ok(()))) {
        return Err("profiles.configure did not apply the description".into());
    }
    let yaml = std::fs::read_to_string(home.join("profiles").join("f2-work").join("profile.yaml")).unwrap_or_default();
    if !yaml.contains("edited") {
        return Err(format!("profile.yaml does not hold the description: {yaml:?}"));
    }
    rt.update(|s, _| s.dispatch(Event::Page(PageEvent::CloseProfileDetail)));
    ok("the profile is edited (profiles.describe / configure)", "profile.yaml holds the description");

    // Rename, then delete (native-profile-registry).
    rt.update(|s, _| {
        s.dispatch(Event::Page(PageEvent::OpenProfileDialog {
            kind: hermes_model::profiles::DialogKind::Rename { from: "f2-work".into() },
        }));
        let serial = s.model.profiles.dialog.as_ref().map_or(0, |d| d.serial);
        s.dispatch(Event::Page(PageEvent::SubmitProfileDialog {
            serial,
            name: "f2-work2".into(),
            description: String::new(),
            clone_from: None,
        }));
    });
    until(rt, seen, frame, "the profile is renamed", |s| {
        s.model.profiles.dialog.is_none() && listed(s, "f2-work2") && !listed(s, "f2-work")
            || s.model.profiles.dialog.as_ref().is_some_and(|d| d.error.is_some())
    })?;
    if let Some(why) = rt.state.model.profiles.dialog.as_ref().and_then(|d| d.error.as_ref()) {
        return Err(format!("PATCH /api/profiles: {}", why.english()));
    }
    if !home.join("profiles").join("f2-work2").is_dir() || home.join("profiles").join("f2-work").exists() {
        return Err("the renamed profile's folder is not where it should be".into());
    }
    ok("the profile is renamed (native-profile-registry)", "the folder moved");
    rt.update(|s, _| {
        s.dispatch(Event::Page(PageEvent::OpenProfileDialog {
            kind: hermes_model::profiles::DialogKind::Delete { name: "f2-work2".into() },
        }));
        let serial = s.model.profiles.dialog.as_ref().map_or(0, |d| d.serial);
        s.dispatch(Event::Page(PageEvent::SubmitProfileDialog {
            serial,
            name: String::new(),
            description: String::new(),
            clone_from: None,
        }));
    });
    until(rt, seen, frame, "the profile is deleted", |s| {
        s.model.profiles.dialog.is_none() && !listed(s, "f2-work2")
            || s.model.profiles.dialog.as_ref().is_some_and(|d| d.error.is_some())
    })?;
    if let Some(why) = rt.state.model.profiles.dialog.as_ref().and_then(|d| d.error.as_ref()) {
        return Err(format!("DELETE /api/profiles: {}", why.english()));
    }
    if home.join("profiles").join("f2-work2").exists() {
        return Err("the deleted profile's folder is still there".into());
    }
    ok("the profile is deleted", "its folder is gone");
    // A fake key never reaches anything printed.
    if seen.iter().any(|line| line.contains("FAKE")) {
        return Err("the fake key reached the status log".into());
    }
    rt.update(|s, _| s.navigate(hermes_model::Route::Chat));
    Ok(())
}

/// What a user does with a session: open it, rename it, look at the models, archive it. Every
/// request goes to the real gateway, which answers or refuses it by its own rules.
fn operate(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    sid: &str,
    root: &std::path::Path,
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

    // Compress the context, several turns in (`session.mutate` `compress`). The mock model may
    // not summarize — the owner's own receipt decides: a compression, or a "nothing to compress"
    // report. Either way the answer is its own, the report is a transcript notice, and the
    // session reads and continues after it.
    let notice_count = |s: &App| {
        s.active()
            .map(|o| {
                o.transcript
                    .rows
                    .iter()
                    .filter(|r| matches!(&r.entry, hermes_model::transcript::Entry::Notice { kind, .. } if kind == "compress"))
                    .count()
            })
            .unwrap_or(0)
    };
    let before = notice_count(&rt.state);
    let id = sid.to_owned();
    rt.update(move |s, _| {
        let request_id = hermes_native::bridge::new_id();
        s.dispatch(hermes_model::Event::CompressSession { session_id: id, focus: None, literal: false, request_id });
    });
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(120)
        && rt
            .state
            .active()
            .is_some_and(|o| matches!(&o.edit, Some(e) if e.state == hermes_model::edits::EditState::Working))
    {
        frame(rt, seen);
    }
    match rt.state.active().and_then(|o| o.edit.as_ref().map(|e| e.state.clone())) {
        None => {}
        Some(hermes_model::edits::EditState::Failed(why)) => {
            return Err(format!("the compression was refused: {}", why.english()));
        }
        other => return Err(format!("the compression came to {other:?}")),
    }
    until(rt, seen, frame, "the compress report is a transcript notice", |s| notice_count(s) > before)?;
    let report = rt
        .state
        .active()
        .and_then(|o| {
            o.transcript.rows.iter().find_map(|r| match &r.entry {
                hermes_model::transcript::Entry::Notice { kind, text } if kind == "compress" => Some(text.english()),
                _ => None,
            })
        })
        .unwrap_or_default();
    ok("compress (session.mutate)", format!("the owner's report: {:?}", report.chars().take(80).collect::<String>()));
    rt.update(|s, _| {
        if let Some(id) = s.model.active_session.clone() {
            s.dispatch(hermes_model::Event::DismissEdit { session_id: id });
        }
    });

    // The session continues after it: a message goes out and the turn starts.
    type_into(rt, "sesudah kompres");
    rt.update(|s, _| s.send(hermes_model::composer::SendHow::Default));
    until(rt, seen, frame, "a turn runs after the compression", |s| {
        s.active().is_some_and(|o| {
            o.running
                || o.transcript.rows.iter().any(
                    |r| matches!(&r.entry, hermes_model::transcript::Entry::User(u) if u.text == "sesudah kompres"),
                )
        })
    })?;
    until(rt, seen, frame, "the turn after the compression ends", |s| s.active().is_some_and(|o| !o.running))?;
    ok("the session continues after the compression", "a message sent, its turn ended");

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

    // Commands, a large paste and the queue run in a session of their own (`/new`); this one is
    // opened again for the archive.
    commands_and_queue(rt, seen, frame, root)?;
    let id = sid.to_owned();
    rt.update(move |s, _| s.open_session(&id));
    until(rt, seen, frame, "the first session is back", |s| {
        s.active()
            .is_some_and(|o| o.revision.is_some() && o.read_error.is_none() && o.title() == Some("Judul dari Rune"))
    })?;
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

/// The queued prompts that wait (the one running now is not one of them).
fn waiting_texts(s: &App) -> Vec<String> {
    s.active()
        .map(|o| o.queue().into_iter().filter(|q| q.status != "started").map(|q| q.text).collect())
        .unwrap_or_default()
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

/// The lines the open session's transcript holds that a command wrote.
fn command_notices(s: &App) -> Vec<String> {
    s.active()
        .map(|o| {
            o.transcript
                .rows
                .iter()
                .filter_map(|r| match &r.entry {
                    hermes_model::transcript::Entry::Notice { kind, text } if kind == "slash" => Some(text.english()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The first file named `name_prefix*` under `dir`, with its content.
fn find_file(dir: &std::path::Path, name_prefix: &str) -> Option<(std::path::PathBuf, String)> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name_prefix) {
                return Some(found);
            }
        } else if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(name_prefix)) {
            return Some((path.clone(), std::fs::read_to_string(&path).unwrap_or_default()));
        }
    }
    None
}

/// Slash commands, a large paste and the queue's edits against the real gateway: `/new` makes a
/// session (so the one the earlier steps archived is left alone), a command's output and a command
/// that is not one come back as lines of the transcript, a skill runs as a message that shows as its
/// invocation, a large paste is staged by the gateway and its text is in the file it names, a queued
/// prompt is edited, moved to the back and handed to the running turn, and Up walks what was sent.
fn commands_and_queue(
    rt: &mut Runtime<App>,
    seen: &mut Vec<String>,
    frame: &dyn Fn(&mut Runtime<App>, &mut Vec<String>),
    root: &std::path::Path,
) -> R<()> {
    use hermes_model::composer::{AttachState, ComposeEvent, SendHow};
    let old = rt.state.model.active_session.clone().ok_or("no session on screen")?;
    let running = |s: &App| s.active().is_some_and(|o| o.running);
    let idle = |s: &App| s.active().is_some_and(|o| !o.running && o.prompts.is_empty());

    // /new
    say(rt, "/new");
    until(rt, seen, frame, "/new opens a session", |s| s.model.active_session.as_deref().is_some_and(|a| a != old))?;
    let sid = rt.state.model.active_session.clone().unwrap_or_default();
    if !rt.state.model.open.contains_key(&old) {
        return Err("/new closed the session it was typed in".into());
    }
    ok("/new (session.create)", format!("{sid} opened, {old} left alone"));

    // The session's command catalog, read when it opened.
    until(rt, seen, frame, "the command catalog", |s| s.model.slash.catalog(&sid).is_some())?;
    let skill = rt
        .state
        .active()
        .and_then(|o| {
            o.info.get("skills").and_then(|s| s.as_object()).and_then(|m| {
                m.values().filter_map(|names| names.as_array()).flatten().find_map(|n| n.as_str().map(str::to_owned))
            })
        })
        .ok_or("the session names no skill to run")?;
    ok("commands.catalog", format!("read for the new session; a skill to run: /{skill}"));

    // A command the gateway runs: its output is a line of the transcript, not a prompt.
    say(rt, "/status");
    until(rt, seen, frame, "/status answers", |s| !command_notices(s).is_empty())?;
    if rt.state.active().is_some_and(|o| o.running || !o.transcript.queued.is_empty()) {
        return Err("a command was sent as a prompt".into());
    }
    let first = command_notices(&rt.state).remove(0);
    ok("/status (slash.exec)", format!("{:?}", first.lines().take(2).collect::<Vec<_>>().join(" | ")));

    // A command with no desktop surface says so and asks the gateway nothing.
    say(rt, "/logs");
    until(rt, seen, frame, "/logs is refused locally", |s| command_notices(s).len() >= 2)?;
    ok("/logs (no desktop surface)", format!("{:?}", command_notices(&rt.state).last().cloned().unwrap_or_default()));

    // Not a command the gateway knows: the dispatcher's answer, said as it is.
    say(rt, "/nonexistent-zzz hallo");
    until(rt, seen, frame, "an unknown command is answered", |s| command_notices(s).len() >= 3)?;
    ok("an unknown command", format!("{:?}", command_notices(&rt.state).last().cloned().unwrap_or_default()));

    // A skill is a directive: sent as a message, shown as the invocation.
    say(rt, &format!("/{skill} halo"));
    until(rt, seen, frame, "the skill's turn starts", |s| running(s))?;
    let shown = rt.state.active().and_then(|o| {
        o.transcript
            .queued
            .iter()
            .map(|u| u.text.clone())
            .chain(o.transcript.rows.iter().filter_map(|r| match &r.entry {
                hermes_model::transcript::Entry::User(u) => Some(u.text.clone()),
                _ => None,
            }))
            .find(|t| t.contains(&skill))
    });
    if shown.is_none() {
        return Err(format!("the skill's invocation is not in the transcript: {:?}", command_notices(&rt.state)));
    }
    rt.update(|s, _| s.stop());
    until(rt, seen, frame, "the skill's turn stops", |s| !running(s))?;
    ok("a skill command (command.dispatch)", format!("ran as a message shown as {:?}", shown.unwrap_or_default()));

    // A large paste: staged by the gateway, its words in the file the message names.
    let marker = format!("marker-{}", hermes_native::bridge::new_id());
    let body = format!("{marker}\n{}", "baris log yang panjang. ".repeat(200));
    let (id, text) = (sid.clone(), body.clone());
    rt.update(move |s, _| {
        s.dispatch(hermes_model::Event::Compose(ComposeEvent::PasteText { session_id: id, id: "paste1".into(), text }));
    });
    until(rt, seen, frame, "the paste is staged", |s| {
        s.model.composers.get(&sid).is_some_and(|c| {
            c.attachments.len() == 1 && matches!(c.attachments[0].state, AttachState::Ready | AttachState::Failed(_))
        })
    })?;
    if rt.state.model.composers[&sid].attachments[0].state != AttachState::Ready {
        return Err(format!("the paste was not staged: {:?}", rt.state.model.composers[&sid].attachments[0].state));
    }
    type_into(rt, "ringkas lampiran ini");
    rt.update(|s, _| s.send(SendHow::Default));
    until(rt, seen, frame, "the pasted message is answered", |s| {
        idle(s) && !s.active().is_some_and(|o| !o.transcript.queued.is_empty())
    })?;
    let (path, content) = find_file(root, "pasted_content_").ok_or("the gateway kept no pasted_content file")?;
    if !content.contains(&marker) {
        return Err(format!("the staged file {} does not hold the pasted text", path.display()));
    }
    ok(
        "a large paste (file.attach)",
        format!(
            "{} chars staged as {}",
            body.chars().count(),
            path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
        ),
    );

    // Up walks what was sent.
    let last = rt
        .state
        .active()
        .and_then(|o| {
            o.transcript.rows.iter().rev().find_map(|r| match &r.entry {
                hermes_model::transcript::Entry::User(u) => Some(u.text.clone()),
                _ => None,
            })
        })
        .ok_or("no message was sent")?;
    let id = sid.clone();
    rt.update(move |s, _| {
        s.dispatch(hermes_model::Event::Compose(ComposeEvent::HistoryOlder { session_id: id }));
        s.poll();
    });
    let drafted = rt.state.model.drafts.get(&sid).cloned().unwrap_or_default();
    if drafted != last.trim() {
        return Err(format!("Up did not recall the last message: {drafted:?} vs {last:?}"));
    }
    type_into(rt, "");
    ok("Up recalls the last message", format!("{:?}", drafted.chars().take(40).collect::<String>()));

    // The queue: while a turn runs, two prompts wait; one is edited, one moved, the next taken.
    say(rt, "mulai pekerjaan panjang");
    until(rt, seen, frame, "a turn is running", |s| running(s))?;
    for text in ["antre A", "antre B"] {
        type_into(rt, text);
        rt.update(|s, _| s.send(SendHow::Queue));
        let want = text.to_owned();
        until(rt, seen, frame, "the prompt is queued", move |s| queue_texts(s).contains(&want))?;
    }
    let offered: Vec<(String, Vec<String>)> =
        rt.state.active().map(|o| o.queue().into_iter().map(|q| (q.text, q.controls)).collect()).unwrap_or_default();
    let editable = |s: &App, text: &str| {
        s.active()
            .and_then(|o| o.queue().into_iter().find(|q| q.text == text))
            .is_some_and(|q| hermes_model::composer::queue::can_edit(&s.model, &sid, &q.admission_id))
    };
    if !editable(&rt.state, "antre A") {
        // Reported as it is: a gateway that does not offer `replace` has no edit to test.
        println!("  SKIP queue edit                        the gateway offers {offered:?}");
    } else {
        rt.update(|s, _| s.edit_queued(None));
        // The newest editable row opens: B. Walk back to A, change it and save.
        let id = sid.clone();
        rt.update(move |s, _| {
            s.dispatch(hermes_model::Event::Compose(ComposeEvent::StepQueueEdit { session_id: id, newer: false }));
            s.poll();
        });
        if rt.state.model.drafts.get(&sid).map(String::as_str) != Some("antre A") {
            return Err(format!("the edit did not open the first row: {:?}", rt.state.model.drafts.get(&sid)));
        }
        type_into(rt, "antre A diubah");
        rt.update(|s, _| s.send(SendHow::Default));
        until(rt, seen, frame, "the edit is saved", |s| {
            queue_texts(s).iter().any(|t| t == "antre A diubah") && !queue_texts(s).iter().any(|t| t == "antre A")
        })?;
        let order = waiting_texts(&rt.state);
        if order != ["antre B", "antre A diubah"] {
            return Err(format!("the replacement is not at the back: {order:?}"));
        }
        if hermes_model::composer::queue::editing(&rt.state.model, &sid).is_some() {
            return Err("the edit stayed open after it was saved".into());
        }
        ok("edit a queued prompt (prompt.replace_queued)", format!("queue is now {order:?}"));

        let admission = rt
            .state
            .active()
            .and_then(|o| o.queue().into_iter().find(|q| q.text == "antre B"))
            .map(|q| q.admission_id)
            .ok_or("no admission for B")?;
        rt.update(move |s, _| s.move_queued_to_back(&admission));
        until(rt, seen, frame, "B moves to the back", |s| waiting_texts(s) == ["antre A diubah", "antre B"])?;
        ok("move a queued prompt to the back", format!("{:?}", waiting_texts(&rt.state)));
    }
    let steerable =
        rt.state.active().map(|o| o.queue().iter().any(|q| q.controls.iter().any(|c| c == "steer"))).unwrap_or(false);
    if steerable {
        let before = waiting_texts(&rt.state).len();
        let id = sid.clone();
        rt.update(move |s, _| {
            s.dispatch(hermes_model::Event::Compose(ComposeEvent::TakeNextQueued { session_id: id }))
        });
        until(rt, seen, frame, "the next queued prompt is taken", move |s| waiting_texts(s).len() < before)?;
        ok("take the next queued prompt (Cmd+Shift+K)", format!("{before} -> {}", waiting_texts(&rt.state).len()));
    } else {
        println!("  SKIP take the next queued prompt       no row offers steer: {offered:?}");
    }
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("a queue control failed: {why}"));
    }
    // Leave nothing running.
    rt.update(|s, _| s.stop());
    until(rt, seen, frame, "the turn stops", |s| !running(s))?;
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
    // The Settings steps before this left the window on a Settings page: back to the chat, whose
    // cards are what this step looks at.
    rt.update(|s, _| s.navigate(hermes_model::Route::Chat));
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

    // 2b. A question answered by typing: a choice written in other letters is that choice; any other
    // words are the free-text answer. Neither is sent as a message.
    say(rt, "[tanya] warna lagi");
    until(rt, seen, frame, "the second question", |s| !prompt_ids(s).is_empty())?;
    let again = rt
        .state
        .active()
        .and_then(|o| o.prompts.first().and_then(|p| p.clarify()))
        .and_then(|c| c.choices.first().cloned())
        .ok_or("the second question has no choices")?;
    let typed = hermes_model::prompts::bare_choice(&again).to_uppercase();
    say(rt, &typed);
    until(rt, seen, frame, "the typed choice settles the question", |s| idle(s))?;
    if let Some(why) = control_error(&rt.state) {
        return Err(format!("clarify.respond (typed) failed: {why}"));
    }
    if rt.state.active().is_some_and(|o| o.transcript.queued.iter().any(|u| u.text.eq_ignore_ascii_case(&typed))) {
        return Err("a typed answer was also sent as a message".into());
    }
    ok("question answered by typing a choice", format!("{typed:?}"));

    // 2c. Typing a word that reads like consent never approves a command: it is a message, queued
    // behind the turn that waits, and the card stays.
    say(rt, "[bahaya] coba setuju");
    until(rt, seen, frame, "the approval for the typing check", |s| !prompt_ids(s).is_empty())?;
    say(rt, "once");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        frame(rt, seen);
    }
    if rt.state.active().is_some_and(|o| o.prompts.is_empty() || o.prompts.iter().any(|p| p.answered)) {
        return Err("typing a word answered the approval".into());
    }
    ok("typing \"once\" does not approve", "the card still waits; the words are a message");
    rt.update(|s, _| s.stop());
    until(rt, seen, frame, "stopped with the approval open", |s| idle(s))?;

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
