//! Read just the active pane, only while UI Automation is querying it. The COM
//! objects keep endpoints, never a reference to App, Terminal, or screen text.
use super::*;
use crate::app::{PAD, TOP};
use hayatty_vt::{WidthKind, style::attr};
use std::ffi::c_void;
use unicode_segmentation::UnicodeSegmentation;

unsafe extern "C" {
    fn hayatty_uia_object(hwnd: HWND, w: WPARAM, l: LPARAM) -> LRESULT;
    fn hayatty_uia_disconnect(hwnd: HWND);
    fn hayatty_uia_queue_name(message: u32);
    fn hayatty_uia_notify(hwnd: HWND);
}

pub(super) const TAB_CHANGED: u32 = WM_APP + 2;

pub(crate) fn selected_tab_changed() {
    // Do not enter UIA with a live mutable borrow of App. This posts at most
    // one message, and only if WM_GETOBJECT has already created a provider.
    unsafe { hayatty_uia_queue_name(TAB_CHANGED) }
}

pub(super) fn notify(hwnd: HWND) {
    // SAFETY: called by this window's message loop after selection completed.
    unsafe { hayatty_uia_notify(hwnd) }
}

pub(super) fn object(hwnd: HWND, w: WPARAM, l: LPARAM) -> LRESULT {
    // UiaRootObjectId. Compare only the low 32 bits (32-bit clients).
    if l as i32 == -25 && with_app(|_| ()).is_some() {
        // SAFETY: called from this window's procedure on its owning thread.
        unsafe { hayatty_uia_object(hwnd, w, l) }
    } else {
        unsafe { DefWindowProcW(hwnd, WM_GETOBJECT, w, l) }
    }
}

pub(super) fn disconnect(hwnd: HWND) {
    // SAFETY: WM_DESTROY runs on the same thread, before STATE is dropped.
    unsafe { hayatty_uia_disconnect(hwnd) }
}

#[repr(C)]
struct Position {
    offset: i32, // UTF-16 offset at the start of a grapheme (or CRLF)
    row: i32,
    column: i32,
}

#[derive(Default)]
struct Screen {
    text: Vec<u16>,
    positions: Vec<Position>,
    caret: i32,
}

impl Screen {
    fn push(&mut self, row: usize, column: usize, text: &str) {
        self.positions.push(Position {
            offset: self.text.len() as i32,
            row: row as i32,
            column: column as i32,
        });
        self.text.extend(text.encode_utf16());
    }

    fn line(&mut self, row: usize, text: &str, mut column: usize, cols: usize) -> usize {
        for glyph in text.graphemes(true) {
            let width = usize::from(hayatty_vt::width::char_width(glyph.chars().next().unwrap()));
            if column + width > cols {
                break;
            }
            self.push(row, column, glyph);
            column += width;
        }
        column
    }

