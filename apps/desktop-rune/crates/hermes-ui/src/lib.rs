//! Rune views for the Hermes client.
//!
//! Views are pure functions of state (`view(&State, &mut Cx) -> El`). They never touch the network
//! or the OS; drivers in `platform/` feed state in and carry commands out.

use rune::tok::{self, type_};
use rune::{Cx, El, col, el, row, text};

/// Fase 0 placeholder state: just enough to prove the shell renders and switches theme.
#[derive(Default)]
pub struct ShellState {
    pub dark: bool,
}

/// Fase 0 placeholder shell: a sidebar and a main pane.
pub fn shell_view(s: &ShellState, _: &mut Cx<ShellState>) -> El {
    let t = tok::theme(s.dark);

    let sidebar = col()
        .key("sidebar")
        .role("navigation")
        .label("Sidebar")
        .w(260.0)
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .fill(t.card)
        .child(text("Hermes").font(type_::TITLE).color(t.text))
        .child(text("Sesi").color(t.text_secondary));

    let toggle = el()
        .key("theme-toggle")
        .role("button")
        .label("Ganti tema")
        .focusable(true)
        .px(16.0)
        .h(32.0)
        .radius(8.0)
        .center()
        .fill(tok::accent(0, s.dark))
        .on_press(|s: &mut ShellState| s.dark = !s.dark)
        .child(text("Ganti tema").color(t.knob));

    let main = col()
        .key("main")
        .role("main")
        .grow(1.0)
        .h_full()
        .center()
        .gap(12.0)
        .fill(t.bg)
        .child(text("Hermes Desktop (Rune)").font(type_::TITLE).color(t.text))
        .child(text("Fase 0: kerangka").color(t.text_secondary))
        .child(toggle);

    row().w_full().h_full().fill(t.bg).child(sidebar).child(main)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn pressing_the_toggle_switches_theme() {
        let env = Env { system_dark: false, scale: 2.0 };
        let mut rt = Runtime::new(ShellState::default(), shell_view, (960.0, 640.0), env);
        rt.frame(0.0);
        assert!(!rt.state.dark);

        let (x, y) = rt.find("theme-toggle").expect("toggle is on screen");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.dark);
    }

    #[test]
    fn the_sidebar_keeps_its_width_and_main_takes_the_rest() {
        let env = Env { system_dark: false, scale: 1.0 };
        let mut rt = Runtime::new(ShellState::default(), shell_view, (960.0, 640.0), env);
        rt.frame(0.0);
        let (sx, _) = rt.find("sidebar").expect("sidebar");
        let (mx, _) = rt.find("main").expect("main");
        // find() returns centres: sidebar centred at 130, main centred in the remaining 700.
        assert!((sx - 130.0).abs() < 1.0, "sidebar centre {sx}");
        assert!((mx - 610.0).abs() < 1.0, "main centre {mx}");
    }
}
