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
//! cargo run -p spike-gate --bin f2-bridge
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
    iso.start_mock(5, 0.01).await?;
    let sid = make_session(iso, &facts).await?;
    ok("a session with a reply", &sid);
    // The rest happens on the bridge's thread; this one only drives the UI loop.
    let hermes = iso.hermes.clone();
    let root = iso.root.clone();
    let home = iso.home();
    tokio::task::spawn_blocking(move || app(hermes, facts, root, home, sid))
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
    fn open_electron(&self) -> Result<(), String> {
        Err("not in a test".into())
    }
    fn new_id(&self) -> String {
        hermes_native::bridge::new_id()
    }
}

/// The app as a user runs it, headless: the view renders every frame, `poll` drains the bridge.
fn app(
    hermes: hermes_native::HermesCommand,
    facts: LocalFacts,
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    sid: String,
) -> R<()> {
    let config = BridgeConfig {
        version: "0.0.0-f2".into(),
        // No saved connections: the app opens this computer's gateway.
        stores: Stores::at(root.join("stores")),
        local: hermes,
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
    operate(&mut rt, &mut seen, &frame, &sid)?;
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
            return Err(format!("{what}: the gateway refused it: {why}"));
        }
        frame(rt, seen);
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
        return Err(format!("model.options: {why}"));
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
