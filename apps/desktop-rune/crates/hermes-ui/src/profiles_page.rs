//! Settings → Profiles, and the profile switcher of the sidebar.
//!
//! The page lists the profiles the gateway has: which one the window looks at, each one's model
//! and description, and what can be done with it (look at it, edit it, rename it, delete it; the
//! default profile is neither renamed nor deleted here). The switcher is the same list as a menu:
//! picking one is not a new connection, only another profile's sessions in the list.
//!
//! The dialogs (create, rename, delete) and the editor hold their text in the view and send it in
//! the event that submits them; the model answers the dialog that asked (its serial).

use crate::forms::{
    actions_row, alert, banner, confirm_dialog, dropdown, field_shell, input_control, modal_overlay, page_column,
    working_primary,
};
use crate::widgets::{button, dot, link, muted, primary};
use crate::{App, Menu};
use hermes_model::profiles::{self, DialogKind};
use hermes_model::{Event, PageEvent, SettingsPage};
use rune::tok::{self, type_};
use rune::{Cx, El, TextEdit, col, row, text};

/// What the profile pages hold in the view.
#[derive(Default)]
pub struct ProfilesUi {
    pub name: TextEdit,
    pub description: TextEdit,
    /// The profile a new one is cloned from (`""`: a fresh one).
    pub clone_from: String,
    /// The dialog (its serial) these fields were cleared for.
    pub dialog: Option<u64>,
    /// The editor's description, and the editor (its serial) it was filled for.
    pub detail_description: TextEdit,
    pub detail: Option<u64>,
    /// The model pin picked in the editor and not saved yet: `(model, provider)`.
    pub pin: Option<(String, String)>,
}

impl ProfilesUi {
    /// The pin the editor shows: the one picked, else the one the profile has.
    pub fn pinned(&self, model: &hermes_model::State) -> Option<(String, Option<String>)> {
        if let Some((m, p)) = &self.pin {
            return Some((m.clone(), Some(p.clone())));
        }
        let described = model.profiles.detail.as_ref()?.described.as_ref()?;
        (!described.model.is_empty()).then(|| (described.model.clone(), Some(described.provider.clone())))
    }

    /// A dialog opened or closed, an editor read: the fields start from what the model says.
    pub(crate) fn sync(&mut self, model: &hermes_model::State) {
        let dialog = model.profiles.dialog.as_ref().map(|d| d.serial);
        if self.dialog != dialog {
            self.dialog = dialog;
            self.name = TextEdit::default();
            self.description = TextEdit::default();
            self.clone_from = String::new();
            if let Some(DialogKind::Rename { from }) = model.profiles.dialog.as_ref().map(|d| d.kind.clone()) {
                self.name.replace_text(&from);
            }
        }
        match model.profiles.detail.as_ref() {
            None => {
                self.detail = None;
                self.pin = None;
                self.detail_description = TextEdit::default();
            }
            // The editor is filled once, when what it edits has been read; typing is never
            // overwritten by a later refresh.
            Some(detail) if self.detail != Some(detail.serial) => {
                if let Some(described) = &detail.described {
                    self.detail = Some(detail.serial);
                    self.pin = None;
                    self.detail_description.replace_text(&described.description);
                }
            }
            Some(_) => {}
        }
    }
}

impl App {
    /// A model pinned in the editor (not saved until the editor is).
    pub fn pick_profile_pin(&mut self, model: &str, provider: &str) {
        self.close_model_menu();
        self.profiles_ui.pin = Some((model.to_owned(), provider.to_owned()));
    }

    pub fn open_profile_pin_picker(&mut self) {
        self.open_model_menu(Menu::ProfilePin);
    }

    /// Look at another profile; the menu closes.
    pub fn select_profile(&mut self, name: &str) {
        self.profile_menu_open = false;
        self.dispatch(Event::Page(PageEvent::SelectProfile { name: name.to_owned() }));
    }
}

fn label_of(row: &hermes_wire::types::CanonicalProfileRow) -> String {
    row.display_name.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| row.name.clone())
}

// ---- the sidebar's switcher ------------------------------------------------------------------

