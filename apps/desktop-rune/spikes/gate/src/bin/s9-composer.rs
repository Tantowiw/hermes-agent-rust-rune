//! Spike S9 (go/no-go, plan D13): is Rune's text field good enough for the chat composer?
//!
//! Drives a composer built on `text_input` headlessly through its checklist: multi-line with
//! growing height, Enter submits and Shift+Enter breaks the line, undo/redo, an @mention pill that
//! deletes as one unit, a slash-completion popover anchored at the caret, a pasted image, a dropped
//! file, IME composition (Japanese), and typing at the end of a 10,000-character draft.
//!
//! ```text
//! cargo run --release -p spike-gate --bin s9-composer
//! ```

use rune::tok::{self, type_};
use rune::{
    ClipboardContent, ClipboardImage, Cx, El, Env, Ime, Key, KeyEvent, Mods, PillStyle, Runtime, TextEdit, col, el,
    text, text_input,
};
use spike_gate::{Stats, ms};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Composer {
    edit: TextEdit,
    attachments: Vec<String>,
    submitted: Vec<String>,
    slash_open: bool,
}

fn view(s: &Composer, cx: &mut Cx<Composer>) -> El {
    let t = tok::theme(true);
    let field = text_input(&s.edit, type_::BODY)
        .key("composer")
        .label("Message")
        .w_full()
        .min_h(44.0)
        .max_h(200.0)
        .padding(12.0)
        .radius(12.0)
        .fill(t.card)
        .color(t.text)
        .pill_style(|_id| PillStyle::new())
        .on_edit(|s: &mut Composer| &mut s.edit)
        .on_input_change(|s: &mut Composer, _| s.slash_open = s.edit.text.starts_with('/'))
        .on_submit(|s: &mut Composer, _| {
            s.submitted.push(s.edit.text.clone());
            s.edit.clear();
            s.slash_open = false;
        })
        .on_input_paste(|s: &mut Composer, content: &ClipboardContent, _| match content.image() {
            Some(_) => {
                s.attachments.push("pasted image".to_owned());
                true
            }
            None => false,
        })
        .on_drop_files(|s: &mut Composer, paths: &[PathBuf], _| {
            s.attachments.extend(paths.iter().map(|p| p.display().to_string()));
        });

    let mut root = col()
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(8.0)
        .fill(t.bg)
        .child(col().key("transcript").w_full().grow(1.0))
        .child(field);
    if s.slash_open
        && let Some(c) = cx.caret("composer")
    {
        root = root.child(
            el().key("slash-popover")
                .absolute(c[0], (c[1] - 120.0).max(0.0))
                .size(240.0, 110.0)
                .radius(8.0)
                .fill(t.card)
                .child(text("/compact  /model  /new").color(t.text)),
        );
    }
    root
}

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn typed(rt: &mut Runtime<Composer>, s: &str) {
    for ch in s.chars() {
        rt.key(key(Key::Text(ch.to_string())));
    }
    rt.frame(1.0 / 60.0);
}

fn height(rt: &Runtime<Composer>) -> f32 {
    rt.presented("composer").map_or(0.0, |(r, _)| r[3])
}

struct Check {
    passed: usize,
    failed: usize,
}

impl Check {
    fn record(&mut self, name: &str, ok: bool, detail: String) {
        println!("  {} {name:<34} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok {
            self.passed += 1;
        } else {
            self.failed += 1;
        }
    }
}

