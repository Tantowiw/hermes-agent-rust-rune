//! Hermes desktop client. Thin binary: wiring only.
//!
//! `cargo run -p hermes-desktop` opens the window and connects (the connection the user's launch
//! mode names: `lastUsed` or `primary` in the shared store, else this computer's gateway). In
//! debug builds `cargo run -p hermes-desktop -- --snap target/shell.png --scene failed` renders a
//! scene headless, without connecting to anything.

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
fn setup(app: &mut App, waker: Waker) {
    if offline() {
        return;
    }
    // The bridge reads the saved language with the other stores; without one, the system's.
    let Some(home) = hermes_native::resolve_hermes_home() else {
        app.dispatch(hermes_native::bridge::languages(None, hermes_text::system_languages()));
        app.set_port(Box::new(NoBridge));
        app.failed_to_start(msg!("startup.no_home").into());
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
        browser: None,
    };
    match Bridge::start(config, move || waker()) {
        Ok(bridge) => {
            // Quitting drops the state, so the bridge stops its gateway (the socket's Close, the
            // SSH master's exit) instead of the process ending under them.
            rune::orderly_exit();
            app.set_port(Box::new(BridgePort(bridge)));
        }
        Err(e) => {
            app.dispatch(hermes_native::bridge::languages(None, hermes_text::system_languages()));
            app.set_port(Box::new(NoBridge));
            app.failed_to_start(msg!("startup.no_thread", error = e).into());
        }
    }
}

fn poll(app: &mut App, now: f64, tx: &mut Tx) -> bool {
    // The roster's "Active now" and "5m" read the wall clock; a scene keeps its fixture's.
    if !offline() {
        app.bots_ui.now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    }
    app.drive(now, tx)
}

/// Enter and Escape answer the card at the front only when nothing has the focus.
fn on_key(app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    app.global_key(ev, tx)
}

fn main() {
    start_logging();
    rune::run(AppSpec::<App> {
        scenes: scenes::SCENES,
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Hermes", (960.0, 640.0), App::default, app_view) // i18n-ok: the product's name
    });
}
