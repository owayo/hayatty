//! Resolve selection gestures after link handling and terminal mouse reporting.
use super::{App, Point, Tab, TextPos};
use hayatty_vt::clusters::Clusters;

pub(crate) mod damage;

#[derive(Clone, Copy)]
pub(crate) enum Selection {
    // Alternate screen drags stay on the current grid.
    Drag(Point, Point),
    // The columns stay relative to the grid. Only the rows scroll.
    Rectangle {
        anchor: TextPos,
        end: TextPos,
        columns: (u16, u16),
        pointer: (i32, i32),
        alternate: bool,
    },
    Anchored {
        anchor: TextPos,
        end: TextPos,
        pointer: (i32, i32),
    },
    // A word, a line or a link. It can fill more than one screen.
    Span {
        start: TextPos,
        end: TextPos,
        alternate: bool,
    },
}

impl App {
    pub fn range(&self) -> Option<(Point, Point)> {
        Some(match self.selection? {
            Selection::Drag(a, b) => (a.min(b), a.max(b)),
            Selection::Rectangle {
                anchor,
                end,
                columns: (a, b),
                ..
            } => {
                if a == b {
                    return None;
                }
                let mut visible = self
                    .tab()
                    .visible_rows()
                    .enumerate()
                    .filter(|(_, pos)| (anchor.min(end)..=anchor.max(end)).contains(pos))
                    .map(|(row, _)| row);
                let first = visible.next()?;
                let last = visible.last().unwrap_or(first);
                (
                    (first, usize::from(a.min(b))),
                    (last, usize::from(a.max(b))),
                )
            }
            // Only the highlight is clipped to the viewport. Copy and MCP use the endpoints.
            Selection::Anchored { anchor, end, .. } => (
                self.tab().visible_point(anchor.min(end)),
                self.tab().visible_point(anchor.max(end)),
            ),
            Selection::Span { start, end, .. } => (
                self.tab().visible_point(start),
                self.tab().visible_point(end),
            ),
        })
    }

    pub(crate) fn rectangle_columns(&self) -> Option<std::ops::Range<u32>> {
        if let Some(Selection::Rectangle {
            columns: (a, b), ..
        }) = self.selection
        {
            Some(u32::from(a.min(b))..u32::from(a.max(b)))
        } else {
            None
        }
    }

    pub(super) fn text_range(&self) -> Option<(TextPos, TextPos)> {
        match self.selection? {
            Selection::Rectangle {
                anchor,
                end,
                columns: (a, b),
                ..
            } => (a != b).then_some((anchor.min(end), anchor.max(end))),
            Selection::Span { start, end, .. } => Some((start, end)),
            Selection::Anchored { anchor, end, .. } => {
                (anchor != end).then_some((anchor.min(end), anchor.max(end)))
            }
            Selection::Drag(a, b) if a != b => {
                Some((self.tab().pos(a.min(b)), self.tab().pos(a.max(b))))
            }
            Selection::Drag(..) => None,
        }
    }

    pub(super) fn begin_rectangle(&self, (row, col): Point, x: i32, y: i32) -> Selection {
        let anchor = self.tab().pos((row, 0));
        Selection::Rectangle {
            anchor,
            end: anchor,
            columns: (col as u16, col as u16),
            pointer: (x, y),
            alternate: self.tab().term.alternate_screen(),
        }
    }

    pub(super) fn begin_drag(&self, point: Point, x: i32, y: i32) -> Selection {
        if self.tab().term.alternate_screen() {
            return Selection::Drag(point, point);
        }
        let anchor = self.tab().pos(point);
        Selection::Anchored {
            anchor,
            end: anchor,
            pointer: (x, y),
        }
    }

    pub(super) fn drag_pointer(&self) -> Option<(i32, i32)> {
        match self.selection {
            Some(
                Selection::Anchored { pointer, .. }
                | Selection::Rectangle {
                    pointer,
                    alternate: false,
                    ..
                },
            ) if self.selecting => Some(pointer),
            _ => None,
        }
    }