    fn read(app: &App) -> Self {
        let mut screen = Self::default();
        let tab = app.tab();
        let (cols, rows) = (tab.term.cols(), tab.term.rows());
        let mut count = 0;
        if app.settings || app.mcp_panel.is_some() || app.rename.is_some() {
            // Never expose the terminal under a modal or its input fields.
        } else if let Some(filter) = &tab.filter {
            for text in filter.visible_rows(app.filter_rows()) {
                let end = screen.line(count, text, 0, app.size().0);
                screen.push(count, end, "\r\n");
                count += 1;
            }
        } else {
            let (cursor, shape) = app.display_cursor();
            let mut marked = if shape.is_some()
                && tab.history.rows.is_empty()
                && tab.shell.is_some()
                && !app.searching()
                && app.font.menu.is_none()
            {
                app.marked.as_str()
            } else {
                ""
            };
            let styles = app.display_styles();
            for row in 0..rows {
                let mut col = 0;
                if row < tab.history.rows.len() {
                    let mut cells = tab.history.row_cells(row);
                    for span in tab.history.row_spans(row) {
                        let stop = col + usize::from(span.cells);
                        while col < stop {
                            let Some((glyph, width)) = cells.next() else {
                                break;
                            };
                            if span.style.attrs & attr::HIDDEN == 0 {
                                screen.push(row, col, glyph);
                            } else {
                                for i in 0..usize::from(width) {
                                    screen.push(row, col + i, " ");
                                }
                            }
                            col += usize::from(width);
                        }
                    }
                } else {
                    // display_row and display_styles use the held frame during
                    // synchronized output. Never read through it to the live grid.
                    let (cells, used, extra) = app.display_row(row - tab.history.rows.len());
                    let mut overlay = None;
                    if !marked.is_empty() && row >= cursor.0 {
                        // Match draw_preedit: wrap at grapheme boundaries, moving
                        // the start left only on the last row.
                        let start = if row == cursor.0 { cursor.1 } else { 0 };
                        let limit = if row + 1 == rows {
                            cols
                        } else {
                            cols.saturating_sub(start)
                        };
                        let (mut width, mut bytes) = (0, 0);
                        for glyph in marked.graphemes(true) {
                            let w = usize::from(hayatty_vt::width::char_width(
                                glyph.chars().next().unwrap(),
                            ));
                            if width + w > limit {
                                break;
                            }
                            width += w;
                            bytes += glyph.len();
                        }
                        if width > 0 {
                            overlay = Some((start.min(cols - width), &marked[..bytes]));
                        }
                        marked = &marked[bytes..];
                    }
                    let end = used
                        .min(cells.len())
                        .min(cols)
                        .max(overlay.map_or(0, |(x, _)| x + 1));
                    while col < end {
                        if let Some((start, text)) = overlay
                            && col == start
                        {
                            col = screen.line(row, text, col, cols);
                            overlay = None;
                            continue;
                        }
                        let mut buf = [0; 4];
                        let mut glyph = " ";
                        let mut width = 1;
                        if let Some(cell) = cells.get(col) {
                            let wide = cell.kind() == WidthKind::WideLeft;
                            let cut = wide && overlay.is_some_and(|(start, _)| start == col + 1);
                            let visible = styles
                                .get(cell.style() as usize)
                                .is_some_and(|style| style.attrs & attr::HIDDEN == 0);
                            if !cut
                                && visible
                                && !matches!(cell.kind(), WidthKind::WideRight | WidthKind::WrapPad)
                            {
                                if cell.is_cluster() {
                                    if let Some(extra) = extra {
                                        glyph = extra.cluster(cell.codepoint());
                                    }
                                } else if cell.codepoint() != 0 {
                                    glyph = char::from_u32(cell.codepoint())
                                        .unwrap_or(char::REPLACEMENT_CHARACTER)
                                        .encode_utf8(&mut buf);
                                }
                                width += usize::from(wide);
                            }
                        }
                        screen.push(row, col, glyph);
                        col += width;
                    }
                }
                screen.push(row, col, "\r\n");
                count += 1;
            }
            if tab.history.rows.is_empty() {
                screen.caret = screen
                    .positions
                    .partition_point(|pos| {
                        (pos.row, pos.column) <= (cursor.0 as i32, cursor.1 as i32)
                    })
                    .saturating_sub(1) as i32;
            }
        }
        screen.push(count, 0, ""); // end of document, including the empty case
        screen
    }
}

// Shared with accessibility.cpp. All pointers are borrowed until the end of
// this one COM call. Nothing in the snapshot points back into the application.
#[repr(C)]
struct View {
    owner: *mut c_void,
    text: *const u16,
    positions: *const Position,
    workspace: usize,
    tab: usize,
    length: i32,
    count: i32,
    caret: i32,
    left: i32,
    top: i32,
    width: f64,
    height: i32,
    columns: i32,
    rows: i32,
    focused: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hayatty_uia_view(view: *mut View, request: i32) -> bool {
    // Reads are confined to the UI thread. If a reentrant query interrupts an
    // exclusive borrow, state() fails without inspecting partially updated data.
    with_app(|app| {
        let area = app.pane_area();
        let tab = app.tab();
        let scale = app.display_scale();
        let (left, top, cols, rows) = if tab.filter.is_some() {
            (app.left(), TOP + 91, app.size().0, app.filter_rows())
        } else {
            (area.left, area.top, tab.term.cols(), tab.term.rows())
        };
        let mut result = View {
            owner: null_mut(),
            text: null(),
            positions: null(),
            workspace: app.workspace().id,
            tab: tab.id,
            length: 0,
            count: 0,
            caret: 0,
            left: ((left + PAD) as f32 * scale).round() as i32,
            top: app.row_grid().device(top),
            width: f64::from(app.font.cell_width()) * f64::from(scale),
            height: app.row_grid().pixels(),
            columns: cols as i32,
            rows: rows as i32,
            focused: i32::from(
                app.focused && !app.settings && app.mcp_panel.is_none() && app.rename.is_none(),
            ),
        };
        if request != 0 {
            let data = Box::new(if request == 1 {
                Screen {
                    text: tab.display_name().encode_utf16().collect(),
                    ..Default::default()
                }
            } else {
                Screen::read(app)
            });
            result.text = data.text.as_ptr();
            result.length = data.text.len() as i32;
            result.positions = data.positions.as_ptr();
            result.count = data.positions.len().saturating_sub(1) as i32;
            result.caret = data.caret;
            result.owner = Box::into_raw(data).cast();
        }
        // SAFETY: the provider owns a writable View for the duration of this call.
        unsafe { view.write(result) };
    })
    .is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hayatty_uia_release(owner: *mut c_void) {
    // SAFETY: the noncopyable C++ View hands this allocation back exactly once.
    unsafe { drop(Box::from_raw(owner.cast::<Screen>())) }
}

#[cfg(test)]
#[path = "tests/accessibility.rs"]
mod tests;
