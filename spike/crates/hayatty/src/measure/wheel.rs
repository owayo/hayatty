//! Measure a single detent from PostMessageW through the matching EndPaint.
use super::{App, END, Output, Value, distribution, json, platform, samples, wait};
use crate::shell::PtyBytes;
use std::{
    fmt::Write,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::{
        GetClientRect, GetWindowThreadProcessId, PostMessageW, WM_MOUSEWHEEL,
    },
};

const LINES: usize = 2100;
const STEPS: usize = 30;
const INTERVAL: Duration = Duration::from_millis(27);

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("HAYATTY_MEASURE_WHEEL").as_deref() == Ok("1"))
}

fn log() -> Vec<u8> {
    // Start at the bottom. The separate END marker scrolls the last line.
    let mut text = String::from("\x1b[999H");
    for line in 1..=LINES {
        if line > 1 {
            text.push_str("\r\n");
        }
        write!(text, "line {line} の出力 0123456789").unwrap();
    }
    text.into_bytes()
}

pub(super) fn echo(send: &impl Fn(Output) -> bool) {
    if send(Output::Data(PtyBytes::Owned(log()))) {
        send(Output::from_bytes(END));
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Trial {
    window: usize,
    scale: f32,
    history_lines: u64,
    full_paints: u64,
    pending: u64,
    offset: u64,
    moved: Option<Instant>,
}

pub(crate) fn painting(hwnd: HWND, app: &App, dpi: f32, full: bool) {
    if !super::active() || !enabled() {
        return;
    }
    let t = &mut samples().wheel;
    let tab = app.tab();
    let history = tab.term.history();
    t.window = hwnd as usize;
    t.scale = dpi;
    t.history_lines = history.line_count();
    t.full_paints += u64::from(full);
    // No fixture line wraps. Its logical distance from the live screen is
    // still exact once the viewport contains only history rows.
    t.pending = tab
        .history
        .rows
        .first()
        .map_or(0, |row| history.next_id() - row.line);
}

pub(super) fn painted(t: &mut Trial, end: Instant) {
    // A cursor or exposure paint at the old position cannot finish a step.
    if t.offset != t.pending {
        t.offset = t.pending;
        t.moved = Some(end);
    }
}

fn target(hwnd: HWND) -> Option<([i32; 2], LPARAM)> {
    let mut rect = RECT::default();
    // SAFETY: both calls write to local variables. The point is inside the
    // terminal, away from the sidebar, and never moves the system pointer.
    unsafe {
        if GetClientRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let mut point = POINT {
            x: rect.right * 3 / 4,
            y: rect.bottom / 2,
        };
        if ClientToScreen(hwnd, &mut point) == 0 {
            return None;
        }
        let x = i16::try_from(point.x).ok()? as u16;
        let y = i16::try_from(point.y).ok()? as u16;
        Some((
            [rect.right, rect.bottom],
            (u32::from(x) | (u32::from(y) << 16)) as LPARAM,
        ))
    }
}

fn direction(hwnd: HWND, point: LPARAM, up: bool) -> Option<Value> {
    let delta: i16 = if up { 120 } else { -120 };
    let wparam = usize::from(delta as u16) << 16;
    let (initial, before) = {
        let s = samples();
        (s.wheel, s.counts)
    };
    let mut offset = initial.offset;
    let mut times = Vec::with_capacity(STEPS);
    let cpu = platform::usage()?.0;
    let start = Instant::now();
    for i in 0..STEPS {
        let mut pid = 0;
        // SAFETY: recheck ownership before posting to the trial window.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != std::process::id() {
            return None;
        }
        let sent = Instant::now();
        // SAFETY: WM_MOUSEWHEEL carries only the delta and screen coordinates.
        if unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, wparam, point) } == 0 {
            return None;
        }
        wait(|s| s.wheel.offset != offset)?;
        let frame = samples().wheel;
        let expected = if up {
            offset.checked_add(3)?
        } else {
            offset.checked_sub(3)?
        };
        if frame.offset != expected
            || frame.scale != initial.scale
            || frame.history_lines != initial.history_lines
        {
            return None;
        }
        times.push(frame.moved?.checked_duration_since(sent)?);
        offset = frame.offset;
        if i + 1 < STEPS {
            thread::sleep(INTERVAL.saturating_sub(sent.elapsed()));
        }
    }
    let seconds = start.elapsed().as_secs_f64();
    let cpu_ms = platform::usage()?.0 - cpu;
    let s = samples();
    Some(json!({
        "steps": STEPS, "rows": offset.abs_diff(initial.offset),
        "step_ms": distribution(times), "full_paints": s.wheel.full_paints - initial.full_paints,
        "seconds": seconds, "process_cpu_percent": cpu_ms / (seconds * 10.),
        "events": s.counts.delta(before)
    }))
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    post(Some(b'W'));
    wait(|s| s.end_painted)?;
    let (initial, grid) = {
        let s = samples();
        (s.wheel, s.grid)
    };
    if initial.offset != 0 || grid.0 < 27 || initial.history_lines < (STEPS * 3) as u64 {
        return None;
    }
    let hwnd = initial.window as HWND;
    let (size, point) = target(hwnd)?;
    let up = direction(hwnd, point, true)?;
    let down = direction(hwnd, point, false)?;
    if samples().grid != grid || target(hwnd)? != (size, point) {
        return None;
    }
    Some(json!({
        "schema": 1, "grid": grid,
        "wheel": { "client_px": size, "scale": initial.scale,
            "history_lines": initial.history_lines, "up": up, "down": down }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_keeps_one_history_row_per_line() {
        let mut term = hayatty_vt::Terminal::new(27, 40, Default::default());
        term.feed(super::super::PROMPT);
        term.feed(&log());
        term.feed(END);
        assert_eq!(term.history().line_count(), LINES as u64);
    }

    #[test]
    fn only_the_first_paint_at_the_new_position_finishes_a_step() {
        let mut t = Trial::default();
        let start = Instant::now();
        painted(&mut t, start);
        assert_eq!(t.moved, None);
        t.pending = 3;
        painted(&mut t, start + INTERVAL);
        painted(&mut t, start + 2 * INTERVAL);
        assert_eq!(t.offset, 3);
        assert_eq!(t.moved, Some(start + INTERVAL));
        t.pending = 0;
        painted(&mut t, start + 3 * INTERVAL);
        assert_eq!(t.offset, 0);
        assert_eq!(t.moved, Some(start + 3 * INTERVAL));
    }
}
