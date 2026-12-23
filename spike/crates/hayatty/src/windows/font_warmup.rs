//! Overlap the first Japanese TextOutW with window creation. Only the worker
//! touches its GDI objects. The window never waits for them or uses their pixels.
use super::*;
use crate::preferences::{self, Setting};
use std::sync::mpsc::{self, SyncSender};
use toml_edit::DocumentMut;

fn sidebar_font(doc: &DocumentMut) -> Option<(String, i32)> {
    if !preferences::read_from(doc, Setting::Sidebar) {
        return None;
    }
    crate::language::Choice::read(doc).apply();
    (!crate::language::english()).then(|| preferences::Fonts::ui_font(doc))
}

pub(super) fn start(doc: &DocumentMut, dpi: f32) -> Option<SyncSender<()>> {
    let (name, size) = sidebar_font(doc)?;
    let (paint, done) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("ui-font".into())
        .spawn(move || until_painted(done, || prepare(&name, size, dpi)))
        .ok()?;
    Some(paint)
}

fn until_painted(done: mpsc::Receiver<()>, load: impl FnOnce() -> Option<PreparedFont>) {
    if done.try_recv() == Err(mpsc::TryRecvError::Empty)
        && let Some(_font) = load()
    {
        // Keep the face realized until the UI has used its own font.
        // Dropping the sender on paint or shutdown releases us. Bound
        // the wait in case the window remains hidden at launch.
        let _ = done.recv_timeout(Duration::from_secs(1));
    }
}

struct PreparedFont(HFONT);

impl Drop for PreparedFont {
    fn drop(&mut self) {
        // SAFETY: the worker has already released the only DC that used this font.
        unsafe { DeleteObject(self.0) };
    }
}

fn prepare(name: &str, size: i32, dpi: f32) -> Option<PreparedFont> {
    let handle = GdiFonts::body(dpi, name, size);
    if handle.is_null() {
        return None;
    }
    let font = PreparedFont(handle);
    // SAFETY: the screen DC only supplies the pixel format. The private memory
    // DC is destroyed before the font on every path, even if drawing fails.
    unsafe {
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return None;
        }
        let em = (size as f32 * dpi).round() as i32;
        let buffer = repaint::Buffer::new(screen, 8 * em, 2 * em);
        ReleaseDC(null_mut(), screen);
        let buffer = buffer?;
        if SelectObject(buffer.dc, font.0).is_null() {
            return None;
        }
        SetBkMode(buffer.dc, TRANSPARENT as i32);
        let text = wide(label!("ワークスペース", "Workspaces").0);
        if TextOutW(buffer.dc, 0, 0, text.as_ptr(), text.len() as i32 - 1) == 0 || GdiFlush() == 0 {
            return None;
        }
    }
    Some(font)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_visible_japanese_sidebar_needs_preparation() {
        for contents in [
            "display-language = 'en'",
            "display-language = 'ja'\nshow-sidebar = false",
        ] {
            assert!(start(&contents.parse().unwrap(), 1.).is_none());
        }
        let doc = "display-language = 'ja'\nui-font = 'Meiryo UI'\nui-font-size = 16"
            .parse()
            .unwrap();
        assert_eq!(sidebar_font(&doc), Some(("Meiryo UI".into(), 16)));
    }

    #[test]
    fn a_window_closed_before_the_worker_starts_skips_gdi() {
        let (paint, done) = mpsc::sync_channel(0);
        drop(paint);
        until_painted(done, || panic!("window already closed"));
    }

    #[test]
    fn prepared_font_matches_the_sidebar_at_fractional_scales() {
        for name in [
            crate::preferences::DEFAULT_FONT,
            "Meiryo UI",
            "Hayatty Missing Font",
        ] {
            for dpi in [1., 1.25, 1.5] {
                let font = prepare(name, 15, dpi).unwrap();
                let actual = GdiFonts::new(dpi, [name, "Consolas", "Yu Gothic"], [15, 13]);
                let settings = |handle| {
                    let mut desc = LOGFONTW::default();
                    let size = size_of::<LOGFONTW>() as i32;
                    // SAFETY: both font owners are alive and desc is a full LOGFONTW.
                    assert_eq!(
                        unsafe { GetObjectW(handle, size, (&raw mut desc).cast()) },
                        size
                    );
                    (
                        desc.lfFaceName,
                        desc.lfHeight,
                        desc.lfWeight,
                        desc.lfQuality,
                    )
                };
                assert_eq!(
                    settings(font.0),
                    settings(actual.fonts[Font::Body as usize])
                );
            }
        }
    }
}
