//! Win32 のメッセージループ。UI の状態と GDI オブジェクトは作成元のスレッドだけで扱う。
use crate::{
    app::*,
    associations,
    paint::{self, Canvas, Font, UiIcon},
    palette::Control,
    preferences::FontTarget,
    shell::Launch,
    theme::SwitchColors,
};
use std::{
    borrow::Cow,
    cell::RefCell,
    process::ExitCode,
    ptr::{null, null_mut},
    sync::Arc,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, ReleaseMutex, SetProcessShutdownParameters, WaitForSingleObject,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*, GdiPlus as gp},
        System::{Console::*, DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
        UI::{
            Controls::{TASKDIALOG_BUTTON, WM_MOUSEHOVER, WM_MOUSELEAVE},
            HiDpi::*,
            Input::{Ime::*, KeyboardAndMouse::*},
            Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP, ShellExecuteW},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const APP_ICON: usize = 1; // app.ico in app.rc
const OPEN_FOLDER: usize = 0x48545931;

// Serialize simultaneous starts only until the first window can receive a folder.
struct Startup(HANDLE);
impl Startup {
    fn lock(name: &[u16]) -> Option<Self> {
        unsafe {
            let lock = CreateMutexW(null(), 0, name.as_ptr());
            if lock.is_null() {
                return None;
            }
            if matches!(
                WaitForSingleObject(lock, 5000),
                WAIT_OBJECT_0 | WAIT_ABANDONED
            ) {
                Some(Self(lock))
            } else {
                CloseHandle(lock);
                None
            }
        }
    }
}
impl Drop for Startup {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

fn forward_folder(class: &[u16], dir: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if units.is_empty() || units.len() > 32767 {
        return false;
    }
    let data = COPYDATASTRUCT {
        dwData: OPEN_FOLDER,
        cbData: (units.len() * 2) as u32,
        lpData: units.as_ptr().cast_mut().cast(),
    };
    // WM_COPYDATA copies the UTF-16 buffer synchronously. Never send shell commands.
    unsafe {
        let window = FindWindowW(class.as_ptr(), null());
        if window.is_null() {
            return false;
        }
        // Pass Explorer's foreground permission to the window that will open the folder.
        // The request still succeeds if Windows declines the focus change.
        let mut pid = 0;
        if GetWindowThreadProcessId(window, &mut pid) != 0 {
            AllowSetForegroundWindow(pid);
        }
        let mut accepted = 0;
        let sent = SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            0,
            (&data as *const COPYDATASTRUCT) as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            3000,
            &mut accepted,
        );
        sent != 0 && accepted == 1
    }
}

fn activate_folder_window(hwnd: HWND) {
    // Restore on the owning thread before requesting focus. Both calls can dispatch
    // messages synchronously, so the caller must have released the app borrow.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) != 0 {
            SetFocus(hwnd);
        }
    }
}

#[path = "windows/accessibility.rs"]
mod accessibility;
pub(crate) use accessibility::selected_tab_changed;
#[path = "windows/cell_cache.rs"]
mod cell_cache;
#[path = "windows/delay_load.rs"]
mod delay_load;
#[path = "windows/font_warmup.rs"]
mod font_warmup;
#[path = "windows/frames.rs"]
mod frames;
#[cfg(test)]
#[path = "windows/tests/keyboard.rs"]
mod keyboard;
#[path = "windows/mark.rs"]
mod mark;
#[path = "windows/mixed.rs"]
mod mixed;
#[path = "windows/narrow.rs"]
mod narrow;
#[cfg(test)]
#[path = "windows/tests/operations.rs"]
mod operations;
#[path = "windows/repaint.rs"]
mod repaint;
#[path = "windows/rounded.rs"]
mod rounded;
#[path = "windows/styled.rs"]
mod styled;
#[path = "windows/tab_tooltip.rs"]
mod tab_tooltip;
const DATA: u32 = WM_APP + 1;
const LANGUAGE_TIMER: usize = SYNC_TIMER + 3;
const DRAG_TIMER: usize = SYNC_TIMER + 4;
const BLINK_TIMER: usize = SYNC_TIMER + 5;
const SYNC_TIMER: usize = 0x48594652;
const UNICODE_TEXT: u32 = 13;
const CF_DIB: u32 = 8;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn rgb(c: u32) -> u32 {
    (c & 0xff00) | ((c & 0xff) << 16) | (c >> 16)
}
fn scale(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd).max(96) as f32 / 96.0 }
}
fn icon(id: usize, size: i32) -> HICON {
    unsafe {
        LoadImageW(
            GetModuleHandleW(null()),
            std::ptr::without_provenance(id), // MAKEINTRESOURCEW(id) from app.rc
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        ) as HICON
    }
}
pub fn attach_console() {
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
pub fn error(msg: &str) {
    window_error(null_mut(), msg);
}

fn window_error(hwnd: HWND, msg: &str) {
    // SAFETY: 起動前と終了後だけは所有者がない。文字列は表示が終わるまで有効。
    unsafe {
        MessageBoxW(
            hwnd,
            wide(msg).as_ptr(),
            w!("Hayatty"),
            MB_OK | MB_ICONERROR,
        );
    }
}

struct GdiPlus(usize);
impl GdiPlus {
    fn start() -> Option<Self> {
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        // SAFETY: no callback or custom output. The token outlives the window and its paint calls.
        let status = unsafe { gp::GdiplusStartup(&mut token, &input, null_mut()) };
        (status == gp::Ok).then(|| Self(token))
    }
}
impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}

#[path = "windows/color_emoji.rs"]
mod color_emoji;
use color_emoji::EmojiRenderer;
pub(crate) use color_emoji::missing_emoji;

#[derive(Default)]
struct RenderResources {
    field_caret: Option<(i32, i32)>,
    cells: cell_cache::CellCache,
    #[cfg(test)]
    sequential: bool,
    marks: Vec<CommandMark>,
    tiles: Vec<rounded::Tile>,
    tint: Option<Box<paint::tint::Table>>,
    graphics: std::cell::OnceCell<Option<GdiPlus>>,
    emoji: Option<Box<EmojiRenderer>>,
    /// 絵文字の一覧を表示している間は、検索結果が無くても描画器と画像を残す。
    picking: bool,
    fonts: Option<GdiFonts>,
}
// Latin and Japanese faces each have regular and bold variants. Create
// only the requested italic counterpart and keep its glyph indices separate.
type Italics = [std::cell::OnceCell<Option<Box<ItalicFace>>>; 4];
struct ItalicFace {
    handle: HFONT,
    ascii: std::cell::OnceCell<[u16; 95]>,
}
impl ItalicFace {
    fn new(base: HFONT) -> Option<Box<Self>> {
        let mut desc = LOGFONTW::default();
        let bytes = size_of::<LOGFONTW>() as i32;
        // SAFETY: desc is writable and the base handle is alive for this call.
        unsafe {
            if GetObjectW(base, bytes, (&raw mut desc).cast()) != bytes {
                return None;
            }
            desc.lfItalic = 1;
            let handle = CreateFontIndirectW(&desc);
            (!handle.is_null()).then(|| {
                Box::new(Self {
                    handle,
                    ascii: Default::default(),
                })
            })
        }
    }
}
impl Drop for ItalicFace {
    fn drop(&mut self) {
        // SAFETY: GdiFonts outlives the frame and RestoreDC has deselected this face.
        unsafe {
            DeleteObject(self.handle);
        }
    }
}

// メニューと版の表示は日英合わせて十数組。固定したコマンド名もあるため、保持数を限る。
type TitleCenters = [Option<((Font, char), i32)>; 16];

struct GdiFonts {
    dpi: f32,
    sizes: [i32; 2],
    names: [String; 3],
    fonts: [HFONT; 10],
    italics: Italics,
    symbol: Option<HFONT>,
    mark: std::cell::OnceCell<Option<mark::MarkFace>>,
    terminal_metrics: [Option<FontMetrics>; 4],
    title_centers: TitleCenters,
    names_fit: paint::NameFits,
    ascii: [std::cell::OnceCell<[u16; 95]>; 2],
}

struct Surface<'a> {
    field_caret: &'a mut Option<(i32, i32)>,
    cells: &'a mut cell_cache::CellCache,
    dib: Option<&'a mut cell_cache::Bitmap>,
    cache_ascii: bool,
    narrow: Option<[narrow::Glyph; 256]>,
    #[cfg(test)]
    symbol_queries: [usize; 2],
    #[cfg(test)]
    sequential: bool,
    graphics: &'a std::cell::OnceCell<Option<GdiPlus>>,
    marks: &'a mut Vec<CommandMark>,
    tiles: &'a mut Vec<rounded::Tile>,
    tint: &'a mut Option<Box<paint::tint::Table>>,
    origin: (i32, i32),
    // Set while painting terminal rows.
    rows: Option<RowTable>,
    ascii_widths: [std::cell::OnceCell<Option<[ABC; 95]>>; 2],
    cyrillic: std::cell::OnceCell<[u16; 96]>,
    emoji_renderer: &'a mut Option<Box<EmojiRenderer>>,
    picking: bool,
    dc: HDC,
    dpi: f32,
    fonts: &'a mut [HFONT; 10],
    italics: &'a Italics,
    symbol: &'a mut Option<HFONT>,
    mark: &'a std::cell::OnceCell<Option<mark::MarkFace>>,
    cell: (i32, i32),
    terminal_metrics: &'a mut [Option<FontMetrics>; 4],
    title_centers: &'a mut TitleCenters,
    names_fit: &'a mut paint::NameFits,
    ascii: &'a [std::cell::OnceCell<[u16; 95]>; 2],
}

struct CommandMark {
    key: (i32, i32, i32, u32, u32),
    buffer: repaint::Buffer,
}

#[derive(Clone, Copy)]
struct FontMetrics {
    // 字面の上下中心を半ピクセル単位で保持し、端数は配置時に丸める。
    center_y_twice: i32,
    advance: i32,
}

// GDI の原点は行の上端で、字面までの余白はフォントによって異なる。
fn font_metrics(dc: HDC, reference: char, height: i32) -> FontMetrics {
    #[cfg(test)]
    tests::METRIC_QUERIES.set(tests::METRIC_QUERIES.get() + 1);
    let mut metrics = TEXTMETRICW::default();
    let mut glyph = GLYPHMETRICS::default();
    let mut identity = MAT2::default();
    identity.eM11.value = 1;
    identity.eM22.value = 1;
    // SAFETY: 描画中の DC に対象フォントが選択済み。GGO_METRICS は輪郭バッファを使わない。
    unsafe {
        let measured = GetTextMetricsW(dc, &mut metrics) != 0;
        if !measured
            || GetGlyphOutlineW(
                dc,
                reference as u32,
                GGO_METRICS,
                &mut glyph,
                0,
                null_mut(),
                &identity,
            ) == GDI_ERROR as u32
            || glyph.gmBlackBoxY == 0
        {
            return FontMetrics {
                center_y_twice: if measured { metrics.tmHeight } else { height },
                advance: 0,
            };
        }
    }
    FontMetrics {
        center_y_twice: 2 * (metrics.tmAscent - glyph.gmptGlyphOrigin.y) + glyph.gmBlackBoxY as i32,
        advance: i32::from(glyph.gmCellIncX),
    }
}

pub fn installed(name: &str) -> bool {
    unsafe extern "system" fn matched(
        _: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        ctx: LPARAM,
    ) -> i32 {
        // SAFETY: EnumFontFamiliesExW は呼び出し元のスタックが有効な間だけ実行される。
        unsafe { *(ctx as *mut bool) = true };
        0
    }
    let mut filter = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let face = wide(name);
    if face.len() > filter.lfFaceName.len() {
        return false;
    }
    filter.lfFaceName[..face.len()].copy_from_slice(&face);
    let mut found = false;
    // SAFETY: 名前を指定して最初の一致だけを調べ、全書体のリストは保持しない。
    unsafe {
        let dc = GetDC(null_mut());
        if dc.is_null() {
            return false;
        }
        EnumFontFamiliesExW(
            dc,
            &filter,
            Some(matched),
            (&mut found as *mut bool) as LPARAM,
            0,
        );
        ReleaseDC(null_mut(), dc);
    };
    found
}

pub fn terminal_faces() -> (&'static str, &'static str) {
    static FACES: std::sync::OnceLock<(&str, &str)> = std::sync::OnceLock::new();
    *FACES.get_or_init(|| {
        (
            if installed("Cascadia Mono") {
                "Cascadia Mono"
            } else {
                "Consolas"
            },
            if installed("BIZ UDGothic") {
                "BIZ UDGothic"
            } else {
                "Yu Gothic Medium"
            },
        )
    })
}

impl<'a> Surface<'a> {
    fn wide_left(&self, x: i32, advance: i32) -> i32 {
        let left = self.x(x);
        if advance <= 0 {
            return left;
        }
        let width = self.x(x + 2 * self.cell.0) - left;
        left + (width - advance).max(0) / 2
    }

    fn rounded(&self, dc: HDC, [x, y, w, h]: [i32; 4], radius: i32, color: u32) -> bool {
        if self.graphics.get_or_init(GdiPlus::start).is_none() {
            return false;
        }
        let (x, y, w, h) = (x as f32, y as f32, w as f32, h as f32);
        let diameter = (radius as f32 * 2.0).min(w).min(h);
        let right = x + w - diameter;
        let bottom = y + h - diameter;
        // SAFETY: all objects belong to this call. Release Graphics before the next GDI operation.
        unsafe {
            let mut graphics = null_mut();
            if gp::GdipCreateFromHDC(dc, &mut graphics) != gp::Ok {
                return false;
            }
            let mut path = null_mut();
            let mut brush = null_mut();
            let drawn = gp::GdipSetPageUnit(graphics, gp::UnitPixel) == gp::Ok
                && gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias8x8) == gp::Ok
                && gp::GdipSetPixelOffsetMode(graphics, gp::PixelOffsetModeHalf) == gp::Ok
                && gp::GdipCreatePath(gp::FillModeWinding, &mut path) == gp::Ok
                && gp::GdipCreateSolidFill(0xff000000 | color, &mut brush) == gp::Ok
                && [
                    (x, y, 180.),
                    (right, y, 270.),
                    (right, bottom, 0.),
                    (x, bottom, 90.),
                ]
                .into_iter()
                .all(|(left, top, start)| {
                    gp::GdipAddPathArc(path, left, top, diameter, diameter, start, 90.) == gp::Ok
                })
                && gp::GdipClosePathFigure(path) == gp::Ok
                && gp::GdipFillPath(graphics, brush.cast(), path) == gp::Ok;
            if !brush.is_null() {
                gp::GdipDeleteBrush(brush.cast());
            }
            if !path.is_null() {
                gp::GdipDeletePath(path);
            }
            gp::GdipDeleteGraphics(graphics);
            drawn
        }
    }
    fn x(&self, n: i32) -> i32 {
        self.px(n) - self.origin.0
    }
    fn y(&self, n: i32) -> i32 {
        self.device_y(n) - self.origin.1
    }
    fn px(&self, n: i32) -> i32 {
        (self.dpi * n as f32).round() as i32
    }
    fn device_y(&self, n: i32) -> i32 {
        self.rows
            .as_ref()
            .map_or_else(|| self.px(n), |rows| rows.device(n))
    }
    fn title_center(&mut self, font: Font, reference: char, size: i32) -> i32 {
        let font = font.upright();
        let key = (font, reference);
        let measure = || font_metrics(self.dc, reference, self.px(size + 4)).center_y_twice;
        // SAFETY: 書体は描画中有効。選択に失敗したら、別の書体の寸法を残さない。
        if unsafe { SelectObject(self.dc, self.fonts[font as usize]) }.is_null() {
            return measure();
        }
        if let Some((_, center)) = self.title_centers.iter().flatten().find(|(k, _)| *k == key) {
            return *center;
        }
        let center = measure();
        self.title_centers.rotate_right(1);
        self.title_centers[0] = Some((key, center));
        center
    }
    // 呼び出し元で対象の書体を選択しておく。
    fn text_origin(&mut self, index: usize, y: i32) -> (i32, i32) {
        let top = self.y(y);
        let height = self.y(y + self.cell.1) - top;
        let slot = index - Font::Mono as usize;
        let metrics = self.terminal_metrics[slot].get_or_insert_with(|| {
            font_metrics(self.dc, if slot >= 2 { '水' } else { 'H' }, height)
        });
        (
            top + (height - metrics.center_y_twice).div_euclid(2),
            metrics.advance,
        )
    }
    // Use the upright face's origin and advance even when the first run is italic.
    fn select_face(&mut self, font: Font, index: usize, y: i32) -> bool {
        let base = self.fonts[index];
        // SAFETY: the font set owns all selected objects until after RestoreDC.
        unsafe {
            if font.italic() {
                let slot = index - Font::Mono as usize;
                if self.terminal_metrics[slot].is_none() {
                    if SelectObject(self.dc, base).is_null() {
                        return false;
                    }
                    self.text_origin(index, y);
                }
                if let Some(face) = self.italics[slot].get_or_init(|| ItalicFace::new(base)) {
                    return !SelectObject(self.dc, face.handle).is_null();
                }
            }
            !SelectObject(self.dc, base).is_null()
        }
    }
    #[cfg(test)]
    fn new(
        dc: HDC,
        dpi: f32,
        ui: &crate::preferences::Fonts,
        resources: &'a mut RenderResources,
    ) -> Self {
        Self::for_paint(dc, dpi, ui, resources, None)
    }

    fn for_paint(
        dc: HDC,
        dpi: f32,
        ui: &crate::preferences::Fonts,
        resources: &'a mut RenderResources,
        band: Option<std::ops::Range<i32>>,
    ) -> Self {
        // 全面を描き直すときは閉じた入力欄の位置も忘れる。行だけの更新なら欄はそのまま。
        if band.is_none() {
            resources.field_caret = None;
        }
        if let Some(renderer) = &mut resources.emoji {
            renderer.picking = resources.picking;
            renderer.begin(band);
        }
        let names = [
            ui.family.as_str(),
            ui.name(FontTarget::Latin),
            ui.name(FontTarget::Japanese),
        ];
        let sizes = [ui.size, ui.terminal_size];
        // 前の描画の DC は既に復元されている。倍率や設定が変わったら一組ごと差し替える。
        if resources
            .fonts
            .as_ref()
            .is_some_and(|set| set.dpi != dpi || set.sizes != sizes || set.names != names)
        {
            resources.fonts = None;
            resources.cells.release();
        }
        let set = resources
            .fonts
            .get_or_insert_with(|| GdiFonts::new(dpi, names, sizes));
        Self {
            dc,
            dpi,
            #[cfg(test)]
            sequential: resources.sequential,
            graphics: &resources.graphics,
            field_caret: &mut resources.field_caret,
            cells: &mut resources.cells,
            dib: None,
            cache_ascii: false,
            narrow: None,
            #[cfg(test)]
            symbol_queries: [0; 2],
            marks: &mut resources.marks,
            tiles: &mut resources.tiles,
            tint: &mut resources.tint,
            rows: None,
            emoji_renderer: &mut resources.emoji,
            picking: resources.picking,
            ascii_widths: Default::default(),
            cyrillic: std::cell::OnceCell::new(),
            origin: (0, 0),
            symbol: &mut set.symbol,
            mark: &set.mark,
            cell: (ui.cell_width(), ui.line_height()),
            terminal_metrics: &mut set.terminal_metrics,
            title_centers: &mut set.title_centers,
            names_fit: &mut set.names_fit,
            ascii: &set.ascii,
            fonts: &mut set.fonts,
            italics: &set.italics,
        }
    }
}
impl GdiFonts {
    /// GDI の負の高さは行間を含まない文字の高さを指定する。
    fn height(dpi: f32, size: i32) -> i32 {
        -(size as f32 * dpi).round() as i32
    }

    fn make_font(dpi: f32, size: i32, weight: i32, name: &str, quality: u32) -> HFONT {
        // SAFETY: the face name is NUL-terminated and lives through CreateFontW.
        unsafe {
            CreateFontW(
                Self::height(dpi, size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                quality,
                0,
                wide(name).as_ptr(),
            )
        }
    }

    fn body(dpi: f32, name: &str, size: i32) -> HFONT {
        Self::make_font(dpi, size, 400, name, CLEARTYPE_QUALITY as u32)
    }

    fn new(dpi: f32, names: [&str; 3], sizes: [i32; 2]) -> Self {
        let [name, terminal, japanese] = names;
        let [size, terminal_size] = sizes;
        let font = |size, weight, face: &str| {
            Self::make_font(dpi, size, weight, face, CLEARTYPE_QUALITY as u32)
        };
        let status_face = if name == crate::preferences::DEFAULT_FONT {
            "Segoe UI"
        } else {
            name
        };
        Self {
            dpi,
            sizes,
            names: names.map(str::to_owned),
            symbol: None,
            mark: Default::default(),
            terminal_metrics: [None; 4],
            title_centers: Default::default(),
            names_fit: Default::default(),
            italics: Default::default(),
            ascii: Default::default(),
            fonts: [
                Self::body(dpi, name, size),
                font(size + 2, 700, name),
                font((size - 2).max(11), 400, name),
                Self::make_font(dpi, size, 400, status_face, CLEARTYPE_NATURAL_QUALITY),
                font(20, 400, "Segoe UI Emoji"),
                font(17, 400, "Consolas"),
                font(terminal_size, 400, terminal),
                font(terminal_size, 700, terminal),
                font(terminal_size, 400, japanese),
                font(terminal_size, 700, japanese),
            ],
        }
    }
}
impl Drop for Surface<'_> {
    fn drop(&mut self) {
        // 絵文字が画面からなくなったらカラー描画用のリソースを解放する。
        if !self.picking && self.emoji_renderer.as_ref().is_some_and(|r| !r.visible()) {
            *self.emoji_renderer = None;
        }
    }
}
impl Drop for GdiFonts {
    fn drop(&mut self) {
        // 描画のたびに RestoreDC した後でのみ解放する。
        for f in self.fonts.into_iter().chain(self.symbol) {
            unsafe {
                DeleteObject(f);
            }
        }
    }
}
// GDI RoundRect has hard pixel edges. Integrate eight horizontal slices per
// pixel for the two curved outlines, at the final monitor resolution.
fn switch_pixels(width: i32, height: i32, on: bool, colors: SwitchColors) -> Vec<u32> {
    const SLICES: usize = 8;
    let SwitchColors {
        background,
        track,
        thumb,
    } = colors;
    let radius = height as f32 / 2.0;
    let knob = radius * paint::THUMB_SIZE as f32 / paint::SWITCH_HEIGHT as f32;
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for row in 0..height {
        let spans = std::array::from_fn::<_, SLICES, _>(|i| {
            let y = row as f32 + (i as f32 + 0.5) / SLICES as f32 - radius;
            let chord = |r: f32| (r * r - y * y).max(0.0).sqrt();
            (radius - chord(radius), chord(knob))
        });
        for col in 0..width {
            // Reflect the same geometry for both states, including at fractional DPI.
            let x = if on { width - 1 - col } else { col } as f32;
            let edge = x.min(width as f32 - 1.0 - x);
            let mut outer = 0.0;
            let mut inner = 0.0;
            for &(inset, half) in &spans {
                outer += (edge + 1.0 - inset).clamp(0.0, 1.0);
                inner += ((x + 1.0).min(radius + half) - x.max(radius - half)).max(0.0);
            }
            let channel = |shift: u32| {
                let component = |color: u32| ((color >> shift) & 255) as f32;
                let value = component(background) * (SLICES as f32 - outer)
                    + component(track) * (outer - inner)
                    + component(thumb) * inner;
                (value / SLICES as f32).round() as u32
            };
            pixels.push(channel(16) << 16 | channel(8) << 8 | channel(0));
        }
    }
    pixels
}

// 同じ書体・文字色の字形と次の絶対位置までの距離を描画中だけスタックに持つ。
#[derive(Clone, Copy)]
struct InkRun {
    ink: u32,
    left: i32,
    last: i32,
    len: usize,
    glyphs: [u16; 2 * paint::MAX_RUN],
    dx: [i32; 2 * paint::MAX_RUN],
}

fn draw_glyphs(dc: HDC, ink: u32, left: i32, top: i32, glyphs: &[u16], dx: &[i32]) -> bool {
    assert_eq!(glyphs.len(), dx.len());
    // SAFETY: 選択済みの書体の字形と送りを同じ個数だけ渡す。
    unsafe {
        SetTextColor(dc, rgb(ink));
        ExtTextOutW(
            dc,
            left,
            top,
            ETO_GLYPH_INDEX,
            null(),
            glyphs.as_ptr(),
            glyphs.len() as u32,
            dx.as_ptr(),
        ) != 0
    }
}

impl InkRun {
    const EMPTY: Self = Self {
        ink: 0,
        left: 0,
        last: 0,
        len: 0,
        glyphs: [0; 2 * paint::MAX_RUN],
        dx: [0; 2 * paint::MAX_RUN],
    };

    fn push(&mut self, glyph: u16, left: i32, next: i32) -> Option<()> {
        if self.len == self.glyphs.len() || matches!(glyph, 0 | 0xffff) {
            return None;
        }
        if self.len == 0 {
            self.left = left;
        } else {
            self.dx[self.len - 1] = left - self.last;
        }
        self.last = left;
        self.glyphs[self.len] = glyph;
        self.dx[self.len] = next - left;
        self.len += 1;
        Some(())
    }

    fn draw(&self, dc: HDC, top: i32) -> bool {
        draw_glyphs(
            dc,
            self.ink,
            self.left,
            top,
            &self.glyphs[..self.len],
            &self.dx[..self.len],
        )
    }

