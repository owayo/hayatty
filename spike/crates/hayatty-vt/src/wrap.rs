//! 論理行を、表示のときの幅で折り返す。
//!
//! 履歴は論理行のまま持ち、表示する行だけをここで折り返す。保存してあるデータは読むだけで、
//! 書き換えない。幅の数え方は、画面へ書くときと同じ関数（`width::char_width`）を使う。

use crate::clusters::Clusters;
use crate::width::{char_width, run_width};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 論理行を折り返したときの、表示上の 1 行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSeg {
    /// 論理行の文字列の中での範囲（バイト）。
    pub byte_start: u32,
    pub byte_end: u32,
    /// 論理行の先頭から数えたセルの位置。右端の詰め物は数えない。
    pub cell_start: u32,
    /// この行の文字が占めるセル数。右端の詰め物は数えない。
    pub cells: u16,
    /// 全角文字が入り切らず、右端を 1 セル空けたか。
    pub pad: bool,
    /// 次の表示行へ続くか。
    pub wraps: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Units {
    Ascii,
    Cells,
    Detect,
    Graphemes,
}

/// 論理行を先頭から順に折り返す反復子。空の論理行も、表示上は 1 行になる。
pub struct Wrap<'a> {
    clusters: Clusters<'a>,
    text: &'a str,
    units: Units,
    width: usize,
    byte: usize,
    cell: u32,
    started: bool,
}

impl<'a> Wrap<'a> {
    /// `ascii` は、文字列が ASCII だけでできていると分かっているときに真にする。
    /// 真のときは、幅の表を引かずに位置を計算する。
    pub fn new(text: &'a str, ascii: bool, width: u16) -> Self {
        Wrap {
            text,
            clusters: Clusters::default(),
            units: if ascii { Units::Ascii } else { Units::Cells },
            width: usize::from(width.max(1)),
            byte: 0,
            cell: 0,
            started: false,
        }
    }

    /// セルの情報が残っていない文字列を、端末の既定の書記素幅で折り返す。
    pub fn from_text(text: &'a str, width: u16) -> Self {
        let ascii = text.is_ascii();
        let mut wrap = Self::new(text, ascii, width);
        if !ascii {
            wrap.units = Units::Detect;
        }
        wrap
    }

    pub fn with_clusters(mut self, clusters: Clusters<'a>) -> Self {
        self.clusters = clusters;
        self
    }

    /// 同じ幅で折り返した表示行の先頭から再開する。位置はどちらも論理行内の値。
    pub(crate) fn resume(&mut self, byte: u32, cell: u32) {
        self.byte = byte as usize;
        self.cell = cell;
        self.started = true;
    }
}

impl Iterator for Wrap<'_> {
    type Item = RowSeg;

    fn next(&mut self) -> Option<RowSeg> {
        let len = self.text.len();
        if self.byte >= len {
            if self.started {
                return None;
            }
            self.started = true;
            return Some(RowSeg {
                byte_start: 0,
                byte_end: 0,
                cell_start: 0,
                cells: 0,
                pad: false,
                wraps: false,
            });
        }
        self.started = true;
        let start = self.byte;
        let cell_start = self.cell;

        if self.units == Units::Ascii {
            let end = (start + self.width).min(len);
            self.byte = end;
            self.cell += (end - start) as u32;
            return Some(RowSeg {
                byte_start: start as u32,
                byte_end: end as u32,
                cell_start,
                cells: (end - start) as u16,
                pad: false,
                wraps: end < len,
            });
        }

        let mut col = 0usize;
        let mut end = start;
        let mut pad = false;
        let mut consume = |bytes: usize, w: usize| {
            // 幅 0 の文字（結合文字など）は、直前の文字と同じ行に置く。
            if w > 0 && col + w > self.width && col > 0 {
                pad = col < self.width;
                return false;
            }
            // 幅 1 の表示に全角文字が来た場合。進まなくなるのを避け、1 文字だけ置く。
            col += w;
            end += bytes;
            true
        };
        if !self.clusters.is_empty() {
            for (unit, width) in self
                .clusters
                .range(start as u32, len as u32)
                .cells(&self.text[start..])
            {
                if !consume(unit.len(), usize::from(width)) {
                    break;
                }
            }
        } else if self.units == Units::Detect {
            for ch in self.text[start..].chars() {
                // 結合の可能性がある文字に初めて出会ったときだけ、現在の
                // 表示行の先頭から書記素単位で読み直す。通常の仮名や漢字は一度で済む。
                let width = run_width(ch, true);
                if may_extend(ch, width) {
                    self.units = Units::Graphemes;
                    return self.next();
                }
                if !consume(ch.len_utf8(), usize::from(width)) {
                    break;
                }
            }
        } else if self.units == Units::Graphemes {
            for unit in self.text[start..].graphemes(true) {
                let first = unit.chars().next().unwrap();
                let mut width = char_width(first);
                // 端末への書き込みと同様、結合で幅が広がっても最大 2 セル。
                if width < 2 && unit.len() > first.len_utf8() && unit.width() >= 2 {
                    width = 2;
                }
                if !consume(unit.len(), usize::from(width)) {
                    break;
                }
            }
        } else {
            for ch in self.text[start..].chars() {
                if !consume(ch.len_utf8(), usize::from(char_width(ch))) {
                    break;
                }
            }
        }
        self.byte = end;
        self.cell += col as u32;
        Some(RowSeg {
            byte_start: start as u32,
            byte_end: end as u32,
            cell_start,
            cells: col.min(usize::from(u16::MAX)) as u16,
            pad,
            wraps: end < len,
        })
    }
}

