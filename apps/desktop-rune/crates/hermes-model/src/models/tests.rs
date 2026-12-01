//! The Models page as a user drives it: what it reads for which profile, a key that is saved and
//! never printed, credentials removed only after the question, a sign-in that opens the browser and
//! waits on the provider, and a main model that asks before a guarded one.

use super::*;
use crate::support::{answer, call, calls, ready, refused, rest, rest_ok, rest_status, rests};
use crate::{Event, PageEvent, Route, SettingsPage, step};
use hermes_platform::HttpMethod;
use serde_json::json;

fn page(state: &mut State, event: PageEvent) -> Vec<Command> {
    step(state, Event::Page(event))
}

/// A provider row as the gateway sends it: only a row that is not signed in says how it signs in
/// (`_apply_picker_hints`).
fn provider(slug: &str, name: &str, authenticated: bool, auth_type: Option<&str>) -> Value {
    let mut row = json!({"slug": slug, "name": name, "models": ["m1", "m2"], "authenticated": authenticated,
        "is_current": slug == "anthropic"});
    if let (Some(auth_type), false) = (auth_type, authenticated) {
        row["auth_type"] = json!(auth_type);
        row["key_env"] = json!(format!("{}_API_KEY", slug.to_uppercase()));
    }
    row
}

fn catalog() -> Value {
    json!({"model": "claude-x", "provider": "anthropic", "providers": [
        provider("openrouter", "OpenRouter", false, Some("api_key")),
        provider("anthropic", "Anthropic", true, None),
        provider("nous", "Nous Portal", false, Some("oauth_device_code")),
        provider("bedrock", "Bedrock", false, Some("aws_sdk")),
    ]})
}

fn accounts_json() -> Value {
    json!({"providers": [
        {"id": "nous", "name": "Nous Portal", "flow": "device_code", "cli_command": "hermes auth add nous",
         "status": {"logged_in": false}},
        {"id": "claude-code", "name": "Claude Code", "flow": "external", "cli_command": "claude login",
         "status": {"logged_in": false}},
    ]})
}

/// The Models page open and read.
fn on_page() -> State {
    let mut state = State::default();
    ready(&mut state);
    let out = step(&mut state, Event::Navigate { route: Route::Settings(SettingsPage::Models) });
    let (tag, params) = call(&out, "model.options");
    assert_eq!(params, json!({"include_unconfigured": true}), "the page lists what is not signed in too");
    answer(&mut state, tag, Ok(catalog()));
    let (rest_tag, request) = rest(&out);
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Get, "/api/providers/oauth"));
    rest_ok(&mut state, &rest_tag, accounts_json());
    state
}

fn find(state: &State, slug: &str) -> ProviderRow {
    rows(state).into_iter().find(|r| r.slug == slug).unwrap_or_else(|| panic!("no {slug} row"))
}

#[test]
fn the_page_reads_the_profile_in_view_and_reads_again_when_it_changes() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let (_, params) = call(&out, "model.options");
    assert_eq!(params["profile"], "work");
    assert_eq!(params["include_unconfigured"], true);
    let (_, request) = rest(&out);
    assert_eq!(request.path, "/api/providers/oauth?profile=work");
    assert!(state.models_page.catalog.options.is_none(), "what was read is the profile left's");
    assert!(accounts(&state).is_empty());
}

#[test]
fn an_answer_for_the_profile_left_never_fills_the_page_of_the_new_one() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::RefreshModels);
    let (old_tag, _) = call(&out, "model.options");
    let (old_rest, _) = rest(&out);
    let out = page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    // The old profile's answers arrive after the switch.
    answer(&mut state, old_tag, Ok(catalog()));
    rest_ok(&mut state, &old_rest, accounts_json());
    assert!(state.models_page.catalog.options.is_none());
    assert!(accounts(&state).is_empty(), "{:?}", accounts(&state));
    // The new profile's own answer is what shows.
    let (tag, _) = call(&out, "model.options");
    let own = json!({"model": "m", "provider": "p", "providers": [provider("p", "Own", true, None)]});
    answer(&mut state, tag, Ok(own));
    assert_eq!(rows(&state).iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(), ["p"]);
}

