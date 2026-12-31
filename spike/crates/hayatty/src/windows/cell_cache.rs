//! Reuse opaque terminal cells only when GDI drew entirely inside their bounds.
//! The cache belongs to one window and font set. A failed row plan has not
//! touched the destination, so the usual renderer can still draw the whole row.
use super::*;
use hayatty_vt::{
    Cell, Style, WidthKind,
    style::{Underline, attr},
};
use paint::box_drawing::{self, Axis};
use std::cell::LazyCell;

const MAX_BYTES: usize = 4 * 1024 * 1024;
/// Twice the number of tiles. A selected command has tiles of its own, and so do cells that
/// round to one more pixel, so a screen can need several times the characters it shows.
const SLOTS: usize = 4096;
const MAX_COLUMNS: usize = 4 * paint::MAX_RUN;
const MAX_MISSES: usize = 64;
/// The room around a glyph that shows whether its ink leaves the cell.
const GUARD: usize = 6;
/// The bitmap for drawing glyphs stays until the cache goes, so keep it small. Drawing fewer
/// glyphs at a time takes no longer.
const SCRATCH_BYTES: usize = 64 * 1024;
/// How many varied rows to draw without tiles after a full cache turned out to be useless.
const SKIPPED_ROWS: usize = 256;

// Several long rows amortize the first batch of glyphs. Only full repaints can
// opt in: a burst of output can invalidate a large strip on every scroll.
pub(super) const ASCII_COLUMNS: usize = 64;
const ASCII_ROWS: usize = 16;

// Check a prefix of the printable ASCII row for repeated ink. The row plan
// itself can still reject a run of distinct letters or an overhanging glyph.
fn repeated_ascii(cells: &[Cell]) -> bool {
    let mut seen = 0u128;
    let mut repeats = 0;
    for &Cell(ch) in cells.iter().filter(|c| c.0 != 32).take(32) {
        let bit = 1u128 << ch;
        if seen & bit != 0 {
            repeats += 1;
            if repeats >= 4 {
                return true;
            }
        }
        seen |= bit;
    }
    false
}

