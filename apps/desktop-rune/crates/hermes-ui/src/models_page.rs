//! Settings → Models: the main model of the profile in view, and each provider's way in: an API key
//! pasted into a secure field, an account signed in in the browser, or what only a terminal does.
//!
//! A key is held by the view alone until the gateway says it is saved (`ModelsUi::keys`; Rune
//! zeroizes a secure field when it is dropped), so a refusal loses nothing the user typed, and it
//! goes out once, in the event that saves it. What the model keeps is only how many keys were saved
//! per provider, which is what tells the view to clear a field.

use crate::forms::{
    actions_row, alert, banner, confirm_dialog, field_shell, modal_overlay, page_column, reveal_button, secret_control,
    working_button, working_primary,
};
use crate::widgets::{button, dot, link, muted, primary};
use crate::{App, Menu};
use hermes_model::models::{self, Auth, LoginStage, Outcome, ProviderRow};
use hermes_model::{Event, PageEvent, profiles};
use hermes_platform::Sensitive;
use rune::tok::{self, type_};
use rune::{Cx, El, TextEdit, col, row, text};
use std::collections::{BTreeMap, BTreeSet};

/// What the page's fields hold in the view.
#[derive(Default)]
pub struct ModelsUi {
    /// The key typed for each provider (`provider-key-<slug>`).
    pub keys: BTreeMap<String, TextEdit>,
    pub revealed: BTreeSet<String>,
    /// How many saves of each provider the fields have been cleared for.
    pub seen: BTreeMap<String, u64>,
    /// The profile these fields were typed for: another one drops them (a key typed for one
    /// profile is never saved to another).
    pub profile: Option<String>,
    /// The connection (its epoch) they were typed on.
    pub epoch: u64,
}

impl ModelsUi {
    /// A save landed (a field is emptied), and the profile in view or the gateway moved (every
    /// field is: a key typed for one is never saved to the other).
    pub(crate) fn sync(&mut self, model: &hermes_model::State) {
        if self.profile != model.profile || self.epoch != model.epoch() {
            self.keys.clear();
            self.revealed.clear();
            self.profile.clone_from(&model.profile);
            self.epoch = model.epoch();
        }
        // What the model counts is what the fields have been cleared for: a count it started again
        // (another gateway) is not one already seen.
        self.seen.retain(|slug, _| model.models_page.saved.contains_key(slug));
        for (slug, saved) in &model.models_page.saved {
            if self.seen.get(slug) != Some(saved) {
                self.seen.insert(slug.clone(), *saved);
                self.keys.remove(slug);
                self.revealed.remove(slug);
            }
        }
    }
}

impl App {
    /// The main model the user picked in the overlay.
    pub fn pick_main_model(&mut self, model: &str, provider: &str) {
        self.close_model_menu();
        self.dispatch(Event::Page(PageEvent::SetMainModel { provider: provider.to_owned(), model: model.to_owned() }));
    }

    /// Save the key typed for `slug`; the secret leaves the view in this event and nowhere else.
    pub fn save_provider_key(&mut self, slug: &str) {
        let Some(typed) = self.models_ui.keys.get(slug).map(|e| e.text.clone()) else { return };
        self.dispatch(Event::Page(PageEvent::SaveProviderKey { slug: slug.to_owned(), key: Sensitive(typed) }));
    }

    /// Open the main-model picker (reading the catalog when it has not been).
    pub fn open_main_model_picker(&mut self) {
        self.open_model_menu(Menu::MainModel);
    }
}

