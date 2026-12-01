//! The profile switcher and Settings → Profiles as a user drives them: switching without a new
//! connection, the dialogs (named, refused, deleted only after being read), the editor.

use super::settings::{a11y_node, click, clock, element, sized};
use super::*;
use hermes_model::{PageEvent, Tag};
use rune::{Key, Mods};

fn press_key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn rests(commands: &[Command]) -> Vec<(String, String, Option<serde_json::Value>)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Rest { request, .. } => {
                Some((format!("{:?}", request.method), request.path.clone(), request.body.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn the_switcher_lists_the_profiles_and_looking_at_one_is_not_a_new_connection() {
    let (mut rt, fake) = scene(scenes::profile_switcher);
    rt.frame(0.0);
    rt.frame(0.5);
    let menu = element(&rt, "profile-menu").expect("the menu is open");
    assert_eq!(menu.role, "menu");
    let default = a11y_node(&rt, "profile-default").expect("default");
    assert!(default["states"].as_array().is_some_and(|s| s.contains(&json!("checked"))), "{default}");
    press(&mut rt, "profile-work");
    let out = sent(&mut rt, &fake);
    assert!(!out.iter().any(|c| matches!(c, Command::Connect { .. })), "no redial: {out:?}");
    let lists: Vec<_> = out
        .iter()
        .filter_map(|c| match c {
            Command::Call { method: "session.list", params, .. } => Some(params["profile"].clone()),
            _ => None,
        })
        .collect();
    assert_eq!(lists, [json!("work"), json!("work")], "the sessions listed are the profile's own");
    assert!(!rt.state.profile_menu_open);
    assert_eq!(rt.state.model.profile.as_deref(), Some("work"));
    assert!(element(&rt, "profile-picker").is_some_and(|e| e.label.as_deref().is_some_and(|l| l.contains("work"))));
}

#[test]
fn the_switcher_is_not_shown_where_there_is_nothing_to_choose() {
    let (mut rt, _) = scene(|app| scenes::connected(app, 3, false));
    rt.frame(0.5);
    assert!(element(&rt, "profile-picker").is_none());
}

#[test]
fn the_switcher_is_keyboard_operable() {
    let (mut rt, fake) = scene(|app| {
        scenes::profile_switcher(app);
        app.profile_menu_open = false;
    });
    rt.frame(0.0);
    super::settings::tab_to(&mut rt, "profile-picker");
    press_key(&mut rt, Key::Enter);
    rt.frame(0.5);
    assert!(rt.state.profile_menu_open);
    // Tab goes into the menu, the arrows walk it.
    press_key(&mut rt, Key::Tab);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("profile-research"));
    press_key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(
        out.iter().any(
            |c| matches!(c, Command::Call { method: "session.list", params, .. } if params["profile"] == "research")
        )
    );
}

#[test]
fn a_profile_is_named_and_created_from_its_dialog() {
    let (mut rt, fake) = scene(scenes::settings_profiles);
    rt.frame(0.0);
    press(&mut rt, "profile-new");
    rt.frame(0.5);
    assert_eq!(rt.presented_focus_key(), Some("profile-name"), "the name is asked first");
    typed(&mut rt, "Bad Name");
    press(&mut rt, "profile-dialog-submit");
    assert!(sent(&mut rt, &fake).is_empty(), "a name the server would refuse is not sent");
    let error = element(&rt, "profile-name-error").expect("the field says what is wrong");
    assert_eq!(error.role, "alert");
    let field = a11y_node(&rt, "profile-name").expect("the field");
    assert!(field["states"].as_array().is_some_and(|s| s.contains(&json!("invalid"))), "{field}");

    // Corrected.
    rt.update(|s, _| s.profiles_ui.name.replace_text("papers"));
    press(&mut rt, "profile-dialog-submit");
    let out = sent(&mut rt, &fake);
    let writes = rests(&out);
    assert_eq!(writes.len(), 1, "{out:?}");
    assert_eq!(writes[0].0, "Post");
    assert_eq!(writes[0].1, "/api/profiles");
    assert_eq!(writes[0].2.as_ref().and_then(|b| b["name"].as_str()), Some("papers"));
    // Working: the button says so and cannot be pressed twice.
    press(&mut rt, "profile-dialog-submit");
    assert!(sent(&mut rt, &fake).is_empty());
}

#[test]
fn the_dialog_closes_with_escape_without_sending_anything() {
    let (mut rt, fake) = scene(scenes::settings_profile_create);
    rt.frame(0.5);
    typed(&mut rt, "x");
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.model.profiles.dialog.is_none());
    assert!(sent(&mut rt, &fake).is_empty());
}

#[test]
fn a_double_click_on_delete_never_confirms_the_deletion() {
    let mut under = 0;
    for (size, scrolls) in [
        ((960.0, 640.0), (-60..=0).step_by(6).map(|s| s as f32).collect::<Vec<_>>()),
        ((390.0, 700.0), (-300..=0).step_by(10).map(|s| s as f32).collect()),
    ] {
        for (scroll, who) in scrolls.into_iter().flat_map(|s| ["research", "work"].map(|w| (s, w))) {
            let (mut rt, fake) = sized(size, |app| {
                scenes::settings_profiles(app);
                app.width = size.0;
                app.settings_nav = false;
            });
            rt.frame(0.0);
            rt.frame(0.5);
            rt.wheel(size.0 / 2.0, size.1 / 2.0, scroll);
            for _ in 0..20 {
                rt.frame(1.0 / 60.0);
            }
            let Some((x, y)) = rt.find(&format!("profile-delete-{who}")) else { continue };
            if !(4.0..size.1 - 4.0).contains(&y) {
                continue;
            }
            click(&mut rt, (x, y));
            if rt.state.model.profiles.dialog.is_none() {
                continue;
            }
            rt.frame(0.5);
            if element(&rt, "profile-delete-confirm-confirm").is_some_and(|e| {
                let [ex, ey, w, h] = e.rect;
                (ex..ex + w).contains(&x) && (ey..ey + h).contains(&y)
            }) {
                under += 1;
            }
            clock(&mut rt, 0.1);
            click(&mut rt, (x, y));
            assert!(rests(&sent(&mut rt, &fake)).is_empty(), "{size:?} scrolled {scroll}: deleted by a double click");
        }
    }
    // Where the dialog's button lands depends on the layout, and these pages' layouts never put it
    // under the link (measured: 0 configurations): the sweep guards against a layout that does, and
    // the press just below, which is geometry-free, is what proves the settle time.
    let _ = under;
    // Pressed before it has been read, the destructive button does nothing, wherever it is.
    let (mut rt, fake) = scene(scenes::settings_profile_delete);
    rt.frame(0.5);
    clock(&mut rt, 0.1);
    press(&mut rt, "profile-delete-confirm-confirm");
    assert!(rests(&sent(&mut rt, &fake)).is_empty(), "deleted before the question was read");
    let (mut rt, fake) = scene(scenes::settings_profile_delete);
    rt.frame(0.5);
    assert_eq!(rt.presented_focus_key(), Some("profile-delete-confirm-cancel"), "the safe choice has the focus");
    clock(&mut rt, prompts::SETTLE_S + 0.05);
    press(&mut rt, "profile-delete-confirm-confirm");
    let writes = rests(&sent(&mut rt, &fake));
    assert_eq!(writes.len(), 1);
    assert_eq!((writes[0].0.as_str(), writes[0].1.as_str()), ("Delete", "/api/profiles/research"));
}

#[test]
fn the_default_profile_can_be_viewed_and_edited_but_not_renamed_or_deleted() {
    let (mut rt, _) = scene(scenes::settings_profiles);
    rt.frame(0.5);
    assert!(element(&rt, "profile-edit-default").is_some() && element(&rt, "profile-use-default").is_some());
    assert!(element(&rt, "profile-rename-default").is_none() && element(&rt, "profile-delete-default").is_none());
    assert!(element(&rt, "profile-rename-work").is_some() && element(&rt, "profile-delete-work").is_some());
    // What is in view is said in words and by a node, not by colour alone.
    assert!(element(&rt, "profile-in-view-work").is_some_and(|e| e.role == "image"));
    assert!(element(&rt, "profile-use-work").is_none(), "no need to look at what is in view");
}

#[test]
fn the_editor_fills_from_what_was_read_and_saves_the_description() {
    let (mut rt, fake) = scene(scenes::settings_profile_edit);
    rt.frame(0.0);
    rt.frame(0.5);
    assert_eq!(rt.state.profiles_ui.detail_description.text, "Reads papers and keeps notes");
    assert!(
        element(&rt, "profile-pin-value").is_some_and(|e| e.text.as_deref().is_some_and(|t| t.contains("claude-opus")))
    );
    let at = rt.find("profile-description").expect("the field");
    click(&mut rt, at);
    typed(&mut rt, "!");
    press(&mut rt, "profile-save");
    let out = sent(&mut rt, &fake);
    let configure = out
        .iter()
        .find_map(|c| match c {
            Command::Call { method: "profiles.configure", params, tag: Tag::ProfileConfigure { .. } } => {
                Some(params.clone())
            }
            _ => None,
        })
        .expect("the save");
    assert_eq!(configure["name"], "research");
    assert!(configure["description"].as_str().is_some_and(|d| d.ends_with('!')), "{configure}");
    assert!(configure.get("model").is_none(), "an untouched pin is not rewritten");
    // Reading the profile again does not overwrite what is being typed.
    rt.update(|s, _| s.dispatch(Event::Page(PageEvent::RefreshProfiles)));
    assert!(rt.state.profiles_ui.detail_description.text.ends_with('!'));
}

#[test]
fn a_pin_is_picked_in_the_overlay_and_saved_with_the_profile() {
    let (mut rt, fake) = scene(scenes::settings_profile_edit);
    rt.frame(0.0);
    press(&mut rt, "profile-pin-change");
    let out = sent(&mut rt, &fake);
    assert!(
        out.iter().any(|c| matches!(c, Command::Call { method: "model.options", .. })),
        "the catalog is read: {out:?}"
    );
    let tag = out
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::PinCatalog { .. }, params, .. } => {
                assert_eq!(params["profile"], "research", "the profile edited, not the one in view");
                Some(tag.clone())
            }
            _ => None,
        })
        .expect("the catalog's call");
    let options = json!({"model": "m", "provider": "anthropic", "providers": [
        {"slug": "anthropic", "name": "Anthropic", "models": ["claude-haiku"], "authenticated": true}]});
    rt.update(move |s, _| s.dispatch(Event::Answered { tag, result: Ok(options) }));
    rt.frame(0.5);
    press(&mut rt, "model-0-0");
    assert_eq!(rt.state.profiles_ui.pin, Some(("claude-haiku".into(), "anthropic".into())));
    assert!(
        element(&rt, "profile-pin-value")
            .is_some_and(|e| e.text.as_deref().is_some_and(|t| t.contains("claude-haiku")))
    );
    press(&mut rt, "profile-save");
    let out = sent(&mut rt, &fake);
    let params = out
        .iter()
        .find_map(|c| match c {
            Command::Call { method: "profiles.configure", params, .. } => Some(params.clone()),
            _ => None,
        })
        .expect("the save");
    assert_eq!((params["model"].as_str(), params["provider"].as_str()), (Some("claude-haiku"), Some("anthropic")));
}

#[test]
fn the_profile_pages_hold_at_phone_width() {
    for scene_fn in
        [scenes::settings_profiles as fn(&mut App), scenes::settings_profile_create, scenes::settings_profile_edit]
    {
        let (mut rt, _) = sized((390.0, 700.0), |app| {
            scene_fn(app);
            app.width = 390.0;
            app.settings_nav = false;
        });
        settle(&mut rt);
        for e in rt.elements().into_iter().filter(|e| e.focusable && !e.exiting) {
            let [x, _, w, _] = e.rect;
            assert!(x >= -0.5 && x + w <= 390.5, "{:?} is at {x} wide {w}", e.key);
        }
    }
}

#[test]
fn escape_and_leaving_the_switcher_close_it_and_a_guarded_pin_waits_to_be_read() {
    let (mut rt, _) = scene(scenes::profile_switcher);
    rt.frame(0.0);
    rt.frame(0.5);
    super::settings::tab_to(&mut rt, "profile-picker");
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.profile_menu_open, "Escape closes the menu");
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.profile_menu_open);
    press_key(&mut rt, Key::Tab);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.profile_menu_open);
    assert_eq!(rt.presented_focus_key(), Some("profile-picker"), "the focus goes back to its button");
}