/// 論理行が、ある幅で何行になるかを数える。
pub fn row_count(text: &str, ascii: bool, width: u16) -> u32 {
    if ascii {
        let w = usize::from(width.max(1));
        return (text.len().div_ceil(w)).max(1) as u32;
    }
    Wrap::new(text, false, width).count() as u32
}

// 前の文字と 1 つの書記素になり得るか。`cells` は `run_width` で求めた幅。
fn may_extend(ch: char, cells: u8) -> bool {
    cells == 0 || matches!(ch, '\u{1f1e6}'..='\u{1f1ff}' | '\u{1f3fb}'..='\u{1f3ff}')
}

/// [`Wrap::from_text`] で折り返した行の数。行の位置が要らないときに、折り返しの計算を省く。
pub fn text_row_count(text: &str, width: u16) -> u32 {
    let cols = usize::from(width.max(1));
    // どの文字の幅も、バイト数に 1 を足した数の半分を超えない。
    if text.len() <= cols || text.len() + text.chars().count() <= 2 * cols {
        return 1;
    }
    if text.is_ascii() {
        return row_count(text, true, width);
    }
    // 行頭に続く ASCII は、16 文字ずつまとめて調べる。
    let plain = |part: &&[u8; 16]| {
        part.iter()
            .fold(true, |all, b| all & (0x20..0x7f).contains(b))
    };
    let (parts, _) = text.as_bytes().as_chunks::<16>();
    let ascii = 16 * parts.iter().take_while(plain).count();
    let mut cells = ascii;
    for ch in text[ascii..].chars() {
        let width = run_width(ch, true);
        if may_extend(ch, width) {
            cells = usize::MAX;
            break;
        }
        cells += usize::from(width);
    }
    if cells <= cols {
        1
    } else if cells < 2 * cols {
        // 全角文字が入らずに空く右端は 1 セルまでなので、残りは 2 行目に収まる。
        2
    } else {
        Wrap::from_text(text, width).count() as u32
    }
}

/// セルの位置 `from`〜`to`（`to` は含まない）にあたる部分文字列を返す。
///
/// 幅 0 の文字は、直前の文字に付いているものとして扱う。全角文字の途中を指した位置は、
/// その文字の先頭に寄せる。
pub fn slice_by_cells(text: &str, ascii: bool, from: u32, to: u32) -> &str {
    slice_with_clusters(text, ascii, from, to, Clusters::default())
}

