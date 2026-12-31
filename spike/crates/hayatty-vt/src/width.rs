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

// 幅 2 の句読点、かな、漢字かどうかを、2 つの形で判定する。結果はどの文字でも同じで、速い形が CPU で違う。
// 間にある結合文字などの幅は表に任せる。範囲を直すときは両方を直す。
// 関数にすると `run_width` に展開された後の命令列が変わるので、マクロにして式のまま埋め込む。

/// 句読点から漢字までの範囲から、例外を除く形。
macro_rules! japanese_by_exclusion {
    ($cp:expr) => {
        (0x3000..=0x9FFF).contains(&$cp)
            && !(0x302A..=0x3040).contains(&$cp)
            && !(0x3097..=0x309F).contains(&$cp)
            && !(0x3100..=0x4DFF).contains(&$cp)
    };
}

/// 漢字、ひらがな、カタカナ、句読点の範囲を `|` でまとめる形。
macro_rules! japanese_by_union {
    ($cp:expr) => {
        (0x4E00..=0x9FFF).contains(&$cp)
            | (0x3041..=0x3096).contains(&$cp)
            | (0x30A0..=0x30FF).contains(&$cp)
            | (0x3000..=0x3029).contains(&$cp)
    };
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
    // x86_64 の Ryzen 7 5700X では、範囲を分けて調べると、かなと漢字が入れ替わるたびに分岐の予測が外れた。
    // aarch64 の Apple M2 では、例外を除く形にすると、1 文字あたり約 16% 遅かった。
    // 測ったのはこの 2 つだけで、ほかの CPU では測っていない。
    if cfg!(target_arch = "x86_64") {
        if japanese_by_exclusion!(cp) {
            return 2;
        }
    } else if japanese_by_union!(cp) {
        return 2;
    }
    if (0xFF01..=0xFF60).contains(&cp) {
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
    // ソフトハイフンは ConPTY に合わせて 1 セルと数える。
    if c == '\u{00AD}' {
        return 1;
    }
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

    /// `run_width` は CPU ごとに片方の形だけを使う。もう片方との食い違いを、どの環境でも見つける。
    #[test]
    fn japanese_checks_agree_for_every_character() {
        for c in '\0'..=char::MAX {
            let cp = c as u32;
            assert_eq!(
                japanese_by_exclusion!(cp),
                japanese_by_union!(cp),
                "U+{cp:04X}"
            );
        }
    }

    #[test]
    fn japanese_widths_at_range_edges() {
        for (first, widths) in [
            (0x2FFF, [2, 2]),
            (0x3029, [2, 0]),
            (0x3040, [1, 2]),
            (0x3096, [2, 1]),
            (0x3099, [0, 0]), // 結合する濁点と半濁点
            (0x309F, [2, 2]),
            (0x30FF, [2, 1]),
            (0x4DFF, [2, 2]),
            (0x9FFF, [2, 2]),
            (0xFF00, [1, 2]),
            (0xFF60, [2, 1]),
        ] {
            for (cp, width) in (first..).zip(widths) {
                let c = char::from_u32(cp).unwrap();
                assert_eq!(run_width(c, true), width, "U+{cp:04X}");
            }
        }
    }

    #[test]
    fn soft_hyphen_occupies_one_cell_on_screen_and_in_history() {
        let text = "co\u{00AD}op";
        assert_eq!(crate::wrap::row_count(text, false, 4), 2);
        for chunk in [1, text.len()] {
            let mut term = crate::Terminal::new(8, 2, crate::HistoryConfig::default());
            for bytes in text.as_bytes().chunks(chunk) {
                term.feed(bytes);
            }
            term.feed(b"\x1b[6n");
            assert_eq!(term.take_replies(), b"\x1b[1;6R");
            let start = term.text_pos_of(0, 2);
            let end = term.text_pos_of(0, 3);
            assert_eq!(term.extract_text(start, end), "\u{00AD}");
            term.feed(b"\r\n\r\n");
            assert_eq!(term.history_mut().line_text(0).as_deref(), Some(text));
            assert_eq!(term.extract_text(start, end), "\u{00AD}");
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
        assert_eq!(char_width('\u{00AD}'), 1); // ソフトハイフン
        assert_eq!(char_width('\u{200B}'), 0); // ゼロ幅スペース
        assert_eq!(char_width('α'), 1); // 曖昧幅は狭く扱う
        assert_eq!(char_width('─'), 1);
        assert_eq!(char_width('\u{0007}'), 0);
    }
}
