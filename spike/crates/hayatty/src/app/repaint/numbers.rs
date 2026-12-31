//! 背面のタブの進捗は、数値だけが進んだときに見出しの描き直しをまとめる。タブごとに間隔を
//! 空けても、更新の時刻がずれたタブの数だけ描くので、見出しの列全体で 1 つの間隔を使う。
use super::Headers;
use crate::app::sync_output::HOLD;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::app) struct Numbers {
    // 最後に描いた時刻から決まる、次に描いてよい時刻。
    next: Option<Instant>,
    waiting: Headers,
}

impl Numbers {
    // 入力の反響を描いた直後に見出しを描き始めると、反響が画面に出るのも遅れる。
    const AFTER_ECHO: Duration = Duration::from_millis(16);

    /// 数値の進んだ見出しを加え、いま描く分を返す。入力の反響を待っている間と、反響を描く
    /// 回には何も返さず、予約した起床に任せる。
    pub(in crate::app) fn advance(
        &mut self,
        changed: Headers,
        typing: bool,
        now: Instant,
    ) -> Headers {
        self.waiting.0 |= changed.0;
        if typing {
            Headers::default()
        } else {
            self.due(now)
        }
    }

    /// 期限を過ぎていれば、待たせている見出しを返す。
    pub(in crate::app) fn due(&mut self, now: Instant) -> Headers {
        if self.waiting.is_empty() || self.next.is_some_and(|next| now < next) {
            return Headers::default();
        }
        self.next = Some(now + HOLD);
        std::mem::take(&mut self.waiting)
    }

    /// 起床を予約できなかったときは、期限を待たずに描く。
    pub(in crate::app) fn flush(&mut self) -> Headers {
        std::mem::take(&mut self.waiting)
    }

    /// 待たせている見出しがあれば、次に起きるまでの時間を返す。
    pub(in crate::app) fn delay(&self, now: Instant) -> Option<Duration> {
        let left = self
            .next
            .map_or(Duration::ZERO, |next| next.saturating_duration_since(now));
        (!self.waiting.is_empty()).then(|| left.max(Self::AFTER_ECHO))
    }

    /// ほかの理由で描いた見出しには、待たせていた数値も出ている。
    pub(super) fn painted(&mut self, headers: Headers) {
        self.waiting.0 &= !headers.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::tests::{app, connect_output},
        shell::Output,
    };
    use std::sync::mpsc::Sender;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn slot(slot: usize) -> Headers {
        let mut headers = Headers::default();
        assert!(headers.mark(slot));
        headers
    }

    #[test]
    fn staggered_updates_share_one_deadline() {
        // 19 枚が 50 ms ごとに時刻をずらして 1 秒間送る。起床は期限どおりに届く。
        let start = Instant::now();
        let mut numbers = Numbers::default();
        let (mut paints, mut timer) = (0, None);
        let mut painted = [None; 19];
        for step in 0..380u32 {
            let now = start + MS(50) * step / 19;
            if timer.is_some_and(|at| at <= now) {
                let at = timer.take().unwrap();
                let due = numbers.due(at);
                paints += u32::from(!due.is_empty());
                for tab in due.ranges().flatten() {
                    painted[tab] = Some(at);
                }
            }
            let due = numbers.advance(slot(step as usize % 19), false, now);
            paints += u32::from(!due.is_empty());
            for tab in due.ranges().flatten() {
                painted[tab] = Some(now);
            }
            if timer.is_none() {
                timer = numbers.delay(now).map(|delay| now + delay);
            }
        }
        assert!((6..=8).contains(&paints), "{paints}");
        // 最後の更新の後も 1 回だけ描き、予約は残らない。
        let end = timer.expect("the last numbers need a timer");
        assert!(end <= start + MS(1000) + HOLD);
        for tab in numbers.due(end).ranges().flatten() {
            painted[tab] = Some(end);
        }
        assert!(painted.iter().all(|at| *at == Some(end)));
        assert_eq!(numbers.delay(end), None);
        assert!(numbers.due(end + HOLD * 2).is_empty());
    }

    #[test]
    fn the_echo_goes_first_and_the_numbers_still_follow() {
        let start = Instant::now();
        let mut numbers = Numbers::default();
        // キーを押し続けていても、起床は待たせたままにしない。
        assert!(numbers.advance(slot(3), true, start).is_empty());
        assert_eq!(numbers.delay(start), Some(Numbers::AFTER_ECHO));
        assert!(numbers.advance(slot(4), true, start + MS(8)).is_empty());
        let due = numbers.due(start + MS(16));
        assert_eq!(slots(due), [3, 4]);
        assert_eq!(numbers.delay(start + MS(16)), None);
        // 早く届いた起床は、残りの時間を数え直す。
        assert!(numbers.advance(slot(3), true, start + MS(20)).is_empty());
        assert!(numbers.due(start + MS(100)).is_empty());
        assert_eq!(numbers.delay(start + MS(100)), Some(MS(66)));
    }

    #[test]
    fn headers_painted_for_another_reason_do_not_wait() {
        let start = Instant::now();
        let mut numbers = Numbers::default();
        assert!(!numbers.advance(slot(0), false, start).is_empty());
        for tab in [1, 2] {
            assert!(numbers.advance(slot(tab), false, start).is_empty());
        }
        numbers.painted(slot(1));
        assert_eq!(slots(numbers.due(start + HOLD)), [2]);
        assert!(numbers.advance(slot(5), false, start + HOLD).is_empty());
        numbers.painted(slot(5));
        assert_eq!(numbers.delay(start + HOLD), None);
    }

