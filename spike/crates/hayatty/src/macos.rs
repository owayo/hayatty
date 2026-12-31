use crate::automation::{self, Arguments, Reply};
use crate::{
    app::*,
    images::Bitmap,
    paint::{self, Canvas, Font, UiIcon},
    preferences::FontTarget,
    shell::Launch,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSBezierPath, NSColor, NSCompositingOperation,
    NSCursor, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent,
    NSEventModifierFlags as Mods, NSFont, NSFontAttributeName, NSFontCharacterSetAttribute,
    NSFontDescriptor, NSFontManager, NSFontTraitMask, NSForegroundColorAttributeName,
    NSGraphicsContext, NSImage, NSLayoutManager, NSMenu, NSMenuItem, NSPasteboard,
    NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSStringDrawing, NSTextInputClient, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSViewToolTipOwner, NSWindow, NSWindowDelegate,
    NSWindowStyleMask as Mask, NSWorkspace,
};
use objc2_core_foundation::{CFRange, CFRetained, CFString, Type};
use objc2_core_graphics::{CGColor, CGContext};
use objc2_core_text::{CTFont, CTFontSymbolicTraits};
use objc2_foundation::{
    MainThreadMarker, NSAppleEventDescriptor as Descriptor, NSArray, NSAttributedString,
    NSCharacterSet, NSData, NSDictionary, NSNotification, NSNumber, NSObject, NSObjectProtocol,
    NSPoint, NSRange, NSRect, NSScriptCommand, NSSet, NSSize, NSString, NSURL, NSUserDefaults,
    ns_string,
};
use session_end::SessionEnd;
use std::{
    cell::{OnceCell, RefCell},
    ops::Range,
    process::ExitCode,
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

fn shortcut_key(code: u16, key: &str, mods: KeyModifiers, cmd: bool) -> shortcuts::Chord {
    use shortcuts::*;
    let code = match code {
        48 => TAB,
        36 | 76 => ENTER,
        51 => BACKSPACE,
        53 => ESC,
        117 => DELETE,
        116 => PGUP,
        121 => PGDN,
        123 => LEFT,
        124 => RIGHT,
        125 => DOWN,
        126 => UP,
        _ => match key.as_bytes() {
            [b'{'] => b'[',
            [b'}'] => b']',
            [c] if c.is_ascii_graphic() => c.to_ascii_uppercase(),
            _ => 0,
        },
    };
    Chord::from_event(code, mods.ctrl, mods.alt, mods.shift, cmd)
}

// キーコードが配列に依存しない特殊キーだけをここで変換する。
fn special_key(code: u16) -> Option<TerminalKey> {
    use TerminalKey::*;
    Some(match code {
        36 => Enter,
        48 => Tab,
        51 => Backspace,
        53 => Escape,
        114 => Insert,
        115 => Cursor('H'),
        116 => PageUp,
        117 => Delete,
        119 => Cursor('F'),
        121 => PageDown,
        123 => Cursor('D'),
        124 => Cursor('C'),
        125 => Cursor('B'),
        126 => Cursor('A'),
        65 => Keypad(b'.'),
        67 => Keypad(b'*'),
        69 => Keypad(b'+'),
        75 => Keypad(b'/'),
        76 => Keypad(b'\r'),
        78 => Keypad(b'-'),
        81 => Keypad(b'='),
        82..=89 => Keypad(b'0' + (code - 82) as u8),
        91..=92 => Keypad(b'8' + (code - 91) as u8),
        95 => Keypad(b','),
        _ => {
            const F_KEYS: [u16; 20] = [
                122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79,
                80, 90,
            ];
            Function(1 + F_KEYS.iter().position(|k| *k == code)? as u8)
        }
    })
}

fn mouse_modifiers(event: &NSEvent) -> MouseModifiers {
    let flags = event.modifierFlags();
    MouseModifiers {
        local: flags.intersects(Mods::Shift | Mods::Command),
        alt: flags.contains(Mods::Option),
        control: flags.contains(Mods::Control),
    }
}

pub(crate) fn middle_mouse_down(
    app: &RefCell<App>,
    pointer: Pointer,
    mods: MouseModifiers,
    redraw: impl FnOnce(),
) {
    let (x, y) = pointer.logical;
    if app.borrow_mut().focus_pane_on_click(x, y) {
        redraw();
    }
    app.borrow_mut()
        .mouse_down_at(pointer, MouseButton::Middle, mods);
}

define_class!(
    #[unsafe(super(NSScriptCommand))]
    #[name = "HayattyScriptCommand"]
    struct HayattyScriptCommand;

    impl HayattyScriptCommand {
        #[unsafe(method_id(performDefaultImplementation))]
        fn perform(&self) -> Option<Retained<NSObject>> {
            let result = VIEW.with(|slot| {
                let slot = slot.borrow();
                let view = slot.as_ref().ok_or(tr!("Hayatty の準備ができていません。", "Hayatty is not ready."))?;
                let event = self.appleEvent().ok_or(tr!("Apple イベントがありません。", "Missing Apple event."))?;
                apple_reply(view, &event)
            });
            match result {
                Ok(reply) => Some(reply),
                Err(message) => {
                    self.setScriptErrorNumber(-1708);
                    self.setScriptErrorString(Some(&NSString::from_str(message)));
                    None
                }
            }
        }
    }
);

fn apple_reply(view: &View, event: &Descriptor) -> Result<Retained<NSObject>, &'static str> {
    let code = event.eventID().to_be_bytes();
    let param = |key| event.paramDescriptorForKeyword(u32::from_be_bytes(key));
    let id = |key| param(key).map(|value| value.int32Value() as usize);
    let text = |key| {
        param(key)
            .and_then(|value| value.stringValue())
            .map(|s| s.to_string())
    };
    let args = Arguments {
        workspace: id(if &code == b"SelW" { *b"----" } else { *b"Wsid" }),
        tab: id(if &code == b"SelT" { *b"----" } else { *b"Tbid" }),
        path: text(*b"Wdir"),
        script: text(*b"----"),
    };
    let mut app = view
        .ivars()
        .try_borrow_mut()
        .map_err(|_| tr!("Hayatty は処理中です。", "Hayatty is busy."))?;
    let result = automation::execute(&mut app, &code, args)?;
    // Making the window key can synchronously call the focus delegate.
    drop(app);
    if matches!(result, Reply::Selected(_)) {
        view.show_window(&NSApplication::sharedApplication(view.mtm()));
    }
    view.setNeedsDisplay(true);
    Ok(match result {
        Reply::Id(id) | Reply::Selected(id) => NSNumber::new_usize(id).into_super().into_super(),
        Reply::Ids(ids) => {
            let ids: Vec<_> = ids.into_iter().map(NSNumber::new_usize).collect();
            NSArray::from_retained_slice(&ids).into_super()
        }
        Reply::Text(s) => NSString::from_str(&s).into_super(),
    })
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> NSRect {
    NSRect::new(
        NSPoint::new(x as f64, y as f64),
        NSSize::new(w as f64, h as f64),
    )
}
fn rgb(col: u32) -> Retained<NSColor> {
    rgba(col, 255)
}
fn rgba(col: u32, alpha: u8) -> Retained<NSColor> {
    let ch = |shift: u32| ((col >> shift) & 255) as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(ch(16), ch(8), ch(0), f64::from(alpha) / 255.)
}

#[path = "macos/bundled_fonts.rs"]
pub(crate) mod bundled_fonts;
#[path = "macos/cursor.rs"]
mod cursor;
#[path = "macos/font_warmup.rs"]
mod font_warmup;
#[path = "macos/session_end.rs"]
mod session_end;
#[path = "macos/window_color.rs"]
mod window_color;

fn face(name: &str, size: f64) -> Retained<NSFont> {
    if name == crate::preferences::DEFAULT_FONT {
        return NSFont::systemFontOfSize(size);
    }
    NSFont::fontWithName_size(&NSString::from_str(name), size)
        .unwrap_or_else(|| NSFont::systemFontOfSize(size))
}

pub fn installed(name: &str) -> bool {
    NSFont::fontWithName_size(&NSString::from_str(name), 13.0).is_some()
}
pub fn terminal_cell_width(name: &str, size: i32) -> Option<i32> {
    let size = f64::from(size);
    let face = bundled_fonts::latin(name, size)
        .map(|[regular, _]| regular)
        .or_else(|| NSFont::fontWithName_size(&NSString::from_str(name), size))?;
    // SAFETY: the font attribute holds an NSFont.
    let width = unsafe {
        let attrs =
            NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[&face]);
        ns_string!("0").sizeWithAttributes(Some(&attrs)).width
    };
    Some((width.round() as i32).max(1))
}
pub fn fonts(target: FontTarget) -> Vec<String> {
    if target == FontTarget::Japanese {
        // SAFETY: NSFontCharacterSetAttribute の値は NSCharacterSet。
        // フォント本体をすべて開かず、かなと漢字を持つ書体の記述子だけを求める。
        return unsafe {
            let chars = NSCharacterSet::characterSetWithCharactersInString(ns_string!("あア水"));
            let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
                &[NSFontCharacterSetAttribute],
                &[&chars],
            );
            let descriptor = NSFontDescriptor::fontDescriptorWithFontAttributes(Some(&attrs));
            let keys = NSSet::setWithObject(NSFontCharacterSetAttribute);
            let matches = descriptor.matchingFontDescriptorsWithMandatoryKeys(Some(&keys));
            (0..matches.count())
                .filter_map(|i| {
                    matches
                        .objectAtIndex(i)
                        .postscriptName()
                        .map(|s| s.to_string())
                })
                .collect()
        };
    }
    let manager = NSFontManager::sharedFontManager(MainThreadMarker::new().unwrap());
    let fonts = if target == FontTarget::Latin {
        let Some(list) = manager.availableFontNamesWithTraits(NSFontTraitMask::FixedPitchFontMask)
        else {
            return vec![];
        };
        list
    } else {
        manager.availableFonts()
    };
    (0..fonts.count())
        .map(|i| fonts.objectAtIndex(i).to_string())
        .collect()
}
type Attributes = Retained<NSDictionary<NSString, AnyObject>>;

struct AsciiGlyphs {
    ids: [u16; 95],
    // Minimum cell width for a glyph to stay inside its own column.
    min_width: [i32; 95],
    columns: [[i8; 2]; 95],
    // 行の外へはみ出す量。ほとんどの字形は 0 なので、横にも収まるものは inside で見分ける。
    reach: [Reach; 95],
    inside: [bool; 95],
}

impl AsciiGlyphs {
    fn for_font(font: &CTFont, baseline: f64, height: i32) -> Self {
        let mut chars: [u16; 95] = std::array::from_fn(|i| b' ' as u16 + i as u16);
        let mut glyphs = [0; 95];
        map_glyphs(font, &mut chars, &mut glyphs);
        let mut bounds = [NSRect::default(); 95];
        // SAFETY: both buffers contain 95 entries for this exact font and size.
        unsafe {
            font.bounding_rects_for_glyphs(
                objc2_core_text::CTFontOrientation::Horizontal,
                NonNull::from(&mut glyphs).cast(),
                bounds.as_mut_ptr(),
                bounds.len() as _,
            );
        }
        let min_width: [i32; 95] = std::array::from_fn(|i| {
            let b = bounds[i];
            if glyphs[i] == 0 || b.origin.x < 0.0 {
                i32::MAX
            } else {
                (b.origin.x + b.size.width).ceil() as i32
            }
        });
        // 書体にない文字はここでは描かれず、1 文字ずつの経路で測る。
        let reach = std::array::from_fn(|i| match glyphs[i] {
            0 => Reach::default(),
            _ => Reach::new(bounds[i], baseline, height),
        });
        Self {
            ids: glyphs,
            min_width,
            columns: bounds.map(ink_columns),
            // 行の高さはセルの幅の 2 倍。
            inside: std::array::from_fn(|i| {
                min_width[i] <= height / 2 && reach[i] == Reach::default()
            }),
            reach,
        }
    }

    fn reach(&self, bytes: &[u8]) -> Reach {
        bytes.iter().fold(Reach::default(), |reach, b| {
            reach.join(self.reach[usize::from(b - b' ')])
        })
    }

    fn draw(
        &self,
        font: &CTFont,
        pass: &mut GlyphPass,
        origin: NSPoint,
        cw: i32,
        color: &CGColor,
        bytes: &[u8],
    ) -> bool {
        let mut glyphs = [0; paint::MAX_RUN];
        for (i, &byte) in bytes.iter().enumerate() {
            let glyph = self.ids[usize::from(byte - b' ')];
            if glyph == 0 {
                return false;
            }
            glyphs[i] = glyph;
        }
        draw_glyphs(font, pass, origin, cw, color, &mut glyphs[..bytes.len()]);
        true
    }
}

// 文字のにじみは、輪郭から 0.3 画素ほど外まで届く。セルに収まる字形でも、隣のセルの端の
// 画素に触れることがある。1 倍の画素で数えるので、2 倍では実際より広く見積もる。
const BLEED: f64 = 1. / 3.;

/// にじみを含めて字形が触れ得る、原点からの列の範囲。
fn ink_columns(bounds: NSRect) -> [i8; 2] {
    if bounds.size.width == 0. {
        return [0; 2];
    }
    let (left, right) = (bounds.origin.x, bounds.origin.x + bounds.size.width);
    [(left - BLEED).floor() as i8, (right + BLEED).ceil() as i8]
}

fn map_glyphs(font: &CTFont, chars: &mut [u16], glyphs: &mut [u16]) -> bool {
    assert_eq!(chars.len(), glyphs.len());
    // SAFETY: the buffers are disjoint and equally long. Missing glyphs map to zero.
    unsafe {
        font.glyphs_for_characters(
            NonNull::from(&mut *chars).cast(),
            NonNull::from(glyphs).cast(),
            chars.len() as _,
        )
    }
}

// The run contains only single BMP characters, one glyph each.
// Resolve the entire run before drawing so a failed lookup can fall back to AppKit.
fn with_glyphs(
    face: &NSFont,
    symbols: &crate::symbol_fonts::SymbolFonts,
    text: &str,
    draw: impl FnOnce(&CTFont, &mut [u16]),
) -> bool {
    let mut chars = [0u16; paint::MAX_RUN];
    let mut len = 0;
    for ch in text.chars() {
        if len == chars.len() || ch.len_utf16() != 1 || symbols.for_char(ch, face, false).is_some()
        {
            return false;
        }
        chars[len] = ch as u16;
        len += 1;
    }
    if len == 0 {
        return false;
    }
    let mut glyphs = [0u16; paint::MAX_RUN];
    let glyphs = &mut glyphs[..len];
    let chars = &mut chars[..len];
    let mut font: &CTFont = face.as_ref();
    let fallback;
    if !map_glyphs(font, chars, glyphs) {
        // Never replace glyphs present in a user-selected font with another face.
        if glyphs.iter().any(|&g| g != 0) {
            return false;
        }
        let string = CFString::from_str(text);
        // SAFETY: the run contains exactly len UTF-16 code units.
        fallback = unsafe { font.for_string(&string, CFRange::new(0, len as _)) };
        if !map_glyphs(&fallback, chars, glyphs) {
            return false;
        }
        font = &fallback;
    }
    draw(font, glyphs);
    true
}

fn glyph_bounds(font: &CTFont, glyphs: &mut [u16]) -> NSRect {
    // SAFETY: these glyphs belong to this face. A null output array requests
    // only the union of their bounds, all measured at the same origin.
    unsafe {
        font.bounding_rects_for_glyphs(
            objc2_core_text::CTFontOrientation::Horizontal,
            NonNull::from(&mut *glyphs).cast(),
            std::ptr::null_mut(),
            glyphs.len() as _,
        )
    }
}

fn draw_glyphs(
    font: &CTFont,
    pass: &mut GlyphPass,
    origin: NSPoint,
    step: i32,
    color: &CGColor,
    glyphs: &mut [u16],
) {
    let mut positions = [NSPoint::default(); paint::MAX_RUN];
    for (i, position) in positions[..glyphs.len()].iter_mut().enumerate() {
        *position = NSPoint::new(origin.x + f64::from(i as i32 * step), -origin.y);
    }
    draw_positioned(font, pass, color, glyphs, &mut positions[..glyphs.len()]);
}

fn draw_positioned(
    font: &CTFont,
    pass: &mut GlyphPass,
    color: &CGColor,
    glyphs: &mut [u16],
    positions: &mut [NSPoint],
) {
    assert_eq!(glyphs.len(), positions.len());
    pass.begin();
    let context = pass.fill_with(color);
    // SAFETY: the position array has an entry for every glyph in this font.
    // The context is current for the duration of this drawing pass.
    unsafe {
        font.draw_glyphs(
            NonNull::from(&mut *glyphs).cast(),
            NonNull::from(positions).cast(),
            glyphs.len(),
            context,
        );
    }
}

// Adjacent Core Text runs share one flipped transform. AppKit drawing and
// the end of a frame must see the original CTM and the separate text matrix.
struct GlyphPass {
    context: Retained<CGContext>,
    matrix: Option<objc2_core_foundation::CGAffineTransform>,
}

impl GlyphPass {
    fn current() -> Option<Self> {
        Some(Self {
            context: NSGraphicsContext::currentContext()?.CGContext(),
            matrix: None,
        })
    }

    fn begin(&mut self) -> &CGContext {
        if self.matrix.is_none() {
            let cg = Some(&*self.context);
            self.matrix = Some(CGContext::text_matrix(cg));
            CGContext::save_g_state(cg);
            // SAFETY: immutable identity transform exported by Core Graphics.
            CGContext::set_text_matrix(cg, unsafe {
                objc2_core_graphics::CGAffineTransformIdentity
            });
            CGContext::scale_ctm(cg, 1., -1.);
        }
        &self.context
    }

    // finish は塗りの色も元に戻すので、塗るたびに設定する。
    fn fill_with(&self, color: &CGColor) -> &CGContext {
        CGContext::set_fill_color_with_color(Some(&self.context), Some(color));
        &self.context
    }

    fn fill_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        let top = if self.matrix.is_some() { -y - h } else { y };
        CGContext::fill_rect(Some(&self.context), rect(x, top, w, h));
    }

    // 画素を補間せず、area の大きさに合わせて描く。cells の外には描かない。
    fn draw_image(
        &mut self,
        image: &objc2_core_graphics::CGImage,
        area: NSRect,
        [x, y, w, h]: [i32; 4],
    ) {
        // 上下を反転しているので、画像は正しい向きになる。
        let cg = Some(self.begin());
        let origin = NSPoint::new(area.origin.x, -area.origin.y - area.size.height);
        CGContext::save_g_state(cg);
        CGContext::clip_to_rect(cg, rect(x, -y - h, w, h));
        CGContext::set_interpolation_quality(cg, objc2_core_graphics::CGInterpolationQuality::None);
        CGContext::draw_image(cg, NSRect::new(origin, area.size), Some(image));
        CGContext::restore_g_state(cg);
    }

    fn finish(&mut self) {
        if let Some(matrix) = self.matrix.take() {
            let cg = Some(&*self.context);
            CGContext::restore_g_state(cg);
            CGContext::set_text_matrix(cg, matrix);
        }
    }
}

impl Drop for GlyphPass {
    fn drop(&mut self) {
        self.finish();
    }
}

// NSColor の setFill は、呼ぶたびに CGColor を作る。変換した色を描画中だけ使い回す。
struct FrameColor {
    // AppKit の文字の属性に渡す。
    ns: Retained<NSColor>,
    cg: Retained<CGColor>,
}

#[derive(Default)]
struct FrameColors([Option<(u32, FrameColor)>; 32]);

impl FrameColors {
    fn entry(&mut self, color: u32) -> &FrameColor {
        let index = color.wrapping_mul(0x9e3779b9) >> 27;
        let slot = &mut self.0[index as usize];
        if slot.as_ref().is_none_or(|(key, _)| *key != color) {
            let ns = rgb(color);
            let cg = ns.CGColor();
            *slot = Some((color, FrameColor { ns, cg }));
        }
        &slot.as_ref().unwrap().1
    }

    fn get(&mut self, color: u32) -> &CGColor {
        &self.entry(color).cg
    }

    fn appkit(&mut self, color: u32) -> &NSColor {
        &self.entry(color).ns
    }
}

// Core Text keeps the family, size and bold trait. If no italic face exists,
// shear the original outline about its baseline without changing the grid.
fn slanted(base: &CTFont) -> CFRetained<CTFont> {
    let italic = CTFontSymbolicTraits::TraitItalic;
    // SAFETY: a null matrix preserves the source transform.
    unsafe { base.copy_with_symbolic_traits(0., std::ptr::null(), italic, italic) }
        .unwrap_or_else(|| sheared(base))
}

fn sheared(base: &CTFont) -> CFRetained<CTFont> {
    // SAFETY: Core Text copies this matrix synchronously.
    unsafe {
        let mut transform = objc2_core_graphics::CGAffineTransformIdentity;
        transform.c = 0.2;
        base.copy_with_attributes(0., &transform, None)
    }
}

#[path = "macos/clusters.rs"]
mod clusters;
#[path = "macos/wide_ink.rs"]
mod wide_ink;

struct ItalicFace {
    font: CFRetained<CTFont>,
    ascii: OnceCell<AsciiGlyphs>,
}

struct FontSet {
    names: [String; 3],
    sizes: [i32; 2],
    bundled: bool,
    fonts: [Retained<NSFont>; 8],
    japanese: Option<[Retained<NSFont>; 2]>,
    terminal_offsets: [f64; 4],
    baseline: f64,
    ascii: [OnceCell<AsciiGlyphs>; 2],
    wide_ink: RefCell<wide_ink::WideInkCache>,
    clusters: RefCell<clusters::ClusterCache>,
    italics: [OnceCell<Box<ItalicFace>>; 4],
    measures: [OnceCell<Attributes>; 8],
    mark: OnceCell<mark::MarkFace>,
}

impl FontSet {
    fn with_narrow_glyphs(
        &self,
        font: Font,
        symbols: &crate::symbol_fonts::SymbolFonts,
        text: &str,
        draw: impl FnOnce(&CTFont, &mut [u16]),
    ) -> bool {
        let base = font.upright() as usize;
        let face: &CTFont = if font.italic() {
            &self.italic(base - Font::Mono as usize).font
        } else {
            (*self.fonts[base]).as_ref()
        };
        // Use the chosen face only. Missing glyphs, explicit mappings and
        // clusters must still go through individual AppKit fallback.
        let mut units = [0; paint::MAX_RUN];
        let mut len = 0;
        for ch in text.chars() {
            if len == units.len()
                || ch.len_utf16() != 1
                || symbols.for_char(ch, face.as_ref(), false).is_some()
            {
                return false;
            }
            units[len] = ch as u16;
            len += 1;
        }
        let mut glyphs = [0; paint::MAX_RUN];
        if len == 0 || !map_glyphs(face, &mut units[..len], &mut glyphs[..len]) {
            return false;
        }
        draw(face, &mut glyphs[..len]);
        true
    }

    // Use the same resolved face and shear for the damage check and the draw.
    fn with_wide_glyphs(
        &self,
        font: Font,
        settings: &crate::preferences::Fonts,
        text: &str,
        draw: impl FnOnce(&CTFont, &mut [u16], wide_ink::Ink),
    ) -> bool {
        let base = font.upright() as usize;
        let slot = base - Font::Mono as usize;
        let face: &NSFont = if font.italic() {
            let slot = slot + if self.japanese.is_some() { 2 } else { 0 };
            (*self.italic(slot).font).as_ref()
        } else {
            self.japanese
                .as_ref()
                .map_or(&self.fonts[base], |jp| &jp[slot])
        };
        with_glyphs(face, &settings.symbols, text, |resolved, glyphs| {
            // Preserve the glyph IDs of a fallback which lost the italic trait.
            let tilted;
            let resolved = if font.italic() && !std::ptr::eq(resolved, face.as_ref()) {
                tilted = sheared(resolved);
                &*tilted
            } else {
                resolved
            };
            let ink = self.wide_ink.borrow_mut().measure(
                resolved,
                glyphs,
                self.baseline,
                settings.line_height(),
            );
            draw(resolved, glyphs, ink);
        })
    }

    // 端末の 1 文字を描く書体と、その番号、行の上端から AppKit に渡す位置までの差。
    fn terminal_face(&self, font: Font, ch: char) -> (usize, &NSFont, f64) {
        let mut index = font.upright() as usize;
        let mut face: &NSFont = &self.fonts[index];
        let mut slot = index - Font::Mono as usize;
        if let Some(japanese) = &self.japanese
            && (0x2e80..0x1f000).contains(&(ch as u32))
            && !crate::symbol_fonts::private_use(ch)
        {
            face = &japanese[slot];
            index = self.fonts.len() + slot;
            slot += 2;
        }
        if font.italic() {
            let italic = &self.italic(slot).font;
            // A family can cover more characters in its upright face.
            // Keep that face available before asking AppKit for fallback.
            let mut units = [0; 2];
            let chars = ch.encode_utf16(&mut units);
            let mut ids = [0; 2];
            let glyphs = &mut ids[..chars.len()];
            if map_glyphs(italic, chars, glyphs) || !map_glyphs(face.as_ref(), chars, glyphs) {
                face = (**italic).as_ref();
                index += 4;
            }
        }
        (index, face, self.terminal_offsets[slot])
    }

    // 最初の引数は terminal_face が返したもの。
    fn cluster(
        &self,
        (index, face, offset): (usize, &NSFont, f64),
        settings: &crate::preferences::Fonts,
        scale: f32,
        text: &str,
    ) -> clusters::Cluster {
        self.clusters
            .borrow_mut()
            .get(scale, index - Font::Mono as usize, text, || {
                clusters::Cluster::resolve(
                    face,
                    &settings.symbols,
                    text,
                    offset,
                    self.baseline,
                    settings.line_height(),
                    scale,
                )
            })
    }

    fn ascii_glyphs(&self, font: Font, height: i32) -> (&CTFont, &AsciiGlyphs) {
        let slot = font.upright() as usize - Font::Mono as usize;
        let (face, table): (&CTFont, _) = if font.italic() {
            let italic = self.italic(slot);
            (&italic.font, &italic.ascii)
        } else {
            ((*self.fonts[font as usize]).as_ref(), &self.ascii[slot])
        };
        let glyphs = table.get_or_init(|| AsciiGlyphs::for_font(face, self.baseline, height));
        (face, glyphs)
    }

    fn italic(&self, slot: usize) -> &ItalicFace {
        self.italics[slot].get_or_init(|| {
            let base = if slot < 2 {
                &self.fonts[Font::Mono as usize + slot]
            } else {
                &self.japanese.as_ref().unwrap()[slot - 2]
            };
            Box::new(ItalicFace {
                font: slanted((**base).as_ref()),
                ascii: OnceCell::new(),
            })
        })
    }

    // 画面ごとに書体やベースラインを求め直さず、設定が変わったら一式を置き換える。
    fn current(ui: &crate::preferences::Fonts) -> Rc<Self> {
        thread_local! {
            static CURRENT: RefCell<Option<Rc<FontSet>>> = const { RefCell::new(None) };
        }
        let names = [
            ui.family.as_str(),
            ui.name(FontTarget::Latin),
            ui.name(FontTarget::Japanese),
        ];
        let sizes = [ui.size, ui.terminal_size];
        // 同梱版と OS の版は同じ名前なので、どちらを使うかも比べる。
        let bundled = bundled_fonts::in_use(names[1]);
        CURRENT.with(|slot| {
            if let Some(set) = slot.borrow().as_ref()
                && set.sizes == sizes
                && set.names == names
                && set.bundled == bundled
            {
                return set.clone();
            }
            let next = Rc::new(Self::new(ui, names.map(str::to_owned), sizes, bundled));
            slot.replace(Some(next.clone()));
            next
        })
    }
    fn new(
        ui: &crate::preferences::Fonts,
        names: [String; 3],
        sizes: [i32; 2],
        bundled: bool,
    ) -> Self {
        let name = &ui.family;
        let size = ui.size as f64;
        let terminal = |name: &str| {
            let normal = face(name, f64::from(ui.terminal_size));
            let manager = NSFontManager::sharedFontManager(MainThreadMarker::new().unwrap());
            let bold = manager.convertFont_toHaveTrait(&normal, NSFontTraitMask::BoldFontMask);
            [normal, bold]
        };
        let latin = ui.name(FontTarget::Latin);
        let latin = bundled_fonts::latin(latin, f64::from(ui.terminal_size))
            .unwrap_or_else(|| terminal(latin));
        let japanese = ui.name(FontTarget::Japanese);
        let japanese = (japanese != crate::preferences::DEFAULT_FONT).then(|| terminal(japanese));
        let jp = japanese.as_ref().unwrap_or(&latin);
        // NSString draws from the top of its own line box. Align its baseline to the grid.
        thread_local! { static LAYOUT: Retained<NSLayoutManager> = NSLayoutManager::new(); }
        let baseline =
            (f64::from(ui.line_height()) + latin[0].ascender() + latin[0].descender()) / 2.0;
        let terminal_offsets = LAYOUT.with(|layout| {
            [&latin[0], &latin[1], &jp[0], &jp[1]]
                .map(|font| baseline - layout.defaultBaselineOffsetForFont(font))
        });
        let [normal, bold] = latin;
        Self {
            names,
            sizes,
            bundled,
            measures: Default::default(),
            mark: OnceCell::new(),
            japanese,
            terminal_offsets,
            baseline,
            ascii: Default::default(),
            wide_ink: Default::default(),
            clusters: Default::default(),
            italics: Default::default(),
            fonts: [
                face(name, size),
                face(name, size + 2.0),
                face(name, (size - 2.0).max(11.0)),
                face(name, size),
                face("Apple Color Emoji", 19.0),
                face("Menlo", 16.0),
                normal,
                bold,
            ],
        }
    }
}
/// The width of a label in the system UI font. FontSet needs the main thread.
#[cfg(test)]
pub(crate) fn test_text_width(size: i32, font: Font, text: &str) -> i32 {
    let size = f64::from(size);
    let font = NSFont::systemFontOfSize(match font {
        Font::Small => (size - 2.0).max(11.0),
        Font::Strong => size + 2.0,
        _ => size,
    });
    // SAFETY: NSFontAttributeName is paired with an NSFont.
    unsafe {
        let attrs =
            NSDictionary::<NSString, AnyObject>::from_slices(&[NSFontAttributeName], &[&font]);
        NSString::from_str(text).sizeWithAttributes(Some(&attrs))
    }
    .width
    .ceil() as i32
}
// One row and face share a baseline. Store only x and materialize the
// Core Text points for one ink at a time, within the old two-ink budget.
const INK_CAPACITY: usize = 96;
const INKS: usize = 5;

