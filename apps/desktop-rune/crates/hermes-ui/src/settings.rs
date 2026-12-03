//! Native Settings: the shell and its first page, connection management. Pages that are not
//! native yet keep the browser Settings as their explicit fallback.

use crate::App;
use crate::forms::{
    actions_row, alert, banner, confirm_dialog, dropdown, field_shell, input_control, modal_overlay, page_column,
    reveal_button, secret_control, segmented, working_button, working_primary,
};
use crate::widgets::{button, dot, link, muted};
use hermes_model::{EditorKind, Event, Route, SettingsPage};
use rune::tok::{self, type_};
use rune::{Cx, El, ScrollSpec, col, row, text};
use serde_json::Value;

const STORE_KEY_PATH: &str = "keyPath"; // i18n-ok: shared store field name
const STORE_REMOTE_HERMES_PATH: &str = "remoteHermesPath"; // i18n-ok: shared store field name
const STORE_REMOTE_PROFILE: &str = "remoteProfile"; // i18n-ok: shared store field name
const STORE_AUTH_MODE: &str = "authMode"; // i18n-ok: shared store field name
const STORE_LAUNCH_MODE: &str = "launchMode"; // i18n-ok: shared store field name
const STORE_TOKEN_SEALED: &str = "tokenSealed"; // i18n-ok: shared registry field name
const STORE_SIGNED_IN: &str = "signedIn"; // i18n-ok: sanitized registry field name
const LOCAL_ID: &str = "local"; // i18n-ok: the shared store's id of this device

pub(crate) fn page_name(s: &App, page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::Connections => t!(s, "settingspage.page.connections"),
        SettingsPage::General => t!(s, "settingspage.page.general"),
        SettingsPage::Appearance => t!(s, "settingspage.page.appearance"),
        SettingsPage::Config => t!(s, "settingspage.page.config"),
        SettingsPage::Environment => t!(s, "settingspage.page.environment"),
        SettingsPage::Models => t!(s, "settingspage.page.models"),
        SettingsPage::Profiles => t!(s, "settingspage.page.profiles"),
        SettingsPage::Capabilities => t!(s, "settingspage.page.capabilities"),
        SettingsPage::Vault => t!(s, "settingspage.page.vault"),
        SettingsPage::About => t!(s, "settingspage.page.about"),
    }
}

const PAGES: [SettingsPage; 10] = [
    SettingsPage::Connections,
    SettingsPage::General,
    SettingsPage::Appearance,
    SettingsPage::Config,
    SettingsPage::Environment,
    SettingsPage::Models,
    SettingsPage::Profiles,
    SettingsPage::Capabilities,
    SettingsPage::Vault,
    SettingsPage::About,
];

/// The settings screen. On a narrow window the subpage list and the subpage take turns.
pub fn main_pane(s: &App, cx: &mut Cx<App>) -> El {
    let Route::Settings(page) = s.model.route else { return col().key("settings-empty") };
    let compact = s.compact();
    let nav = nav_list(s, page);
    let content = match page {
        SettingsPage::Connections => connections_page(s, cx),
        SettingsPage::Models => crate::models_page::view(s, cx),
        SettingsPage::Profiles => crate::profiles_page::view(s, cx),
        other => fallback_page(s, other),
    };
    if compact {
        if s.settings_nav {
            return col().key("settings").w_full().h_full().fill(tok::theme(s.dark).bg).child(nav.w_full().grow(1.0));
        }
        return col()
            .key("settings")
            .w_full()
            .h_full()
            .fill(tok::theme(s.dark).bg)
            .child(row().padding(12.0).gap(8.0).child(link(
                "settings-nav-back",
                t!(s, "settingspage.back_pages"),
                s.dark,
                |s| {
                    s.settings_nav = true;
                },
            )))
            .child(content.w_full().grow(1.0));
    }
    row()
        .key("settings")
        .w_full()
        .h_full()
        .fill(tok::theme(s.dark).bg)
        .child(nav.w(230.0).h_full())
        .child(content.grow(1.0).h_full())
}

