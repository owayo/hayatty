//! Start a shell in a PTY of its own. This can wait for a disk or a network folder, so it
//! runs on a helper thread.
use super::process::{self, Process};
use crate::shell::{Launch, ZshStartup, directory, set_terminal_environment};
use std::{
    ffi::{CStr, OsStr},
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

/// Two threads that open a master at the same moment can meet in the kernel. One of them
/// then gets this number, which XNU calls EREDRIVEOPEN, and has to open again.
const OPEN_AGAIN: i32 = -6;
const TRIES: usize = 10;

pub(super) struct Started {
    pub(super) master: File,
    pub(super) shell: Process,
    /// The reported folder that the shell was started in.
    pub(super) directory: Option<PathBuf>,
    /// Kept until the shell has ended.
    pub(super) startup: Option<ZshStartup>,
}

/// Open both ends of a PTY. Another thread can start a program at any moment, and that keeps
/// open whatever is not close-on-exec by then. `openpty` cannot open them that way.
pub(super) fn open_pty(size: &libc::winsize) -> io::Result<(File, File)> {
    // A device can disappear after ptsname_r succeeds. Keep retries within
    // one budget for the whole pair, before any shell can have been started.
    let step = std::cell::Cell::new("posix_openpt");
    let (master, slave) = usable(
        || {
            step.set("posix_openpt");
            open_master()
        },
        |master| {
            step.set("ptsname_r/stat");
            let Some(path) = terminal_path(master)? else {
                return Ok(None);
            };
            let fd = master.as_raw_fd();
            step.set("grantpt");
            // SAFETY: the descriptor is open.
            if unsafe { libc::grantpt(fd) } != 0 {
                return Err(io::Error::last_os_error());
            }
            step.set("unlockpt");
            // SAFETY: the descriptor is open.
            if unsafe { libc::unlockpt(fd) } != 0 {
                return Err(io::Error::last_os_error());
            }
            step.set("open PTY slave");
            let slave = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(path)?;
            step.set("TIOCSWINSZ");
            // SAFETY: the descriptor is open, and size can be read.
            if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, size) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(slave))
        },
    )
    .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", step.get())))?;
    #[cfg(feature = "measure-ui")]
    if crate::measure::pipeline::active() {
        // Synthetic files already contain CRLF. Disable output translation.
        update_attributes(&slave, |attr| attr.c_oflag &= !libc::OPOST)?;
        return Ok((master, slave));
    }
    // Erase a whole UTF-8 character in canonical mode.
    // The shell can still start if the kernel rejects this initial setting.
    let _ = update_attributes(&slave, |attr| attr.c_iflag |= libc::IUTF8);
    Ok((master, slave))
}

fn update_attributes(slave: &File, edit: impl FnOnce(&mut libc::termios)) -> io::Result<()> {
    let fd = slave.as_raw_fd();
    let mut attr = std::mem::MaybeUninit::uninit();
    // SAFETY: the slave is open, and tcgetattr initializes attr on success.
    let mut attr = unsafe {
        if libc::tcgetattr(fd, attr.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        attr.assume_init()
    };
    edit(&mut attr);
    // SAFETY: attr is initialized and the descriptor is still open.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &attr) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_master() -> io::Result<File> {
    // SAFETY: the call takes no pointers. A new descriptor gets one owner.
    unsafe {
        match libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) {
            ..0 => Err(io::Error::last_os_error()),
            fd => Ok(File::from_raw_fd(fd)),
        }
    }
}