#[test]
fn providers_are_listed_connected_first_with_how_each_signs_in() {
    let state = on_page();
    let slugs: Vec<String> = rows(&state).into_iter().map(|r| r.slug).collect();
    assert_eq!(slugs[0], "anthropic", "what is connected leads");
    // The gateway words nothing on a row that is signed in: a provider no account list claims takes
    // a key (the gateway refuses, in words, one that does not).
    assert_eq!(find(&state, "anthropic").auth, Auth::ApiKey);
    let nous = find(&state, "nous");
    assert_eq!((nous.connected, nous.auth), (false, Auth::Account), "the gateway offers a device sign-in");
    let openrouter = find(&state, "openrouter");
    assert_eq!((openrouter.auth, openrouter.key_env.as_deref()), (Auth::ApiKey, Some("OPENROUTER_API_KEY")));
    // Something only a terminal does is said as such, never offered as a form.
    assert_eq!(find(&state, "bedrock").auth, Auth::Elsewhere);
    assert_eq!(main_model(&state), Some(("claude-x".into(), "anthropic".into())));
}

#[test]
fn a_gateway_without_the_sign_in_route_still_offers_keys() {
    let mut state = State::default();
    ready(&mut state);
    let out = step(&mut state, Event::Navigate { route: Route::Settings(SettingsPage::Models) });
    let (tag, _) = call(&out, "model.options");
    answer(&mut state, tag, Ok(catalog()));
    let (rest_tag, _) = rest(&out);
    rest_status(&mut state, &rest_tag, 404, "Not Found");
    assert!(accounts(&state).is_empty());
    assert!(accounts_failure(&state).is_some_and(rest::RestFailure::is_unserved));
    assert_eq!(find(&state, "openrouter").auth, Auth::ApiKey);
}

#[test]
fn a_key_travels_once_in_its_call_and_never_in_anything_printed() {
    let mut state = on_page();
    let secret = "sk-or-SECRET-VALUE-123";
    let event = PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive(format!("  {secret} ")) };
    let printed_event = format!("{event:?}");
    let out = page(&mut state, event);
    let (tag, params) = call(&out, "model.save_key");
    assert_eq!(params, json!({"slug": "openrouter", "api_key": secret}), "trimmed, and nothing else");
    let printed = format!("{out:?} {printed_event} {state:?}");
    assert!(!printed.contains("SECRET-VALUE"), "the key reached a Debug: {printed}");
    assert!(state.models_page.working("openrouter"));
    // A second save of the same provider while the first is out sends nothing.
    let again = PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive(secret.into()) };
    assert!(page(&mut state, again).is_empty());

    let fresh = json!({"provider": provider("openrouter", "OpenRouter", true, Some("api_key"))});
    answer(&mut state, tag, Ok(fresh));
    assert!(find(&state, "openrouter").connected, "the provider's refreshed row replaces the old one");
    // The refreshed row is a signed-in one and says nothing of how it signs in: the card keeps its
    // key form (and its variable), the way in has not changed.
    let saved = find(&state, "openrouter");
    assert_eq!((saved.auth, saved.key_env.as_deref()), (Auth::ApiKey, Some("OPENROUTER_API_KEY")));
    assert_eq!(state.models_page.saved.get("openrouter"), Some(&1), "the view clears its field on this");
    assert_eq!(state.models_page.outcomes.get("openrouter"), Some(&Outcome::Saved));
    assert!(!state.models_page.working("openrouter"));
}

#[test]
fn a_refused_key_is_not_saved_and_the_view_is_not_told_to_clear_what_was_typed() {
    let mut state = on_page();
    let out =
        page(&mut state, PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive("sk-wrong".into()) });
    answer(&mut state, call(&out, "model.save_key").0, Err(refused("managed install — credentials are read-only")));
    assert_eq!(state.models_page.saved.get("openrouter"), None, "the typed key stays for another try");
    assert!(matches!(state.models_page.outcomes.get("openrouter"), Some(Outcome::Failed(why))
        if why.english().contains("managed install")));
    assert!(!find(&state, "openrouter").connected);
    // An empty key is not sent at all.
    let out = page(&mut state, PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive("   ".into()) });
    assert!(out.is_empty());
    assert!(matches!(state.models_page.outcomes.get("openrouter"), Some(Outcome::Failed(why))
        if why.name() == Some("models.err.key_empty")));
}