fn nav_list(s: &App, current: SettingsPage) -> El {
    let t = tok::theme(s.dark);
    let mut out = col()
        .key("settings-nav")
        .role("navigation")
        .label(t!(s, "settingspage.nav"))
        .padding(12.0)
        .gap(5.0)
        .fill(t.card)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(row().items_center().gap(8.0).child(link(
            "settings-back-chat",
            t!(s, "settingspage.back_chat"),
            s.dark,
            |s| {
                s.navigate(Route::Chat);
            },
        )))
        .child(text(t!(s, "settingspage.title")).font(type_::TITLE).color(t.text));
    for page in PAGES {
        let name = page_name(s, page).to_owned();
        let active = page == current;
        out = out.child(
            row()
                .key(format!("settings-page-{page:?}"))
                .role("button")
                .label(&name)
                .focusable(true)
                .press_on_return()
                .w_full()
                .px(10.0)
                .h(32.0)
                .radius(8.0)
                .items_center()
                .fill(if active { crate::look::look(s.dark).selected } else { t.card })
                .hover_fill(t.hover)
                .on_press(move |s: &mut App| s.open_settings(page))
                .child(text(name).font(type_::LABEL).color(t.text)),
        );
    }
    out
}

fn fallback_page(s: &App, page: SettingsPage) -> El {
    use hermes_model::SettingsState;
    let name = page_name(s, page);
    let mut out = page_column("settings-fallback", name)
        .child(text(name).font(type_::TITLE).color(tok::theme(s.dark).text))
        .child(muted(t!(s, "settingspage.not_native"), s.dark).w_full())
        .child(muted(t!(s, "settingspage.fallback_available"), s.dark).w_full())
        .child(actions_row("settings-fallback-actions").child(crate::forms::working_button(
            "settings-open-browser",
            t!(s, "settingspage.open_browser"),
            t!(s, "settings.opening"),
            s.model.settings == hermes_model::SettingsState::Opening,
            matches!(s.model.status, Some(hermes_gateway::Status::Ready)),
            s.dark,
            |s| s.dispatch(Event::OpenSettings),
        )));
    match &s.model.settings {
        SettingsState::Opening => {
            out = out.child(banner("settings-opening", true, t!(s, "settings.opening").to_owned(), s.dark));
        }
        SettingsState::Failed(why) => {
            out = out.child(banner("settings-error", false, s.say(why), s.dark)).child(
                actions_row("settings-error-actions").child(button(
                    "settings-dismiss",
                    t!(s, "settings.dismiss"),
                    s.dark,
                    |s| s.dispatch(Event::DismissSettings),
                )),
            );
        }
        SettingsState::Idle => {}
    }
    out
}

fn registry(s: &App) -> Option<&Value> {
    s.model.connections_registry.as_ref()
}

fn entries(s: &App) -> Vec<Value> {
    registry(s).and_then(|r| r.get("connections").and_then(Value::as_array).cloned()).unwrap_or_default()
}

fn field<'a>(entry: &'a Value, name: &str) -> &'a str {
    entry.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn entry_label(s: &App, entry: &Value) -> String {
    let label = field(entry, "label");
    if label.is_empty() {
        field(entry, "id").to_owned()
    } else if field(entry, "kind") == "local" && label == hermes_model::LOCAL_STORE_DEFAULT_LABEL {
        t!(s, "connection.this_device").to_owned()
    } else {
        label.to_owned()
    }
}

fn kind_of(s: &App, kind: &str) -> &'static str {
    match kind {
        "local" => t!(s, "connection.kind.local"),
        "ssh" => t!(s, "connection.kind.ssh"),
        "cloud" => t!(s, "connection.kind.cloud"),
        _ => t!(s, "connection.kind.remote"),
    }
}

fn connections_page(s: &App, _: &mut Cx<App>) -> El {
    if s.model.connection_center.editor.is_some() { editor_page(s) } else { connections_list(s) }
}

