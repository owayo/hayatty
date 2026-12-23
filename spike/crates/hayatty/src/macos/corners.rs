//! 1 フレーム中に使った向きの濃淡だけを保持し、文字色は描画時に指定する。
use super::{GlyphPass, rect};
use crate::paint::rounded::Corner;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapContextGetData, CGColorSpace,
    CGContext, CGImage, CGInterpolationQuality,
};

#[derive(Default)]
pub(super) struct Masks {
    size: i32,
    scale: usize,
    images: [Option<CFRetained<CGImage>>; 4],
}

impl Masks {
    fn image(corner: Corner, scale: usize) -> Option<CFRetained<CGImage>> {
        let n = corner.size as usize * scale;
        let space = CGColorSpace::new_device_gray()?;
        // SAFETY: 1 画素 1 バイト、各行 n バイトの画像を Core Graphics に確保させる。
        let bitmap =
            unsafe { CGBitmapContextCreate(std::ptr::null_mut(), n, n, 8, n, Some(&space), 0) }?;
        let data = CGBitmapContextGetData(Some(&bitmap));
        if data.is_null() {
            return None;
        }
        // SAFETY: bitmap を保持し、画像を作る前に全 n × n 画素を書き込む。
        let pixels = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), n * n) };
        corner.samples(scale, |x, y, alpha| pixels[y * n + x] = alpha);
        CGBitmapContextCreateImage(Some(&bitmap))
    }

    pub(super) fn draw(&mut self, pass: &mut GlyphPass, corner: Corner) -> bool {
        let scale = if CGContext::user_space_to_device_space_transform(Some(&pass.context))
            .a
            .abs()
            >= 1.5
        {
            2
        } else {
            1
        };
        if (self.size, self.scale) != (corner.size, scale) {
            self.size = corner.size;
            self.scale = scale;
            self.images = Default::default();
        }
        let slot = &mut self.images[corner.index()];
        if slot.is_none() {
            *slot = Self::image(corner, scale);
        }
        let Some(mask) = slot else {
            return false;
        };
        let cg = Some(pass.begin());
        let bounds = rect(corner.x, -corner.y - corner.size, corner.size, corner.size);
        CGContext::save_g_state(cg);
        CGContext::set_interpolation_quality(cg, CGInterpolationQuality::None);
        CGContext::clip_to_mask(cg, bounds, Some(mask));
        CGContext::fill_rect(cg, bounds);
        CGContext::restore_g_state(cg);
        true
    }
}