pub fn view(s: &App, _: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let center = &s.model.models_page;
    let mut out = page_column("models", t!(s, "models.title"))
        .child(text(t!(s, "models.title")).font(type_::TITLE).color(t.text))
        .child(muted(tf!(s, "models.profile_in_view", profile = profiles::viewing(&s.model)), s.dark).w_full());
    if center.catalog.loading && center.catalog.options.is_none() {
        return out.child(muted(t!(s, "models.loading"), s.dark).key("models-loading"));
    }
    if center.catalog.options.is_none() {
        // Before the gateway is ready there is nothing to read yet; after, a failed read says why.
        let ready = matches!(s.model.status, Some(hermes_gateway::Status::Ready));
        let said = match (&center.catalog.error, ready) {
            (Some(why), _) => tf!(s, "models.read_failed", why = s.say(why)),
            (None, false) => t!(s, "models.after_ready").to_owned(),
            (None, true) => t!(s, "models.loading").to_owned(),
        };
        return out.child(banner("models-error", false, said, s.dark)).child(button(
            "models-retry",
            t!(s, "model.retry"),
            s.dark,
            |s| {
                s.dispatch(Event::Page(PageEvent::RefreshModels));
            },
        ));
    }
    out = out.child(main_model(s));
    // A sign-in under way is at the top, where its code is seen without scrolling to the provider.
    if let Some(login) = &center.login {
        out = out.child(login_section(s, login));
    }
    if let Some(failure) = models::accounts_failure(&s.model)
        && !failure.is_unserved()
    {
        out = out.child(muted(t!(s, "models.accounts_unread"), s.dark).w_full());
    }
    out = out.child(text(t!(s, "models.providers")).font(type_::SECTION).color(t.text_secondary));
    let mut list = col().key("provider-list").role("list").label(t!(s, "models.providers")).w_full().gap(8.0);
    for provider in models::rows(&s.model) {
        list = list.child(provider_card(s, &provider));
    }
    out.child(list)
}

fn main_model(s: &App) -> El {
    let t = tok::theme(s.dark);
    let main = &s.model.models_page.main;
    let current = match models::main_model(&s.model) {
        Some((model, provider)) if !provider.is_empty() => {
            tf!(s, "models.main_value", model = model, provider = provider)
        }
        Some((model, _)) => model,
        None => t!(s, "models.main_none").to_owned(),
    };
    let working = main.working.is_some();
    let mut card = col()
        .key("main-model")
        .role("group")
        .label(t!(s, "models.main"))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.card)
        .child(text(t!(s, "models.main")).font(type_::TITLE).color(t.text))
        .child(muted(t!(s, "models.main_help"), s.dark).w_full())
        .child(text(current).key("main-model-value").wrap().color(t.text))
        .child(actions_row("main-model-actions").child(working_button(
            "main-model-change",
            t!(s, "models.change"),
            t!(s, "models.saving"),
            working,
            true,
            s.dark,
            App::open_main_model_picker,
        )));
    if let Some((model, provider)) = &main.applied {
        card = card.child(banner(
            "main-model-applied",
            true,
            tf!(s, "models.main_applied", model = model, provider = provider),
            s.dark,
        ));
    }
    if let Some(why) = &main.error {
        card = card.child(banner("main-model-error", false, s.say(why), s.dark));
    }
    if let Some(ask) = &main.confirm {
        let mut question = col()
            .key("main-model-confirm")
            .role("alertdialog")
            .label(tf!(s, "model.confirm_title", model = ask.model))
            .w_full()
            .padding(10.0)
            .gap(8.0)
            .radius(8.0)
            .border(1.0, tok::accent(3, s.dark))
            .child(text(tf!(s, "model.confirm_title", model = ask.model)).font(type_::TITLE).color(t.text));
        if !ask.message.is_empty() {
            question = question.child(text(ask.message.clone()).wrap().color(t.text));
        }
        question = question.child(
            row()
                .gap(8.0)
                .flex_wrap()
                // It comes up under the pointer that picked the model: its yes waits to be read.
                .child(primary("main-model-confirm-yes", t!(s, "model.switch"), s.dark, |s| {
                    if s.dialog_settled() {
                        s.dispatch(Event::Page(PageEvent::ConfirmMainModel));
                    }
                }))
                .child(button("main-model-confirm-no", t!(s, "model.keep"), s.dark, |s| {
                    s.dispatch(Event::Page(PageEvent::DeclineMainModel));
                })),
        );
        card = card.child(question);
    }
    card
}

