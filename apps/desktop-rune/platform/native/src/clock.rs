//! A monotonic clock that keeps counting while the machine sleeps (`hermes_platform::Millis`).
//!
//! `std::time::Instant` stops during sleep on macOS (`CLOCK_UPTIME_RAW`) and Linux
//! (`CLOCK_MONOTONIC`), so a laptop that slept an hour would look to the core as if no time had
//! passed: the heartbeat could not see the stall, and deadlines would stretch by the nap. The
//! sources here count suspended time:
//!
//! | Platform | Source |
//! |---|---|
//! | macOS, iOS | `clock_gettime(CLOCK_MONOTONIC)`: on Darwin it "will continue to increment while the system is asleep" (`clock_gettime(3)`), like `mach_continuous_time` |
//! | Linux, Android | `clock_gettime(CLOCK_BOOTTIME)` |
//! | Windows | `std::time::Instant`, which is `QueryPerformanceCounter`: it includes time spent in sleep and hibernate, like `QueryInterruptTime` |
//! | anything else | `std::time::Instant` (may stop during sleep) |
//!
//! The Unix calls go through `rustix`, a safe wrapper: this workspace forbids `unsafe`.

use hermes_platform::Millis;
use std::time::Duration;

/// Milliseconds since this clock was made, counting sleep.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    origin: Duration,
}

impl Clock {
    pub fn new() -> Clock {
        Clock { origin: raw() }
    }

    pub fn now(&self) -> Millis {
        let elapsed = raw().saturating_sub(self.origin);
        Millis(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
    }
}

impl Default for Clock {
    fn default() -> Clock {
        Clock::new()
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn raw() -> Duration {
    from_timespec(rustix::time::clock_gettime(rustix::time::ClockId::Boottime))
}

#[cfg(target_vendor = "apple")]
fn raw() -> Duration {
    from_timespec(rustix::time::clock_gettime(rustix::time::ClockId::Monotonic))
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn from_timespec(ts: rustix::time::Timespec) -> Duration {
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(ts.tv_nsec).unwrap_or(0);
    Duration::new(secs, nanos)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn raw() -> Duration {
    use std::sync::OnceLock;
    use std::time::Instant;
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn it_starts_near_zero_and_never_goes_back() {
        let clock = Clock::new();
        let mut last = clock.now();
        assert!(last.0 < 1_000, "{last:?}");
        for _ in 0..10_000 {
            let now = clock.now();
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn while_awake_it_keeps_pace_with_instant() {
        let clock = Clock::new();
        let started = Instant::now();
        std::thread::sleep(Duration::from_millis(120));
        let ours = clock.now().0;
        let std_ms = u64::try_from(started.elapsed().as_millis()).expect("ms");
        // Loose: a loaded CI runner may deschedule between the two reads.
        assert!(ours >= 115 && ours.abs_diff(std_ms) <= 100, "clock {ours} ms, Instant {std_ms} ms");
    }
}
