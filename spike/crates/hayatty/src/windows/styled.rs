//! Narrow cells with bold text, a uniform background or simple box rules.
//! Complete the plan before drawing, so an unsupported cell falls back cleanly.
use super::*;
use hayatty_vt::{Cell, Color, Style, style::attr};
use paint::box_drawing;

const LIMIT: usize = 4 * paint::MAX_RUN;

fn rule(content: u64) -> bool {
    box_drawing::handles(content as u32)
}

pub(super) fn candidate(head: &[Cell], styles: &[Style]) -> bool {
    head.iter().any(|cell| {
        let content = cell.0 & Cell::CONTENT_MASK;
        rule(content)
            || matches!(content, 0x400..=0x45f)
            || styles
                .get(cell.style() as usize)
                .is_some_and(|s| s.attrs == attr::BOLD || s.bg != Color::DEFAULT)
    })
}

impl Surface<'_> {
    // A raw value in 32..=126 also guarantees a narrow cell, no cluster
    // and style zero. Check the entire row before emitting the first chunk.
    pub(super) fn plain_row(&mut self, x: i32, y: i32, cells: &[Cell], fg: u32) -> bool {
        if cells.len() > LIMIT
            || unsafe { SelectObject(self.dc, self.fonts[Font::Mono as usize]) }.is_null()
        {
            return false;
        }
        let table = self.ascii_glyphs(Font::Mono as usize);
        let mut bytes = [0; LIMIT];
        for (byte, cell) in bytes.iter_mut().zip(cells) {
            if !matches!(cell.0, 32..=126) || matches!(table[cell.0 as usize - 32], 0 | 0xffff) {
                return false;
            }
            *byte = cell.0 as u8;
        }
        bytes[..cells.len()]
            .chunks(paint::MAX_RUN)
            .enumerate()
            .all(|(i, chunk)| {
                self.ascii_run(
                    x + (i * paint::MAX_RUN) as i32 * self.cell.0,
                    y,
                    Font::Mono,
                    fg,
                    chunk,
                )
            })
    }

    // SAFETY: the selected font belongs to this surface. Cache only the
    // direct glyphs for ordinary Cyrillic letters, never combining marks.
    fn cyrillic(&self) -> &[u16; 96] {
        self.cyrillic.get_or_init(|| {
            let chars: [u16; 96] = std::array::from_fn(|i| 0x400 + i as u16);
            let mut glyphs = [0; 96];
            unsafe {
                if GetGlyphIndicesW(
                    self.dc,
                    chars.as_ptr(),
                    96,
                    glyphs.as_mut_ptr(),
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) != 96
                {
                    return [0; 96];
                }
            }
            glyphs
        })
    }

    pub(super) fn styled_row(
        &mut self,
        x: i32,
        y: i32,
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> Option<()> {
        if cells.len() > LIMIT {
            return None;
        }
        let background = styles.get(cells[0].style() as usize)?.bg;
        let (cw, lh) = self.cell;
        let mut runs = [InkRun::EMPTY; 4];
        let mut bold = [false; 4];
        let mut count = 0;
        let mut rules = false;
        let mut selected = None;
        let mut cyrillic = false;
        let mut previous = None;
        let mut right = i32::MIN;
        let mut left = self.x(x);
        for (col, cell) in cells.iter().enumerate() {
            let style = styles.get(cell.style() as usize)?;
            if style.bg != background || !matches!(style.attrs, 0 | attr::BOLD) {
                return None;
            }
            let ink = colors.palette.resolve(style.fg, colors.fg);
            let heavy = style.attrs == attr::BOLD;
            let font = if heavy { Font::Bold } else { Font::Mono } as usize;
            let next = self.x(x + (col as i32 + 1) * cw);
            let ch = cell.0 & Cell::CONTENT_MASK;
            let line = rule(ch);
            if line || matches!(ch, 0 | 32) {
                rules |= line;
                left = next;
                continue;
            }
            // Switching fonts per cell would defeat grouping. Select each
            // face only to populate its tables and later to draw its runs.
            let slot = usize::from(heavy);
            if (self.ascii[slot].get().is_none()
                || self.ascii_widths[slot].get().is_none()
                || (ch >= 0x400 && self.cyrillic.get().is_none()))
                && selected != Some(font)
            {
                if unsafe { SelectObject(self.dc, self.fonts[font]) }.is_null() {
                    return None;
                }
                selected = Some(font);
            }
            let glyph = match ch {
                33..=126 => {
                    let i = ch as usize - 32;
                    let abc = self.widths(slot)?[i];
                    let end = left + abc.abcA + abc.abcB as i32;
                    if abc.abcA < 0
                        || end > next
                        || (previous != Some((heavy, ink)) && right >= left + abc.abcA)
                    {
                        return None;
                    }
                    right = end;
                    self.ascii_glyphs(font)[i]
                }
                0x400..=0x45f if !heavy && background == Color::DEFAULT => {
                    cyrillic = true;
                    self.cyrillic()[(ch - 0x400) as usize]
                }
                _ if cell.kind() == hayatty_vt::WidthKind::WideLeft => {
                    return self.colored_mixed_row(x, y, cells, styles, colors);
                }
                _ => return None,
            };
            previous = Some((heavy, ink));
            let index = (0..count)
                .rev()
                .find(|&i| {
                    runs[i].ink == ink && bold[i] == heavy && runs[i].len < runs[i].glyphs.len()
                })
                .unwrap_or(count);
            let run = runs.get_mut(index)?;
            if index == count {
                run.ink = ink;
                bold[index] = heavy;
                count += 1;
            }
            run.push(glyph, left, next)?;
            left = next;
        }
        if cyrillic && (rules || cells.iter().any(|c| c.style() != cells[0].style())) {
            return None;
        }
        let bg = colors.palette.resolve(background, colors.base);
        if bg != colors.base {
            self.rect(x, y, cells.len() as i32 * cw, lh, 0, bg);
        }
        if rules {
            let mut col = 0;
            while col < cells.len() {
                let cell = cells[col];
                let start = x + col as i32 * cw;
                col += 1;
                let content = cell.0 & Cell::CONTENT_MASK;
                if !rule(content) {
                    continue;
                }
                let ink = colors
                    .palette
                    .resolve(styles[cell.style() as usize].fg, colors.fg);
                let Some(ch) = char::from_u32(content as u32) else {
                    continue;
                };
                let mut count = 1;
                while box_drawing::horizontal(ch) && cells.get(col) == Some(&cell) {
                    col += 1;
                    count += 1;
                }
                box_drawing::paint(self, ch, [start, y, cw, lh], count, ink);
            }
        }
        for i in 0..count {
            let index = if bold[i] { Font::Bold } else { Font::Mono } as usize;
            if unsafe { SelectObject(self.dc, self.fonts[index]) }.is_null() {
                return None;
            }
            let (top, _) = self.text_origin(index, y);
            if !runs[i].draw(self.dc, top) {
                return None;
            }
        }
        Some(())
    }
}
