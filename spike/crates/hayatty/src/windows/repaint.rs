//! Track changes since the last completed paint. The bitmap is scratch space,
//! never a copy of the window that needs to survive an idle period.
use super::*;
use std::ops::Range;

pub(super) const RELEASE: usize = SYNC_TIMER + 2;

struct Band {
    rows: Range<usize>,
    headers: Range<usize>,
    rect: RECT,
}

// Physical row IDs are a permutation, so the surviving part of a single
// scroll has exactly one source. A second, incompatible move falls back.
struct Slide {
    area: Range<usize>,
    target: Range<usize>,
    shift: isize,
}

impl Slide {
    fn find(previous: &[u16], app: &App, dpi: f32) -> Option<Self> {
        let term = &app.tab().term;
        let rows = term.rows();
        if rows != previous.len() || matches!(app.hover, Target::More(_)) {
            return None;
        }
        let changed = |&r: &usize| term.row_id(r) != previous[r];
        let start = (0..rows).find(changed)?;
        let end = (start..rows).rfind(changed)? + 1;
        let area = start..end;
        let source = area.clone().find(|&r| previous[r] == term.row_id(start))?;
        let up = source - start;
        let down = area.len() - up;
        let (target, shift) = if up <= down {
            (start..end - up, -(up as isize))
        } else {
            (start + down..end, down as isize)
        };
        // A fractional translation can change glyph origins even if the
        // outer rectangle happens to round to the right height.
        if (shift as f32 * app.font.line_height() as f32 * dpi).fract() != 0.
            || (app.tab().shows_command_guides() && (shift > 0 || start != 0 || end != rows))
            || !target.clone().all(|r| {
                r.checked_add_signed(-shift)
                    .is_some_and(|src| previous[src] == term.row_id(r))
            })
        {
            return None;
        }
        Some(Self {
            area,
            target,
            shift,
        })
    }

    fn pixels(&self, app: &App, dpi: f32) -> i32 {
        (self.shift as f32 * app.font.line_height() as f32 * dpi).round() as i32
    }

    fn move_window(&self, hwnd: HWND, app: &App, dpi: f32) -> bool {
        let rect = Band::new(app, dpi, self.area.clone()).rect;
        // Windows invalidates exposed pixels, including any portion whose
        // source was obscured. Never read the window DC as a backing store.
        unsafe {
            GetUpdateRect(hwnd, null_mut(), 0) == 0
                && ScrollWindowEx(
                    hwnd,
                    0,
                    self.pixels(app, dpi),
                    &rect,
                    &rect,
                    null_mut(),
                    null_mut(),
                    SW_INVALIDATE,
                ) != 0
        }
    }
}

fn runs(
    rows: Range<usize>,
    mut includes: impl FnMut(usize) -> bool,
    mut visit: impl FnMut(Range<usize>),
) {
    let mut start = None;
    let end = rows.end;
    for row in rows {
        if includes(row) {
            start.get_or_insert(row);
        } else if let Some(first) = start.take() {
            visit(first..row);
        }
    }
    if let Some(first) = start {
        visit(first..end);
    }
}

// 絵文字の位置は DPI の倍率を掛ける前の行の上端で記録する。
fn logical_rows(app: &App, rows: &Range<usize>) -> Range<i32> {
    let top = |row: usize| TOP + row as i32 * app.font.line_height();
    top(rows.start)..top(rows.end)
}

impl Band {
    fn new(app: &App, dpi: f32, rows: Range<usize>) -> Self {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let y = logical_rows(app, &rows);
        let rect = RECT {
            left: px(app.left()),
            top: px(y.start),
            right: px(app.width),
            bottom: px(y.end),
        };
        Self {
            rows,
            headers: 0..0,
            rect,
        }
    }

    fn headers(app: &App, dpi: f32, headers: Range<usize>) -> Self {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let rect = RECT {
            left: px(app.header_x(headers.start)),
            top: px(BAR),
            right: px(app.header_x(headers.end)),
            bottom: px(BAR + 41),
        };
        Self {
            rows: 0..0,
            headers,
            rect,
        }
    }

    // Check the holes between strips too. The bounding rectangle alone
    // cannot distinguish an exposed area from a combined row/header paint.
    fn covers(&self, dst: HDC, r: RECT, app: &App, dpi: f32) -> bool {
        let mut left = r.left;
        let mut top = self.rect.top;
        let mut bottom = self.rect.top;
        let gap = |left, top, right, bottom| {
            left < right
                && top < bottom
                && unsafe {
                    RectVisible(
                        dst,
                        &RECT {
                            left,
                            top,
                            right,
                            bottom,
                        },
                    ) != 0
                }
        };
        for slots in app.headers.ranges() {
            let h = Self::headers(app, dpi, slots).rect;
            if gap(left, h.top, h.left, h.bottom) {
                return false;
            }
            top = h.top;
            bottom = h.bottom;
            left = h.right;
        }
        r.left >= self.rect.left
            && r.top >= top
            && r.right <= self.rect.right
            && r.bottom <= self.rect.bottom
            && !gap(left, top, r.right, bottom)
            && !gap(r.left, bottom, r.right, self.rect.top)
    }
}

// Retain only the previous frame's two endpoints. A wide cell straddling
// the left edge belongs to a rectangle but not to a linear selection.
#[derive(Clone, Copy)]
struct Highlight {
    start: (usize, usize),
    end: (usize, usize),
    rectangle: bool,
}

impl Highlight {
    fn new(app: &App) -> Option<Self> {
        let (start, end) = app.range()?;
        Some(Self {
            start,
            end,
            rectangle: app.rectangle_columns().is_some(),
        })
    }

    fn columns(selection: Option<Self>, row: usize) -> Option<(usize, usize, bool)> {
        let Self {
            start,
            end,
            rectangle,
        } = selection?;
        if row < start.0 || row > end.0 {
            return None;
        }
        let left = if rectangle || row == start.0 {
            start.1
        } else {
            0
        };
        let right = if rectangle || row == end.0 {
            end.1
        } else {
            usize::MAX
        };
        (left < right).then_some((left, right, rectangle))
    }
}

#[derive(Default)]
pub(super) struct Repaint {
    damage: OutputDamage,
    highlight: Option<Highlight>,
    previous: Vec<u16>,
    pending: Option<Band>,
    buffer: Option<Buffer>,
}

