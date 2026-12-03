//! Serialized ui-preference writes for the bridge.

use super::Queue;
use crate::store::Stores;
use hermes_model::roster::RosterEvent;
use hermes_model::{Command, Event};
use hermes_text::msg;
use std::sync::Arc;
use std::thread::JoinHandle;

/// One preference writer thread. The channel is the queue: the model's writes reach the store in
/// submission order, and each one answers `PrefSaved` with its own serial.
pub(super) struct PrefWriter {
    tx: Option<std::sync::mpsc::Sender<(String, Option<String>, u64)>>,
    thread: Option<JoinHandle<()>>,
    queue: Arc<Queue<Event>>,
}

impl PrefWriter {
    pub(super) fn start(stores: Stores, queue: Arc<Queue<Event>>) -> PrefWriter {
        let (tx, rx) = std::sync::mpsc::channel::<(String, Option<String>, u64)>();
        let writer_queue = queue.clone();
        let thread = std::thread::Builder::new().name("hermes-prefs".into()).spawn(move || {
            while let Ok((key, value, serial)) = rx.recv() {
                let result = stores.write_prefs(&[(key.clone(), value)], false).map(|_| ()).map_err(|e| {
                    let detail = e.to_string();
                    msg!("roster.pref_failed", error = detail.as_str()).into()
                });
                writer_queue.push_all([Event::Roster(RosterEvent::PrefSaved { key, serial, result })]);
            }
        });
        match thread {
            Ok(thread) => PrefWriter { tx: Some(tx), thread: Some(thread), queue },
            Err(_) => PrefWriter { tx: None, thread: None, queue },
        }
    }

    pub(super) fn send(&self, key: String, value: Option<String>, serial: u64) {
        let queued = self.tx.as_ref().is_some_and(|tx| tx.send((key.clone(), value, serial)).is_ok());
        if !queued {
            let result = Err(msg!("roster.pref_failed", error = "the writer is not running").into());
            self.queue.push_all([Event::Roster(RosterEvent::PrefSaved { key, serial, result })]);
        }
    }
}

/// The one preference command the bridge owns before it needs a gateway connection.
pub(super) fn command(writer: &PrefWriter, command: Command) -> Option<Command> {
    match command {
        Command::SavePref { key, value, serial } => {
            writer.send(key, value, serial);
            None
        }
        command => Some(command),
    }
}

impl Drop for PrefWriter {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests;