struct InkGlyphs {
    ink: u32,
    len: usize,
    glyphs: [u16; INK_CAPACITY],
    x: [i32; INK_CAPACITY],
}

impl Default for InkGlyphs {
    fn default() -> Self {
        Self {
            ink: 0,
            len: 0,
            glyphs: [0; INK_CAPACITY],
            x: [0; INK_CAPACITY],
        }
    }
}

const _: () = assert!(INK_CAPACITY >= paint::MAX_RUN / 2);
const _: () =
    assert!(size_of::<[InkGlyphs; INKS]>() + size_of::<[NSPoint; INK_CAPACITY]>() <= 4640);

// CellRun passes three UTF-8 bytes per wide cell pair. Match the entire run:
// even a font covering every character can be the wrong fallback for another run.
const SHORT_WIDE: usize = 32;
struct WideEntry {
    index: usize,
    text: [u8; SHORT_WIDE * 3],
    len: usize,
    font: CFRetained<CTFont>,
    glyphs: [u16; SHORT_WIDE],
    reach: Reach,
    extends_left: bool,
}

impl WideEntry {
    fn matches(&self, index: usize, text: &str) -> bool {
        self.index == index && &self.text[..3 * self.len] == text.as_bytes()
    }

    fn new(index: usize, text: &str, font: &CTFont, glyphs: &[u16], ink: &wide_ink::Ink) -> Self {
        let mut entry = Self {
            index,
            text: [0; 3 * SHORT_WIDE],
            len: glyphs.len(),
            font: font.retain(),
            glyphs: [0; SHORT_WIDE],
            reach: ink.reach,
            extends_left: ink.extends_left,
        };
        entry.text[..text.len()].copy_from_slice(text.as_bytes());
        entry.glyphs[..glyphs.len()].copy_from_slice(glyphs);
        entry
    }
}

/// 画素を写さずに Core Graphics の画像にする。画像が残っている間は、画素も残す。
fn image_of(bitmap: &Arc<Bitmap>) -> Option<CFRetained<objc2_core_graphics::CGImage>> {
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
        CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
    };
    use std::ffi::c_void;
    // SAFETY: Core Graphics は、下で渡した参照を 1 回だけ返す。
    unsafe extern "C-unwind" fn release(info: *mut c_void, _: NonNull<c_void>, _: usize) {
        drop(unsafe { Arc::from_raw(info.cast::<Bitmap>()) });
    }
    let (width, height) = (bitmap.width as usize, bitmap.height as usize);
    let alpha = if bitmap.opaque {
        CGImageAlphaInfo::NoneSkipFirst
    } else {
        CGImageAlphaInfo::PremultipliedFirst
    };
    let owner = Arc::into_raw(bitmap.clone());
    // SAFETY: provider は owner の参照を持つので、画素は provider より先に消えない。
    // 画素は 1 行 width * 4 バイトで height 行ある。
    unsafe {
        let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB));
        let pixels = &bitmap.pixels;
        let Some(provider) = CGDataProvider::with_data(
            owner.cast_mut().cast(),
            pixels.as_ptr().cast(),
            pixels.len(),
            Some(release),
        ) else {
            drop(Arc::from_raw(owner));
            return None;
        };
        CGImage::new(
            width,
            height,
            8,
            32,
            width * 4,
            space.as_deref(),
            CGBitmapInfo(alpha.0 | CGImageByteOrderInfo::Order32Little.0),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

// 0 の画素を現在の塗り色で描き、255 の画素は下の絵を残す。
fn image_mask(width: usize, pixels: &[u8]) -> Option<CFRetained<objc2_core_graphics::CGImage>> {
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{CGDataProvider, CGImage};

    let height = pixels.len().checked_div(width)?;
    let data = CFData::from_bytes(pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    // SAFETY: provider は 1 行 width バイトを height 行分持つ。decode は既定の対応を使う。
    unsafe {
        CGImage::mask_create(
            width,
            height,
            8,
            8,
            width,
            Some(&provider),
            std::ptr::null(),
            false,
        )
    }
}

// 点の多い区間を 1 枚のマスクで塗る。
fn braille_mask(
    pass: &GlyphPass,
    [left, top, w, h]: [i32; 4],
    cells: usize,
    dots: &[NSRect],
) -> Option<CFRetained<objc2_core_graphics::CGImage>> {
    // 短い区間や点の少ない区間では、文字列を数え直さず、そのまま矩形を塗る。
    if cells < 16 || dots.len() < cells * 2 {
        return None;
    }
    let dot = dots[0].size.width as i32;
    if w < 2 * dot || h < 4 * dot {
        return None;
    }
    // 拡大時のぼけを避けるため、論理座標で丸めた点を描画先の倍率で塗る。
    let t = CGContext::user_space_to_device_space_transform(Some(&pass.context));
    let scale = match (t.a.abs(), t.b, t.c, t.d.abs()) {
        (1., 0., 0., 1.) => 1,
        (2., 0., 0., 2.) => 2,
        _ => return None,
    };
    let width = cells.checked_mul(w as usize * scale)?;
    let size = width.checked_mul(h as usize * scale)?;
    if size > 1024 * 1024 {
        return None;
    }
    let mut pixels = vec![255; size];
    let d = dot as usize * scale;
    for point in dots {
        // 矩形は現在の描画座標、マスクの画素は常に区間の左上が原点。
        let x = (point.origin.x as i32 - left) as usize * scale;
        let y = point.origin.y as i32;
        let y = if pass.matrix.is_some() { -y - dot } else { y };
        let y = (y - top) as usize * scale;
        for row in y..y + d {
            let start = row * width + x;
            pixels[start..start + d].fill(0);
        }
    }
    image_mask(width, &pixels)
}

// 長い波線を繰り返し描くとき、細かな矩形の塗りをフレーム内で共有する。
// 色は塗るときに決める。画像は 1 種類だけ保持し、描画完了時に解放する。
struct UnderlineMask {
    kind: hayatty_vt::style::Underline,
    unit: i32,
    image: CFRetained<objc2_core_graphics::CGImage>,
}

impl UnderlineMask {
    // 波線・点線・破線の周期 6、3、7 の公倍数。
    const PERIOD: i32 = 42;
    const WIDTH: i32 = Self::PERIOD * 24;

    fn new(context: &CGContext, kind: hayatty_vt::style::Underline, unit: i32) -> Option<Self> {
        use objc2_core_graphics::{
            CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace,
        };
        // AppKit のウィンドウでは補間なしを指定しても、マスクを拡大すると輪郭がぼやける。
        // 描画先の画素数で画像を作る。等倍・2 倍以外の変換では直接矩形を塗る。
        let t = CGContext::user_space_to_device_space_transform(Some(context));
        let pixel_unit = match (t.a.abs(), t.b, t.c, t.d.abs()) {
            (1., 0., 0., 1.) => unit,
            (2., 0., 0., 2.) => unit * 2,
            _ => return None,
        };
        let width = Self::WIDTH * pixel_unit;
        let height = 3 * pixel_unit;
        let space = CGColorSpace::new_device_gray()?;
        // SAFETY: 1 ピクセル 1 バイトのグレー画像。記憶領域は Core Graphics が確保する。
        let bitmap = unsafe {
            CGBitmapContextCreate(
                std::ptr::null_mut(),
                width as usize,
                height as usize,
                8,
                width as usize,
                Some(&space),
                0,
            )
        }?;
        let cg = Some(&*bitmap);
        CGContext::set_gray_fill_color(cg, 0., 1.);
        CGContext::fill_rect(cg, rect(0, 0, width, height));
        CGContext::set_gray_fill_color(cg, 1., 1.);
        paint::underline_batches(
            kind,
            0,
            [0, 0, width, 16 * pixel_unit],
            |x, y, w, h| rect(x, 15 * pixel_unit - y - h, w, h),
            |rects| {
                // SAFETY: スライスの長さと矩形の個数が一致する。
                unsafe { CGContext::fill_rects(cg, rects.as_ptr(), rects.len()) };
            },
        );
        Some(Self {
            kind,
            unit,
            image: CGBitmapContextCreateImage(cg)?,
        })
    }

    fn draw(&self, pass: &mut GlyphPass, origin: i32, [left, top, width, height]: [i32; 4]) {
        use objc2_core_graphics::CGInterpolationQuality;
        let cg = Some(pass.begin());
        let y = -top - height + self.unit;
        let h = 3 * self.unit;
        let mut x = left - (left - origin).rem_euclid(Self::PERIOD * self.unit);
        let tile = Self::WIDTH * self.unit;
        while x < left + width {
            CGContext::save_g_state(cg);
            CGContext::set_interpolation_quality(cg, CGInterpolationQuality::None);
            CGContext::clip_to_mask(cg, rect(x, y, tile, h), Some(&self.image));
            CGContext::fill_rect(cg, rect(left, y, width, h));
            CGContext::restore_g_state(cg);
            x += tile;
        }
    }
}

#[path = "macos/corners.rs"]
mod corners;
#[path = "macos/half_blocks.rs"]
mod half_blocks;
#[path = "macos/mark.rs"]
mod mark;

struct AppKitSurface<'a> {
    corners: corners::Masks,
    settings: &'a crate::preferences::Fonts,
    set: Rc<FontSet>,
    // 描く先の倍率。ビューの描画では、変換行列に倍率が入らない。
    scale: f32,
    pass: Option<GlyphPass>,
    underline: Option<UnderlineMask>,
    colors: FrameColors,
    inks: [InkGlyphs; INKS],
    #[cfg(test)]
    immediate: bool,
    // 矩形を塗る前に、控えを必ず描き切る。
    #[cfg(test)]
    split_at_rects: bool,
    #[cfg(test)]
    ink_draws: usize,
    row: Option<(usize, i32)>,
    next_x: i32,
    // 控えた文字のインクが、にじみを含めて届く右端。
    ink_right: i32,
    // 控えた文字より先に矩形を塗った。old は、その時点で各色に控えてあった字数。
    overtaken: bool,
    old: [usize; INKS],
    // 矩形をはさまずに、色の違う文字が触れたまま控えてある。
    tangled: bool,
    last_ink: u32,
    // 描画中にだけ保持し、出力の色数に比例して増やさない。
    last_attributes: Option<(usize, u32, Attributes)>,
    ascii: [OnceCell<Retained<NSString>>; 95],
    wide: [Option<WideEntry>; 4],
    next_wide: usize,
    // 描いた行ごとの、字形のはみ出し。末尾の、はみ出さない行は省く。
    reach: Vec<Reach>,
}
impl<'a> AppKitSurface<'a> {
    fn new(settings: &'a crate::preferences::Fonts, scale: f32) -> Self {
        Self::with_fonts(settings, FontSet::current(settings), scale)
    }

    fn with_fonts(settings: &'a crate::preferences::Fonts, set: Rc<FontSet>, scale: f32) -> Self {
        Self {
            settings,
            set,
            scale,
            pass: GlyphPass::current(),
            corners: corners::Masks::default(),
            underline: None,
            colors: FrameColors::default(),
            inks: Default::default(),
            #[cfg(test)]
            immediate: false,
            #[cfg(test)]
            split_at_rects: false,
            #[cfg(test)]
            ink_draws: 0,
            row: None,
            next_x: 0,
            ink_right: 0,
            overtaken: false,
            old: [0; INKS],
            tangled: false,
            last_ink: 0,
            last_attributes: None,
            ascii: std::array::from_fn(|_| OnceCell::new()),
            wide: Default::default(),
            next_wide: 0,
            reach: Vec::new(),
        }
    }
    // 行の上端が y の文字を描いたら、そのはみ出しを行の記録に足す。
    fn note(&mut self, y: i32, reach: Reach) {
        if reach == Reach::default() {
            return;
        }
        let row = (y - TOP).div_euclid(self.settings.line_height());
        if let Ok(row) = usize::try_from(row) {
            if self.reach.len() <= row {
                self.reach.resize(row + 1, Reach::default());
            }
            self.reach[row] = self.reach[row].join(reach);
        }
    }
    // 描く順序は、ここで決める。
    //
    // ascii_run は、1 行ぶんの文字を色ごとに控える。控えた文字は、その後に描くものより
    // 遅れて画面に載るが、インクが触れなければ画素は変わらない。矩形のたびに控えを
    // 描き切る順序と、いつも同じ画素にする。
    //
    // - 矩形と、半分のブロック文字をまとめた画像は、塗る前にこの関数を呼ぶ。同じ行で、
    //   控えた文字のインクより右にあれば、文字を控えたまま先に塗る。色の違う文字が
    //   触れたまま控えてあれば、先に描き切る。
    // - 右に続く文字は、セルが重ならなければ控え続ける。先に塗った矩形があるときは、
    //   インクが触れる場合と、色の領域が足りない場合に、矩形より前の控えを描き切る。
    // - ほかのものは、flush_ascii で控えをすべて描き切ってから描く。
    fn make_way(&mut self, [x, y, _, h]: [i32; 4]) {
        #[cfg(test)]
        if self.split_at_rects {
            return self.flush_ascii();
        }
        let line = self.settings.line_height();
        match self.row {
            Some((_, top))
                if !self.tangled && x >= self.ink_right && y >= top && y + h <= top + line =>
            {
                self.overtaken = true;
                self.old = std::array::from_fn(|i| self.inks[i].len);
            }
            _ => self.flush_ascii(),
        }
    }

    // 控える場所が足りず、どれかを先に描くことになるか。
    fn crowded(&self, color: u32, n: usize) -> bool {
        match self.inks.iter().find(|b| b.len == 0 || b.ink == color) {
            Some(b) => b.len + n > INK_CAPACITY,
            None => true,
        }
    }

    // 矩形の後に、もう文字を控えたか。
    fn stretch(&self) -> bool {
        (0..INKS).any(|i| self.inks[i].len > self.old[i])
    }

    // 最後の矩形より前に控えた分だけを描く。残りは、色が現れた順に並べ直す。
    fn flush_older(&mut self) {
        let Some((index, y)) = self.row else { return };
        for slot in 0..INKS {
            let old = std::mem::take(&mut self.old[slot]);
            if old > 0 {
                let len = self.inks[slot].len;
                self.inks[slot].len = old;
                self.flush_ink(slot, index, y);
                let batch = &mut self.inks[slot];
                batch.glyphs.copy_within(old..len, 0);
                batch.x.copy_within(old..len, 0);
                batch.len = len - old;
            }
        }
        self.inks
            .sort_by_key(|b| if b.len == 0 { i32::MAX } else { b.x[0] });
        self.overtaken = false;
    }

    fn flush_ink(&mut self, slot: usize, index: usize, y: i32) {
        self.old[slot] = 0;
        let batch = &mut self.inks[slot];
        #[cfg(test)]
        {
            self.ink_draws += 1;
        }
        let n = std::mem::take(&mut batch.len);
        let baseline = -(f64::from(y) + self.set.baseline);
        let mut points = [NSPoint::default(); INK_CAPACITY];
        for (point, &x) in points[..n].iter_mut().zip(&batch.x) {
            *point = NSPoint::new(f64::from(x), baseline);
        }
        draw_positioned(
            (*self.set.fonts[index]).as_ref(),
            self.pass
                .as_mut()
                .expect("glyphs queued with a graphics context"),
            self.colors.get(batch.ink),
            &mut batch.glyphs[..n],
            &mut points[..n],
        );
    }

    fn flush_ascii(&mut self) {
        self.overtaken = false;
        self.tangled = false;
        if let Some((index, y)) = self.row.take() {
            for slot in 0..INKS {
                if self.inks[slot].len > 0 {
                    self.flush_ink(slot, index, y);
                }
            }
        }
    }
}
impl Drop for AppKitSurface<'_> {
    fn drop(&mut self) {
        self.flush_ascii();
    }
}
impl Canvas for AppKitSurface<'_> {
    const SINGLE_GLYPH_RUNS: bool = true;
    const IMAGES: bool = true;
    const HALF_BLOCKS: bool = true;

    fn image(&mut self, part: &paint::ImagePart<'_>) {
        self.flush_ascii();
        let (Some(pass), Some(image)) = (&mut self.pass, image_of(part.bitmap)) else {
            return;
        };
        let points = |px: i32| f64::from(px) / f64::from(part.scale);
        let size = NSSize::new(points(part.bitmap.width), points(part.bitmap.height));
        let left = f64::from(part.frame.0) + points(part.offset.0);
        let top = f64::from(part.frame.1) + points(part.offset.1);
        let area = NSRect::new(NSPoint::new(left, top), size);
        pass.draw_image(&image, area, part.cells);
    }

    fn half_blocks(&mut self, cell: [i32; 4], colors: &[paint::HalfColors]) -> bool {
        self.draw_half_blocks(cell, colors)
    }

    fn clipped(&mut self, [x, y, w, h]: [i32; 4], draw: impl FnOnce(&mut Self)) {
        fn settle(surface: &mut AppKitSurface<'_>) {
            surface.flush_ascii();
            if let Some(pass) = &mut surface.pass {
                pass.finish();
            }
        }
        // 切り抜いた字形は行の外へ出ないので、はみ出しの記録に含めない。
        let reach = std::mem::take(&mut self.reach);
        settle(self);
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::clipRect(rect(x, y, w, h));
        draw(self);
        settle(self);
        NSGraphicsContext::restoreGraphicsState_class();
        self.reach = reach;
    }
    #[cfg(test)]
    fn group_narrow(&self) -> bool {
        !self.immediate
    }
    fn rounded_corner(&mut self, corner: paint::rounded::Corner, ink: u32) -> bool {
        self.flush_ascii();
        let Some(pass) = &mut self.pass else {
            return false;
        };
        pass.fill_with(self.colors.get(ink));
        if !self.corners.draw(pass, corner) {
            return false;
        }
        for [x, y, w, h] in corner.arms() {
            pass.fill_rect(x, y, w, h);
        }
        true
    }
    fn narrow_run(&mut self, x: i32, y: i32, font: Font, ink: u32, text: &str) -> bool {
        if self.pass.is_none() {
            return false;
        }
        self.flush_ascii();
        let set = Rc::clone(&self.set);
        let start = NSPoint::new(f64::from(x), f64::from(y) + set.baseline);
        set.with_narrow_glyphs(font, &self.settings.symbols, text, |face, glyphs| {
            let bounds = glyph_bounds(face, glyphs);
            self.note(
                y,
                Reach::new(bounds, set.baseline, self.settings.line_height()),
            );
            draw_glyphs(
                face,
                self.pass.as_mut().unwrap(),
                start,
                self.settings.cell_width(),
                self.colors.get(ink),
                glyphs,
            );
        })
    }

    fn ascii_run(&mut self, x: i32, y: i32, font: Font, color: u32, bytes: &[u8]) -> bool {
        if self.settings.symbols.maps_ascii() {
            return false;
        }
        if self.pass.is_none() {
            return false;
        }
        let index = font.upright() as usize;
        let set = Rc::clone(&self.set);
        let (face, glyphs) = set.ascii_glyphs(font, self.settings.line_height());
        let cw = self.settings.cell_width();
        let baseline = f64::from(y) + set.baseline;
        let inside = bytes.iter().all(|b| glyphs.inside[usize::from(b - b' ')]);
        if !inside {
            self.note(y, glyphs.reach(bytes));
        }
        if font.italic()
            || bytes.len() >= paint::MAX_RUN / 2
            || !inside
                && bytes
                    .iter()
                    .any(|b| glyphs.min_width[usize::from(b - b' ')] > cw)
        {
            self.flush_ascii();
            return glyphs.draw(
                face,
                self.pass.as_mut().unwrap(),
                NSPoint::new(f64::from(x), baseline),
                cw,
                self.colors.get(color),
                bytes,
            );
        }
        let columns = |b: u8| glyphs.columns[usize::from(b - b' ')].map(i32::from);
        let left = x + bytes.first().map_or(0, |&b| columns(b)[0]);
        let touches = left < self.ink_right;
        if self.row != Some((index, y)) || x < self.next_x {
            self.flush_ascii();
        } else if self.overtaken {
            if !self.stretch() {
                if touches {
                    self.flush_ascii();
                }
            } else if touches || self.crowded(color, bytes.len()) {
                self.flush_older();
            }
        }
        // 文字だけが続く間は、触れても描き切らない。色の多い行の区切りが増えて遅くなる。
        if self.row.is_some() && touches && self.last_ink != color {
            self.tangled = true;
        }
        self.last_ink = color;
        // Only non-overlapping glyphs reach this point. Keep the first
        // inks even when more colours cycle through the last slot.
        let slot = self
            .inks
            .iter()
            .position(|b| b.len == 0 || b.ink == color)
            .unwrap_or(INKS - 1);
        let batch = &self.inks[slot];
        if batch.len > 0 && (batch.ink != color || batch.len + bytes.len() > INK_CAPACITY) {
            self.flush_ink(slot, index, y);
        }
        self.row = Some((index, y));
        let batch = &mut self.inks[slot];
        batch.ink = color;
        let mut px = x;
        for &b in bytes {
            batch.glyphs[batch.len] = glyphs.ids[usize::from(b - b' ')];
            batch.x[batch.len] = px;
            batch.len += 1;
            self.ink_right = px + columns(b)[1];
            px += cw;
        }
        self.next_x = px;
        #[cfg(test)]
        if self.immediate {
            self.flush_ascii();
        }
        true
    }
    fn wide_run(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) -> bool {
        if self.pass.is_none() {
            return false;
        }
        let index = font as usize;
        let origin = NSPoint::new(f64::from(x), f64::from(y) + self.set.baseline);
        let step = 2 * self.settings.cell_width();
        // Buffered ASCII fits inside its cells. Keep it only if the resolved
        // glyphs cannot cover those cells, even on a cache hit.
        // 全角の字形は、左の列へにじむものとして扱う。
        if self
            .row
            .is_some_and(|row| row != (index, y) || x < self.next_x)
            || self.overtaken && !self.stretch() && x - 1 < self.ink_right
        {
            self.flush_ascii();
        }
        let cacheable = text.len() <= 3 * SHORT_WIDE;
        if cacheable
            && let Some(slot) = self
                .wide
                .iter()
                .position(|entry| entry.as_ref().is_some_and(|e| e.matches(index, text)))
        {
            let hit = self.wide[slot].as_ref().unwrap();
            let (reach, left) = (hit.reach, hit.extends_left);
            self.note(y, reach);
            if left {
                self.flush_ascii();
            }
            let hit = self.wide[slot].as_mut().unwrap();
            draw_glyphs(
                &hit.font,
                self.pass.as_mut().unwrap(),
                origin,
                step,
                self.colors.get(color),
                &mut hit.glyphs[..hit.len],
            );
            return true;
        }
        let set = Rc::clone(&self.set);
        set.with_wide_glyphs(font, self.settings, text, |font, glyphs, ink| {
            self.note(y, ink.reach);
            if ink.extends_left {
                self.flush_ascii();
            }
            if cacheable && text.len() == 3 * glyphs.len() {
                self.wide[self.next_wide] = Some(WideEntry::new(index, text, font, glyphs, &ink));
                self.next_wide = (self.next_wide + 1) % self.wide.len();
            }
            draw_glyphs(
                font,
                self.pass.as_mut().unwrap(),
                origin,
                step,
                self.colors.get(color),
                glyphs,
            );
        })
    }
    fn ui_icon(&mut self, x: i32, y: i32, kind: UiIcon, light: bool) {
        self.flush_ascii();
        if let Some(pass) = &mut self.pass {
            pass.finish();
        }
        fn load(bytes: &[u8]) -> Option<Retained<NSImage>> {
            use objc2::AnyThread;
            NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))
        }
        thread_local! {
            static APP: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/titlebar.png"));
            static MCP: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/mcp.png"));
            static LIGHT_MCP: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/mcp-light.png"));
            static REPO: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/octicons/repo.png"));
            static BRANCH: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/octicons/git-branch.png"));
            static LIGHT_REPO: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/octicons/repo-light.png"));
            static LIGHT_BRANCH: Option<Retained<NSImage>> = load(include_bytes!("../../../../assets/icons/octicons/git-branch-light.png"));
        }
        let image = match (kind, light) {
            (UiIcon::App, _) => &APP,
            (UiIcon::Mcp, false) => &MCP,
            (UiIcon::Mcp, true) => &LIGHT_MCP,
            (UiIcon::Repo, false) => &REPO,
            (UiIcon::Branch, false) => &BRANCH,
            (UiIcon::Repo, true) => &LIGHT_REPO,
            (UiIcon::Branch, true) => &LIGHT_BRANCH,
        };
        image.with(|image| {
            if let Some(image) = image {
                // The view draws with a flipped coordinate system. Use the full Retina image.
                unsafe {
                    image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        rect(x, y, kind.size(), kind.size()),
                        NSRect::default(),
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    );
                }
            }
        });
    }
    fn text_width(&self, font: Font, text: &str) -> i32 {
        // SAFETY: NSFontAttributeName is paired with an NSFont, as in text().
        let font = font.upright();
        let attrs = self.set.measures[font as usize].get_or_init(|| unsafe {
            NSDictionary::<NSString, AnyObject>::from_slices(
                &[NSFontAttributeName],
                &[&self.set.fonts[font as usize]],
            )
        });
        // SAFETY: measures contains only the NSFont dictionary created above.
        unsafe { NSString::from_str(text).sizeWithAttributes(Some(attrs)) }
            .width
            .ceil() as i32
    }
    fn braille_run(&mut self, cell: [i32; 4], ink: u32, text: &str) -> bool {
        self.flush_ascii();
        let Some(pass) = &mut self.pass else {
            return false;
        };
        let cells = text.len() / 3;
        let mut rects = Vec::with_capacity(cells * 8);
        paint::braille_dots(cell, text, |x, y, d| {
            let top = if pass.matrix.is_some() { -y - d } else { y };
            rects.push(rect(x, top, d, d));
        });
        if rects.is_empty() {
            return true;
        }
        pass.fill_with(self.colors.get(ink));
        if let Some(mask) = braille_mask(pass, cell, cells, &rects) {
            let [x, y, w, h] = cell;
            let bounds = rect(x, -y - h, w * cells as i32, h);
            CGContext::draw_image(Some(pass.begin()), bounds, Some(&mask));
        } else {
            let cg = Some(&*pass.context);
            // SAFETY: 描画が終わるまでこの区間の矩形を保持する。
            unsafe { CGContext::fill_rects(cg, rects.as_ptr(), rects.len()) };
        }
        true
    }
    fn underline_pattern(
        &mut self,
        kind: hayatty_vt::style::Underline,
        origin: i32,
        bounds: [i32; 4],
        ink: u32,
    ) {
        self.flush_ascii();
        let Some(pass) = &mut self.pass else {
            paint::underline_segments(kind, origin, bounds, |x, y, w, h| {
                self.rect(x, y, w, h, 0, ink)
            });
            return;
        };
        pass.fill_with(self.colors.get(ink));
        let unit = (bounds[3] / 16).max(1);
        if bounds[2] >= 64 * unit && bounds[3] >= 5 && kind != hayatty_vt::style::Underline::Double
        {
            if self
                .underline
                .as_ref()
                .is_none_or(|m| (m.kind, m.unit) != (kind, unit))
            {
                self.underline = UnderlineMask::new(&pass.context, kind, unit);
            }
            if let Some(mask) = &self.underline {
                mask.draw(pass, origin, bounds);
                return;
            }
        }
        paint::underline_batches(
            kind,
            origin,
            bounds,
            |x, y, w, h| {
                let top = if pass.matrix.is_some() { -y - h } else { y };
                rect(x, top, w, h)
            },
            |rects| {
                // SAFETY: スライス内の矩形は呼び出し中有効で、個数はその長さに等しい。
                unsafe { CGContext::fill_rects(Some(&pass.context), rects.as_ptr(), rects.len()) };
            },
        );
    }
    fn tint(&mut self, [x, y, w, h]: [i32; 4], color: u32, alpha: u8) {
        self.flush_ascii();
        if let Some(pass) = &self.pass {
            pass.fill_with(&rgba(color, alpha).CGColor());
            pass.fill_rect(x, y, w, h);
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, col: u32) {
        if r == 0 {
            self.make_way([x, y, w, h]);
        } else {
            self.flush_ascii();
        }
        let Some(pass) = &mut self.pass else {
            return;
        };
        if r == 0 {
            pass.fill_with(self.colors.get(col));
            pass.fill_rect(x, y, w, h);
            return;
        }
        pass.finish();
        // AppKit も、塗りの色は描画先の CGContext から取る。
        pass.fill_with(self.colors.get(col));
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            rect(x, y, w, h),
            r as f64,
            r as f64,
        )
        .fill();
    }
    fn mark(&mut self, area: [i32; 3], color: u32, mark: char) -> Option<i32> {
        self.draw_mark(area, color, mark)
    }
    fn text(&mut self, x: i32, y: i32, font: Font, col: u32, text: &str) {
        self.flush_ascii();
        if let Some(pass) = &mut self.pass {
            pass.finish();
        }
        let set = Rc::clone(&self.set);
        let mut index = font.upright() as usize;
        let mut face: &NSFont = &set.fonts[index];
        let mut top = f64::from(y + 1);
        let mut area = None;
        if matches!(font.upright(), Font::Mono | Font::Bold)
            && let Some(ch) = text.chars().next()
        {
            let offset;
            (index, face, offset) = set.terminal_face(font, ch);
            top = f64::from(y) + offset;
            let separator = matches!(text, "\u{e0b0}" | "\u{e0b2}");
            if let Some(symbol) = self.settings.symbols.for_char(ch, face, separator) {
                let width =
                    self.settings.cell_width() * i32::from(hayatty_vt::width::char_width(ch));
                return crate::symbol_fonts::draw(
                    text,
                    symbol,
                    self.colors.appkit(col),
                    face.pointSize(),
                    rect(x, y, width, self.settings.line_height()),
                );
            }
            if separator {
                let x = f64::from(x);
                let end = x + f64::from(self.settings.cell_width());
                let (base, tip) = if ch == '\u{e0b0}' { (x, end) } else { (end, x) };
                let y = f64::from(y);
                let height = f64::from(self.settings.line_height());
                let path = NSBezierPath::bezierPath();
                path.moveToPoint(NSPoint::new(base, y));
                path.lineToPoint(NSPoint::new(tip, y + height / 2.0));
                path.lineToPoint(NSPoint::new(base, y + height));
                path.closePath();
                if let Some(pass) = &self.pass {
                    pass.fill_with(self.colors.get(col));
                    path.fill();
                }
                return;
            }
            let cluster = set.cluster((index, face, offset), self.settings, self.scale, text);
            self.note(y, cluster.reach);
            if let Some((font, glyph)) = &cluster.glyph
                && let Some(pass) = &mut self.pass
            {
                let origin = NSPoint::new(f64::from(x), f64::from(y) + set.baseline);
                draw_glyphs(font, pass, origin, 0, self.colors.get(col), &mut [*glyph]);
                return;
            }
            // AppKit に描かせる字形は、記録した範囲で切り抜く。記録より外の行へは決して出ない。
            let Reach { above, below } = cluster.reach;
            let height = self.settings.line_height();
            let [above, below] = [above, below].map(i32::from);
            area = Some(rect(x - PAD, y - above, 1 << 15, height + above + below));
        }
        let attrs = match &self.last_attributes {
            Some((i, color, attrs)) if *i == index && *color == col => attrs,
            _ => {
                // SAFETY: the attribute keys are paired with NSFont and NSColor.
                let attrs = unsafe {
                    NSDictionary::<NSString, AnyObject>::from_slices(
                        &[NSFontAttributeName, NSForegroundColorAttributeName],
                        &[face, self.colors.appkit(col)],
                    )
                };
                &self.last_attributes.insert((index, col, attrs)).2
            }
        };
        let other;
        let string = match text.as_bytes() {
            [byte @ b' '..=b'~'] => {
                self.ascii[usize::from(*byte - b' ')].get_or_init(|| NSString::from_str(text))
            }
            _ => {
                other = NSString::from_str(text);
                &other
            }
        };
        let clipped = self.pass.as_ref().zip(area).map(|(pass, area)| {
            let cg = Some(&*pass.context);
            CGContext::save_g_state(cg);
            CGContext::clip_to_rect(cg, area);
            cg
        });
        // SAFETY: the retained dictionary above holds the font and color for this run.
        unsafe { string.drawAtPoint_withAttributes(NSPoint::new(x as f64, top), Some(attrs)) };
        if let Some(cg) = clipped {
            CGContext::restore_g_state(cg);
        }
    }
}

