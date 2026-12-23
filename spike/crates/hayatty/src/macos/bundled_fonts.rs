//! Read single-face TTFs directly. Registering the files would change font
//! matching for user preferences and other AppKit views in this process.
use objc2::{Message, rc::Retained};
use objc2_app_kit::NSFont;
use objc2_core_text::{CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromURL};
use objc2_foundation::NSURL;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

const FIRA: &str = "FiraCode-Regular";
const BOLD: &str = "FiraCode-Bold";
const SYMBOLS: &str = "SymbolsNFM";

fn bundle_directory(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    if !bin.ends_with("Contents/MacOS") {
        return None;
    }
    Some(bin.parent()?.join("Resources/fonts"))
}

fn directory() -> Option<PathBuf> {
    bundle_directory(&std::env::current_exe().ok()?)
}

fn load(path: &Path, expected: &str, size: f64) -> Option<Retained<NSFont>> {
    let url = NSURL::from_file_path(path)?;
    // SAFETY: the file URL lives through the call. Core Text returns only
    // CTFontDescriptors, or null for an unreadable or invalid file.
    let font = unsafe {
        let descriptors = CTFontManagerCreateFontDescriptorsFromURL((*url).as_ref())?;
        let descriptor = descriptors.cast_unchecked::<CTFontDescriptor>().get(0)?;
        CTFont::with_font_descriptor(&descriptor, size, std::ptr::null())
    };
    let face: &NSFont = (*font).as_ref();
    // Reject substituted faces (including an accidental duplicate weight).
    (face.fontName().to_string() == expected).then(|| face.retain())
}

enum Latin {
    System(&'static str),
    Bundled(RefCell<[Retained<NSFont>; 2]>),
}

impl Latin {
    fn resolve(installed: bool, folder: impl FnOnce() -> Option<PathBuf>) -> Self {
        if installed {
            return Self::System(FIRA);
        }
        // Use both files or neither. NSFontManager cannot make a directly
        // loaded regular face bold by searching for a registered sibling.
        if let Some(dir) = folder()
            && let Some(regular) = load(&dir.join("FiraCode-Regular.ttf"), FIRA, 13.0)
            && let Some(bold) = load(&dir.join("FiraCode-Bold.ttf"), BOLD, 13.0)
        {
            return Self::Bundled(RefCell::new([regular, bold]));
        }
        Self::System("Menlo")
    }

    fn name(&self) -> &'static str {
        match self {
            Self::System(name) => name,
            Self::Bundled(_) => FIRA,
        }
    }

    fn pair(&self, size: f64) -> Option<[Retained<NSFont>; 2]> {
        let Self::Bundled(faces) = self else {
            return None;
        };
        // Keep only the current size. Cell measurement and drawing share the pair.
        let mut faces = faces.borrow_mut();
        if faces[0].pointSize() != size {
            for face in faces.iter_mut() {
                let font: &CTFont = (**face).as_ref();
                // SAFETY: a null matrix and no extra attributes change only the size.
                let resized = unsafe { font.copy_with_attributes(size, std::ptr::null(), None) };
                let resized: &NSFont = (*resized).as_ref();
                *face = resized.retain();
            }
        }
        Some(faces.clone())
    }
}

thread_local! {
    static LATIN: Latin = Latin::resolve(super::installed(FIRA), directory);
}

pub(crate) fn default_latin() -> &'static str {
    LATIN.with(Latin::name)
}

pub(super) fn latin(name: &str, size: f64) -> Option<[Retained<NSFont>; 2]> {
    if name != FIRA {
        return None;
    }
    LATIN.with(|latin| latin.pair(size))
}

pub(crate) fn symbols(size: f64) -> Option<Retained<NSFont>> {
    symbols_at(&directory()?, size)
}

fn symbols_at(dir: &Path, size: f64) -> Option<Retained<NSFont>> {
    load(&dir.join("SymbolsNerdFontMono-Regular.ttf"), SYMBOLS, size)
}

#[cfg(test)]
fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/fonts")
}

#[cfg(test)]
pub(crate) fn test_symbols(size: f64) -> Option<Retained<NSFont>> {
    symbols_at(&assets(), size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_paths_are_relative_to_the_bundle_only() {
        assert_eq!(
            bundle_directory(Path::new("/Apps/端末 Editor.app/Contents/MacOS/hayatty")),
            Some(PathBuf::from(
                "/Apps/端末 Editor.app/Contents/Resources/fonts"
            ))
        );
        assert_eq!(
            bundle_directory(Path::new("/tmp/target/release/hayatty")),
            None
        );
    }

    #[test]
    fn installed_fira_and_explicit_menlo_skip_the_bundle() {
        let installed = Latin::resolve(true, || panic!("opened the bundle"));
        assert_eq!(installed.name(), FIRA);
        assert!(installed.pair(13.0).is_none());
        assert!(latin("Menlo", 13.0).is_none());
    }

    #[test]
    fn bundled_latin_uses_both_real_weights_at_the_terminal_size() {
        let latin = Latin::resolve(false, || Some(assets()));
        assert_eq!(latin.name(), FIRA);
        for size in [13.0, 19.0] {
            let [regular, bold] = latin.pair(size).unwrap();
            assert_eq!(regular.fontName().to_string(), FIRA);
            assert_eq!(bold.fontName().to_string(), BOLD);
            assert_eq!((regular.pointSize(), bold.pointSize()), (size, size));
            let reused = latin.pair(size).unwrap();
            assert!(std::ptr::eq(&*regular, &*reused[0]));
            assert!(std::ptr::eq(&*bold, &*reused[1]));
        }
    }

    #[test]
    fn a_missing_bold_face_also_disables_the_bundled_regular_face() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("hayatty-fonts-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let regular = dir.join("FiraCode-Regular.ttf");
        fs::copy(assets().join("FiraCode-Regular.ttf"), &regular).unwrap();
        let source = Latin::resolve(false, || Some(dir.clone()));
        fs::remove_file(regular).unwrap();
        fs::remove_dir(dir).unwrap();
        assert_eq!(source.name(), "Menlo");
        assert!(source.pair(13.0).is_none());
    }

    #[test]
    fn missing_invalid_or_wrong_weight_files_use_the_system_fallback() {
        let missing = Latin::resolve(false, || Some(assets().join("missing")));
        assert_eq!(missing.name(), "Menlo");
        assert!(missing.pair(13.0).is_none());
        assert!(load(&assets().join("../../LICENSE"), FIRA, 13.0).is_none());
        assert!(load(&assets().join("FiraCode-Regular.ttf"), BOLD, 13.0).is_none());
    }

    #[test]
    fn bundled_symbols_cover_both_private_use_planes() {
        let face = symbols_at(&assets(), 16.0).unwrap();
        let coverage = face.coveredCharacterSet();
        for ch in ['\u{f126}', '\u{f0e7}', '\u{f035b}', '\u{ee9c}'] {
            assert!(coverage.longCharacterIsMember(ch as u32), "{ch:?}");
        }
        assert!(symbols_at(&assets().join("missing"), 16.0).is_none());
    }
}
