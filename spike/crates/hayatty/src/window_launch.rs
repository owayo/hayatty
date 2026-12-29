//! macOS launch requests. Each window accepts directory paths in its own user session.
use dispatch2::DispatchQueue;
use std::{
    cell::RefCell,
    ffi::{CString, OsString},
    fs::{self, DirBuilder, File, OpenOptions},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, ErrorKind, Read, Write},
    net::Shutdown,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

thread_local! { static ENDPOINT: RefCell<Option<CString>> = const { RefCell::new(None) }; }

pub fn became_key() {
    ENDPOINT.with_borrow(|endpoint| {
        if let Some(path) = endpoint {
            // SAFETY: path is a live NUL-terminated string. NULL sets both times to now.
            unsafe { libc::utimes(path.as_ptr(), std::ptr::null()) };
        }
    });
}

fn runtime_directory() -> io::Result<PathBuf> {
    let mut hash = DefaultHasher::new();
    std::env::current_exe()?.canonicalize()?.hash(&mut hash);
    let config = crate::preferences::settings_dir()?;
    config.canonicalize().unwrap_or(config).hash(&mut hash);
    // Keep sun_path short even when the application or config lives deep in a directory tree.
    let name = format!("/tmp/hayatty-{}-{:016x}", user(), hash.finish());
    Ok(name.into())
}

fn user() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

/// Lock the folder at this path. `None` means that there is none any more.
fn lock(runtime: &Path) -> io::Result<Option<File>> {
    let folder = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(runtime);
    let folder = match folder {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        folder => folder?,
    };
    let meta = folder.metadata()?;
    if meta.uid() != user() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            tr!(
                "ウィンドウ通信用フォルダの所有者またはアクセス権が正しくありません。",
                "Invalid owner or permissions for the window socket directory."
            ),
        ));
    }
    folder.lock()?;
    // Whoever had the lock before may have removed the folder.
    let id = |meta: fs::Metadata| (meta.dev(), meta.ino());
    match fs::symlink_metadata(runtime) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        current => Ok((id(current?) == id(meta)).then_some(folder)),
    }
}

