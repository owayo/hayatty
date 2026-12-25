//! 角丸の罫線。直線部分は ─ │ と同じ矩形を使い、曲がる部分だけを 4 分円で埋める。
use super::Canvas;

pub(crate) const MAX_RADIUS: usize = 6;

// 半径 r の外円と r - 1 の内円の間を塗る。各画素の 4×4 点をコンパイル時に
// 調べ、1 倍と 2 倍の全サイズ・全方向で約 1 KiB の濃淡表を共有する。
const fn masks<const N: usize>(scale: usize) -> [[[u8; N]; N]; MAX_RADIUS] {
    let mut table = [[[0; N]; N]; MAX_RADIUS];
    let mut r = 1;
    while r <= MAX_RADIUS {
        let size = r * scale;
        let outer = (size * 8).pow(2);
        let inner = ((size - scale) * 8).pow(2);
        let mut y = 0;
        while y < size {
            let mut x = 0;
            while x < size {
                let mut hits = 0;
                let mut i = 0;
                while i < 16 {
                    let dx = 8 * x + 2 * (i % 4) + 1;
                    let dy = 8 * y + 2 * (i / 4) + 1;
                    let d = dx * dx + dy * dy;
                    if inner <= d && d <= outer {
                        hits += 1;
                    }
                    i += 1;
                }
                table[r - 1][y][x] = ((hits * 255 + 8) / 16) as u8;
                x += 1;
            }
            y += 1;
        }
        r += 1;
    }
    table
}

#[derive(Clone, Copy)]
pub(crate) struct Corner {
    pub cell: [i32; 4],
    pub x: i32,
    pub y: i32,
    pub size: i32,
    left: bool,
    up: bool,
}

impl Corner {
    pub(crate) fn new([x, y, w, h]: [i32; 4], ch: char) -> Self {
        let left = matches!(ch, '╮' | '╯');
        let up = matches!(ch, '╰' | '╯');
        let (mx, my) = (x + w / 2, y + h / 2);
        // 左右のどちらにも、セル端に 1 画素以上の直線を残す。
        let size = (w / 2 - 1).clamp(0, MAX_RADIUS as i32);
        Self {
            cell: [x, y, w, h],
            x: if left { mx + 1 - size } else { mx },
            y: if up { my + 1 - size } else { my },
            size,
            left,
            up,
        }
    }

    pub(crate) fn index(self) -> usize {
        usize::from(self.left) + 2 * usize::from(self.up)
    }

    pub(crate) fn arms(self) -> [[i32; 4]; 2] {
        let [x, y, w, h] = self.cell;
        let (mx, my) = (x + w / 2, y + h / 2);
        let horizontal = if self.left {
            [x, my, self.x - x, 1]
        } else {
            [mx + self.size, my, x + w - mx - self.size, 1]
        };
        let vertical = if self.up {
            [mx, y, 1, self.y - y]
        } else {
            [mx, my + self.size, 1, y + h - my - self.size]
        };
        [horizontal, vertical]
    }

    pub(crate) fn samples(self, scale: usize, mut emit: impl FnMut(usize, usize, u8)) {
        const SINGLE: [[[u8; MAX_RADIUS]; MAX_RADIUS]; MAX_RADIUS] = masks(1);
        const DOUBLE: [[[u8; MAX_RADIUS * 2]; MAX_RADIUS * 2]; MAX_RADIUS] = masks(2);
        let r = self.size as usize - 1;
        let n = self.size as usize * scale;
        for y in 0..n {
            let dy = if self.up { y } else { n - 1 - y };
            for x in 0..n {
                let dx = if self.left { x } else { n - 1 - x };
                let alpha = if scale == 1 {
                    SINGLE[r][dy][dx]
                } else {
                    DOUBLE[r][dy][dx]
                };
                emit(x, y, alpha);
            }
        }
    }
}

