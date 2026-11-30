//! Hermes desktop client. Thin binary: wiring only.
//!
//! `cargo run -p hermes-desktop` opens the window; in debug builds
//! `cargo run -p hermes-desktop -- --snap target/shell.png --scene dark` renders it headless.

use hermes_native::logging;
use hermes_native::store::Stores;
use hermes_ui::{ShellState, shell_view};
use rune::AppSpec;
use tracing::level_filters::LevelFilter;

/// `desktop.log` under the machine's Hermes root (where Electron writes its own), with the panic
/// hook. Logging that cannot start never stops the app.
fn start_logging() {
    // A headless render (`--snap`, `--tree`, `--script`) is a test of the view: it writes no log.
    if std::env::args().any(|a| matches!(a.as_str(), "--snap" | "--tree" | "--script")) {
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

fn main() {
    start_logging();
    rune::run(AppSpec::<ShellState> {
        scenes: &[("light", |s| s.dark = false), ("dark", |s| s.dark = true)],
        ..AppSpec::new("Hermes", (960.0, 640.0), ShellState::default, shell_view)
    });
}
