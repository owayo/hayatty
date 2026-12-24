//! Reuse opaque terminal cells only when GDI drew entirely inside their bounds.
//! The cache belongs to one window and font set. A failed row plan has not
//! touched the destination, so the usual renderer can still draw the whole row.
use super::*;
use hayatty_vt::{
    Cell, Style, WidthKind,
    style::{Underline, attr},
};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const SLOTS: usize = 2048;
const MAX_COLUMNS: usize = 4 * paint::MAX_RUN;
const MAX_MISSES: usize = 64;
/// How many varied rows to draw without tiles after a full cache turned out to be useless.
const SKIPPED_ROWS: usize = 128;

// Keep the device bitmap for ordinary logs and echoes. Check only the
// prefix inspected by grouped_row, and only on the rows about to be drawn.
pub(super) fn needed(app: &App, mut rows: std::ops::Range<usize>) -> bool {
    let history = &app.tab().history;
    rows.any(|row| {
        let Some(live) = row.checked_sub(history.rows.len()) else {
            return history.rows[row].cells >= 16;
        };
        let (cells, used, _) = app.display_row(live);
        let len = used.min(cells.len());
        (16..=MAX_COLUMNS).contains(&len)
            && cells[..len.min(32)]
                .iter()
                .any(|c| !matches!(c.0, 32..=126))
    })
}

/// A compatible bitmap or a top-down BGRX DIB with accessible pixels.
pub(super) struct Bitmap {
    handle: HBITMAP,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl Bitmap {
    pub(super) fn accessible(&self) -> bool {
        !self.bits.is_null()
    }

    pub(super) fn new(dc: HDC, width: i32, height: i32, direct: bool) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        if !direct {
            // SAFETY: the caller supplies the destination DC. No CPU access
            // to the device-dependent backing store is permitted.
            let handle = unsafe { CreateCompatibleBitmap(dc, width, height) };
            return (!handle.is_null()).then(|| Self {
                handle,
                bits: null_mut(),
                width,
                height,
            });
        }
        let len = width.checked_mul(height)? as usize;
        if len > isize::MAX as usize / size_of::<u32>() || len > u32::MAX as usize / 4 {
            return None;
        }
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
        // SAFETY: each row contains exactly width DWORDs. Initialize before
        // selecting into a DC, including any unused part of a reused strip.
        unsafe {
            let mut bits = null_mut();
            let handle = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if handle.is_null() {
                return None;
            }
            if bits.is_null() {
                DeleteObject(handle);
                return None;
            }
            let bits = bits.cast::<u32>();
            bits.write_bytes(0, len);
            Some(Self {
                handle,
                bits,
                width,
                height,
            })
        }
    }

    pub(super) fn bitmap(&self) -> HBITMAP {
        self.handle
    }