pub(crate) fn draw(c: &mut impl Canvas, cell: [i32; 4], ch: char, (ink, bg): (u32, u32)) {
    let corner = Corner::new(cell, ch);
    if corner.size > 0 && c.rounded_corner(corner, ink) {
        return;
    }
    for [x, y, w, h] in corner.arms() {
        c.rect(x, y, w, h, 0, ink);
    }
    if corner.size == 0 {
        return;
    }
    // 画像を使えない描画先でも、同じ濃淡と表示中の背景色で描く。
    corner.samples(1, |dx, dy, alpha| {
        if alpha != 0 {
            let color = crate::theme::mix_ratio(bg, ink, u32::from(alpha), 255);
            c.rect(corner.x + dx as i32, corner.y + dy as i32, 1, 1, 0, color);
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::{
        app::*,
        paint::{Canvas, terminal_rows},
        preferences::Fonts,
    };

    /// 全方向・全半径の角。曲線だけを試すので、直線を求めるためのセルは使わない。
    #[cfg(target_os = "macos")]
    pub(crate) fn corners() -> impl Iterator<Item = super::Corner> {
        (0..4 * super::MAX_RADIUS).map(|i| super::Corner {
            cell: [0; 4],
            x: 2,
            y: 3,
            size: 1 + i as i32 / 4,
            left: i & 1 != 0,
            up: i & 2 != 0,
        })
    }

    pub(crate) fn draw(a: &App, c: &mut impl Canvas, separate: bool) {
        c.rect(0, 0, a.width, a.height, 0, a.colors().base);
        if separate {
            for row in 0..3 {
                terminal_rows(a, c, row..row + 1);
            }
        } else {
            terminal_rows(a, c, 0..3);
        }
    }

    pub(crate) fn check<T: Copy + Eq + std::fmt::Debug>(
        mut render: impl FnMut(&App, usize, bool) -> Vec<T>,
    ) {
        let mut a = crate::app::tests::app();
        a.sidebar = false;
        let t = &mut a.tab_mut().term;
        t.resize(3, 3);
        // 下辺は前景と背景を逆に指定してから反転。上辺と同じ色でつながる。
        t.feed(
            concat!(
                "\x1b[38;2;240;180;120;48;2;30;50;70m╭─╮\r\n│ │\r\n",
                "\x1b[1;3;7;38;2;30;50;70;48;2;240;180;120m╰─╯",
            )
            .as_bytes(),
        );
        #[cfg(target_os = "macos")]
        let names = ["Menlo", "FiraCode-Regular", "MesloLGS NF"];
        #[cfg(windows)]
        let names = [crate::preferences::FontTarget::Latin.default_name()];
        for name in names {
            // 設定画面と同じく、未導入の書体は既定の書体で測る。
            let mut doc = toml_edit::DocumentMut::new();
            doc["terminal-font-latin"] = toml_edit::value(name);
            a.font = Fonts::load(&doc);
            for size in 10..=24 {
                a.font.terminal_size = size;
                let (cw, lh) = (a.font.cell_width(), a.font.line_height());
                a.width = PAD + 3 * cw;
                a.height = TOP + 3 * lh;
                for scale in [1, 2] {
                    for selected in [false, true] {
                        a.selection = selected.then_some(Selection::Drag((0, 0), (2, 3)));
                        let full = render(&a, scale, false);
                        assert!(
                            full == render(&a, scale, true),
                            "{name} {size} pt, {scale}x"
                        );
                        assert_pixels(&a, name, scale, &full);
                    }
                }
            }
        }
    }

    fn assert_pixels<T: Copy + Eq + std::fmt::Debug>(
        a: &App,
        name: &str,
        scale: usize,
        full: &[T],
    ) {
        let left = PAD as usize * scale;
        let top = TOP as usize * scale;
        let stride = a.width as usize * scale;
        let pixel = |x: usize, y: usize| full[(top + y) * stride + left + x];
        let size = a.font.terminal_size;
        let w = a.font.cell_width() as usize * scale;
        let h = a.font.line_height() as usize * scale;
        let mx = a.font.cell_width() as usize / 2 * scale;
        let my = h / 2;
        let bg = pixel(w, 0);
        let fg = pixel(w, my);
        assert_ne!(fg, bg);
        // 両側のセルで同じ画素だけが線の色で、それ以外はすべて背景色になる。
        for edge in [w, 2 * w] {
            for y in (0..h).chain(2 * h..3 * h) {
                let expected = if (my..my + scale).contains(&(y % h)) {
                    fg
                } else {
                    bg
                };
                assert_eq!(
                    [pixel(edge - 1, y), pixel(edge, y)],
                    [expected; 2],
                    "{name} {size} pt, {scale}x at x={edge}, y={y}"
                );
            }
        }
        for edge in [h, 2 * h] {
            for x in (0..w).chain(2 * w..3 * w) {
                let expected = if (mx..mx + scale).contains(&(x % w)) {
                    fg
                } else {
                    bg
                };
                assert_eq!(
                    [pixel(x, edge - 1), pixel(x, edge)],
                    [expected; 2],
                    "{name} {size} pt, {scale}x at x={x}, y={edge}"
                );
            }
        }
        // 角の向きと濃淡も確かめる。基準は左上の曲線で、ほかの 3 方向はその鏡像。
        let mut antialiased = false;
        assert_ne!(pixel(mx, my), fg);
        for dx in 0..w - mx {
            for dy in 0..w - mx {
                let p = pixel(mx + dx, my + dy);
                antialiased |= p != fg && p != bg;
                let right = 2 * w + mx + scale - 1 - dx;
                let bottom = 2 * h + my + scale - 1 - dy;
                assert_eq!(
                    [
                        pixel(right, my + dy),
                        pixel(mx + dx, bottom),
                        pixel(right, bottom)
                    ],
                    [p; 3]
                );
            }
        }
        assert!(antialiased, "{name} {size} pt, {scale}x");
    }
}
