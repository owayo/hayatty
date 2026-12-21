//! Track changes since the last completed paint. The bitmap is scratch space,
//! never a copy of the window that needs to survive an idle period.
use super::*;
use hayatty_vt::TextPos;
use std::ops::Range;

pub(super) const RELEASE: usize = SYNC_TIMER + 2;

#[derive(PartialEq)]
struct View {
    tab: (usize, usize),
    size: (i32, i32),
    dpi: f32,
    alternate: bool,
    running: bool,
    mouse: Option<&'static str>,
    command: Option<(TextPos, Option<TextPos>, Option<i32>)>,
    pinned: bool,
}

impl View {
    fn current(app: &App, dpi: f32) -> Option<Self> {
        let tab = app.tab();
        if app.settings
            || app.rename.is_some()
            || app.menu.is_some()
            || app.mcp_panel.is_some()
            || app.grid_picker.is_some()
            || tab.share.is_some()
            || tab.filter.is_some()
            || !tab.history.rows.is_empty()
            || app.selection.is_some()
            || !app.marked.is_empty()
            // 通常画面では保留中のプロンプトがステータスバーの操作にも影響する。
            || (app.holding_frame() && !tab.term.alternate_screen())
        {
            return None;
        }
        Some(Self {
            tab: (app.workspace().id, tab.id),
            size: (app.width, app.height),
            dpi,
            alternate: tab.term.alternate_screen(),
            running: tab.shell.is_some(),
            mouse: app.mouse_status(),
            command: tab
                .term
                .commands()
                .back()
                .map(|b| (b.prompt, b.end, b.status)),
            pinned: app.pinned_name().is_some(),
        })
    }
}

struct Band {
    rows: Range<usize>,
    rect: RECT,
}

#[derive(Default)]
pub(super) struct Repaint {
    view: Option<View>,
    cursor: usize,
    scroll: Option<u64>,
    pending: Option<Band>,
    buffer: Option<Buffer>,
}

impl Repaint {
    fn band(&self, app: &App, dpi: f32) -> Option<Band> {
        if app.chrome_dirty || self.view.as_ref()? != &View::current(app, dpi)? {
            return None;
        }
        let term = &app.tab().term;
        let cursor = term.cursor().0;
        let mut rows = self.cursor.min(cursor)..self.cursor.max(cursor) + 1;
        // 保留中は受信中の端末と表示する画面が異なる。前回か今回が
        // 保留画面なら、変更行とカーソルの位置だけでは更新範囲を絞れない。
        if app.holding_frame() || self.scroll != Some(term.scroll_generation()) {
            rows = 0..term.rows();
        } else {
            for row in 0..term.rows() {
                if term.row_meta(row).is_dirty() {
                    rows.start = rows.start.min(row);
                    rows.end = rows.end.max(row + 1);
                }
            }
        }
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let y = |row: usize| px(TOP + row as i32 * app.font.line_height());
        let rect = RECT {
            left: px(app.left()),
            top: y(rows.start),
            right: px(app.width),
            bottom: y(rows.end),
        };
        Some(Band { rows, rect })
    }

    pub(super) fn invalidate(&mut self, hwnd: HWND, app: &App) -> bool {
        self.pending = self.band(app, scale(hwnd));
        let area = self.pending.as_ref().map_or(null(), |b| &b.rect);
        unsafe { InvalidateRect(hwnd, area, 0) != 0 }
    }

    fn presented(&mut self, app: &mut App, dpi: f32) {
        self.view = View::current(app, dpi);
        self.cursor = app.tab().term.cursor().0;
        self.scroll = (!app.holding_frame()).then(|| app.tab().term.scroll_generation());
        app.chrome_dirty = false;
        app.tab_mut().term.clear_dirty_rows();
    }

    pub(super) fn release(&mut self, hwnd: HWND, resources: &mut RenderResources) {
        resources.marks = Vec::new();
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
            let band = self.pending.take().filter(|b| {
                r.left == b.rect.left
                    && r.top == b.rect.top
                    && r.right == b.rect.right
                    && r.bottom == b.rect.bottom
            });
            let mut rect = r;
            if band.is_none() {
                GetClientRect(hwnd, &mut rect);
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            if !dst.is_null() && w > 0 && h > 0 {
                if self
                    .buffer
                    .as_ref()
                    .is_none_or(|b| b.width < w || b.height < h || b.height > 4 * h)
                {
                    self.buffer = Buffer::new(dst, w, h);
                }
                let mut copied = false;
                if let Some(buffer) = &self.buffer {
                    draw(buffer.dc, resources, app, dpi, band.as_ref());
                    copied = BitBlt(dst, rect.left, rect.top, w, h, buffer.dc, 0, 0, SRCCOPY) != 0;
                    if SetTimer(hwnd, RELEASE, 1000, None) == 0 {
                        self.release(hwnd, resources);
                    }
                }
                if !copied {
                    draw(dst, resources, app, dpi, None);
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
        let mut canvas = Surface::new(dc, dpi, &app.font, resources);
        if let Some(band) = band {
            canvas.origin = (band.rect.left, band.rect.top);
            let height = app.font.line_height();
            canvas.rect(
                app.left(),
                TOP + band.rows.start as i32 * height,
                app.width - app.left(),
                band.rows.len() as i32 * height,
                0,
                app.colors().base,
            );
            paint::terminal_rows(app, &mut canvas, band.rows.clone());
        } else {
            paint::draw(app, &mut canvas);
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
        a.selection = Some(((0, 0), (0, 1)));
        assert!(repaint.band(&a, 1.0).is_none());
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
        let (w, h) = band.map_or(
            (
                (a.width as f32 * dpi) as i32,
                (a.height as f32 * dpi) as i32,
            ),
            |b| (b.rect.right - b.rect.left, b.rect.bottom - b.rect.top),
        );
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
            draw(dc, &mut RenderResources::default(), a, dpi, band);
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), (w * h) as usize).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            pixels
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
            // 長さ 0 の選択で見た目を変えずに、色の出現順で描く経路を通す。
            a.selection = Some(((0, 0), (0, 0)));
            assert!(grouped == pixels(&a, dpi, None), "dpi {dpi}");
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
            // 空の選択で書体ごとの一括描画を無効にする。
            a.selection = Some(((0, 0), (0, 0)));
            assert!(grouped == pixels(&a, dpi, None), "dpi {dpi}");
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
        a.selection = Some(((0, 0), (0, 0)));
        assert!(actual == pixels(&a, 1., None));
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
    fn echo_matches_full_paint_at_fractional_scale() {
        for dpi in [1.0, 1.25, 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            a.tab_mut().term.feed(b"\x1b[5;2H");
            repaint.presented(&mut a, dpi);
            a.tab_mut().term.feed("echo\x1b[1;4;44m日本語".as_bytes());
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
