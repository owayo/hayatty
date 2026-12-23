//! Status marks at the start of a tab name. A monospaced UI font may carry them
//! as small half-width glyphs, so match their height to its capital letters.
use super::*;

pub(super) struct MarkFace {
    handle: HFONT,
    // From the top of the text to the top of this face, with a shared baseline.
    top: i32,
}

impl Drop for MarkFace {
    fn drop(&mut self) {
        // SAFETY: the owning GdiFonts outlives every frame that selected this face.
        unsafe { DeleteObject(self.handle) };
    }
}

// The rows between the top of the text and the ink of one glyph in the selected font.
fn ink_rows(dc: HDC, ch: char) -> Option<std::ops::Range<i32>> {
    let mut identity = MAT2::default();
    identity.eM11.value = 1;
    identity.eM22.value = 1;
    let mut text = TEXTMETRICW::default();
    let mut glyph = GLYPHMETRICS::default();
    // SAFETY: each call fills one local structure. GGO_METRICS needs no outline buffer.
    unsafe {
        if GetTextMetricsW(dc, &mut text) == 0
            || GetGlyphOutlineW(
                dc,
                ch as u32,
                GGO_METRICS,
                &mut glyph,
                0,
                null_mut(),
                &identity,
            ) == GDI_ERROR as u32
        {
            return None;
        }
    }
    let top = text.tmAscent - glyph.gmptGlyphOrigin.y;
    Some(top..top + glyph.gmBlackBoxY as i32)
}

