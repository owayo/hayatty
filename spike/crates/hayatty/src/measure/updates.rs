//! Replay small updates into a bitmap and count the rows that each one paints.
//! A scene that falls back to a full paint shows up on any machine, however fast.
use super::distribution;
use crate::{
    app::{App, PAD, TOP},
    mcp::{Permission, Share},
    platform,
    shell::{Output, Shell},
};
use hayatty_vt::{HistoryConfig, Terminal};
use serde_json::{Value, json};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const SIZES: [(i32, i32); 2] = [(1120, 710), (2510, 1370)];
const UPDATES: usize = 31;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scene {
    /// A colored log that scrolls by one line.
    Log,
    /// The same log in a tab shared over MCP.
    Shared,
    /// The same log with a word left selected.
    Selection,
    /// A running command that scrolls above a fixed input area, as inline agents do.
    Region,
    /// The same log below an open search field, with a match on the screen.
    Search,
    /// No output. The pointer crosses rows of links.
    Hover,
    /// Every line is rewritten to change one, split between two reads.
    Sync,
    /// The same frames, each in a single read.
    Rewrite,
}

impl Scene {
    const ALL: [Self; 8] = [
        Self::Log,
        Self::Shared,
        Self::Selection,
        Self::Region,
        Self::Search,
        Self::Hover,
        Self::Sync,
        Self::Rewrite,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Shared => "shared",
            Self::Selection => "selection",
            Self::Region => "region",
            Self::Search => "search",
            Self::Hover => "hover",
            Self::Sync => "sync",
            Self::Rewrite => "rewrite",
        }
    }

    fn prepare(self, app: &mut App) {
        match self {
            Self::Log => {}
            Self::Shared => {
                let (workspace, tab) = (app.workspace().id, app.tab().id);
                let wake = Arc::new(|| {});
                let share = Share::prepare(workspace, tab, None, Permission::ReadOnly, wake);
                app.tab_mut().share = Some(share.expect("synthetic share"));
            }
            Self::Selection => {
                let (cell, line) = (app.font.cell_width(), app.font.line_height());
                let x = app.left() + PAD + 2 * cell;
                app.local_click(x, TOP + 3 * line + line / 2, 2, Default::default());
                app.finish_selection();
                assert!(app.range().is_some());
            }
            Self::Region => {
                let prompt = b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07agent\r\n\x1b]133;C\x07";
                let term = &mut app.tab_mut().term;
                term.feed(prompt);
                // Push the prompt out of the screen, as a long conversation does.
                for step in 0..term.rows() {
                    term.feed(line(step).as_bytes());
                }
            }
            Self::Search => {
                app.toggle_history_search();
                app.write("module");
                app.handle_wake();
                assert!(app.search_range().is_some());
            }
            Self::Hover => {
                let term = &mut app.tab_mut().term;
                for step in 0..term.rows() {
                    let link =
                        format!("\r\nsee https://example.invalid/{step} and ./src/{step}.rs:42");
                    term.feed(link.as_bytes());
                }
            }
            Self::Sync | Self::Rewrite => {
                for part in sync_frame(0) {
                    app.tab_mut().term.feed(part.as_bytes());
                }
            }
        }
    }

    /// Change the state of the window as its event handlers do, and time that.
    fn receive(self, app: &mut App, tx: &mpsc::Sender<Output>, step: usize) -> Duration {
        let rows = app.tab().term.rows();
        if self == Self::Hover {
            let x = app.left() + PAD + 6 * app.font.cell_width();
            let y = TOP + (step % rows) as i32 * app.font.line_height() + 1;
            let start = Instant::now();
            assert!(app.update_hover(app.hit(x, y), x, y));
            return start.elapsed();
        }
        let bytes = self.output(2 * rows + step, rows);
        tx.send(Output::from_bytes(bytes.as_bytes())).unwrap();
        let start = Instant::now();
        assert!(app.handle_wake());
        start.elapsed()
    }

    fn output(self, step: usize, rows: usize) -> String {
        match self {
            // The cursor hides before the frame starts, as many applications do.
            Self::Sync => {
                let [first, last] = sync_frame(step / 2);
                if step.is_multiple_of(2) { first } else { last }
            }
            // `prepare` left frame 0 on the screen.
            Self::Rewrite => sync_frame(step + 1 - 2 * rows).concat(),
            Self::Region => {
                let (bottom, spinner) = (rows - 8, rows - 6);
                let text = line(step);
                let mark = ["|", "/", "-", "\\"][step % 4];
                format!("\x1b[1;{bottom}r\x1b[{bottom};1H{text}\x1b[r\x1b[{spinner};1H{mark}")
            }
            _ => line(step),
        }
    }
}

