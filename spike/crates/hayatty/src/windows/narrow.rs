//! Draw single-cell BMP characters in cell order. Keep the resolved glyphs
//! and the dimensions of the symbol fallback only for this paint.
use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct Glyph {
    unit: u16,
    face: u8,
    id: u16,
    symbol: bool,
    min_width: i16,
    width: i16,
    height: i16,
}

impl Surface<'_> {
    pub(super) fn symbol_font(&mut self) -> HFONT {
        let height = self.px(self.cell.1 * 3 / 4);
        // SAFETY: RenderResources owns the font and releases it after RestoreDC.
        *self.symbol.get_or_insert_with(|| unsafe {
            CreateFontW(
                -height,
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
        })
    }

    fn resolve_narrow(&mut self, font: Font, unit: u16, y: i32) -> Option<Glyph> {
        let slot = usize::from(unit) % 256;
        let face = font as u8;
        let cache = self.narrow.get_or_insert_with(|| [Glyph::default(); 256]);
        let hit = cache[slot];
        if hit.unit == unit && hit.face == face {
            return Some(hit);
        }
        let index = font.upright() as usize;
        if !self.select_face(font, index, y) {
            return None;
        }
        let mut glyph = Glyph {
            unit,
            face,
            ..Default::default()
        };
        // SAFETY: each query reads a single BMP character and writes one glyph or SIZE.
        unsafe {
            if GetGlyphIndicesW(
                self.dc,
                &unit,
                1,
                &mut glyph.id,
                GGI_MARK_NONEXISTING_GLYPHS,
            ) != 1
            {
                return None;
            }
            if matches!(glyph.id, 0 | 0xffff) {
                if font.italic() || !(0x2000..=0x2bff).contains(&unit) {
                    return None;
                }
                let symbol = self.symbol_font();
                let mut size = SIZE::default();
                if symbol.is_null()
                    || SelectObject(self.dc, symbol).is_null()
                    || GetGlyphIndicesW(
                        self.dc,
                        &unit,
                        1,
                        &mut glyph.id,
                        GGI_MARK_NONEXISTING_GLYPHS,
                    ) != 1
                    || matches!(glyph.id, 0 | 0xffff)
                    || GetTextExtentPoint32W(self.dc, &unit, 1, &mut size) == 0
                {
                    return None;
                }
                glyph.symbol = true;
                glyph.width = size.cx.try_into().ok()?;
                glyph.height = size.cy.try_into().ok()?;
            } else {
                // ClearType can blend adjacent glyphs differently when their
                // ink overlaps, especially in bold italics at fractional DPI.
                let mut abc = ABC::default();
                if GetCharABCWidthsI(self.dc, 0, 1, &glyph.id, &mut abc) == 0 {
                    return None;
                }
                glyph.min_width = if abc.abcA < 0 {
                    i16::MAX
                } else {
                    (abc.abcA + abc.abcB as i32).try_into().ok()?
                };
            }
        }
        self.narrow.as_mut()?[slot] = glyph;
        Some(glyph)
    }

    pub(super) fn narrow(
        &mut self,
        x: i32,
        y: i32,
        font: Font,
        ink: u32,
        text: &str,
    ) -> Option<()> {
        let mut plan = [Glyph::default(); paint::MAX_RUN];
        let mut n = 0;
        for unit in text.encode_utf16() {
            if unit != 32 {
                let glyph = self.resolve_narrow(font, unit, y)?;
                let start = x + n as i32 * self.cell.0;
                if i32::from(glyph.min_width) > self.x(start + self.cell.0) - self.x(start) {
                    return None;
                }
                plan[n] = glyph;
            }
            n += 1;
        }
        // All lookups are complete. Keep per-cell clipping and centering
        // for the symbol font. Spaces do not interrupt the chosen face.
        let index = font.upright() as usize;
        if !self.select_face(font, index, y) {
            return None;
        }
        let (top, _) = self.text_origin(index, y);
        let mut glyphs = [0; paint::MAX_RUN];
        let mut dx = [0; paint::MAX_RUN];
        let mut i = 0;
        let mut symbol = false;
        while i < n {
            if plan[i].id == 0 {
                i += 1;
                continue;
            }
            if symbol != plan[i].symbol {
                symbol = plan[i].symbol;
                if symbol {
                    let handle = self.symbol_font();
                    // SAFETY: the plan contains symbol glyphs only for a valid face.
                    unsafe {
                        SelectObject(self.dc, handle);
                        SetTextColor(self.dc, rgb(ink));
                    }
                } else {
                    self.select_face(font, index, y);
                }
            }
            let left = self.x(x + i as i32 * self.cell.0);
            if symbol {
                let g = plan[i];
                let bounds = RECT {
                    left,
                    top: self.y(y),
                    right: self.x(x + (i + 1) as i32 * self.cell.0),
                    bottom: self.y(y + self.cell.1),
                };
                // SAFETY: g.id was obtained from the selected font. The clip
                // rect and glyph live through the synchronous draw call.
                unsafe {
                    ExtTextOutW(
                        self.dc,
                        left + (bounds.right - left - i32::from(g.width)) / 2,
                        bounds.top + (bounds.bottom - bounds.top - i32::from(g.height)) / 2,
                        ETO_CLIPPED | ETO_GLYPH_INDEX,
                        &bounds,
                        &g.id,
                        1,
                        null(),
                    );
                }
                i += 1;
            } else {
                let mut previous = left;
                let mut count = 0;
                while i < n && !plan[i].symbol {
                    if plan[i].id != 0 {
                        let at = self.x(x + i as i32 * self.cell.0);
                        if count > 0 {
                            dx[count - 1] = at - previous;
                        }
                        previous = at;
                        glyphs[count] = plan[i].id;
                        count += 1;
                    }
                    i += 1;
                }
                dx[count - 1] = self.x(x + i as i32 * self.cell.0) - previous;
                draw_glyphs(self.dc, ink, left, top, &glyphs[..count], &dx[..count]);
            }
        }
        Some(())
    }
}
