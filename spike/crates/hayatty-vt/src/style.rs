//! 表示属性（スタイル）と、その表。
//!
//! セルはスタイルを番号で指す。同じスタイルは表の中で 1 件にまとめる。
//! 番号 0 は、必ず既定のスタイルである。

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};

/// 色。上位 8 ビットが種別（0: 既定、1: 256 色の番号、2: RGB）。
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[repr(transparent)]
pub struct Color(pub u32);

impl Color {
    pub const DEFAULT: Color = Color(0);

    #[inline]
    pub const fn indexed(index: u8) -> Color {
        Color(0x0100_0000 | index as u32)
    }

    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color(0x0200_0000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32)
    }
}

/// 文字の属性のビット。
pub mod attr {
    pub const BOLD: u16 = 1 << 0;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    pub const REVERSE: u16 = 1 << 4;
    pub const HIDDEN: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    pub const OVERLINE: u16 = 1 << 7;
    pub(super) const UNDERLINE_KIND: u16 = 0b111 << 8;
    /// DECSCA の消去保護。SGR で変更する表示属性とは独立している。
    pub(crate) const PROTECTED: u16 = 1 << 15;
}

/// SGR 4 の副引数と同じ番号を使う。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Underline {
    None = 0,
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
}

/// 1 件のスタイル（16 バイト）。
///
/// link は OSC 8 のリンク番号。0 はリンクなし。履歴にも同じ番号を保存する。
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[repr(C)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub ul: Color,
    pub attrs: u16,
    pub link: u16,
}

impl Style {
    // 従来の単線とリンクの強調は UNDERLINE ビットだけで表す。
    pub fn underline(&self) -> Underline {
        if self.attrs & attr::UNDERLINE == 0 {
            return Underline::None;
        }
        match (self.attrs & attr::UNDERLINE_KIND) >> 8 {
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => Underline::Single,
        }
    }

    pub(crate) fn set_underline(&mut self, kind: Underline) {
        self.attrs &= !(attr::UNDERLINE | attr::UNDERLINE_KIND);
        self.attrs |= match kind {
            Underline::None => 0,
            Underline::Single => attr::UNDERLINE,
            _ => attr::UNDERLINE | ((kind as u16) << 8),
        };
    }

    /// SGR 0 は文字の消去保護と OSC 8 のリンクを維持する。
    pub(crate) fn reset_sgr(self) -> Self {
        Self {
            attrs: self.attrs & attr::PROTECTED,
            link: self.link,
            ..Self::default()
        }
    }

    /// ブロックに書き出すときの大きさ。
    pub const ENCODED_LEN: usize = 16;

    #[inline]
    pub fn is_default(&self) -> bool {
        *self == Style::default()
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.fg.0.to_le_bytes());
        out.extend_from_slice(&self.bg.0.to_le_bytes());
        out.extend_from_slice(&self.ul.0.to_le_bytes());
        out.extend_from_slice(&self.attrs.to_le_bytes());
        out.extend_from_slice(&self.link.to_le_bytes());
    }

    pub fn decode(b: &[u8; Self::ENCODED_LEN]) -> Style {
        Style {
            fg: Color(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            bg: Color(u32::from_le_bytes([b[4], b[5], b[6], b[7]])),
            ul: Color(u32::from_le_bytes([b[8], b[9], b[10], b[11]])),
            attrs: u16::from_le_bytes([b[12], b[13]]),
            link: u16::from_le_bytes([b[14], b[15]]),
        }
    }
}

impl Hash for Style {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64((u64::from(self.fg.0) << 32) | u64::from(self.bg.0));
        state.write_u64(
            (u64::from(self.ul.0) << 32) | (u64::from(self.attrs) << 16) | u64::from(self.link),
        );
    }
}

/// スタイル用の軽いハッシュ。入力は端末の出力から来るが、表の大きさに上限を置くので、
/// 衝突を狙った入力への耐性は求めない。
#[derive(Default)]
pub struct StyleHasher(u64);

impl StyleHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for StyleHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // 文字色と下線色は各入力の上位 32 ビットにある。青が一定でも探索開始位置が
        // 偏らないよう、乗算後の上位 24 ビットを HashMap が使う下位に混ぜる。
        self.0 ^ (self.0 >> 40)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.add(v);
    }
}

pub type StyleMap<V> = HashMap<Style, V, BuildHasherDefault<StyleHasher>>;

/// 画面が使うスタイルの表。
pub struct StyleTable {
    styles: Vec<Style>,
    map: StyleMap<u32>,
}

impl Default for StyleTable {
    fn default() -> Self {
        Self::new()
    }
}

impl StyleTable {
    /// セルの番号の欄（24 ビット）に入る件数の上限。
    pub const MAX_STYLES: usize = 1 << 24;

    pub fn new() -> Self {
        StyleTable {
            styles: vec![Style::default()],
            map: StyleMap::default(),
        }
    }

    /// スタイルの番号を返す。無ければ登録する。
    #[inline]
    pub fn intern(&mut self, style: Style) -> u32 {
        if style.is_default() {
            return 0;
        }
        if let Some(&id) = self.map.get(&style) {
            return id;
        }
        self.insert(style)
    }

