//! Track only the visible endpoints. Copy still uses the original text positions.
use super::{App, Point};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Highlight {
    start: Point,
    end: Point,
    rectangle: bool,
}

impl Highlight {
    pub(crate) fn new(app: &App) -> Option<Self> {
        // paint::terminal_rows draws the found text as a selection when there is none.
        let (start, end) = app.range().or_else(|| app.search_range())?;
        (start < end).then_some(Self {
            start,
            end,
            rectangle: app.rectangle_columns().is_some(),
        })
    }

    // A wide cell straddling the left edge belongs to a rectangle but not
    // to a linear selection, even when the two column ranges are identical.
    fn columns(self, row: usize) -> Option<(usize, usize, bool)> {
        if row < self.start.0 || row > self.end.0 {
            return None;
        }
        let left = if self.rectangle || row == self.start.0 {
            self.start.1
        } else {
            0
        };
        let right = if self.rectangle || row == self.end.0 {
            self.end.1
        } else {
            usize::MAX
        };
        (left < right).then_some((left, right, self.rectangle))
    }

    /// Compare the pixels now at `row` with the selection to paint there.
    /// Only the transfer target received pixels from another row. The caller
    /// separately invalidates exposed rows and rows with changed text.
    pub(crate) fn changed(
        previous: Option<Self>,
        current: Option<Self>,
        row: usize,
        slide: Option<(&Range<usize>, isize)>,
    ) -> bool {
        if previous.is_none() && current.is_none() {
            return false;
        }
        let source = match slide {
            Some((target, shift)) if target.contains(&row) => row.checked_add_signed(-shift),
            _ => Some(row),
        };
        let Some(source) = source else {
            return true;
        };
        previous.and_then(|s| s.columns(source)) != current.and_then(|s| s.columns(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{MouseModifiers, PAD, TOP, tests::app};

    fn output() -> App {
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"head\r\na 12 x\r\nb 34 y\r\nc 56 z\x1b[20;1H");
        a
    }

    fn changed_rows(
        before: Option<Highlight>,
        after: Option<Highlight>,
        slide: Option<(&Range<usize>, isize)>,
    ) -> Vec<usize> {
        (0..20)
            .filter(|&row| Highlight::changed(before, after, row, slide))
            .collect()
    }

    #[test]
    fn a_double_clicked_word_follows_its_text_into_history() {
        let mut a = output();
        let x = a.left() + PAD + 2 * a.font.cell_width();
        a.click_count(x, TOP + 2 * a.font.line_height(), 2);
        a.finish_selection();
        for row in [Some(2), Some(1), Some(0), None] {
            let before = Highlight::new(&a);
            let points = before.map(|h| (h.start, h.end));
            assert_eq!(points, row.map(|row| ((row, 2), (row, 4))));
            assert_eq!(a.copy(), "34");
            a.tab_mut().term.feed(b"\r\nmore");
            let after = Highlight::new(&a);
            assert!(changed_rows(before, after, Some((&(0..19), -1))).is_empty());
        }
    }

    #[test]
    fn a_drag_follows_the_rows_after_an_overwrite_and_across_the_top_edge() {
        for (alt, expected) in [(false, "12 x\nb XX y\nc 56"), (true, "12\nXX\n56")] {
            let mut a = output();
            let x = a.left() + PAD;
            let w = a.font.cell_width();
            let h = a.font.line_height();
            a.local_click(
                x + 2 * w,
                TOP + h,
                1,
                MouseModifiers {
                    alt,
                    ..Default::default()
                },
            );
            assert!(a.drag(x + 4 * w, TOP + 3 * h));
            a.finish_selection();
            let mut before = Highlight::new(&a);
            assert!(before.is_some());
            a.tab_mut().term.clear_dirty_rows();
            a.tab_mut().term.feed(b"\x1b[3;3HXX\x1b[20;1H");
            // The terminal's dirty row covers the text edit, with no extra highlight damage.
            assert!(changed_rows(before, Highlight::new(&a), None).is_empty());
            assert!(a.tab().term.row_meta(2).is_dirty());
            for _ in 0..4 {
                a.tab_mut().term.feed(b"\r\nmore");
                let after = Highlight::new(&a);
                assert!(changed_rows(before, after, Some((&(0..19), -1))).is_empty());
                assert_eq!(a.copy(), expected);
                before = after;
            }
            assert!(before.is_none());
        }
    }

    #[test]
    fn only_the_transferred_part_of_a_partial_scroll_changes_source_rows() {
        let fixed = Some(Highlight {
            start: (4, 2),
            end: (4, 7),
            rectangle: false,
        });
        let up = Some((&(2..6), -2));
        let down = Some((&(4..8), 2));
        assert_eq!(changed_rows(fixed, fixed, up), [2, 4]);
        assert_eq!(changed_rows(fixed, fixed, down), [4, 6]);
        assert_eq!(changed_rows(fixed, None, up), [2]);
        assert_eq!(changed_rows(None, fixed, down), [4]);
        let outside = Some(Highlight {
            start: (1, 2),
            end: (1, 7),
            rectangle: false,
        });
        assert!(changed_rows(outside, outside, down).is_empty());
        assert_eq!(changed_rows(outside, fixed, up), [1, 4]);
    }

    #[test]
    fn equal_columns_can_select_different_halves_of_a_wide_cell() {
        let linear = Highlight {
            start: (2, 1),
            end: (2, 4),
            rectangle: false,
        };
        let rectangle = Highlight {
            rectangle: true,
            ..linear
        };
        assert_eq!(changed_rows(Some(linear), Some(rectangle), None), [2]);
    }
}