impl Repaint {
    fn band(&self, app: &App, dpi: f32) -> Option<Band> {
        let rows = self.damage.rows(app, dpi)?;
        // A drag can change either end before WM_PAINT. The update region
        // below keeps the disjoint rows even if a second move reverses it.
        let rows = if self.highlight.is_some() || app.selection.is_some() {
            0..app.tab().term.rows()
        } else {
            rows
        };
        Some(Band::new(app, dpi, rows))
    }

    fn changes(
        &self,
        app: &App,
        dpi: f32,
        band: &Band,
        emoji: Option<&mut EmojiRenderer>,
        apply: impl FnOnce(&Slide) -> bool,
        mut visit: impl FnMut(Range<usize>),
    ) -> Option<Slide> {
        let term = &app.tab().term;
        let mut old_cursor = self.damage.cursor;
        if self.highlight.is_some() || app.selection.is_some() {
            if self.damage.scroll != Some(term.scroll_generation()) || app.holding_frame() {
                visit(band.rows.clone());
                return None;
            }
            let current = Highlight::new(app);
            let history = app.tab().history.rows.len();
            let moved = history == 0 && self.damage.cursor_moved(app);
            runs(
                band.rows.clone(),
                |row| {
                    Highlight::columns(self.highlight, row) != Highlight::columns(current, row)
                        || (moved && (row == old_cursor || row == term.cursor().0))
                        || (row >= history && term.row_meta(row - history).is_dirty())
                },
                &mut visit,
            );
            return None;
        }
        let slide = if self.damage.scroll != Some(term.scroll_generation()) || app.holding_frame() {
            let Some(slide) = (self.damage.scroll.is_some() && !app.holding_frame())
                .then(|| Slide::find(&self.previous, app, dpi))
                .flatten()
                .filter(apply)
            else {
                visit(band.rows.clone());
                return None;
            };
            // 転送が成功してから、空いた行を描き直す前に移す。
            if let Some(emoji) = emoji {
                emoji.scroll_rows(
                    logical_rows(app, &slide.area),
                    slide.shift as i32 * app.font.line_height(),
                );
            }
            if slide.area.contains(&old_cursor) {
                old_cursor = old_cursor.saturating_add_signed(slide.shift);
            }
            Some(slide)
        } else {
            None
        };
        let highlight = slide
            .as_ref()
            .and_then(|_| app.hovered_link())
            .map(|link| link.start.0..=link.end.0);
        runs(
            band.rows.clone(),
            |r| {
                r == old_cursor
                    || r == term.cursor().0
                    || term.row_meta(r).is_dirty()
                    || slide.as_ref().is_some_and(|s| {
                        // First command dots depend on the preceding row. The rows
                        // vacated by the move must be painted even if no text arrived.
                        r == s.target.start
                            || r == s.area.end
                            || (s.area.contains(&r) && !s.target.contains(&r))
                            // The pointer stays put when identical links scroll past it.
                            // Redraw the hovered row and erase the moved underline.
                            || highlight.as_ref().is_some_and(|rows| {
                                rows.contains(&r)
                                    || (s.target.contains(&r)
                                        && r.checked_add_signed(-s.shift)
                                            .is_some_and(|src| rows.contains(&src)))
                            })
                    })
            },
            &mut visit,
        );
        slide
    }

    pub(super) fn invalidate(
        &mut self,
        hwnd: HWND,
        app: &App,
        emoji: Option<&mut EmojiRenderer>,
    ) -> bool {
        let dpi = scale(hwnd);
        let Some(band) = self.band(app, dpi) else {
            self.pending = None;
            return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
        };
        let mut ok = true;
        let mut changed = false;
        self.changes(
            app,
            dpi,
            &band,
            emoji,
            |s| self.pending.is_none() && s.move_window(hwnd, app, dpi),
            |rows| {
                changed = true;
                let rect = Band::new(app, dpi, rows).rect;
                // SAFETY: Windows copies the rectangle into its update region.
                ok &= unsafe { InvalidateRect(hwnd, &rect, 0) != 0 };
            },
        );
        for slots in app.headers.ranges() {
            changed = true;
            let rect = Band::headers(app, dpi, slots).rect;
            ok &= unsafe { InvalidateRect(hwnd, &rect, 0) != 0 };
        }
        if !ok {
            self.pending = None;
            return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
        }
        if changed {
            self.pending = Some(band);
        }
        changed
    }

    fn presented(&mut self, app: &mut App, dpi: f32) {
        let term = &app.tab().term;
        self.previous.clear();
        self.previous
            .extend((0..term.rows()).map(|r| term.row_id(r)));
        self.highlight = Highlight::new(app);
        self.damage.presented(app, dpi);
    }

    fn copy(
        &mut self,
        dst: HDC,
        resources: &mut RenderResources,
        app: &App,
        dpi: f32,
        rect: RECT,
        band: Option<&Band>,
    ) {
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if self
            .buffer
            .as_ref()
            .is_none_or(|b| b.width < w || b.height < h || b.height > 4 * h)
        {
            self.buffer = Buffer::new(dst, w, h);
        }
        if let Some(buffer) = &self.buffer {
            draw(buffer.dc, resources, app, dpi, band);
            // SAFETY: the source bitmap covers the entire strip.
            if unsafe { BitBlt(dst, rect.left, rect.top, w, h, buffer.dc, 0, 0, SRCCOPY) } != 0 {
                return;
            }
        }
        draw(dst, resources, app, dpi, None);
    }

    pub(super) fn release(&mut self, hwnd: HWND, resources: &mut RenderResources) {
        resources.marks = Vec::new();
        if let Some(emoji) = &mut resources.emoji {
            emoji.release_images();
        }
        unsafe { KillTimer(hwnd, RELEASE) };
        self.buffer = None;
    }