fn provider_card(s: &App, provider: &ProviderRow) -> El {
    let t = tok::theme(s.dark);
    let slug = provider.slug.clone();
    let working = s.model.models_page.working(&slug);
    let status = if provider.connected { t!(s, "models.connected") } else { t!(s, "models.not_connected") };
    let mut title =
        row().gap(8.0).items_center().flex_wrap().child(text(provider.name.clone()).font(type_::TITLE).color(t.text));
    title = title
        .child(dot(if provider.connected { tok::accent(4, s.dark) } else { t.text_secondary }))
        .child(muted(status, s.dark).key(format!("provider-status-{slug}")));
    if provider.current {
        title = title.child(muted(t!(s, "models.current_provider"), s.dark));
    }
    let mut card = col()
        .key(format!("provider-{slug}"))
        .role("listitem")
        .label(tf!(s, "models.provider_label", provider = provider.name, status = status))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.card)
        .child(title);
    if provider.models > 0 {
        card = card.child(muted(tn!(s, "models.models_count", provider.models as u64), s.dark));
    }
    match provider.auth {
        Auth::ApiKey => card = card.child(key_form(s, provider)),
        Auth::Account => card = card.child(account_controls(s, provider)),
        Auth::Elsewhere => {
            let hint = provider.cli_command.clone().map_or_else(
                || t!(s, "models.elsewhere").to_owned(),
                |command| tf!(s, "models.elsewhere_command", command = command),
            );
            card = card.child(muted(hint, s.dark).key(format!("provider-hint-{slug}")).w_full());
        }
    }
    if provider.connected && !provider.can_disconnect {
        // A credential an external CLI owns: the gateway will not remove it.
        card = card.child(muted(t!(s, "models.not_removable"), s.dark).w_full());
    }
    if provider.connected && provider.can_disconnect {
        let ask = slug.clone();
        card = card.child(actions_row(&format!("provider-actions-{slug}")).child(working_button(
            &format!("provider-disconnect-{slug}"),
            t!(s, "models.disconnect"),
            t!(s, "models.disconnecting"),
            working,
            true,
            s.dark,
            move |s| s.dispatch(Event::Page(PageEvent::AskDisconnectProvider { slug: ask.clone() })),
        )));
    }
    if let Some(outcome) = s.model.models_page.outcomes.get(&slug) {
        let (ok, said) = match outcome {
            Outcome::Failed(why) => {
                (false, tf!(s, "models.outcome.failed_why", provider = provider.name, why = s.say(why)))
            }
            other => (true, s.say(&models::outcome_message(other, &provider.name).into())),
        };
        let dismiss = slug.clone();
        card = card.child(banner(&format!("provider-outcome-{slug}"), ok, said, s.dark)).child(link(
            format!("provider-outcome-dismiss-{slug}"),
            t!(s, "settings.dismiss"),
            s.dark,
            move |s| s.dispatch(Event::Page(PageEvent::DismissProviderOutcome { slug: dismiss.clone() })),
        ));
    }
    card
}

/// The secure field of an API key, its reveal toggle and Save.
fn key_form(s: &App, provider: &ProviderRow) -> El {
    let slug = provider.slug.clone();
    let key = format!("provider-key-{slug}");
    let label = tf!(s, "models.key_label", provider = provider.name);
    let edit = s.models_ui.keys.get(&slug).cloned().unwrap_or_default();
    let revealed = s.models_ui.revealed.contains(&slug);
    let working = s.model.models_page.working(&slug);
    let help = match &provider.key_env {
        Some(env) => tf!(s, "models.key_help_env", env = env),
        None => t!(s, "models.key_help").to_owned(),
    };
    let (lens, toggle, save) = (slug.clone(), slug.clone(), slug.clone());
    let control = secret_control(&edit, &key, &label, revealed, s.dark)
        .on_edit(move |s: &mut App| s.models_ui.keys.entry(lens.clone()).or_default())
        .on_submit(move |s: &mut App, _| s.save_provider_key(&save));
    let field = row().w_full().gap(6.0).items_end().child(control.grow(1.0)).child(reveal_button(
        &key,
        if revealed { t!(s, "form.hide_secret") } else { t!(s, "form.show_secret") },
        revealed,
        s.dark,
        move |s| {
            if !s.models_ui.revealed.remove(&toggle) {
                s.models_ui.revealed.insert(toggle.clone());
            }
        },
    ));
    let typed = !edit.text.trim().is_empty();
    let save = slug.clone();
    col()
        .key(format!("provider-key-form-{slug}"))
        .w_full()
        .gap(8.0)
        .child(field_shell(&key, &label, Some(&help), None, field, s.dark))
        .child(actions_row(&format!("provider-save-actions-{slug}")).child(working_primary(
            &format!("provider-save-{slug}"),
            t!(s, "models.save_key"),
            t!(s, "models.saving"),
            working,
            typed,
            s.dark,
            move |s| s.save_provider_key(&save),
        )))
}

