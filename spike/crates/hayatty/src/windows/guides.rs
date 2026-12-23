//! スクロールで移す画素と、移動後の行に必要なコマンドの印を比べる。
use super::{App, Slide, Target};

// paint::terminal_rows と同じ条件。失敗色の線でも選択背景は独立して変わる。
const LINE: u8 = 1;
const FAILED: u8 = 2;
const SELECTED: u8 = 4;
const DOTS: u8 = 8;

fn marks(app: &App) -> impl Iterator<Item = u8> {
    let selected = app.tab().selected;
    let mut previous = None;
    app.visible_blocks().enumerate().map(move |(row, block)| {
        let Some(block) = block else {
            previous = None;
            return 0;
        };
        let mut mark = LINE;
        if block.status.is_some_and(|s| s != 0) {
            mark |= FAILED;
        }
        if selected == Some(block.prompt) {
            mark |= SELECTED;
        }
        if previous.replace(block.prompt) != Some(block.prompt)
            || matches!(app.hover, Target::More(r) if r == row)
        {
            mark |= DOTS;
        }
        mark
    })
}

#[derive(Default)]
pub(super) struct Guides {
    rows: Vec<u8>,
}

impl Guides {
    pub(super) fn presented(&mut self, app: &App) {
        let tab = app.tab();
        if !tab.shows_command_guides() || !tab.history.rows.is_empty() || app.holding_frame() {
            self.rows = Vec::new();
            return;
        }
        if self.rows.len() != tab.term.rows() {
            self.rows = Vec::with_capacity(tab.term.rows());
        }
        self.rows.clear();
        self.rows.extend(marks(app));
    }

    pub(super) fn changed_rows(
        &self,
        app: &App,
        slide: Option<&Slide>,
    ) -> impl Iterator<Item = usize> {
        slide
            .filter(|_| !self.rows.is_empty() || app.tab().shows_command_guides())
            .into_iter()
            .flat_map(move |slide| {
                marks(app).enumerate().filter_map(move |(row, mark)| {
                    // 履歴への移動や折り返しの変化は、固定行とコマンドの対応も変える。
                    let source = if slide.target.contains(&row) {
                        row.saturating_add_signed(-slide.shift)
                    } else if slide.area.contains(&row) {
                        // 空いた行は印の有無にかかわらず描き直す。
                        return None;
                    } else {
                        row
                    };
                    (self.rows.get(source).copied().unwrap_or_default() != mark).then_some(row)
                })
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
            let slide = repaint.changes(&a, 1., &band, None, |_| true, |r| rows.extend(r));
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
    fn hidden_commands_need_no_storage_and_stationary_rows_need_no_comparison() {
        let mut a = app();
        let mut guides = Guides::default();
        guides.presented(&a);
        assert_eq!(guides.rows.capacity(), 0);
        a.tab_mut().term.feed(RUN);
        guides.presented(&a);
        assert_eq!(guides.rows.len(), a.tab().term.rows());
        BLOCK_LOOKUPS.set(0);
        assert_eq!(guides.changed_rows(&a, None).next(), None);
        assert_eq!(BLOCK_LOOKUPS.get(), 0);
        a.tab_mut().term.feed(b"\x1b[?1049h");
        guides.presented(&a);
        assert_eq!(guides.rows.capacity(), 0);
    }
}
