//! タブごとの一時色。スタイルは色番号を持ち続け、描画と照会の時点で色を決める。

use crate::Color;
use std::sync::Arc;

const ANSI: [u32; 16] = [
    0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f,
    0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
];

pub(crate) const FOREGROUND: usize = 256;
const BACKGROUND: usize = 257;
const CURSOR: usize = 258;
type Overrides = [Color; 259];

/// 同期出力で画面を保留している間は、色を変更するまで同じ表を共有する。
#[derive(Clone)]
pub struct Palette {
    ansi: &'static [u32; 16],
    overrides: Option<Arc<Overrides>>,
    generation: u64,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            ansi: &ANSI,
            overrides: None,
            generation: 0,
        }
    }
}

impl Palette {
    /// 描画済みのセルの色も変わるので、変更後は次の描画で全行を更新する。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn set_ansi(&mut self, colors: &'static [u32; 16]) {
        if self.ansi != colors {
            self.ansi = colors;
            self.generation += 1;
        }
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.overrides
            .as_ref()
            .map_or(0, |_| size_of::<Overrides>())
    }

    #[inline]
    fn get(&self, slot: usize) -> Option<u32> {
        let color = self.overrides.as_ref()?[slot];
        (color != Color::DEFAULT).then_some(color.0 & 0xffffff)
    }

    /// 指定された色を 0xRRGGBB に変換する。既定色には描画側が渡す値を使う。
    #[inline]
    pub fn resolve(&self, color: Color, default: u32) -> u32 {
        match color.0 >> 24 {
            1 => self.indexed(color.0 as u8),
            2 => color.0 & 0xffffff,
            _ => default,
        }
    }

    #[inline]
    pub fn indexed(&self, index: u8) -> u32 {
        let i = usize::from(index);
        if let Some(rgb) = self.get(i) {
            return rgb;
        }
        match index {
            0..=15 => self.ansi[i],
            16..=231 => {
                let n = u32::from(index) - 16;
                let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
                level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)
            }
            _ => (8 + u32::from(index - 232) * 10) * 0x010101,
        }
    }

    pub fn foreground(&self, default: u32) -> u32 {
        self.get(FOREGROUND).unwrap_or(default)
    }

    pub fn background(&self, default: u32) -> u32 {
        self.get(BACKGROUND).unwrap_or(default)
    }

    pub fn cursor(&self, default: u32) -> u32 {
        self.get(CURSOR).unwrap_or(default)
    }

    /// 黒も上書きできるよう、未指定は Color::DEFAULT で表す。
    pub(crate) fn set(&mut self, slot: usize, color: Color) {
        if self.overrides.as_ref().map_or(Color::DEFAULT, |p| p[slot]) == color {
            return;
        }
        let table = self
            .overrides
            .get_or_insert_with(|| Arc::new([Color::DEFAULT; 259]));
        Arc::make_mut(table)[slot] = color;
        self.generation += 1;
        if color == Color::DEFAULT && table.iter().all(|&c| c == Color::DEFAULT) {
            self.overrides = None;
        }
    }

    pub(crate) fn reset_indexed(&mut self) {
        if let Some(table) = &mut self.overrides
            && table[..FOREGROUND].iter().any(|&c| c != Color::DEFAULT)
        {
            if table[FOREGROUND..].iter().all(|&c| c == Color::DEFAULT) {
                self.overrides = None;
            } else {
                Arc::make_mut(table)[..FOREGROUND].fill(Color::DEFAULT);
            }
            self.generation += 1;
        }
    }

    pub(crate) fn reset(&mut self) {
        if self.overrides.take().is_some() {
            self.generation += 1;
        }
    }
}

/// #RGB などの等幅指定、各成分が 1〜4 桁の rgb:r/g/b、X11 の色名を受け付ける。
pub(crate) fn parse_color(bytes: &[u8]) -> Option<Color> {
    fn component(s: &[u8]) -> Option<u8> {
        if !(1..=4).contains(&s.len()) || !s.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let value = u32::from_str_radix(std::str::from_utf8(s).ok()?, 16).ok()?;
        let max = (1 << (4 * s.len())) - 1;
        Some(((value * 255 + max / 2) / max) as u8)
    }
    let (r, g, b) = if let Some(hex) = bytes.strip_prefix(b"#") {
        if !matches!(hex.len(), 3 | 6 | 9 | 12) {
            return None;
        }
        let n = hex.len() / 3;
        (&hex[..n], &hex[n..2 * n], &hex[2 * n..])
    } else if let Some(rgb) = bytes.strip_prefix(b"rgb:") {
        let mut fields = rgb.split(|&b| b == b'/');
        let rgb = (fields.next()?, fields.next()?, fields.next()?);
        if fields.next().is_some() {
            return None;
        }
        rgb
    } else {
        return x11_color(bytes);
    };
    Some(Color::rgb(component(r)?, component(g)?, component(b)?))
}

// X.Org rgb 1.1.1 の rgb.txt を小文字の色名順に並べたもの。出典と利用条件は LICENSE。
// 名前ごとのポインターを持たず、各行の位置だけをコンパイル時に記録する。
const X11: &[u8] = include_bytes!("x11-colors.txt");
static OFFSETS: [u16; 782 + 1] = {
    assert!(X11.len() <= u16::MAX as usize);
    let mut offsets = [0; 782 + 1];
    let mut line = 0;
    let mut i = 0;
    while i < X11.len() {
        if X11[i] == b'\n' {
            line += 1;
            offsets[line] = (i + 1) as u16;
        }
        i += 1;
    }
    assert!(line == 782);
    offsets
};

fn x11_color(name: &[u8]) -> Option<Color> {
    let name = name.trim_ascii();
    let mut key = [0; 22]; // 最長は light goldenrod yellow
    let key = key.get_mut(..name.len())?;
    key.copy_from_slice(name);
    key.make_ascii_lowercase();
    let mut first = 0;
    let mut end = OFFSETS.len() - 1;
    while first < end {
        let mid = (first + end) / 2;
        let line = &X11[OFFSETS[mid] as usize..OFFSETS[mid + 1] as usize];
        let line = line.trim_ascii_end(); // CRLF で取り出した場合も同じ色を引く。
        let (candidate, value) = line.split_at(line.len() - 7); // 空白、RGB 6 桁
        match candidate.cmp(key) {
            std::cmp::Ordering::Less => first = mid + 1,
            std::cmp::Ordering::Greater => end = mid,
            std::cmp::Ordering::Equal => {
                let rgb = std::str::from_utf8(&value[1..]).ok()?;
                let [_, r, g, b] = u32::from_str_radix(rgb, 16).ok()?.to_be_bytes();
                return Some(Color::rgb(r, g, b));
            }
        }
    }
    None
}

#[test]
fn every_x11_name_resolves_to_its_listed_rgb() {
    for line in std::str::from_utf8(X11).unwrap().lines() {
        let (name, rgb) = line.rsplit_once(' ').unwrap();
        assert_eq!(
            parse_color(name.as_bytes()),
            parse_color(format!("#{rgb}").as_bytes()),
            "{name}"
        );
    }
}
