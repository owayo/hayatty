//! 入力カーソルの点滅。予約する起床は一つだけで、点滅させる理由がなければ予約しない。
use super::App;
use std::time::{Duration, Instant};

/// OS で選んだ点滅の速さと、放置したときに止めるまでの時間。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Caret {
    /// 点灯と消灯それぞれの長さ。None なら点滅しない。
    pub(crate) period: Option<Duration>,
    /// 入力も出力もないまま、点灯して止まるまでの長さ。None なら止めない。
    pub(crate) idle: Option<Duration>,
}

impl Caret {
    pub(crate) const PERIOD: Duration = Duration::from_millis(600);
    pub(crate) const IDLE: Duration = Duration::from_secs(15);
}

impl Default for Caret {
    fn default() -> Self {
        Self {
            period: Some(Self::PERIOD),
            idle: Some(Self::IDLE),
        }
    }
}

pub(super) struct Blink {
    pub(super) enabled: bool,
    /// 変換中の文字を OS が別のウィンドウに出す間は、`App::marked` が空のままになる。
    composing: bool,
    caret: Caret,
    since: Instant,
    target: Option<(usize, usize)>,
    armed: bool,
}

impl Blink {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            composing: false,
            caret: Caret::default(),
            since: Instant::now(),
            target: None,
            armed: false,
        }
    }

    pub(super) fn allowed(&self) -> bool {
        self.enabled && self.caret.period.is_some()
    }

    /// 入力か出力があった。予約済みの起床はそのまま使い、届いたときに残りを数え直す。
    pub(super) fn touch(&mut self) {
        self.since = Instant::now();
    }

    /// 点灯しているかと、次に切り替えるまでの時間。止まった後は None。
    fn phase(&self, now: Instant) -> (bool, Option<Duration>) {
        let Some(period) = self.caret.period.map(|period| period.as_nanos().max(1)) else {
            return (true, None);
        };
        let elapsed = now.saturating_duration_since(self.since).as_nanos();
        // 予約より少し早く届いた起床も次の区間に数え、短い予約をやり直さない。
        let turn = (elapsed + period / 16) / period;
        let last = self
            .caret
            .idle
            .map(|idle| idle.as_nanos().div_ceil(period).next_multiple_of(2));
        if last.is_some_and(|last| turn >= last) {
            return (true, None);
        }
        let next = (turn + 1) * period - elapsed;
        (
            turn.is_multiple_of(2),
            Some(Duration::from_nanos(next as u64)),
        )
    }

    fn update(
        &mut self,
        target: Option<(usize, usize)>,
        now: Instant,
        timer: bool,
        schedule: impl FnOnce(Duration) -> bool,
    ) -> Option<bool> {
        self.armed &= !timer;
        if self.target != target {
            self.target = target;
            self.since = now;
        }
        target?;
        let (lit, next) = self.phase(now);
        if !self.armed
            && let Some(delay) = next
        {
            self.armed = schedule(delay);
            // 点灯に戻す起床を予約できなければ、消さずに出しておく。
            return Some(lit || !self.armed);
        }
        Some(lit)
    }
}

impl App {
    /// OS の設定を読み直したときに呼ぶ。背面のタブの応答にも反映する。
    pub(crate) fn set_caret(&mut self, caret: Caret) {
        if self.blink.caret != caret {
            self.blink.caret = caret;
            self.refresh_cursor_blink();
        }
    }

    #[cfg(windows)]
    pub(crate) fn set_composing(&mut self, on: bool) {
        self.blink.composing = on;
    }

    /// 次に切り替える起床を予約している。
    #[cfg(windows)]
    pub(crate) fn blinking(&self) -> bool {
        self.blink.armed
    }

