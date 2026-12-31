//! 幅に合わせて省略した名前。同じ名前を同じ幅で描き直すときは、文字の幅を測らない。

use super::recent::Recent;

/// 広いウィンドウに並ぶタブとワークスペースの数。
const MAX_NAMES: usize = 64;
/// 端末から届くタブ名の上限の 2 倍。長すぎる名前は残さず、描くたびに測る。
const MAX_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NameFit {
    Whole,
    /// 先頭からこのバイト数までを残し、「…」を付ける。
    Cut(usize),
    /// 「…」も入らない。
    Hidden,
}

struct Name {
    text: Box<str>,
    width: i32,
    fit: NameFit,
}

/// 省略した位置の表。文字の幅が変わる書体や倍率ごとに作り直す。
#[derive(Default)]
pub(crate) struct NameFits(Recent<Name>);

impl NameFits {
    pub(super) fn get(&mut self, text: &str, width: i32) -> Option<NameFit> {
        self.0
            .find(|n| n.width == width && *n.text == *text)
            .map(|n| n.fit)
    }

    pub(super) fn insert(&mut self, text: &str, width: i32, fit: NameFit) {
        if text.len() <= MAX_BYTES {
            let text = text.into();
            self.0.push(Name { text, width, fit }, MAX_NAMES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            BAR,
            tests::{app, connect_output},
        },
        paint::{Canvas, Font, NameBuffer, UiIcon, headers},
    };
    use std::cell::Cell;

    #[derive(Default)]
    struct Strip {
        fits: Option<NameFits>,
        /// 測った回数。
        measured: Cell<usize>,
        wide: bool,
        names: Vec<(i32, String)>,
        separators: Vec<i32>,
    }

    impl Canvas for Strip {
        fn name_fits(&mut self) -> Option<&mut NameFits> {
            self.fits.as_mut()
        }
        fn text(&mut self, x: i32, _: i32, font: Font, _: u32, text: &str) {
            if font == Font::Body {
                self.names.push((x, text.into()));
            }
        }
        fn text_width(&self, _: Font, text: &str) -> i32 {
            self.measured.set(self.measured.get() + 1);
            let advance = if self.wide { 14 } else { 7 };
            text.chars()
                .map(|c| if c.is_ascii() { advance } else { 2 * advance })
                .sum()
        }
        fn rect(&mut self, x: i32, y: i32, w: i32, _: i32, _: i32, _: u32) {
            if (y, w) == (BAR + 10, 1) {
                self.separators.push(x);
            }
        }
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
    }

    impl Strip {
        fn new() -> Self {
            Self {
                fits: Some(NameFits::default()),
                ..Default::default()
            }
        }

        /// 見出しを描き、名前と境界と、測った回数を返す。
        fn draw(&mut self, a: &crate::app::App) -> (Vec<(i32, String)>, Vec<i32>, usize) {
            self.measured.set(0);
            headers(a, self, 0..a.workspace().tabs.len());
            (
                std::mem::take(&mut self.names),
                std::mem::take(&mut self.separators),
                self.measured.get(),
            )
        }
    }

    #[test]
    fn unchanged_tab_names_are_not_measured_again() {
        let mut a = app();
        let tabs = a.workspace().tabs.len();
        assert!(tabs >= 2);
        let long = format!("作業用🧪👨‍👩‍👧‍👦{}末尾0", "長いタイトルの確認e\u{301}".repeat(8));
        a.spaces[0].tabs[0].custom_name = Some(long.clone());
        let mut strip = Strip::new();
        let (names, separators, measured) = strip.draw(&a);
        assert!(measured > tabs, "{measured}");
        assert!(names[0].1.ends_with('…') && long.starts_with(names[0].1.trim_end_matches('…')));
        // 表を持たない描画先と同じ文字を、測り直さずに描く。
        let fresh = |a: &_, wide| {
            let mut strip = Strip {
                wide,
                ..Default::default()
            };
            strip.draw(a)
        };
        assert_eq!(fresh(&a, false).0, names);
        for _ in 0..2 {
            assert_eq!(strip.draw(&a), (names.clone(), separators.clone(), 0));
        }

        // 名前が変わったタブだけを測り、境界は動かさない。
        a.spaces[0].tabs[1].custom_name = Some("title 2".into());
        let (changed, edges, measured) = strip.draw(&a);
        assert_eq!(measured, 1);
        assert_eq!(changed[0], names[0]);
        assert_eq!(changed[1].1, "title 2");
        assert_eq!(edges, separators);

        // 幅が変わると測り直し、元の幅へ戻すと残した結果を使う。
        let width = a.width;
        a.resize(700, a.height);
        let (narrow, _, measured) = strip.draw(&a);
        assert!(measured > 0);
        assert_eq!(fresh(&a, false).0, narrow);
        assert!(narrow[0].1.len() < names[0].1.len());
        a.resize(width, a.height);
        assert_eq!(strip.draw(&a), (changed, separators, 0));

        // 書体や倍率が変わると、表ごと新しくする。
        strip.fits = Some(NameFits::default());
        strip.wide = true;
        assert_eq!(strip.draw(&a).0, fresh(&a, true).0);
    }

    #[test]
    fn a_stream_of_titles_keeps_a_bounded_table_and_the_other_names() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let active = a.workspace().active;
        a.tab_mut().custom_name = None;
        let mut strip = Strip::new();
        strip.draw(&a);
        for i in 0..3 * MAX_NAMES {
            let title = format!("\x1b]2;work {i} {}\x07", "日本語".repeat(20));
            a.tab_mut().term.feed(title.as_bytes());
            let (names, _, measured) = strip.draw(&a);
            assert!(names[active].1.starts_with("work"));
            // 変わった名前の二分探索だけ。
            assert!((1..=12).contains(&measured), "{i}: {measured}");
            assert_eq!(strip.draw(&a).2, 0);
            assert!(strip.fits.as_ref().unwrap().0.len() <= MAX_NAMES);
        }
        let mut buffer = NameBuffer::default();
        let text = "a".repeat(MAX_BYTES + 1);
        for _ in 0..2 {
            strip.measured.set(0);
            assert!(buffer.fit_name(&mut strip, &text, 70).ends_with('…'));
            assert!(strip.measured.get() > 1);
        }
        for (width, expected) in [(0, ""), (14, "…"), (21, "a…"), (7 * 513, text.as_str())] {
            assert_eq!(buffer.fit_name(&mut strip, &text, width), expected);
        }
    }
}
