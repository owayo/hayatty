//! 横に並ぶ半分のブロック文字を、1 セルが 1 × 2 画素の画像にまとめ、1 回で描く。
use super::*;
use crate::paint::HalfColors;

impl AppKitSurface<'_> {
    pub(super) fn draw_half_blocks(
        &mut self,
        [x, y, w, h]: [i32; 4],
        colors: &[HalfColors],
    ) -> bool {
        // 塗らない半分は、透けた画素にする。
        let row = |half: usize| {
            colors
                .iter()
                .map(move |cell| cell[half].map_or(0, |rgb| 0xff00_0000 | rgb).to_le_bytes())
        };
        let pixels: Vec<_> = row(0).chain(row(1)).collect();
        let bitmap = Arc::new(Bitmap {
            width: colors.len() as i32,
            height: 2,
            opaque: false,
            pixels: pixels.into_flattened().into(),
        });
        let Some(image) = image_of(&bitmap) else {
            return false;
        };
        let cells = [x, y, colors.len() as i32 * w, h];
        self.make_way(cells);
        let Some(pass) = &mut self.pass else {
            return false;
        };
        // 画像の 2 行の境目を、1 セルずつ塗るときの上下の境目に合わせる。行の高さが奇数なら
        // 下半分が 1 高いので、画像は行の上へ 1 はみ出し、そこは切り取られる。
        let lower = h - h / 2;
        let area = rect(x, y + h - 2 * lower, cells[2], 2 * lower);
        pass.draw_image(&image, area, cells);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    /// `JOIN` が false なら、半分のブロック文字も 1 セルずつ描く。
    struct Rows<'a, const JOIN: bool>(AppKitSurface<'a>);

    impl<const JOIN: bool> Canvas for Rows<'_, JOIN> {
        const SINGLE_GLYPH_RUNS: bool = true;
        const HALF_BLOCKS: bool = JOIN;
        fn half_blocks(&mut self, cell: [i32; 4], colors: &[HalfColors]) -> bool {
            self.0.half_blocks(cell, colors)
        }
        fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
            self.0.rect(x, y, w, h, radius, color);
        }
        fn text(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) {
            self.0.text(x, y, font, color, text);
        }
        fn text_width(&self, font: Font, text: &str) -> i32 {
            self.0.text_width(font, text)
        }
        fn ui_icon(&mut self, x: i32, y: i32, kind: UiIcon, light: bool) {
            self.0.ui_icon(x, y, kind, light);
        }
        fn ascii_run(&mut self, x: i32, y: i32, font: Font, color: u32, bytes: &[u8]) -> bool {
            self.0.ascii_run(x, y, font, color, bytes)
        }
        fn wide_run(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) -> bool {
            self.0.wide_run(x, y, font, color, text)
        }
    }

    /// 描画先の画素。広色域の画面だけが 16 ビット浮動小数を使う。
    #[derive(Clone, Copy, Debug)]
    enum Format {
        Window,
        Device,
        Wide,
    }

    const FORMATS: [Format; 3] = [Format::Window, Format::Device, Format::Wide];

    impl Format {
        fn draw(self, (w, h): (i32, i32), scale: usize, draw: impl FnOnce()) -> Vec<u8> {
            let (w, h) = (w as usize * scale, h as usize * scale);
            let scale = scale as f64;
            match self {
                Self::Window => window_bytes(w, h, scale, draw),
                Self::Device => bitmap_bytes(w, h, scale, false, draw),
                Self::Wide => bitmap_bytes(w, h, scale, true, draw),
            }
        }

        /// 8 ビットでは 1 バイトも違わない。広色域では、画像と塗り色で色の変換の丸めが違う。
        fn matches(self, joined: &[u8], apart: &[u8]) -> bool {
            if !matches!(self, Self::Wide) {
                return joined == apart;
            }
            let value = |bytes: [u8; 2]| {
                let n = u16::from_le_bytes(bytes);
                f32::from(n & 0x3ff | 0x400) * 2f32.powi(i32::from(n >> 10 & 31) - 25)
            };
            let (joined, apart) = (joined.as_chunks().0, apart.as_chunks().0);
            let mut pairs = joined.iter().zip(apart);
            pairs.all(|(&p, &q)| p == q || (value(p) - value(q)).abs() <= 1. / 255.)
        }
    }

    fn random(seed: &mut u32, n: u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        (*seed >> 8) % n
    }

    // 文字に挟まれた並び、塗らない半分、選択が途中にかかる並びを混ぜる。
    #[test]
    fn rows_look_the_same_as_drawing_each_cell() {
        const ROWS: usize = 40;
        autoreleasepool(|_| {
            let mut seed = 0x2545_f491;
            let mut pick = |n: u32| random(&mut seed, n);
            let mut rows = Vec::new();
            for _ in 0..ROWS {
                let mut row = String::new();
                for _ in 0..50 {
                    let style = ["0", "0;1", "0;7"][pick(3) as usize];
                    // 塗らない半分と塗る半分を並べるため、既定の色も混ぜる。
                    let mut color = |kind: u32| match pick(4) {
                        0 => format!("{kind}9"),
                        _ => format!("{kind}8;2;{};{};{}", pick(256), pick(256), pick(256)),
                    };
                    let (ink, back) = (color(3), color(4));
                    let part = match pick(24) {
                        0 => "_j_",
                        1 => "日W",
                        2 => "█",
                        3 => "  ",
                        n if n % 2 == 0 => "▀",
                        _ => "▄",
                    };
                    row += &format!("\x1b[{style};{ink};{back}m{part}");
                }
                rows.push(row);
            }
            let fonts = test_fonts();
            let mut a = crate::app::tests::app();
            // 書体と同じ大きさのセルにする。広いセルでは、隣までにじまない。
            a.font.terminal_size = 13;
            a.tab_mut().term = hayatty_vt::Terminal::new(60, ROWS, Default::default());
            a.tab_mut().term.feed(b"\x1b[?7l");
            a.tab_mut().term.feed(rows.join("\x1b[m\r\n").as_bytes());
            a.selection = Some(crate::app::Selection::Drag((3, 20), (ROWS - 9, 33)));
            let size = (a.width, TOP + ROWS as i32 * a.font.line_height());
            fn paint<const JOIN: bool>(a: &App, fonts: &Rc<FontSet>, height: i32) {
                let mut c = Rows::<JOIN>(surface(&a.font, fonts));
                c.rect(0, 0, a.width, height, 0, a.colors().base);
                paint::terminal_rows(a, &mut c, 0..ROWS);
            }
            for format in FORMATS {
                for scale in [1, 2] {
                    let joined = format.draw(size, scale, || paint::<true>(&a, &fonts, size.1));
                    let apart = format.draw(size, scale, || paint::<false>(&a, &fonts, size.1));
                    assert!(format.matches(&joined, &apart), "{format:?}, {scale}x");
                }
            }
        });
    }

    // 画像を広げても、上下とセルの境目がずれたり、にじんだりしない。
    #[test]
    fn halves_meet_at_the_same_edge_at_every_cell_size() {
        autoreleasepool(|_| {
            let settings = crate::preferences::Fonts::defaults();
            let fonts = test_fonts();
            let mut seed = 0x2545_f491;
            for (w, h) in [(8, 16), (9, 17), (7, 15), (13, 26)] {
                for cells in [1, 8, 175, 1000] {
                    let mut half = || {
                        let color = random(&mut seed, 1 << 24);
                        (!color.is_multiple_of(5)).then_some(color)
                    };
                    let colors: Vec<HalfColors> = (0..cells).map(|_| [half(), half()]).collect();
                    let size = (cells * w + 6, 2 * h);
                    let paint = |draw: &dyn Fn(&mut AppKitSurface<'_>)| {
                        let mut c = surface(&settings, &fonts);
                        c.rect(0, 0, size.0, size.1, 0, 0x406080);
                        // 並びの左端を、控えた文字に重ねる。
                        assert!(c.ascii_run(0, h / 2, Font::Mono, 0xffffff, b"W"));
                        draw(&mut c);
                    };
                    let joined = |c: &mut AppKitSurface<'_>| {
                        assert!(c.half_blocks([3, h / 2, w, h], &colors));
                    };
                    let apart = |c: &mut AppKitSurface<'_>| {
                        let half = h / 2;
                        for (x, &[upper, lower]) in (3..).step_by(w as usize).zip(&colors) {
                            if let Some(color) = upper {
                                c.rect(x, half, w, half, 0, color);
                            }
                            if let Some(color) = lower {
                                c.rect(x, 2 * half, w, h - half, 0, color);
                            }
                        }
                    };
                    for format in FORMATS {
                        for scale in [1, 2] {
                            let joined = format.draw(size, scale, || paint(&joined));
                            let apart = format.draw(size, scale, || paint(&apart));
                            let label = format!("{w}x{h}, {cells} cells, {format:?}, {scale}x");
                            assert!(format.matches(&joined, &apart), "{label}");
                        }
                    }
                }
            }
        });
    }
}
