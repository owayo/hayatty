//! 幅変更中は先頭の表示行だけを控え、読む範囲をその場で折り返す。
//! 出力と一致行の索引は変えない。表示位置は出力内の絶対バイト位置。
use super::{Buffered, Range, Wrap};

#[derive(Clone, Copy)]
pub(super) struct Viewport {
    pub(super) cols: u16,
    pub(super) top: usize,
}

impl Viewport {
    fn first(self, f: &Buffered) -> usize {
        f.lines
            .partition_point(|line| line.start <= self.top)
            .saturating_sub(1)
    }

    // 元の幅で見ていた文字を含む表示行に合わせる。
    pub(super) fn align(&mut self, f: &Buffered, anchor: usize) {
        self.top = anchor;
        let line = &f.lines[self.first(f)];
        self.top = line.start;
        if anchor > line.start && line.len() > usize::from(self.cols) {
            let text = f.output.reader()(line);
            for seg in Wrap::from_text(text, self.cols) {
                let start = line.start + seg.byte_start as usize;
                if start > anchor {
                    break;
                }
                self.top = start;
            }
        }
    }

    pub(super) fn ranges(self, f: &Buffered) -> impl Iterator<Item = Range<usize>> {
        let mut read = f.output.reader();
        f.lines.range(self.first(f)..).flat_map(move |line| {
            let start = line.start.max(self.top);
            let text = read(&(start..line.end));
            Wrap::from_text(text, self.cols)
                .map(move |seg| start + seg.byte_start as usize..start + seg.byte_end as usize)
        })
    }

    pub(super) fn count(self, text: &str) -> usize {
        if text.len() <= usize::from(self.cols) {
            1
        } else if text.is_ascii() {
            hayatty_vt::wrap::row_count(text, true, self.cols) as usize
        } else {
            Wrap::from_text(text, self.cols).count()
        }
    }

    // end は現在の表示行（含まない）、または最終行の次。通った論理行だけ数える。
    fn previous(self, f: &Buffered, mut rows: usize, end: usize) -> usize {
        let mut read = f.output.reader();
        let through = f.lines.partition_point(|line| line.start < end);
        for line in f.lines.range(..through).rev() {
            let text = read(&(line.start..line.end.min(end)));
            let count = self.count(text);
            if rows <= count {
                if rows == count {
                    return line.start;
                }
                let seg = Wrap::from_text(text, self.cols).nth(count - rows).unwrap();
                return line.start + seg.byte_start as usize;
            }
            rows -= count;
        }
        f.lines[0].start
    }

    fn last_page(self, f: &Buffered, visible: usize) -> usize {
        self.previous(f, visible.max(1), usize::MAX)
    }

    pub(super) fn fit(&mut self, f: &Buffered, visible: usize) {
        if f.lines.len() - self.first(f) < visible {
            self.top = self.top.min(self.last_page(f, visible));
        }
    }

    pub(super) fn scroll(&mut self, f: &Buffered, lines: i32, visible: usize) {
        let rows = lines.unsigned_abs() as usize;
        if lines > 0 {
            self.top = self.previous(f, rows, self.top);
        } else if lines < 0 {
            self.top = self
                .ranges(f)
                .nth(rows)
                .map_or_else(|| self.last_page(f, visible), |r| r.start);
        }
        self.fit(f, visible);
    }
}

#[cfg(test)]
mod tests {
    use super::super::Filter;
    use hayatty_vt::Terminal;

    #[test]
    fn resizing_many_matches_agrees_with_a_full_index() {
        let mut t = Terminal::new(120, 40, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        t.feed(
            "日本語abc😀e\u{301}日本語\r\n\r\nshort\r\n"
                .repeat(480)
                .as_bytes(),
        );
        let mut f = Filter::new(&mut t, &b, false, 120);
        let mut full = Filter::new(&mut t, &b, false, 120);
        let check = |f: &Filter, full: &Filter| {
            assert_eq!(
                f.buffered().visible_ranges().take(35).collect::<Vec<_>>(),
                full.buffered()
                    .visible_ranges()
                    .take(35)
                    .collect::<Vec<_>>()
            );
            assert_eq!(f.row_count(), full.row_count());
            assert_eq!(f.result(), full.result());
        };
        for (cols, lines) in [
            (8, -935),
            (9, 0),
            (8, 0),
            (5, -80),
            (4, 17),
            (1, -20_000),
            (7, 0),
            (8, 19),
            (120, 0),
            (3, 17),
            (11, 0),
        ] {
            full.buffered_mut().keep_position();
            full.buffered_mut().rebuild_wrapping(cols);
            full.fit(35);
            f.reflow(cols, 35);
            assert!(f.buffered().breaks.is_empty());
            assert_eq!(f.buffered().viewport.is_some(), cols < 120);
            check(&f, &full);
            if lines != 0 {
                f.scroll_by(lines, 35);
                full.scroll_by(lines, 35);
                check(&f, &full);
            }
            for height in [84, 4, 35] {
                f.fit(height);
                full.fit(height);
                check(&f, &full);
            }
        }
        t.feed("追記\r\n".as_bytes());
        f.refresh(&mut t, &b, 11);
        full.refresh(&mut t, &b, 11);
        check(&f, &full);
        for text in ["日", "本"] {
            f.reflow(7, 35);
            full.reflow(7, 35);
            f.extend_query(text, 7);
            full.query.text.push_str(text);
            full.apply(7);
            check(&f, &full);
        }
    }
}
