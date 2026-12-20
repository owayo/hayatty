//! 画面の 1 セル（8 バイト）。
//!
//! ビットの割り当ては設計文書（端末コアの 3 章）の案に合わせた。
//!
//! | ビット | 内容 |
//! |---|---|
//! | 0〜20 | コードポイント。書記素クラスタのときは、行ごとの表への番号 |
//! | 21〜22 | 幅の種別 |
//! | 23 | 書記素クラスタの印 |
//! | 24〜47 | スタイルの番号 |
//! | 48〜49 | 意味の種別（この試作では使わない） |
//! | 50〜63 | フラグと予約（この試作では使わない） |
//!
//! 値 0 は「何も書かれていないセル」を表す。アプリが書いた空白は U+0020 を持つので、
//! 両者を区別できる。

/// 幅の種別。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum WidthKind {
    /// 1 セルの文字。
    Narrow = 0,
    /// 全角文字の左半分。文字はこちらに入る。
    WideLeft = 1,
    /// 全角文字の右半分。文字は持たない。
    WideRight = 2,
    /// 全角文字が右端に入り切らなかったときに空けた 1 セル。
    WrapPad = 3,
}

/// 画面の 1 セル。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Cell(pub u64);

impl Cell {
    /// 何も書かれていないセル。
    pub const EMPTY: Cell = Cell(0);

    pub const CP_MASK: u64 = (1 << 21) - 1;
    pub const KIND_SHIFT: u32 = 21;
    pub const KIND_MASK: u64 = 0b11 << Self::KIND_SHIFT;
    pub const CLUSTER_BIT: u64 = 1 << 23;
    pub const STYLE_SHIFT: u32 = 24;
    pub const STYLE_BITS: u32 = 24;
    pub const STYLE_MASK: u64 = ((1 << Self::STYLE_BITS) - 1) << Self::STYLE_SHIFT;
    /// コードポイント以外の全ビット。スタイルの切れ目を探すのに使う。
    pub const META_MASK: u64 = !Self::CP_MASK;
    /// 中身（文字、幅の種別、クラスタの印）にあたるビット。スタイルは含まない。
    pub const CONTENT_MASK: u64 = Self::CP_MASK | Self::KIND_MASK | Self::CLUSTER_BIT;

    pub const WIDE_LEFT: u64 = (WidthKind::WideLeft as u64) << Self::KIND_SHIFT;
    pub const WIDE_RIGHT: u64 = (WidthKind::WideRight as u64) << Self::KIND_SHIFT;
    pub const WRAP_PAD: u64 = (WidthKind::WrapPad as u64) << Self::KIND_SHIFT;

    /// スタイルの番号だけを持つ、中身の無いセルを作る。
    #[inline]
    pub const fn blank(style: u32) -> Cell {
        Cell((style as u64) << Self::STYLE_SHIFT)
    }

    /// 1 セルの文字を作る。
    #[inline]
    pub const fn narrow(cp: u32, style: u32) -> Cell {
        Cell(cp as u64 | ((style as u64) << Self::STYLE_SHIFT))
    }

    #[inline]
    pub const fn codepoint(self) -> u32 {
        (self.0 & Self::CP_MASK) as u32
    }

    #[inline]
    pub const fn kind(self) -> WidthKind {
        match (self.0 >> Self::KIND_SHIFT) & 0b11 {
            0 => WidthKind::Narrow,
            1 => WidthKind::WideLeft,
            2 => WidthKind::WideRight,
            _ => WidthKind::WrapPad,
        }
    }

    #[inline]
    pub const fn is_cluster(self) -> bool {
        self.0 & Self::CLUSTER_BIT != 0
    }

    #[inline]
    pub const fn style(self) -> u32 {
        ((self.0 & Self::STYLE_MASK) >> Self::STYLE_SHIFT) as u32
    }

    /// スタイルの番号だけを差し替える。
    #[inline]
    pub const fn with_style(self, style: u32) -> Cell {
        Cell((self.0 & !Self::STYLE_MASK) | ((style as u64) << Self::STYLE_SHIFT))
    }

    /// 何も書かれていないセルか。背景色つきで消去したセルも、ここでは「書かれていない」に入る。
    #[inline]
    pub const fn is_unwritten(self) -> bool {
        self.0 & Self::CONTENT_MASK == 0
    }

    /// クラスタの表への番号を持つセルに変える。幅の種別とスタイルは保つ。
    #[inline]
    pub const fn with_cluster(self, index: u32) -> Cell {
        Cell((self.0 & !Self::CP_MASK) | Self::CLUSTER_BIT | index as u64)
    }
}

impl std::fmt::Debug for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Cell(cp={:#x}, kind={:?}, cluster={}, style={})",
            self.codepoint(),
            self.kind(),
            self.is_cluster(),
            self.style()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_is_eight_bytes() {
        assert_eq!(std::mem::size_of::<Cell>(), 8);
    }

    #[test]
    fn fields_do_not_overlap() {
        let c = Cell(Cell::narrow(0x10FFFF, 0xFF_FFFF).0 | Cell::WIDE_LEFT);
        assert_eq!(c.codepoint(), 0x10FFFF);
        assert_eq!(c.style(), 0xFF_FFFF);
        assert_eq!(c.kind(), WidthKind::WideLeft);
        assert!(!c.is_cluster());
        let c = c.with_cluster(7);
        assert!(c.is_cluster());
        assert_eq!(c.codepoint(), 7);
        assert_eq!(c.kind(), WidthKind::WideLeft);
        assert_eq!(c.style(), 0xFF_FFFF);
    }

    #[test]
    fn written_space_differs_from_unwritten() {
        assert!(Cell::EMPTY.is_unwritten());
        assert!(Cell::blank(5).is_unwritten());
        assert!(!Cell::narrow(0x20, 0).is_unwritten());
        assert!(!Cell(Cell::WIDE_RIGHT).is_unwritten());
        assert!(!Cell(Cell::WRAP_PAD).is_unwritten());
    }
}
