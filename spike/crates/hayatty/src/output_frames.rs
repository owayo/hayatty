//! Pace sustained shell output from the first paint in a burst. AppKit can
//! coalesce invalidations or paint later than the requested deadline.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct OutputFrames {
    next: Option<Instant>,
    pending: bool,
    armed: bool,
    requested: bool,
    // Paints that may still follow the first response to a key without waiting.
    follow_ups: u8,
}

impl OutputFrames {
    /// The first visible response to a key. A few more may follow it closely.
    pub fn answer(&mut self) -> bool {
        self.follow_ups = 3;
        true
    }

    pub fn follow_up(&mut self) -> bool {
        let left = self.follow_ups.checked_sub(1);
        self.follow_ups = left.unwrap_or(0);
        left.is_some()
    }

    pub fn painting(&mut self, now: Instant, interval: Duration, full: bool) {
        if full {
            self.next = (self.pending || self.requested).then(|| {
                // Keep the display cadence across late callbacks. An early paint
                // (e.g. input echo) or a missed interval starts a new cadence.
                let base = self
                    .next
                    .filter(|&due| due <= now && now - due < interval)
                    .unwrap_or(now);
                base + interval
            });
            self.pending = false;
        }
        self.requested = false;
    }

    // Nothing visible changed, so no frame starts and the deadline stays.
    pub fn skipped(&mut self) {
        self.requested = false;
    }

    // A one-shot callback can outlive the frame it was scheduled for, e.g.
    // when scrolling. Reuse it for new output but check the new deadline.
    pub fn request(
        &mut self,
        now: Instant,
        timer: bool,
        immediate: bool,
        schedule: impl FnOnce(Duration) -> bool,
    ) -> bool {
        if timer {
            self.armed = false;
            if !self.pending {
                return false;
            }
        }
        if self.requested {
            return false;
        }
        if !immediate
            && let Some(due) = self.next
            && now < due
        {
            self.pending = true;
            self.armed = self.armed || schedule(due - now);
            if self.armed {
                return false;
            }
        }
        self.pending = false;
        self.requested = true;
        true
    }
}

/// Finds the moment when painting has stopped for a second, to drop what only
/// helps consecutive paints. A dispatched callback cannot be moved, so a single
/// one checks the time of the last paint instead of one per paint.
#[derive(Default)]
pub struct IdleTimer {
    painted: Option<Instant>,
    armed: bool,
}

impl IdleTimer {
    const DELAY: Duration = Duration::from_secs(1);

    /// The delay to schedule, unless a callback is already on its way.
    pub fn painted(&mut self, now: Instant) -> Option<Duration> {
        self.painted = Some(now);
        let armed = std::mem::replace(&mut self.armed, true);
        (!armed).then_some(Self::DELAY)
    }

    /// The callback ran. The time left to schedule if a later paint moved the moment.
    pub fn fired(&mut self, now: Instant) -> Option<Duration> {
        let due = self.painted.map(|last| last + Self::DELAY);
        let left = due.map(|due| due.saturating_duration_since(now));
        let left = left.filter(|left| !left.is_zero());
        self.armed = left.is_some();
        left
    }

    /// No callback could be scheduled. The next paint tries again.
    pub fn failed(&mut self) {
        self.armed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_callback_follows_the_last_paint() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut idle = IdleTimer::default();
        assert_eq!(idle.painted(start), Some(ms(1000)));
        for n in 1..60 {
            assert_eq!(idle.painted(start + ms(16 * n)), None);
        }
        // The last paint came after 944 ms, so the first callback is too early.
        assert_eq!(idle.fired(start + ms(1003)), Some(ms(941)));
        assert_eq!(idle.painted(start + ms(1500)), None);
        assert_eq!(idle.fired(start + ms(1944)), Some(ms(556)));
        assert_eq!(idle.fired(start + ms(2500)), None);
        // Nothing wakes the app again until the next paint.
        assert_eq!(idle.painted(start + ms(9000)), Some(ms(1000)));
        idle.failed();
        assert_eq!(idle.painted(start + ms(9016)), Some(ms(1000)));
        assert_eq!(idle.fired(start + ms(10_100)), None);
    }