/// The path of the terminal that the kernel has made for this master, if it has.
///
/// The number of a closed terminal is free shortly before its file is gone. A master that
/// gets the number in between never has a file of its own, and `grantpt` would not return.
fn terminal_path(master: &File) -> io::Result<Option<PathBuf>> {
    // The libc crate does not have it for macOS.
    unsafe extern "C" {
        fn ptsname_r(fd: libc::c_int, name: *mut libc::c_char, len: libc::size_t) -> libc::c_int;
    }
    let mut name = [0; 128];
    // SAFETY: the descriptor is open, and the buffer is as long as stated. It holds a string
    // after a success.
    let path = unsafe {
        if ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len()) == 0 {
            let name = CStr::from_ptr(name.as_ptr());
            Ok(Path::new(OsStr::from_bytes(name.to_bytes())))
        } else {
            // This looks for the file, too.
            Err(io::Error::last_os_error())
        }
    };
    match path.and_then(|path| Ok((path, fs::metadata(path)?.uid()))) {
        // A new file belongs to root. Another owner is left from the closed terminal.
        Ok((path, owner)) => Ok((owner == 0).then(|| path.into())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Open masters until one has a terminal.
fn usable<M, T>(
    open: impl Fn() -> io::Result<M>,
    terminal: impl Fn(&M) -> io::Result<Option<T>>,
) -> io::Result<(M, T)> {
    // The next master would get the same number again if these were closed.
    let mut rejected = Vec::new();
    for attempt in 1..=TRIES {
        match open() {
            Ok(master) => match terminal(&master) {
                Ok(Some(terminal)) => return Ok((master, terminal)),
                Ok(None) => rejected.push(master),
                Err(err) if err.raw_os_error() == Some(libc::ENXIO) && attempt < TRIES => {
                    rejected.push(master);
                }
                Err(err) => return Err(err),
            },
            Err(err)
                if err.raw_os_error() == Some(OPEN_AGAIN)
                    || (err.raw_os_error() == Some(libc::ENXIO) && attempt < TRIES) =>
            {
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::from_raw_os_error(libc::EAGAIN))
}

pub(super) fn launch(launch: Launch, cols: u16, rows: u16) -> io::Result<Started> {
    #[cfg(feature = "measure-ui")]
    if !crate::measure::pipeline::wait_for_window() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let size = libc::winsize {
        ws_col: cols,
        ws_row: rows,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (master, slave) = open_pty(&size)?;
    let mut cmd = Command::new(&launch.command);
    cmd.arg("-l");
    #[cfg(feature = "measure-ui")]
    if crate::measure::pipeline::active() {
        cmd = Command::new("/bin/cat");
        cmd.arg("input.log");
    }
    let startup = if Path::new(cmd.get_program())
        .file_name()
        .is_some_and(|s| s == "zsh")
    {
        Some(ZshStartup::prepare(&mut cmd)?)
    } else {
        None
    };
    set_terminal_environment(&mut cmd);
    let inherited = launch.reported_dir.as_deref().and_then(directory::open);
    let used_report = inherited.is_some();
    cmd.current_dir(&launch.dir);
    let shell = process::spawn(&cmd, &slave, inherited.as_ref())
        .map_err(|err| io::Error::new(err.kind(), format!("spawn: {err}")))?;
    // From here on the shell alone holds the slave.
    drop(slave);
    Ok(Started {
        master,
        shell,
        directory: launch.reported_dir.filter(|_| used_report),
        startup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Give out the lowest free number, as the kernel does.
    struct Number<'a>(&'a RefCell<Vec<usize>>, usize);
    impl<'a> Number<'a> {
        fn open(used: &'a RefCell<Vec<usize>>) -> Self {
            let free = (0..).find(|n| !used.borrow().contains(n)).unwrap();
            used.borrow_mut().push(free);
            Self(used, free)
        }
    }
    impl Drop for Number<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().retain(|&n| n != self.1);
        }
    }

    #[test]
    fn a_master_without_a_terminal_is_replaced_by_one_with_another_number() {
        let used = RefCell::default();
        let open = || Ok(Number::open(&used));
        let (master, path) = usable(open, |m| Ok((m.1 >= 3).then_some(m.1))).unwrap();
        assert_eq!((master.1, path), (3, 3));
        // The others are closed by now.
        assert_eq!(*used.borrow(), [3]);
    }

    #[test]
    fn opening_a_master_is_repeated_only_for_a_while_and_only_if_that_can_help() {
        for (errors, code, expected) in [
            (TRIES - 1, OPEN_AGAIN, Ok(())),
            (TRIES, OPEN_AGAIN, Err(libc::EAGAIN)),
            (1, libc::ENXIO, Ok(())),
            (TRIES, libc::ENXIO, Err(libc::ENXIO)),
            (1, libc::EMFILE, Err(libc::EMFILE)),
        ] {
            let tries = Cell::new(0);
            let open = || {
                tries.set(tries.get() + 1);
                if tries.get() <= errors {
                    return Err(io::Error::from_raw_os_error(code));
                }
                Ok(())
            };
            let result = usable(open, |()| Ok(Some(())));
            let result = result.map(drop).map_err(|err| err.raw_os_error().unwrap());
            assert_eq!(result, expected);
            assert!(tries.get() <= TRIES);
        }
        // It ends, too, if no master ever gets a terminal.
        let used = RefCell::default();
        let result = usable(|| Ok(Number::open(&used)), |_| Ok(None::<()>));
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::EAGAIN));
    }

    #[test]
    fn a_disappearing_slave_gets_another_number_but_not_another_retry_budget() {
        let used = RefCell::default();
        let open = || Ok(Number::open(&used));
        let (master, ()) = usable(open, |m| {
            if m.1 == 0 {
                return Err(io::Error::from_raw_os_error(libc::ENXIO));
            }
            Ok(Some(()))
        })
        .unwrap();
        assert_eq!(*used.borrow(), [1]);
        drop(master);
        for (code, expected) in [(libc::ENXIO, TRIES), (libc::EACCES, 1)] {
            let calls = Cell::new(0);
            let result = usable(open, |_| -> io::Result<Option<()>> {
                calls.set(calls.get() + 1);
                Err(io::Error::from_raw_os_error(code))
            });
            assert_eq!(result.err().unwrap().raw_os_error(), Some(code));
            assert_eq!(calls.get(), expected);
            assert!(used.borrow().is_empty());
        }
    }

    #[test]
    fn a_terminal_belongs_to_root_until_it_is_granted() {
        let (master, path) = usable(open_master, terminal_path).unwrap();
        // SAFETY: the calls get an open descriptor.
        assert_eq!(unsafe { libc::grantpt(master.as_raw_fd()) }, 0);
        let user = unsafe { libc::getuid() };
        assert_eq!(fs::metadata(path).unwrap().uid(), user);
        assert_eq!(terminal_path(&master).unwrap().is_none(), user != 0);
    }
}