    // 1 行分の送りを描画順と独立して計算する。上限を超えたら描き始める前に戻す。
    fn group<'a>(
        runs: &'a mut [Self; 4],
        cells: &[hayatty_vt::Cell],
        styles: &[hayatty_vt::Style],
        colors: paint::RowInk<'_>,
        glyphs: &[u16; 95],
        widths: &[ABC; 95],
        origin: impl Fn(usize) -> i32,
    ) -> Option<&'a [Self]> {
        use hayatty_vt::{Cell, Color};
        let mut count = 0;
        let mut changes = 0;
        let mut previous = None;
        let mut right = i32::MIN;
        let mut left = origin(0);
        for (i, cell) in cells.iter().enumerate() {
            let ch = cell.0 & Cell::CONTENT_MASK;
            if !(32..=126).contains(&ch) {
                return None;
            }
            let style = styles.get(cell.style() as usize)?;
            if style.attrs != 0 || style.bg != Color::DEFAULT {
                return None;
            }
            let ink = colors.palette.resolve(style.fg, colors.fg);
            let k = ch as usize - 32;
            let glyph = glyphs[k];
            let abc = widths[k];
            let next = origin(i + 1);
            let end = left + abc.abcA + abc.abcB as i32;
            // 字面がセルをはみ出す場合や色の境で余白がない場合は順序を変えない。
            if abc.abcA < 0 || end > next {
                return None;
            }
            if previous != Some(ink) {
                if previous.is_some() && right >= left + abc.abcA {
                    return None;
                }
                changes += 1;
                previous = Some(ink);
            }
            right = end;
            let slot = runs[..count]
                .iter()
                .position(|run| run.ink == ink)
                .unwrap_or(count);
            let run = runs.get_mut(slot)?;
            if run.len == 0 {
                run.ink = ink;
                count += 1;
            }
            run.push(glyph, left, next)?;
            left = next;
        }
        (changes > count).then_some(&runs[..count])
    }
}

impl Surface<'_> {
    // 呼び出し元で対象フォントを選択してから、ASCII の字形を一度だけ調べる。
    fn ascii_glyphs(&self, index: usize) -> &[u16; 95] {
        self.glyph_table(&self.ascii[index - Font::Mono as usize])
    }

    fn glyph_table<'b>(&self, slot: &'b std::cell::OnceCell<[u16; 95]>) -> &'b [u16; 95] {
        // SAFETY: 文字と出力の領域はいずれも印字可能な ASCII 全 95 文字分を持つ。
        unsafe {
            slot.get_or_init(|| {
                let chars: [u16; 95] = std::array::from_fn(|i| b' ' as u16 + i as u16);
                let mut table = [0; 95];
                if GetGlyphIndicesW(
                    self.dc,
                    chars.as_ptr(),
                    95,
                    table.as_mut_ptr(),
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) != 95
                {
                    return [0; 95];
                }
                table
            })
        }
    }

    fn widths(&self, slot: usize) -> Option<&[ABC; 95]> {
        // SAFETY: caller selected this face before the first lookup.
        self.ascii_widths[slot]
            .get_or_init(|| {
                let mut result = [ABC::default(); 95];
                (unsafe { GetCharABCWidthsW(self.dc, 32, 126, result.as_mut_ptr()) } != 0)
                    .then_some(result)
            })
            .as_ref()
    }

    // ASCII の書体を選択した状態から始める。全角を先に描けるか行全体を検査する。
    fn mixed_row(
        &mut self,
        x: i32,
        y: i32,
        cells: &[hayatty_vt::Cell],
        styles: &[hayatty_vt::Style],
        colors: paint::RowInk<'_>,
    ) -> Option<()> {
        let style = styles.get(cells[0].style() as usize)?;
        if style.attrs != 0 || style.bg != hayatty_vt::Color::DEFAULT {
            return None;
        }
        let ink = colors.palette.resolve(style.fg, colors.fg);
        use hayatty_vt::WidthKind::{Narrow, WideLeft, WideRight};
        let mono = Font::Mono as usize;
        let ja = mono + 2;
        let table = self.ascii_glyphs(mono);
        let widths = self.widths(0)?;
        let mut ascii = InkRun {
            ink,
            ..InkRun::EMPTY
        };
        let mut units = [0u16; paint::MAX_RUN];
        let mut positions = [0; paint::MAX_RUN];
        let mut n = 0;
        let mut col = 0;
        while col < cells.len() {
            let cell = cells[col];
            if cell.style() != cells[0].style() {
                return self.colored_mixed_row(x, y, cells, styles, colors);
            }
            if cell.is_cluster() {
                return None;
            }
            let at = x + col as i32 * self.cell.0;
            match (cell.kind(), cell.codepoint()) {
                (Narrow, ch @ 32..=126) => {
                    let i = ch as usize - 32;
                    let (left, next) = (self.x(at), self.x(at + self.cell.0));
                    let abc = widths[i];
                    // 全角を先に描く。直後の全角にかかる可能性があれば順序を変えない。
                    if left + abc.abcA + abc.abcB as i32 > next {
                        return None;
                    }
                    ascii.push(table[i], left, next)?;
                    col += 1;
                }
                (WideLeft, ch)
                    if paint::wide_glyph(ch) && cells.get(col + 1)?.kind() == WideRight =>
                {
                    *units.get_mut(n)? = ch as u16;
                    positions[n] = at;
                    n += 1;
                    col += 2;
                }
                _ => return None,
            }
        }
        if n == 0 || ascii.len == 0 {
            return None;
        }
        let (ascii_top, _) = self.text_origin(mono, y);
        let mut glyphs = [0; paint::MAX_RUN];
        let mut bounds = [ABC::default(); paint::MAX_RUN];
        // SAFETY: 先頭 n 個に収まる BMP 文字・字形・幅の配列を渡す。
        unsafe {
            if SelectObject(self.dc, self.fonts[ja]).is_null()
                || GetGlyphIndicesW(
                    self.dc,
                    units.as_ptr(),
                    n as i32,
                    glyphs.as_mut_ptr(),
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) != n as u32
                || glyphs[..n].iter().any(|&g| matches!(g, 0 | 0xffff))
                || GetCharABCWidthsI(self.dc, 0, n as u32, glyphs.as_ptr(), bounds.as_mut_ptr())
                    == 0
            {
                return None;
            }
        }
        let (top, advance) = self.text_origin(ja, y);
        let mut wide = InkRun {
            ink,
            ..InkRun::EMPTY
        };
        for i in 0..n {
            let at = positions[i];
            let left = self.wide_left(at, advance);
            if left + bounds[i].abcA < self.x(at) {
                return None;
            }
            wide.push(
                glyphs[i],
                left,
                self.wide_left(at + 2 * self.cell.0, advance),
            )?;
        }
        // SAFETY: 描画先と選択する書体はこの Surface が借用している。
        (wide.draw(self.dc, top)
            && !unsafe { SelectObject(self.dc, self.fonts[mono]) }.is_null()
            && ascii.draw(self.dc, ascii_top))
        .then_some(())
    }
}

/// 上から順に並んだ、1 画素 4 バイト（B・G・R・使わない値）の画素を写す。
/// `bits` は 1 行 `stride` 画素で `h` 行あり、左の `skip` 画素を除いて使う。
///
/// # Safety
///
/// `bits` から `stride * h` 画素を読めること。
unsafe fn copy_pixels(dc: HDC, [x, y, w, h]: [i32; 4], bits: *const u8, stride: i32, skip: i32) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: stride,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: 画素は呼び出しの間だけ読まれる。
    unsafe {
        SetDIBitsToDevice(
            dc,
            x,
            y,
            w as u32,
            h as u32,
            skip,
            0,
            0,
            h as u32,
            bits.cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

impl Canvas for Surface<'_> {
    const IMAGES: bool = true;

    fn field_caret(&mut self, x: i32, y: i32) {
        *self.field_caret = Some((x, y));
    }

    fn image(&mut self, part: &paint::ImagePart<'_>) {
        let bitmap = part.bitmap;
        // 枠の左上だけを丸める。行ごとに描いても、画像の継ぎ目はずれない。
        let left = self.x(part.frame.0) + part.offset.0;
        let top = self.y(part.frame.1) + part.offset.1;
        let [x, y, w, h] = part.cells;
        let (l, t) = (self.x(x).max(left), self.y(y).max(top));
        let w = self.x(x + w).min(left + bitmap.width) - l;
        let h = self.y(y + h).min(top + bitmap.height) - t;
        if w <= 0 || h <= 0 {
            return;
        }
        let stride = bitmap.width * 4;
        let bits = bitmap.pixels[(stride * (t - top)) as usize..].as_ptr();
        if bitmap.opaque {
            // SAFETY: bits の先に、画像の残りの行がある。
            unsafe { copy_pixels(self.dc, [l, t, w, h], bits, bitmap.width, l - left) };
            return;
        }
        if self.graphics.get_or_init(GdiPlus::start).is_none() {
            return;
        }
        /// アルファを掛けた 32 ビットの画素。
        const PREMULTIPLIED: i32 = 0xe200b;
        // SAFETY: 画素は image より長く残る。作った物はこの中で手放す。
        unsafe {
            let (mut image, mut graphics) = (null_mut(), null_mut());
            if gp::GdipCreateBitmapFromScan0(
                bitmap.width,
                h,
                stride,
                PREMULTIPLIED,
                bits,
                &mut image,
            ) != gp::Ok
            {
                return;
            }
            if gp::GdipCreateFromHDC(self.dc, &mut graphics) == gp::Ok {
                gp::GdipSetPageUnit(graphics, gp::UnitPixel);
                gp::GdipSetInterpolationMode(graphics, gp::InterpolationModeNearestNeighbor);
                gp::GdipSetPixelOffsetMode(graphics, gp::PixelOffsetModeHalf);
                gp::GdipDrawImageRectRectI(
                    graphics,
                    image.cast(),
                    l,
                    t,
                    w,
                    h,
                    l - left,
                    0,
                    w,
                    h,
                    gp::UnitPixel,
                    null(),
                    0,
                    null_mut(),
                );
                gp::GdipDeleteGraphics(graphics);
            }
            gp::GdipDisposeImage(image.cast());
        }
    }

    #[cfg(test)]
    fn group_narrow(&self) -> bool {
        !self.sequential
    }
    fn clipped(&mut self, [x, y, w, h]: [i32; 4], draw: impl FnOnce(&mut Self)) {
        // SAFETY: every draw selects its own font, so restoring the DC cannot
        // leave a stale selection behind.
        unsafe {
            let saved = SaveDC(self.dc);
            IntersectClipRect(self.dc, self.x(x), self.y(y), self.x(x + w), self.y(y + h));
            draw(self);
            RestoreDC(self.dc, saved);
        }
    }
    fn narrow_run(&mut self, x: i32, y: i32, font: Font, ink: u32, text: &str) -> bool {
        self.narrow(x, y, font, ink, text).is_some()
    }
    // 色の境界で 1 字だけ残る区切り記号にも、取得済みの ASCII 字形を使う。
    const SINGLE_GLYPH_RUNS: bool = true;

    fn grouped_row(
        &mut self,
        x: i32,
        y: i32,
        cells: &[hayatty_vt::Cell],
        styles: &[hayatty_vt::Style],
        colors: paint::RowInk<'_>,
    ) -> bool {
        #[cfg(test)]
        if self.sequential {
            return false;
        }
        if cells.len() < 16 {
            return false;
        }
        let head = &cells[..cells.len().min(32)];
        // ASCII をまとめられなかった場合だけ、行の後半に全角がないか確認する。
        let mixed = |surface: &mut Self| {
            cells.len() <= 4 * paint::MAX_RUN
                && cells
                    .iter()
                    .any(|c| c.kind() == hayatty_vt::WidthKind::WideLeft)
                && surface
                    .colored_mixed_row(x, y, cells, styles, colors)
                    .is_some()
        };
        if head.iter().all(|c| matches!(c.0, 32..=126)) {
            if self.cache_ascii && cells.len() >= cell_cache::ASCII_COLUMNS {
                return self.cached_row(x, y, cells, styles, colors)
                    || self.plain_row(x, y, cells, colors.fg)
                    || mixed(self);
            }
            return self.plain_row(x, y, cells, colors.fg)
                || self.cached_row(x, y, cells, styles, colors)
                || mixed(self);
        }
        if self.cached_row(x, y, cells, styles, colors) {
            return true;
        }
        if styled::candidate(head, styles) {
            return self.styled_row(x, y, cells, styles, colors).is_some();
        }
        let single_style = head.iter().all(|c| c.style() == cells[0].style());
        if single_style {
            // 先頭で書体が 2 回以上切り替わる行だけ調べる。
            let narrow = |cell: &hayatty_vt::Cell| cell.kind() == hayatty_vt::WidthKind::Narrow;
            let first = narrow(&head[0]);
            if !head
                .iter()
                .skip_while(|c| narrow(c) == first)
                .any(|c| narrow(c) == first)
            {
                return false;
            }
        }
        let font = Font::Mono as usize;
        // SAFETY: フォントを選択した後、描画中に一度だけ印字可能な 95 文字の幅を取得する。
        if unsafe { SelectObject(self.dc, self.fonts[font]).is_null() } {
            return false;
        }
        let Some(widths) = self.widths(0) else {
            return false;
        };
        if single_style {
            return self.mixed_row(x, y, cells, styles, colors).is_some();
        }
        let glyphs = self.ascii_glyphs(font);
        let mut storage = [InkRun::EMPTY; 4];
        let Some(runs) =
            InkRun::group(&mut storage, cells, styles, colors, glyphs, widths, |col| {
                self.x(x + col as i32 * self.cell.0)
            })
        else {
            return mixed(self);
        };
        let (top, _) = self.text_origin(font, y);
        runs.iter().all(|run| run.draw(self.dc, top))
    }
    fn wide_run(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) -> bool {
        let index = font.upright() as usize + 2;
        let mut units = [0; paint::MAX_RUN];
        let mut glyphs = [0; paint::MAX_RUN];
        let mut dx = [0; paint::MAX_RUN];
        let count = text.len() / 3;
        for (slot, ch) in units[..count].iter_mut().zip(text.chars()) {
            *slot = ch as u16;
        }
        // SAFETY: 全角 1 文字につき UTF-16、字形、送りを 1 個ずつ用意する。
        unsafe {
            if !self.select_face(font, index, y)
                || GetGlyphIndicesW(
                    self.dc,
                    units.as_ptr(),
                    count as i32,
                    glyphs.as_mut_ptr(),
                    GGI_MARK_NONEXISTING_GLYPHS,
                ) != count as u32
            {
                return false;
            }
            let (options, data) = if glyphs[..count].iter().any(|&g| matches!(g, 0 | 0xffff)) {
                // 斜体は欠けた字だけを立体で描くため、1 字ずつ text に任せる。
                if font.italic() {
                    return false;
                }
                // 文字列のまま渡すと、同じ送りで GDI のフォントリンクを使える。
                (0, units.as_ptr())
            } else {
                (ETO_GLYPH_INDEX, glyphs.as_ptr())
            };
            let (top, advance) = self.text_origin(index, y);
            let origin = |i: usize| self.wide_left(x + i as i32 * 2 * self.cell.0, advance);
            let left = origin(0);
            let mut previous = left;
            for (i, delta) in dx[..count].iter_mut().enumerate() {
                let next = origin(i + 1);
                *delta = next - previous;
                previous = next;
            }
            SetTextColor(self.dc, rgb(color));
            ExtTextOutW(
                self.dc,
                left,
                top,
                options,
                null(),
                data,
                count as u32,
                dx.as_ptr(),
            ) != 0
        }
    }
    fn ascii_run(&mut self, x: i32, y: i32, font: Font, color: u32, bytes: &[u8]) -> bool {
        let index = font.upright() as usize;
        let mut glyphs = [0; paint::MAX_RUN];
        let mut dx = [0; paint::MAX_RUN];
        let left = self.x(x);
        let mut previous = left;
        // SAFETY: ウィンドウが描画先と書体を保持し、字形と送りを同じ個数だけ渡す。
        unsafe {
            if !self.select_face(font, index, y) {
                return false;
            }
            let slot = index - Font::Mono as usize;
            let table = if font.italic()
                && let Some(Some(face)) = self.italics[slot].get()
            {
                self.glyph_table(&face.ascii)
            } else {
                self.ascii_glyphs(index)
            };
            for (i, &byte) in bytes.iter().enumerate() {
                let glyph = table[usize::from(byte - b' ')];
                if matches!(glyph, 0 | 0xffff) {
                    return false;
                }
                glyphs[i] = glyph;
                // 端数のある倍率でも絶対座標を丸めてから差を取る。
                let next = self.x(x + (i + 1) as i32 * self.cell.0);
                dx[i] = next - previous;
                previous = next;
            }
            let (top, _) = self.text_origin(index, y);
            SetTextColor(self.dc, rgb(color));
            ExtTextOutW(
                self.dc,
                left,
                top,
                ETO_GLYPH_INDEX,
                null(),
                glyphs.as_ptr(),
                bytes.len() as u32,
                dx.as_ptr(),
            ) != 0
        }
    }
    fn rounded_corner(&mut self, corner: paint::rounded::Corner, ink: u32) -> bool {
        self.paint_line_corner(corner, ink)
    }
    fn setting_switch(&mut self, x: i32, y: i32, on: bool, colors: SwitchColors) {
        let w = self.px(paint::SWITCH_WIDTH);
        let h = self.px(paint::SWITCH_HEIGHT);
        let pixels = switch_pixels(w, h, on, colors);
        let area = [self.x(x), self.y(y), w, h];
        // SAFETY: top-down, one BGRX word per pixel. The slice lives through the synchronous blit.
        unsafe { copy_pixels(self.dc, area, pixels.as_ptr().cast(), w, 0) };
    }
    fn ui_icon(&mut self, x: i32, y: i32, kind: UiIcon, light: bool) {
        let id = match kind {
            UiIcon::App => 6,
            UiIcon::Mcp => {
                if light {
                    8
                } else {
                    7
                }
            }
            UiIcon::Repo => {
                if light {
                    4
                } else {
                    2
                }
            }
            UiIcon::Branch => {
                if light {
                    5
                } else {
                    3
                }
            }
        };
        let size = self.px(kind.size());
        let (left, top) = (self.x(x), self.y(y));
        // LoadImageW returns a shared handle owned by Windows.
        let icon = icon(id, size);
        // DrawIconEx can fail once with valid arguments and no error code. A hole
        // would stay in the window until something else repaints this area.
        for _ in 0..3 {
            let drawn = unsafe {
                DrawIconEx(
                    self.dc,
                    left,
                    top,
                    icon,
                    size,
                    size,
                    0,
                    null_mut(),
                    DI_NORMAL,
                )
            };
            if drawn != 0 {
                break;
            }
        }
    }
    fn emoji_at_size(
        &mut self,
        x: i32,
        y: i32,
        cell_size: Option<i32>,
        ink: u32,
        background: u32,
        text: &str,
    ) {
        let size = cell_size.unwrap_or(24);
        let bounds = RECT {
            left: self.x(x),
            top: self.y(y),
            right: self.x(x + size),
            bottom: self.y(y + size),
        };
        if self.emoji_renderer.is_none() {
            *self.emoji_renderer = EmojiRenderer::new();
            if let Some(renderer) = self.emoji_renderer {
                renderer.picking = self.picking;
            }
        }
        if !self.emoji_renderer.as_mut().is_some_and(|renderer| {
            renderer.draw(self.dc, bounds, cell_size.map(|_| y), ink, background, text)
        }) {
            self.text(
                x,
                y,
                if cell_size.is_some() {
                    Font::Mono
                } else {
                    Font::Emoji
                },
                ink,
                text,
            );
        }
    }
    fn name_fits(&mut self) -> Option<&mut paint::NameFits> {
        Some(self.names_fit)
    }
    fn text_width(&self, font: Font, text: &str) -> i32 {
        #[cfg(test)]
        tests::WIDTH_QUERIES.set(tests::WIDTH_QUERIES.get() + 1);
        let units: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
        let count = units.len() as i32 - 1;
        let mut size = SIZE::default();
        // Right after another font was selected, `GetTextExtentPoint32W` takes over ten times as long
        // for ASCII text. In some fonts, the two functions disagree about control characters.
        // SAFETY: the font set owns the font, and `units` holds `count` units and a NUL. No fit or
        // advance output is requested.
        unsafe {
            SelectObject(self.dc, self.fonts[font.upright() as usize]);
            let (start, none) = (units.as_ptr(), null_mut());
            if text.contains(char::is_control)
                || GetTextExtentExPointW(self.dc, start, count, 0, none, none, &mut size) == 0
            {
                GetTextExtentPoint32W(self.dc, start, count, &mut size);
            }
        }
        (size.cx as f32 / self.dpi).ceil() as i32
    }
    fn command_mark(&mut self, [x, y, w, h]: [i32; 4], ink: u32, bg: u32) {
        // 倍率によっては隣り合う行でも高さが 1 ピクセルずれるため、両端を個別に丸める。
        let (l, t) = (self.x(x), self.y(y));
        let (width, height) = (self.x(x + w) - l, self.y(y + h) - t);
        let key = (width, height, self.px(1), ink, bg);
        // 細い線のために GDI+ が画面全体に触れないよう小さな画像に描き、待機時に解放する。
        if !self.marks.iter().any(|m| m.key == key)
            && let Some(buffer) = repaint::Buffer::new(self.dc, width, height)
        {
            let rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            // SAFETY: 各バッファがメモリ DC と選択済みビットマップを保持する。
            let filled = unsafe {
                SetDCBrushColor(buffer.dc, rgb(bg));
                FillRect(buffer.dc, &rect, GetStockObject(DC_BRUSH)) != 0
            };
            if filled && self.rounded(buffer.dc, [0, 0, width, height], self.px(1), ink) {
                if self.marks.len() == 12 {
                    self.marks.remove(0);
                }
                self.marks.push(CommandMark { key, buffer });
            }
        }
        if let Some(mark) = self.marks.iter().find(|m| m.key == key)
            && unsafe { BitBlt(self.dc, l, t, width, height, mark.buffer.dc, 0, 0, SRCCOPY) } != 0
        {
            return;
        }
        self.rect(x, y, w, h, 1, ink);
    }
    fn braille_run(&mut self, cell: [i32; 4], ink: u32, text: &str) -> bool {
        // 隣の斜体のはみ出しを消さないよう、点の部分だけを塗る。PolyPolygon は渡す矩形が
        // 増えるほど 1 個あたりの処理も重くなるので、行の長さによらず 64 個ずつ渡す。
        const BATCH: usize = 64;
        const COUNTS: [i32; BATCH] = [4; BATCH];
        let mut polys = [[POINT::default(); 4]; BATCH];
        let mut len = 0;
        let mut ok = true;
        // SAFETY: 各多角形は 4 頂点で、個数は COUNTS の長さ以下。選択した GDI オブジェクトを戻す。
        unsafe {
            let old_brush = SelectObject(self.dc, GetStockObject(DC_BRUSH));
            let old_pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
            SetDCBrushColor(self.dc, rgb(ink));
            let dc = self.dc;
            let mut fill = |polys: &[[POINT; 4]]| {
                let count = polys.len() as i32;
                ok &= PolyPolygon(dc, polys.as_ptr().cast(), COUNTS.as_ptr(), count) != 0;
            };
            paint::braille_dots(cell, text, |x, y, d| {
                let (l, t, r, b) = (self.x(x), self.y(y), self.x(x + d), self.y(y + d));
                polys[len] = [
                    POINT { x: l, y: t },
                    POINT { x: r, y: t },
                    POINT { x: r, y: b },
                    POINT { x: l, y: b },
                ];
                len += 1;
                if len == BATCH {
                    fill(&polys);
                    len = 0;
                }
            });
            if len > 0 {
                fill(&polys[..len]);
            }
            SelectObject(self.dc, old_pen);
            SelectObject(self.dc, old_brush);
        }
        ok
    }
    fn underline_pattern(
        &mut self,
        kind: hayatty_vt::style::Underline,
        origin: i32,
        bounds: [i32; 4],
        ink: u32,
    ) {
        const COUNTS: [i32; paint::RULE_BATCH] = [4; paint::RULE_BATCH];
        // SAFETY: DC とストックオブジェクトは描画中有効。各矩形を 4 頂点で渡し、
        // 描画後に以前のブラシとペンを戻す。隣り合う矩形は境界を同じ座標に丸める。
        unsafe {
            let brush = GetStockObject(DC_BRUSH);
            let old_brush = SelectObject(self.dc, brush);
            let old_pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
            SetDCBrushColor(self.dc, rgb(ink));
            paint::underline_batches(
                kind,
                origin,
                bounds,
                |x, y, w, h| {
                    let (l, t, r, b) = (self.x(x), self.y(y), self.x(x + w), self.y(y + h));
                    [
                        POINT { x: l, y: t },
                        POINT { x: r, y: t },
                        POINT { x: r, y: b },
                        POINT { x: l, y: b },
                    ]
                },
                |polys| {
                    if PolyPolygon(
                        self.dc,
                        polys.as_ptr().cast(),
                        COUNTS.as_ptr(),
                        polys.len() as i32,
                    ) == 0
                    {
                        for [a, _, b, _] in polys {
                            FillRect(
                                self.dc,
                                &RECT {
                                    left: a.x,
                                    top: a.y,
                                    right: b.x,
                                    bottom: b.y,
                                },
                                brush,
                            );
                        }
                    }
                },
            );
            SelectObject(self.dc, old_pen);
            SelectObject(self.dc, old_brush);
        }
    }
    fn tint(&mut self, [x, y, w, h]: [i32; 4], color: u32, alpha: u8) {
        let (left, top) = (self.x(x), self.y(y));
        self.tint_rect(
            [left, top, self.x(x + w) - left, self.y(y + h) - top],
            color,
            alpha,
        );
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: u32) {
        let (l, t, right, bottom) = (self.x(x), self.y(y), self.x(x + w), self.y(y + h));
        if r != 0 && self.rounded_rect([l, t, right - l, bottom - t], self.px(r), color) {
            return;
        }
        unsafe {
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(self.dc, rgb(color));
            if r == 0 {
                FillRect(
                    self.dc,
                    &RECT {
                        left: l,
                        top: t,
                        right,
                        bottom,
                    },
                    brush,
                );
            } else {
                SelectObject(self.dc, brush);
                SelectObject(self.dc, GetStockObject(NULL_PEN));
                RoundRect(self.dc, l, t, right, bottom, self.px(r * 2), self.px(r * 2));
            }
        }
    }
    fn rows(&mut self, height: Option<i32>) {
        self.rows = height.map(|height| RowTable::new(height, self.dpi));
    }
    // Place the strokes in device pixels, so that both lines of a double rule have
    // the same weight at fractional scales.
    fn box_drawing(&mut self, ch: char, cell: [i32; 4], cells: usize, ink: u32) -> bool {
        let ([x, y, w, h], dc) = (cell, self.dc);
        let axes = |i| {
            [
                paint::box_drawing::Axis::new(x + i as i32 * w, w, w, |n| self.x(n)),
                paint::box_drawing::Axis::new(y, h, w, |n| self.y(n)),
            ]
        };
        // SAFETY: the surface owns the DC. Rectangles are clipped by GDI.
        unsafe { SetDCBrushColor(dc, rgb(ink)) };
        paint::box_drawing::draw(ch, cells, axes, |left, top, w, h| {
            let rect = RECT {
                left,
                top,
                right: left + w,
                bottom: top + h,
            };
            unsafe { FillRect(dc, &rect, GetStockObject(DC_BRUSH)) };
        })
    }
    fn mark(&mut self, area: [i32; 3], color: u32, mark: char) -> Option<i32> {
        self.draw_mark(area, color, mark)
    }
    fn title_text(&mut self, x: i32, font: Font, size: i32, color: u32, text: &str) {
        let Some(reference) = text.chars().next() else {
            return;
        };
        let center = self.title_center(font, reference, size);
        let top = (self.px(BAR) + 1 - center).div_euclid(2);
        // SAFETY: タイトルバーの描画先と書体は Surface が保持する。座標は物理ピクセルで丸める。
        unsafe {
            let units = wide(text);
            SetTextColor(self.dc, rgb(color));
            TextOutW(
                self.dc,
                self.x(x),
                top,
                units.as_ptr(),
                units.len() as i32 - 1,
            );
        }
    }
    fn text(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) {
        let terminal = matches!(font.upright(), Font::Mono | Font::Bold);
        let mut chars = text.chars();
        let first = chars.next();
        let japanese = terminal && first.is_some_and(|c| c as u32 >= 0x2e80);
        let index = if japanese {
            font.upright() as usize + 2
        } else {
            font.upright() as usize
        };
        let mut units = [0u16; 2];
        let longer: Vec<u16>;
        let text: &[u16] = if let Some(ch) = first
            && ch.len_utf8() == text.len()
        {
            ch.encode_utf16(&mut units)
        } else if terminal
            && let (Some(a), Some(b)) = (first, chars.next())
            && chars.as_str().is_empty()
            && a.len_utf16() == 1
            && b.len_utf16() == 1
        {
            // Keep two-unit terminal clusters intact without allocating for each cell.
            units = [a as u16, b as u16];
            &units
        } else {
            longer = text.encode_utf16().collect();
            &longer
        };
        unsafe {
            if !self.select_face(font, index, y) {
                return;
            }
            if font.italic()
                && let [unit] = text
            {
                let mut glyph = 0;
                if GetGlyphIndicesW(self.dc, unit, 1, &mut glyph, GGI_MARK_NONEXISTING_GLYPHS) != 1
                    || matches!(glyph, 0 | 0xffff)
                {
                    SelectObject(self.dc, self.fonts[index]);
                }
            }
            SetTextColor(self.dc, rgb(color));
            // 等幅フォントが持たない記号だけを Segoe UI Symbol で描く。
            // 文字送りはフォントに任せず、元の端末セルの中に収める。
            if terminal
                && matches!(text, [0x2000..=0x2bff] | [0x2000..=0x2bff, 0xfe0e..=0xfe0f])
                && let Some(extent) = self.symbol_extent(font, text[0])
            {
                let bounds = RECT {
                    left: self.x(x),
                    top: self.y(y),
                    right: self.x(x + self.cell.0),
                    bottom: self.y(y + self.cell.1),
                };
                ExtTextOutW(
                    self.dc,
                    bounds.left + (bounds.right - bounds.left - extent.cx) / 2,
                    bounds.top + (bounds.bottom - bounds.top - extent.cy) / 2,
                    ETO_CLIPPED,
                    &bounds,
                    text.as_ptr(),
                    1,
                    null(),
                );
                return;
            }
            let (mut left, mut top) = (self.x(x), self.y(y));
            if terminal {
                // 同じ書体では小文字や句読点も必ず同じベースラインに置く。
                let (origin, advance) = self.text_origin(index, y);
                top = origin;
                if japanese
                    && advance > 0
                    && first.is_some_and(|ch| hayatty_vt::width::char_width(ch) == 2)
                {
                    left = self.wide_left(x, advance);
                }
            }
            TextOutW(self.dc, left, top, text.as_ptr(), text.len() as i32);
        }
    }
}

#[derive(Clone, Copy)]
struct DoubleClick {
    time: u32,
    x: i16,
    y: i16,
}

impl DoubleClick {
    fn followed_by(self, next: Self, timeout: u32, width: i32, height: i32) -> bool {
        next.time.wrapping_sub(self.time) <= timeout
            && i32::from(self.x.abs_diff(next.x)) * 2 <= width
            && i32::from(self.y.abs_diff(next.y)) * 2 <= height
    }
}

struct State {
    app: App,
    native_caret: Option<NativeCaret>,
    double_click: Option<DoubleClick>,
    frames: frames::Frames,
    repaint: repaint::Repaint,
    font_warmup: Option<std::sync::mpsc::SyncSender<()>>,
    resources: RenderResources,
    surrogate: Option<u16>,
    composing: bool,
}
thread_local! {static STATE:RefCell<Option<State>>=const{RefCell::new(None)};}

// Do not hold a mutable reference over a call that could dispatch another message.
fn state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    state(|s| f(&mut s.app))
}
impl State {
    fn update_caret(&mut self, hwnd: HWND) {
        if let Some(caret) = &mut self.native_caret {
            caret.update(hwnd, &self.app, self.resources.field_caret);
        }
    }

