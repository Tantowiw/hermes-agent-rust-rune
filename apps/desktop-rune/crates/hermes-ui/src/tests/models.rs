//! Settings → Models and the model overlay as a user drives them: a key typed, saved and never
//! shown, the question before credentials go, the picker by keyboard, its presets, a sign-in's panel.

use super::settings::{a11y_node, click, clock, element, sized};
use super::*;
use hermes_model::Tag;
use rune::{Key, Mods};

fn calls<'a>(commands: &'a [Command], method: &str) -> Vec<&'a serde_json::Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { method: m, params, .. } if *m == method => Some(params),
            _ => None,
        })
        .collect()
}

fn press_key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

/// Click the element keyed `key` (to focus a field) without any pointer travel.
fn click_on(rt: &mut Runtime<App>, key: &str) {
    rt.frame(0.0);
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn tree(rt: &Runtime<App>) -> String {
    rt.accessibility_json().to_string()
}

#[test]
fn a_key_is_saved_once_and_never_shown_and_its_field_clears_only_when_saved() {
    let (mut rt, fake) = scene(scenes::settings_models);
    rt.frame(0.0);
    // Nothing typed: Save sends nothing.
    press(&mut rt, "provider-save-openrouter");
    assert!(sent(&mut rt, &fake).is_empty());

    click_on(&mut rt, "provider-key-openrouter");
    typed(&mut rt, "sk-or-SECRET-123");
    let shown = tree(&rt);
    assert!(!shown.contains("SECRET"), "the key is in the accessibility tree: {shown}");
    press(&mut rt, "provider-save-openrouter");
    let out = sent(&mut rt, &fake);
    let saves = calls(&out, "model.save_key");
    assert_eq!(saves.len(), 1, "{out:?}");
    assert_eq!(saves[0]["slug"], "openrouter");
    assert_eq!(saves[0]["api_key"], "sk-or-SECRET-123");
    assert!(!format!("{out:?}").contains("SECRET"), "nor in what a log would print");
    // While it is out it cannot be sent twice.
    press(&mut rt, "provider-save-openrouter");
    assert!(sent(&mut rt, &fake).is_empty());

    // The gateway refuses it: what was typed stays for another try.
    let tag = out
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::ProviderKey { .. }, .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("the call");
    let refused = hermes_model::Failure {
        code: Some(4006),
        message: "managed install — credentials are read-only".into(),
        data: None,
        local: None,
    };
    rt.update(|s, _| s.dispatch(Event::Answered { tag, result: Err(refused) }));
    rt.frame(0.5);
    assert_eq!(rt.state.models_ui.keys.get("openrouter").map(|e| e.text.as_str()), Some("sk-or-SECRET-123"));
    assert!(element(&rt, "provider-outcome-openrouter").is_some_and(|e| e.role == "alert"));

    // Saved: the field is emptied, and the page says so.
    press(&mut rt, "provider-save-openrouter");
    let out = sent(&mut rt, &fake);
    let tag = out
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::ProviderKey { .. }, .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("the call again");
    let fresh =
        json!({"provider": {"slug": "openrouter", "name": "OpenRouter", "models": ["m"], "authenticated": true}});
    rt.update(|s, _| s.dispatch(Event::Answered { tag, result: Ok(fresh) }));
    rt.frame(0.5);
    assert!(
        rt.state.models_ui.keys.get("openrouter").is_none_or(|e| e.text.is_empty()),
        "a saved key does not stay in the field"
    );
    assert!(element(&rt, "provider-outcome-openrouter").is_some_and(|e| e.role == "status"));
    assert!(!tree(&rt).contains("SECRET"));
}

#[test]
fn the_reveal_toggle_says_whether_it_is_on_and_a_typed_key_is_dropped_with_the_profile() {
    let (mut rt, _) = scene(scenes::settings_models);
    rt.frame(0.0);
    click_on(&mut rt, "provider-key-openrouter");
    typed(&mut rt, "sk-typed");
    press(&mut rt, "provider-key-openrouter-reveal");
    assert!(rt.state.models_ui.revealed.contains("openrouter"));
    assert!(rt.state.models_ui.keys.contains_key("openrouter"));
    // The profile in view moves: a key typed for the one left is never saved to the new one.
    rt.update(|s, _| s.dispatch(Event::Page(hermes_model::PageEvent::SelectProfile { name: "work".into() })));
    assert!(rt.state.models_ui.keys.is_empty() && rt.state.models_ui.revealed.is_empty());
}

#[test]
fn a_double_click_on_disconnect_never_confirms_it() {
    let mut under = 0;
    for (size, scrolls) in [
        ((960.0, 640.0), (-120..=0).step_by(8).map(|s| s as f32).collect::<Vec<_>>()),
        ((390.0, 700.0), (-200..=0).step_by(25).map(|s| s as f32).collect()),
    ] {
        for scroll in scrolls {
            let (mut rt, fake) = sized(size, |app| {
                scenes::settings_models(app);
                app.width = size.0;
                app.settings_nav = false;
            });
            rt.frame(0.0);
            rt.frame(0.5);
            rt.wheel(size.0 / 2.0, size.1 / 2.0, scroll);
            for _ in 0..20 {
                rt.frame(1.0 / 60.0);
            }
            let Some((x, y)) = rt.find("provider-disconnect-anthropic") else { continue };
            if !(4.0..size.1 - 4.0).contains(&y) {
                continue;
            }
            click(&mut rt, (x, y));
            if rt.state.model.models_page.disconnect.is_none() {
                continue;
            }
            rt.frame(0.5);
            if element(&rt, "provider-disconnect-confirm-confirm").is_some_and(|e| {
                let [ex, ey, w, h] = e.rect;
                (ex..ex + w).contains(&x) && (ey..ey + h).contains(&y)
            }) {
                under += 1;
            }
            clock(&mut rt, 0.1);
            click(&mut rt, (x, y));
            let out = sent(&mut rt, &fake);
            assert!(calls(&out, "model.disconnect").is_empty(), "{size:?} scrolled {scroll}: {out:?}");
        }
    }
    let _ = under;
    // Pressed before it has been read, the destructive button does nothing, wherever it is.
    let (mut rt, fake) = scene(scenes::settings_models);
    rt.frame(0.0);
    press(&mut rt, "provider-disconnect-anthropic");
    clock(&mut rt, 0.1);
    press(&mut rt, "provider-disconnect-confirm-confirm");
    let out = sent(&mut rt, &fake);
    assert!(calls(&out, "model.disconnect").is_empty(), "{out:?}");
    // Once the question has been read, its button disconnects.
    let (mut rt, fake) = scene(scenes::settings_models);
    rt.frame(0.0);
    press(&mut rt, "provider-disconnect-anthropic");
    clock(&mut rt, prompts::SETTLE_S + 0.05);
    press(&mut rt, "provider-disconnect-confirm-confirm");
    let out = sent(&mut rt, &fake);
    assert_eq!(calls(&out, "model.disconnect"), [&json!({"slug": "anthropic"})]);
}

#[test]
fn the_disconnect_question_focuses_the_safe_choice_and_escape_keeps_the_provider() {
    let (mut rt, fake) = scene(scenes::settings_models_disconnect);
    rt.frame(0.0);
    rt.frame(0.5);
    assert_eq!(rt.presented_focus_key(), Some("provider-disconnect-confirm-cancel"));
    clock(&mut rt, 5.0);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.model.models_page.disconnect.is_none());
    assert!(calls(&sent(&mut rt, &fake), "model.disconnect").is_empty());
    let (mut rt, fake) = scene(scenes::settings_models_disconnect);
    rt.frame(0.5);
    press_key(&mut rt, Key::Escape);
    assert!(rt.state.model.models_page.disconnect.is_none());
    assert!(calls(&sent(&mut rt, &fake), "model.disconnect").is_empty());
}

