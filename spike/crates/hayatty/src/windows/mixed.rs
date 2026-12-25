//! 文字色や太さが変わる混在行。全角と ASCII で同じ組の領域を両端から使う。
use super::*;
use hayatty_vt::{Cell, Color, Style, WidthKind, style::attr};
use std::ops::Range;

const CAPACITY: usize = 2 * paint::MAX_RUN;
const LIMIT: usize = 4 * paint::MAX_RUN;

#[derive(Clone, Copy)]
struct Group {
    slot: u8,
    ink: u32,
    bold: bool,
    ascii: usize,
    wide: usize,
    columns: [u16; CAPACITY],
    glyphs: [u16; CAPACITY],
    dx: [i32; CAPACITY],
    origin: [(i32, i32); 2],
}

impl Group {
    const EMPTY: Self = Self {
        slot: 0,
        ink: 0,
        bold: false,
        ascii: 0,
        wide: 0,
        columns: [0; CAPACITY],
        glyphs: [0; CAPACITY],
        dx: [0; CAPACITY],
        origin: [(0, 0); 2],
    };

    fn range(&self, wide: bool) -> Range<usize> {
        if wide {
            CAPACITY - self.wide..CAPACITY
        } else {
            0..self.ascii
        }
    }

    fn font(&self, wide: bool) -> usize {
        Font::Mono as usize + usize::from(self.bold) + 2 * usize::from(wide)
    }

    fn collect<'a>(
        groups: &'a mut [Self; 4],
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> Option<&'a mut [Self]> {
        if cells.len() > LIMIT {
            return None;
        }
        let mut count = 0;
        let mut col = 0;
        while col < cells.len() {
            let cell = cells[col];
            let style = styles.get(cell.style() as usize)?;
            if cell.is_cluster()
                || style.bg != Color::DEFAULT
                || !matches!(style.attrs, 0 | attr::BOLD)
            {
                return None;
            }
            let wide = match (cell.kind(), cell.codepoint()) {
                (WidthKind::Narrow, 0 | 32) => {
                    col += 1;
                    continue;
                }
                (WidthKind::Narrow, 33..=126) => false,
                (WidthKind::WideLeft, ch)
                    if paint::wide_glyph(ch)
                        && cells.get(col + 1)?.kind() == WidthKind::WideRight =>
                {
                    true
                }
                _ => return None,
            };
            let ink = colors.palette.resolve(style.fg, colors.fg);
            let bold = style.attrs == attr::BOLD;
            let slot = groups[..count]
                .iter()
                .position(|g| g.ink == ink && g.bold == bold)
                .unwrap_or(count);
            let group = groups.get_mut(slot)?;
            if slot == count {
                group.slot = slot as u8;
                group.ink = ink;
                group.bold = bold;
                count += 1;
            }
            if group.ascii + group.wide == CAPACITY {
                return None;
            }
            if wide {
                group.wide += 1;
                group.columns[CAPACITY - group.wide] = col as u16;
                col += 2;
            } else {
                group.columns[group.ascii] = col as u16;
                group.ascii += 1;
                col += 1;
            }
        }
        let groups = &mut groups[..count];
        if !groups.iter().any(|g| g.ascii > 0) || !groups.iter().any(|g| g.wide > 0) {
            return None;
        }
        for group in &mut *groups {
            group.columns[CAPACITY - group.wide..].reverse();
        }
        Some(groups)
    }

    // 書体を選択してから字形と幅を取得する。送りは離れた同色のセルの原点間で測る。
    fn prepare(
        &mut self,
        surface: &mut Surface<'_>,
        cells: &[Cell],
        x: i32,
        y: i32,
        wide: bool,
        edges: &mut [u8; LIMIT + 1],
    ) -> Option<()> {
        let range = self.range(wide);
        let font = self.font(wide);
        let (top, advance) = surface.text_origin(font, y);
        let mut bounds = [ABC::default(); CAPACITY];
        if wide {
            let mut units = [0; CAPACITY];
            for (unit, &col) in units.iter_mut().zip(&self.columns[range.clone()]) {
                *unit = cells[col as usize].codepoint() as u16;
            }
            let glyphs = &mut self.glyphs[range.clone()];
            // SAFETY: 選択中の全角書体で、同じ個数の BMP 文字、字形、幅を扱う。
            unsafe {
                if GetGlyphIndicesW(
                    surface.dc,
                    units.as_ptr(),
                    self.wide as i32,
                    glyphs.as_mut_ptr(),
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) != self.wide as u32
                    || glyphs.iter().any(|&g| matches!(g, 0 | 0xffff))
                    || GetCharABCWidthsI(
                        surface.dc,
                        0,
                        self.wide as u32,
                        glyphs.as_ptr(),
                        bounds.as_mut_ptr(),
                    ) == 0
                {
                    return None;
                }
            }
        } else {
            let table = surface.ascii_glyphs(font);
            let widths = surface.widths(usize::from(self.bold))?;
            for i in range.clone() {
                let k = cells[self.columns[i] as usize].codepoint() as usize - 32;
                if matches!(table[k], 0 | 0xffff) {
                    return None;
                }
                self.glyphs[i] = table[k];
                bounds[i] = widths[k];
            }
        }
        let mut previous = 0;
        for (i, abc) in range.clone().zip(bounds.iter()) {
            let col = self.columns[i] as usize;
            let next = col + 1 + usize::from(wide);
            let at = x + col as i32 * surface.cell.0;
            let end = x + next as i32 * surface.cell.0;
            let left = if wide {
                surface.wide_left(at, advance)
            } else {
                surface.x(at)
            };
            let start = left + abc.abcA;
            let right = start + abc.abcB as i32;
            if start < surface.x(at) || right > surface.x(end) {
                return None;
            }
            // 異なる色や書体の字面が同じ境界に接していれば、描画順を変えない。
            let layer = 2 * self.slot + u8::from(wide) + 1;
            for (boundary, touches) in [
                (col, start == surface.x(at)),
                (next, right == surface.x(end)),
            ] {
                if touches {
                    if edges[boundary] != 0 && edges[boundary] != layer {
                        return None;
                    }
                    edges[boundary] = layer;
                }
            }
            if i == range.start {
                self.origin[usize::from(wide)] = (left, top);
            } else {
                self.dx[i - 1] = left - previous;
            }
            previous = left;
            self.dx[i] = if wide {
                surface.wide_left(end, advance)
            } else {
                surface.x(end)
            } - left;
        }
        Some(())
    }
}

