//! The model picker, as an overlay, and the confirmation a guarded model asks for.
//!
//! The picker lists a catalog (`model.options`): each provider with its models, the one in use
//! marked, a provider the user is not signed in to shown but not pickable. A filter field above
//! the list keeps the models whose id or provider has every word typed ([`models::picker_rows`]).
//! It is one overlay for three questions, told apart by [`Menu`]:
//!
//! - **the chat's model** ([`Menu::Model`]): a pick is sent for the session on screen (a pick made
//!   during a turn waits for the next one), and under the filter sit that model's presets, its
//!   reasoning effort and its speed, shown only as far as the catalog says it has them;
//! - **the main model** of the profile ([`Menu::MainModel`], the Models page);
//! - **a profile's model pin** ([`Menu::ProfilePin`], the profile editor).
//!
//! A model the gateway guards (cost, data policy, a large context) is not applied: the gateway
//! answers with its warnings, and the user chooses between switching anyway and keeping the current
//! model (`lib/guarded-model-switch.ts`: declining is free, nothing was applied).
//!
//! The overlay is a child of the window (Rune's overlays are), a dialog the keyboard owns while it
//! is up: the filter has the focus, Down goes to the first model, the arrows walk the list, Return
//! picks and Escape closes it.

use crate::forms::{input_control, segmented};
use crate::widgets::{button, muted, primary};
use crate::{App, Menu};
use hermes_model::edits::{Edit, EditState};
use hermes_model::models::{self, PickerRow, REASONING_LEVELS};
use hermes_wire::types::ModelOptionsResult;
use rune::tok::{self, type_};
use rune::{Cx, El, GrowthSpec, ScrollSpec, col, el, row, text};
use std::borrow::Cow;
use std::rc::Rc;

const ROW_HEIGHT: f32 = 30.0;

/// The catalog the open picker shows.
fn options_of(s: &App) -> Option<&ModelOptionsResult> {
    match s.menu {
        Menu::Model => s.model.models.options.as_ref(),
        Menu::MainModel => s.model.models_page.catalog.options.as_ref(),
        // The profile edited has its own catalog: what it can use is what its keys allow.
        Menu::ProfilePin => s.model.profiles.detail.as_ref()?.catalog.options.as_ref(),
        Menu::Closed | Menu::Resume => None,
    }
}

/// The model and provider in use (marked in the list).
fn current_of(s: &App) -> Option<(String, Option<String>)> {
    match s.menu {
        Menu::Model => s.current_model(),
        Menu::MainModel => models::main_model(&s.model).map(|(m, p)| (m, Some(p))),
        Menu::ProfilePin => s.profiles_ui.pinned(&s.model),
        Menu::Closed | Menu::Resume => None,
    }
}

/// Why the catalog could not be read, as the user is told.
fn error_of(s: &App) -> Option<String> {
    match s.menu {
        Menu::Model => s.model.models.error.as_ref().map(|e| s.say(e)),
        Menu::MainModel => s.model.models_page.catalog.error.as_ref().map(|e| s.say(e)),
        Menu::ProfilePin => s.model.profiles.detail.as_ref()?.catalog.error.as_ref().map(|e| s.say(e)),
        Menu::Closed | Menu::Resume => None,
    }
}

fn retry(s: &mut App) {
    match s.menu {
        Menu::Model => {
            let session_id = s.model.active_session.clone();
            s.dispatch(hermes_model::Event::LoadModelOptions { session_id });
        }
        Menu::ProfilePin => s.dispatch(hermes_model::Event::Page(hermes_model::PageEvent::LoadPinCatalog)),
        _ => s.dispatch(hermes_model::Event::Page(hermes_model::PageEvent::RefreshModels)),
    }
}

/// A pick: what it means depends on the question the picker was opened for.
fn pick(s: &mut App, model: &str, provider: &str) {
    match s.menu {
        Menu::Model => s.select_model(model, provider),
        Menu::MainModel => s.pick_main_model(model, provider),
        Menu::ProfilePin => s.pick_profile_pin(model, provider),
        Menu::Closed | Menu::Resume => {}
    }
}

