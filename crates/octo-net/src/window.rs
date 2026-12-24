//! Receive window of one mux stream: the smallest one that still gives the stream its full
//! speed. A stream moves at most one window per round trip, so a fixed small window is slow
//! over a long way; a window larger than needed only fills queues that every other stream of
//! the link (chats, terminals) then waits in.
//!
//! The speed is measured over whole windows as the application reads. The window doubles for as
//! long as that makes the stream faster, goes back when it does not, and is tried again after a
//! pause, smaller first. Only the receiver decides: the sender just spends the credit it is
//! given, so a peer of any version works.
use std::time::Duration;
use tokio::time::Instant;

/// A larger window must be this much faster to be kept.
const GAIN: f64 = 1.25;
/// A smaller window is kept when it still gives this share of the speed.
const KEEP: f64 = 0.9;
/// Shorter measurements say nothing.
const MIN_MEASURE: Duration = Duration::from_millis(20);
const MIN_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(8);

enum Step {
    /// First measurement, at the initial window.
    First,
    /// Trying twice the window that gave `rate`.
    Larger,
    /// Trying half the window that gave `rate`.
    Smaller,
    Pause(Instant),
}

pub(crate) struct Window {
    size: u32,
    min: u32,
    max: u32,
    step: Step,
    /// Bytes still sent under the previous window; not measured.
    skip: u64,
    /// Current measurement: when it started and the bytes read since.
    since: Option<Instant>,
    got: u64,
    /// Bytes per second at the window last kept.
    rate: f64,
    pause: Duration,
}

impl Window {
    pub fn new(min: u32, max: u32) -> Self {
        Self {
            size: min,
            min,
            max,
            step: Step::First,
            skip: 0,
            since: None,
            got: 0,
            rate: 0.0,
            pause: MIN_PAUSE,
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    /// The application read `n` bytes. `reserve(bytes)` asks for memory to grow by and may
    /// refuse. The size may change here.
    pub fn on_read(&mut self, now: Instant, n: usize, reserve: impl Fn(u32) -> bool) {
        let n = n as u64;
        if self.skip > 0 {
            self.skip = self.skip.saturating_sub(n);
            self.since = None;
            return;
        }
        let Some(since) = self.since else {
            self.since = Some(now);
            self.got = 0;
            return;
        };
        self.got += n;
        let took = now - since;
        if self.got < u64::from(self.size) || took < MIN_MEASURE {
            return;
        }
        let rate = self.got as f64 / took.as_secs_f64();
        self.since = Some(now);
        self.got = 0;
        match self.step {
            Step::First => {
                self.rate = rate;
                self.larger(now, self.size, reserve);
            }
            Step::Larger if rate >= self.rate * GAIN => {
                self.rate = rate;
                self.pause = MIN_PAUSE;
                self.larger(now, self.size, reserve);
            }
            Step::Larger => {
                self.resize(self.size / 2);
                self.rest(now);
            }
            Step::Smaller if rate >= self.rate * KEEP => {
                self.rate = rate;
                self.pause = MIN_PAUSE;
                self.smaller(now);
            }
            // Half was too little: past the window that was fine, to the next larger one.
            Step::Smaller => self.larger(now, self.size * 2, reserve),
            Step::Pause(until) => {
                self.rate = rate;
                if now >= until && self.size > self.min {
                    self.smaller(now);
                } else if now >= until {
                    self.larger(now, self.size, reserve);
                }
            }
        }
    }

    /// Tries twice `kept`, the window that gave `rate`.
    fn larger(&mut self, now: Instant, kept: u32, reserve: impl Fn(u32) -> bool) {
        let target = kept.saturating_mul(2);
        if target <= self.max && reserve(target - self.size) {
            self.resize(target);
            self.step = Step::Larger;
            return;
        }
        if kept > self.size && reserve(kept - self.size) {
            self.resize(kept);
        }
        self.rest(now);
    }

    fn smaller(&mut self, now: Instant) {
        if self.size > self.min {
            self.resize(self.size / 2);
            self.step = Step::Smaller;
        } else {
            self.rest(now);
        }
    }

    fn rest(&mut self, now: Instant) {
        self.step = Step::Pause(now + self.pause);
        self.pause = (self.pause * 2).min(MAX_PAUSE);
    }

    fn resize(&mut self, size: u32) {
        self.skip = u64::from(self.size);
        self.size = size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: u32 = 1024;

    /// Reads for `secs` on a link of `link` bytes/s with this round trip; the final size.
    fn run(w: &mut Window, now: &mut Instant, link: f64, rtt: f64, secs: u64, room: u32) -> u32 {
        let end = *now + Duration::from_secs(secs);
        while *now < end {
            let speed = link.min(f64::from(w.size()) / rtt);
            *now += Duration::from_secs_f64(16_384.0 / speed);
            w.on_read(*now, 16_384, |more| more <= room);
        }
        w.size()
    }

    #[test]
    fn grows_to_what_the_link_needs_and_shrinks_when_it_slows_down() {
        let mut w = Window::new(256 * K, 8192 * K);
        let mut now = Instant::now();
        // 20 MB/s * 100 ms = 2 MB in flight
        let size = run(&mut w, &mut now, 20e6, 0.1, 5, u32::MAX);
        assert!((2048 * K..=4096 * K).contains(&size), "{size}");
        // 1 MB/s * 100 ms: the smallest window is enough
        let size = run(&mut w, &mut now, 1e6, 0.1, 60, u32::MAX);
        assert!(size <= 512 * K, "{size}");
        let size = run(&mut w, &mut now, 20e6, 0.1, 30, u32::MAX);
        assert!(size >= 1024 * K, "{size}");
    }

    #[test]
    fn stays_within_its_bounds() {
        let mut now = Instant::now();
        let mut w = Window::new(256 * K, 1024 * K);
        assert_eq!(
            run(&mut w, &mut now, 1e9, 0.2, 20, u32::MAX) / K,
            1024,
            "never over the largest window"
        );
        let mut w = Window::new(256 * K, 8192 * K);
        assert_eq!(
            run(&mut w, &mut now, 1e9, 0.2, 20, 0) / K,
            256,
            "no memory left: the initial window"
        );
    }
}
