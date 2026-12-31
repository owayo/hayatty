//! 分割先のプレビュー。端末の上に色と境界線を重ね、画素を移してよい行を決める。
use super::Canvas;
use crate::app::{App, Target, panes::Axis};
use std::ops::Range;

const BORDER: i32 = 2;

// Reapply the tint only where the terminal has just repainted the background.
pub(crate) fn split_preview(app: &App, c: &mut impl Canvas, band: Range<i32>) {
    let Target::Split(axis) = app.hover else {
        return;
    };
    let Ok(area) = app.split_destination(axis) else {
        return;
    };
    let y = area.top.max(band.start);
    let h = (area.top + area.height).min(band.end) - y;
    if h <= 0 {
        return;
    }
    let ink = app.colors().accent;
    c.rows(Some(app.font.line_height()));
    c.tint([area.left, y, area.width, h], ink, 36);
    match axis {
        Axis::Right => c.rect(area.left, y, BORDER, h, 0, ink),
        Axis::Down if y == area.top => {
            c.rect(area.left, y, area.width, BORDER.min(h), 0, ink);
        }
        _ => {}
    }
    c.rows(None);
}

/// ペインを分けていない画面で、プレビューが行ごとに付ける色と境界線。
#[cfg(any(windows, test))]
pub(crate) struct PreviewRows {
    tinted: Range<i32>,
    // 右への分割の境界線は、どの行でも同じ所を通る。
    border: Range<i32>,
    height: i32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, PartialEq)]
enum Shade {
    Plain,
    Tinted,
    /// 境界線が入るか、行の途中で色が変わる。
    Mixed,
}

#[cfg(any(windows, test))]
impl PreviewRows {
    pub(crate) fn new(app: &App) -> Option<Self> {
        let Target::Split(axis) = app.hover else {
            return None;
        };
        let area = app.split_destination(axis).ok()?;
        let border = match axis {
            Axis::Right => 0,
            Axis::Down => BORDER,
        };
        Some(Self {
            tinted: area.top..area.top + area.height,
            border: area.top..area.top + border,
            height: app.font.line_height(),
        })
    }

    fn shade(&self, row: usize) -> Shade {
        let top = crate::app::TOP + row as i32 * self.height;
        let bottom = top + self.height;
        if bottom <= self.tinted.start || self.tinted.end <= top {
            Shade::Plain
        } else if top < self.tinted.start || self.tinted.end < bottom || self.border.contains(&top)
        {
            Shade::Mixed
        } else {
            Shade::Tinted
        }
    }