#[test]
fn a_key_saved_for_the_profile_left_does_not_touch_the_page_of_the_one_in_view() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive("k".into()) });
    let (tag, params) = call(&out, "model.save_key");
    assert!(params.get("profile").is_none(), "the launch profile names nothing");
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let late = json!({"provider": provider("openrouter", "OpenRouter", true, Some("api_key"))});
    answer(&mut state, tag, Ok(late));
    assert!(state.models_page.saved.is_empty() && state.models_page.outcomes.is_empty());
    // A save made after the switch names the profile it is for.
    let out = page(&mut state, PageEvent::SaveProviderKey { slug: "openrouter".into(), key: Sensitive("k".into()) });
    assert_eq!(call(&out, "model.save_key").1["profile"], "work");
}

#[test]
fn credentials_are_removed_only_after_the_question_and_only_for_the_one_asked_about() {
    let mut state = on_page();
    // Without the question, nothing is sent.
    assert!(page(&mut state, PageEvent::DisconnectProvider { slug: "anthropic".into() }).is_empty());
    page(&mut state, PageEvent::AskDisconnectProvider { slug: "anthropic".into() });
    let ask = state.models_page.disconnect.clone().expect("asked");
    assert_eq!((ask.slug.as_str(), ask.name.as_str()), ("anthropic", "Anthropic"));
    // A yes for another provider answers nothing.
    assert!(page(&mut state, PageEvent::DisconnectProvider { slug: "openrouter".into() }).is_empty());
    page(&mut state, PageEvent::CancelDisconnectProvider);
    assert!(page(&mut state, PageEvent::DisconnectProvider { slug: "anthropic".into() }).is_empty());

    page(&mut state, PageEvent::AskDisconnectProvider { slug: "anthropic".into() });
    let out = page(&mut state, PageEvent::DisconnectProvider { slug: "anthropic".into() });
    let (tag, params) = call(&out, "model.disconnect");
    assert_eq!(params, json!({"slug": "anthropic"}));
    assert!(state.models_page.disconnect.is_none());
    let out = answer(&mut state, tag, Ok(json!({"slug": "anthropic", "disconnected": true})));
    assert!(!find(&state, "anthropic").connected);
    assert_eq!(state.models_page.outcomes.get("anthropic"), Some(&Outcome::Disconnected));
    assert_eq!(calls(&out, "model.options").len(), 1, "what is signed in is read again");
    assert_eq!(rests(&out).len(), 1);
}

#[test]
fn a_provider_sign_in_opens_the_browser_waits_on_the_provider_and_ends_when_it_approves() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, request) = rest(&out);
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Post, "/api/providers/oauth/nous/start"));
    assert!(matches!(state.models_page.login.as_ref().map(|l| &l.stage), Some(LoginStage::Starting)));
    // One sign-in at a time.
    assert!(page(&mut state, PageEvent::StartProviderLogin { id: "claude-code".into() }).is_empty());

    let device = json!({"session_id": "sess-1", "flow": "device_code", "user_code": "ABCD-EFGH",
        "verification_url": "https://portal.example/device", "expires_in": 600, "poll_interval": 5});
    let out = rest_ok(&mut state, &start, device);
    let epoch = state.epoch();
    let (serial, url) = out
        .iter()
        .find_map(|c| match c {
            Command::OpenUrl { serial, url, .. } => Some((*serial, url.clone())),
            _ => None,
        })
        .expect("the provider's page is opened in the system browser");
    assert_eq!(url, "https://portal.example/device");
    assert!(out.iter().any(|c| matches!(c, Command::After { millis: 600_000, .. })), "it lives as long as the code");
    let (poll, request) = rest(&out);
    assert_eq!(request.path, "/api/providers/oauth/nous/poll/sess-1?wait=25");
    assert_eq!(request.timeout_ms, Some(45_000), "room for the hold plus a slow answer");
    let login = state.models_page.login.as_ref().expect("waiting");
    assert!(matches!(&login.stage, LoginStage::Waiting { user_code, .. } if user_code.0 == "ABCD-EFGH"));
    let printed = format!("{state:?} {out:?}");
    assert!(!printed.contains("ABCD-EFGH") && !printed.contains("portal.example"), "{printed}");

    // The page opened; if it had not, the user would be told.
    step(&mut state, Event::Page(PageEvent::UrlOpened { epoch, serial, result: Err(Text::raw("no browser")) }));
    assert!(matches!(
        &state.models_page.login.as_ref().expect("waiting").stage,
        LoginStage::Waiting { open_error: Some(_), .. }
    ));
    let out = page(&mut state, PageEvent::OpenProviderLoginUrl);
    assert!(matches!(&out[..], [Command::OpenUrl { .. }]), "the user can ask for the page again: {out:?}");

    // Still pending: the poll is asked again after a gap, not at once.
    let out = rest_ok(&mut state, &poll, json!({"session_id": "sess-1", "status": "pending"}));
    assert!(rests(&out).is_empty());
    let id = out
        .iter()
        .find_map(|c| match c {
            Command::After { id, millis: 1_000, .. } => Some(*id),
            _ => None,
        })
        .expect("a gap before the next poll");
    let out = page(&mut state, PageEvent::Elapsed { epoch, id });
    let (poll, _) = rest(&out);
    // Approved: the sign-in is over, and what is signed in is read again.
    let out = rest_ok(&mut state, &poll, json!({"session_id": "sess-1", "status": "approved"}));
    assert!(state.models_page.login.is_none());
    assert_eq!(state.models_page.outcomes.get("nous"), Some(&Outcome::SignedIn));
    assert_eq!(calls(&out, "model.options").len(), 1);
    // Its expiry timer fires later and finds nothing to expire.
    let late = state.models_page.timers.keys().copied().collect::<Vec<_>>();
    assert!(late.is_empty(), "the finished sign-in left no timer behind: {late:?}");
}

