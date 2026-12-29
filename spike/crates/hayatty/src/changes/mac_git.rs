//! The system Git can open an installation dialog even for a background status check.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

enum Git {
    Unchecked,
    Missing,
    Found(PathBuf),
}

impl Git {
    fn command(&mut self, find: impl FnOnce() -> Option<PathBuf>) -> Option<Command> {
        if matches!(self, Self::Unchecked) {
            *self = find().map_or(Self::Missing, Self::Found);
        }
        match self {
            Self::Found(path) => Some(Command::new(path)),
            _ => None,
        }
    }

    fn retry_if_missing(&mut self) {
        if matches!(self, Self::Missing) {
            *self = Self::Unchecked;
        }
    }
}

fn usable(path: &Path, target: &Path, developer_tools: impl FnOnce() -> Option<i32>) -> bool {
    let system = Path::new("/usr/bin/git");
    (path != system && target != system) || developer_tools() == Some(0)
}

#[cfg(target_os = "macos")]
thread_local! {
    // One lookup per Git worker. All tabs in the window share it.
    static GIT: std::cell::RefCell<Git> = const { std::cell::RefCell::new(Git::Unchecked) };
}

#[cfg(target_os = "macos")]
pub(super) fn retry_if_missing() {
    GIT.with_borrow_mut(Git::retry_if_missing);
}

#[cfg(target_os = "macos")]
pub(super) fn command() -> Option<Command> {
    GIT.with_borrow_mut(|git| git.command(find))
}

#[cfg(target_os = "macos")]
fn find() -> Option<PathBuf> {
    use std::{env, ffi::CString, process::Stdio};

    let search = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let path = env::split_paths(&search)
        .map(|dir| dir.join("git"))
        .find(|path| {
            if !path.is_file() {
                return false;
            }
            let Ok(name) = CString::new(path.as_os_str().as_encoded_bytes()) else {
                return false;
            };
            // SAFETY: name is a live, NUL-terminated path.
            unsafe { libc::access(name.as_ptr(), libc::X_OK) == 0 }
        })?;
    // Resolve links for the check, but preserve the name "git" for multicall programs.
    let path = std::path::absolute(path).ok()?;
    let target = path.canonicalize().ok()?;
    usable(&path, &target, || {
        Command::new("/usr/bin/xcode-select")
            .arg("-p")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?
            .code()
    })
    .then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_system_git_requires_the_developer_tools() {
        let system = Path::new("/usr/bin/git");
        let custom = Path::new("/opt/homebrew/bin/git");
        assert!(usable(system, system, || Some(0)));
        for status in [Some(2), Some(1), None] {
            assert!(!usable(system, system, || status));
            assert!(!usable(custom, system, || status));
            assert!(!usable(system, Path::new("/usr/bin/xcrun"), || status));
        }
        assert!(usable(custom, custom, || {
            panic!("independent Git must not start xcode-select")
        }));
    }

    #[test]
    fn missing_git_is_rechecked_on_focus_but_not_on_each_prompt() {
        let mut git = Git::Unchecked;
        assert!(git.command(|| None).is_none());
        assert!(git.command(|| panic!("checked twice")).is_none());
        git.retry_if_missing();
        let path = Path::new("/usr/bin/git");
        let command = git.command(|| Some(path.to_owned())).unwrap();
        assert_eq!(command.get_program(), path.as_os_str());
        git.retry_if_missing();
        let command = git
            .command(|| panic!("usable Git should stay cached"))
            .unwrap();
        assert_eq!(command.get_program(), path.as_os_str());
    }
}
