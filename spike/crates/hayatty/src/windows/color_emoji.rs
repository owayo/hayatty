//! Color glyphs are rasterized on demand. A partial repaint says nothing about
//! emoji outside its rows, including icons in the sidebar.
use super::{BitBlt, HDC, RECT, SRCCOPY, repaint::Buffer};
use crate::{
    emoji::{
        IMAGES, PICKER_IMAGES,
        font::{Answer, FontFile},
    },
    paint::recent::Recent,
};
use std::{
    ffi::{OsString, c_void},
    os::windows::ffi::OsStringExt,
    ptr::NonNull,
};

unsafe extern "C" {
    fn hayatty_emoji_glyphs(
        codes: *const u32,
        count: u32,
        glyphs: *mut u16,
        refresh: i32,
        path: *mut u16,
        capacity: u32,
    ) -> i32;
    fn hayatty_emoji_create() -> *mut c_void;
    fn hayatty_emoji_destroy(renderer: *mut c_void);
    fn hayatty_draw_emoji(
        renderer: *mut c_void,
        dc: HDC,
        bounds: *const RECT,
        text: *const u16,
        count: u32,
        ink: u32,
        background: u32,
    ) -> i32;
}

/// The characters that the emoji font has no glyph for, with the file of the font.
/// `None` if the font is not available. `refresh` rereads the list of installed fonts.
pub(crate) fn missing_emoji(chars: &[char], refresh: bool) -> Option<Answer> {
    let mut glyphs = vec![0; chars.len()];
    let mut path = [0; 1024];
    // SAFETY: a `char` has the layout of a `u32`, and both arrays hold `count` elements.
    // The path is NUL-terminated within its capacity.
    let known = unsafe {
        hayatty_emoji_glyphs(
            chars.as_ptr().cast(),
            chars.len() as u32,
            glyphs.as_mut_ptr(),
            refresh.into(),
            path.as_mut_ptr(),
            path.len() as u32,
        ) != 0
    };
    if !known {
        return None;
    }
    let missing = chars.iter().zip(glyphs).filter(|(_, glyph)| *glyph == 0);
    let end = path.iter().position(|&unit| unit == 0).unwrap_or(0);
    let path = (end != 0).then(|| OsString::from_wide(&path[..end]));
    Some((
        missing.map(|(&ch, _)| ch).collect(),
        path.and_then(|path| FontFile::new(path.into())),
    ))
}

#[derive(PartialEq)]
struct Style {
    width: i32,
    height: i32,
    ink: u32,
    background: u32,
}

struct Image {
    style: Style,
    text: Box<str>,
    buffer: Buffer,
}

pub(super) struct EmojiRenderer {
    handle: NonNull<c_void>,
    images: Recent<Image>,
    /// 絵文字の一覧を表示している。
    pub(super) picking: bool,
    #[cfg(test)]
    pub(super) renders: usize,
    rows: Vec<i32>,
    chrome: bool,
}

impl Drop for EmojiRenderer {
    fn drop(&mut self) {
        // SAFETY: uniquely owned by this window, on its creating thread.
        unsafe { hayatty_emoji_destroy(self.handle.as_ptr()) };
    }
}

impl EmojiRenderer {
    pub(super) fn new() -> Option<Box<Self>> {
        // SAFETY: the paired destructor runs on this same UI thread.
        let handle = NonNull::new(unsafe { hayatty_emoji_create() })?;
        Some(Box::new(Self {
            handle,
            images: Recent::default(),
            picking: false,
            #[cfg(test)]
            renders: 0,
            rows: Vec::new(),
            chrome: false,
        }))
    }

    pub(super) fn begin(&mut self, band: Option<std::ops::Range<i32>>) {
        if let Some(band) = band {
            self.rows.retain(|y| !band.contains(y));
        } else {
            self.rows.clear();
            self.chrome = false;
        }
    }

    /// 画素が移った範囲だけ、端末の行の論理座標を追従させる。
    pub(super) fn scroll_rows(&mut self, area: std::ops::Range<i32>, shift: i32) {
        self.rows.retain_mut(|y| {
            if !area.contains(y) {
                return true;
            }
            *y += shift;
            area.contains(y)
        });
    }

    pub(super) fn visible(&self) -> bool {
        self.chrome || !self.rows.is_empty()
    }

    /// 一覧の表示中は、ポインターが止まった後も、動かすたびに全部を描き直さないように残す。
    pub(super) fn release_images(&mut self) {
        if !self.picking {
            self.images = Recent::default();
        }
    }

    #[cfg(test)]
    pub(super) fn images(&self) -> usize {
        self.images.len()
    }