/// Lines of which only the spinner changes, in two halves that arrive apart.
fn sync_frame(frame: usize) -> [String; 2] {
    const LINES: usize = 25;
    let first = "\x1b[?25l\x1b[?2026h".to_owned() + &"\x1b[2K\x1b[1A".repeat(LINES);
    let mut last = "\x1b[2K\x1b[G".to_owned();
    for row in 0..LINES {
        let mark = ["|", "/", "-", "\\"][frame % 4];
        let mark = if row == LINES - 2 { mark } else { " " };
        last += &format!("{mark} \x1b[32m{row:02}\x1b[0m 更新 \x1b[36mmodule\x1b[0m done\r\n");
    }
    [first, last + "\x1b[?2026l\x1b[?25h"]
}

pub(super) fn line(step: usize) -> String {
    format!("\r\n\x1b[32m{step:06}\x1b[0m 更新 \x1b[36mmodule\x1b[0m done")
}

pub(super) fn run(app: &mut App) -> Vec<Value> {
    // The window may already be hidden by the time the event loop exits.
    app.change_visibility(true);
    app.show_git = false;
    app.focused = true;
    app.omit_cursor = false;
    let mut cases = Vec::new();
    for (width, height) in SIZES {
        app.resize(width, height);
        for scene in Scene::ALL {
            cases.push(platform::draw_updates(app, |app, paint| {
                sample(app, scene, paint)
            }));
            app.selection = None;
            app.tab_mut().share = None;
            if app.searching() {
                app.toggle_history_search();
            }
        }
    }
    cases
}

/// `paint` returns the number of rows it drew, or `None` after painting everything.
fn sample(app: &mut App, scene: Scene, paint: &mut dyn FnMut(&mut App) -> Option<usize>) -> Value {
    let (cols, rows) = (app.tab().term.cols(), app.tab().term.rows());
    let (input, _keys) = mpsc::channel();
    let (tx, output) = mpsc::channel();
    let tab = app.tab_mut();
    tab.shell = Some(Shell::mock(input, output));
    tab.term = Terminal::new(cols, rows, HistoryConfig::default());
    for step in 0..2 * rows {
        tab.term.feed(line(step).as_bytes());
    }
    scene.prepare(app);
    paint(app);
    let (mut receive, mut draw) = (Vec::new(), Vec::new());
    let (mut full, mut painted) = (0, 0);
    // A search holds the view once its match reaches the top row.
    let updates = UPDATES.min(rows - 1);
    for step in 0..updates {
        receive.push(scene.receive(app, &tx, step));
        let start = Instant::now();
        let count = paint(app);
        draw.push(start.elapsed());
        full += usize::from(count.is_none());
        painted += count.unwrap_or(rows);
    }
    if app.holding_frame() {
        // The rest of the frame. Its hold would hide the next scene.
        scene.receive(app, &tx, updates);
    }
    json!({
        "scene": scene.name(), "width": app.width, "height": app.height,
        "cols": cols, "rows": rows, "updates": updates, "full_paints": full,
        "rows_per_update": painted as f64 / updates as f64,
        "receive_ms": distribution(receive), "draw_ms": distribution(draw)
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn small_updates_never_repaint_the_window() {
        let mut app = crate::app::tests::app();
        for case in run(&mut app) {
            assert_eq!(case["full_paints"], 0, "{case}");
            let rows = case["rows_per_update"].as_f64().unwrap();
            assert!(rows <= 5., "{case}");
            // Only the spinner changes. The cursor is back where it was.
            assert!(rows == 1. || case["scene"] != "rewrite", "{case}");
        }
    }
}