#[test]
fn a_sign_in_the_provider_ends_says_why_and_can_be_started_again() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, _) = rest(&out);
    let device =
        json!({"session_id": "s", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let (poll, _) = rest(&rest_ok(&mut state, &start, device));
    rest_ok(&mut state, &poll, json!({"status": "denied", "error_message": "Access denied by the user"}));
    let login = state.models_page.login.as_ref().expect("kept to show why");
    assert!(matches!(&login.stage, LoginStage::Failed(why) if why.english().contains("Access denied")));
    assert!(!state.models_page.signing_in("nous"));
    // A failed one is replaced by a new start.
    assert!(!page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() }).is_empty());
}

#[test]
fn cancelling_stops_the_polls_and_closes_the_session_on_the_server() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, _) = rest(&out);
    let device =
        json!({"session_id": "sess-9", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let (poll, _) = rest(&rest_ok(&mut state, &start, device));
    let out = page(&mut state, PageEvent::CancelProviderLogin);
    let (_, request) = rest(&out);
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Delete, "/api/providers/oauth/sessions/sess-9"));
    assert!(state.models_page.login.is_none());
    // The poll that was out answers approved after the cancel: nothing is signed in by it.
    let out = rest_ok(&mut state, &poll, json!({"status": "approved"}));
    assert!(out.is_empty() && state.models_page.outcomes.is_empty());
    assert!(state.models_page.timers.is_empty(), "nothing is left to wake");
}

