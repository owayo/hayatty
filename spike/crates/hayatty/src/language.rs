//! UI text only. Never change the process locale or the shell environment.
use toml_edit::DocumentMut;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    #[default]
    Auto,
    Japanese,
    English,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Label(pub &'static str, pub &'static str);

impl Label {
    pub fn get(self) -> &'static str {
        if english() { self.1 } else { self.0 }
    }
}

macro_rules! label {
    ($ja:literal, $en:literal $(,)?) => {
        $crate::language::Label($ja, $en)
    };
}
macro_rules! tr {
    ($ja:literal, $en:literal $(,)?) => {
        $crate::language::Label($ja, $en).get()
    };
}
macro_rules! tr_format {
    ($ja:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::language::english() {
            format!($en $(, $arg)*)
        } else {
            format!($ja $(, $arg)*)
        }
    };
}
#[cfg(windows)]
macro_rules! tr_wide {
    ($ja:literal, $en:literal $(,)?) => {
        if $crate::language::english() {
            w!($en)
        } else {
            w!($ja)
        }
    };
}

#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(test))]
static ENGLISH: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn english() -> bool {
    #[cfg(not(test))]
    return ENGLISH.load(Ordering::Relaxed);
    #[cfg(test)]
    ENGLISH.get()
}

pub const KEY: &str = "display-language";
pub const TOP: i32 = 94;
pub const HEIGHT: i32 = 32;
pub const BUTTONS: [(i32, i32, Choice, Label); 3] = [
    (176, 104, Choice::Auto, label!("自動判定", "Auto")),
    (284, 92, Choice::Japanese, label!("日本語", "日本語")),
    (380, 100, Choice::English, label!("English", "English")),
];

impl Choice {
    pub fn read(config: &DocumentMut) -> Self {
        match config.get(KEY).and_then(|item| item.as_str()) {
            Some("ja") => Self::Japanese,
            Some("en") => Self::English,
            _ => Self::Auto,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Japanese => "ja",
            Self::English => "en",
        }
    }

    fn resolve(self, preferred: impl FnOnce() -> Option<Self>) -> Self {
        match self {
            Self::Auto => preferred().unwrap_or(Self::English),
            explicit => explicit,
        }
    }

    pub fn apply(self) {
        let en = self.resolve(preferred) == Self::English;
        #[cfg(not(test))]
        ENGLISH.store(en, Ordering::Relaxed);
        #[cfg(test)]
        ENGLISH.set(en);
    }
}

fn supported(tag: &str) -> Option<Choice> {
    let language = tag.split(['-', '_']).next()?;
    if language.eq_ignore_ascii_case("ja") {
        Some(Choice::Japanese)
    } else if language.eq_ignore_ascii_case("en") {
        Some(Choice::English)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn preferred() -> Option<Choice> {
    let languages = objc2_foundation::NSLocale::preferredLanguages();
    (0..languages.count()).find_map(|i| supported(&languages.objectAtIndex(i).to_string()))
}

#[cfg(windows)]
fn preferred() -> Option<Choice> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut size) = (0, 0);
    // SAFETY: first query the required UTF-16 length, then provide that many
    // writable units. A concurrent preference change can fail the second call.
    unsafe {
        if GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut size,
        ) == 0
            || size == 0
        {
            return None;
        }
        let mut tags = vec![0; size as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, tags.as_mut_ptr(), &mut size)
            == 0
        {
            return None;
        }
        tags.split(|unit| *unit == 0)
            .take(count as usize)
            .find_map(|tag| supported(&String::from_utf16_lossy(tag)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_fallback_and_config_round_trip() {
        for contents in [
            "",
            "sidebar = false",
            "display-language = 'fr'",
            "display-language = 2",
        ] {
            assert_eq!(Choice::read(&contents.parse().unwrap()), Choice::Auto);
        }
        for (tags, expected) in [
            (&["fr", "ja-JP", "en"][..], Choice::Japanese),
            (&["EN_gb", "ja"][..], Choice::English),
            (&["javanese", "de-DE"][..], Choice::English),
            (&[][..], Choice::English),
        ] {
            assert_eq!(
                Choice::Auto.resolve(|| tags.iter().find_map(|tag| supported(tag))),
                expected
            );
        }
        for choice in [Choice::Japanese, Choice::English, Choice::Auto] {
            let mut doc: DocumentMut = "sidebar = false".parse().unwrap();
            doc[KEY] = toml_edit::value(choice.key());
            let reloaded = Choice::read(&doc.to_string().parse().unwrap());
            assert_eq!(choice, reloaded);
            if choice != Choice::Auto {
                assert_eq!(
                    reloaded.resolve(|| panic!("explicit override queried OS")),
                    choice
                );
            }
        }
    }
}
