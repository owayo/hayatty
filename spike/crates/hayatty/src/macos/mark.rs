//! Status marks at the start of a tab name. A monospaced UI font may carry them
//! as small glyphs. Borrow the mark of the system font, at a matching cap height.
use super::*;

pub(super) struct MarkFace {
    font: Retained<NSFont>,
    // From the top of the text to the top of this face, with a shared baseline.
    top: f64,
}

impl MarkFace {
    fn new(body: &NSFont) -> Self {
        let size = body.pointSize();
        let system = NSFont::systemFontOfSize(size);
        let font = NSFont::systemFontOfSize((size * body.capHeight() / system.capHeight()).max(1.));
        let layout = NSLayoutManager::new();
        let top =
            layout.defaultBaselineOffsetForFont(body) - layout.defaultBaselineOffsetForFont(&font);
        Self { font, top }
    }
}

impl AppKitSurface<'_> {
    pub(super) fn draw_mark(
        &mut self,
        [x, y, room]: [i32; 3],
        color: u32,
        mark: char,
    ) -> Option<i32> {
        if self.settings.family == crate::preferences::DEFAULT_FONT {
            return None;
        }
        let set = Rc::clone(&self.set);
        let body = &set.fonts[Font::Body as usize];
        let face = set.mark.get_or_init(|| MarkFace::new(body));
        let text = NSString::from_str(mark.encode_utf8(&mut [0; 4]));
        let width = |font: &NSFont| {
            // SAFETY: NSFontAttributeName is paired with an NSFont.
            unsafe {
                let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
                    &[NSFontAttributeName],
                    &[font],
                );
                text.sizeWithAttributes(Some(&attrs)).width
            }
        };
        let wanted = width(&face.font);
        let logical = wanted.ceil() as i32;
        // Leave a font alone when its own mark is about as large as this one.
        if width(body) * 9. >= wanted * 8. || logical > room {
            return None;
        }
        self.flush_ascii();
        if let Some(pass) = &mut self.pass {
            pass.finish();
        }
        let font: &NSFont = &face.font;
        // SAFETY: the attribute keys are paired with NSFont and NSColor.
        unsafe {
            let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font, self.colors.appkit(color)],
            );
            // Labels in the UI fonts start one point below y, as in text().
            let origin = NSPoint::new(f64::from(x), f64::from(y + 1) + face.top);
            text.drawAtPoint_withAttributes(origin, Some(&attrs));
        }
        Some(logical)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    #[test]
    fn a_small_mark_grows_without_changing_the_default_font() {
        autoreleasepool(|_| {
            let mut fonts = crate::preferences::Fonts::defaults();
            let set = test_fonts();
            let rows = |settings: &crate::preferences::Fonts, mark: bool| {
                let mut advance = None;
                let pixels = bitmap(64, 64, 2, || {
                    let mut c = surface(settings, &set);
                    if mark {
                        advance = c.draw_mark([4, 4, 28], 0xffffff, '◐');
                        if let Some(width) = advance {
                            assert_eq!(c.draw_mark([4, 4, width - 1], 0xffffff, '◐'), None);
                        }
                    } else {
                        c.text(4, 4, Font::Body, 0xffffff, "◐");
                    }
                });
                let lit = pixels
                    .chunks(64)
                    .filter(|row| row.iter().any(|p| p[0] > 96))
                    .count();
                (advance, lit)
            };
            assert_eq!(rows(&fonts, true), (None, 0));
            fonts.family = "Menlo".into();
            let (advance, height) = rows(&fonts, true);
            if advance.is_some() {
                assert!(height > rows(&fonts, false).1);
            }
        });
    }
}