    pub(super) fn clear_expired_drag(&mut self) -> bool {
        let (alternate, first) = match self.selection {
            Some(Selection::Drag(..)) => (true, None),
            Some(Selection::Anchored { anchor, end, .. }) => (false, Some(anchor.min(end))),
            Some(Selection::Rectangle {
                anchor,
                end,
                alternate,
                ..
            }) => (alternate, Some(anchor.min(end))),
            Some(Selection::Span {
                start,
                end,
                alternate,
            }) => (alternate, Some(start.min(end))),
            None => return false,
        };
        let term = &self.tab().term;
        if term.alternate_screen() != alternate
            || first.is_some_and(|pos| pos < term.history().first_pos())
        {
            // Never reuse coordinates on another screen or after history eviction.
            self.selection = None;
            self.selecting = false;
            return true;
        }
        false
    }

    pub(super) fn move_drag(&mut self, x: i32, y: i32) -> bool {
        if !self.selecting {
            return false;
        }
        if self.clear_expired_drag() {
            return true;
        }
        match self.selection {
            Some(Selection::Anchored { anchor, end, .. }) => {
                let next = self.tab().pos(self.point(x, y));
                // Remember moves outside the grid even if the last visible
                // endpoint did not change. The next tick uses this position.
                self.selection = Some(Selection::Anchored {
                    anchor,
                    end: next,
                    pointer: (x, y),
                });
                next != end
            }
            Some(Selection::Rectangle {
                anchor,
                end,
                columns,
                alternate,
                ..
            }) => {
                let (row, col) = self.point(x, y);
                let next = self.tab().pos((row, 0));
                self.selection = Some(Selection::Rectangle {
                    anchor,
                    end: next,
                    columns: (columns.0, col as u16),
                    pointer: (x, y),
                    alternate,
                });
                next != end || col != usize::from(columns.1)
            }
            Some(Selection::Drag(start, end)) => {
                let next = self.point(x, y);
                self.selection = Some(Selection::Drag(start, next));
                next != end
            }
            _ => false,
        }
    }

    /// Only the current local drag can schedule another tick. The pointer
    /// distance controls the step, never the cost of a single viewport fill.
    fn selection_scroll_lines(&self) -> i32 {
        let Some((_, y)) = self.drag_pointer() else {
            return 0;
        };
        if !self.focused || self.presentation.hidden || !self.terminal_input_active() {
            return 0;
        }
        let tab = self.tab();
        if tab.term.alternate_screen() {
            return 0;
        }
        let top = tab.history.rows.first();
        let height = self.font.line_height();
        if y < self.pane_area().top {
            let history = tab.term.history();
            if history.line_count() != 0
                && top.is_none_or(|row| row.line > history.first_id() || row.row > 0)
            {
                return 1 + ((self.pane_area().top - 1).saturating_sub(y) / height).min(3);
            }
        } else if y >= self.grid_bottom() && top.is_some() {
            return -1 - ((y - self.grid_bottom()) / height).min(3);
        }
        0
    }

    pub(crate) const SELECTION_SCROLL_MS: u32 = 34;

    pub(crate) fn wants_selection_scroll(&self) -> bool {
        self.selection_scroll_lines() != 0
    }

    pub(crate) fn selection_scroll_tick(&mut self) -> bool {
        if self.clear_expired_drag() {
            return false;
        }
        let lines = self.selection_scroll_lines();
        if lines == 0 {
            return false;
        }
        let before = self.tab().pos((0, 0));
        self.scroll(false, lines);
        before != self.tab().pos((0, 0))
    }