/// 画像があるか。種類だけを調べ、中身は読まない。
fn offers_image(board: &NSPasteboard) -> bool {
    // SAFETY: AppKit が公開する定数。
    let types = unsafe { [NSPasteboardTypePNG, NSPasteboardTypeTIFF] };
    board
        .availableTypeFromArray(&NSArray::from_slice(&types))
        .is_some()
}

fn text_of(value: &AnyObject) -> String {
    if let Some(attr) = value.downcast_ref::<NSAttributedString>() {
        attr.string().to_string()
    } else {
        value
            .downcast_ref::<NSString>()
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
}
fn prompt(mtm: MainThreadMarker, message: &str) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    // AppKit places the first button at the trailing edge.
    let close = alert.addButtonWithTitle(&NSString::from_str(tr!("閉じる", "Close")));
    let cancel = alert.addButtonWithTitle(&NSString::from_str(tr!("キャンセル", "Cancel")));
    close.setKeyEquivalent(ns_string!("\r"));
    cancel.setKeyEquivalent(ns_string!("\u{1b}"));
    alert.window().setInitialFirstResponder(Some(&close));
    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
}

thread_local! {static VIEW:RefCell<Option<Retained<View>>>=const{RefCell::new(None)};}
fn open_forwarded_directory(dir: std::path::PathBuf) -> bool {
    VIEW.with_borrow(|slot| {
        let Some(view) = slot else { return false };
        let Ok(launch) = Launch::directory(dir) else {
            return false;
        };
        let Ok(mut app) = view.ivars().try_borrow_mut() else {
            return false;
        };
        app.reopen(launch);
        drop(app);
        view.setNeedsDisplay(true);
        view.show_window(&NSApplication::sharedApplication(view.mtm()));
        true
    })
}

fn wake() {
    DispatchQueue::main().exec_async(|| process_output(false));
}

// 字形が行の上と下へはみ出す量 (ポイント)。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Reach {
    above: u16,
    below: u16,
}

impl Reach {
    // 部分描画が描き直すのは、変わった行の前後 1 行まで。行の半分より遠くへ出る字形は、
    // 描き直さない 2 行先の行と重なり得るので、見えている間は全体を描く。
    const FAR: Self = Self {
        above: u16::MAX,
        below: u16::MAX,
    };

    // bounds は基線を原点とする字形の範囲。縁をぼかす分だけ 1 ポイント広く取る。
    // 行の中に収まれば、負の値は 0 になる。
    fn new(bounds: NSRect, baseline: f64, height: i32) -> Self {
        let edge = |over: f64| (over.ceil() + 1.) as u16;
        let reach = Self {
            above: edge(bounds.origin.y + bounds.size.height - baseline),
            below: edge(baseline - bounds.origin.y - f64::from(height)),
        };
        if bounds.origin.x < -f64::from(PAD) || reach.largest() > height / 2 {
            return Self::FAR;
        }
        reach
    }

    fn join(self, other: Self) -> Self {
        Self {
            above: self.above.max(other.above),
            below: self.below.max(other.below),
        }
    }

    fn cut(self, limit: i32) -> Self {
        let limit = limit as u16;
        Self {
            above: self.above.min(limit),
            below: self.below.min(limit),
        }
    }

    fn largest(self) -> i32 {
        i32::from(self.above.max(self.below))
    }
}

// 1 文字ずつ描く字形が行の上下へ出てよい量。先頭行の上にはタブまでの余白しかない。
fn overhang_limit(height: i32) -> i32 {
    (height / 2).min(TOP - BAR - 42)
}

// 変わった行を描く前に、新しい字形がどこまで出るかを調べる。文字の区切り方は描画と同じにする。
// 1 文字が加わるか抜けるだけで、まとまり全体の書体が変わることがある。
struct InkCheck<'a> {
    fonts: &'a FontSet,
    settings: &'a crate::preferences::Fonts,
    scale: f32,
    reach: Reach,
}
impl InkCheck<'_> {
    fn note(&mut self, reach: Reach) {
        self.reach = self.reach.join(reach);
    }
}
impl Canvas for InkCheck<'_> {
    const SINGLE_GLYPH_RUNS: bool = true;
    // Clipped ink never leaves its cell.
    fn clipped(&mut self, _: [i32; 4], _: impl FnOnce(&mut Self)) {}
    fn narrow_run(&mut self, _: i32, _: i32, font: Font, _: u32, text: &str) -> bool {
        self.fonts
            .with_narrow_glyphs(font, &self.settings.symbols, text, |face, glyphs| {
                self.note(Reach::new(
                    glyph_bounds(face, glyphs),
                    self.fonts.baseline,
                    self.settings.line_height(),
                ));
            })
    }
    fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {
        unreachable!()
    }
    fn text_width(&self, _: Font, _: &str) -> i32 {
        unreachable!()
    }
    fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
    fn ascii_run(&mut self, _: i32, _: i32, font: Font, _: u32, bytes: &[u8]) -> bool {
        let (_, glyphs) = self.fonts.ascii_glyphs(font, self.settings.line_height());
        self.note(glyphs.reach(bytes));
        // 書体にない文字を含むまとまりは、実際の描画と同じく 1 文字ずつ調べる。
        bytes.iter().all(|b| glyphs.ids[usize::from(b - b' ')] != 0)
    }
    fn braille_run(&mut self, _: [i32; 4], _: u32, _: &str) -> bool {
        true
    }
    fn text(&mut self, _: i32, _: i32, font: Font, _: u32, text: &str) {
        let Some(ch) = text.chars().next() else {
            return;
        };
        let place = self.fonts.terminal_face(font, ch);
        // 割り当てた書体の記号と区切りの三角は、桁の中に収めて描く。
        let separator = matches!(text, "\u{e0b0}" | "\u{e0b2}");
        if separator || self.settings.symbols.for_char(ch, place.1, false).is_some() {
            return;
        }
        let cluster = self.fonts.cluster(place, self.settings, self.scale, text);
        self.note(cluster.reach);
    }
    fn wide_run(&mut self, _: i32, _: i32, font: Font, _: u32, text: &str) -> bool {
        self.fonts
            .with_wide_glyphs(font, self.settings, text, |_, _, ink| self.note(ink.reach))
    }
}

// 履歴を読んでいる間の、画面の先頭の位置と、履歴の行の数。最新の画面を表示していれば None。
// 端末の行が履歴へ移っても見え方は変わらないが、数が変われば全部の行を描き直す。
fn reading(app: &App) -> Option<(hayatty_vt::TextPos, usize)> {
    let rows = &app.tab().history.rows;
    let first = rows.first()?;
    let top = hayatty_vt::TextPos {
        line: first.line,
        cell: first.cell_start,
    };
    Some((top, rows.len()))
}

#[derive(Default)]
struct MacDamage {
    output: OutputDamage,
    highlight: Option<Highlight>,
    reading: Option<(hayatty_vt::TextPos, usize)>,
    // 前回の描画の後に履歴を動かした。元の位置へ戻っていても残す。
    moved: bool,
    // 表示している行ごとの、コマンドの印。
    marks: Vec<u8>,
    // タイトルバーに固定した出力の名前。
    pinned: Option<String>,
    // 表示している行ごとの、字形のはみ出し。末尾の、はみ出さない行は省く。
    reach: Vec<Reach>,
}

impl MacDamage {
    fn reach_of(&self, row: usize) -> Reach {
        self.reach.get(row).copied().unwrap_or_default()
    }

    // 描き直す行の記録だけを空にして、描画面に渡す。ほかの行の記録は残る。
    fn lend(&mut self, bands: Option<&OutputBands>) -> Vec<Reach> {
        let mut reach = std::mem::take(&mut self.reach);
        let Some(bands) = bands else {
            reach.clear();
            return reach;
        };
        for OutputBand { rows, .. } in &bands.bands {
            reach
                .iter_mut()
                .take(rows.end)
                .skip(rows.start)
                .for_each(|row| *row = Reach::default());
        }
        reach
    }

    // 描き終えた画面を記録する。bands は描いた帯で、全体を描いたら None。隣の行より先へ出る
    // 字形があれば、記録せずに false を返す。帯だけを描いていたなら、その字形は帯の縁で切れて
    // いるので、全体を描き直す。
    #[must_use]
    fn presented(
        &mut self,
        app: &mut App,
        scale: f32,
        bands: Option<&OutputBands>,
        reach: Vec<Reach>,
    ) -> bool {
        let near = !reach.contains(&Reach::FAR);
        if near && OutputBands::eligible(app) {
            self.reach = reach;
            self.highlight = Highlight::new(app);
            self.reading = reading(app);
            self.moved = false;
            self.marks.clear();
            self.marks.extend(marks(app));
            if self.pinned.as_deref() != app.pinned_name() {
                self.pinned = app.pinned_name().map(String::from);
            }
            app.reading_dirty = false;
            // 字形が届くので一緒に描いた隣の行は、中身が変わっていない。覚え直しても同じになる。
            let all = 0..app.tab().term.rows();
            let rows = match bands {
                Some(bands) => bands.rows(),
                None => std::iter::once(all).collect(),
            };
            self.output
                .presented_rows(app, scale, rows.into_iter().flatten());
        } else {
            *self = Self::default();
        }
        near
    }

    // 描画が止まったら、続けて描くときにだけ役立つ行の写しを手放す。
    fn release(&mut self) {
        self.output.release();
    }

    // 描画を求められるたびに呼ぶ。描く前に履歴を動かして元の位置へ戻すと、位置を比べても
    // 違いが無く、その間に届いた出力は行の印に残らないことがある。
    fn requested(&mut self, app: &App) {
        self.moved |= self.reading != reading(app);
    }

    // 前回の描画から変わった行を、続いたまとまりごとに上から渡す。
    // ウィンドウ全体を描き直すときは、何も渡さずに None を返す。
    fn changes(
        &self,
        app: &App,
        scale: f32,
        visit: impl FnMut(Range<usize>),
    ) -> Option<PointerDamage> {
        let mut damage = self.output.pointer(app, scale)?;
        // 描画を待つ間に、別の名前で固定し直されることもある。
        damage.title |= self.pinned.as_deref() != app.pinned_name();
        let reading = reading(app);
        let live = reading.is_none();
        let highlight = Highlight::new(app);
        // スクロールすると、どの行の中身も入れ替わる。履歴を読んでいる間に届いた出力は、
        // 端末の行の印ではなく reading_dirty で分かる。
        let moved = self.moved
            || self.output.reverse_video_changed(app)
            || self.reading != reading
            || app.reading_dirty
            || (live && self.output.scroll != Some(app.display_scroll()));
        let cursor = live && self.output.cursor_moved(app);
        // 折り返しが増減すると、文字の変わらない行でも印の付くコマンドが変わる。
        let mut marks = marks(app);
        runs(
            0..app.tab().term.rows(),
            |row| {
                moved
                    || marks.next() != self.marks.get(row).copied()
                    || (live && self.output.text_changed(app, row))
                    || (cursor && (row == self.output.cursor || row == app.display_cursor().0.0))
                    || damage.row_changed(row, row)
                    || Highlight::changed(self.highlight, highlight, row, None)
            },
            visit,
        );
        Some(damage)
    }
}

// 続いた行と、その上下のはみ出し。rows には、area に字形が届く隣の行も入る。
struct OutputBand {
    pane: Option<(usize, crate::app::panes::Area)>,
    area: NSRect,
    rows: Range<usize>,
}

impl OutputBand {
    // 変わった行がウィンドウの一部だけの描画で済まなければ None。
    fn new(
        app: &App,
        damage: &MacDamage,
        scale: f32,
        fonts: &FontSet,
        Range { start, end }: Range<usize>,
    ) -> Option<Self> {
        // 消す範囲と描く範囲には、前の字形と新しい字形の両方のはみ出しを含める。
        // 隣の行に関わるのは両端の行だけ。間の行の字形は、描くときに記録して確かめる。
        let height = app.font.line_height();
        let edge = |row: usize| {
            let mut check = InkCheck {
                fonts,
                settings: &app.font,
                scale,
                reach: Reach::default(),
            };
            paint::terminal_rows(app, &mut check, row..row + 1);
            (check.reach != Reach::FAR).then(|| damage.reach_of(row).join(check.reach))
        };
        let first = edge(start)?;
        let last = if end - start > 1 {
            edge(end - 1)?
        } else {
            first
        };
        let [above, below] = [first.above, last.below].map(i32::from);
        let y = TOP + start as i32 * height - above;
        let bottom = if start == 0 && end == app.tab().term.rows() {
            app.height - BOTTOM
        } else {
            (TOP + end as i32 * height + below).min(app.height - BOTTOM)
        };
        if y < BAR + 42 || bottom <= y {
            return None;
        }
        // AppKit clips to area. Replay a neighbour only if ink crosses the edge between them.
        let before = start > 0 && (above > 0 || damage.reach_of(start - 1).below > 0);
        let after = end < app.tab().term.rows() && (below > 0 || damage.reach_of(end).above > 0);
        Some(Self {
            pane: None,
            area: rect(app.left(), y, app.width - app.left(), bottom - y),
            rows: start - usize::from(before)..end + usize::from(after),
        })
    }

    fn draw(&self, app: &App, canvas: &mut impl Canvas) {
        if let Some((index, area)) = self.pane {
            paint::pane_rows(app, canvas, index, area, self.rows.clone());
            return;
        }
        let (left, width) = (app.left(), self.area.size.width as i32);
        let y = self.area.origin.y as i32;
        let bottom = y + self.area.size.height as i32;
        // 端末が変えた背景色は本文だけに付く。先頭行の上の余白は画面の地の色に戻す。
        let top = y.max(TOP);
        if y < top {
            canvas.rect(left, y, width, top - y, 0, app.colors().base);
        }
        let background = app.terminal_background();
        canvas.rect(left, top, width, bottom - top, 0, background);
        paint::terminal_rows(app, canvas, self.rows.clone());
        paint::split_preview(app, canvas, top..bottom);
    }
}

// Bands are valid only between invalidation and displayIfNeeded. Never
// carry a row range across an output deadline or another run-loop turn.
struct OutputBands {
    bands: Vec<OutputBand>,
    title: bool,
    status: bool,
}

impl OutputBands {
    // 飛び飛びの変更がこれより多ければ、残りは最後の帯にまとめる。
    const LIMIT: usize = 8;

    fn eligible(app: &App) -> bool {
        !app.font.symbols.maps_ascii()
    }

    #[cfg(test)]
    fn new(app: &App, damage: &MacDamage, scale: f32, fonts: &FontSet) -> Option<Self> {
        Self::with_scroll(app, damage, scale, fonts, |_, _| false)
    }

    fn with_scroll(
        app: &App,
        damage: &MacDamage,
        scale: f32,
        fonts: &FontSet,
        mut transfer: impl FnMut(NSRect, NSSize) -> bool,
    ) -> Option<Self> {
        if !Self::eligible(app) {
            return None;
        }
        if app.split_view() {
            let lh = app.font.line_height();
            let updates = app.pane_updates(&damage.output, scale, |part, shift| {
                // Both source and destination must fit the pane. The flipped
                // view uses positive y below the origin, in whole points.
                let area = part.scroll_area();
                let dy = shift * lh;
                let source = rect(
                    area.left,
                    area.top + (-dy).max(0),
                    area.width,
                    area.height - dy.abs(),
                );
                damage.output.scroll.is_some()
                    && scale.fract() == 0.
                    && transfer(source, NSSize::new(0., f64::from(dy)))
            })?;
            let bands = updates
                .bands
                .into_iter()
                .map(|part| {
                    let area = part.area;
                    OutputBand {
                        pane: Some((part.index, area)),
                        area: rect(
                            area.left,
                            area.top + part.rows.start as i32 * lh,
                            area.width,
                            part.rows.len() as i32 * lh,
                        ),
                        rows: part.rows,
                    }
                })
                .collect();
            return Some(Self {
                bands,
                title: updates.title,
                status: updates.status,
            });
        }
        let mut bands = Some(Vec::new());
        let PointerDamage { title, status, .. } = damage.changes(app, scale, |rows| {
            let band = OutputBand::new(app, damage, scale, fonts, rows);
            bands = bands
                .take()
                .zip(band)
                .map(|(bands, band)| Self::join(bands, band));
        })?;
        Some(Self {
            bands: bands?,
            title,
            status,
        })
    }

    // 描く行が重なるか隣り合う帯は、1 つにまとめる。残る帯の間は 1 行以上空く。
    // 字形は行の半分までしか出ないので、ある帯の字形が別の帯の範囲に入ることはない。
    fn join(mut bands: Vec<OutputBand>, band: OutputBand) -> Vec<OutputBand> {
        let full = bands.len() == Self::LIMIT;
        match bands.last_mut() {
            Some(last) if full || band.rows.start <= last.rows.end => {
                last.rows.end = band.rows.end;
                last.area.size.height =
                    band.area.origin.y + band.area.size.height - last.area.origin.y;
            }
            _ => bands.push(band),
        }
        bands
    }

    fn regions(&self, app: &App) -> impl Iterator<Item = NSRect> {
        app.dirty_headers()
            .map(|slots| {
                let (x, right) = app.header_edges(&slots);
                rect(x, BAR, right - x, 41)
            })
            .chain(self.bands.iter().map(|band| band.area))
            .chain(self.title.then(|| rect(0, 0, app.width, BAR)))
            .chain(self.status.then(|| {
                let left = app.left();
                rect(left, app.height - BOTTOM, app.width - left, BOTTOM)
            }))
    }

    fn bounds(&self, app: &App) -> Option<NSRect> {
        self.regions(app).reduce(|a, b| {
            let x = a.origin.x.min(b.origin.x);
            let y = a.origin.y.min(b.origin.y);
            let right = (a.origin.x + a.size.width).max(b.origin.x + b.size.width);
            let bottom = (a.origin.y + a.size.height).max(b.origin.y + b.size.height);
            rect(x as i32, y as i32, (right - x) as i32, (bottom - y) as i32)
        })
    }

    fn draw(&self, app: &App, canvas: &mut impl Canvas) {
        for slots in app.dirty_headers() {
            paint::headers(app, canvas, slots);
        }
        if self.title {
            paint::titlebar(app, canvas);
        }
        if self.status {
            paint::status_bar(app, canvas);
        }
        for band in &self.bands {
            band.draw(app, canvas);
        }
    }

    fn rows(&self) -> Vec<Range<usize>> {
        self.bands.iter().map(|band| band.rows.clone()).collect()
    }
}

thread_local! {
    static DAMAGE: RefCell<MacDamage> = RefCell::default();
    static OUTPUT_BANDS: std::cell::Cell<Option<OutputBands>> = const { std::cell::Cell::new(None) };
    static DISPLAY_INTERVAL: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    static FRAMES: RefCell<crate::output_frames::OutputFrames> = RefCell::default();
    static IDLE: RefCell<crate::output_frames::IdleTimer> = RefCell::default();
}

