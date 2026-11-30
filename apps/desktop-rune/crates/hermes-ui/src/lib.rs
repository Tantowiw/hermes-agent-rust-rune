//! Rune views for the Hermes client.
//!
//! Views are pure functions of state (`view(&App, &mut Cx) -> El`). They never touch the network
//! or the OS: [`App`] holds the `hermes_model` state and a [`Port`] the platform plugs in (the
//! desktop's bridge thread); [`App::poll`] drains the port's events into `hermes_model::step` and
//! hands the commands that returns back to it.
//!
//! - [`connection`]: the connection picker and the connection's status (finding or starting the
//!   gateway, reconnecting with the last reason, an update holding the install, a sign-in needed,
//!   a permanent failure with what to do about it).

pub mod connection;

use hermes_model::{Command, Event, State, step};
use rune::tok::{self, type_};
use rune::{Cx, El, col, row, text};

/// Where the model's commands go and its events come from (the desktop's bridge; a fake in
/// tests and scenes).
pub trait Port {
    fn send(&self, commands: Vec<Command>);
    fn drain(&self) -> Vec<Event>;
    /// Bring up the Electron app, where connections are added and sign-ins happen for now.
    fn open_electron(&self) -> Result<(), String>;
}

/// The app's whole state: the model and what only the view needs.
#[derive(Default)]
pub struct App {
    pub model: State,
    pub dark: bool,
    pub picker_open: bool,
    /// Why the last "open the Electron app" failed.
    pub electron_error: Option<String>,
    outbox: Vec<Command>,
    port: Option<Box<dyn Port>>,
}

impl App {
    pub fn set_port(&mut self, port: Box<dyn Port>) {
        self.port = Some(port);
    }

    /// Apply what happened; its commands go out on the next [`App::poll`].
    pub fn dispatch(&mut self, event: Event) {
        let commands = step(&mut self.model, event);
        self.outbox.extend(commands);
    }

    /// Commands not handed to the port yet (tests read them).
    pub fn outbox(&self) -> &[Command] {
        &self.outbox
    }

    /// The port's events into the model, the model's commands out. Whether anything changed.
    pub fn poll(&mut self) -> bool {
        let events = self.port.as_ref().map(|p| p.drain()).unwrap_or_default();
        let changed = !events.is_empty();
        for event in events {
            self.dispatch(event);
        }
        if let Some(port) = &self.port
            && !self.outbox.is_empty()
        {
            port.send(std::mem::take(&mut self.outbox));
        }
        changed
    }

    pub fn open_electron(&mut self) {
        self.electron_error = match &self.port {
            Some(port) => port.open_electron().err(),
            None => Some("no platform to open it with".into()),
        };
    }
}

/// The window: the sidebar (connection picker) and the main pane (the connection's status).
pub fn app_view(s: &App, cx: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let sidebar = col()
        .key("sidebar")
        .role("navigation")
        .label("Sidebar")
        .w(260.0)
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .fill(t.card)
        .child(text("Hermes").font(type_::TITLE).color(t.text))
        .child(connection::picker(s, cx));
    let main = col()
        .key("main")
        .role("main")
        .grow(1.0)
        .h_full()
        .padding(24.0)
        .gap(12.0)
        .fill(t.bg)
        .child(connection::status_panel(s, cx));
    row().w_full().h_full().fill(t.bg).child(sidebar).child(main)
}

#[cfg(test)]
mod tests;