#[test]
fn a_sign_in_cancelled_before_the_server_answered_is_closed_there_when_it_does() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, _) = rest(&out);
    // Nothing to cancel on the server yet: the answer is waited for.
    assert!(page(&mut state, PageEvent::CancelProviderLogin).is_empty());
    let device =
        json!({"session_id": "orphan", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let out = rest_ok(&mut state, &start, device);
    assert!(!out.iter().any(|c| matches!(c, Command::OpenUrl { .. })), "a cancelled sign-in opens no browser");
    let (_, request) = rest(&out);
    assert_eq!(request.path, "/api/providers/oauth/sessions/orphan");
}

#[test]
fn only_a_web_page_is_ever_opened_for_a_sign_in() {
    for url in ["file:///etc/passwd", "javascript:alert(1)", "-a Calculator", "", "https://a b", "ftp://x"] {
        let mut state = on_page();
        let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
        let (start, _) = rest(&out);
        let device = json!({"session_id": "s", "user_code": "C", "verification_url": url, "expires_in": 60});
        let out = rest_ok(&mut state, &start, device);
        assert!(!out.iter().any(|c| matches!(c, Command::OpenUrl { .. })), "{url:?} was opened: {out:?}");
        assert!(matches!(&state.models_page.login.as_ref().expect("failed").stage, LoginStage::Failed(_)), "{url:?}");
    }
}

#[test]
fn a_sign_in_expires_with_its_code_and_a_gateway_that_refuses_to_start_one_says_why() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, _) = rest(&out);
    let device =
        json!({"session_id": "s", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let out = rest_ok(&mut state, &start, device);
    let expiry = out
        .iter()
        .find_map(|c| match c {
            Command::After { id, millis: 60_000, .. } => Some(*id),
            _ => None,
        })
        .expect("an expiry");
    let epoch = state.epoch();
    let out = page(&mut state, PageEvent::Elapsed { epoch, id: expiry });
    assert!(matches!(&state.models_page.login.as_ref().expect("shown").stage, LoginStage::Failed(why)
        if why.name() == Some("models.login.expired")));
    assert_eq!(rest(&out).1.path, "/api/providers/oauth/sessions/s", "the server's session is closed too");
    // A timer of another connection is not this one's.
    let stale = page(&mut state, PageEvent::Elapsed { epoch: epoch + 1, id: expiry });
    assert!(stale.is_empty());

    let out = page(&mut state, PageEvent::StartProviderLogin { id: "claude-code".into() });
    let (start, _) = rest(&out);
    rest_status(&mut state, &start, 400, "claude-code uses an external CLI; run `claude login` manually");
    assert!(matches!(&state.models_page.login.as_ref().expect("shown").stage, LoginStage::Failed(why)
        if why.english().contains("external CLI")));
}

#[test]
fn the_main_model_is_set_for_the_profile_and_a_guarded_one_asks_before_it_is_written() {
    let mut state = on_page();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let out = page(&mut state, PageEvent::SetMainModel { provider: "anthropic".into(), model: "claude-big".into() });
    let (tag, request) = rest(&out);
    assert_eq!((request.method, request.path.as_str()), (HttpMethod::Post, "/api/model/set?profile=work"));
    assert_eq!(request.body, Some(json!({"scope": "main", "provider": "anthropic", "model": "claude-big"})));
    assert!(state.models_page.main.working.is_some());
    // While it is out, another pick is not sent.
    assert!(page(&mut state, PageEvent::SetMainModel { provider: "p".into(), model: "m".into() }).is_empty());

    rest_ok(
        &mut state,
        &tag,
        json!({"ok": false, "scope": "main", "confirm_required": true, "confirm_message": "Costs 10x."}),
    );
    let ask = state.models_page.main.confirm.clone().expect("asks");
    assert_eq!((ask.model.as_str(), ask.message.as_str()), ("claude-big", "Costs 10x."));
    assert!(state.models_page.main.working.is_none() && state.models_page.main.applied.is_none());

    let out = page(&mut state, PageEvent::ConfirmMainModel);
    let (tag, request) = rest(&out);
    assert_eq!(request.body.as_ref().and_then(|b| b.get("confirm_expensive_model")), Some(&json!(true)));
    let out = rest_ok(&mut state, &tag, json!({"ok": true, "provider": "anthropic", "model": "claude-big"}));
    assert_eq!(state.models_page.main.applied, Some(("anthropic".into(), "claude-big".into())));
    assert_eq!(calls(&out, "model.options").len(), 1, "the catalog says which model is current now");

    // Declining writes nothing.
    let out = page(&mut state, PageEvent::SetMainModel { provider: "anthropic".into(), model: "claude-big".into() });
    let (tag, _) = rest(&out);
    rest_ok(&mut state, &tag, json!({"ok": false, "confirm_required": true, "confirm_message": "Costs 10x."}));
    page(&mut state, PageEvent::DeclineMainModel);
    assert!(state.models_page.main.confirm.is_none());
    assert!(page(&mut state, PageEvent::ConfirmMainModel).is_empty(), "nothing is left to confirm");
}

#[test]
fn a_refused_main_model_says_why_and_a_gateway_that_does_not_serve_it_is_explained() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::SetMainModel { provider: "anthropic".into(), model: "x".into() });
    let (tag, _) = rest(&out);
    rest_status(&mut state, &tag, 400, "scope must be 'main' or 'auxiliary'");
    assert!(state.models_page.main.error.as_ref().is_some_and(|e| e.english().contains("scope must be")));
    assert!(state.models_page.main.working.is_none(), "the user may pick again");
    let out = page(&mut state, PageEvent::SetMainModel { provider: "anthropic".into(), model: "x".into() });
    let (tag, _) = rest(&out);
    rest_status(&mut state, &tag, 404, "Not Found");
    assert_eq!(state.models_page.main.error.as_ref().and_then(Text::name), Some("models.err.unserved"));
}

