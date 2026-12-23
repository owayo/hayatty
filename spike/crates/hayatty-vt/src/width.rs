//! 文字の表示幅。
//!
//! East Asian Wide と Fullwidth を 2 セル、曖昧幅を 1 セルとして扱う。
//! 画面へ書くときと、履歴を折り返すときの両方が、この関数を使う。

use unicode_width::UnicodeWidthChar;

// Positive-width Indic marks and Hangul jamo can extend the preceding
// character even when the base has no combining marks yet.
#[inline]
pub(crate) fn may_join(c: char) -> bool {
    matches!(c, '\u{0900}'..='\u{0dff}' | '\u{1100}'..='\u{11ff}' | '\u{a960}'..='\u{a97f}' | '\u{d7b0}'..='\u{d7ff}')
}

/// 文字の表示幅（セル数）。0、1、2 のどれかを返す。制御文字は 0 とする。
#[inline]
pub fn char_width(c: char) -> u8 {
    run_width(c, false)
}

/// 3 バイト文字を連続して書ける幅。直前の単独の文字につながり得るときは 0 を返す。
/// 結合判定が無効なら、バイト数によらず通常の文字幅を返す。
#[inline]
pub(crate) fn run_width(c: char, graphemes: bool) -> u8 {
    let cp = c as u32;
    // よく出る範囲は、表を引かずに決める。表と食い違わないことを試験で確かめている。
    if (0x20..0x7F).contains(&cp) {
        return 1;
    }
    if (0x4E00..=0x9FFF).contains(&cp)
        || (0x3041..=0x3096).contains(&cp)
        || (0x30A0..=0x30FF).contains(&cp)
        || (0x3000..=0x3029).contains(&cp)
        || (0xFF01..=0xFF60).contains(&cp)
    {
        return 2;
    }
    if (0x2500..=0x259f).contains(&cp) {
        return 1;
    }
    // 絵文字のうち、幅 2 が続く大きな範囲。
    if matches!(
        cp,
        0x1f442..=0x1f4fc | 0x1f600..=0x1f64f | 0x1f680..=0x1f6c5 | 0x1f90c..=0x1f93a | 0x1f947..=0x1f9ff
    ) {
        return 2;
    }
    if graphemes && may_join(c) {
        return 0;
    }
    table_width(c)
}

/// 2 バイト文字のうち、1 セルで単独に書けるもの。結合記号の範囲は表で判定する。
#[inline]
pub(crate) fn narrow_two_byte(c: char) -> bool {
    matches!(c, '\u{ae}'..='\u{2ff}' | '\u{370}'..='\u{482}' | '\u{48a}'..='\u{52f}')
        || table_width(c) == 1
}

/// 幅の表を引く。
#[inline]
pub fn table_width(c: char) -> u8 {
    c.width().unwrap_or(0).min(2) as u8
}

/// 文字列の表示幅（セル数）。1 文字ずつの幅を足す。
pub fn str_width(s: &str) -> usize {
    s.chars().map(|c| usize::from(char_width(c))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_ranges_agree_with_table() {
        for cp in 0..=0x10FFFFu32 {
            if let Some(c) = char::from_u32(cp) {
                assert_eq!(char_width(c), table_width(c), "U+{cp:04X}");
                if c.len_utf8() == 2 {
                    assert_eq!(narrow_two_byte(c), table_width(c) == 1, "U+{cp:04X}");
                }
                if c.len_utf8() == 3 {
                    let w = if may_join(c) { 0 } else { table_width(c) };
                    assert_eq!(run_width(c, true), w, "U+{cp:04X}");
                }
                if c < '\u{900}' {
                    assert!(!may_join(c), "U+{cp:04X}");
                }
            }
        }
    }

    #[test]
    fn typical_widths() {
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('あ'), 2);
        assert_eq!(char_width('ア'), 2);
        assert_eq!(char_width('漢'), 2);
        assert_eq!(char_width('ｱ'), 1); // 半角カタカナ
        assert_eq!(char_width('Ａ'), 2); // 全角英字
        assert_eq!(char_width('\u{0301}'), 0); // 結合文字
        assert_eq!(char_width('\u{200D}'), 0); // ZWJ
        assert_eq!(char_width('α'), 1); // 曖昧幅は狭く扱う
        assert_eq!(char_width('─'), 1);
        assert_eq!(char_width('\u{0007}'), 0);
    }
}
