//! The model picker, and the confirmation a guarded model asks for.
//!
//! The menu lists the gateway's catalog (`model.options`): each provider with its models, the one
//! in use marked, a provider the user is not signed in to shown but not pickable. Picking a model
//! sends it for the session on screen; a pick made during a turn waits for the next one. A model
//! the gateway guards (cost, data policy, a large context) is not applied: the gateway answers
//! with its warnings, and the user chooses between switching anyway and keeping the current model
//! (`lib/guarded-model-switch.ts`: declining is free, nothing was applied).

use crate::App;
use crate::widgets::{button, muted};
use hermes_wire::types::ModelOptionProvider;
use rune::tok::{self, type_};
use rune::{Cx, El, GrowthSpec, ScrollSpec, col, el, row, text};
use std::borrow::Cow;

const ROW_HEIGHT: f32 = 30.0;

/// One row of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuItem {
    /// `provider` index.
    Provider(usize),
    /// `(provider index, model index)`.
    Model(usize, usize),
}

/// The menu's rows: each provider, then its models.
pub fn items(providers: &[ModelOptionProvider]) -> Vec<MenuItem> {
    let mut items = Vec::new();
    for (p, provider) in providers.iter().enumerate() {
        items.push(MenuItem::Provider(p));
        for m in 0..provider.models.as_ref().map_or(0, Vec::len) {
            items.push(MenuItem::Model(p, m));
        }
    }
    items
}

/// Whether the user can pick this provider's models (signed in, or no sign-in needed).
pub fn usable(provider: &ModelOptionProvider) -> bool {
    provider.authenticated != Some(false)
}

/// The menu panel under the header.
pub fn panel(s: &App, _: &mut Cx<App>) -> El {
    let t = tok::theme(s.dark);
    let catalog = &s.model.models;
    let shell =
        || col().key("model-menu").role("menu").label(t!(s, "model.menu_label")).w_full().px(16.0).py(8.0).gap(6.0);
    let Some(options) = &catalog.options else {
        return match &catalog.error {
            Some(why) => shell().child(muted(tf!(s, "model.read_failed", why = s.say(why)), s.dark)).child(button(
                "model-menu-retry",
                t!(s, "model.retry"),
                s.dark,
                |s| {
                    let session_id = s.model.active_session.clone();
                    s.dispatch(hermes_model::Event::LoadModelOptions { session_id });
                },
            )),
            None => shell().child(muted(t!(s, "model.loading"), s.dark)),
        };
    };
    let rows = items(&options.providers).len();
    shell()
        .child(col().key("model-menu-list").w_full().max_h(320.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("model-menu-rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                rows,
                ROW_HEIGHT,
                |s: &App, i| match menu_item(s, i) {
                    Some(MenuItem::Provider(p)) => Cow::Owned(format!("provider-{p}")),
                    Some(MenuItem::Model(p, m)) => Cow::Owned(format!("model-{p}-{m}")),
                    None => Cow::Borrowed("model-none"),
                },
                |s: &App, i| menu_row(s, i),
            ),
        ))
        .fill(t.card)
}

fn menu_item(s: &App, i: usize) -> Option<MenuItem> {
    // Flatten by walking the providers: the catalog is a few hundred rows at most.
    let providers = &s.model.models.options.as_ref()?.providers;
    let mut at = 0;
    for (p, provider) in providers.iter().enumerate() {
        if at == i {
            return Some(MenuItem::Provider(p));
        }
        at += 1;
        let n = provider.models.as_ref().map_or(0, Vec::len);
        if i < at + n {
            return Some(MenuItem::Model(p, i - at));
        }
        at += n;
    }
    None
}

fn menu_row(s: &App, i: usize) -> El {
    let t = tok::theme(s.dark);
    let Some(options) = &s.model.models.options else { return el() };
    let current = s.current_model();
    match menu_item(s, i) {
        Some(MenuItem::Provider(p)) => {
            let provider = &options.providers[p];
            let heading = if usable(provider) {
                provider.name.clone()
            } else {
                tf!(s, "model.provider_sign_in", provider = provider.name)
            };
            col().w_full().py(4.0).child(text(heading).font(type_::SECTION).color(t.text_secondary))
        }
        Some(MenuItem::Model(p, m)) => {
            let provider = &options.providers[p];
            let model = provider.models.as_ref().map(|v| v[m].clone()).unwrap_or_default();
            let active = current
                .as_ref()
                .is_some_and(|(cm, cp)| *cm == model && cp.as_deref().is_none_or(|cp| cp == provider.slug));
            let ok = usable(provider);
            let (pick_model, pick_provider) = (model.clone(), provider.slug.clone());
            let mut item = row()
                .key(format!("model-{p}-{m}"))
                .role("menuitem")
                .label(model.as_str())
                .focusable(ok)
                .disabled(!ok)
                .w_full()
                .px(10.0)
                .h(ROW_HEIGHT - 2.0)
                .radius(6.0)
                .items_center()
                .gap(8.0)
                .child(text(if active { "✓" } else { " " }).font(type_::LABEL).color(t.text))
                .child(text(model).truncate().color(if ok { t.text } else { t.text_secondary }).grow(1.0));
            if ok {
                item =
                    item.hover_fill(t.hover).on_press(move |s: &mut App| s.select_model(&pick_model, &pick_provider));
            }
            item
        }
        None => el(),
    }
}

/// The question a guarded model asks, in place under the header.
pub fn confirm_panel(s: &App) -> Option<El> {
    let t = tok::theme(s.dark);
    let ask = s.active()?.model_confirm.as_ref()?;
    let mut body = col()
        .key("model-confirm")
        .role("alertdialog")
        .label(tf!(s, "model.confirm_title", model = ask.model))
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .fill(t.card)
        .border(1.0, tok::accent(3, s.dark))
        .child(text(tf!(s, "model.confirm_title", model = ask.model)).font(type_::TITLE).color(t.text));
    if !ask.message.is_empty() {
        body = body.child(text(ask.message.clone()).wrap().color(t.text));
    }
    for (_, title) in &ask.warnings {
        if !title.is_empty() {
            body = body.child(muted(tf!(s, "model.warning", title = title), s.dark));
        }
    }
    // Declining is free (nothing was applied), so it takes focus first.
    let yes = button("model-confirm-yes", t!(s, "model.switch"), s.dark, App::confirm_model);
    let no = button("model-confirm-no", t!(s, "model.keep"), s.dark, App::decline_model).autofocus();
    Some(body.child(row().gap(8.0).flex_wrap().child(yes).child(no)))
}