#[test]
fn the_picker_is_all_keyboard_the_filter_has_the_focus_down_walks_in_and_return_picks() {
    let (mut rt, fake) = scene(scenes::model_picker);
    rt.frame(0.0);
    rt.frame(0.5);
    assert_eq!(rt.presented_focus_key(), Some("model-filter"), "typing filters at once");
    typed(&mut rt, "deep");
    assert!(element(&rt, "model-1-0").is_some(), "deepseek-r1 stays");
    assert!(element(&rt, "model-0-1").is_none(), "claude-sonnet goes");
    assert!(element(&rt, "provider-0").is_none(), "a provider with nothing left has no heading");
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("model-1-0"), "Down leaves the field for the first model");
    press_key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    let params = mutate(&out);
    assert_eq!(params["payload"], json!({"model": "deepseek-r1", "provider": "openrouter"}));
    assert_eq!(rt.state.menu, crate::Menu::Closed);
    assert!(rt.state.model_filter.text.is_empty(), "the next opening starts with an empty filter");
}

#[test]
fn escape_closes_the_picker_and_sends_nothing_and_a_filter_nothing_matches_says_so() {
    let (mut rt, fake) = scene(scenes::model_picker);
    rt.frame(0.5);
    typed(&mut rt, "zzz");
    assert!(element(&rt, "model-empty").is_some(), "an empty list says why");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.menu, crate::Menu::Closed);
    assert!(sent(&mut rt, &fake).is_empty());
    assert!(element(&rt, "model-menu").is_none() || element(&rt, "model-menu").is_some_and(|e| e.exiting));
}

