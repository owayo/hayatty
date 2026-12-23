//! Cache only the foreground of rounded UI controls. Larger controls use
//! unscaled corners and opaque fills, so resizing does not grow the images.
use super::*;

const MAX_TILES: usize = 32;
const MAX_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    width: i32,
    height: i32,
    radius: i32,
    color: u32,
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
            let a = *pixel & 255;
            let channel = |shift: u32| (((key.color >> shift) & 255) * a + 127) / 255;
            *pixel = a << 24 | channel(16) << 16 | channel(8) << 8 | channel(0);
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

impl Surface<'_> {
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
        let tile = if let Some(hit) = self.tiles.iter().rev().find(|t| t.key == key) {
            hit
        } else {
            let mut bytes = self.tiles.iter().map(|t| t.key.bytes()).sum::<usize>() + key.bytes();
            while self.tiles.len() >= MAX_TILES || bytes > MAX_BYTES {
                bytes -= self.tiles.remove(0).key.bytes();
            }
            let Some(tile) = Tile::new(self, key) else {
                return direct(self);
            };
            self.tiles.push(tile);
            self.tiles.last().unwrap()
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
            SetDCBrushColor(self.dc, rgb(color));
            let fill = |left, top, right, bottom| {
                left == right
                    || top == bottom
                    || FillRect(
                        self.dc,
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