    pub(super) fn refresh_cursor_blink(&mut self) {
        let cursor_blink = self.blink.allowed();
        for tab in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            let config = hayatty_vt::ReplyConfig {
                cursor_blink,
                ..*tab.term.reply_config()
            };
            tab.term.set_reply_config(config);
        }
    }

    // 点滅させるタブ。None の間は予約せず、カーソルを本文と一緒に描く。
    fn blink_target(&self) -> Option<(usize, usize)> {
        if !self.focused
            || self.presentation.hidden
            || self.blink.composing
            || !self.marked.is_empty()
            || self.spaces.is_empty()
            || !self.terminal_input_active()
        {
            return None;
        }
        let tab = self.tab();
        (self.display_blinks()
            && self.display_cursor().1.is_some()
            && tab.history.rows.is_empty()
            && tab.shell.as_ref().is_some_and(|shell| !shell.is_log()))
        .then(|| (self.workspace().id, tab.id))
    }

    /// 点滅中なら、いま点灯しているかを返す。点滅させない場面では None。
    /// 予約した起床が届いたら `timer` を立てて呼ぶ。入力や出力のたびに呼んでも、
    /// 予約を増やしたり作り直したりしない。
    pub(crate) fn blink(
        &mut self,
        now: Instant,
        timer: bool,
        schedule: impl FnOnce(Duration) -> bool,
    ) -> Option<bool> {
        let target = self.blink_target();
        self.blink.update(target, now, timer, schedule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        LIST,
        tests::{app, connect_output},
    };
    use crate::shell::Output;

    const TAB: Option<(usize, usize)> = Some((1, 1));

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    // 予約した時刻に起こしながら、点灯の変化と起床の回数を記録する。
    fn run(blink: &mut Blink, start: Instant, end: Duration) -> (Vec<(Duration, bool)>, usize) {
        let mut changes = Vec::new();
        let mut wakes = 0;
        let mut now = start;
        let mut lit = true;
        let mut timer = false;
        loop {
            let mut next = None;
            let shown = blink
                .update(TAB, now, timer, |delay| {
                    next = Some(delay);
                    true
                })
                .unwrap();
            if shown != lit {
                lit = shown;
                changes.push((now - start, lit));
            }
            let Some(delay) = next else {
                return (changes, wakes);
            };
            now += delay;
            if now - start > end {
                return (changes, wakes);
            }
            wakes += 1;
            timer = true;
        }
    }

    #[test]
    fn one_wake_per_change_until_the_cursor_rests_lit() {
        let start = Instant::now();
        let mut blink = Blink::new(true);
        let (changes, wakes) = run(&mut blink, start, ms(60_000));
        assert_eq!(
            changes[..3],
            [(ms(600), false), (ms(1200), true), (ms(1800), false)]
        );
        assert_eq!(changes.last(), Some(&(ms(15_600), true)));
        assert_eq!((changes.len(), wakes), (26, 26));
        // 止まった後に呼び出しが続いても、新しい入力までは予約しない。
        for later in [ms(15_700), ms(60_000), ms(86_400_000)] {
            assert_eq!(
                blink.update(TAB, start + later, false, |_| panic!()),
                Some(true)
            );
        }
        blink.since = start + ms(90_000);
        let mut delay = None;
        let now = start + ms(90_001);
        assert_eq!(
            blink.update(TAB, now, false, |d| {
                delay = Some(d);
                true
            }),
            Some(true)
        );
        assert_eq!(delay, Some(ms(599)));
    }

    #[test]
    fn system_speeds_and_an_unlimited_blink_keep_whole_cycles() {
        let start = Instant::now();
        for (period, idle, changes) in [
            (530, Some(5000), 10),
            (200, Some(1), 2),
            (1200, Some(1200), 2),
            (1200, Some(1201), 2),
            (1200, Some(2401), 4),
            (600, None, 100),
        ] {
            let mut blink = Blink::new(true);
            blink.caret = Caret {
                period: Some(ms(period)),
                idle: idle.map(ms),
            };
            let (seen, wakes) = run(&mut blink, start, ms(60_000));
            assert_eq!((seen.len(), wakes), (changes, changes), "{period} {idle:?}");
            assert!(seen.last().unwrap().1, "{period} {idle:?}");
        }
    }

    #[test]
    fn typing_keeps_the_pending_wake_and_restarts_the_cycle() {
        let start = Instant::now();
        let mut blink = Blink::new(true);
        let mut booked = Vec::new();
        assert_eq!(
            blink.update(TAB, start, false, |d| {
                booked.push(d);
                true
            }),
            Some(true)
        );
        for n in 1..=5 {
            blink.since = start + ms(100 * n);
            assert_eq!(
                blink.update(TAB, blink.since, false, |_| panic!()),
                Some(true)
            );
        }
        // 最初の起床では消さず、最後のキーから数えた残りだけを予約し直す。
        let first = start + ms(600);
        assert_eq!(
            blink.update(TAB, first, true, |d| {
                booked.push(d);
                true
            }),
            Some(true)
        );
        let second = start + ms(1100);
        assert_eq!(
            blink.update(TAB, second, true, |d| {
                booked.push(d);
                true
            }),
            Some(false)
        );
        assert_eq!(booked, [ms(600), ms(500), ms(600)]);
        // 消えている間のキー入力は、起床を待たずに点灯へ戻す。
        blink.since = second + ms(40);
        assert_eq!(
            blink.update(TAB, blink.since, false, |_| panic!()),
            Some(true)
        );
    }

    #[test]
    fn early_late_and_missing_wakes_never_leave_the_cursor_dark() {
        let start = Instant::now();
        let mut blink = Blink::new(true);
        assert_eq!(blink.update(TAB, start, false, |_| true), Some(true));
        // 少し早い起床は次の区間とみなし、続けて予約しない。
        let mut next = None;
        let early = start + ms(598);
        assert_eq!(
            blink.update(TAB, early, true, |d| {
                next = Some(d);
                true
            }),
            Some(false)
        );
        assert_eq!(next, Some(ms(602)));
        // スリープなどで遅れても、抜けた区間をまとめて反転させない。
        let late = start + ms(6010);
        assert_eq!(
            blink.update(TAB, late, true, |d| {
                next = Some(d);
                true
            }),
            Some(true)
        );
        assert_eq!(next, Some(ms(590)));
        // 予約に失敗したら点灯したままにし、次に呼ばれたときに予約をやり直す。
        let dark = start + ms(6600);
        assert_eq!(blink.update(TAB, dark, true, |_| false), Some(true));
        assert_eq!(blink.update(TAB, dark, false, |_| true), Some(false));
        // 対象が外れた後に届いた予約は、次の予約を作らない。
        assert_eq!(blink.update(None, dark + ms(1), false, |_| panic!()), None);
        assert_eq!(blink.update(None, dark + ms(600), true, |_| panic!()), None);
        // 別のタブへ移ったら点灯から始める。
        let back = dark + ms(700);
        assert_eq!(
            blink.update(Some((1, 2)), back, false, |_| true),
            Some(true)
        );
    }

    #[test]
    fn only_a_focused_visible_prompt_books_a_wake() {
        let blinks = |a: &mut App| {
            let mut booked = false;
            let lit = a.blink(Instant::now(), true, |_| {
                booked = true;
                true
            });
            assert_eq!(lit.is_some(), booked);
            assert_ne!(lit, Some(false));
            booked
        };
        let mut a = app();
        assert!(!blinks(&mut a), "no shell");
        let _tx = connect_output(a.tab_mut());
        assert!(blinks(&mut a));

        a.set_focused(false);
        assert!(!blinks(&mut a), "focus");
        a.set_focused(true);
        a.change_visibility(false);
        assert!(!blinks(&mut a), "minimized or covered");
        a.change_visibility(true);
        a.marked = "へん".into();
        assert!(!blinks(&mut a), "marked text");
        a.marked.clear();
        a.blink.composing = true;
        assert!(!blinks(&mut a), "system composition window");
        a.blink.composing = false;
        assert!(blinks(&mut a));

        for (off, on) in [
            ("\x1b[?25l", "\x1b[?25h"),
            ("\x1b[2 q", "\x1b[1 q"),
            ("\x1b[4 q", "\x1b[?12h"),
            ("\x1b[6 q", "\x1b[0 q"),
        ] {
            a.tab_mut().term.feed(off.as_bytes());
            assert!(!blinks(&mut a), "{off:?}");
            a.tab_mut().term.feed(on.as_bytes());
            assert!(blinks(&mut a), "{on:?}");
        }

        a.toggle_history_search();
        assert!(!blinks(&mut a), "search");
        a.toggle_history_search();
        a.open_settings();
        assert!(!blinks(&mut a), "settings");
        a.settings = false;
        a.context(50, LIST + 20);
        assert!(a.menu.is_some() && !blinks(&mut a), "menu");
        a.menu = None;
        a.tab_mut().term.feed(&b"line\r\n".repeat(60));
        a.scroll(false, 3);
        assert!(!blinks(&mut a), "history");
        a.scroll(false, -3);
        assert!(blinks(&mut a));

        a.set_caret(Caret {
            period: None,
            idle: None,
        });
        assert!(!blinks(&mut a), "system preference");
        a.set_caret(Caret::default());
        assert!(blinks(&mut a));
        a.blink.enabled = false;
        a.refresh_cursor_blink();
        assert!(!blinks(&mut a), "setting");
    }

    #[test]
    fn a_filter_and_a_log_never_blink() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(
            b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07first",
        ))
        .unwrap();
        a.handle_wake();
        assert!(a.blink(Instant::now(), false, |_| true).is_some());
        a.toggle_filter();
        assert!(a.filtering());
        assert!(a.blink(Instant::now(), true, |_| panic!()).is_none());
    }

    #[test]
    fn input_and_visible_output_light_the_cursor_again() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let dark = |a: &mut App| {
            a.blink.since = Instant::now() - ms(700);
            assert_eq!(a.blink(Instant::now(), true, |_| true), Some(false));
        };
        assert_eq!(a.blink(Instant::now(), false, |_| true), Some(true));
        dark(&mut a);
        a.write(b"x");
        assert_eq!(a.blink(Instant::now(), false, |_| panic!()), Some(true));
        dark(&mut a);
        tx.send(Output::from_bytes(b"x")).unwrap();
        assert!(a.handle_wake());
        assert_eq!(a.blink(Instant::now(), false, |_| panic!()), Some(true));
        // 画面を変えない出力では、周期を数え直さない。
        a.tab_mut().term.feed(&b"line\r\n".repeat(60));
        a.scroll(false, 3);
        let since = Instant::now() - ms(700);
        a.blink.since = since;
        tx.send(Output::from_bytes(b"below the page")).unwrap();
        assert!(!a.handle_wake());
        assert_eq!(a.blink.since, since);
    }

    #[test]
    fn a_held_frame_blinks_as_it_was_captured() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"done\x1b[?2026h\x1b[2 q"))
            .unwrap();
        a.handle_wake();
        assert!(a.holding_frame() && !a.tab().term.cursor_blinks());
        assert!(a.blink(Instant::now(), false, |_| true).is_some());
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        a.handle_wake();
        assert!(!a.holding_frame());
        assert!(a.blink(Instant::now(), true, |_| panic!()).is_none());
    }
}
