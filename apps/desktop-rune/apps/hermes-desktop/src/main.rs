//! Hermes desktop client. Thin binary: wiring only.
//!
//! `cargo run -p hermes-desktop` opens the window and connects (the connection the user's launch
//! mode names: `lastUsed` or `primary` in the shared store, else this computer's gateway). In
//! debug builds `cargo run -p hermes-desktop -- --snap target/shell.png --scene failed` renders a
//! scene headless, without connecting to anything.

use hermes_gateway::{GatewayEvent, Status};
use hermes_model::Event;
use hermes_native::bridge::{Bridge, BridgeConfig};
use hermes_native::store::Stores;
use hermes_native::{HermesCommand, LocalFacts, kv, logging, ssh};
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
        eprintln!("hermes-desktop: no Hermes home found, so no desktop.log");
        return;
    };
    let path = logging::desktop_log_path(Stores::for_hermes_home(&home).root());
    match logging::init(path, LevelFilter::INFO) {
        Ok(_) => tracing::info!(version = env!("CARGO_PKG_VERSION"), "hermes-desktop-rune started"),
        Err(e) => eprintln!("hermes-desktop: no desktop.log: {e}"),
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

    fn open_electron(&self) -> Result<(), String> {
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

    fn open_electron(&self) -> Result<(), String> {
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
fn open_electron() -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("open it from your applications menu".into());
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
    Err("it is not installed".into())
}

/// Start the bridge for the machine's Hermes home; without one, say why.
fn setup(app: &mut App, waker: Waker) {
    if offline() {
        return;
    }
    let Some(home) = hermes_native::resolve_hermes_home() else {
        let reason = "No Hermes home was found on this computer. Install Hermes first.".to_owned();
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
            let reason = format!("The app could not start its connection thread: {e}");
            app.set_port(Box::new(NoBridge));
            app.dispatch(Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Failed { reason }) });
        }
    }
}

fn poll(app: &mut App, _: f64, _: &mut Tx) -> bool {
    app.poll()
}

/// A named state for `--scene`.
type Scene = (&'static str, fn(&mut App));

/// The saved connections, the VPS chosen, then `status`.
fn fixture(app: &mut App, status: Option<Status>) {
    scenes::connected(app, 0, false);
    // `connected` made it Ready; a scene about another status says so.
    if let Some(status) = status {
        let epoch = app.model.epoch();
        app.dispatch(Event::Gateway { epoch, event: GatewayEvent::Status(status) });
    }
}

const SCENES: &[Scene] = &[
    ("light", |s| s.dark = false),
    ("dark", |s| s.dark = true),
    ("loading", |s| {
        scenes::connected(s, 0, false);
        s.model.status = None;
    }),
    ("starting", |s| fixture(s, Some(Status::Discovering))),
    ("connecting", |s| fixture(s, Some(Status::Connecting))),
    ("ready", |s| scenes::connected(s, 14, true)),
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
        scenes::connected(s, 14, true);
        s.picker_open = true;
    }),
    ("empty-session", scenes::empty_session),
    ("long-session", |s| scenes::long_session(s, 2_000)),
    ("streaming", scenes::streaming),
    ("tools", scenes::tools),
    ("replay-gap", scenes::replay_gap),
    ("model-picker", scenes::model_picker),
    ("model-confirm", scenes::model_confirm),
    ("composer", scenes::composer),
    ("composer-busy", scenes::composer_busy),
    ("composer-slash", scenes::composer_slash),
    ("composer-path", scenes::composer_path),
    ("composer-attachments", scenes::composer_attachments),
    ("queue", scenes::queue),
    ("approval", scenes::approval),
    ("approval-always", scenes::approval_always),
    ("clarify", scenes::clarify),
    ("clarify-multi", scenes::clarify_multi),
    ("sudo", scenes::sudo),
    ("secret", scenes::secret),
    ("install-sudo", scenes::install_sudo),
    ("waiting-elsewhere", scenes::waiting_elsewhere),
    ("streaming-dark", |s| {
        s.dark = true;
        scenes::streaming(s);
    }),
];

fn main() {
    start_logging();
    rune::run(AppSpec::<App> {
        scenes: SCENES,
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new("Hermes", (960.0, 640.0), App::default, app_view)
    });
}