fn fresh() -> Runtime<Composer> {
    let mut state = Composer::default();
    state.edit.focused = true;
    let mut rt = Runtime::new(state, view, (900.0, 700.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn main() {
    let mut c = Check { passed: 0, failed: 0 };
    println!("S9 composer checklist");

    // 1. Multi-line growth, Shift+Enter, Enter submits.
    let mut rt = fresh();
    typed(&mut rt, "halo");
    let one_line = height(&rt);
    for _ in 0..4 {
        rt.key(KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Mods::default() } });
        typed(&mut rt, "baris");
    }
    let five_lines = height(&rt);
    for _ in 0..30 {
        rt.key(KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Mods::default() } });
        typed(&mut rt, "x");
    }
    let many_lines = height(&rt);
    c.record(
        "grows with lines, capped",
        five_lines > one_line && many_lines <= 200.5 && many_lines >= five_lines,
        format!("1 line {one_line:.0} pt, 5 lines {five_lines:.0} pt, 35 lines {many_lines:.0} pt (max 200)"),
    );
    let newlines = rt.state.edit.text.matches('\n').count();
    c.record("Shift+Enter inserts a newline", newlines == 34, format!("{newlines} newlines"));
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    c.record(
        "Enter submits and clears",
        rt.state.submitted.len() == 1 && rt.state.edit.text.is_empty(),
        format!("submitted {}, draft {:?}", rt.state.submitted.len(), rt.state.edit.text.len()),
    );

    // 2. Undo / redo.
    let mut rt = fresh();
    typed(&mut rt, "abc");
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let after_undo = rt.state.edit.text.clone();
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods { cmd: true, shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let after_redo = rt.state.edit.text.clone();
    c.record(
        "undo / redo",
        after_undo.is_empty() && after_redo == "abc",
        format!("undo {after_undo:?}, redo {after_redo:?}"),
    );

    // 3. @mention pill deletes as one unit.
    let mut rt = fresh();
    typed(&mut rt, "tanya ");
    rt.update(|s, _| s.edit.insert_pill("bot:alice", "@alice"));
    rt.frame(1.0 / 60.0);
    let pills_before = rt.state.edit.pills().count();
    rt.key(key(Key::Backspace));
    rt.frame(1.0 / 60.0);
    let pills_after = rt.state.edit.pills().count();
    let text_after = rt.state.edit.text.clone();
    c.record(
        "pill inserted and deleted whole",
        pills_before == 1 && pills_after == 0 && !text_after.contains("@ali"),
        format!("pills {pills_before} -> {pills_after}, text {text_after:?}"),
    );

    // 4. Slash popover at the caret.
    let mut rt = fresh();
    typed(&mut rt, "/");
    rt.frame(1.0 / 60.0);
    let popover = rt.presented("slash-popover").map(|(r, _)| r);
    let field = rt.presented("composer").map(|(r, _)| r);
    let above = matches!((popover, field), (Some(p), Some(f)) if p[1] + p[3] <= f[1] + f[3]);
    c.record(
        "slash popover anchored at caret",
        rt.state.slash_open && popover.is_some() && above,
        format!("open {}, popover {:?}", rt.state.slash_open, popover.map(|p| [p[0].round(), p[1].round()])),
    );

    // 5. Pasted image and dropped file.
    let mut rt = fresh();
    let image = ClipboardImage::from_rgba(2, 2, &[255u8; 16]);
    c.record("PNG built for the paste", image.is_some(), String::new());
    if let Some(image) = image {
        rt.paste_content(ClipboardContent::new("").with_image(image));
        rt.frame(1.0 / 60.0);
    }
    let at = rt.find("composer");
    rt.drop_files(vec![PathBuf::from("/tmp/screenshot.png")], at);
    rt.frame(1.0 / 60.0);
    c.record(
        "pasted image + dropped file",
        rt.state.attachments.len() == 2,
        format!("attachments {:?}", rt.state.attachments),
    );

    // 6. IME composition (Japanese): preedit is drawn, not inserted; commit inserts.
    let mut rt = fresh();
    typed(&mut rt, "kata ");
    rt.ime(Ime::Preedit("にほん".into(), Some((0, "にほん".len())), Vec::new()));
    rt.frame(1.0 / 60.0);
    let during = rt.state.edit.text.clone();
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(1.0 / 60.0);
    let after = rt.state.edit.text.clone();
    c.record(
        "IME preedit then commit",
        during == "kata " && after == "kata 日本",
        format!("during {during:?}, after {after:?}"),
    );

    // 7. Typing at the end of a 10,000-character draft.
    let mut rt = fresh();
    let line = "Lorem ipsum dolor sit amet, gateway replay seq 42.\n";
    let draft: String = line.repeat(10_000 / line.len() + 1).chars().take(10_000).collect();
    let t = Instant::now();
    rt.update(|s, _| s.edit.replace_text(&draft));
    rt.frame(1.0 / 60.0);
    let load = t.elapsed();
    let mut per_key = Vec::new();
    for ch in "tambahan teks di akhir draf yang panjang sekali untuk mengukur latensi ketik di composer!!"
        .chars()
        .cycle()
        .take(100)
    {
        let t = Instant::now();
        rt.key(key(Key::Text(ch.to_string())));
        rt.frame(1.0 / 60.0);
        per_key.push(t.elapsed());
    }
    let keys = Stats::new(per_key);
    let budget = Duration::from_millis(16);
    c.record(
        "10,000-char draft: keystroke p99 < 16 ms",
        keys.over(budget) == 0 && rt.state.edit.text.chars().count() == 10_100,
        format!(
            "load {}, keystroke p50 {} p99 {} max {}, chars {}",
            ms(load),
            ms(keys.pct(50.0)),
            ms(keys.pct(99.0)),
            ms(keys.max()),
            rt.state.edit.text.chars().count()
        ),
    );

    let pass = c.failed == 0;
    println!("  {} passed, {} failed", c.passed, c.failed);
    println!("  gate                               {}", if pass { "PASS" } else { "FAIL" });
    std::process::exit(if pass { 0 } else { 1 });
}
