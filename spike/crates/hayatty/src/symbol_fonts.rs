//! macOS terminal symbol fonts. Keep one lazily loaded face per configured entry.
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSBezierPath, NSColor, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSGraphicsContext, NSStringDrawing,
};
use objc2_foundation::{
    NSAffineTransform, NSCharacterSet, NSDictionary, NSPoint, NSRect, NSString,
};
use std::{cell::OnceCell, ops::RangeInclusive};
use toml_edit::DocumentMut;

type CachedFace = OnceCell<Option<(Retained<NSFont>, Retained<NSCharacterSet>)>>;

fn covering(
    face: &CachedFace,
    ch: char,
    load: impl FnOnce(f64) -> Option<Retained<NSFont>>,
) -> Option<&NSFont> {
    let (font, coverage) = face
        .get_or_init(|| {
            // One reference size. Drawing scales the outline to the current terminal cell.
            let font = load(16.0)?;
            let coverage = font.coveredCharacterSet();
            Some((font, coverage))
        })
        .as_ref()?;
    coverage.longCharacterIsMember(ch as u32).then_some(font)
}

struct NamedFont {
    name: String,
    face: CachedFace,
}

impl NamedFont {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            face: OnceCell::new(),
        }
    }

    fn covering(&self, ch: char) -> Option<&NSFont> {
        covering(&self.face, ch, |size| {
            NSFont::fontWithName_size(&NSString::from_str(&self.name), size)
        })
    }
}

pub fn private_use(ch: char) -> bool {
    matches!(ch as u32, 0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x100000..=0x10fffd)
}

fn codepoints(key: &str) -> Option<RangeInclusive<char>> {
    fn scalar(s: &str) -> Option<char> {
        let hex = s.trim().strip_prefix("U+")?;
        char::from_u32(u32::from_str_radix(hex, 16).ok()?)
    }
    let (first, last) = key.split_once('-').unwrap_or((key, key));
    let range = scalar(first)?..=scalar(last)?;
    (!range.is_empty()).then_some(range)
}

pub struct SymbolFonts {
    mappings: Vec<(RangeInclusive<char>, NamedFont)>,
    fallbacks: Vec<NamedFont>,
    bundled: CachedFace,
    prefer_bundled: bool,
}

impl SymbolFonts {
    // An explicit mapping has priority over the terminal's Latin font.
    pub fn maps_ascii(&self) -> bool {
        self.mappings
            .iter()
            .any(|(range, _)| *range.start() <= '~' && *range.end() >= ' ')
    }

    pub fn from_config(doc: &DocumentMut) -> Self {
        let mappings = doc
            .get("terminal-font-codepoint-map")
            .and_then(|v| v.as_table_like())
            .into_iter()
            .flat_map(|t| t.iter())
            .filter_map(|(key, val)| Some((codepoints(key)?, NamedFont::new(val.as_str()?))))
            .collect();
        let fallbacks = match doc.get("terminal-symbol-fonts").and_then(|v| v.as_array()) {
            Some(names) => names
                .iter()
                .filter_map(|v| v.as_str())
                .map(NamedFont::new)
                .collect(),
            None => ["Symbols Nerd Font Mono", "MesloLGS NF"]
                .map(NamedFont::new)
                .into(),
        };
        Self {
            mappings,
            fallbacks,
            bundled: OnceCell::new(),
            prefer_bundled: crate::preferences::prefer_bundled_fonts(doc),
        }
    }

    pub fn prefer_bundled(&mut self, on: bool) {
        self.prefer_bundled = on;
        // Release the faces and look for fonts installed since the last lookup.
        let mapped = self.mappings.iter_mut().map(|(_, font)| font);
        for font in mapped.chain(&mut self.fallbacks) {
            font.face.take();
        }
        self.bundled.take();
    }

    fn bundled(&self, ch: char) -> Option<&NSFont> {
        covering(&self.bundled, ch, crate::platform::bundled_fonts::symbols)
    }

    // The configured order stays. Only the source of the shipped face changes, and an
    // installed copy can still supply glyphs that the bundled one lacks.
    fn named<'a>(&'a self, font: &'a NamedFont, ch: char) -> Option<&'a NSFont> {
        if self.prefer_bundled
            && crate::platform::bundled_fonts::is_symbols(&font.name)
            && let Some(face) = self.bundled(ch)
        {
            return Some(face);
        }
        font.covering(ch)
    }

    pub fn for_char(&self, ch: char, primary: &NSFont, has_builtin: bool) -> Option<&NSFont> {
        for (range, face) in self.mappings.iter().rev() {
            if range.contains(&ch)
                && let Some(font) = self.named(face, ch)
            {
                return Some(font);
            }
        }
        if has_builtin
            || !private_use(ch)
            || primary
                .coveredCharacterSet()
                .longCharacterIsMember(ch as u32)
        {
            return None;
        }
        self.fallbacks
            .iter()
            .find_map(|face| self.named(face, ch))
            .or_else(|| self.bundled(ch))
    }
}