pub(crate) fn slice_with_clusters<'a>(
    text: &'a str,
    ascii: bool,
    from: u32,
    to: u32,
    clusters: Clusters<'_>,
) -> &'a str {
    if from >= to {
        return "";
    }
    if ascii {
        let a = (from as usize).min(text.len());
        let b = (to as usize).min(text.len());
        return &text[a..b];
    }
    let mut cell = 0u32;
    let mut start = None;
    let mut end = text.len();
    let mut off = 0;
    for (unit, width) in clusters.cells(text) {
        let w = u32::from(width);
        if w > 0 {
            if start.is_none() && cell + w > from {
                start = Some(off);
            }
            if cell >= to {
                end = off;
                break;
            }
        }
        cell += w;
        off += unit.len();
    }
    match start {
        Some(s) if s < end => &text[s..end],
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, width: u16) -> Vec<String> {
        let ascii = text.is_ascii();
        Wrap::new(text, ascii, width)
            .map(|r| text[r.byte_start as usize..r.byte_end as usize].to_string())
            .collect()
    }

    #[test]
    fn empty_line_is_one_row() {
        assert_eq!(rows("", 10), vec![String::new()]);
        assert_eq!(row_count("", true, 10), 1);
    }

    #[test]
    fn ascii_is_cut_at_width() {
        assert_eq!(rows("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(rows("abcdefgh", 4), vec!["abcd", "efgh"]);
        assert_eq!(row_count("abcdefgh", true, 4), 2);
        assert_eq!(row_count("abcdefghi", true, 4), 3);
    }

    #[test]
    fn wide_char_does_not_straddle_the_edge() {
        // 幅 5: 「あい」で 4 セル、次の「う」は入り切らないので 1 セル空けて次の行へ。
        let segs: Vec<RowSeg> = Wrap::new("あいうえお", false, 5).collect();
        assert_eq!(segs.len(), 3);
        assert!(segs[0].pad && segs[0].wraps && segs[0].cells == 4);
        assert!(segs[1].pad && segs[1].cells == 4 && segs[1].cell_start == 4);
        assert!(!segs[2].pad && !segs[2].wraps && segs[2].cells == 2 && segs[2].cell_start == 8);
        assert_eq!(rows("あいうえお", 5), vec!["あい", "うえ", "お"]);
        // 半角が 1 つ入ると、右端ちょうどまで埋まる。
        let segs: Vec<RowSeg> = Wrap::new("aあい", false, 5).collect();
        assert_eq!(segs.len(), 1);
        assert!(!segs[0].pad && segs[0].cells == 5);
    }

    #[test]
    fn zero_width_stays_with_its_base() {
        let text = "ab\u{0301}cd";
        assert_eq!(rows(text, 2), vec!["ab\u{0301}", "cd"]);
    }

    #[test]
    fn plain_text_keeps_wide_graphemes_together_across_wraps() {
        for unit in ["👩‍💻", "👍🏽", "🇯🇵", "か\u{3099}", "❤\u{fe0f}"] {
            let text = format!("先頭abc{unit}{unit}x");
            let mut rows = Wrap::from_text(&text, 4);
            assert_eq!(rows.next().unwrap().cells, 4);
            let before = rows.next().unwrap();
            assert_eq!((before.cells, before.pad), (3, true), "{unit}");
            let joined = rows.next().unwrap();
            assert_eq!((joined.cell_start, joined.cells), (7, 4));
            assert_eq!(
                &text[joined.byte_start as usize..joined.byte_end as usize],
                unit.repeat(2)
            );
            assert_eq!(rows.next().unwrap().cell_start, 11);
            assert!(rows.next().is_none());
        }
    }

    #[test]
    fn counting_text_rows_agrees_with_wrapping_the_text() {
        // 折り返しを省く条件は、どの文字にも成り立つ。
        for ch in char::MIN..=char::MAX {
            assert!(
                2 * usize::from(char_width(ch)) <= ch.len_utf8() + 1,
                "U+{:04X}",
                ch as u32
            );
        }
        let head = "0123456789abcdef".repeat(2);
        let units = [
            "a",
            "é",
            "日",
            "本語",
            "👍",
            "👩‍💻",
            "👍🏽",
            "🇯🇵",
            "か\u{3099}",
            "❤\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "กำ",
            "क्षि",
            "각",
            "\u{303f}",
            "ｱ\u{ff9e}",
            "─",
        ];
        for first in units {
            for second in units {
                for count in 0..12 {
                    let text =
                        format!("{}{first}{}{second}z", &head[count..], second.repeat(count));
                    for width in 1..90 {
                        assert_eq!(
                            text_row_count(&text, width) as usize,
                            Wrap::from_text(&text, width).count(),
                            "{text:?} {width}"
                        );
                    }
                }
            }
        }
        assert_eq!(text_row_count("", 4), 1);
        assert_eq!(text_row_count("abcde", 4), 2);
    }

    #[test]
    fn concatenated_rows_equal_the_line() {
        let text = "日本語とASCIIが混ざった行。全角は2セル。";
        for width in 1..40 {
            assert_eq!(rows(text, width).concat(), text, "width={width}");
            assert_eq!(
                row_count(text, false, width) as usize,
                rows(text, width).len()
            );
        }
    }

    #[test]
    fn slice_by_cells_handles_wide_and_combining() {
        assert_eq!(slice_by_cells("abcdef", true, 1, 4), "bcd");
        assert_eq!(slice_by_cells("abcdef", true, 4, 100), "ef");
        let text = "aあいb";
        assert_eq!(slice_by_cells(text, false, 0, 1), "a");
        assert_eq!(slice_by_cells(text, false, 1, 3), "あ");
        assert_eq!(slice_by_cells(text, false, 1, 5), "あい");
        assert_eq!(slice_by_cells(text, false, 3, 6), "いb");
        // 全角の途中を指したら、その文字を含める。
        assert_eq!(slice_by_cells(text, false, 2, 3), "あ");
        let comb = "e\u{0301}x";
        assert_eq!(slice_by_cells(comb, false, 0, 1), "e\u{0301}");
        assert_eq!(slice_by_cells(comb, false, 1, 2), "x");
    }
}
