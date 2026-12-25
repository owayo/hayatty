//! Copy a range of display columns, preserving each physical row boundary.
use super::{Clusters, Placeholder, Terminal, TextPos, wrap};
use std::ops::Range;

impl Terminal {
    /// Both positions identify the first cell of a display row, inclusive.
    /// Columns are zero-based and exclude the right edge. Include a wide
    /// cell in full when either half intersects the selected columns.
    pub fn extract_rectangle_bounded(
        &mut self,
        top: TextPos,
        bottom: TextPos,
        columns: Range<u32>,
        max_bytes: usize,
        max_rows: usize,
    ) -> Option<String> {
        if top > bottom || top < self.hist.first_pos() || columns.is_empty() {
            return None;
        }
        let mut output = String::new();
        let mut count = 0;
        let mut last = None;
        let mut append = |pos: TextPos, text: &str, ascii: bool, clusters: Clusters<'_>| {
            if count == max_rows || (count == 0 && pos != top) {
                return None;
            }
            let part = wrap::slice_with_clusters(text, ascii, columns.start, columns.end, clusters);
            let part = Placeholder::blank(part);
            if part.len() + usize::from(count != 0) > max_bytes - output.len() {
                return None;
            }
            if count != 0 {
                output.push('\n');
            }
            output.push_str(&part);
            count += 1;
            last = Some(pos);
            Some(())
        };

        let screen = self.row_starts().next()?;
        if top < screen && !self.alternate_screen() {
            // Borrow each compressed block once. An unfinished logical line
            // has a history prefix and separate, already laid out screen rows.
            let width = self.cols as u16;
            let end = self.hist.next_id().min(bottom.line.saturating_add(1));
            let first = self.hist.first_pos();
            self.hist.try_for_each_line(top.line..end, |line| {
                let first = if line.id == first.line { first.cell } else { 0 };
                let rows =
                    wrap::Wrap::new(line.text, line.is_ascii(), width).with_clusters(line.clusters);
                for row in rows {
                    let pos = TextPos {
                        line: line.id,
                        cell: first + row.cell_start,
                    };
                    if pos > bottom || pos >= screen {
                        break;
                    }
                    if pos >= top {
                        let bytes = row.byte_start as usize..row.byte_end as usize;
                        let clusters = line.clusters.range(row.byte_start, row.byte_end);
                        append(pos, &line.text[bytes], line.is_ascii(), clusters)?;
                    }
                }
                Some(())
            })?;
        }
        if bottom >= screen {
            let mut text = String::new();
            let mut clusters = Vec::new();
            for (row, pos) in self.row_starts().enumerate() {
                if pos > bottom {
                    break;
                }
                if pos >= top {
                    text.clear();
                    clusters.clear();
                    self.append_row_text(self.phys(row), &mut text, Some(&mut clusters));
                    append(pos, &text, text.is_ascii(), Clusters::new(&clusters))?;
                }
            }
        }
        (last == Some(bottom)).then_some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistoryConfig;

    fn line(line: u64) -> TextPos {
        TextPos { line, cell: 0 }
    }

    #[test]
    fn rectangle_copies_columns_with_empty_rows_and_bounds_preview_size() {
        let mut t = Terminal::new(8, 3, Default::default());
        t.feed(b"a 12 X\r\n\r\nb 34 Y");
        let mut extract =
            |bytes, rows| t.extract_rectangle_bounded(line(0), line(2), 2..4, bytes, rows);
        assert_eq!(extract(6, 3).as_deref(), Some("12\n\n34"));
        assert_eq!(extract(5, 3), None);
        assert_eq!(extract(6, 2), None);
    }

    #[test]
    fn rectangle_preserves_clusters_and_wide_halves_across_the_screen_boundary() {
        let mut t = Terminal::new(5, 2, Default::default());
        t.feed("1234漢字a👩‍💻e\u{301}bc".as_bytes());
        // The first row ends with padding before the wide character.
        let end = t.text_pos_of(1, 0);
        assert_eq!(end, TextPos { line: 0, cell: 9 });
        let mut extract = |cols| {
            t.extract_rectangle_bounded(line(0), end, cols, 128, 3)
                .unwrap()
        };
        assert_eq!(extract(1..3), "23\n漢字\n👩‍💻e\u{301}");
        assert_eq!(extract(4..5), "\na\nc");
    }

    #[test]
    fn rectangle_visits_each_compressed_block_once_and_rejects_expired_rows() {
        let mut t = Terminal::new(
            6,
            3,
            HistoryConfig {
                block_bytes: 512,
                keep_raw: 0,
                cache_blocks: 0,
                ..Default::default()
            },
        );
        t.feed(&b"a 12 Xb 34 Y\r\n".repeat(500));
        let before = t.history().stats().unpacked;
        let text = t
            .extract_rectangle_bounded(line(0), t.text_pos_of(1, 0), 2..4, 4096, 1000)
            .unwrap();
        assert_eq!(text, "12\n34\n".repeat(500).trim_end());
        let blocks = t.history().stats().unpacked - before;
        assert!(blocks > 0);
        assert_eq!(blocks, t.history().stats().compressed_blocks);
        let before = t.history().stats().unpacked;
        assert_eq!(
            t.extract_rectangle_bounded(line(0), line(499), 2..4, 64, 1),
            None
        );
        assert_eq!(t.history().stats().unpacked - before, 1);
        t.history_mut().discard_oldest_block();
        assert_eq!(
            t.extract_rectangle_bounded(line(0), line(499), 2..4, 4096, 1000),
            None
        );
    }
}
