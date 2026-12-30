//! Only an explicit edit records a directory. Shell output can only look up an emoji.
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

type Entries = BTreeMap<PathBuf, String>;
const MAX_BYTES: u64 = 1024 * 1024;

struct SaveLock(fs::File);

impl SaveLock {
    fn acquire(file: &Path) -> io::Result<Self> {
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(file.with_extension("lock"))?;
        lock.try_lock()?;
        Ok(Self(lock))
    }
}

impl Drop for SaveLock {
    fn drop(&mut self) {
        // A concurrently starting shell can hold a duplicate descriptor until exec.
        let _ = self.0.unlock();
    }
}

#[derive(Default)]
pub(crate) struct DirectoryEmojis {
    file: Option<PathBuf>,
    entries: Entries,
}

fn key(dir: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        let mut path = dir.to_owned();
        path.as_mut_os_str().make_ascii_lowercase();
        Cow::Owned(path)
    }
    #[cfg(not(windows))]
    Cow::Borrowed(dir)
}

fn read(file: &Path) -> io::Result<Entries> {
    match fs::metadata(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
        Err(e) => return Err(e),
        Ok(meta) if meta.len() > MAX_BYTES => return Err(io::ErrorKind::InvalidData.into()),
        Ok(_) => {}
    }
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

impl DirectoryEmojis {
    pub(super) fn new(settings: Option<PathBuf>) -> Self {
        Self {
            file: settings.map(|dir| dir.join("workspace-emojis.json")),
            entries: Entries::new(),
        }
    }

    pub(crate) fn reload(&mut self) {
        if let Some(file) = &self.file {
            self.entries = read(file).unwrap_or_default();
        }
    }

    pub(crate) fn apply(&self, emoji: &mut String, dir: &Path) {
        if emoji.is_empty()
            && !self.entries.is_empty()
            && let Some(saved) = self.entries.get(key(dir).as_ref())
        {
            emoji.clone_from(saved);
        }
    }

    pub(crate) fn remember(&mut self, dir: &Path, emoji: &str) -> io::Result<()> {
        let Some(file) = &self.file else {
            // A test that expects to save must supply its own store. A transient
            // window in the application may still edit an emoji in memory.
            #[cfg(test)]
            return Err(io::ErrorKind::PermissionDenied.into());
            #[cfg(not(test))]
            return Ok(());
        };
        if !dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Another window may have saved a different directory since we opened.
        fs::create_dir_all(file.parent().unwrap())?;
        let _lock = SaveLock::acquire(file)?;
        let mut entries = read(file)?;
        let dir = key(dir);
        if emoji.is_empty() {
            entries.remove(dir.as_ref());
        } else {
            entries.insert(dir.into_owned(), emoji.to_owned());
        }
        let bytes = serde_json::to_vec(&entries)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let temp = file.with_extension("tmp");
        fs::write(&temp, bytes)?;
        fs::rename(temp, file)?;
        self.entries = entries;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            Action, App, CloseScope, Target,
            tests::{app, connect_output},
        },
        shell::{Launch, Output},
    };

    fn edit(app: &mut App, emoji: &str, save: bool) {
        assert!(app.begin_rename(Target::Workspace(app.current)));
        let editor = app.rename.as_mut().unwrap();
        editor.switch();
        editor.input(emoji);
        app.finish_rename(save);
    }

    #[test]
    fn an_emoji_write_needs_a_test_store() {
        let mut store = DirectoryEmojis::default();
        assert!(store.remember(&std::env::temp_dir(), "🌱").is_err());
    }

    #[test]
    fn remembers_only_the_first_directory_across_close_and_restart() {
        let root = std::env::temp_dir().join(format!("hayatty-emoji-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        // The shell worker can outlive a tab and keep its working directory open on Windows.
        let project = std::env::current_dir().unwrap();
        let other = std::env::temp_dir();
        let store = || DirectoryEmojis::new(Some(root.clone()));
        let launch = || Launch::directory(project.clone()).unwrap();
        {
            let mut a = app();
            a.directory_emojis = store();
            a.spaces[0].tabs[0].dir = project.clone();
            a.spaces[0].tabs[1].dir = other.clone();
            assert_eq!(a.workspace().active, 1);
            edit(&mut a, "🧑‍💻", true);
            assert_eq!(a.workspace().emoji, "🧑‍💻");
            assert!(a.workspace().custom_name.is_none());
            assert!(!a.remove_space(0));
            a.new_space(launch());
            assert_eq!(a.workspace().emoji, "🧑‍💻");
            edit(&mut a, "🌱", true);
            edit(&mut a, "🚀", false);
        }
        {
            let mut a = app();
            a.directory_emojis = store();
            a.new_space(Launch::directory(other).unwrap());
            assert!(a.workspace().emoji.is_empty());
            a.new_space(launch());
            assert_eq!(a.workspace().emoji, "🌱");
            let i = a.current;
            a.begin_rename(Target::Workspace(i));
            let (x, y) = a.rename.as_ref().unwrap().origin(a.width, a.height);
            a.rename_click(x + 380, y + 145);
            a.finish_rename(true);
            assert!(a.workspace().emoji.is_empty());
            assert!(!a.remove_space(i));
            a.new_space(launch());
            assert!(a.workspace().emoji.is_empty());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_duplicate_descriptor_does_not_prolong_the_save_lock() {
        let file = std::env::temp_dir().join(format!("hayatty-emoji-{}.json", std::process::id()));
        let first = SaveLock::acquire(&file).unwrap();
        let _duplicate = first.0.try_clone().unwrap();
        assert!(SaveLock::acquire(&file).is_err());
        drop(first);
        let next = SaveLock::acquire(&file);
        fs::remove_file(file.with_extension("lock")).unwrap();
        next.unwrap();
    }

    #[test]
    fn separate_windows_merge_edits_to_distinct_paths_with_the_same_folder_name() {
        let root =
            std::env::temp_dir().join(format!("hayatty-emoji-windows-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut a = DirectoryEmojis::new(Some(root.clone()));
        let mut b = DirectoryEmojis::new(Some(root.clone()));
        let work = root.join("Work/日本語");
        let home = root.join("Home/日本語");
        a.remember(&work, "🌱").unwrap();
        b.remember(&home, "🚀").unwrap();
        a.reload();
        let mut emoji = String::new();
        a.apply(&mut emoji, &work);
        assert_eq!(emoji, "🌱");
        emoji.clear();
        a.apply(&mut emoji, &home);
        assert_eq!(emoji, "🚀");
        #[cfg(windows)]
        {
            emoji.clear();
            a.apply(&mut emoji, &root.join("WORK/日本語"));
            assert_eq!(emoji, "🌱");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_the_first_tab_uses_the_new_folder_without_editing_its_emoji() {
        let mut a = app();
        let dir = std::env::temp_dir();
        a.spaces[0].tabs[1].dir = dir.clone();
        a.directory_emojis
            .entries
            .insert(key(&dir).into_owned(), "🌱".into());
        let before = a.directory_emojis.entries.clone();
        assert_eq!(a.matching_space(&dir), None);
        a.move_by(Target::Tab(1), -1);
        assert_eq!(a.matching_space(&dir), Some(0));
        assert_eq!(a.workspace().emoji, "🌱");
        a.move_by(Target::Tab(0), 1);
        a.spaces[0].emoji = "🚀".into();
        a.move_by(Target::Tab(0), 1);
        assert_eq!(a.workspace().emoji, "🚀");
        assert_eq!(a.directory_emojis.entries, before);
    }

    #[test]
    fn closing_the_first_or_other_tabs_fills_only_an_unset_emoji() {
        let dir = std::env::temp_dir();
        for others in [false, true] {
            for (current, expected) in [("", "🌱"), ("🚀", "🚀")] {
                let mut a = app();
                a.spaces[0].tabs[1].dir = dir.clone();
                a.spaces[0].emoji = current.into();
                a.directory_emojis
                    .entries
                    .insert(key(&dir).into_owned(), "🌱".into());
                let before = a.directory_emojis.entries.clone();
                if others {
                    let Action::ConfirmClose(request) = a.request_close(0, CloseScope::Others(1))
                    else {
                        panic!()
                    };
                    assert!(!a.apply_close(request));
                } else {
                    assert_eq!(a.close(0), Action::None);
                }
                assert_eq!(a.workspace().tabs[0].dir, dir);
                assert_eq!(a.workspace().emoji, expected, "others={others}");
                assert_eq!(a.directory_emojis.entries, before);
            }
        }
    }

    #[test]
    fn closing_a_pane_uses_the_first_surviving_tab_for_the_emoji() {
        let mut a = crate::app::panes::tests::split_app();
        let dir = std::env::temp_dir();
        a.spaces[0].tabs[2].dir = dir.clone();
        a.directory_emojis
            .entries
            .insert(key(&dir).into_owned(), "🌱".into());
        let Action::ConfirmClose(request) = a.close_pane(a.spaces[0].tabs[1].id) else {
            panic!()
        };
        assert!(!a.apply_close(request));
        assert_eq!(a.workspace().tabs[0].dir, dir);
        assert_eq!(a.workspace().emoji, "🌱");
    }

    #[test]
    fn only_first_tab_directory_changes_fill_an_unset_emoji() {
        let mut a = app();
        let dir = std::env::temp_dir();
        a.directory_emojis
            .entries
            .insert(key(&dir).into_owned(), "🌱".into());
        let prompt =
            || Output::from_bytes(format!("\x1b]133;A;cwd={}\x07", dir.display()).as_bytes());
        let second = connect_output(&mut a.spaces[0].tabs[1]);
        second.send(prompt()).unwrap();
        a.sync_output();
        assert!(a.workspace().emoji.is_empty());

        let first = connect_output(&mut a.spaces[0].tabs[0]);
        first.send(prompt()).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().emoji, "🌱");
        a.select(1);
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        other.send(prompt()).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().emoji, "🌱");
        let root = dir.join(format!("hayatty-emoji-prompt-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        a.directory_emojis = DirectoryEmojis::new(Some(root.clone()));
        edit(&mut a, "🚀", true);
        fs::remove_dir_all(root).unwrap();
        a.spaces[1].tabs[0].dir.clear();
        other.send(prompt()).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().emoji, "🚀");
    }

    #[test]
    fn a_broken_file_survives_edits_and_does_not_block_a_name_change() {
        let root = std::env::temp_dir().join(format!("hayatty-emoji-bad-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut a = app();
        a.directory_emojis = DirectoryEmojis::new(Some(root.clone()));
        let file = root.join("workspace-emojis.json");
        fs::write(&file, "{").unwrap();
        a.spaces[0].tabs[0].dir = root.clone();
        edit(&mut a, "🌱", true);
        assert!(a.rename.is_some());
        assert!(a.workspace().emoji.is_empty());
        a.finish_rename(false);
        a.begin_rename(Target::Workspace(0));
        a.write("Project");
        a.finish_rename(true);
        assert_eq!(a.workspace().display_name(&a), "Project");
        assert_eq!(fs::read_to_string(file).unwrap(), "{");
        fs::remove_dir_all(root).unwrap();
    }
}