#[test]
fn the_picker_marks_the_model_in_use_in_words_and_roles() {
    let (mut rt, _) = scene(scenes::model_picker);
    rt.frame(0.5);
    let node = a11y_node(&rt, "model-0-1").expect("claude-sonnet");
    assert!(node["states"].as_array().is_some_and(|s| s.contains(&json!("checked"))), "{node}");
    assert_eq!(node["role"], "list-box-option");
    assert!(element(&rt, "model-0-0").is_some_and(|e| e.role == "option"));
}

#[test]
fn the_presets_are_set_from_the_picker_and_say_what_they_are_doing() {
    let (mut rt, fake) = scene(scenes::model_picker);
    rt.frame(0.5);
    press(&mut rt, "preset-effort-control-high");
    let out = sent(&mut rt, &fake);
    let params = mutate(&out);
    assert_eq!(params["operation"], "reasoning");
    assert_eq!(params["payload"], json!({"effort": "high"}));
    assert_eq!((params["expected_revision"].as_i64(), params["expected_generation"].as_i64()), (Some(4), Some(8)));
    assert!(element(&rt, "preset-working").is_some_and(|e| e.role == "status"), "it says it is applying");
    assert_eq!(rt.state.menu, crate::Menu::Model, "the picker stays: more than one preset is set at a time");

    press(&mut rt, "preset-speed-control-fast");
    let out = sent(&mut rt, &fake);
    let sets = calls(&out, "config.set");
    assert_eq!(sets, [&json!({"session_id": "s-open", "key": "fast", "value": "fast"})]);
    // A model whose catalog entry has no ultrafast does not offer it.
    assert!(element(&rt, "preset-speed-control-ultrafast").is_none());
}

#[test]
fn a_model_without_declared_presets_shows_none() {
    let (mut rt, _) = scene(|app| {
        scenes::model_picker(app);
        // The session is on a model the catalog says nothing about.
        app.model.models.options = serde_json::from_value(json!({"model": "x", "provider": "p", "providers": [
            {"slug": "anthropic", "name": "Anthropic", "models": ["claude-sonnet"], "authenticated": true}]}))
        .ok();
    });
    rt.frame(0.5);
    assert!(element(&rt, "model-presets").is_none());
}

#[test]
fn a_guarded_main_model_asks_in_the_page_and_the_choice_reaches_the_gateway() {
    let (mut rt, fake) = scene(scenes::settings_models_main_confirm);
    rt.frame(0.0);
    rt.frame(0.5);
    assert!(element(&rt, "main-model-confirm").is_some_and(|e| e.role == "alertdialog"));
    // It came up under the pointer that picked the model: a yes before it can be read is ignored.
    clock(&mut rt, 0.1);
    press(&mut rt, "main-model-confirm-yes");
    assert!(sent(&mut rt, &fake).is_empty(), "consent given by a double click");
    clock(&mut rt, prompts::SETTLE_S + 0.05);
    press(&mut rt, "main-model-confirm-yes");
    let out = sent(&mut rt, &fake);
    let body = out
        .iter()
        .find_map(|c| match c {
            Command::Rest { request, .. } => request.body.clone(),
            _ => None,
        })
        .expect("the write again");
    assert_eq!(body["confirm_expensive_model"], true);
}

