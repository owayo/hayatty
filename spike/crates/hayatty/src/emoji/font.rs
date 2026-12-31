//! 絵文字の書体に字形の無い文字。書体が変わるまで、選択画面を開くたびに尋ね直さない。
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::SystemTime,
};

/// 一覧に出てくる文字。ビルド時に並べ替え、重複を除いてある。
const CHARACTERS: &[char] = include!(concat!(env!("OUT_DIR"), "/emoji_characters.rs"));

/// 書体のファイル。WM_FONTCHANGE を送らずに差し替えられても、更新時刻と大きさで分かる。
#[derive(Debug)]
pub(crate) struct FontFile {
    path: PathBuf,
    stamp: (SystemTime, u64),
}

impl FontFile {
    pub(crate) fn new(path: PathBuf) -> Option<Self> {
        let stamp = Self::stamp(&path)?;
        Some(Self { path, stamp })
    }

    fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
        let file = std::fs::metadata(path).ok()?;
        Some((file.modified().ok()?, file.len()))
    }

    fn unchanged(&self) -> bool {
        Self::stamp(&self.path) == Some(self.stamp)
    }
}

/// 字形の無い文字と、調べた書体のファイル。
pub(crate) type Answer = (Vec<char>, Option<FontFile>);

#[derive(Default)]
struct Missing {
    known: Option<(Rc<[char]>, FontFile)>,
    changed: bool,
}

impl Missing {
    /// `ask` は書体に尋ねる。引数が真なら、書体の一覧も読み直す。
    fn get(&mut self, ask: impl FnOnce(&[char], bool) -> Option<Answer>) -> Rc<[char]> {
        if let Some((missing, file)) = &self.known {
            if file.unchanged() {
                return missing.clone();
            }
            self.changed = true;
        }
        self.known = None;
        // 失敗したときは何も隠さず、次に開いたときに尋ね直す。
        let Some((missing, file)) = ask(CHARACTERS, self.changed) else {
            return Rc::default();
        };
        self.changed = false;
        let missing: Rc<[char]> = missing.into();
        self.known = file.map(|file| (missing.clone(), file));
        missing
    }

    fn font_changed(&mut self) {
        self.known = None;
        self.changed = true;
    }
}

#[cfg(windows)]
thread_local! {
    static MISSING: std::cell::RefCell<Missing> = std::cell::RefCell::default();
}

#[cfg(windows)]
pub(super) fn missing() -> Rc<[char]> {
    MISSING.with_borrow_mut(|m| m.get(crate::platform::missing_emoji))
}

/// OS の書体が増減した。次に選択画面を開いたときに尋ね直す。
#[cfg(windows)]
pub(crate) fn changed() {
    MISSING.with_borrow_mut(Missing::font_changed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_list_holds_every_character_that_a_font_draws() {
        let mut expected: Vec<_> = super::super::GROUPS
            .iter()
            .flat_map(|glyphs| glyphs.chars())
            .filter(|c| !matches!(c, ' ' | '\u{200d}' | '\u{fe0f}' | '\u{e0020}'..='\u{e007f}'))
            .collect();
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(CHARACTERS, expected);
        assert!(CHARACTERS.contains(&'🚀') && CHARACTERS.contains(&'\u{20e3}'));
    }

    #[test]
    fn the_font_is_asked_again_only_after_it_changes_or_fails() {
        let path =
            std::env::temp_dir().join(format!("hayatty-emoji-font-{}.ttf", std::process::id()));
        std::fs::write(&path, "one").unwrap();
        let mut state = Missing::default();
        // 尋ねたときだけ、一覧を読み直すかどうかを返す。
        let open = |state: &mut Missing, answer: Option<(Vec<char>, bool)>| {
            let mut asked = None;
            let missing = state.get(|chars, refresh| {
                assert_eq!(chars, CHARACTERS);
                asked = Some(refresh);
                let (missing, located) = answer?;
                let file = located.then(|| FontFile::new(path.clone()).unwrap());
                Some((missing, file))
            });
            (missing.to_vec(), asked)
        };
        assert_eq!(open(&mut state, None), (vec![], Some(false)));
        let rocket = Some((vec!['🚀'], true));
        assert_eq!(open(&mut state, rocket.clone()), (vec!['🚀'], Some(false)));
        for _ in 0..3 {
            assert_eq!(open(&mut state, None), (vec!['🚀'], None));
        }

        // 通知を受けた後の失敗は残さず、次も一覧から読み直す。
        state.font_changed();
        assert_eq!(open(&mut state, None), (vec![], Some(true)));
        assert_eq!(open(&mut state, Some((vec![], true))), (vec![], Some(true)));
        assert_eq!(open(&mut state, None), (vec![], None));

        // 通知が無くても、ファイルが変わるか無くなれば尋ね直す。
        std::fs::write(&path, "another").unwrap();
        assert_eq!(open(&mut state, rocket), (vec!['🚀'], Some(true)));
        assert_eq!(open(&mut state, None), (vec!['🚀'], None));

        // 書体の場所が分からなければ、変わったかどうかも分からない。
        state.font_changed();
        for refresh in [true, false, false] {
            assert_eq!(
                open(&mut state, Some((vec!['🐱'], false))),
                (vec!['🐱'], Some(refresh))
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