fn connections_list(s: &App) -> El {
    let t = tok::theme(s.dark);
    let center = &s.model.connection_center;
    let title = text(t!(s, "conn.manage")).font(type_::TITLE).color(t.text).grow(1.0);
    let add_ssh =
        button("conn-add-ssh", t!(s, "conn.add_ssh"), s.dark, |s| s.open_connection_editor(None, EditorKind::Ssh));
    let add_remote = button("conn-add-remote", t!(s, "conn.add_remote"), s.dark, |s| {
        s.open_connection_editor(None, EditorKind::Remote)
    });
    let header = if s.compact() {
        col().gap(8.0).w_full().child(title).child(actions_row("conn-add-actions").child(add_ssh).child(add_remote))
    } else {
        row().items_center().gap(8.0).child(title).child(add_ssh).child(add_remote)
    };
    let mut out = page_column("connections", t!(s, "conn.manage")).child(header);
    if let Some((ok, message)) = &center.banner {
        out = out.child(banner("conn-banner", *ok, s.say(message), s.dark));
    }
    let launch =
        registry(s).and_then(|r| r.get(STORE_LAUNCH_MODE).and_then(Value::as_str)).unwrap_or("primary").to_owned();
    let options = vec![
        ("primary".to_owned(), t!(s, "conn.launch.primary").to_owned()),
        ("last-used".to_owned(), t!(s, "conn.launch.last-used").to_owned()),
    ];
    out = out.child(field_shell(
        "launch-mode",
        t!(s, "conn.launch_mode"),
        None,
        None,
        segmented("launch-mode-control", t!(s, "conn.launch_mode"), &launch, &options, s.dark, |s, mode| {
            s.dispatch(Event::SetLaunchMode { mode });
        }),
        s.dark,
    ));
    let entries = entries(s);
    if entries.is_empty() {
        out = out.child(muted(t!(s, "conn.empty"), s.dark));
    }
    let mut list = col().key("conn-list").role("list").label(t!(s, "conn.table_label")).w_full().gap(8.0);
    for entry in entries {
        list = list.child(connection_row(s, &entry));
    }
    out.child(list)
}

