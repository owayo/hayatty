//! 描いてある画素と、いま必要なコマンドの印を比べる。
use super::{App, Slide};
use crate::app::marks;

#[derive(Default)]
pub(super) struct Guides {
    rows: Vec<u8>,
}

impl Guides {
    pub(super) fn presented(&mut self, app: &App) {
        let tab = app.tab();
        if !tab.shows_command_guides() {
            self.rows = Vec::new();
            return;
        }
        if self.rows.len() != tab.term.rows() {
            self.rows = Vec::with_capacity(tab.term.rows());
        }
        self.rows.clear();
        self.rows.extend(marks(app));
    }

    /// 印が変わった行を、上から順に返す。履歴への移動や折り返しの変化は、文字の変わらない行と
    /// コマンドの対応も変えるので、画素を移さなくても全部の行を比べる。
    pub(super) fn changed_rows(
        &self,
        app: &App,
        slide: Option<&Slide>,
    ) -> impl Iterator<Item = usize> {
        (!self.rows.is_empty() || app.tab().shows_command_guides())
            .then(|| marks(app))
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(move |(row, mark)| {
                let source = match slide {
                    Some(s) if s.target.contains(&row) => row.saturating_add_signed(-s.shift),
                    // 空いた行は印の有無にかかわらず描き直す。
                    Some(s) if s.area.contains(&row) => return None,
                    _ => row,
                };
                (self.rows.get(source).copied().unwrap_or_default() != mark).then_some(row)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Repaint;
    use super::*;
    use crate::app::tests::{BLOCK_LOOKUPS, app, connect_output};

    const RUN: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";

    #[test]
    fn running_command_scrolls_above_a_fixed_input_area() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let term = &mut a.tab_mut().term;
        term.feed(RUN);
        term.feed(b"\x1b[14;1Hspin");
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.);
        for _ in 0..3 {
            a.tab_mut().term.feed(
                b"\x1b[?2026h\x1b[1;12r\x1b[12;1H\r\nnext\x1b[m\x1b[r\x1b[14;1Hspin\x1b[K\x1b[?2026l",
            );
            let band = repaint.band(&a, 1.).unwrap();
            let mut rows = Vec::new();
            let slide = repaint.changes(&a, &band, None, |_| true, |r| rows.extend(r));
            assert_eq!(slide.unwrap().shift, -1);
            assert_eq!(rows, [0, 11, 12, 13]);
            repaint.presented(&mut a, 1.);
        }
    }

    #[test]
    fn moving_same_color_commands_erases_old_dots_and_adds_new_ones() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        t.feed(RUN);
        t.feed(b"one\r\ntwo\r\n\x1b]133;D;0\x07");
        t.feed(RUN);
        let mut guides = Guides::default();
        guides.presented(&a);
        for (target, shift, expected) in [(1..7, -1, [2, 3]), (2..8, 1, [3, 4])] {
            let slide = Slide {
                area: 1..8,
                target,
                shift,
            };
            assert!(guides.changed_rows(&a, Some(&slide)).eq(expected));
        }
    }

    #[test]
    fn a_wrap_cut_above_the_scroll_can_change_dots_below_it() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b[2;1H");
        t.feed(&vec![b'x'; t.cols() + 1]);
        t.feed(b"\x1b[11;1H");
        t.feed(RUN);
        let mut guides = Guides::default();
        guides.presented(&a);
        // 3 行目からのスクロールで 2 行目の折り返しが切れ、動かない
        // 11 行目のコマンドの先頭が 10 行目に移る。
        a.tab_mut().term.feed(b"\x1b[3;8r\x1b[T");
        let slide = Slide {
            area: 2..8,
            target: 3..8,
            shift: 1,
        };
        assert!(guides.changed_rows(&a, Some(&slide)).eq([9, 10]));
    }

    #[test]
    fn failure_color_and_selection_background_change_independently() {
        let mut a = app();
        a.tab_mut().term.feed(RUN);
        a.tab_mut().selected = Some(a.tab().term.commands()[0].prompt);
        let mut guides = Guides::default();
        guides.presented(&a);
        let slide = Slide {
            area: 2..6,
            target: 2..5,
            shift: -1,
        };
        a.tab_mut().term.feed(b"\x1b[9;1H\x1b]133;D;1\x07");
        // 選択したまま失敗したときは線の色だけが変わる。空いた行は常に別途描く。
        assert!(
            guides
                .changed_rows(&a, Some(&slide))
                .eq((0..5).chain(6..a.tab().term.rows()))
        );
        guides.presented(&a);
        a.tab_mut().selected = None;
        // 失敗色のまま背景が戻る。終了位置より下の行は変わらない。
        assert!(guides.changed_rows(&a, Some(&slide)).eq((0..5).chain(6..8)));
    }

    #[test]
    fn hidden_commands_need_neither_storage_nor_comparison() {
        let mut a = app();
        let mut guides = Guides::default();
        let hidden = |a: &App, guides: &mut Guides| {
            guides.presented(a);
            assert_eq!(guides.rows.capacity(), 0);
            BLOCK_LOOKUPS.set(0);
            assert_eq!(guides.changed_rows(a, None).next(), None);
            assert_eq!(BLOCK_LOOKUPS.get(), 0);
        };
        hidden(&a, &mut guides);
        a.tab_mut().term.feed(RUN);
        guides.presented(&a);
        assert_eq!(guides.rows.len(), a.tab().term.rows());
        assert_eq!(guides.changed_rows(&a, None).next(), None);
        a.tab_mut().term.feed(b"\x1b[?1049h");
        hidden(&a, &mut guides);
    }

    #[test]
    fn marks_change_without_a_scroll() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        t.feed(b"one\r\ntwo\r\nthree\r\n");
        t.feed(RUN);
        t.feed(b"out\r\n");
        let mut guides = Guides::default();
        guides.presented(&a);
        // 1 行目が折り返すと、文字の変わらない下のコマンドの先頭も 1 行下へ移る。
        let wrapped = format!("\x1b7\x1b[H{}\x1b8", "x".repeat(a.tab().term.cols() + 5));
        a.tab_mut().term.feed(wrapped.as_bytes());
        assert!(guides.changed_rows(&a, None).eq([3, 4]));
        guides.presented(&a);
        // 選んだコマンドの背景は、履歴の中でも変わる。
        for back in [0, 2] {
            a.tab_mut().term.feed(&b"out\r\n".repeat(20));
            a.scroll(false, back);
            assert_eq!(a.tab().history.rows.len(), back as usize);
            for selected in [Some(a.tab().term.commands()[0].prompt), None] {
                guides.presented(&a);
                assert_eq!(guides.changed_rows(&a, None).next(), None);
                a.tab_mut().selected = selected;
                assert!(guides.changed_rows(&a, None).eq(0..a.tab().term.rows()));
            }
        }
    }
}