    fn report(tx: &Sender<Output>, text: &str) {
        tx.send(Output::from_bytes(
            format!("\x1b]9;4;{text}\x07").as_bytes(),
        ))
        .unwrap();
    }

    fn slots(headers: Headers) -> Vec<usize> {
        headers.ranges().flatten().collect()
    }

    #[test]
    fn background_numbers_share_a_timer_and_leave_the_last_one_visible() {
        use hayatty_vt::Progress::Running;
        let mut a = app();
        let _fg = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let mut damage = super::super::OutputDamage::default();
        damage.presented(&mut a, 1.);
        // 進捗の表示と、続く最初の数値はすぐに描く。
        for text in ["1;0", "1;1"] {
            report(&bg, text);
            assert!(a.output_event(false, |_| panic!("scheduled for {text}")));
            assert_eq!(slots(a.headers), [0]);
            assert!(damage.rows(&a, 1.).unwrap().is_empty());
            damage.presented(&mut a, 1.);
        }
        a.numbers.next = Some(Instant::now() + MS(60_000));
        let mut scheduled = 0;
        for n in 0..1000 {
            report(&bg, &format!("1;{}", 2 + n % 90));
            assert!(!a.output_event(false, |_| {
                scheduled += 1;
                true
            }));
            assert!(a.headers.is_empty());
        }
        assert_eq!(scheduled, 1);
        report(&bg, "1;99");
        assert!(!a.output_event(false, |_| panic!("extra timer")));
        a.numbers.next = Some(Instant::now());
        assert!(a.output_event(true, |_| panic!("rescheduled after the last number")));
        assert_eq!(slots(a.headers), [0]);
        assert_eq!(a.spaces[0].tabs[0].progress(), Some(Running(99)));
        assert!(damage.rows(&a, 1.).unwrap().is_empty());
        damage.presented(&mut a, 1.);
        assert!(!a.output_event(false, |_| panic!("idle timer")));
        assert!(!a.output_event(true, |_| panic!("idle timer")));
    }

    #[test]
    fn a_change_of_state_never_waits_for_the_numbers() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let mut damage = super::super::OutputDamage::default();
        a.sync_output();
        damage.presented(&mut a, 1.);
        for state in ["2;14", "4;51", "3", "0"] {
            for text in ["1;1", "1;2"] {
                report(&bg, text);
                a.output_event(false, |_| true);
            }
            damage.presented(&mut a, 1.);
            a.numbers.next = Some(Instant::now() + MS(60_000));
            report(&bg, "1;3");
            assert!(!a.output_event(false, |_| true));
            report(&bg, state);
            assert!(a.output_event(false, |_| true), "{state}");
            assert_eq!(slots(a.headers), [0], "{state}");
            // 待たせていた数値も一緒に描いたので、もう 1 回は描かない。
            damage.presented(&mut a, 1.);
            a.numbers.next = Some(Instant::now());
            assert!(!a.output_event(true, |_| panic!("{state}")), "{state}");
        }
    }

    #[test]
    fn an_echo_is_painted_without_the_headers_of_other_tabs() {
        let mut a = app();
        let fg = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        report(&bg, "1;0");
        a.output_event(false, |_| true);
        let mut damage = super::super::OutputDamage::default();
        damage.presented(&mut a, 1.);
        assert!(!a.write("x"));
        // 反響を待つ間に届いた数値は描かない。
        report(&bg, "1;1");
        let mut delay = None;
        assert!(!a.output_event(false, |left| {
            delay = Some(left);
            true
        }));
        assert_eq!(delay, Some(Numbers::AFTER_ECHO));
        report(&bg, "1;2");
        fg.send(Output::from_bytes(b"x")).unwrap();
        assert!(a.output_event(false, |_| panic!("extra timer")));
        assert!(a.input_response);
        assert!(a.headers.is_empty());
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        damage.presented(&mut a, 1.);
        assert!(a.output_event(true, |_| panic!("rescheduled")));
        assert_eq!(slots(a.headers), [0]);
        assert!(damage.rows(&a, 1.).unwrap().is_empty());
    }

    #[test]
    fn numbers_that_cannot_be_seen_schedule_nothing() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        a.sync_output();
        for tx in [&bg, &other] {
            report(tx, "1;0");
        }
        a.output_event(false, |_| true);
        a.headers = Headers::default();
        a.numbers.next = Some(Instant::now() + MS(60_000));
        for n in 1..50 {
            report(&other, &format!("1;{n}"));
            assert!(!a.output_event(false, |_| panic!("another workspace")));
        }
        a.change_visibility(false);
        for n in 1..50 {
            report(&bg, &format!("1;{n}"));
            assert!(!a.output_event(false, |_| panic!("a hidden window")));
        }
        a.change_visibility(true);
        // 見えるようになったら全体を描く。切り替えた先のタブも、最後の値を持っている。
        a.select(1);
        assert_eq!(a.tab().progress(), Some(hayatty_vt::Progress::Running(49)));
    }

    #[test]
    fn without_a_timer_the_numbers_are_painted_at_once() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        report(&bg, "1;0");
        a.output_event(false, |_| true);
        a.headers = Headers::default();
        a.numbers.next = Some(Instant::now() + MS(60_000));
        report(&bg, "1;1");
        assert!(a.output_event(false, |_| false));
        assert_eq!(slots(a.headers), [0]);
        assert!(!a.output_event(false, |_| panic!("nothing is left")));
    }
}