#[test]
fn the_main_model_is_picked_in_the_overlay_and_written_for_the_profile() {
    let (mut rt, fake) = scene(scenes::settings_models);
    rt.frame(0.0);
    press(&mut rt, "main-model-change");
    rt.frame(0.5);
    assert_eq!(rt.state.menu, crate::Menu::MainModel);
    press(&mut rt, "model-0-0");
    let out = sent(&mut rt, &fake);
    let (request, body) = out
        .iter()
        .find_map(|c| match c {
            Command::Rest { request, .. } => Some((request.clone(), request.body.clone())),
            _ => None,
        })
        .expect("the write");
    assert_eq!(request.path, "/api/model/set");
    assert_eq!(body, Some(json!({"scope": "main", "provider": "anthropic", "model": "claude-opus"})));
    assert_eq!(rt.state.menu, crate::Menu::Closed);
}

#[test]
fn a_sign_in_shows_its_code_and_page_and_can_be_cancelled() {
    let (mut rt, fake) = scene(scenes::settings_models_login);
    rt.frame(0.0);
    rt.frame(0.5);
    assert!(element(&rt, "login-code").is_some_and(|e| e.text.as_deref() == Some("ABCD-EFGH")));
    assert!(element(&rt, "login-url").is_some());
    // One sign-in at a time: while it is under way its button is not offered again.
    assert!(
        element(&rt, "provider-signin-nous").is_some_and(|e| e.label.as_deref().is_some_and(|l| l.contains("Signing")))
    );
    assert!(sent(&mut rt, &fake).is_empty());
    press(&mut rt, "login-cancel");
    let out = sent(&mut rt, &fake);
    let cancelled = out.iter().any(|c| {
        matches!(c, Command::Rest { request, .. }
        if request.path == "/api/providers/oauth/sessions/sess-1")
    });
    assert!(cancelled, "{out:?}");
    assert!(element(&rt, "login-panel").is_none());
}

#[test]
fn the_models_page_holds_at_phone_width_and_keeps_every_control_inside() {
    let (mut rt, _) = sized((390.0, 700.0), |app| {
        scenes::settings_models(app);
        app.width = 390.0;
        app.settings_nav = false;
    });
    settle(&mut rt);
    for key in ["main-model-change", "provider-key-openrouter", "provider-save-openrouter", "provider-signin-nous"] {
        let e = element(&rt, key).unwrap_or_else(|| panic!("{key} is on screen"));
        let [x, _, w, _] = e.rect;
        assert!(x >= 0.0 && x + w <= 390.5, "{key} is at {x} wide {w}");
    }
}

#[test]
fn a_key_typed_on_one_gateway_is_never_sent_to_another() {
    let (mut rt, fake) = scene(scenes::settings_models);
    rt.frame(0.0);
    click_on(&mut rt, "provider-key-openrouter");
    typed(&mut rt, "sk-TYPED-FOR-GATEWAY-A");
    assert!(rt.state.models_ui.keys.contains_key("openrouter"));
    rt.update(|s, _| s.dispatch(Event::SelectConnection { connection_id: Some("other".into()) }));
    assert!(
        rt.state.models_ui.keys.get("openrouter").is_none_or(|e| e.text.is_empty()),
        "the field still holds what was typed for the gateway left"
    );
    assert!(!format!("{:?}", sent(&mut rt, &fake)).contains("TYPED"));
}

#[test]
fn a_guarded_model_picked_in_the_chat_waits_to_be_read_before_it_can_be_confirmed() {
    let (mut rt, fake) = scene(scenes::model_confirm);
    rt.frame(0.0);
    clock(&mut rt, 0.1);
    press(&mut rt, "model-confirm-yes");
    assert!(sent(&mut rt, &fake).is_empty(), "consent given by a double click");
    clock(&mut rt, prompts::SETTLE_S + 0.05);
    press(&mut rt, "model-confirm-yes");
    assert_eq!(mutate(&sent(&mut rt, &fake))["payload"]["confirm"], "token");
}