fn connection_row(s: &App, entry: &Value) -> El {
    let t = tok::theme(s.dark);
    let id = field(entry, "id").to_owned();
    let kind = field(entry, "kind");
    let label = entry_label(s, entry);
    let cloud = kind == "cloud";
    let active = s.model.active_connection.as_deref().unwrap_or(LOCAL_ID) == id;
    let primary = registry(s).and_then(|r| r.get("primary").and_then(Value::as_str)) == Some(id.as_str());
    let testing = s.model.connection_center.testing_id(&id);
    let mut title = row().gap(8.0).items_center().child(text(label.clone()).font(type_::TITLE).color(t.text));
    if active {
        title = title.child(
            dot(tok::accent(4, s.dark)).key(format!("conn-in-use-{id}")).role("image").label(t!(s, "conn.in_use")),
        );
    }
    if primary {
        title = title.child(muted(t!(s, "conn.primary"), s.dark));
    }
    let mut detail = row().gap(8.0).flex_wrap().child(muted(kind_of(s, kind), s.dark));
    let target = if kind == "ssh" { field(entry, "host") } else { field(entry, "url") };
    if !target.is_empty() {
        detail = detail.child(muted(target, s.dark).truncate());
    }
    let sealed = entry.get(STORE_TOKEN_SEALED).and_then(Value::as_bool) == Some(true);
    let mut actions = actions_row(&format!("conn-actions-{id}"));
    let editable = hermes_model::connections::editable_kind(entry);
    if let Some(editor_kind) = editable {
        let id_edit = id.clone();
        actions = actions.child(link(format!("conn-edit-{id}"), t!(s, "conn.edit"), s.dark, move |s| {
            s.open_connection_editor(Some(id_edit.clone()), editor_kind);
        }));
    }
    let id_test = id.clone();
    actions = actions.child(working_button(
        &format!("conn-test-{id}"),
        t!(s, "conn.test"),
        t!(s, "conn.testing"),
        testing,
        !cloud,
        s.dark,
        move |s| s.dispatch(Event::TestConnection { id: id_test.clone() }),
    ));
    if !active {
        let id_use = (id != LOCAL_ID).then(|| id.clone());
        actions = actions.child(link(format!("conn-use-{id}"), t!(s, "conn.use_now"), s.dark, move |s| {
            s.dispatch(Event::SelectConnection { connection_id: id_use.clone() });
        }));
    }
    if !primary {
        let id_primary = id.clone();
        actions = actions.child(link(format!("conn-primary-{id}"), t!(s, "conn.make_primary"), s.dark, move |s| {
            s.dispatch(Event::SetPrimaryConnection { id: id_primary.clone() });
        }));
    }
    if editable.is_some() {
        let id_remove = id.clone();
        actions = actions.child(link(format!("conn-delete-{id}"), t!(s, "form.delete"), s.dark, move |s| {
            s.dispatch(Event::AskRemoveConnection { id: id_remove.clone() });
        }));
    }
    let mut rowout = col()
        .key(format!("conn-row-{id}"))
        .role("listitem")
        .label(&label)
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.card)
        .child(title)
        .child(detail)
        .child(actions);
    if sealed {
        rowout = rowout.child(muted(t!(s, "conn.token.sealed"), s.dark).w_full());
    }
    if let Some(signed_in) = signed_in(entry) {
        rowout = rowout.child(muted(sign_in_state(s, signed_in), s.dark).key(format!("conn-signed-in-{id}")).w_full());
    }
    if cloud {
        rowout = rowout.child(muted(t!(s, "conn.cloud_readonly"), s.dark).w_full());
    }
    if let Some(test) = s.model.connection_center.tests.get(&id) {
        let (ok, said) = match test {
            Ok(passed) => match &passed.detail {
                Some(detail) => (true, tf!(s, "conn.test.ok_detail", detail = s.say(detail))),
                None => (true, t!(s, "conn.test.ok").to_owned()),
            },
            Err(why) => (false, tf!(s, "conn.test.failed_detail", reason = s.say(why))),
        };
        rowout = rowout.child(banner(&format!("conn-test-result-{id}"), ok, said, s.dark));
    }
    rowout
}

/// Whether an oauth-mode entry holds a sign-in (`None`: not an oauth-mode entry).
fn signed_in(entry: &Value) -> Option<bool> {
    (field(entry, STORE_AUTH_MODE) == "oauth")
        .then(|| entry.get(STORE_SIGNED_IN).and_then(Value::as_bool) == Some(true))
}

fn sign_in_state(s: &App, signed_in: bool) -> &'static str {
    if signed_in { t!(s, "conn.oauth.signed_in_state") } else { t!(s, "conn.oauth.signed_out_state") }
}

fn editor_error(s: &App, editor: &hermes_model::ConnectionEditor, field: &str) -> Option<String> {
    editor.errors.get(field).map(|m| m.render(&s.i18n))
}

fn text_field(
    s: &App,
    editor: &hermes_model::ConnectionEditor,
    name: &'static str,
    label: &'static str,
    help: Option<&'static str>,
) -> El {
    let edit = s.connection_form.fields.get(name).cloned().unwrap_or_default();
    let key = format!("conn-edit-{name}");
    let lens = name.to_owned();
    let changed = name.to_owned();
    let control = input_control(&edit, &key, label, s.dark)
        .on_edit(move |s: &mut App| s.connection_form.fields.entry(lens.clone()).or_default())
        .on_input_change(move |s: &mut App, _| {
            let value = s.connection_form.fields.get(&changed).map(|e| e.text.clone()).unwrap_or_default();
            s.dispatch(Event::ConnectionField { field: changed.clone(), value });
        });
    field_shell(&key, label, help, editor_error(s, editor, name), control, s.dark)
}

