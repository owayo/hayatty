//! Pace continuous PTY output, but let a visible input response through.
use super::*;
use hayatty_pty::OwnedHandle;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};

pub(super) const TIMER: usize = SYNC_TIMER + 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Request {
    Output,
    Input,
    FollowUp,
    Timer,
}

pub(super) struct Frames {
    monitor: HMONITOR,
    interval: Duration,
    last: Option<Instant>,
    deadline: Option<Instant>,
    requested: bool,
    remaining: u8,
    next_follow_up: Option<Instant>,
    fast: bool,
    timer: Option<OwnedHandle>,
}

impl Frames {
    pub(super) fn new() -> Self {
        Self {
            monitor: null_mut(),
            interval: Duration::ZERO,
            last: None,
            deadline: None,
            requested: false,
            remaining: 0,
            next_follow_up: None,
            fast: false,
            timer: None,
        }
    }

    pub(super) fn display_changed(&mut self, hwnd: HWND, force: bool) {
        if force || self.monitor != unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) } {
            self.interval = Duration::ZERO;
        }
    }

    pub(super) fn reset(&mut self, hwnd: HWND) {
        self.cancel(hwnd);
        self.last = None;
        self.requested = false;
        self.remaining = 0;
        self.next_follow_up = None;
    }

    /// 出力の描画を期限まで待たせている。
    pub(super) fn waiting(&self) -> bool {
        self.deadline.is_some()
    }

    /// 出力の描画を要求してある。
    pub(super) fn requested(&self) -> bool {
        self.requested
    }

    /// 出力の描画を要求したか、期限まで待たせている。
    pub(super) fn pending(&self) -> bool {
        self.requested || self.waiting()
    }

    /// 期限を待つのをやめる。待っていた出力は、呼び出し側が無効にしておく。
    pub(super) fn cancel(&mut self, hwnd: HWND) {
        self.timer = None;
        self.fast = false;
        if self.deadline.take().is_some() {
            unsafe { KillTimer(hwnd, TIMER) };
        }
    }

    // The window thread owns this auto-reset timer for the entire wait.
    pub(super) fn wait_handle(&self) -> Option<HANDLE> {
        self.timer.as_ref().map(OwnedHandle::as_raw)
    }

    fn schedule(
        &mut self,
        now: Instant,
        delay: Duration,
        follow: bool,
        precision_timer: impl FnOnce(Duration) -> Option<OwnedHandle>,
    ) {
        self.deadline = Some(now + delay);
        // Only input follow-ups may bypass the display interval. Ordinary
        // frames need the same precision, but the one-second retry does not.
        self.fast = follow;
        if delay <= self.interval {
            self.timer = precision_timer(delay);
        }
    }

    fn precision_timer(delay: Duration) -> Option<OwnedHandle> {
        // SAFETY: unnamed, non-inheritable handle, no callback. SetTimer
        // remains armed for nested window loops and unsupported systems.
        unsafe {
            let due = -(delay.as_nanos().div_ceil(100) as i64);
            OwnedHandle::from_raw(CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            ))
            .filter(|timer| SetWaitableTimer(timer.as_raw(), &due, 0, None, null(), 0) != 0)
        }
    }

    pub(super) fn painted(&mut self, end: Instant) {
        if let Some(start) = self.last {
            self.next_follow_up = Some(end + (end - start).max(Duration::from_millis(1)));
        }
    }

    pub(super) fn painting(&mut self, hwnd: HWND) {
        self.cancel(hwnd);
        self.last = Some(Instant::now());
        self.requested = false;
    }

    // None keeps the current timer. Zero replaces it with a paint request.
    fn delay(
        &self,
        now: Instant,
        request: Request,
        covered: impl FnOnce() -> bool,
    ) -> Option<Duration> {
        let pending = self.deadline.is_some_and(|due| now < due);
        let follow = request == Request::FollowUp && self.remaining > 0;
        if request != Request::Input && self.fast && pending {
            return None;
        }
        if request != Request::Input && !follow && !self.fast {
            // Reposted DATA can arrive before WM_TIMER. Never postpone the deadline.
            if pending {
                return None;
            }
            if let Some(last) = self.last
                && now < last + self.interval
            {
                return Some(last + self.interval - now);
            }
        }
        if covered() {
            // DWM may uncover the window without sending it a paint message.
            return (!pending).then_some(Duration::from_secs(1));
        }
        if follow
            && !self.fast
            && let Some(next) = self.next_follow_up
        {
            if pending && self.deadline.is_some_and(|due| due <= next) {
                return None;
            }
            return Some(next.saturating_duration_since(now).min(self.interval));
        }
        Some(Duration::ZERO)
    }

    pub(super) fn request(
        &mut self,
        hwnd: HWND,
        request: Request,
        invalidate: impl FnOnce() -> bool,
    ) {
        if request == Request::Timer && self.deadline.is_none() {
            return;
        }
        if request == Request::Input {
            self.remaining = 3;
        }
        if self.requested {
            // Output may have touched additional rows before WM_PAINT arrived.
            invalidate();
            return;
        }
        let now = Instant::now();
        if self.interval.is_zero() {
            self.monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            self.interval = refresh_interval(self.monitor);
        }
        let Some(delay) = self.delay(now, request, || covered(hwnd)) else {
            return;
        };
        let follow = request == Request::FollowUp
            && self.remaining > 0
            && !self.fast
            && delay <= self.interval;
        if follow {
            self.remaining -= 1;
        }
        self.cancel(hwnd);
        // SAFETY: both timer IDs are local to this window. No callback or
        // pointer is retained. A failed timer must not lose the last frame.
        unsafe {
            if !delay.is_zero()
                && SetTimer(
                    hwnd,
                    TIMER,
                    delay.as_nanos().div_ceil(1_000_000) as u32,
                    None,
                ) != 0
            {
                self.schedule(now, delay, follow, Self::precision_timer);
            } else {
                self.requested = invalidate();
                if !self.requested {
                    // 見た目の変わらない出力が続いても、調べるのは更新周期ごとに 1 回にする。
                    self.last = Some(now);
                }
            }
        }
    }
}

