//! Small shared pieces of the views: buttons, dots, muted captions.

use crate::App;
use rune::tok::{self, type_};
use rune::{Color, El, el, text};

/// A status dot.
pub fn dot(color: Color) -> El {
    el().w(8.0).h(8.0).radius(4.0).fill(color)
}

/// A push button. `key` is also what tests find it by.
pub fn button(key: impl Into<String>, label: &str, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    let t = tok::theme(dark);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .px(14.0)
        .h(30.0)
        .radius(8.0)
        .center()
        .fill(t.control_off)
        .hover_fill(t.hover)
        .on_press(press)
        .child(text(label).color(t.text))
}

/// A small text-only button (a row action).
pub fn link(key: impl Into<String>, label: &str, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    let t = tok::theme(dark);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .px(8.0)
        .h(24.0)
        .radius(6.0)
        .center()
        .hover_fill(t.hover)
        .on_press(press)
        .child(text(label).font(type_::LABEL).color(t.text_secondary))
}

/// Secondary text.
pub fn muted(content: impl Into<String>, dark: bool) -> El {
    text(content).font(type_::LABEL).color(tok::theme(dark).text_secondary).wrap()
}