impl Surface<'_> {
    pub(super) fn colored_mixed_row(
        &mut self,
        x: i32,
        y: i32,
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> Option<()> {
        let mut storage = [Group::EMPTY; 4];
        let groups = Group::collect(&mut storage, cells, styles, colors)?;
        let mut edges = [0; LIMIT + 1];
        // 配列を並べ替えず、書体ごとに最大 4 組を調べる。全組が確定するまで描画しない。
        enum Pass {
            Prepare,
            Draw,
        }
        for pass in [Pass::Prepare, Pass::Draw] {
            for wide in [true, false] {
                for bold in [false, true] {
                    let mut selected = false;
                    for group in &mut *groups {
                        let range = group.range(wide);
                        if group.bold != bold || range.is_empty() {
                            continue;
                        }
                        if !selected {
                            // SAFETY: 両方の処理で Surface が所有する同じ書体を選ぶ。
                            if unsafe { SelectObject(self.dc, self.fonts[group.font(wide)]) }
                                .is_null()
                            {
                                return None;
                            }
                            selected = true;
                        }
                        match pass {
                            Pass::Prepare => group.prepare(self, cells, x, y, wide, &mut edges)?,
                            Pass::Draw => {
                                let (left, top) = group.origin[usize::from(wide)];
                                if !draw_glyphs(
                                    self.dc,
                                    group.ink,
                                    left,
                                    top,
                                    &group.glyphs[range.clone()],
                                    &group.dx[range],
                                ) {
                                    return None;
                                }
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batches(line: &str) -> Option<usize> {
        let mut app = crate::app::tests::app();
        app.tab_mut().term = hayatty_vt::Terminal::new(600, 2, Default::default());
        app.tab_mut().term.feed(line.as_bytes());
        let (cells, n, _) = app.display_row(0);
        let mut storage = [Group::EMPTY; 4];
        let groups = Group::collect(
            &mut storage,
            &cells[..n],
            app.display_styles(),
            paint::RowInk {
                fg: 0xffffff,
                base: 0,
                row: 0,
                palette: app.display_palette(),
            },
        )?;
        let mut count = 0;
        for group in groups {
            for wide in [true, false] {
                let columns = &group.columns[group.range(wide)];
                assert!(columns.windows(2).all(|p| p[0] < p[1]));
                count += usize::from(!columns.is_empty());
            }
        }
        Some(count)
    }

    #[test]
    fn only_one_batch_per_face_and_color() {
        let colors =
            "\x1b[31m12:34:56 \x1b[32m[情報] \x1b[33mid=0042 \x1b[34m処理完了 0512 件を記録中";
        let bold = "\x1b[31m12:34:56 \x1b[1;32m[情報] \x1b[0;31mid=0042 \x1b[1;32m処理完了 0512 件を記録中\x1b[0m";
        assert_eq!(batches(&colors.repeat(3)), Some(6));
        assert_eq!(batches(&bold.repeat(3)), Some(3));
        assert_eq!(batches(&format!("{colors}\x1b[35m5")), None);
        for tail in ["e\u{301}", "ｶ", "𠮷", "\x1b[4mu", "\x1b[42mb"] {
            assert_eq!(batches(&format!("{bold}{tail}")), None);
        }
    }

    #[test]
    fn glyph_and_cell_limits_reject_the_whole_row() {
        let pair = format!("{}\x1b[32m日", "a".repeat(256));
        assert_eq!(batches(&pair), Some(2));
        assert_eq!(batches(&format!("a{pair}")), None);
        let full = format!("{}{}", "a".repeat(256), "\x1b[32m日".repeat(128));
        assert_eq!(batches(&full), Some(2));
        assert_eq!(batches(&format!("{full}a")), None);
    }
}