/// The profile the window looks at, and the others to look at instead (shown only where there is
/// more than one to choose from).
pub fn switcher(s: &App) -> Option<El> {
    let list = &s.model.profiles.list;
    if list.rows.len() < 2 {
        return None;
    }
    let t = tok::theme(s.dark);
    let viewing = profiles::viewing(&s.model);
    let shown = list.row(viewing).map_or_else(|| viewing.to_owned(), label_of);
    let mut out = col()
        .key("profiles-switcher")
        .gap(4.0)
        // The menu is closed when the focus leaves it (Tab away, or into the page).
        .on_focus_within_change(|s: &mut App, within, _: &mut rune::Tx| {
            if !within && s.profile_menu_open {
                s.profile_menu_open = false;
            }
        })
        .child(
            row()
                .key("profile-picker")
                .role("button")
                .label(tf!(s, "profiles.picker_label", profile = shown))
                .expanded(s.profile_menu_open)
                .focusable(true)
                .press_on_return()
                .gap(8.0)
                .px(10.0)
                .h(32.0)
                .radius(8.0)
                .items_center()
                .hover_fill(t.hover)
                .on_press(|s: &mut App| s.profile_menu_open = !s.profile_menu_open)
                .on_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut rune::Tx| {
                    if ev.key == rune::Key::Escape && s.profile_menu_open {
                        s.profile_menu_open = false;
                        return true;
                    }
                    false
                })
                .child(text(tf!(s, "profiles.picker", profile = shown)).truncate().color(t.text).grow(1.0)),
        );
    if s.profile_menu_open {
        let mut menu =
            col().key("profile-menu").role("menu").label(t!(s, "profiles.menu_label")).focus_group().gap(2.0);
        for name in list.names() {
            let row_info = list.row(name);
            let label = row_info.map_or_else(|| name.to_owned(), label_of);
            let current = name == viewing;
            let pick = name.to_owned();
            menu = menu.child(
                row()
                    .key(format!("profile-{name}"))
                    .role("menuitemradio")
                    .label(&label)
                    .checked(current)
                    .focusable(true)
                    .press_on_return()
                    .w_full()
                    .px(10.0)
                    .h(30.0)
                    .radius(8.0)
                    .items_center()
                    .gap(8.0)
                    .fill(if current { crate::look::look(s.dark).selected } else { t.card })
                    .hover_fill(t.hover)
                    .on_press(move |s: &mut App| s.select_profile(&pick))
                    // Escape closes the menu and gives the focus back to its button.
                    .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                        if ev.key != rune::Key::Escape {
                            return false;
                        }
                        s.profile_menu_open = false;
                        tx.focus("profile-picker", true);
                        true
                    })
                    .child(text(label).truncate().color(t.text).grow(1.0))
                    .child(if current { muted(t!(s, "profiles.viewing"), s.dark) } else { col() }),
            );
        }
        out = out.child(menu).child(link("profiles-manage", t!(s, "profiles.manage"), s.dark, |s| {
            s.profile_menu_open = false;
            s.open_settings(SettingsPage::Profiles);
        }));
    }
    Some(out)
}

// ---- the page --------------------------------------------------------------------------------

pub fn view(s: &App, _: &mut Cx<App>) -> El {
    if s.model.profiles.detail.is_some() { editor(s) } else { list(s) }
}

fn list(s: &App) -> El {
    let t = tok::theme(s.dark);
    let center = &s.model.profiles;
    let viewing = profiles::viewing(&s.model);
    let title = text(t!(s, "profiles.title")).font(type_::TITLE).color(t.text).grow(1.0);
    let add = button("profile-new", t!(s, "profiles.new"), s.dark, |s| {
        s.dispatch(Event::Page(PageEvent::OpenProfileDialog { kind: DialogKind::Create }));
    });
    let header = if s.compact() {
        col().gap(8.0).w_full().child(title).child(actions_row("profiles-header-actions").child(add))
    } else {
        row().items_center().gap(8.0).child(title).child(add)
    };
    let mut out = page_column("profiles", t!(s, "profiles.title")).child(header);
    if let Some((ok, said)) = &center.banner {
        out = out.child(banner("profiles-banner", *ok, s.say(said), s.dark)).child(link(
            "profiles-banner-dismiss",
            t!(s, "settings.dismiss"),
            s.dark,
            |s| s.dispatch(Event::Page(PageEvent::DismissProfileBanner)),
        ));
    }
    if let Some(why) = &center.list.error {
        out = out
            .child(banner("profiles-error", false, tf!(s, "profiles.read_failed", why = s.say(why)), s.dark))
            .child(button("profiles-retry", t!(s, "model.retry"), s.dark, |s| {
                s.dispatch(Event::Page(PageEvent::RefreshProfiles))
            }));
    }
    if !center.list.loaded && center.list.error.is_none() {
        return out.child(muted(t!(s, "profiles.loading"), s.dark).key("profiles-loading"));
    }
    if center.list.rows.is_empty() {
        out = out.child(muted(t!(s, "profiles.none"), s.dark));
    }
    let mut rows = col().key("profile-list").role("list").label(t!(s, "profiles.title")).w_full().min_w(0.0).gap(8.0);
    for name in center.list.names() {
        if let Some(info) = center.list.row(name) {
            rows = rows.child(profile_row(s, info, name == viewing));
        }
    }
    out.child(rows)
}

