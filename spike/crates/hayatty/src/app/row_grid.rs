//! The rows of the terminal in device pixels.
//!
//! A row takes a whole number of pixels, so that scrolling can move them at any
//! scale. Painting and hit testing keep the logical position `TOP + row * line`.
//! Only the conversion differs from the rest of the window. The height rounds up,
//! which keeps those positions clear of the status bar below the rows.
use super::{App, TOP};

#[derive(Clone, Copy)]
pub(crate) struct RowGrid {
    scale: f32,
    line: i32,
    pixels: i32,
    top: i32,
}

impl RowGrid {
    pub(crate) fn new(line: i32, scale: f32) -> Self {
        Self {
            scale,
            line,
            // A scale is a multiple of 1/96, so 0.01 only absorbs rounding errors.
            pixels: (line as f32 * scale - 0.01).ceil() as i32,
            top: (TOP as f32 * scale).round() as i32,
        }
    }

    fn px(self, n: i32) -> i32 {
        (n as f32 * self.scale).round() as i32
    }

    /// The height of a row in device pixels.
    pub(crate) fn pixels(self) -> i32 {
        self.pixels
    }

    /// The device pixel of a logical position in the rows.
    pub(crate) fn device(self, y: i32) -> i32 {
        let y = y - TOP;
        self.top + y.div_euclid(self.line) * self.pixels + self.px(y.rem_euclid(self.line))
    }

    /// The logical position of a device pixel in the rows.
    #[cfg(any(windows, test))]
    fn logical(self, y: i32) -> i32 {
        let y = y - self.top;
        let rest = (y.rem_euclid(self.pixels) as f32 / self.scale) as i32;
        TOP + y.div_euclid(self.pixels) * self.line + rest.min(self.line - 1)
    }

    /// The number of whole rows above a logical position in the window.
    pub(super) fn rows_above(self, bottom: i32) -> i32 {
        (self.px(bottom) - self.top) / self.pixels
    }

    /// The first logical position in the window that leaves room for the rows.
    pub(super) fn bottom_of(self, rows: i32) -> i32 {
        let mut bottom = TOP + ((rows * self.pixels) as f32 / self.scale) as i32 - 1;
        while self.rows_above(bottom) < rows {
            bottom += 1;
        }
        bottom
    }
}

/// The rows while they are painted. Rules, blocks and dots convert several positions
/// in every cell, so those inside a row come from a table.
#[cfg(windows)]
pub(crate) struct RowTable {
    grid: RowGrid,
    inside: [i32; Self::LINE + 1],
}

#[cfg(windows)]
impl RowTable {
    /// More than the tallest row in logical pixels, which is twice as high as wide.
    const LINE: usize = 64;

    pub(crate) fn new(line: i32, scale: f32) -> Self {
        debug_assert!(line as usize <= Self::LINE);
        let grid = RowGrid::new(line, scale);
        Self {
            grid,
            inside: std::array::from_fn(|n| match n as i32 {
                n if n < line => grid.px(n),
                _ => grid.pixels,
            }),
        }
    }

    /// The device pixels from the top of a row to a logical offset in it.
    pub(crate) fn offset(&self, n: i32) -> i32 {
        self.inside[n as usize]
    }

    /// The same as `RowGrid::device`.
    pub(crate) fn device(&self, y: i32) -> i32 {
        let y = y - TOP;
        let row = y.div_euclid(self.grid.line);
        self.grid.top + row * self.grid.pixels + self.offset(y - row * self.grid.line)
    }
}

impl App {
    pub(crate) fn row_grid(&self) -> RowGrid {
        RowGrid::new(self.font.line_height(), self.display_scale)
    }

    fn window_grid_bottom(&self) -> i32 {
        if self.split_view() {
            TOP + self.whole_area().height
        } else {
            self.grid_bottom()
        }
    }

    /// Where the rest of the window sees a logical position in the rows.
    pub(super) fn window_y(&self, y: i32) -> i32 {
        if (TOP..self.window_grid_bottom()).contains(&y) {
            (self.row_grid().device(y) as f32 / self.display_scale).round() as i32
        } else {
            y
        }
    }

