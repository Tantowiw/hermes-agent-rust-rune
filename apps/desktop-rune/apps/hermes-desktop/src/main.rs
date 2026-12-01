//! Hermes desktop client. Thin binary: wiring only.
//!
//! `cargo run -p hermes-desktop` opens the window and connects (the connection the user's launch
//! mode names: `lastUsed` or `primary` in the shared store, else this computer's gateway). In
//! debug builds `cargo run -p hermes-desktop -- --snap target/shell.png --scene failed` renders a
//! scene headless, without connecting to anything.

use hermes_gateway::{GatewayEvent, Status};
use hermes_model::{Event, Text};
use hermes_native::bridge::{Bridge, BridgeConfig};
use hermes_native::store::Stores;
use hermes_native::{HermesCommand, LocalFacts, kv, logging, ssh};
use hermes_text::msg;
use hermes_ui::{App, Port, app_view, scenes};
use rune::{AppSpec, Tx, Waker};
use tracing::level_filters::LevelFilter;

/// A headless run (`--snap`, `--tree`, `--video`, ... as Rune decides) or a scene is a look at
/// the view with fixture state: it writes no log and connects to nothing (a scene's fixture would
/// otherwise dial its own connection, and save it).
fn offline() -> bool {
    rune::is_headless() || std::env::args().any(|a| a == "--scene" || a.starts_with("--scene="))
}

/// `desktop.log` under the machine's Hermes root (where Electron writes its own), with the panic
/// hook. Logging that cannot start never stops the app.
fn start_logging() {
    if offline() {
        return;
    }
    let Some(home) = hermes_native::resolve_hermes_home() else {
        eprintln!("hermes-desktop: no Hermes home found, so no desktop.log"); // i18n-ok: stderr, for whoever ran it
        return;
    };
    let path = logging::desktop_log_path(Stores::for_hermes_home(&home).root());
    match logging::init(path, LevelFilter::INFO) {
        Ok(_) => tracing::info!(version = env!("CARGO_PKG_VERSION"), "hermes-desktop-rune started"),
        Err(e) => eprintln!("hermes-desktop: no desktop.log: {e}"), // i18n-ok: stderr, for whoever ran it
    }
}

/// The bridge as the view's port.
struct BridgePort(Bridge);

impl Port for BridgePort {
    fn send(&self, commands: Vec<hermes_model::Command>) {
        self.0.send(commands);
    }

    fn drain(&self) -> Vec<Event> {
        self.0.drain()
    }

    fn open_electron(&self) -> Result<(), Text> {
        open_electron()
    }

    fn new_id(&self) -> String {
        hermes_native::bridge::new_id()
    }
}

/// No connection could be started (no Hermes home, no thread): the Electron app can still open.
struct NoBridge;

impl Port for NoBridge {
    fn send(&self, _: Vec<hermes_model::Command>) {}

    fn drain(&self) -> Vec<Event> {
        Vec::new()
    }

    fn open_electron(&self) -> Result<(), Text> {
        open_electron()
    }

    fn new_id(&self) -> String {
        hermes_native::bridge::new_id()
    }
}

/// The Electron app's bundle ids (`apps/desktop/product-identity.cjs`: the stable app, Light and
/// the bundled "Hermes Agent").
const ELECTRON_BUNDLES: [&str; 3] =
    ["com.nousresearch.hermes", "com.nousresearch.hermes-light", "com.nousresearch.hermes-bundled"];

/// Bring up the Electron app (macOS: the first of its variants installed; `open` returns at once).
fn open_electron() -> Result<(), Text> {
    if !cfg!(target_os = "macos") {
        return Err(msg!("electron.open_from_menu").into());
    }
    for bundle in ELECTRON_BUNDLES {
        let opened = std::process::Command::new("/usr/bin/open")
            .args(["-b", bundle])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if opened {
            return Ok(());
        }
    }
    Err(msg!("electron.not_installed").into())
}

/// Start the bridge for the machine's Hermes home; without one, say why.
/// Speak the saved language (`ui-preferences.json`, the Rune-only key), else the system's, else `en`.
fn choose_language(app: &mut App) {
    let saved = hermes_native::resolve_hermes_home()
        .and_then(|home| Stores::for_hermes_home(&home).read_prefs().ok())
        .and_then(|prefs| prefs.values.get(hermes_text::LOCALE_PREFERENCE).and_then(|v| v.as_str().map(str::to_owned)));
    let system = hermes_text::system_languages();
    app.prefer_languages(saved.iter().chain(&system).map(String::as_str));
}

fn setup(app: &mut App, waker: Waker) {
    if offline() {
        return;
    }
    choose_language(app);
    let Some(home) = hermes_native::resolve_hermes_home() else {
        let reason = msg!("startup.no_home").render(&app.i18n);
        app.set_port(Box::new(NoBridge));
        app.dispatch(Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Failed { reason }) });
        return;
    };
    let stores = Stores::for_hermes_home(&home);
    let config = BridgeConfig {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        ssh_control_dir: ssh::default_control_dir(stores.root()),
        stores,
        // `resolve_hermes` finds the program; the home is the resolved one.
        local: HermesCommand::new("hermes"),
        facts: LocalFacts::from_process(home),
        kv_root: kv::app_data_dir("hermes-desktop-rune"),
    };
    match Bridge::start(config, move || waker()) {
        Ok(bridge) => {
            // Quitting drops the state, so the bridge stops its gateway (the socket's Close, the
            // SSH master's exit) instead of the process ending under them.
            rune::orderly_exit();
            app.set_port(Box::new(BridgePort(bridge)));
        }
        Err(e) => {
            let reason = msg!("startup.no_thread", error = e).render(&app.i18n);
            app.set_port(Box::new(NoBridge));
            app.dispatch(Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Failed { reason }) });
        }
    }
}

fn poll(app: &mut App, now: f64, tx: &mut Tx) -> bool {
    app.drive(now, tx)
}

fn main() {
    start_logging();
    rune::run(AppSpec::<App> {
        scenes: scenes::SCENES,
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new("Hermes", (960.0, 640.0), App::default, app_view) // i18n-ok: the product's name
    });
}