    pub(super) fn selection_at(&mut self, x: i32, y: i32, clicks: usize) -> Option<Selection> {
        if clicks < 2 {
            return None;
        }
        let cell = self.pointer_cell(x, y)?;
        let (start, end) = if clicks == 2
            && let Some(link) = self.link_at(x, y)
        {
            let end = (link.end.0, link.end.1 + 1);
            (self.tab().pos(link.start), self.tab().pos(end))
        } else {
            let at = self.tab().pos(cell);
            self.tab_mut().select_unit(at, clicks >= 3)?
        };
        Some(Selection::Span {
            start,
            end,
            alternate: self.tab().term.alternate_screen(),
        })
    }
}

impl Tab {
    pub(crate) fn visible_rows(&self) -> impl Iterator<Item = TextPos> {
        let history = self.history.rows.iter().map(|r| TextPos {
            line: r.line,
            cell: r.cell_start,
        });
        history.chain(self.term.row_starts()).take(self.term.rows())
    }

    pub(super) fn visible_point(&self, pos: TextPos) -> Point {
        let mut point = (0, 0);
        for (row, start) in self.visible_rows().enumerate() {
            if start > pos {
                break;
            }
            let col = if start.line == pos.line {
                (pos.cell - start.cell) as usize
            } else {
                self.term.cols()
            };
            point = (row, col.min(self.term.cols()));
        }
        point
    }

    fn segment(&mut self, line: u64, cell: u32, whole: bool) -> Option<Segment> {
        let first = self.term.history().first_cell(line);
        self.term.with_logical_line(line, |text, ascii, clusters| {
            segment(text, ascii, clusters, first, cell, whole)
        })?
    }

    // History splits exceptionally long wrapped lines into bounded records.
    // Cross a record boundary only if the selected run reaches that edge.
    fn select_unit(&mut self, at: TextPos, whole: bool) -> Option<(TextPos, TextPos)> {
        let unit = self.segment(at.line, at.cell, whole)?;
        let mut start = TextPos {
            line: at.line,
            cell: unit.start,
        };
        let mut end = TextPos {
            line: at.line,
            cell: unit.end,
        };
        while start.cell == self.term.history().first_cell(start.line)
            && start.line > self.term.history().first_id()
            && self.term.line_continues_previous(start.line)
        {
            let Some(prev) = self.segment(start.line - 1, u32::MAX, whole) else {
                break;
            };
            if prev.kind != unit.kind {
                break;
            }
            start = TextPos {
                line: start.line - 1,
                cell: prev.start,
            };
        }
        let mut at_end = unit.at_end;
        while at_end && self.term.line_continues_previous(end.line + 1) {
            let Some(next) = self.segment(end.line + 1, 0, whole) else {
                break;
            };
            if next.kind != unit.kind {
                break;
            }
            end = TextPos {
                line: end.line + 1,
                cell: next.end,
            };
            at_end = next.at_end;
        }
        (start < end).then_some((start, end))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Line,
    Han,
    Hiragana,
    Katakana,
    FullWidth,
    Word,
    Space,
    Symbol(char),
}

fn kind(ch: char) -> Kind {
    match ch {
        '々'
        | '〇'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{323af}' => Kind::Han,
        'ぁ'..='ゖ' | 'ゝ'..='ゟ' => Kind::Hiragana,
        'ァ'..='ヺ' | 'ー'..='ヿ' | 'ｦ'..='ﾟ' => Kind::Katakana,
        '０'..='９' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ' => Kind::FullWidth,
        '_' => Kind::Word,
        _ if ch.is_alphanumeric() => Kind::Word,
        _ if ch.is_whitespace() => Kind::Space,
        _ => Kind::Symbol(ch),
    }
}

struct Segment {
    kind: Kind,
    start: u32,
    end: u32,
    at_end: bool,
}

// The text starts at the cell `first`. u32::MAX asks for the final run of the previous history record.
fn segment(
    text: &str,
    ascii: bool,
    clusters: Clusters<'_>,
    first: u32,
    cell: u32,
    whole: bool,
) -> Option<Segment> {
    if whole {
        let cells = if ascii {
            text.len() as u32
        } else {
            clusters.cells(text).map(|(_, w)| u32::from(w)).sum()
        };
        return Some(Segment {
            kind: Kind::Line,
            start: first,
            end: first + cells,
            at_end: true,
        });
    }
    let mut start = first;
    let mut end = first;
    let mut current = None;
    for (unit, width) in clusters.cells(text) {
        let width = u32::from(width);
        let ch = unit.chars().next().unwrap();
        if width == 0 {
            continue;
        }
        let k = kind(ch);
        if current != Some(k) {
            if end > cell {
                return Some(Segment {
                    kind: current?,
                    start,
                    end,
                    at_end: false,
                });
            }
            current = Some(k);
            start = end;
        }
        end += width;
    }
    if cell >= end && cell != u32::MAX {
        return None;
    }
    Some(Segment {
        kind: current?,
        start,
        end,
        at_end: true,
    })
}

#[cfg(test)]
mod tests {
    use crate::app::{App, PAD, TOP, Terminal, tests::app};