    /// The logical position of a device pixel, as hit testing expects it.
    #[cfg(windows)]
    pub(crate) fn pointer(&self, x: i32, y: i32) -> (i32, i32) {
        let plain = |n: i32| (n as f32 / self.display_scale) as i32;
        let (column, grid) = (plain(x), self.row_grid());
        let rows = grid.device(TOP)..grid.device(self.window_grid_bottom());
        // Menus and other panels cover the rows in the coordinates of the window.
        let covered = self.settings
            || self.filtering()
            || self.menu.is_some()
            || self.rename.is_some()
            || self.font.menu.is_some()
            || self.grid_picker.is_some()
            || self.mcp_panel.is_some();
        // A drag can leave the terminal sideways and still selects its rows.
        let inside = column >= self.left() || self.selecting;
        let y = if covered || !inside {
            plain(y)
        } else if y < rows.start {
            plain(y).min(TOP - 1)
        } else if y >= rows.end {
            plain(y).max(self.window_grid_bottom())
        } else {
            grid.logical(y)
        };
        (column, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;

    // The standard scales, and custom ones that Windows accepts.
    const SCALES: [f32; 8] = [1., 1.25, 1.5, 1.75, 2., 101. / 96., 106. / 96., 130. / 96.];

    fn scaled(size: i32, scale: f32) -> App {
        let mut a = app();
        a.font.terminal_size = size;
        a.set_display_scale(scale);
        a.resize(900, 600);
        a
    }

    #[test]
    fn replies_and_window_sizes_use_the_height_on_the_screen() {
        for size in 10..=24 {
            for scale in SCALES {
                let a = scaled(size, scale);
                let label = format!("size {size}, scale {scale}");
                let (cols, rows) = a.size();
                let grid = a.row_grid();
                assert_eq!(rows, a.tab().term.rows(), "{label}");
                let config = a.tab().term.reply_config();
                assert_eq!(i32::from(config.cell_height_px), grid.pixels(), "{label}");
                assert_eq!(config.grid_px.1 as i32, rows as i32 * grid.pixels());
                // The rows end above the status bar, on the screen and in hit testing.
                let end = grid.device(a.grid_bottom());
                assert!(end <= grid.px(a.height - crate::app::BOTTOM), "{label}");
                assert!(a.grid_bottom() <= a.height - crate::app::BOTTOM, "{label}");
                // Asking for this grid gives a window that holds exactly that.
                let max = (i32::MAX, i32::MAX);
                let (w, h) = a
                    .grid_window_size(cols as i32, rows as i32, (0, 0), max)
                    .unwrap();
                assert_eq!(a.grid_for(w, h), (cols, rows), "{label}");
                assert!(a.grid_for(w, h - 1).1 < rows, "{label}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn every_pixel_of_a_row_points_at_its_cells() {
        for (size, scale) in [
            (13, 1.),
            (12, 1.25),
            (15, 1.25),
            (13, 1.5),
            (11, 1.75),
            (21, 1.75),
            (14, 106. / 96.),
        ] {
            let mut a = scaled(size, scale);
            let grid = a.row_grid();
            let x = grid.px(a.left() + crate::app::PAD + 20);
            let rows = a.tab().term.rows();
            let bottom = grid.device(a.grid_bottom());
            for y in grid.device(TOP)..bottom {
                let (left, top) = a.pointer(x, y);
                let (row, _) = a.pointer_cell(left, top).unwrap();
                let logical = TOP + row as i32 * a.font.line_height();
                let start = grid.device(logical);
                assert!(
                    (start..start + grid.pixels()).contains(&y),
                    "{size}, {scale}, {y}"
                );
            }
            // Outside the rows, and under a menu, the window keeps its own coordinates.
            let last = grid.device(TOP + (rows as i32 - 1) * a.font.line_height()) + 1;
            let plain = (last as f32 / scale) as i32;
            assert_eq!(a.pointer(0, last).1, plain);
            assert!(a.pointer(x, bottom).1 >= a.grid_bottom());
            assert!(a.pointer(x, grid.device(TOP) - 1).1 < TOP);
            a.settings = true;
            assert_eq!(a.pointer(x, last).1, plain);
        }
    }

    #[test]
    fn rows_take_whole_pixels_and_convert_back() {
        for size in 10..=24 {
            let line = (size * 3 + 2) / 5 * 2;
            for scale in SCALES {
                let grid = RowGrid::new(line, scale);
                #[cfg(windows)]
                let table = RowTable::new(line, scale);
                let mut next = grid.device(TOP);
                for row in 0..120 {
                    let top = grid.device(TOP + row * line);
                    assert_eq!(top, next, "size {size}, scale {scale}, row {row}");
                    next = top + grid.pixels();
                    for y in top..next {
                        let logical = grid.logical(y);
                        assert_eq!((logical - TOP) / line, row, "size {size}, scale {scale}");
                    }
                    // Every logical position converts to a pixel of its own row.
                    for y in TOP + row * line..TOP + (row + 1) * line {
                        assert!((top..next).contains(&grid.device(y)));
                        #[cfg(windows)]
                        assert_eq!(table.device(y), grid.device(y));
                    }
                    #[cfg(windows)]
                    assert_eq!(top + table.offset(line), next);
                }
                for rows in 2..200 {
                    let bottom = grid.bottom_of(rows);
                    assert_eq!(grid.rows_above(bottom), rows, "size {size}, scale {scale}");
                    assert!(grid.rows_above(bottom - 1) < rows);
                }
            }
        }
    }
}
