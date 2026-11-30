//! Fase 1 store compatibility with the Electron app, the Rust half: what this client makes of
//! the shared stores another app wrote, and a write of its own for that app to read back. Driven
//! by `tests-js/electron-store.test.ts`, which runs Electron's own store modules on both sides.
//!
//! ```text
//! f1-store read  <root>   # JSON: the registry as read, how each connection dials, the prefs
//! f1-store write <root>   # saves, a sign-in, last-used and a preference, as the app would
//! ```
//!
//! Secrets never print: a connection's dial check says only whether it dials and whether a
//! token or sign-in is there.

use hermes_native::remote;
use hermes_native::ssh::SshEntry;
use hermes_native::store::Stores;
use serde_json::{Map, Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(root)) = (args.first(), args.get(1)) else {
        eprintln!("usage: f1-store <read|write> <root>");
        std::process::exit(2);
    };
    let stores = Stores::at(root);
    let outcome = match command.as_str() {
        "read" => read(&stores),
        "write" => write(&stores),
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
        let (entry, _) = stores.save_connection(&payload).map_err(|e| e.to_string())?;
        Ok(entry["id"].as_str().unwrap_or_default().to_owned())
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
