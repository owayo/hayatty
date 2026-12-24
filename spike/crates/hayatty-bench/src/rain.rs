//! Green letters that fall from the top of the screen, for `make measure-ui` and the
//! comparison with Ghostty. Letters, colors and speeds follow from the column, the row and
//! the frame number, so every run writes the same bytes to a screen of the same size.

use std::fmt::Write as _;

/// Every halfwidth katakana letter except the small ones, then digits and symbols. Voiced
/// sounds need a second cell for their mark, so they are left out. Each of these takes one cell.
const GLYPHS: &str = "ｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄﾅﾆﾇﾈﾉﾊﾋﾌﾍﾎﾏﾐﾑﾒﾓﾔﾕﾖﾗﾘﾙﾚﾛﾜｦﾝ0123456789:.=*+-<>";
type Color = [u8; 3];
const HEAD: Color = [220, 255, 220];
const TAIL: [Color; 7] = [
    [0, 255, 70],
    [0, 220, 60],
    [0, 185, 50],
    [0, 150, 41],
    [0, 115, 32],
    [0, 80, 23],
    [0, 48, 14],
];

/// Scramble a number into 32 bits, so that neighboring cells look unrelated.
fn mix(n: usize) -> usize {
    const MASK: u64 = u32::MAX as u64;
    let n = n as u64;
    let n = ((n ^ 61 ^ (n >> 16)) * 9) & MASK;
    let n = ((n ^ (n >> 4)) * 0x27d4_eb2d) & MASK;
    (n ^ (n >> 15)) as usize
}

/// The letters that fall in one column.
struct Stream {
    length: usize,
    /// How many frames it takes to fall by one row.
    step: usize,
    /// How many rows pass before the same letters start again.
    period: usize,
    start: usize,
}

impl Stream {
    fn new(col: usize, rows: usize) -> Self {
        let length = 10 + mix(col) % 19;
        let period = length + 6 + mix(col + 2000) % (rows / 2).max(1);
        Self {
            length,
            step: 1 + mix(col + 1000) % 3,
            period,
            start: mix(col + 3000) % period,
        }
    }

    fn color(&self, frame: usize, row: usize) -> Option<Color> {
        let head = self.start + frame / self.step;
        let behind = (head as i64 - row as i64).rem_euclid(self.period as i64) as usize;
        match behind {
            0 => Some(HEAD),
            n if n < self.length => Some(TAIL[(n - 1) * TAIL.len() / (self.length - 1)]),
            _ => None,
        }
    }
}

fn glyph(glyphs: &[char], frame: usize, col: usize, row: usize) -> char {
    let place = mix(col * 131 + row * 7919);
    // One letter in eight keeps changing every five frames.
    let turn = if place.is_multiple_of(8) {
        (frame + place) / 5
    } else {
        0
    };
    glyphs[mix(place + turn) % glyphs.len()]
}

/// The first frame clears the screen and fills it. The others write only the cells that changed.
pub fn clip(cols: usize, rows: usize, frames: usize) -> Vec<String> {
    let glyphs: Vec<char> = GLYPHS.chars().collect();
    let streams: Vec<_> = (0..cols).map(|col| Stream::new(col, rows)).collect();
    let mut shown = vec![None; cols * rows];
    let draw = |frame| {
        let mut out = String::from(if frame == 0 { "\x1b[2J" } else { "" });
        let (mut pen, mut cursor) = (None, None);
        for (i, shown) in shown.iter_mut().enumerate() {
            let (row, col) = (i / cols, i % cols);
            let color = streams[col].color(frame, row);
            let cell = color.map(|color| (color, glyph(&glyphs, frame, col, row)));
            if std::mem::replace(shown, cell) == cell {
                continue;
            }
            if cursor != Some((row, col)) {
                write!(out, "\x1b[{};{}H", row + 1, col + 1).unwrap();
            }
            if let Some(color @ [r, g, b]) = color
                && pen != Some(color)
            {
                write!(out, "\x1b[38;2;{r};{g};{b}m").unwrap();
                pen = Some(color);
            }
            out.push(cell.map_or(' ', |(_, glyph)| glyph));
            cursor = Some((row, col + 1));
        }
        out
    };
    (0..frames).map(draw).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_run_writes_the_same_bytes() {
        // Given the letters of the script in owayo/hayatty#360, this wrote the same bytes.
        let bytes = clip(120, 40, 90).concat().into_bytes();
        assert_eq!(bytes.len(), 1_781_290);
        let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &b| {
            (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        assert_eq!(hash, 0x8e01_db07_e36c_a9c4);
    }

    #[test]
    fn the_first_frame_shows_every_letter() {
        let frame = &clip(120, 40, 1)[0];
        let missing: String = GLYPHS.chars().filter(|&c| !frame.contains(c)).collect();
        assert_eq!(missing, "");
        // Halfwidth katakana, from the first letter to the last one before the sound marks.
        let kana = ('\u{ff71}'..='\u{ff9d}').chain(['\u{ff66}']);
        assert!(kana.into_iter().all(|c| GLYPHS.contains(c)));
    }

    #[test]
    fn small_screens_do_not_stop_the_generator() {
        assert_eq!(clip(3, 1, 4).len(), 4);
    }
}