fn refresh_interval(monitor: HMONITOR) -> Duration {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: both output structures include the sizes expected by Win32.
    let hz = unsafe {
        if GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0
            && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
            && mode.dmDisplayFrequency > 1
        {
            mode.dmDisplayFrequency
        } else {
            60
        }
    };
    Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(hz)))
}

fn cloaked(hwnd: HWND) -> bool {
    let mut flags = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut flags as *mut u32).cast(),
            size_of::<u32>() as u32,
        ) >= 0
            && flags != 0
    }
}

struct Region(HRGN);
impl Region {
    fn subtract(&self, mask: &Region, rect: RECT) -> bool {
        unsafe {
            SetRectRgn(mask.0, rect.left, rect.top, rect.right, rect.bottom) != 0
                && CombineRgn(self.0, self.0, mask.0, RGN_DIFF) == NULLREGION
        }
    }
}
impl Drop for Region {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

fn covered(hwnd: HWND) -> bool {
    // SAFETY: only query window geometry. Regions are local to this check.
    // If z-order changes during traversal or a query fails, prefer drawing.
    unsafe {
        if IsIconic(hwnd) != 0 || cloaked(hwnd) {
            return true;
        }
        let mut above = GetWindow(hwnd, GW_HWNDPREV);
        if above.is_null() {
            return false;
        }
        let mut client = RECT::default();
        let mut origin = POINT::default();
        if GetClientRect(hwnd, &mut client) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
            return false;
        }
        OffsetRect(&mut client, origin.x, origin.y);
        let remaining = Region(CreateRectRgnIndirect(&client));
        let mask = Region(CreateRectRgn(0, 0, 0, 0));
        if remaining.0.is_null() || mask.0.is_null() {
            return false;
        }
        for _ in 0..256 {
            if above.is_null() || above == hwnd {
                break;
            }
            let other = above;
            above = GetWindow(other, GW_HWNDPREV);
            let mut rect = RECT::default();
            if IsWindowVisible(other) == 0
                || IsIconic(other) != 0
                || GetWindowLongW(other, GWL_EXSTYLE) as u32
                    & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP)
                    != 0
                || DwmGetWindowAttribute(
                    other,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&mut rect as *mut RECT).cast(),
                    size_of::<RECT>() as u32,
                ) < 0
                || RectInRegion(remaining.0, &rect) == 0
                || cloaked(other)
            {
                continue;
            }
            // Ignore custom shapes rather than treating their holes as opaque.
            if GetWindowRgn(other, mask.0) == 0 && remaining.subtract(&mask, rect) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_visible_column_still_needs_painting() {
        let client = Region(unsafe { CreateRectRgn(-50, 0, 50, 100) });
        let mask = Region(unsafe { CreateRectRgn(0, 0, 0, 0) });
        let rect = |left, right| RECT {
            left,
            top: 0,
            right,
            bottom: 100,
        };
        assert!(!client.subtract(&mask, rect(-100, 0)));
        assert!(!client.subtract(&mask, rect(1, 60)));
        assert!(client.subtract(&mask, rect(0, 1)));
    }

