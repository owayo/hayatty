//! Positions of cells with more than one scalar. Ordinary text needs no table.
//! Keep the widths chosen at print time, including mixed DECSET 2027 modes.
use crate::{Cell, WidthKind, row::RowExtra, width::char_width};
use unicode_segmentation::GraphemeCursor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub(crate) byte: u32,
    pub(crate) len: u8,
    pub(crate) width: u8,
}

impl Cluster {
    pub(crate) fn new(byte: usize, text: &str, cell: Cell) -> Self {
        Self {
            byte: byte as u32,
            len: text.len() as u8,
            width: if cell.kind() == WidthKind::WideLeft {
                2
            } else {
                1
            },
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Clusters<'a> {
    origin: u32,
    entries: &'a [Cluster],
}

impl<'a> Clusters<'a> {
    pub(crate) fn new(entries: &'a [Cluster]) -> Self {
        Self { origin: 0, entries }
    }

    pub(crate) fn range(self, from: u32, to: u32) -> Self {
        let origin = self.origin + from;
        let first = self.entries.partition_point(|c| c.byte < origin);
        let entries = &self.entries[first..];
        let end = entries.partition_point(|c| c.byte < self.origin + to);
        Self {
            origin,
            entries: &entries[..end],
        }
    }

    pub(crate) fn append_to(self, out: &mut Vec<Cluster>, byte: usize) {
        out.extend(self.entries.iter().map(|c| Cluster {
            byte: (c.byte - self.origin) + byte as u32,
            ..*c
        }));
    }

    pub(crate) fn is_empty(self) -> bool {
        self.entries.is_empty()
    }

    /// Resume after a byte prefix already consumed by the cell iterator.
    pub fn cells_from<'t>(
        self,
        text: &'t str,
        byte: usize,
    ) -> impl Iterator<Item = (&'t str, u8)> + use<'a, 't> {
        let suffix = if byte == 0 {
            self
        } else {
            self.range(byte as u32, text.len() as u32)
        };
        suffix.cells(text.get(byte..).unwrap_or_default())
    }

    /// Original cell text and width, in screen order.
    pub fn cells<'t>(
        mut self,
        mut text: &'t str,
    ) -> impl Iterator<Item = (&'t str, u8)> + use<'a, 't> {
        std::iter::from_fn(move || {
            let (len, width) = match self.entries.first() {
                Some(c) if c.byte == self.origin => {
                    self.entries = &self.entries[1..];
                    (usize::from(c.len), c.width)
                }
                _ => {
                    let c = text.chars().next()?;
                    (c.len_utf8(), char_width(c))
                }
            };
            let (unit, rest) = text.split_at_checked(len)?;
            text = rest;
            self.origin += len as u32;
            Some((unit, width))
        })
    }
}

/// `text` に `c` をつないで `bytes` に置く。
pub(crate) fn join<'a>(bytes: &'a mut [u8], text: &str, c: char) -> &'a str {
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    let len = text.len() + c.encode_utf8(&mut bytes[text.len()..]).len();
    std::str::from_utf8(&bytes[..len]).expect("joined from valid text")
}

/// セルの文字列 `text` に `c` がつながり、同じ書記素になるか。
pub(crate) fn continues_grapheme(text: &str, c: char) -> bool {
    known_join(text, c).unwrap_or_else(|| {
        let mut bytes = [0u8; RowExtra::MAX_CLUSTER_BYTES + 4];
        let joined = join(&mut bytes, text, c);
        GraphemeCursor::new(text.len(), joined.len(), true).is_boundary(joined, 0) == Ok(false)
    })
}

