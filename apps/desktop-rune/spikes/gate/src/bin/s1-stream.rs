//! Spike S1 (go/no-go, plan D13): can Rune keep up with a fast token stream?
//!
//! A real producer thread running a tokio runtime pushes deltas at `--rate` per second into an
//! [`EventQueue`] (one wake per batch). The UI loop runs at 60 Hz in real time; each frame drains
//! the queue in `update_if` (what `poll` does in the app) and steps the Rune runtime. Every
//! `--every` tokens the streaming message is finished and a new one starts, so commits of
//! finished messages are measured too.
//!
//! Gate: at least `--rate` deltas per second delivered, and no frame's CPU work over 16 ms.
//!
//! ```text
//! cargo run --release -p spike-gate --bin s1-stream -- --rate 200 --seconds 20
//! ```

use rune::{Env, Runtime};
use spike_gate::{EventQueue, SAMPLE_MD, Stats, Transcript, ms, tokens, transcript_view};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

enum Delta {
    Text { sent: Instant, text: String },
    EndOfMessage,
}

fn arg(name: &str, default: f64) -> f64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn main() {
    let rate = arg("--rate", 200.0);
    let seconds = arg("--seconds", 20.0);
    let prefilled = arg("--prefilled", 20.0) as usize;
    let budget = Duration::from_secs_f64(arg("--budget-ms", 16.0) / 1000.0);
    let frame = Duration::from_secs_f64(1.0 / 60.0);

    let queue = Arc::new(EventQueue::<Delta>::new());
    let wakes = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let producer = {
        let (queue, wakes, stop) = (queue.clone(), wakes.clone(), stop.clone());
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().expect("tokio runtime");
            rt.block_on(async move {
                let toks = tokens(SAMPLE_MD, 4);
                let mut tick = tokio::time::interval(Duration::from_secs_f64(1.0 / rate));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
                let mut i = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    tick.tick().await;
                    let delta = if i > 0 && i.is_multiple_of(toks.len()) {
                        Delta::EndOfMessage
                    } else {
                        Delta::Text { sent: Instant::now(), text: toks[i % toks.len()].clone() }
                    };
                    i += 1;
                    if queue.push(delta) {
                        wakes.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        })
    };

    let env = Env { system_dark: true, scale: 2.0 };
    let mut rt = Runtime::new(Transcript::new(prefilled, true), transcript_view, (900.0, 700.0), env);
    let first = Instant::now();
    rt.frame(0.0);
    let first_paint = first.elapsed();

    let mut frame_cpu = Vec::new();
    let mut latency = Vec::new();
    let mut delivered = 0u64;
    let mut finished = 0u64;
    let start = Instant::now();
    let mut next = start + frame;

    while start.elapsed().as_secs_f64() < seconds {
        let t0 = Instant::now();
        let mut sent_times = Vec::new();
        rt.update_if(|s, _tx| {
            let batch = queue.drain();
            for d in &batch {
                match d {
                    Delta::Text { sent, text } => {
                        s.streaming.push_str(text);
                        sent_times.push(*sent);
                    }
                    Delta::EndOfMessage => {
                        s.messages.push(std::mem::take(&mut s.streaming));
                        finished += 1;
                    }
                }
            }
            !batch.is_empty()
        });
        rt.frame(frame.as_secs_f64());
        let done = Instant::now();
        frame_cpu.push(done - t0);
        delivered += sent_times.len() as u64;
        latency.extend(sent_times.into_iter().map(|s| done - s));

        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        next += frame;
    }
    stop.store(true, Ordering::Relaxed);
    let _ = producer.join();

    let elapsed = start.elapsed().as_secs_f64();
    let frames = Stats::new(frame_cpu);
    let lat = Stats::new(latency);
    let delivered_rate = delivered as f64 / elapsed;
    let over = frames.over(budget);

    println!("S1 token stream: rate {rate}/s for {elapsed:.1} s, {prefilled} prefilled messages");
    println!("  first paint      {}", ms(first_paint));
    println!(
        "  delivered        {delivered} deltas ({delivered_rate:.0}/s), {finished} messages finished, {} wakes",
        wakes.load(Ordering::Relaxed)
    );
    println!(
        "  frame cpu        p50 {}  p95 {}  p99 {}  max {}  over {} budget: {over} of {}",
        ms(frames.pct(50.0)),
        ms(frames.pct(95.0)),
        ms(frames.pct(99.0)),
        ms(frames.max()),
        ms(budget),
        frames.len()
    );
    println!("  delta→frame done p50 {}  p99 {}  max {}", ms(lat.pct(50.0)), ms(lat.pct(99.0)), ms(lat.max()));
    let pass = delivered_rate >= rate * 0.95 && over == 0;
    println!("  gate             {}", if pass { "PASS" } else { "FAIL" });
    std::process::exit(if pass { 0 } else { 1 });
}
