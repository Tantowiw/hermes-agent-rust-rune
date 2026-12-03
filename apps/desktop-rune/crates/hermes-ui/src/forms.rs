//! The form kit every native settings page builds on: labelled fields with help and per-field
//! errors, secure fields with a reveal toggle, segmented choices, a select-only dropdown, working
//! buttons, result banners and confirmation dialogs. All user-facing words arrive already
//! translated; the kit only lays them out and wires accessibility.

use crate::App;
use crate::composer::action;
use crate::look::look;
use crate::widgets::muted;
use rune::tok::{self, type_};
use rune::{El, ScrollSpec, TextEdit, col, row, text, text_input};

/// One labelled control: its help is its description, and an error is announced and points the
/// control at it.
pub fn field_shell(key: &str, label: &str, help: Option<&str>, error: Option<String>, control: El, dark: bool) -> El {
    let t = tok::theme(dark);
    let mut out = col()
        .key(format!("field-{key}"))
        .role("group")
        .label(label)
        .w_full()
        .gap(5.0)
        .child(text(label).font(type_::LABEL).color(t.text));
    let mut control = control;
    if let Some(help) = help {
        out = out.child(muted(help, dark).key(format!("{key}-help")).w_full());
        control = control.description(help);
    }
    let error_key = format!("{key}-error");
    out = out.child(control.invalid(error.is_some()).described_by(error_key.clone()));
    match error {
        Some(error) => out.child(alert(&error_key, error, dark)),
        None => out,
    }
}

/// A field's error, announced as it appears; the field points at it by `key`.
pub fn alert(key: &str, error: String, dark: bool) -> El {
    text(error).key(key).role("alert").wrap().font(type_::LABEL).color(tok::accent(2, dark))
}

/// A single-line text input in the kit's visual style.
pub fn input_control(edit: &TextEdit, key: &str, label: &str, dark: bool) -> El {
    let t = tok::theme(dark);
    text_input(edit, type_::BODY)
        .key(key)
        .label(label)
        .single_line()
        .w_full()
        .min_h(36.0)
        .padding(8.0)
        .radius(8.0)
        .fill(look(dark).field)
        .border(1.0, look(dark).field_border)
        .color(t.text)
        .reveal_caret_on_focus(true)
}

/// The reveal toggle of a secure field (keyed `<key>-reveal`): it says whether it is on.
pub fn reveal_button(key: &str, label: &str, revealed: bool, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    crate::widgets::button(format!("{key}-reveal"), label, dark, press).checked(revealed)
}

/// A secure input row. The value itself is only ever inside `edit`; `secure` keeps it out of
/// accessibility text, copying, undo and debug output, and `revealed` is the user's explicit choice.
pub fn secret_control(edit: &TextEdit, key: &str, label: &str, revealed: bool, dark: bool) -> El {
    input_control(edit, key, label, dark).secure().revealed(revealed)
}

/// A segmented control of two or more mutually exclusive choices.
pub fn segmented(
    key: &str,
    label: &str,
    current: &str,
    options: &[(String, String)],
    dark: bool,
    choose: impl Fn(&mut App, String) + 'static + Clone,
) -> El {
    let t = tok::theme(dark);
    let l = look(dark);
    let mut out =
        row().key(key).role("radiogroup").label(label).gap(2.0).padding(2.0).radius(9.0).fill(l.track).flex_wrap();
    for (value, text_label) in options {
        let selected = value == current;
        let value_press = value.clone();
        let choose = choose.clone();
        let mut option = row()
            .key(format!("{key}-{value}"))
            .role("radio")
            .label(text_label)
            .checked(selected)
            .focusable(true)
            .press_on_return()
            .px(11.0)
            .h(26.0)
            .radius(7.0)
            .center()
            .on_press(move |s: &mut App| choose(s, value_press.clone()))
            .child(text(text_label).font(type_::LABEL).color(if selected { t.text } else { t.text_secondary }));
        option = if selected {
            option.fill(if dark { l.button } else { t.card }).shadow(1.0, 2.0, t.shadow_soft)
        } else {
            option.hover_fill(t.hover)
        };
        out = out.child(option);
    }
    out
}

