//! 制御シーケンスを、端末コアがどう扱ったかの記録。
//!
//! 記録には 2 つの段階がある。
//!
//! - 実行しなかったシーケンスの件数は、いつも数える。数えるのは、実行しなかった経路だけである。
//! - 実行したものを含む全部の記録は、頼まれたときだけ残す（[`crate::Terminal::set_audit`]）。
//!   実際のセッションの記録を流して、コアが扱えない処理を洗い出すのに使う。
//!
//! どちらにも、上限がある。上限を超えたぶんは、黙って捨てない。件数として残す。
//!
//! - 件数の表は、種類の数に上限がある。超えた後に来た新しい種類は、シーケンスと、シーケンスの
//!   中の指定とに分けて、まとめて数える（[`Unhandled::overflow_sequences`]、
//!   [`Unhandled::overflow_parameters`]）
//! - 全部の記録は、ためておく件数に上限がある（[`MAX_AUDIT_RECORDS`]）。超えて捨てた数は、
//!   [`crate::Counters::audit_dropped`] に残る

use std::collections::HashMap;

/// シーケンスを、どう扱ったか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Outcome {
    /// 実行した。
    Executed,
    /// 一部だけを実行した。複数の指定のうち、扱えないものがあった場合など。
    Partly,
    /// 何であるかは分かったうえで、何もしなかった。画面、カーソル、履歴、応答のどれにも影響しないもの。
    Ignored,
    /// 対応していない。画面などに影響するはずのものと、知らないもの。
    Unsupported,
    /// 形が正しくない。
    Malformed,
    /// 上限を超えたので捨てた。
    Dropped,
}

impl Outcome {
    pub const ALL: [Outcome; 6] = [
        Outcome::Executed,
        Outcome::Partly,
        Outcome::Ignored,
        Outcome::Unsupported,
        Outcome::Malformed,
        Outcome::Dropped,
    ];

    /// 表に書く名前。
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Executed => "実行した",
            Outcome::Partly => "一部を実行した",
            Outcome::Ignored => "分かったうえで無視した",
            Outcome::Unsupported => "対応していない",
            Outcome::Malformed => "形が正しくない",
            Outcome::Dropped => "上限を超えて捨てた",
        }
    }

    /// JSON に書く名前。
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Executed => "executed",
            Outcome::Partly => "partly",
            Outcome::Ignored => "ignored",
            Outcome::Unsupported => "unsupported",
            Outcome::Malformed => "malformed",
            Outcome::Dropped => "dropped",
        }
    }
}

/// シーケンスの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SeqKind {
    /// C0 制御文字。
    C0,
    /// ESC に、中間バイトと終端バイトが続くもの。
    Esc,
    /// CSI。
    Csi,
    /// SGR（`CSI ... m`）の指定 1 つ。
    Sgr,
    /// モードの設定と解除（`CSI ... h`、`CSI ... l`）の、モード 1 つ。
    Mode,
    Osc,
    Dcs,
    Apc,
    Pm,
    Sos,
    /// UTF-8 として正しくないバイト。
    Utf8,
}

impl SeqKind {
    /// シーケンスの中の指定 1 つを表す種類か。件数を足し合わせるときに、シーケンスと分けて数える。
    pub fn is_parameter(self) -> bool {
        matches!(self, SeqKind::Sgr | SeqKind::Mode)
    }
}

/// シーケンスを見分ける値。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SeqKey {
    pub kind: SeqKind,
    /// CSI の先頭の印（`?`、`>`、`=`、`<`）。無ければ 0。
    pub private: u8,
    /// 中間バイト。無い所は 0。DCS では、終端バイトまでに来た最初の 2 バイト。
    pub intermediates: [u8; 2],
    /// 終端バイト。C0 では、その文字コード。
    pub final_byte: u8,
    /// OSC の番号、SGR の番号、モードの番号。無ければ [`SeqKey::NO_NUMBER`]。
    pub number: u32,
}

impl SeqKey {
    pub const NO_NUMBER: u32 = u32::MAX;

    pub fn c0(code: u8) -> SeqKey {
        SeqKey {
            kind: SeqKind::C0,
            private: 0,
            intermediates: [0; 2],
            final_byte: code,
            number: Self::NO_NUMBER,
        }
    }

    pub fn esc(intermediates: [u8; 2], final_byte: u8) -> SeqKey {
        SeqKey {
            kind: SeqKind::Esc,
            private: 0,
            intermediates,
            final_byte,
            number: Self::NO_NUMBER,
        }
    }

    pub fn csi(private: u8, intermediates: [u8; 2], final_byte: u8) -> SeqKey {
        SeqKey {
            kind: SeqKind::Csi,
            private,
            intermediates,
            final_byte,
            number: Self::NO_NUMBER,
        }
    }

