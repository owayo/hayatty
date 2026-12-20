//! One shared lock per open window, scoped to this user and executable.
//! A bridge may start before the GUI. Only a last-window close signals it.
use super::discovery;
use std::{
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

fn window_file() -> io::Result<PathBuf> {
    let mut hash = DefaultHasher::new();
    std::env::current_exe()?.canonicalize()?.hash(&mut hash);
    Ok(discovery::directory()?.join(format!("windows-{:016x}", hash.finish())))
}

fn open(path: &Path) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

pub struct WindowGuard {
    file: File,
    path: PathBuf,
}

impl WindowGuard {
    pub fn register() -> io::Result<Self> {
        Self::acquire(window_file()?)
    }

    fn acquire(path: PathBuf) -> io::Result<Self> {
        let file = open(&path)?;
        file.lock_shared()?;
        Ok(Self { file, path })
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        // Another window still holds a shared lock, or another closer already
        // took the exclusive lock. Neither case needs a second notification.
        if self.file.unlock().is_ok() && self.file.try_lock().is_ok() {
            let _ = platform::signal(&self.path, &self.file);
        }
    }
}

pub fn watch_for_shutdown() -> io::Result<()> {
    let watch = platform::Watch::new(&window_file()?)?;
    std::thread::Builder::new()
        .name("mcp-shutdown".into())
        .spawn(move || {
            // Only --mcp runs this watcher. Its main thread may be blocked on
            // stdin indefinitely, even after all the tab connections are gone.
            if watch.wait().is_ok() {
                std::process::exit(0);
            }
        })?;
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use hayatty_pty::OwnedHandle;
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
    };

    pub(super) struct Watch(OwnedHandle);

    impl Watch {
        pub(super) fn new(path: &Path) -> io::Result<Self> {
            let mut hash = DefaultHasher::new();
            path.hash(&mut hash);
            let name: Vec<_> = format!("Local\\Hayatty.Mcp.Close.{:016x}\0", hash.finish())
                .encode_utf16()
                .collect();
            // SAFETY: the name is NUL-terminated. Each successful call owns
            // one handle to the manual-reset event shared by all bridges.
            let handle = unsafe {
                OwnedHandle::from_raw(CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()))
            };
            handle.map(Self).ok_or_else(io::Error::last_os_error)
        }

        pub(super) fn wait(self) -> io::Result<()> {
            // SAFETY: self keeps the event alive through the wait.
            if unsafe { WaitForSingleObject(self.0.as_raw(), INFINITE) } == WAIT_OBJECT_0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    pub(super) fn signal(path: &Path, _: &File) -> io::Result<()> {
        let event = Watch::new(path)?;
        // SAFETY: event owns the handle until SetEvent returns.
        if unsafe { SetEvent(event.0.as_raw()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{
        io::Write,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        ptr,
    };

    pub(super) struct Watch {
        queue: OwnedFd,
        _file: File,
    }

    impl Watch {
        pub(super) fn new(path: &Path) -> io::Result<Self> {
            let file = open(path)?;
            // SAFETY: a successful kqueue call returns a new descriptor.
            let fd = unsafe { libc::kqueue() };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fd is valid and ownership is transferred exactly once.
            let queue = unsafe { OwnedFd::from_raw_fd(fd) };
            let change = libc::kevent {
                ident: file.as_raw_fd() as usize,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: libc::NOTE_WRITE,
                data: 0,
                udata: ptr::null_mut(),
            };
            // SAFETY: the registered file stays open for the life of the queue.
            if unsafe { libc::kevent(fd, &change, 1, ptr::null_mut(), 0, ptr::null()) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { queue, _file: file })
        }

        pub(super) fn wait(self) -> io::Result<()> {
            let mut event = std::mem::MaybeUninit::uninit();
            loop {
                // SAFETY: storage fits one event and the queue remains open.
                if unsafe {
                    libc::kevent(
                        self.queue.as_raw_fd(),
                        ptr::null(),
                        0,
                        event.as_mut_ptr(),
                        1,
                        ptr::null(),
                    )
                } > 0
                {
                    return Ok(());
                }
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }

    pub(super) fn signal(_: &Path, mut file: &File) -> io::Result<()> {
        file.write_all(&[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn last_close_exits_a_bridge_blocked_on_stdin() {
        use std::{
            io::{BufRead, BufReader, Write},
            process::{Command, Stdio},
            time::Instant,
        };
        // Run the real stdio loop in a child, so closing its stdin cannot
        // accidentally make the shutdown test pass.
        const CHILD: &str = "HAYATTY_TEST_BRIDGE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let _ = crate::mcp::run();
            return;
        }
        let window = WindowGuard::register().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("\"jsonrpc\"") {
            assert!(output.read_line(&mut line).unwrap() > 0, "{line}");
        }
        assert!(child.try_wait().unwrap().is_none());
        drop(window);
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if start.elapsed() > Duration::from_secs(3) {
                drop(input);
                let _ = child.kill();
                let _ = child.wait();
                panic!("bridge still running after the last window closed");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn only_last_window_stops_all_bridges_for_its_own_copy() {
        let file = discovery::directory()
            .unwrap()
            .join(format!("test-windows-{}", std::process::id()));
        let other_file = file.with_extension("other");
        let (tx, rx) = mpsc::channel();
        let start = |path, id| {
            let watch = platform::Watch::new(path).unwrap();
            let tx = tx.clone();
            thread::spawn(move || {
                watch.wait().unwrap();
                tx.send(id).unwrap();
            })
        };
        let first = start(&file, 1);
        let a = WindowGuard::acquire(file.clone()).unwrap();
        let b = WindowGuard::acquire(file.clone()).unwrap();
        let second = start(&file, 2);
        let other = WindowGuard::acquire(other_file.clone()).unwrap();
        let third = start(&other_file, 3);
        drop(a);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        drop(b);
        let next = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut ids = [next(), next()];
        ids.sort();
        assert_eq!(ids, [1, 2]);
        drop(other);
        assert_eq!(next(), 3);
        for handle in [first, second, third] {
            handle.join().unwrap();
        }
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(other_file).unwrap();
    }
}