fn profile_row(s: &App, info: &hermes_wire::types::CanonicalProfileRow, viewing: bool) -> El {
    let t = tok::theme(s.dark);
    let name = info.name.clone();
    let label = label_of(info);
    // A profile's name can be as long as 64 characters: it gives way (with "…") before the row does.
    let mut title = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .child(text(label.clone()).truncate().font(type_::TITLE).color(t.text).min_w(0.0));
    if label != name {
        title = title.child(text(name.clone()).truncate().font(type_::LABEL).color(t.text_secondary).min_w(0.0));
    }
    if viewing {
        title = title
            .child(
                dot(tok::accent(4, s.dark))
                    .key(format!("profile-in-view-{name}"))
                    .role("image")
                    .label(t!(s, "profiles.viewing")),
            )
            .child(muted(t!(s, "profiles.viewing"), s.dark));
    }
    if info.is_default == Some(true) && label != name {
        title = title.child(muted(t!(s, "profiles.default"), s.dark));
    }
    let mut card = col()
        .key(format!("profile-row-{name}"))
        .role("listitem")
        .label(&label)
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.card)
        .child(title);
    if let Some(description) = info.description.as_deref().filter(|d| !d.is_empty()) {
        card = card.child(muted(description.to_owned(), s.dark).w_full());
    }
    if let Some(model) = info.model.as_deref().filter(|m| !m.is_empty()) {
        let said = match info.provider.as_deref().filter(|p| !p.is_empty()) {
            Some(provider) => tf!(s, "models.main_value", model = model, provider = provider),
            None => model.to_owned(),
        };
        card = card.child(muted(said, s.dark).w_full());
    }
    if let Some(skills) = info.skill_count.filter(|n| *n > 0) {
        card = card.child(muted(tn!(s, "profiles.skills", skills.unsigned_abs()), s.dark));
    }
    let mut actions = actions_row(&format!("profile-actions-{name}"));
    if !viewing {
        let pick = name.clone();
        actions = actions.child(link(format!("profile-use-{name}"), t!(s, "profiles.use"), s.dark, move |s| {
            s.select_profile(&pick)
        }));
    }
    let edit = name.clone();
    actions = actions.child(link(format!("profile-edit-{name}"), t!(s, "profiles.edit"), s.dark, move |s| {
        s.dispatch(Event::Page(PageEvent::OpenProfileDetail { name: edit.clone() }));
    }));
    if info.is_default != Some(true) {
        let (rename, delete) = (name.clone(), name.clone());
        actions = actions
            .child(link(format!("profile-rename-{name}"), t!(s, "profiles.rename"), s.dark, move |s| {
                s.dispatch(Event::Page(PageEvent::OpenProfileDialog {
                    kind: DialogKind::Rename { from: rename.clone() },
                }));
            }))
            .child(link(format!("profile-delete-{name}"), t!(s, "profiles.delete"), s.dark, move |s| {
                s.dispatch(Event::Page(PageEvent::OpenProfileDialog {
                    kind: DialogKind::Delete { name: delete.clone() },
                }));
            }));
    }
    card.child(actions)
}

// ---- the editor ------------------------------------------------------------------------------