pub fn draw(text: &str, font: &NSFont, ink: &NSColor, point_size: f64, cell: NSRect) {
    let text = NSString::from_str(text);
    // SAFETY: the attributes contain the AppKit types required by these two keys.
    let attrs = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &[font, ink],
        )
    };
    // SAFETY: measurement and drawing use the same typed attributes above.
    let size = unsafe { text.sizeWithAttributes(Some(&attrs)) };
    let scale = (point_size / font.pointSize())
        .min(cell.size.width / size.width.max(1.0))
        .min(cell.size.height / size.height.max(1.0));
    let transform = NSAffineTransform::transform();
    transform.translateXBy_yBy(
        cell.origin.x + (cell.size.width - size.width * scale) / 2.0,
        cell.origin.y + (cell.size.height - size.height * scale) / 2.0,
    );
    transform.scaleBy(scale);
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::clipRect(cell);
    transform.concat();
    unsafe { text.drawAtPoint_withAttributes(NSPoint::default(), Some(&attrs)) };
    NSGraphicsContext::restoreGraphicsState_class();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codepoint_ranges_include_both_ends_and_reject_invalid_scalars() {
        let logos = codepoints("U+100000-U+100004").unwrap();
        assert!(logos.contains(&'\u{100000}') && logos.contains(&'\u{100004}'));
        assert!(!logos.contains(&'\u{100005}'));
        assert_eq!(codepoints("U+F179"), Some('\u{f179}'..='\u{f179}'));
        for invalid in ["U+F07C-U+E0B0", "U+110000", "U+D800", "not-a-range"] {
            assert!(codepoints(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn only_missing_private_use_glyphs_open_the_bundle() {
        let doc = r#"terminal-symbol-fonts = []"#.parse().unwrap();
        let fonts = SymbolFonts::from_config(&doc);
        let primary = NSFont::fontWithName_size(&NSString::from_str("Menlo"), 13.0).unwrap();
        assert!(fonts.for_char('A', &primary, false).is_none());
        assert!(fonts.for_char('\u{e0b0}', &primary, true).is_none());
        assert!(fonts.bundled.get().is_none());
        // No bundled face in a bare test executable. Cache the failed attempt too.
        assert!(fonts.for_char('\u{10fffd}', &primary, false).is_none());
        assert!(fonts.bundled.get().is_some_and(Option::is_none));
        assert!(covering(&fonts.bundled, '\u{ee9c}', |_| panic!("retried")).is_none());
    }

    #[test]
    fn a_private_glyph_in_the_primary_or_configured_face_skips_the_bundle() {
        let doc = r#"terminal-symbol-fonts = ["Test Face"]"#.parse().unwrap();
        let fonts = SymbolFonts::from_config(&doc);
        let primary = NSFont::fontWithName_size(&NSString::from_str("Menlo"), 13.0).unwrap();
        let ch = '\u{ee9c}';
        let configured = covering(
            &fonts.fallbacks[0].face,
            ch,
            crate::platform::bundled_fonts::test_symbols,
        )
        .unwrap();
        assert!(fonts.for_char(ch, configured, false).is_none());
        assert!(std::ptr::eq(
            fonts.for_char(ch, &primary, false).unwrap(),
            configured
        ));
        assert!(fonts.bundled.get().is_none());
    }

    #[test]
    fn symbols_outside_the_configured_faces_reuse_the_bundled_face() {
        let doc = r#"terminal-symbol-fonts = ["Menlo"]"#.parse().unwrap();
        let fonts = SymbolFonts::from_config(&doc);
        let primary = NSFont::fontWithName_size(&NSString::from_str("Menlo"), 13.0).unwrap();
        let face = covering(
            &fonts.bundled,
            '\u{ee9c}',
            crate::platform::bundled_fonts::test_symbols,
        )
        .unwrap();
        for ch in ['\u{ee9c}', '\u{f035b}'] {
            assert!(std::ptr::eq(
                fonts.for_char(ch, &primary, false).unwrap(),
                face
            ));
        }
    }

    #[test]
    fn explicit_mapping_precedes_primary_and_skips_unusable_entries() {
        let doc = r#"terminal-font-codepoint-map = { "U+0040-U+0042" = "Helvetica", "U+0041" = "No Such Test Font" }
terminal-symbol-fonts = []"#.parse().unwrap();
        let fonts = SymbolFonts::from_config(&doc);
        let primary = NSFont::fontWithName_size(&NSString::from_str("Menlo"), 13.0).unwrap();
        assert_eq!(
            fonts
                .for_char('A', &primary, false)
                .unwrap()
                .familyName()
                .unwrap()
                .to_string(),
            "Helvetica"
        );
        assert!(fonts.for_char('C', &primary, false).is_none());
        assert!(fonts.maps_ascii());
        assert!(!SymbolFonts::from_config(&DocumentMut::new()).maps_ascii());
        assert!(fonts.for_char('\u{100004}', &primary, false).is_none());
    }
}