    #[test]
    fn burst_has_one_deadline_and_no_timer_at_rest() {
        let mut f = OutputFrames::default();
        let start = Instant::now();
        let ms = Duration::from_millis;
        let never = |_| panic!("unexpected timer");
        assert!(f.request(start, false, false, never));
        assert!(!f.request(start, false, false, never));
        f.painting(start, ms(16), true);
        assert!(!f.request(start + ms(1), false, false, |d| d == ms(15)));
        assert!(!f.request(start + ms(12), false, false, never));
        assert!(f.request(start + ms(16), false, false, never));
        f.painting(start + ms(17), ms(16), true);
        assert!(!f.request(start + ms(18), true, false, never));
        assert!(f.request(start + ms(1000), false, false, never));
    }

    #[test]
    fn late_callbacks_do_not_accumulate_delay_during_continuous_output() {
        let start = Instant::now();
        for hz in [60u32, 120] {
            let interval = Duration::from_secs_f64(1.0 / f64::from(hz));
            let mut frames = OutputFrames::default();
            let mut now = start;
            assert!(frames.request(now, false, false, |_| panic!()));
            frames.painting(now, interval, true);

            for frame in 1..=hz {
                let due = start + interval * frame;
                assert!(!frames.request(now, false, false, |delay| {
                    assert_eq!(now + delay, due);
                    true
                }));
                now = due + interval / 10;
                assert!(frames.request(now, true, false, |_| panic!()));
                frames.painting(now, interval, true);
            }
            assert!(!frames.armed);
            assert!(!frames.pending);
        }
    }

    #[test]
    fn missing_a_whole_interval_restarts_at_the_actual_paint() {
        let start = Instant::now();
        let interval = Duration::from_millis(16);
        for late in [interval, Duration::from_secs(1)] {
            let mut frames = OutputFrames::default();
            assert!(frames.request(start, false, false, |_| panic!()));
            frames.painting(start, interval, true);
            let due = start + interval;
            assert!(frames.request(due, false, false, |_| panic!()));
            let resumed = due + late;
            frames.painting(resumed, interval, true);
            assert!(!frames.request(resumed, false, false, |delay| delay == interval));
        }
    }

    #[test]
    fn only_a_few_paints_follow_each_response() {
        let mut f = OutputFrames::default();
        assert!(!f.follow_up());
        for _ in 0..2 {
            assert!(f.answer());
            assert_eq!(
                [(); 5].map(|_| f.follow_up()),
                [true, true, true, false, false]
            );
        }
    }

    #[test]
    fn a_skipped_frame_leaves_the_deadline_alone() {
        let mut f = OutputFrames::default();
        let now = Instant::now();
        let ms = Duration::from_millis;
        let never = |_| panic!("unexpected timer");
        assert!(f.request(now, false, false, never));
        f.skipped();
        assert!(f.request(now + ms(1), false, false, never));
        f.painting(now + ms(1), ms(16), true);
        // 続けて何も描かなくても、期限は最後に描いた時刻から数える。
        assert!(f.request(now + ms(2), false, true, never));
        f.skipped();
        assert!(!f.request(now + ms(3), false, false, |d| d == ms(14)));
        assert!(f.request(now + ms(17), true, false, never));
    }

    #[test]
    fn input_bypasses_delay_and_stale_callbacks_do_not_lose_output() {
        let mut f = OutputFrames::default();
        let now = Instant::now();
        let ms = Duration::from_millis;
        assert!(f.request(now, false, false, |_| false));
        f.painting(now, ms(16), true);
        assert!(!f.request(now + ms(1), false, false, |_| true));
        assert!(f.request(now + ms(2), false, true, |_| panic!()));
        f.painting(now + ms(3), ms(16), true);
        assert!(!f.request(now + ms(4), false, false, |_| panic!()));
        f.painting(now + ms(6), ms(16), false);
        assert!(!f.request(now + ms(16), true, false, |d| d == ms(3)));
        assert!(f.request(now + ms(19), true, false, |_| panic!()));
        f.painting(now + ms(20), ms(8), true);
        assert!(f.request(now + ms(21), false, false, |_| false));
    }
}
