//! Settings → Connections as a user drives it, pointer and keyboard: the delete confirmation, the
//! connection form (its fields, secrets, headers and errors), the dropdown, OAuth, and what the
//! page says about each connection.

use super::*;
use hermes_model::{EditorKind, OAuthWork};
use rune::Ime;

pub(super) fn element(rt: &Runtime<App>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// The accessibility node keyed `key`.
pub(super) fn a11y_node(rt: &Runtime<App>, key: &str) -> Option<serde_json::Value> {
    let tree = rt.accessibility_json();
    let mut nodes = Vec::new();
    a11y_nodes(tree.get("accessibility").unwrap_or(&tree), &mut nodes);
    nodes.into_iter().find(|n| n["key"] == key).cloned()
}

pub(super) fn sized(size: (f32, f32), build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let fake = Fake::default();
    let mut app = App::default();
    app.set_port(Box::new(fake.clone()));
    build(&mut app);
    app.poll();
    fake.sent.borrow_mut().clear();
    (Runtime::new(app, app_view, size, Env { system_dark: false, scale: 1.0 }), fake)
}

fn removes(commands: &[Command]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::RemoveConnection { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn click(rt: &mut Runtime<App>, (x, y): (f32, f32)) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

/// Tab until `key` has the focus.
pub(super) fn tab_to(rt: &mut Runtime<App>, key_name: &str) {
    for _ in 0..80 {
        if rt.presented_focus_key() == Some(key_name) {
            return;
        }
        key(rt, Key::Tab);
    }
    panic!("{key_name} is not reachable by Tab (focus on {:?})", rt.presented_focus_key());
}

/// The app's clock moves on by `seconds` (what the window's loop does every frame).
pub(super) fn clock(rt: &mut Runtime<App>, seconds: f64) {
    let now = rt.state.clock + seconds;
    rt.update(move |s, tx| {
        s.drive(now, tx);
    });
    rt.frame(1.0 / 60.0);
}

/// What double clicks on the rows' Delete did.
#[derive(Default)]
struct DoubleClicks {
    /// The dialog opened.
    opened: usize,
    /// Its destructive button opened under the pointer.
    under: usize,
    /// The second click deleted.
    deleted: Vec<String>,
}

/// Double click each row's Delete at `size` after scrolling by each of `scrolls`, the app's clock
/// moving `between` seconds between the clicks.
fn double_clicks(size: (f32, f32), scrolls: &[f32], between: f64) -> DoubleClicks {
    let mut out = DoubleClicks::default();
    for &scroll in scrolls {
        for id in ["vps", "lab", "sealed", "oauth"] {
            let (mut rt, fake) = sized(size, scenes::settings_connections);
            rt.frame(0.0);
            rt.frame(0.5);
            rt.wheel(size.0 / 2.0, size.1 / 2.0, scroll);
            for _ in 0..20 {
                rt.frame(1.0 / 60.0);
            }
            let Some((x, y)) = rt.find(&format!("conn-delete-{id}")) else { continue };
            if !(4.0..size.1 - 4.0).contains(&y) {
                continue;
            }
            click(&mut rt, (x, y));
            if rt.state.model.connection_center.confirm_remove.as_deref() != Some(id) {
                continue;
            }
            out.opened += 1;
            rt.frame(0.5);
            if element(&rt, "conn-delete-confirm-confirm").is_some_and(|e| {
                let [ex, ey, w, h] = e.rect;
                (ex..ex + w).contains(&x) && (ey..ey + h).contains(&y)
            }) {
                out.under += 1;
            }
            clock(&mut rt, between);
            click(&mut rt, (x, y));
            let gone = removes(&sent(&mut rt, &fake));
            if !gone.is_empty() {
                out.deleted
                    .push(format!("{size:?} scrolled {scroll}: conn-delete-{id} at ({x:.0},{y:.0}) removed {gone:?}"));
            }
        }
    }
    out
}

#[test]
fn a_double_click_on_delete_never_confirms_the_delete() {
    // The dialog's destructive button opens right under the Delete link that opened it for some
    // rows at some scroll offsets and window heights.
    let cases: [((f32, f32), Vec<f32>); 3] = [
        ((960.0, 640.0), (-190..=-40).step_by(6).map(|s| s as f32).collect()),
        ((960.0, 760.0), vec![0.0, -12.0]),
        ((390.0, 700.0), (-400..=400).step_by(50).map(|s| s as f32).collect()),
    ];
    let mut under = 0;
    for (size, scrolls) in &cases {
        let clicks = double_clicks(*size, scrolls, 0.1);
        assert!(clicks.opened > 4, "{size:?}: the dialog opened {} times", clicks.opened);
        assert!(clicks.deleted.is_empty(), "double clicks deleted:\n{}", clicks.deleted.join("\n"));
        under += clicks.under;
    }
    assert!(under > 0, "the sweep never put the destructive button under the pointer: it tests nothing");
    // Once the dialog has been read, its button deletes.
    let (mut rt, fake) = scene(scenes::settings_connections);
    rt.frame(0.0);
    press(&mut rt, "conn-delete-lab");
    clock(&mut rt, prompts::SETTLE_S + 0.05);
    press(&mut rt, "conn-delete-confirm-confirm");
    assert_eq!(removes(&sent(&mut rt, &fake)), ["lab"]);
}

#[test]
fn the_delete_dialog_focuses_the_safe_choice_and_enter_or_escape_keeps_the_entry() {
    let (mut rt, fake) = scene(scenes::settings_connections);
    rt.frame(0.0);
    tab_to(&mut rt, "conn-delete-lab");
    key(&mut rt, Key::Enter);
    rt.frame(0.5);
    assert_eq!(rt.presented_focus_key(), Some("conn-delete-confirm-cancel"), "the safe choice has the focus");
    clock(&mut rt, 5.0);
    // A second Enter (a repeat, a double tap) presses the safe choice.
    key(&mut rt, Key::Enter);
    assert!(rt.state.model.connection_center.confirm_remove.is_none());
    assert!(removes(&sent(&mut rt, &fake)).is_empty());
    press(&mut rt, "conn-delete-lab");
    key(&mut rt, Key::Escape);
    assert!(rt.state.model.connection_center.confirm_remove.is_none(), "Escape closes it");
    assert!(removes(&sent(&mut rt, &fake)).is_empty());
}

#[test]
fn a_header_row_says_what_is_wrong_with_it() {
    let (mut rt, fake) = scene(|app| {
        scenes::settings_connections(app);
        app.open_connection_editor(Some("lab".into()), EditorKind::Remote);
    });
    rt.frame(0.0);
    press(&mut rt, "conn-header-add");
    rt.update(|s, _| s.dispatch(Event::ConnectionHeaderName { index: 1, name: "X-Edge".into() }));
    press(&mut rt, "conn-save");
    rt.frame(0.5);
    assert!(sent(&mut rt, &fake).iter().all(|c| !matches!(c, Command::SaveConnection { .. })), "nothing saved");
    let error = element(&rt, "conn-header-1-error").expect("the row's error is on screen");
    assert_eq!(error.role, "alert");
    assert!(error.text.as_deref().is_some_and(|t| t.contains("header value")), "{:?}", error.text);
    let name = a11y_node(&rt, "header-name-1").expect("the row's name field");
    assert!(name["states"].as_array().is_some_and(|s| s.contains(&json!("invalid"))), "marked invalid: {name}");
}

#[test]
fn this_device_can_be_made_primary_and_used_again() {
    // The fixture uses the VPS, which is also the primary.
    let (mut rt, fake) = scene(scenes::settings_connections);
    rt.frame(0.0);
    rt.frame(0.5);
    assert!(element(&rt, "conn-use-vps").is_none() && element(&rt, "conn-primary-vps").is_none());
    assert!(element(&rt, "conn-edit-local").is_none() && element(&rt, "conn-delete-local").is_none());
    press(&mut rt, "conn-primary-local");
    let out = sent(&mut rt, &fake);
    assert!(out.iter().any(|c| matches!(c, Command::SetPrimaryConnection { id, .. } if id == "local")), "{out:?}");
    press(&mut rt, "conn-use-local");
    let out = sent(&mut rt, &fake);
    assert!(out.iter().any(|c| matches!(c, Command::Connect { connection_id: None, .. })), "{out:?}");
}

#[test]
fn a_cloud_entry_is_listed_read_only() {
    let (mut rt, _) = scene(scenes::settings_connections);
    rt.frame(0.0);
    rt.frame(0.5);
    assert!(element(&rt, "conn-row-cloud").is_some(), "the cloud entry is listed");
    assert!(element(&rt, "conn-edit-cloud").is_none() && element(&rt, "conn-delete-cloud").is_none());
    assert!(element(&rt, "conn-edit-lab").is_some() && element(&rt, "conn-delete-lab").is_some());
    rt.update(|s, _| s.open_connection_editor(Some("cloud".into()), EditorKind::Remote));
    assert!(rt.state.model.connection_center.editor.is_none());
}

#[test]
fn the_dropdown_is_operated_by_the_keyboard_alone() {
    let (mut rt, _) = scene(scenes::settings_new_remote);
    rt.frame(0.0);
    tab_to(&mut rt, "conn-auth-mode-trigger");
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.dropdown_open.as_deref(), Some("conn-auth-mode"));
    assert_eq!(rt.presented_focus_key(), Some("conn-auth-mode-option-token"), "the focus moves to the current choice");
    key(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("conn-auth-mode-option-oauth"));
    key(&mut rt, Key::Enter);
    let mode = rt.state.model.connection_center.editor.as_ref().map(|e| e.auth_mode.clone());
    assert_eq!(mode.as_deref(), Some("oauth"));
    assert!(rt.state.dropdown_open.is_none());
    assert_eq!(rt.presented_focus_key(), Some("conn-auth-mode-trigger"), "the focus is back on the trigger");
    // Escape in the list closes it, keeping the choice, the focus back on the trigger.
    key(&mut rt, Key::Enter);
    assert_eq!(rt.presented_focus_key(), Some("conn-auth-mode-option-oauth"));
    key(&mut rt, Key::Up);
    key(&mut rt, Key::Escape);
    assert!(rt.state.dropdown_open.is_none());
    assert_eq!(rt.presented_focus_key(), Some("conn-auth-mode-trigger"));
    let mode = rt.state.model.connection_center.editor.as_ref().map(|e| e.auth_mode.clone());
    assert_eq!(mode.as_deref(), Some("oauth"));
    // Closed, Up steps through the choices.
    key(&mut rt, Key::Up);
    let mode = rt.state.model.connection_center.editor.as_ref().map(|e| e.auth_mode.clone());
    assert_eq!(mode.as_deref(), Some("token"));
    // Tab out of an open list closes it.
    key(&mut rt, Key::Enter);
    key(&mut rt, Key::Tab);
    assert!(rt.state.dropdown_open.is_none(), "focus left the list: {:?}", rt.presented_focus_key());
}

#[test]
fn the_dropdown_closes_with_its_form() {
    let (mut rt, _) = scene(scenes::settings_new_remote);
    rt.frame(0.0);
    press(&mut rt, "conn-auth-mode-trigger");
    assert!(rt.state.dropdown_open.is_some());
    press(&mut rt, "conn-cancel");
    assert!(rt.state.dropdown_open.is_none());
    rt.update(|s, _| s.open_connection_editor(None, EditorKind::Remote));
    rt.frame(0.5);
    assert!(element(&rt, "conn-auth-mode-list").is_none(), "a new form opens with the list closed");
    // Open with the focus elsewhere (nothing leaves it as the form closes): closed with the form.
    rt.update(|s, _| s.dropdown_open = Some("conn-auth-mode".into()));
    rt.frame(0.5);
    assert!(element(&rt, "conn-auth-mode-list").is_some());
    rt.update(|s, _| s.dispatch(Event::CloseConnectionEditor));
    assert!(rt.state.dropdown_open.is_none(), "the list closed with its form");
}

#[test]
fn a_typed_token_reaches_the_save_command_and_nowhere_else_and_cancel_wipes_it() {
    let (mut rt, fake) = scene(scenes::settings_new_remote);
    rt.frame(0.0);
    tab_to(&mut rt, "conn-edit-label");
    typed(&mut rt, "Box");
    tab_to(&mut rt, "conn-edit-url");
    typed(&mut rt, "https://box.example");
    tab_to(&mut rt, "conn-edit-token");
    typed(&mut rt, "tok-SECRET-123456");
    rt.frame(0.5);
    let tree = rt.accessibility_json().to_string();
    let shown: Vec<String> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
    assert!(!tree.contains("tok-SECRET"), "the token is not in the accessibility tree");
    assert!(!shown.iter().any(|t| t.contains("tok-SECRET")), "nor drawn as text");
    assert!(!format!("{:?}", rt.state.model).contains("tok-SECRET"), "nor in the model");
    press(&mut rt, "conn-edit-token-reveal");
    let toggle = rt.accessibility_json().to_string();
    assert!(toggle.contains("\"checked\""), "the reveal toggle says it is on");
    press(&mut rt, "conn-save");
    let out = sent(&mut rt, &fake);
    let payload = out.iter().find_map(|c| match c {
        Command::SaveConnection { payload, .. } => Some(payload.clone()),
        _ => None,
    });
    assert_eq!(payload.as_ref().map(|p| p["token"].clone()), Some(json!("tok-SECRET-123456")), "{out:?}");
    assert!(!format!("{out:?}").contains("tok-SECRET"), "a printed command carries no secret");
    // Closing the form drops what was typed into it.
    press(&mut rt, "conn-cancel");
    assert!(rt.state.connection_form.secrets.is_empty() && rt.state.connection_form.fields.is_empty());
}

#[test]
fn removing_a_header_row_moves_what_was_typed_below_it_up() {
    let (mut rt, fake) = scene(|app| {
        scenes::settings_connections(app);
        app.open_connection_editor(Some("lab".into()), EditorKind::Remote);
    });
    rt.frame(0.0);
    press(&mut rt, "conn-header-add");
    tab_to(&mut rt, "header-name-1");
    typed(&mut rt, "X-Second");
    tab_to(&mut rt, "header-secret-1");
    typed(&mut rt, "second-value");
    press(&mut rt, "conn-header-remove-0");
    rt.frame(0.5);
    let name = rt.state.connection_form.fields.get("header-name-0").map(|e| e.text.clone());
    assert_eq!(name.as_deref(), Some("X-Second"), "the row below moved up with its typing");
    press(&mut rt, "conn-save");
    let payload = sent(&mut rt, &fake).into_iter().find_map(|c| match c {
        Command::SaveConnection { payload, .. } => Some(payload),
        _ => None,
    });
    assert_eq!(payload.map(|p| p["headers"].clone()), Some(json!({"X-Second": "second-value"})));
}

#[test]
fn composing_in_a_connection_field_holds_tab_and_the_commit_lands() {
    let (mut rt, _) = scene(scenes::settings_new_ssh);
    rt.frame(0.0);
    tab_to(&mut rt, "conn-edit-label");
    rt.ime(Ime::Preedit("にほん".to_owned(), Some((0, "にほん".len())), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composing());
    key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("conn-edit-label"), "Tab mid-word is the input method's");
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(1.0 / 60.0);
    let label = rt.state.model.connection_center.editor.as_ref().map(|e| e.label.clone());
    assert_eq!(label.as_deref(), Some("日本"));
    // Without a composition Tab moves on (the test above is not empty).
    key(&mut rt, Key::Tab);
    assert_ne!(rt.presented_focus_key(), Some("conn-edit-label"));
}

#[test]
fn oauth_says_whether_it_is_signed_in_and_its_result_and_a_sign_in_can_be_cancelled() {
    let (mut rt, fake) = scene(scenes::settings_oauth);
    rt.frame(0.0);
    let state = |rt: &Runtime<App>| element(rt, "conn-oauth-state").and_then(|e| e.text);
    assert!(state(&rt).is_some_and(|t| t.contains("Not signed in")), "{:?}", state(&rt));
    press(&mut rt, "conn-oauth-sign-in");
    assert!(sent(&mut rt, &fake).iter().any(|c| matches!(c, Command::OAuthSignIn { id } if id == "oauth")));
    rt.frame(0.5);
    let label = element(&rt, "conn-oauth-sign-in").and_then(|e| e.label);
    assert!(label.is_some_and(|l| l.contains("browser")), "the working state says what it waits for");
    press(&mut rt, "conn-oauth-cancel");
    assert!(sent(&mut rt, &fake).iter().any(|c| matches!(c, Command::OAuthCancel { id } if id == "oauth")));
    assert_eq!(rt.state.model.connection_center.oauth.get("oauth"), Some(&OAuthWork::Cancelling));
    let failed = hermes_model::Failure::said(hermes_text::msg!("conn.oauth.cancelled"), "the sign-in was cancelled");
    fake.events.borrow_mut().push(Event::OAuthProgress {
        id: "oauth".into(),
        action: "sign-in".into(),
        result: Err(failed),
    });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(0.5);
    let banner = element(&rt, "conn-banner").expect("the result is shown on the form where it was asked");
    assert!(banner.label.is_some_and(|l| l.contains("cancelled")));
    assert!(element(&rt, "conn-oauth-cancel").is_none());

    // The bridge reports the sign-in in the registry it pushes: the form says so.
    let mut registry = scenes::connections_registry();
    registry["connections"][4]["signedIn"] = json!(true);
    rt.update(move |s, _| s.dispatch(Event::ConnectionRegistryLoaded { registry }));
    rt.frame(0.5);
    assert!(state(&rt).is_some_and(|t| t.contains("Signed in")), "{:?}", state(&rt));
}

#[test]
fn a_header_row_fits_a_narrow_window() {
    let width = 390.0;
    let (mut rt, _) = narrow(width, scenes::settings_edit_headers);
    settle(&mut rt);
    for key_name in ["header-name-0", "header-secret-0", "header-secret-0-reveal", "conn-header-remove-0"] {
        let e = element(&rt, key_name).unwrap_or_else(|| panic!("{key_name} is laid out"));
        let [x, _, w, _] = e.rect;
        assert!(x >= 0.0 && x + w <= width, "{key_name} spans {x:.0}..{:.0} of {width}", x + w);
    }
    let value = element(&rt, "header-secret-0").expect("value field");
    assert!(value.rect[2] >= 150.0, "the value field is {:.0} pt wide", value.rect[2]);
}

#[test]
fn manage_connections_on_a_narrow_window_opens_the_connections_page() {
    let (mut rt, _) = narrow(390.0, |app| {
        scenes::connected(app, 4, false);
        app.dispatch(Event::ConnectionRegistryLoaded { registry: scenes::connections_registry() });
        app.picker_open = true;
    });
    settle(&mut rt);
    press(&mut rt, "connection-manage");
    settle(&mut rt);
    assert_eq!(rt.state.model.route, Route::Settings(SettingsPage::Connections));
    assert!(element(&rt, "connections").is_some(), "the connections, not the list of pages");
}

#[test]
fn the_connection_in_use_is_named_not_only_coloured() {
    let (mut rt, _) = scene(scenes::settings_connections);
    rt.frame(0.0);
    rt.frame(0.5);
    let in_use = a11y_node(&rt, "conn-in-use-vps").expect("the VPS row says it is in use");
    assert_eq!(in_use["name"].as_str(), Some("In use"), "{in_use}");
    assert!(a11y_node(&rt, "conn-in-use-lab").is_none());
}
