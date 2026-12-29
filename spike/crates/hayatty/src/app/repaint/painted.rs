//! 最後に描いた行の中身。1 行を変えるために全部の行を消して書き直すアプリで、見た目の
//! 変わらない行を描かずに済ませる。
use crate::app::App;
use hayatty_vt::{Cell, row::RowExtra};

/// 覚える量の上限。収まらない行は覚えず、変更の印が付けば描く。
const MAX_BYTES: usize = 1024 * 1024;

struct Row {
    /// 使っている分だけ。右側の書かれていないセルは含めない。
    cells: Vec<Cell>,
    extra: Option<Box<RowExtra>>,
}

impl Row {
    fn bytes(&self) -> usize {
        let extra = self.extra.as_ref().map_or(0, |extra| extra.stored_bytes());
        self.cells.capacity() * size_of::<Cell>() + extra
    }
}

#[derive(Default)]
pub(in crate::app) struct PaintedRows {
    /// 端末の行の番号ごと。スクロールで画素を移すと、番号も画素と一緒に動く。
    rows: Vec<Option<Row>>,
    /// セルにある書式の番号が、どの表を指すか。
    styles: u64,
    bytes: usize,
}

/// 描画で使うセルと、結合文字の表。
fn contents(app: &App, index: usize, row: usize) -> (&[Cell], Option<&RowExtra>) {
    let (cells, used, extra) = app.pane_row(index, row);
    (&cells[..used.min(cells.len())], extra)
}

impl PaintedRows {
    /// 表示中の行が、最後に描いたときと同じに見える。覚えていない行では偽を返す。
    pub(in crate::app) fn matches(&self, app: &App, index: usize, row: usize) -> bool {
        let id = usize::from(app.pane_row_id(index, row));
        let Some(Some(painted)) = self.rows.get(id) else {
            return false;
        };
        let (cells, extra) = contents(app, index, row);
        let (old, old_extra) = (&painted.cells, painted.extra.as_deref());
        if self.styles != app.pane_style_generation(index) || old.len() != cells.len() {
            return false;
        }
        if old_extra == extra {
            return old == cells;
        }
        // 消さずに同じ結合文字を重ねて書くと、文字列は同じでも表の中の番号が変わる。
        old.iter()
            .zip(cells)
            .all(|(a, b)| match (old_extra, extra) {
                (Some(old), Some(new)) if a.is_cluster() && b.is_cluster() => {
                    a.with_cluster(0) == b.with_cluster(0)
                        && old.cluster(a.codepoint()) == new.cluster(b.codepoint())
                }
                _ => a == b && !a.is_cluster(),
            })
    }

    /// 描き終えた行を覚える。ほかの行は、前に描いたときの中身のまま残す。
    pub(super) fn record(&mut self, app: &App, rows: impl Iterator<Item = usize>) {
        self.record_rows(app, app.workspace().active, rows, None);
    }

    /// 分割時もウィンドウ全体で上限を守る。表示位置が同じなら変更の印のある行だけを調べる。
    pub(in crate::app) fn record_pane(&mut self, app: &App, index: usize, panes: usize) {
        let count = app.workspace().tabs[index].term.rows();
        self.record_rows(app, index, 0..count, Some(panes));
    }