// 描画が 1 秒止まったら手放す。予約は 1 つだけにし、起きるまでに描いていれば残りを待つ。
fn release_when_idle(delay: Duration) {
    let scheduled = DispatchTime::try_from(delay).is_ok_and(|when| {
        DispatchQueue::main()
            .after(when, || {
                match IDLE.with_borrow_mut(|idle| idle.fired(Instant::now())) {
                    Some(left) => release_when_idle(left),
                    None => DAMAGE.with_borrow_mut(MacDamage::release),
                }
            })
            .is_ok()
    });
    if !scheduled {
        IDLE.with_borrow_mut(|idle| idle.failed());
        DAMAGE.with_borrow_mut(MacDamage::release);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum FrameRequest {
    Output,
    Deadline,
    Echo,
    // More of the response to a key, such as the text after hiding the cursor.
    FollowUp,
    SyncTimeout,
}

fn request_output_frame(view: &View, request: FrameRequest) {
    let timer = request == FrameRequest::Deadline;
    let echo = match request {
        FrameRequest::Echo => FRAMES.with_borrow_mut(|frames| frames.answer()),
        FrameRequest::FollowUp => FRAMES.with_borrow_mut(|frames| frames.follow_up()),
        _ => false,
    };
    let immediate = echo || request == FrameRequest::SyncTimeout;
    if let Ok(app) = view.ivars().try_borrow() {
        DAMAGE.with_borrow_mut(|damage| damage.requested(&app));
    }
    let invalidate = FRAMES.with_borrow_mut(|frames| {
        frames.request(Instant::now(), timer, immediate, |delay| {
            DispatchTime::try_from(delay).is_ok_and(|when| {
                DispatchQueue::main()
                    .after(when, || {
                        VIEW.with_borrow(|slot| {
                            if let Some(view) = slot {
                                request_output_frame(view, FrameRequest::Deadline);
                            }
                        });
                    })
                    .is_ok()
            })
        })
    });
    if !invalidate && !echo {
        return;
    }
    let visible = view.window().filter(|w| {
        w.occlusionState()
            .contains(objc2_app_kit::NSWindowOcclusionState::Visible)
    });
    if invalidate {
        // Output may have changed more rows or scrolled since the first wake.
        // Compute the bands only after the frame is due, and release the app
        // borrow before displayIfNeeded reenters drawRect.
        // Scrolling the view can itself ask AppKit to draw. Collect just the
        // moves here and release both RefCell borrows before calling AppKit.
        let mut moves = Vec::new();
        let bands = visible
            .as_ref()
            .filter(|_| !view.needsDisplay())
            .and_then(|w| {
                let app = view.ivars().try_borrow().ok()?;
                let scale = w.backingScaleFactor() as f32;
                let fonts = FontSet::current(&app.font);
                DAMAGE.with_borrow(|damage| {
                    OutputBands::with_scroll(&app, damage, scale, &fonts, |source, delta| {
                        moves.push((source, delta));
                        true
                    })
                })
            });
        if let Some(bands) = bands {
            for (source, delta) in moves {
                if !scroll_pane(view, source, delta) {
                    // AppKit needs a wider update. Discard the plan even if
                    // we already moved an earlier pane.
                    view.setNeedsDisplay(true);
                    view.displayIfNeeded();
                    return;
                }
            }
            let mut changed = false;
            for area in bands.regions(&view.ivars().borrow()) {
                view.setNeedsDisplayInRect(area);
                changed = true;
            }
            if !changed {
                // 見た目は変わらなかった。カーソルの点滅だけを今の時刻に合わせる。
                FRAMES.with_borrow_mut(|frames| frames.skipped());
                cursor::refresh(view, false);
                return;
            }
            OUTPUT_BANDS.set(Some(bands));
            view.displayIfNeeded();
            if OUTPUT_BANDS.take().is_some() {
                view.setNeedsDisplay(true);
            }
            return;
        }
        view.setNeedsDisplay(true);
    }
    // Complete an echo even when AppKit already owes us a full frame.
    if echo && visible.is_some() {
        view.displayIfNeeded();
    }
}

fn scroll_pane(view: &View, source: NSRect, delta: NSSize) -> bool {
    if view.needsDisplay() || view.visibleRect() != view.bounds() {
        return false;
    }
    // A pane shares the terminal view with the other panes. Ask AppKit
    // to move the backing pixels in that view, without adding a scroll view.
    #[allow(deprecated)]
    view.scrollRect_by(source, delta);
    // AppKit can request a repaint instead of copying pixels, or reenter
    // drawRect for an unrelated invalidation and discard our damage record.
    !view.needsDisplay() && DAMAGE.with_borrow(|damage| damage.output.scroll.is_some())
}

fn display_interval(view: &View) -> Duration {
    if let Some(interval) = DISPLAY_INTERVAL.get() {
        return interval;
    }
    if let Some(screen) = view.window().and_then(|w| w.screen()) {
        let seconds = screen.minimumRefreshInterval();
        if (0.001..=1.0).contains(&seconds) {
            let interval = Duration::from_secs_f64(seconds);
            DISPLAY_INTERVAL.set(Some(interval));
            return interval;
        }
    }
    Duration::from_secs_f64(1.0 / 60.0)
}

fn process_output(timer: bool) {
    VIEW.with_borrow(|slot| {
        let Some(view) = slot else { return };
        let Ok(mut app) = view.ivars().try_borrow_mut() else {
            DispatchQueue::main().exec_async(move || process_output(timer));
            return;
        };
        let repaint = app.output_event(timer, |delay| {
            DispatchTime::try_from(delay).is_ok_and(|when| {
                DispatchQueue::main()
                    .after(when, || process_output(true))
                    .is_ok()
            })
        });
        let copy = app.take_clipboard_write();
        let attention = app.take_attention();
        let (echo, follow_up) = (app.input_response, app.input_follow_up);
        drop(app);
        if repaint {
            let request = if !timer && echo {
                FrameRequest::Echo
            } else if !timer && follow_up {
                FrameRequest::FollowUp
            } else if timer {
                FrameRequest::SyncTimeout
            } else {
                FrameRequest::Output
            };
            request_output_frame(view, request);
        }
        if let Some(text) = copy {
            View::put_text(&text);
        }
        if attention {
            // NSInformationalRequest は Dock で一度だけ注意を促し、本文を公開しない。
            let ns = NSApplication::sharedApplication(view.mtm());
            if !ns.isActive() {
                ns.requestUserAttention(
                    objc2_app_kit::NSRequestUserAttentionType::InformationalRequest,
                );
            }
        }
    });
}

// The first paint can precede activation and the queued occlusion update.
// Let AppKit service both, then dispatch a probe across a display interval.
#[cfg(feature = "measure-ui")]
fn probe_window(mut previous: Option<u64>) {
    use crate::measure::pipeline;
    VIEW.with_borrow(|slot| {
        let Some(view) = slot else { return };
        let visible = view.window().is_some_and(|w| {
            w.isKeyWindow()
                && w.occlusionState()
                    .contains(objc2_app_kit::NSWindowOcclusionState::Visible)
        });
        if visible {
            if pipeline::steady_start() {
                view.displayIfNeeded();
            }
            if pipeline::ui_probe(&mut previous) {
                return;
            }
        } else {
            previous = None;
        }
        if let Ok(when) = DispatchTime::try_from(display_interval(view)) {
            let _ = DispatchQueue::main().after(when, move || probe_window(previous));
        }
    });
}

fn dropped_paths(items: &NSArray<NSPasteboardItem>) -> Option<DroppedPaths> {
    DroppedPaths::read(items.count(), |index| {
        let item = items.objectAtIndex(index);
        let raw = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
        let url = NSURL::URLWithString(&raw)?;
        if !url.isFileURL()
            || url.host().is_some_and(|host| {
                !host.is_empty() && !host.to_string().eq_ignore_ascii_case("localhost")
            })
        {
            return None;
        }
        Some(url.path()?.to_string())
    })
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<App>]
    struct View;
    unsafe impl NSObjectProtocol for View {}
    unsafe impl NSViewToolTipOwner for View {
        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        unsafe fn tab_tooltip(&self, _view: &NSView, _tag: objc2_app_kit::NSToolTipTag,
            point: NSPoint, _data: *mut std::ffi::c_void) -> Retained<NSString> {
            self.ivars().try_borrow().ok()
                .and_then(|app| app.tab_tooltip_at(point.x as i32, point.y as i32)
                    .map(|title| NSString::from_str(&title)))
                .unwrap_or_default()
        }
    }
    unsafe impl NSDraggingDestination for View {
        #[unsafe(method(draggingEntered:))]
        fn drag_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.drag_operation(sender)
        }
        #[unsafe(method(draggingUpdated:))]
        fn drag_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.drag_operation(sender)
        }
        #[unsafe(method(performDragOperation:))]
        fn drop_files(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let pasted = self.drop_target(sender).is_some_and(|target| {
                let Some(items) = sender.draggingPasteboard().pasteboardItems() else { return false };
                let Some(paths) = dropped_paths(&items) else { return false };
                self.ivars().try_borrow_mut().is_ok_and(|mut app| target.paste(&mut app, paths))
            });
            if pasted {
                self.setNeedsDisplay(true);
            }
            pasted
        }
    }
    unsafe impl NSApplicationDelegate for View {
        #[cfg(feature = "measure-ui")]
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _note: &NSNotification) {
            if crate::measure::pipeline::active() {
                DispatchQueue::main().exec_async(|| probe_window(None));
            }
        }
        #[unsafe(method(applicationDidChangeScreenParameters:))]
        fn screen_parameters_changed(&self, _note: &NSNotification) {
            DISPLAY_INTERVAL.set(None);
            self.sync_display_scale();
        }
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, sender: &NSApplication, _visible: bool) -> bool {
            self.show_window(sender);
            false
        }
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, sender: &NSApplication) -> NSApplicationTerminateReply {
            if let Some(end) = SessionEnd::requested().filter(|_| confirm_close()) {
                self.show_window(sender);
                if !end.confirm(self.mtm()) {
                    return NSApplicationTerminateReply::TerminateCancel;
                }
            }
            NSApplicationTerminateReply::TerminateNow
        }
        // Dock の「終了」、ログアウト、ほかのアプリからの終了では、この後すぐに exit が呼ばれ、
        // run から戻らない。
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _note: &NSNotification) {
            finish(self.ivars(), self.bounds().size);
        }
    }
    unsafe impl NSWindowDelegate for View {
        #[unsafe(method(windowWillEnterFullScreen:))]
        fn will_enter_full_screen(&self, _note: &NSNotification) {
            WINDOWED_SIZE.set(Some(self.bounds().size));
        }
        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, _note: &NSNotification) {
            WINDOWED_SIZE.set(None);
        }
        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn failed_to_enter_full_screen(&self, _window: &NSWindow) {
            WINDOWED_SIZE.set(None);
        }
        #[unsafe(method(windowWillStartLiveResize:))]
        fn will_resize(&self, _note: &NSNotification) {
            self.ivars().borrow_mut().begin_live_resize();
        }
        #[unsafe(method(windowDidEndLiveResize:))]
        fn did_resize(&self, _note: &NSNotification) {
            // 最後の drawRect: より先に終了通知が届いても、最後の寸法だけを背面に渡す。
            let size = self.bounds().size;
            let (w, h) = (size.width as i32, size.height as i32);
            let mut app = self.ivars().borrow_mut();
            if (w, h) != (app.width, app.height) {
                app.resize(w, h);
            }
            app.end_live_resize();
            self.setNeedsDisplay(true);
        }
        #[unsafe(method(windowDidChangeScreen:))]
        fn screen_changed(&self, _note: &NSNotification) {
            DISPLAY_INTERVAL.set(None);
            self.sync_display_scale();
        }
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn backing_changed(&self, _note: &NSNotification) {
            self.sync_display_scale();
        }
        #[unsafe(method(windowDidBecomeKey:))]
        fn became_key(&self, _note: &NSNotification) {
            crate::window_launch::became_key();
            if let Ok(mut app) = self.ivars().try_borrow_mut() {
                app.set_caret(cursor::system_caret());
                app.set_focused(true);
                self.setNeedsDisplay(true);
            }
        }
        #[unsafe(method(windowDidResignKey:))]
        fn resigned_key(&self, _note: &NSNotification) {
            if let Ok(mut app) = self.ivars().try_borrow_mut() {
                app.set_focused(false);
                self.update_drag_timer(&mut app);
                self.setNeedsDisplay(true);
            }
        }
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn occlusion_changed(&self, _note: &NSNotification) {
            // ウィンドウ操作からの再入を避け、処理時点の表示状態を使う。
            DispatchQueue::main().exec_async(|| {
                VIEW.with_borrow(|slot| {
                    let Some(view) = slot else { return };
                    let Some(window) = view.window() else { return };
                    let visible = window.occlusionState().contains(objc2_app_kit::NSWindowOcclusionState::Visible);
                    if let Ok(mut app) = view.ivars().try_borrow_mut() {
                        if visible {
                            app.set_display_scale(window.backingScaleFactor() as f32);
                        }
                        app.change_visibility(visible);
                    }
                    if visible {
                        view.setNeedsDisplay(true);
                    } else {
                        DAMAGE.with_borrow_mut(MacDamage::release);
                    }
                });
            });
        }
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self,_window:&NSWindow)->bool{
            !confirm_close() || prompt(self.mtm(),tr!("すべてのワークスペースと実行中のプロセスを終了しますか？", "Close all workspaces and end running processes?"))
        }
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self,_note:&NSNotification){NSApplication::sharedApplication(self.mtm()).stop(None);}
    }
    impl View {
        #[unsafe(method(isOpaque))]
        fn opaque(&self)->bool{true}
        #[unsafe(method(isFlipped))]
        fn flipped(&self)->bool{true}
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts(&self)->bool{true}
        #[unsafe(method(drawRect:))]
        fn draw(&self,dirty:NSRect){
            let begin = Instant::now();
            let bounds=self.bounds();
            let interval=display_interval(self);
            let full = dirty.origin.x <= bounds.origin.x && dirty.origin.y <= bounds.origin.y
                && dirty.origin.x + dirty.size.width >= bounds.origin.x + bounds.size.width
                && dirty.origin.y + dirty.size.height >= bounds.origin.y + bounds.size.height;
            let size=bounds.size;
            let mut app=self.ivars().borrow_mut();
            let (w,h)=(size.width as i32,size.height as i32);
            let resized = (w,h)!=(app.width,app.height);
            if resized {app.resize(w,h);}
            let bands = OUTPUT_BANDS.take().filter(|b| !resized && Some(dirty) == b.bounds(&app));
            if bands.is_none() {
                self.sync_tab_tooltips(&app);
            }
            let complete = full || bands.is_some();
            FRAMES.with_borrow_mut(|frames|frames.painting(begin,interval,complete));
            app.omit_cursor = cursor::prepare(self,&mut app,begin,full);
            let scale = self.window().map(|window|window.backingScaleFactor() as f32);
            let measured = {
                let mut canvas = AppKitSurface::new(&app.font,scale.unwrap_or(1.));
                canvas.reach = DAMAGE.with_borrow_mut(|damage| damage.lend(bands.as_ref()));
                if let Some(bands) = &bands {
                    bands.draw(&app,&mut canvas);
                    #[cfg(feature = "measure-ui")]
                    for rows in bands.rows() {
                        crate::measure::headers::rows_painted(&app, &rows);
                    }
                } else {
                    paint::draw(&app,&mut canvas);
                    #[cfg(feature = "measure-ui")]
                    crate::measure::headers::full_paint();
                }
                std::mem::take(&mut canvas.reach)
            };
            app.omit_cursor = false;
            DAMAGE.with_borrow_mut(|damage| {
                if complete && let Some(scale) = scale {
                    if !damage.presented(&mut app,scale,bands.as_ref(),measured) {
                        // 帯を戻すと、描画を求めた側が全体を描き直す。
                        OUTPUT_BANDS.set(bands);
                    }
                } else {
                    *damage = MacDamage::default();
                }
            });
            if let Some(delay) = IDLE.with_borrow_mut(|idle| idle.painted(Instant::now())) {
                release_when_idle(delay);
            }
            #[cfg(feature = "measure-ui")]
            crate::measure::painted(begin, &app);
        }
        #[unsafe(method(mouseDown:))]
        fn click(&self,event:&NSEvent){
            let pointer=self.coords(event);
            let (x,y)=pointer.logical;
            if self.ivars().borrow_mut().focus_pane_on_click(x,y){self.setNeedsDisplay(true);}
            let command = event.modifierFlags().contains(Mods::Command);
            if self.ivars().borrow_mut().press_link(x, y, command) {
                return;
            }
            if event.clickCount()>1 && self.ivars().borrow().mcp_panel.is_some() {
                return;
            }
            if self.ivars().borrow_mut().mouse_down_at(pointer,MouseButton::Left,mouse_modifiers(event)){
                return;
            }
            let target=self.ivars().borrow().hit(x,y);
            if event.clickCount()==2 && self.ivars().borrow_mut().begin_rename(target){
                self.setNeedsDisplay(true);
                return;
            }
            if target==Target::Caption{
                if let Some(window)=self.window(){
                    if event.clickCount()==2{window.zoom(None);}else{window.performWindowDragWithEvent(event);}
                }
                return;
            }
            let action=self.ivars().borrow_mut().local_click(x,y,event.clickCount() as usize,mouse_modifiers(event));
            self.act(action);
        }
        #[unsafe(method(rightMouseDown:))]
        fn context(&self,event:&NSEvent){
            let pointer=self.coords(event);
            let (x,y)=pointer.logical;
            if self.ivars().borrow_mut().focus_pane_on_click(x,y){self.setNeedsDisplay(true);}
            let mods=mouse_modifiers(event);
            if self.ivars().borrow_mut().mouse_down_at(pointer,MouseButton::Right,mods){
                return;
            }
            let action=self.ivars().borrow_mut().local_right_click(x,y,mods);
            self.act(action);
        }
        #[unsafe(method(rightMouseUp:))]
        fn release_right(&self,event:&NSEvent){
            let pointer=self.coords(event);
            self.ivars().borrow_mut().mouse_up_at(pointer,MouseButton::Right);
        }
        #[unsafe(method(otherMouseDown:))]
        fn middle(&self,event:&NSEvent){
            if event.buttonNumber()==2 {
                let pointer=self.coords(event);
                middle_mouse_down(self.ivars(), pointer, mouse_modifiers(event), || self.setNeedsDisplay(true));
            }
        }
        #[unsafe(method(otherMouseUp:))]
        fn release_middle(&self,event:&NSEvent){
            if event.buttonNumber()==2 {
                let pointer=self.coords(event);
                self.ivars().borrow_mut().mouse_up_at(pointer,MouseButton::Middle);
            }
        }
        #[unsafe(method(rightMouseDragged:))]
        fn drag_right(&self,event:&NSEvent){
            self.mouse_drag(event,false);
        }
        #[unsafe(method(otherMouseDragged:))]
        fn drag_middle(&self,event:&NSEvent){
            if event.buttonNumber()==2 {self.mouse_drag(event,false);}
        }
        #[unsafe(method(mouseDragged:))]
        fn drag(&self,event:&NSEvent){
            self.mouse_drag(event,true);
        }
        #[unsafe(method(hayattyDragScroll:))]
        fn drag_scroll(&self, _sender: Option<&AnyObject>) {
            let mut app = self.ivars().borrow_mut();
            app.drag_timer = false;
            if app.drag_scroll_tick() {
                self.update_drag_timer(&mut app);
                let rows = app.selecting;
                drop(app);
                self.redraw(rows);
            }
        }
        #[unsafe(method(mouseUp:))]
        fn release_selection(&self,event:&NSEvent){
            let pointer=self.coords(event);
            let (x,y)=pointer.logical;
            let command = event.modifierFlags().contains(Mods::Command);
            let destination = self.ivars().borrow_mut().release_link(x, y, command);
            if let Some(destination) = destination {
                self.open_link(destination);
                return;
            }
            let text = {
                let mut app = self.ivars().borrow_mut();
                if app.mouse_up_at(pointer,MouseButton::Left){ return; }
                if app.finish_layout_drag(x, y) {
                    self.setNeedsDisplay(true);
                }
                let copy = app.finish_selection();
                self.update_drag_timer(&mut app);
                copy.then(|| app.copy())
            };
            if let Some(text) = text {
                self.copy(text);
            }
        }
        #[unsafe(method(mouseMoved:))]
        fn hover(&self,event:&NSEvent){
            let pointer=self.coords(event);
            let (x,y)=pointer.logical;
            let mut app=self.ivars().borrow_mut();
            let target=app.hit(x,y);
            if target==Target::Screen && app.wants_hover() {
                app.mouse_moved_at(pointer,mouse_modifiers(event));
            }
            let changed = app.update_hover(target, x, y);
            if matches!(target, Target::SidebarResize | Target::PaneResize(crate::app::panes::Axis::Right)) {
                // columnResizeCursor requires macOS 15.
                #[allow(deprecated)]
                NSCursor::resizeLeftRightCursor().set();
            } else if matches!(target, Target::PaneResize(crate::app::panes::Axis::Down)) {
                #[allow(deprecated)]
                NSCursor::resizeUpDownCursor().set();
            } else if matches!(target, Target::FontLink(_) | Target::ClosePane(_))
                || matches!(target, Target::Split(axis) if app.menu_enabled(axis.command()))
                || app.hovered_link().is_some() {
                NSCursor::pointingHandCursor().set();
            } else {
                NSCursor::arrowCursor().set();
            }
            drop(app);
            if changed {
                request_output_frame(self, FrameRequest::Output);
            }
        }
        #[unsafe(method(mouseExited:))]
        fn leave(&self, _event: &NSEvent) {
            let changed = self.ivars().borrow_mut().update_hover(Target::None, 0, 0);
            if changed {
                NSCursor::arrowCursor().set();
                request_output_frame(self, FrameRequest::Output);
            }
        }
        #[unsafe(method(scrollWheel:))]
        fn scroll(&self,event:&NSEvent){
            let pointer=self.coords(event);
            let x=pointer.logical.0;
            let mut app=self.ivars().borrow_mut();
            // AppKit already uses positive deltas for left and up.
            let delta = (event.scrollingDeltaX(), event.scrollingDeltaY());
            if app.wheel_at(pointer, delta, event.hasPreciseScrollingDeltas(), mouse_modifiers(event)) {
                self.update_drag_timer(&mut app);
                let rows = x >= app.left();
                drop(app);
                self.redraw(rows);
            }
        }
        #[unsafe(method(keyDown:))]
        fn key(&self,event:&NSEvent){
            if !self.shortcut(event) {self.interpretKeyEvents(&NSArray::from_slice(&[event]));}
        }
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            if item.action() == Some(sel!(hayattyQuit:)) {
                self.can_quit()
            } else {
                self.menu_target(item).is_some()
            }
        }
        #[unsafe(method(hayattyQuit:))]
        fn quit_from_menu(&self, _sender: &NSMenuItem) {
            if self.can_quit() && let Some(window) = self.window() {
                if window.isMiniaturized() {
                    self.show_window(&NSApplication::sharedApplication(self.mtm()));
                }
                window.performClose(None);
            }
        }
        #[unsafe(method(hayattyMenu:))]
        fn menu_item(&self, item: &NSMenuItem) {
            let Some((command, destination)) = self.menu_target(item) else { return };
            if destination == main_menu::Destination::Restore {
                self.show_window(&NSApplication::sharedApplication(self.mtm()));
            }
            let action = {
                let Ok(mut app) = self.ivars().try_borrow_mut() else { return };
                let action = app.menu_action(command);
                self.update_drag_timer(&mut app);
                action
            };
            self.act(action);
        }
        #[unsafe(method(performKeyEquivalent:))]
        fn equivalent(&self,event:&NSEvent)->bool{
            // フルスクリーンのキーは履歴検索より先に AppKit へ渡す。
            let mods = event.modifierFlags();
            mods.contains(Mods::Command)
                && !(mods.contains(Mods::Control) && event.keyCode() == 3)
                && self.shortcut(event)
        }
    }
    unsafe impl NSTextInputClient for View {
        #[unsafe(method(insertText:replacementRange:))]
        unsafe fn insert(&self,string:&AnyObject,_range:NSRange){
            #[cfg(feature = "measure-ui")]
            crate::measure::key();
            let mut app=self.ivars().borrow_mut();
            let composing = !app.marked.is_empty();
            app.marked.clear();
            let repaint = app.write(text_of(string)) || composing;
            drop(app);
            if repaint {self.setNeedsDisplay(true);} else {cursor::refresh(self,false);}
        }
        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        unsafe fn mark(&self,string:&AnyObject,_selection:NSRange,_range:NSRange){
            self.ivars().borrow_mut().marked=text_of(string);
            self.setNeedsDisplay(true);
        }
        #[unsafe(method(unmarkText))]
        fn unmark(&self){
            let mut app = self.ivars().borrow_mut();
            if !app.marked.is_empty(){app.marked.clear();self.setNeedsDisplay(true);}
        }
        #[unsafe(method(hasMarkedText))]
        fn marked(&self)->bool{!self.ivars().borrow().marked.is_empty()}
        #[unsafe(method(markedRange))]
        fn marked_range(&self)->NSRange{
            let n=self.ivars().borrow().marked.encode_utf16().count();
            NSRange::new(if n==0{isize::MAX as usize}else{0},n)
        }
        #[unsafe(method(selectedRange))]
        fn selection(&self)->NSRange{NSRange::new(self.ivars().borrow().marked.encode_utf16().count(),0)}
        #[unsafe(method_id(validAttributesForMarkedText))]
        fn attributes(&self)->Retained<NSArray<NSString>>{NSArray::new()}
        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn substring(&self,_range:NSRange,_actual:*mut NSRange)->Option<Retained<NSAttributedString>>{None}
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn candidate(&self,_range:NSRange,_actual:*mut NSRange)->NSRect{
            let app=self.ivars().borrow();
            let (x,y)=app.cursor();
            let r=self.convertRect_toView(rect(x,y,app.font.cell_width(),app.font.line_height()),None);
            self.window().map_or(r,|window|window.convertRectToScreen(r))
        }
        #[unsafe(method(characterIndexForPoint:))]
        fn index(&self,_point:NSPoint)->usize{isize::MAX as usize}
        #[unsafe(method(doCommandBySelector:))]
        unsafe fn command(&self,_selector:Sel){}
    }
);
impl View {
    fn sync_tab_tooltips(&self, app: &App) {
        // One region per visible slot lets AppKit switch tips between adjacent tabs.
        // The owner resolves the current tab and its title only when the tip opens.
        thread_local! {
            static STRIP: std::cell::Cell<(i32, i32, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
        }
        let count = if app.searching() {
            0
        } else {
            app.visible_tab_count()
        };
        let strip = (app.header_x(0), app.tab_width(), count);
        if STRIP.replace(strip) == strip {
            return;
        }
        self.removeAllToolTips();
        for slot in 0..count {
            let area = rect(app.header_x(slot), BAR, app.tab_width(), 42);
            // SAFETY: the owner is this view and implements NSViewToolTipOwner. No user data.
            unsafe { self.addToolTipRect_owner_userData(area, self, std::ptr::null_mut()) };
        }
    }

    fn sync_display_scale(&self) {
        if let Some(window) = self.window()
            && let Ok(mut app) = self.ivars().try_borrow_mut()
        {
            app.set_display_scale(window.backingScaleFactor() as f32);
        }
    }

    fn drop_target(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Option<FileDropTarget> {
        if !sender
            .draggingSourceOperationMask()
            .contains(NSDragOperation::Copy)
        {
            return None;
        }
        let point = self.convertPoint_fromView(sender.draggingLocation(), None);
        let app = self.ivars().try_borrow().ok()?;
        FileDropTarget::at(&app, point.x as i32, point.y as i32)
    }
    fn drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        if self.drop_target(sender).is_some() {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        }
    }
    fn can_quit(&self) -> bool {
        self.window().is_some()
            && NSApplication::sharedApplication(self.mtm())
                .modalWindow()
                .is_none()
    }

    fn menu_target(&self, item: &NSMenuItem) -> Option<(menubar::Command, main_menu::Destination)> {
        let command = menubar::Command::from_id(item.tag() as usize)?;
        let destination = main_menu::destination(command, self.window()?.isMiniaturized());
        (destination != main_menu::Destination::Disabled
            && self.ivars().try_borrow().ok()?.menu_enabled(command))
        .then_some((command, destination))
    }

    fn show_window(&self, sender: &NSApplication) {
        if let Some(window) = self.window() {
            if sender.isHidden() {
                sender.unhide(None);
            }
            if window.isMiniaturized() {
                window.deminiaturize(None);
            }
            window.makeKeyAndOrderFront(None);
            // Script callers may be in the background and cannot yield activation.
            #[allow(deprecated)]
            sender.activateIgnoringOtherApps(true);
        }
    }
    fn mouse_drag(&self, event: &NSEvent, left: bool) {
        let pointer = self.coords(event);
        let (x, y) = pointer.logical;
        let mut app = self.ivars().borrow_mut();
        app.cancel_link_press();
        if app.reporting_drag() {
            app.mouse_moved_at(pointer, mouse_modifiers(event));
        } else if left {
            let changed = app.drag(x, y);
            self.update_drag_timer(&mut app);
            let rows = app.selecting;
            drop(app);
            if changed {
                self.redraw(rows);
            }
        }
    }

    // rows は、端末の行だけが変わる操作だったか。そうなら変わった行を探し、行の外も
    // 変わっていれば全体を描く。app を借りたまま呼ばない。
    fn redraw(&self, rows: bool) {
        if rows {
            request_output_frame(self, FrameRequest::Output);
        } else {
            self.setNeedsDisplay(true);
        }
    }

    fn update_drag_timer(&self, app: &mut App) {
        let interval = app.drag_scroll_interval();
        if app.drag_timer == interval.is_some() {
            return;
        }
        app.drag_timer = interval.is_some();
        // Schedule a single main-run-loop callback. Cancel only our own
        // selector on this view, leaving output and display scheduling alone.
        let tick = sel!(hayattyDragScroll:);
        let argument = None::<&AnyObject>;
        unsafe {
            if let Some(ms) = interval {
                let delay = f64::from(ms) / 1000.0;
                let _: () =
                    msg_send![self, performSelector: tick, withObject: argument, afterDelay: delay];
            } else {
                let _: () = msg_send![NSObject::class(), cancelPreviousPerformRequestsWithTarget: self, selector: tick, object: argument];
            }
        }
    }

    fn coords(&self, e: &NSEvent) -> Pointer {
        let pos = self.convertPoint_fromView(e.locationInWindow(), None);
        Pointer::from_points(pos.x, pos.y, self.ivars().borrow().display_scale())
    }
    fn resize_grid(&self, cols: i32, rows: i32) -> Result<(), &'static str> {
        let window = self
            .window()
            .ok_or(tr!("ウィンドウが見つかりません", "Window not found"))?;
        if window.styleMask().contains(Mask::FullScreen) {
            return Err(tr!("全画面を解除してください", "Exit full screen first"));
        }
        let area = window
            .screen()
            .ok_or(tr!("画面が見つかりません", "Screen not found"))?
            .visibleFrame();
        let mut frame = window.frame();
        let old_top = frame.origin.y + frame.size.height;
        let content = self.bounds().size;
        let dx = frame.size.width - content.width;
        let dy = frame.size.height - content.height;
        let maximum = (
            (area.size.width - dx) as i32,
            (area.size.height - dy) as i32,
        );
        let minimum = window.contentMinSize();
        let (width, height) = self.ivars().borrow().grid_window_size(
            cols,
            rows,
            (minimum.width as i32, minimum.height as i32),
            maximum,
        )?;
        frame.size = NSSize::new(f64::from(width) + dx, f64::from(height) + dy);
        frame.origin.x = frame
            .origin
            .x
            .min(area.origin.x + area.size.width - frame.size.width)
            .max(area.origin.x);
        frame.origin.y =
            (old_top.min(area.origin.y + area.size.height) - frame.size.height).max(area.origin.y);
        window.setFrame_display(frame, true);
        Ok(())
    }
    fn open_link(&self, destination: Destination) {
        let Some(destination) = destination.checked() else {
            error(tr!(
                "実行ファイル、またはアクセスできないリンク先です。",
                "Executable or inaccessible link target."
            ));
            return;
        };
        let url = match destination {
            Destination::Web(uri) => NSURL::URLWithString(&NSString::from_str(&uri)),
            Destination::File(path) => {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str(tr!(
                    "既定のアプリでファイルを開きますか？",
                    "Open this file with the default app?"
                )));
                alert.setInformativeText(&NSString::from_str(&path));
                alert.addButtonWithTitle(&NSString::from_str(tr!("キャンセル", "Cancel")));
                alert.addButtonWithTitle(&NSString::from_str(tr!("開く", "Open")));
                if alert.runModal() != objc2_app_kit::NSAlertSecondButtonReturn {
                    return;
                }
                Some(NSURL::fileURLWithPath(&NSString::from_str(&path)))
            }
        };
        if !url.is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url)) {
            error(tr!(
                "リンク先を開けませんでした。",
                "Could not open the link."
            ));
        }
    }
    fn act(&self, action: Action) {
        match action {
            Action::Resize(cols, rows) => {
                let result = self.resize_grid(cols, rows);
                self.ivars().borrow_mut().grid_resized(result);
            }
            Action::ConfirmClose(request) => {
                let msg = self.ivars().borrow().question(request);
                if (!request.needs_confirmation() || prompt(self.mtm(), &msg))
                    && self.ivars().borrow_mut().apply_close(request)
                {
                    NSApplication::sharedApplication(self.mtm()).stop(None);
                }
            }
            Action::About => {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(ns_string!("Hayatty"));
                alert.setInformativeText(&NSString::from_str(&crate::version_label()));
                alert.addButtonWithTitle(ns_string!("OK"));
                alert.runModal();
            }
            Action::Settings => self.ivars().borrow_mut().open_settings(),
            Action::OpenFontPage(url) => self.open_link(Destination::Web(url.into())),
            Action::Copy(part) => self.copy(self.ivars().borrow_mut().copy_part(part)),
            Action::CopyText(text) => self.copy(text),
            Action::Paste => self.paste(),
            Action::CopyMcp(button) => {
                let text = self.ivars().borrow().mcp_copy(button);
                let ok = text.is_some_and(|value| Self::put_text(&value));
                self.ivars().borrow_mut().mcp_copied(button, ok);
            }
            Action::None => {}
        }
        self.setNeedsDisplay(true);
    }
    fn paste(&self) {
        let board = NSPasteboard::generalPasteboard();
        let Some(text) = board.stringForType(unsafe { NSPasteboardTypeString }) else {
            if offers_image(&board) {
                self.ivars().borrow_mut().paste_image();
            }
            return;
        };
        let result = self.ivars().borrow_mut().paste(&text.to_string());
        if let PasteResult::Confirm(pending) = result {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str(PendingPaste::WARNING.get()));
            let cancel = alert.addButtonWithTitle(&NSString::from_str(tr!("キャンセル", "Cancel")));
            alert.addButtonWithTitle(&NSString::from_str(tr!("貼り付け", "Paste")));
            cancel.setKeyEquivalent(ns_string!("\r"));
            alert.window().setInitialFirstResponder(Some(&cancel));
            if alert.runModal() == objc2_app_kit::NSAlertSecondButtonReturn {
                pending.accept(&mut self.ivars().borrow_mut());
            }
        }
    }
    fn copy(&self, text: String) {
        Self::put_text(&text);
    }
    fn put_text(text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let p = NSPasteboard::generalPasteboard();
        p.clearContents();
        p.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
    }
    fn shortcut(&self, event: &NSEvent) -> bool {
        let m = event.modifierFlags();
        // Leave minimized-window key equivalents to the validated menu actions.
        if m.contains(Mods::Command) && self.window().is_some_and(|w| w.isMiniaturized()) {
            return false;
        }
        let (cmd, ctrl, shift) = (
            m.contains(Mods::Command),
            m.contains(Mods::Control),
            m.contains(Mods::Shift),
        );
        let key = event
            .charactersIgnoringModifiers()
            .map(|s| s.to_string().to_ascii_lowercase())
            .unwrap_or_default();
        let mut a = self.ivars().borrow_mut();
        let mut action = Action::None;
        let option = m.contains(Mods::Option);
        if !cmd && !a.marked.is_empty() {
            return false;
        }
        let chord = shortcut_key(
            event.keyCode(),
            &key,
            KeyModifiers {
                ctrl,
                alt: option,
                shift,
            },
            cmd,
        );
        let op = a.shortcuts.lookup(chord);
        if a.shortcut_editor(chord, event.isARepeat()) {
            self.setNeedsDisplay(true);
            return true;
        }
        if event.keyCode() == 53 && a.marked.is_empty() && a.escape() {
            self.update_drag_timer(&mut a);
        } else if a.overlay_active(matches!(event.keyCode(), 36 | 49 | 76), event.isARepeat()) {
            if a.grid_picker.is_some() {
                if cmd && key == "v" {
                    if let Some(s) = NSPasteboard::generalPasteboard()
                        .stringForType(unsafe { NSPasteboardTypeString })
                    {
                        a.paste(&s.to_string());
                    }
                    self.setNeedsDisplay(true);
                    return true;
                }
                if !cmd && !ctrl && !option {
                    if matches!(event.keyCode(), 51 | 117) {
                        a.write(b"\x08");
                        self.setNeedsDisplay(true);
                        return true;
                    }
                    if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() {
                        a.write(&key);
                        self.setNeedsDisplay(true);
                        return true;
                    }
                }
            }
            if cmd || ctrl || option {
                return !cmd;
            }
            let input = match event.keyCode() {
                48 => OverlayKey::Tab { reverse: shift },
                36 | 49 | 76 => OverlayKey::Activate,
                126 => OverlayKey::Scroll(1),
                125 => OverlayKey::Scroll(-1),
                116 => OverlayKey::Page(1),
                121 => OverlayKey::Page(-1),
                115 => OverlayKey::Home,
                119 => OverlayKey::End,
                _ => return true,
            };
            action = a.overlay_key(input, event.isARepeat());
        } else if a.rename.is_some() {
            if !a.marked.is_empty() {
                return false;
            }
            if cmd {
                match key.as_str() {
                    "a" => a.rename.as_mut().unwrap().selected = true,
                    "c" => self.copy(a.copy()),
                    "v" => {
                        if let Some(s) = NSPasteboard::generalPasteboard()
                            .stringForType(unsafe { NSPasteboardTypeString })
                        {
                            a.paste(&s.to_string());
                        }
                    }
                    _ => return false,
                }
            } else {
                if let Some(edit) = a.rename.as_mut()
                    && let Some(p) = edit.picker.as_mut()
                {
                    match event.keyCode() {
                        36 | 76 => edit.pick(None),
                        48 => p.category(shift),
                        123 => p.step(-1, 0),
                        124 => p.step(1, 0),
                        126 => p.step(0, -1),
                        125 => p.step(0, 1),
                        116 => p.page(true),
                        121 => p.page(false),
                        51 | 117 => p.input("\x08"),
                        _ => return false,
                    }
                    a.hover = Target::None;
                    self.setNeedsDisplay(true);
                    return true;
                }
                match event.keyCode() {
                    36 | 76 => a.finish_rename(true),
                    48 => a.rename.as_mut().unwrap().switch(),
                    51 | 117 => {
                        a.write(b"\x08");
                    }
                    _ => return false,
                }
            }
        } else if a.font.menu.is_some() && op != Some(shortcuts::SETTINGS) {
            if !a.marked.is_empty() {
                return false;
            }
            if cmd && key == "v" {
                if let Some(s) = NSPasteboard::generalPasteboard()
                    .stringForType(unsafe { NSPasteboardTypeString })
                {
                    a.paste(&s.to_string());
                }
            } else {
                match event.keyCode() {
                    36 | 76 => a.confirm_font(),
                    126 => a.step_font(-1),
                    125 => a.step_font(1),
                    51 | 117 => {
                        a.write(b"\x08");
                    }
                    _ => return false,
                }
            }
            self.setNeedsDisplay(true);
        } else if a.settings && op != Some(shortcuts::SETTINGS) {
            if a.editor.is_none() {
                return !cmd;
            }
            if cmd {
                match key.as_str() {
                    "a" => a.edit_color(crate::palette::Control::Hex, 0),
                    "c" => self.copy(a.copy()),
                    "v" => {
                        if let Some(s) = NSPasteboard::generalPasteboard()
                            .stringForType(unsafe { NSPasteboardTypeString })
                        {
                            a.paste(&s.to_string());
                        }
                    }
                    _ => return false,
                }
            } else {
                match event.keyCode() {
                    36 | 76 => a.edit_color(crate::palette::Control::Apply, 0),
                    48 => a.next_color_field(shift),
                    51 | 117 => {
                        a.write(b"\x08");
                    }
                    _ => {
                        a.write(key);
                    }
                }
            }
            self.setNeedsDisplay(true);
        } else if let Some(op) = op
            .filter(|op| !matches!(op, shortcuts::Op::Block(_)) || !a.tab().term.alternate_screen())
        {
            action = a.run_shortcut(op, event.isARepeat());
            self.update_drag_timer(&mut a);
        } else if cmd {
            return false;
        } else if a.filtering() && matches!(event.keyCode(), 115 | 116 | 119 | 121 | 123..=126) {
            a.navigate(match event.keyCode() {
                115 => 'H',
                119 => 'F',
                116 => 'P',
                121 => 'N',
                125 => 'B',
                126 => 'A',
                _ => ' ',
            });
        } else if shift
            && !ctrl
            && !option
            && matches!(event.keyCode(), 116 | 121)
            && !a.tab().term.alternate_screen()
        {
            let page = a.size().1 as i32;
            a.scroll(false, if event.keyCode() == 116 { page } else { -page });
        } else {
            let mods = KeyModifiers {
                shift,
                alt: option,
                ctrl,
            };
            let code = event.keyCode();
            let repaint = if let Some(special) = special_key(code) {
                if a.keypad_via_text(special, mods) {
                    return false;
                }
                a.send_key(special, mods)
            } else if code == 93 && !shift && !ctrl {
                // JIS の円記号キー。確定文字列や貼り付けの円記号は置換しない。
                a.write(if option { "¥" } else { "\\" })
            } else if (ctrl || option) && !matches!(code, 102 | 104) {
                let kitty = a.tab().term.disambiguate_keys();
                if option && !ctrl {
                    // デッドキーと通常モードの Option による記号入力は AppKit に任せる。
                    let text = event
                        .characters()
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    if text.is_empty() || (!kitty && !text.is_ascii()) {
                        return false;
                    }
                }
                let base = if kitty && shift {
                    event
                        .charactersByApplyingModifiers(Mods::empty())
                        .map(|s| s.to_string())
                } else {
                    None
                };
                let mut chars = base.as_deref().unwrap_or(&key).chars();
                let Some(mut ch) = chars.next() else {
                    return false;
                };
                if chars.next().is_some() || !(ch.is_ascii() || ch == '¥') {
                    return false;
                }
                if ch == '¥' {
                    ch = '\\';
                }
                if shift && !kitty {
                    ch = ch.to_ascii_uppercase();
                }
                a.send_key(TerminalKey::Character(ch), mods)
            } else {
                return false;
            };
            if !repaint {
                drop(a);
                cursor::refresh(self, false);
                return true;
            }
        }
        drop(a);
        self.act(action);
        true
    }
}

