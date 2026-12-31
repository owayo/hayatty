//! 最初の描画に使う書体を、AppKit の接続を待つ間に別スレッドで一度描く。書体の検索と読み込みの
//! 結果は OS がプロセス内で使い回すので、画面側の最初の描画が短くなる。画面側はこのスレッドを
//! 待たず、描いた画素も使わない。
use super::*;
use crate::preferences::Fonts;
use toml_edit::DocumentMut;

const SIZE: (usize, usize) = (256, 32);

pub(super) fn start(doc: &DocumentMut) {
    let doc = doc.clone();
    // スレッドを作れなくても、画面側が書体を読み込んで描く。
    let _ = std::thread::Builder::new()
        .name("ui-font".into())
        .spawn(move || autoreleasepool(|_| drop(draw(&samples(&Fonts::load(&doc))))));
}

// サイドバーの見出しと、プロンプトに使う半角の文字。
fn samples(fonts: &Fonts) -> [(Retained<NSFont>, &'static str); 2] {
    let latin = fonts.name(FontTarget::Latin);
    let size = f64::from(fonts.terminal_size);
    let terminal = bundled_fonts::latin(latin, size).map_or_else(|| face(latin, size), |[f, _]| f);
    [
        (
            face(&fonts.family, f64::from(fonts.size)),
            tr!("ワークスペース", "Workspaces"),
        ),
        (terminal, "~ $"),
    ]
}

fn draw(samples: &[(Retained<NSFont>, &str)]) -> Option<CFRetained<CGContext>> {
    use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace};
    let space = CGColorSpace::new_device_rgb()?;
    let (w, h) = SIZE;
    // SAFETY: Core Graphics owns the 32-bit RGB buffer with one skipped byte per pixel.
    let cg =
        unsafe { CGBitmapContextCreate(std::ptr::null_mut(), w, h, 8, w * 4, Some(&space), 5) }?;
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, false);
    // 描く先はスレッドごとに持つので、画面側の描画には影響しない。
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    for (font, text) in samples {
        // SAFETY: each attribute name is paired with its documented type.
        unsafe {
            let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font, &rgb(0xffffff)],
            );
            NSString::from_str(text).drawAtPoint_withAttributes(NSPoint::ZERO, Some(&attrs));
        }
    }
    NSGraphicsContext::restoreGraphicsState_class();
    Some(cg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts(config: &str) -> Fonts {
        Fonts::load(&config.parse().unwrap())
    }

    #[test]
    fn the_samples_use_the_configured_faces_and_sizes() {
        let [(ui, _), (terminal, _)] = samples(&fonts(
            "ui-font = 'Helvetica'\nui-font-size = 15\nterminal-font-latin = 'Courier'\nterminal-font-size = 18",
        ));
        assert_eq!(
            (ui.fontName().to_string(), ui.pointSize()),
            ("Helvetica".into(), 15.)
        );
        assert_eq!(
            (terminal.fontName().to_string(), terminal.pointSize()),
            ("Courier".into(), 18.)
        );
    }

    #[test]
    fn a_missing_face_falls_back_as_the_window_does() {
        let fonts = fonts("ui-font = 'No Such Face'\nterminal-font-latin = 'No Such Face'");
        let [(ui, _), (terminal, _)] = samples(&fonts);
        let system = NSFont::systemFontOfSize(f64::from(fonts.size));
        assert_eq!(ui.fontName(), system.fontName());
        let latin = face(bundled_fonts::default_latin(), terminal.pointSize());
        assert_eq!(terminal.fontName(), latin.fontName());
    }

    // 画面側の描く先が無いスレッドでも、どちらの文字も実際に描く。
    #[test]
    fn every_sample_reaches_the_bitmap_on_another_thread() {
        std::thread::spawn(|| {
            for sample in samples(&fonts("")) {
                let cg = draw(&[sample]).unwrap();
                let data = objc2_core_graphics::CGBitmapContextGetData(Some(&cg)).cast::<u8>();
                // SAFETY: the context owns SIZE pixels of four bytes and nobody draws any more.
                let bytes = unsafe { std::slice::from_raw_parts(data, SIZE.0 * SIZE.1 * 4) };
                assert!(bytes.iter().any(|&b| b != 0));
                assert!(NSGraphicsContext::currentContext().is_none());
            }
        })
        .join()
        .unwrap();
    }
}