/// Signing in to an account provider: the button (a sign-in under way has its own section above).
fn account_controls(s: &App, provider: &ProviderRow) -> El {
    let slug = provider.slug.clone();
    let start = slug.clone();
    let busy = s.model.models_page.login.as_ref().is_some_and(|l| !matches!(l.stage, LoginStage::Failed(_)));
    col().key(format!("provider-account-{slug}")).w_full().gap(8.0).child(
        actions_row(&format!("provider-signin-actions-{slug}")).child(working_primary(
            &format!("provider-signin-{slug}"),
            if provider.connected { t!(s, "models.sign_in_again") } else { t!(s, "models.sign_in") },
            t!(s, "models.signing_in"),
            s.model.models_page.signing_in(&slug),
            !busy,
            s.dark,
            move |s| s.dispatch(Event::Page(PageEvent::StartProviderLogin { id: start.clone() })),
        )),
    )
}

/// The sign-in in progress: its code and page, or why it stopped.
fn login_section(s: &App, login: &models::Login) -> El {
    let t = tok::theme(s.dark);
    let panel = col()
        .key("login-panel")
        .role("group")
        .label(tf!(s, "models.login.title_of", provider = login.name))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, tok::accent(3, s.dark))
        .child(
            text(tf!(s, "models.login.title_of", provider = login.name))
                .font(type_::TITLE)
                .color(t.text)
                .wrap()
                .w_full(),
        );
    match &login.stage {
        LoginStage::Starting => panel.child(muted(t!(s, "models.login.starting"), s.dark).key("login-starting")),
        LoginStage::Waiting { user_code, url, open_error } => {
            let code = user_code.0.clone();
            let panel = panel
                .child(muted(t!(s, "models.login.steps"), s.dark).w_full())
                .child(
                    text(code.clone())
                        .key("login-code")
                        .role("status")
                        .label(tf!(s, "models.login.code_label", code = code))
                        .font(type_::TITLE)
                        .color(t.text),
                )
                .child(
                    text(url.clone()).key("login-url").truncate().font(type_::LABEL).color(t.text_secondary).w_full(),
                );
            let panel = match open_error {
                Some(why) => {
                    panel.child(alert("login-open-error", tf!(s, "models.login.open_failed", why = s.say(why)), s.dark))
                }
                None => panel,
            };
            panel.child(
                actions_row("login-actions")
                    .child(button("login-open", t!(s, "models.login.open_again"), s.dark, |s| {
                        s.dispatch(Event::Page(PageEvent::OpenProviderLoginUrl));
                    }))
                    .child(button("login-cancel", t!(s, "models.login.cancel"), s.dark, |s| {
                        s.dispatch(Event::Page(PageEvent::CancelProviderLogin));
                    })),
            )
        }
        LoginStage::Failed(why) => panel.child(banner("login-failed", false, s.say(why), s.dark)).child(
            actions_row("login-actions").child(button("login-dismiss", t!(s, "settings.dismiss"), s.dark, |s| {
                s.dispatch(Event::Page(PageEvent::CancelProviderLogin));
            })),
        ),
    }
}

/// The question before credentials are removed.
pub fn disconnect_overlay(s: &App) -> Option<El> {
    let ask = s.model.models_page.disconnect.as_ref()?;
    let (confirm_slug, name) = (ask.slug.clone(), ask.name.clone());
    Some(modal_overlay(confirm_dialog(
        "provider-disconnect-confirm",
        &tf!(s, "models.disconnect_title", provider = name),
        t!(s, "models.disconnect_body"),
        t!(s, "models.disconnect_safe"),
        t!(s, "models.disconnect_yes"),
        s.dark,
        |s| s.dispatch(Event::Page(PageEvent::CancelDisconnectProvider)),
        move |s| s.dispatch(Event::Page(PageEvent::DisconnectProvider { slug: confirm_slug.clone() })),
    )))
}
