use super::{CFRetained, CTFont, NSRect, Reach, Type, glyph_bounds};

// FontSet owns the baseline and cell height. Core Text reports design bounds
// in points, before the graphics context applies the display scale.
#[derive(Default)]
pub(super) struct WideInkCache {
    // Retain only the four most recently resolved faces, including fallbacks.
    faces: [Option<Box<Face>>; 4],
    #[cfg(test)]
    pub(super) measured: usize,
}

type Page = [u8; 256];
type Pages = [Option<Box<Page>>; 256];

struct Face {
    font: CFRetained<CTFont>,
    pages: Pages,
}

const _: () = assert!(size_of::<Face>() + 256 * size_of::<Page>() <= 67 * 1024);

pub(super) struct Ink {
    pub(super) reach: Reach,
    pub(super) extends_left: bool,
}

// One byte per glyph. Zero is unmeasured. The low seven bits store the
// vertical overhang + 1, or UNBOUNDED when a full redraw is required.
const LEFT: u8 = 0x80;
const UNBOUNDED: u8 = 0x7f;

impl WideInkCache {
    pub(super) fn measure(
        &mut self,
        font: &CTFont,
        glyphs: &mut [u16],
        baseline: f64,
        height: i32,
    ) -> Ink {
        // Preserve the exact bounds even for unusually wide terminal fonts.
        if height / 2 >= i32::from(UNBOUNDED - 1) {
            let bounds = glyph_bounds(font, glyphs);
            return Ink {
                reach: Reach::new(bounds, baseline, height),
                extends_left: bounds.origin.x < 0.,
            };
        }

        // CTFont equality covers size and transform, including synthetic italic.
        // A fallback can be a new object for each run.
        match self
            .faces
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|face| *face.font == *font))
        {
            Some(0) => {}
            Some(i) => self.faces[..=i].rotate_right(1),
            None => {
                self.faces.rotate_right(1);
                self.faces[0] = Some(Box::new(Face {
                    font: font.retain(),
                    pages: [const { None }; 256],
                }));
            }
        }
        let face = self.faces[0].as_mut().unwrap();
        cached_ink(&mut face.pages, glyphs, baseline, height, |mut glyph| {
            #[cfg(test)]
            {
                self.measured += 1;
            }
            glyph_bounds(font, std::slice::from_mut(&mut glyph))
        })
    }
}

fn cached_ink(
    pages: &mut Pages,
    glyphs: &[u16],
    baseline: f64,
    height: i32,
    mut measure: impl FnMut(u16) -> NSRect,
) -> Ink {
    let mut level = 1;
    let mut extends_left = false;
    for &glyph in glyphs {
        let [page, offset] = glyph.to_be_bytes();
        let page = pages[usize::from(page)].get_or_insert_with(|| Box::new([0; 256]));
        let saved = &mut page[usize::from(offset)];
        if *saved == 0 {
            let bounds = measure(glyph);
            let reach = Reach::new(bounds, baseline, height);
            *saved = if reach == Reach::FAR {
                UNBOUNDED
            } else {
                reach.largest() as u8 + 1
            };
            if bounds.origin.x < 0. {
                *saved |= LEFT;
            }
        }
        // All glyphs share an origin in the union returned by Core Text.
        // Keep looking for left overlap even after unbounded vertical ink.
        level = level.max(*saved & !LEFT);
        extends_left |= *saved & LEFT != 0;
    }
    // 1 バイトに収めるため上下を分けずに覚え、大きいほうにそろえて返す。
    let reach = if level == UNBOUNDED {
        Reach::FAR
    } else {
        let extra = u16::from(level) - 1;
        Reach {
            above: extra,
            below: extra,
        }
    };
    Ink {
        reach,
        extends_left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{NSFont, autoreleasepool, map_glyphs, ns_string, rect, sheared};

    #[test]
    fn sparse_pages_measure_each_glyph_once_and_preserve_unbounded_ink() {
        let mut pages: Pages = [const { None }; 256];
        let mut seen = Vec::new();
        let ink = cached_ink(&mut pages, &[255, 0, 256, 255], 13., 16, |glyph| {
            seen.push(glyph);
            match glyph {
                255 => rect(-1, -5, 6, 12),
                256 => rect(0, 0, 6, 16),
                _ => rect(0, 0, 6, 12),
            }
        });
        assert_eq!(seen, [255, 0, 256]);
        assert_eq!(pages.iter().flatten().count(), 2);
        assert!(ink.extends_left);
        assert_eq!(ink.reach, Reach { above: 4, below: 4 });
        let clipped = cached_ink(&mut pages, &[u16::MAX, 255], 13., 16, |glyph| {
            assert_eq!(glyph, u16::MAX);
            rect(0, 0, 6, 24)
        });
        assert!(clipped.extends_left);
        assert_eq!(clipped.reach, Reach::FAR);
        assert_eq!(pages.iter().flatten().count(), 3);
        let hit = cached_ink(&mut pages, &[u16::MAX], 13., 16, |_| panic!());
        assert!(!hit.extends_left);
        assert_eq!(hit.reach, Reach::FAR);
    }

    #[test]
    fn glyph_ids_are_local_to_the_resolved_face_size_and_transform() {
        autoreleasepool(|_| {
            let mut cache = WideInkCache::default();
            let regular = NSFont::fontWithName_size(ns_string!("Menlo"), 13.).unwrap();
            let bold = NSFont::fontWithName_size(ns_string!("Menlo-Bold"), 13.).unwrap();
            let large = NSFont::fontWithName_size(ns_string!("Menlo"), 40.).unwrap();
            let base: &CTFont = (*regular).as_ref();
            let italic = sheared(base);
            let faces = [base, (*bold).as_ref(), (*large).as_ref(), &*italic];
            for (index, face) in faces.into_iter().enumerate() {
                let mut glyphs = [0; 3];
                let mut chars = (*b"gAg").map(u16::from);
                assert!(map_glyphs(face, &mut chars, &mut glyphs));
                let order = glyphs;
                let bounds = glyph_bounds(face, &mut glyphs);
                let ink = cache.measure(face, &mut glyphs, 13., 16);
                assert_eq!(glyphs, order);
                assert_eq!(cache.measured, 2 * (index + 1));
                let reach = Reach::new(bounds, 13., 16);
                assert_eq!(ink.reach.largest(), reach.largest());
                assert_eq!(ink.extends_left, bounds.origin.x < 0.);
            }
        });
    }
}
