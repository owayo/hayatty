//! The window that measurements open. The comparison scripts read the same sizes for the
//! release build. This module is also part of plain test builds, so CI fails when a layout
//! change leaves the sizes behind.
use serde_json::Value;

/// The columns and rows at which every terminal is measured.
pub const GRID: (usize, usize) = (120, 40);

/// The contents of `window-size.json` that open `GRID` on this OS.
pub fn saved_size() -> String {
    let sizes: Value =
        serde_json::from_str(include_str!("../../../../scripts/measurement-window.json")).unwrap();
    let key = if cfg!(windows) {
        "windows_outer"
    } else {
        "macos_content"
    };
    sizes[key].to_string()
}

/// Reject a trial that ran on another grid, for example because the window did not fit.
pub fn check(terminal: &Value) -> Result<(), String> {
    let (cols, rows) = GRID;
    if terminal["cols"] == cols && terminal["rows"] == rows {
        return Ok(());
    }
    Err(format!(
        "expected {cols}x{rows}, got {}x{}",
        terminal["cols"], terminal["rows"]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::tests::app, preferences::Fonts};
    use serde_json::json;

    /// The logical drawing area of a window that opens with the saved size.
    #[cfg(windows)]
    fn drawing_area(saved: (i32, i32), scale: f32) -> (i32, i32) {
        use windows_sys::Win32::{
            Foundation::RECT,
            UI::{HiDpi::AdjustWindowRectExForDpi, WindowsAndMessaging::WS_OVERLAPPEDWINDOW},
        };
        let mut frame = RECT::default();
        let dpi = (96. * scale) as u32;
        // SAFETY: the rectangle is writable and no window is involved.
        let ok = unsafe { AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, 0, dpi) };
        assert_ne!(ok, 0);
        let inside = |outer: i32, frame: i32| {
            (((outer as f32 * scale).round() as i32 - frame) as f32 / scale) as i32
        };
        // The app draws its own title bar over the top of the frame.
        (
            inside(saved.0, frame.right - frame.left),
            inside(saved.1, frame.bottom),
        )
    }

    #[cfg(target_os = "macos")]
    fn drawing_area(saved: (i32, i32), _scale: f32) -> (i32, i32) {
        saved
    }

    #[test]
    fn the_saved_size_still_opens_the_measured_grid() {
        let saved = serde_json::from_str(&saved_size()).unwrap();
        let settings = "terminal-font-size = 13\nterminal-font-latin = \"Menlo\"";
        let mut a = app();
        a.sidebar = false;
        a.font = Fonts::load(&settings.parse().unwrap());
        for scale in [1., 1.25, 1.5, 1.75, 2.] {
            a.set_display_scale(scale);
            let (w, h) = drawing_area(saved, scale);
            a.resize(w, h);
            let term = &a.tab().term;
            assert_eq!(
                (term.cols(), term.rows()),
                GRID,
                "{w} x {h} at {scale}x. Update scripts/measurement-window.json."
            );
        }
    }

    #[test]
    fn a_trial_on_another_grid_is_rejected_with_its_size() {
        assert_eq!(check(&json!({"cols": 120, "rows": 40})), Ok(()));
        for (cols, rows) in [(120, 38), (119, 40)] {
            assert_eq!(
                check(&json!({"cols": cols, "rows": rows})),
                Err(format!("expected 120x40, got {cols}x{rows}"))
            );
        }
        assert!(check(&Value::Null).is_err());
    }
}