    fn pixels(&mut self) -> Option<&mut [u32]> {
        if !self.accessible() {
            return None;
        }
        // SAFETY: only the paint thread uses this bitmap. Finish pending GDI
        // work before borrowing it. The borrow ends before the next DC call.
        unsafe {
            (GdiFlush() != 0).then(|| {
                std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize)
            })
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: Buffer restored its original selection or selection failed.
        unsafe {
            DeleteObject(self.handle);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Key {
    ch: char,
    fg: u32,
    bg: u32,
    width: u16,
    height: u16,
    bold: bool,
    wide: bool,
}

impl Key {
    fn bytes(self) -> usize {
        usize::from(self.width) * usize::from(self.height) * size_of::<u32>()
    }

    // Bounded probes even for inputs chosen to collide. Always compare
    // the complete key, including the independently rounded dimensions.
    fn probes(self) -> impl Iterator<Item = usize> {
        let shape = (u64::from(self.width) << 18)
            | (u64::from(self.height) << 2)
            | (u64::from(self.bold) << 1)
            | u64::from(self.wide);
        let mut hash = (self.ch as u64) | (shape << 21);
        for value in [self.fg, self.bg] {
            hash = hash.rotate_left(5) ^ u64::from(value);
            hash = hash.wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        let start = (hash >> (64 - SLOTS.ilog2())) as usize;
        (0..16).map(move |i| (start + i) & (SLOTS - 1))
    }
}

struct Tile {
    key: Key,
    // Empty means ink outside the cell. Remember that result too, so an
    // incompatible font doesn't trigger another trial on every row.
    pixels: Box<[u32]>,
}

#[derive(Default)]
pub(super) struct CellCache {
    slots: Box<[Option<Tile>]>,
    count: usize,
    bytes: usize,
    /// Glyphs copied from tiles that were already here.
    hits: usize,
    /// Varied rows left to draw without tiles.
    skip: usize,
}

impl CellCache {
    pub(super) fn release(&mut self) {
        *self = Self::default();
    }

    fn reserve(&mut self, count: usize, bytes: usize, temporary: usize) -> bool {
        let index = SLOTS * size_of::<Option<Tile>>();
        if self.count + count > SLOTS / 2 || index + self.bytes + bytes + temporary > MAX_BYTES {
            // No stale indices in a plan: abandon this row before copying.
            let useless = self.hits < self.count;
            self.release();
            // Colors that never come back would fill the cache again and again.
            self.skip = if useless { SKIPPED_ROWS } else { 0 };
            return false;
        }
        if self.slots.is_empty() {
            self.slots = std::iter::repeat_with(|| None).take(SLOTS).collect();
        }
        true
    }

    fn lookup(&self, key: Key) -> Option<usize> {
        for slot in key.probes() {
            let tile = self.slots.get(slot)?.as_ref()?;
            if tile.key == key {
                return Some(slot);
            }
        }
        None
    }

    fn insert(&mut self, key: Key, pixels: Box<[u32]>) -> Option<usize> {
        let Some(slot) = key.probes().find(|&i| self.slots[i].is_none()) else {
            self.release();
            return None;
        };
        self.bytes += size_of_val(&*pixels);
        self.count += 1;
        self.slots[slot] = Some(Tile { key, pixels });
        Some(slot)
    }
}

#[derive(Clone, Copy, Default)]
struct Miss {
    key: Key,
    x: i32,
    slot: usize,
}

#[derive(Clone, Copy, Default)]
enum Image {
    #[default]
    Blank,
    Block(char, u32),
    Braille(char, u32),
    Cached(usize),
    Pending(usize),
}

#[derive(Clone, Copy, Default)]
struct Placement {
    x: i32,
    left: i32,
    right: i32,
    bg: u32,
    underline: Option<u32>,
    image: Image,
}

struct Plan {
    placements: [Placement; MAX_COLUMNS],
    len: usize,
    missing: [Miss; MAX_MISSES],
    count: usize,
    glyphs: usize,
    /// Twice the number of draws that the usual renderer would need for these glyphs.
    draws: usize,
    last: Key,
    hits: usize,
}

impl Plan {
    /// Glyph runs draw neighbours of one style together. Narrow glyphs outside ASCII
    /// often come from another font, so that renderer places each of them on its own.
    fn count_draws(&mut self, key: Key) {
        let alone = !key.wide && !key.ch.is_ascii();
        let style = |k: Key| (k.fg, k.bg, k.bold, k.wide, k.ch.is_ascii());
        if alone || self.glyphs == 0 || style(key) != style(self.last) {
            // A run of ASCII costs about half as much as the others.
            self.draws += if key.ch.is_ascii() { 1 } else { 2 };
        }
        self.last = key;
    }

    /// Draw the glyphs collected so far, to make room for more.
    fn flush(&mut self, s: &mut Surface<'_>, y: i32) -> Option<()> {
        s.render_misses(y, &mut self.missing[..self.count])?;
        for placement in &mut self.placements[..self.len] {
            if let Image::Pending(i) = placement.image {
                placement.image = Image::Cached(self.missing[i].slot);
            }
        }
        self.count = 0;
        Some(())
    }

    fn image(&mut self, cache: &CellCache, key: Key, x: i32) -> Option<Image> {
        self.count_draws(key);
        self.glyphs += 1;
        if let Some(slot) = cache.lookup(key) {
            self.hits += 1;
            return (!cache.slots[slot].as_ref()?.pixels.is_empty()).then_some(Image::Cached(slot));
        }
        if let Some(index) = self.missing[..self.count].iter().position(|m| m.key == key) {
            return Some(Image::Pending(index));
        }
        let index = self.count;
        *self.missing.get_mut(index)? = Miss { key, x, slot: 0 };
        self.count += 1;
        // A long sequence of different characters is cheaper as a few glyph runs.
        // Stop before allocating or issuing any GDI. If the usual renderer needs
        // about as many draws, collecting the tiles costs little and pays off later.
        if self.count >= 32
            && self.count * 8 >= self.glyphs * 7
            && (self.draws <= self.count || cache.skip > 0)
        {
            return None;
        }
        Some(Image::Pending(index))
    }

    fn collect(
        &mut self,
        s: &mut Surface<'_>,
        (x, y): (i32, i32),
        height: u16,
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> Option<()> {
        let mut col = 0;
        let mut left = s.x(x);
        while col < cells.len() {
            let cell = cells[col];
            let style = *styles.get(cell.style() as usize)?;
            if cell.is_cluster()
                || style.attrs & (attr::ITALIC | attr::STRIKE | attr::OVERLINE) != 0
                || !matches!(style.underline(), Underline::None | Underline::Single)
            {
                return None;
            }
            let wide = match cell.kind() {
                WidthKind::Narrow => false,
                WidthKind::WideLeft if cells.get(col + 1)?.kind() == WidthKind::WideRight => true,
                _ => return None,
            };
            let at = x + col as i32 * s.cell.0;
            col += 1 + usize::from(wide);
            let right = s.x(x + col as i32 * s.cell.0);
            let mut fg = colors.palette.resolve(style.fg, colors.fg);
            let mut bg = colors.palette.resolve(style.bg, colors.base);
            if style.attrs & attr::REVERSE != 0 {
                std::mem::swap(&mut fg, &mut bg);
            }
            if style.attrs & attr::DIM != 0 {
                fg = crate::theme::mix(fg, bg, 50);
            }
            let hidden = style.attrs & attr::HIDDEN != 0;
            let ch = char::from_u32(cell.codepoint())?;
            let image = match ch {
                '\0' | ' ' => Image::Blank,
                _ if hidden => Image::Blank,
                '\u{1}'..='\u{1f}' | '\u{7f}' => return None,
                '▀'..='▟' if !wide => Image::Block(ch, fg),
                '\u{2800}'..='\u{28ff}' if !wide => Image::Braille(ch, fg),
                // Box rules, emoji and clusters use specialised drawing
                // paths. A partial row is never copied.
                '\u{2500}'..='\u{259f}' | '\u{10000}'.. => return None,
                '\u{2300}'..='\u{27ff}' if wide => return None,
                _ => {
                    if self.count == MAX_MISSES {
                        self.flush(s, y)?;
                    }
                    let key = Key {
                        ch,
                        fg,
                        bg,
                        width: (right - left).try_into().ok()?,
                        height,
                        bold: style.attrs & attr::BOLD != 0,
                        wide,
                    };
                    self.image(s.cells, key, at)?
                }
            };
            self.placements[self.len] = Placement {
                x: at,
                left,
                right,
                bg,
                image,
                underline: (!hidden && style.attrs & attr::UNDERLINE != 0)
                    .then(|| colors.palette.resolve(style.ul, fg)),
            };
            left = right;
            self.len += 1;
        }
        Some(())
    }
}

// Compare whole blocks, which the compiler turns into vector instructions.
// Stopping at the first different pixel would test them one at a time.
fn all_equal(pixels: &[u32], color: u32) -> bool {
    pixels
        .chunks(64)
        .all(|block| block.iter().fold(0, |diff, &p| diff | (p ^ color)) == 0)
}

// The edges of the two columns and the four rows of dots, in pixels of `dst`.
type DotColumns = [[usize; 2]; 2];
type DotRows = [[usize; 2]; 4];

fn fill_dots(
    dst: &mut [u32],
    stride: usize,
    (columns, rows): (DotColumns, &DotRows),
    ch: char,
    ink: u32,
) {
    let bits = ch as u32 - 0x2800;
    for (&[top, bottom], pair) in rows.iter().zip(paint::BRAILLE_BITS) {
        for y in top..bottom {
            let line = &mut dst[y * stride..];
            for ([left, right], bit) in columns.into_iter().zip(pair) {
                if bits & bit != 0 {
                    line[left..right].fill(ink);
                }
            }
        }
    }
}

impl Surface<'_> {
    pub(super) fn cached_row(
        &mut self,
        x: i32,
        y: i32,
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> bool {
        if self.dib.is_none() || !(16..=MAX_COLUMNS).contains(&cells.len()) {
            return false;
        }
        self.copy_cells(x, y, cells, styles, colors).is_some()
    }

    fn copy_cells(
        &mut self,
        x: i32,
        y: i32,
        cells: &[Cell],
        styles: &[Style],
        colors: paint::RowInk<'_>,
    ) -> Option<()> {
        let (cw, lh) = self.cell;
        let (left, top) = (self.x(x), self.y(y));
        let (right, bottom) = (self.x(x + cells.len() as i32 * cw), self.y(y + lh));
        let dib = self.dib.as_ref()?;
        if left < 0 || top < 0 || right > dib.width || bottom > dib.height {
            return None;
        }
        let stride = dib.width as usize;
        let mut plan = Plan {
            placements: [Placement::default(); MAX_COLUMNS],
            len: 0,
            missing: [Miss::default(); MAX_MISSES],
            count: 0,
            glyphs: 0,
            draws: 0,
            last: Key::default(),
            hits: 0,
        };
        let height = (bottom - top).try_into().ok()?;
        if plan
            .collect(self, (x, y), height, cells, styles, colors)
            .is_none()
        {
            self.cells.skip = self.cells.skip.saturating_sub(1);
            return None;
        }
        self.cells.hits += plan.hits;
        if plan.count > 0 {
            self.render_misses(y, &mut plan.missing[..plan.count])?;
        }
        let placements = &plan.placements[..plan.len];
        let (underline_top, underline_bottom) = (self.y(y + lh - 3), self.y(y + lh - 2));
        let (dpi, origin, rows) = (self.dpi, self.origin, self.rows.as_ref());
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let across = |n: i32| px(n) - origin.0;
        // Every position here lies in this row, so its top is not converted again.
        let down = |n: i32| match rows {
            Some(rows) => top + rows.offset(n - y),
            None => px(n) - origin.1,
        };
        let (dot, dot_columns, dot_rows) = paint::braille_grid(cw, lh);
        let dot_rows = std::cell::LazyCell::new(|| {
            dot_rows.map(|dy| [dy, dy + dot].map(|edge| down(y + edge) as usize))
        });
        let dst = self.dib.as_mut()?.pixels()?;
        // A previous row drawn directly (e.g. in italic) may have extended into
        // this one. Never erase that ink with a precomposited default background.
        if plan.glyphs != 0 && placements.iter().any(|p| p.bg == colors.base) {
            for row in top..bottom {
                let at = row as usize * stride;
                let row = &dst[at + left as usize..at + right as usize];
                if !all_equal(row, colors.base) {
                    return None;
                }
            }
        }
        let fill = |dst: &mut [u32], l: i32, t: i32, r: i32, b: i32, color: u32| {
            for row in t..b {
                let at = row as usize * stride;
                dst[at + l as usize..at + r as usize].fill(color);
            }
        };
        for &p in placements {
            match p.image {
                Image::Blank | Image::Block(..) | Image::Braille(..) => {
                    if p.bg != colors.base {
                        fill(dst, p.left, top, p.right, bottom, p.bg);
                    }
                    if let Image::Block(ch, fg) = p.image {
                        // Most blocks reach an edge of the cell, which is known.
                        let across = |n: i32| match n - p.x {
                            0 => p.left,
                            width if width == cw => p.right,
                            _ => across(n),
                        };
                        paint::block_element(ch, p.x, y, cw, lh, (fg, p.bg), |x, y, w, h, ink| {
                            fill(dst, across(x), down(y), across(x + w), down(y + h), ink);
                        });
                    } else if let Image::Braille(ch, fg) = p.image {
                        let columns = dot_columns
                            .map(|dx| [dx, dx + dot].map(|edge| across(p.x + edge) as usize));
                        fill_dots(dst, stride, (columns, &dot_rows), ch, fg);
                    }
                }
                Image::Pending(i) | Image::Cached(i) => {
                    let slot = if matches!(p.image, Image::Pending(_)) {
                        plan.missing[i].slot
                    } else {
                        i
                    };
                    let tile = self.cells.slots[slot].as_ref().unwrap();
                    let width = (p.right - p.left) as usize;
                    let mut offset = top as usize * stride + p.left as usize;
                    for row in tile.pixels.chunks_exact(width) {
                        dst[offset..offset + width].copy_from_slice(row);
                        offset += stride;
                    }
                }
            }
            if let Some(ink) = p.underline {
                fill(dst, p.left, underline_top, p.right, underline_bottom, ink);
            }
        }
        Some(())
    }

    fn render_misses(&mut self, y: i32, missing: &mut [Miss]) -> Option<()> {
        const GUARD: usize = 6;
        let width = usize::from(missing.iter().map(|m| m.key.width).max()?) + 2 * GUARD;
        let height = usize::from(missing[0].key.height) + 2 * GUARD;
        let area = width * height;
        let bytes = missing.iter().map(|m| m.key.bytes()).sum();
        if !self.cells.reserve(
            missing.len(),
            bytes,
            area * missing.len() * size_of::<u32>(),
        ) {
            return None;
        }
        let mut scratch =
            repaint::Buffer::new(self.dc, width as i32, (height * missing.len()) as i32)?;
        // Give each channel in the guard high contrast, even on cells with
        // identical foreground and background. Neighbours may have other colours.
        let guard_color = |fg: u32| ((!fg & 0x808080) >> 7) * 255;
        for (rect, m) in scratch
            .dib
            .pixels()?
            .chunks_exact_mut(area)
            .zip(missing.iter())
        {
            rect.fill(guard_color(m.key.fg));
            for row in rect
                .chunks_exact_mut(width)
                .skip(GUARD)
                .take(usize::from(m.key.height))
            {
                row[GUARD..GUARD + usize::from(m.key.width)].fill(m.key.bg);
            }
        }

        // Use the same Surface methods and absolute coordinates as the direct
        // path, shifting only the physical origin into this temporary strip.
        // SAFETY: scratch owns its private DC and restores the bitmap on drop.
        if unsafe { SetBkMode(scratch.dc, TRANSPARENT as i32) } == 0 {
            return None;
        }
        let (dc, origin) = (self.dc, self.origin);
        self.dc = scratch.dc;
        for (i, m) in missing.iter().enumerate() {
            self.origin = (
                self.px(m.x) - GUARD as i32,
                self.device_y(y) - (i * height + GUARD) as i32,
            );
            let k = m.key;
            let font = if k.bold { Font::Bold } else { Font::Mono };
            let mut buf = [0; 4];
            let text = k.ch.encode_utf8(&mut buf);
            let drawn = if k.ch.is_ascii() {
                self.ascii_run(m.x, y, font, k.fg, text.as_bytes())
            } else {
                k.wide && paint::wide_glyph(k.ch as u32) && self.wide_run(m.x, y, font, k.fg, text)
            };
            if !drawn {
                self.text(m.x, y, font, k.fg, text);
            }
        }
        (self.dc, self.origin) = (dc, origin);

        let mut fits = true;
        for (rect, m) in scratch.dib.pixels()?.chunks_exact(area).zip(missing) {
            let k = m.key;
            let guard = guard_color(k.fg);
            let end = GUARD + usize::from(k.width);
            let mut pixels = Vec::with_capacity(k.bytes() / size_of::<u32>());
            let outside = rect.chunks_exact(width).enumerate().any(|(i, row)| {
                if (GUARD..height - GUARD).contains(&i) {
                    pixels.extend_from_slice(&row[GUARD..end]);
                    row[..GUARD].iter().chain(&row[end..]).any(|&p| p != guard)
                } else {
                    row.iter().any(|&p| p != guard)
                }
            });
            if outside {
                fits = false;
                pixels.clear();
            }
            m.slot = self.cells.insert(k, pixels.into_boxed_slice())?;
        }
        fits.then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;

    // The reference uses the old GDI paths on the same kind of bitmap. A strip
    // starts at a nonzero physical origin, just as in Repaint::copy.
    fn render(
        a: &App,
        dpi: f32,
        rows: std::ops::Range<usize>,
        resources: &mut RenderResources,
        cached: bool,
    ) -> Vec<u32> {
        let px = |x: i32| (x as f32 * dpi).round() as i32;
        let y = |r: usize| TOP + r as i32 * a.font.line_height();
        let (left, top) = (px(a.left()), px(y(rows.start)));
        let mut buffer =
            repaint::Buffer::new(null_mut(), px(a.width) - left, px(y(rows.end)) - top).unwrap();
        // SAFETY: buffer and resources outlive the selected bitmap and fonts.
        unsafe {
            let saved = SaveDC(buffer.dc);
            SetBkMode(buffer.dc, TRANSPARENT as i32);
            let mut s = Surface::new(buffer.dc, dpi, &a.font, resources);
            s.origin = (left, top);
            if cached {
                s.dib = Some(&mut buffer.dib);
            }
            s.rect(
                a.left(),
                y(rows.start),
                a.width - a.left(),
                y(rows.end) - y(rows.start),
                0,
                a.terminal_background(),
            );
            paint::terminal_rows(a, &mut s, rows);
            drop(s);
            RestoreDC(buffer.dc, saved);
        }
        buffer.dib.pixels().unwrap().to_vec()
    }

    #[test]
    fn repeated_cells_match_direct_drawing_after_each_change_and_partial_paint() {
        let mut a = app();
        a.resize(880, 400);
        let lines = [
            "\x1b[41;1mabc \x1b[42;22m日本語 ".repeat(5),
            "\x1b[31mabc\x1b[32mdef\x1b[33mghi\x1b[34mjkl\x1b[35mmno\x1b[36mpqr".repeat(3),
            "한국어 价格 ｶﾀｶﾅ ①★∞\u{e0b0}".repeat(3),
            "\x1b[2;7m▁▂▃▄▅▆▇█▀▐▊▍▕░▒▓▖▘▙▚▛▜▝▞▟".repeat(2),
            "\x1b[4;58;5;5munder \x1b[24;44m語 \x1b[0m   ".repeat(5),
            "CPU \x1b[32m⣀⣤\x1b[33m⣶⣿\x1b[1;31;44m⢸⡇\x1b[0;7m⠛⠉\x1b[0m 42% ".repeat(4),
            "abc\x1b[3mfj\x1b[0;44mZ\x1b[0me\u{301}😀 か\u{3099}".repeat(3),
            "\x1b[4:3mwave\x1b[0;9mstrike\x1b[0;53moverline".repeat(2),
            "https://example.org/long-link".to_owned(),
        ];
        for line in lines {
            a.tab_mut().term.feed(line.as_bytes());
            a.tab_mut().term.feed(b"\x1b[0m\r\n");
        }
        let mut resources = RenderResources::default();
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            for rows in [0..9, 0..9, 2..4, 4..7, 7..9, 0..9] {
                let direct = render(
                    &a,
                    dpi,
                    rows.clone(),
                    &mut RenderResources::default(),
                    false,
                );
                let cached = render(&a, dpi, rows.clone(), &mut resources, true);
                let mismatch = cached.iter().zip(direct).position(|(a, b)| *a != b);
                assert_eq!(mismatch, None, "dpi {dpi} rows {rows:?}");
            }
            assert!(!resources.cells.slots.is_empty());
            a.tab_mut()
                .term
                .feed(b"\x1b]4;1;#123456\x07\x1b[1;3H\x1b[31mabc\x1b[0m");
            a.selection = Some(Selection::Drag((0, 1), (1, 6)));
            a.update_hover(
                Target::Screen,
                a.left() + PAD + 1,
                TOP + 8 * a.font.line_height() + 1,
            );
            let direct = render(&a, dpi, 0..9, &mut RenderResources::default(), false);
            assert!(render(&a, dpi, 0..9, &mut resources, true) == direct);
            a.selection = None;
        }
    }

    #[test]
    fn braille_pixels_match_gdi_batches_and_single_dots() {
        for history in [false, true] {
            let runs = paint::braille_fixture(false, history);
            let single = paint::braille_fixture(true, history);
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                for rows in [0..runs.tab().term.rows(), 1..3] {
                    let draw = |a: &App, cached| {
                        let mut resources = RenderResources::default();
                        render(a, dpi, rows.clone(), &mut resources, cached)
                    };
                    let expected = draw(&single, false);
                    for (name, pixels) in [
                        ("batches", draw(&runs, false)),
                        ("pixels", draw(&runs, true)),
                    ] {
                        assert!(
                            pixels == expected,
                            "{name}, history {history}, {dpi}, {rows:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fills_need_no_tiles_and_diverse_or_unsupported_rows_never_paint_a_prefix() {
        let mut a = app();
        a.resize(960, 240);
        let colors = (0..64)
            .map(|i| format!("\x1b[48;5;{}m▀", i + 16))
            .collect::<String>();
        let unique: String = (0..36)
            .map(|i| char::from_u32(0x4e00 + i).unwrap())
            .collect();
        for line in [
            colors,
            unique,
            "A".repeat(30) + "\x1b[3mfi",
            "한국어".repeat(5) + "😀",
        ] {
            a.tab_mut().term.feed(b"\x1b[0m\x1b[2J\x1b[H");
            a.tab_mut().term.feed(line.as_bytes());
            let mut resources = RenderResources::default();
            let cached = render(&a, 1.25, 0..1, &mut resources, true);
            let direct = render(&a, 1.25, 0..1, &mut RenderResources::default(), false);
            assert!(cached == direct);
            assert!(resources.cells.slots.is_empty());
        }
    }

    #[test]
    fn halfwidth_kana_reuse_tiles_however_varied_the_row_is() {
        let mut a = app();
        let (w, h) = a
            .grid_window_size(120, 5, (0, 0), (i32::MAX, i32::MAX))
            .unwrap();
        a.resize(w, h);
        let kana: Vec<char> = ('\u{ff71}'..='\u{ff9d}').collect();
        // One color, and a color per cell with more kinds of tiles than one batch holds.
        for colors in [1, 7] {
            let tiles: Vec<_> = (0..120).map(|i| (i % colors, kana[i % 45])).collect();
            let line: String = tiles
                .iter()
                .map(|(color, ch)| format!("\x1b[3{}m{ch}", color + 1))
                .collect();
            let kinds = tiles.iter().collect::<std::collections::HashSet<_>>().len();
            assert_eq!(kinds > MAX_MISSES, colors == 7);
            a.tab_mut().term.feed(b"\x1b[0m\x1b[2J\x1b[H");
            a.tab_mut().term.feed(line.as_bytes());
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                let mut resources = RenderResources::default();
                let direct = render(&a, dpi, 0..1, &mut RenderResources::default(), false);
                for _ in 0..2 {
                    let cached = render(&a, dpi, 0..1, &mut resources, true);
                    assert!(cached == direct, "{colors} colors at {dpi}");
                }
                // A glyph that leaves its cell stops the row after the batch with that glyph.
                let count = resources.cells.count;
                let rejected = |tile: &Tile| tile.pixels.is_empty();
                if !resources.cells.slots.iter().flatten().any(rejected) {
                    assert_eq!(count, kinds, "{colors} colors at {dpi}");
                }
                assert!(count >= kinds.min(MAX_MISSES));
            }
        }
    }

    #[test]
    fn colors_that_never_repeat_stop_filling_the_cache() {
        let mut a = app();
        let (w, h) = a
            .grid_window_size(120, 40, (0, 0), (i32::MAX, i32::MAX))
            .unwrap();
        a.resize(w, h);
        let page = |color: &dyn Fn(u32) -> String| {
            let mut out = String::new();
            for i in 0..120 * 40u32 {
                if i % 120 == 0 && i != 0 {
                    out += "\r\n";
                }
                out += &color(i);
                out.push(char::from_u32(0xff71 + i % 45).unwrap());
            }
            out
        };
        let mut resources = RenderResources::default();
        a.tab_mut()
            .term
            .feed(page(&|i| format!("\x1b[38;2;{};{};9m", i / 256, i % 256)).as_bytes());
        let cached = render(&a, 1., 0..40, &mut resources, true);
        assert!(cached == render(&a, 1., 0..40, &mut RenderResources::default(), false));
        assert_eq!(resources.cells.count, 0);
        assert!(resources.cells.skip > 0);
        // Letters that do come back are collected again a few screens later.
        a.tab_mut().term.feed(b"\x1b[0m\x1b[2J\x1b[H");
        a.tab_mut().term.feed(page(&|_| String::new()).as_bytes());
        for _ in 0..=SKIPPED_ROWS / 40 {
            let cached = render(&a, 1., 0..40, &mut resources, true);
            assert!(cached == render(&a, 1., 0..40, &mut RenderResources::default(), false));
        }
        assert_eq!((resources.cells.count, resources.cells.skip), (45, 0));
    }

    #[test]
    fn cached_pixels_never_erase_ink_from_another_row_or_a_rejected_glyph() {
        let mut a = app();
        let mut resources = RenderResources::default();
        let (w, h) = (a.font.cell_width(), a.font.line_height());
        let mut buffer = repaint::Buffer::new(null_mut(), 16 * w, h).unwrap();
        let mut s = Surface::new(buffer.dc, 1., &a.font, &mut resources);
        s.dib = Some(&mut buffer.dib);
        let colors = paint::RowInk {
            fg: 0xffcc00,
            base: 0,
            palette: a.display_palette(),
        };
        let styles = [Style::default(); 2];
        let cells = [Cell::narrow('x' as u32, 1); 16];
        let key = Key {
            ch: 'x',
            width: w as u16,
            height: h as u16,
            fg: colors.fg,
            ..Default::default()
        };
        // A synthetic tile makes both paths independent of installed fonts.
        assert!(s.cells.reserve(1, key.bytes(), 0));
        let slot = s
            .cells
            .insert(key, vec![colors.fg; (w * h) as usize].into_boxed_slice())
            .unwrap();
        let last = (16 * w * h - 1) as usize;
        s.dib.as_mut().unwrap().pixels().unwrap()[last] = 0x131415;
        assert!(!s.cached_row(0, 0, &cells, &styles, colors));
        let pixels = s.dib.as_mut().unwrap().pixels().unwrap();
        assert!(pixels[..last].iter().all(|&p| p == 0));
        assert_eq!(pixels[last], 0x131415);
        pixels[last] = 0;
        assert!(s.cached_row(0, 0, &cells, &styles, colors));
        let pixels = s.dib.as_mut().unwrap().pixels().unwrap();
        assert!(pixels.iter().all(|&p| p == colors.fg));
        pixels.fill(0);
        s.cells.slots[slot].as_mut().unwrap().pixels = Box::default();
        assert!(!s.cached_row(0, 0, &cells, &styles, colors));
        assert!(
            s.dib
                .as_mut()
                .unwrap()
                .pixels()
                .unwrap()
                .iter()
                .all(|&p| p == 0)
        );
        drop(s);
        a.font.terminal_size += 1;
        drop(Surface::new(buffer.dc, 1., &a.font, &mut resources));
        assert!(resources.cells.slots.is_empty());
        assert!(resources.cells.reserve(1, 512, 128));
        repaint::Repaint::default().release(null_mut(), &mut resources);
        assert!(resources.cells.slots.is_empty());
    }

    #[test]
    fn font_sizes_and_fractional_cell_sizes_match_direct_output() {
        let mut a = app();
        let mut resources = RenderResources::default();
        for size in [10, 11, 12, 13, 15, 18, 21, 24] {
            a.font.terminal_size = size;
            a.resize(1224, 789);
            for scene in [
                "\x1b[42m朝日本語語わざ計算 abc ",
                "aＡアか中국か价格そ字漢字",
                "αΣαβ Москва Привет ",
                "\x1b[4màÃÄæåéñôú字語半角ｱἄ ",
                "あいう 漢字 仮名 々",
                "\x1b[1mA1A2█▄あ福漢字ｱﾊﾝ ",
                "象形文字 簡体字测试记录",
                "\x1b[48;5;24mAaBbCc ×☐にほんご",
                "\x1b[35m█\x1b[32m▲★ℂΩ◔✭⎿ \x1b[34m☑",
                "タイภาษาไทย אבג العربية ",
                "\x1b[1m\x1b[2m㊤㊥㊦○◆♠\x1b[0m",
                "\x1b[48;5;23m\x1b[31mabc \x1b[32mdef \x1b[33mghi \x1b[34mjkl \x1b[35mmno \x1b[36mpqr ",
            ] {
                let t = &mut a.tab_mut().term;
                t.feed(b"\x1b[0m\x1b[2J\x1b[H");
                t.feed(scene.repeat(5).as_bytes());
                for dpi in [1., 1.25, 1.5, 1.75, 2., 2.25] {
                    let direct = render(&a, dpi, 0..3, &mut RenderResources::default(), false);
                    let accelerated = render(&a, dpi, 0..3, &mut resources, true);
                    let mismatch = direct
                        .iter()
                        .zip(accelerated.iter())
                        .position(|(a, b)| a != b);
                    assert_eq!(mismatch, None, "{scene:?} size {size}, scale {dpi}");
                }
            }
        }
    }

    #[test]
    fn decomposed_kana_use_the_same_pixels_as_precomposed_kana() {
        let mut a = app();
        a.resize(980, 400);
        let mut resources = RenderResources::default();
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut draw = |line: &str| {
                let t = &mut a.tab_mut().term;
                t.feed(b"\x1b[2J\x1b[H\x1b[0m");
                t.feed(line.repeat(4).as_bytes());
                t.feed(b"\x1b[1;5H");
                render(&a, dpi, 0..2, &mut resources, true)
            };
            let composed = draw("\x1b[44m日本がぎぐ パプペポ\x1b[0m ");
            let decomposed = draw(
                "\x1b[44m日本か\u{3099}き\u{3099}く\u{3099} ハ\u{309a}フ\u{309a}ヘ\u{309a}ホ\u{309a}\x1b[0m ",
            );
            assert!(composed == decomposed, "scale {dpi}");
        }
    }

    #[test]
    fn ascii_and_short_echoes_keep_the_device_bitmap() {
        let mut a = app();
        a.resize(880, 400);
        a.tab_mut().term.feed(b"ordinary terminal output\r\n$ x");
        assert!(!needed(&a, 0..2));
        a.tab_mut().term.feed("\r\n한국어 한국어 한국어".as_bytes());
        assert!(!needed(&a, 0..2));
        assert!(needed(&a, 2..3));
        assert!(needed(&a, 0..3));
        a.tab_mut().term.feed(b"\r\n\x1b[44m0123456789abcdef");
        assert!(needed(&a, 3..4));
    }

    #[test]
    fn cache_budget_includes_the_index_and_idle_drops_both() {
        let mut cache = CellCache::default();
        assert!(cache.reserve(1, 256, 128));
        assert!(!cache.slots.is_empty());
        assert!(!cache.reserve(1, MAX_BYTES - 1, 0));
        assert!(cache.slots.is_empty());
        assert!(cache.reserve(1, 1024, 128));
        let key = Key {
            ch: '水',
            width: 16,
            height: 16,
            wide: true,
            ..Default::default()
        };
        let slot = cache
            .insert(key, vec![0u32; 256].into_boxed_slice())
            .unwrap();
        assert_eq!(cache.bytes, 1024);
        assert_eq!(cache.lookup(key), Some(slot));
        assert_eq!(cache.lookup(Key { width: 17, ..key }), None);
        assert_eq!(
            cache.lookup(Key {
                bg: 0x333333,
                ..key
            }),
            None
        );
        assert_eq!(cache.lookup(Key { bold: true, ..key }), None);
        assert_eq!(cache.lookup(Key { wide: false, ..key }), None);
        cache.release();
        assert!(cache.slots.is_empty());
        assert_eq!(cache.bytes, 0);
        assert_eq!(cache.count, 0);
    }
}