pub(super) fn needed(app: &App, band: Option<std::ops::Range<usize>>) -> bool {
    let full = band.is_none() && app.tab().term.rows() >= ASCII_ROWS;
    let mut rows = band.unwrap_or_else(|| 0..app.tab().term.rows());
    let mut ascii_rows = 0;
    let history = &app.tab().history;
    rows.any(|row| {
        let Some(live) = row.checked_sub(history.rows.len()) else {
            return history.rows[row].cells >= 16;
        };
        let (cells, used, _) = app.display_row(live);
        let len = used.min(cells.len());
        if !(16..=MAX_COLUMNS).contains(&len) {
            return false;
        }
        // A row can turn to colors or Japanese after any number of ASCII cells.
        if cells[..len].iter().any(|c| !matches!(c.0, 32..=126)) {
            return true;
        }
        if full && len >= ASCII_COLUMNS && repeated_ascii(&cells[..len]) {
            ascii_rows += 1;
        }
        ascii_rows == ASCII_ROWS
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
        // SAFETY: each row contains exactly width DWORDs. Windows hands out new pages
        // filled with zeros. Every paint covers the part that it reads or copies.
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
            Some(Self {
                handle,
                bits: bits.cast(),
                width,
                height,
            })
        }
    }

    pub(super) fn bitmap(&self) -> HBITMAP {
        self.handle
    }

    pub(super) fn width(&self) -> i32 {
        self.width
    }

    pub(super) fn pixels(&mut self) -> Option<&mut [u32]> {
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
    /// By hash, one more than the number of the tile. Zero marks a free slot.
    index: Box<[u16]>,
    tiles: Vec<Tile>,
    bytes: usize,
    /// Glyphs copied from tiles that were already here.
    hits: usize,
    /// Varied rows left to draw without tiles.
    skip: usize,
    /// Where the glyphs are drawn before their pixels become tiles.
    scratch: Option<repaint::Buffer>,
    /// Rows drawn from tiles and fills.
    #[cfg(test)]
    rows: usize,
}

impl CellCache {
    pub(super) fn release(&mut self) {
        *self = Self::default();
    }

    fn reserve(&mut self, count: usize, bytes: usize, temporary: usize) -> bool {
        const INDEX: usize = SLOTS * size_of::<u16>() + SLOTS / 2 * size_of::<Tile>();
        if self.tiles.len() + count > SLOTS / 2
            || INDEX + self.bytes + bytes + temporary > MAX_BYTES
        {
            // No stale indices in a plan: abandon this row before copying.
            let useless = self.hits < self.tiles.len();
            self.release();
            // Colors that never come back would fill the cache again and again.
            self.skip = if useless { SKIPPED_ROWS } else { 0 };
            return false;
        }
        if self.index.is_empty() {
            self.index = vec![0; SLOTS].into_boxed_slice();
        }
        true
    }

    fn lookup(&self, key: Key) -> Option<usize> {
        for slot in key.probes() {
            let tile = usize::from(*self.index.get(slot)?).checked_sub(1)?;
            if self.tiles[tile].key == key {
                return Some(tile);
            }
        }
        None
    }

    fn insert(&mut self, key: Key, pixels: Box<[u32]>) -> Option<usize> {
        let Some(slot) = key.probes().find(|&i| self.index[i] == 0) else {
            self.release();
            return None;
        };
        self.bytes += size_of_val(&*pixels);
        self.tiles.push(Tile { key, pixels });
        self.index[slot] = self.tiles.len() as u16;
        Some(self.tiles.len() - 1)
    }
}

#[derive(Clone, Copy, Default)]
struct Miss {
    key: Key,
    x: i32,
    tile: usize,
}

#[derive(Clone, Copy, Default)]
enum Image {
    #[default]
    Blank,
    Block(char, u32),
    Braille(char, u32),
    /// A box drawing character. Only a horizontal rule can span several cells.
    Rule(char, u32, u16),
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
                placement.image = Image::Cached(self.missing[i].tile);
            }
        }
        self.count = 0;
        Some(())
    }

    fn image(&mut self, cache: &CellCache, key: Key, x: i32) -> Option<Image> {
        self.count_draws(key);
        self.glyphs += 1;
        if let Some(tile) = cache.lookup(key) {
            self.hits += 1;
            return (!cache.tiles[tile].pixels.is_empty()).then_some(Image::Cached(tile));
        }
        if let Some(index) = self.missing[..self.count].iter().position(|m| m.key == key) {
            return Some(Image::Pending(index));
        }
        let index = self.count;
        *self.missing.get_mut(index)? = Miss { key, x, tile: 0 };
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
                WidthKind::Narrow | WidthKind::WrapPad => false,
                WidthKind::WideLeft if cells.get(col + 1)?.kind() == WidthKind::WideRight => true,
                _ => return None,
            };
            let ch = char::from_u32(cell.codepoint())?;
            let first = col;
            col += 1 + usize::from(wide);
            // Blanks and horizontal rules go on over equal cells.
            if !wide && (matches!(ch, '\0' | ' ') || box_drawing::horizontal(ch)) {
                col += cells[col..].iter().take_while(|&&c| c == cell).count();
            }
            let at = x + first as i32 * s.cell.0;
            let right = s.x(x + col as i32 * s.cell.0);
            let mut fg = colors.palette.resolve(style.fg, colors.fg);
            let mut bg = colors.palette.resolve(style.bg, colors.base);
            if style.attrs & attr::REVERSE != 0 {
                std::mem::swap(&mut fg, &mut bg);
            }
            // The color of the terminal itself is not painted. The row shows through.
            if bg == colors.base {
                bg = colors.row;
            }
            if style.attrs & attr::DIM != 0 {
                fg = crate::theme::mix(fg, bg, 50);
            }
            let hidden = style.attrs & attr::HIDDEN != 0;
            let image = match ch {
                '\0' | ' ' => Image::Blank,
                _ if hidden => Image::Blank,
                '\u{1}'..='\u{1f}' | '\u{7f}' => return None,
                '▀'..='▟' if !wide => Image::Block(ch, fg),
                '\u{2800}'..='\u{28ff}' if !wide => Image::Braille(ch, fg),
                // Without samples for this scale, GDI fills other pixels for the arc.
                '╭'..='╰' if !wide => {
                    rounded::quarter_scale(s.dpi, right - left, i32::from(height))?;
                    Image::Rule(ch, fg, 1)
                }
                '─'..='╿' if !wide => Image::Rule(ch, fg, (col - first) as u16),
                // Emoji and clusters use specialised drawing paths. A partial
                // row is never copied.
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
        let drawn = self.copy_cells(x, y, cells, styles, colors).is_some();
        #[cfg(test)]
        {
            self.cells.rows += usize::from(drawn);
        }
        drawn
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
        let dot_rows =
            LazyCell::new(|| dot_rows.map(|dy| [dy, dy + dot].map(|edge| down(y + edge) as usize)));
        // An axis measures its lengths over many cells, which reach below this row.
        let rule_rows = LazyCell::new(|| {
            let device = |n| rows.map_or_else(|| px(n), |rows| rows.device(n));
            Axis::new(y, lh, cw, |n| device(n) - origin.1)
        });
        let dst = self.dib.as_mut()?.pixels()?;
        // A previous row drawn directly (e.g. in italic) may have extended into
        // this one. Never erase that ink with a precomposited default background.
        if plan.glyphs != 0 && placements.iter().any(|p| p.bg == colors.row) {
            for row in top..bottom {
                let at = row as usize * stride;
                let row = &dst[at + left as usize..at + right as usize];
                if !all_equal(row, colors.row) {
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
                Image::Pending(i) | Image::Cached(i) => {
                    let tile = if matches!(p.image, Image::Pending(_)) {
                        plan.missing[i].tile
                    } else {
                        i
                    };
                    let tile = &self.cells.tiles[tile];
                    let width = (p.right - p.left) as usize;
                    let mut offset = top as usize * stride + p.left as usize;
                    for row in tile.pixels.chunks_exact(width) {
                        dst[offset..offset + width].copy_from_slice(row);
                        offset += stride;
                    }
                }
                _ if p.bg != colors.row => fill(dst, p.left, top, p.right, bottom, p.bg),
                _ => {}
            }
            match p.image {
                Image::Blank | Image::Pending(_) | Image::Cached(_) => {}
                Image::Block(ch, fg) => {
                    // Most blocks reach an edge of the cell, which is known.
                    let across = |n: i32| match n - p.x {
                        0 => p.left,
                        width if width == cw => p.right,
                        _ => across(n),
                    };
                    paint::block_element(ch, p.x, y, cw, lh, (fg, p.bg), |x, y, w, h, ink| {
                        fill(dst, across(x), down(y), across(x + w), down(y + h), ink);
                    });
                }
                Image::Braille(ch, fg) => {
                    let columns = dot_columns
                        .map(|dx| [dx, dx + dot].map(|edge| across(p.x + edge) as usize));
                    fill_dots(dst, stride, (columns, &dot_rows), ch, fg);
                }
                Image::Rule(ch, fg, cells) => {
                    let (cell, cells) = ([p.x, y, cw, lh], usize::from(cells));
                    if let Some([x, y, w, h]) = box_drawing::thin(ch, cell, cells) {
                        fill(dst, across(x), down(y), across(x + w), down(y + h), fg);
                    } else if matches!(ch, '╭'..='╰') {
                        let place = (paint::rounded::Corner::new(cell, ch), dpi, rows);
                        rounded::corner_pixels(dst, stride, (p.left, top), place, fg);
                    } else {
                        let axes = |i| [Axis::new(p.x + i as i32 * cw, cw, cw, across), *rule_rows];
                        box_drawing::draw(ch, cells, axes, |x, y, w, h| {
                            fill(dst, x, y, x + w, y + h, fg);
                        });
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
        // Any glyph fits a box for a wide cell, which takes one more pixel in some columns.
        let width = self.px(2 * self.cell.0) as usize + 1 + 2 * GUARD;
        let height = usize::from(missing.first()?.key.height) + 2 * GUARD;
        let area = width * height;
        let batch = (SCRATCH_BYTES / (area * size_of::<u32>())).clamp(1, MAX_MISSES);
        let bytes = missing.iter().map(|m| m.key.bytes()).sum();
        if !self
            .cells
            .reserve(missing.len(), bytes, area * batch * size_of::<u32>())
        {
            return None;
        }
        let size = (width as i32, (height * batch) as i32);
        let kept = self.cells.scratch.take();
        let mut scratch = kept
            .filter(|scratch| (scratch.dib.width, scratch.dib.height) == size)
            .or_else(|| repaint::Buffer::new(self.dc, size.0, size.1))?;
        let mut fits = true;
        for part in missing.chunks_mut(batch) {
            fits &= self.render_batch(y, part, &mut scratch, (width, height))?;
        }
        self.cells.scratch = Some(scratch);
        fits.then_some(())
    }

    /// Draw glyphs below each other and keep their pixels. `None` leaves some without a tile.
    /// The result tells whether all the ink stayed inside the cells.
    fn render_batch(
        &mut self,
        y: i32,
        missing: &mut [Miss],
        scratch: &mut repaint::Buffer,
        (width, height): (usize, usize),
    ) -> Option<bool> {
        let area = width * height;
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
        // SAFETY: scratch owns its private DC. Restoring it deselects our fonts,
        // which can go before the bitmap does.
        let saved = unsafe {
            let saved = SaveDC(scratch.dc);
            if saved == 0 || SetBkMode(scratch.dc, TRANSPARENT as i32) == 0 {
                return None;
            }
            saved
        };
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
        // SAFETY: the state was saved above, on the same DC.
        unsafe { RestoreDC(scratch.dc, saved) };

        let mut fits = true;
        for (rect, m) in scratch.dib.pixels()?.chunks_exact(area).zip(missing) {
            let k = m.key;
            let guard = guard_color(k.fg);
            let end = GUARD + usize::from(k.width);
            let mut pixels = Vec::with_capacity(k.bytes() / size_of::<u32>());
            let outside = rect.chunks_exact(width).enumerate().any(|(i, row)| {
                if (GUARD..height - GUARD).contains(&i) {
                    pixels.extend_from_slice(&row[GUARD..end]);
                    !all_equal(&row[..GUARD], guard) || !all_equal(&row[end..], guard)
                } else {
                    !all_equal(row, guard)
                }
            });
            if outside {
                fits = false;
                pixels.clear();
            }
            m.tile = self.cells.insert(k, pixels.into_boxed_slice())?;
        }
        Some(fits)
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
        let height = a.font.line_height();
        let grid = RowGrid::new(height, dpi);
        let y = |r: usize| TOP + r as i32 * height;
        let (left, top) = (px(a.left()), grid.device(y(rows.start)));
        let mut buffer = repaint::Buffer::new(
            null_mut(),
            px(a.width) - left,
            grid.device(y(rows.end)) - top,
        )
        .unwrap();
        // SAFETY: buffer and resources outlive the selected bitmap and fonts.
        unsafe {
            let saved = SaveDC(buffer.dc);
            SetBkMode(buffer.dc, TRANSPARENT as i32);
            let mut s = Surface::new(buffer.dc, dpi, &a.font, resources);
            s.origin = (left, top);
            s.rows(Some(height));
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
        // The high byte has no display meaning. AlphaBlend sets it, unlike a fill.
        let pixels = buffer.dib.pixels().unwrap();
        pixels.iter().map(|pixel| pixel & 0xffffff).collect()
    }

    /// Draw the rows from tiles, and compare them with GDI in groups and one run at a time.
    /// Return how many rows came from tiles.
    fn compare(
        a: &App,
        dpi: f32,
        rows: std::ops::Range<usize>,
        resources: &mut RenderResources,
        label: &str,
    ) -> usize {
        resources.cells.rows = 0;
        let pixels = render(a, dpi, rows.clone(), resources, true);
        let drawn = resources.cells.rows;
        for sequential in [false, true] {
            let mut reference = RenderResources {
                sequential,
                ..Default::default()
            };
            let expected = render(a, dpi, rows.clone(), &mut reference, false);
            let width = expected.len() / rows.len();
            let wrong = pixels.iter().zip(&expected).position(|(a, b)| a != b);
            assert_eq!(
                wrong.map(|at| (rows.start + at / width, at % width)),
                None,
                "{label}, scale {dpi}, apart {sequential}"
            );
        }
        drawn
    }

    fn feed(a: &mut App, lines: &[String]) {
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b[0m\x1b[2J\x1b[H");
        t.feed(lines.join("\x1b[0m\r\n").as_bytes());
        t.feed(b"\x1b[0m");
    }

    const SCALES: [f32; 5] = [1., 1.25, 1.5, 1.75, 2.];

    #[test]
    fn every_rule_matches_direct_drawing_from_the_same_path_as_text() {
        let rules: Vec<char> = ('\u{2500}'..='\u{257f}').collect();
        let mut lines = Vec::new();
        for sgr in [
            "0",
            "1",
            "31;44",
            "1;2;32",
            "7",
            "2;7;33;45",
            "4",
            "4;58;5;3;42",
            "8;41",
            "1;2;4;7;35",
        ] {
            for part in rules.chunks(43) {
                lines.push(format!("\x1b[{sgr}m{}", part.iter().collect::<String>()));
            }
        }
        // Runs of one rule end where the character, the colors or the underline change.
        for ch in "─━═┄┅┈┉╌╍".chars() {
            let run = ch.to_string().repeat(9);
            lines.push(format!(
                "{run}\x1b[4m{run}\x1b[24;31m{run}\x1b[44m{run}\x1b[2m{run}┼{run}"
            ));
        }
        let mut a = app();
        a.sidebar = false;
        for size in [10, 13, 15, 24] {
            a.font.terminal_size = size;
            let (w, h) = a
                .grid_window_size(72, lines.len() as i32, (0, 0), (i32::MAX, i32::MAX))
                .unwrap();
            a.resize(w, h);
            feed(&mut a, &lines);
            let mut resources = RenderResources::default();
            let label = format!("size {size}");
            for dpi in SCALES {
                let drawn = compare(&a, dpi, 0..lines.len(), &mut resources, &label);
                assert_eq!(drawn, lines.len(), "{label}, scale {dpi}");
                // A band that starts below the first row.
                assert_eq!(compare(&a, dpi, 7..12, &mut resources, &label), 5);
            }
            // At a scale between the steps of 25%, GDI fills other pixels for the corners.
            let corners = |line: &&String| line.contains('╭') && !line.contains("[8;");
            let drawn = compare(&a, 106. / 96., 0..lines.len(), &mut resources, &label);
            assert_eq!(drawn, lines.len() - lines.iter().filter(corners).count());
            // Rules take no memory of their own.
            assert!(resources.cells.tiles.is_empty());
        }
    }

    #[test]
    fn rules_never_move_the_text_beside_them_off_the_tiles() {
        let lines: Vec<String> = [
            // A file with line numbers.
            "\x1b[38;5;238m  12   │\x1b[39m \x1b[38;5;141mlet\x1b[39m value = \x1b[38;5;81mcompute\x1b[39m(\x1b[38;5;186m\"項目 3\"\x1b[39m, \x1b[38;5;215m42\x1b[39m);",
            // Panes side by side.
            "\x1b[32mfn\x1b[39m main() { \x1b[33mrun\x1b[39m(); }  \x1b[90m│\x1b[39m \x1b[36muse\x1b[39m std::io;  \x1b[35m日本語\x1b[39m",
            // A tree.
            "│   ├── src/日本語のファイル.rs",
            "│   └── tests/長い名前のファイル.rs",
            // Tables and frames.
            "┏━━━━━━━━━━┳━━━━━━━━━━━━┓ ╔═══════╦═══════╗",
            "┃ 名前     ┃ Value      ┃ ║ 項目  ║ two   ║",
            "┡━━━━━━━━━━╇━━━━━━━━━━━━┩ ╟───────╫───────╢",
            "│ \x1b[1mbold\x1b[22m     │ 0001 完了  │ ╚═══════╩═══════╝",
            "╭──────────────────────────────╮",
            "│ > 端末の描画を速くして │ ok  │",
            "╰──────────────────────────────╯",
            "\x1b[2m╭─ log ─────────╮\x1b[22;7m╭─ 反転 ─╮\x1b[27;44m╭─ bg ─╮",
            "\x1b[1;4;33m│ underlined │ 下線 ├──┤ text ╰───╯",
        ]
        .map(String::from)
        .to_vec();
        let blank = |line: &String| {
            line.chars()
                .map(|ch| match ch {
                    '\u{2500}'..='\u{257f}' => ' ',
                    ch => ch,
                })
                .collect::<String>()
        };
        let plain: Vec<String> = lines.iter().map(blank).collect();
        for history in [false, true] {
            let mut screens = [&plain, &lines].map(|lines| {
                let mut a = app();
                a.resize(960, 400);
                feed(&mut a, lines);
                a
            });
            let rows = screens[0].tab().term.rows();
            if history {
                for a in &mut screens {
                    a.tab_mut().term.feed(&b"\r\n".repeat(2 * rows));
                    a.scroll(false, 1000);
                    assert_eq!(a.tab().history.rows.len(), rows);
                }
            }
            let mut resources = [(); 2].map(|_| RenderResources::default());
            for dpi in SCALES {
                // Rows that hold nothing but blanks without the rules.
                let rules = lines
                    .iter()
                    .zip(&plain)
                    .filter(|(_, p)| p.trim().is_empty());
                let [text, both] = std::array::from_fn(|i| {
                    let label = format!("history {history}, rules {}", i == 1);
                    compare(&screens[i], dpi, 0..rows, &mut resources[i], &label)
                });
                assert_eq!(both, text + rules.count(), "history {history}, scale {dpi}");
            }
        }
    }

    #[test]
    fn a_selected_command_is_drawn_from_tiles_on_its_own_background() {
        let mut a = app();
        a.resize(960, 440);
        let base = a.colors().base;
        let rgb = format!("2;{};{};{}", base >> 16, base >> 8 & 255, base & 255);
        assert_ne!(base, a.colors().block);
        let lines = [
            "\x1b[32m000123\x1b[0m 行目 \x1b[36mmodule\x1b[0m を処理しました 残り \x1b[35m42\x1b[0m 件".into(),
            "\x1b[44m背景の色\x1b[41m と文字\x1b[0m default \x1b[42;30m ok ".into(),
            "\x1b[7m反転した文字 reversed\x1b[27m \x1b[2m薄い文字 dim\x1b[22m \x1b[8mhidden".into(),
            // The color of the terminal itself is not painted over the row.
            format!("\x1b[48;{rgb}m端末の背景と同じ色\x1b[0m \x1b[38;{rgb};7m反転しても同じ色"),
            "\x1b[4m下線 underline\x1b[58;5;1m 赤い下線\x1b[0m \x1b[1;34m太字 bold".into(),
            "ファイルか\u{3099}き\u{3099}く\u{3099} ハ\u{309a}フ\u{309a}ヘ\u{309a} の一覧".into(),
            "├── 罫線 ──┤ │ \x1b[33m┃ ═══ ╬ ┄┄┄\x1b[0m ╭──────╮ 終わり".into(),
            "\x1b[32m▀▄█░▒▓\x1b[34;43m▌▐▖▟\x1b[0m ⣿⣷⠁ 進み具合 \x1b[2m░░░░".into(),
            "├────────┤ ▀▄█▀▄█ ⣿⣷⣶ ╭──────╮".into(),
            "\x1b[41m行の終わりまで\x1b[K".into(),
            "plain text of a build log without any color 0123456789".into(),
        ];
        let rows = a.tab().term.rows();
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        for line in lines.iter().cycle().take(rows - 2) {
            a.tab_mut().term.feed(line.as_bytes());
            a.tab_mut().term.feed(b"\x1b[0m\r\n");
        }
        let command = a.tab().term.commands()[0].prompt;
        for history in [0, rows / 2] {
            if history > 0 {
                a.tab_mut().term.feed(&b"\r\n".repeat(history));
                a.scroll(false, history as i32);
                assert_eq!(a.tab().history.rows.len(), history);
            }
            let mut resources = RenderResources::default();
            for dpi in SCALES {
                let mut drawn = [0; 3];
                for (i, selected) in [None, Some(command), None].into_iter().enumerate() {
                    a.tab_mut().selected = selected;
                    let label = format!("history {history}, selected {}", selected.is_some());
                    drawn[i] = compare(&a, dpi, 0..rows, &mut resources, &label);
                    // The second paint finds every tile.
                    let count = resources.cells.tiles.len();
                    let again = compare(&a, dpi, 0..rows, &mut resources, &label);
                    assert_eq!(
                        (again, resources.cells.tiles.len()),
                        (drawn[i], count),
                        "{label}"
                    );
                }
                assert_eq!(drawn, [drawn[0]; 3], "history {history}, scale {dpi}");
                assert!(drawn[0] > 0);
            }
        }
    }

    #[test]
    fn a_selected_command_and_the_rows_beside_it_keep_their_tiles_together() {
        let mut a = app();
        a.sidebar = false;
        let (w, h) = a
            .grid_window_size(120, 40, (0, 0), (i32::MAX, i32::MAX))
            .unwrap();
        a.resize(w, h);
        // The same output twice, with about as many kinds of cells as a full screen of prose.
        let kana: Vec<char> = ('\u{ff71}'..='\u{ff9d}').collect();
        for command in ["one", "two"] {
            let prompt = format!("\x1b]133;A\x07\x1b]133;B\x07{command}\x1b]133;C\x07\r");
            a.tab_mut().term.feed(prompt.as_bytes());
            for i in 0..20 * 120 {
                let (color, ch) = (16 + i / 45 % 14, kana[i % 45]);
                let end = if i % 120 == 119 && (command, i) != ("two", 2399) {
                    "\r\n"
                } else {
                    ""
                };
                let cell = format!("\x1b[38;5;{color}m{ch}{end}");
                a.tab_mut().term.feed(cell.as_bytes());
            }
            a.tab_mut().term.feed(b"\x1b[0m\x1b]133;D;0\x07");
        }
        a.tab_mut().selected = Some(a.tab().term.commands()[0].prompt);
        let rows = a.tab().term.rows();
        assert_eq!(rows, 40);
        for dpi in [1., 2.] {
            let mut resources = RenderResources::default();
            let mut paint = || {
                render(&a, dpi, 0..rows, &mut resources, true);
                let cells = &resources.cells;
                let rejected = cells.tiles.iter().any(|tile| tile.pixels.is_empty());
                (cells.hits, cells.tiles.len(), rejected)
            };
            let (first, count, rejected) = paint();
            // With this font, a letter leaves its cell. No row can use the tiles.
            if rejected {
                continue;
            }
            assert_eq!(count, 2 * 14 * kana.len(), "scale {dpi}");
            // Every later paint finds all the tiles of both backgrounds.
            for n in 1..3 {
                let expected = (first + n * rows * 120, count, false);
                assert_eq!(paint(), expected, "scale {dpi}, paint {n}");
            }
        }
    }

    #[test]
    fn tiles_are_tried_after_a_long_ascii_prefix_but_not_for_plain_rows() {
        let prefix = "-rw-r--r--  1 sample staff   156 Dec 25 11:50 ";
        assert!(prefix.len() > 32);
        let tails = [
            "報告書の一覧.txt",
            "\x1b[31mred\x1b[32mgreen\x1b[33myellow\x1b[34mblue\x1b[35mpink",
            "├── │ ───",
            "\x1b[44m \x1b[K",
            "한국어 ｶﾀｶﾅ",
        ];
        let mut a = app();
        a.resize(960, 400);
        for (case, tail) in tails.into_iter().enumerate() {
            // The same cells after a colored letter already used the tiles.
            feed(
                &mut a,
                &[
                    format!("\x1b[36m-\x1b[0m{}{tail}", &prefix[1..]),
                    format!("{prefix}{tail}"),
                    prefix.repeat(2),
                ],
            );
            assert!(
                needed(&a, Some(0..1)) && needed(&a, Some(1..2)),
                "case {case}"
            );
            assert!(!needed(&a, Some(2..3)), "case {case}");
            let mut resources = RenderResources::default();
            for dpi in SCALES {
                let [colored, ascii, plain] =
                    [0, 1, 2].map(|row| compare(&a, dpi, row..row + 1, &mut resources, tail));
                assert_eq!((ascii, plain), (colored, 0), "case {case}, scale {dpi}");
            }
        }
    }

    #[test]
    fn rows_that_end_before_a_wide_character_stay_on_the_tiles() {
        let lines = ["31", "44", "4;7;32"]
            .map(|sgr| format!("\x1b[{sgr}m{}", "端末の描画を速くする".repeat(4)));
        // In an odd number of columns, the last cell of a full row is left blank.
        let drawn = [60, 61].map(|cols| {
            let mut a = app();
            a.sidebar = false;
            let (w, h) = a
                .grid_window_size(cols, 6, (0, 0), (i32::MAX, i32::MAX))
                .unwrap();
            a.resize(w, h);
            feed(&mut a, &lines);
            let last = a.display_row(0).0[cols as usize - 1];
            assert_eq!(last.kind() == WidthKind::WrapPad, cols == 61);
            let mut resources = RenderResources::default();
            SCALES.map(|dpi| compare(&a, dpi, 0..6, &mut resources, "wrapped"))
        });
        assert_eq!(drawn[0], drawn[1]);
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
            assert!(!resources.cells.tiles.is_empty());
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
            assert!(resources.cells.tiles.is_empty());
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
                let count = resources.cells.tiles.len();
                let rejected = |tile: &Tile| tile.pixels.is_empty();
                if !resources.cells.tiles.iter().any(rejected) {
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
        assert_eq!(resources.cells.tiles.len(), 0);
        assert!(resources.cells.skip > 0);
        // Letters that do come back are collected again a few screens later.
        a.tab_mut().term.feed(b"\x1b[0m\x1b[2J\x1b[H");
        a.tab_mut().term.feed(page(&|_| String::new()).as_bytes());
        for _ in 0..=SKIPPED_ROWS / 40 {
            let cached = render(&a, 1., 0..40, &mut resources, true);
            assert!(cached == render(&a, 1., 0..40, &mut RenderResources::default(), false));
        }
        assert_eq!((resources.cells.tiles.len(), resources.cells.skip), (45, 0));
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
            row: 0,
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
        s.dib.as_mut().unwrap().pixels().unwrap().fill(0);
        // A synthetic tile makes both paths independent of installed fonts.
        assert!(s.cells.reserve(1, key.bytes(), 0));
        let tile = s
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
        s.cells.tiles[tile].pixels = Box::default();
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
        assert!(resources.cells.index.is_empty() && resources.cells.tiles.is_empty());
        assert!(resources.cells.reserve(1, 512, 128));
        repaint::Repaint::default().release(null_mut(), &mut resources);
        assert!(resources.cells.index.is_empty() && resources.cells.tiles.is_empty());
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
    fn full_ascii_log_reuses_tiles_but_scrolling_uses_runs_even_with_a_dib() {
        let mut a = app();
        crate::app::tests::grid(&mut a, 120, 40);
        let tx = crate::app::tests::connect_output(a.tab_mut());
        let line = "abcd".repeat(24);
        feed(&mut a, &vec![line.clone(); 40]);
        let mut screen = repaint::Buffer::new(null_mut(), a.width, a.height).unwrap();
        let mut repaint = repaint::Repaint::default();
        let mut resources = RenderResources::default();
        assert_eq!(repaint.draw_update(screen.dc, &mut a, &mut resources), None);
        let cache = &mut resources.cells;
        assert_eq!(cache.tiles.len(), 4);
        if cache.tiles.iter().all(|tile| !tile.pixels.is_empty()) {
            assert_eq!(cache.rows, 40);
            assert_eq!(cache.hits, 39 * line.len());
        }
        cache.rows = 0;
        for n in [1, 5, 19] {
            let text = format!("\r\n{line}").repeat(n);
            tx.send(crate::shell::Output::from_bytes(text.as_bytes()))
                .unwrap();
            assert!(a.handle_wake());
            assert!(
                repaint
                    .draw_update(screen.dc, &mut a, &mut resources)
                    .is_some()
            );
            assert_eq!(resources.cells.rows, 0);
        }
        // Simulate a glyph that left its cell even on systems whose font fits.
        // A rejected plan must leave the entire row to GDI.
        let before = screen.dib.pixels().unwrap().to_vec();
        resources.cells.tiles[0].pixels = Box::default();
        repaint = repaint::Repaint::default();
        assert_eq!(repaint.draw_update(screen.dc, &mut a, &mut resources), None);
        assert_eq!(resources.cells.rows, 0);
        let after = screen.dib.pixels().unwrap();
        assert!(
            before
                .iter()
                .zip(after)
                .all(|(p, q)| (p ^ *q) & 0xffffff == 0)
        );
        repaint.release(null_mut(), &mut resources);
        assert!(resources.cells.tiles.is_empty() && resources.cells.scratch.is_none());
    }

    #[test]
    fn only_large_repetitive_ascii_repaints_need_a_dib() {
        let mut a = app();
        crate::app::tests::grid(&mut a, 120, 40);
        let line = "abcd".repeat(24);
        for lines in [
            vec![line.clone(); 4],
            vec!["x".repeat(30); 40],
            vec![('!'..='~').collect(); 40],
            vec![" ".repeat(96); 40],
        ] {
            feed(&mut a, &lines);
            assert!(!needed(&a, None));
        }
        feed(&mut a, &vec![line; 40]);
        assert!(needed(&a, None));
        assert!(!needed(&a, Some(0..40)));
    }

    #[test]
    fn ascii_and_short_echoes_keep_the_device_bitmap() {
        let mut a = app();
        a.resize(880, 400);
        a.tab_mut().term.feed(b"ordinary terminal output\r\n$ x");
        assert!(!needed(&a, Some(0..2)));
        a.tab_mut().term.feed("\r\n한국어 한국어 한국어".as_bytes());
        assert!(!needed(&a, Some(0..2)));
        assert!(needed(&a, Some(2..3)));
        assert!(needed(&a, Some(0..3)));
        a.tab_mut().term.feed(b"\r\n\x1b[44m0123456789abcdef");
        assert!(needed(&a, Some(3..4)));
    }

    #[test]
    fn glyphs_share_one_small_bitmap_until_idle() {
        let mut a = app();
        a.sidebar = false;
        a.font.terminal_size = 24;
        a.resize(960, 300);
        // Each row brings its own letters.
        let lines = [
            "あいうえおかきく",
            "けこさしすせそた",
            "ちつてとなにぬね",
            "のはひふへほまみ",
        ]
        .map(|text| format!("\x1b[31m{text}"));
        feed(&mut a, &lines);
        let mut resources = RenderResources::default();
        for dpi in [1., 1.25, 2., 3.] {
            let mut used = Vec::new();
            for row in 0..lines.len() {
                let count = resources.cells.tiles.len();
                render(&a, dpi, row..row + 1, &mut resources, true);
                assert!(
                    row == 0 || resources.cells.tiles.len() > count,
                    "scale {dpi}"
                );
                let scratch = resources.cells.scratch.as_ref().unwrap();
                let bytes = scratch.dib.width * scratch.dib.height * 4;
                assert!(bytes as usize <= SCRATCH_BYTES, "scale {dpi}");
                // The fonts can be deleted while this bitmap stays.
                // SAFETY: the bitmap owns its DC, and GDI owns the stock font.
                let fonts = unsafe {
                    (
                        GetCurrentObject(scratch.dc, OBJ_FONT as u32),
                        GetStockObject(SYSTEM_FONT),
                    )
                };
                assert_eq!(fonts.0, fonts.1, "scale {dpi}");
                used.push(scratch.dc);
            }
            assert!(used.iter().all(|dc| *dc == used[0]), "scale {dpi}");
        }
        repaint::Repaint::default().release(null_mut(), &mut resources);
        assert!(resources.cells.scratch.is_none());
    }

    #[test]
    fn cache_budget_includes_the_index_and_idle_drops_both() {
        let mut cache = CellCache::default();
        assert!(cache.reserve(1, 256, 128));
        assert!(!cache.index.is_empty());
        assert!(!cache.reserve(1, MAX_BYTES - 1, 0));
        assert!(cache.index.is_empty());
        assert!(cache.reserve(1, 1024, 128));
        let key = Key {
            ch: '水',
            width: 16,
            height: 16,
            wide: true,
            ..Default::default()
        };
        let tile = cache
            .insert(key, vec![0u32; 256].into_boxed_slice())
            .unwrap();
        assert_eq!(cache.bytes, 1024);
        assert_eq!(cache.lookup(key), Some(tile));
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
        assert!(cache.index.is_empty() && cache.tiles.is_empty());
        assert_eq!(cache.bytes, 0);
    }
}