    pub(super) fn draw(
        &mut self,
        dc: HDC,
        bounds: RECT,
        row_y: Option<i32>,
        ink: u32,
        background: u32,
        text: &str,
    ) -> bool {
        if let Some(y) = row_y {
            // Terminal rows are drawn in order. Keep one coordinate per row.
            if self.rows.last() != Some(&y) {
                self.rows.push(y);
            }
        } else {
            self.chrome = true;
        }
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let style = Style {
            width,
            height,
            ink,
            background,
        };
        let blit = |image: &Image| {
            // SAFETY: the memory DC owns a selected bitmap of the requested size.
            unsafe {
                BitBlt(
                    dc,
                    bounds.left,
                    bounds.top,
                    width,
                    height,
                    image.buffer.dc,
                    0,
                    0,
                    SRCCOPY,
                ) != 0
            }
        };
        if let Some(hit) = self.images.find(|i| i.style == style && &*i.text == text) {
            return blit(hit);
        }
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let units: Vec<_> = text.encode_utf16().collect();
        let render = |dst, rect: &RECT| {
            // SAFETY: DirectWrite uses the DC, rectangle and UTF-16 units only during this call.
            unsafe {
                hayatty_draw_emoji(
                    self.handle.as_ptr(),
                    dst,
                    rect,
                    units.as_ptr(),
                    units.len() as u32,
                    ink,
                    background,
                ) != 0
            }
        };
        // Bound both the number and size of images and keys retained from terminal output.
        if text.len() <= 128
            && (1..=128).contains(&width)
            && (1..=128).contains(&height)
            && let Some(buffer) = Buffer::new(dc, width, height)
        {
            if !render(
                buffer.dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                },
            ) {
                return false;
            }
            let image = Image {
                style,
                text: text.into(),
                buffer,
            };
            if !blit(&image) {
                return false;
            }
            let limit = if self.picking { PICKER_IMAGES } else { IMAGES };
            self.images.push(image, limit);
            true
        } else {
            render(dc, &bounds)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};

    #[test]
    fn scroll_keeps_chrome_and_only_moves_rows_inside_the_area() {
        let mut r = EmojiRenderer::new().unwrap();
        r.chrome = true;
        r.rows = vec![20, 40, 60, 100, 120];
        let storage = r.rows.as_ptr();
        r.scroll_rows(40..120, -20);
        assert_eq!(r.rows, [20, 40, 80, 120]);
        r.scroll_rows(40..120, 40);
        assert_eq!(r.rows, [20, 80, 120]);
        assert_eq!(r.rows.as_ptr(), storage);
        r.scroll_rows(20..140, 120);
        assert!(r.rows.is_empty());
        assert!(r.visible());
        r.begin(None);
        assert!(!r.visible());
    }

    #[test]
    fn cached_pixels_match_the_first_draw_and_expire_at_idle() {
        let mut r = EmojiRenderer::new().unwrap();
        // SAFETY: only use the screen for its pixel format and read our own memory bitmaps.
        unsafe {
            let screen = GetDC(null_mut());
            let buffer = Buffer::new(screen, 100, 50).unwrap();
            ReleaseDC(null_mut(), screen);
            let dc = buffer.dc;
            for size in [24, 30, 36, 42, 48] {
                for (i, text) in ["👨‍👩‍👧", "👍🏽", "🇯🇵", "❤️", "✅", "✅"].into_iter().enumerate()
                {
                    let rect = RECT {
                        left: 0,
                        top: 0,
                        right: size,
                        bottom: size,
                    };
                    let bg = if i == 5 { 0x004040 } else { 0x401030 };
                    let before = r.images.len();
                    assert!(r.draw(dc, rect, None, 0xffffff, bg, text));
                    let copy = RECT {
                        left: size,
                        right: 2 * size,
                        ..rect
                    };
                    assert!(r.draw(dc, copy, None, 0xffffff, bg, text));
                    assert_eq!(r.images.len(), before + 1);
                    let background = super::super::rgb(bg);
                    let mut has_ink = false;
                    for y in 0..size {
                        for x in 0..size {
                            let pixel = GetPixel(dc, x, y);
                            assert_ne!(pixel, u32::MAX);
                            has_ink |= pixel != background;
                            assert_eq!(pixel, GetPixel(dc, x + size, y));
                        }
                    }
                    assert!(has_ink, "{text} at {size}px");
                }
            }
            r.begin(Some(100..200));
            assert!(r.visible());
            r.release_images();
            assert_eq!(r.images.len(), 0);
            assert!(r.visible());
            r.begin(None);
            assert!(!r.visible());
        }
    }
}