/// A secure field (its value in `connection_form.secrets[name]`, the element keyed `key`) and its
/// reveal toggle. `touched` hears whether it is empty after each change.
fn secret_row(s: &App, name: &str, key: &str, label: &str, touched: impl Fn(&mut App, bool) + 'static) -> El {
    let edit = s.connection_form.secrets.get(name).cloned().unwrap_or_default();
    let revealed = s.connection_form.revealed.contains(name);
    let (lens, read) = (name.to_owned(), name.to_owned());
    let control = secret_control(&edit, key, label, revealed, s.dark)
        .on_edit(move |s: &mut App| s.connection_form.secrets.entry(lens.clone()).or_default())
        .on_input_change(move |s: &mut App, _| {
            let empty = s.connection_form.secrets.get(&read).is_none_or(|e| e.text.trim().is_empty());
            touched(s, empty);
        });
    let toggle = name.to_owned();
    row().w_full().gap(6.0).items_end().child(control.grow(1.0)).child(reveal_button(
        key,
        if revealed { t!(s, "form.hide_secret") } else { t!(s, "form.show_secret") },
        revealed,
        s.dark,
        move |s| {
            if !s.connection_form.revealed.remove(&toggle) {
                s.connection_form.revealed.insert(toggle.clone());
            }
        },
    ))
}

fn token_field(s: &App, editor: &hermes_model::ConnectionEditor) -> El {
    let help = match editor.token_stored {
        hermes_model::SecretState::Sealed => t!(s, "conn.token.sealed"),
        hermes_model::SecretState::Kept => t!(s, "conn.token.kept"),
        _ => t!(s, "conn.help.token"),
    };
    let control = secret_row(s, "token", "conn-edit-token", t!(s, "conn.field.token"), |s, empty| {
        s.dispatch(Event::ConnectionSecretTouched { field: "token".into(), header: None, empty });
    });
    field_shell(
        "conn-edit-token",
        t!(s, "conn.field.token"),
        Some(help),
        editor_error(s, editor, "token"),
        control,
        s.dark,
    )
}

fn editor_page(s: &App) -> El {
    let Some(editor) = s.model.connection_center.editor.clone() else { return col().key("conn-editor-empty") };
    let t = tok::theme(s.dark);
    let title = match editor.id.as_deref() {
        Some(_) if !editor.label.is_empty() => tf!(s, "conn.edit_connection", label = editor.label.clone()),
        Some(_) => t!(s, "conn.edit").to_owned(),
        None if editor.kind == EditorKind::Ssh => t!(s, "conn.new_ssh").to_owned(),
        None => t!(s, "conn.new_remote").to_owned(),
    };
    let mut out = page_column("conn-editor", &title).child(text(title).font(type_::TITLE).color(t.text));
    if let Some((ok, message)) = &s.model.connection_center.banner {
        out = out.child(banner("conn-banner", *ok, s.say(message), s.dark));
    }
    if let Some(error) = editor_error(s, &editor, "form") {
        out = out.child(banner("conn-form-error", false, error, s.dark));
    }
    out = out.child(text_field(s, &editor, "label", t!(s, "conn.field.label"), Some(t!(s, "conn.help.label"))));
    match editor.kind {
        EditorKind::Ssh => {
            out = out
                .child(text_field(s, &editor, "host", t!(s, "conn.field.host"), Some(t!(s, "conn.help.host"))))
                .child(text_field(s, &editor, "user", t!(s, "conn.field.user"), Some(t!(s, "conn.help.user"))))
                .child(text_field(s, &editor, "port", t!(s, "conn.field.port"), Some(t!(s, "conn.help.port"))))
                .child(text_field(
                    s,
                    &editor,
                    STORE_KEY_PATH,
                    t!(s, "conn.field.key_path"),
                    Some(t!(s, "conn.help.key_path")),
                )) // i18n-ok: shared store field and catalog key names
                .child(text_field(
                    s,
                    &editor,
                    STORE_REMOTE_HERMES_PATH,
                    t!(s, "conn.field.remote_hermes_path"), // i18n-ok: catalog key mirroring the shared store field
                    Some(t!(s, "conn.help.remote_hermes_path")), // i18n-ok: catalog key mirroring the shared store field
                ))
                .child(text_field(
                    s,
                    &editor,
                    STORE_REMOTE_PROFILE,
                    t!(s, "conn.field.remote_profile"), // i18n-ok: catalog key mirroring the shared store field
                    Some(t!(s, "conn.help.remote_profile")), // i18n-ok: catalog key mirroring the shared store field
                ));
        }
        EditorKind::Remote => {
            out = out.child(text_field(s, &editor, "url", t!(s, "conn.field.url"), Some(t!(s, "conn.help.url"))));
            let options = vec![
                ("token".to_owned(), t!(s, "conn.auth.token").to_owned()),
                ("oauth".to_owned(), t!(s, "conn.auth.oauth").to_owned()),
            ];
            out = out.child(field_shell(
                "conn-edit-auth-mode",
                t!(s, "conn.field.auth_mode"),
                None,
                None,
                dropdown(
                    s,
                    "conn-auth-mode",
                    t!(s, "conn.field.auth_mode"),
                    &editor.auth_mode,
                    &options,
                    s.dark,
                    |s, mode| {
                        s.dispatch(Event::ConnectionField { field: STORE_AUTH_MODE.into(), value: mode });
                    },
                ),
                s.dark,
            ));
            out = if editor.auth_mode == "token" {
                out.child(token_field(s, &editor))
            } else {
                out.child(oauth_editor(s, &editor))
            };
            out = out.child(headers_editor(s, &editor));
        }
    }
    let saving = s.model.connection_center.saving();
    out.child(
        actions_row("conn-editor-actions")
            .child(working_primary("conn-save", t!(s, "form.save"), t!(s, "form.saving"), saving, true, s.dark, |s| {
                s.save_connection_editor()
            }))
            .child(button("conn-cancel", t!(s, "form.cancel"), s.dark, |s| s.dispatch(Event::CloseConnectionEditor))),
    )
}