    fn click(a: &mut App, row: i32, col: i32, count: usize) -> bool {
        let x = a.left() + PAD + (col + 1) * a.font.cell_width() - 1;
        let y = TOP + row * a.font.line_height() + 1;
        a.click_count(x, y, count);
        a.drag(x, y);
        let copy = a.finish_selection();
        assert!(!a.finish_selection());
        copy
    }

    fn drag_app() -> App {
        let mut a = app();
        a.copy_on_select = true;
        a.width = a.left() + 2 * PAD + 8 * a.font.cell_width();
        a.height = crate::app::GRID_VERTICAL_INSETS + 5 * a.font.line_height();
        a.tab_mut().term = Terminal::new(8, 5, Default::default());
        let output = (0..20).map(|i| format!("{i:02}")).collect::<Vec<_>>();
        a.tab_mut().term.feed(output.join("\r\n").as_bytes());
        a
    }

    #[test]
    fn rectangle_orders_axes_independently_and_leaves_regular_selection_linear() {
        let mut a = drag_app();
        a.tab_mut().term = Terminal::new(8, 5, Default::default());
        a.tab_mut().term.feed(b"a 12 X\r\nb 34 Y");
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let h = a.font.line_height();
        let mods = crate::app::MouseModifiers {
            alt: true,
            ..Default::default()
        };
        for (left, right) in [(2, 4), (4, 2)] {
            for (from, to) in [(0, 1), (1, 0)] {
                a.local_click(x + left * w, TOP + from * h, 1, mods);
                assert!(a.drag(x + right * w, TOP + to * h));
                assert_eq!(a.range(), Some(((0, 2), (1, 4))));
                assert!(a.finish_selection());
                assert!(!a.finish_selection());
                assert_eq!(a.copy(), "12\n34");
            }
        }
        a.local_click(x + 2 * w, TOP, 1, mods);
        a.drag(x + 2 * w, TOP + h);
        assert!(!a.finish_selection());
        assert!(a.copy().is_empty());
        a.click(x + 2 * w, TOP);
        a.drag(x + 4 * w, TOP + h);
        assert_eq!(a.copy(), "12 X\nb 34");
    }

