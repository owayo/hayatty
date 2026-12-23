//! 1 フレーム中に使った向きの濃淡だけを保持し、文字色は描画時に指定する。
use super::{GlyphPass, rect};
use crate::paint::rounded::Corner;
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{CGContext, CGDataProvider, CGImage};

#[derive(Default)]
pub(super) struct Masks {
    size: i32,
    scale: usize,
    images: [Option<CFRetained<CGImage>>; 4],
}

impl Masks {
    // 画像マスクは今の塗り色で描かれるので、切り抜きと状態の保存が要らない。
    fn image(corner: Corner, scale: usize) -> Option<CFRetained<CGImage>> {
        let n = corner.size as usize * scale;
        let mut pixels = vec![0; n * n];
        // 画像マスクは 0 の画素を塗り、255 の画素を塗らない。
        corner.samples(scale, |x, y, alpha| pixels[y * n + x] = 255 - alpha);
        let data = CFData::from_bytes(&pixels);
        let provider = CGDataProvider::with_cf_data(Some(&data))?;
        // SAFETY: provider は n 行 × n バイトを持つ。decode の null は既定の対応を表す。
        unsafe { CGImage::mask_create(n, n, 8, 8, n, Some(&provider), std::ptr::null(), false) }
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
        let bounds = rect(corner.x, -corner.y - corner.size, corner.size, corner.size);
        CGContext::draw_image(Some(pass.begin()), bounds, Some(mask));
        true
    }
}
