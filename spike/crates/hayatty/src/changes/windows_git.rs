//! Git for Windows puts a small wrapper on `PATH`. It sets the environment, starts the program that
//! does the work, and waits for it. Do the same here, and save a process for each command.
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::{
    ffi::{OsStr, OsString},
    process::Command,
};

/// The program behind a wrapper.
#[derive(Debug, PartialEq)]
struct Program {
    /// The folder of Git for Windows.
    root: PathBuf,
    /// The kind of build, which names the folder of the program.
    build: &'static str,
}

impl Program {
    /// Looks behind `<Git>\cmd\git.exe` or `<Git>\bin\git.exe`. Any other layout, such as a shim of a
    /// package manager or the Git of MSYS2, has nothing there.
    fn behind(wrapper: &Path) -> Option<Self> {
        let folder = wrapper.parent().filter(|path| path.is_absolute())?;
        let name = folder.file_name()?;
        if !["cmd", "bin"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
            return None;
        }
        let find = |build| {
            let root = folder.parent()?.to_owned();
            Some(Self { root, build }).filter(|program| program.path().is_file())
        };
        match (find("ucrt64"), find("clangarm64")) {
            // Only the wrapper knows which of the two it starts.
            (Some(_), Some(_)) => None,
            // Next to `ucrt64`, the one in `mingw64` is another wrapper, for old scripts.
            (None, None) => find("mingw64"),
            (intel, arm) => intel.or(arm),
        }
    }

    fn folder(&self) -> PathBuf {
        self.root.join(self.build).join("bin")
    }

    fn path(&self) -> PathBuf {
        self.folder().join("git.exe")
    }

    /// Git with the environment that the wrapper gives it. Filters such as Git LFS are found there.
    #[cfg(windows)]
    fn command(&self, home: Option<&OsStr>, search: &OsStr) -> Command {
        let own = [self.folder(), self.root.join("usr").join("bin")];
        let mut path = OsString::new();
        for folder in own
            .into_iter()
            .chain(home.map(|h| Path::new(h).join("bin")))
        {
            path.push(folder);
            path.push(";");
        }
        path.push(search);
        let mut git = Command::new(self.path());
        git.env("MSYSTEM", self.build.to_ascii_uppercase())
            .env("PATH", path);
        git
    }
}

#[cfg(windows)]
pub(super) fn command() -> Command {
    use std::env::var_os;
    let git = Command::new("git");
    // An update of Git can move the program while the window is open, so look for it each time.
    let Some(program) = hayatty_pty::resolve_program(&git)
        .ok()
        .and_then(|wrapper| Program::behind(&wrapper))
    else {
        return git;
    };
    let on_drive = || {
        let mut home = var_os("HOMEDRIVE")?;
        home.push(var_os("HOMEPATH")?);
        Some(home).filter(|home| Path::new(home).is_dir())
    };
    let home = var_os("HOME")
        .or_else(on_drive)
        .or_else(|| var_os("USERPROFILE"));
    program.command(home.as_deref(), &var_os("PATH").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_wrapper_of_git_for_windows_leads_to_the_program() {
        let name = format!("hayatty-git-wrapper-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let add = |path: &str| {
            let path = root.join(path).join("git.exe");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        };
        for (folder, builds, chosen) in [
            ("none", &[][..], None),
            ("old", &["mingw64"], Some("mingw64")),
            ("intel", &["mingw64", "ucrt64"], Some("ucrt64")),
            ("arm", &["clangarm64"], Some("clangarm64")),
            ("both", &["clangarm64", "ucrt64"], None),
        ] {
            let programs: Vec<_> = builds
                .iter()
                .map(|build| add(&format!("{folder}/{build}/bin")))
                .collect();
            for wrapper in ["cmd", "bin", "CMD"] {
                let found = Program::behind(&add(&format!("{folder}/{wrapper}")));
                assert_eq!(found.as_ref().map(|p| p.build), chosen, "{folder}");
                assert!(found.is_none_or(|p| programs.contains(&p.path())));
            }
            // The program itself, or the Git of MSYS2.
            for program in &programs {
                assert_eq!(Program::behind(program), None);
            }
            // A shim does not say where Git is.
            assert_eq!(Program::behind(&add(&format!("{folder}/shims"))), None);
        }
        assert_eq!(Program::behind(Path::new("cmd/git.exe")), None);
        assert_eq!(Program::behind(Path::new("git.exe")), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Both must give the same answers, also when Git itself starts a tool of its own folders.
    #[cfg(windows)]
    #[test]
    fn the_program_answers_as_the_wrapper_does() {
        let wrapper = hayatty_pty::resolve_program(&Command::new("git")).unwrap();
        let Some(program) = Program::behind(&wrapper) else {
            println!("{wrapper:?} is not the wrapper of Git for Windows");
            return;
        };
        let name = format!("hayatty-git-program-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let [repo, home] = ["repo", "home"].map(|name| root.join(name));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(home.join("bin")).unwrap();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        // The tools of Git come before those of the user. This one is no `sed`.
        std::fs::copy(system.join("where.exe"), home.join("bin").join("sed.exe")).unwrap();
        // Leave only the folder that the setup of Git adds, without the tools of Git.
        let search = std::env::join_paths([wrapper.parent().unwrap(), &system]).unwrap();
        let run = |mut git: Command, args: &[&str]| {
            git.arg("-C").arg(&repo).args(args).env("HOME", &home);
            let output = git.output().unwrap();
            assert!(output.status.success(), "{args:?} {output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let old = |args: &[&str]| {
            let mut git = Command::new(&wrapper);
            git.env("PATH", &search).env("MSYSTEM", "MSYS");
            run(git, args)
        };
        let new = |args: &[&str]| run(program.command(Some(home.as_os_str()), &search), args);
        old(&["init", "-b", "main"]);
        for (key, value) in [
            ("core.hooksPath", ".disabled"),
            ("core.autocrlf", "false"),
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("remote.origin.url", "sample:group/project"),
            ("url.https://example.org/.insteadOf", "sample:"),
            ("filter.join.clean", "sed -e s/two/2/"),
            ("filter.join.required", "true"),
            ("alias.surroundings", "!echo \"$MSYSTEM $HOME $PATH\""),
        ] {
            old(&["config", key, value]);
        }
        std::fs::write(repo.join(".gitattributes"), "a filter=join\n").unwrap();
        std::fs::write(repo.join("a"), "one\ntwo\n").unwrap();
        old(&["add", "."]);
        old(&["commit", "--no-gpg-sign", "-m", "initial"]);
        // The filter turns the second line into what the commit has. Only the third one counts.
        std::fs::write(repo.join("a"), "one\ntwo\nthree\n").unwrap();
        for (args, expected) in [
            (&["diff", "--numstat", "HEAD", "--"][..], "1\t0\ta\n"),
            (
                &["ls-remote", "--get-url"],
                "https://example.org/group/project\n",
            ),
            (
                &["rev-parse", "--symbolic-full-name", "HEAD"],
                "refs/heads/main\n",
            ),
        ] {
            assert_eq!(
                (old(args).as_str(), new(args).as_str()),
                (expected, expected)
            );
        }
        assert_eq!(new(&["surroundings"]), old(&["surroundings"]));
        std::fs::remove_dir_all(root).unwrap();
    }
}