    fn record_rows(
        &mut self,
        app: &App,
        index: usize,
        rows: impl Iterator<Item = usize>,
        panes: Option<usize>,
    ) {
        let count = app.workspace().tabs[index].term.rows();
        let styles = app.pane_style_generation(index);
        let limit = MAX_BYTES / panes.unwrap_or(1);
        if count * size_of::<Option<Row>>() > limit {
            *self = Self::default();
            return;
        }
        let fresh = self.rows.len() != count || self.styles != styles;
        if fresh {
            *self = Self {
                rows: std::iter::repeat_with(|| None).take(count).collect(),
                styles,
                bytes: count * size_of::<Option<Row>>(),
            };
        }
        for row in rows {
            if panes.is_some()
                && !fresh
                && (!app.pane_dirty(index, row) || self.matches(app, index, row))
            {
                continue;
            }
            let (cells, extra) = contents(app, index, row);
            let slot = &mut self.rows[usize::from(app.pane_row_id(index, row))];
            let old = slot.take();
            self.bytes -= old.as_ref().map_or(0, Row::bytes);
            // 続けて描く行のたびに確保しないように、前の領域を使い回す。
            let mut copy = old.map_or_else(Vec::new, |row| row.cells);
            // 結合文字の表は大きくなり得る。写す前に確かめる。
            let needed = copy.capacity().max(cells.len()) * size_of::<Cell>()
                + extra.map_or(0, RowExtra::stored_bytes);
            if self.bytes + needed > limit {
                continue;
            }
            copy.clear();
            copy.reserve_exact(cells.len());
            copy.extend_from_slice(cells);
            let row = Row {
                cells: copy,
                extra: extra.map(|extra| Box::new(extra.clone())),
            };
            self.bytes += row.bytes();
            *slot = Some(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::OutputDamage;
    use super::*;
    use crate::app::tests::{agent_lines, app, connect_output, grid, rewrites};
    use crate::shell::Output;
    use hayatty_vt::Terminal;

    fn feed(a: &mut App, text: &str) {
        a.tab_mut().term.feed(text.as_bytes());
    }

    /// `rows` 行に、番号の付いた行を書く。カーソルは元の所に戻す。
    fn numbered(rows: std::ops::Range<usize>) -> String {
        let line = |row| format!("\x1b[{};1H\x1b[2K{row} 行目", row + 1);
        let lines: String = rows.map(line).collect();
        format!("\x1b7{lines}\x1b8")
    }

    #[test]
    fn only_the_painted_rows_are_remembered() {
        let mut a = app();
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        feed(&mut a, &numbered(2..6));
        assert_eq!(damage.rows(&a, 1.), Some(2..6));
        // 3 行目と 4 行目だけを描いた。残りの 2 行には、まだ前の中身が見えている。
        damage.presented_rows(&mut a, 1., 2..4);
        feed(&mut a, &numbered(2..6));
        assert_eq!(damage.rows(&a, 1.), Some(4..6));
        damage.presented(&mut a, 1.);
        feed(&mut a, &numbered(2..6));
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
    }

    #[test]
    fn a_row_painted_again_keeps_its_buffer() {
        let mut a = app();
        let mut damage = OutputDamage::default();
        feed(&mut a, "\x1b[Hlong text\x1b[9;1H");
        damage.presented(&mut a, 1.);
        let buffer =
            |damage: &OutputDamage| damage.painted.rows[0].as_ref().unwrap().cells.as_ptr();
        let first = buffer(&damage);
        for text in ["short", "another10"] {
            feed(&mut a, &format!("\x1b[H\x1b[2K{text}\x1b[9;1H"));
            damage.presented_rows(&mut a, 1., 0..1);
            assert_eq!(buffer(&damage), first);
        }
    }

    #[test]
    fn rows_moved_by_a_scroll_are_still_known() {
        let mut a = app();
        let count = a.tab().term.rows();
        feed(&mut a, &numbered(0..count));
        feed(&mut a, &format!("\x1b[{count};1H"));
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        feed(&mut a, "\r\n最後");
        // スクロールした回は比べない。画素を移した後に描くのは、空いた行だけになる。
        assert_eq!(damage.rows(&a, 1.), Some(0..count));
        damage.presented_rows(&mut a, 1., count - 1..count);
        let above: String = (0..count - 1)
            .map(|row| format!("\x1b[{};1H\x1b[2K{} 行目", row + 1, row + 1))
            .collect();
        feed(&mut a, &format!("\x1b7{above}\x1b8"));
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        feed(&mut a, "\x1b7\x1b[7;1H違う行\x1b8");
        assert_eq!(damage.rows(&a, 1.), Some(6..7));
    }

    #[test]
    fn a_renumbered_style_is_never_mistaken_for_the_painted_one() {
        let color = |n: usize| format!("\x1b[38;2;{};{};{}m", n >> 16, n >> 8 & 255, n & 255);
        for held in [false, true] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            // 1 番の書式は、もうどのセルも使っていない。1 行目は 2 番で描く。
            feed(
                &mut a,
                &(color(1) + "\x1b[5;1Hx" + &color(2) + "\x1b[5;1Hy\x1b[Hx\x1b[9;1H"),
            );
            let painted = a.tab().term.row_cells(0)[0];
            let mut damage = OutputDamage::default();
            damage.presented(&mut a, 1.);
            if held {
                tx.send(Output::from_bytes(b"\x1b[?2026h")).unwrap();
                a.handle_wake();
                assert!(a.holding_frame());
            }
            let before = a.tab().term.style_generation();
            let last = (3..)
                .find(|&n| {
                    feed(&mut a, &(color(n) + "\x1b[5;1Hy"));
                    a.tab().term.style_generation() != before
                })
                .unwrap();
            // 表を詰め直すと、5 行目に残っていた 1 つ前の色が 2 番になる。
            feed(&mut a, &(color(last - 1) + "\x1b[Hx\x1b[9;1H"));
            assert_eq!(a.tab().term.row_cells(0)[0], painted);
            if held {
                // 保留中は、番号を振り直す前の画面を表示している。
                assert_eq!(damage.rows(&a, 1.), Some(0..0));
                damage.presented(&mut a, 1.);
                tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
                a.handle_wake();
            }
            assert_eq!(damage.rows(&a, 1.), Some(0..5), "held {held}");
            // 新しい番号で描いた後は、また比べられる。
            damage.presented(&mut a, 1.);
            feed(&mut a, "\x1b[Hx\x1b[9;1H");
            assert_eq!(damage.rows(&a, 1.), Some(0..0), "held {held}");
        }
    }

    #[test]
    fn combining_marks_are_compared_by_their_text() {
        let mut a = app();
        let mut damage = OutputDamage::default();
        let line = "\x1b[He\u{301} か\u{3099} ⚠\u{fe0f}\x1b[9;1H";
        feed(&mut a, line);
        damage.presented(&mut a, 1.);
        let cells = |a: &App| a.tab().term.row_cells(0).to_vec();
        let before = cells(&a);
        // 消さずに重ねて書くと、同じ文字でも表の番号が変わる。
        feed(&mut a, line);
        assert_ne!(cells(&a), before);
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        // 消してから書くと番号は同じになる。違う結合文字は、文字列の違いで分かる。
        feed(&mut a, "\x1b[H\x1b[2K");
        feed(&mut a, &line.replace('\u{301}', "\u{300}"));
        assert_eq!(cells(&a), before);
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        damage.presented(&mut a, 1.);
        // 文字を消した後に表だけが残っても、見た目は変わらない。
        feed(&mut a, "\x1b[Hplain\x1b[K\x1b[9;1H");
        damage.presented(&mut a, 1.);
        assert!(a.tab().term.row_extra(0).is_some());
        feed(&mut a, "\x1b[H\x1b[2Kplain\x1b[9;1H");
        assert!(a.tab().term.row_extra(0).is_none());
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
    }

    #[test]
    fn rows_beyond_the_limit_are_painted_whenever_they_are_written() {
        let mut a = app();
        let (cols, count) = (4096, 64);
        a.tab_mut().term = Terminal::new(cols, count, Default::default());
        let page = |text: &str| -> String {
            let line = |row| format!("\x1b[{};1H\x1b[2K{text}", row + 1);
            (0..count).map(line).collect::<String>() + "\x1b[H"
        };
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        for (text, fits) in [("x".repeat(cols), false), ("x".repeat(9), true)] {
            feed(&mut a, &page(&text));
            damage.presented(&mut a, 1.);
            let painted = &damage.painted;
            let rows: Vec<_> = painted.rows.iter().flatten().collect();
            let used: usize = rows.iter().map(|row| row.bytes()).sum();
            assert_eq!(painted.bytes, used + size_of_val(&*painted.rows));
            assert!(painted.bytes <= MAX_BYTES);
            assert_eq!(rows.len() == count, fits, "{}", rows.len());
            let known = rows.len();
            assert!(known > 16);
            feed(&mut a, &page(&text));
            let changed = if fits { 0..0 } else { known..count };
            assert_eq!(damage.rows(&a, 1.), Some(changed));
        }
    }

    #[test]
    fn only_visible_panes_keep_rows_and_share_the_byte_limit() {
        let mut a = app();
        grid(&mut a, 160, 40);
        assert!(a.pane_key('d', false));
        let mut damage = OutputDamage::default();
        for _ in 0..4 {
            a.add();
            feed(&mut a, "visible");
            damage.presented(&mut a, 1.);
            assert_eq!(damage.panes.len(), 2);
            assert_eq!(damage.painted.bytes, 0);
            assert!(damage.panes.iter().all(|p| p.text.rows.len() == 40));
        }
        let active = a.workspace().active;
        let text = "x".repeat(4096);
        for index in [1, active] {
            let tab = &mut a.spaces[0].tabs[index];
            tab.term = Terminal::new(4096, 64, Default::default());
            for row in 1..=64 {
                tab.term.feed(format!("\x1b[{row};1H{text}").as_bytes());
            }
        }
        damage.presented(&mut a, 1.);
        assert!(
            damage
                .panes
                .iter()
                .all(|p| p.text.bytes > 0 && p.text.bytes <= MAX_BYTES / 2)
        );
        damage.release();
        assert_eq!(damage.panes.capacity(), 0);
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.len(), 2);
        a.select(1);
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.capacity(), 0);
        a.select(0);
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.len(), 2);
        a.change_visibility(false);
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.capacity(), 0);
    }

    #[test]
    fn closing_a_pane_releases_all_split_rows() {
        let mut a = app();
        let mut damage = OutputDamage::default();
        assert!(a.pane_key('d', false));
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.len(), 2);
        let crate::app::Action::ConfirmClose(request) = a.close(2) else {
            panic!()
        };
        a.apply_close(request);
        assert!(!a.split_view());
        damage.presented(&mut a, 1.);
        assert_eq!(damage.panes.capacity(), 0);
    }

    #[test]
    fn a_release_forgets_every_row() {
        let mut a = app();
        let mut damage = OutputDamage::default();
        let frame = rewrites(0, &agent_lines('|')).remove(0).1;
        feed(&mut a, &frame);
        damage.presented(&mut a, 1.);
        feed(&mut a, &frame);
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        damage.release();
        assert_eq!(
            (damage.painted.rows.capacity(), damage.painted.bytes),
            (0, 0)
        );
        // 最初の更新では、印の付いた行をすべて描く。
        assert_eq!(damage.rows(&a, 1.), Some(0..8));
        damage.presented_rows(&mut a, 1., 0..8);
        feed(&mut a, &frame);
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        // ほかの行は、まだ分からない。
        feed(&mut a, "\x1b[15;1H \x1b[9;1H");
        assert_eq!(damage.rows(&a, 1.), Some(14..15));
    }

    #[test]
    fn other_views_never_use_the_rows_of_the_latest_screen() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut damage = OutputDamage::default();
        let run = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
        feed(&mut a, &(run.to_owned() + &"line\r\n".repeat(60)));
        damage.presented(&mut a, 1.);
        let known = |damage: &OutputDamage| damage.painted.rows.iter().flatten().count();
        assert_eq!(known(&damage), 20);
        // 履歴を見ている間は覚えない。
        a.scroll(false, 3);
        damage.presented(&mut a, 1.);
        assert_eq!(known(&damage), 0);
        a.scroll(false, -3);
        damage.presented(&mut a, 1.);
        assert_eq!(known(&damage), 20);
        a.toggle_filter();
        assert!(a.filtering());
        damage.presented(&mut a, 1.);
        assert_eq!(known(&damage), 0);
        a.toggle_filter();
        damage.presented(&mut a, 1.);
        assert_eq!(known(&damage), 20);
        // 配色が変わると、同じセルでも画素が違う。前の配色で描いた行は残さない。
        feed(&mut a, "\x1b]4;1;#123456\x07");
        assert_eq!(damage.rows(&a, 1.), None);
        damage.presented_rows(&mut a, 1., 4..6);
        assert_eq!(known(&damage), 2);
    }
}