pub fn error(message: &str) {
    eprintln!("{message}");
}

pub(crate) fn spawn_window(dir: Option<std::path::PathBuf>) -> std::io::Result<u32> {
    use objc2_foundation::{NSTask, NSURL};

    let exe = NSURL::from_file_path(std::env::current_exe()?).ok_or_else(|| {
        std::io::Error::other(tr!(
            "アプリのパスを取得できません。",
            "Cannot find application path."
        ))
    })?;
    let task = NSTask::new();
    task.setExecutableURL(Some(&exe));
    if let Some(dir) = dir {
        let cwd = NSURL::from_directory_path(dir).ok_or_else(|| {
            std::io::Error::other(tr!(
                "作業フォルダを開けません。",
                "Cannot open the working directory."
            ))
        })?;
        task.setCurrentDirectoryURL(Some(&cwd));
        task.setArguments(Some(&NSArray::from_slice(&[
            ns_string!("--directory"),
            ns_string!("."),
        ])));
    } else {
        let flag = NSString::from_str(crate::session::CHILD_FLAG);
        task.setArguments(Some(&NSArray::from_slice(&[&*flag])));
    }
    task.launchAndReturnError()
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(task.processIdentifier() as u32)
}

thread_local! {
    // One window per process. Keep the content size throughout the full-screen transition.
    static WINDOWED_SIZE: std::cell::Cell<Option<NSSize>> = const { std::cell::Cell::new(None) };
    // runModal 中にもう一度終了を求められても、保存エラーの画面を重ねない。
    static SAVE_WARNING_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // applicationWillTerminate: の後は run から戻らないので、run の変数には持たせない。
    static LAUNCH_ENDPOINT: std::cell::Cell<Option<crate::window_launch::WindowEndpoint>> =
        const { std::cell::Cell::new(None) };
    static MCP_WINDOW: std::cell::Cell<Option<crate::mcp::WindowGuard>> =
        const { std::cell::Cell::new(None) };
}

#[path = "macos/main_menu.rs"]
mod main_menu;

pub fn update_main_menu(keys: &shortcuts::Shortcuts) {
    if let Some(mtm) = MainThreadMarker::new() {
        main_menu::install(&NSApplication::sharedApplication(mtm), mtm, keys);
    }
}

fn size_to_save(current: NSSize) -> NSSize {
    WINDOWED_SIZE.get().unwrap_or(current)
}

#[test]
fn full_screen_does_not_replace_the_windowed_size() {
    let windowed = NSSize::new(1000., 600.);
    let full = NSSize::new(1920., 1080.);
    assert_eq!(size_to_save(windowed), windowed);
    WINDOWED_SIZE.set(Some(windowed));
    assert_eq!(size_to_save(full), windowed);
    WINDOWED_SIZE.set(None);
    let resized = NSSize::new(900., 550.);
    assert_eq!(size_to_save(resized), resized);
}

/// ウィンドウの大きさと配置を保存し、全タブのシェルを終わらせる。
pub(crate) fn finish(app: &RefCell<App>, size: NSSize) {
    let Ok(mut app) = app.try_borrow_mut() else {
        return;
    };
    // シェルを待つ間に起動した Hayatty は、このウィンドウに頼らず自分で開く。
    LAUNCH_ENDPOINT.take();
    let size = size_to_save(size);
    let saved = crate::session::finish_window(
        &mut app,
        size.width.round() as i32,
        size.height.round() as i32,
    );
    // この後に AppKit がもう一度描いてもよいように、タブは残す。
    for tab in app.spaces.iter_mut().flat_map(|space| &mut space.tabs) {
        tab.share = None;
        tab.shell = None;
    }
    drop(app);
    crate::shell::wait_for_shutdown();
    MCP_WINDOW.take();
    if let Err(err) = saved {
        let message = crate::session::save_error(&err);
        error(&message);
        // ログアウトやシステム終了の途中で、もう一度ユーザーの応答を待たない。
        if let Some(mtm) = MainThreadMarker::new()
            && SessionEnd::requested().is_none()
            && !SAVE_WARNING_SHOWN.replace(true)
        {
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str(&message));
            alert.addButtonWithTitle(ns_string!("OK"));
            alert.runModal();
        }
    }
}

// Register a process-local fallback. Explicit app or system preferences take precedence.
fn register_key_repeat(defaults: &NSUserDefaults) {
    let values = NSDictionary::<NSString, AnyObject>::from_slices(
        &[ns_string!("ApplePressAndHoldEnabled")],
        &[&NSNumber::new_bool(false)],
    );
    // SAFETY: the dictionary contains an NSString key and a property-list boolean.
    unsafe { defaults.registerDefaults(&values) };
}

#[test]
fn key_repeat_uses_the_volatile_registration_domain() {
    let defaults = NSUserDefaults::new();
    register_key_repeat(&defaults);
    // SAFETY: Foundation exports this immutable domain name.
    let values = defaults.volatileDomainForName(unsafe { objc2_foundation::NSRegistrationDomain });
    let value = values
        .objectForKey(ns_string!("ApplePressAndHoldEnabled"))
        .unwrap();
    assert!(!value.downcast_ref::<NSNumber>().unwrap().boolValue());
}

pub fn run(launch: Launch, config: crate::preferences::StartupConfig) -> ExitCode {
    if !launch.transient() {
        crate::language::Choice::read(&config.doc).apply();
        let single = config.single_window();
        match crate::window_launch::register_or_forward(
            &launch.dir,
            single,
            open_forwarded_directory,
        ) {
            Ok(Some(endpoint)) => LAUNCH_ENDPOINT.set(Some(endpoint)),
            Ok(None) => return ExitCode::SUCCESS,
            Err(err) => {
                error(&tr_format!(
                    "ウィンドウを開けません: {err}",
                    "Cannot open window: {err}"
                ));
                return ExitCode::FAILURE;
            }
        }
    }
    // 既存のウィンドウに引き継ぐ起動では、書体を読み込まない。
    font_warmup::start(&config.doc);
    let mtm = MainThreadMarker::new().expect("AppKit needs the main thread");
    autoreleasepool(|_| {
        register_key_repeat(&NSUserDefaults::standardUserDefaults());
        // Cocoa looks up the command class by its name in Hayatty.sdef.
        HayattyScriptCommand::class();
        let ns = NSApplication::sharedApplication(mtm);

        ns.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        let (width, height) = crate::session::window_size().unwrap_or((1080, 660));
        let frame = rect(0, 0, width, height);
        // 保存したサイズで端末を先に開き、ウィンドウの生成中にシェルを起動する。
        MCP_WINDOW.set(crate::mcp::WindowGuard::register().ok());
        let mut app = App::new(width, height, Arc::new(wake), launch, config);
        app.set_caret(cursor::system_caret());
        // SAFETY: the view and window are main-thread objects retained throughout the run loop.
        let view = View::alloc(mtm).set_ivars(RefCell::new(app));
        let view: Retained<View> = unsafe { msg_send![super(view), initWithFrame:frame] };
        // 点滅するカーソルを重ねるため、ほかのビューと共有しないレイヤーを持たせる。
        view.setWantsLayer(true);
        VIEW.with(|slot| *slot.borrow_mut() = Some(view.clone()));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                Mask::Titled
                    | Mask::Closable
                    | Mask::Resizable
                    | Mask::Miniaturizable
                    | Mask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setColorSpace(Some(&window_color::space()));
        window.setTitle(&NSString::from_str(crate::window_title()));
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
        window.setContentMinSize(NSSize::new(580.0, 370.0));
        window.setContentView(Some(&view));
        // SAFETY: the owner implements mouseExited: and outlives its tracking area.
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                frame,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveInKeyWindow
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&tracking);
        view.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        window.setDelegate(Some(ProtocolObject::from_ref(&*view)));
        ns.setDelegate(Some(ProtocolObject::from_ref(&*view)));
        window.setAcceptsMouseMovedEvents(true);
        window.center();
        view.sync_display_scale();
        window.makeFirstResponder(Some(&view));
        window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        ns.activateIgnoringOtherApps(true);
        // 起動時だけ、届いている端末内容を AppKit の起動完了前に描く。
        // flush は drawRect: に再入するため、先に App の借用を解く。
        let paint = || {
            let ready = view.ivars().borrow_mut().prepare_first_frame();
            if ready {
                #[link(name = "QuartzCore", kind = "framework")]
                unsafe extern "C" {}
                // SAFETY: +[CATransaction flush] takes no arguments and returns void.
                unsafe {
                    let _: () = msg_send![objc2::class!(CATransaction), flush];
                }
            }
            ready
        };
        let painted = paint();
        // メニューは描画に使わない。イベントを受け取る前にそろえばよいので、描いた後で作る。
        main_menu::install(&ns, mtm, &view.ivars().borrow().shortcuts);
        // メニューを作る間に届いた出力も、起動完了を待たずに描く。
        if !painted {
            paint();
        }
        #[cfg(feature = "measure-ui")]
        crate::measure::drive(|key| {
            DispatchQueue::main().exec_async(move || VIEW.with_borrow(|slot| {
                let Some(view) = slot else { return };
                if let Some(c) = key {
                    let text = NSString::from_str(&char::from(c).to_string());
                    // SAFETY: the input client receives an NSString on the main queue.
                    unsafe { view.insertText_replacementRange(&text, NSRange::new(0, 0)) };
                } else {
                    let ns = NSApplication::sharedApplication(view.mtm());
                    ns.stop(None);
                    // Leave nextEvent even if there is no mouse or keyboard activity.
                    if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                        objc2_app_kit::NSEventType::ApplicationDefined, NSPoint::new(0., 0.),
                        Mods::empty(), 0., 0, None, 0, 0, 0,
                    ) {
                        ns.postEvent_atStart(&event, false);
                    }
                }
            }));
        });
        ns.run();
        ns.setDelegate(None);
        window.setDelegate(None);
        #[cfg(feature = "measure-ui")]
        crate::measure::offscreen(&mut view.ivars().borrow_mut());
        VIEW.with(|slot| slot.borrow_mut().take());
        finish(view.ivars(), view.bounds().size);
    });
    ExitCode::SUCCESS
}

#[cfg(feature = "measure-ui")]
pub fn process_start_ns() -> Option<u128> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: check the returned length before reading the process creation time.
    unsafe {
        if libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return None;
        }
        let info = info.assume_init();
        Some(info.pbi_start_tvsec as u128 * 1_000_000_000 + info.pbi_start_tvusec as u128 * 1_000)
    }
}

#[cfg(feature = "measure-ui")]
pub fn usage() -> Option<(f64, u64)> {
    // SAFETY: the two calls write into their respective native result structures.
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        let mut cpu = std::mem::MaybeUninit::<libc::rusage>::uninit();
        if libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V0,
            info.as_mut_ptr().cast(),
        ) != 0
            || libc::getrusage(libc::RUSAGE_SELF, cpu.as_mut_ptr()) != 0
        {
            return None;
        }
        let cpu = cpu.assume_init();
        let ms = |t: libc::timeval| t.tv_sec as f64 * 1000. + t.tv_usec as f64 / 1000.;
        Some((
            ms(cpu.ru_utime) + ms(cpu.ru_stime),
            info.assume_init().ri_interrupt_wkups,
        ))
    }
}

#[cfg(feature = "measure-ui")]
pub fn draw_samples(app: &App) -> (std::time::Duration, Vec<std::time::Duration>) {
    with_bitmap((app.width, app.height), |cg| {
        crate::measure::timed(|| {
            autoreleasepool(|_| {
                paint::draw(app, &mut AppKitSurface::new(&app.font, 1.));
                CGContext::flush(Some(cg));
            })
        })
    })
}

#[cfg(any(test, feature = "measure-ui"))]
fn move_pane_pixels<T: Copy>(
    pixels: &mut [T],
    width: usize,
    scale: usize,
    source: NSRect,
    delta: NSSize,
) {
    let x = source.origin.x as usize * scale;
    let y = source.origin.y as usize * scale;
    let h = source.size.height as usize * scale;
    let dy = delta.height as isize * scale as isize;
    for i in 0..h {
        let row = y + if dy > 0 { h - 1 - i } else { i };
        let start = row * width + x;
        let target = row.checked_add_signed(dy).unwrap() * width + x;
        pixels.copy_within(start..start + source.size.width as usize * scale, target);
    }
}

/// Paint updates into a bitmap that stands for the view.
#[cfg(feature = "measure-ui")]
pub fn draw_updates<R>(
    app: &mut App,
    run: impl FnOnce(&mut App, &mut dyn FnMut(&mut App) -> Option<usize>) -> R,
) -> R {
    let fonts = FontSet::current(&app.font);
    let mut damage = MacDamage::default();
    let size = (app.width, app.height);
    with_bitmap(size, |cg| {
        run(app, &mut |app| {
            autoreleasepool(|_| {
                let bands = OutputBands::with_scroll(app, &damage, 1., &fonts, |source, delta| {
                    CGContext::flush(Some(cg));
                    let data = objc2_core_graphics::CGBitmapContextGetData(Some(cg));
                    if data.is_null() || size != (app.width, app.height) {
                        return false;
                    }
                    // SAFETY: with_bitmap owns a tightly packed four-byte bitmap.
                    // Flush before borrowing its pixels, and release them before drawing.
                    let width = app.width as usize;
                    let pixels = unsafe {
                        std::slice::from_raw_parts_mut(
                            data.cast::<u32>(),
                            width * app.height as usize,
                        )
                    };
                    move_pane_pixels(pixels, width, 1, source, delta);
                    true
                });
                let mut canvas = AppKitSurface::new(&app.font, 1.);
                canvas.reach = damage.lend(bands.as_ref());
                match &bands {
                    Some(bands) => bands.draw(app, &mut canvas),
                    None => paint::draw(app, &mut canvas),
                }
                let reach = std::mem::take(&mut canvas.reach);
                drop(canvas);
                CGContext::flush(Some(cg));
                // Ink beyond the next row makes drawRect paint the window again.
                let near = damage.presented(app, 1., bands.as_ref(), reach);
                bands
                    .filter(|_| near)
                    .map(|bands| bands.rows().iter().map(|rows| rows.len()).sum())
            })
        })
    })
}

