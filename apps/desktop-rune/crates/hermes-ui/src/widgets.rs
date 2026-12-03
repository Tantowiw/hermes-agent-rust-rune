//! Small shared pieces of the views: buttons, dots, muted captions.

use crate::App;
use crate::look::look;
use rune::tok::{self, type_};
use rune::{Color, El, el, text};

/// A status dot.
pub fn dot(color: Color) -> El {
    el().w(8.0).h(8.0).radius(4.0).fill(color)
}

/// What a push button is for, which decides how loud it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The one action the view is for.
    Primary,
    Secondary,
    /// It deletes, or cannot be taken back.
    Danger,
}

/// A push button of `kind`. A disabled one keeps its look, faded: it never swaps colours, which
/// made a disabled button look raised on the grey pane and like a link on a card.
pub fn styled(
    key: impl Into<String>,
    label: &str,
    kind: Kind,
    dark: bool,
    enabled: bool,
    press: impl Fn(&mut App) + 'static,
) -> El {
    let t = tok::theme(dark);
    let l = look(dark);
    let (fill, ink) = match kind {
        Kind::Primary => (l.accent, l.on_accent),
        Kind::Danger => (l.danger, l.on_accent),
        Kind::Secondary => (l.button, t.text),
    };
    let mut b = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(enabled)
        .press_on_return()
        .px(14.0)
        .h(30.0)
        .radius(8.0)
        .center()
        .fill(fill)
        .child(text(label).font(type_::LABEL).color(ink));
    if kind == Kind::Secondary {
        b = b.border(1.0, l.button_border);
    }
    if enabled {
        let hover = if kind == Kind::Secondary { t.hover } else { fill.alpha(0.88) };
        b.hover_fill(hover).on_press(press)
    } else {
        b.disabled(true).opacity(0.45)
    }
}

/// A secondary push button. `key` is also what tests find it by.
pub fn button(key: impl Into<String>, label: &str, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    styled(key, label, Kind::Secondary, dark, true, press)
}

/// The view's main action.
pub fn primary(key: impl Into<String>, label: &str, dark: bool, press: impl Fn(&mut App) + 'static) -> El {
    styled(key, label, Kind::Primary, dark, true, press)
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