/// The overlay, while a picker is open: above everything, the window behind it dimmed.
pub fn overlay(s: &App, _: &mut Cx<App>) -> Option<El> {
    if matches!(s.menu, Menu::Closed | Menu::Resume) {
        return None;
    }
    let t = tok::theme(s.dark);
    let mut panel = col()
        .key("model-menu")
        .role("dialog")
        .label(t!(s, "model.menu_label"))
        .modal(true, App::close_model_menu)
        .w_full()
        .max_w(440.0)
        .max_h(580.0)
        .padding(12.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.card);
    let Some(options) = options_of(s) else {
        let body = match error_of(s) {
            Some(why) => col()
                .gap(8.0)
                .child(muted(tf!(s, "model.read_failed", why = why), s.dark))
                .child(button("model-menu-retry", t!(s, "model.retry"), s.dark, retry).autofocus()),
            None => col().child(muted(t!(s, "model.loading"), s.dark)),
        };
        return Some(frame(panel.child(body)));
    };
    let rows = Rc::new(models::picker_rows(options, &s.model_filter.text));
    let first = rows.iter().find_map(|row| match row {
        PickerRow::Model(p, m) if models::usable(&options.providers[*p]) => Some(format!("model-{p}-{m}")),
        _ => None,
    });
    let filter = input_control(&s.model_filter, "model-filter", t!(s, "model.filter"), s.dark)
        .placeholder(t!(s, "model.filter"), t.text_secondary)
        .autofocus()
        .on_edit(|s: &mut App| &mut s.model_filter)
        .on_input_key(move |_: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
            // Down leaves the field for the first model there is to pick.
            if ev.key == rune::Key::Down
                && let Some(first) = &first
            {
                tx.focus(first.clone(), true);
                return true;
            }
            false
        });
    panel = panel.child(filter);
    if s.menu == Menu::Model
        && let Some(presets) = presets(s, options)
    {
        panel = panel.child(presets);
    }
    if rows.is_empty() {
        let message = if s.model_filter.text.trim().is_empty() { t!(s, "model.none") } else { t!(s, "model.no_match") };
        return Some(frame(panel.child(muted(message, s.dark).key("model-empty"))));
    }
    let count = rows.len();
    let for_keys = rows.clone();
    let list = col().key("model-menu-list").w_full().max_h(320.0).scroll(ScrollSpec { stick_bottom: false }).child(
        col()
            .key("model-menu-rows")
            .role("listbox")
            .label(t!(s, "model.menu_label"))
            .focus_group()
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                ROW_HEIGHT,
                move |_: &App, i| match for_keys.get(i) {
                    Some(PickerRow::Provider(p)) => Cow::Owned(format!("provider-{p}")),
                    Some(PickerRow::Model(p, m)) => Cow::Owned(format!("model-{p}-{m}")),
                    None => Cow::Borrowed("model-none"),
                },
                move |s: &App, i| rows.get(i).map_or_else(el, |row| menu_row(s, row)),
            ),
    );
    Some(frame(panel.child(list)))
}

/// The panel centered over a scrim that closes it: the window behind is dimmed and not reachable.
fn frame(panel: El) -> El {
    col()
        .key("model-overlay")
        .w_full()
        .h_full()
        .absolute(0.0, 0.0)
        .padding(16.0)
        .center()
        .fill(rune::Color::BLACK.alpha(0.28))
        .child(panel)
}

fn menu_row(s: &App, row_at: &PickerRow) -> El {
    let t = tok::theme(s.dark);
    let Some(options) = options_of(s) else { return el() };
    match row_at {
        PickerRow::Provider(p) => {
            let provider = &options.providers[*p];
            let heading = if models::usable(provider) {
                provider.name.clone()
            } else {
                tf!(s, "model.provider_sign_in", provider = provider.name)
            };
            col().w_full().py(4.0).child(text(heading).font(type_::SECTION).color(t.text_secondary))
        }
        PickerRow::Model(p, m) => {
            let provider = &options.providers[*p];
            let model = provider.models.as_ref().map(|v| v[*m].clone()).unwrap_or_default();
            let active = current_of(s).as_ref().is_some_and(|(cm, cp)| {
                *cm == model && cp.as_deref().is_none_or(|cp| cp.is_empty() || cp == provider.slug)
            });
            let ok = models::usable(provider);
            let (pick_model, pick_provider) = (model.clone(), provider.slug.clone());
            let mut item = row()
                .key(format!("model-{p}-{m}"))
                .role("option")
                .label(model.as_str())
                .checked(active)
                .focusable(ok)
                .disabled(!ok)
                .w_full()
                .px(10.0)
                .h(ROW_HEIGHT - 2.0)
                .radius(6.0)
                .items_center()
                .gap(8.0)
                .child(text(model).truncate().color(if ok { t.text } else { t.text_secondary }).grow(1.0));
            if active {
                // In use is said in words as well as by the tick (a screen reader reads `checked`).
                item = item.child(text(t!(s, "model.in_use")).font(type_::LABEL).color(t.text_secondary));
            }
            if ok {
                item = item
                    .press_on_return()
                    .focus_fill(t.hover)
                    .hover_fill(t.hover)
                    .on_press(move |s: &mut App| pick(s, &pick_model, &pick_provider));
            }
            item
        }
    }
}

