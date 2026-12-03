//! The app's own palette on top of Rune's theme. Rune has one control grey (`control_off`); used for
//! buttons, inputs, selections and read-only blocks alike it makes them indistinguishable, so each
//! of those roles gets its own colour here.

use rune::tok;
use rune::{Color, oklch, oklcha};

/// Colours by role, for one appearance.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// The one action a view is for (Send, Save, Create).
    pub accent: Color,
    pub on_accent: Color,
    /// An action that deletes or cannot be taken back, and error text.
    pub danger: Color,
    pub danger_text: Color,
    /// A secondary push button: a raised surface with a hairline.
    pub button: Color,
    pub button_border: Color,
    /// A text field or a select's trigger: a sunken surface with a hairline, so it reads as a
    /// place to type and not as a button.
    pub field: Color,
    pub field_border: Color,
    /// The chosen item of a list, a tab bar or a segmented control.
    pub selected: Color,
    /// A read-only block (a command, a chip, the user's message, an avatar).
    pub well: Color,
    /// The track a segmented control's options sit in.
    pub track: Color,
}

pub fn look(dark: bool) -> Look {
    let t = tok::theme(dark);
    if dark {
        Look {
            accent: tok::accent(0, dark),
            on_accent: Color::WHITE,
            danger: oklch(0.6, 0.19, 25.0),
            danger_text: oklch(0.74, 0.15, 25.0),
            button: oklcha(1.0, 0.0, 0.0, 0.085),
            button_border: oklcha(1.0, 0.0, 0.0, 0.09),
            field: oklcha(0.0, 0.0, 0.0, 0.18),
            field_border: oklcha(1.0, 0.0, 0.0, 0.13),
            selected: oklcha(1.0, 0.0, 0.0, 0.085),
            well: oklcha(1.0, 0.0, 0.0, 0.06),
            track: t.control_track,
        }
    } else {
        Look {
            accent: tok::accent(0, dark),
            on_accent: Color::WHITE,
            danger: oklch(0.56, 0.2, 27.0),
            danger_text: oklch(0.5, 0.19, 27.0),
            button: t.card,
            button_border: oklcha(0.2, 0.01, 265.0, 0.17),
            field: t.card,
            field_border: oklcha(0.2, 0.01, 265.0, 0.2),
            selected: oklcha(0.2, 0.01, 265.0, 0.1),
            well: oklcha(0.2, 0.01, 265.0, 0.075),
            track: oklcha(0.2, 0.01, 265.0, 0.075),
        }
    }
}
