//! Spike S3 (go/no-go, plan D13): a 2,000-message transcript.
//!
//! Messages alternate between short user prompts and Markdown assistant answers of varied length,
//! rendered through `virtual_rows` in a bottom-sticking scroll (only an overscanned window is
//! built). Measures first paint, frame CPU while wheel-scrolling up from the bottom for
//! `--seconds`, a jump to the first message, and the process's resident memory.
//!
//! Gate: first paint < 1 s, no scroll frame over 16 ms CPU. Memory is recorded for the comparison
//! with the Electron app on the same transcript (D13 says: no more than Electron).
//!
//! ```text
//! cargo run --release -p spike-gate --bin s3-transcript -- --messages 2000 --seconds 10
//! ```

use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col};
use rune_kit::{Markdown, MarkdownStyle};
use spike_gate::{SAMPLE_MD, Stats, ms};
use std::borrow::Cow;
use std::time::{Duration, Instant};

struct Chat {
    messages: Vec<String>,
    keys: Vec<String>,
    style: MarkdownStyle,
}

fn arg(name: &str, default: f64) -> f64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn chat(n: usize) -> Chat {
    let sections: Vec<&str> = SAMPLE_MD.split("\n\n").collect();
    let messages: Vec<String> = (0..n)
        .map(|i| {
            if i % 2 == 0 {
                format!("Pertanyaan #{i}: bagaimana gateway menangani reconnect saat laptop tidur?")
            } else {
                // 1 to all sections, so answers vary from a paragraph to the full sample.
                let take = 1 + (i * 7) % sections.len();
                sections[..take].join("\n\n")
            }
        })
        .collect();
    Chat { keys: (0..n).map(|i| format!("msg-{i}")).collect(), messages, style: MarkdownStyle::neutral(true) }
}

fn row(s: &Chat, i: usize) -> El {
    // Rows use internal padding, not stack gaps (virtual_rows requirement).
    col().w_full().px(16.0).py(8.0).child(Markdown::new(s.messages[i].as_str()).render(&s.style))
}

fn view(s: &Chat, _: &mut Cx<Chat>) -> El {
    col().w_full().h_full().child(
        col().key("viewport").w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                s.messages.len(),
                120.0,
                |s: &Chat, i| Cow::Borrowed(s.keys[i].as_str()),
                row,
            ),
        ),
    )
}

/// Resident set size of this process, in MiB (macOS and Linux, via `ps`).
fn rss_mib() -> Option<f64> {
    let out =
        std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok()?;
    let kib: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kib / 1024.0)
}

fn mounted_range(rt: &Runtime<Chat>, n: usize) -> Option<(usize, usize)> {
    let found: Vec<usize> = (0..n).filter(|i| rt.find(&format!("msg-{i}")).is_some()).collect();
    Some((*found.first()?, *found.last()?))
}

fn main() {
    let n = arg("--messages", 2000.0) as usize;
    let seconds = arg("--seconds", 10.0);
    let wheel = arg("--wheel", 60.0) as f32;
    let budget = Duration::from_secs_f64(arg("--budget-ms", 16.0) / 1000.0);
    let dt = 1.0 / 60.0;

    let rss_before = rss_mib();
    let t0 = Instant::now();
    let mut rt = Runtime::new(chat(n), view, (900.0, 700.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    let first_paint = t0.elapsed();
    let rss_loaded = rss_mib();
    let at_bottom = mounted_range(&rt, n);

    // Wheel up from the bottom, one notch per frame. Rune applies `offset -= dy`, so a positive
    // `dy` moves toward the top.
    let frames = (seconds * 60.0) as usize;
    let mut scroll_cpu = Vec::with_capacity(frames);
    for _ in 0..frames {
        let t = Instant::now();
        rt.wheel(450.0, 350.0, wheel);
        rt.frame(dt);
        scroll_cpu.push(t.elapsed());
    }
    let after_scroll = mounted_range(&rt, n);

    // Jump to the very first message, then let it settle.
    let t = Instant::now();
    rt.update(|_, tx| tx.scroll_into_view("msg-0"));
    rt.frame(dt);
    let jump_first_frame = t.elapsed();
    let mut jump_cpu = vec![jump_first_frame];
    for _ in 0..60 {
        let t = Instant::now();
        rt.frame(dt);
        jump_cpu.push(t.elapsed());
    }
    let after_jump = mounted_range(&rt, n);
    let rss_end = rss_mib();

    let scroll = Stats::new(scroll_cpu);
    let jump = Stats::new(jump_cpu);
    let mib = |m: Option<f64>| m.map_or_else(|| "n/a".to_owned(), |m| format!("{m:.0} MiB"));
    let range = |r: Option<(usize, usize)>| r.map_or_else(|| "none".to_owned(), |(a, b)| format!("msg-{a}..msg-{b}"));

    println!("S3 transcript: {n} messages, wheel {wheel} pt/frame for {seconds} s");
    println!("  first paint      {}", ms(first_paint));
    println!(
        "  mounted          bottom {}  after scroll {}  after jump {}",
        range(at_bottom),
        range(after_scroll),
        range(after_jump)
    );
    println!(
        "  scroll frame cpu p50 {}  p95 {}  p99 {}  max {}  over {}: {} of {}",
        ms(scroll.pct(50.0)),
        ms(scroll.pct(95.0)),
        ms(scroll.pct(99.0)),
        ms(scroll.max()),
        ms(budget),
        scroll.over(budget),
        scroll.len()
    );
    println!(
        "  jump to first    first frame {}  max {}  over budget {}",
        ms(jump_first_frame),
        ms(jump.max()),
        jump.over(budget)
    );
    println!("  memory (RSS)     start {}  loaded {}  end {}", mib(rss_before), mib(rss_loaded), mib(rss_end));

    let moved = after_scroll != at_bottom;
    let pass = first_paint < Duration::from_secs(1) && scroll.over(budget) == 0 && jump.over(budget) == 0 && moved;
    if !moved {
        println!("  note             wheel did not move the viewport");
    }
    println!("  gate             {}", if pass { "PASS" } else { "FAIL" });
    std::process::exit(if pass { 0 } else { 1 });
}