#[test]
fn leaving_the_page_closes_its_questions() {
    let mut state = on_page();
    page(&mut state, PageEvent::AskDisconnectProvider { slug: "anthropic".into() });
    step(&mut state, Event::Navigate { route: Route::Chat });
    assert!(state.models_page.disconnect.is_none(), "a question left open would answer nobody");
}

fn options(json: Value) -> ModelOptionsResult {
    serde_json::from_value(json).expect("a catalog")
}

#[test]
fn the_filter_keeps_the_models_whose_id_or_provider_has_every_word() {
    let catalog = options(catalog());
    let names = |filter: &str| -> Vec<String> {
        picker_rows(&catalog, filter)
            .into_iter()
            .map(|row| match row {
                PickerRow::Provider(p) => format!("# {}", catalog.providers[p].slug),
                PickerRow::Model(p, m) => catalog.providers[p].models.as_ref().expect("models")[m].clone(),
            })
            .collect()
    };
    assert_eq!(names("").len(), 4 + 4 * 2, "everything, a provider's heading before its models");
    assert_eq!(names("M2 anth"), ["# anthropic", "m2"], "every word, in any case, the provider counts");
    assert_eq!(names("  OPEN  "), ["# openrouter", "m1", "m2"], "a provider's name keeps all its models");
    assert_eq!(names("zzz"), Vec::<String>::new(), "nothing is kept, no heading alone");
    assert_eq!(names("m1 m2"), Vec::<String>::new(), "a word nothing has drops the model");
}

#[test]
fn what_a_model_lets_the_user_set_is_only_what_the_gateway_declared() {
    let catalog = options(json!({"providers": [{"slug": "a", "name": "A", "models": ["x", "y", "z"],
        "capabilities": {
            "x": {"reasoning": true, "fast": true, "ultrafast": true, "can_disable_reasoning": true},
            "y": {"reasoning": true, "fast": false}}}]}));
    let x = presets_of(&catalog, "a", "x");
    assert!(x.reasoning && x.can_disable_reasoning && x.fast && x.ultrafast && !x.none());
    let y = presets_of(&catalog, "a", "y");
    assert!(y.reasoning && !y.can_disable_reasoning && !y.fast && !y.ultrafast);
    assert!(presets_of(&catalog, "a", "z").none(), "a model the gateway says nothing about offers nothing");
    assert!(presets_of(&catalog, "other", "x").none());
}

#[test]
fn a_sessions_effort_and_speed_are_read_from_its_info() {
    let info = |v: Value| v.as_object().cloned().expect("an object");
    assert_eq!(effort_of(&info(json!({"reasoning_effort": " High "}))), "high");
    assert_eq!(effort_of(&info(json!({}))), "");
    assert_eq!(tier_of(&info(json!({}))), "normal");
    assert_eq!(tier_of(&info(json!({"service_tier": "", "fast": false}))), "normal");
    assert_eq!(tier_of(&info(json!({"service_tier": "priority", "fast": true}))), "fast");
    assert_eq!(tier_of(&info(json!({"service_tier": "fast", "fast": true}))), "fast");
    assert_eq!(tier_of(&info(json!({"service_tier": "ultrafast", "fast": true}))), "ultrafast");
    // A tier a profile may name that is not this picker's (`cold`, `auto`) is not "fast".
    assert_eq!(tier_of(&info(json!({"service_tier": "cold", "fast": false}))), "normal");
    assert_eq!(tier_of(&info(json!({"service_tier": "auto"}))), "normal");
}

