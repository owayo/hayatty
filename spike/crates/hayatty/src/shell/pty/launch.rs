//! Start a shell in a PTY of its own. This can wait for a disk or a network folder, so it
//! runs on a helper thread.
use super::process::{self, Process};
use crate::shell::{Launch, ZshStartup, directory, set_terminal_environment};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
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
    // The libc crate does not have it for macOS.
    unsafe extern "C" {
        fn ptsname_r(fd: libc::c_int, name: *mut libc::c_char, len: libc::size_t) -> libc::c_int;
    }
    const FLAGS: libc::c_int = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    let own = |fd| {
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just opened. It gets one owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    };
    let mut tries = 0;
    let master = loop {
        // SAFETY: the call takes no pointers.
        match own(unsafe { libc::posix_openpt(FLAGS) }) {
            Err(err) if err.raw_os_error() == Some(OPEN_AGAIN) && tries < TRIES => {
                tries += 1;
                thread::sleep(Duration::from_millis(1));
            }
            master => break master?,
        }
    };
    let mut name = [0; 128];
    // SAFETY: the calls get open descriptors, and a buffer with its length. It holds a
    // string once ptsname_r has succeeded.
    unsafe {
        let fd = master.as_raw_fd();
        if libc::grantpt(fd) != 0
            || libc::unlockpt(fd) != 0
            || ptsname_r(fd, name.as_mut_ptr(), name.len()) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let slave = own(libc::open(name.as_ptr(), FLAGS))?;
        if libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, size) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((master, slave))
    }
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
        // Synthetic files already contain CRLF. Disable output translation.
        let mut attr = std::mem::MaybeUninit::uninit();
        // SAFETY: the slave is open, and tcgetattr initializes attr on success.
        unsafe {
            if libc::tcgetattr(slave.as_raw_fd(), attr.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut attr = attr.assume_init();
            attr.c_oflag &= !libc::OPOST;
            if libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &attr) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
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
    let shell = process::spawn(&cmd, &slave, inherited.as_ref())?;
    // From here on the shell alone holds the slave.
    drop(slave);
    Ok(Started {
        master,
        shell,
        directory: launch.reported_dir.filter(|_| used_report),
        startup,
    })
}
