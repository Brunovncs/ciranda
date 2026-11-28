//! Keeping a capture loop to its frame rate, and its own preview to a few pictures a second.

use super::video::{self, FrameSlot};
use std::time::{Duration, Instant};

/// Wakes a loop once a period by the clock, not by sleeping a period less the work: a sleep that
/// ran long was never made up for, so a loop at 60 fps sent fewer. Running more than a period
/// behind (the computer was busy, the rate went up) it starts again from now rather than rushing
/// out the frames it missed.
pub struct FrameClock {
    next: Instant,
    period: Duration,
}

fn period(fps: u32) -> Duration {
    Duration::from_secs(1) / fps.max(1)
}

impl FrameClock {
    /// A clock whose first wait ends a period from now.
    pub fn new(fps: u32) -> FrameClock {
        let period = period(fps);
        FrameClock { next: Instant::now() + period, period }
    }

    /// The rate from the next frame on.
    pub fn set_fps(&mut self, fps: u32) {
        self.period = period(fps);
    }

    /// Sleeps until the next frame is due.
    pub fn wait(&mut self) {
        let rest = self.advance(Instant::now());
        if !rest.is_zero() {
            std::thread::sleep(rest);
        }
    }

    /// How long to sleep at `now` for the next frame, moving the clock on past it. Apart from
    /// `wait` so the arithmetic can be checked without a real clock, whose sleeps a busy machine
    /// stretches at will.
    fn advance(&mut self, now: Instant) -> Duration {
        if now < self.next {
            let rest = self.next - now;
            self.next += self.period;
            rest
        } else {
            if now - self.next > self.period {
                self.next = now;
            }
            self.next += self.period;
            Duration::ZERO
        }
    }
}

/// When a capture makes a picture for your own preview: no more often than `every`, and only
/// while a tile shows it and the window is in sight, since making one means scaling and converting
/// a whole frame.
pub struct PreviewTick {
    every: Duration,
    last: Option<Instant>,
}

impl PreviewTick {
    pub fn new(every: Duration) -> PreviewTick {
        PreviewTick { every, last: None }
    }

    pub fn set_every(&mut self, every: Duration) {
        self.every = every;
    }

    /// Whether to make a preview for `slot` now; if so, the next waits `every` from here.
    pub fn due(&mut self, slot: &FrameSlot) -> bool {
        if video::window_hidden() || !slot.watched() || self.last.is_some_and(|t| t.elapsed() < self.every) {
            return false;
        }
        self.last = Some(Instant::now());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_keeps_its_rate_whatever_the_work_takes() {
        let ms = Duration::from_millis;
        let mut clock = FrameClock::new(100);
        let start = clock.next - clock.period;
        let mut now = start;
        for i in 0..20 {
            // Uneven work, all of it shorter than a frame; the sleep makes up the rest exactly.
            now += ms([1, 6, 3][i % 3]);
            now += clock.advance(now);
        }
        assert_eq!(now - start, ms(200));

        // A sleep that ran 4 ms long: the next frame still comes on time, 6 ms later.
        now += ms(4);
        assert_eq!(clock.advance(now), ms(6));
        now += ms(6);

        // Far behind, it starts again from now instead of rushing out the frames it missed.
        now += ms(50);
        assert_eq!(clock.advance(now), Duration::ZERO);
        assert_eq!(clock.advance(now), ms(10));
    }

    #[test]
    fn a_preview_nobody_watches_is_never_due() {
        let slot = FrameSlot::default();
        let mut tick = PreviewTick::new(Duration::ZERO);
        assert!(!tick.due(&slot));
    }
}
