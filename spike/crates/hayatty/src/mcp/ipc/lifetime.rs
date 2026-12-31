//! One shared lock per open window, scoped to this user and executable.
//! A bridge may start before the GUI. Only a last-window close signals it.
use super::discovery;
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

pub(super) fn window_file() -> io::Result<PathBuf> {
    let mut hash = DefaultHasher::new();
    std::env::current_exe()?.canonicalize()?.hash(&mut hash);
    Ok(discovery::directory()?.join(format!("windows-{:016x}", hash.finish())))
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        // A window or waiting bridge must not lose its marker, even when
        // it has been idle longer than the cleanup interval.
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

#[cfg(target_os = "macos")]
fn open_shared(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    loop {
        let file = open(path)?;
        file.lock_shared()?;
        // A cleaner may have unlinked the old inode while we waited.
        match fs::metadata(path) {
            Ok(meta) if meta.ino() == file.metadata()?.ino() => return Ok(file),
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Preserve recent generations across restarts, including when only a bridge
/// has run. Never wait on a closing window, another cleaner or a live watcher.
pub(super) fn remove_stale_pair(path: &Path) -> io::Result<()> {
    const EXPIRY: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);
    let generation = path.with_added_extension("generation");
    let window = discovery::stale_lock(path, EXPIRY, 1)?;
    let guard = discovery::stale_lock(&generation, EXPIRY, 8)?;
    #[cfg(target_os = "macos")]
    let guard = match guard {
        None if window.is_some() => {
            // Older copies have no companion. Exclude a concurrent bridge
            // registering its vnode watch until the old path is gone.
            let file = File::create_new(&generation)?;
            file.try_lock()?;
            Some(file)
        }
        other => other,
    };
    // On Windows a live bridge denies deletion of its generation handle.
    #[cfg(windows)]
    if guard.is_some() {
        fs::remove_file(&generation)?;
    }
    if window.is_some() {
        fs::remove_file(path)?;
    }
    #[cfg(target_os = "macos")]
    if guard.is_some() {
        fs::remove_file(&generation)?;
    }
    Ok(())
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
        #[cfg(windows)]
        let file = open(&path)?;
        #[cfg(windows)]
        let _generation = platform::lock_generation(&path)?;
        #[cfg(windows)]
        file.lock_shared()?;
        #[cfg(target_os = "macos")]
        let file = open_shared(&path)?;
        Ok(Self { file, path })
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        let Ok(generation) = platform::lock_generation(&self.path) else {
            return;
        };
        // Another window still holds a shared lock, or another closer already
        // took the exclusive lock. Neither case needs a second notification.
        if self.file.unlock().is_ok() && self.file.try_lock().is_ok() {
            #[cfg(windows)]
            let _ = platform::signal(&self.path, generation);
            #[cfg(target_os = "macos")]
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
    use std::io::{Read, Seek, Write};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
    };

    // Serialize joining a generation with the last-window check and rollover.
    // A bridge must not take a shared window lock: it could make the last
    // window's try_lock fail and prevent shutdown altogether.
    pub(super) fn lock_generation(path: &Path) -> io::Result<File> {
        let file = open(&path.with_added_extension("generation"))?;
        file.lock()?;
        Ok(file)
    }

    fn read_generation(file: &mut File) -> io::Result<u64> {
        let mut bytes = [0; 8];
        match file.read_exact(&mut bytes) {
            Ok(()) => Ok(u64::from_le_bytes(bytes)),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            Err(e) => Err(e),
        }
    }

    pub(super) struct Watch {
        event: OwnedHandle,
        _generation: File,
    }

    impl Watch {
        pub(super) fn new(path: &Path) -> io::Result<Self> {
            let mut file = lock_generation(path)?;
            let event = Self::for_generation(path, read_generation(&mut file)?)?;
            file.unlock()?;
            Ok(Self {
                event,
                _generation: file,
            })
        }

        fn for_generation(path: &Path, generation: u64) -> io::Result<OwnedHandle> {
            let mut hash = DefaultHasher::new();
            path.hash(&mut hash);
            let id = hash.finish();
            let name: Vec<_> = format!("Local\\Hayatty.Mcp.Close.{id:016x}.{generation:016x}\0")
                .encode_utf16()
                .collect();
            // SAFETY: the name is NUL-terminated. Each successful call owns
            // one handle to the manual-reset event shared by this generation.
            let handle = unsafe {
                OwnedHandle::from_raw(CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()))
            };
            handle.ok_or_else(io::Error::last_os_error)
        }

        pub(super) fn wait(self) -> io::Result<()> {
            // SAFETY: self keeps the event alive through the wait.
            if unsafe { WaitForSingleObject(self.event.as_raw(), INFINITE) } == WAIT_OBJECT_0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    pub(super) fn signal(path: &Path, mut file: File) -> io::Result<()> {
        let generation = read_generation(&mut file)?;
        let event = Watch::for_generation(path, generation)?;
        // Advance before waking any waiter. Never reset an event that other
        // bridges may not have waited on yet.
        file.rewind()?;
        file.write_all(&generation.wrapping_add(1).to_le_bytes())?;
        // SAFETY: event owns the handle until SetEvent returns.
        if unsafe { SetEvent(event.as_raw()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[test]
    fn old_bridge_handles_do_not_stop_restarted_bridges() {
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;

        let path = std::env::temp_dir().join(format!("hayatty-restart-{}", std::process::id()));
        let watch = || Watch::new(&path).unwrap();
        let window = || WindowGuard::acquire(path.clone()).unwrap();
        let status = |watch: &Watch| {
            // SAFETY: the borrowed watch owns the event during this nonblocking check.
            unsafe { WaitForSingleObject(watch.event.as_raw(), 0) }
        };

        let first = window();
        let old = [watch(), watch()];
        drop(first);
        assert_eq!(old.each_ref().map(status), [WAIT_OBJECT_0; 2]);

        // Leave both old handles alive, including one whose waiter may not
        // have run yet. The new GUI can start before or after its bridge.
        let second = window();
        let after_gui = watch();
        assert_eq!(status(&after_gui), WAIT_TIMEOUT);
        assert_eq!(old.each_ref().map(status), [WAIT_OBJECT_0; 2]);
        drop(second);
        assert_eq!(status(&after_gui), WAIT_OBJECT_0);

        let before_gui = watch();
        assert_eq!(status(&before_gui), WAIT_TIMEOUT);
        let third = window();
        assert_eq!(status(&before_gui), WAIT_TIMEOUT);
        drop(third);
        assert_eq!(status(&before_gui), WAIT_OBJECT_0);
        assert_eq!(status(&after_gui), WAIT_OBJECT_0);
        assert_eq!(old.each_ref().map(status), [WAIT_OBJECT_0; 2]);
        drop((old, after_gui, before_gui));

        let restarted = window();
        let normal = watch();
        assert_eq!(status(&normal), WAIT_TIMEOUT);
        drop(restarted);
        assert_eq!(status(&normal), WAIT_OBJECT_0);
        drop(normal);
        std::fs::remove_file(path.with_added_extension("generation")).unwrap();
        std::fs::remove_file(path).unwrap();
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
        _registration: File,
    }

    impl Watch {
        pub(super) fn new(path: &Path) -> io::Result<Self> {
            // A shared lock on the watched file itself would mask the last window.
            let registration = open_shared(&path.with_added_extension("generation"))?;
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
            Ok(Self {
                queue,
                _file: file,
                _registration: registration,
            })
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
    fn a_live_window_or_bridge_protects_both_old_markers() {
        let path = discovery::directory().unwrap().join("test-old-pair");
        let generation = path.with_added_extension("generation");
        let old = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
        let age = || {
            for marker in [&path, &generation] {
                open(marker).unwrap().set_modified(old).unwrap();
            }
        };
        age();
        let check = || {
            let _ = remove_stale_pair(&path);
            assert!(path.exists() && generation.exists());
        };
        let guard = WindowGuard::acquire(path.clone()).unwrap();
        check();
        drop(guard);
        // The newly written notification or generation protects the old pair.
        check();
        age();
        let bridge = platform::Watch::new(&path).unwrap();
        check();
        drop(bridge);
        // Another test may be starting a process, which holds a copy of the lock for a moment.
        let start = std::time::Instant::now();
        while let Err(error) = remove_stale_pair(&path) {
            let waiting = start.elapsed() < Duration::from_secs(10);
            assert!(
                waiting && error.kind() == io::ErrorKind::WouldBlock,
                "{error}"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!path.exists() && !generation.exists());
    }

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
            .env(CHILD, std::process::id().to_string())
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
        let path = window_file().unwrap();
        fs::remove_file(path.with_added_extension("generation")).unwrap();
        fs::remove_file(path).unwrap();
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
        for path in [file, other_file] {
            std::fs::remove_file(path.with_added_extension("generation")).unwrap();
            std::fs::remove_file(path).unwrap();
        }
    }
}