/// A select-only dropdown. The list opens inline under the trigger with the focus on the current
/// choice; Up and Down move through the choices, Return or a click picks one, and Escape (or the
/// focus leaving it) closes it, handing the focus back to the trigger. On the closed trigger Up
/// and Down step through the choices as native selects do. `App::dropdown_open` names the open
/// one; it closes with its form.
pub fn dropdown(
    s: &App,
    key: &str,
    label: &str,
    current: &str,
    options: &[(String, String)],
    dark: bool,
    choose: impl Fn(&mut App, String) + 'static + Clone,
) -> El {
    let t = tok::theme(dark);
    let open = s.dropdown_open.as_deref() == Some(key);
    let shown =
        options.iter().find(|(v, _)| v == current).map(|(_, l)| l.clone()).unwrap_or_else(|| current.to_owned());
    let list_key = format!("{key}-list");
    let trigger_key = format!("{key}-trigger");
    let option_key = |value: &str| format!("{key}-option-{value}");
    let selected_key = option_key(current);
    let (key_press, key_step, key_within) = (key.to_owned(), key.to_owned(), key.to_owned());
    let step_choose = choose.clone();
    let step_options: Vec<String> = options.iter().map(|(v, _)| v.clone()).collect();
    let current_value = current.to_owned();
    let trigger = row()
        .key(trigger_key.clone())
        .role("combobox")
        .label(label)
        .a11y_value(shown.clone())
        .has_popup(rune::HasPopup::Listbox)
        .controls(list_key.clone())
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(34.0)
        .px(10.0)
        .radius(8.0)
        .items_center()
        .fill(look(dark).field)
        .border(1.0, look(dark).field_border)
        .hover_fill(t.hover)
        .on_press_tx(move |s: &mut App, tx: &mut rune::Tx| {
            if s.dropdown_open.as_deref() == Some(key_press.as_str()) {
                s.dropdown_open = None;
            } else {
                s.dropdown_open = Some(key_press.clone());
                tx.focus(selected_key.clone(), tx.by_keys());
            }
        })
        .on_key(move |s: &mut App, ev: &rune::KeyEvent, _| {
            if s.dropdown_open.as_deref() == Some(key_step.as_str())
                || !matches!(ev.key, rune::Key::Up | rune::Key::Down)
                || ev.mods != rune::Mods::default()
            {
                return false;
            }
            let Some(pos) = step_options.iter().position(|v| v == &current_value) else { return true };
            let next =
                if ev.key == rune::Key::Down { (pos + 1).min(step_options.len() - 1) } else { pos.saturating_sub(1) };
            step_choose(s, step_options[next].clone());
            true
        })
        .child(text(shown).font(type_::LABEL).color(t.text).grow(1.0))
        .child(crate::widgets::dot(t.text_secondary).opacity(0.7));
    // The same element holds the trigger, open or closed, so the focus stays where it is as the
    // list comes and goes.
    let out = col().key(key).w_full().gap(3.0).child(trigger).on_focus_within_change(
        move |s: &mut App, within, _: &mut rune::Tx| {
            if !within && s.dropdown_open.as_deref() == Some(key_within.as_str()) {
                s.dropdown_open = None;
            }
        },
    );
    if !open {
        return out;
    }
    let mut list = col()
        .key(list_key)
        .role("listbox")
        .label(label)
        .focus_group()
        .w_full()
        .padding(3.0)
        .gap(2.0)
        .fill(t.card)
        .radius(8.0);
    for (value, text_label) in options {
        let selected = value == current;
        let value_press = value.clone();
        let choose = choose.clone();
        let (back, back_key) = (trigger_key.clone(), trigger_key.clone());
        list = list.child(
            row()
                .key(option_key(value))
                .role("option")
                .label(text_label)
                .checked(selected)
                .focus_selected(selected)
                .focusable(true)
                .w_full()
                .px(9.0)
                .h(28.0)
                .radius(6.0)
                .items_center()
                .fill(if selected { look(dark).selected } else { t.card })
                .focus_fill(t.hover)
                .hover_fill(t.hover)
                .on_press_tx(move |s: &mut App, tx: &mut rune::Tx| {
                    s.dropdown_open = None;
                    choose(s, value_press.clone());
                    tx.focus(back.clone(), true);
                })
                .on_key(move |s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                    if ev.key != rune::Key::Escape {
                        return false;
                    }
                    s.dropdown_open = None;
                    tx.focus(back_key.clone(), true);
                    true
                })
                .child(text(text_label).font(type_::LABEL).color(t.text)),
        );
    }
    out.child(list)
}

