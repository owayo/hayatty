//! Play a synthetic clip at a fixed rate. `video` gives every cell its own pair of 24-bit
//! colors, as tools that show images as text do, so reusing a few colors cannot hide the cost.
//! `rain` changes some of the cells in every frame and draws letters that are not ASCII.
use super::{END, distribution, measured, rain, samples, wait};
use crate::{platform, shell::Output};
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

/// Names the clip that this app plays.
pub(super) const TRIAL: &str = "HAYATTY_MEASURE_VIDEO";
pub(super) const CLIPS: [&str; 2] = ["video", "rain"];
const FPS: u32 = 30;
const FRAMES: u32 = FPS * 3;
static CLIP: OnceLock<Vec<String>> = OnceLock::new();

pub(super) fn enabled() -> bool {
    env::var_os(TRIAL).is_some()
}

/// Fill the screen with upper half blocks, which show two pixels per cell.
/// No two cells share their colors on screens up to 256 columns wide.
/// Keep the colors in step with `rainbow` in `scripts/compare-ghostty.py`.
pub(super) fn frame(cols: usize, rows: usize, shift: usize) -> String {
    let mut out = "\x1b[H".to_owned();
    for r in 0..rows {
        for c in 0..cols {
            let [r1, g1, b1] = [c + shift, c * 2 + r + shift, c * 3 + r].map(|n| n % 256);
            let [r2, g2, b2] = [c * 5 + shift, c + r * 3 + shift, r + shift].map(|n| n % 256);
            write!(out, "\x1b[38;2;{r1};{g1};{b1};48;2;{r2};{g2};{b2}m▀").unwrap();
        }
        // Stay on the last row, so that no frame scrolls.
        out.push_str(if r + 1 < rows {
            "\x1b[0m\r\n"
        } else {
            "\x1b[0m\r"
        });
    }
    out
}

/// A short loop. Every cell changes from one frame to the next.
fn rainbow(cols: usize, rows: usize) -> Vec<String> {
    (0..12).map(|i| frame(cols, rows, i * 3)).collect()
}

pub(super) fn play(send: impl Fn(Output) -> bool) {
    let frames = CLIP.get().expect("built by the session");
    let start = Instant::now();
    for i in 0..FRAMES {
        let data = frames[i as usize % frames.len()].as_bytes();
        if !send(Output::from_bytes(data)) {
            return;
        }
        let next = start + Duration::from_secs(1) * (i + 1) / FPS;
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    send(Output::from_bytes(END));
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    let grid = samples().grid;
    // Build the frames before the clock starts.
    CLIP.get_or_init(|| match env::var(TRIAL).as_deref() {
        Ok("rain") => rain::clip(grid.0, grid.1, FRAMES as usize),
        _ => rainbow(grid.0, grid.1),
    });
    measured(|| show(post, grid))
}

fn show(post: &impl Fn(Option<u8>), grid: (usize, usize)) -> Option<Value> {
    let before = {
        let mut s = samples();
        s.burst_paints = Some(Vec::new());
        s.counts
    };
    let cpu = platform::usage()?.0;
    let start = Instant::now();
    post(Some(b'V'));
    let after = wait(|s| s.end_painted)?;
    let seconds = start.elapsed().as_secs_f64();
    let cpu_ms = platform::usage()?.0 - cpu;
    let draw = distribution(samples().burst_paints.take()?);
    Some(json!({
        "grid": grid, "frames": FRAMES, "seconds": seconds,
        "cpu_percent": cpu_ms / (seconds * 10.),
        "paints_per_s": (after.paints - before.paints) as f64 / seconds,
        "draw_ms": draw, "events": after.delta(before)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayatty_vt::Terminal;
    use std::collections::HashSet;

    fn colors(frame: &str) -> Vec<&str> {
        let cells = frame.split("\x1b[38;2;").skip(1);
        cells.map(|cell| cell.split_once('m').unwrap().0).collect()
    }

    #[test]
    fn every_cell_has_its_own_colors_and_changes_in_every_frame() {
        let (cols, rows) = (120, 40);
        let clip = rainbow(cols, rows);
        let mut term = Terminal::new(cols, rows, Default::default());
        for (frame, next) in clip.iter().zip(clip.iter().cycle().skip(1)) {
            let cells = colors(frame);
            assert_eq!(cells.iter().collect::<HashSet<_>>().len(), cols * rows);
            assert!(cells.iter().zip(colors(next)).all(|(a, b)| *a != b));
            // The screen is full, and nothing has scrolled away.
            assert_eq!(term.feed_display_segment(frame.as_bytes()), frame.len());
            assert_eq!(term.cursor(), (rows - 1, 0));
            for row in 0..rows {
                assert_eq!(term.row_text(row), "▀".repeat(cols));
            }
        }
    }
}