    pub fn sgr(number: u32) -> SeqKey {
        SeqKey {
            kind: SeqKind::Sgr,
            private: 0,
            intermediates: [0; 2],
            final_byte: b'm',
            number,
        }
    }

    /// `set` が真なら設定（`h`）、偽なら解除（`l`）。
    pub fn mode(private: u8, number: u32, set: bool) -> SeqKey {
        SeqKey {
            kind: SeqKind::Mode,
            private,
            intermediates: [0; 2],
            final_byte: if set { b'h' } else { b'l' },
            number,
        }
    }

    pub fn osc(number: u32) -> SeqKey {
        SeqKey {
            kind: SeqKind::Osc,
            private: 0,
            intermediates: [0; 2],
            final_byte: 0,
            number,
        }
    }

    /// DCS、APC、PM、SOS。`header` は、中身の先頭の 2 バイト（DCS では、終端バイトまでの印）。
    pub fn string(kind: SeqKind, header: [u8; 2], final_byte: u8) -> SeqKey {
        SeqKey {
            kind,
            private: 0,
            intermediates: header,
            final_byte,
            number: Self::NO_NUMBER,
        }
    }

    pub fn utf8() -> SeqKey {
        SeqKey {
            kind: SeqKind::Utf8,
            private: 0,
            intermediates: [0; 2],
            final_byte: 0,
            number: Self::NO_NUMBER,
        }
    }

    /// 表に書く名前。`CSI ? $ p`、`SGR 53`、`OSC 133` のような形になる。
    pub fn label(&self) -> String {
        let show = |b: u8| -> String {
            match b {
                0 => String::new(),
                b' ' => "SP".to_string(),
                0x21..=0x7E => char::from(b).to_string(),
                _ => format!("0x{b:02X}"),
            }
        };
        let join = |parts: &[String]| -> String {
            parts
                .iter()
                .filter(|p| !p.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        };
        match self.kind {
            SeqKind::C0 => {
                let name = match self.final_byte {
                    0x00 => "NUL",
                    0x05 => "ENQ",
                    0x07 => "BEL",
                    0x08 => "BS",
                    0x09 => "HT",
                    0x0A => "LF",
                    0x0B => "VT",
                    0x0C => "FF",
                    0x0D => "CR",
                    0x0E => "SO",
                    0x0F => "SI",
                    0x7F => "DEL",
                    _ => "",
                };
                if name.is_empty() {
                    format!("C0 0x{:02X}", self.final_byte)
                } else {
                    format!("C0 {name}")
                }
            }
            SeqKind::Esc => join(&[
                "ESC".to_string(),
                show(self.intermediates[0]),
                show(self.intermediates[1]),
                show(self.final_byte),
            ]),
            SeqKind::Csi => join(&[
                "CSI".to_string(),
                show(self.private),
                show(self.intermediates[0]),
                show(self.intermediates[1]),
                show(self.final_byte),
            ]),
            SeqKind::Sgr => format!("SGR {}", self.number),
            SeqKind::Mode => format!(
                "モード {}{} {}",
                show(self.private),
                self.number,
                show(self.final_byte)
            ),
            SeqKind::Osc => {
                if self.number == Self::NO_NUMBER {
                    "OSC（番号なし）".to_string()
                } else {
                    format!("OSC {}", self.number)
                }
            }
            SeqKind::Dcs => join(&[
                "DCS".to_string(),
                show(self.intermediates[0]),
                show(self.intermediates[1]),
                show(self.final_byte),
            ]),
            SeqKind::Apc => join(&["APC".to_string(), show(self.intermediates[0])]),
            SeqKind::Pm => "PM".to_string(),
            SeqKind::Sos => "SOS".to_string(),
            SeqKind::Utf8 => "UTF-8 として正しくないバイト".to_string(),
        }
    }
}

/// 記録 1 件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub key: SeqKey,
    pub outcome: Outcome,
}

/// 種類の数の上限。超えたぶんは、まとめて数える。信頼できない入力で、表が際限なく大きくなるのを防ぐ。
const MAX_UNHANDLED_KEYS: usize = 1024;

/// 全部の記録を残すときの、ためておく件数の上限。
///
/// 取り出さないまま上限に達すると、それより後の記録は捨てる。捨てた数は、
/// [`crate::Counters::audit_dropped`] で分かる。0 でなければ、取り出した記録は全部ではない。
pub const MAX_AUDIT_RECORDS: usize = 1 << 20;

/// C0 制御文字を、実行しなかったときの扱い。文字コードで決まる。
pub(crate) fn c0_outcome(code: u8) -> Outcome {
    match code {
        // SO と SI は、文字集合を切り替える。この試作は、文字集合を持たない。
        0x0E | 0x0F => Outcome::Unsupported,
        // BEL、NUL など。画面には影響しない。
        _ => Outcome::Ignored,
    }
}