    #[cold]
    fn insert(&mut self, style: Style) -> u32 {
        if self.styles.len() >= Self::MAX_STYLES {
            // 番号が尽きたら既定のスタイルで代用する。画面の詰め直しが先に働くので、通常は起きない。
            return 0;
        }
        let id = self.styles.len() as u32;
        self.styles.push(style);
        self.map.insert(style, id);
        id
    }

    #[inline]
    pub fn get(&self, id: u32) -> Style {
        self.styles.get(id as usize).copied().unwrap_or_default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.styles.len()
    }

    /// セルが指す番号の順でスタイルを参照する。検索用のハッシュ表は含まない。
    pub fn entries(&self) -> &[Style] {
        &self.styles
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// 実際に確保しているバイト数（おおよそ。ハッシュ表は 1 件あたりの大きさで見積もる）。
    pub fn allocated_bytes(&self) -> usize {
        self.styles.capacity() * std::mem::size_of::<Style>()
            + self.map.capacity() * (std::mem::size_of::<Style>() + std::mem::size_of::<u32>() + 1)
    }

    /// 使われている番号だけを残して詰め直す。返り値は「古い番号 → 新しい番号」の表。
    ///
    /// `live[i]` が真の番号だけを残す。番号 0 は常に残す。
    pub fn compact(&mut self, live: &[bool]) -> Vec<u32> {
        let mut remap = vec![0u32; self.styles.len()];
        let mut kept = Vec::with_capacity(live.iter().filter(|&&l| l).count() + 1);
        kept.push(Style::default());
        self.map.clear();
        for (old, style) in self.styles.iter().enumerate().skip(1) {
            if live.get(old).copied().unwrap_or(false) {
                let id = kept.len() as u32;
                remap[old] = id;
                self.map.insert(*style, id);
                kept.push(*style);
            }
        }
        self.styles = kept;
        remap
    }

    /// 件数に比べて大きすぎる確保を返す。次に増える分は残す。
    pub(crate) fn shrink(&mut self) {
        self.styles.shrink_to(self.styles.len() * 2);
        self.map.shrink_to(self.map.len() * 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_is_sixteen_bytes() {
        assert_eq!(std::mem::size_of::<Style>(), 16);
    }

    #[test]
    fn style_hash_spreads_foreground_and_underline_colors_across_low_bits() {
        use std::hash::BuildHasher;

        let map = StyleMap::<()>::default();
        let bucket = |style: Style| map.hasher().hash_one(style) as usize & 0xfff;
        let base = Style::default();
        // RGB 全体から色を選ぶ場合と、青を固定して赤と緑だけを変える場合。
        for step in [0x9e37_79b1, 0x100] {
            let mut fg = [false; 4096];
            let mut ul = [false; 4096];
            for i in 0..4096u32 {
                let [_, r, g, b] = i.wrapping_mul(step).to_be_bytes();
                let color = Color::rgb(r, g, b);
                fg[bucket(Style { fg: color, ..base })] = true;
                ul[bucket(Style { ul: color, ..base })] = true;
            }
            let fg = fg.into_iter().filter(|&used| used).count();
            let ul = ul.into_iter().filter(|&used| used).count();
            assert!(fg >= 512 && ul >= 512, "step={step:#x}, fg={fg}, ul={ul}");
        }
    }

    #[test]
    fn intern_returns_same_id_for_same_style() {
        let mut t = StyleTable::new();
        let red = Style {
            fg: Color::indexed(1),
            ..Style::default()
        };
        let blue = Style {
            fg: Color::rgb(0, 0, 255),
            attrs: attr::BOLD,
            ..Style::default()
        };
        assert_eq!(t.intern(Style::default()), 0);
        let a = t.intern(red);
        let b = t.intern(blue);
        assert_ne!(a, 0);
        assert_ne!(a, b);
        assert_eq!(t.intern(red), a);
        assert_eq!(t.get(b), blue);
        assert_eq!(t.len(), 3);
    }

    #[test]
    fn encode_round_trip() {
        let s = Style {
            fg: Color::rgb(1, 2, 3),
            bg: Color::indexed(200),
            ul: Color::rgb(9, 8, 7),
            attrs: attr::ITALIC | attr::UNDERLINE,
            link: 0x1234,
        };
        let mut buf = Vec::new();
        s.encode(&mut buf);
        assert_eq!(buf.len(), Style::ENCODED_LEN);
        let arr: [u8; 16] = buf.try_into().unwrap();
        assert_eq!(Style::decode(&arr), s);
    }

    #[test]
    fn compact_keeps_only_live_styles() {
        let mut t = StyleTable::new();
        let ids: Vec<u32> = (0..10u8)
            .map(|i| {
                t.intern(Style {
                    fg: Color::indexed(i),
                    ..Style::default()
                })
            })
            .collect();
        let mut live = vec![false; t.len()];
        live[ids[3] as usize] = true;
        live[ids[7] as usize] = true;
        let remap = t.compact(&live);
        assert_eq!(t.len(), 3);
        assert_eq!(t.get(remap[ids[3] as usize]).fg, Color::indexed(3));
        assert_eq!(t.get(remap[ids[7] as usize]).fg, Color::indexed(7));
        // 詰め直した後も、同じスタイルは同じ番号になる。
        let again = t.intern(Style {
            fg: Color::indexed(7),
            ..Style::default()
        });
        assert_eq!(again, remap[ids[7] as usize]);
    }
}
