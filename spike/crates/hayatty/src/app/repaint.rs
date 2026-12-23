//! 直前の描画と比較して端末の行だけで更新できる範囲を求める。
use super::{App, TextPos};
use std::ops::Range;

#[derive(PartialEq)]
struct View {
    tab: (usize, usize),
    size: (i32, i32),
    dpi: f32,
    alternate: bool,
    palette_generation: u64,
    running: bool,
    mouse: Option<&'static str>,
    command: Option<(TextPos, Option<TextPos>, Option<i32>)>,
    pinned: bool,
}

impl View {
    fn current(app: &App, dpi: f32) -> Option<Self> {
        let tab = app.tab();
        if app.settings
            || app.searching()
            || app.rename.is_some()
            || app.menu.is_some()
            || app.mcp_panel.is_some()
            || app.grid_picker.is_some()
            || tab.share.is_some()
            || tab.filter.is_some()
            || !tab.history.rows.is_empty()
            || app.selection.is_some()
            || !app.marked.is_empty()
            // 通常画面では保留中のプロンプトがステータスバーの操作にも影響する。
            || (app.holding_frame() && !tab.term.alternate_screen())
        {
            return None;
        }
        Some(Self {
            tab: (app.workspace().id, tab.id),
            size: (app.width, app.height),
            dpi,
            alternate: tab.term.alternate_screen(),
            palette_generation: app.display_palette().generation(),
            running: tab.shell.is_some(),
            mouse: app.mouse_status(),
            command: tab
                .term
                .commands()
                .back()
                .map(|b| (b.prompt, b.end, b.status)),
            pinned: app.pinned_name().is_some(),
        })
    }
}

#[derive(Default)]
pub(crate) struct OutputDamage {
    view: Option<View>,
    pub(crate) cursor: usize,
    pub(crate) scroll: Option<u64>,
}

impl OutputDamage {
    pub(crate) fn rows(&self, app: &App, dpi: f32) -> Option<Range<usize>> {
        if app.chrome_dirty || self.view.as_ref()? != &View::current(app, dpi)? {
            return None;
        }
        let term = &app.tab().term;
        let cursor = term.cursor().0;
        let mut rows = self.cursor.min(cursor)..self.cursor.max(cursor) + 1;
        // 保留中は受信中の端末と表示する画面が異なる。前回か今回が
        // 保留画面なら、変更行とカーソルの位置だけでは更新範囲を絞れない。
        if app.holding_frame() || self.scroll != Some(term.scroll_generation()) {
            rows = 0..term.rows();
        } else {
            for row in 0..term.rows() {
                if term.row_meta(row).is_dirty() {
                    rows.start = rows.start.min(row);
                    rows.end = rows.end.max(row + 1);
                }
            }
        }
        Some(rows)
    }

    pub(crate) fn presented(&mut self, app: &mut App, dpi: f32) {
        self.view = View::current(app, dpi);
        self.cursor = app.tab().term.cursor().0;
        self.scroll = (!app.holding_frame()).then(|| app.tab().term.scroll_generation());
        app.chrome_dirty = false;
        app.tab_mut().term.clear_dirty_rows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_leaves_only_the_changed_row_to_repaint() {
        use crate::app::{MouseModifiers, PAD, TOP, tests::app};
        for alternate in [false, true] {
            for alt in [false, true] {
                for copy in [true, false] {
                    let mut a = app();
                    a.copy_on_select = copy;
                    let mut damage = OutputDamage::default();
                    if alternate {
                        a.tab_mut().term.feed(b"\x1b[?1049h");
                    }
                    a.tab_mut().term.feed(b"\x1b[3;2Hhello");
                    let x = a.left() + PAD + 2;
                    a.local_click(
                        x,
                        TOP + 2,
                        1,
                        MouseModifiers {
                            alt,
                            ..Default::default()
                        },
                    );
                    assert!(a.selection.is_some());
                    assert!(!a.finish_selection());
                    assert!(a.selection.is_none());
                    damage.presented(&mut a, 1.);
                    a.tab_mut().term.feed(b"x");
                    assert_eq!(damage.rows(&a, 1.), Some(2..3));
                }
            }
        }
    }

    #[test]
    fn cursor_shape_only_repaints_the_cursor_row() {
        let mut a = crate::app::tests::app();
        let mut damage = OutputDamage::default();
        a.tab_mut().term.feed(b"\x1b[3;2H");
        for n in [2, 4, 6, 0] {
            damage.presented(&mut a, 1.);
            a.tab_mut().term.feed(format!("\x1b[{n} q").as_bytes());
            assert_eq!(damage.rows(&a, 1.), Some(2..3));
        }
    }

    #[test]
    fn palette_edits_need_one_full_repaint_per_batch() {
        let mut a = crate::app::tests::app();
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        let changes = b"\x1b]4;1;#123456;2;#abc\x07\x1b]11;#000000\x07";
        a.tab_mut().term.feed(changes);
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        a.tab_mut().term.feed(changes);
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        a.tab_mut().term.feed(b"\x1b]4;1;?\x07\x1b]11;#invalid\x07");
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        a.tab_mut().term.feed(b"\x1b]104\x07\x1b]111\x07");
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
    }
}
