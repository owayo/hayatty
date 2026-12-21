//! AppKit coalesces invalidations. Limit only sustained shell output, using
//! actual paint start times rather than when the invalidation was posted.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct OutputFrames {
    next: Option<Instant>,
    pending: bool,
    armed: bool,
    requested: bool,
}

impl OutputFrames {
    pub fn painting(&mut self, now: Instant, interval: Duration, full: bool) {
        if full {
            self.next = (self.pending || self.requested).then_some(now + interval);
            self.pending = false;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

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