#[cfg(feature = "measure-ui")]
fn with_bitmap<R>((width, height): (i32, i32), draw: impl FnOnce(&CGContext) -> R) -> R {
    use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace};
    let (w, h) = (width as usize, height as usize);
    let space = CGColorSpace::new_device_rgb().unwrap();
    // SAFETY: Core Graphics owns the 32-bit RGB buffer with one skipped byte per pixel.
    let cg =
        unsafe { CGBitmapContextCreate(std::ptr::null_mut(), w, h, 8, w * 4, Some(&space), 5) }
            .unwrap();
    CGContext::translate_ctm(Some(&cg), 0.0, h as f64);
    CGContext::scale_ctm(Some(&cg), 1.0, -1.0);
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    let result = draw(&cg);
    NSGraphicsContext::restoreGraphicsState_class();
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{CGBitmapContextCreate, CGBitmapContextGetData, CGColorSpace};

    #[test]
    fn option_moves_and_plain_command_brackets_still_switch() {
        fn bracket_shortcut(a: &mut App, previous: bool, mods: KeyModifiers) {
            let key = shortcut_key(0, if previous { "[" } else { "]" }, mods, true);
            a.run_shortcut(a.shortcuts.lookup(key).unwrap(), false);
        }
        let mut a = crate::app::tests::app();
        let tab = KeyModifiers {
            ctrl: false,
            shift: true,
            alt: true,
        };
        let workspace = KeyModifiers {
            ctrl: true,
            shift: false,
            alt: true,
        };
        bracket_shortcut(&mut a, true, tab);
        assert_eq!((a.workspace().active, a.tab().id), (0, 2));
        bracket_shortcut(&mut a, false, tab);
        assert_eq!((a.workspace().active, a.tab().id), (1, 2));
        bracket_shortcut(&mut a, true, KeyModifiers { alt: false, ..tab });
        assert_eq!(a.tab().id, 1);
        bracket_shortcut(&mut a, false, workspace);
        assert_eq!((a.current, a.workspace().id), (1, 1));
        bracket_shortcut(
            &mut a,
            true,
            KeyModifiers {
                alt: false,
                ..workspace
            },
        );
        assert_eq!(a.workspace().id, 2);
    }

    #[test]
    fn finder_drop_decodes_local_urls_once_and_rejects_mixed_items() {
        let item =
            |url: &str| {
                let item = NSPasteboardItem::new();
                assert!(item.setString_forType(&NSString::from_str(url), unsafe {
                    NSPasteboardTypeFileURL
                }));
                item
            };
        let image = item("file:///tmp/%E7%8C%AB%20%23%2520.png");
        let folder = item("file://localhost/tmp/Work/");
        assert_eq!(
            dropped_paths(&NSArray::from_slice(&[&*image, &*folder])),
            DroppedPaths::read(2, |i| Some(["/tmp/猫 #%20.png", "/tmp/Work"][i].into()))
        );
        for invalid in [
            "https://example.com/test",
            "file://remote/tmp/x",
            "file:///tmp/a%0Ab",
        ] {
            assert!(dropped_paths(&NSArray::from_slice(&[&*image, &*item(invalid)])).is_none());
        }
        let text = NSPasteboardItem::new();
        assert!(text.setString_forType(ns_string!("/tmp/example"), unsafe {
            NSPasteboardTypeString
        }));
        assert!(dropped_paths(&NSArray::from_slice(&[&*text])).is_none());
    }

    #[test]
    fn mac_key_codes_cover_functions_keypad_and_editing_but_leave_ime_keys_alone() {
        for (i, code) in [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111]
            .into_iter()
            .enumerate()
        {
            assert!(
                matches!(special_key(code), Some(TerminalKey::Function(n)) if n == i as u8 + 1)
            );
        }
        assert!(matches!(special_key(123), Some(TerminalKey::Cursor('D'))));
        assert!(matches!(special_key(114), Some(TerminalKey::Insert)));
        assert!(matches!(special_key(117), Some(TerminalKey::Delete)));
        assert!(matches!(special_key(36), Some(TerminalKey::Enter)));
        assert!(matches!(special_key(76), Some(TerminalKey::Keypad(b'\r'))));
        for code in [0, 93, 102, 104] {
            assert!(special_key(code).is_none());
        }
    }

    #[test]
    fn wide_runs_fall_back_before_drawing_any_cells() {
        autoreleasepool(|_| {
            let space = CGColorSpace::new_device_gray().unwrap();
            // SAFETY: Core Graphics owns the grayscale buffer, with 128 bytes per row.
            let cg = unsafe {
                CGBitmapContextCreate(std::ptr::null_mut(), 128, 32, 8, 128, Some(&space), 0)
            }
            .unwrap();
            CGContext::translate_ctm(Some(&cg), 0.0, 32.0);
            CGContext::scale_ctm(Some(&cg), 1.0, -1.0);
            let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&graphics));
            rgb(0).setFill();
            NSBezierPath::fillRect(rect(0, 0, 128, 32));
            let blank = || {
                CGContext::flush(Some(&cg));
                let data = CGBitmapContextGetData(Some(&cg));
                assert!(!data.is_null());
                // SAFETY: the buffer is read only while drawing is paused.
                unsafe { std::slice::from_raw_parts(data.cast::<u8>(), 128 * 32) }
                    .iter()
                    .all(|&pixel| pixel == 0)
            };
            let face = NSFont::fontWithName_size(ns_string!("Menlo"), 16.0).unwrap();
            let config = "[terminal-font-codepoint-map]\n'U+672C' = 'HiraginoSans-W3'";
            let symbols = crate::symbol_fonts::SymbolFonts::from_config(&config.parse().unwrap());
            let mut pass = GlyphPass::current().unwrap();
            let mut draw = |s: &str| {
                with_glyphs(&face, &symbols, s, |font, glyphs| {
                    draw_glyphs(
                        font,
                        &mut pass,
                        NSPoint::new(0., 21.),
                        20,
                        &rgb(0xffffff).CGColor(),
                        glyphs,
                    );
                })
            };
            assert!(!draw("日本")); // Explicit mapping on the second glyph.
            assert!(!draw("A日")); // Partial coverage must not replace the first glyph.
            assert!(!draw("日𠮷"));
            assert!(!draw(&"日".repeat(paint::MAX_RUN + 1)));
            assert!(blank());
            assert!(draw("東京"));
            assert!(!blank());
            // A decoration drawn between Core Text runs lands at exactly the
            // same pixels as a fill in the original AppKit coordinates.
            rgb(0).setFill();
            pass.fill_rect(0, 0, 128, 32);
            assert!(blank());
            rgb(0xffffff).setFill();
            pass.fill_rect(4, 3, 24, 2);
            assert!(!blank());
            pass.finish();
            rgb(0).setFill();
            pass.fill_rect(4, 3, 24, 2);
            assert!(blank());
            NSGraphicsContext::restoreGraphicsState_class();
        });
    }

    pub(super) fn test_fonts() -> Rc<FontSet> {
        fonts_at(13, 13.)
    }

    // アプリと同じく、cell の大きさの行に基線を置く。size は字形だけの大きさ。
    fn sized_fonts(cell: i32, size: i32) -> Rc<FontSet> {
        let mut settings = crate::preferences::Fonts::defaults();
        settings.terminal_size = cell;
        let face = NSFont::fontWithName_size(ns_string!("Menlo"), f64::from(cell)).unwrap();
        let height = f64::from(settings.line_height());
        fonts_at(size, (height + face.ascender() + face.descender()) / 2.)
    }

    fn fonts_at(size: i32, baseline: f64) -> Rc<FontSet> {
        // FontManager is main-thread-only. Use explicit faces for this bitmap test.
        let face = NSFont::fontWithName_size(ns_string!("Menlo"), f64::from(size)).unwrap();
        let bold = NSFont::fontWithName_size(ns_string!("Menlo-Bold"), f64::from(size)).unwrap();
        let layout = NSLayoutManager::new();
        Rc::new(FontSet {
            names: Default::default(),
            sizes: [size; 2],
            bundled: false,
            fonts: std::array::from_fn(|i| {
                if i == Font::Bold as usize {
                    bold.clone()
                } else {
                    face.clone()
                }
            }),
            japanese: None,
            terminal_offsets: [&face, &bold, &face, &bold]
                .map(|font| baseline - layout.defaultBaselineOffsetForFont(font)),
            baseline,
            ascii: Default::default(),
            wide_ink: Default::default(),
            clusters: Default::default(),
            italics: Default::default(),
            measures: Default::default(),
            mark: OnceCell::new(),
        })
    }

    // 画面外の画像へ描く。画像の倍率は変換行列にある。
    pub(super) fn surface<'a>(
        settings: &'a crate::preferences::Fonts,
        fonts: &Rc<FontSet>,
    ) -> AppKitSurface<'a> {
        let graphics = NSGraphicsContext::currentContext().unwrap();
        let scale = CGContext::ctm(Some(&graphics.CGContext())).a;
        AppKitSurface::with_fonts(settings, fonts.clone(), scale as f32)
    }

    pub(super) fn bitmap(w: usize, h: usize, scale: usize, draw: impl FnOnce()) -> Vec<[u8; 3]> {
        scaled_bitmap(w, h, scale as f64, draw)
    }

    fn scaled_bitmap(w: usize, h: usize, scale: f64, draw: impl FnOnce()) -> Vec<[u8; 3]> {
        bitmap_bytes(w, h, scale, false, draw)
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, _]| [r, g, b])
            .collect()
    }

    // deep なら、広色域の画面で使われる 16 ビット浮動小数の Display P3 に描く。
    pub(super) fn bitmap_bytes(
        w: usize,
        h: usize,
        scale: f64,
        deep: bool,
        draw: impl FnOnce(),
    ) -> Vec<u8> {
        use objc2_core_graphics::{
            CGImageAlphaInfo, CGImageByteOrderInfo, CGImageComponentInfo, kCGColorSpaceDisplayP3,
        };
        let format = if deep {
            // SAFETY: Core Graphics が公開する定数。
            let name = unsafe { kCGColorSpaceDisplayP3 };
            let info = CGImageAlphaInfo::PremultipliedLast.0
                | CGImageComponentInfo::Float.0
                | CGImageByteOrderInfo::Order16Little.0;
            (CGColorSpace::with_name(Some(name)), 16, info)
        } else {
            let info = CGImageAlphaInfo::NoneSkipLast.0;
            (CGColorSpace::new_device_rgb(), 8, info)
        };
        let mut bytes = bytes_in(format, w, h, scale, draw);
        if !deep {
            // 4 バイト目は画素に使われず、何が入るかは決まっていない。
            bytes.iter_mut().skip(3).step_by(4).for_each(|b| *b = 0);
        }
        bytes
    }

    // ウィンドウと同じ、8 ビットの sRGB に描く。
    pub(super) fn window_bytes(w: usize, h: usize, scale: f64, draw: impl FnOnce()) -> Vec<u8> {
        use objc2_core_graphics::{CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB};
        // SAFETY: Core Graphics が公開する定数。
        let name = unsafe { kCGColorSpaceSRGB };
        let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
        let format = (CGColorSpace::with_name(Some(name)), 8, info);
        bytes_in(format, w, h, scale, draw)
    }

    fn bytes_in(
        (space, bits, info): (Option<CFRetained<CGColorSpace>>, usize, u32),
        w: usize,
        h: usize,
        scale: f64,
        draw: impl FnOnce(),
    ) -> Vec<u8> {
        let stride = w * bits / 2;
        // SAFETY: Core Graphics allocates the surface with this row stride.
        let cg = unsafe {
            CGBitmapContextCreate(
                std::ptr::null_mut(),
                w,
                h,
                bits,
                stride,
                space.as_deref(),
                info,
            )
        }
        .unwrap();
        CGContext::translate_ctm(Some(&cg), 0., h as f64);
        CGContext::scale_ctm(Some(&cg), scale, -scale);
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        draw();
        CGContext::flush(Some(&cg));
        let data = CGBitmapContextGetData(Some(&cg));
        assert!(!data.is_null());
        // SAFETY: the owned bitmap stays live while we copy its pixels.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), stride * h) }.to_vec();
        NSGraphicsContext::restoreGraphicsState_class();
        bytes
    }

    #[test]
    fn images_are_copied_pixel_for_pixel_at_every_scale() {
        use crate::images::tests::{placeholders, transmit};
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let mut a = crate::app::tests::app();
                a.set_display_scale(scale as f32);
                let (cw, lh) = (a.font.cell_width(), a.font.line_height());
                let left = ((a.left() + PAD + 5 * cw) * scale) as usize;
                let top = ((TOP + 2 * lh) * scale) as usize;
                let (width, height) = ((a.width * scale) as usize, (a.height * scale) as usize);
                let draw = |a: &App, partial: bool| {
                    bitmap(width, height, scale as usize, || {
                        let mut c = surface(&a.font, &fonts);
                        c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                        let rows = 0..a.tab().term.rows();
                        if partial {
                            for row in rows {
                                paint::terminal_rows(a, &mut c, row..row + 1);
                            }
                        } else {
                            paint::terminal_rows(a, &mut c, rows);
                        }
                    })
                };
                let term = &mut a.tab_mut().term;
                term.feed(b"\x1b[?25l\x1b[2;1Habove\x1b[3;1Hleft\x1b[3;10Hright\x1b[6;6Hbelow");
                let plain = draw(&a, false);
                let [_, r, g, b] = a.colors().base.to_be_bytes();
                let (w, h) = ((4 * cw * scale) as usize, (3 * lh * scale) as usize);
                a.tab_mut().term.feed(b"\x1b[3;6H");
                a.tab_mut().term.feed(placeholders(1, 4, 3).as_bytes());
                for solid in [255, 0] {
                    // 枠とちょうど同じ大きさ。隣り合う画素の色も濃さも変える。
                    let color = |i: usize| {
                        let i = i as u32;
                        [
                            i as u8,
                            (i / 256) as u8,
                            (i * 7) as u8,
                            solid | (i * 5) as u8,
                        ]
                    };
                    let data: Vec<_> = (0..w * h).flat_map(color).collect();
                    let image = transmit(&format!("i=1,c=4,r=3,f=32,s={w},v={h}"), &data);
                    a.tab_mut().term.feed(&image);
                    let full = draw(&a, false);
                    assert!(full == draw(&a, true), "{scale} {solid}");
                    for (i, (got, before)) in full.iter().zip(&plain).enumerate() {
                        let (x, y) = (i % width, i / width);
                        let at = format!("倍率 {scale}、濃さ {solid}: {x},{y}");
                        if !(left..left + w).contains(&x) || !(top..top + h).contains(&y) {
                            assert_eq!(got, before, "{at}");
                            continue;
                        }
                        let [ir, ig, ib, alpha] = color((y - top) * w + x - left);
                        let blend = |over: u8, under: u8| {
                            let alpha = u32::from(alpha);
                            (u32::from(over) * alpha + u32::from(under) * (255 - alpha)) / 255
                        };
                        let want = [blend(ir, r), blend(ig, g), blend(ib, b)];
                        assert!(
                            got.iter()
                                .zip(want)
                                .all(|(&a, b)| u32::from(a).abs_diff(b) <= 2),
                            "{at} {got:?} {want:?}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn only_image_types_on_the_pasteboard_count_as_an_image() {
        // 利用者のペーストボードには触れず、この試験だけのものを使う。
        let board = NSPasteboard::pasteboardWithUniqueName();
        assert!(!offers_image(&board));
        for kind in unsafe { [NSPasteboardTypePNG, NSPasteboardTypeTIFF] } {
            board.clearContents();
            assert!(board.setData_forType(Some(&NSData::with_bytes(b"x")), kind));
            assert!(offers_image(&board));
        }
        board.clearContents();
        let text = ns_string!("text");
        assert!(board.setString_forType(text, unsafe { NSPasteboardTypeString }));
        assert!(!offers_image(&board));
        // SAFETY: 引数のない、NSPasteboard の公開メソッド。
        let () = unsafe { msg_send![&board, releaseGlobally] };
    }

    #[test]
    fn command_guides_match_full_paint() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            crate::app::tests::check_command_views(|a| {
                for scale in [1, 2] {
                    let w = a.width as usize * scale;
                    let h = a.height as usize * scale;
                    let pixels = |partial| {
                        bitmap(w, h, scale, || {
                            let mut c = surface(&a.font, &fonts);
                            c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                            let rows = 0..a.tab().term.rows();
                            if partial {
                                for row in rows {
                                    paint::terminal_rows(a, &mut c, row..row + 1);
                                }
                            } else {
                                paint::terminal_rows(a, &mut c, rows);
                            }
                        })
                    };
                    let full = pixels(false);
                    paint::assert_solid_command_lines(a, &full, scale as f32);
                    assert!(pixels(true) == full, "scale {scale}");
                }
            });
        });
    }

    #[test]
    fn narrow_runs_match_appkit_cells_and_preserve_fallback() {
        autoreleasepool(|_| {
            let mut a = crate::app::tests::app();
            let fonts = test_fonts();
            for line in [
                "café déjà größer señal",
                "Καλημέρα κόσμε",
                "Привет, мир!",
                "● ✓ → … • ❯",
                "ø ←┌ é\u{301} e\u{301} ⇓ ✓\u{fe0e} ✈\u{fe0f} \u{378}▞⣿",
            ] {
                let t = &mut a.tab_mut().term;
                t.feed(b"\x1b[2J\x1b[H");
                for sgr in ["0", "1", "3", "1;3", "32;44", "1;34", "4;35"] {
                    t.feed(format!("\x1b[{sgr}m{line}\x1b[0m\r\n").as_bytes());
                }
                t.feed(b"\x1b[10;71H\xc3\xa9\xce\xa9");
                a.selection = Some(crate::app::Selection::Drag((4, 3), (5, 8)));
                for scale in [1, 2] {
                    let render = |individual| {
                        bitmap(1000 * scale, 320 * scale, scale, || {
                            let mut c = surface(&a.font, &fonts);
                            c.immediate = individual;
                            c.rect(0, 0, 1000, 320, 0, a.colors().base);
                            paint::terminal_rows(&a, &mut c, 0..10);
                        })
                    };
                    let grouped = render(false);
                    let single = render(true);
                    let diff = grouped
                        .iter()
                        .zip(&single)
                        .position(|(p, q)| p != q)
                        .map(|i| (i % (1000 * scale), i / (1000 * scale)));
                    assert_eq!(diff, None, "scale {scale}, {line:?}");
                }
            }
        });
    }

    #[test]
    fn ordinary_progress_only_redraws_the_last_rows_at_the_display_deadline() {
        use crate::output_frames::OutputFrames;
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        a.width = 1600;
        a.height = 1000;
        let fonts = test_fonts();
        for scale in [1., 2.] {
            a.tab_mut().term = hayatty_vt::Terminal::new(120, 40, Default::default());
            a.tab_mut().term.feed("log\r\n".repeat(39).as_bytes());
            let mut frames = OutputFrames::default();
            let mut damage = MacDamage::default();
            let rows = |a: &App, damage: &MacDamage| {
                OutputBands::new(a, damage, scale, &fonts).unwrap().rows()
            };
            let start = Instant::now();
            let interval = Duration::from_millis(16);
            for i in 0..100 {
                assert!(damage.presented(&mut a, scale, None, vec![]));
                let now = start + Duration::from_millis(i * 100);
                a.tab_mut().term.feed(format!("\r{i:02}").as_bytes());
                assert!(frames.request(now, false, false, |_| panic!()));
                assert_eq!(rows(&a, &damage), one(39..40));
                frames.painting(now, interval, true);
            }
            assert!(damage.presented(&mut a, scale, None, vec![]));
            let now = start + Duration::from_millis(9900);
            a.tab_mut().term.feed(b"\r00");
            assert!(!frames.request(now, false, false, |delay| delay == interval));
            a.tab_mut().term.feed(b"\x1b[30;1Hmore");
            assert!(!frames.request(now, false, false, |_| panic!()));
            assert!(frames.request(now + interval, true, false, |_| panic!()));
            assert_eq!(rows(&a, &damage), [29..30, 39..40]);
            a.tab_mut().term.feed(b"\x1b[40;1H\r\n");
            assert_eq!(rows(&a, &damage), one(0..40));
        }
    }

    #[test]
    fn tab_headers_and_echo_match_full_paint() {
        use crate::{
            app::tests::{app, connect_output},
            shell::Output,
        };
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let mut a = app();
                let fg = connect_output(a.tab_mut());
                let bg = connect_output(&mut a.spaces[0].tabs[0]);
                a.hover = Target::Close(0);
                let mut screen = Screen::new(&mut a, &fonts, scale);
                for (text, input) in [
                    ("\x1b]9;4;1;100\x07", false),
                    ("\x1b]9;4;1;5\x07", true),
                    ("\x1b]9;4;0\x07", false),
                    ("\x1b]2;東京\x07", true),
                ] {
                    bg.send(Output::from_bytes(text.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                    if input {
                        fg.send(Output::from_bytes(b"x")).unwrap();
                        assert!(a.handle_wake());
                    }
                    assert_eq!(a.headers.ranges().count(), 1);
                    let painted = screen.update(&mut a, &format!("scale {scale}, {text:?}"));
                    assert_eq!(painted.unwrap().is_empty(), !input);
                }
            }
        });
    }

    #[test]
    fn pointer_moves_match_full_paint() {
        use crate::{
            app::tests::{app, connect_output},
            shell::Output,
        };
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let mut a = app();
                let tx = connect_output(a.tab_mut());
                let text = "see https://example.invalid/one\r\nplain\r\n".repeat(4);
                tx.send(Output::from_bytes(text.as_bytes())).unwrap();
                assert!(a.handle_wake());
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let x = a.left() + PAD + 6 * a.font.cell_width();
                let y = |row: i32| TOP + row * a.font.line_height() + 1;
                let rows = [y(0), y(2), y(3)];
                for (step, (target, x, y)) in [
                    (Target::Screen, x, rows[0]),
                    (Target::Screen, x, rows[1]),
                    (Target::Screen, x, rows[2]),
                    (Target::Tab(0), 0, 0),
                    (Target::Settings, 0, 0),
                    (Target::GridSize, 0, 0),
                    (Target::None, 0, 0),
                ]
                .into_iter()
                .enumerate()
                {
                    assert!(a.update_hover(target, x, y));
                    let painted = screen.update(&mut a, &format!("scale {scale}, step {step}"));
                    assert!(painted.is_some(), "scale {scale}, step {step}");
                }
            }
        });
    }

    // 末尾の、はみ出さない行は省かれることがある。
    fn same_reach(a: &[Reach], b: &[Reach]) -> bool {
        let at = |rows: &[Reach], i| rows.get(i).copied().unwrap_or_default();
        (0..a.len().max(b.len())).all(|i| at(a, i) == at(b, i))
    }

    // 続いた行のまとまりが 1 つだけ。
    fn one(rows: Range<usize>) -> Vec<Range<usize>> {
        [rows].into()
    }

    // 画面外の画像を窓に見立て、無効にした範囲だけを前の絵に描き重ねる。
    struct Screen {
        fonts: Rc<FontSet>,
        scale: usize,
        damage: MacDamage,
        pixels: Vec<[u8; 3]>,
    }

    impl Screen {
        fn new(a: &mut App, fonts: &Rc<FontSet>, scale: usize) -> Self {
            let mut screen = Self {
                fonts: fonts.clone(),
                scale,
                damage: MacDamage::default(),
                pixels: vec![],
            };
            assert_eq!(screen.update(a, "first"), None);
            screen
        }

        fn paint(
            &self,
            a: &App,
            reach: Vec<Reach>,
            bands: Option<&OutputBands>,
        ) -> (Vec<[u8; 3]>, Vec<Reach>) {
            let mut drawn = vec![];
            let (w, h) = (
                a.width as usize * self.scale,
                a.height as usize * self.scale,
            );
            let image = bitmap(w, h, self.scale, || {
                let mut c = surface(&a.font, &self.fonts);
                c.reach = reach;
                match bands {
                    Some(bands) => bands.draw(a, &mut c),
                    None => paint::draw(a, &mut c),
                }
                drawn = std::mem::take(&mut c.reach);
            });
            (image, drawn)
        }

        // 前回から変わった行。全体を描くなら None。
        fn changed(&self, a: &App) -> Option<Vec<Range<usize>>> {
            let mut rows = vec![];
            self.damage
                .changes(a, self.scale as f32, |run| rows.push(run))?;
            Some(rows)
        }

        // 描いた行を返す。全体を描いたら None。画素も記録も全面描画と同じになることを確かめる。
        fn update(&mut self, a: &mut App, label: &str) -> Option<Vec<Range<usize>>> {
            self.update_with_scroll(a, label, true)
        }

        fn update_with_scroll(
            &mut self,
            a: &mut App,
            label: &str,
            success: bool,
        ) -> Option<Vec<Range<usize>>> {
            let scale = self.scale;
            let bands = OutputBands::with_scroll(
                a,
                &self.damage,
                scale as f32,
                &self.fonts,
                |source, delta| {
                    if !success {
                        return false;
                    }
                    let width = a.width as usize * scale;
                    move_pane_pixels(&mut self.pixels, width, scale, source, delta);
                    true
                },
            );
            let lent = self.damage.lend(bands.as_ref());
            let (image, reach) = self.paint(a, lent, bands.as_ref());
            if let Some(bands) = &bands {
                let width = a.width as usize * scale;
                for area in bands.regions(a) {
                    let x = area.origin.x as usize * scale;
                    let y = area.origin.y as usize * scale;
                    for row in y..y + area.size.height as usize * scale {
                        let start = row * width + x;
                        let line = start..start + area.size.width as usize * scale;
                        self.pixels[line.clone()].copy_from_slice(&image[line]);
                    }
                }
                let (whole, fresh) = self.paint(a, vec![], None);
                assert!(self.pixels == whole, "{label}");
                // 描かなかった行の記録も、全体を描き直したときと同じになる。
                assert!(same_reach(&reach, &fresh), "{label}");
            } else {
                self.pixels = image;
            }
            let near = self
                .damage
                .presented(a, scale as f32, bands.as_ref(), reach);
            assert!(near, "{label}");
            bands.map(|bands| bands.rows())
        }
    }

    #[test]
    fn pane_scroll_matches_full_paint() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let mut screen: Option<Screen> = None;
                crate::app::panes::tests::exercise_pane_scroll(
                    scale as f32,
                    |a, label, success| {
                        if let Some(screen) = &mut screen {
                            screen
                                .update_with_scroll(a, label, success)
                                .map(|rows| rows.iter().map(Range::len).sum())
                        } else {
                            screen = Some(Screen::new(a, &fonts, scale));
                            None
                        }
                    },
                );
            }
        });
    }

    #[test]
    fn split_overlays_match_full_paint() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            let mut screen: Option<Screen> = None;
            crate::app::panes::tests::exercise_pane_damage(|a, label| {
                if let Some(screen) = &mut screen {
                    let parts = a.pane_changes(&screen.damage.output);
                    assert_eq!(
                        screen.update(a, label).is_some(),
                        parts.is_some(),
                        "{label}"
                    );
                    parts
                } else {
                    screen = Some(Screen::new(a, &fonts, 1));
                    None
                }
            });
        });
    }

    #[test]
    fn output_replays_damage_and_cursor_over_the_previous_frame() {
        autoreleasepool(|_| {
            let mut a = crate::app::tests::app();
            let _tx = crate::app::tests::connect_output(a.tab_mut());
            let fonts = test_fonts();
            // While the cursor blinks, the text is painted without it.
            for (scale, omit) in [(1, false), (2, false), (1, true), (2, true)] {
                a.omit_cursor = omit;
                a.tab_mut().term.feed(
                    "\x1b[2J\x1b[H日\x1b[3;1Hgjy_│\x1b[4;1HOLD\x1b[5;1HABC語\x1b[7;1H".as_bytes(),
                );
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let long_run = format!("\x1b[4;1H\x1b[1m{}", "日本語".repeat(11));
                for bytes in [
                    "\x1b[4;1H\x1b[1;4;9;44mQgj\x1b[0m\x1b[6;1H",
                    "\x1b[4;1H\x1b[3mf\x1b[1mjj\x1b[0;44mX\x1b[0m",
                    "\x1b[4;1H\x1b[3m東京\x1b[0m┌─┐",
                    "\x1b[4;1Hか\u{3099}ハ\u{309a}日本語",
                    "\x1b[5;1HX",
                    long_run.as_str(),
                    "東京\x1b[0m",
                    "\x1b[4;1H\x1b[K",
                    "\x1b[5;1H",
                    "\x1b[12;1Hclock",
                    "\r00:01\n\x1b[2;1Hnew\x1b[12;1H",
                    "\x1b[20;1Hlast",
                    "\x1b[20;1H\x1b[K",
                    "\x1b[6;1H· ⏺ ⎿ ━━ ✻ ｶﾞ \u{e0b0}\u{e0b2}\u{e0af}",
                    "\x1b[7;1H\x1b[3mgj·",
                    "\r\x1b[1mW\x1b[0m",
                    "\x1b[6;1H\x1b[K😀e\u{301}👨\u{200d}💻 ✔\u{fe0f}",
                    "\x1b[7;1H",
                    "😀",
                    "\x1b[6;1H\x1b[K",
                    "\x1b[7;1H\x1b[K",
                ] {
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let painted = screen.update(&mut a, &format!("scale {scale}, {bytes:?}"));
                    assert!(painted.is_some(), "{bytes:?}");
                }
            }
        });
    }

    #[test]
    fn stacked_marks_are_cut_before_rows_that_are_not_repainted() {
        // 上下とも、行の高さより遠くまで重なる結合文字。
        let tall = format!("Z{}", "\u{30d}\u{329}".repeat(8));
        autoreleasepool(|_| {
            // 大きな書体では、行の半分より先頭行の上の余白のほうが狭い。
            for (size, scale) in [(13, 1), (13, 2), (26, 1)] {
                let mut a = crate::app::tests::app();
                let _tx = crate::app::tests::connect_output(a.tab_mut());
                a.font.terminal_size = size;
                let (w, h) = a
                    .grid_window_size(24, 8, (0, 0), (i32::MAX, i32::MAX))
                    .unwrap();
                a.resize(w, h);
                assert_eq!(a.tab().term.rows(), 8);
                let fonts = sized_fonts(size, size);
                // 端末の背景色は本文だけに付く。先頭行の上の余白は地の色のままにする。
                a.tab_mut().term.feed(b"\x1b]11;#204060\x07");
                let mut screen = Screen::new(&mut a, &fonts, scale);
                for bytes in [
                    "x",
                    &tall,
                    "\x1b[3;1H",
                    "x",
                    "\x1b[5;1H",
                    &tall,
                    "\x1b[3;1H",
                    "y",
                    "\x1b[1;1H\x1b[K",
                    "\x1b[5;1H\x1b[K",
                    "\x1b[8;1H",
                    &tall,
                    "\r\x1b[K",
                ] {
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let label = format!("size {size}, scale {scale}, {bytes:?}");
                    assert!(screen.update(&mut a, &label).is_some(), "{label}");
                }
            }
        });
    }

    // 隣の行へ出る向きと量の違う文字を無作為に重ね、変わった行だけを描いた画面を全面描画と比べる。
    #[test]
    fn random_rows_match_a_full_repaint() {
        const ROWS: u32 = 7;
        let tall = format!("Z{}", "\u{30d}\u{329}".repeat(8));
        let texts = [
            "\x1b[K",
            "mexa",
            "mexa",
            "mexa",
            "gjy|_",
            "WÅÇ",
            "日本語が",
            "日本語が",
            "┃━╋",
            "✅",
            "😀👨\u{200d}💻",
            "e\u{301}A\u{30a}\u{301}",
            "·⏺⎿✻∑ﾞ",
            "\x1b[1;4mgÅ日\x1b[m",
            "\x1b[3mfgj日\x1b[m",
            "\x1b[44m \u{e0b0}g\x1b[m",
            "\x1b[33;44m▀▄▀\x1b[35m▄█▀ ▄\x1b[m▀▄",
            &tall,
        ];
        autoreleasepool(|_| {
            let mut seed = 1u32;
            let mut random = |n: u32| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) % n
            };
            // 17 は漢字も行からはみ出す大きさ、26 は行の半分より上の余白のほうが狭い大きさ。
            for (cell, size, scale) in [
                (12, 12, 1),
                (12, 12, 2),
                (13, 13, 1),
                (13, 13, 2),
                (13, 17, 1),
                (13, 17, 2),
                (26, 26, 1),
            ] {
                let mut a = crate::app::tests::app();
                let _tx = crate::app::tests::connect_output(a.tab_mut());
                a.font.terminal_size = cell;
                let (w, h) = a
                    .grid_window_size(24, ROWS as i32, (0, 0), (i32::MAX, i32::MAX))
                    .unwrap();
                a.resize(w, h);
                assert_eq!(a.tab().term.rows(), ROWS as usize);
                let fonts = sized_fonts(cell, size);
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let mut sides = [[0; 2]; 2];
                for step in 0..150 {
                    let mut bytes = String::new();
                    for _ in 0..1 + random(2) {
                        let (row, column) = (1 + random(ROWS), 1 + random(12));
                        let clear = ["", "\x1b[2K", "\x1b[2K"][random(3) as usize];
                        let text = texts[random(texts.len() as u32) as usize];
                        bytes += &format!("\x1b[{row};{column}H{clear}{text}");
                    }
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let changed = screen.changed(&a).unwrap();
                    let label = format!("size {size}, scale {scale}, step {step}, {bytes:?}");
                    let painted = screen.update(&mut a, &label).unwrap();
                    for painted in painted {
                        let mut inside =
                            changed.iter().filter(|rows| painted.contains(&rows.start));
                        let (Some(changed), None) = (inside.next(), inside.next()) else {
                            continue;
                        };
                        if changed.start > 0 {
                            sides[0][changed.start - painted.start] += 1;
                        }
                        if changed.end < ROWS as usize {
                            sides[1][painted.end - changed.end] += 1;
                        }
                    }
                }
                // 上と下のどちらも、隣の行を描き直した手と、描き直さなかった手がある。
                assert!(
                    sides.iter().flatten().all(|&n| n > 0),
                    "size {size}, scale {scale}: {sides:?}"
                );
            }
        });
    }

    // 選択、履歴、出力の試験で使う端末。指定した桁と行で開き、合成ログを流しておく。
    fn logged(
        cols: i32,
        rows: i32,
        size: i32,
    ) -> (App, std::sync::mpsc::Sender<crate::shell::Output>) {
        let mut a = crate::app::tests::app();
        let tx = crate::app::tests::connect_output(a.tab_mut());
        a.font.terminal_size = size;
        let window = a.grid_window_size(cols, rows, (0, 0), (i32::MAX, i32::MAX));
        let (w, h) = window.unwrap();
        a.resize(w, h);
        let log = (0..60).map(|n| format!("{n:02} の行 abc 日本語 xyz\r\n"));
        a.tab_mut().term.feed(log.collect::<String>().as_bytes());
        a.focused = true;
        (a, tx)
    }

    // 桁と行の中央の座標。
    fn cell_at(a: &App, (row, col): (i32, i32)) -> (i32, i32) {
        let (cw, lh) = (a.font.cell_width(), a.font.line_height());
        (a.left() + PAD + col * cw + cw / 2, TOP + row * lh + lh / 2)
    }

    #[test]
    fn separate_changes_leave_the_rows_between_alone() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, _tx) = logged(30, 50, 13);
                let mut screen = Screen::new(&mut a, &fonts, scale);
                for lines in [
                    // 編集中の行と、最下行の位置表示。
                    vec![3, 49],
                    vec![0, 1, 4, 48],
                    // 間の 1 行に、上下から字形が届く。
                    vec![10, 12, 30],
                    // 範囲の数の上限を超える。
                    (0..12).map(|n| n * 4).collect(),
                ] {
                    // カーソルを最初の行に置いてから、下の行から順に書き換える。同じ行を前と
                    // 同じ文字にしないように、行の数も並べて書く。
                    a.tab_mut()
                        .term
                        .feed(format!("\x1b[{};1H", lines[0] + 1).as_bytes());
                    screen.update(&mut a, "cursor");
                    let (edits, count) = (lines.iter().rev(), lines.len());
                    let bytes = edits.map(|line| format!("\x1b[{};5H{line}{count}", line + 1));
                    a.tab_mut().term.feed(bytes.collect::<String>().as_bytes());
                    let label = format!("scale {scale}, {lines:?}");
                    let changed = screen.changed(&a).unwrap();
                    let rows: Vec<_> = changed.iter().cloned().flatten().collect();
                    assert_eq!(rows, lines, "{label}");
                    let painted = screen.update(&mut a, &label).unwrap();
                    // 上限までは、変わった行と、字形の届く隣の行だけを描く。
                    if changed.len() > OutputBands::LIMIT {
                        assert_eq!(painted.len(), OutputBands::LIMIT, "{label}");
                    } else {
                        assert!(
                            painted.iter().cloned().flatten().all(|row| {
                                rows.iter().any(|changed| changed.abs_diff(row) <= 1)
                            }),
                            "{label}: {painted:?}"
                        );
                    }
                    // 何も変わらなければ、何も描かない。
                    assert_eq!(screen.update(&mut a, &label), Some(vec![]), "{label}");
                }
            }
        });
    }

    #[test]
    fn a_drag_only_repaints_rows_whose_highlight_changes() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for (scale, reading) in [(1, false), (2, false), (1, true), (2, true)] {
                let (mut a, tx) = logged(30, 12, 13);
                if reading {
                    // 上の 5 行が履歴、下の 7 行が端末の画面になる。
                    a.scroll(false, 5);
                    assert_eq!(a.tab().history.rows.len(), 5);
                    // 見えている端末の行が変わると、どの行も描き直す。その後は元に戻る。
                    let mut screen = Screen::new(&mut a, &fonts, scale);
                    tx.send(crate::shell::Output::from_bytes(b"\x1b[2;1Hnow"))
                        .unwrap();
                    assert!(a.handle_wake());
                    assert_eq!(screen.update(&mut a, "output"), Some(one(0..12)));
                    assert_eq!(screen.update(&mut a, "output"), Some(vec![]));
                }
                for alt in [false, true] {
                    let (x, y) = cell_at(&a, (4, 4));
                    let mods = MouseModifiers {
                        alt,
                        ..Default::default()
                    };
                    a.local_click(x, y, 1, mods);
                    let mut screen = Screen::new(&mut a, &fonts, scale);
                    // 動かした先と、文字単位、矩形のそれぞれで変わる行。
                    for (to, text, rectangle) in [
                        ((4, 8), 4..5, 4..5),
                        // 全角文字の左半分と右半分。
                        ((4, 13), 4..5, 4..5),
                        ((4, 14), 4..5, 4..5),
                        ((7, 6), 4..8, 4..8),
                        ((7, 9), 7..8, 4..8),
                        ((5, 9), 5..8, 6..8),
                        // 始点を越えて、逆向きに選ぶ。
                        ((1, 2), 1..6, 1..6),
                        ((1, 5), 1..2, 1..5),
                        ((2, 5), 1..3, 1..2),
                        // 始点に戻ると、選択は無くなる。
                        ((4, 4), 2..5, 2..5),
                    ] {
                        let (x, y) = cell_at(&a, to);
                        assert!(a.drag(x, y), "{to:?}");
                        let label = format!("scale {scale}, reading {reading}, alt {alt}, {to:?}");
                        let expected: Range<usize> = if alt { rectangle } else { text };
                        let near = expected.start.saturating_sub(1)..expected.end + 1;
                        assert_eq!(screen.changed(&a), Some(vec![expected]), "{label}");
                        let painted = screen.update(&mut a, &label).unwrap();
                        assert!(
                            painted
                                .iter()
                                .cloned()
                                .flatten()
                                .all(|row| near.contains(&row)),
                            "{label}: {painted:?}"
                        );
                        // 同じセルの中で動いても、描くものは無い。
                        assert!(!a.drag(x + 1, y), "{label}");
                    }
                    a.finish_selection();
                    assert!(a.selection.is_none());
                }
            }
        });
    }

    #[test]
    fn scrolling_the_log_repaints_the_terminal_and_nothing_around_it() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, tx) = logged(30, 12, 13);
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let (x, y) = cell_at(&a, (5, 5));
                let mut wheel = |a: &mut App, dy: f64| {
                    assert!(a.pointer_wheel(x, y, dy, false, Default::default()));
                    let bands = OutputBands::new(a, &screen.damage, scale as f32, &fonts);
                    let outside = bands.is_some_and(|bands| {
                        let areas = bands.regions(a);
                        areas.into_iter().any(|area| {
                            area.origin.x != f64::from(a.left())
                                || area.origin.y < f64::from(BAR + 42)
                                || area.origin.y + area.size.height > f64::from(a.height - BOTTOM)
                        })
                    });
                    assert!(!outside);
                    screen.update(a, &format!("scale {scale}, wheel {dy}"))
                };
                // 履歴に入るときと最新行に戻るときは、下の案内も変わるので全体を描く。
                assert_eq!(wheel(&mut a, 1.), None);
                for dy in [1., 2., -1., 3.] {
                    assert_eq!(wheel(&mut a, dy), Some(one(0..12)));
                }
                // 選択を広げたまま動かすと、選んだ範囲も一緒に動く。
                a.local_click(x, y, 1, Default::default());
                assert_eq!(wheel(&mut a, 1.), Some(one(0..12)));
                assert!(a.range().is_some());
                a.finish_selection();
                assert_eq!(wheel(&mut a, -2.), Some(one(0..12)));
                assert_eq!(wheel(&mut a, -30.), None);
                assert!(a.tab().history.rows.is_empty());
                // 行を流す出力でも、周りは描き直さない。
                tx.send(crate::shell::Output::from_bytes(b"next\r\n"))
                    .unwrap();
                assert!(a.handle_wake());
                assert_eq!(screen.update(&mut a, "output"), Some(one(0..12)));
            }
        });
    }

    // 全部の行を消して書き直しても、描くのは中身の変わった行だけになる。
    #[test]
    fn a_rewritten_screen_repaints_only_the_rows_that_changed() {
        use crate::app::tests::{agent_lines, rewrites};
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, tx) = logged(40, 12, 13);
                let frame = |way: usize, mark| rewrites(0, &agent_lines(mark)).swap_remove(way);
                a.tab_mut().term.feed(frame(0, ' ').1.as_bytes());
                for way in 0..rewrites(0, &[]).len() {
                    a.tab_mut().term.feed(frame(way, ' ').1.as_bytes());
                    let mut screen = Screen::new(&mut a, &fonts, scale);
                    for (mark, rows) in [('|', one(4..5)), ('/', one(4..5)), ('/', vec![])] {
                        let (name, bytes) = frame(way, mark);
                        let output = crate::shell::Output::from_bytes(bytes.as_bytes());
                        tx.send(output).unwrap();
                        assert!(a.handle_wake());
                        let label = format!("scale {scale}, {name}, {mark}");
                        assert_eq!(screen.changed(&a), Some(rows), "{label}");
                        assert!(screen.update(&mut a, &label).is_some(), "{label}");
                    }
                }
                // 1 秒描かないか、ウィンドウが隠れると、比べる相手を手放す。
                screen_after_release(&mut a, &fonts, scale, &frame(1, '/').1);
            }
        });
    }

    fn screen_after_release(a: &mut App, fonts: &Rc<FontSet>, scale: usize, frame: &str) {
        let mut screen = Screen::new(a, fonts, scale);
        a.tab_mut().term.feed(frame.as_bytes());
        assert_eq!(screen.changed(a), Some(vec![]));
        screen.damage.release();
        // 書いた行をすべて描く。4 行目は空のままで、印が付かない。
        assert_eq!(screen.changed(a), Some(vec![0..3, 4..8]));
        assert!(screen.update(a, "released").is_some());
        a.tab_mut().term.feed(frame.as_bytes());
        assert_eq!(screen.changed(a), Some(vec![]));
    }

    // リンクを指したまま動かすと、下線と一緒に下の案内も消える。
    #[test]
    fn scrolling_away_from_a_link_also_repaints_its_preview() {
        autoreleasepool(|_| {
            let (mut a, _tx) = logged(30, 12, 13);
            let log = b"https://example.com/a\r\n1\r\n2\r\n3\r\n4\r\n5\r\n";
            a.tab_mut().term.feed(log);
            let (x, y) = cell_at(&a, (5, 5));
            let wheel = |a: &mut App| {
                assert!(a.pointer_wheel(x, y, 1., false, Default::default()));
            };
            wheel(&mut a);
            let link = 5 + a.tab().history.rows.len() as i32;
            let (x, y) = cell_at(&a, (link, 5));
            assert!(a.update_hover(Target::Screen, x, y));
            assert!(a.hovered_link().is_some());
            let mut screen = Screen::new(&mut a, &test_fonts(), 1);
            for (preview, label) in [(true, "the link is gone"), (false, "no link")] {
                wheel(&mut a);
                assert!(a.hovered_link().is_none());
                let bands = OutputBands::new(&a, &screen.damage, 1., &screen.fonts).unwrap();
                assert_eq!(bands.status, preview, "{label}");
                assert_eq!(screen.update(&mut a, label), Some(one(0..12)));
            }
        });
    }

    // 描く前に履歴と最新行を行き来して元の位置に戻っても、その間に変わった行を描く。
    #[test]
    fn scrolling_back_before_the_frame_keeps_changes_made_in_between() {
        use crate::shell::Output;
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, tx) = logged(30, 12, 13);
                let bg = crate::app::tests::connect_output(&mut a.spaces[0].tabs[0]);
                // 背面のタブに、未読の印を先に付けておく。
                bg.send(Output::from_bytes(b"start\r\n")).unwrap();
                a.handle_wake();
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let (x, y) = cell_at(&a, (5, 5));
                let wheel = |a: &mut App, screen: &mut Screen, dy: f64| {
                    assert!(a.pointer_wheel(x, y, dy, false, Default::default()));
                    screen.damage.requested(a);
                };
                let send = |a: &mut App, screen: &mut Screen, bytes: &[u8]| {
                    tx.send(Output::from_bytes(bytes)).unwrap();
                    assert!(a.handle_wake());
                    screen.damage.requested(a);
                };
                // 最新行から履歴へ移り、背面のタブの出力を受けてから戻る。
                send(&mut a, &mut screen, b"\x1b7\x1b[5;1Hfirst\x1b8");
                wheel(&mut a, &mut screen, 1.);
                assert!(!a.tab().history.rows.is_empty());
                bg.send(Output::from_bytes(b"done\r\n")).unwrap();
                a.handle_wake();
                wheel(&mut a, &mut screen, -1.);
                assert!(a.tab().history.rows.is_empty());
                let label = format!("scale {scale}, latest");
                assert_eq!(screen.update(&mut a, &label), Some(one(0..12)), "{label}");
                // 履歴から最新行へ戻り、出力を受けてから同じ位置へ移る。
                wheel(&mut a, &mut screen, 1.);
                assert_eq!(screen.update(&mut a, "reading"), None);
                let top = reading(&a);
                wheel(&mut a, &mut screen, -1.);
                send(&mut a, &mut screen, b"\x1b7\x1b[2;1Hsecond\x1b8");
                wheel(&mut a, &mut screen, 1.);
                assert!(top.is_some() && reading(&a) == top);
                let label = format!("scale {scale}, reading");
                assert_eq!(screen.update(&mut a, &label), Some(one(0..12)), "{label}");
                // 描いた後は、変わった行だけに戻る。
                wheel(&mut a, &mut screen, -1.);
                assert_eq!(screen.update(&mut a, "back"), None);
                send(&mut a, &mut screen, b"\x1b7\x1b[7;1Hthird\x1b8");
                assert_eq!(screen.changed(&a), Some(one(6..7)));
            }
        });
    }

    // 端末の行が履歴へ移っても、見え方は変わらない。その後のドラッグでは強調を描き直す。
    #[test]
    fn selected_rows_that_move_into_history_update_their_highlight() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, tx) = logged(30, 12, 13);
                let (x, y) = cell_at(&a, (4, 5));
                assert!(a.pointer_wheel(x, y, 1., false, Default::default()));
                let history = a.tab().history.rows.len();
                assert!((1..4).contains(&history));
                a.local_click(x, y, 1, Default::default());
                let (x, y) = cell_at(&a, (8, 5));
                assert!(a.drag(x, y));
                let mut screen = Screen::new(&mut a, &fonts, scale);
                // 表示している文字は変わらないので、出力だけでは描き直さない。
                tx.send(crate::shell::Output::from_bytes(b"a\r\nb\r\n"))
                    .unwrap();
                assert!(!a.handle_wake());
                assert_eq!(a.tab().history.rows.len(), history + 2);
                let (x, y) = cell_at(&a, (9, 5));
                assert!(a.drag(x, y));
                let label = format!("scale {scale}");
                assert_eq!(screen.update(&mut a, &label), Some(one(0..12)), "{label}");
            }
        });
    }

    // 折り返しが増えると、文字の変わらない下の行でもコマンドの印が動く。
    #[test]
    fn a_new_wrap_repaints_the_command_marks_below_it() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, _tx) = logged(30, 12, 13);
                let feed = |a: &mut App, bytes: &str| a.tab_mut().term.feed(bytes.as_bytes());
                feed(
                    &mut a,
                    "\x1b[2J\x1b[Hone\r\ntwo\r\nthree\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07out\r\n",
                );
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let label = format!("scale {scale}");
                feed(&mut a, "\x1b7\x1b[HONE\x1b8");
                assert_eq!(screen.changed(&a), Some(one(0..1)), "{label}");
                assert!(screen.update(&mut a, &label).is_some(), "{label}");
                feed(&mut a, &format!("\x1b7\x1b[H{}\x1b8", "x".repeat(35)));
                assert_eq!(screen.changed(&a), Some(vec![0..2, 3..5]), "{label}");
                assert!(screen.update(&mut a, &label).is_some(), "{label}");
                // 右端に同じ文字を書き直すと、文字は変わらずに折り返しだけが切れる。
                feed(&mut a, "\x1b7\x1b[1;30Hx\x1b8");
                assert_eq!(screen.changed(&a), Some(one(3..5)), "{label}");
                assert!(screen.update(&mut a, &label).is_some(), "{label}");
                // 実行中のコマンドの出力が折り返しても、印の付く行は変わらない。
                feed(&mut a, &"y".repeat(35));
                assert_eq!(screen.changed(&a), Some(one(5..7)), "{label}");
                assert!(screen.update(&mut a, &label).is_some(), "{label}");
            }
        });
    }

    // 履歴を消すと、同じ出力を固定していても名前を読み直す。
    #[test]
    fn a_new_name_for_the_pinned_output_repaints_the_title() {
        autoreleasepool(|_| {
            let (mut a, tx) = logged(30, 12, 13);
            let send = |a: &mut App, bytes: &[u8]| {
                tx.send(crate::shell::Output::from_bytes(bytes)).unwrap();
                assert!(a.handle_wake());
            };
            let start = b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
            send(&mut a, &[start, &*b"line\r\n".repeat(12)].concat());
            assert_eq!(a.pinned_name(), Some("run"));
            let mut screen = Screen::new(&mut a, &test_fonts(), 1);
            // コマンドの先頭が見えるまで戻ると、固定した表示は消える。
            let (x, y) = cell_at(&a, (5, 5));
            assert!(a.pointer_wheel(x, y, 1., false, Default::default()));
            screen.damage.requested(&a);
            assert_eq!(a.pinned_name(), None);
            send(&mut a, b"\x1b[3J");
            screen.damage.requested(&a);
            assert!(a.pinned_name().is_some_and(|name| name != "run"));
            let title = |a: &App, screen: &Screen| {
                OutputBands::new(a, &screen.damage, 1., &screen.fonts).map(|bands| bands.title)
            };
            assert_eq!(title(&a, &screen), Some(true));
            assert_eq!(screen.update(&mut a, "renamed"), Some(one(0..12)));
            // 名前が同じなら、タイトルバーは描き直さない。
            send(&mut a, b"x");
            assert_eq!(title(&a, &screen), Some(false));
        });
    }

    #[test]
    fn output_after_a_click_keeps_the_command_highlight() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (mut a, tx) = logged(30, 12, 13);
                let send = |a: &mut App, bytes: &[u8]| {
                    tx.send(crate::shell::Output::from_bytes(bytes)).unwrap();
                    assert!(a.handle_wake());
                };
                send(
                    &mut a,
                    b"\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo\r\n",
                );
                let mut screen = Screen::new(&mut a, &fonts, scale);
                let (x, y) = cell_at(&a, (1, 5));
                a.local_click(x, y, 1, Default::default());
                a.finish_selection();
                assert!(a.block().is_some() && a.tab().selected.is_some());
                // 選んだコマンドの色が変わるので、クリックでは全体を描く。
                assert_eq!(screen.update(&mut a, "click"), None);
                for n in 0..5 {
                    send(&mut a, format!("\r{n:3}%").as_bytes());
                    let label = format!("scale {scale}, progress {n}");
                    assert_eq!(screen.changed(&a), Some(one(3..4)), "{label}");
                    assert!(screen.update(&mut a, &label).is_some(), "{label}");
                }
                assert!(a.tab().selected.is_some());
                // 終わったコマンドは範囲も色も変わる。
                send(&mut a, b"\r\n\x1b]133;D;1\x07$ ");
                assert_eq!(screen.update(&mut a, "finished"), None);
            }
        });
    }

    #[test]
    fn dropping_the_selected_command_from_history_updates_its_buttons() {
        use hayatty_vt::{HistoryConfig, Terminal};
        autoreleasepool(|_| {
            let (mut a, _tx) = logged(30, 12, 13);
            let history = HistoryConfig {
                budget_bytes: 64 << 10,
                block_bytes: 2048,
                keep_raw: 0,
                ..Default::default()
            };
            a.tab_mut().term = Terminal::new(30, 12, history);
            // 圧縮されにくい行で、古い履歴を早く捨てさせる。
            let mut n = 1u64;
            let mut lines = |count: usize| {
                let mut line = || {
                    n = n.wrapping_mul(6_364_136_223_846_793_005).rotate_left(17);
                    format!("{n:020x}\r\n")
                };
                (0..count).map(|_| line()).collect::<String>()
            };
            let start = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
            for _ in 0..2 {
                let command = [start, &*lines(400), "\x1b]133;D;0\x07"].concat();
                a.tab_mut().term.feed(command.as_bytes());
            }
            a.tab_mut().selected = Some(a.tab().term.commands()[0].prompt);
            let mut screen = Screen::new(&mut a, &test_fonts(), 1);
            for step in 0..200 {
                // 入力を待つ間に出力が届き、シェルがプロンプトを描き直す。
                let bytes = lines(100) + "\x1b]133;A\x07";
                a.tab_mut().term.feed(bytes.as_bytes());
                let painted = screen.update(&mut a, "output");
                // 操作の対象が消えると、下のボタンも消える。それまでは端末だけを描く。
                assert_eq!(painted.is_some(), a.block().is_some(), "step {step}");
                if painted.is_none() {
                    assert!(step > 0 && a.tab().term.commands().len() == 1);
                    return;
                }
            }
            panic!("the command stayed in history");
        });
    }

    // 出力、選択、スクロール、リンク、見出しの変化を無作為に混ぜても、全面描画と同じ画面になる。
    #[test]
    fn mixed_operations_match_a_full_repaint() {
        use crate::shell::Output;
        const ROWS: i32 = 9;
        const COLS: i32 = 24;
        let outputs = [
            "\r\n",
            "x",
            "\r\x1b[Kgjy 日本語",
            "\x1b[2;3Hedit\x1b[9;20Hpos",
            "\x1b[5;1H\x1b[2K\x1b[3mfgj日\x1b[m✅",
            "https://example.com/a ",
            "\x1b[9;1H\r\n一\r\n二",
            "\x1b[3;7r\x1b[7;1H\n\x1b[r",
            "\x1b[?25l",
            "\x1b[?25h\x1b[2 q",
            "\x1b[?2026hheld",
            "\x1b[?2026l",
            "\x1b]133;D;1\x07\r\n\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07",
            "\x1b[H長い行が折り返して次の行の先頭まで届く",
            "\x1b[3;1H\x1b[2L",
            "\x1b[4;1H折り返す行 abcdefghijklmnopqrstuvwxyz",
            "\x1b[3;1H\x1b[2M",
            "\x1b[2S",
            "\x1b[2T",
            "\x1b[2;4r\x1b[2;1H\x1bM\x1b[r",
            "\x1b[2J",
            "\x1b[3J",
            "\x1b[?1049h",
            "\x1b[?1049l",
            "\x1b]11;#203040\x07",
            "\x1b]111\x07",
            "\x1b]133;D;0\x07",
            "\r\n\x1b]133;A\x07$ \x1b]133;B\x07",
            "ls\r\n\x1b]133;C\x07",
            "e\u{301}👨\u{200d}💻",
            "\x1b[44m bg\x1b[K\x1b[m",
            "\x1b[7mrev\x1b[m \x1b[4:3mcurl\x1b[m",
            "\x1b[6 q\x1b[1A",
        ];
        autoreleasepool(|_| {
            let mut seed = 7u32;
            let mut random = |n: usize| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as usize % n
            };
            // 部分描画、何も描かない、全体を描く、の回数。
            let mut counts = [0; 3];
            for (size, scale) in [(13, 1), (13, 2), (17, 1)] {
                let (mut a, tx) = logged(COLS, ROWS, 13);
                let bg = crate::app::tests::connect_output(&mut a.spaces[0].tabs[0]);
                let fonts = sized_fonts(13, size);
                let mut screen = Screen::new(&mut a, &fonts, scale);
                for step in 0..400 {
                    let at = cell_at(
                        &a,
                        (random(ROWS as usize) as i32, random(COLS as usize) as i32),
                    );
                    let mods = MouseModifiers {
                        alt: random(4) == 0,
                        ..Default::default()
                    };
                    let action = random(17);
                    // 行だけの変化として扱うのは、出力、ホイール、選択のドラッグ、ポインターの移動。
                    let (changed, rows) = match action {
                        0..6 => {
                            let bytes = outputs[random(outputs.len())];
                            tx.send(Output::from_bytes(bytes.as_bytes())).unwrap();
                            (a.handle_wake(), true)
                        }
                        6..9 => {
                            let lines = random(7) as f64 / 3. - 1.;
                            (a.pointer_wheel(at.0, at.1, lines, false, mods), true)
                        }
                        9 => {
                            a.local_click(at.0, at.1, 1 + random(2), mods);
                            (true, false)
                        }
                        10..13 => (a.drag(at.0, at.1), a.selecting),
                        13 => {
                            a.finish_selection();
                            (false, false)
                        }
                        14 => {
                            // 行の右端の印、見出し、状態欄にも乗せる。
                            let x = random(a.width as usize) as i32;
                            let y = random(a.height as usize) as i32;
                            let (x, y) = if random(2) == 0 { at } else { (x, y) };
                            (a.update_hover(a.hit(x, y), x, y), true)
                        }
                        15 => {
                            a.toggle_history_search();
                            if a.searching() {
                                a.write(["e", "日", "https"][random(3)]);
                            }
                            (true, false)
                        }
                        _ => {
                            let title = format!("\x1b]2;tab {}\x07", random(3));
                            bg.send(Output::from_bytes(title.as_bytes())).unwrap();
                            (a.handle_wake(), true)
                        }
                    };
                    if !changed {
                        continue;
                    }
                    if !rows {
                        screen.damage = MacDamage::default();
                    }
                    screen.damage.requested(&a);
                    // 描画の間隔が空くまでは、次の操作と一緒に描く。
                    if random(4) == 0 {
                        continue;
                    }
                    let label = format!("size {size}, scale {scale}, step {step}, action {action}");
                    counts[match screen.update(&mut a, &label) {
                        Some(rows) => usize::from(rows.is_empty()),
                        None => 2,
                    }] += 1;
                }
            }
            assert!(counts[0] > 100 && counts[2] > 50, "{counts:?}");
        });
    }

    // 1 文字ずつ描く文字は、AppKit に描かせた場合と同じ画素になる。記録した行の外には出ない。
    #[test]
    fn single_symbols_match_appkit_with_known_bounds() {
        const X: i32 = 18;
        const Y: i32 = TOP;
        let symbols = ["·", "⎿", "⏺", "━", "→", "ｶ", "ﾞ"];
        let clusters = [
            "✅",
            "👨\u{200d}💻",
            "1\u{fe0f}\u{20e3}",
            "🇯🇵",
            "A\u{30a}\u{301}",
        ];
        autoreleasepool(|_| {
            // 20 は行に収まらない大きさ。半角カタカナが行の上へはみ出す。
            for (cell, size, texts) in [
                (13, 13, &symbols[..]),
                (13, 20, &symbols[5..6]),
                (12, 12, &clusters[..]),
                (13, 13, &clusters[..]),
                (15, 15, &clusters[..]),
                (17, 17, &clusters[..]),
            ] {
                let mut settings = crate::preferences::Fonts::defaults();
                settings.terminal_size = cell;
                let height = settings.line_height();
                let fonts = sized_fonts(cell, size);
                for (font, text) in [Font::Mono, Font::Bold, Font::Italic, Font::BoldItalic]
                    .into_iter()
                    .flat_map(|font| texts.iter().map(move |text| (font, text)))
                {
                    let label = format!("{text}, cell {cell}, size {size}");
                    let (_, face, offset) = fonts.terminal_face(font, text.chars().next().unwrap());
                    // SAFETY: the attribute keys are paired with NSFont and NSColor.
                    let attrs = unsafe {
                        NSDictionary::<NSString, AnyObject>::from_slices(
                            &[NSFontAttributeName, NSForegroundColorAttributeName],
                            &[face, &rgb(0xffffff)],
                        )
                    };
                    for scale in [1, 2] {
                        let mut reach = Reach::default();
                        let (side, tall) = (60 * scale, (TOP + 48) as usize * scale);
                        let actual = bitmap(side, tall, scale, || {
                            let mut c = surface(&settings, &fonts);
                            c.text(X, Y, font, 0xffffff, text);
                            reach = c.reach.first().copied().unwrap_or_default();
                        });
                        let reference = bitmap(side, tall, scale, || {
                            let origin = NSPoint::new(f64::from(X), f64::from(Y) + offset);
                            // SAFETY: the dictionary holds the types required by its keys.
                            unsafe {
                                NSString::from_str(text)
                                    .drawAtPoint_withAttributes(origin, Some(&attrs))
                            };
                        });
                        assert!(actual == reference, "{label}, scale {scale}");
                        let ink = |row: &[[u8; 3]]| row.iter().any(|p| *p != [0; 3]);
                        let first = actual.chunks(side).position(ink).unwrap();
                        let last = tall - actual.rchunks(side).position(ink).unwrap();
                        let points = |px: usize| px.div_ceil(scale) as u16;
                        let painted = Reach {
                            above: points((Y as usize * scale).saturating_sub(first)),
                            below: points(last.saturating_sub((Y + height) as usize * scale)),
                        };
                        // 上限で切り抜かず、字形の範囲を求めている。
                        assert!(reach.largest() < overhang_limit(height), "{label}");
                        assert_eq!(reach.join(painted), reach, "{label}");
                        if texts.len() == clusters.len() {
                            // AppKit に描かせる文字は、触れない行を描き直さない。
                            assert_eq!(reach, painted, "{label}, scale {scale}");
                        } else {
                            assert_eq!(painted.above > 1, size == 20, "{label}");
                        }
                    }
                }
            }
        });
    }

    // 隣の行を越える字形が見えている間は、行だけの描画を使わない。
    #[test]
    fn ink_beyond_the_next_row_repaints_the_window() {
        autoreleasepool(|_| {
            let mut a = crate::app::tests::app();
            let _tx = crate::app::tests::connect_output(a.tab_mut());
            a.font.terminal_size = 13;
            let fonts = sized_fonts(13, 40);
            let mut damage = MacDamage::default();
            let (w, h) = (a.width as usize, a.height as usize);
            // 行だけの描画を使うか、描いた字形が隣の行までに収まるか。
            for (bytes, partial, near) in [
                ("\x1b[3;1H.", false, true),
                (".", true, true),
                // 続けて変わった行の途中にある字形は、描いた後に見つけて全体を描き直す。
                ("\x1b[5;1H.\x1b[6;1H日\x1b[7;1H.\x1b[9;1H", true, false),
                ("", false, false),
                // 離れた行だけが変わっても、見えている間は全体を描く。
                (".", false, false),
                ("\x1b[6;1H\x1b[K\x1b[9;1H", false, true),
                ("\x1b[3;1H", true, true),
                // 変わった範囲の端にある字形は、描く前に見つける。
                ("\x1b[6;1H日", false, false),
            ] {
                a.tab_mut().term.feed(bytes.as_bytes());
                let bands = OutputBands::new(&a, &damage, 1., &fonts);
                assert_eq!(bands.is_some(), partial, "{bytes:?}");
                let mut reach = damage.lend(bands.as_ref());
                bitmap(w, h, 1, || {
                    let mut c = surface(&a.font, &fonts);
                    c.reach = std::mem::take(&mut reach);
                    match &bands {
                        Some(bands) => bands.draw(&a, &mut c),
                        None => paint::draw(&a, &mut c),
                    }
                    reach = std::mem::take(&mut c.reach);
                });
                let painted = damage.presented(&mut a, 1., bands.as_ref(), reach);
                assert_eq!(painted, near, "{bytes:?}");
            }
        });
    }

    #[test]
    fn a_separate_cursor_matches_the_one_painted_with_the_text() {
        autoreleasepool(|_| {
            let mut a = crate::app::tests::app();
            let _tx = crate::app::tests::connect_output(a.tab_mut());
            a.resize(640, 240);
            let fonts = test_fonts();
            for scale in [1, 2] {
                let (w, h) = (a.width as usize * scale, a.height as usize * scale);
                let pixels = |a: &App| {
                    let mut extra = vec![];
                    let image = bitmap(w, h, scale, || {
                        let mut c = surface(&a.font, &fonts);
                        c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                        paint::terminal_rows(a, &mut c, 0..a.tab().term.rows());
                        extra = std::mem::take(&mut c.reach);
                    });
                    (image, extra)
                };
                for (text, column) in [
                    ("", 5),
                    ("gj", 5),
                    ("\x1b[1;3;4mWf\x1b[0m", 5),
                    ("\x1b[8mg\x1b[0m", 5),
                    ("日本", 5),
                    ("日本", 6),
                    ("┼", 5),
                    ("▓", 5),
                    ("⣿", 5),
                    ("⏺", 5),
                    ("ｶ", 5),
                    ("e\u{301}", 5),
                    ("😀", 5),
                    ("\u{e0b0}", 5),
                ] {
                    for (shape, selected) in [(2, false), (4, false), (6, false), (2, true)] {
                        let label = format!(
                            "scale {scale}, shape {shape}, {text:?} at {column}, selected {selected}"
                        );
                        a.selection =
                            selected.then_some(crate::app::Selection::Drag((2, 3), (2, 7)));
                        a.tab_mut().term.feed(
                            format!(
                                "\x1b[2J\x1b[{shape} q\x1b[3;4Hj\x1b[3;5H{text}W\x1b[3;{column}H"
                            )
                            .as_bytes(),
                        );
                        let (whole, measured) = pixels(&a);
                        a.omit_cursor = true;
                        let (dark, plain) = pixels(&a);
                        a.omit_cursor = false;
                        assert!(whole != dark, "{label}");
                        // カーソルが載っているだけで、出力の部分描画をあきらめない。
                        assert_eq!(measured, plain, "{label}");

                        let cursor = paint::Cursor::new(&a).unwrap();
                        let [x, y, cw, ch] = cursor.area.map(|n| n as usize * scale);
                        let picture = cursor.glyph.is_some().then(|| {
                            cursor::picture(&a, &cursor, scale as f64, None, fonts.clone()).unwrap()
                        });
                        let data = picture
                            .as_ref()
                            .map(|cg| CGBitmapContextGetData(Some(cg)).cast::<u8>());
                        let mut lit = dark.clone();
                        for (i, pixel) in (0..cw * ch).map(|i| (i, (y + i / cw) * w + x + i % cw)) {
                            lit[pixel] = match data {
                                // SAFETY: the context owns cw * ch pixels of four bytes.
                                Some(data) => unsafe {
                                    std::array::from_fn(|n| *data.add(i * 4 + n))
                                },
                                None => {
                                    let [_, r, g, b] = cursor.color.to_be_bytes();
                                    [r, g, b]
                                }
                            };
                        }
                        assert!(lit == whole, "{label}");

                        a.tab_mut().term.feed(b"\x1b[?25l");
                        assert!(pixels(&a).0 == dark, "{label}");
                        a.tab_mut().term.feed(b"\x1b[?25h");
                    }
                }
            }
        });
    }

    #[test]
    fn long_wide_runs_reuse_the_damage_check_and_match_core_text() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            let settings = crate::preferences::Fonts::defaults();
            let text = "日本語".repeat(11);
            for font in [Font::Mono, Font::Bold, Font::Italic, Font::BoldItalic] {
                let mut check = InkCheck {
                    fonts: &fonts,
                    settings: &settings,
                    scale: 1.,
                    reach: Reach::default(),
                };
                assert!(check.wide_run(0, 0, font, 0, &text));
                let measured = fonts.wide_ink.borrow().measured;
                assert!(measured > 0);
                for scale in [1, 2] {
                    let (w, h) = (720 * scale, (TOP + 28) as usize * scale);
                    let actual = bitmap(w, h, scale, || {
                        let mut c = surface(&settings, &fonts);
                        assert!(c.wide_run(4, TOP, font, 0xffffff, &text));
                        assert!(same_reach(&c.reach, &[check.reach]));
                    });
                    let reference = bitmap(w, h, scale, || {
                        let mut pass = GlyphPass::current().unwrap();
                        let draw = |face: &CTFont, glyphs: &mut [u16], ink: wide_ink::Ink| {
                            let bounds = glyph_bounds(face, glyphs);
                            let reach = Reach::new(bounds, fonts.baseline, settings.line_height());
                            assert_eq!(check.reach.largest(), reach.largest());
                            assert_eq!(ink.extends_left, bounds.origin.x < 0.);
                            draw_glyphs(
                                face,
                                &mut pass,
                                NSPoint::new(4., f64::from(TOP) + fonts.baseline),
                                settings.cell_width() * 2,
                                &rgb(0xffffff).CGColor(),
                                glyphs,
                            );
                        };
                        assert!(fonts.with_wide_glyphs(font, &settings, &text, draw));
                    });
                    assert!(actual == reference, "scale {scale}");
                    assert_eq!(fonts.wide_ink.borrow().measured, measured);
                }
            }
        });
    }

    #[test]
    fn italics_are_lazy_distinct_and_shared_until_fonts_change() {
        autoreleasepool(|_| {
            let app = crate::app::tests::app();
            let set = test_fonts();
            let render = |font| {
                bitmap(184, 36, 1, || {
                    let mut c = surface(&app.font, &set);
                    assert!(c.ascii_run(8, 4, font, 0xffffff, b"Ifgj"));
                    assert!(c.wide_run(54, 4, font, 0xffffff, "日本"));
                    c.text(100, 4, font, 0xffffff, "e\u{301}");
                })
            };
            let regular = render(Font::Mono);
            let bold = render(Font::Bold);
            assert!(set.italics.iter().all(|slot| slot.get().is_none()));
            let tilted = render(Font::Italic);
            let differs = |area: std::ops::Range<usize>| {
                regular
                    .iter()
                    .zip(&tilted)
                    .enumerate()
                    .any(|(i, (a, b))| area.contains(&(i % 184)) && a != b)
            };
            assert!(differs(8..48), "ASCII");
            assert!(differs(54..94), "fallback CJK");
            assert!(differs(100..120), "combining mark");
            let first = set.italic(0) as *const _;
            assert!(render(Font::Italic) == tilted);
            assert_eq!(first, set.italic(0) as *const _);
            assert!(set.italics[1].get().is_none());
            let heavy = render(Font::BoldItalic);
            assert!(heavy != tilted && heavy != bold);
            let old = Rc::downgrade(&set);
            drop(set);
            assert!(old.upgrade().is_none());
        });
    }

    #[test]
    fn output_beside_an_unchanged_selection_only_repaints_its_row() {
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        let fonts = test_fonts();
        let mut damage = MacDamage::default();
        a.tab_mut().term.feed(b"\x1b[6;1H");
        a.selection = Some(crate::app::Selection::Drag((1, 2), (3, 4)));
        assert!(damage.presented(&mut a, 1., None, vec![]));
        a.tab_mut().term.feed(b"x");
        let rows = |a: &App| OutputBands::new(a, &damage, 1., &fonts).unwrap().rows();
        assert_eq!(rows(&a), one(5..6));
        a.selection = Some(crate::app::Selection::Drag((1, 2), (3, 5)));
        assert_eq!(rows(&a), [3..4, 5..6]);
    }

    #[test]
    fn output_requires_a_stable_view_and_known_ink_bounds() {
        use crate::shell::Output;
        let mut a = crate::app::tests::app();
        let tx = crate::app::tests::connect_output(a.tab_mut());
        let fonts = test_fonts();
        let mut damage = MacDamage::default();
        assert!(damage.presented(&mut a, 1., None, vec![]));
        let band = |a: &App| OutputBands::new(a, &damage, 1., &fonts);
        assert!(band(&a).is_some());
        assert!(OutputBands::new(&a, &damage, 2., &fonts).is_none());
        a.width += 1;
        assert!(band(&a).is_none());
        a.width -= 1;
        a.spaces[0].active = 0;
        assert!(band(&a).is_none());
        a.spaces[0].active = 1;
        a.marked.push('あ');
        assert!(band(&a).is_none());
        a.marked.clear();
        a.tab_mut().selected = Some(hayatty_vt::TextPos { line: 0, cell: 0 });
        assert!(band(&a).is_none());
        a.tab_mut().selected = None;
        a.chrome_dirty = true;
        assert!(band(&a).is_none());
        a.chrome_dirty = false;
        assert!(band(&a).is_some());
        // Text inside a hold stays out of the bands until the hold ends.
        tx.send(Output::from_bytes(b"\x1b[?2026h\x1b[8;1Hhidden"))
            .unwrap();
        a.handle_wake();
        assert!(a.holding_frame());
        assert_eq!(band(&a).unwrap().rows(), []);
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        a.handle_wake();
        assert_eq!(band(&a).unwrap().rows(), [0..1, 7..8]);
        a.tab_mut().term.feed(b"\x1b[4;1H");
        assert!(damage.presented(&mut a, 1., None, vec![]));
        a.tab_mut().term.feed("e\u{301}語".as_bytes());
        let bands = OutputBands::new(&a, &damage, 1., &fonts).unwrap();
        // 行に収まる結合文字は、隣の行を描き直させない。
        let height = f64::from(a.font.line_height());
        assert_eq!(bands.rows(), one(3..4));
        assert_eq!(bands.bands[0].area.size.height, height);
    }

    #[test]
    fn rounded_corners_join_straight_rules_at_both_scales() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            paint::rounded::tests::check(|a, scale, separate| {
                bitmap(
                    a.width as usize * scale,
                    a.height as usize * scale,
                    scale,
                    || {
                        let mut c = surface(&a.font, &fonts);
                        paint::rounded::tests::draw(a, &mut c, separate);
                    },
                )
            });
        });
    }

    #[test]
    fn corner_masks_blend_the_sampled_coverage_in_every_direction() {
        autoreleasepool(|_| {
            // 半径や倍率が変わったら、前の濃淡を使い回さない。
            let mut masks = corners::Masks::default();
            for scale in [1, 2] {
                for corner in paint::rounded::tests::corners() {
                    // 黒地に白で描くと、画素の値が濃淡と等しくなる。
                    let side = 12 * scale;
                    let actual = bitmap(side, side, scale, || {
                        let mut pass = GlyphPass::current().unwrap();
                        rgb(0).setFill();
                        pass.fill_rect(0, 0, 12, 12);
                        rgb(0xffffff).setFill();
                        assert!(masks.draw(&mut pass, corner));
                    });
                    let mut expected = vec![[0; 3]; side * side];
                    corner.samples(scale, |x, y, alpha| {
                        let x = corner.x as usize * scale + x;
                        let y = corner.y as usize * scale + y;
                        expected[y * side + x] = [alpha; 3];
                    });
                    let (size, index) = (corner.size, corner.index());
                    assert!(
                        actual == expected,
                        "radius {size}, direction {index}, {scale}x"
                    );
                }
            }
        });
    }

    #[test]
    fn filter_lines_match_individual_clusters() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            let mut a = crate::app::tests::app();
            a.resize(486, 152);
            for scale in [1., 1.25, 1.5, 1.75, 2.] {
                let pixels = |separate| {
                    scaled_bitmap(
                        (a.width as f64 * scale) as usize,
                        (a.height as f64 * scale) as usize,
                        scale,
                        || {
                            let mut c = surface(&a.font, &fonts);
                            paint::line_fixture(&a, &mut c, separate);
                        },
                    )
                };
                let grouped = pixels(false);
                let separate = pixels(true);
                let diff = grouped
                    .iter()
                    .zip(&separate)
                    .filter(|(p, q)| p != q)
                    .count();
                assert_eq!(diff, 0, "scale {scale}");
            }
        });
    }

    #[test]
    fn horizontal_rules_match_separate_cells_at_both_scales() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for history in [false, true] {
                let grouped = paint::rule_fixture(false, history);
                let separate = paint::rule_fixture(true, history);
                for scale in [1, 2] {
                    let pixels = |a: &App| {
                        bitmap(
                            a.width as usize * scale,
                            a.height as usize * scale,
                            scale,
                            || {
                                let mut c = surface(&a.font, &fonts);
                                c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                                paint::terminal_rows(a, &mut c, 0..5);
                            },
                        )
                    };
                    assert!(
                        pixels(&grouped) == pixels(&separate),
                        "scale {scale}, history {history}"
                    );
                }
            }
        });
    }

    #[test]
    fn braille_runs_match_separate_cells_at_both_scales() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            for history in [false, true] {
                let grouped = paint::braille_fixture(false, history);
                let separate = paint::braille_fixture(true, history);
                for scale in [1, 2] {
                    let pixels = |a: &App| {
                        bitmap(
                            a.width as usize * scale,
                            a.height as usize * scale,
                            scale,
                            || {
                                let mut c = surface(&a.font, &fonts);
                                c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                                paint::terminal_rows(a, &mut c, 0..5);
                            },
                        )
                    };
                    assert!(
                        pixels(&grouped) == pixels(&separate),
                        "scale {scale}, history {history}"
                    );
                }
            }
        });
    }

    #[test]
    fn braille_mask_preserves_the_background_at_device_resolution() {
        use objc2_core_graphics::CGImage;
        autoreleasepool(|_| {
            let app = crate::app::tests::app();
            let fonts = test_fonts();
            let text: String = ('\u{2800}'..='\u{28ff}').collect();
            let cell = [-3, 1, 9, 19];
            for (scale, deep) in [(1, false), (2, false), (1, true), (2, true)] {
                let draw = |masked: bool| {
                    bitmap_bytes(2304 * scale, 40 * scale, scale as f64, deep, || {
                        let mut c = surface(&app.font, &fonts);
                        c.rect(0, 0, 2304, 40, 0, 0x223344);
                        c.rect(0, 4, 2304, 9, 0, 0xabcdef);
                        if masked {
                            let pass = c.pass.as_ref().unwrap();
                            let mut dots = Vec::new();
                            paint::braille_dots(cell, &text, |x, y, d| dots.push(rect(x, y, d, d)));
                            assert!(braille_mask(pass, cell, 256, &dots[..256]).is_none());
                            assert!(braille_mask(pass, cell, 2, &dots[..16]).is_none());
                            let mask = braille_mask(pass, cell, 256, &dots).unwrap();
                            assert_eq!(CGImage::width(Some(&mask)), 2304 * scale);
                            assert_eq!(CGImage::height(Some(&mask)), 19 * scale);
                        }
                        // 2 行目は 1 行目が上下を反転した座標のまま、別の色で描く。
                        for (bounds, ink) in [(cell, 0xdd7788), ([-3, 20, 9, 19], 0x55cc99)] {
                            if masked {
                                assert!(c.braille_run(bounds, ink, &text));
                            } else {
                                paint::braille_dots(bounds, &text, |x, y, d| {
                                    c.rect(x, y, d, d, 0, ink)
                                });
                            }
                        }
                    })
                };
                assert!(draw(true) == draw(false), "scale {scale}, deep {deep}");
            }
        });
    }

    #[test]
    fn underline_masks_follow_the_device_scale_of_each_frame() {
        use hayatty_vt::style::Underline::{Curly, Dashed, Dotted};
        use objc2_core_graphics::CGImage;

        autoreleasepool(|_| {
            let app = crate::app::tests::app();
            let fonts = test_fonts();
            // 画面外では補間なしで拡大されるため、描画結果だけでは解像度の不足を検出できない。
            for scale in [1, 2, 1] {
                bitmap(128 * scale, 32 * scale, scale, || {
                    let mut c = surface(&app.font, &fonts);
                    for unit in [1, 2] {
                        let bounds = [0, 0, 64 * unit, 16 * unit];
                        for kind in [Curly, Dotted, Dashed] {
                            c.underline_pattern(kind, 0, bounds, 0xcc2233);
                            let mask = c.underline.as_ref().unwrap();
                            let pixels = unit as usize * scale;
                            assert_eq!(
                                CGImage::width(Some(&mask.image)),
                                UnderlineMask::WIDTH as usize * pixels
                            );
                            assert_eq!(CGImage::height(Some(&mask.image)), 3 * pixels);
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn batched_underlines_match_individual_rectangles() {
        use hayatty_vt::style::Underline::*;
        autoreleasepool(|_| {
            let app = crate::app::tests::app();
            let fonts = test_fonts();
            for scale in [1, 2] {
                let draw = |batched: bool| {
                    bitmap(1360 * scale, 80 * scale, scale, || {
                        let mut c = surface(&app.font, &fonts);
                        c.rect(0, 0, 1360, 80, 0, 0xffffff);
                        for (row, kind) in [Double, Curly, Dotted, Dashed].into_iter().enumerate() {
                            let y = row as i32 * 20;
                            assert!(c.ascii_run(0, y, Font::Mono, 0x111111, b"ab"));
                            if batched {
                                c.underline_pattern(kind, 0, [0, y, 37, 20], 0xcc2233);
                                c.underline_pattern(kind, 0, [37, y, 1323, 20], 0xcc2233);
                            } else {
                                paint::underline_segments(
                                    kind,
                                    0,
                                    [0, y, 1360, 20],
                                    |x, y, w, h| c.rect(x, y, w, h, 0, 0xcc2233),
                                );
                            }
                        }
                    })
                };
                let expected = draw(false);
                assert!(expected.iter().any(|&p| p[0] > p[1]));
                assert!(expected == draw(true), "scale {scale}");
            }
        });
    }

    #[test]
    fn alternating_inks_reuse_space_and_match_immediate_drawing() {
        autoreleasepool(|_| {
            let mut a = crate::app::tests::app();
            let fonts = test_fonts();
            let cw = a.font.cell_width();
            let palette = [0x912345, 0x4455ee, 0x123456, 0xabcdef, 0x00ff00, 0xee9900];
            a.width = 400 * cw + a.left() + 2 * PAD;
            a.tab_mut().term = hayatty_vt::Terminal::new(400, 8, Default::default());
            a.tab_mut().term.feed(
                "\x1b[31mabcd\x1b[32mefgh\x1b[33mijkl\x1b[34mmnop\x1b[35mqrst\x1b[36muvwx\r\n\
                 \x1b[1;4;44mBold\x1b[0m日本語\x1b[9mstrike"
                    .as_bytes(),
            );
            a.selection = Some(crate::app::Selection::Drag((0, 5), (1, 2)));
            let pixels = |immediate: bool| {
                bitmap(a.width as usize, 256, 1, || {
                    let mut surface = surface(&a.font, &fonts);
                    surface.immediate = immediate;
                    surface.rect(0, 0, a.width, 256, 0, a.colors().base);
                    // 384 letters per row, in four-character runs. The two excess inks
                    // alternate in the last slot without evicting the first four.
                    for (row, expected) in [4, 4, 6, 4, 5, 36].into_iter().enumerate() {
                        surface.ink_draws = 0;
                        for i in 0..96 {
                            assert!(surface.ascii_run(
                                2 + 4 * i as i32 * cw,
                                row as i32 * 15,
                                Font::Mono,
                                palette[i % (row + 1)],
                                b"abcd"
                            ));
                        }
                        surface.flush_ascii();
                        assert_eq!(surface.ink_draws, if immediate { 96 } else { expected });
                    }
                    paint::terminal_rows(&a, &mut surface, 0..2);
                })
            };
            assert!(pixels(false) == pixels(true));
        });
    }

    // 使い回す色は、NSColor の setFill で毎回設定する色と同じ画素になる。
    #[test]
    fn reused_fill_colors_match_appkit_fills() {
        autoreleasepool(|_| {
            let mut colors = FrameColors::default();
            let first: *const CGColor = colors.get(0xcc241d);
            assert!(std::ptr::eq(first, colors.get(0xcc241d)));

            let a = crate::app::tests::app();
            let fonts = test_fonts();
            let (cw, line) = (a.font.cell_width(), a.font.line_height());
            // 最初の 2 色は、控えの同じ場所を取り合う。
            let colors = [0xcc241d, 0x1d2022, 0xcc241d, 0xd8dee9, 0x2e8b57, 0x0000ff];
            let (w, h) = (10 * cw, colors.len() as i32 * line);
            for deep in [false, true] {
                let bytes = bitmap_bytes(w as usize, h as usize, 1., deep, || {
                    let mut c = surface(&a.font, &fonts);
                    for (y, color) in (0..).step_by(line as usize).zip(colors) {
                        // どの塗りの前にも、別の色を設定しておく。
                        let other = 0xff00ff;
                        assert!(c.ascii_run(0, y, Font::Mono, other, b"ab"));
                        c.rect(2 * cw, y, cw, line, 0, color);
                        c.rect(3 * cw, y, cw, line, 0, other);
                        c.rect(4 * cw, y, cw, line, 2, color);
                        c.rect(5 * cw, y, cw, line, 0, other);
                        c.text(6 * cw, y, Font::Mono, color, "\u{e0b0}");
                        rgb(color).setFill();
                        NSBezierPath::fillRect(rect(8 * cw, y, cw, line));
                    }
                });
                let size = if deep { 8 } else { 4 };
                let pixel = |cell: i32, row: usize| {
                    let (x, y) = (cell * cw + cw / 3, row as i32 * line + line / 2);
                    &bytes[(y * w + x) as usize * size..][..size]
                };
                for (row, color) in colors.into_iter().enumerate() {
                    for (cell, shape) in [(2, "rect"), (4, "rounded"), (6, "triangle")] {
                        assert_eq!(
                            pixel(cell, row),
                            pixel(8, row),
                            "{shape} {color:06x}, deep {deep}"
                        );
                    }
                }
            }
        });
    }

    // 背景の矩形は、左に控えた文字を区切らない。
    #[test]
    fn colored_backgrounds_keep_one_draw_per_ink_in_a_row() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            // 選択していないときと、選択したときの回数。
            let rows = [
                ("\x1b[41mabcd\x1b[42mefgh\x1b[43mijkl\x1b[0mmnop", [1, 1]),
                (
                    "\x1b[48;5;22;31mabc \x1b[32mdef \x1b[33mghi \x1b[34mjkl \x1b[35mmno \x1b[31mpqr",
                    [5, 5],
                ),
                ("\x1b[1;41mabcd\x1b[42mefgh\x1b[43mijkl", [1, 1]),
                ("\x1b[7mabcd\x1b[31mefgh\x1b[32mijkl", [1, 1]),
                ("\x1b[41mabcd日本\x1b[42mef()\x1b[43m語ij", [1, 1]),
                // 装飾は自分の文字に重なるので、そこまでの文字を先に描く。
                ("\x1b[41mabcd\x1b[4;42mefgh\x1b[24;43mijkl", [2, 2]),
                (
                    "\x1b[41mabcd\x1b[9;42mefgh\x1b[29;53;43mijkl\x1b[55;44mmnop",
                    [3, 3],
                ),
                // 隣のセルとの境目に触れる文字は、矩形をはさむときだけ区切る。
                ("\x1b[31mwwww\x1b[32mwwww\x1b[31mwwww", [2, 3]),
                (
                    "\x1b[41mw\x1b[42mw\x1b[0;31mw\x1b[32mw\x1b[31mw\x1b[32mw",
                    [4, 6],
                ),
                // 背景の左の色が、右の文字だけの所で領域をふさいだままにならない。
                (
                    "\x1b[31ma\x1b[32mb\x1b[33mc\x1b[34md\x1b[35me\x1b[41;37mf\x1b[0;36mg\x1b[90mh\x1b[36mg\x1b[90mh\x1b[36mg\x1b[90mh",
                    [8, 9],
                ),
            ];
            for selected in [false, true] {
                let mut a = crate::app::tests::app();
                a.font.terminal_size = 13;
                a.tab_mut().term = hayatty_vt::Terminal::new(80, rows.len(), Default::default());
                let text = rows.map(|(text, _)| text).join("\x1b[0m\r\n");
                a.tab_mut().term.feed(text.as_bytes());
                if selected {
                    a.selection = Some(crate::app::Selection::Drag((0, 2), (rows.len() - 1, 8)));
                }
                bitmap(a.width as usize, a.height as usize, 1, || {
                    let mut c = surface(&a.font, &fonts);
                    for (row, (text, expected)) in rows.into_iter().enumerate() {
                        c.ink_draws = 0;
                        paint::terminal_rows(&a, &mut c, row..row + 1);
                        c.flush_ascii();
                        let expected = expected[usize::from(selected)];
                        assert_eq!(c.ink_draws, expected, "selected {selected}, {text:?}");
                    }
                });
            }
        });
    }

    // 背景と文字の順序を入れ替えても、1 区間ずつ順に描いた画素から変わらない。
    #[test]
    fn colored_rows_match_immediate_drawing_in_both_color_depths() {
        autoreleasepool(|_| {
            let fonts = test_fonts();
            // 隣のセルとの境目に触れる字形を含めて、すべての ASCII を色と背景を変えて並べる。
            let every = |step: usize, bold: &str| {
                (0..94)
                    .map(|i| {
                        let ch = char::from(b'!' + (i * step % 94) as u8);
                        let (ink, back) = (31 + i % 3, 44 + i % 4);
                        format!("\x1b[{bold}{ink};{back}m{ch}")
                    })
                    .collect::<String>()
            };
            let rows = [
                "\x1b[41mabcd\x1b[42mefgh\x1b[43mijkl\x1b[0mmnop".into(),
                "\x1b[48;5;22m\x1b[31mabc \x1b[32mdef \x1b[33mghi \x1b[34mjkl \x1b[35mmno \x1b[36mpqr "
                    .repeat(3),
                "\x1b[1;41mBold\x1b[22;44mthin\x1b[1;32;43mWQ@#\x1b[0;42m_w".repeat(4),
                (1..=5)
                    .map(|n| format!("\x1b[4:{n};4{n}mgjyW_\x1b[58;5;{};4{}m日q", 9 + n, 6 - n))
                    .collect::<String>()
                    .repeat(2),
                "\x1b[9;41mstrike\x1b[53;42mboth\x1b[29;43mover\x1b[0m".repeat(4),
                "\x1b[3;41mfjW\x1b[23;42mplain\x1b[3;43m日本\x1b[1;44mfj\x1b[0mWj ".repeat(4),
                "\x1b[7mreverse\x1b[31mred\x1b[0;2;45mdim\x1b[0m".repeat(4),
                "\x1b[44;33m╭──╮\x1b[41mabcd\x1b[42m╰──╯\x1b[0mab".repeat(4),
                "\x1b[43m日本\x1b[44m語W\x1b[41mM件\x1b[42mj、\x1b[0mW".repeat(5),
                "\x1b[41mab⣿⣷\x1b[42m⣯⣟W\x1b[0m⠁".repeat(6),
                "\x1b[41ma▁▂▃\x1b[42;33m▄▅▆▇█b\x1b[0m▌░▒▓▀".repeat(5),
                "\x1b[44m main \x1b[34;42m\u{e0b0}\x1b[30m src \x1b[0m\u{e0b2}é→".repeat(4),
                every(1, ""),
                every(5, ""),
                every(1, "1;"),
                every(93, "1;"),
                "\x1b[31mW\x1b[32mW\x1b[33mW\x1b[34mW\x1b[35mW \x1b[41;36mab".into(),
                "\x1b[41m_\x1b[42m＿\x1b[43m_".into(),
            ]
            .join("\x1b[0m\r\n");
            let count = 18;
            for state in ["plain", "selected", "searched", "composing", "cursor"] {
                let mut a = crate::app::tests::app();
                // 書体と同じ大きさのセルにする。広いセルでは、隣までにじまない。
                a.font.terminal_size = 13;
                a.tab_mut().term = hayatty_vt::Terminal::new(100, count, Default::default());
                a.tab_mut().term.feed(rows.as_bytes());
                let _output = crate::app::tests::connect_output(a.tab_mut());
                a.focused = true;
                match state {
                    "selected" => {
                        a.selection = Some(crate::app::Selection::Drag((0, 5), (count - 2, 31)));
                    }
                    "searched" => {
                        a.toggle_history_search();
                        a.write("gh");
                        a.handle_wake();
                        assert!(a.search_range().is_some());
                    }
                    "composing" => {
                        a.tab_mut().term.feed(b"\x1b[2;7H");
                        a.marked.push_str("へんかん ab");
                    }
                    "cursor" => a.tab_mut().term.feed(b"\x1b[2 q\x1b[3;12H"),
                    _ => a.tab_mut().term.feed(b"\x1b[6 q\x1b[1;14H"),
                }
                for (scale, deep) in [(1, false), (1, true), (2, false), (2, true)] {
                    let (w, h) = (a.width as usize * scale, a.height as usize * scale);
                    let pixels = |immediate: bool| {
                        bitmap_bytes(w, h, scale as f64, deep, || {
                            let mut c = surface(&a.font, &fonts);
                            c.immediate = immediate;
                            c.rect(0, 0, a.width, a.height, 0, a.colors().base);
                            paint::terminal_rows(&a, &mut c, 0..count);
                        })
                    };
                    let (grouped, single) = (pixels(false), pixels(true));
                    let size = if deep { 8 } else { 4 };
                    let differ = grouped
                        .chunks(size)
                        .zip(single.chunks(size))
                        .position(|(p, q)| p != q)
                        .map(|i| (i % w / scale, i / w / scale));
                    assert_eq!(differ, None, "{state}, {scale}x, deep {deep}");
                }
            }
        });
    }

    // 色の違う文字が触れ合う行では、まとめて描くと、1 文字ずつ描いた画素とはもともと違う。
    // それでも、矩形のたびに控えを描き切る順序からは変わらない。
    #[test]
    fn rows_match_flushing_before_every_rectangle() {
        autoreleasepool(|_| {
            let mut rows = vec![
                "a \x1b[41mc.\x1b[0;31mW\x1b[32mW\x1b[31mW\x1b[32mW\x1b[31mW".to_owned(),
                "a \x1b[41mc.\x1b[0;31m_\x1b[32m＿\x1b[31m_\x1b[32m＿".to_owned(),
                "\x1b[31mW\x1b[32mW\x1b[33mW\x1b[34mW\x1b[35mW \x1b[41;36mab".to_owned(),
                "\x1b[31ma\x1b[32ma\x1b[41m \x1b[0;32m.\x1b[31mW\x1b[32mW".to_owned(),
            ];
            // 隣に触れる字形を多めに、色と背景を決まった乱数で並べる。
            let mut seed = 0x2545_f491_u32;
            let mut pick = |n: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 8) as usize % n
            };
            let parts = ["W", "_", "w", "ab", "＿", "M@", " ", "日", "jy", "mgW_"];
            let mut random = |length| -> String {
                let (inks, back) = (2 + pick(6), 1 + pick(8));
                let row = (0..length).map(|_| {
                    let back = match pick(back) {
                        0 => 41 + pick(4),
                        _ => 49,
                    };
                    let part = parts[pick(parts.len())];
                    format!("\x1b[{};{back}m{part}", 30 + pick(inks))
                });
                row.collect()
            };
            for _ in 0..61 {
                rows.push(random(18));
            }
            // 1 色の控えが、途中であふれる長さの行。
            let long = (0..8).map(|_| random(250)).collect();
            // 12 ポイントの `{` のインクはセルの右端で終わり、続く `＿` が左からそこへにじむ。
            let edge = vec!["\x1b[31m{\x1b[32;41m＿".to_owned()];
            for (points, columns, rows) in [(13, 60, rows), (13, 700, long), (12, 60, edge)] {
                let fonts = sized_fonts(points, points);
                let count = rows.len();
                let mut a = crate::app::tests::app();
                a.font.terminal_size = points;
                a.width = a.left() + (columns as i32 + 2) * a.font.cell_width();
                a.tab_mut().term = hayatty_vt::Terminal::new(columns, count, Default::default());
                a.tab_mut().term.feed(rows.join("\x1b[0m\r\n").as_bytes());
                assert_eq!(a.tab().term.history().line_count(), 0, "a row wrapped");
                let line = a.font.line_height() as usize;
                let height = TOP as usize + count * line;
                for (scale, deep) in [(1, false), (1, true), (2, false), (2, true)] {
                    let (w, h) = (a.width as usize * scale, height * scale);
                    let pixels = |split: bool| {
                        bitmap_bytes(w, h, scale as f64, deep, || {
                            let mut c = surface(&a.font, &fonts);
                            c.split_at_rects = split;
                            c.rect(0, 0, a.width, height as i32, 0, a.colors().base);
                            paint::terminal_rows(&a, &mut c, 0..count);
                        })
                    };
                    let size = if deep { 8 } else { 4 };
                    let (kept, split) = (pixels(false), pixels(true));
                    let differ = kept
                        .chunks(w * size)
                        .zip(split.chunks(w * size))
                        .position(|(p, q)| p != q)
                        .map(|y| &rows[(y / scale - TOP as usize) / line]);
                    assert_eq!(differ, None, "{points} pt, {scale}x, deep {deep}");
                }
            }
        });
    }

    #[test]
    fn grouped_ascii_preserves_ink_order_across_overlays_and_overlapping_positions() {
        autoreleasepool(|_| {
            const W: usize = 256;
            const H: usize = 64;
            let settings = crate::preferences::Fonts::defaults();
            let cw = settings.cell_width();
            let set = test_fonts();
            let pixels = |immediate: bool| {
                bitmap(W, H, 1, || {
                    let mut surface = surface(&settings, &set);
                    surface.rect(0, 0, W as i32, H as i32, 0, 0x101820);
                    let run = |s: &mut AppKitSurface<'_>, col, y, face, ink, text: &[u8]| {
                        assert!(s.ascii_run(2 + col * cw, y, face, ink, text));
                        if immediate {
                            s.flush_ascii();
                        }
                    };
                    let red = 0xc03020;
                    let green = 0x40e070;
                    for (col, ink) in [(0, red), (4, green), (8, red)] {
                        run(&mut surface, col, 1, Font::Mono, ink, b"abcd");
                    }
                    if !immediate {
                        assert_eq!(surface.inks.each_ref().map(|b| b.len), [8, 4, 0, 0, 0]);
                    }
                    run(&mut surface, 12, 1, Font::Mono, 0xf0b020, b"ij");
                    surface.rect(2, 3, 12 * cw, 3, 0, 0x8040b0);
                    run(&mut surface, 1, 1, Font::Bold, green, b"AB");
                    run(&mut surface, 0, 1, Font::Bold, red, b"FG");
                    run(&mut surface, 0, 24, Font::Mono, red, b"12");
                    surface.text(2 + cw, 24, Font::Mono, green, "界");
                    run(&mut surface, 4, 24, Font::Mono, red, b"34");
                    assert!(surface.wide_run(2 + 6 * cw, 24, Font::Mono, green, "東京"));
                    run(&mut surface, 10, 24, Font::Mono, red, b"5");
                    if !immediate {
                        assert_eq!(surface.inks[0].len, 3);
                    }
                    // Compare a hit at a different position and ink to an uncached draw.
                    if immediate {
                        surface.wide = Default::default();
                    }
                    assert!(surface.wide_run(2 + 4 * cw, 24, Font::Mono, red, "東京"));
                    assert!(surface.row.is_none());
                    if !immediate {
                        assert_eq!(surface.next_wide, 1);
                    }
                    assert!(surface.wide_run(2 + 12 * cw, 24, Font::Bold, green, "東京"));
                    assert!(surface.wide_run(2 + 16 * cw, 24, Font::Mono, green, "日本"));
                    if !immediate {
                        assert_eq!(surface.next_wide, 3);
                    }
                    drop(surface);
                })
            };
            assert!(pixels(true) == pixels(false));
        });
    }

    // Render both paths to the same flipped, synthetic surface. Exercise a capital
    // with a distinct top and a descender to catch mirrored or shifted glyphs.
    #[test]
    fn runs_match_single_glyph_baselines_and_grid_positions() {
        autoreleasepool(|_| {
            const W: usize = 128;
            const H: usize = 64;
            let space = CGColorSpace::new_device_gray().unwrap();
            // SAFETY: Core Graphics owns the 8-bit grayscale buffer until cg drops.
            let cg =
                unsafe { CGBitmapContextCreate(std::ptr::null_mut(), W, H, 8, W, Some(&space), 0) }
                    .unwrap();
            CGContext::translate_ctm(Some(&cg), 0.0, H as f64);
            CGContext::scale_ctm(Some(&cg), 1.0, -1.0);
            let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&graphics));
            let layout = NSLayoutManager::new();
            let symbols = crate::symbol_fonts::SymbolFonts::from_config(&Default::default());
            for (name, text, step) in [
                ("Menlo", "Fg=>iMW", 15),
                ("Menlo-Bold", "Fg=>iMW", 15),
                // Core Text may choose different fallback faces for Han and kana.
                ("Menlo", "東京", 22),
                ("Menlo", "件", 22),
                ("Menlo", "]", 15),
                ("Menlo-Bold", "東京", 22),
                ("HiraginoSans-W3", "日本語あア", 22),
            ] {
                let face = NSFont::fontWithName_size(&NSString::from_str(name), 16.0).unwrap();
                let font: &CTFont = (*face).as_ref();
                // SAFETY: the attribute values match their AppKit keys.
                let attrs = unsafe {
                    NSDictionary::<NSString, AnyObject>::from_slices(
                        &[NSFontAttributeName, NSForegroundColorAttributeName],
                        &[&face, &rgb(0xffffff)],
                    )
                };
                rgb(0).setFill();
                NSBezierPath::fillRect(rect(0, 0, W as i32, H as i32));
                let baseline = 21.0;
                let origin = NSPoint::new(4.0, baseline);
                let matrix = CGContext::text_matrix(Some(&cg));
                let mut pass = GlyphPass::current().unwrap();
                if text.is_ascii() {
                    let glyphs = AsciiGlyphs::for_font(font, baseline, 32);
                    for (i, part) in text.as_bytes().chunks(3).enumerate() {
                        let pos =
                            NSPoint::new(origin.x + f64::from(step) * 3.0 * i as f64, origin.y);
                        assert!(glyphs.draw(
                            font,
                            &mut pass,
                            pos,
                            step,
                            &rgb(0xffffff).CGColor(),
                            part
                        ));
                    }
                } else {
                    assert!(
                        with_glyphs(&face, &symbols, text, |font, glyphs| {
                            draw_glyphs(
                                font,
                                &mut pass,
                                origin,
                                step,
                                &rgb(0xffffff).CGColor(),
                                glyphs,
                            );
                        }),
                        "{name} {text}"
                    );
                }
                pass.finish();
                assert_eq!(CGContext::text_matrix(Some(&cg)), matrix);
                let y = baseline + 32.0 - layout.defaultBaselineOffsetForFont(&face);
                for (i, ch) in text.chars().enumerate() {
                    let s = NSString::from_str(&ch.to_string());
                    let x = (4 + step * i as i32) as f64;
                    // SAFETY: the attributes above hold the matching font and ink.
                    unsafe {
                        s.drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attrs));
                    }
                }
                CGContext::flush(Some(&cg));
                let data = CGBitmapContextGetData(Some(&cg));
                assert!(!data.is_null());
                // SAFETY: cg remains live, W bytes per row, no drawing during inspection.
                let pixels = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), W * H) };

                let step = step as usize;
                let bounds = |i: usize, half: usize| {
                    let mut b = [W, H, 0, 0];
                    for y in 0..32 {
                        for x in 4 + i * step..4 + (i + 1) * step {
                            if pixels[(y + half * 32) * W + x] > 96 {
                                b[0] = b[0].min(x);
                                b[1] = b[1].min(y);
                                b[2] = b[2].max(x);
                                b[3] = b[3].max(y);
                            }
                        }
                    }
                    b
                };
                for i in 0..text.chars().count() {
                    let (a, b) = (bounds(i, 0), bounds(i, 1));
                    assert!(a[0] < W && b[0] < W, "{name} {i} {a:?} {b:?}");
                    assert!(
                        a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 1),
                        "{name} {i} {a:?} {b:?}"
                    );
                }
            }
            NSGraphicsContext::restoreGraphicsState_class();
        });
    }
}
