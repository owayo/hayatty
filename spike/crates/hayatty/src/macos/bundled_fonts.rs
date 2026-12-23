//! Read single-face TTFs directly. Registering the files would change font
//! matching for user preferences and other AppKit views in this process.
use objc2::{Message, rc::Retained};
use objc2_app_kit::NSFont;
use objc2_core_text::{CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromURL};
use objc2_foundation::NSURL;
use std::{
    cell::{Cell, RefCell},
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
    Bundled([Retained<NSFont>; 2]),
}

impl Latin {
    // Looking up an installed face opens it. Ask only when the answer matters.
    fn resolve(
        prefer_bundled: bool,
        installed: impl Fn() -> bool,
        folder: impl FnOnce() -> Option<PathBuf>,
    ) -> Self {
        if !prefer_bundled && installed() {
            return Self::System(FIRA);
        }
        // Use both files or neither. NSFontManager cannot make a directly
        // loaded regular face bold by searching for a registered sibling.
        if let Some(dir) = folder()
            && let Some(regular) = load(&dir.join("FiraCode-Regular.ttf"), FIRA, 13.0)
            && let Some(bold) = load(&dir.join("FiraCode-Bold.ttf"), BOLD, 13.0)
        {
            return Self::Bundled([regular, bold]);
        }
        Self::System(if prefer_bundled && installed() {
            FIRA
        } else {
            "Menlo"
        })
    }

    fn name(&self) -> &'static str {
        match self {
            Self::System(name) => name,
            Self::Bundled(_) => FIRA,
        }
    }

    fn pair(&mut self, size: f64) -> Option<[Retained<NSFont>; 2]> {
        let Self::Bundled(faces) = self else {
            return None;
        };
        // Keep only the current size. Cell measurement and drawing share the pair.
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
    static PREFERRED: Cell<bool> = const { Cell::new(false) };
    static LATIN: RefCell<Option<Latin>> = const { RefCell::new(None) };
}

/// Choose between the files in the app bundle and installed fonts of the same name.
/// The next lookup resolves the face again, so fonts installed meanwhile are found.
pub(crate) fn prefer(bundled: bool) {
    PREFERRED.set(bundled);
    LATIN.take();
}

fn with_latin<T>(read: impl FnOnce(&mut Latin) -> T) -> T {
    LATIN.with_borrow_mut(|slot| {
        read(slot.get_or_insert_with(|| {
            Latin::resolve(PREFERRED.get(), || super::installed(FIRA), directory)
        }))
    })
}

pub(crate) fn default_latin() -> &'static str {
    with_latin(|latin| latin.name())
}

/// The bundled and installed copies share one name. Tell which one is in use.
pub(crate) fn in_use(name: &str) -> bool {
    name == FIRA && with_latin(|latin| matches!(latin, Latin::Bundled(_)))
}

pub(super) fn latin(name: &str, size: f64) -> Option<[Retained<NSFont>; 2]> {
    if name != FIRA {
        return None;
    }
    with_latin(|latin| latin.pair(size))
}

pub(crate) fn is_symbols(name: &str) -> bool {
    matches!(name, "Symbols Nerd Font Mono" | SYMBOLS)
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
        let mut installed = Latin::resolve(false, || true, || panic!("opened the bundle"));
        assert_eq!(installed.name(), FIRA);
        assert!(installed.pair(13.0).is_none());
        assert!(latin("Menlo", 13.0).is_none());
    }

    #[test]
    fn bundled_latin_uses_both_real_weights_at_the_terminal_size() {
        let mut latin = Latin::resolve(false, || false, || Some(assets()));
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
    fn preferring_the_bundle_does_not_look_for_an_installed_face() {
        let mut latin = Latin::resolve(true, || panic!("looked it up"), || Some(assets()));
        assert_eq!(latin.name(), FIRA);
        assert!(latin.pair(13.0).is_some());
        assert!(is_symbols("Symbols Nerd Font Mono") && is_symbols("SymbolsNFM"));
        assert!(!is_symbols("Symbols Nerd Font") && !is_symbols(FIRA));
    }

    #[test]
    fn changing_the_preference_resolves_the_latin_face_again() {
        for bundled in [true, false] {
            LATIN.replace(Some(Latin::Bundled([
                load(&assets().join("FiraCode-Regular.ttf"), FIRA, 13.0).unwrap(),
                load(&assets().join("FiraCode-Bold.ttf"), BOLD, 13.0).unwrap(),
            ])));
            assert!(in_use(FIRA) && !in_use("Menlo"));
            prefer(bundled);
            // A bare test executable has no bundle, so only an installed face remains.
            assert!(!in_use(FIRA));
            let expected = if super::super::installed(FIRA) {
                FIRA
            } else {
                "Menlo"
            };
            assert_eq!(default_latin(), expected);
        }
    }

    #[test]
    fn a_missing_bold_face_also_disables_the_bundled_regular_face() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("hayatty-fonts-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let regular = dir.join("FiraCode-Regular.ttf");
        fs::copy(assets().join("FiraCode-Regular.ttf"), &regular).unwrap();
        let mut source = Latin::resolve(false, || false, || Some(dir.clone()));
        fs::remove_file(regular).unwrap();
        fs::remove_dir(dir).unwrap();
        assert_eq!(source.name(), "Menlo");
        assert!(source.pair(13.0).is_none());
    }

    #[test]
    fn missing_invalid_or_wrong_weight_files_use_the_system_fallback() {
        for (prefer_bundled, installed, name) in [
            (false, false, "Menlo"),
            (true, false, "Menlo"),
            (true, true, FIRA),
        ] {
            let mut missing = Latin::resolve(
                prefer_bundled,
                || installed,
                || Some(assets().join("missing")),
            );
            assert_eq!(missing.name(), name);
            assert!(missing.pair(13.0).is_none());
        }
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