    #[test]
    fn only_visible_input_can_preempt_the_display_interval_or_an_armed_timer() {
        let mut frames = Frames::new();
        let start = Instant::now();
        frames.interval = Duration::from_millis(17);
        frames.last = Some(start);
        let now = start + Duration::from_millis(2);
        assert_eq!(
            frames.delay(now, Request::Output, || panic!()),
            Some(Duration::from_millis(15))
        );
        assert_eq!(
            frames.delay(now, Request::Input, || false),
            Some(Duration::ZERO)
        );
        assert_eq!(
            frames.delay(now, Request::Input, || true),
            Some(Duration::from_secs(1))
        );

        let due = start + frames.interval;
        frames.deadline = Some(due);
        assert_eq!(frames.delay(now, Request::Output, || panic!()), None);
        assert_eq!(frames.delay(now, Request::Timer, || panic!()), None);
        assert_eq!(frames.delay(now, Request::Input, || true), None);
        assert_eq!(
            frames.delay(now, Request::Input, || false),
            Some(Duration::ZERO)
        );
        assert_eq!(
            frames.delay(due, Request::Timer, || false),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn ordinary_output_uses_a_precise_frame_deadline_without_input_priority() {
        let start = Instant::now();
        for hz in [59, 120, 144] {
            let interval = Duration::from_nanos(1_000_000_000u64.div_ceil(hz));
            let mut frames = Frames {
                interval,
                last: Some(start),
                remaining: 3,
                ..Frames::new()
            };
            // A 60 Hz producer on a 59 Hz display posts just before the deadline.
            let now = start + Duration::from_nanos(1_000_000_000 / (hz + 1));
            let due = start + interval;
            let delay = frames.delay(now, Request::Output, || panic!()).unwrap();
            let mut precision = None;
            frames.schedule(now, delay, false, |wait| {
                precision = Some(wait);
                None // Unsupported timer. WM_TIMER must still service the deadline.
            });
            assert_eq!(precision, Some(due - now));
            assert_eq!(frames.deadline, Some(due));
            assert!(!frames.fast);
            assert_eq!(frames.delay(now, Request::Output, || panic!()), None);
            assert_eq!(frames.delay(now, Request::Timer, || panic!()), None);
            assert_eq!(
                frames.delay(now, Request::Input, || false),
                Some(Duration::ZERO)
            );
            assert_eq!(
                frames.delay(due, Request::Timer, || false),
                Some(Duration::ZERO)
            );

            // If we moved to a slower monitor, the old timer must not paint early.
            frames.interval = interval * 2;
            assert_eq!(
                frames.delay(due, Request::Timer, || panic!()),
                Some(interval)
            );
        }
    }

    #[test]
    fn a_covered_window_retries_only_on_the_window_timer() {
        let now = Instant::now();
        let mut frames = Frames {
            interval: Duration::from_millis(17),
            ..Frames::new()
        };
        let delay = frames.delay(now, Request::Output, || true).unwrap();
        frames.schedule(now, delay, false, |_| panic!());
        assert_eq!(frames.deadline, Some(now + Duration::from_secs(1)));
        assert!(!frames.fast);
    }

    #[test]
    fn short_follow_ups_share_one_deadline_then_revert_to_the_display_interval() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut frames = Frames {
            last: Some(start),
            remaining: 3,
            interval: ms(17),
            ..Frames::new()
        };
        frames.painted(start + ms(2));
        let now = start + ms(3);
        let delay = frames.delay(now, Request::FollowUp, || false).unwrap();
        assert_eq!(delay, ms(1));
        frames.schedule(now, delay, true, |_| None);
        assert!(frames.fast);
        assert_eq!(frames.deadline, Some(start + ms(4)));
        for request in [Request::FollowUp, Request::Output, Request::Timer] {
            assert_eq!(frames.delay(now, request, || panic!()), None);
        }
        assert_eq!(
            frames.delay(start + ms(4), Request::Timer, || false),
            Some(Duration::ZERO)
        );
        assert_eq!(
            frames.delay(now, Request::Input, || false),
            Some(Duration::ZERO)
        );
        frames.fast = false;
        frames.deadline = None;
        frames.remaining = 0;
        assert_eq!(
            frames.delay(now, Request::FollowUp, || panic!()),
            Some(ms(14))
        );
    }

    #[test]
    fn a_stale_timer_does_not_repeat_an_already_requested_input_paint() {
        let mut frames = Frames::new();
        frames.requested = true;
        let mut updates = 0;
        frames.request(null_mut(), Request::Input, || {
            updates += 1;
            true
        });
        assert_eq!(updates, 1);
        frames.request(null_mut(), Request::Timer, || panic!());
        assert!(frames.requested);
        assert!(frames.deadline.is_none());
    }

    #[test]
    fn output_that_changes_nothing_is_checked_once_per_frame() {
        let mut frames = Frames {
            // Long enough that a slow machine cannot reach the next frame.
            interval: Duration::from_secs(3600),
            ..Frames::new()
        };
        frames.request(null_mut(), Request::Output, || false);
        assert!(!frames.pending());
        frames.request(null_mut(), Request::Output, || panic!("checked again"));
        assert!(frames.waiting() && !frames.requested());
        // A response to a key is still checked at once.
        let mut checked = false;
        frames.request(null_mut(), Request::Input, || {
            checked = true;
            true
        });
        assert!(checked && frames.requested() && !frames.waiting());
    }

    #[test]
    fn first_echo_is_immediate_and_continuous_output_is_paced() {
        let start = Instant::now();
        for hz in [59, 60, 144] {
            let mut frames = Frames {
                monitor: null_mut(),
                interval: Duration::from_nanos(1_000_000_000u64.div_ceil(hz)),
                ..Frames::new()
            };
            let mut count = 0;
            for tick in 0..10_000 {
                let now = start + Duration::from_micros(tick * 100);
                if frames.delay(now, Request::Output, || false) == Some(Duration::ZERO) {
                    frames.last = Some(now);
                    count += 1;
                }
                if tick == 0 {
                    assert_eq!(count, 1);
                }
            }
            assert!(count <= hz && count >= hz - 2);
            let later = start + Duration::from_secs(2);
            assert_eq!(
                frames.delay(later, Request::Output, || true),
                Some(Duration::from_secs(1))
            );
            assert_eq!(
                frames.delay(later, Request::Output, || false),
                Some(Duration::ZERO)
            );
        }
    }
}