    /// `source` の行の画素を `row` に移すと、色か境界線が合わなくなる。
    pub(crate) fn moved(&self, source: usize, row: usize) -> bool {
        let shade = self.shade(row);
        source != row && (shade == Shade::Mixed || shade != self.shade(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::TOP,
        paint::{Font, UiIcon},
    };

    /// 高さ 1 ごとに、境界線、分割先、分割先の外の 3 か所の画素を持つ画面。
    struct Lines {
        columns: [i32; 3],
        pixels: Vec<[u32; 3]>,
    }

    impl Lines {
        fn cells(&mut self, [x, y, w, h]: [i32; 4], mut draw: impl FnMut(&mut u32)) {
            for line in &mut self.pixels[(y - TOP) as usize..(y - TOP + h) as usize] {
                for (pixel, at) in line.iter_mut().zip(self.columns) {
                    if (x..x + w).contains(&at) {
                        draw(pixel);
                    }
                }
            }
        }
    }

    impl Canvas for Lines {
        fn tint(&mut self, area: [i32; 4], _: u32, _: u8) {
            // 二重に重ねると、違う値になる。
            self.cells(area, |pixel| {
                *pixel = pixel.wrapping_mul(31).wrapping_add(7)
            });
        }
        fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, _: i32, color: u32) {
            self.cells([x, y, w, h], |pixel| *pixel = color);
        }
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
        fn text_width(&self, _: Font, _: &str) -> i32 {
            0
        }
        fn text(&mut self, _: i32, _: i32, _: Font, _: u32, _: &str) {}
    }

    // 帯の背景と文字を描いてから色を重ねる、実際の順番と同じ。
    fn paint(a: &App, screen: &mut Lines, rows: Range<usize>, text: &[u32]) {
        let lh = a.font.line_height();
        for row in rows.clone() {
            let y = TOP + row as i32 * lh;
            for dy in 0..lh {
                let ink = 1000 * text[row] + dy as u32;
                screen.rect(0, y + dy, a.width, 1, 0, ink);
            }
        }
        let top = TOP + rows.start as i32 * lh;
        split_preview(a, screen, top..TOP + rows.end as i32 * lh);
    }

    #[test]
    fn scrolled_rows_keep_one_tint_and_one_border_in_both_directions() {
        let mut a = crate::app::tests::app();
        let rows = a.tab().term.rows();
        let lh = a.font.line_height() as usize;
        for axis in [Axis::Right, Axis::Down] {
            a.hover = Target::Split(axis);
            let area = a.split_destination(axis).unwrap();
            let border = match axis {
                Axis::Right => rows / 2,
                Axis::Down => (area.top - TOP) as usize / lh,
            };
            assert!((3..rows - 3).contains(&border), "{border}");
            let preview = PreviewRows::new(&a).unwrap();
            let blank = || Lines {
                columns: [area.left, area.left + 9, area.left - 1],
                pixels: vec![[0; 3]; rows * lh],
            };
            for (start, end) in [
                (0, rows),
                (2, rows - 2),
                (0, border),
                (border, rows),
                (border + 1, rows),
                (border - 1, border + 2),
            ] {
                for shift in [-3isize, -2, -1, 1, 2, 3] {
                    if shift.unsigned_abs() >= end - start {
                        continue;
                    }
                    let label = format!("{axis:?} {start}..{end} by {shift}");
                    let mut text: Vec<_> = (1..=rows as u32).collect();
                    let mut screen = blank();
                    paint(&a, &mut screen, 0..rows, &text);
                    let (pixels, old) = (screen.pixels.clone(), text.clone());
                    let mut painted = 0;
                    for row in start..end {
                        let source = row.wrapping_add_signed(-shift);
                        if (start..end).contains(&source) {
                            text[row] = old[source];
                            screen.pixels[row * lh..(row + 1) * lh]
                                .copy_from_slice(&pixels[source * lh..(source + 1) * lh]);
                            if !preview.moved(source, row) {
                                continue;
                            }
                            painted += 1;
                        } else {
                            text[row] = 100 + row as u32;
                        }
                        paint(&a, &mut screen, row..row + 1, &text);
                    }
                    let mut expected = blank();
                    paint(&a, &mut expected, 0..rows, &text);
                    let wrong = screen
                        .pixels
                        .iter()
                        .zip(&expected.pixels)
                        .position(|(a, b)| a != b);
                    assert_eq!(wrong.map(|y| (y / lh, y % lh)), None, "{label}");
                    // 境界を越えた行と、境界線のある行だけを描き直す。
                    let limit = match axis {
                        Axis::Right => 0,
                        Axis::Down => shift.unsigned_abs() + 1,
                    };
                    assert!(painted <= limit, "{label}: {painted}");
                    if axis == Axis::Down && (start, end) == (0, rows) {
                        assert_eq!(painted, limit, "{label}");
                    }
                }
            }
        }
        a.hover = Target::None;
        assert!(PreviewRows::new(&a).is_none());
    }

    #[test]
    fn a_boundary_inside_a_row_never_travels_with_its_pixels() {
        let preview = PreviewRows {
            tinted: TOP + 25..TOP + 75,
            border: TOP + 25..TOP + 27,
            height: 10,
        };
        let shades = [
            (0, Shade::Plain),
            (1, Shade::Plain),
            (2, Shade::Mixed),
            (3, Shade::Tinted),
            (6, Shade::Tinted),
            (7, Shade::Mixed),
            (8, Shade::Plain),
        ];
        for (row, shade) in shades {
            assert!(preview.shade(row) == shade, "{row}");
            assert!(!preview.moved(row, row));
            for (source, other) in shades {
                let kept = shade == other && shade != Shade::Mixed;
                assert_eq!(preview.moved(source, row), source != row && !kept);
            }
        }
    }
}
