//! 一様な色を重ねた結果の表。端末の背景は同じ色が続くので、混ぜる計算を繰り返さない。

/// `color` を `alpha` で重ねたときの、元の明るさごとの画素。各チャンネルの値を 1 つにまとめる。
pub(crate) struct Table {
    color: u32,
    alpha: u8,
    levels: [u32; 256],
}

impl Table {
    /// `mix` は並んだ画素に色を重ねる。描画に使う API の丸めを、そのまま写す。
    pub(crate) fn new(
        color: u32,
        alpha: u8,
        mix: impl FnOnce(&mut [u32; 256]) -> bool,
    ) -> Option<Self> {
        let mut levels = std::array::from_fn(|level| level as u32 * 0x010101);
        mix(&mut levels).then_some(Self {
            color,
            alpha,
            levels,
        })
    }

    pub(crate) fn matches(&self, color: u32, alpha: u8) -> bool {
        (self.color, self.alpha) == (color, alpha)
    }

    fn pixel(&self, pixel: u32) -> u32 {
        let level = |shift: u32| self.levels[(pixel >> shift) as usize & 255];
        level(16) & 0xff0000 | level(8) & 0xff00 | level(0) & 0xff
    }

    /// 幅 `stride` の画素のうち、`[x, y, w, h]` と重なる所だけを塗る。
    pub(crate) fn apply(&self, pixels: &mut [u32], stride: usize, [x, y, w, h]: [i32; 4]) {
        let clip = |start: i32, len: i32, limit: usize| {
            let at = |n: i32| (n.max(0) as usize).min(limit);
            at(start)..at(start.saturating_add(len)).max(at(start))
        };
        let rows = clip(y, h, pixels.len() / stride);
        let columns = clip(x, w, stride);
        let mut last = (0, self.pixel(0));
        for line in pixels[rows.start * stride..rows.end * stride].chunks_exact_mut(stride) {
            for pixel in &mut line[columns.clone()] {
                if *pixel != last.0 {
                    last = (*pixel, self.pixel(*pixel));
                }
                *pixel = last.1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 試験用の丸め。Windows の試験では AlphaBlend の結果と比べる。
    fn mix(color: u32, alpha: u32, pixel: u32) -> u32 {
        [16, 8, 0].into_iter().fold(0, |out, shift| {
            let [new, old] = [color, pixel].map(|c| (c >> shift) & 255);
            out | ((new * alpha + old * (255 - alpha) + 127) / 255) << shift
        })
    }

    #[test]
    fn a_table_blends_every_channel_once_and_stays_inside_the_bitmap() {
        let (color, alpha) = (0x4080f0, 36);
        let table = Table::new(color, alpha as u8, |levels| {
            levels.iter_mut().for_each(|p| *p = mix(color, alpha, *p));
            true
        })
        .unwrap();
        // 同じ色の連続と、すべて違う色を混ぜる。
        let source: Vec<u32> = (0..20 * 12)
            .map(|i| {
                if i % 7 < 4 {
                    0x101820
                } else {
                    (i * 0x0d_3b17) & 0xffffff
                }
            })
            .collect();
        for area in [
            [0, 0, 20, 12],
            [3, 2, 9, 5],
            [-4, -3, 8, 9],
            [15, 8, 40, 40],
            [20, 0, 5, 5],
            [0, 12, 5, 5],
            [2, 2, 0, 5],
            [2, 2, 5, -1],
        ] {
            let mut pixels = source.clone();
            table.apply(&mut pixels, 20, area);
            let [x, y, w, h] = area;
            for (i, (pixel, old)) in pixels.iter().zip(&source).enumerate() {
                let (px, py) = (i as i32 % 20, i as i32 / 20);
                let inside = (x..x + w).contains(&px) && (y..y + h).contains(&py);
                let expected = if inside {
                    mix(color, alpha, *old)
                } else {
                    *old
                };
                assert_eq!(*pixel, expected, "{area:?} at {px},{py}");
            }
        }
        assert!(table.matches(color, 36));
        assert!(!table.matches(color, 37) && !table.matches(color + 1, 36));
        assert!(Table::new(color, 36, |_| false).is_none());
    }
}