impl MarkFace {
    /// The body font must be selected in the DC. The new face replaces it.
    fn new(dc: HDC) -> Option<Self> {
        let capital = ink_rows(dc, 'H')?;
        // Round marks in Segoe UI Symbol are 0.725 em tall, slightly more than its capitals.
        let em = (capital.end - capital.start) * 40 / 29;
        // SAFETY: the face name is a static NUL-terminated string.
        let handle = unsafe {
            CreateFontW(
                -em.max(1),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Segoe UI Symbol"),
            )
        };
        if handle.is_null() {
            return None;
        }
        let mut face = Self { handle, top: 0 };
        // SAFETY: the DC is live, and RestoreDC deselects the face before its owner drops it.
        if unsafe { SelectObject(dc, handle) }.is_null() {
            return None;
        }
        // GDI rounds the box of a mark outwards. The baseline of a capital is exact.
        face.top = capital.end - ink_rows(dc, 'H')?.end;
        Some(face)
    }
}
impl Surface<'_> {
    pub(super) fn draw_mark(
        &mut self,
        [x, y, room]: [i32; 3],
        color: u32,
        mark: char,
    ) -> Option<i32> {
        let unit = u16::try_from(u32::from(mark)).ok()?;
        let width = |dc| {
            let mut size = SIZE::default();
            // SAFETY: measures one UTF-16 unit into a local SIZE.
            (unsafe { GetTextExtentPoint32W(dc, &unit, 1, &mut size) } != 0).then_some(size.cx)
        };
        // SAFETY: both faces belong to the font set, which outlives this frame.
        unsafe {
            if SelectObject(self.dc, self.fonts[Font::Body as usize]).is_null() {
                return None;
            }
            // This includes a linked font when the body font has no such glyph.
            let plain = width(self.dc)?;
            let face = self.mark.get_or_init(|| MarkFace::new(self.dc)).as_ref()?;
            let mut glyph = 0;
            if SelectObject(self.dc, face.handle).is_null()
                || GetGlyphIndicesW(self.dc, &unit, 1, &mut glyph, GGI_MARK_NONEXISTING_GLYPHS) != 1
                || matches!(glyph, 0 | 0xffff)
            {
                return None;
            }
            let wanted = width(self.dc)?;
            let logical = (wanted as f32 / self.dpi).ceil() as i32;
            // Leave a font alone when its own mark is about as large as this one.
            if plain * 9 >= wanted * 8 || logical > room {
                return None;
            }
            SetTextColor(self.dc, rgb(color));
            TextOutW(self.dc, self.x(x), self.y(y) + face.top, &unit, 1);
            Some(logical)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::Fonts;

    const SIDE: usize = 96;

    /// Draws into a private bitmap and returns the rows and columns with ink.
    fn ink(
        fonts: &Fonts,
        dpi: f32,
        draw: impl FnOnce(&mut Surface<'_>),
    ) -> Option<(
        std::ops::RangeInclusive<usize>,
        std::ops::RangeInclusive<usize>,
    )> {
        let mut resources = RenderResources::default();
        // SAFETY: the DIB outlives the reads, and the DC is restored before it is deleted.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = SIDE as i32;
            info.bmiHeader.biHeight = -(SIDE as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bits.is_null());
            let saved = SaveDC(dc);
            SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            draw(&mut Surface::new(dc, dpi, fonts, &mut resources));
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), SIDE * SIDE);
            let lit = |i: usize| pixels[i] & 0xff00 > 0x6000;
            let row = |y: &usize| (0..SIDE).any(|x| lit(y * SIDE + x));
            let col = |x: &usize| (0..SIDE).any(|y| lit(y * SIDE + x));
            let bounds = (0..SIDE).find(row).map(|top| {
                (
                    top..=(0..SIDE).rfind(row).unwrap(),
                    (0..SIDE).find(col).unwrap()..=(0..SIDE).rfind(col).unwrap(),
                )
            });
            RestoreDC(dc, saved);
            DeleteObject(bitmap);
            DeleteDC(dc);
            bounds
        }
    }

    #[test]
    fn small_marks_grow_to_the_height_of_capital_letters() {
        let mut fonts = Fonts::defaults();
        for family in ["BIZ UDGothic", "Cascadia Mono", "Consolas"] {
            if !installed(family) || !installed("Segoe UI Symbol") {
                continue;
            }
            fonts.family = family.into();
            for size in [11, 13, 18] {
                fonts.size = size;
                for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                    let (capital, _) =
                        ink(&fonts, dpi, |c| c.text(4, 4, Font::Body, 0xffffff, "H")).unwrap();
                    for mark in ['◐', '◓', '◑', '◒'] {
                        let mut advance = None;
                        let drawn = ink(&fonts, dpi, |c| {
                            advance = c.draw_mark([4, 4, 90], 0xffffff, mark);
                            if advance.is_none() {
                                c.text(4, 4, Font::Body, 0xffffff, &mark.to_string());
                            }
                        });
                        let (rows, columns) = drawn.unwrap();
                        let context = format!("{family} {size} {dpi} {mark} {rows:?} {capital:?}");
                        // Fonts whose own mark is already large keep it.
                        let Some(advance) = advance else {
                            assert!(rows.clone().count() * 4 >= capital.clone().count() * 3);
                            continue;
                        };
                        assert!(rows.start().abs_diff(*capital.start()) <= 1, "{context}");
                        assert!(rows.end().abs_diff(*capital.end()) <= 1, "{context}");
                        // The rest of the name starts after the ink of the mark.
                        assert!(
                            *columns.end() as f32 <= (4 + advance) as f32 * dpi,
                            "{context}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_mark_needs_room_and_a_glyph() {
        let mut fonts = Fonts::defaults();
        fonts.family = "Cascadia Mono".into();
        if !installed("Cascadia Mono") || !installed("Segoe UI Symbol") {
            return;
        }
        ink(&fonts, 1., |c| {
            let advance = c.draw_mark([4, 4, 90], 0xffffff, '◐').unwrap();
            assert_eq!(c.draw_mark([4, 4, advance], 0xffffff, '◐'), Some(advance));
            assert_eq!(c.draw_mark([4, 4, advance - 1], 0xffffff, '◐'), None);
            // A private character has no glyph in the symbol font.
            assert_eq!(c.draw_mark([4, 4, 90], 0xffffff, '\u{f8ff}'), None);
            assert_eq!(c.draw_mark([4, 4, 90], 0xffffff, '🔔'), None);
        });
    }

    #[test]
    fn the_default_font_keeps_every_mark_it_can_draw() {
        let fonts = Fonts::defaults();
        if !installed(&fonts.family) {
            return;
        }
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            ink(&fonts, dpi, |c| {
                for mark in "◐◓◑◒●○✳✶✻⠂⠐⠋⏺".chars() {
                    assert_eq!(
                        c.draw_mark([4, 4, 90], 0xffffff, mark),
                        None,
                        "{mark} {dpi}"
                    );
                }
            });
        }
    }
}