/// The additional headers, for every remote entry whatever its sign-in. On a narrow window a row
/// stacks its name over its value.
fn headers_editor(s: &App, editor: &hermes_model::ConnectionEditor) -> El {
    let mut out = col()
        .key("conn-headers")
        .role("group")
        .label(t!(s, "conn.headers"))
        .w_full()
        .gap(8.0)
        .child(text(t!(s, "conn.headers")).font(type_::LABEL).color(tok::theme(s.dark).text))
        .child(muted(t!(s, "conn.help.headers"), s.dark));
    for (i, _header) in editor.headers.iter().enumerate() {
        let name_key = format!("header-name-{i}");
        let secret_key = format!("header-secret-{i}");
        let name_edit = s.connection_form.fields.get(&name_key).cloned().unwrap_or_default();
        let lens = name_key.clone();
        let name_control = input_control(&name_edit, &name_key, t!(s, "conn.header.name"), s.dark)
            .on_edit(move |s: &mut App| s.connection_form.fields.entry(lens.clone()).or_default())
            .on_input_change(move |s: &mut App, _| {
                let value = s.connection_form.fields.get(&name_key).map(|e| e.text.clone()).unwrap_or_default();
                s.dispatch(Event::ConnectionHeaderName { index: i, name: value });
            });
        let value = secret_row(s, &secret_key, &secret_key, t!(s, "conn.header.value"), move |s, empty| {
            s.dispatch(Event::ConnectionSecretTouched { field: "header".into(), header: Some(i), empty });
        });
        let remove = link(format!("conn-header-remove-{i}"), t!(s, "conn.header.remove"), s.dark, move |s| {
            s.dispatch(Event::ConnectionHeaderRemove { index: i });
        });
        // The name is what is wrong (or what a value needs): it carries the row's error.
        let row_key = format!("conn-header-{i}");
        let error = editor_error(s, editor, &format!("header-{i}"));
        let name_control = name_control.invalid(error.is_some()).described_by(format!("{row_key}-error"));
        let fields = if s.compact() {
            col().w_full().gap(6.0).child(name_control).child(value).child(row().child(remove))
        } else {
            row().w_full().gap(6.0).items_end().child(name_control.w(170.0)).child(value.grow(1.0)).child(remove)
        };
        let mut rowed = col().key(row_key.clone()).role("group").label(t!(s, "conn.header.name")).w_full().gap(5.0);
        rowed = rowed.child(fields);
        if let Some(error) = error {
            rowed = rowed.child(alert(&format!("{row_key}-error"), error, s.dark));
        }
        out = out.child(rowed);
    }
    out.child(actions_row("conn-header-actions").child(link(
        "conn-header-add",
        t!(s, "conn.header.add"),
        s.dark,
        |s| s.dispatch(Event::ConnectionHeaderAdd),
    )))
}

