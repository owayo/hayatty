//! A marker exists only while an explicitly prepared tab is accepting a client.
//! Listing never opens the single-use IPC endpoint or reads terminal data.
use super::{VERIFY_TIME, valid_id};
use serde_json::{Value, json};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::PathBuf,
};

#[cfg(unix)]
pub(super) fn directory() -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: geteuid takes no arguments and always succeeds.
    let uid = unsafe { libc::geteuid() };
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
    let base = std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
    let dir = PathBuf::from(base).join("Hayatty").join("mcp");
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
        marker.file.try_lock()?;
        Ok(marker)
    }
}

impl Drop for Announcement {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn pending(entry: fs::DirEntry) -> Option<Value> {
    let name = entry.file_name();
    let mut parts = name.to_str()?.split('.');
    let target = parts.next()?;
    let workspace = parts.next()?.parse::<usize>().ok()?;
    let tab = parts.next()?.parse::<usize>().ok()?;
    if !valid_id(target) || parts.next().is_some() || !entry.file_type().ok()?.is_file() {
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
