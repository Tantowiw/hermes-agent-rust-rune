//! Hermes desktop client. Thin binary: wiring only.
//!
//! `cargo run -p hermes-desktop` opens the window; in debug builds
//! `cargo run -p hermes-desktop -- --snap target/shell.png --scene dark` renders it headless.

use hermes_ui::{ShellState, shell_view};
use rune::AppSpec;

fn main() {
    rune::run(AppSpec::<ShellState> {
        scenes: &[("light", |s| s.dark = false), ("dark", |s| s.dark = true)],
        ..AppSpec::new("Hermes", (960.0, 640.0), ShellState::default, shell_view)
    });
}
