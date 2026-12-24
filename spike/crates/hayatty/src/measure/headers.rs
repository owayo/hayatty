//! Foreground echo while 19 synthetic shells update their tab headers.
use super::{CHANGED, KEYS, Samples, samples, typing_trial, wait};
use crate::{
    app::App,
    shell::{Input, Output, PtyBytes},
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    ops::Range,
    path::Path,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const BACKGROUND: u8 = 19;
const PERIOD: Duration = Duration::from_millis(50);

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var("HAYATTY_MEASURE_HEADERS").as_deref() == Ok("1"))
}

pub(super) fn active() -> bool {
    super::active() && !super::pipeline::active() && enabled()
}

pub(super) fn suite(root: &Path) -> io::Result<Value> {
    let mut runs = Vec::new();
    for size in [[1120, 710], [2510, 1370]] {
        let dir = root.join(format!("hayatty-ui-{}", size[0]));
        fs::create_dir(&dir)?;
        let mut run = super::collect(&dir, Some(size), false)?;
        run["requested_size"] = json!(size);
        runs.push(run);
    }
    Ok(json!({
        "schema": 1, "os": env::consts::OS, "arch": env::consts::ARCH, "version": crate::version(),
        "background_tabs": BACKGROUND, "period_ms": PERIOD.as_millis(), "headers": runs,
    }))
}

pub fn setup(app: &mut App) {
    if !active() {
        return;
    }
    let launch = app.tab().shell_launch();
    for index in 0..BACKGROUND {
        app.append_tab(launch.clone(), false);
        // Assign slots on the UI thread, independently of worker startup order.
        let shell = app.tab().shell.as_ref().unwrap();
        shell
            .send(Input::Write(PtyBytes::copy(&[0, index])))
            .unwrap();
    }
    app.select_tab(0);
}

#[derive(Clone, Copy)]
enum Scene {
    Progress,
    Title,
}

impl Scene {
    fn bytes(self, frame: u64) -> String {
        match self {
            Self::Progress => format!("\x1b]9;4;1;{}\x07", frame % 101),
            Self::Title => {
                let clear = if frame == 0 { "\x1b]9;4;0\x07" } else { "" };
                let osc = if frame.is_multiple_of(2) { 0 } else { 2 };
                format!("{clear}\x1b]{osc};work {frame}\x07")
            }
        }
    }
}

// Block throughout the idle trial. Stagger the updates over each period so
// the UI cannot handle all 19 tabs in one synchronized burst.
pub(super) fn background(index: u8, send: impl Fn(Output) -> bool) {
    let (tx, rx) = mpsc::channel();
    samples().headers.workers.push(tx);
    CHANGED.notify_all();
    let offset = PERIOD * u32::from(index) / u32::from(BACKGROUND);
    let Ok((mut scene, start)) = rx.recv() else {
        return;
    };
    let mut next = start + offset;
    let mut frame = 0;
    loop {
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok((new_scene, start)) => {
                scene = new_scene;
                next = start + offset;
                frame = 0;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !send(Output::from_bytes(scene.bytes(frame).as_bytes())) {
                    return;
                }
                next += PERIOD;
                frame += 1;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[derive(Default)]
pub(super) struct Trial {
    workers: Vec<mpsc::Sender<(Scene, Instant)>>,
    size: (i32, i32),
    visible_tabs: usize,
    frame: Frame,
}

// Windows can draw several disjoint row bands in one WM_PAINT. Accumulate
// coverage until EndPaint or drawRect: returns, including header-only paints.
#[derive(Default)]
struct Frame {
    full: bool,
    echo_row: bool,
}

impl Frame {
    fn rows(&mut self, cursor: usize, rows: &Range<usize>) {
        self.echo_row |= rows.contains(&cursor);
    }

    fn full(&mut self) {
        self.full = true;
        self.echo_row = true;
    }
}

// A paint of another tab's header, or of the window frame, is not an echo.
fn tracking() -> bool {
    #[cfg(windows)]
    if super::terminals::active() {
        return true;
    }
    active()
}

pub fn rows_painted(app: &App, rows: &Range<usize>) {
    if tracking() {
        samples().headers.frame.rows(app.display_cursor().0.0, rows);
    }
}

pub fn full_paint() {
    if tracking() {
        samples().headers.frame.full();
    }
}

pub(super) fn painted(s: &mut Samples, app: &App) -> bool {
    if !tracking() {
        return true;
    }
    let frame = std::mem::take(&mut s.headers.frame);
    s.counts.full_paints += u64::from(frame.full);
    s.headers.size = (app.width, app.height);
    s.headers.visible_tabs = app.capacity().min(app.workspace().tabs.len());
    frame.echo_row && app.workspace().active == 0 && app.focused
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    wait(|s| s.headers.workers.len() == usize::from(BACKGROUND))?;
    let workers = std::mem::take(&mut samples().headers.workers);
    thread::sleep(Duration::from_secs(2));
    let mut report = {
        let s = samples();
        json!({"size": s.headers.size, "grid": s.grid, "visible_tabs": s.headers.visible_tabs})
    };
    for (name, scene) in [
        ("idle", None),
        ("progress", Some(Scene::Progress)),
        ("title", Some(Scene::Title)),
    ] {
        // Reset the prompt so every trial echoes at the same position.
        post(Some(b'H'));
        if let Some(scene) = scene {
            let start = Instant::now();
            for tx in &workers {
                tx.send((scene, start)).ok()?;
            }
        }
        // Exclude the prompt reset, first activity markers and progress reset.
        thread::sleep(Duration::from_millis(500));
        let before = samples().counts;
        let start = Instant::now();
        thread::sleep(Duration::from_millis(500));
        let after = samples().counts;
        let elapsed = start.elapsed();
        if scene.is_some() && after.header_updates == before.header_updates {
            return None;
        }
        let mut typing = typing_trial(post, KEYS, |i| 35 + (i * 13 % 31) as u64)?;
        typing["without_input"] = after.delta(before);
        typing["without_input"]["seconds"] = json!(elapsed.as_secs_f64());
        if scene.is_some() {
            typing["p99_delta_ms"] = json!(
                typing["echo_ms"]["p99"].as_f64()? - report["idle"]["echo_ms"]["p99"].as_f64()?
            );
        }
        report[name] = typing;
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayatty_vt::Terminal;

    #[test]
    fn unrelated_paints_cannot_complete_an_echo() {
        let mut frame = Frame::default();
        assert!(!frame.echo_row);
        frame.rows(5, &(0..5));
        assert!(!frame.echo_row);
        frame.rows(5, &(5..6));
        frame.rows(5, &(7..8));
        assert!(std::mem::take(&mut frame).echo_row);
        assert!(!frame.echo_row);
        frame.full();
        assert!(frame.echo_row && frame.full);
    }

    #[test]
    fn repeated_updates_change_only_the_header() {
        let mut term = Terminal::new(80, 24, Default::default());
        for i in 0..3 {
            term.feed(Scene::Progress.bytes(i).as_bytes());
            assert!(term.progress().is_some());
            assert_eq!(term.cursor(), (0, 0));
        }
        for i in 0..3 {
            term.feed(Scene::Title.bytes(i).as_bytes());
            assert!(term.progress().is_none());
            assert_eq!(term.title().unwrap(), format!("work {i}"));
            assert_eq!(term.cursor(), (0, 0));
        }
    }
}