    /// 前回の描画から変わった所だけを無効にする。何も変わっていなければ false を返す。
    fn invalidate(&mut self, hwnd: HWND) -> bool {
        self.repaint
            .invalidate(hwnd, &self.app, self.resources.emoji.as_deref_mut())
    }

    /// 操作の後に、変わった所だけを描く。
    fn refresh(&mut self, hwnd: HWND) {
        if self.invalidate(hwnd) {
            // 期限を待っていた出力も、この描画に入った。
            self.frames.cancel(hwnd);
        } else {
            // 描画が来ないので、点滅はここで今の時刻に合わせる。
            self.sync_cursor(hwnd, false);
        }
    }

    fn request_output(&mut self, hwnd: HWND, request: frames::Request) {
        self.frames.request(hwnd, request, || {
            self.repaint
                .invalidate(hwnd, &self.app, self.resources.emoji.as_deref_mut())
        });
        if !self.frames.pending() {
            self.sync_cursor(hwnd, false);
        }
    }

    /// カーソルの点灯と消灯を今の時刻に合わせ、変わったときだけその範囲を無効にする。
    fn sync_cursor(&mut self, hwnd: HWND, timer: bool) {
        let lit = self.app.blink(Instant::now(), timer, |delay| {
            let ms = delay.as_nanos().div_ceil(1_000_000) as u32;
            // SAFETY: the window owns this timer and no callback is retained.
            // Let Windows batch the wake with others within a small part of the phase.
            unsafe { SetCoalescableTimer(hwnd, BLINK_TIMER, ms, None, ms / 16) != 0 }
        });
        let omit = lit == Some(false);
        if self.app.omit_cursor != omit {
            self.app.omit_cursor = omit;
            // 期限を待つ出力があれば、その描画に含める。ここで無効にすると全体を描き直す。
            let now = !self.frames.waiting();
            self.repaint.invalidate_cursor(hwnd, &self.app, now);
        }
    }
}

/// 拡大鏡などに入力位置を伝える。描画と点滅は引き続きアプリが担当する。
#[derive(Default)]
struct NativeCaret {
    size: Option<(i32, i32)>,
    position: Option<(i32, i32)>,
}

impl NativeCaret {
    fn update(&mut self, hwnd: HWND, app: &App, field: Option<(i32, i32)>) {
        let px = |n: i32| (n as f32 * app.display_scale()).round() as i32;
        let grid = app.row_grid();
        let size = (px(app.bar_width), grid.pixels());
        if self.size != Some(size) {
            // SAFETY: the focused window belongs to this UI thread. CreateCaret
            // replaces the previous caret and leaves the new one hidden.
            if unsafe { CreateCaret(hwnd, null_mut(), size.0, size.1) } == 0 {
                return;
            }
            self.size = Some(size);
            self.position = None;
        }
        let position = if let Some((x, y)) = field {
            (px(x), px(y))
        } else {
            let (x, y) = app.cursor_cell();
            (px(x), grid.device(y))
        };
        // SAFETY: client coordinates of the caret owned by this thread.
        if self.position != Some(position) && unsafe { SetCaretPos(position.0, position.1) } != 0 {
            self.position = Some(position);
        }
    }
}

impl Drop for NativeCaret {
    fn drop(&mut self) {
        if self.size.is_some() {
            // SAFETY: the UI thread releases its own caret when focus leaves.
            unsafe { DestroyCaret() };
        }
    }
}

fn system_bar_width() -> i32 {
    let mut width = 0u32;
    // SAFETY: SPI_GETCARETWIDTH writes one DWORD to the supplied buffer.
    if unsafe { SystemParametersInfoW(SPI_GETCARETWIDTH, 0, (&raw mut width).cast(), 0) } == 0 {
        return 2;
    }
    i32::try_from(width).unwrap_or(2).max(2)
}

fn system_contrast_theme() -> Option<crate::theme::Theme> {
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};

    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: The buffer is local, sized for SPI_GETHIGHCONTRAST. No pointer is retained.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        )
    };
    if ok == 0 || contrast.dwFlags & HCF_HIGHCONTRASTON == 0 {
        return None;
    }
    // SAFETY: all four indices are system colors. COLORREF uses BGR byte order.
    let color = |index| rgb(unsafe { GetSysColor(index) });
    Some(crate::theme::Theme::high_contrast(
        color(COLOR_WINDOW),
        color(COLOR_WINDOWTEXT),
        color(COLOR_HIGHLIGHT),
        color(COLOR_HIGHLIGHTTEXT),
    ))
}

// コントロール パネルで選んだ点滅の速さと、点滅をやめるまでの時間。
fn system_caret() -> Caret {
    // SAFETY: neither call takes a window, and the timeout is a local DWORD.
    let (period, timeout) = unsafe {
        let mut ms = 0u32;
        let read =
            SystemParametersInfoW(SPI_GETCARETTIMEOUT, 0, (&mut ms as *mut u32).cast(), 0) != 0;
        (GetCaretBlinkTime(), read.then_some(ms))
    };
    caret(period, timeout)
}

fn caret(period: u32, timeout: Option<u32>) -> Caret {
    Caret {
        period: match period {
            u32::MAX => None, // INFINITE: 点滅しない
            0 => Some(Caret::PERIOD),
            ms => Some(Duration::from_millis(ms.max(100).into())),
        },
        idle: match timeout {
            Some(0) => None, // 止めない
            Some(ms) => Some(Duration::from_millis(ms.into())),
            None => Some(Caret::IDLE),
        },
    }
}

fn update_drag_timer(hwnd: HWND, app: &mut App) {
    let interval = app.drag_scroll_interval();
    if interval.is_some() == app.drag_timer {
        return;
    }
    // The window owns this timer. Repeated mouse motion must not reset its deadline.
    unsafe {
        if let Some(ms) = interval {
            app.drag_timer = SetTimer(hwnd, DRAG_TIMER, ms, None) != 0;
        } else {
            KillTimer(hwnd, DRAG_TIMER);
            app.drag_timer = false;
        }
    }
}

#[derive(Clone, Copy)]
enum ClipboardRequest {
    User,
    Osc52,
}

impl ClipboardRequest {
    fn open(self, hwnd: HWND) -> bool {
        self.try_open(
            // SAFETY: 呼び出し元がこのウィンドウを所有し、成功時だけ閉じる。
            || unsafe { OpenClipboard(hwnd) != 0 },
            std::thread::sleep,
        )
    }

    fn try_open(self, mut open: impl FnMut() -> bool, mut wait: impl FnMut(Duration)) -> bool {
        if open() {
            return true;
        }
        // 端末の出力が連続しても、メッセージループを止めない。
        if matches!(self, Self::Osc52) {
            return false;
        }
        // Windows のタイマーの分解能が約 16 ms でも待つのは最大 3 回。
        for _ in 0..3 {
            wait(Duration::from_millis(5));
            if open() {
                return true;
            }
        }
        false
    }
}

fn copy_text(hwnd: HWND, text: &str) {
    if !text.is_empty() && !put_text(hwnd, text, ClipboardRequest::User) {
        window_error(
            hwnd,
            tr!(
                "コピーできませんでした。もう一度お試しください",
                "Copy failed. Try again."
            ),
        );
    }
}

fn clipboard(hwnd: HWND, copy: bool, part: Option<Part>) {
    if copy {
        if let Some(text) = with_app(|a| match part {
            Some(p) => a.copy_part(p),
            None => a.copy(),
        }) {
            copy_text(hwnd, &text);
        }
        return;
    }
    paste(hwnd);
}

/// 貼り付けるものが無いときだけ、Ctrl + V を端末内のアプリに渡す。
fn paste(hwnd: HWND) -> bool {
    let Ok(text) = read_clipboard(hwnd) else {
        window_error(
            hwnd,
            tr!(
                "貼り付けられませんでした。もう一度お試しください",
                "Paste failed. Try again."
            ),
        );
        return true;
    };
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        paste_text(hwnd, text);
        return true;
    }
    // SAFETY: 形式の有無だけを調べ、クリップボードは開かない。
    let image = unsafe {
        IsClipboardFormatAvailable(CF_DIB) != 0 && IsClipboardFormatAvailable(UNICODE_TEXT) == 0
    };
    // Let the application read the image itself.
    image && with_app(App::paste_image) == Some(true)
}

fn read_clipboard(hwnd: HWND) -> Result<Option<String>, ()> {
    if !ClipboardRequest::User.open(hwnd) {
        return Err(());
    }
    unsafe {
        let mut text = None;
        {
            let mem = GetClipboardData(UNICODE_TEXT);
            if !mem.is_null() {
                let p = GlobalLock(mem).cast::<u16>();
                if !p.is_null() {
                    let buf = std::slice::from_raw_parts(p, GlobalSize(mem) / 2);
                    let end = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
                    text = Some(String::from_utf16_lossy(&buf[..end]));
                    GlobalUnlock(mem);
                }
            }
        }
        let failed = text.is_none() && IsClipboardFormatAvailable(UNICODE_TEXT) != 0;
        CloseClipboard();
        if failed { Err(()) } else { Ok(text) }
    }
}

fn paste_text(hwnd: HWND, text: String) {
    // 確認ダイアログを出す前にクリップボードと元の文字列を解放する。
    if let Some(PasteResult::Confirm(pending)) = with_app(move |a| a.paste(&text)) {
        confirm_paste(hwnd, pending);
    }
}

fn confirm_paste(hwnd: HWND, pending: PendingPaste) {
    // MessageBoxW はメッセージを処理するため、State の借用を解いてから呼び出す。
    // SAFETY: hwnd は呼び出し元のウィンドウで、文字列はダイアログを閉じるまで有効。
    if unsafe {
        MessageBoxW(
            hwnd,
            wide(PendingPaste::WARNING.get()).as_ptr(),
            w!("Hayatty"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        )
    } == IDYES
    {
        with_app(|a| pending.accept(a));
    }
}

fn put_text(hwnd: HWND, text: &str, request: ClipboardRequest) -> bool {
    use crate::clipboard_text::{clipboard_layout, encode_clipboard};
    if text.is_empty() {
        return false;
    }
    let Some(layout) = clipboard_layout(text) else {
        return false;
    };
    // SAFETY: GlobalLock gives exclusive access to this newly allocated, zeroed
    // block. The checked u16 layout fits in isize and the slice expires before
    // GlobalUnlock. Only a successful SetClipboardData transfers ownership.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, layout.size());
        if mem.is_null() {
            return false;
        }
        let p = GlobalLock(mem).cast::<u16>();
        if p.is_null() {
            GlobalFree(mem);
            return false;
        }
        let out = std::slice::from_raw_parts_mut(p, layout.size() / size_of::<u16>());
        let encoded = encode_clipboard(text, out);
        GlobalUnlock(mem);
        if !encoded || !request.open(hwnd) {
            GlobalFree(mem);
            return false;
        }
        let ok = EmptyClipboard() != 0 && !SetClipboardData(UNICODE_TEXT, mem).is_null();
        CloseClipboard();
        if !ok {
            GlobalFree(mem);
        }
        ok
    }
}

fn approve_close(hwnd: HWND, message: &str) -> bool {
    let (question, detail) = message.rsplit_once('\n').unwrap_or((message, ""));
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: IDCANCEL,
            pszButtonText: tr_wide!("キャンセル", "Cancel"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: IDOK,
            pszButtonText: tr_wide!("閉じる", "Close"),
        },
    ];
    app_dialog(hwnd, question, detail, &buttons)
}

/// サインアウト、再起動、シャットダウンを進めてよいか。断るときは、Windows がシャットダウンの画面に
/// 出す理由を登録する。続けるか取り消すかは、その画面で利用者が選ぶ。
fn approve_session_end(hwnd: HWND, flags: u32) -> bool {
    // 断れない終了と、アプリの更新のための終了は止めない。
    if flags & (ENDSESSION_CRITICAL | ENDSESSION_CLOSEAPP) != 0 || !confirm_close() {
        return true;
    }
    let reason = tr_wide!(
        "続けると、すべてのワークスペースを閉じ、実行中のプロセスを終了します。",
        "Continuing closes all workspaces and ends running processes."
    );
    // SAFETY: ウィンドウを作ったスレッドで呼ぶ。文字列は静的である。登録に失敗しても断れる。
    unsafe { ShutdownBlockReasonCreate(hwnd, reason) };
    false
}

fn app_dialog(hwnd: HWND, heading: &str, detail: &str, buttons: &[TASKDIALOG_BUTTON]) -> bool {
    use windows_sys::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_POSITION_RELATIVE_TO_WINDOW, TaskDialogIndirect,
    };

    let heading = wide(heading);
    let detail = wide(detail);
    let mut choice = IDCANCEL;
    // SAFETY: the strings and buttons outlive the modal call. The icon is a
    // resource ID in the running executable, loaded by Common Controls v6.
    unsafe {
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: hwnd,
            hInstance: GetModuleHandleW(null()),
            dwFlags: TDF_POSITION_RELATIVE_TO_WINDOW | TDF_ALLOW_DIALOG_CANCELLATION,
            pszWindowTitle: w!("Hayatty"),
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: std::ptr::without_provenance(APP_ICON),
            },
            pszMainInstruction: heading.as_ptr(),
            pszContent: detail.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: IDOK,
            // Leave room for the Japanese description beside the icon (dialog units).
            cxWidth: 210,
            ..Default::default()
        };
        TaskDialogIndirect(&config, &mut choice, null_mut(), null_mut()) == S_OK && choice == IDOK
    }
}

fn minimum_window(dpi: f32) -> POINT {
    POINT {
        x: (580.0 * dpi) as i32,
        y: (390.0 * dpi) as i32,
    }
}

fn resize_grid(hwnd: HWND, cols: i32, rows: i32) -> Result<(), &'static str> {
    let error = tr!("サイズを変更できません", "Cannot resize window");
    // SAFETY: this runs on the window thread, with no App borrow across window messages.
    unsafe {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut frame = RECT::default();
        let mut client = RECT::default();
        if GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        ) == 0
            || GetWindowRect(hwnd, &mut frame) == 0
            || GetClientRect(hwnd, &mut client) == 0
        {
            return Err(error);
        }
        let area = monitor.rcWork;
        let dpi = scale(hwnd);
        let maximized = IsZoomed(hwnd) != 0;
        let border_x = frame.right - frame.left - client.right;
        // WM_NCCALCSIZE only reserves the top frame while maximized.
        let border_y = frame.bottom
            - frame.top
            - client.bottom
            - if maximized {
                let dpi = GetDpiForWindow(hwnd);
                GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
            } else {
                0
            };
        let logical = |pixels: i32| (pixels as f32 / dpi).floor() as i32;
        let min = minimum_window(dpi);
        let minimum = (logical(min.x - border_x), logical(min.y - border_y));
        let maximum = (
            logical(area.right - area.left - border_x),
            logical(area.bottom - area.top - border_y),
        );
        let (width, height) =
            with_app(|a| a.grid_window_size(cols, rows, minimum, maximum)).ok_or(error)??;
        // WM_SIZE truncates to logical units. Round up so a fractional DPI cannot lose a cell.
        let width = ((width as f32 * dpi).ceil() as i32 + border_x).max(min.x);
        let height = ((height as f32 * dpi).ceil() as i32 + border_y).max(min.y);
        if maximized {
            ShowWindow(hwnd, SW_RESTORE);
            if GetWindowRect(hwnd, &mut frame) == 0 {
                return Err(error);
            }
        }
        let x = frame.left.min(area.right - width).max(area.left);
        let y = frame.top.min(area.bottom - height).max(area.top);
        if SetWindowPos(
            hwnd,
            null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) == 0
        {
            return Err(error);
        }
    }
    Ok(())
}