    #[test]
    fn rectangle_follows_scrollback_with_shift_and_keeps_only_the_requested_column() {
        let mut a = drag_app();
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let mods = crate::app::MouseModifiers {
            alt: true,
            local: true,
            ..Default::default()
        };
        a.tab_mut().term.feed(b"\x1b[?1000;1006h");
        assert!(!a.mouse_down(x + w, TOP, crate::app::MouseButton::Left, mods));
        a.local_click(x + 2 * w, a.grid_bottom() - 1, 1, mods);
        a.drag(x + w, TOP - 1);
        for _ in 0..15 {
            assert!(a.selection_scroll_tick());
        }
        assert_eq!(a.range(), Some(((0, 1), (4, 2))));
        assert!(a.finish_selection());
        let expected = (0..20)
            .map(|n| (n % 10).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(a.copy(), expected);
        a.tab_mut().term.history_mut().clear();
        assert!(a.clear_expired_drag());
        assert!(a.selection.is_none());
    }

    fn send(a: &mut App, tx: &std::sync::mpsc::Sender<crate::shell::Output>, bytes: &[u8]) {
        tx.send(crate::shell::Output::from_bytes(bytes)).unwrap();
        a.handle_wake();
    }

    #[test]
    fn alternate_selection_copies_only_while_its_screen_is_active() {
        use crate::app::{MouseModifiers, tests::connect_output};

        let setup = |clicks, alt| {
            let mut a = app();
            a.copy_on_select = true;
            let tx = connect_output(a.tab_mut());
            send(&mut a, &tx, b"main\x1b[?1049h\x1b[Htemp");
            let x = a.left() + PAD;
            let mods = MouseModifiers {
                alt,
                ..Default::default()
            };
            a.local_click(x, TOP, clicks, mods);
            if clicks == 1 {
                assert!(a.drag(x + 4 * a.font.cell_width(), TOP));
            }
            assert_eq!(a.copy(), "temp");
            (a, tx)
        };

        for (clicks, alt) in [(1, false), (1, true), (2, false)] {
            let (mut a, tx) = setup(clicks, alt);
            send(&mut a, &tx, b"\x1b[?1049l");
            assert!(a.selection.is_none());
            assert!(!a.selecting);
            assert!(!a.finish_selection());

            let (mut a, tx) = setup(clicks, alt);
            send(&mut a, &tx, b"\x1b[2;1Hmore");
            assert!(a.finish_selection());
            assert_eq!(a.copy(), "temp");
        }
    }

    #[test]
    fn a_clicked_line_follows_its_rows_and_ends_with_them() {
        use crate::app::tests::{connect_output, grid};
        // The line takes up three rows, from the second one.
        let line = "x".repeat(100);
        let setup = || {
            let mut a = app();
            grid(&mut a, 40, 10);
            let tx = connect_output(a.tab_mut());
            send(
                &mut a,
                &tx,
                format!("top\r\n{line}\r\n\n\n\n\n\n").as_bytes(),
            );
            assert!(click(&mut a, 2, 5, 3));
            a.finish_selection();
            assert_eq!(a.range(), Some(((1, 0), (3, 20))));
            (a, tx)
        };
        let (mut a, tx) = setup();
        send(&mut a, &tx, b"\r\n\n");
        // The first of the rows is above the screen now.
        assert_eq!(a.range(), Some(((0, 0), (1, 20))));
        assert_eq!(a.copy(), line);
        // The start of the text is gone, so do not copy the rest.
        send(&mut a, &tx, b"\x1b[3J");
        assert!(a.selection.is_none());

        // The page stays where the user is reading, and so does the selection.
        let (mut a, tx) = setup();
        send(&mut a, &tx, b"\r\n\n\n\n");
        a.scroll(false, 3);
        assert!(click(&mut a, 0, 5, 3));
        a.finish_selection();
        let selected = a.range();
        assert_eq!(selected, Some(((0, 0), (2, 20))));
        send(&mut a, &tx, b"\r\n\n\n");
        assert_eq!((a.range(), a.copy()), (selected, line.clone()));

        // The other screen has text of its own.
        let (mut a, tx) = setup();
        send(&mut a, &tx, b"\x1b[?1049h\x1b[2;1Hword");
        assert!(a.selection.is_none());
        assert!(click(&mut a, 1, 1, 2));
        a.finish_selection();
        send(&mut a, &tx, b"\x1b[2;1HWORD");
        assert_eq!(
            (a.range(), a.copy()),
            (Some(((1, 0), (1, 4))), "WORD".into())
        );
        send(&mut a, &tx, b"\x1b[?1049l");
        assert!(a.selection.is_none());
    }

    #[test]
    fn a_stationary_drag_scrolls_both_ways_only_to_the_edge() {
        let mut a = drag_app();
        let x = a.left() + PAD;
        let right = x + 2 * a.font.cell_width();
        let bottom = a.grid_bottom();
        let all = (0..20)
            .map(|i| format!("{i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        for up in [true, false] {
            if up {
                a.click(right, bottom - 1);
                a.drag(x, TOP - 1);
            } else {
                a.click(x, TOP);
                a.drag(right, bottom);
            }
            for _ in 0..15 {
                assert!(a.wants_selection_scroll());
                assert!(a.selection_scroll_tick());
                assert!(a.tab().history.rows.len() <= 5);
            }
            assert!(!a.wants_selection_scroll());
            assert!(!a.selection_scroll_tick());
            assert!(a.finish_selection());
            assert_eq!(a.copy(), all);
            assert!(!a.finish_selection());
        }
    }

    #[test]
    fn wheel_keeps_the_logical_anchor_across_wide_wraps() {
        let mut a = drag_app();
        let x = a.left() + PAD;
        let bottom = a.grid_bottom();
        let lines = "1234567漢字\r\n二\r\n三\r\n四\r\n五";
        a.tab_mut().term = Terminal::new(8, 5, Default::default());
        a.tab_mut().term.feed(lines.as_bytes());
        a.click(x + 2 * a.font.cell_width(), bottom - 1);
        a.drag(x, TOP);
        assert!(a.wheel(false, 1.0));
        assert!(!a.wants_selection_scroll());
        assert_eq!(a.range(), Some(((0, 0), (4, 8))));
        assert!(a.finish_selection());
        assert_eq!(a.copy(), lines.replace('\r', ""));
        assert!(!a.selection_scroll_tick());
        a.scroll(false, -1);
        assert!(a.range().is_none());
    }

    #[test]
    fn stop_scrolling_on_reentry_release_focus_change_and_history_loss() {
        let mut a = drag_app();
        let x = a.left() + PAD;
        a.click(x, a.grid_bottom() - 1);
        a.drag(x, TOP - 400);
        assert!(a.selection_scroll_tick());
        assert_eq!(a.tab().history.rows.len(), 4);
        a.drag(x, TOP);
        assert!(!a.selection_scroll_tick());
        a.drag(x, TOP - 1);
        assert!(a.finish_selection());
        assert!(!a.selection_scroll_tick());
        a.click(x, TOP);
        a.drag(x, TOP - 1);
        a.set_focused(false);
        assert!(!a.selection_scroll_tick());
        assert!(!a.finish_selection());
        a.set_focused(true);
        a.click(x, TOP);
        a.drag(x, TOP - 1);
        a.select_tab(0);
        assert!(!a.selection_scroll_tick());
        assert!(!a.finish_selection());
        a.select_tab(1);
        a.click(x, TOP);
        a.drag(x, TOP - 1);
        a.tab_mut().term.history_mut().clear();
        assert!(!a.selection_scroll_tick());
        assert!(!a.finish_selection());
        assert!(a.range().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn capture_loss_stops_the_drag_without_copying() {
        let mut a = drag_app();
        let x = a.left() + PAD;
        a.click(x, TOP);
        a.cancel_drag();
        assert!(a.selection.is_none());
        a.click(x, a.grid_bottom() - 1);
        a.drag(x, TOP - 1);
        assert!(a.wants_selection_scroll());
        a.cancel_drag();
        assert!(!a.selection_scroll_tick());
        assert!(a.text_range().is_some());
        assert!(!a.finish_selection());
    }

    #[test]
    fn copy_once_per_completed_selection_and_keep_soft_wraps() {
        let mut a = app();
        a.copy_on_select = true;
        a.tab_mut().term = Terminal::new(10, 3, Default::default());
        a.tab_mut().term.feed(b"alpha beta gamma\r\nother");
        assert!(!click(&mut a, 0, 6, 1));
        assert!(click(&mut a, 0, 6, 2));
        assert_eq!(a.copy(), "beta");
        assert!(click(&mut a, 0, 6, 3));
        assert_eq!(a.range(), Some(((0, 0), (1, 6))));
        assert_eq!(a.copy(), "alpha beta gamma");
        a.copy_on_select = false;
        assert!(!click(&mut a, 1, 2, 2));
        assert_eq!(a.copy(), "gamma");
    }

    #[test]
    fn right_half_selects_the_same_script_and_keeps_combining_marks() {
        let mut a = app();
        a.tab_mut()
            .term
            .feed("漢字かなカレーＡ９e\u{301}2_3!".as_bytes());
        for (col, text) in [
            (1, "漢字"),
            (7, "かな"),
            (11, "カレー"),
            (15, "Ａ９"),
            (18, "e\u{301}2_3"),
            (22, "!"),
        ] {
            click(&mut a, 0, col, 2);
            assert_eq!(a.copy(), text);
        }
    }

    #[test]
    fn unmodified_clicks_select_the_visible_label_or_url() {
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"\x1b]8;;https://example.org\x07open docs\x1b]8;;\x07 https://example.org/a");
        click(&mut a, 0, 1, 2);
        assert_eq!(a.copy(), "open docs");
        click(&mut a, 0, 19, 2);
        assert_eq!(a.copy(), "https://example.org/a");
    }

    #[test]
    fn one_word_spans_wide_wrap_padding_and_scrollback() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(9, 2, Default::default());
        let line = "a 漢字仮名日本語漢字 東京";
        a.tab_mut().term.feed(line.as_bytes());
        click(&mut a, 0, 1, 2);
        assert_eq!(a.copy(), "漢字仮名日本語漢字");
        assert_eq!(a.range(), Some(((0, 0), (1, 4))));
        click(&mut a, 0, 1, 3);
        assert_eq!(a.copy(), line);
        a.tab_mut().term.feed(b"\r\nsecond\r\nlast");
        a.scroll(false, 3);
        click(&mut a, 0, 3, 2);
        assert_eq!(a.copy(), "漢字仮名日本語漢字");
        click(&mut a, 0, 3, 3);
        assert_eq!(a.copy(), line);
    }

    #[test]
    fn triple_click_keeps_the_cell_offset_after_erasing_scrollback() {
        // The last column before 漢 is wrap padding. The accent shares a cell with e.
        for (tail, end_col) in [("ij", 2), ("ij34567漢e\u{301}", 3)] {
            let mut a = app();
            a.tab_mut().term = Terminal::new(8, 2, Default::default());
            a.tab_mut().term.feed(b"dropped!ab  cd  ef  \x1b[3J");
            a.tab_mut().term.feed(format!("gh  {tail}").as_bytes());
            let first = a.tab().term.history().first_pos();
            assert_eq!(first.cell, 8);
            assert!(a.tab().term.history().open_line_id().is_some());

            click(&mut a, 0, 1, 3);
            let end = a.tab().term.text_pos_of(1, end_col);
            assert_eq!(a.text_range(), Some((first, end)));
            assert_eq!(a.range(), Some(((0, 0), (1, end_col))));
            assert_eq!(a.copy(), format!("ab  cd  ef  gh  {tail}"));
        }
    }

    #[test]
    fn internal_history_record_boundaries_are_not_word_or_line_breaks() {
        let mut a = app();
        let word = "ab".repeat(20_000);
        let line = format!("start {word} end");
        a.tab_mut().term.feed(format!("{line}\r\nnext").as_bytes());
        a.scroll(false, 250);
        click(&mut a, 1, 2, 2);
        assert_eq!(a.copy().len(), word.len());
        assert_eq!(a.copy(), word);
        click(&mut a, 1, 2, 3);
        assert_eq!(a.copy(), line);
    }
}