/// A button that reports work in progress and cannot be pressed twice.
pub fn working_button(
    key: &str,
    label: &str,
    working_label: &str,
    working: bool,
    enabled: bool,
    dark: bool,
    press: impl Fn(&mut App) + 'static,
) -> El {
    action(key, if working { working_label } else { label }, dark, enabled && !working, press)
}

/// [`working_button`] for the view's main action (Save, Create, Sign in).
pub fn working_primary(
    key: &str,
    label: &str,
    working_label: &str,
    working: bool,
    enabled: bool,
    dark: bool,
    press: impl Fn(&mut App) + 'static,
) -> El {
    let label = if working { working_label } else { label };
    crate::widgets::styled(key.to_owned(), label, crate::widgets::Kind::Primary, dark, enabled && !working, press)
}

/// A success/error banner.
pub fn banner(key: &str, ok: bool, content: String, dark: bool) -> El {
    let tone = if ok { tok::accent(4, dark) } else { tok::accent(2, dark) };
    row()
        .key(key)
        .role(if ok { "status" } else { "alert" })
        .label(&content)
        .w_full()
        .gap(8.0)
        .padding(10.0)
        .radius(8.0)
        .fill(tok::theme(dark).card)
        .items_center()
        .child(crate::widgets::dot(tone))
        .child(text(content).wrap().color(tok::theme(dark).text).grow(1.0))
}

/// A confirmation dialog. Focus starts on the safe choice; the destructive action is explicit,
/// and ignores presses until the dialog has been up for [`crate::prompts::SETTLE_S`]
/// ([`App::dialog_settled`]): it opens under the pointer that opened it, and the second click of a
/// double click must not confirm what nobody has read.
#[allow(clippy::too_many_arguments)]
pub fn confirm_dialog(
    key: &str,
    title: &str,
    body: &str,
    safe: &str,
    destructive: &str,
    dark: bool,
    cancel: impl Fn(&mut App) + 'static + Clone,
    confirm: impl Fn(&mut App) + 'static + Clone,
) -> El {
    let t = tok::theme(dark);
    let cancel2 = cancel.clone();
    col()
        .key(key)
        .role("alertdialog")
        .label(title)
        .modal(true, move |s: &mut App| cancel2(s))
        .w_full()
        .max_w(430.0)
        .padding(18.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.card)
        .child(text(title).font(type_::TITLE).color(t.text).wrap().w_full())
        .child(text(body).wrap().w_full().color(t.text_secondary))
        .child(
            row()
                .gap(8.0)
                .flex_wrap()
                .justify_end()
                .child(
                    crate::widgets::button(format!("{key}-cancel"), safe, dark, move |s: &mut App| cancel(s))
                        .autofocus(),
                )
                .child(crate::widgets::styled(
                    format!("{key}-confirm"),
                    destructive,
                    crate::widgets::Kind::Danger,
                    dark,
                    true,
                    move |s: &mut App| {
                        if s.dialog_settled() {
                            confirm(s);
                        }
                    },
                )),
        )
}

/// Center `dialog` over the page. Rune modals are children of the window, not of their trigger.
pub fn modal_overlay(dialog: El) -> El {
    col()
        .key("modal-overlay")
        .w_full()
        .h_full()
        .absolute(0.0, 0.0)
        .center()
        .fill(rune::Color::BLACK.alpha(0.28))
        .child(dialog)
}

/// A scrollable page column with a comfortable measure.
pub fn page_column(key: &str, label: &str) -> El {
    col()
        .key(key)
        .role("group")
        .label(label)
        .w_full()
        .shrink()
        .h_full()
        .padding(22.0)
        .gap(14.0)
        .scroll(ScrollSpec { stick_bottom: false })
}

/// A row of controls aligned to the start.
pub fn actions_row(key: &str) -> El {
    row().key(key).gap(8.0).flex_wrap().items_center()
}