fn open_link(hwnd: HWND, destination: Destination) {
    let Some(destination) = destination.checked() else {
        window_error(
            hwnd,
            tr!(
                "実行ファイル、またはアクセスできないリンク先です。",
                "Executable or inaccessible link target."
            ),
        );
        return;
    };
    // SAFETY: both strings remain alive for the synchronous call. The target is
    // passed as a document, never as command-line parameters.
    unsafe {
        if let Destination::File(path) = &destination
            && MessageBoxW(
                hwnd,
                wide(&tr_format!(
                    "既定のアプリでファイルを開きますか？\n\n{path}",
                    "Open this file with the default app?\n\n{path}"
                ))
                .as_ptr(),
                w!("Hayatty"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            ) != IDYES
        {
            return;
        }
        if ShellExecuteW(
            hwnd,
            w!("open"),
            wide(destination.preview()).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            <= 32
        {
            window_error(
                hwnd,
                tr!("リンク先を開けませんでした。", "Could not open the link."),
            );
        }
    }
}

#[path = "windows/main_menu.rs"]
mod main_menu;
#[path = "windows/settings.rs"]
mod settings;

fn act(hwnd: HWND, action: Action) {
    unsafe {
        match action {
            Action::Resize(cols, rows) => {
                let result = resize_grid(hwnd, cols, rows);
                with_app(|a| a.grid_resized(result));
            }
            Action::ConfirmClose(request) => {
                let Some(msg) = with_app(|a| a.question(request)) else {
                    return;
                };
                if (!request.needs_confirmation() || approve_close(hwnd, &msg))
                    && with_app(|a| a.apply_close(request)) == Some(true)
                {
                    DestroyWindow(hwnd);
                }
            }
            Action::Copy(part) => clipboard(hwnd, true, Some(part)),
            Action::CopyText(text) => copy_text(hwnd, &text),
            Action::Paste => clipboard(hwnd, false, None),
            Action::CopyMcp(button) => {
                let text = with_app(|a| a.mcp_copy(button)).flatten();
                let ok = text.is_some_and(|value| put_text(hwnd, &value, ClipboardRequest::User));
                with_app(|a| a.mcp_copied(button, ok));
            }
            Action::About => {
                let ok = TASKDIALOG_BUTTON {
                    nButtonID: IDOK,
                    pszButtonText: w!("OK"),
                };
                app_dialog(hwnd, "Hayatty", &crate::version_label(), &[ok]);
            }
            Action::Settings => {
                with_app(App::open_settings);
            }
            Action::Window(which) => match which {
                Target::MainMenu(menu) => main_menu::show(hwnd, menu),
                Target::Minimize => {
                    ShowWindow(hwnd, SW_MINIMIZE);
                }
                Target::Maximize => {
                    ShowWindow(
                        hwnd,
                        if IsZoomed(hwnd) != 0 {
                            SW_RESTORE
                        } else {
                            SW_MAXIMIZE
                        },
                    );
                }
                Target::Quit => {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                _ => {}
            },
            Action::Associate(i, on) => {
                let msg = if on {
                    tr_wide!(
                        "エクスプローラーで .bat と .cmd をダブルクリックしたとき、Hayatty で実行して結果を残します。現在のユーザーに適用しますか？",
                        "Run .bat and .cmd files in Hayatty on double-click in Explorer and keep their output for the current user?"
                    )
                } else {
                    tr_wide!(
                        "Hayatty の関連付けを解除しますか？",
                        "Remove Hayatty file associations?"
                    )
                };
                if MessageBoxW(
                    hwnd,
                    msg,
                    w!("Hayatty"),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                ) == IDYES
                {
                    if let Err(e) = associations::set(on) {
                        window_error(hwnd, &e.to_string());
                    }
                    with_app(|a| {
                        if let Some(value) = a.options.get_mut(i) {
                            *value = associations::enabled();
                        }
                    });
                }
            }
            Action::None => {}
        }
    }
}
// モーダルの操作は TranslateMessage より先に処理し、Enter や空白を
// WM_CHAR として端末へ渡さない。lParam のビット 30 は押し続けているキーを示す。
fn dispatch_key(msg: &MSG, repaint: &mut bool) -> bool {
    tab_tooltip::track(msg.hwnd, None);
    let k = msg.wParam as u16;
    if matches!(k, VK_PROCESSKEY | VK_PACKET) || state(|s| s.composing) == Some(true) {
        return false;
    }
    let repeat = msg.lParam & (1 << 30) != 0;
    if k == VK_ESCAPE
        || with_app(|a| a.overlay_active(matches!(k, VK_RETURN | VK_SPACE), repeat)) != Some(true)
    {
        return dispatch_app_key(msg, repaint);
    }
    let down = |v: u16| unsafe { GetKeyState(v as i32) < 0 };
    if down(VK_MENU) {
        return k != VK_F4;
    }
    if down(VK_CONTROL) {
        if k == VK_V && with_app(|a| a.grid_picker.is_some()) == Some(true) {
            clipboard(msg.hwnd, false, None);
        }
        return true;
    }
    if matches!(k, VK_BACK | VK_DELETE | VK_0..=VK_9 | VK_NUMPAD0..=VK_NUMPAD9) {
        with_app(|a| {
            if a.grid_picker.is_some() {
                let byte = match k {
                    VK_0..=VK_9 => b'0' + (k - VK_0) as u8,
                    VK_NUMPAD0..=VK_NUMPAD9 => b'0' + (k - VK_NUMPAD0) as u8,
                    _ => 8,
                };
                a.write([byte]);
            }
        });
        return true;
    }
    let input = match k {
        VK_TAB => OverlayKey::Tab {
            reverse: down(VK_SHIFT),
        },
        VK_RETURN | VK_SPACE => OverlayKey::Activate,
        VK_UP => OverlayKey::Scroll(1),
        VK_DOWN => OverlayKey::Scroll(-1),
        VK_PRIOR => OverlayKey::Page(1),
        VK_NEXT => OverlayKey::Page(-1),
        VK_HOME => OverlayKey::Home,
        VK_END => OverlayKey::End,
        _ => return true,
    };
    if let Some(action) = with_app(|a| a.overlay_key(input, repeat)) {
        act(msg.hwnd, action);
    }
    true
}

// 物理位置から US 配列を推定しない。Ctrl / Alt だけを外して現在の配列で読む。
fn shortcut_character(k: u16, shift: bool) -> Option<char> {
    let mut keys = [0u8; 256];
    keys[VK_SHIFT as usize] = if shift { 0x80 } else { 0 };
    let mut text = [0; 4];
    // SAFETY: 256 バイトのキー配列と書き込み先の長さを渡す。フラグ 4 は
    // TranslateMessage が必要とするデッドキーの状態を変更しない。
    let n = unsafe {
        let scan = MapVirtualKeyW(k.into(), MAPVK_VK_TO_VSC);
        ToUnicode(
            k.into(),
            scan,
            keys.as_ptr(),
            text.as_mut_ptr(),
            text.len() as i32,
            4,
        )
    };
    let ch = char::from_u32(text[0].into())?;
    (n == 1 && (ch.is_ascii_graphic() || ch == ' ' || ch == '¥')).then_some(ch)
}

fn special_key(k: u16, extended: bool) -> Option<TerminalKey> {
    use TerminalKey::*;
    Some(match k {
        VK_RETURN if extended => Keypad(b'\r'),
        VK_RETURN => Enter,
        VK_BACK => Backspace,
        VK_ESCAPE => Escape,
        VK_TAB => Tab,
        VK_INSERT => Insert,
        VK_DELETE => Delete,
        VK_PRIOR => PageUp,
        VK_NEXT => PageDown,
        VK_F1..=VK_F24 => Function((k - VK_F1 + 1) as u8),
        VK_NUMPAD0..=VK_NUMPAD9 => Keypad(b'0' + (k - VK_NUMPAD0) as u8),
        VK_DIVIDE => Keypad(b'/'),
        VK_MULTIPLY => Keypad(b'*'),
        VK_SUBTRACT => Keypad(b'-'),
        VK_ADD => Keypad(b'+'),
        VK_DECIMAL => Keypad(b'.'),
        VK_SEPARATOR => Keypad(b','),
        _ => return None,
    })
}

fn shortcut_key(k: u16, mods: KeyModifiers) -> shortcuts::Chord {
    use shortcuts::*;
    let code = match k {
        VK_0..=VK_9 | VK_A..=VK_Z => k as u8,
        VK_OEM_COMMA => b',',
        VK_OEM_PERIOD => b'.',
        VK_OEM_4 => b'[',
        VK_OEM_6 => b']',
        VK_OEM_MINUS => b'-',
        VK_OEM_PLUS => b'=',
        VK_OEM_2 => b'/',
        VK_OEM_1 => b';',
        VK_PRIOR => PGUP,
        VK_NEXT => PGDN,
        VK_LEFT => LEFT,
        VK_RIGHT => RIGHT,
        VK_UP => UP,
        VK_DOWN => DOWN,
        VK_TAB => TAB,
        VK_BACK => BACKSPACE,
        VK_DELETE => DELETE,
        VK_RETURN => ENTER,
        VK_ESCAPE => ESC,
        _ => 0,
    };
    Chord::from_event(code, mods.ctrl, mods.alt, mods.shift, false)
}

/// 端末で押した Ctrl + V を貼り付けとして扱うなら、押し始めかどうかを返す。`None` なら
/// 通常のキーとしてアプリに渡す。
fn ctrl_v_paste(
    msg: &MSG,
    mods: KeyModifiers,
    down: impl Fn(u16) -> bool,
    enabled: bool,
) -> Option<bool> {
    if msg.message != WM_KEYDOWN
        || msg.wParam != usize::from(VK_V)
        || !mods.ctrl
        || mods.shift
        || mods.alt
        || down(VK_LWIN)
        || down(VK_RWIN)
    {
        return None;
    }
    let first = msg.lParam & (1 << 30) == 0;
    // Win+V の履歴から届いたかを V のスキャンコード（ビット 16〜23）で推定する。
    // 他の合成入力でも 0 になり得るため、設定がオフなら初回の押下に限る。
    let history = first && (msg.lParam >> 16) & 0xff == 0;
    (enabled || history).then_some(first)
}

fn dispatch_app_key(msg: &MSG, repaint: &mut bool) -> bool {
    let hwnd = msg.hwnd;
    let k = msg.wParam as u16;
    let down = |v: u16| unsafe { GetKeyState(v as i32) < 0 };
    let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
    // AltGr は Ctrl + 右 Alt に見える。文字変換と OS の予約キーは Windows に任せる。
    if (ctrl && down(VK_RMENU))
        || (alt && !ctrl && matches!(k, VK_F4 | VK_SPACE | VK_TAB | VK_NUMPAD0..=VK_NUMPAD9))
    {
        return false;
    }
    let mods = KeyModifiers { shift, alt, ctrl };
    let chord = shortcut_key(k, mods);
    let repeat = msg.lParam & (1 << 30) != 0;
    if (ctrl || shift || alt) && (down(VK_LWIN) || down(VK_RWIN)) {
        return false;
    }
    if with_app(|a| {
        a.settings
            && a.shortcuts.recording
            && !matches!(k, VK_CONTROL | VK_SHIFT | VK_MENU)
            && a.shortcut_editor(chord, repeat)
    }) == Some(true)
    {
        return true;
    }
    if k == VK_ESCAPE
        && with_app(|a| {
            let handled = a.escape();
            update_drag_timer(hwnd, a);
            handled
        }) == Some(true)
    {
        return true;
    }
    if with_app(|a| a.rename.is_some()) == Some(true) {
        if ctrl && matches!(k, VK_V | VK_C) {
            clipboard(hwnd, k == VK_C, None);
            return true;
        }
        return with_app(|a| {
            if let Some(edit) = a.rename.as_mut()
                && let Some(p) = edit.picker.as_mut()
            {
                a.hover = Target::None;
                match k {
                    VK_RETURN => edit.pick(None),
                    VK_TAB => p.category(shift),
                    VK_LEFT => p.step(-1, 0),
                    VK_RIGHT => p.step(1, 0),
                    VK_UP => p.step(0, -1),
                    VK_DOWN => p.step(0, 1),
                    VK_PRIOR => p.page(true),
                    VK_NEXT => p.page(false),
                    VK_BACK | VK_DELETE => p.input("\x08"),
                    _ => return ctrl || alt,
                }
                return true;
            }
            match k {
                VK_RETURN => a.finish_rename(true),
                VK_TAB => a.rename.as_mut().unwrap().switch(),
                VK_SPACE
                    if !ctrl
                        && !alt
                        && a.rename
                            .as_ref()
                            .is_some_and(crate::rename::Editor::icon_field_active) =>
                {
                    a.rename.as_mut().unwrap().open_picker();
                    a.hover = Target::None;
                    a.marked.clear();
                }
                VK_A if ctrl => a.rename.as_mut().unwrap().selected = true,
                VK_DELETE | VK_BACK => {
                    a.write(b"\x08");
                }
                _ => return ctrl || alt,
            }
            true
        })
        .unwrap_or(false);
    }
    if with_app(|a| a.settings) == Some(true) {
        if with_app(|a| a.shortcuts.lookup(chord)) == Some(Some(shortcuts::SETTINGS)) && !repeat {
            with_app(App::open_settings);
        } else if with_app(|a| a.font.menu.is_some()) == Some(true) {
            if ctrl && k == VK_V {
                clipboard(hwnd, false, None);
            } else {
                return with_app(|a| {
                    match k {
                        VK_RETURN => a.confirm_font(),
                        VK_UP => a.step_font(-1),
                        VK_DOWN => a.step_font(1),
                        VK_BACK | VK_DELETE => {
                            a.write(b"\x08");
                        }
                        _ => return ctrl || alt,
                    }
                    true
                })
                .unwrap_or(false);
            }
        } else if ctrl && matches!(k, VK_V | VK_C) && with_app(|a| a.editor.is_some()) == Some(true)
        {
            clipboard(hwnd, k == VK_C, None);
        } else if let Some(action) = with_app(|a| {
            if a.editor.is_some() {
                match k {
                    VK_BACK | VK_DELETE => {
                        a.write(b"\x08");
                    }
                    VK_A if ctrl => a.edit_color(Control::Hex, 0),
                    VK_NUMPAD0..=VK_NUMPAD9 => {
                        a.write([b'0' + (k - VK_NUMPAD0) as u8]);
                    }
                    _ if !ctrl && !alt && (k as u8).is_ascii_hexdigit() => {
                        a.write([k as u8]);
                    }
                    _ => return settings::navigate(a, k, mods, repeat),
                }
                a.settings_focus = None;
                return Action::None;
            }
            settings::navigate(a, k, mods, repeat)
        }) {
            act(hwnd, action);
        }
        return true;
    }
    if (ctrl || alt)
        && let Some(action) = with_app(|a| {
            let op = a.shortcuts.lookup(chord)?;
            if matches!(op, shortcuts::Op::Block(_)) && a.tab().term.alternate_screen() {
                return None;
            }
            let result = a.run_shortcut(op, repeat);
            update_drag_timer(hwnd, a);
            Some(result)
        })
        .flatten()
    {
        act(hwnd, action);
        return true;
    }
    if ctrl
        && !alt
        && !shift
        && matches!(k, VK_C | VK_V)
        && with_app(|a| a.filtering() || a.searching()) == Some(true)
    {
        clipboard(hwnd, k == VK_C, None);
        *repaint = state(|s| s.refresh(hwnd)).is_none();
        return true;
    }
    let enabled = with_app(|a| a.paste_ctrl_v) == Some(true);
    if let Some(first) = ctrl_v_paste(msg, mods, down, enabled)
        // 押し続けた分は重ねて貼り付けず、アプリにも渡さない。貼り付けるものが
        // 無ければ、Ctrl + V を自分で処理するアプリに任せる。
        && (!first || paste(hwnd))
    {
        *repaint = state(|s| s.refresh(hwnd)).is_none();
        return true;
    }
    // 変わった所だけを描けば済む操作。
    let mut partial = false;
    let action = with_app(|a| {
        match k {
            VK_PRIOR | VK_NEXT if a.filtering() => {
                a.navigate(if k == VK_PRIOR { 'P' } else { 'N' });
            }
            VK_PRIOR | VK_NEXT if shift && !ctrl && !alt && !a.tab().term.alternate_screen() => {
                a.scroll(
                    false,
                    a.size().1 as i32 * if k == VK_PRIOR { 1 } else { -1 },
                );
                partial = true;
            }
            VK_UP | VK_DOWN | VK_RIGHT | VK_LEFT | VK_HOME | VK_END => {
                let code = match k {
                    VK_UP => 'A',
                    VK_DOWN => 'B',
                    VK_RIGHT => 'C',
                    VK_LEFT => 'D',
                    VK_HOME => 'H',
                    _ => 'F',
                };
                if a.navigate(code) {
                    return Some(Action::None);
                }
                *repaint = a.send_key(TerminalKey::Cursor(code), mods);
                partial = *repaint;
            }
            // Backspace も TranslateMessage に任せない。WM_CHAR には 0x08 が入り、ConPTY は
            // それを Ctrl + Backspace と解釈する。
            _ => {
                let term = &a.tab().term;
                // テンキーの Enter は VK_RETURN と同じ値で届く。拡張キービットで区別する。
                let extended = msg.lParam & (1 << 24) != 0;
                let key = if let Some(special) = special_key(k, extended) {
                    if a.keypad_via_text(special, mods) {
                        return None;
                    }
                    special
                } else if ctrl || alt {
                    TerminalKey::Character(shortcut_character(
                        k,
                        shift && !term.disambiguate_keys(),
                    )?)
                } else {
                    return None;
                };
                *repaint = a.send_key(key, mods);
                partial = *repaint;
            }
        }
        Some(Action::None)
    })
    .flatten();
    if let Some(action) = action {
        if partial {
            *repaint = state(|s| s.refresh(hwnd)).is_none();
        }
        act(hwnd, action);
        true
    } else {
        false
    }
}

// Client pixels to the logical position that hit testing expects.
fn logical(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let dpi = scale(hwnd);
    let plain = |n: i32| (n as f32 / dpi) as i32;
    with_app(|a| a.pointer(x, y)).unwrap_or_else(|| (plain(x), plain(y)))
}
fn position(hwnd: HWND, l: LPARAM) -> Pointer {
    let device = (l as i16 as i32, (l >> 16) as i16 as i32);
    Pointer {
        logical: logical(hwnd, device.0, device.1),
        device,
    }
}
fn mouse_position(hwnd: HWND, screen: LPARAM) -> Pointer {
    let mut point = POINT {
        x: screen as i16 as i32,
        y: (screen >> 16) as i16 as i32,
    };
    if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
        return Pointer {
            logical: (-1, -1),
            device: (-1, -1),
        };
    }
    Pointer {
        logical: logical(hwnd, point.x, point.y),
        device: (point.x, point.y),
    }
}
fn wheel_delta(msg: u32, w: WPARAM) -> (f64, f64) {
    let steps = f64::from((w >> 16) as i16) / 120.0;
    if msg == WM_MOUSEHWHEEL {
        // Win32 sends positive values for right, terminal button 66 is left.
        (-steps, 0.0)
    } else {
        (0.0, steps)
    }
}
fn mouse_modifiers(w: WPARAM) -> MouseModifiers {
    MouseModifiers {
        local: w & 4 != 0,   // MK_SHIFT
        control: w & 8 != 0, // MK_CONTROL
        alt: unsafe { GetKeyState(VK_MENU as i32) } < 0,
    }
}
fn mouse_button(msg: u32) -> MouseButton {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => MouseButton::Left,
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => MouseButton::Right,
        _ => MouseButton::Middle,
    }
}
/// フィルタは端末のセルに描く。検索・名前の変更・書体選択の入力欄は UI 本文と同じ。
fn composition_font(app: &App) -> LOGFONTW {
    let fonts = &app.font;
    let (target, size) = if app.searching() || app.rename.is_some() || fonts.menu.is_some() {
        (FontTarget::Ui, fonts.size)
    } else {
        (FontTarget::Japanese, fonts.terminal_size)
    };
    let mut font = LOGFONTW {
        lfHeight: GdiFonts::height(app.display_scale(), size),
        lfWeight: 400,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    let face = wide(fonts.name(target));
    // 終端まで収まらない名前は途中で切らず、書体の選択を OS に任せる。
    if let Some(dest) = font.lfFaceName.get_mut(..face.len()) {
        dest.copy_from_slice(&face);
    }
    font
}

fn ime(hwnd: HWND) {
    let Some(((x, y), d, font)) = state(|s| {
        let at = s.resources.field_caret.unwrap_or_else(|| s.app.cursor());
        (at, s.app.display_scale(), composition_font(&s.app))
    }) else {
        return;
    };
    // SAFETY: the window owns this input context. Both descriptors are valid
    // through the calls, and no State borrow spans the IME notifications.
    unsafe {
        let h = ImmGetContext(hwnd);
        if !h.is_null() {
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT {
                    x: (x as f32 * d).round() as i32,
                    y: (y as f32 * d).round() as i32,
                },
                ..Default::default()
            };
            ImmSetCompositionFontW(h, &font);
            ImmSetCompositionWindow(h, &form);
            ImmReleaseContext(hwnd, h);
        }
    }
}

// The diagonal grip extends farther along both axes than a straight edge.
// At (w - 14, h - 3), for example, the user is still grabbing the corner.
fn resize_edge(x: i32, y: i32, w: i32, h: i32, dpi: f32) -> Option<u32> {
    let edge = (8.0 * dpi).round() as i32;
    let corner = (18.0 * dpi).round() as i32;
    let (right, bottom) = (w - 1 - x, h - 1 - y);
    if x.min(right) < corner && y.min(bottom) < corner {
        return Some(match (x < right, y < bottom) {
            (true, true) => HTTOPLEFT,
            (false, true) => HTTOPRIGHT,
            (true, false) => HTBOTTOMLEFT,
            (false, false) => HTBOTTOMRIGHT,
        });
    }
    if x.min(right) < edge {
        Some(if x < right { HTLEFT } else { HTRIGHT })
    } else if y.min(bottom) < edge {
        Some(if y < bottom { HTTOP } else { HTBOTTOM })
    } else {
        None
    }
}

fn resize_cursor(hit: u32) -> Option<windows_sys::core::PCWSTR> {
    Some(match hit {
        HTTOPLEFT | HTBOTTOMRIGHT => IDC_SIZENWSE,
        HTTOPRIGHT | HTBOTTOMLEFT => IDC_SIZENESW,
        HTTOP | HTBOTTOM => IDC_SIZENS,
        HTLEFT | HTRIGHT => IDC_SIZEWE,
        _ => return None,
    })
}

// SAFETY: files is the live HDROP supplied with WM_DROPFILES.
unsafe fn dropped_paths(files: HDROP) -> Option<DroppedPaths> {
    let count = unsafe { DragQueryFileW(files, u32::MAX, null_mut(), 0) };
    let mut buffer = Vec::new();
    DroppedPaths::read(count as usize, |index| {
        let index = index as u32;
        let len = unsafe { DragQueryFileW(files, index, null_mut(), 0) };
        if !(1..=32767).contains(&len) {
            return None;
        }
        buffer.resize(len as usize + 1, 0);
        if unsafe { DragQueryFileW(files, index, buffer.as_mut_ptr(), len + 1) } != len {
            return None;
        }
        String::from_utf16(&buffer[..len as usize]).ok()
    })
}

/// 最大化していても、元に戻したときの大きさを保存する。
fn startup_size((width, height): (i32, i32), dpi: f32, screen: (i32, i32)) -> (i32, i32) {
    (
        ((width as f32 * dpi).round() as i32).min(screen.0 - 50),
        ((height as f32 * dpi).round() as i32).min(screen.1 - 70),
    )
}

fn save_window_size(hwnd: HWND) {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: 大きさを入れた構造体に書き込ませるだけである。
    if unsafe { GetWindowPlacement(hwnd, &mut placement) } != 0 {
        let r = placement.rcNormalPosition;
        let dpi = scale(hwnd);
        crate::session::save_size(
            ((r.right - r.left) as f32 / dpi).round() as i32,
            ((r.bottom - r.top) as f32 / dpi).round() as i32,
        );
    }
}

// SAFETY: called by Windows on the event-loop thread. Message-specific structures
// are valid until this procedure returns.
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if matches!(
            msg,
            WM_MOUSELEAVE
                | WM_KILLFOCUS
                | WM_SIZE
                | WM_MOVE
                | WM_DESTROY
                | WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        ) {
            tab_tooltip::track(hwnd, None);
        }
        match msg {
            WM_GETOBJECT => return accessibility::object(hwnd, w, l),
            accessibility::TAB_CHANGED => {
                accessibility::notify(hwnd);
                return 0;
            }
            WM_DROPFILES => {
                let files = w as HDROP;
                if files.is_null() {
                    return 0;
                }
                let mut point = POINT::default();
                if DragQueryPoint(files, &mut point) != 0 {
                    let dpi = scale(hwnd);
                    let x = (point.x as f32 / dpi) as i32;
                    let y = (point.y as f32 / dpi) as i32;
                    let target =
                        state(|s| FileDropTarget::at(&s.app, x, y).filter(|_| !s.composing))
                            .flatten();
                    if let Some(target) = target
                        && let Some(paths) = dropped_paths(files)
                        && state(|s| !s.composing && target.paste(&mut s.app, paths)) == Some(true)
                    {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                DragFinish(files);
                return 0;
            }
            WM_COPYDATA => {
                if l == 0 {
                    return 0;
                }
                let packet = &*(l as *const COPYDATASTRUCT);
                if packet.dwData != OPEN_FOLDER
                    || packet.lpData.is_null()
                    || !(2..=65534).contains(&packet.cbData)
                    || !packet.cbData.is_multiple_of(2)
                {
                    return 0;
                }
                // The sender supplies only an absolute folder, never a batch path or arguments.
                use std::os::windows::ffi::OsStringExt;
                let units = std::slice::from_raw_parts(
                    packet.lpData.cast::<u16>(),
                    packet.cbData as usize / 2,
                );
                let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(units));
                if !path.is_absolute() || units.contains(&0) {
                    return 0;
                }
                let Ok(launch) = Launch::directory(path) else {
                    return 0;
                };
                if with_app(|a| a.reopen(launch)).is_none() {
                    return 0;
                }
                activate_folder_window(hwnd);
                InvalidateRect(hwnd, null(), 0);
                return 1;
            }
            WM_NCCALCSIZE if w != 0 => {
                let rect = &mut *(l as *mut RECT);
                let top = rect.top;
                DefWindowProcW(hwnd, msg, w, l);
                rect.top = top
                    + if IsZoomed(hwnd) != 0 {
                        GetSystemMetricsForDpi(SM_CYSIZEFRAME, GetDpiForWindow(hwnd))
                            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, GetDpiForWindow(hwnd))
                    } else {
                        0
                    };
                return 0;
            }
            // 内側の形は WM_MOUSEMOVE が決める。ドラッグ中もクラスの矢印に戻さない。
            WM_SETCURSOR if w == hwnd as usize && (l & 0xffff) as u32 == HTCLIENT => return 1,
            WM_SETCURSOR if w == hwnd as usize && IsZoomed(hwnd) == 0 => {
                if let Some(cursor) = resize_cursor((l & 0xffff) as u32) {
                    SetCursor(LoadCursorW(null_mut(), cursor));
                    return 1;
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_NCHITTEST => {
                let native = DefWindowProcW(hwnd, msg, w, l);
                let mut pt = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut pt);
                let d = scale(hwnd);
                if IsZoomed(hwnd) == 0 {
                    let mut rc = RECT::default();
                    GetClientRect(hwnd, &mut rc);
                    if let Some(edge) = resize_edge(pt.x, pt.y, rc.right, rc.bottom, d) {
                        return edge as isize;
                    }
                }
                if pt.y >= 0 && pt.y < (BAR as f32 * d) as i32 {
                    let target =
                        with_app(|a| a.hit((pt.x as f32 / d) as i32, (pt.y as f32 / d) as i32));
                    return if target == Some(Target::Caption) {
                        HTCAPTION as isize
                    } else {
                        HTCLIENT as isize
                    };
                }
                return native;
            }
            WM_CLOSE => {
                if !confirm_close()
                    || approve_close(
                        hwnd,
                        tr!(
                            "このウィンドウを閉じますか？\nすべてのワークスペースを閉じ、実行中のプロセスを終了します。",
                            "Close this window?\nThis closes all workspaces and ends running processes."
                        ),
                    )
                {
                    DestroyWindow(hwnd);
                }
                return 0;
            }
            // すぐ答えることになっているので、ここでは画面を出さない。
            WM_QUERYENDSESSION => return isize::from(approve_session_end(hwnd, l as u32)),
            // サインアウト、再起動、アプリの更新では、戻った後にいつ終わらされるか分からない。
            // WM_DESTROY もメッセージループの後の保存も届かないので、ここで保存する。
            WM_ENDSESSION => {
                if w != 0 {
                    save_window_size(hwnd);
                    // 終わる途中なので、失敗しても知らせない。
                    with_app(|app| crate::session::save(app));
                } else {
                    ShutdownBlockReasonDestroy(hwnd);
                }
                return 0;
            }
            WM_DESTROY => {
                state(|s| s.native_caret = None);
                accessibility::disconnect(hwnd);
                save_window_size(hwnd);
                PostQuitMessage(0);
                return 0;
            }
            // Alt を離すと、OS は選ぶ項目の無いメニューの操作待ちに入り、次のキーを受け取って
            // しまう。Alt + Space では l に空白が入るので、システムメニューは開く。
            WM_SYSCOMMAND if w & 0xfff0 == SC_KEYMENU as usize && l == 0 => return 0,
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                if state(|s| {
                    #[cfg(feature = "measure-ui")]
                    let begin = Instant::now();
                    if !s.frames.pending()
                        && s.repaint.paint_cursor(hwnd, &mut s.app, &mut s.resources)
                    {
                        #[cfg(feature = "measure-ui")]
                        crate::measure::blinked();
                        return;
                    }
                    if s.frames.waiting() || !s.repaint.scheduled() {
                        // 描き終えると、いまの状態をすべて描いたことになる。待っている出力や、
                        // OS から頼まれた範囲の外で変わった所も、更新範囲に入れる。
                        s.invalidate(hwnd);
                    }
                    s.frames.painting(hwnd);
                    s.sync_cursor(hwnd, false);
                    s.repaint.paint(hwnd, &mut s.app, &mut s.resources);
                    s.update_caret(hwnd);
                    if s.font_warmup.is_some() && s.resources.fonts.is_some() {
                        s.font_warmup = None;
                    }
                    s.frames.painted(Instant::now());
                    #[cfg(feature = "measure-ui")]
                    crate::measure::drag::painted(hwnd, &s.app);
                    #[cfg(feature = "measure-ui")]
                    crate::measure::painted(begin, &s.app);
                })
                .is_some()
                {
                    return 0;
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_FONTCHANGE => {
                crate::emoji::font::changed();
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_SETTINGCHANGE => {
                let theme = system_contrast_theme();
                if with_app(|app| app.set_contrast_theme(theme)) == Some(true) {
                    InvalidateRect(hwnd, null(), 0);
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(l as *mut MINMAXINFO);
                info.ptMinTrackSize = minimum_window(scale(hwnd));
                return 0;
            }
            WM_DPICHANGED => {
                // 移動先でウィンドウの大きさが変わらず、WM_SIZE が来ない場合もある。
                with_app(|a| a.set_display_scale((w as u16).max(96) as f32 / 96.0));
                let rect = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            WM_SIZING => {
                // WM_ENTERSIZEMOVE は移動だけでも届く。辺を動かしたときに限る。
                with_app(App::begin_live_resize);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_DISPLAYCHANGE | WM_EXITSIZEMOVE | WM_MOVE => {
                state(|s| {
                    if msg == WM_EXITSIZEMOVE {
                        s.app.end_live_resize();
                    }
                    s.frames.display_changed(hwnd, msg == WM_DISPLAYCHANGE);
                });
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_SIZE => {
                if w as u32 == SIZE_MINIMIZED {
                    state(|s| {
                        s.frames.reset(hwnd);
                        s.repaint.release(hwnd, &mut s.resources);
                        s.app.change_visibility(false);
                    });
                    return 0;
                }
                let dpi = scale(hwnd);
                let x = (l as u16 as f32 / dpi) as i32;
                let y = ((l >> 16) as u16 as f32 / dpi) as i32;
                with_app(|a| {
                    a.set_display_scale(dpi);
                    a.maximized = IsZoomed(hwnd) != 0;
                    a.resize(x, y);
                    a.change_visibility(true);
                });
            }
            WM_MOUSEACTIVATE if (l & 0xffff) as u32 == HTCLIENT => {
                let pointer = mouse_position(hwnd, GetMessagePos() as LPARAM);
                if with_app(|a| a.mouse_activation_click(pointer)) == Some(true) {
                    return MA_ACTIVATEANDEAT as isize;
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_MOUSELEAVE => {
                state(|s| {
                    if s.app.update_hover(Target::None, 0, 0) {
                        s.request_output(hwnd, frames::Request::Output);
                    }
                });
                return 0;
            }
            WM_MOUSEHOVER => {
                if w & 0x13 == 0 && GetFocus() == hwnd {
                    tab_tooltip::show(hwnd, position(hwnd, l));
                }
                return 0;
            }
            WM_MOUSEMOVE => {
                let pointer = position(hwnd, l);
                let (x, y) = pointer.logical;
                let mut tab = None;
                let changed = with_app(|a| {
                    if a.reporting_drag() {
                        a.mouse_moved_at(pointer, mouse_modifiers(w));
                        return false;
                    }
                    if w & 1 != 0 && GetCapture() == hwnd {
                        a.cancel_link_press();
                        let changed = a.drag(x, y);
                        update_drag_timer(hwnd, a);
                        return changed;
                    }
                    let hover = a.hit(x, y);
                    if w & 0x13 == 0 {
                        tab = hover.tab_index();
                    }
                    // Ignore movement from a button press outside the terminal.
                    if hover == Target::Screen && w & 0x13 == 0 && a.wants_hover() {
                        a.mouse_moved_at(pointer, mouse_modifiers(w));
                    }
                    let changed = a.update_hover(hover, x, y);
                    let link = a.hovered_link().is_some();
                    if changed && hover != Target::None {
                        TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            ..Default::default()
                        });
                    }
                    SetCursor(LoadCursorW(
                        null_mut(),
                        match hover {
                            Target::SidebarResize
                            | Target::PaneResize(crate::app::panes::Axis::Right) => IDC_SIZEWE,
                            Target::PaneResize(crate::app::panes::Axis::Down) => IDC_SIZENS,
                            Target::Screen if link => IDC_HAND,
                            Target::Split(axis) if !a.menu_enabled(axis.command()) => IDC_ARROW,
                            Target::Screen => IDC_IBEAM,
                            Target::None => IDC_ARROW,
                            _ => IDC_HAND,
                        },
                    ));
                    changed
                });
                tab_tooltip::track(hwnd, tab);
                if changed != Some(true) {
                    return 0;
                }
                let requested = state(|s| {
                    if w & 1 == 0 || GetCapture() != hwnd {
                        // Share a frame with output that is waiting for its turn.
                        s.request_output(hwnd, frames::Request::Output);
                        return true;
                    }
                    if s.app.selecting {
                        s.refresh(hwnd);
                    }
                    s.app.selecting
                });
                if requested == Some(true) {
                    return 0;
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
                let button = mouse_button(msg);
                // 右クリックは変換中には何もしないので、確定もせず、入力先も変えない。
                let composing = state(|s| s.composing) == Some(true);
                if composing && button != MouseButton::Right {
                    finish_composition(hwnd);
                }
                let previous = state(|s| s.double_click.take()).flatten();
                SetFocus(hwnd);
                let pointer = position(hwnd, l);
                let (x, y) = pointer.logical;
                if !(composing && button == MouseButton::Right)
                    && with_app(|a| a.focus_pane_on_click(x, y)) == Some(true)
                {
                    InvalidateRect(hwnd, null(), 0);
                }
                if button == MouseButton::Left
                    && with_app(|a| a.press_link(x, y, mouse_modifiers(w).control)) == Some(true)
                {
                    SetCapture(hwnd);
                    return 0;
                }
                let mods = mouse_modifiers(w);
                if with_app(|a| a.mouse_down_at(pointer, button, mods)) == Some(true) {
                    // 2 つ目のボタンで取り直すと自分にも WM_CAPTURECHANGED が届く。
                    if GetCapture() != hwnd {
                        SetCapture(hwnd);
                    }
                    return 0;
                }
                if button == MouseButton::Right {
                    if let Some(action) = state(|s| {
                        let action = s.app.local_right_click(x, y, mods);
                        if s.composing { Action::None } else { action }
                    }) {
                        act(hwnd, action);
                    }
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                if button == MouseButton::Middle {
                    return DefWindowProcW(hwnd, msg, w, l);
                }
                if msg == WM_LBUTTONDBLCLK
                    && with_app(|a| a.mcp_panel.is_some() || a.begin_rename(a.hit(x, y)))
                        == Some(true)
                {
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                let target = with_app(|a| a.hit(x, y));
                if matches!(
                    target,
                    Some(
                        Target::Screen
                            | Target::SidebarResize
                            | Target::PaneResize(_)
                            | Target::Workspace(_)
                            | Target::Tab(_)
                            | Target::Palette(Control::Slider(_) | Control::Swatch(_))
                    )
                ) {
                    SetCapture(hwnd);
                }
                let mut clicks = 1;
                if target == Some(Target::Screen) {
                    // WM_LBUTTONDBLCLK is followed by an ordinary button down.
                    // Compare native pixels and message times, even under heavy output.
                    let now = DoubleClick {
                        time: GetMessageTime() as u32,
                        x: l as i16,
                        y: (l >> 16) as i16,
                    };
                    if msg == WM_LBUTTONDBLCLK {
                        state(|s| s.double_click = Some(now));
                        clicks = 2;
                    } else if previous.is_some_and(|last| {
                        last.followed_by(
                            now,
                            GetDoubleClickTime(),
                            GetSystemMetrics(SM_CXDOUBLECLK),
                            GetSystemMetrics(SM_CYDOUBLECLK),
                        )
                    }) {
                        clicks = 3;
                    }
                }
                if let Some(action) = with_app(|a| a.local_click(x, y, clicks, mods)) {
                    act(hwnd, action);
                }
                // 本文のクリックで変わるのは、選んだコマンドの行と操作のボタン、文字の強調。
                // 検索を閉じたときなどは、比べた結果が全面になる。
                if target == Some(Target::Screen) && state(|s| s.refresh(hwnd)).is_some() {
                    return 0;
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                let pointer = position(hwnd, l);
                let (x, y) = pointer.logical;
                if msg == WM_LBUTTONUP
                    && GetCapture() == hwnd
                    && let Some(destination) =
                        with_app(|a| a.release_link(x, y, mouse_modifiers(w).control)).flatten()
                {
                    ReleaseCapture();
                    open_link(hwnd, destination);
                    return 0;
                }
                let released = with_app(|a| {
                    let handled = a.mouse_up_at(pointer, mouse_button(msg));
                    (handled, a.reporting_drag())
                });
                if released == Some((false, true)) {
                    return 0;
                }
                if released == Some((true, false)) || msg != WM_LBUTTONUP {
                    if GetCapture() == hwnd && w & 0x13 == 0 {
                        ReleaseCapture();
                    }
                    return if released == Some((true, false)) {
                        0
                    } else {
                        DefWindowProcW(hwnd, msg, w, l)
                    };
                }
                if GetCapture() != hwnd {
                    return 0;
                }
                // ReleaseCapture synchronously dispatches WM_CAPTURECHANGED.
                let (selecting, moved, copy) = with_app(|a| {
                    (
                        a.selecting,
                        a.finish_layout_drag(x, y),
                        a.finish_selection(),
                    )
                })
                .unwrap_or_default();
                ReleaseCapture();
                if copy {
                    clipboard(hwnd, true, None);
                }
                if selecting {
                    state(|s| s.refresh(hwnd));
                }
                // 並べ替えやボタンを離す直前の幅変更を反映する。
                if !moved {
                    return 0;
                }
            }
            WM_CAPTURECHANGED => {
                if with_app(|a| {
                    let changed = a.cancel_drag();
                    update_drag_timer(hwnd, a);
                    changed
                }) == Some(true)
                {
                    InvalidateRect(hwnd, null(), 0);
                }
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let pointer = mouse_position(hwnd, l);
                let delta = wheel_delta(msg, w);
                if state(|s| {
                    let changed = s.app.wheel_at(pointer, delta, false, mouse_modifiers(w));
                    update_drag_timer(hwnd, &mut s.app);
                    if changed {
                        s.refresh(hwnd);
                    }
                })
                .is_some()
                {
                    return 0;
                }
            }
            WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
                state(|s| {
                    s.composing = msg == WM_IME_STARTCOMPOSITION;
                    s.app.set_composing(s.composing);
                    s.sync_cursor(hwnd, false);
                });
                if msg == WM_IME_STARTCOMPOSITION {
                    ime(hwnd);
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                if msg == WM_KILLFOCUS {
                    state(|s| {
                        s.native_caret = None;
                        s.double_click = None;
                        s.composing = false;
                        s.app.set_composing(false);
                        s.surrogate = None;
                    });
                }
                if state(|s| {
                    if msg == WM_SETFOCUS {
                        s.app.set_caret(system_caret());
                        s.app.bar_width = system_bar_width();
                        s.native_caret = Some(NativeCaret::default());
                    }
                    s.app.set_focused(msg == WM_SETFOCUS);
                    s.update_caret(hwnd);
                    update_drag_timer(hwnd, &mut s.app);
                    s.refresh(hwnd);
                })
                .is_some()
                {
                    return 0;
                }
            }
            WM_CHAR => {
                // 日本語入力の確定は、1 文字ずつの WM_CHAR に分かれて届く。入力のたびに画面を
                // 組み直すアプリのために、まとめて 1 回で送る。
                let mut utf16 = [0; CHAR_WORDS];
                let queued =
                    std::iter::successors(Some(w as u16), |&word| following_char(hwnd, word));
                let words = char_words(queued, &mut utf16);
                #[cfg(feature = "measure-ui")]
                for _ in words.iter().filter(|&&word| word == u16::from(b'x')) {
                    crate::measure::key();
                }
                if state(|s| {
                    let mut utf8 = [0; CHAR_BYTES];
                    let text = char_input(&mut s.surrogate, &words, &mut utf8);
                    let repaint = !text.is_empty() && s.app.write(text.as_ref());
                    if !repaint {
                        s.sync_cursor(hwnd, false);
                    }
                    repaint
                }) != Some(true)
                {
                    return 0;
                }
            }
            WM_TIMER if w == DRAG_TIMER => {
                if state(|s| {
                    let a = &mut s.app;
                    let changed = if GetCapture() != hwnd {
                        a.cancel_drag()
                    } else {
                        a.drag_timer && a.drag_scroll_tick()
                    };
                    update_drag_timer(hwnd, a);
                    if changed && a.selecting {
                        s.refresh(hwnd);
                        return false;
                    }
                    changed
                }) != Some(true)
                {
                    return 0;
                }
            }
            WM_TIMER if w == BLINK_TIMER => {
                state(|s| {
                    KillTimer(hwnd, BLINK_TIMER);
                    s.sync_cursor(hwnd, true);
                });
                return 0;
            }
            WM_TIMER if w == LANGUAGE_TIMER => {
                KillTimer(hwnd, LANGUAGE_TIMER);
                if let Some(choice) = with_app(|app| app.language) {
                    let _ = sync_language(choice);
                }
                return 0;
            }
            WM_TIMER if w == repaint::RELEASE => {
                state(|s| s.repaint.release(hwnd, &mut s.resources));
                return 0;
            }
            WM_TIMER if w == frames::TIMER => {
                state(|s| s.request_output(hwnd, frames::Request::Timer));
                return 0;
            }
            DATA | WM_TIMER if msg == DATA || w == SYNC_TIMER => {
                let timer = msg == WM_TIMER;
                let copy = state(|s| {
                    if timer {
                        KillTimer(hwnd, SYNC_TIMER);
                    }
                    if s.app.output_event(timer, |delay| {
                        let ms = delay.as_nanos().div_ceil(1_000_000) as u32;
                        SetTimer(hwnd, SYNC_TIMER, ms, None) != 0
                    }) {
                        let request = if !timer && s.app.input_response {
                            frames::Request::Input
                        } else if !timer && s.app.input_follow_up {
                            frames::Request::FollowUp
                        } else {
                            frames::Request::Output
                        };
                        s.request_output(hwnd, request);
                    }
                    (s.app.take_clipboard_write(), s.app.take_attention())
                });
                if matches!(&copy, Some((_, true))) {
                    // 1 回だけタスクバーを点滅させる。端末の出力は OS に渡さない。
                    FlashWindowEx(&FLASHWINFO {
                        cbSize: size_of::<FLASHWINFO>() as u32,
                        hwnd,
                        dwFlags: FLASHW_TRAY,
                        uCount: 1,
                        dwTimeout: 0,
                    });
                }
                match copy {
                    Some((Some(text), _)) => {
                        put_text(hwnd, &text, ClipboardRequest::Osc52);
                    }
                    None if !timer => {
                        // ネストしたウィンドウ処理で、予約済みの通知を失わない。
                        PostMessageW(hwnd, DATA, 0, 0);
                    }
                    _ => {}
                }
                if let Some(Some(pending)) = with_app(App::take_paste_confirmation) {
                    confirm_paste(hwnd, pending);
                }
                return 0;
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        InvalidateRect(hwnd, null(), 0);
        0
    }
}

/// 変換中の文字列を確定し、いまの入力先に届ける。確定した文字は WM_CHAR として投稿されるので、
/// 頼んだだけでは、クリックで入力先が変わった後に届く。State を借りたまま呼ばない。
fn finish_composition(hwnd: HWND) {
    let mut msg = MSG::default();
    // SAFETY: このスレッドのウィンドウの入力コンテキストを借り、同じ関数の中で返す。
    unsafe {
        let context = ImmGetContext(hwnd);
        if !context.is_null() {
            ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            ImmReleaseContext(hwnd, context);
        }
        // 種類を絞っても WM_QUIT は返るので、取り出す前に確かめる。
        while PeekMessageW(&mut msg, hwnd, WM_CHAR, WM_CHAR, PM_NOREMOVE) != 0
            && msg.message == WM_CHAR
            && PeekMessageW(&mut msg, hwnd, WM_CHAR, WM_CHAR, PM_REMOVE) != 0
        {
            procedure(hwnd, WM_CHAR, msg.wParam, msg.lParam);
        }
    }
}

/// 続けて投稿されている文字があれば取り出す。順番が変わるので、先に別のキーが来ているときと、
/// Enter のような制御文字の前後では取り出さない。ほかのスレッドから送られたメッセージが
/// この中で処理されるので、State を借りたまま呼ばない。
fn following_char(hwnd: HWND, word: u16) -> Option<u16> {
    let text = |word: u16| !matches!(word, 0..=0x1f | 0x7f);
    let mut msg = MSG::default();
    // SAFETY: msg はこのスレッドの MSG。
    unsafe {
        (text(word)
            && PeekMessageW(&mut msg, hwnd, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE) != 0
            && msg.message == WM_CHAR
            && text(msg.wParam as u16)
            && PeekMessageW(&mut msg, hwnd, WM_CHAR, WM_CHAR, PM_REMOVE) != 0)
            .then_some(msg.wParam as u16)
    }
}

const CHAR_WORDS: usize = 16;
// UTF-16 の 1 単位は最大 3 バイト。サロゲートペアは 2 単位で 4 バイト。
const CHAR_BYTES: usize = CHAR_WORDS * 3;

fn char_words(mut words: impl Iterator<Item = u16>, buf: &mut [u16; CHAR_WORDS]) -> Cow<'_, [u16]> {
    let mut len = 0;
    for word in words.by_ref() {
        if len == buf.len() {
            let mut long = Vec::with_capacity(CHAR_WORDS * 2);
            long.extend_from_slice(buf);
            long.push(word);
            long.extend(words);
            return Cow::Owned(long);
        }
        buf[len] = word;
        len += 1;
    }
    Cow::Borrowed(&buf[..len])
}

// WM_CHAR は UTF-16 を 1 単位ずつ渡す。末尾の上位サロゲートは次の文字まで持ち越し、対応する
// 下位サロゲートが来なければ置換文字にする。
fn char_input<'a>(
    pending: &mut Option<u16>,
    mut words: &[u16],
    buf: &'a mut [u8; CHAR_BYTES],
) -> Cow<'a, [u8]> {
    let prev = pending.take();
    if let Some((&last, rest)) = words.split_last()
        && (0xd800..=0xdbff).contains(&last)
    {
        *pending = Some(last);
        words = rest;
    }
    let chars = char::decode_utf16(prev.into_iter().chain(words.iter().copied()))
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER));
    if words.len() + usize::from(prev.is_some()) > CHAR_WORDS {
        return Cow::Owned(chars.collect::<String>().into_bytes());
    }
    let mut len = 0;
    for c in chars {
        len += c.encode_utf8(&mut buf[len..]).len();
    }
    Cow::Borrowed(&buf[..len])
}

fn next_message(hwnd: HWND, msg: &mut MSG) -> bool {
    let received = next_message_with(hwnd, msg, wait_for_frame);
    // 検索欄やサイドバーの操作も含めて、手が止まるまでメモリーの返却を待たせる。
    if matches!(msg.message, WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST) {
        crate::compression::input();
    }
    received
}

// Return at the frame deadline or as soon as a message is available. The
// message wins if both are ready.
fn wait_for_frame(timer: HANDLE) -> u32 {
    // SAFETY: the window thread owns the timer for the entire wait.
    unsafe { MsgWaitForMultipleObjectsEx(1, &timer, u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
}

fn next_message_with(hwnd: HWND, msg: &mut MSG, wait: impl Fn(HANDLE) -> u32) -> bool {
    // 通知を再投稿し続けると GetMessageW はキー入力や描画まで進めない。
    // 出力を処理した直後と描画の期限が来た直後だけ、次の DATA より先にシステムの
    // メッセージを 1 件受ける。期限で頼んだ描画より先に次の DATA を処理すると、
    // 未描画の範囲が残って画素を移せず、端末の全行を描き直すことになる。
    // SAFETY: msg はこのスレッドの MSG。フィルタ指定時にも WM_QUIT は返り得る。
    unsafe {
        let take =
            |msg: &mut MSG, first, last| PeekMessageW(msg, null_mut(), first, last, PM_REMOVE) != 0;
        let system = |msg: &mut MSG| take(msg, 0, WM_USER - 1);
        let due = msg.message == WM_TIMER && msg.wParam == frames::TIMER;
        // 文字のキーは、押した後に投稿される WM_CHAR で端末へ送る。待っている DATA を
        // 挟むと、打鍵が出力の処理 1 回分遅れる。
        let key = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
        if (msg.message == DATA || due || key) && system(msg) {
            return msg.message != WM_QUIT;
        }
        // 速いマウスの移動などが続くと、上の 1 件は入力で埋まる。頼んである描画は、
        // 入力の次に受ける。
        if state(|s| s.frames.requested()) == Some(true) && take(msg, WM_PAINT, WM_PAINT) {
            return msg.message != WM_QUIT;
        }
        // Wait for short frame deadlines alongside queued messages. Drop
        // the State borrow before dispatching any synchronous window messages.
        while let Some(timer) = state(|s| s.frames.wait_handle()).flatten() {
            let result = wait(timer);
            #[cfg(feature = "measure-ui")]
            MESSAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let due = result == WAIT_OBJECT_0;
            if due {
                state(|s| s.request_output(hwnd, frames::Request::Timer));
            } else if result == WAIT_FAILED {
                break; // WM_TIMER is still queued by the window timer.
            }
            if (due && system(msg)) || take(msg, 0, 0) {
                return msg.message != WM_QUIT;
            }
        }
        let received = GetMessageW(msg, null_mut(), 0, 0) > 0;
        #[cfg(feature = "measure-ui")]
        MESSAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        received
    }
}

fn window_class(settings: &std::path::Path) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    // Explorer can launch the installed copy with a different spelling of the
    // path and a different legacy APPDATA. Scope both lookup and startup to
    // the profile that actually supplies single-window and the saved layout.
    let mut hash = DefaultHasher::new();
    // Store activation must never hand a folder to the standalone executable.
    #[cfg(feature = "store")]
    "Microsoft Store".hash(&mut hash);
    match settings.canonicalize() {
        Ok(path) => path.hash(&mut hash),
        Err(_) => settings.hash(&mut hash),
    }
    format!("Hayatty.Window.{:x}", hash.finish())
}

#[cfg(feature = "store")]
pub fn sync_language(choice: crate::language::Choice) -> Result<(), String> {
    crate::store::Integration::open()?.sync_language(choice)
}

#[cfg(not(feature = "store"))]
pub fn sync_language(_: crate::language::Choice) -> Result<(), String> {
    associations::refresh_titles().map_err(|err| err.to_string())
}

pub fn run(launch: Launch, config: crate::preferences::StartupConfig) -> ExitCode {
    let transient = launch.transient();
    let open_folder = launch.explicit && !transient;
    let single = !transient && config.single_window();
    let name = if transient {
        "Hayatty.Batch".to_owned()
    } else {
        crate::preferences::settings_dir()
            .map(|dir| window_class(&dir))
            .unwrap_or_else(|_| format!("Hayatty.Isolated.{}", std::process::id()))
    };
    let class_name = wide(&name);
    let lock = single.then(|| Startup::lock(&wide(&format!("Local\\{name}"))));
    if single && forward_folder(&class_name, &launch.dir) {
        return ExitCode::SUCCESS;
    }
    // SAFETY: register a process-local class and keep its message loop alive until WM_DESTROY.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = GetDpiForSystem() as f32 / 96.0;
        let font_warmup = if transient {
            None
        } else {
            font_warmup::start(&config.doc, dpi)
        };
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            style: CS_DBLCLKS,
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: icon(APP_ICON, 48),
            hIconSm: icon(APP_ICON, 16),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            error(&std::io::Error::last_os_error().to_string());
            return ExitCode::FAILURE;
        }
        let saved = crate::session::window_size().unwrap_or((1120, 710));
        let screen = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let initial = startup_size(saved, dpi, screen);
        let hwnd = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            class.lpszClassName,
            wide(crate::window_title()).as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            initial.0,
            initial.1,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            error(&std::io::Error::last_os_error().to_string());
            return ExitCode::FAILURE;
        }
        // サインアウトやシャットダウンで、タブの中のシェルより先に尋ねてもらう。先に「終わってよい」と
        // 答えたプロセスは、後で Hayatty が断っても終わらされる。子プロセスには引き継がれない。
        SetProcessShutdownParameters(0x3ff, 0);
        let _mcp_window = crate::mcp::WindowGuard::register().ok();
        let dark = 1i32;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            4,
        );
        // The system DPI can still be the one from sign-in. Use the same scale as save_window_size.
        let dpi = scale(hwnd);
        let actual = startup_size(saved, dpi, screen);
        let size_flag = if initial == actual { SWP_NOSIZE } else { 0 };
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            actual.0,
            actual.1,
            size_flag | SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc);
        let addr = hwnd as usize;
        let wake = Arc::new(move || {
            PostMessageW(addr as HWND, DATA, 0, 0);
        });
        let mut app = App::new(
            (rc.right as f32 / dpi) as i32,
            (rc.bottom as f32 / dpi) as i32,
            wake,
            launch,
            config,
        );
        app.set_display_scale(dpi);
        app.set_caret(system_caret());
        app.set_contrast_theme(system_contrast_theme());
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                app,
                native_caret: None,
                double_click: None,
                frames: frames::Frames::new(),
                repaint: repaint::Repaint::default(),
                font_warmup,
                surrogate: None,
                composing: false,
                resources: RenderResources::default(),
            })
        });
        ShowWindow(hwnd, SW_SHOW);
        if open_folder {
            activate_folder_window(hwnd);
        }
        // Pick up manual config edits after the first paint, off the startup path.
        SetTimer(hwnd, LANGUAGE_TIMER, 500, None);
        drop(lock);
        #[cfg(feature = "measure-ui")]
        crate::measure::drive(move |key| {
            let mut pid = 0;
            GetWindowThreadProcessId(addr as HWND, &mut pid);
            if pid == std::process::id() {
                let (msg, key, data) = match key {
                    // Start where a real key does, and let TranslateMessage post the character.
                    Some(b'x') if crate::measure::terminals::active() => {
                        (WM_KEYDOWN, usize::from(b'X'), 0x2d_0001)
                    }
                    Some(key) => (WM_CHAR, usize::from(key), 0),
                    None => (WM_CLOSE, 0, 0),
                };
                PostMessageW(addr as HWND, msg, key, data);
            }
        });
        let mut msg = MSG::default();
        while next_message(hwnd, &mut msg) {
            #[cfg(feature = "measure-ui")]
            crate::measure::drag::message(&msg);
            #[cfg(feature = "measure-ui")]
            crate::measure::wheel::message(&msg);
            let mut repaint = true;
            if msg.hwnd == hwnd
                && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                && dispatch_key(&msg, &mut repaint)
            {
                if repaint {
                    InvalidateRect(hwnd, null(), 0);
                } else {
                    state(|s| s.sync_cursor(hwnd, false));
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(Err(err)) = with_app(|app| crate::session::save(app)) {
            error(&crate::session::save_error(&err));
        }
        #[cfg(feature = "measure-ui")]
        with_app(crate::measure::offscreen);
        STATE.with(|s| s.borrow_mut().take());
        crate::shell::wait_for_shutdown();
    }
    ExitCode::SUCCESS
}
#[cfg(feature = "measure-ui")]
static MESSAGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "measure-ui")]
fn process_times() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the pseudo-handle refers to this process and each output is writable.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Some((ticks(start), ticks(kernel) + ticks(user)))
}