/// An OAuth entry's sign-in: whether it holds one, and signing in or out (a sign-in in progress
/// can be cancelled).
fn oauth_editor(s: &App, editor: &hermes_model::ConnectionEditor) -> El {
    use hermes_model::OAuthWork;
    let mut out = col().key("conn-oauth").role("group").label(t!(s, "conn.auth.oauth")).w_full().gap(8.0);
    let Some(id) = &editor.id else {
        return out.child(muted(t!(s, "conn.oauth.unsaved"), s.dark).w_full());
    };
    let entry = registry(s).and_then(|r| hermes_model::connections::registry_entry(r, id));
    // An entry saved in token mode holds no sign-in yet.
    let state = sign_in_state(s, entry.as_ref().and_then(signed_in).unwrap_or(false));
    out = out.child(muted(state, s.dark).key("conn-oauth-state").w_full());
    let work = s.model.connection_center.oauth.get(id).copied();
    let (id_in, id_out, id_cancel) = (id.clone(), id.clone(), id.clone());
    let mut actions = actions_row("conn-oauth-actions")
        .child(working_primary(
            "conn-oauth-sign-in",
            t!(s, "conn.oauth_sign_in"),
            t!(s, "conn.oauth_signing_in"),
            matches!(work, Some(OAuthWork::SignIn | OAuthWork::Cancelling)),
            work.is_none(),
            s.dark,
            move |s| s.dispatch(Event::OAuthSignIn { id: id_in.clone() }),
        ))
        .child(working_button(
            "conn-oauth-sign-out",
            t!(s, "conn.oauth_sign_out"),
            t!(s, "conn.oauth_signing_out"),
            work == Some(OAuthWork::SignOut),
            work.is_none(),
            s.dark,
            move |s| s.dispatch(Event::OAuthSignOut { id: id_out.clone() }),
        ));
    if matches!(work, Some(OAuthWork::SignIn | OAuthWork::Cancelling)) {
        actions = actions.child(working_button(
            "conn-oauth-cancel",
            t!(s, "conn.oauth_cancel"),
            t!(s, "conn.oauth_cancelling"),
            work == Some(OAuthWork::Cancelling),
            true,
            s.dark,
            move |s| s.dispatch(Event::OAuthCancel { id: id_cancel.clone() }),
        ));
    }
    out.child(actions)
}

/// The delete confirmation over the whole window.
pub fn confirm_remove_overlay(s: &App) -> Option<El> {
    let id = s.model.connection_center.confirm_remove.clone()?;
    let label = entries(s)
        .iter()
        .find(|e| field(e, "id") == id)
        .map(|entry| entry_label(s, entry))
        .unwrap_or_else(|| id.clone());
    let title = tf!(s, "form.confirm_delete_title", label = label);
    let id_confirm = id.clone();
    Some(modal_overlay(confirm_dialog(
        "conn-delete-confirm",
        &title,
        t!(s, "form.confirm_delete_body"),
        t!(s, "form.confirm_delete_safe"),
        t!(s, "form.confirm_delete_yes"),
        s.dark,
        |s| s.dispatch(Event::CancelRemoveConnection),
        move |s| s.dispatch(Event::RemoveConnection { id: id_confirm.clone() }),
    )))
}
