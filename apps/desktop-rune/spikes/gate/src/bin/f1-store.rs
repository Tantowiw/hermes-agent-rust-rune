//! Fase 1 store compatibility with the Electron app, the Rust half: what this client makes of
//! the shared stores another app wrote, and a write of its own for that app to read back. Driven
//! by `tests-js/electron-store.test.ts`, which runs Electron's own store modules on both sides.
//!
//! ```text
//! f1-store read  <root>   # JSON: the registry as read, how each connection dials, the prefs
//! f1-store write <root>   # saves, a sign-in, last-used and a preference, as the app would
//! f1-store settings <root> # the Settings screen's own forms (hermes-model) driving the store
//! ```
//!
//! Secrets never print: a connection's dial check says only whether it dials and whether a
//! token or sign-in is there.

use hermes_model::connections::{ConnectionSecrets, EditorKind};
use hermes_model::{Command, Event, State, step};
use hermes_native::bridge::sanitized_registry;
use hermes_native::remote;
use hermes_native::ssh::SshEntry;
use hermes_native::store::Stores;
use serde_json::{Map, Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(root)) = (args.first(), args.get(1)) else {
        eprintln!("usage: f1-store <read|write|settings> <root>");
        std::process::exit(2);
    };
    let stores = Stores::at(root);
    let outcome = match command.as_str() {
        "read" => read(&stores),
        "write" => write(&stores),
        "settings" => settings(&stores),
        other => Err(format!("unknown command {other}")),
    };
    match outcome {
        Ok(doc) => println!("{doc}"),
        Err(e) => {
            eprintln!("f1-store: {e}");
            std::process::exit(1);
        }
    }
}

/// How the app would dial one saved connection.
fn dial(stores: &Stores, connection: &Value) -> Value {
    let id = connection["id"].as_str().unwrap_or_default();
    match connection["kind"].as_str() {
        Some("local") => json!({"dials": "local"}),
        Some("ssh") => match SshEntry::from_entry(connection) {
            Ok(_) => json!({"dials": "ssh"}),
            Err(e) => json!({"error": e}),
        },
        _ => match stores.dial_snapshot(id) {
            Ok(snapshot) => {
                let has_token = snapshot.token.0.is_some();
                let signed_in = snapshot.tokens.0.is_some();
                match remote::target(&snapshot) {
                    Ok(_) => json!({"dials": "remote", "token": has_token, "signedIn": signed_in}),
                    Err(e) => json!({"error": e, "token": has_token, "signedIn": signed_in}),
                }
            }
            Err(e) => json!({"error": e.to_string()}),
        },
    }
}