/// 実行しなかったシーケンスの件数。
///
/// シーケンスの件数と、その中の指定（SGR の番号、モードの番号）の件数を、両方持つ。
/// 複数の指定を持つシーケンスは、シーケンスとして 1 件、扱えなかった指定ごとに 1 件を数える。
///
/// 種類の数には上限がある。上限を超えた後に来た新しい種類は、種類ごとには数えず、まとめて数える。
/// まとめて数えるぶんも、シーケンスと、シーケンスの中の指定とで、分けて持つ。分けないと、上限を
/// 超えた後だけ、指定の件数がシーケンスの件数に混ざる。
#[derive(Clone, Debug, Default)]
pub struct Unhandled {
    counts: HashMap<(SeqKey, Outcome), u64>,
    /// 種類の数の上限を超えて、まとめて数えた件数。シーケンスのぶん。
    overflow_sequences: u64,
    /// 同じく、シーケンスの中の指定（SGR の番号、モードの番号）のぶん。
    overflow_parameters: u64,
    /// C0 制御文字の件数。文字コードで引く。壊れた入力で大量に来ても遅くならないように、表を引かない。
    c0: [u64; 32],
    /// UTF-8 として正しくないバイトの件数。
    invalid_utf8: u64,
}

impl Unhandled {
    pub(crate) fn bump(&mut self, key: SeqKey, outcome: Outcome) {
        if let Some(n) = self.counts.get_mut(&(key, outcome)) {
            *n += 1;
        } else if self.counts.len() < MAX_UNHANDLED_KEYS {
            self.counts.insert((key, outcome), 1);
        } else if key.kind.is_parameter() {
            self.overflow_parameters += 1;
        } else {
            self.overflow_sequences += 1;
        }
    }

    #[inline]
    pub(crate) fn bump_c0(&mut self, code: u8) {
        self.c0[usize::from(code & 0x1F)] += 1;
    }

    #[inline]
    pub(crate) fn bump_utf8(&mut self) {
        self.invalid_utf8 += 1;
    }

