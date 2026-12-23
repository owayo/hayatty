//! 1 文字ずつ描く記号・絵文字・結合文字の、描き方と行の外へはみ出す量。
use super::{
    AnyObject, CFRetained, CGContext, CTFont, CTFontSymbolicTraits, NSDictionary, NSFont,
    NSFontAttributeName, NSGraphicsContext, NSPoint, NSString, NSStringDrawing, PAD, Reach, Type,
    glyph_bounds, overhang_limit, paint, with_glyphs,
};
use crate::symbol_fonts::SymbolFonts;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetData, CGColorSpace, CGImageAlphaInfo,
};
use std::collections::HashMap;

// 絵文字を敷き詰めた画面でも収まる数。超えたら捨てて調べ直し、際限なく増やさない。
const CAPACITY: usize = 1024;
// 家族や国旗の絵文字は 30 バイト前後。結合文字を重ね続けた長い文字列は覚えない。
const LONGEST: usize = 64;

#[derive(Clone)]
pub(super) struct Cluster {
    // Core Text でそのまま描ける字形。無ければ AppKit に描かせ、reach の範囲で切り抜く。
    pub(super) glyph: Option<(CFRetained<CTFont>, u16)>,
    pub(super) reach: Reach,
}

// FontSet が持ち、書体の設定が変わると一緒に捨てる。書体の番号ごとに分ける。
#[derive(Default)]
pub(super) struct ClusterCache {
    scale: f32,
    faces: [HashMap<Box<str>, Cluster>; 8],
    #[cfg(test)]
    pub(super) resolved: usize,
}

impl ClusterCache {
    pub(super) fn get(
        &mut self,
        scale: f32,
        face: usize,
        text: &str,
        resolve: impl FnOnce() -> Cluster,
    ) -> Cluster {
        // 範囲は画素から決めているので、倍率の違う画面へ移ったら調べ直す。
        if self.scale != scale {
            self.scale = scale;
            self.faces.iter_mut().for_each(HashMap::clear);
        }
        if let Some(known) = self.faces[face].get(text) {
            return known.clone();
        }
        #[cfg(test)]
        {
            self.resolved += 1;
        }
        let cluster = resolve();
        if text.len() <= LONGEST {
            if self.faces.iter().map(HashMap::len).sum::<usize>() >= CAPACITY {
                self.faces.iter_mut().for_each(HashMap::clear);
            }
            self.faces[face].insert(text.into(), cluster.clone());
        }
        cluster
    }
}

impl Cluster {
    pub(super) fn resolve(
        face: &NSFont,
        symbols: &SymbolFonts,
        text: &str,
        offset: f64,
        baseline: f64,
        height: i32,
        scale: f32,
    ) -> Self {
        let limit = overhang_limit(height);
        let mut plain = None;
        if plain_glyph(text) {
            with_glyphs(face, symbols, text, |font, glyphs| {
                // SAFETY: reading the traits of a live font has no other preconditions.
                let traits = unsafe { font.symbolic_traits() };
                if traits.contains(CTFontSymbolicTraits::TraitColorGlyphs) {
                    return;
                }
                let reach = Reach::new(glyph_bounds(font, glyphs), baseline, height);
                plain = (reach.largest() <= limit).then(|| Self {
                    glyph: Some((font.retain(), glyphs[0])),
                    reach,
                });
            });
        }
        plain.unwrap_or_else(|| {
            let string = NSString::from_str(text);
            // SAFETY: the attribute key is paired with an NSFont.
            let (attrs, size) = unsafe {
                let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
                    &[NSFontAttributeName],
                    &[face],
                );
                let size = string.sizeWithAttributes(Some(&attrs));
                (attrs, size)
            };
            // 画像を作れなければ、許す範囲の端まで出るものとして扱う。
            let width = size.width.ceil() as i32;
            let reach = painted_reach(&string, &attrs, width, offset, height, scale);
            let reach = reach.unwrap_or(Reach::FAR);
            Self {
                glyph: None,
                reach: reach.cut(limit),
            }
        })
    }
}