/// Lock the folder, and create it before if there is none.
fn create_and_lock(runtime: &Path) -> io::Result<File> {
    loop {
        match DirBuilder::new().mode(0o700).create(runtime) {
            Err(err) if err.kind() != ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        if let Some(folder) = lock(runtime)? {
            return Ok(folder);
        }
    }
}

/// Remove the folder unless other windows use it.
fn remove_unused(runtime: &Path) {
    // A window that starts now waits for the lock, and then creates the folder again.
    if let Ok(Some(_folder)) = lock(runtime) {
        let _ = fs::remove_dir(runtime);
    }
}

/// Connect to the window that was used last. Remove what windows left that no longer run.
fn connect_recent(runtime: &Path) -> io::Result<Option<UnixStream>> {
    let mut sockets = Vec::new();
    for entry in fs::read_dir(runtime)? {
        let entry = entry?;
        match entry.metadata() {
            Ok(meta) if meta.file_type().is_socket() => {
                sockets.push((meta.modified()?, entry.path()))
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    sockets.sort_unstable();
    let mut recent = None;
    for (_, path) in sockets.into_iter().rev() {
        match UnixStream::connect(&path) {
            Ok(socket) => _ = recent.get_or_insert(socket),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                let _ = fs::remove_file(path);
            }
            Err(err) if recent.is_none() => return Err(err),
            Err(_) => {}
        }
    }
    Ok(recent)
}

pub struct WindowEndpoint(PathBuf);

impl Drop for WindowEndpoint {
    fn drop(&mut self) {
        ENDPOINT.with_borrow_mut(|slot| *slot = None);
        let _ = fs::remove_file(&self.0);
        if let Some(runtime) = self.0.parent() {
            remove_unused(runtime);
        }
    }
}

/// None means that an existing window has accepted the launch.
pub fn register_or_forward(
    dir: &Path,
    single: bool,
    open: fn(PathBuf) -> bool,
) -> io::Result<Option<WindowEndpoint>> {
    register(&runtime_directory()?, dir, single, open)
}

fn register(
    runtime: &Path,
    dir: &Path,
    single: bool,
    open: fn(PathBuf) -> bool,
) -> io::Result<Option<WindowEndpoint>> {
    // Serialize discovery and bind so simultaneous launches cannot both elect a first window.
    let startup = create_and_lock(runtime)?;
    let recent = connect_recent(runtime);
    if single && let Some(mut socket) = recent? {
        drop(startup);
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        socket.set_read_timeout(Some(Duration::from_secs(15)))?;
        socket.write_all(dir.as_os_str().as_bytes())?;
        socket.shutdown(Shutdown::Write)?;
        let mut reply = [0];
        socket.read_exact(&mut reply)?;
        if reply[0] != 1 {
            return Err(io::Error::other(tr!(
                "既存のウィンドウでフォルダを開けません。",
                "Cannot open folder in existing window."
            )));
        }
        return Ok(None);
    }
    let path = runtime.join(std::process::id().to_string());
    // The OS can reuse the PID of a process that exited without removing its socket.
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    // The endpoint takes the lock when it is dropped.
    drop(startup);
    let endpoint = WindowEndpoint(path);
    let address = CString::new(endpoint.0.as_os_str().as_bytes())?;
    std::thread::Builder::new()
        .name("window-launch".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            for connection in listener.incoming() {
                match connection {
                    Ok(socket) => {
                        let _ = receive(socket, open);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })?;
    ENDPOINT.with_borrow_mut(|slot| *slot = Some(address));
    Ok(Some(endpoint))
}

fn receive(mut socket: UnixStream, open: fn(PathBuf) -> bool) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut bytes = Vec::new();
    let limit = libc::PATH_MAX as u64;
    (&mut socket).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || bytes.contains(&0) {
        return socket.write_all(&[0]);
    }
    let dir = PathBuf::from(OsString::from_vec(bytes));
    if !dir.is_absolute() {
        return socket.write_all(&[0]);
    }
    DispatchQueue::main().exec_async(move || {
        let _ = socket.write_all(&[u8::from(open(dir))]);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicBool, Ordering::Relaxed},
    };

    fn new_path() -> PathBuf {
        let id = getrandom::u64().unwrap();
        std::env::temp_dir().join(format!("hayatty-router-test-{id:016x}"))
    }

    /// Leave a socket like a window that was killed.
    fn leave_socket(path: &Path) {
        drop(UnixListener::bind(path).unwrap());
        // Other tests fork shells. A child can briefly hold the socket until exec closes it.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while UnixStream::connect(path).is_ok() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn names(runtime: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(runtime)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn forwards_to_a_live_window_after_an_unclean_exit() {
        let runtime = new_path();
        fs::create_dir(&runtime).unwrap();
        leave_socket(&runtime.join("1"));
        let live = UnixListener::bind(runtime.join("2")).unwrap();
        leave_socket(&runtime.join("3"));
        let mut client = connect_recent(&runtime).unwrap().unwrap();
        assert_eq!(names(&runtime), ["2"]);
        client.write_all(b"x").unwrap();
        let mut payload = [0];
        live.accept().unwrap().0.read_exact(&mut payload).unwrap();
        assert_eq!(payload, *b"x");
        fs::remove_file(runtime.join("2")).unwrap();
        assert!(connect_recent(&runtime).unwrap().is_none());
        fs::remove_dir(runtime).unwrap();
    }

    #[test]
    fn the_last_window_leaves_nothing_behind() {
        let runtime = new_path();
        // Only this window is real. All windows of one process would have the same name.
        let window = || {
            let window = register(&runtime, Path::new("/"), false, |_| false);
            window.unwrap().unwrap()
        };
        let own = std::process::id().to_string();
        drop(window());
        assert!(!runtime.exists());

        let first = window();
        assert_eq!(names(&runtime), [own.as_str()]);
        let other = UnixListener::bind(runtime.join("other")).unwrap();
        leave_socket(&runtime.join("killed"));
        drop(first);
        assert_eq!(names(&runtime), ["killed", "other"]);

        let second = window();
        assert_eq!(names(&runtime), [own.as_str(), "other"]);
        drop(other);
        fs::remove_file(runtime.join("other")).unwrap();
        drop(second);
        assert!(!runtime.exists());
    }

    #[test]
    fn windows_take_turns_even_if_the_last_one_removes_the_folder() {
        let runtime = new_path();
        let busy = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for name in ["1", "2", "3", "4"] {
                let (runtime, busy) = (&runtime, &busy);
                scope.spawn(move || {
                    let path = runtime.join(name);
                    for _ in 0..200 {
                        let startup = create_and_lock(runtime).unwrap();
                        assert!(!busy.swap(true, Relaxed));
                        File::create_new(&path).unwrap();
                        busy.store(false, Relaxed);
                        drop(startup);
                        fs::remove_file(&path).unwrap();
                        remove_unused(runtime);
                    }
                });
            }
        });
        assert!(!runtime.exists());
    }

    #[test]
    fn invalid_socket_directory_uses_the_display_language() {
        use crate::language::Choice;
        let runtime = new_path();
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o770)).unwrap();
        for (choice, expected) in [
            (Choice::English, "socket directory"),
            (Choice::Japanese, "フォルダ"),
        ] {
            choice.apply();
            let err = lock(&runtime).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            assert!(err.to_string().contains(expected), "{err}");
        }
        fs::remove_dir(runtime).unwrap();
    }

    #[test]
    fn a_folder_that_others_can_change_is_not_used() {
        let runtime = new_path();
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(create_and_lock(&runtime).is_err());
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(create_and_lock(&runtime).is_ok());
        let link = new_path();
        std::os::unix::fs::symlink(&runtime, &link).unwrap();
        assert!(create_and_lock(&link).is_err());
        fs::remove_file(link).unwrap();
        fs::remove_dir(runtime).unwrap();
    }
}
