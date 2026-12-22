//! macOS launch requests. Each window accepts directory paths in its own user session.
use dispatch2::DispatchQueue;
use std::{
    cell::RefCell,
    ffi::{CString, OsString},
    fs::{self, DirBuilder, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, ErrorKind, Read, Write},
    net::Shutdown,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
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
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    // Keep sun_path short even when the application or config lives deep in a directory tree.
    let dir = PathBuf::from(format!("/tmp/hayatty-{uid}-{:016x}", hash.finish()));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "invalid window socket directory",
        ));
    }
    Ok(dir)
}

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
    for (_, path) in sockets.into_iter().rev() {
        match UnixStream::connect(&path) {
            Ok(socket) => return Ok(Some(socket)),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                let _ = fs::remove_file(path);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

pub struct WindowEndpoint(PathBuf);

impl Drop for WindowEndpoint {
    fn drop(&mut self) {
        ENDPOINT.with_borrow_mut(|slot| *slot = None);
        let _ = fs::remove_file(&self.0);
    }
}

/// None means that an existing window has accepted the launch.
pub fn register_or_forward(
    dir: &Path,
    single: bool,
    open: fn(PathBuf) -> bool,
) -> io::Result<Option<WindowEndpoint>> {
    let runtime = runtime_directory()?;
    // Serialize discovery and bind so simultaneous launches cannot both elect a first window.
    let startup = File::open(&runtime)?;
    startup.lock()?;
    if single && let Some(mut socket) = connect_recent(&runtime)? {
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

    #[test]
    fn forwards_to_a_live_window_after_an_unclean_exit() {
        let runtime =
            std::env::temp_dir().join(format!("hayatty-router-test-{}", std::process::id()));
        fs::create_dir(&runtime).unwrap();
        let live_path = runtime.join("1");
        let stale_path = runtime.join("2");
        let live = UnixListener::bind(&live_path).unwrap();
        drop(UnixListener::bind(&stale_path).unwrap());
        // Other tests fork shells. A child can briefly hold the socket until exec closes it.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while UnixStream::connect(&stale_path).is_ok() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut client = connect_recent(&runtime).unwrap().unwrap();
        client.write_all(b"x").unwrap();
        let mut payload = [0];
        live.accept().unwrap().0.read_exact(&mut payload).unwrap();
        assert_eq!(payload, *b"x");
        fs::remove_file(live_path).unwrap();
        assert!(connect_recent(&runtime).unwrap().is_none());
        fs::remove_dir(runtime).unwrap();
    }
}
