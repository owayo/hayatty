//! The OSC 7 path is a hint until the PTY worker verifies the directory.
use super::Launch;
use std::{
    ffi::CStr,
    fs::File,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

pub(crate) fn local_hostname() -> String {
    let mut bytes = [0u8; 256];
    // SAFETY: the buffer is writable for its entire length. Reject a truncated name.
    if unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) } == 0
        && let Ok(name) = CStr::from_bytes_until_nul(&bytes)
        && let Ok(host) = name.to_str()
    {
        return host.into();
    }
    String::new()
}

impl Launch {
    pub(crate) fn inherit_directory(&mut self, report: &hayatty_vt::DirectoryReport) {
        if self.explicit {
            return;
        }
        if let Some(home) = std::env::home_dir() {
            self.dir = home;
        }
        self.reported_dir = report
            .is_local(&local_hostname())
            .then(|| report.path().into());
    }
}

// Open only when starting a new shell. Check and enter the same directory even
// if a symlink changes between the check and exec.
pub(super) fn open(path: &Path) -> Option<File> {
    if !path.is_absolute() {
        return None;
    }
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut fs = std::mem::MaybeUninit::uninit();
    // SAFETY: the descriptor stays open and fstatfs initializes fs on success.
    let flags = unsafe {
        if libc::fstatfs(dir.as_raw_fd(), fs.as_mut_ptr()) != 0 {
            return None;
        }
        fs.assume_init().f_flags as libc::c_int
    };
    (flags & (libc::MNT_LOCAL | libc::MNT_AUTOMOUNTED) == libc::MNT_LOCAL).then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::super::{Output, Shell};
    use super::*;
    use std::{fs, io::Write, sync::Arc, time::Duration};

    fn check_pty(launch: Launch, expected: &Path, reported: bool) {
        let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
        let mut bytes = Vec::new();
        let mut changed = false;
        loop {
            // On a busy machine, a new script can take many seconds to start.
            match shell.recv_output(Duration::from_secs(30)).unwrap() {
                Output::Directory(path) => {
                    assert_eq!(path, expected);
                    changed = true;
                }
                Output::Data(data) => bytes.extend_from_slice(data.as_slice()),
                Output::End(_) => break,
            }
        }
        assert_eq!(changed, reported);
        assert_eq!(
            Path::new(std::str::from_utf8(&bytes).unwrap().trim_end()),
            expected.canonicalize().unwrap()
        );
    }

    #[test]
    fn only_existing_local_directories_can_be_inherited() {
        let tmp = std::env::temp_dir();
        let id = getrandom::u64().unwrap();
        let dir = tmp.join(format!("hayatty osc7 猫%20{id}"));
        let command = tmp.join(format!("hayatty-osc7-{id}"));
        let mut script = File::options()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(&command)
            .unwrap();
        writeln!(script, "#!/bin/sh\n/bin/pwd -P").unwrap();
        drop(script);
        fs::create_dir(&dir).unwrap();
        let mut term = hayatty_vt::Terminal::new(80, 24, Default::default());
        let path = dir.to_str().unwrap();
        let encoded = path.replace('%', "%25").replace(' ', "%20");
        let mut launch = Launch {
            command: command.clone(),
            ..Launch::shell()
        };
        for (scheme, value) in [("file", encoded.as_str()), ("kitty-shell-cwd", path)] {
            term.feed(format!("\x1b]7;{scheme}://localhost{value}\x07").as_bytes());
            assert!(term.take_directory_change());
            launch.inherit_directory(term.directory_report().unwrap());
            launch.dir = tmp.clone();
            check_pty(launch.clone(), &dir, true);
        }
        fs::remove_dir(&dir).unwrap();
        check_pty(launch, &tmp, false);
        fs::remove_file(command).unwrap();
        assert!(open(Path::new("/bin/sh")).is_none());
        assert!(open(Path::new("relative")).is_none());
    }
}