#[test]
fn what_can_be_picked_leads_the_picker_whatever_the_catalog_order() {
    let catalog = options(json!({"providers": [
        {"slug": "a", "name": "A", "models": ["x"], "authenticated": false},
        {"slug": "b", "name": "B", "models": ["y"], "authenticated": true}]}));
    let rows = picker_rows(&catalog, "");
    assert_eq!(rows, [PickerRow::Provider(1), PickerRow::Model(1, 0), PickerRow::Provider(0), PickerRow::Model(0, 0)]);
}

#[test]
fn an_account_the_gateway_cannot_remove_is_not_offered_a_disconnect() {
    let mut state = State::default();
    ready(&mut state);
    let out = step(&mut state, Event::Navigate { route: Route::Settings(SettingsPage::Models) });
    let (tag, _) = call(&out, "model.options");
    let cat = json!({"providers": [
        {"slug": "claude-code", "name": "Claude Code", "models": ["m"], "authenticated": true}]});
    answer(&mut state, tag, Ok(cat));
    let (rest_tag, _) = rest(&out);
    let list = json!({"providers": [{"id": "claude-code", "name": "Claude Code", "flow": "external",
        "cli_command": "claude login", "disconnectable": false, "status": {"logged_in": true}}]});
    rest_ok(&mut state, &rest_tag, list);
    let row = find(&state, "claude-code");
    assert_eq!((row.auth, row.can_disconnect), (Auth::Elsewhere, false));
    assert!(find(&on_page(), "anthropic").can_disconnect);
}

#[test]
fn a_sign_in_names_the_profile_it_was_started_for_in_every_request_and_is_closed_when_it_is_left() {
    let mut state = on_page();
    page(&mut state, PageEvent::SelectProfile { name: "work".into() });
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, request) = rest(&out);
    assert_eq!(request.path, "/api/providers/oauth/nous/start?profile=work");
    let device =
        json!({"session_id": "s1", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let (_, request) = rest(&rest_ok(&mut state, &start, device));
    assert_eq!(request.path, "/api/providers/oauth/nous/poll/s1?wait=25&profile=work");
    // Looking at another profile ends it, and the server's session is closed under its own profile.
    let out = page(&mut state, PageEvent::SelectProfile { name: "other".into() });
    let cancels: Vec<String> =
        rests(&out).into_iter().map(|(_, r)| r.path).filter(|p| p.contains("/sessions/")).collect();
    assert_eq!(cancels, ["/api/providers/oauth/sessions/s1?profile=work"]);
    assert!(state.models_page.login.is_none());
}

#[test]
fn a_failed_sign_in_that_is_replaced_closes_the_session_the_server_still_holds() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let (start, _) = rest(&out);
    let device =
        json!({"session_id": "old", "user_code": "C", "verification_url": "https://p.example/d", "expires_in": 60});
    let (poll, _) = rest(&rest_ok(&mut state, &start, device));
    rest_status(&mut state, &poll, 500, "boom");
    let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
    let paths: Vec<String> = rests(&out).into_iter().map(|(_, r)| r.path).collect();
    assert!(paths.contains(&"/api/providers/oauth/sessions/old".to_owned()), "{paths:?}");
    assert!(paths.contains(&"/api/providers/oauth/nous/start".to_owned()), "{paths:?}");
}

#[test]
fn a_main_model_write_the_gateway_does_not_confirm_is_not_applied() {
    let mut state = on_page();
    let out = page(&mut state, PageEvent::SetMainModel { provider: "anthropic".into(), model: "x".into() });
    let (tag, _) = rest(&out);
    rest_ok(&mut state, &tag, json!(null));
    assert!(state.models_page.main.applied.is_none() && state.models_page.main.error.is_some());
}

#[test]
fn a_web_address_is_a_web_address_in_any_case_and_has_no_control_characters() {
    for (url, opens) in
        [("HTTPS://p.example/d", true), ("http://p.example", true), ("https://p.example/\u{1b}[2J", false)]
    {
        let mut state = on_page();
        let out = page(&mut state, PageEvent::StartProviderLogin { id: "nous".into() });
        let (start, _) = rest(&out);
        let device = json!({"session_id": "s", "user_code": "C", "verification_url": url, "expires_in": 60});
        let out = rest_ok(&mut state, &start, device);
        assert_eq!(out.iter().any(|c| matches!(c, Command::OpenUrl { .. })), opens, "{url:?}");
    }
}