    pub(super) fn paint(&mut self, hwnd: HWND, app: &mut App, resources: &mut RenderResources) {
        let dpi = scale(hwnd);
        // SAFETY: BeginPaint clips the destination to the actual invalid region.
        // A larger update (e.g. an input event before WM_PAINT) wins over the band.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dst = BeginPaint(hwnd, &mut ps);
            let r = ps.rcPaint;
            let pending = self.pending.take();
            if !dst.is_null() && r.right > r.left && r.bottom > r.top {
                if let Some(band) = pending.filter(|b| b.covers(dst, r, app, dpi)) {
                    for slots in app.headers.ranges() {
                        let strip = Band::headers(app, dpi, slots);
                        self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
                    }
                    // Include any extra invalidation inside the bounds (e.g.
                    // an uncovered part of a scroll), preserving gaps between rows.
                    runs(
                        band.rows,
                        |row| {
                            let strip = Band::new(app, dpi, row..row + 1);
                            RectVisible(dst, &strip.rect) != 0
                        },
                        |rows| {
                            let strip = Band::new(app, dpi, rows);
                            self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
                        },
                    );
                } else {
                    let mut rect = RECT::default();
                    GetClientRect(hwnd, &mut rect);
                    self.copy(dst, resources, app, dpi, rect, None);
                }
                if SetTimer(hwnd, RELEASE, 1000, None) == 0 {
                    self.release(hwnd, resources);
                }
                self.presented(app, dpi);
            }
            EndPaint(hwnd, &ps);
        }
    }
}

#[cfg(feature = "measure-ui")]
pub(super) fn draw_full(dc: HDC, resources: &mut RenderResources, app: &App) {
    draw(dc, resources, app, 1., None);
}

fn draw(dc: HDC, resources: &mut RenderResources, app: &App, dpi: f32, band: Option<&Band>) {
    unsafe {
        let saved = SaveDC(dc);
        SetBkMode(dc, TRANSPARENT as i32);
        let updated = band.map(|b| {
            if b.headers.is_empty() {
                logical_rows(app, &b.rows)
            } else {
                BAR..BAR + 41
            }
        });
        let mut canvas = Surface::for_paint(dc, dpi, &app.font, resources, updated);
        if let Some(band) = band
            && !band.headers.is_empty()
        {
            canvas.origin = (band.rect.left, band.rect.top);
            paint::headers(app, &mut canvas, band.headers.clone());
        } else if let Some(band) = band {
            canvas.origin = (band.rect.left, band.rect.top);
            let height = app.font.line_height();
            canvas.rect(
                app.left(),
                TOP + band.rows.start as i32 * height,
                app.width - app.left(),
                band.rows.len() as i32 * height,
                0,
                app.terminal_background(),
            );
            paint::terminal_rows(app, &mut canvas, band.rows.clone());
            #[cfg(feature = "measure-ui")]
            crate::measure::headers::rows_painted(app, &band.rows);
        } else {
            paint::draw(app, &mut canvas);
            #[cfg(feature = "measure-ui")]
            crate::measure::headers::full_paint();
            #[cfg(feature = "measure-ui")]
            crate::measure::drag::full_paint();
        }
        RestoreDC(dc, saved);
    }
}

pub(super) struct Buffer {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Buffer {
    pub(super) fn new(dst: HDC, width: i32, height: i32) -> Option<Self> {
        // SAFETY: select the bitmap only into its own memory DC. On failure,
        // release each object already created before drawing directly.
        unsafe {
            let dc = CreateCompatibleDC(dst);
            if dc.is_null() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(dst, width, height);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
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
                width,
                height,
            })
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{app, connect_output};
    use crate::shell::Output;

    #[test]
    fn scrolling_identical_links_repaints_the_pointer_and_the_moved_highlight() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        let line = b"https://example.com\r\n";
        a.tab_mut().term.feed(&line.repeat(60));
        let x = a.left() + PAD + 1;
        let y = TOP + 4 * a.font.line_height() + 1;
        a.update_hover(Target::Screen, x, y);
        assert_eq!(a.hovered_link().unwrap().start.0, 4);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(line);
        let band = repaint.band(&a, 1.).unwrap();
        let mut rows = Vec::new();
        let slide = repaint.changes(&a, 1., &band, None, |_| true, |r| rows.extend(r));
        assert_eq!(slide.unwrap().shift, -1);
        assert!(rows.contains(&3) && rows.contains(&4));
        assert!(!rows.contains(&2));
    }

