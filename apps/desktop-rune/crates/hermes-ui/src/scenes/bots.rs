//! Bots pane fixtures: the real model fed the answers of a gateway's `profiles.list` (the shape
//! `tui_gateway/methods_profiles.py` answers), on one or two connections.

use super::{epoch, take};
use crate::App;
use hermes_gateway::{GatewayEvent, Status};
use hermes_model::roster::{self, RosterEvent, SidebarTab};
use hermes_model::{Command, Connection, Event, Tag, Text};
use serde_json::{Value, json};

/// The fixtures' wall clock (Unix seconds).
pub const NOW: f64 = 1_800_000_000.0;

/// A listed profile: `last` seconds before [`NOW`] its last message (none when `None`), and its
/// `hermes-bots` metadata.
pub fn bot(name: &str, display: &str, last: Option<f64>, preview: &str, meta: Value) -> Value {
    let mut row = json!({"name": name, "path": format!("/home/u/.hermes/profiles/{name}"),
        "is_default": name == "default", "display_name": display, "ui_meta_revisions": {"hermes-bots": 1}});
    if let Some(ago) = last {
        row["canonical_session"] = json!({"id": format!("c-{name}"), "resolved_id": format!("c-{name}"),
            "last_active": NOW - ago, "preview": preview});
    }
    if meta.as_object().is_some_and(|m| !m.is_empty()) {
        row["ui_meta"] = json!({"hermes-bots": meta});
    }
    row
}

/// This device, and with `vps` a saved SSH connection too.
fn connections(vps: bool) -> Vec<Connection> {
    let mut out = vec![Connection {
        id: "local".into(),
        kind: "local".into(),
        label: hermes_text::msg!("connection.this_device").into(),
        unusable: None,
    }];
    if vps {
        out.push(Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None });
    }
    out
}

/// Answer every read the model made: an empty session list, and `profiles` for the roster.
/// Returns the roster's poll clock if the model armed it meanwhile.
fn answer(app: &mut App, install: &str, profiles: &[Value]) -> Option<u64> {
    let mut clock = None;
    for command in take(app) {
        let tag = match command {
            Command::After { id, millis: roster::POLL_MS, .. } if id & roster::TIMER != 0 => {
                clock = Some(id);
                continue;
            }
            Command::Call { tag, .. } => tag,
            _ => continue,
        };
        let result = match &tag {
            Tag::ListSessions { .. } => json!({"sessions": [], "scope": "stored"}),
            Tag::Roster { .. } => json!({"install_id": install, "profiles": profiles, "bot_mode_protocol": true}),
            _ => continue,
        };
        app.dispatch(Event::Answered { tag, result: Ok(result) });
    }
    take(app);
    clock
}

fn ready(app: &mut App) {
    let e = epoch(app);
    app.dispatch(Event::Gateway { epoch: e, event: GatewayEvent::Status(Status::Ready) });
}

/// The app on `local` with the Bots tab open and `profiles` listed. Returns the poll clock.
pub fn on_local(app: &mut App, profiles: &[Value]) -> Option<u64> {
    start(app, profiles, false)
}

fn start(app: &mut App, profiles: &[Value], vps: bool) -> Option<u64> {
    app.bots_ui.now = NOW;
    app.dispatch(Event::ConnectionsLoaded { connections: connections(vps), last_used: None });
    ready(app);
    let clock = answer(app, "install-local", profiles);
    app.dispatch(Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    take(app);
    clock
}

pub fn team() -> Vec<Value> {
    vec![
        bot("default", "Hermes", Some(30.0), "Morning summary is ready.", json!({})),
        bot("scout", "Scout", Some(400.0), "Found three flights under budget.", json!({})),
        bot("writer", "Writer", Some(7_200.0), "Draft two is in the shared folder.", json!({})),
        bot("ops", "Ops", Some(90_000.0), "Disk usage is back under 70%.", json!({})),
        bot("research-assistant", "Research Assistant", Some(200_000.0), "Summarised the five papers.", json!({})),
        bot("coach", "Coach", None, "", json!({})),
        bot("ledger", "Ledger", Some(3_000.0), "Invoices for March are filed.", json!({})),
    ]
}

pub fn bots_empty(app: &mut App) {
    on_local(app, &[]);
}

/// Many bots; one has new mail since the list was first read (the poll clock fired once).
pub fn bots_many(app: &mut App) {
    let clock = on_local(app, &team());
    let mut later = team();
    later[1] = bot("scout", "Scout", Some(10.0), "Booked: Tuesday 09:40, aisle seat.", json!({}));
    if let Some(id) = clock {
        app.dispatch(Event::Page(hermes_model::PageEvent::Elapsed { epoch: 0, id }));
    }
    answer(app, "install-local", &later);
}

/// Bots on this device and on a VPS (the VPS is in use; this device's rows are what was read last).
pub fn bots_two_connections(app: &mut App) {
    start(app, &team()[..3], true);
    app.dispatch(Event::SelectConnection { connection_id: Some("vps".into()) });
    ready(app);
    let vps = vec![
        bot("default", "Hermes", Some(120.0), "Backups finished.", json!({})),
        bot("scout", "Scout", Some(5_000.0), "Watching the deploy.", json!({})),
    ];
    answer(app, "install-vps", &vps);
}

/// A hidden bot at work right now (the eye's dot), the hidden bots shown.
pub fn bots_hidden(app: &mut App) {
    let mut profiles = team();
    profiles[3] = bot("ops", "Ops", Some(20.0), "Disk usage is back under 70%.", json!({"hidden": true}));
    profiles[5] = bot("coach", "Coach", None, "", json!({"hidden": true}));
    on_local(app, &profiles);
    app.dispatch(Event::Roster(RosterEvent::ToggleHidden));
}

/// Two sections with members, one deleted a moment ago (its Undo bar shows).
pub fn bots_sections(app: &mut App) {
    let section = |id: &str, name: &str| json!({"sectionId": id, "sectionName": name});
    let mut profiles = team();
    profiles[1] = bot("scout", "Scout", Some(400.0), "Found three flights under budget.", section("travel", "Travel"));
    profiles[2] = bot("writer", "Writer", Some(7_200.0), "Draft two is in the shared folder.", section("work", "Work"));
    profiles[6] = bot("ledger", "Ledger", Some(3_000.0), "Invoices for March are filed.", section("work", "Work"));
    on_local(app, &profiles);
    for (id, name) in [("work", "Work"), ("travel", "Travel"), ("later", "Later")] {
        app.dispatch(Event::Roster(RosterEvent::CreateSection { id: id.into(), name: name.into() }));
    }
    app.dispatch(Event::Roster(RosterEvent::DeleteSection { id: "later".into() }));
    take(app);
}

/// A bot's options menu open (on the first row, so the whole menu is on screen).
pub fn bots_menu(app: &mut App) {
    bots_sections(app);
    app.bots_ui.menu = Some(("local".into(), "ledger".into()));
}

/// A new section being named for a bot.
pub fn bots_naming(app: &mut App) {
    on_local(app, &team());
    app.start_new_section(Some(("local".into(), "scout".into())));
    if let Some(naming) = app.bots_ui.naming.as_mut() {
        naming.edit.replace_text("Clients");
    }
}

/// A bot of the connection not in use was clicked: the pane says how to reach it.
pub fn bots_passive(app: &mut App) {
    bots_two_connections(app);
    app.open_bot(&("local".into(), "writer".into()));
}
