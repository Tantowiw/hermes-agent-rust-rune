//! Shared pieces of the Fase 0 go/no-go spikes (plan D13).
//!
//! The spikes drive a Rune [`rune::Runtime`] without a window, the way Rune's own
//! `rune-kit/examples/scroll_bench.rs` does, and time each frame's CPU work (input, poll, commit,
//! layout, paint list; GPU submission excluded). Run them in release builds:
//!
//! ```text
//! cargo run --release -p spike-gate --bin s1-stream
//! ```

pub mod isolation;
pub mod remote_isolation;

use rune::{Cx, El, ScrollSpec, col};
use rune_kit::{Markdown, MarkdownStyle};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A multi-producer queue that asks for **one** wake per batch.
///
/// Producers [`push`](EventQueue::push); only the push that finds no wake pending returns `true`,
/// and that caller wakes the UI (`rune::Waker::wake`). The UI thread [`drain`](EventQueue::drain)s
/// everything in its `poll`. The flag is cleared before taking the items, so an item pushed while
/// a drain runs either lands in that drain or triggers a new wake: never lost, never stranded.
#[derive(Debug, Default)]
pub struct EventQueue<T> {
    items: Mutex<VecDeque<T>>,
    wake_pending: AtomicBool,
}

impl<T> EventQueue<T> {
    pub fn new() -> Self {
        EventQueue { items: Mutex::new(VecDeque::new()), wake_pending: AtomicBool::new(false) }
    }

    /// Queue an item; `true` when the caller must wake the UI.
    pub fn push(&self, item: T) -> bool {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).push_back(item);
        !self.wake_pending.swap(true, Ordering::AcqRel)
    }

    /// Take everything queued so far.
    pub fn drain(&self) -> Vec<T> {
        self.wake_pending.store(false, Ordering::Release);
        self.items.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }
}

/// A realistic assistant answer: headings, prose, a list, a table and a code fence.
pub const SAMPLE_MD: &str = r#"## Ringkasan

Gateway menerima prompt, membangun konteks, lalu menjalankan **turn** agen. Setiap langkah
melaporkan `tool.start`, `tool.progress` dan `tool.complete` lewat event stream, sehingga klien
bisa menampilkan aktivitas secara langsung tanpa menunggu jawaban selesai.

### Langkah

1. Klien memanggil `prompt.submit` dengan `input_id` yang unik.
2. Gateway membalas *receipt* berisi `admission_id`.
3. Delta pesan mengalir sebagai `message.delta` sampai `message.complete`.
4. Jika koneksi putus, klien memanggil `session.events.since` dan melanjutkan dari `seq` terakhir.

| Event | Arti | Frekuensi |
|---|---|---|
| `message.delta` | potongan teks jawaban | tinggi |
| `tool.progress` | kemajuan alat | sedang |
| `session.usage` | pemakaian token | rendah |

```rust
fn drain(queue: &EventQueue<Delta>, transcript: &mut Transcript) -> bool {
    let batch = queue.drain();
    for delta in &batch {
        transcript.streaming.push_str(&delta.text);
    }
    !batch.is_empty()
}
```

Dengan pola ini satu frame menerapkan semua delta yang tiba sejak frame sebelumnya, jadi
biaya commit tidak bertambah seiring laju token.
"#;

/// Split text into stream tokens of about `width` characters, on char boundaries.
pub fn tokens(text: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(width.max(1)).map(|c| c.iter().collect()).collect()
}

/// A chat transcript: finished messages plus the one still streaming.
pub struct Transcript {
    pub messages: Vec<String>,
    pub streaming: String,
    pub style: MarkdownStyle,
}

impl Transcript {
    pub fn new(prefilled: usize, dark: bool) -> Self {
        Transcript {
            messages: (0..prefilled).map(|_| SAMPLE_MD.to_owned()).collect(),
            streaming: String::new(),
            style: MarkdownStyle::neutral(dark),
        }
    }
}

/// The transcript as a bottom-sticking scroll of Markdown messages; the last one streams.
pub fn transcript_view(s: &Transcript, _: &mut Cx<Transcript>) -> El {
    let finished = s.messages.iter().enumerate().map(|(i, m)| {
        col().key(format!("msg-{i}")).w_full().padding(12.0).child(Markdown::new(m.as_str()).render(&s.style))
    });
    let live = col()
        .key("msg-live")
        .w_full()
        .padding(12.0)
        .child(Markdown::new(s.streaming.as_str()).streaming(true).render(&s.style));
    col().w_full().h_full().child(
        col()
            .key("transcript")
            .w_full()
            .grow(1.0)
            .shrink()
            .scroll(ScrollSpec { stick_bottom: true })
            .gap(8.0)
            .children(finished.chain(std::iter::once(live))),
    )
}

/// Percentile summary of durations.
pub struct Stats {
    sorted: Vec<Duration>,
}

impl Stats {
    pub fn new(mut samples: Vec<Duration>) -> Self {
        samples.sort();
        Stats { sorted: samples }
    }

    pub fn len(&self) -> usize {
        self.sorted.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sorted.is_empty()
    }

    /// The `p`-th percentile (0–100), nearest rank.
    pub fn pct(&self, p: f64) -> Duration {
        if self.sorted.is_empty() {
            return Duration::ZERO;
        }
        let rank = ((p / 100.0) * self.sorted.len() as f64).ceil() as usize;
        self.sorted[rank.clamp(1, self.sorted.len()) - 1]
    }

    pub fn max(&self) -> Duration {
        self.sorted.last().copied().unwrap_or_default()
    }

    pub fn over(&self, budget: Duration) -> usize {
        self.sorted.iter().filter(|d| **d > budget).count()
    }
}

/// Milliseconds with two decimals.
pub fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn one_wake_per_batch() {
        let q = EventQueue::new();
        assert!(q.push(1), "first push wakes");
        assert!(!q.push(2), "later pushes ride the pending wake");
        assert!(!q.push(3));
        assert_eq!(q.drain(), [1, 2, 3]);
        assert!(q.push(4), "after a drain the next push wakes again");
    }

    #[test]
    fn nothing_is_lost_under_concurrent_pushes() {
        let q = Arc::new(EventQueue::new());
        let producers: Vec<_> = (0..4)
            .map(|p| {
                let q = q.clone();
                std::thread::spawn(move || (0..10_000).filter(|i| q.push(p * 10_000 + i)).count())
            })
            .collect();
        let mut seen = Vec::new();
        while producers.iter().any(|h| !h.is_finished()) {
            seen.extend(q.drain());
        }
        let wakes: usize = producers.into_iter().map(|h| h.join().unwrap_or(0)).sum();
        seen.extend(q.drain());
        seen.sort_unstable();
        assert_eq!(seen, (0..40_000).collect::<Vec<_>>());
        assert!((1..=40_000).contains(&wakes));
    }

    #[test]
    fn stats_use_nearest_rank() {
        let s = Stats::new((1..=100).map(Duration::from_millis).collect());
        assert_eq!(s.pct(50.0), Duration::from_millis(50));
        assert_eq!(s.pct(99.0), Duration::from_millis(99));
        assert_eq!(s.over(Duration::from_millis(98)), 2);
    }

    #[test]
    fn tokens_respect_char_boundaries() {
        assert_eq!(tokens("héllo wörld", 4), ["héll", "o wö", "rld"]);
    }
}
