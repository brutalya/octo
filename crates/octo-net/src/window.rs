//! Receive window for the streams of one mux session: the smallest one that still gives the
//! session its full speed. A stream moves at most one window per round trip, so a fixed small
//! window is slow over a long way; a window larger than needed only fills queues that every
//! other stream of the link (chats, terminals, pings) then waits in.
//!
//! The speed is that of all streams together, measured as the application reads: parallel
//! transfers share one link, and one of them taking speed from another is no gain. The window
//! doubles for as long as that makes the session faster, goes back when it does not, and is
//! tried again after a pause, smaller first. When the link turns so slow that a window takes
//! over `TOO_SLOW` to arrive, it shrinks at once. Only the receiver decides: the sender just
//! spends the credit it is given, so a peer of any version works.
use std::time::Duration;
use tokio::time::Instant;

/// A larger window must make the session this much faster to be kept.
const GAIN: f64 = 1.25;
/// A smaller window is kept when it still gives this share of the speed.
const KEEP: f64 = 0.9;
const MIN_MEASURE: Duration = Duration::from_millis(20);
const MAX_MEASURE: Duration = Duration::from_secs(1);
/// Nothing read for this long: the sender had nothing to send, the measurement is void.
const IDLE: Duration = Duration::from_secs(1);
/// The windows in use may take this long to arrive, and shrink to `SHRINK_TO` beyond it.
const TOO_SLOW: f64 = 1.0;
const SHRINK_TO: f64 = 0.5;
const MIN_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
enum Step {
    /// First measurement, at the initial window.
    First,
    /// Trying a larger window than `kept`.
    Larger,
    /// Trying a smaller window than `kept`.
    Smaller,
    Pause(Instant),
}

pub(crate) struct Tuner {
    size: u32,
    min: u32,
    max: u32,
    step: Step,
    /// The window that gave `rate` (bytes per second).
    kept: u32,
    rate: f64,
    /// Number of the current measurement; streams compare it to count themselves in once.
    round: u64,
    /// The size just changed: this round still runs on the old one and is not judged.
    settling: bool,
    since: Option<Instant>,
    last: Option<Instant>,
    got: u64,
    /// Windows of the streams read in this round: what one round trip can carry.
    in_use: u64,
    pause: Duration,
}

impl Tuner {
    pub fn new(min: u32, max: u32) -> Self {
        Self {
            size: min,
            min,
            max,
            step: Step::First,
            kept: min,
            rate: 0.0,
            round: 1,
            settling: false,
            since: None,
            last: None,
            got: 0,
            in_use: 0,
            pause: MIN_PAUSE,
        }
    }

    /// The window each stream should have.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// The application read `n` bytes of a stream whose window is `window`. `seen` is that
    /// stream's own mark (starts at 0).
    pub fn on_read(&mut self, now: Instant, n: usize, window: u32, seen: &mut u64) {
        let idle = self.last.is_some_and(|l| now - l >= IDLE);
        self.last = Some(now);
        let since = match self.since {
            Some(s) if !idle => s,
            _ => {
                self.next_round(now);
                return;
            }
        };
        if *seen != self.round {
            *seen = self.round;
            self.in_use += u64::from(window);
        }
        self.got += n as u64;
        let took = now - since;
        if (self.got < self.in_use || took < MIN_MEASURE) && took < MAX_MEASURE {
            return;
        }
        let rate = self.got as f64 / took.as_secs_f64();
        let in_use = self.in_use as f64;
        self.next_round(now);
        if self.size > self.min && in_use > rate * TOO_SLOW {
            // The windows in use shrink in proportion, to what arrives in `SHRINK_TO`.
            let to = f64::from(self.size) * rate * SHRINK_TO / in_use;
            self.rate = rate;
            self.kept = (to as u32).max(self.min);
            self.resize(self.kept);
            self.rest(now);
            return;
        }
        if std::mem::take(&mut self.settling) {
            return;
        }
        match self.step {
            Step::Larger if rate < self.rate * GAIN => {
                self.resize(self.kept);
                self.rest(now);
            }
            Step::Smaller if rate < self.rate * KEEP => self.larger(now),
            Step::Pause(until) if now < until => self.rate = rate,
            step => {
                if matches!(step, Step::Larger | Step::Smaller) {
                    self.pause = MIN_PAUSE;
                }
                self.rate = rate;
                self.kept = self.size;
                let down = matches!(step, Step::Smaller | Step::Pause(_));
                if down && self.size > self.min {
                    self.resize((self.size / 2).max(self.min));
                    self.step = Step::Smaller;
                } else if matches!(step, Step::Smaller) {
                    self.rest(now);
                } else {
                    self.larger(now);
                }
            }
        }
    }

    /// Tries twice `kept`, if that is allowed.
    fn larger(&mut self, now: Instant) {
        if self.kept < self.max {
            self.resize(self.kept.saturating_mul(2).min(self.max));
            self.step = Step::Larger;
        } else {
            self.resize(self.kept);
            self.rest(now);
        }
    }

    fn rest(&mut self, now: Instant) {
        self.step = Step::Pause(now + self.pause);
        self.pause = (self.pause * 2).min(MAX_PAUSE);
    }

    fn resize(&mut self, size: u32) {
        self.settling = size != self.size;
        self.size = size;
    }

    fn next_round(&mut self, now: Instant) {
        self.round += 1;
        self.since = Some(now);
        self.got = 0;
        self.in_use = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: u32 = 1024;

    /// One stream read for `secs` on a link of `link` bytes/s with this round trip.
    fn run(t: &mut Tuner, now: &mut Instant, link: f64, rtt: f64, secs: u64) -> u32 {
        let end = *now + Duration::from_secs(secs);
        let mut seen = 0;
        while *now < end {
            let speed = link.min(f64::from(t.size()) / rtt);
            *now += Duration::from_secs_f64(16_384.0 / speed);
            t.on_read(*now, 16_384, t.size(), &mut seen);
        }
        t.size()
    }

    #[test]
    fn grows_to_what_the_link_needs_and_shrinks_when_it_slows_down() {
        let mut t = Tuner::new(256 * K, 8192 * K);
        let mut now = Instant::now();
        // 20 MB/s * 100 ms = 2 MB in flight
        let size = run(&mut t, &mut now, 20e6, 0.1, 5);
        assert!((1024 * K..=4096 * K).contains(&size), "{size}");
        // 1 MB/s: small again within seconds, not after several pauses
        let size = run(&mut t, &mut now, 1e6, 0.1, 5);
        assert!(size <= 512 * K, "{size}");
        let size = run(&mut t, &mut now, 20e6, 0.1, 30);
        assert!(size >= 1024 * K, "{size}");
    }

    #[test]
    fn never_grows_over_its_maximum() {
        let mut now = Instant::now();
        let mut t = Tuner::new(256 * K, 1536 * K);
        for _ in 0..200 {
            assert!(run(&mut t, &mut now, 1e9, 0.2, 1) <= 1536 * K);
        }
    }

    #[test]
    fn bursts_with_pauses_between_them_do_not_grow_the_window() {
        // 200 KB at 1 MB/s, then nothing for 5 s.
        let mut t = Tuner::new(256 * K, 8192 * K);
        let mut now = Instant::now();
        let mut seen = 0;
        for _ in 0..100 {
            for _ in 0..12 {
                now += Duration::from_millis(16);
                t.on_read(now, 16_384, t.size(), &mut seen);
            }
            now += Duration::from_secs(5);
        }
        assert_eq!(t.size(), 256 * K);
    }
}