fn editor(s: &App) -> El {
    let t = tok::theme(s.dark);
    let Some(detail) = s.model.profiles.detail.as_ref() else { return list(s) };
    let mut out = page_column("profile-editor", t!(s, "profiles.edit_title"))
        .child(row().items_center().gap(8.0).child(link("profile-editor-back", t!(s, "profiles.back"), s.dark, |s| {
            s.dispatch(Event::Page(PageEvent::CloseProfileDetail));
        })))
        .child(text(tf!(s, "profiles.edit_of", profile = detail.name)).font(type_::TITLE).color(t.text));
    if detail.loading {
        return out.child(muted(t!(s, "profiles.loading"), s.dark).key("profile-editor-loading"));
    }
    if let Some(why) = &detail.error {
        return out.child(banner(
            "profile-editor-error",
            false,
            tf!(s, "profiles.read_failed", why = s.say(why)),
            s.dark,
        ));
    }
    let Some(described) = &detail.described else { return out };
    let description =
        input_control(&s.profiles_ui.detail_description, "profile-description", t!(s, "profiles.description"), s.dark)
            .on_edit(|s: &mut App| &mut s.profiles_ui.detail_description);
    out = out.child(field_shell(
        "profile-description",
        t!(s, "profiles.description"),
        Some(t!(s, "profiles.description_help")),
        None,
        description,
        s.dark,
    ));
    let pin = s.profiles_ui.pinned(&s.model);
    let shown = match &pin {
        Some((model, Some(provider))) if !provider.is_empty() => {
            tf!(s, "models.main_value", model = model, provider = provider)
        }
        Some((model, _)) => model.clone(),
        None => t!(s, "profiles.no_pin").to_owned(),
    };
    let pinned_control = col().gap(6.0).child(text(shown).key("profile-pin-value").wrap().color(t.text)).child(
        actions_row("profile-pin-actions").child(button(
            "profile-pin-change",
            t!(s, "models.change"),
            s.dark,
            App::open_profile_pin_picker,
        )),
    );
    out = out
        .child(field_shell(
            "profile-pin",
            t!(s, "profiles.model_pin"),
            Some(t!(s, "profiles.model_pin_help")),
            None,
            pinned_control,
            s.dark,
        ))
        .child(muted(
            tf!(
                s,
                "profiles.counts",
                skills = described.skills,
                toolsets = described.toolsets,
                servers = described.mcp_servers
            ),
            s.dark,
        ));
    let serial = detail.serial;
    out = out.child(actions_row("profile-editor-actions").child(working_primary(
        "profile-save",
        t!(s, "profiles.save"),
        t!(s, "models.saving"),
        detail.saving,
        true,
        s.dark,
        move |s| {
            let description = s.profiles_ui.detail_description.text.clone();
            let pin = s.profiles_ui.pin.clone();
            s.dispatch(Event::Page(PageEvent::SaveProfileDetail { serial, description, pin }));
        },
    )));
    match &detail.saved {
        Some(Ok(())) => out = out.child(banner("profile-saved", true, t!(s, "profiles.saved").to_owned(), s.dark)),
        Some(Err(why)) => out = out.child(banner("profile-save-failed", false, s.say(why), s.dark)),
        None => {}
    }
    if let Some(ask) = &detail.confirm {
        let mut question = col()
            .key("profile-pin-confirm")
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
                // It comes up under the pointer that pressed Save: its yes waits to be read.
                .child(primary("profile-pin-confirm-yes", t!(s, "model.switch"), s.dark, move |s| {
                    if s.dialog_settled() {
                        let description = s.profiles_ui.detail_description.text.clone();
                        s.dispatch(Event::Page(PageEvent::ConfirmProfilePin { serial, description }));
                    }
                }))
                .child(button("profile-pin-confirm-no", t!(s, "model.keep"), s.dark, |s| {
                    s.dispatch(Event::Page(PageEvent::DeclineProfilePin));
                })),
        );
        out = out.child(question);
    }
    out
}

// ---- the dialogs -----------------------------------------------------------------------------