fn read(stores: &Stores) -> Result<Value, String> {
    let registry = stores.read_registry().map_err(|e| e.to_string())?;
    let dials: Map<String, Value> = registry["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| (c["id"].as_str().unwrap_or_default().to_owned(), dial(stores, c)))
        .collect();
    let prefs = stores.read_prefs().map_err(|e| e.to_string())?;
    // The registry as read keeps secrets (envelopes included): the test compares them byte for
    // byte with what Electron wrote, so the plain ones are only the test's own fixtures.
    Ok(json!({"registry": registry, "dials": dials, "prefs": prefs.values}))
}

fn write(stores: &Stores) -> Result<Value, String> {
    let save = |payload: Value| -> Result<String, String> {
        let payload = payload.as_object().cloned().unwrap_or_default();
        let saved = stores.save_connection(&payload).map_err(|e| e.to_string())?;
        Ok(saved.entry["id"].as_str().unwrap_or_default().to_owned())
    };
    let ssh = save(json!({"kind": "ssh", "label": "From Rune", "host": "rune.lan", "user": "bob", "port": 2222}))?;
    let remote =
        save(json!({"kind": "remote", "label": "Rune remote", "url": "http://rune.lan:9119", "token": "rune-tok"}))?;
    let set =
        json!({"accessToken": "rune-at", "refreshToken": "rune-rt", "expiresAt": 99, "provider": "p", "userId": "u"});
    stores.sign_in("gw", &set, "https://gw.example").map_err(|e| e.to_string())?;
    stores.set_last_used(&ssh).map_err(|e| e.to_string())?;
    stores
        .write_prefs(&[("hermes.desktop.theme".to_owned(), Some("rune-dark".to_owned()))], false)
        .map_err(|e| e.to_string())?;
    Ok(json!({"saved": [ssh, remote]}))
}

/// Feed `events` to the model, run the store commands it asks for exactly as the bridge does, and
/// answer them. Returns the commands so a scenario can assert on what the form produced.
fn drive(stores: &Stores, state: &mut State, events: Vec<Event>) -> Result<Vec<Command>, String> {
    let mut asked = Vec::new();
    for event in events {
        for command in step(state, event) {
            let (generation, result) = match &command {
                Command::SaveConnection { generation, payload } => {
                    (*generation, stores.save_connection(payload).map(|_| ()))
                }
                Command::RemoveConnection { generation, id } => (*generation, stores.remove_connection(id).map(|_| ())),
                Command::SetPrimaryConnection { generation, id } => (*generation, stores.set_primary(id).map(|_| ())),
                Command::SetLaunchMode { generation, mode } => (*generation, stores.set_launch_mode(mode).map(|_| ())),
                _ => continue,
            };
            let registry = stores.read_registry().map_err(|e| e.to_string())?;
            let answered = Event::ConnectionStoreAnswered {
                generation,
                result: result.map_err(|e| hermes_model::Failure::new(e.to_string())),
            };
            step(state, Event::ConnectionRegistryLoaded { registry: sanitized_registry(&registry, &[]) });
            step(state, answered);
            asked.push(command);
        }
    }
    Ok(asked)
}

fn field(name: &str, value: &str) -> Event {
    Event::ConnectionField { field: name.into(), value: value.into() }
}

/// What a person does in Settings, event by event: the payloads that reach the shared store come
/// from the screen's own model, so the Electron half checks what this client really writes.
fn settings(stores: &Stores) -> Result<Value, String> {
    let mut state = State::default();
    let registry = stores.read_registry().map_err(|e| e.to_string())?;
    step(&mut state, Event::ConnectionRegistryLoaded { registry: sanitized_registry(&registry, &[]) });
    let editor_err =
        |state: &State| state.connection_center.editor.as_ref().map(|e| format!("{:?}", e.errors)).unwrap_or_default();

    // 1. Rename a sealed-token entry (and keep its sealed header) without typing any secret.
    drive(
        stores,
        &mut state,
        vec![
            Event::OpenConnectionEditor { id: Some("homelab".into()), kind: EditorKind::Remote },
            field("label", "Homelab renamed"),
            Event::SaveConnection { secrets: ConnectionSecrets::default() },
        ],
    )?;
    if state.connection_center.editor.is_some() {
        return Err(format!("renaming the sealed entry did not save: {}", editor_err(&state)));
    }

    // 2. A new URL + token entry with a typed token and one typed header.
    drive(
        stores,
        &mut state,
        vec![
            Event::OpenConnectionEditor { id: None, kind: EditorKind::Remote },
            field("label", "Typed remote"),
            field("url", "http://typed.lan:9119"),
            Event::ConnectionSecretTouched { field: "token".into(), header: None, empty: false },
            Event::ConnectionHeaderAdd,
            Event::ConnectionHeaderName { index: 0, name: "X-Proxy".into() },
            Event::ConnectionSecretTouched { field: "header".into(), header: Some(0), empty: false },
        ],
    )?;
    let secrets = ConnectionSecrets {
        token: Some(hermes_platform::Sensitive("typed-token".to_owned())),
        headers: vec![(0, hermes_platform::Sensitive("typed-header".to_owned()))],
    };
    drive(stores, &mut state, vec![Event::SaveConnection { secrets }])?;
    if state.connection_center.editor.is_some() {
        return Err(format!("the typed remote did not save: {}", editor_err(&state)));
    }

    // 3. Two SSH entries for the same host, told apart by remote profile.
    for (label, profile) in [("Studio coder", "coder"), ("Studio default", "")] {
        drive(
            stores,
            &mut state,
            vec![
                Event::OpenConnectionEditor { id: None, kind: EditorKind::Ssh },
                field("label", label),
                field("host", "studio.lan"),
                field("user", "alice"),
                field("remoteProfile", profile),
                Event::SaveConnection { secrets: ConnectionSecrets::default() },
            ],
        )?;
        if state.connection_center.editor.is_some() {
            return Err(format!("the SSH entry {label} did not save: {}", editor_err(&state)));
        }
    }

    // 4. Primary, launch mode, removal, and signing out of an OAuth remote.
    let after = stores.read_registry().map_err(|e| e.to_string())?;
    let id_of = |label: &str| {
        after["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["label"] == label)
            .and_then(|c| c["id"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("no entry labelled {label}"))
    };
    let typed_remote = id_of("Typed remote")?;
    let studio = id_of("Studio coder")?;
    drive(
        stores,
        &mut state,
        vec![
            Event::SetPrimaryConnection { id: studio.clone() },
            Event::SetLaunchMode { mode: "last-used".into() },
            Event::AskRemoveConnection { id: "stuck".into() },
            Event::RemoveConnection { id: "stuck".into() },
        ],
    )?;
    stores.sign_out("gw").map_err(|e| e.to_string())?;
    Ok(json!({"typedRemote": typed_remote, "studio": studio}))
}