#[cfg(feature = "measure-ui")]
pub fn process_start_ns() -> Option<u128> {
    // FILETIME counts 100 ns ticks since 1601, SystemTime uses the Unix epoch.
    Some((process_times()?.0 as u128 - 116_444_736_000_000_000) * 100)
}

#[cfg(feature = "measure-ui")]
pub fn usage() -> Option<(f64, u64)> {
    Some((
        process_times()?.1 as f64 / 10_000.,
        MESSAGES.load(std::sync::atomic::Ordering::Relaxed),
    ))
}

#[cfg(feature = "measure-ui")]
pub fn draw_samples(app: &App) -> (Duration, Vec<Duration>) {
    // SAFETY: the screen DC is only used to select a compatible pixel format.
    unsafe {
        let screen = GetDC(null_mut());
        assert!(!screen.is_null());
        let buffer =
            repaint::Buffer::create(screen, app.width, app.height, cell_cache::needed(app, None));
        ReleaseDC(null_mut(), screen);
        let mut buffer = buffer.expect("offscreen bitmap");
        let mut resources = RenderResources::default();
        crate::measure::timed(|| {
            repaint::draw_full(&mut buffer, &mut resources, app);
            GdiFlush();
        })
    }
}

/// Paint updates into a bitmap that stands for the window.
#[cfg(feature = "measure-ui")]
pub fn draw_updates<R>(
    app: &mut App,
    run: impl FnOnce(&mut App, &mut dyn FnMut(&mut App) -> Option<usize>) -> R,
) -> R {
    // SAFETY: the screen DC is only used to select a compatible pixel format.
    let window = unsafe {
        let screen = GetDC(null_mut());
        assert!(!screen.is_null());
        let window = repaint::Buffer::create(screen, app.width, app.height, false);
        ReleaseDC(null_mut(), screen);
        window.expect("offscreen bitmap")
    };
    let mut repaint = repaint::Repaint::default();
    let mut resources = RenderResources::default();
    run(app, &mut |app| {
        let rows = repaint.draw_update(window.dc, app, &mut resources);
        // SAFETY: finish the queued drawing before the caller reads the clock.
        unsafe { GdiFlush() };
        rows
    })
}

