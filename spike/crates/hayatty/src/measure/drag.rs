//! Measure a normal left-button selection without moving the system pointer.
use super::{CHANGED, Counts, LOG_ROWS, samples, wait};
use crate::{
    app::{App, PAD, Selection, TOP},
    shell::Output,
};
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Gdi::{GetUpdateRect, UpdateWindow},
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::GetCapture,
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, MSG, PostMessageW,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        },
    },
};

const HZ: u32 = 125;
const MOVES: u32 = HZ * 2;
const STEP: Duration = Duration::from_millis(1000 / HZ as u64);
static TRIAL: OnceLock<()> = OnceLock::new();

pub(super) fn requested() -> bool {
    env::var("HAYATTY_MEASURE_DRAG").as_deref() == Ok("1")
}

pub(super) fn log() -> Output {
    let mut text = String::from("\x1b[?25l\x1b[2J\x1b[H");
    for n in 1..=LOG_ROWS {
        write!(text, "line {n} の出力 0123456789 abcdefghij\r\n").unwrap();
    }
    text.push_str("$ "); // The same completion marker as the fixed-log trial.
    Output::from_bytes(text.as_bytes())
}

#[derive(Clone, Copy)]
struct Scene {
    window: usize,
    size: (i32, i32),
    dpi: u32,
    origin: (i32, i32),
    span: (i32, i32),
}

impl Scene {
    fn new(hwnd: HWND, app: &App) -> Option<Self> {
        let mut rect = RECT::default();
        // SAFETY: WM_PAINT supplies this trial's live window and a writable RECT.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 || unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return None;
        }
        let px = |v| (v as f32 * dpi.max(96) as f32 / 96.).round() as i32;
        let term = &app.tab().term;
        let cell = app.font.cell_width();
        let line = app.font.line_height();
        let x = px(app.left() + PAD + cell);
        let y = px(TOP + line / 2);
        let right = px(app.left() + PAD + (term.cols() as i32 - 1) * cell);
        let bottom = px(TOP + term.rows() as i32 * line - line / 2);
        if x >= right || y >= bottom || right.max(bottom) > i32::from(i16::MAX) {
            return None;
        }
        Some(Self {
            window: hwnd as usize,
            size: (rect.right - rect.left, rect.bottom - rect.top),
            dpi,
            origin: (x, y),
            span: (right - x, bottom - y),
        })
    }

    // Reflect at the grid edges to maintain 375 x 625 physical px/s without scrolling.
    fn position(self, step: u32) -> LPARAM {
        let reflect = |distance: i32, span: i32| {
            let offset = distance % (2 * span);
            offset.min(2 * span - offset)
        };
        let x = self.origin.0 + reflect(step as i32 * 3, self.span.0);
        let y = self.origin.1 + reflect(step as i32 * 5, self.span.1);
        ((y << 16) | x) as LPARAM
    }

    fn post(self, message: u32, step: u32) -> bool {
        let hwnd = self.window as HWND;
        let mut pid = 0;
        let held = message != WM_LBUTTONUP;
        // SAFETY: target only the trial process. A release still ends capture
        // if focus changed midway through the drag. No pointer is posted.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            pid == std::process::id()
                && (!held || GetForegroundWindow() == hwnd)
                && PostMessageW(hwnd, message, usize::from(held), self.position(step)) != 0
        }
    }
}

struct Stamp {
    time: Instant,
    cpu: u64,
    counts: Counts,
}

impl Stamp {
    fn now(counts: Counts) -> Self {
        let cpu = hayatty_pty::current_thread_cpu_times();
        Self {
            time: Instant::now(),
            cpu: cpu.kernel_100ns + cpu.user_100ns,
            counts,
        }
    }
}

#[derive(Default)]
pub(super) struct Timing {
    scene: Option<Scene>,
    start: Option<Stamp>,
    end: Option<Stamp>,
    moves: u32,
    full: u64,
    selected: bool,
    invalid: bool,
}

// Called before measure::painted notifies the waiting driver.
pub fn painted(hwnd: HWND, app: &App) {
    if TRIAL.get().is_none() {
        return;
    }
    let mut s = samples();
    if !s.end_received || s.drag.end.is_some() {
        return;
    }
    if s.drag.scene.is_none() {
        s.drag.scene = Scene::new(hwnd, app);
    }
    s.drag.invalid |= !app.focused;
    if s.drag.start.is_some() {
        s.drag.selected |= matches!(
            app.selection,
            Some(Selection::Anchored { anchor, end, .. }) if anchor != end
        );
    }
}

pub fn full_paint() {
    if TRIAL.get().is_some() {
        let mut s = samples();
        if s.drag.start.is_some() && s.drag.end.is_none() {
            s.drag.full += 1;
        }
    }
}

