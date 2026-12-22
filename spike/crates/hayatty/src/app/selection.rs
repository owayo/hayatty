//! Resolve multi-clicks only when they reach the local terminal selection path.
use super::{App, Point, Tab, TextPos};
use hayatty_vt::width::{char_width, str_width};

#[derive(Clone, Copy)]
pub(crate) enum Selection {
    Drag(Point, Point),
    // Only the highlight is clipped to the viewport. Copy and MCP use the
    // original endpoints even when a single word fills more than one screen.
    Span {
        visible: (Point, Point),
        text: (TextPos, TextPos),
    },
}

impl App {
    pub fn range(&self) -> Option<(Point, Point)> {
        Some(match self.selection? {
            Selection::Drag(a, b) => (a.min(b), a.max(b)),
            Selection::Span { visible, .. } => visible,
        })
    }

    pub(super) fn text_range(&self) -> Option<(TextPos, TextPos)> {
        match self.selection? {
            Selection::Span { text, .. } => Some(text),
            Selection::Drag(a, b) if a != b => {
                Some((self.tab().pos(a.min(b)), self.tab().pos(a.max(b))))
            }
            Selection::Drag(..) => None,
        }
    }

    pub(super) fn selection_at(&mut self, x: i32, y: i32, clicks: usize) -> Option<Selection> {
        if clicks < 2 {
            return None;
        }
        let cell = self.pointer_cell(x, y)?;
        if clicks == 2
            && let Some(link) = self.link_at(x, y)
        {
            let end = (link.end.0, link.end.1 + 1);
            return Some(Selection::Span {
                visible: (link.start, end),
                text: (self.tab().pos(link.start), self.tab().pos(end)),
            });
        }
        let at = self.tab().pos(cell);
        let tab = self.tab_mut();
        let (start, end) = tab.select_unit(at, clicks >= 3)?;
        Some(Selection::Span {
            visible: (tab.visible_point(start), tab.visible_point(end)),
            text: (start, end),
        })
    }
}

impl Tab {
    fn visible_point(&self, pos: TextPos) -> Point {
        let history = self.history.rows.iter().map(|r| TextPos {
            line: r.line,
            cell: r.cell_start,
        });
        let mut point = (0, 0);
        for (row, start) in history
            .chain(self.term.row_starts())
            .take(self.term.rows())
            .enumerate()
        {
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
        if line < self.term.first_screen_line_id() {
            self.term
                .history_mut()
                .with_line(line, |l| segment(l.text, cell, whole))?
        } else {
            segment(&self.term.logical_line_text(line)?, cell, whole)
        }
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
        while start.cell == 0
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

// u32::MAX asks for the final run of the previous history record.
fn segment(text: &str, cell: u32, whole: bool) -> Option<Segment> {
    if whole {
        return Some(Segment {
            kind: Kind::Line,
            start: 0,
            end: str_width(text) as u32,
            at_end: true,
        });
    }
    let mut start = 0;
    let mut end = 0;
    let mut current = None;
    for ch in text.chars() {
        let width = u32::from(char_width(ch));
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
