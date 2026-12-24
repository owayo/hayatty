//! 端末のウィンドウの色空間。
use objc2::rc::Retained;
use objc2_app_kit::NSColorSpace;

/// 指定しないと画面の色空間になり、広色域の画面では、Core Animation が描画先を 1 画素 8 バイトで
/// 確保する。描く色はすべて sRGB で指定しているので、4 バイトの sRGB で足りる。
pub(super) fn space() -> Retained<NSColorSpace> {
    NSColorSpace::sRGBColorSpace()
}

#[cfg(test)]
mod tests {
    use super::super::{tests::*, *};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapContextGetData, CGBlendMode,
        CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
        CGImageByteOrderInfo, CGImageComponentInfo, kCGColorSpaceDisplayP3, kCGColorSpaceSRGB,
    };
    use std::path::PathBuf;

    fn named(name: &CFString) -> CFRetained<CGColorSpace> {
        CGColorSpace::with_name(Some(name)).unwrap()
    }

    // Core Animation と同じく、広色域の色空間だけを 1 画素 8 バイトの浮動小数で持つ。
    fn buffer(space: &CGColorSpace, w: usize, h: usize) -> CFRetained<CGContext> {
        let (bits, info) = if space.is_wide_gamut_rgb() {
            let float = CGImageComponentInfo::Float.0 | CGImageByteOrderInfo::Order16Little.0;
            (16, CGImageAlphaInfo::PremultipliedLast.0 | float)
        } else {
            (8, CGImageAlphaInfo::NoneSkipLast.0)
        };
        // SAFETY: Core Graphics が領域を確保する。1 行は w 画素で、余りは無い。
        unsafe {
            CGBitmapContextCreate(
                std::ptr::null_mut(),
                w,
                h,
                bits,
                w * bits / 2,
                Some(space),
                info,
            )
        }
        .unwrap()
    }

    // 比べるために、8 ビットの sRGB へ直した画素。
    fn pixels(cg: &CGContext, w: usize, h: usize) -> Vec<[u8; 3]> {
        let out = buffer(&named(unsafe { kCGColorSpaceSRGB }), w, h);
        let image = CGBitmapContextCreateImage(Some(cg)).unwrap();
        CGContext::set_blend_mode(Some(&out), CGBlendMode::Copy);
        CGContext::draw_image(Some(&out), rect(0, 0, w as i32, h as i32), Some(&image));
        let data = CGBitmapContextGetData(Some(&out)).cast::<[u8; 4]>();
        // SAFETY: out が w * h 画素を持ち、読む間は誰も描かない。
        unsafe { std::slice::from_raw_parts(data, w * h) }
            .iter()
            .map(|&[r, g, b, _]| [r, g, b])
            .collect()
    }

    fn body(space: &CGColorSpace, a: &App, fonts: &Rc<FontSet>, scale: usize) -> Vec<[u8; 3]> {
        let (w, h) = (a.width as usize * scale, a.height as usize * scale);
        let cg = buffer(space, w, h);
        CGContext::translate_ctm(Some(&cg), 0., h as f64);
        CGContext::scale_ctm(Some(&cg), scale as f64, -(scale as f64));
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        let mut c = surface(&a.font, fonts);
        c.rect(0, 0, a.width, a.height, 0, a.colors().base);
        paint::terminal_rows(a, &mut c, 0..a.tab().term.rows());
        drop(c);
        NSGraphicsContext::restoreGraphicsState_class();
        pixels(&cg, w, h)
    }

    #[test]
    fn a_window_buffer_takes_four_bytes_per_pixel() {
        // Core Animation は、広色域かどうかで 1 画素の大きさを決める。
        let space = super::space().CGColorSpace().unwrap();
        assert!(!space.is_wide_gamut_rgb());
    }

    #[test]
    fn icons_do_not_widen_the_window_buffer() {
        // 広色域の画像を 1 つ描くだけで、Core Animation は 1 画素 8 バイトに戻す。
        let mut paths = vec![PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../assets/icons"
        ))];
        let mut checked = 0;
        while let Some(path) = paths.pop() {
            if path.is_dir() {
                paths.extend(path.read_dir().unwrap().map(|entry| entry.unwrap().path()));
            } else if path.extension().is_some_and(|e| e == "png") {
                let png = std::fs::read(&path).unwrap();
                // SAFETY: png は image より長く残る。
                let image = unsafe {
                    let data = CGDataProvider::with_data(
                        std::ptr::null_mut(),
                        png.as_ptr().cast(),
                        png.len(),
                        None,
                    );
                    CGImage::with_png_data_provider(
                        data.as_deref(),
                        std::ptr::null(),
                        false,
                        CGColorRenderingIntent::RenderingIntentDefault,
                    )
                };
                let space = CGImage::color_space(image.as_deref()).unwrap();
                assert!(!space.is_wide_gamut_rgb(), "{}", path.display());
                checked += 1;
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn colors_match_a_wide_gamut_window() {
        use crate::images::tests::{placeholders, transmit};
        autoreleasepool(|_| {
            let ours = super::space().CGColorSpace().unwrap();
            let wide = named(unsafe { kCGColorSpaceDisplayP3 });
            let fonts = test_fonts();
            let text = "The quick brown fox {}[]()\r\n日本語の文章です。\r\n\
                        \x1b[1mbold\x1b[0m \x1b[4:3mcurly\x1b[0m ──┼── ╭╮ ░▒▓█ ⣿⡇ ⏺ e\u{301}";
            let ansi: String = (30..38)
                .flat_map(|n| [n, n + 60])
                .map(|n| format!("\x1b[{n}mAg色 "))
                .collect();
            let palette: String = (0..=255).map(|n| format!("\x1b[48;5;{n}m ")).collect();
            let gradient: Vec<_> = (0..64 * 64u32)
                .flat_map(|i| [(i % 64 * 4) as u8, (i / 64 * 4) as u8, (i * 7) as u8, 255])
                .collect();
            let mut image = transmit("i=1,c=8,r=4,f=32,s=64,v=64", &gradient);
            image.extend_from_slice(placeholders(1, 8, 4).as_bytes());
            let [dark, others @ ..] = &crate::theme::THEMES;
            let scenes = [ansi.as_bytes(), palette.as_bytes(), &image, text.as_bytes()]
                .map(|bytes| (dark, bytes))
                .into_iter()
                .chain(others.iter().map(|theme| (theme, text.as_bytes())));
            let mut a = crate::app::tests::app();
            for (n, (theme, bytes)) in scenes.enumerate() {
                a.appearance.selected = *theme;
                for scale in [1, 2] {
                    a.set_display_scale(scale as f32);
                    a.tab_mut().term.feed(b"\x1bc\x1b[?25l");
                    let blank = body(&ours, &a, &fonts, scale);
                    a.tab_mut().term.feed(bytes);
                    let ours = body(&ours, &a, &fonts, scale);
                    assert!(ours != blank, "scene {n}, scale {scale}");
                    // 塗りつぶした面は変わらず、文字の縁だけが、混ぜる値の違いで 2 まで変わる。
                    let far = |(a, b): (&[u8; 3], &[u8; 3])| {
                        a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 3)
                    };
                    let wide = body(&wide, &a, &fonts, scale);
                    let at = ours.iter().zip(&wide).position(far);
                    let pair = at.map(|i| (i, ours[i], wide[i]));
                    assert_eq!(pair, None, "scene {n}, scale {scale}");
                }
            }
        });
    }

    #[test]
    fn a_separate_cursor_matches_the_text_in_the_window() {
        autoreleasepool(|_| {
            let space = super::space().CGColorSpace().unwrap();
            let fonts = test_fonts();
            for scale in [1, 2] {
                let mut a = crate::app::tests::app();
                let _tx = crate::app::tests::connect_output(a.tab_mut());
                a.set_display_scale(scale as f32);
                for text in ["g", "日", "😀", "🟩", "e\u{301}"] {
                    a.tab_mut()
                        .term
                        .feed(format!("\x1b[2J\x1b[2 q\x1b[3;4H{text}\x1b[3;4H").as_bytes());
                    let cursor = paint::Cursor::new(&a).unwrap();
                    let [x, y, w, h] = cursor.area.map(|n| n as usize * scale);
                    let picture =
                        cursor::picture(&a, &cursor, scale as f64, Some(&space), fonts.clone());
                    let whole = body(&space, &a, &fonts, scale);
                    let under: Vec<_> = whole
                        .chunks(a.width as usize * scale)
                        .skip(y)
                        .take(h)
                        .flat_map(|line| &line[x..x + w])
                        .copied()
                        .collect();
                    assert!(
                        pixels(&picture.unwrap(), w, h) == under,
                        "{text}, scale {scale}"
                    );
                }
            }
        });
    }
}
