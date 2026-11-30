//! Fase 2a performance budget (plan D13's S3 gate) on the real screen: the app's own view of a
//! 2,000-message session, built from real model state ([`hermes_ui::scenes::long_session`]).
//!
//! Measures first paint, frame CPU while wheel-scrolling up from the bottom for `--seconds`, a
//! jump to the first message and a reply streaming at the bottom of the full transcript, and
//! the process's resident memory.
//!
//! Gate (release build): first paint < 1 s, and no frame over 16 ms CPU while scrolling, jumping
//! or streaming.
//!
//! ```text
//! cargo run --release -p spike-gate --bin f2-transcript -- --messages 2000 --seconds 10
//! ```

use hermes_ui::{App, app_view, scenes};
use rune::{Env, Runtime};
use serde_json::json;
use spike_gate::{Stats, ms};
use std::time::{Duration, Instant};

fn arg(name: &str, default: f64) -> f64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Resident set size of this process, in MiB (macOS and Linux, via `ps`).
fn rss_mib() -> Option<f64> {
    let out =
        std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok()?;
    let kib: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kib / 1024.0)
}

/// The first and last row built, and how many (`None`: none).
fn mounted(rt: &Runtime<App>, n: usize) -> Option<(usize, usize, usize)> {
    let found: Vec<usize> = (0..n).filter(|i| rt.find(&format!("row-{i}")).is_some()).collect();
    Some((*found.first()?, *found.last()?, found.len()))
}

fn main() {
    let n = arg("--messages", 2000.0) as usize;
    let seconds = arg("--seconds", 10.0);
    let wheel = arg("--wheel", 60.0) as f32;
    let budget = Duration::from_secs_f64(arg("--budget-ms", 16.0) / 1000.0);
    let dt = 1.0 / 60.0;

    let rss_before = rss_mib();
    // First paint counts from the session's snapshot arriving (hydrating 2,000 messages into the
    // model) to the first frame drawn.
    let mut app = App::default();
    app.dark = true;
    let t0 = Instant::now();
    scenes::long_session(&mut app, n);
    let mut rt = Runtime::new(app, app_view, (1200.0, 800.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    let first_paint = t0.elapsed();
    let rss_loaded = rss_mib();
    let at_bottom = mounted(&rt, n);

    // Wheel up from the bottom, one notch per frame, over the transcript.
    let frames = (seconds * 60.0) as usize;
    let mut scroll_cpu = Vec::with_capacity(frames);
    for _ in 0..frames {
        let t = Instant::now();
        rt.wheel(700.0, 400.0, wheel);
        rt.frame(dt);
        scroll_cpu.push(t.elapsed());
    }
    let after_scroll = mounted(&rt, n);

    // Jump to the very first row and let it settle.
    let t = Instant::now();
    rt.update(|_, tx| tx.scroll_into_view("row-0"));
    rt.frame(dt);
    let mut jump_cpu = vec![t.elapsed()];
    for _ in 0..60 {
        let t = Instant::now();
        rt.frame(dt);
        jump_cpu.push(t.elapsed());
    }
    let after_jump = mounted(&rt, n);

    // Back at the bottom, a reply streams in: every frame applies the deltas that arrived.
    rt.update(|_, tx| tx.scroll_into_view(format!("row-{}", n - 1)));
    for _ in 0..60 {
        rt.frame(dt);
    }
    let mut stream_cpu = Vec::new();
    rt.update(|s, _| {
        scenes::frame(s, "message.start", "live", json!({"turn_id": "t-live"}));
    });
    // A reply of Markdown with lists, inline code and a fenced block, in 6-character deltas.
    let reply = "## Ringkasan\n\nGateway menyimpan kursor `seq` terakhir per sesi, lalu **melanjutkan** dari sana.\n\n\
        1. Klien memanggil `session.events.since`.\n2. Gateway membalas peristiwa yang terlewat.\n\n\
        ```rust\nfn resume(cursor: Cursor) -> Replay {\n    let missed = events.since(cursor);\n    Replay::new(missed)\n}\n```\n\n"
        .repeat(4);
    let chars: Vec<char> = reply.chars().collect();
    let mut offset = 0u64;
    for chunk in chars.chunks(6).take(300) {
        let chunk: String = chunk.iter().collect();
        let len = chunk.encode_utf16().count() as u64;
        let t = Instant::now();
        rt.update(|s, _| {
            let d = json!({"text": chunk, "turn_id": "t-live", "segment": 0, "offset": offset});
            scenes::frame(s, "message.delta", "live", d);
        });
        rt.frame(dt);
        stream_cpu.push(t.elapsed());
        offset += len;
    }
    let streaming_built = rt.find(&format!("row-{n}")).is_some();
    let rss_end = rss_mib();

    let scroll = Stats::new(scroll_cpu);
    let jump = Stats::new(jump_cpu);
    let stream = Stats::new(stream_cpu);
    let mib = |m: Option<f64>| m.map_or_else(|| "n/a".to_owned(), |m| format!("{m:.0} MiB"));
    println!("F2 transcript: {n} messages, wheel {wheel} pt/frame for {seconds} s, then a jump and a streaming reply");
    println!("  first paint      {}", ms(first_paint));
    let range = |r: Option<(usize, usize, usize)>| {
        r.map_or_else(|| "none".to_owned(), |(a, b, c)| format!("row-{a}..row-{b} ({c} built)"))
    };
    println!(
        "  rows built       bottom {}  after scroll {}  after jump {}",
        range(at_bottom),
        range(after_scroll),
        range(after_jump)
    );
    println!("  streaming row    {}", if streaming_built { "built at the bottom" } else { "MISSING" });
    for (name, s) in [("scroll", &scroll), ("jump", &jump), ("streaming", &stream)] {
        println!(
            "  {name:<9} cpu    p50 {}  p95 {}  p99 {}  max {}  over {}: {} of {}",
            ms(s.pct(50.0)),
            ms(s.pct(95.0)),
            ms(s.pct(99.0)),
            ms(s.max()),
            ms(budget),
            s.over(budget),
            s.len()
        );
    }
    println!("  memory (RSS)     start {}  loaded {}  end {}", mib(rss_before), mib(rss_loaded), mib(rss_end));
    // The measurements only count if the screen did what they name: the newest rows at the bottom,
    // the wheel moved the viewport up, the jump reached the first row, the reply is on screen.
    let moved = matches!((at_bottom, after_scroll), (Some(a), Some(b)) if b.1 < a.0);
    let jumped = matches!(after_jump, Some((0, _, _)));
    let at_end = matches!(at_bottom, Some((_, last, _)) if last == n - 1);
    let few = matches!(at_bottom, Some((_, _, built)) if built < n / 10);
    if !(moved && jumped && at_end && few && streaming_built) {
        println!(
            "  note             moved {moved}, jumped {jumped}, at the end {at_end}, few rows {few}, streaming {streaming_built}"
        );
    }
    let pass = first_paint < Duration::from_secs(1)
        && scroll.over(budget) == 0
        && jump.over(budget) == 0
        && stream.over(budget) == 0
        && moved
        && jumped
        && at_end
        && few
        && streaming_built;
    println!("  gate             {}", if pass { "PASS" } else { "FAIL" });
    std::process::exit(i32::from(!pass));
}