/// 国旗、絵文字、仮名のよくある並びだけを、表を引かずに決める。規則は UAX #29 に従う。
/// 決めた結果が表と食い違わないことは、試験で確かめている。
pub(crate) fn known_join(text: &str, c: char) -> Option<bool> {
    let mut back = text.chars().rev();
    let last = back.next()?;
    match c {
        // 国旗は 2 文字ずつ組になる (GB12, GB13)。
        _ if regional(c) && regional(last) => {
            Some(back.take_while(|&c| regional(c)).count() % 2 == 0)
        }
        _ if regional(c) && last.is_ascii() => Some(false),
        // VS16 と肌色は、前の記号に必ず付く (GB9)。
        _ if emoji_mark(c) => {
            (pictograph(last) || ('\u{2600}'..='\u{27bf}').contains(&last)).then_some(true)
        }
        // 絵文字と絵文字を ZWJ でつなぐ (GB11)。
        _ if last == '\u{200d}' => {
            let before = back.find(|&c| !emoji_mark(c))?;
            (pictograph(before) && pictograph(c)).then_some(true)
        }
        // ZWJ が無ければ、別の絵文字は新しいセルから始まる。
        '\u{1f300}'..='\u{1f3fa}' | '\u{1f400}'..='\u{1faff}' => Some(false),
        // 結合文字の次の仮名、漢字、全角の記号も同じ。
        '\u{3000}'..='\u{3029}'
        | '\u{3041}'..='\u{3096}'
        | '\u{30a0}'..='\u{30ff}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ff01}'..='\u{ff60}' => {
            let mark =
                emoji_mark(last) || matches!(last, '\u{300}'..='\u{36f}' | '\u{3099}' | '\u{309a}');
            mark.then_some(false)
        }
        _ => None,
    }
}

pub(crate) fn regional(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

fn emoji_mark(c: char) -> bool {
    matches!(c, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
}

// Extended_Pictographic のうち、ZWJ でつながる絵文字によく使われる範囲。
fn pictograph(c: char) -> bool {
    matches!(c, '\u{2764}' | '\u{1f300}'..='\u{1f321}' | '\u{1f324}'..='\u{1f393}'
        | '\u{1f39e}'..='\u{1f3f0}' | '\u{1f400}'..='\u{1f4fd}' | '\u{1f4ff}'..='\u{1f53d}'
        | '\u{1f5fa}'..='\u{1f64f}' | '\u{1f680}'..='\u{1f6c5}'
        | '\u{1f90c}'..='\u{1f93a}' | '\u{1f947}'..='\u{1f9ff}')
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_joins_agree_with_the_grapheme_table() {
        let chars = |ranges: &[std::ops::RangeInclusive<char>]| -> Vec<char> {
            ranges.iter().cloned().flatten().collect()
        };
        let next = chars(&[
            '\u{2600}'..='\u{27bf}',
            '\u{3000}'..='\u{30ff}',
            '\u{4e00}'..='\u{4e10}',
            '\u{ff01}'..='\u{ff9f}',
            '\u{fe0f}'..='\u{fe0f}',
            '\u{1f1e6}'..='\u{1f1ff}',
            '\u{1f300}'..='\u{1faff}',
        ]);
        let mut texts: Vec<String> = [
            "a",
            "e\u{301}",
            "か\u{3099}",
            "ハ\u{309a}",
            "か\u{3099}\u{200d}",
            "1\u{fe0f}",
            "🇯",
            "🇯🇵",
            "🇯🇵🇺",
            "👩\u{200d}",
            "👍🏽",
            "👍🏽\u{200d}",
            "👩\u{200d}❤\u{fe0f}\u{200d}",
            "☆\u{200d}",
            "가",
            "का",
        ]
        .map(String::from)
        .into();
        // Each scalar of the emoji ranges as the base, alone and before a joiner.
        for c in chars(&['\u{2600}'..='\u{27bf}', '\u{1f300}'..='\u{1faff}']) {
            texts.push(c.to_string());
        }
        let mut known = 0;
        let mut check = |text: &str, c: char| {
            if let Some(joined) = known_join(text, c) {
                let whole = format!("{text}{c}");
                let boundary = GraphemeCursor::new(text.len(), whole.len(), true)
                    .is_boundary(&whole, 0)
                    .unwrap();
                assert_eq!(joined, !boundary, "{whole:?}");
                known += 1;
            }
        };
        for text in &texts[..16] {
            for &c in &next {
                check(text, c);
            }
        }
        for text in &texts[16..] {
            for c in ['\u{fe0f}', '🏽', '👩', '❤', 'か', '漢'] {
                check(text, c);
            }
            check(&format!("{text}\u{200d}"), '💻');
            check("👩\u{200d}", text.chars().next().unwrap());
        }
        assert!(known > 10_000, "{known}");
    }
}