// AppKit は基線を画素にそろえて描くので、触れる行は計算した範囲と 1 画素ずれることがある。
// 画面と同じ倍率の画像に描いた画素から求める。字形は OS が覚えるので、続けて画面へ描くのは速い。
fn painted_reach(
    string: &NSString,
    attrs: &NSDictionary<NSString, AnyObject>,
    width: i32,
    offset: f64,
    height: i32,
    scale: f32,
) -> Option<Reach> {
    // macOS の画面の倍率は 1 か 2。
    let scale = scale.ceil().max(1.) as i32;
    // 文字の行の上下に、同じ高さの行を 1 つずつ置く。
    let row = (height * scale) as usize;
    let stride = ((width.clamp(0, 1024) + 2 * PAD) * scale) as usize * 4;
    // SAFETY: Core Graphics allocates 3 * row lines of stride bytes and owns them.
    let cg = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            stride / 4,
            3 * row,
            8,
            stride,
            Some(&*CGColorSpace::new_device_rgb()?),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGContext::translate_ctm(Some(&cg), 0., 3. * row as f64);
    CGContext::scale_ctm(Some(&cg), f64::from(scale), -f64::from(scale));
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    let origin = NSPoint::new(f64::from(PAD), f64::from(height) + offset);
    // SAFETY: the dictionary holds the font for this string.
    unsafe { string.drawAtPoint_withAttributes(origin, Some(attrs)) };
    NSGraphicsContext::restoreGraphicsState_class();
    CGContext::flush(Some(&cg));
    let data = CGBitmapContextGetData(Some(&cg));
    if data.is_null() {
        return None;
    }
    // SAFETY: cg is alive and nothing draws into it while the slice is read.
    let pixels = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), 3 * row * stride) };
    let inked = |line: &[u8]| line.iter().any(|&byte| byte != 0);
    let above = pixels[..row * stride].chunks_exact(stride).position(inked);
    let below = pixels[2 * row * stride..]
        .chunks_exact(stride)
        .rposition(inked);
    let points = |pixels: usize| pixels.div_ceil(scale as usize) as u16;
    Some(Reach {
        above: points(above.map_or(0, |line| row - line)),
        below: points(below.map_or(0, |line| line + 1)),
    })
}

// Core Text の 1 字形で描いても AppKit と同じ画素になる文字。前後の文字で形が変わる文字、
// 結合文字、全角の絵文字、私用領域は AppKit に任せる。
fn plain_glyph(text: &str) -> bool {
    let mut chars = text.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return false;
    };
    match hayatty_vt::width::char_width(ch) {
        1 => matches!(ch as u32, 0xa1..=0x52f | 0x1e00..=0x2bff | 0xff61..=0xff9f),
        2 => paint::wide_glyph(ch as u32),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_clusters_are_resolved_once_and_the_cache_stays_bounded() {
        let mut cache = ClusterCache::default();
        let blank = |above| Cluster {
            glyph: None,
            reach: Reach { above, below: 0 },
        };
        // 書体が違えば、同じ文字でも別に覚える。
        assert_eq!(cache.get(1., 0, "✅", || blank(2)).reach.above, 2);
        assert_eq!(cache.get(1., 1, "✅", || blank(3)).reach.above, 3);
        assert_eq!(cache.get(1., 0, "✅", || unreachable!()).reach.above, 2);
        let long = "e\u{301}".repeat(LONGEST);
        cache.get(1., 0, &long, || blank(1));
        assert_eq!(cache.get(1., 0, &long, || blank(4)).reach.above, 4);
        for n in 0..3 * CAPACITY {
            cache.get(1., n % 8, &n.to_string(), || blank(0));
            assert!(cache.faces.iter().map(HashMap::len).sum::<usize>() <= CAPACITY);
        }
        cache.get(1., 0, "✅", || blank(5));
        assert_eq!(cache.get(1., 0, "✅", || unreachable!()).reach.above, 5);
        // 倍率の違う画面へ移ったら調べ直す。
        assert_eq!(cache.get(2., 0, "✅", || blank(6)).reach.above, 6);
    }
}
