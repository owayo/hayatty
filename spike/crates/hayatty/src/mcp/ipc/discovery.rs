//! A marker exists only while an explicitly prepared tab is accepting a client.
//! Listing never opens the single-use IPC endpoint or reads terminal data.
use super::{VERIFY_TIME, lifetime, valid_id};
use serde_json::{Value, json};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(test)]
fn test_directory() -> PathBuf {
    // Keep Unix socket names short. A bridge subprocess must find its parent's window.
    let pid = std::env::var("HAYATTY_TEST_BRIDGE_CHILD")
        .ok()
        .and_then(|id| id.parse::<u32>().ok())
        .unwrap_or_else(std::process::id);
    std::env::temp_dir().join(format!("ht-mcp-{pid:x}"))
}

#[cfg(unix)]
pub(super) fn directory() -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: geteuid takes no arguments and always succeeds.
    let uid = unsafe { libc::geteuid() };
    #[cfg(test)]
    let dir = test_directory();
    #[cfg(not(test))]
    let dir = PathBuf::from(format!("/tmp/hayatty-mcp-{uid}"));
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

#[cfg(windows)]
pub(super) fn directory() -> io::Result<PathBuf> {
    #[cfg(test)]
    let dir = test_directory();
    #[cfg(not(test))]
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?)
        .join("Hayatty")
        .join("mcp");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub(super) struct Announcement {
    path: PathBuf,
    file: File,
}

impl Announcement {
    pub(super) fn new(target: &str, workspace: usize, tab: usize) -> io::Result<Self> {
        let path = directory()?.join(format!("{target}.{workspace}.{tab}"));
        let file = File::create_new(&path)?;
        let marker = Self { path, file };
        // A listing may briefly hold a shared lock between create_new and try_lock.
        lock_announcement(&marker.file, || {
            std::thread::sleep(Duration::from_millis(1))
        })?;
        Ok(marker)
    }
}

impl Drop for Announcement {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn lock_announcement(file: &File, mut wait: impl FnMut()) -> io::Result<()> {
    for _ in 0..4 {
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => wait(),
            result => return Ok(result?),
        }
    }
    Ok(file.try_lock()?)
}

fn announcement(name: &str) -> Option<(&str, usize, usize)> {
    let mut parts = name.split('.');
    let target = parts.next()?;
    let index = |s: &str| {
        if !s.bytes().all(|c| c.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
            return None;
        }
        s.parse::<usize>().ok()
    };
    let workspace = index(parts.next()?)?;
    let tab = index(parts.next()?)?;
    (valid_id(target) && parts.next().is_none()).then_some((target, workspace, tab))
}

fn pending(entry: fs::DirEntry) -> Option<Value> {
    let name = entry.file_name();
    let (target, workspace, tab) = announcement(name.to_str()?)?;
    if !entry.file_type().ok()?.is_file() {
        return None;
    }
    // A crash releases the lock, even if it leaves a stale file behind.
    let file = File::open(entry.path()).ok()?;
    if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
        || file.metadata().ok()?.modified().ok()?.elapsed().ok()? >= VERIFY_TIME
    {
        return None;
    }
    Some(json!({"target_id":target,"workspace":workspace,"tab":tab}))
}

pub fn list_pending() -> io::Result<Value> {
    let tabs: Vec<_> = fs::read_dir(directory()?)?
        .flatten()
        .filter_map(pending)
        .take(64)
        .collect();
    Ok(json!({"tabs": tabs}))
}

// Only the tab worker scans the directory, once per acceptance. Listing,
// startup and normal window shutdown never wait for housekeeping.
pub(super) fn remove_stale() {
    if let Ok(own) = lifetime::window_file()
        && let Some(dir) = own.parent()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let _ = remove_marker(&entry.path(), &own);
        }
    }
}

fn remove_marker(path: &Path, own: &Path) -> io::Result<()> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    if announcement(name).is_some() {
        if let Some(_lock) = stale_lock(path, VERIFY_TIME, 0)? {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    let stem = name.strip_suffix(".generation").unwrap_or(name);
    let Some(id) = stem.strip_prefix("windows-") else {
        return Ok(());
    };
    if id.len() != 16
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Ok(());
    }
    let window = path.with_file_name(stem);
    if window != own {
        lifetime::remove_stale_pair(&window)?;
    }
    Ok(())
}

// Never follow a link or delete a marker that was refreshed while waiting.
// A missing member of a pair is distinct from one that must be preserved.
pub(super) fn stale_lock(path: &Path, expiry: Duration, size: u64) -> io::Result<Option<File>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let old = |meta: &fs::Metadata| -> io::Result<()> {
        if meta.is_file()
            && (meta.len() == 0 || meta.len() == size)
            && meta.modified()?.elapsed().unwrap_or_default() >= expiry
        {
            Ok(())
        } else {
            Err(io::ErrorKind::WouldBlock.into())
        }
    };
    old(&meta)?;
    let file = File::options().read(true).write(true).open(path)?;
    file.try_lock()?;
    let locked = file.metadata()?;
    old(&locked)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // A concurrent cleaner may have unlinked this inode before we
        // locked it. Do not remove a newer registration at the same path.
        let current = fs::symlink_metadata(path)?;
        if (current.dev(), current.ino()) != (locked.dev(), locked.ino()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
    }
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn tests_use_a_private_temporary_directory() {
        let dir = directory().unwrap();
        assert!(dir.starts_with(std::env::temp_dir()), "{dir:?}");
        assert_ne!(dir, std::env::temp_dir());
    }

    #[test]
    fn registration_retries_a_listing_lock_without_waiting_forever() {
        let path = directory().unwrap().join("test-listing");
        let file = File::create_new(&path).unwrap();
        let reader = File::open(&path).unwrap();
        reader.lock_shared().unwrap();
        let error = lock_announcement(&file, || {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        lock_announcement(&file, || reader.unlock().unwrap()).unwrap();
        assert!(matches!(
            reader.try_lock_shared(),
            Err(TryLockError::WouldBlock)
        ));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn only_expired_unlocked_markers_with_exact_names_are_removed() {
        let dir = directory().unwrap().join("test-stale");
        fs::create_dir(&dir).unwrap();
        let old = SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
        let touch = |name: &str| {
            let path = dir.join(name);
            File::create_new(&path).unwrap().set_modified(old).unwrap();
            path
        };
        let own = touch("windows-0123456789abcdef");
        let own_generation = touch("windows-0123456789abcdef.generation");
        let active = touch("00000000000000000000000000000000.1.2");
        let held = File::options()
            .read(true)
            .write(true)
            .open(&active)
            .unwrap();
        held.lock().unwrap();
        let recent = dir.join("00000000000000000000000000000001.1.2");
        File::create_new(&recent).unwrap();
        let keep = [
            &own,
            &own_generation,
            &active,
            &recent,
            &touch("00000000000000000000000000000001.1.2.more"),
            &touch("00000000000000000000000000000001.+1.2"),
            &touch("windows-0123456789abcde"),
            &touch("windows-0123456789abcdef.other"),
        ];
        for path in keep {
            let _ = remove_marker(path, &own);
            assert!(path.exists(), "{path:?}");
        }
        drop(held);
        remove_marker(&active, &own).unwrap();
        assert!(!active.exists());
        let window = touch("windows-1123456789abcdef");
        let generation = touch("windows-1123456789abcdef.generation");
        remove_marker(&generation, &own).unwrap();
        assert!(!window.exists());
        assert!(!generation.exists());
        let orphan = touch("windows-2123456789abcdef.generation");
        remove_marker(&orphan, &own).unwrap();
        assert!(!orphan.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