/// The create / rename / delete dialog, while one is open.
pub fn dialog_overlay(s: &App) -> Option<El> {
    let dialog = s.model.profiles.dialog.as_ref()?;
    let serial = dialog.serial;
    match &dialog.kind {
        DialogKind::Delete { name } => {
            let mut body = t!(s, "profiles.delete_body").to_owned();
            if let Some(why) = &dialog.error {
                body = tf!(s, "profiles.delete_failed", body = body, why = s.say(why));
            }
            Some(modal_overlay(confirm_dialog(
                "profile-delete-confirm",
                &tf!(s, "profiles.delete_title", profile = name),
                &body,
                t!(s, "profiles.delete_safe"),
                t!(s, "profiles.delete_yes"),
                s.dark,
                |s| s.dispatch(Event::Page(PageEvent::CloseProfileDialog)),
                move |s| {
                    s.dispatch(Event::Page(PageEvent::SubmitProfileDialog {
                        serial,
                        name: String::new(),
                        description: String::new(),
                        clone_from: None,
                    }));
                },
            )))
        }
        DialogKind::Create | DialogKind::Rename { .. } => Some(modal_overlay(form_dialog(s, dialog))),
    }
}

fn form_dialog(s: &App, dialog: &profiles::ProfileDialog) -> El {
    let t = tok::theme(s.dark);
    let create = dialog.kind == DialogKind::Create;
    let serial = dialog.serial;
    let title = if create { t!(s, "profiles.new_title").to_owned() } else { t!(s, "profiles.rename_title").to_owned() };
    let name_error = dialog.field_errors.get("name").map(|m| m.render(&s.i18n));
    let name = input_control(&s.profiles_ui.name, "profile-name", t!(s, "profiles.name"), s.dark)
        .autofocus()
        .on_edit(|s: &mut App| &mut s.profiles_ui.name);
    let mut body = col()
        .key("profile-dialog")
        .role("dialog")
        .label(&title)
        .modal(true, |s: &mut App| s.dispatch(Event::Page(PageEvent::CloseProfileDialog)))
        .w_full()
        .max_w(430.0)
        .padding(18.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.card)
        .child(text(title).font(type_::TITLE).color(t.text).wrap().w_full())
        .child(field_shell(
            "profile-name",
            t!(s, "profiles.name"),
            Some(t!(s, "profiles.name_help")),
            name_error,
            name,
            s.dark,
        ));
    if create {
        let description =
            input_control(&s.profiles_ui.description, "profile-new-description", t!(s, "profiles.description"), s.dark)
                .on_edit(|s: &mut App| &mut s.profiles_ui.description);
        let mut options = vec![(String::new(), t!(s, "profiles.fresh").to_owned())];
        options.extend(
            s.model.profiles.list.names().into_iter().map(|n| (n.to_owned(), tf!(s, "profiles.clone_of", profile = n))),
        );
        let clone = dropdown(
            s,
            "profile-clone",
            t!(s, "profiles.clone_from"),
            &s.profiles_ui.clone_from,
            &options,
            s.dark,
            |s, value| {
                s.profiles_ui.clone_from = value;
            },
        );
        body = body
            .child(field_shell(
                "profile-new-description",
                t!(s, "profiles.description"),
                None,
                None,
                description,
                s.dark,
            ))
            .child(field_shell(
                "profile-clone",
                t!(s, "profiles.clone_from"),
                Some(t!(s, "profiles.clone_help")),
                None,
                clone,
                s.dark,
            ));
    }
    if let Some(why) = &dialog.error {
        body = body.child(alert("profile-dialog-error", s.say(why), s.dark));
    }
    let working = dialog.working;
    body.child(
        actions_row("profile-dialog-actions")
            .child(button("profile-dialog-cancel", t!(s, "profiles.cancel"), s.dark, |s| {
                s.dispatch(Event::Page(PageEvent::CloseProfileDialog));
            }))
            .child(working_primary(
                "profile-dialog-submit",
                if create { t!(s, "profiles.create") } else { t!(s, "profiles.rename_yes") },
                if create { t!(s, "profiles.creating") } else { t!(s, "profiles.renaming") },
                working,
                true,
                s.dark,
                move |s| {
                    let name = s.profiles_ui.name.text.clone();
                    let description = s.profiles_ui.description.text.clone();
                    let clone_from = Some(s.profiles_ui.clone_from.clone()).filter(|c| !c.is_empty());
                    s.dispatch(Event::Page(PageEvent::SubmitProfileDialog { serial, name, description, clone_from }));
                },
            )),
    )
}
