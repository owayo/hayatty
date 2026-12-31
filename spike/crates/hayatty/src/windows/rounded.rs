//! Cache only the foreground of rounded UI controls. Larger controls use
//! unscaled corners and opaque fills, so resizing does not grow the images.
use super::*;
use paint::rounded::{Corner, MAX_RADIUS};

const MAX_TILES: usize = 32;
const MAX_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    width: i32,
    height: i32,
    radius: i32,
    color: u32,
    corner: Option<LineKey>,
}

#[derive(Clone, Copy, PartialEq)]
struct LineKey {
    direction: usize,
    cell: [i32; 2],
    quarter_scale: i32,
    phase: [i32; 2],
}

fn premultiplied(color: u32, alpha: u32) -> u32 {
    let channel = |shift: u32| (((color >> shift) & 255) * alpha + 127) / 255;
    alpha << 24 | channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// Corners are drawn from samples only at multiples of 25% and up to this size.
/// The rectangles in `paint::rounded::draw` replace them elsewhere.
pub(super) fn quarter_scale(dpi: f32, width: i32, height: i32) -> Option<i32> {
    let scale = dpi * 4.;
    (scale.fract() == 0. && (1..=64).contains(&width) && (1..=128).contains(&height))
        .then_some(scale as i32)
}

/// The straight arms and the arc of a corner with their coverage, in pixels from the
/// top left of its cell. No two of them overlap.
fn corner_parts(
    corner: Corner,
    dpi: f32,
    rows: Option<&RowTable>,
    mut fill: impl FnMut([i32; 4], u32),
) {
    let [x, y, _, _] = corner.cell;
    let px = |n: i32| (dpi * n as f32).round() as i32;
    let across = |n: i32| px(n) - px(x);
    let down = |n: i32| match rows {
        Some(rows) => rows.offset(n - y),
        None => px(n) - px(y),
    };
    for [x, y, w, h] in corner.arms() {
        fill([across(x), down(y), across(x + w), down(y + h)], 255);
    }
    let samples = if dpi > 1. { 2 } else { 1 };
    // A terminal row starts on a whole pixel, so its phase is zero.
    let shift = if rows.is_some() { y } else { 0 };
    let edges = |pos: i32, start: i32| {
        std::array::from_fn::<_, { 2 * MAX_RADIUS + 1 }, _>(|i| {
            ((pos as f32 + i as f32 / samples as f32) * dpi).round() as i32 - px(start)
        })
    };
    let columns = edges(corner.x, x);
    let lines = edges(corner.y - shift, y - shift);
    corner.samples(samples, |dx, dy, alpha| {
        if alpha > 0 {
            let part = [columns[dx], lines[dy], columns[dx + 1], lines[dy + 1]];
            fill(part, u32::from(alpha));
        }
    });
}

/// `color` over an opaque pixel, rounded in the same way as by `AlphaBlend`.
fn over(below: u32, color: u32, alpha: u32) -> u32 {
    let ink = premultiplied(color, alpha);
    let channel = |shift: u32| {
        let rest = ((below >> shift) & 255) * (255 - alpha) + 128;
        ((ink >> shift) & 255) + ((rest + (rest >> 8)) >> 8)
    };
    channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// Draw a corner of a terminal row straight into its pixels. `left` and `top` are those of
/// the cell. The result is the same as that of blending the image.
pub(super) fn corner_pixels(
    dst: &mut [u32],
    stride: usize,
    (left, top): (i32, i32),
    (corner, dpi, rows): (Corner, f32, Option<&RowTable>),
    color: u32,
) {
    corner_parts(corner, dpi, rows, |[l, t, r, b], alpha| {
        for row in top + t..top + b {
            let line = &mut dst[row as usize * stride..];
            for pixel in &mut line[(left + l) as usize..(left + r) as usize] {
                *pixel = over(*pixel, color, alpha);
            }
        }
    });
}

impl Key {
    fn new([_, _, w, h]: [i32; 4], radius: i32, color: u32) -> Option<Self> {
        if w <= 0 || h <= 0 || radius <= 0 {
            return None;
        }
        // Match GDI+'s diameter clamp, including odd widths on narrow accents.
        // Keep a straight pixel on either side of the cut between the arcs.
        let diameter = radius.saturating_mul(2).min(w).min(h);
        let side = |n: i32| {
            if n <= 48 {
                n
            } else {
                n.min(diameter.saturating_add(2))
            }
        };
        let (width, height) = (side(w), side(h));
        (width <= 64 && height <= 64).then_some(Self {
            width,
            height,
            radius,
            color,
            corner: None,
        })
    }

    fn bytes(self) -> usize {
        (self.width * self.height) as usize * size_of::<u32>()
    }
}

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    len: usize,
}

impl Dib {
    fn new(dst: HDC, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let len = width.checked_mul(height)? as usize;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: positive, bounded dimensions. Each row has exactly width
        // DWORDs. Initialize the black background before selecting the DIB.
        unsafe {
            let dc = CreateCompatibleDC(dst);
            if dc.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return None;
            }
            let bits = bits.cast::<u32>();
            bits.write_bytes(0, len);
            let old = SelectObject(dc, bitmap);
            if old.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                old,
                bits,
                len,
            })
        }
    }

    fn pixels(&mut self) -> Option<&mut [u32]> {
        // SAFETY: the bitmap outlives the slice. GDI completes its writes on
        // this thread and no DC operations take place while the slice is used.
        unsafe { (GdiFlush() != 0).then(|| std::slice::from_raw_parts_mut(self.bits, self.len)) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: the private DC still has this bitmap selected.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

pub(super) struct Tile {
    key: Key,
    image: Dib,
}

impl Tile {
    fn new(s: &Surface<'_>, key: Key) -> Option<Self> {
        let mut image = Dib::new(s.dc, key.width, key.height)?;
        // White on black yields coverage in each RGB channel. The high byte
        // of an HDC render is undefined, so build premultiplied BGRA explicitly.
        if !s.rounded(
            image.dc,
            [0, 0, key.width, key.height],
            key.radius,
            0xffffff,
        ) {
            return None;
        }
        for pixel in image.pixels()? {
            *pixel = premultiplied(key.color, *pixel & 255);
        }
        Some(Self { key, image })
    }

    fn blend(&self, dst: HDC, [x, y, w, h, sx, sy]: [i32; 6]) -> bool {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: the source rectangle lies within the selected 32-bit DIB.
        unsafe { AlphaBlend(dst, x, y, w, h, self.image.dc, sx, sy, w, h, blend) != 0 }
    }
}

// The same solid pixel covers every preview size, including partial paints.
fn blend_solid(dst: HDC, [x, y, w, h]: [i32; 4], color: u32, alpha: u8) -> bool {
    let Some(mut source) = Dib::new(dst, 1, 1) else {
        return false;
    };
    let Some(pixels) = source.pixels() else {
        return false;
    };
    pixels[0] = color;
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: 0,
    };
    // SAFETY: the 1×1 source is selected in a separate DC for this call.
    unsafe { AlphaBlend(dst, x, y, w, h, source.dc, 0, 0, 1, 1, blend) != 0 }
}

/// AlphaBlend の丸めを推測せず、すべての明るさに 1 回だけ重ねて調べる。
fn tint_table(dc: HDC, color: u32, alpha: u8) -> Option<paint::tint::Table> {
    paint::tint::Table::new(color, alpha, |levels| {
        let Some(mut image) = Dib::new(dc, levels.len() as i32, 1) else {
            return false;
        };
        let Some(pixels) = image.pixels() else {
            return false;
        };
        pixels.copy_from_slice(levels);
        if !blend_solid(image.dc, [0, 0, levels.len() as i32, 1], color, alpha) {
            return false;
        }
        let Some(pixels) = image.pixels() else {
            return false;
        };
        levels.copy_from_slice(pixels);
        true
    })
}

impl Surface<'_> {
    /// 描画先の画素を読めるときは、AlphaBlend の結果を写した表で塗る。
    /// 1 画素を引き伸ばす AlphaBlend は、画面の半分を塗るだけで 1 ms 近くかかる。
    pub(super) fn tint_rect(&mut self, area: [i32; 4], color: u32, alpha: u8) {
        if self.dib.is_some() {
            if !matches!(self.tint, Some(table) if table.matches(color, alpha)) {
                *self.tint = tint_table(self.dc, color, alpha).map(Box::new);
            }
            if let (Some(table), Some(dib)) = (self.tint.as_deref(), self.dib.as_deref_mut()) {
                let stride = dib.width() as usize;
                if let Some(pixels) = dib.pixels() {
                    table.apply(pixels, stride, area);
                    return;
                }
            }
        }
        blend_solid(self.dc, area, color, alpha);
    }

    // 角と両端の直線を 1 回で合成する。透明な部分には隣の字形を残す。
    pub(super) fn paint_line_corner(&mut self, corner: Corner, color: u32) -> bool {
        let [x, y, w, h] = corner.cell;
        let (left, top) = (self.x(x), self.y(y));
        let width = self.x(x + w) - left;
        let height = self.y(y + h) - top;
        let Some(quarter_scale) = quarter_scale(self.dpi, width, height) else {
            return false;
        };
        // 125% などでは同じセル幅でも、左上の座標によって物理画素への丸めが変わる。
        let key = Key {
            width,
            height,
            radius: corner.size,
            color,
            corner: Some(LineKey {
                direction: corner.index(),
                cell: [w, h],
                quarter_scale,
                phase: [x, if self.rows.is_some() { 0 } else { y }]
                    .map(|pos| (pos.rem_euclid(4) * quarter_scale).rem_euclid(4)),
            }),
        };
        let dc = self.dc;
        self.tile(key, |s| {
            let mut image = Dib::new(dc, width, height)?;
            let pixels = image.pixels()?;
            corner_parts(corner, s.dpi, s.rows.as_ref(), |[l, t, r, b], alpha| {
                let pixel = premultiplied(color, alpha);
                for row in t..b {
                    let offset = row * width;
                    pixels[(offset + l) as usize..(offset + r) as usize].fill(pixel);
                }
            });
            Some(Tile { key, image })
        })
        .is_some_and(|tile| tile.blend(dc, [left, top, width, height, 0, 0]))
    }

    fn tile(&mut self, key: Key, make: impl FnOnce(&Self) -> Option<Tile>) -> Option<&Tile> {
        if let Some(index) = self.tiles.iter().rposition(|t| t.key == key) {
            return Some(&self.tiles[index]);
        }
        let mut bytes = self.tiles.iter().map(|t| t.key.bytes()).sum::<usize>() + key.bytes();
        while self.tiles.len() >= MAX_TILES || bytes > MAX_BYTES {
            bytes -= self.tiles.remove(0).key.bytes();
        }
        self.tiles.push(make(self)?);
        self.tiles.last()
    }

    pub(super) fn rounded_rect(&mut self, bounds: [i32; 4], radius: i32, color: u32) -> bool {
        let dc = self.dc;
        self.paint_rounded(bounds, radius, color, |tile, part| tile.blend(dc, part))
    }

    fn paint_rounded(
        &mut self,
        bounds @ [x, y, w, h]: [i32; 4],
        radius: i32,
        color: u32,
        mut blend: impl FnMut(&Tile, [i32; 6]) -> bool,
    ) -> bool {
        let direct = |s: &Self| s.rounded(s.dc, bounds, radius, color);
        let Some(key) = Key::new(bounds, radius, color) else {
            return direct(self);
        };
        let dc = self.dc;
        let Some(tile) = self.tile(key, |s| Tile::new(s, key)) else {
            return direct(self);
        };
        if w == key.width && h == key.height {
            return blend(tile, [x, y, w, h, 0, 0]) || direct(self);
        }

        // Split only the axes with an omitted straight section. A thin
        // vertical bar needs just two transfers and one solid fill.
        let right = if w == key.width { 0 } else { key.width / 2 };
        let bottom = if h == key.height { 0 } else { key.height / 2 };
        let left = key.width - right;
        let top = key.height - bottom;
        let (rx, by) = (x + w - right, y + h - bottom);
        // SAFETY: the stock brush and destination remain live for this paint.
        unsafe {
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(dc, rgb(color));
            let fill = |left, top, right, bottom| {
                left == right
                    || top == bottom
                    || FillRect(
                        dc,
                        &RECT {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        brush,
                    ) != 0
            };
            if !fill(x, y + top, x + w, by)
                || !fill(x + left, y, rx, y + top)
                || !fill(x + left, by, rx, y + h)
            {
                return direct(self);
            }
        }
        let parts = [
            [x, y, left, top, 0, 0],
            [rx, y, right, top, left, 0],
            [x, by, left, bottom, 0, top],
            [rx, by, right, bottom, left, top],
        ];
        for (index, &part) in parts.iter().enumerate() {
            if part[2] == 0 || part[3] == 0 || blend(tile, part) {
                continue;
            }
            // Only the failed and pending corners still need GDI+. Exclude
            // successful transfers so their antialiased edges blend once.
            if index == 0 {
                return direct(self);
            }
            // SAFETY: save and restore the original clip around this one draw.
            unsafe {
                let saved = SaveDC(self.dc);
                if saved == 0 {
                    return direct(self);
                }
                for &[l, t, width, height, _, _] in &parts[..index] {
                    if width != 0 && height != 0 {
                        ExcludeClipRect(self.dc, l, t, l + width, t + height);
                    }
                }
                let drawn = direct(self);
                RestoreDC(self.dc, saved);
                return drawn;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{preferences::Fonts, theme::THEMES};

    fn check_pixels(actual: &[u32], expected: &[u32], dpi: f32) {
        for (index, (&a, &b)) in actual.iter().zip(expected).enumerate() {
            // The high byte of a GDI destination has no display meaning.
            for shift in [0u32, 8, 16] {
                assert!(
                    ((a >> shift) & 255).abs_diff((b >> shift) & 255) <= 1,
                    "dpi {dpi}, pixel {index}: cached {a:08x}, direct {b:08x}"
                );
            }
        }
    }

    #[test]
    fn blending_in_memory_rounds_like_alpha_blend_for_every_coverage() {
        const SIDE: i32 = 256;
        let below = |i: usize| {
            let level = i as u32 % 256;
            level << 16 | (255 - level) << 8 | level
        };
        for color in [0xf4af65, 0xffffff, 0, 0x0180fe] {
            let mut dst = Dib::new(null_mut(), SIDE, SIDE).unwrap();
            for (i, pixel) in dst.pixels().unwrap().iter_mut().enumerate() {
                *pixel = below(i);
            }
            let mut image = Dib::new(null_mut(), SIDE, SIDE).unwrap();
            for (i, pixel) in image.pixels().unwrap().iter_mut().enumerate() {
                *pixel = premultiplied(color, i as u32 / 256);
            }
            let key = Key::new([0, 0, 1, 1], 1, color).unwrap();
            assert!(Tile { key, image }.blend(dst.dc, [0, 0, SIDE, SIDE, 0, 0]));
            for (i, &pixel) in dst.pixels().unwrap().iter().enumerate() {
                let alpha = i as u32 / 256;
                let expected = over(below(i), color, alpha);
                assert_eq!(
                    pixel & 0xffffff,
                    expected,
                    "{color:06x} at {alpha}, pixel {i}"
                );
            }
        }
    }

    #[test]
    fn rounded_lines_match_the_next_cell_at_fractional_scales() {
        let mut resources = RenderResources::default();
        let mut dst = Dib::new(null_mut(), 96, 96).unwrap();
        let (fg, bg) = (0xf4af65, 0x092636);
        for dpi in [1.25, 1.5, 1.75] {
            let mut s = Surface::new(dst.dc, dpi, &Fonts::defaults(), &mut resources);
            for x in 4..8 {
                for y in 4..8 {
                    // 奇数幅のセルでは同じ大きさの画像でも線の位置や太さが変わる。
                    s.rect(0, 0, 48, 48, 0, bg);
                    for (dx, dy, ch) in [(0, 0, '╭'), (14, 0, '╮'), (0, 28, '╰'), (14, 28, '╯')]
                    {
                        paint::rounded::draw(&mut s, [x + dx, y + dy, 7, 14], ch, (fg, bg));
                    }
                    for dy in [7, 35] {
                        s.rect(x + 7, y + dy, 7, 1, 0, fg);
                    }
                    for dx in [3, 17] {
                        s.rect(x + dx, y + 14, 1, 14, 0, fg);
                    }
                    let pixels = dst.pixels().unwrap();
                    let pixel = |x: i32, y: i32| pixels[(96 * y + x) as usize] & 0xffffff;
                    for dy in [7, 35] {
                        for py in s.y(y + dy - 1)..s.y(y + dy + 2) {
                            let color = if (s.y(y + dy)..s.y(y + dy + 1)).contains(&py) {
                                fg
                            } else {
                                bg
                            };
                            for edge in [s.x(x + 7), s.x(x + 14)] {
                                assert_eq!([pixel(edge - 1, py), pixel(edge, py)], [color; 2]);
                            }
                        }
                    }
                    for dx in [3, 17] {
                        for px in s.x(x + dx - 1)..s.x(x + dx + 2) {
                            let color = if (s.x(x + dx)..s.x(x + dx + 1)).contains(&px) {
                                fg
                            } else {
                                bg
                            };
                            for edge in [s.y(y + 14), s.y(y + 28)] {
                                assert_eq!([pixel(px, edge - 1), pixel(px, edge)], [color; 2]);
                            }
                        }
                    }
                }
            }
            assert!(s.tiles.iter().any(|tile| tile.key.corner.is_some()));
        }
    }

    #[test]
    fn a_tint_table_matches_alpha_blend_for_every_level() {
        const SIDE: i32 = 64;
        for (color, alpha) in [(0x4080f0, 36), (0xffffff, 36), (0, 36), (0xc02040, 200)] {
            // すべての明るさを、チャンネルごとに違う順番で並べる。
            let source: Vec<_> = (0..SIDE * SIDE)
                .map(|i| {
                    let [r, g, b] = [i, i * 7 + 31, i * 29 + 5].map(|v| v as u32 & 255);
                    r << 16 | g << 8 | b
                })
                .collect();
            let mut blended = Dib::new(null_mut(), SIDE, SIDE).unwrap();
            blended.pixels().unwrap().copy_from_slice(&source);
            let area = [3, 5, 50, 41];
            assert!(blend_solid(blended.dc, area, color, alpha));
            let table = tint_table(blended.dc, color, alpha).unwrap();
            let mut mixed = source;
            table.apply(&mut mixed, SIDE as usize, area);
            let blended = blended.pixels().unwrap();
            let wrong = mixed
                .iter()
                .zip(blended)
                .position(|(a, b)| (a ^ *b) & 0xffffff != 0);
            assert_eq!(wrong, None, "{color:06x} at {alpha}");
        }
    }

    #[test]
    fn rounded_controls_match_gdiplus_across_themes_scales_and_backgrounds() {
        let mut resources = RenderResources::default();
        let mut dst = Dib::new(null_mut(), 440, 128).unwrap();
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut s = Surface::new(dst.dc, dpi, &Fonts::defaults(), &mut resources);
            for ui in [&THEMES[0], &THEMES[3], &THEMES[0]] {
                // Workspace background, hover, icon, unread dot and narrow accent.
                for (w, h, r, ink) in [
                    (204, 52, 8, ui.active),
                    (190, 41, 7, ui.hover),
                    (6, 6, 1, ui.accent),
                    (7, 7, 4, ui.muted),
                    (3, 28, 2, ui.accent),
                ] {
                    let (x, y) = (9, 5);
                    let (l, t) = (s.x(x), s.y(y));
                    let bounds = [l, t, s.x(x + w) - l, s.y(y + h) - t];
                    let mut count = None;
                    for bg in [ui.side, ui.base, ui.hover, 0xffffff, 0] {
                        s.rect(0, 0, 440, 128, 0, bg);
                        assert!(s.rounded(dst.dc, bounds, s.px(r), ink));
                        let reference = dst.pixels().unwrap().to_vec();
                        s.rect(0, 0, 440, 128, 0, bg);
                        s.rect(x, y, w, h, r, ink);
                        check_pixels(dst.pixels().unwrap(), &reference, dpi);
                        assert!(
                            s.tiles
                                .iter()
                                .any(|t| t.key == Key::new(bounds, s.px(r), ink).unwrap())
                        );
                        assert_eq!(*count.get_or_insert(s.tiles.len()), s.tiles.len());
                    }
                }
            }
        }
    }

    #[test]
    fn failed_corner_transfer_does_not_blend_previous_corners_twice() {
        let mut resources = RenderResources::default();
        let mut dst = Dib::new(null_mut(), 110, 80).unwrap();
        let mut s = Surface::new(dst.dc, 1., &Fonts::defaults(), &mut resources);
        let bounds = [2, 3, 100, 70];
        let ink = 0x63e6cb;
        s.rect(0, 0, 110, 80, 0, 0x101319);
        assert!(s.rounded(dst.dc, bounds, 8, ink));
        let reference = dst.pixels().unwrap().to_vec();
        for failed in 0..4 {
            s.rect(0, 0, 110, 80, 0, 0x101319);
            let mut attempts = 0;
            assert!(s.paint_rounded(bounds, 8, ink, |tile, part| {
                attempts += 1;
                attempts != failed + 1 && tile.blend(dst.dc, part)
            }));
            assert_eq!(attempts, failed + 1);
            check_pixels(dst.pixels().unwrap(), &reference, 1.);
        }
    }

    #[test]
    fn tile_storage_is_bounded_and_released_on_idle() {
        let mut resources = RenderResources::default();
        let mut dst = Dib::new(null_mut(), 96, 96).unwrap();
        {
            let mut s = Surface::new(dst.dc, 1., &Fonts::defaults(), &mut resources);
            for size in [6, 48] {
                for ink in 0..80 {
                    s.rect(0, 0, size, size, 2, ink);
                    let bytes: usize = s.tiles.iter().map(|tile| tile.key.bytes()).sum();
                    assert!(s.tiles.len() <= MAX_TILES && bytes <= MAX_BYTES);
                    assert_eq!(s.tiles.last().unwrap().key.color, ink);
                }
            }
            let count = s.tiles.len();
            // Excessive radii bypass the cache and take the original path.
            s.rect(0, 0, 96, 96, 0, 0);
            assert!(s.rounded(dst.dc, [0, 0, 96, 96], 48, 0x6611ff));
            let reference = dst.pixels().unwrap().to_vec();
            s.rect(0, 0, 96, 96, 0, 0);
            s.rect(0, 0, 96, 96, 48, 0x6611ff);
            assert_eq!(s.tiles.len(), count);
            check_pixels(dst.pixels().unwrap(), &reference, 1.);
        }
        repaint::Repaint::default().release(null_mut(), &mut resources);
        assert_eq!(resources.tiles.capacity(), 0);
    }
}