    /// 種類ごとの件数。順は決まっていない。
    pub fn iter(&self) -> impl Iterator<Item = (SeqKey, Outcome, u64)> + '_ {
        let c0 = self
            .c0
            .iter()
            .enumerate()
            .filter(|&(_, &n)| n != 0)
            .map(|(code, &n)| (SeqKey::c0(code as u8), c0_outcome(code as u8), n));
        let utf8 = (self.invalid_utf8 != 0).then_some((
            SeqKey::utf8(),
            Outcome::Malformed,
            self.invalid_utf8,
        ));
        self.counts
            .iter()
            .map(|(&(k, o), &n)| (k, o, n))
            .chain(c0)
            .chain(utf8)
    }

    /// あるシーケンスの、ある扱いの件数。
    pub fn count(&self, key: SeqKey, outcome: Outcome) -> u64 {
        match key.kind {
            SeqKind::C0 if c0_outcome(key.final_byte) == outcome => {
                self.c0[usize::from(key.final_byte & 0x1F)]
            }
            SeqKind::Utf8 if outcome == Outcome::Malformed => self.invalid_utf8,
            SeqKind::C0 | SeqKind::Utf8 => 0,
            _ => self.counts.get(&(key, outcome)).copied().unwrap_or(0),
        }
    }

    /// 実行しなかったエスケープシーケンスの件数。C0 制御文字、正しくないバイト、シーケンスの中の
    /// 指定は含めない。種類の数の上限を超えて、まとめて数えたシーケンスを含む。
    pub fn sequences(&self) -> u64 {
        self.counts
            .iter()
            .filter(|((k, _), _)| !k.kind.is_parameter())
            .map(|(_, &n)| n)
            .sum::<u64>()
            + self.overflow_sequences
    }

    /// 実行しなかった、シーケンスの中の指定（SGR の番号、モードの番号）の件数。種類の数の上限を
    /// 超えて、まとめて数えた指定を含む。
    pub fn parameters(&self) -> u64 {
        self.counts
            .iter()
            .filter(|((k, _), _)| k.kind.is_parameter())
            .map(|(_, &n)| n)
            .sum::<u64>()
            + self.overflow_parameters
    }

    /// 種類の数の上限を超えて、まとめて数えた件数。シーケンスと、シーケンスの中の指定の合計。
    ///
    /// 0 でなければ、[`Self::iter`] と [`Self::count`] が返す種類ごとの件数は、全部ではない。
    pub fn overflow(&self) -> u64 {
        self.overflow_sequences + self.overflow_parameters
    }

    /// 種類の数の上限を超えて、まとめて数えたシーケンスの件数。
    pub fn overflow_sequences(&self) -> u64 {
        self.overflow_sequences
    }

    /// 種類の数の上限を超えて、まとめて数えた、シーケンスの中の指定の件数。
    pub fn overflow_parameters(&self) -> u64 {
        self.overflow_parameters
    }

    pub(crate) fn clear(&mut self) {
        *self = Unhandled::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_read_like_the_sequences() {
        assert_eq!(SeqKey::c0(0x07).label(), "C0 BEL");
        assert_eq!(SeqKey::c0(0x01).label(), "C0 0x01");
        assert_eq!(SeqKey::esc([b'(', 0], b'B').label(), "ESC ( B");
        assert_eq!(SeqKey::esc([0, 0], b'=').label(), "ESC =");
        assert_eq!(SeqKey::csi(b'?', [b'$', 0], b'p').label(), "CSI ? $ p");
        assert_eq!(SeqKey::csi(0, [b' ', 0], b'q').label(), "CSI SP q");
        assert_eq!(SeqKey::csi(0, [0, 0], b'L').label(), "CSI L");
        assert_eq!(SeqKey::sgr(53).label(), "SGR 53");
        assert_eq!(SeqKey::mode(b'?', 2004, true).label(), "モード ?2004 h");
        assert_eq!(SeqKey::mode(0, 4, false).label(), "モード 4 l");
        assert_eq!(SeqKey::osc(133).label(), "OSC 133");
        assert_eq!(
            SeqKey::string(SeqKind::Dcs, [b'$', 0], b'q').label(),
            "DCS $ q"
        );
    }

    #[test]
    fn counts_are_bounded() {
        let mut u = Unhandled::default();
        for i in 0..(MAX_UNHANDLED_KEYS as u32 + 10) {
            u.bump(SeqKey::osc(i), Outcome::Unsupported);
        }
        u.bump(SeqKey::osc(1), Outcome::Unsupported);
        assert_eq!(u.count(SeqKey::osc(1), Outcome::Unsupported), 2);
        assert_eq!(u.overflow(), 10);
        assert_eq!(u.sequences(), MAX_UNHANDLED_KEYS as u64 + 11);
        assert_eq!(u.iter().count(), MAX_UNHANDLED_KEYS);
    }

    #[test]
    fn overflow_is_counted_separately_for_sequences_and_parameters() {
        let mut u = Unhandled::default();
        // 上限まで、シーケンスの種類で埋める。
        for i in 0..MAX_UNHANDLED_KEYS as u32 {
            u.bump(SeqKey::osc(i), Outcome::Unsupported);
        }
        assert_eq!(u.overflow(), 0);
        // 上限を超えた後の、新しい種類。指定が 3 件と、シーケンスが 2 件。
        for n in [200, 201, 202] {
            u.bump(SeqKey::sgr(n), Outcome::Unsupported);
        }
        u.bump(SeqKey::mode(b'?', 9999, true), Outcome::Unsupported);
        u.bump(SeqKey::csi(0, [0; 2], b'm'), Outcome::Partly);
        u.bump(SeqKey::osc(50_000), Outcome::Unsupported);
        assert_eq!(u.overflow_parameters(), 4);
        assert_eq!(u.overflow_sequences(), 2);
        assert_eq!(u.overflow(), 6);
        // シーケンスの件数に、指定の件数が混ざらない。
        assert_eq!(u.sequences(), MAX_UNHANDLED_KEYS as u64 + 2);
        assert_eq!(u.parameters(), 4);
        // すでに表にある種類は、上限を超えた後も、種類ごとに数える。
        u.bump(SeqKey::osc(7), Outcome::Unsupported);
        assert_eq!(u.count(SeqKey::osc(7), Outcome::Unsupported), 2);
        assert_eq!(u.overflow(), 6);
        u.clear();
        assert_eq!(u.overflow(), 0);
        assert_eq!(u.sequences(), 0);
        assert_eq!(u.parameters(), 0);
    }

    #[test]
    fn control_characters_and_bad_bytes_are_counted_without_the_table() {
        let mut u = Unhandled::default();
        for _ in 0..3 {
            u.bump_c0(0x07);
        }
        u.bump_c0(0x0E);
        u.bump_utf8();
        u.bump(SeqKey::sgr(53), Outcome::Unsupported);
        u.bump(SeqKey::csi(0, [0; 2], b'm'), Outcome::Partly);
        assert_eq!(u.count(SeqKey::c0(0x07), Outcome::Ignored), 3);
        assert_eq!(u.count(SeqKey::c0(0x07), Outcome::Unsupported), 0);
        assert_eq!(u.count(SeqKey::c0(0x0E), Outcome::Unsupported), 1);
        assert_eq!(u.count(SeqKey::utf8(), Outcome::Malformed), 1);
        // シーケンスの中の指定は、シーケンスの件数に含めない。
        assert_eq!(u.sequences(), 1);
        assert_eq!(u.iter().count(), 5);
        u.clear();
        assert_eq!(u.iter().count(), 0);
    }
}