pub fn fonts(target: FontTarget) -> Vec<String> {
    // SAFETY: GDI calls this synchronously with the LOGFONTW and collector supplied below.
    unsafe extern "system" fn collect(
        font: *const LOGFONTW,
        metrics: *const TEXTMETRICW,
        _: u32,
        ctx: LPARAM,
    ) -> i32 {
        unsafe {
            let (target, names) = &mut *(ctx as *mut (FontTarget, Vec<String>));
            // GDI では TMPF_FIXED_PITCH が立っている書体は可変幅。
            if *target == FontTarget::Latin
                && ((*metrics).tmPitchAndFamily & TMPF_FIXED_PITCH != 0
                    || (*font).lfCharSet == SYMBOL_CHARSET)
            {
                return 1;
            }
            let name = &(*font).lfFaceName;
            let n = name.iter().position(|v| *v == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..n]);

            names.push(name);
        }
        1
    }
    let mut data = (target, Vec::<String>::new());
    unsafe {
        let dc = GetDC(null_mut());
        let filter = LOGFONTW {
            lfCharSet: if target == FontTarget::Japanese {
                SHIFTJIS_CHARSET
            } else {
                DEFAULT_CHARSET
            },
            ..Default::default()
        };
        EnumFontFamiliesExW(
            dc,
            &filter,
            Some(collect),
            (&mut data as *mut (FontTarget, Vec<String>)) as isize,
            0,
        );
        ReleaseDC(null_mut(), dc);
    }
    data.1
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static METRIC_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static WIDTH_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn startup_size_stays_stable_when_the_primary_monitor_changes() {
        let screen = (2560, 1440);
        for (system, actual) in [(1.5, 1.), (1., 1.5), (1.25, 1.25)] {
            let mut saved = (1120, 710);
            for _ in 0..3 {
                let initial = startup_size(saved, system, screen);
                let size = startup_size(saved, actual, screen);
                assert_eq!(initial == size, system == actual);
                saved = (
                    (size.0 as f32 / actual).round() as i32,
                    (size.1 as f32 / actual).round() as i32,
                );
                assert_eq!(saved, (1120, 710));
            }
        }
        assert_eq!(startup_size((3000, 1800), 1.5, screen), (2510, 1370));
    }

    #[test]
    fn clipboard_retries_only_user_requests_and_stops_at_the_first_success() {
        use ClipboardRequest::*;
        for (source, available, success, attempts) in [
            (User, 1, true, 1),
            (User, 3, true, 3),
            (User, 5, false, 4),
            (Osc52, 1, true, 1),
            (Osc52, 2, false, 1),
        ] {
            let mut count = 0;
            let mut delays = Vec::new();
            let opened = source.try_open(
                || {
                    count += 1;
                    count == available
                },
                |delay| delays.push(delay),
            );
            assert_eq!((opened, count), (success, attempts));
            assert_eq!(delays, vec![Duration::from_millis(5); attempts - 1]);
        }
    }

    #[test]
    fn wheel_delta_maps_right_to_negative_x_and_up_to_positive_y() {
        for ticks in [-120i16, -30, 30, 120] {
            let w = (usize::from(ticks as u16) << 16) | 8;
            let steps = f64::from(ticks) / 120.;
            assert_eq!(wheel_delta(WM_MOUSEHWHEEL, w), (-steps, 0.));
            assert_eq!(wheel_delta(WM_MOUSEWHEEL, w), (0., steps));
        }
    }

    #[test]
    fn ctrl_v_pastes_once_unless_the_app_should_receive_it() {
        const V: LPARAM = 1 | (47 << 16); // スキャンコード付きの初回の押下
        const REPEAT: LPARAM = 1 << 30;
        let ctrl = KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        let msg = MSG {
            message: WM_KEYDOWN,
            wParam: VK_V.into(),
            ..Default::default()
        };
        // 設定がオンのとき、オフのとき。履歴から届いた V はオフでも貼り付ける。
        for (lparam, on, off) in [
            (V, Some(true), None),
            (V | REPEAT, Some(false), None),
            (1, Some(true), Some(true)),
            (1 | REPEAT, Some(false), None),
            (1 | (128 << 16), Some(true), None),
        ] {
            let event = MSG {
                lParam: lparam,
                ..msg
            };
            for (enabled, expected) in [(true, on), (false, off)] {
                let actual = ctrl_v_paste(&event, ctrl, |_| false, enabled);
                assert_eq!(actual, expected, "{lparam:#x} {enabled}");
                for win in [VK_LWIN, VK_RWIN] {
                    let actual = ctrl_v_paste(&event, ctrl, |k| k == win, enabled);
                    assert_eq!(actual, None);
                }
            }
            for (message, key) in [(WM_KEYDOWN, VK_C), (WM_SYSKEYDOWN, VK_V), (WM_KEYUP, VK_V)] {
                let event = MSG {
                    message,
                    wParam: key.into(),
                    ..event
                };
                assert_eq!(ctrl_v_paste(&event, ctrl, |_| false, true), None);
            }
            for mods in [
                KeyModifiers::default(),
                KeyModifiers { alt: true, ..ctrl },
                KeyModifiers {
                    shift: true,
                    ..ctrl
                },
            ] {
                assert_eq!(ctrl_v_paste(&event, mods, |_| false, true), None);
            }
        }
    }
    #[test]
    fn ctrl_t_is_the_default_for_new_tab() {
        let ctrl = KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        let tab = shortcuts::Op::Menu(menubar::Command::NewTab);
        let keys = shortcuts::Shortcuts::default();
        assert_eq!(keys.lookup(shortcut_key(VK_T, ctrl)), Some(tab));
        assert_eq!(
            keys.lookup(shortcut_key(
                VK_T,
                KeyModifiers {
                    shift: true,
                    ..ctrl
                }
            )),
            None
        );
        assert_eq!(
            keys.lookup(shortcut_key(VK_T, KeyModifiers { alt: true, ..ctrl })),
            None
        );
        let doc = "[shortcuts-windows]\nnew-tab='Ctrl+Shift+T'"
            .parse()
            .unwrap();
        let changed = shortcuts::Shortcuts::load(&doc);
        assert_eq!(changed.lookup(shortcut_key(VK_T, ctrl)), None);
        assert_eq!(
            changed.lookup(shortcut_key(
                VK_T,
                KeyModifiers {
                    shift: true,
                    ..ctrl
                }
            )),
            Some(tab)
        );
        assert_eq!(
            main_menu::shortcut(&changed, menubar::Command::NewTab).as_deref(),
            Some("Ctrl+Shift+T")
        );
        assert_eq!(
            main_menu::shortcut(&shortcuts::Shortcuts::default(), menubar::Command::NewTab)
                .as_deref(),
            Some("Ctrl+T")
        );
    }
    #[test]
    fn moving_does_not_steal_the_existing_switch_shortcuts() {
        fn order_shortcut(a: &mut App, key: u16, mods: KeyModifiers) -> bool {
            let Some(op) = a.shortcuts.lookup(shortcut_key(key, mods)) else {
                return false;
            };
            a.run_shortcut(op, false);
            true
        }
        let mut a = crate::app::tests::app();
        let tab = KeyModifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };
        let workspace = KeyModifiers { alt: true, ..tab };
        assert!(!order_shortcut(&mut a, VK_PRIOR, KeyModifiers::default()));
        assert!(order_shortcut(&mut a, VK_PRIOR, tab));
        assert_eq!((a.workspace().active, a.tab().id), (0, 2));
        assert!(order_shortcut(&mut a, VK_NEXT, tab));
        assert_eq!((a.workspace().active, a.tab().id), (1, 2));
        assert!(order_shortcut(&mut a, VK_OEM_4, tab));
        assert_eq!(a.tab().id, 1);
        assert!(order_shortcut(&mut a, VK_OEM_6, workspace));
        assert_eq!((a.current, a.workspace().id), (1, 1));
        assert!(order_shortcut(
            &mut a,
            VK_OEM_4,
            KeyModifiers {
                shift: false,
                ..workspace
            }
        ));
        assert_eq!(a.workspace().id, 2);
    }

    #[test]
    fn the_caret_follows_the_system_speed_and_timeout() {
        let ms = Duration::from_millis;
        for (period, timeout, expected) in [
            (530, Some(5000), (Some(ms(530)), Some(ms(5000)))),
            (u32::MAX, Some(5000), (None, Some(ms(5000)))),
            (0, None, (Some(Caret::PERIOD), Some(Caret::IDLE))),
            (1, Some(0), (Some(ms(100)), None)),
        ] {
            let caret = caret(period, timeout);
            assert_eq!((caret.period, caret.idle), expected, "{period} {timeout:?}");
        }
    }

    #[test]
    fn explorer_drop_reads_all_utf16_paths_in_order() {
        use windows_sys::Win32::UI::Shell::DROPFILES;
        let names = ["C:\\Work\\猫 🐾.png", "C:\\Home\\file.txt"];
        let units: Vec<u16> = format!("{}\0{}\0\0", names[0], names[1])
            .encode_utf16()
            .collect();
        let offset = size_of::<DROPFILES>();
        // Build the same double-NUL-terminated file list as Explorer.
        unsafe {
            let files = GlobalAlloc(GMEM_MOVEABLE, offset + size_of_val(units.as_slice()));
            assert!(!files.is_null());
            let data = GlobalLock(files);
            assert!(!data.is_null());
            data.cast::<DROPFILES>().write(DROPFILES {
                pFiles: offset as u32,
                fWide: 1,
                ..Default::default()
            });
            data.byte_add(offset)
                .cast::<u16>()
                .copy_from_nonoverlapping(units.as_ptr(), units.len());
            GlobalUnlock(files);
            let result = dropped_paths(files);
            DragFinish(files);
            assert_eq!(result, DroppedPaths::read(2, |i| Some(names[i].into())));
        }
    }

    #[test]
    fn explorer_and_shell_share_a_window_only_within_the_same_profile() {
        let root = std::env::temp_dir().join(format!("hayatty-profile-{}", std::process::id()));
        let profile = root.join("Hayatty");
        std::fs::create_dir_all(&profile).unwrap();
        let class = window_class(&profile);
        assert_eq!(class, window_class(&profile.canonicalize().unwrap()));
        assert_eq!(class, window_class(&root.join(r"hayatty\.")));
        assert_ne!(class, window_class(&root));
        std::fs::remove_dir(profile).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn close_dialog_resources_are_embedded() {
        use windows_sys::Win32::System::LibraryLoader::FindResourceW;

        assert!(!icon(APP_ICON, 32).is_null());
        let id = std::ptr::without_provenance(CREATEPROCESS_MANIFEST_RESOURCE_ID as usize);
        // SAFETY: a null module selects this executable. Both identifiers are resource IDs.
        let manifest = unsafe { FindResourceW(null_mut(), id, RT_MANIFEST) };
        assert!(!manifest.is_null());
    }

    #[test]
    fn win32_special_keys_distinguish_extended_enter_and_avoid_layout_dependent_keys() {
        assert!(matches!(
            special_key(VK_RETURN, false),
            Some(TerminalKey::Enter)
        ));
        assert!(matches!(
            special_key(VK_RETURN, true),
            Some(TerminalKey::Keypad(b'\r'))
        ));
        assert!(matches!(
            special_key(VK_F12, false),
            Some(TerminalKey::Function(12))
        ));
        assert!(matches!(
            special_key(VK_DELETE, true),
            Some(TerminalKey::Delete)
        ));
        assert!(matches!(
            special_key(VK_NUMPAD7, false),
            Some(TerminalKey::Keypad(b'7'))
        ));
        for k in [VK_PROCESSKEY, VK_PACKET, VK_OEM_1, VK_A] {
            assert!(special_key(k, false).is_none());
        }
    }

    #[test]
    fn third_click_obeys_time_and_distance_across_clock_wrap() {
        let last = DoubleClick {
            time: u32::MAX - 99,
            x: 20,
            y: 30,
        };
        let next = DoubleClick {
            time: 400,
            x: 18,
            y: 33,
        };
        assert!(last.followed_by(next, 500, 4, 6));
        assert!(!last.followed_by(next, 499, 4, 6));
        assert!(!last.followed_by(next, 500, 2, 6));
        assert!(!last.followed_by(next, 500, 4, 4));
    }

    #[test]
    fn short_char_input_borrows_both_buffers() {
        let full = "日".repeat(CHAR_WORDS);
        for text in ["x", "日", "日本語", "日本語です", &full] {
            let mut utf16 = [0; CHAR_WORDS];
            let words = char_words(text.encode_utf16(), &mut utf16);
            assert!(matches!(words, Cow::Borrowed(_)));
            let mut utf8 = [0; CHAR_BYTES];
            let bytes = char_input(&mut None, &words, &mut utf8);
            assert!(matches!(bytes, Cow::Borrowed(_)));
            assert_eq!(bytes.as_ref(), text.as_bytes());
        }
    }

    #[test]
    fn char_input_counts_the_pending_surrogate_at_the_buffer_limit() {
        let mut utf8 = [0; CHAR_BYTES];
        let mut pending = Some(0xd800);
        let words = [0x65e5; CHAR_WORDS];
        let bytes = char_input(&mut pending, &words, &mut utf8);
        assert_eq!(
            bytes.as_ref(),
            format!("�{}", "日".repeat(CHAR_WORDS)).as_bytes()
        );
        assert!(pending.is_none());
    }

    #[test]
    fn char_input_combines_surrogates_and_preserves_text_after_invalid_pairs() {
        let mut pending = None;
        let mut check = |words: &[u16], text: &str| {
            let mut utf8 = [0; CHAR_BYTES];
            assert_eq!(
                char_input(&mut pending, words, &mut utf8).as_ref(),
                text.as_bytes()
            );
        };
        for (word, text) in [
            (0x61, "a"),
            (0x65e5, "日"),
            (0xd83d, ""),
            (0xde00, "😀"),
            (0xdc00, "�"),
            (0xd800, ""),
            (0x672c, "�本"),
            (0xd800, ""),
            (0xd83d, "�"),
            (0xde00, "😀"),
        ] {
            check(&[word], text);
        }
        let words: Vec<u16> = "日本😀".encode_utf16().collect();
        check(&words[..3], "日本");
        check(&words[3..], "😀");
        check(&[0xd800, 0x672c, 0xd83d], "�本");
        check(&[0xde00, 0x61], "😀a");
        assert!(pending.is_none());
    }

    #[test]
    fn output_notifications_yield_to_queued_characters_and_quit() {
        // テスト専用スレッドのメッセージキューだけを使う。
        std::thread::spawn(|| {
            let mut msg = MSG::default();
            for (posted, expected) in [
                ([DATA, DATA, WM_CHAR], [DATA, WM_CHAR, DATA]),
                // 打鍵を処理する間に、出力の後ろへ文字が投稿される。
                ([WM_KEYDOWN, DATA, WM_CHAR], [WM_KEYDOWN, WM_CHAR, DATA]),
                (
                    [WM_MOUSEWHEEL, DATA, WM_LBUTTONDOWN],
                    [WM_MOUSEWHEEL, DATA, WM_LBUTTONDOWN],
                ),
            ] {
                // SAFETY: NULL はこのスレッド宛て。メッセージにポインタは含めない。
                unsafe {
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                    for message in posted {
                        assert_ne!(PostMessageW(null_mut(), message, 0, 0), 0);
                    }
                }
                for expected in expected {
                    crate::compression::LAST_INPUT.lock().unwrap().take();
                    assert!(next_message(null_mut(), &mut msg));
                    assert_eq!(msg.message, expected);
                    // 出力は、操作に数えない。
                    let input = crate::compression::LAST_INPUT.lock().unwrap().is_some();
                    assert_eq!(input, expected != DATA);
                }
            }
            unsafe { PostQuitMessage(0) };
            assert!(!next_message(null_mut(), &mut msg));
        })
        .join()
        .unwrap();
    }

    /// 合成した出力を本物のメッセージループに流し、1 件ずつ進める。
    pub(super) struct Pump {
        pub(super) hwnd: HWND,
        pub(super) msg: MSG,
        output: std::sync::mpsc::Sender<crate::shell::Output>,
    }

    impl Pump {
        pub(super) const SIZE: (i32, i32) = (1000, 600);
        /// 来るはずのメッセージが来ないときに、待ち続けずに失敗させるタイマー。
        /// フォーカスのあるウィンドウでは、番号 1 のタイマーを OS が使うことがある。
        const LIMIT: usize = SYNC_TIMER + 6;

        /// キューも State もスレッドごとに分かれるので、専用のスレッドで動かす。
        pub(super) fn run(test: impl FnOnce(&mut Self) + Send + 'static) {
            std::thread::spawn(|| test(&mut Self::new()))
                .join()
                .unwrap();
        }

        fn new() -> Self {
            use crate::app::tests::{app_with_wake, connect_output};
            let (width, height) = Self::SIZE;
            // 非表示や画面の外にあるだけでは、更新範囲とスクロールの扱いが表示中と変わる。
            // 完全に透明にして、見せずにフォーカスも奪わずに表示する。
            // SAFETY: OS のクラスのウィンドウを、作ったスレッドだけで扱う。
            let hwnd = unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    null(),
                    WS_POPUP,
                    -30000,
                    -30000,
                    width,
                    height,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                assert!(!hwnd.is_null());
                assert_ne!(SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA), 0);
                let flags =
                    SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
                assert_ne!(SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, flags), 0);
                assert_ne!(GetForegroundWindow(), hwnd);
                assert_ne!(
                    GetUpdateRect(hwnd, null_mut(), 0),
                    0,
                    "no painting in this session"
                );
                assert_ne!(SetTimer(hwnd, Self::LIMIT, 60_000, None), 0);
                hwnd
            };
            let addr = hwnd as usize;
            let mut app = app_with_wake(Arc::new(move || {
                // SAFETY: 通知はポインタを含まない。
                unsafe { PostMessageW(addr as HWND, DATA, 0, 0) };
            }));
            assert_eq!((app.width, app.height), Self::SIZE);
            app.focused = false; // 点滅の起床を混ぜない。
            let output = connect_output(app.tab_mut());
            let ready = State {
                app,
                native_caret: None,
                double_click: None,
                frames: frames::Frames::new(),
                repaint: repaint::Repaint::default(),
                font_warmup: None,
                resources: RenderResources::default(),
                surrogate: None,
                composing: false,
            };
            STATE.with(|s| *s.borrow_mut() = Some(ready));
            let mut pump = Self {
                hwnd,
                msg: MSG::default(),
                output,
            };
            while pump.step().0 != WM_PAINT {}
            pump
        }

        fn next(&mut self) -> (u32, WPARAM) {
            self.next_with(wait_for_frame)
        }

        fn next_with(&mut self, wait: impl Fn(HANDLE) -> u32) -> (u32, WPARAM) {
            assert!(next_message_with(self.hwnd, &mut self.msg, wait));
            let received = (self.msg.message, self.msg.wParam);
            assert_ne!(received, (WM_TIMER, Self::LIMIT), "nothing arrived");
            received
        }

        /// `procedure` はクラスに登録せず、受け取ったものだけを渡す。閉じるときの保存は動かない。
        pub(super) fn dispatch(&self) {
            let m = self.msg;
            // SAFETY: ポインタを含むメッセージは、このウィンドウのキューに入れていない。
            unsafe { procedure(self.hwnd, m.message, m.wParam, m.lParam) };
        }

        pub(super) fn step(&mut self) -> (u32, WPARAM) {
            let received = self.next();
            self.dispatch();
            received
        }

        /// 端末を、ウィンドウに入る大きさにする。本体と同じく、最後の行の下は余白だけになる。
        pub(super) fn fit(&self) {
            with_app(|a| {
                let (cols, rows) = a.size();
                a.tab_mut().term.resize(cols, rows);
            });
        }

        /// 届いているメッセージをすべて処理する。無効になっている所も描く。
        pub(super) fn flush(&mut self) {
            // SAFETY: このスレッドのメッセージだけを取り出す。
            while unsafe { PeekMessageW(&mut self.msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                let received = (self.msg.message, self.msg.wParam);
                assert_ne!(received, (WM_TIMER, Self::LIMIT), "nothing settled");
                self.dispatch();
            }
        }

        /// 要求済みか、期限を待っている描画を済ませる。
        pub(super) fn settle(&mut self) {
            // 長い試験でも、進んでいる間は失敗させない。
            // SAFETY: 作ったときと同じタイマーを、初めから数え直す。
            unsafe { SetTimer(self.hwnd, Self::LIMIT, 60_000, None) };
            self.flush();
            while state(|s| s.frames.pending()) == Some(true) {
                // 期限に描くものが無ければ、次のメッセージは来ない。
                std::thread::sleep(Duration::from_millis(1));
                self.flush();
            }
        }

        /// 出力を届ける口。読み取りのスレッドと同じように、どこからでも呼べる。
        fn writer(&self) -> impl Fn(&str) + Send + 'static {
            let output = self.output.clone();
            let wake = with_app(|a| a.waker().clone()).unwrap();
            move |text| {
                let bytes = crate::shell::Output::from_bytes(text.as_bytes());
                output.send(bytes).unwrap();
                wake();
            }
        }

        pub(super) fn print(&self, text: &str) {
            self.writer()(text);
        }

        /// 出力を取り込み、描き終えるまで進める。
        pub(super) fn show(&mut self, text: &str) {
            self.print(text);
            while self.step().0 != DATA {}
            self.settle();
        }

        /// 出力を取り込み、その描画を次の更新時刻まで待たせる。
        pub(super) fn print_between_frames(&mut self, text: &str) {
            for _ in 0..100 {
                self.print(text);
                while self.next().0 != DATA {
                    self.dispatch();
                }
                state(|s| s.frames.painting(self.hwnd)); // いま描き始めたことにする。
                self.dispatch();
                if state(|s| s.frames.waiting()) == Some(true) {
                    // 1 秒後の解放が、遅い機械で期限のタイマーと並ばないようにする。
                    unsafe { KillTimer(self.hwnd, repaint::RELEASE) };
                    return;
                }
                // 処理の途中で更新時刻を過ぎたら、描いてからやり直す。
                self.settle();
            }
            panic!("no frame deadline");
        }

        /// 描画の期限が来た直後に、次の出力も待っている状態から 1 件受け取る。
        /// 期限は、待っている間は高精度タイマーで、出力を処理した直後は WM_TIMER で届く。
        fn next_at_the_deadline(&mut self, after_output: bool, text: &str) -> (u32, WPARAM) {
            if after_output {
                self.print(text);
                std::thread::sleep(Duration::from_millis(100));
                self.msg.message = DATA;
                assert_eq!(self.step(), (WM_TIMER, frames::TIMER));
                return self.next();
            }
            // 高精度タイマーだけを残し、WM_TIMER が先に届かないようにする。
            unsafe { KillTimer(self.hwnd, frames::TIMER) };
            self.msg.message = WM_NULL;
            let print = self.writer();
            self.next_with(|timer| {
                let result = wait_for_frame(timer);
                if result == WAIT_OBJECT_0 {
                    print(text); // 起きてから描画を頼むまでの間に届く。
                }
                result
            })
        }

        /// 描き直しを待っている端末の行。
        pub(super) fn stale_rows(&self) -> Vec<usize> {
            let (left, right, height, rows) = with_app(|a| {
                let rows = a.tab().term.rows();
                (a.left(), a.width, a.font.line_height(), rows)
            })
            .unwrap();
            self.stale((0..rows).map(|row| {
                let top = TOP + row as i32 * height;
                (row, [left, top, right, top + height])
            }))
        }

        /// 渡した範囲のうち、描き直しを待っているもの。
        pub(super) fn stale<T>(&self, parts: impl Iterator<Item = (T, [i32; 4])>) -> Vec<T> {
            // SAFETY: 領域は、この関数の中だけで使う。
            unsafe {
                let region = CreateRectRgn(0, 0, 0, 0);
                GetUpdateRgn(self.hwnd, region, 0);
                let stale = parts.filter(|&(_, [left, top, right, bottom])| {
                    let rect = RECT {
                        left,
                        top,
                        right,
                        bottom,
                    };
                    RectInRegion(region, &rect) != 0
                });
                let stale = stale.map(|(part, _)| part).collect();
                DeleteObject(region);
                stale
            }
        }

        /// ウィンドウに描かれている画素。
        pub(super) fn pixels(&self) -> Vec<u32> {
            let (width, height) = Self::SIZE;
            let mut pixels = vec![0u32; (width * height) as usize];
            let bytes = size_of_val(&*pixels) as i32;
            // SAFETY: ビットマップの大きさはウィンドウと同じで、1 画素は 4 バイト。
            unsafe {
                let window = GetDC(self.hwnd);
                let copy = repaint::Buffer::new(window, width, height).unwrap();
                assert_ne!(
                    BitBlt(copy.dc, 0, 0, width, height, window, 0, 0, SRCCOPY),
                    0
                );
                ReleaseDC(self.hwnd, window);
                GdiFlush();
                let bitmap = copy.dib.bitmap();
                assert_eq!(
                    GetBitmapBits(bitmap, bytes, pixels.as_mut_ptr().cast()),
                    bytes
                );
            }
            pixels
        }
    }

    impl Drop for Pump {
        fn drop(&mut self) {
            // SAFETY: このスレッドで作ったウィンドウ。予約したタイマーも一緒に消える。
            unsafe { DestroyWindow(self.hwnd) };
            STATE.with(|s| s.borrow_mut().take());
        }
    }

    // 設定と保存先は環境変数で決まるので、設定フォルダを変えた子プロセスで試す。
    #[test]
    fn windows_asks_before_it_ends_the_session_and_the_layout_is_saved() {
        use windows_sys::Win32::System::Shutdown::ShutdownBlockReasonQuery;
        const CHILD: &str = "HAYATTY_TEST_END_SESSION";
        const FILES: [&str; 2] = ["window-size.json", "workspaces.json"];
        if std::env::var_os(CHILD).is_some() {
            Pump::run(|p| {
                let dir = crate::preferences::settings_dir().unwrap();
                let saved = || FILES.map(|name| dir.join(name).exists());
                // SAFETY: どちらもポインタを含まない。
                let send = |msg, ending, flags: u32| unsafe {
                    procedure(p.hwnd, msg, ending, flags as isize)
                };
                let ask = |flags| send(WM_QUERYENDSESSION, 0, flags) != 0;
                let reason = || {
                    let mut text = [0; MAX_STR_BLOCKREASON as usize];
                    let mut len = text.len() as u32;
                    // SAFETY: 配列の容量を渡し、このスレッドのウィンドウを調べる。
                    let found =
                        unsafe { ShutdownBlockReasonQuery(p.hwnd, text.as_mut_ptr(), &mut len) };
                    (found != 0).then(|| {
                        let end = text.iter().position(|&ch| ch == 0).unwrap();
                        String::from_utf16(&text[..end]).unwrap()
                    })
                };
                // 2 回続けて尋ねられても、同じように止める。
                for flags in [0, ENDSESSION_LOGOFF, 0] {
                    assert!(!ask(flags));
                    assert!(reason().unwrap().contains("実行中のプロセス"));
                }
                // 取り消されると、終わらないことが 0 で届く。
                send(WM_ENDSESSION, 0, 0);
                assert_eq!((reason(), saved()), (None, [false; 2]));
                // 断れない終了とアプリの更新、確認がオフのときは止めない。
                assert!(ask(ENDSESSION_CRITICAL) && ask(ENDSESSION_CLOSEAPP));
                let config = dir.join("config.toml");
                std::fs::write(&config, "confirm-workspace-close = false\n").unwrap();
                assert!(ask(0) && ask(ENDSESSION_LOGOFF));
                assert_eq!(reason(), None);
                std::fs::write(config, "restore-workspaces = true\n").unwrap();
                send(WM_ENDSESSION, 1, 0);
                assert_eq!(saved(), [true; 2]);
            });
            return;
        }
        let root = std::env::temp_dir().join(format!("hayatty-end-session-{}", std::process::id()));
        let dir = root.join("hayatty");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "restore-workspaces = true\n").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env(crate::preferences::TEST_CONFIG_HOME, &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn queued_text_is_sent_at_once_without_passing_other_keys() {
        Pump::run(|p| {
            use crate::shell::{Input, Shell};
            let (input, keys) = std::sync::mpsc::channel();
            let (_running, output) = std::sync::mpsc::channel();
            with_app(|a| a.tab_mut().shell = Some(Shell::mock(input, output)));
            // SAFETY: どのメッセージもポインタを含まない。
            let post = |msg, w| unsafe { assert_ne!(PostMessageW(p.hwnd, msg, w, 0), 0) };
            // 固定長配列の境界がサロゲートペアの途中に来る長文も 1 回で送る。
            let long = format!("{}😀{}", "日".repeat(CHAR_WORDS - 1), "本語".repeat(100));
            let queued = [
                "x",
                "\r",
                "日",
                "",
                "日本語",
                "",
                "日本語です",
                "",
                "日本😀語",
                "\r",
                &long,
                "",
                "後",
            ];
            for text in queued {
                if text.is_empty() {
                    post(WM_KEYDOWN, usize::from(VK_SHIFT));
                }
                for word in text.encode_utf16() {
                    post(WM_CHAR, usize::from(word));
                }
            }
            p.flush();
            for text in queued.into_iter().filter(|s| !s.is_empty()) {
                let Input::Write(bytes) = keys.try_recv().unwrap() else {
                    panic!("not text");
                };
                assert_eq!(bytes.as_slice(), text.as_bytes());
            }
            assert!(keys.try_recv().is_err());
        });
    }

    #[test]
    fn a_due_frame_is_painted_before_more_output_moves_the_rows() {
        for after_output in [false, true] {
            Pump::run(move |p| {
                p.show(&"log\r\n".repeat(40));
                p.print_between_frames("\r\nfirst");
                assert!(state(|s| s.frames.wait_handle()).flatten().is_some());
                assert!(p.stale_rows().is_empty());
                let next = p.next_at_the_deadline(after_output, "\r\nsecond");
                assert_eq!(next.0, WM_PAINT, "after output: {after_output}");
                // 画素を移したので、先頭の行と、移動後の旧カーソル行と、空いた行だけが残る。
                assert_eq!(p.stale_rows(), [0, 18, 19]);
                p.dispatch();
                assert!(p.stale_rows().is_empty());
                assert_eq!(p.next().0, DATA);
            });
        }
    }

    #[test]
    fn a_deadline_that_paints_nothing_hands_over_the_waiting_output() {
        for after_output in [false, true] {
            Pump::run(move |p| {
                p.print_between_frames("first");
                let cloak = 1i32;
                // SAFETY: このスレッドのウィンドウの属性に、大きさの合う値を渡す。
                let result = unsafe {
                    let value = (&raw const cloak).cast();
                    DwmSetWindowAttribute(p.hwnd, DWMWA_CLOAK as u32, value, 4)
                };
                assert_eq!(result, S_OK);
                // 見えない間は描かず、1 秒後に WM_TIMER だけで確かめ直す。
                let next = p.next_at_the_deadline(after_output, "second");
                assert_eq!(next.0, DATA, "after output: {after_output}");
                p.dispatch();
                assert!(p.stale_rows().is_empty());
                assert_eq!(state(|s| s.frames.waiting()), Some(true));
                assert!(state(|s| s.frames.wait_handle()).flatten().is_none());

                // 取り消した後に届いた WM_TIMER でも、待っている出力をそのまま渡す。
                state(|s| s.frames.reset(p.hwnd));
                p.print("third");
                (p.msg.message, p.msg.wParam) = (WM_TIMER, frames::TIMER);
                p.dispatch();
                assert_eq!(p.next().0, DATA);
            });
        }
    }

    #[test]
    fn a_steady_log_repaints_only_the_rows_that_did_not_move() {
        Pump::run(|p| {
            p.show(&"log\r\n".repeat(40));
            let print = p.writer();
            let writer = std::thread::spawn(move || {
                for line in 0..100 {
                    let text = match line % 3 {
                        0 => "\x1b[32m処理が終わりました\x1b[0m、残り 12 件 ✅",
                        1 => "\x1b[36mINFO\x1b[0m compiled module in 12 ms",
                        _ => "plain text",
                    };
                    print(&format!("\r\n{line:04} {text}"));
                    std::thread::sleep(Duration::from_millis(4));
                }
                print("\r\nend");
            });
            let scrolled = || with_app(|a| a.tab().term.scroll_generation()).unwrap();
            let mut shown = scrolled();
            let mut partial = 0;
            while with_app(|a| a.tab().term.row_text(19)).as_deref() != Some("end") {
                if p.next().0 == WM_PAINT {
                    let lines = scrolled().wrapping_sub(shown) as usize;
                    shown = scrolled();
                    // 画面の半分を超えて動いた回は、どちらに動いたか決められず全行を描く。
                    if lines <= 10 {
                        let stale = p.stale_rows();
                        assert!(stale.len() <= lines + 2, "{lines} lines: {stale:?}");
                        partial += 1;
                    }
                }
                p.dispatch();
            }
            writer.join().unwrap();
            assert!(partial > 0);
            p.settle();
            let pixels = p.pixels();
            unsafe { InvalidateRect(p.hwnd, null(), 0) };
            while p.step().0 != WM_PAINT {}
            assert!(pixels == p.pixels());
        });
    }

    #[test]
    fn endless_output_shares_the_loop_with_paints_timers_and_characters() {
        Pump::run(|p| {
            let hwnd = p.hwnd;
            // SAFETY: タイマーはポインタを含まず、このスレッドのウィンドウに届く。
            let arm = || assert_ne!(unsafe { SetTimer(hwnd, SYNC_TIMER, 10, None) }, 0);
            arm();
            let limit = Instant::now() + Duration::from_secs(60);
            let [mut outputs, mut paints, mut timers, mut characters] = [0; 4];
            let mut posted = None;
            let mut others = 0;
            while paints < 10 || timers < 5 || characters < 20 {
                let counts = [outputs, paints, timers, characters];
                assert!(Instant::now() < limit, "{counts:?}");
                // 1 回の上限を超える量を足し続け、処理のたびに次の通知を投稿させる。
                for _ in 0..40 {
                    p.print("\r\noutput 0123456789");
                }
                let (message, id) = p.step();
                if message == DATA {
                    (outputs, others) = (outputs + 1, 0);
                    if posted.is_none() && outputs % 8 == 0 {
                        // SAFETY: 文字のメッセージはポインタを含まない。
                        assert_ne!(unsafe { PostMessageW(hwnd, WM_CHAR, 0x78, 0) }, 0);
                        posted = Some(outputs);
                    }
                    continue;
                }
                // 期限のタイマーが重なっても、システムのメッセージだけが続くことはない。
                others += 1;
                assert!(others <= 3, "{message:#x} after {others}");
                match message {
                    WM_PAINT => paints += 1,
                    WM_CHAR => {
                        // 文字は、次の出力より先に受け取る。
                        assert_eq!(posted.take(), Some(outputs));
                        characters += 1;
                    }
                    WM_TIMER if id == SYNC_TIMER => {
                        timers += 1;
                        arm();
                    }
                    _ => {}
                }
            }
        });
    }

    #[test]
    fn a_character_after_every_output_does_not_hold_back_the_paints() {
        Pump::run(|p| {
            let limit = Instant::now() + Duration::from_secs(20);
            let [mut outputs, mut paints] = [0; 2];
            while paints < 5 {
                assert!(Instant::now() < limit, "{paints} paints, {outputs} outputs");
                for _ in 0..40 {
                    p.print("\r\noutput 0123456789");
                }
                match p.step().0 {
                    WM_PAINT => paints += 1,
                    DATA => {
                        outputs += 1;
                        // SAFETY: 文字のメッセージはポインタを含まない。
                        assert_ne!(unsafe { PostMessageW(p.hwnd, WM_CHAR, 0x78, 0) }, 0);
                    }
                    _ => {}
                }
            }
        });
    }

    #[test]
    fn resizes_all_edges_and_corners_without_stealing_title_buttons() {
        for dpi in [1.0, 1.25, 1.5, 2.0, 3.0] {
            let px = |v: i32| (v as f32 * dpi).round() as i32;
            let (w, h) = (px(800), px(600));
            let hit = |x, y| resize_edge(px(x), px(y), w, h, dpi);
            for (x, y) in [(0, 0), (14, 2), (3, 15), (11, 11), (-3, 7)] {
                for (dx, dy, edge, cursor) in [
                    (x, y, HTTOPLEFT, IDC_SIZENWSE),
                    (799 - x, y, HTTOPRIGHT, IDC_SIZENESW),
                    (x, 599 - y, HTBOTTOMLEFT, IDC_SIZENESW),
                    (799 - x, 599 - y, HTBOTTOMRIGHT, IDC_SIZENWSE),
                ] {
                    assert_eq!(hit(dx, dy), Some(edge));
                    assert_eq!(resize_cursor(edge), Some(cursor));
                }
            }
            for (x, y, edge, cursor) in [
                (400, 7, HTTOP, IDC_SIZENS),
                (400, 593, HTBOTTOM, IDC_SIZENS),
                (7, 300, HTLEFT, IDC_SIZEWE),
                (793, 300, HTRIGHT, IDC_SIZEWE),
            ] {
                assert_eq!(hit(x, y), Some(edge));
                assert_eq!(resize_cursor(edge), Some(cursor));
            }
            for x in [20, 60, 110, 684, 730, 777] {
                assert_eq!(hit(x, 20), None);
            }
            assert_eq!(hit(788, 110), None);
            assert_eq!(resize_cursor(HTCLIENT), None);
        }
    }

    #[test]
    fn grouped_ink_preserves_origins_and_rejects_unsafe_rows() {
        use hayatty_vt::{Cell, Color, Style};
        let styles: [Style; 5] = std::array::from_fn(|i| Style {
            fg: Color::indexed(i as u8),
            ..Default::default()
        });
        let cells = |n: usize| {
            (0..n)
                .map(|i| Cell::narrow(b'x' as u32, (i / 4 % 2) as u32))
                .collect::<Vec<_>>()
        };
        let widths = [ABC {
            abcA: 1,
            abcB: 6,
            abcC: 1,
        }; 95];
        let glyphs = [9; 95];
        let x = |i: usize| 5 + (i as i32 * 17 + 1) / 2;
        let mut storage = [InkRun::EMPTY; 4];
        let mut term = hayatty_vt::Terminal::new(80, 24, Default::default());
        term.feed(b"\x1b]4;1;#123456\x07");
        let colors = paint::RowInk {
            fg: 0,
            base: 0,
            row: 0,
            palette: term.palette(),
        };
        let runs = InkRun::group(
            &mut storage,
            &cells(512),
            &styles,
            colors,
            &glyphs,
            &widths,
            x,
        )
        .unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].ink, 0x123456);
        for (i, r) in runs.iter().enumerate() {
            assert_eq!(r.len, 256);
            let mut left = r.left;
            for (j, delta) in r.dx[..r.len].iter().enumerate() {
                assert_eq!(left, x((j / 4) * 8 + i * 4 + j % 4));
                left += delta;
            }
        }
        let can_group = |row: &[Cell], styles: &[Style], widths: &[ABC; 95]| {
            InkRun::group(
                &mut [InkRun::EMPTY; 4],
                row,
                styles,
                colors,
                &glyphs,
                widths,
                x,
            )
            .is_some()
        };
        assert!(!can_group(&cells(513), &styles, &widths));
        let mut row = cells(20);
        for i in 0..5 {
            row[i * 4] = Cell::narrow(97, i as u32);
        }
        assert!(!can_group(&row, &styles, &widths));
        let row = cells(20);
        let mut changed = styles;
        changed[0].attrs = hayatty_vt::style::attr::BOLD;
        assert!(!can_group(&row, &changed, &widths));
        changed[0] = Style {
            bg: Color::indexed(1),
            ..styles[0]
        };
        assert!(!can_group(&row, &changed, &widths));
        let overhang = [ABC {
            abcA: -1,
            abcB: 7,
            abcC: 2,
        }; 95];
        assert!(!can_group(&row, &styles, &overhang));
        let touching = [ABC {
            abcA: 0,
            abcB: 8,
            abcC: 0,
        }; 95];
        assert!(!can_group(&row, &styles, &touching));
        let mut mixed = row;
        mixed[12] = Cell::narrow('é' as u32, 1);
        assert!(!can_group(&mixed, &styles, &widths));
    }

    #[test]
    fn italic_fonts_are_lazy_and_reset_with_dpi_or_size() {
        let mut fonts = crate::preferences::Fonts::defaults();
        let mut renderer = RenderResources::default();
        // SAFETY: restore the memory DC before replacing or dropping the font set.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            for (dpi, size) in [(1., 13), (1.5, 13), (1.5, 18)] {
                fonts.terminal_size = size;
                let saved = SaveDC(dc);
                {
                    let mut c = Surface::new(dc, dpi, &fonts, &mut renderer);
                    assert!(c.italics.iter().all(|s| s.get().is_none()));
                    for (font, offset) in [(Font::Italic, 0), (Font::BoldItalic, 1)] {
                        let index = Font::Mono as usize + offset;
                        assert!(c.select_face(font, index, 0));
                        let face = GetCurrentObject(dc, OBJ_FONT as u32);
                        assert_ne!(face, c.fonts[index]);
                        let mut metrics = TEXTMETRICW::default();
                        assert_ne!(GetTextMetricsW(dc, &mut metrics), 0);
                        assert_ne!(metrics.tmItalic, 0);
                        assert!(c.select_face(font.upright(), index, 0));
                        assert_eq!(GetCurrentObject(dc, OBJ_FONT as u32), c.fonts[index]);
                        assert!(c.select_face(font, index, 0));
                        assert_eq!(GetCurrentObject(dc, OBJ_FONT as u32), face);
                    }
                    assert!(c.italics[2..].iter().all(|s| s.get().is_none()));
                }
                assert_ne!(RestoreDC(dc, saved), 0);
            }
            DeleteDC(dc);
        }
    }

    #[test]
    fn wide_runs_with_missing_glyphs_match_individual_cells() {
        let mut fonts = crate::preferences::Fonts::defaults();
        fonts.terminal_size = 15; // 125% と 175% では全角の幅に端数が出る。
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut resources = RenderResources::default();
            let buffer = repaint::Buffer::new(null_mut(), 240, 64).unwrap();
            let mut c = Surface::new(buffer.dc, dpi, &fonts, &mut resources);
            // SAFETY: 書体を手放す前に描画先を破棄する。GDI の書き込み後にだけ画素を読む。
            unsafe {
                SetBkMode(c.dc, TRANSPARENT as i32);
                for (font, italic) in [(Font::Mono, Font::Italic), (Font::Bold, Font::BoldItalic)] {
                    // 日本語フォントの有無にかかわらず、実際に欠けている字を選ぶ。
                    assert!(c.select_face(font, font as usize + 2, 4));
                    let missing = "汉齿设한㐀"
                        .chars()
                        .find(|&ch| {
                            let mut id = 0;
                            let n = GetGlyphIndicesW(
                                c.dc,
                                &(ch as u16),
                                1,
                                &mut id,
                                GGI_MARK_NONEXISTING_GLYPHS,
                            );
                            assert_eq!(n, 1);
                            matches!(id, 0 | 0xffff)
                        })
                        .unwrap();
                    for text in [
                        missing.to_string(),
                        format!("{missing}日本"),
                        format!("日{missing}本"),
                        format!("日本{missing}"),
                        "汉语한글".into(),
                    ] {
                        let mut draw = |batch| {
                            c.rect(0, 0, 240, 64, 0, 0);
                            if batch {
                                assert!(c.wide_run(3, 4, font, 0xffcc99, &text), "{text} at {dpi}");
                            } else {
                                for (i, ch) in text.chars().enumerate() {
                                    let x = 3 + i as i32 * 2 * fonts.cell_width();
                                    c.text(x, 4, font, 0xffcc99, ch.encode_utf8(&mut [0; 4]));
                                }
                            }
                            let mut pixels = vec![0u32; 240 * 64];
                            let bytes = size_of_val(&*pixels) as i32;
                            GdiFlush();
                            let bitmap = buffer.dib.bitmap();
                            assert_eq!(
                                GetBitmapBits(bitmap, bytes, pixels.as_mut_ptr().cast()),
                                bytes
                            );
                            pixels
                        };
                        assert!(draw(false) == draw(true), "{text} at {dpi}");
                    }
                    assert!(!c.wide_run(3, 4, italic, 0xffcc99, &format!("日{missing}本")));
                }
            }
        }
    }

    #[test]
    fn mixed_terminal_text_stays_centered_without_lifting_descenders() {
        let mut fonts = crate::preferences::Fonts::defaults();
        // SAFETY: 描画後に GDI の書き込みを完了し、DIB の生存中にだけ行を調べる。
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 80;
            info.bmiHeader.biHeight = -80;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bits.is_null());
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut renderer = RenderResources::default();
            for size in [10, 13, 14, 19, 24] {
                fonts.terminal_size = size;
                for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                    let saved = SaveDC(dc);
                    let mut c = Surface::new(dc, scale, &fonts, &mut renderer);
                    let top = c.px(4);
                    let bottom = c.px(4 + fonts.line_height());
                    for font in [Font::Mono, Font::Bold] {
                        SelectObject(dc, c.fonts[font as usize + 2]);
                        let mut id = 0;
                        GetGlyphIndicesW(
                            dc,
                            &('時' as u16),
                            1,
                            &mut id,
                            GGI_MARK_NONEXISTING_GLYPHS,
                        );
                        // 区切り記号と単独の全角文字を、従来の TextOutW と比較する。
                        for ch in [':', '=', '1', 'g', '時'] {
                            if ch == '時' && matches!(id, 0 | 0xffff) {
                                continue;
                            }
                            let mut unit = [0; 4];
                            let s = ch.encode_utf8(&mut unit);
                            let mut draw = |run: bool| {
                                c.rect(0, 0, 80, 80, 0, 0);
                                if !run {
                                    c.text(3, 4, font, 0xffffff, s);
                                } else if ch.is_ascii() {
                                    assert!(c.ascii_run(3, 4, font, 0xffffff, s.as_bytes()));
                                } else {
                                    assert!(c.wide_run(3, 4, font, 0xffffff, s));
                                }
                                GdiFlush();
                                std::slice::from_raw_parts(bits.cast::<u32>(), 80 * 80).to_vec()
                            };
                            assert!(draw(false) == draw(true), "{ch} {size} {scale}");
                        }
                        let mut bounds = |ch: char| {
                            c.rect(0, 0, 80, 80, 0, 0);
                            c.text(4, 4, font, 0xffffff, ch.encode_utf8(&mut [0; 4]));
                            GdiFlush();
                            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), 80 * 80);
                            let ink = |row: &[u32]| row.iter().any(|p| p & 0xff00 > 0x4000);
                            let first = pixels.chunks(80).position(ink).unwrap() as i32;
                            let end = pixels.chunks(80).rposition(ink).unwrap() as i32 + 1;
                            (first, end)
                        };
                        let (a, b) = bounds('1');
                        assert!((a + b - top - bottom).abs() <= 3, "{size} {scale}");
                        let (_, g) = bounds('g');
                        assert!(g > b && g <= bottom, "{size} {scale}");
                        // 日本語フォントのない Windows ランナーでは英数字だけを確認する。
                        if !matches!(id, 0 | 0xffff) {
                            let (ja, jb) = bounds('時');
                            assert!((a + b - ja - jb).abs() <= 3, "{size} {scale}");
                            assert!(ja >= top && jb <= bottom, "{size} {scale}");
                            assert!(bounds('。').0 > ja, "{size} {scale}");
                            let mut pixels = |batch| {
                                c.rect(0, 0, 80, 80, 0, 0);
                                if batch {
                                    assert!(c.wide_run(1, 4, font, 0xffffff, "時時"));
                                } else {
                                    c.text(1, 4, font, 0xffffff, "時");
                                    c.text(1 + 2 * fonts.cell_width(), 4, font, 0xffffff, "時");
                                }
                                GdiFlush();
                                std::slice::from_raw_parts(bits.cast::<u32>(), 80 * 80).to_vec()
                            };
                            assert!(pixels(false) == pixels(true), "{size} {scale}");
                        }
                        // 端数のある倍率でも 2 文字目の位置を単独描画と比較する。
                        let mut extent = |batch: bool| {
                            c.rect(0, 0, 80, 80, 0, 0);
                            if batch {
                                assert!(c.ascii_run(4, 4, font, 0xffffff, b" 1"));
                            } else {
                                c.text(4 + fonts.cell_width(), 4, font, 0xffffff, "1");
                            }
                            GdiFlush();
                            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), 80 * 80);
                            let mut bounds = [80, 80, 0, 0];
                            for (i, &value) in pixels.iter().enumerate() {
                                if value & 0xff00 > 0x4000 {
                                    bounds[0] = bounds[0].min(i % 80);
                                    bounds[1] = bounds[1].min(i / 80);
                                    bounds[2] = bounds[2].max(i % 80);
                                    bounds[3] = bounds[3].max(i / 80);
                                }
                            }
                            bounds
                        };
                        let (single, run) = (extent(false), extent(true));
                        assert!(
                            run[0] < 80 && single.iter().zip(run).all(|(&a, b)| a.abs_diff(b) <= 1),
                            "{size} {scale} {single:?} {run:?}"
                        );
                    }
                    RestoreDC(dc, saved);
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }

    #[test]
    fn terminal_symbols_use_available_glyphs_with_either_monospace_font() {
        let fonts = crate::preferences::Fonts::defaults();
        // SAFETY: 画面外の描画先を使い、テストで選択したフォントとビットマップを元に戻す。
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 96, 64);
            let old = SelectObject(dc, bitmap);
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for force_consolas in [false, true] {
                    let saved = SaveDC(dc);
                    SetBkMode(dc, TRANSPARENT as i32);
                    let mut renderer = RenderResources::default();
                    let mut c = Surface::new(dc, scale, &fonts, &mut renderer);
                    if force_consolas {
                        let f = &mut c.fonts[Font::Mono as usize];
                        DeleteObject(*f);
                        *f = CreateFontW(
                            -(13.0 * scale).round() as i32,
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
                            w!("Consolas"),
                        );
                    }
                    for ch in ['❯', '⏵', '⚠', '◈', '⎿', '✻', '⏺'] {
                        c.rect(0, 0, 32, 24, 0, 0);
                        c.text(8, 4, Font::Mono, 0xffffff, ch.encode_utf8(&mut [0; 4]));
                        let mut id = 0;
                        GetGlyphIndicesW(dc, &(ch as u16), 1, &mut id, GGI_MARK_NONEXISTING_GLYPHS);
                        assert!(!matches!(id, 0 | 0xffff), "{ch} at {scale}");
                        assert!(
                            (c.px(4)..c.px(20))
                                .any(|y| (c.px(8)..c.px(16)).any(|x| GetPixel(dc, x, y) != 0)),
                            "{ch} at {scale}"
                        );
                    }
                    assert!(c.symbol.is_some());
                    c.rect(0, 0, 32, 24, 0, 0);
                    c.emoji_at_size(8, 4, Some(16), 0xffffff, 0x202020, "💡");
                    assert!((c.px(4)..c.px(20)).any(|y| (c.px(8)..c.px(24)).any(|x| {
                        let pixel = GetPixel(dc, x, y);
                        (pixel & 255).abs_diff((pixel >> 16) & 255) > 50
                    })));
                    assert_eq!(GetPixel(dc, c.px(24), c.px(12)), 0);
                    RestoreDC(dc, saved);
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn window_fonts_survive_a_frame_and_reset_on_scale_or_setting_changes() {
        let mut fonts = crate::preferences::Fonts::defaults();
        let mut renderer = RenderResources::default();
        // 書体の取得だけを試し、描画や DC への選択は行わない。
        let mut frame = |dpi, ui: &crate::preferences::Fonts| {
            let surface = Surface::new(null_mut(), dpi, ui, &mut renderer);
            assert!(surface.fonts.iter().all(|f| !f.is_null()));
            let reused = surface.terminal_metrics[0].is_some();
            surface.terminal_metrics[0] = Some(FontMetrics {
                center_y_twice: 10,
                advance: 6,
            });
            reused
        };
        assert!(!frame(1.0, &fonts));
        assert!(frame(1.0, &fonts));
        assert!(!frame(1.25, &fonts));
        assert!(frame(1.25, &fonts));
        fonts.terminal_size += 1;
        assert!(!frame(1.25, &fonts));
        fonts.family = "Consolas".into();
        assert!(!frame(1.25, &fonts));
    }

    #[test]
    fn picker_draws_offscreen_and_releases_the_renderer_when_hidden() {
        let _graphics = GdiPlus::start().unwrap();
        let app = App::empty(640, 400, Arc::new(|| {}));
        let picker = crate::emoji::Picker::new("");
        // SAFETY: the original GDI objects are restored before dropping the surface.
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 640, 400);
            let old = SelectObject(dc, bitmap);
            let mut renderer = RenderResources::default();
            {
                let saved = SaveDC(dc);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut c = Surface::new(dc, 1.0, &app.font, &mut renderer);
                picker.draw(&mut c, app.colors(), 640, 400, None, "");
                RestoreDC(dc, saved);
            }
            assert!(renderer.emoji.is_some());
            drop(Surface::new(dc, 1.0, &app.font, &mut renderer));
            assert!(renderer.emoji.is_none());
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn emoji_category_names_stay_clear_of_the_numbers() {
        use crate::{emoji, language::Choice};
        let _graphics = GdiPlus::start().unwrap();
        let mut app = App::empty(640, 400, Arc::new(|| {}));
        // SAFETY: measure text with a memory DC, which is released below.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            for language in [Choice::Japanese, Choice::English] {
                language.apply();
                for size in 12..=18 {
                    app.font.size = size;
                    let mut resources = RenderResources::default();
                    let c = Surface::new(dc, 1.0, &app.font, &mut resources);
                    for i in 0..emoji::CATEGORIES.len() {
                        let mut picker = emoji::Picker::new("");
                        picker.choose(emoji::Item::Category(i));
                        for _ in 0..40 {
                            picker.page(false);
                        }
                        let gap = picker.label_gap(&c);
                        assert!(gap > 4, "{language:?}, size {size}, category {i}: {gap}");
                    }
                }
            }
            DeleteDC(dc);
        }
    }

    #[test]
    fn emoji_uses_color_layers_inside_its_own_rectangle() {
        let app = App::empty(640, 400, Arc::new(|| {}));
        // SAFETY: use an offscreen DC and release all selected GDI resources.
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 80, 80);
            let old = SelectObject(dc, bitmap);
            for scale in [1.0, 1.25, 2.0] {
                let mut renderer = RenderResources::default();
                let mut c = Surface::new(dc, scale, &app.font, &mut renderer);
                c.rect(0, 0, 36, 36, 0, 0x101010);
                c.emoji(4, 4, 0xffffff, 0x303030, "🚀");
                let (start, end) = (c.px(4), c.px(4) + c.px(24));
                assert_eq!(GetPixel(dc, start - 1, start), rgb(0x101010));
                assert_eq!(GetPixel(dc, start, start), rgb(0x303030));
                assert!(
                    (start..end).any(|y| (start..end).any(|x| {
                        let p = GetPixel(dc, x, y);
                        let r = p & 255;
                        let g = (p >> 8) & 255;
                        let b = (p >> 16) & 255;
                        r.abs_diff(g) > 60 || g.abs_diff(b) > 60
                    })),
                    "expected a color glyph at {scale}x"
                );
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn title_icon_shows_the_bar_through_its_transparent_background() {
        let app = App::empty(640, 400, Arc::new(|| {}));
        // SAFETY: draw into a private bitmap, then restore the DC before releasing it.
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 96, 96);
            let old = SelectObject(dc, bitmap);
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0] {
                let mut renderer = RenderResources::default();
                let mut c = Surface::new(dc, scale, &app.font, &mut renderer);
                for ui in &crate::theme::THEMES {
                    let size = UiIcon::App.size();
                    c.rect(0, 0, size, size, 0, ui.bar);
                    c.ui_icon(0, 0, UiIcon::App, ui.light);
                    let pixel = |x, y| GetPixel(dc, c.px(x), c.px(y));
                    // The area behind the arrow is transparent even inside the old rounded tile.
                    assert_eq!(pixel(3, 3), rgb(ui.bar), "scale={scale}");
                    assert_ne!(pixel(17, 12), rgb(ui.bar), "missing icon at scale={scale}");
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn batched_underlines_match_rectangles_at_fractional_scales() {
        use hayatty_vt::style::Underline::*;
        let app = App::empty(640, 400, Arc::new(|| {}));
        let mut resources = RenderResources::default();
        // SAFETY: 同じ DC 上で上下の領域を比較し、バッファの範囲内だけを読む。
        unsafe {
            let display = GetDC(null_mut());
            let buffer = repaint::Buffer::new(display, 768, 80).unwrap();
            ReleaseDC(null_mut(), display);
            let dc = buffer.dc;
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let mut c = Surface::new(dc, scale, &app.font, &mut resources);
                for kind in [Double, Curly, Dotted, Dashed] {
                    c.rect(0, 0, 384, 40, 0, 0xffffff);
                    paint::underline_segments(kind, 0, [0, 0, 384, 20], |x, y, w, h| {
                        c.rect(x, y, w, h, 0, 0xcc2233)
                    });
                    c.underline_pattern(kind, 0, [0, 20, 37, 20], 0xcc2233);
                    c.underline_pattern(kind, 0, [37, 20, 347, 20], 0xcc2233);
                    for y in c.px(15)..c.px(20) {
                        for x in 0..c.px(384) {
                            assert_eq!(
                                GetPixel(dc, x, y),
                                GetPixel(dc, x, y + c.px(20)),
                                "{kind:?} {scale} {x},{y}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn command_marks_match_rounded_rectangles_at_fractional_scales() {
        let app = App::empty(640, 400, Arc::new(|| {}));
        let mut resources = RenderResources::default();
        // SAFETY: two equally sized patches on the same offscreen DC. The
        // 32 logical pixel offset is integral at each tested scale.
        unsafe {
            let display = GetDC(null_mut());
            let buffer = repaint::Buffer::new(display, 128, 100).unwrap();
            ReleaseDC(null_mut(), display);
            let dc = buffer.dc;
            for scale in [1.0, 1.25, 1.5] {
                let mut c = Surface::new(dc, scale, &app.font, &mut resources);
                for (ink, bg) in [(0x667788, 0x181818), (0xe02134, 0xf8f8fe)] {
                    for (w, h) in [(2, 19), (3, 3)] {
                        for n in 4..8 {
                            c.rect(0, 0, 64, 40, 0, bg);
                            // Compare the command mark with direct GDI+ drawing. The
                            // general rounded-rectangle cache blends alpha separately.
                            let (l, t) = (c.x(n), c.y(n));
                            let bounds = [l, t, c.x(n + w) - l, c.y(n + h) - t];
                            assert!(c.rounded(dc, bounds, c.px(1), ink));
                            c.command_mark([32 + n, n, w, h], ink, bg);
                            for y in c.px(n) - 1..=c.px(n + h) {
                                for x in c.px(n) - 1..=c.px(n + w) {
                                    assert_eq!(
                                        GetPixel(dc, x, y),
                                        GetPixel(dc, x + c.px(32), y),
                                        "{scale} {x},{y}"
                                    );
                                }
                            }
                        }
                    }
                }
                assert!(!c.marks.is_empty() && c.marks.len() <= 12);
            }
        }
    }

    #[test]
    fn theme_buttons_blend_all_four_corners_but_keep_straight_edges_solid() {
        let _graphics = GdiPlus::start().unwrap();
        let app = App::empty(640, 400, Arc::new(|| {}));
        // SAFETY: match the paint path with a private off-screen DC and restore its original bitmap.
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 280, 140);
            let old = SelectObject(dc, bitmap);
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
                let mut renderer = RenderResources::default();
                let mut c = Surface::new(dc, scale, &app.font, &mut renderer);
                for ui in &crate::theme::THEMES {
                    for frame in [ui.accent, ui.muted, ui.border] {
                        c.rect(0, 0, 80, 44, 0, ui.panel);
                        c.theme_button(4, 4, THEME_BUTTON, frame, ui.side);
                        let (l, t, r, b) =
                            (c.px(4), c.px(4), c.px(4 + THEME_BUTTON) - 1, c.px(40) - 1);
                        assert_eq!(GetPixel(dc, l, t), rgb(ui.panel));
                        assert_eq!(GetPixel(dc, l + 20, t + 10), rgb(ui.side));
                        for x in [l, r] {
                            assert_eq!(
                                GetPixel(dc, x, (t + b) / 2),
                                rgb(frame),
                                "scale={scale} x={x}"
                            );
                            for y in [t, b] {
                                let colors = [rgb(ui.panel), rgb(frame), rgb(ui.side)];
                                assert!(
                                    (0..c.px(7)).any(|offset| {
                                        let px = if x == l { x + offset } else { x - offset };
                                        !colors.contains(&GetPixel(dc, px, y))
                                    }),
                                    "aliased corner at {x},{y} scale={scale}"
                                );
                            }
                        }
                    }
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn switches_blend_both_edges_and_keep_the_thumb_centered() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            let w = (paint::SWITCH_WIDTH as f32 * scale).round() as usize;
            let h = (paint::SWITCH_HEIGHT as f32 * scale).round() as usize;
            for on in [false, true] {
                for bg in [0x1b212a, 0x242f39] {
                    let colors = crate::theme::THEMES[0].switch_colors(on, bg);
                    let SwitchColors { track, thumb, .. } = colors;
                    let pixels = switch_pixels(w as i32, h as i32, on, colors);
                    let at = |x: usize, y: usize| pixels[y * w + if on { w - 1 - x } else { x }];
                    assert_eq!(at(0, 0), bg);
                    assert_eq!(at(1, h / 2), track);
                    assert_eq!(at(w - 2, h / 2), track);
                    assert_ne!(at(0, h / 2), bg);
                    assert_eq!(at(0, h / 2), at(w - 1, h / 2));
                    assert_eq!(at(h / 2, h / 2), thumb);
                    assert_eq!(at(w / 2, h / 2), track);
                    let blended = |pixel| ![bg, track, thumb].contains(&pixel);
                    assert!((0..h / 2).any(|x| blended(at(x, 0))));
                    assert!((0..h / 2).any(|x| blended(at(x, h / 4)) && x > h / 6));
                    for y in 0..h / 2 {
                        for x in 0..w {
                            assert_eq!(at(x, y), at(x, h - 1 - y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn titlebar_metrics_are_per_face_and_first_character() {
        let fonts = crate::preferences::Fonts::defaults();
        let mut resources = RenderResources::default();
        let buffer = repaint::Buffer::new(null_mut(), 128, BAR).unwrap();
        let mut c = Surface::new(buffer.dc, 1.0, &fonts, &mut resources);
        METRIC_QUERIES.set(0);
        for (font, text, queries) in [
            (Font::Body, "", 0),
            (Font::Body, "File", 1),
            (Font::Body, "Find", 1),
            (Font::Small, "File", 2),
            (Font::Small, "設定", 3),
            (Font::Body, "File", 3),
        ] {
            c.title_text(0, font, fonts.size, 0xffffff, text);
            assert_eq!(METRIC_QUERIES.get(), queries);
        }
    }

    #[test]
    fn text_is_as_wide_as_gdi_draws_it_in_every_font() {
        let mut resources = RenderResources::default();
        for family in [
            "Yu Gothic UI",
            "Segoe UI",
            "Tahoma",
            "Arial",
            "Consolas",
            "MS Gothic",
            // GDI makes the bold and italic faces of these two itself. The second one is a bitmap.
            "Segoe UI Symbol",
            "MS Sans Serif",
        ] {
            for (dpi, size) in [(1.0, 14), (1.25, 14), (1.5, 18), (2.0, 11)] {
                let mut fonts = crate::preferences::Fonts::defaults();
                (fonts.family, fonts.size) = (family.into(), size);
                // The next surface deletes the fonts, and none may be selected by then.
                let buffer = repaint::Buffer::new(null_mut(), 8, 8).unwrap();
                let c = Surface::new(buffer.dc, dpi, &fonts, &mut resources);
                for font in [
                    Font::Body,
                    Font::Strong,
                    Font::Small,
                    Font::Status,
                    Font::Mono,
                ] {
                    for text in [
                        "",
                        "ws03",
                        "AVAWA To. fi…",
                        "作業用",
                        "ﾊﾔｯﾃｨ e\u{301} project-日本語",
                        "🧪👨‍👩‍👧‍👦 한국어 简体",
                        "a\tb",
                        "a\r\nb",
                        "a\0b\u{7f}\u{85}",
                    ] {
                        let units: Vec<_> = text.encode_utf16().collect();
                        let mut drawn = SIZE::default();
                        // SAFETY: the font set owns the font, and `units` holds the whole text.
                        unsafe {
                            SelectObject(c.dc, c.fonts[font as usize]);
                            let count = units.len() as i32;
                            GetTextExtentPoint32W(c.dc, units.as_ptr(), count, &mut drawn);
                            // As in a window, the measurement follows text in another font.
                            SelectObject(c.dc, c.fonts[Font::UiMono as usize]);
                        }
                        let drawn = (drawn.cx as f32 / dpi).ceil() as i32;
                        let measured = c.text_width(font, text);
                        assert_eq!(measured, drawn, "{family} {dpi} {font:?} {text:?}");
                        assert_eq!(measured == 0, text.is_empty(), "{family} {dpi} {text:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn long_tab_names_are_measured_once_for_each_font_and_scale() {
        let mut app = crate::app::tests::app();
        let long = format!("作業用🧪{}末尾0", "長いタイトルの確認".repeat(8));
        app.spaces[0].tabs[0].custom_name = Some(long);
        let tabs = app.workspace().tabs.len();
        let mut resources = RenderResources::default();
        for (dpi, size, family) in [
            (1.0, 14, "Yu Gothic UI"),
            (1.5, 14, "Yu Gothic UI"),
            (1.5, 18, "Yu Gothic UI"),
            (1.5, 18, "Segoe UI"),
        ] {
            app.font.size = size;
            app.font.family = family.into();
            let width = (app.width as f32 * dpi).round() as i32;
            let height = ((BAR + 41) as f32 * dpi).round() as i32;
            let paint = |resources: &mut RenderResources| {
                let mut buffer = repaint::Buffer::new(null_mut(), width, height).unwrap();
                // SAFETY: the buffer owns the DC.
                unsafe { SetBkMode(buffer.dc, TRANSPARENT as i32) };
                let mut c = Surface::new(buffer.dc, dpi, &app.font, resources);
                WIDTH_QUERIES.set(0);
                paint::headers(&app, &mut c, 0..tabs);
                drop(c);
                let pixels = buffer.dib.pixels().unwrap().to_vec();
                (WIDTH_QUERIES.get(), pixels)
            };
            let (_, expected) = paint(&mut RenderResources::default());
            let (first, pixels) = paint(&mut resources);
            assert!(first > tabs, "{first}");
            assert!(pixels == expected, "{dpi} {size} {family}");
            let (next, pixels) = paint(&mut resources);
            assert_eq!(next, 0);
            assert!(pixels == expected, "{dpi} {size} {family}");
        }
    }

    #[test]
    fn titlebar_reuses_metrics_and_matches_a_fresh_paint_after_settings_changes() {
        use crate::language::Choice::{English, Japanese};
        let mut app = App::empty(1120, 710, Arc::new(|| {}));
        let mut resources = RenderResources::default();
        for (dpi, size, family) in [
            (1.0, 14, "Yu Gothic UI"),
            (1.25, 14, "Yu Gothic UI"),
            (1.25, 18, "Yu Gothic UI"),
            (1.25, 18, "Segoe UI"),
        ] {
            app.font.size = size;
            app.font.family = family.into();
            let width = (app.width as f32 * dpi).round() as i32;
            let height = (BAR as f32 * dpi).round() as i32;
            let paint = |resources: &mut RenderResources| {
                let buffer = repaint::Buffer::new(null_mut(), width, height).unwrap();
                let mut pixels = vec![0u32; (width * height) as usize];
                let bytes = size_of_val(&*pixels) as i32;
                // SAFETY: the buffer owns the DC and the 32-bit bitmap until the copy completes.
                unsafe {
                    SetBkMode(buffer.dc, TRANSPARENT as i32);
                    let mut c = Surface::new(buffer.dc, dpi, &app.font, resources);
                    METRIC_QUERIES.set(0);
                    paint::titlebar(&app, &mut c);
                    GdiFlush();
                    assert_eq!(
                        GetBitmapBits(buffer.dib.bitmap(), bytes, pixels.as_mut_ptr().cast()),
                        bytes
                    );
                }
                (METRIC_QUERIES.get(), pixels)
            };
            for language in [Japanese, English] {
                language.apply();
                let (_, expected) = paint(&mut RenderResources::default());
                let (first, pixels) = paint(&mut resources);
                assert!(first > 0);
                assert!(pixels == expected, "{dpi} {size} {family} {language:?}");
                let (next, pixels) = paint(&mut resources);
                assert_eq!(next, 0);
                assert!(pixels == expected, "{dpi} {size} {family} {language:?}");
            }
        }
    }

    #[test]
    fn settings_label_aligns_with_the_titlebar_icon_across_fonts_and_dpi() {
        let _graphics = GdiPlus::start().unwrap();
        let mut app = App::empty(640, 400, Arc::new(|| {}));
        app.appearance.selected = crate::theme::THEMES[0];
        app.hover = Target::Settings;
        // SAFETY: メモリ DC のビットマップと書体は選択解除してから解放する。
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 1280, 80);
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut renderer = RenderResources::default();
            for family in ["BIZ UDゴシック", "Yu Gothic UI", "Meiryo"] {
                if !installed(family) {
                    continue;
                }
                app.font.family = family.into();
                for size in [12, 13, 14, 18] {
                    app.font.size = size;
                    for dpi in [1.0, 1.25, 1.5, 2.0] {
                        let saved = SaveDC(dc);
                        let mut c = Surface::new(dc, dpi, &app.font, &mut renderer);
                        paint::titlebar(&app, &mut c);
                        let mut rows = (0..c.px(BAR)).filter(|&y| {
                            (c.px(TOGGLE_X + 72)..c.px(TOGGLE_X + 117))
                                .any(|x| GetPixel(dc, x, y) & 0xff00 > 0x8000)
                        });
                        let top = rows.clone().next().unwrap();
                        let end = rows.next_back().unwrap() + 1;
                        RestoreDC(dc, saved);
                        assert!(
                            (top + end - c.px(BAR)).abs() <= 3,
                            "{family} {size} {dpi}: {top}..{end}"
                        );
                    }
                }
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }

    #[test]
    fn titlebar_has_complete_maximize_and_restore_outlines_at_mixed_dpi() {
        let _graphics = GdiPlus::start().unwrap();
        let mut app = App::empty(640, 400, Arc::new(|| {}));
        app.appearance.selected = crate::theme::THEMES[0];
        let x = app.width - 92;
        let ink = rgb(0xe1e8ef);
        // Render off-screen with the same GDI code used by WM_PAINT.
        unsafe {
            let display = GetDC(null_mut());
            let dc = CreateCompatibleDC(display);
            let bitmap = CreateCompatibleBitmap(display, 1280, 80);
            let old = SelectObject(dc, bitmap);
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let saved = SaveDC(dc);
                let mut renderer = RenderResources::default();
                let mut c = Surface::new(dc, scale, &app.font, &mut renderer);
                app.maximized = false;
                paint::titlebar(&app, &mut c);
                let pixel = |a: i32, b: i32| {
                    GetPixel(
                        dc,
                        ((x + a) as f32 * scale).round() as i32,
                        (b as f32 * scale).round() as i32,
                    )
                };
                for i in 0..11 {
                    assert_eq!(pixel(18 + i, 15), ink);
                    assert_eq!(pixel(18 + i, 25), ink);
                    assert_eq!(pixel(18, 15 + i), ink);
                    assert_eq!(pixel(28, 15 + i), ink);
                }
                assert_ne!(pixel(23, 20), ink);
                app.maximized = true;
                paint::titlebar(&app, &mut c);
                for (a, b) in [
                    (20, 14),
                    (28, 14),
                    (28, 22),
                    (17, 17),
                    (25, 17),
                    (17, 25),
                    (25, 25),
                ] {
                    assert_eq!(pixel(a, b), ink);
                }
                assert_ne!(pixel(21, 21), ink);
                RestoreDC(dc, saved);
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(null_mut(), display);
        }
    }
}