/// The presets of the model in use in the session on screen, as far as the catalog declares them.
fn presets(s: &App, options: &ModelOptionsResult) -> Option<El> {
    let open = s.active()?;
    let (model, provider) = s.current_model()?;
    let provider = provider.filter(|p| !p.is_empty())?;
    let have = models::presets_of(options, &provider, &model);
    if have.none() {
        return None;
    }
    let session_id = open.session_id.clone();
    let mut out = col().key("model-presets").role("group").label(t!(s, "model.presets")).w_full().gap(8.0);
    if have.reasoning {
        let current = models::effort_of(&open.info);
        let levels: Vec<(String, String)> = REASONING_LEVELS
            .iter()
            .filter(|l| **l != "none" || have.can_disable_reasoning)
            .map(|l| ((*l).to_owned(), effort_label(s, l).to_owned()))
            .collect();
        let id = session_id.clone();
        out = out.child(preset_group(
            s,
            "preset-effort",
            t!(s, "model.preset.effort"),
            segmented(
                "preset-effort-control",
                t!(s, "model.preset.effort"),
                &current,
                &levels,
                s.dark,
                move |s, level| {
                    s.set_reasoning(&id, &level);
                },
            ),
        ));
    }
    if have.fast || have.ultrafast {
        let mut tiers = vec![("normal".to_owned(), t!(s, "model.preset.normal").to_owned())];
        if have.fast {
            tiers.push(("fast".to_owned(), t!(s, "model.preset.fast").to_owned()));
        }
        if have.ultrafast {
            tiers.push(("ultrafast".to_owned(), t!(s, "model.preset.ultrafast").to_owned()));
        }
        let id = session_id;
        out = out.child(preset_group(
            s,
            "preset-speed",
            t!(s, "model.preset.speed"),
            segmented(
                "preset-speed-control",
                t!(s, "model.preset.speed"),
                models::tier_of(&open.info),
                &tiers,
                s.dark,
                move |s, tier| s.set_speed(&id, &tier),
            ),
        ));
    }
    // What a preset is doing (or why it did not apply) is said here, where it was picked.
    if let Some(pending) = &open.edit
        && matches!(pending.edit, Edit::Reasoning { .. } | Edit::Speed { .. })
    {
        let (key, role, said) = match &pending.state {
            EditState::Working => ("preset-working", "status", t!(s, "model.preset.working").to_owned()),
            EditState::Failed(why) => ("preset-failed", "alert", s.say(why)),
            EditState::Deferred(note) => ("preset-deferred", "status", s.say(note)),
        };
        out = out.child(
            text(said.clone())
                .key(key)
                .role(role)
                .label(said)
                .wrap()
                .font(type_::LABEL)
                .color(tok::theme(s.dark).text_secondary),
        );
    }
    Some(out)
}

fn preset_group(s: &App, key: &str, label: &str, control: El) -> El {
    let t = tok::theme(s.dark);
    col()
        .key(key)
        .role("group")
        .label(label)
        .w_full()
        .gap(4.0)
        .child(text(label).font(type_::LABEL).color(t.text_secondary))
        .child(control)
}

fn effort_label(s: &App, level: &str) -> &'static str {
    match level {
        "none" => t!(s, "model.effort.none"),
        "minimal" => t!(s, "model.effort.minimal"),
        "low" => t!(s, "model.effort.low"),
        "medium" => t!(s, "model.effort.medium"),
        "high" => t!(s, "model.effort.high"),
        "xhigh" => t!(s, "model.effort.xhigh"),
        "max" => t!(s, "model.effort.max"),
        _ => t!(s, "model.effort.ultra"),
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
    // The question comes up under the pointer that picked the model: its yes waits to be read.
    let yes = primary("model-confirm-yes", t!(s, "model.switch"), s.dark, |s: &mut App| {
        if s.dialog_settled() {
            s.confirm_model();
        }
    });
    let no = button("model-confirm-no", t!(s, "model.keep"), s.dark, App::decline_model).autofocus();
    Some(body.child(row().gap(8.0).flex_wrap().child(yes).child(no)))
}