// Stamp both ends on the UI thread. The posted release follows all moves,
// even when several of them accumulate during a slow WM_PAINT.
pub fn message(msg: &MSG) {
    if TRIAL.get().is_none() || !matches!(msg.message, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP)
    {
        return;
    }
    let mut s = samples();
    let Some(scene) = s.drag.scene else { return };
    if msg.hwnd as usize != scene.window || s.drag.end.is_some() {
        return;
    }
    match msg.message {
        WM_LBUTTONDOWN => {
            let duplicate = s.drag.start.is_some();
            s.drag.invalid |= duplicate || msg.lParam != scene.position(0);
            s.drag.start = Some(Stamp::now(s.counts));
        }
        WM_MOUSEMOVE if msg.wParam & 1 != 0 && s.drag.start.is_some() => {
            s.drag.moves += 1;
            let expected = scene.position(s.drag.moves);
            s.drag.invalid |= msg.lParam != expected;
        }
        WM_LBUTTONUP if s.drag.start.is_some() => {
            drop(s);
            // SAFETY: UpdateWindow may enter WM_PAINT synchronously. Flush the
            // last move before release, without holding the samples mutex.
            let valid = unsafe {
                GetCapture() == msg.hwnd
                    && GetForegroundWindow() == msg.hwnd
                    && (GetUpdateRect(msg.hwnd, std::ptr::null_mut(), 0) == 0
                        || UpdateWindow(msg.hwnd) != 0)
            };
            let mut s = samples();
            s.drag.invalid |= !valid;
            s.drag.end = Some(Stamp::now(s.counts));
            CHANGED.notify_all();
        }
        _ => {}
    }
}

impl Timing {
    fn report(&self) -> Option<Value> {
        let scene = self.scene?;
        let start = self.start.as_ref()?;
        let end = self.end.as_ref()?;
        let seconds = end.time.duration_since(start.time).as_secs_f64();
        let cpu_ms = end.cpu.checked_sub(start.cpu)? as f64 / 10_000.;
        let paints = end.counts.paints - start.counts.paints;
        let paint_time = end.counts.paint_time - start.counts.paint_time;
        if self.invalid || !self.selected || self.moves != MOVES || paints == 0 || seconds == 0. {
            return None;
        }
        Some(json!({
            "window_px": scene.size, "dpi": scene.dpi, "moves": self.moves, "target_hz": HZ,
            "seconds": seconds, "ui_cpu_ms": cpu_ms, "ui_cpu_percent": cpu_ms / (10. * seconds),
            "full_paints": self.full, "partial_paints": paints.checked_sub(self.full)?,
            "paints_per_s": paints as f64 / seconds,
            "mean_paint_ms": paint_time.as_secs_f64() * 1000. / paints as f64,
            "events": end.counts.delta(start.counts)
        }))
    }
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    TRIAL.set(()).ok()?;
    post(Some(b'D'));
    wait(|s| s.end_painted)?;
    let scene = samples().drag.scene?;
    let start = Instant::now();
    if !scene.post(WM_LBUTTONDOWN, 0) {
        return None;
    }
    let mut sent = 0;
    for step in 1..=MOVES {
        // Absolute deadlines prevent timer rounding from accumulating.
        thread::sleep((STEP * step).saturating_sub(start.elapsed()));
        if !scene.post(WM_MOUSEMOVE, step) {
            break;
        }
        sent = step;
    }
    if !scene.post(WM_LBUTTONUP, sent) || sent != MOVES {
        return None;
    }
    wait(|s| s.drag.end.is_some())?;
    let s = samples();
    Some(json!({"schema": 1, "grid": s.grid, "drag": s.drag.report()?}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        Scene {
            window: 0,
            size: (1120, 710),
            dpi: 120,
            origin: (320, 130),
            span: (605, 410),
        }
    }

    #[test]
    fn two_second_path_reverses_inside_the_grid_at_physical_pixel_speed() {
        let s = scene();
        let xy = |i| {
            let p = s.position(i);
            (p as i16 as i32, (p >> 16) as i16 as i32)
        };
        assert_eq!(MOVES, 250);
        assert_eq!(STEP * MOVES, Duration::from_secs(2));
        assert_eq!(xy(0), (320, 130));
        assert_eq!(xy(1), (323, 135));
        assert_eq!(xy(82), (566, 540));
        assert_eq!(xy(83), (569, 535));
        assert_eq!(xy(MOVES), (780, 520));
        for step in 0..=MOVES {
            let (x, y) = xy(step);
            assert!((320..=925).contains(&x));
            assert!((130..=540).contains(&y));
        }
    }

    #[test]
    fn report_excludes_setup_and_rejects_incomplete_drags() {
        let time = Instant::now();
        let stamp = |seconds, cpu, paints, ms| Stamp {
            time: time + Duration::from_secs(seconds),
            cpu,
            counts: Counts {
                paints,
                paint_time: Duration::from_millis(ms),
                ..Default::default()
            },
        };
        let mut timing = Timing {
            scene: Some(scene()),
            start: Some(stamp(0, 300_000, 5, 90)),
            end: Some(stamp(2, 1_300_000, 105, 140)),
            moves: MOVES,
            full: 1,
            selected: true,
            invalid: false,
        };
        let drag = timing.report().unwrap();
        assert_eq!(drag["ui_cpu_ms"], 100.);
        assert_eq!(drag["ui_cpu_percent"], 5.);
        assert_eq!(drag["events"]["paints"], 100);
        assert_eq!(drag["full_paints"], 1);
        assert_eq!(drag["partial_paints"], 99);
        assert_eq!(drag["mean_paint_ms"], 0.5);
        timing.moves -= 1;
        assert!(timing.report().is_none());
        timing.moves = MOVES;
        timing.selected = false;
        assert!(timing.report().is_none());
        timing.selected = true;
        timing.invalid = true;
        assert!(timing.report().is_none());
    }
}