    #[test]
    fn repaint_when_source_pixels_are_unavailable_or_the_view_changes() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        a.tab_mut().term.feed(&b"history\r\n".repeat(40));
        a.tab_mut().term.feed("\x1b[8;1H✅\x1b[20;1H".as_bytes());
        let mut resources = RenderResources::default();
        pixels_with(&a, 1., None, &mut resources);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"tail\r\n");
        let band = repaint.band(&a, 1.).unwrap();
        let mut parts = Vec::new();
        let mut attempted = false;
        let slide = repaint.changes(
            &a,
            1.,
            &band,
            resources.emoji.as_deref_mut(),
            |_| {
                attempted = true;
                false
            },
            |r| parts.push(r),
        );
        assert!(attempted && slide.is_none());
        let emoji = resources.emoji.as_mut().unwrap();
        assert!(emoji.visible());
        emoji.begin(Some(logical_rows(&a, &(7..8))));
        assert!(!emoji.visible());
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], 0..a.tab().term.rows());
        for dpi in [1.25, 1.5, 1.75, 2.] {
            assert!(repaint.band(&a, dpi).is_none());
        }
        a.scroll(false, 1);
        assert!(repaint.band(&a, 1.).is_none());
    }

    fn apply_updates(
        a: &App,
        dpi: f32,
        screen: &mut [u32],
        band: &Band,
        slide: Option<Slide>,
        parts: Vec<Range<usize>>,
        resources: &mut RenderResources,
    ) {
        let w = band.rect.right as usize;
        if let Some(s) = slide {
            let r = Band::new(a, dpi, s.target.clone()).rect;
            let old = screen.to_vec();
            for y in r.top..r.bottom {
                let at = y as usize * w;
                let from = (y - s.pixels(a, dpi)) as usize * w;
                screen[at + r.left as usize..at + w]
                    .copy_from_slice(&old[from + r.left as usize..from + w]);
            }
        }
        for rows in parts {
            let strip = Band::new(a, dpi, rows);
            let update = pixels_with(a, dpi, Some(&strip), resources);
            let r = strip.rect;
            for (row, src) in screen
                .chunks_exact_mut(w)
                .skip(r.top as usize)
                .zip(update.chunks_exact((r.right - r.left) as usize))
            {
                row[r.left as usize..].copy_from_slice(src);
            }
        }
    }

    #[test]
    fn word_line_and_cleared_highlights_match_full_paint() {
        for dpi in [1., 1.25, 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut()
                .term
                .feed("hello 日本語\r\nsecond line\r\n".as_bytes());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for clicks in [2, 3, 1] {
                a.click_count(a.left() + PAD + 2, TOP + 2, clicks);
                a.finish_selection();
                assert_eq!(a.selection.is_some(), clicks != 1);
                let band = repaint.band(&a, dpi).unwrap();
                let mut parts = Vec::new();
                let slide = repaint.changes(&a, dpi, &band, None, |_| false, |r| parts.push(r));
                assert!(!parts.is_empty());
                apply_updates(
                    &a,
                    dpi,
                    &mut screen,
                    &band,
                    slide,
                    parts,
                    &mut RenderResources::default(),
                );
                assert!(screen == pixels(&a, dpi, None), "{dpi}, {clicks} clicks");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn selection_damage_matches_full_repaint() {
        for dpi in [1., 1.25, 1.5] {
            for (history, alt) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut a = app();
                let tx = connect_output(a.tab_mut());
                tx.send(Output::from_bytes(
                    b"\x1b]133;A\x07$ test\x1b]133;C\x07\r\n",
                ))
                .unwrap();
                tx.send(Output::from_bytes(
                    &"0123456789 日本 ✅ https://example.com\r\n"
                        .repeat(if history { 50 } else { 17 })
                        .into_bytes(),
                ))
                .unwrap();
                a.handle_wake();
                if history {
                    a.scroll(false, 24);
                }
                let x = a.left() + PAD;
                let y = TOP + a.font.line_height() / 2;
                let cw = a.font.cell_width();
                let lh = a.font.line_height();
                a.update_hover(Target::Screen, x + 20 * cw, y + 7 * lh);
                a.local_click(
                    x + 6 * cw,
                    y + 5 * lh,
                    1,
                    MouseModifiers {
                        alt,
                        ..Default::default()
                    },
                );
                let mut repaint = Repaint::default();
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for (step, (row, col)) in [(5, 9), (8, 9), (9, 9), (9, 24), (2, 4), (4, 8), (5, 6)]
                    .into_iter()
                    .enumerate()
                {
                    assert!(a.drag(x + col * cw, y + row * lh));
                    if step == 3 && !history {
                        tx.send(Output::from_bytes(b"\x1b[16;1Hchanged")).unwrap();
                        assert!(a.handle_wake());
                    }
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let slide =
                        repaint.changes(&a, dpi, &band, None, |_| false, |rows| parts.push(rows));
                    if step == 0 {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0], 5..6);
                    }
                    if step == 2 {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0], if alt { 9..10 } else { 8..10 });
                    }
                    if step == 3 && !history {
                        assert!(parts.iter().any(|r| r.contains(&15)));
                    }
                    apply_updates(
                        &a,
                        dpi,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let expected = pixels(&a, dpi, None);
                    if let Some(i) = screen.iter().zip(expected).position(|(a, b)| *a != b) {
                        let w = band.rect.right as usize;
                        panic!(
                            "{dpi}, step {step}, history {history}, alt {alt}, ({},{})",
                            i % w,
                            i / w
                        );
                    }
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    #[test]
    fn tab_headers_match_full_paint_alone_and_with_input() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let fg = connect_output(a.tab_mut());
            let bg = connect_output(&mut a.spaces[0].tabs[0]);
            a.hover = Target::Close(0);
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (update, input) in [
                ("\x1b]9;4;1;100\x07", ""),
                ("\x1b]9;4;1;5\x07", "\x1b[3;1Hx"),
                ("\x1b]9;4;0\x07", "\x1b]9;4;3\x07"),
                ("\x1b]2;日本語の長い見出し\x07", "\x1b[6;1Hy"),
            ] {
                bg.send(Output::from_bytes(update.as_bytes())).unwrap();
                assert!(a.handle_wake());
                if !input.is_empty() {
                    fg.send(Output::from_bytes(input.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                }
                let band = repaint.band(&a, dpi).unwrap();
                let w = band.rect.right as usize;
                assert_eq!(band.rows.is_empty(), !input.starts_with("\x1b["));
                assert_eq!(a.headers.ranges().next().unwrap().start, 0);
                for slots in a.headers.ranges() {
                    let strip = Band::headers(&a, dpi, slots);
                    let r = strip.rect;
                    let update = pixels(&a, dpi, Some(&strip));
                    for (row, src) in screen
                        .chunks_exact_mut(w)
                        .skip(r.top as usize)
                        .zip(update.chunks_exact((r.right - r.left) as usize))
                    {
                        row[r.left as usize..r.right as usize].copy_from_slice(src);
                    }
                }
                let mut parts = Vec::new();
                let slide =
                    repaint.changes(&a, dpi, &band, None, |_| false, |rows| parts.push(rows));
                apply_updates(
                    &a,
                    dpi,
                    &mut screen,
                    &band,
                    slide,
                    parts,
                    &mut RenderResources::default(),
                );
                let expected = pixels(&a, dpi, None);
                if let Some(i) = screen.iter().zip(expected).position(|(a, b)| *a != b) {
                    panic!("{dpi}, {update:?}, ({},{})", i % w, i / w);
                }
                repaint.presented(&mut a, dpi);
                assert!(a.headers.ranges().next().is_none());
            }
        }
    }

    #[test]
    fn separated_updates_and_scrolling_match_full_paint() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            for i in 0..19 {
                a.tab_mut()
                    .term
                    .feed(format!("{i:02} \x1b[41m日本語\x1b[0m\r\n").as_bytes());
            }
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (step, bytes) in [
                "\x1b[1;1HX\x1b[20;1HY",
                "\r\nnext",
                "\x1b[2S",
                "\x1b[T",
                "\x1b[4;15r\x1b[S",
                "\x1b[2T",
                "\x1b[r\x1b[?1049h",
                "alternate\r\nabc\x1b[20;1H",
                "\r\nmore",
                "\x1b[?1049l",
                "\x1b[1;1H\x1b]133;A\x07prompt\x1b]133;B\x07",
                "\x1b[20;1H\r\noutput",
            ]
            .into_iter()
            .enumerate()
            {
                a.tab_mut().term.feed(bytes.as_bytes());
                let full = pixels(&a, dpi, None);
                if let Some(band) = repaint.band(&a, dpi) {
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, dpi, &band, None, |_| true, |r| parts.push(r));
                    if step == 0 {
                        assert_eq!(parts, [0..1, 19..20]);
                    }
                    if dpi == 1. && (1..=5).contains(&step) {
                        assert!(slide.is_some(), "step {step}");
                        assert!(parts.iter().map(Range::len).sum::<usize>() <= 6);
                    }
                    apply_updates(
                        &a,
                        dpi,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let w = band.rect.right as usize;
                    let mismatch = screen.iter().zip(&full).position(|(a, b)| a != b);
                    assert!(
                        mismatch.is_none(),
                        "dpi {dpi}, step {step}, pixel {:?}",
                        mismatch.map(|i| (i % w, i / w))
                    );
                } else {
                    assert!(matches!(step, 6 | 9 | 10));
                    screen = full;
                }
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn command_marks_only_restrict_scrolling_on_the_primary_screen() {
        for finished in [false, true] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let term = &mut a.tab_mut().term;
            term.feed(&b"history\r\n".repeat(24));
            term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07editor\r\n\x1b]133;C\x07output\r\n");
            if finished {
                term.feed(b"\x1b]133;D;0\x07");
            }
            assert!(term.history().line_count() > 0);
            assert_eq!(term.commands().back().unwrap().end.is_some(), finished);
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, 1.);

            a.tab_mut().term.feed(b"\x1b[?1049h");
            assert!(repaint.band(&a, 1.).is_none());
            for i in 1..=20 {
                a.tab_mut()
                    .term
                    .feed(format!("\x1b[{i};1H{i:02} 日本語").as_bytes());
            }
            a.tab_mut().term.feed(b"\x1b[1;19r");
            let mut screen = pixels(&a, 1., None);
            repaint.presented(&mut a, 1.);
            for alternate in [true, false] {
                if !alternate {
                    a.tab_mut().term.feed(b"\x1b[r\x1b[?1049l\x1b[1;19r");
                    assert!(repaint.band(&a, 1.).is_none());
                    screen = pixels(&a, 1., None);
                    repaint.presented(&mut a, 1.);
                }
                assert_eq!(a.tab().term.alternate_screen(), alternate);
                assert!(!a.tab().term.commands().is_empty());
                for bytes in ["\x1b[S", "\x1b[T", "\x1b[5;1H\x1b[L", "\x1b[M"] {
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let band = repaint.band(&a, 1.).unwrap();
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, 1., &band, None, |_| true, |r| parts.push(r));
                    assert_eq!(slide.is_some(), alternate, "{bytes:?}");
                    let count = parts.iter().map(Range::len).sum::<usize>();
                    if alternate {
                        assert!(count <= 6, "{bytes:?} {parts:?}");
                    } else {
                        assert_eq!(count, a.tab().term.rows());
                    }
                    apply_updates(
                        &a,
                        1.,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let full = pixels(&a, 1., None);
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(
                        mismatch, None,
                        "{bytes:?} alt={alternate} finished={finished}"
                    );
                    repaint.presented(&mut a, 1.);
                }
            }
        }
    }

    #[test]
    fn sidebar_emoji_does_not_change_scroll_damage() {
        let check = |icon: &str| {
            let mut a = app();
            a.spaces[0].emoji = icon.to_owned();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(&b"row\r\n".repeat(24));
            let mut resources = RenderResources::default();
            let mut screen = pixels_with(&a, 1., None, &mut resources);
            assert_eq!(resources.emoji.is_some(), !icon.is_empty());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, 1.);
            a.tab_mut().term.feed(b"next\r\n");
            let band = repaint.band(&a, 1.).unwrap();
            let mut parts = Vec::new();
            let slide = repaint.changes(
                &a,
                1.,
                &band,
                resources.emoji.as_deref_mut(),
                |_| true,
                |r| parts.push(r),
            );
            assert!(slide.is_some());
            let rows = parts.iter().map(Range::len).sum::<usize>();
            apply_updates(&a, 1., &mut screen, &band, slide, parts, &mut resources);
            assert!(screen == pixels(&a, 1., None));
            assert_eq!(resources.emoji.is_some(), !icon.is_empty());
            rows
        };
        let rows = check("");
        assert!(rows <= 4);
        assert_eq!(check("🚀"), rows);
    }

    #[test]
    fn scrolling_emoji_match_full_paint_and_expire_at_fractional_scales() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            // 4 行分ならどの倍率でも整数ピクセル。中間の絵文字は転送だけで移す。
            a.tab_mut()
                .term
                .feed("\x1b[3;18r\x1b[4;1H✅\x1b[12;1H🚀✅\x1b[15;1H👍🏽\x1b[15;1H".as_bytes());
            let mut resources = RenderResources::default();
            let mut screen = pixels_with(&a, dpi, None, &mut resources);
            assert!(resources.emoji.is_some());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            for (bytes, moved, visible) in [
                ("\x1b[4S", true, true),
                ("\x1b[11;1H\x1b[2K", false, true),
                ("\x1b[4T", true, true),
                ("\x1b[12;1H\x1b[2K", false, false),
                ("\x1b[5;1H✅", false, true),
                ("\x1b[4S", true, false),
            ] {
                a.tab_mut().term.feed(bytes.as_bytes());
                let band = repaint.band(&a, dpi).unwrap();
                let mut parts = Vec::new();
                let slide = repaint.changes(
                    &a,
                    dpi,
                    &band,
                    resources.emoji.as_deref_mut(),
                    |_| true,
                    |r| parts.push(r),
                );
                assert_eq!(slide.is_some(), moved, "{dpi} {bytes:?}");
                apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                let full = pixels(&a, dpi, None);
                let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                assert_eq!(mismatch, None, "{dpi} {bytes:?}");
                assert_eq!(resources.emoji.is_some(), visible, "{dpi} {bytes:?}");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn partial_repaints_keep_only_visible_emoji_alive() {
        let mut a = app();
        a.tab_mut().term.feed("✅\r\n".as_bytes());
        let mut resources = RenderResources::default();
        let mut repaint = Repaint::default();
        let buffer = unsafe {
            let screen = GetDC(null_mut());
            let buffer = Buffer::new(screen, a.width, a.height);
            ReleaseDC(null_mut(), screen);
            buffer.unwrap()
        };
        draw(buffer.dc, &mut resources, &a, 1., None);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"x");
        let band = repaint.band(&a, 1.).unwrap();
        assert_eq!(band.rows, 1..2);
        draw(buffer.dc, &mut resources, &a, 1., Some(&band));
        assert!(resources.emoji.is_some());
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"\x1b[1;1H\x1b[2K");
        let band = repaint.band(&a, 1.).unwrap();
        draw(buffer.dc, &mut resources, &a, 1., Some(&band));
        assert!(resources.emoji.is_none());
    }

    #[test]
    fn output_includes_old_cursor_scroll_and_changes_to_the_surrounding_ui() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.0);
        a.tab_mut().term.feed(b"\x1b[4;1H");
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..4);
        repaint.presented(&mut a, 1.0);
        a.tab_mut().term.feed(b"\x1b[2;1HX\x1b[4;1H");
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 1..4);
        a.tab_mut().term.feed(&b"\r\n".repeat(22));
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..20);
        assert!(repaint.band(&a, 1.25).is_none());
        a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 1)));
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..20);
        a.selection = None;
        a.marked = "変換".into();
        assert!(repaint.band(&a, 1.0).is_none());
        a.marked.clear();
        tx.send(Output::from_bytes(b"\x1b[?2026hhidden")).unwrap();
        a.handle_wake();
        assert!(repaint.band(&a, 1.0).is_none());
        repaint.presented(&mut a, 1.0);
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        a.handle_wake();
        assert!(repaint.band(&a, 1.0).is_none());
        repaint.presented(&mut a, 1.0);
        a.resize(1200, 800);
        assert!(repaint.band(&a, 1.0).is_none());
    }

    fn pixels(a: &App, dpi: f32, band: Option<&Band>) -> Vec<u32> {
        pixels_with(a, dpi, band, &mut RenderResources::default())
    }

    // 選択や強調を含めて表示条件を保ったまま、区間ごとに描いた画素と比べる。
    fn sequential_pixels(a: &App, dpi: f32) -> Vec<u32> {
        pixels_with(
            a,
            dpi,
            None,
            &mut RenderResources {
                sequential: true,
                ..Default::default()
            },
        )
    }

    fn pixels_with(
        a: &App,
        dpi: f32,
        band: Option<&Band>,
        resources: &mut RenderResources,
    ) -> Vec<u32> {
        let (w, h) = band.map_or(
            (
                (a.width as f32 * dpi) as i32,
                (a.height as f32 * dpi) as i32,
            ),
            |b| (b.rect.right - b.rect.left, b.rect.bottom - b.rect.top),
        );
        capture(w, h, |dc| draw(dc, resources, a, dpi, band))
    }

    fn capture(w: i32, h: i32, paint: impl FnOnce(HDC)) -> Vec<u32> {
        // SAFETY: GDI の書き込み完了後に試験用の DIB を読み取る。
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bits.is_null());
            let old = SelectObject(dc, bitmap);
            paint(dc);
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), (w * h) as usize).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            pixels
        }
    }

    #[test]
    fn filter_lines_match_individual_clusters() {
        let mut a = app();
        a.resize(486, 152);
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let pixels = |separate| {
                capture(
                    (a.width as f32 * dpi) as i32,
                    (a.height as f32 * dpi) as i32,
                    |dc| {
                        let mut resources = RenderResources::default();
                        // SAFETY: 復元するまで描画に使うフォントを保持する。
                        unsafe {
                            let saved = SaveDC(dc);
                            SetBkMode(dc, TRANSPARENT as i32);
                            let mut canvas = Surface::new(dc, dpi, &a.font, &mut resources);
                            paint::line_fixture(&a, &mut canvas, separate);
                            drop(canvas);
                            RestoreDC(dc, saved);
                        }
                    },
                )
            };
            assert!(pixels(false) == pixels(true), "dpi {dpi}");
        }
    }

    #[test]
    fn horizontal_rules_match_separate_cells_at_fractional_scales() {
        for history in [false, true] {
            let grouped = crate::paint::rule_fixture(false, history);
            let separate = crate::paint::rule_fixture(true, history);
            for scale in [1., 1.25, 1.5, 1.75, 2.] {
                assert!(
                    pixels(&grouped, scale, None) == pixels(&separate, scale, None),
                    "scale {scale}, history {history}"
                );
            }
        }
    }

    #[test]
    fn braille_runs_match_separate_cells_at_fractional_scales() {
        for history in [false, true] {
            let grouped = crate::paint::braille_fixture(false, history);
            let separate = crate::paint::braille_fixture(true, history);
            for scale in [1., 1.25, 1.5, 1.75, 2.] {
                assert!(
                    pixels(&grouped, scale, None) == pixels(&separate, scale, None),
                    "scale {scale}, history {history}"
                );
            }
        }
    }

    #[test]
    fn styled_text_and_fallbacks_match_sequential_paint() {
        for (case, line) in [
            "\x1b[1mabcd\x1b[22mefgh".repeat(10),
            "\x1b[3mIf\x1b[1mfi\x1b[22m日本\x1b[23mXY".repeat(8),
            "\x1b[3mIf\x1b[44;1m時e\u{301}\x1b[0mabc".repeat(8),
            "\x1b[48;5;236;31mabcd\x1b[32mefgh".repeat(10),
            format!("\x1b[48;5;236m{}\x1b[K", "a".repeat(60)),
            "│ item 0001   │ value 0002  ".repeat(3),
            "─".repeat(80),
            "Привет, мир! ".repeat(6),
            "\x1b[41maaaa\x1b[42mbbbb".repeat(10),
            "\x1b[1mBold\x1b[22me\u{301}水Ω✓✅".repeat(5),
            "\x1b[1ma\x1b[4mb\x1b[9mc\x1b[7md\x1b[2me\x1b[0m".repeat(12),
            "─ ─ │ │ Привет! │─".repeat(3),
            "abcd  efgh  ".repeat(7),
            "a".repeat(64) + "\x1b[4;31mtail",
        ]
        .into_iter()
        .enumerate()
        {
            let mut a = app();
            a.resize(1024, 240);
            a.tab_mut().term.feed(line.as_bytes());
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                a.selection = None;
                let grouped = pixels(&a, dpi, None);
                let sequential = sequential_pixels(&a, dpi);
                let diff = grouped
                    .iter()
                    .zip(&sequential)
                    .filter(|(p, q)| p != q)
                    .count();
                assert_eq!(diff, 0, "case {case} dpi {dpi}");
            }
        }
    }

    #[test]
    fn colored_ascii_matches_sequential_paint_at_fractional_scale() {
        let mut a = app();
        a.resize(1600, 480);
        let term = &mut a.tab_mut().term;
        term.feed(&b"\x1b[31mabcd\x1b[32mefgh\x1b[0m".repeat(16));
        term.feed(b"\r\n\x1b[33mINFO    \x1b[34m42  \x1b[33mcomplete  \x1b[34m/opt/test");
        term.feed("\r\n\x1b[31merror \x1b[32m日本語\x1b[31m e\u{301}    \x1b[4mend".as_bytes());
        for dpi in [1., 1.25, 1.5, 2.] {
            a.selection = None;
            let grouped = pixels(&a, dpi, None);
            assert!(grouped == sequential_pixels(&a, dpi), "dpi {dpi}");
        }
    }

    #[test]
    fn mixed_fonts_match_sequential_paint_across_scales_and_styles() {
        let mut a = app();
        a.resize(1600, 480);
        let term = &mut a.tab_mut().term;
        for line in [
            "12:34:56 [情報] id=0042 処理完了 0512 件を記録中",
            "時1分2秒3、完了0件。 123g試験",
            "\x1b[31m12:34:56 \x1b[32m[情報] \x1b[33mid=0042 \x1b[34m処理完了 0512 件を記録中",
            "\x1b[31m12:34:56 \x1b[1;32m[情報] \x1b[0;31mid=0042 \x1b[1;32m処理完了 0512 件を記録中",
            "\x1b[31m日本 ab\x1b[33m文字 cd\x1b[34m英語 ef\x1b[31m末尾。",
            "\x1b[31mabc日\x1b[32mdef本\x1b[33mghi語\x1b[34mjkl字\x1b[35mmno句",
            "\x1b[31mabc日\x1b[32mdef本\x1b[33m半角ｶﾅ",
            "\x1b[31mabc日\x1b[32mdef本\x1b[4m下線",
            "\x1b[31mabc日\x1b[32mdef本\x1b[43m背景",
            "\x1b[31mabc日\x1b[32mdef本\x1b[31mghi字e\u{301}",
            "\x1b[32mabc日123本xyz語   。完了 1 件",
            "\x1b[1mabc日123本xyz語   。完了 1 件",
            "\x1b[44mabc日123本xyz語   。完了 1 件",
            "abc日123本xyz語   。完了 1 件 文字色の変更\x1b[34m末尾",
            "abc日123本xyz語   。完了 1 件 e\u{301}𠮷",
        ] {
            term.feed(line.as_bytes());
            term.feed(b"\x1b[0m\r\n");
        }
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            a.selection = None;
            let grouped = pixels(&a, dpi, None);
            assert!(grouped == sequential_pixels(&a, dpi), "dpi {dpi}");
        }
    }

    #[test]
    fn long_mixed_rows_fall_back_before_drawing_a_prefix() {
        let mut a = app();
        a.resize(3000, 320);
        let term = &mut a.tab_mut().term;
        assert!(term.cols() > 2 * paint::MAX_RUN + 8);
        for suffix in ["日".repeat(paint::MAX_RUN), "a".repeat(2 * paint::MAX_RUN)] {
            term.feed(format!("a日b{suffix}\r\n").as_bytes());
        }
        let actual = pixels(&a, 1., None);
        assert!(actual == sequential_pixels(&a, 1.));
    }

    #[test]
    fn narrow_glyphs_match_individual_cells_across_scales_and_styles() {
        let mut a = app();
        a.resize(1080, 520);
        let samples = [
            "café déjà größer señal",
            "Καλημέρα κόσμε",
            "Привет, мир!",
            "● ✓ → … • ❯",
            "ø ←┌ é\u{301} e\u{301} ⇓ ✓\u{fe0e} ✈\u{fe0f} \u{378}▞⣿",
        ];
        for (case, line) in samples.into_iter().enumerate() {
            let t = &mut a.tab_mut().term;
            t.feed(b"\x1b[H\x1b[2J");
            for sgr in ["0", "1", "3", "1;3", "32;44", "1;34", "4;35"] {
                t.feed(format!("\x1b[{sgr}m{}\x1b[0m\r\n", line.repeat(3)).as_bytes());
            }
            t.feed(format!("\x1b[10;{}HéΩ", t.cols() - 1).as_bytes());
            a.selection = Some(crate::app::Selection::Drag((4, 3), (5, 8)));
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                let grouped = pixels(&a, dpi, None);
                let expected = sequential_pixels(&a, dpi);
                let width = (a.width as f32 * dpi) as usize;
                let diff = grouped
                    .iter()
                    .zip(&expected)
                    .position(|(a, b)| a != b)
                    .map(|i| (i % width, i / width));
                assert_eq!(diff, None, "case={case} dpi={dpi}");
            }
        }
    }

    #[test]
    fn grouped_history_and_unselected_rows_keep_the_same_pixels() {
        use crate::app::{Selection, Target};
        let mut a = app();
        a.resize(1024, 386);
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let rows = t.rows();
        let lines = [
            "\x1b[31mabcd\x1b[32mefgh".repeat(8),
            "ab日本cde語 ".repeat(6),
            "\x1b[1mxxxx\x1b[22myyyy".repeat(8),
            "\x1b[3mIf fj 日本".repeat(5),
            "Привет, мир! ".repeat(5),
            "│ abc │ def │".repeat(5),
            "─".repeat(64),
            "\x1b[44mbackground test ".repeat(4),
            "abc e\u{301} 日本😀".repeat(5),
            "https://example.org/long-link".to_owned(),
        ];
        for line in lines.iter().cycle().take(rows * 3) {
            t.feed(line.as_bytes());
            t.feed(b"\x1b[0m\r\n");
        }
        let command = t.commands()[0].prompt;
        for back in [0, 3, rows - 3] {
            a.scroll(false, back as i32);
            for (case, selection) in [
                None,
                Some(((0, 0), (0, 0))),
                Some(((1, 3), (5, 4))),
                Some(((5, 2), (3, 0))),
            ]
            .into_iter()
            .enumerate()
            {
                a.tab_mut().selected = (case == 2).then_some(command);
                a.selection = selection.map(|(start, end)| Selection::Drag(start, end));
                for r in 0..rows {
                    a.update_hover(
                        Target::Screen,
                        a.left() + PAD + 1,
                        TOP + r as i32 * a.font.line_height() + 1,
                    );
                    if a.hovered_link().is_some() {
                        break;
                    }
                }
                assert!(a.hovered_link().is_some());
                for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                    let grouped = pixels(&a, dpi, None);
                    let expected = sequential_pixels(&a, dpi);
                    assert!(
                        grouped == expected,
                        "history={} case={case} dpi={dpi}",
                        a.tab().history.rows.len()
                    );
                }
            }
        }
    }

    #[test]
    fn cursor_shape_replaces_only_one_row_across_scales() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.focused = true;
            a.resize(640, 280);
            a.tab_mut().term.feed("\x1b[3;1H語e\u{301}\r".as_bytes());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            let mut screen = pixels(&a, dpi, None);
            for seq in ["2 q", "4 q", "6 q", "3G\x1b[2 q", "?25l", "?25h", "0 q"] {
                a.tab_mut().term.feed(format!("\x1b[{seq}").as_bytes());
                let band = repaint.band(&a, dpi).unwrap();
                assert_eq!(band.rows, 2..3);
                let r = band.rect;
                let strip = pixels(&a, dpi, Some(&band));
                for (row, src) in screen
                    .chunks_mut(r.right as usize)
                    .skip(r.top as usize)
                    .zip(strip.chunks_exact((r.right - r.left) as usize))
                {
                    row[r.left as usize..].copy_from_slice(src);
                }
                assert!(screen == pixels(&a, dpi, None), "dpi {dpi} after {seq}");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn synchronized_alternate_frames_match_full_paint_through_release() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            a.tab_mut().term.feed(b"\x1b[?1049h");
            assert!(repaint.band(&a, dpi).is_none());
            repaint.presented(&mut a, dpi);
            let mut screen = pixels(&a, dpi, None);

            // 直前に確定した行と、保留中に書き換えた行を別々にする。
            for (output, held) in [
                ("\x1b[2;1Hfirst\x1b[?2026h\x1b[12;1H\x1b[31m日本語", true),
                ("\x1b[?2026l\x1b[?2026h\x1b[19;1Hlast\x1b[1;1H", true),
                ("\x1b[?2026l", false),
            ] {
                tx.send(Output::from_bytes(output.as_bytes())).unwrap();
                a.handle_wake();
                assert_eq!(a.holding_frame(), held);
                let band = repaint.band(&a, dpi).unwrap();
                assert_eq!(band.rows, 0..a.tab().term.rows());
                let r = band.rect;
                let strip = pixels(&a, dpi, Some(&band));
                let width = (r.right - r.left) as usize;
                for (row, src) in screen
                    .chunks_mut(r.right as usize)
                    .skip(r.top as usize)
                    .zip(strip.chunks_exact(width))
                {
                    row[r.left as usize..].copy_from_slice(src);
                }
                assert!(screen == pixels(&a, dpi, None), "dpi {dpi}, held {held}");
                repaint.presented(&mut a, dpi);
            }
            a.tab_mut().term.feed(b"echo");
            assert_eq!(repaint.band(&a, dpi).unwrap().rows, 0..1);
            a.tab_mut().term.feed(b"\x1b[?1049l");
            assert!(repaint.band(&a, dpi).is_none());
        }
    }

    #[test]
    fn surrounding_changes_still_force_full_paint_during_a_hold() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.);
        tx.send(Output::from_bytes(b"done\x1b[?2026hpartial"))
            .unwrap();
        a.handle_wake();
        assert!(a.holding_frame());
        assert!(repaint.band(&a, 1.).is_some());
        assert!(repaint.band(&a, 1.25).is_none());
        a.chrome_dirty = true;
        assert!(repaint.band(&a, 1.).is_none());
        a.chrome_dirty = false;
        a.tab_mut().term.feed(b"\x1b[?1049l");
        assert!(repaint.band(&a, 1.).is_none());
    }

    #[test]
    fn command_guides_match_full_paint() {
        crate::app::tests::check_command_views(|a| {
            let full = pixels(a, 1., None);
            for row in 0..a.tab().term.rows() {
                let band = Band::new(a, 1., row..row + 1);
                let strip = pixels(a, 1., Some(&band));
                let r = band.rect;
                let width = (r.right - r.left) as usize;
                for (dy, line) in strip.chunks_exact(width).enumerate() {
                    let start = (r.top as usize + dy) * a.width as usize + r.left as usize;
                    for x in [4..10, width - 14..width - 7] {
                        assert_eq!(&line[x.clone()], &full[start + x.start..start + x.end]);
                    }
                }
            }
        });
    }

    #[test]
    fn echo_matches_full_paint_at_fractional_scale() {
        for dpi in [1.0, 1.25, 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            a.tab_mut().term.feed(b"\x1b[5;2H");
            repaint.presented(&mut a, dpi);
            a.tab_mut()
                .term
                .feed("echo\x1b[3mf\x1b[1;4;44m日本語\x1b[0mN".as_bytes());
            let band = repaint.band(&a, dpi).unwrap();
            assert_eq!(band.rows, 4..5);
            let r = band.rect;
            let full = pixels(&a, dpi, None);
            let strip = pixels(&a, dpi, Some(&band));
            let expected = full
                .chunks(r.right as usize)
                .take(r.bottom as usize)
                .skip(r.top as usize)
                .flat_map(|row| &row[r.left as usize..]);
            assert!(expected.eq(&strip), "dpi {dpi}");
        }
    }
}
