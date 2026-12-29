//! Wait on the existing status thread. A signalled directory stays signalled
//! through a burst of writes until the next Git read is about to begin.
use super::{Arc, Path, Request, Shared};
use std::{
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::*,
    System::Threading::{
        CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    },
};

// A write signals its directory at once, so a prompt has nothing to wait for.
pub(super) const SETTLE: Duration = Duration::ZERO;
pub(super) const LATE_LIMIT: Duration = Duration::ZERO;

pub(super) fn new_signal() -> Option<OwnedHandle> {
    // SAFETY: the unnamed auto-reset event is owned by Shared.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        (!event.is_null()).then(|| OwnedHandle::from_raw_handle(event))
    }
}

pub(super) fn signal(shared: &Shared) {
    if let Some(event) = &shared.signal {
        unsafe {
            SetEvent(event.as_raw_handle());
        }
    }
}

pub(super) struct Watch {
    handle: HANDLE,
    folder: Option<(u32, u64)>,
}

/// The numbers of the volume and of the folder. They stay the same under another name. The time of
/// creation does not tell two folders apart, because NTFS can hand it on with a name.
fn folder(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    let folder = std::fs::File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open during the call, and info is writable.
    let read = unsafe { GetFileInformationByHandle(folder.as_raw_handle(), &mut info) } != 0;
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    read.then_some((info.dwVolumeSerialNumber, index))
}

impl Watch {
    pub(super) fn new(path: &Path, shared: &Arc<Shared>, _: &Arc<Request>) -> Option<Self> {
        // Without the UI event, the monitor cannot wait on directory handles.
        shared.signal.as_ref()?;
        let folder = folder(path);
        let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        // SAFETY: path is a NUL-terminated name. Only the monitor owns the handle.
        let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 1, filter) };
        (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Self { handle, folder })
    }

    /// The watch stays on its folder when that gets another name, and reports nothing about it.
    pub(super) fn is_on(&self, path: &Path) -> bool {
        folder(path) == self.folder
    }

    pub(super) fn quiet(&self) -> bool {
        // The UI signal can win the wait when a file changes at the same time.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_TIMEOUT }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            FindCloseChangeNotification(self.handle);
        }
    }
}

pub(super) fn wait(event: &OwnedHandle, watches: &mut Vec<Watch>) -> bool {
    // At most the worktree and its shared Git directory, plus the UI signal.
    let mut handles = [event.as_raw_handle(); 3];
    assert!(watches.len() < handles.len());
    for (slot, watch) in handles[1..].iter_mut().zip(watches.iter()) {
        *slot = watch.handle;
    }
    let count = 1 + watches.len() as u32;
    // SAFETY: neither the UI signal nor the watches can close while borrowed.
    let result = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE) };
    if result >= WAIT_OBJECT_0 + count {
        // Fall back to user events if the filesystem stops accepting watches.
        watches.clear();
        return false;
    }
    result != WAIT_OBJECT_0
}

pub(super) fn rearm(watches: &mut Vec<Watch>) {
    watches.retain(|watch| unsafe {
        match WaitForSingleObject(watch.handle, 0) {
            WAIT_TIMEOUT => true,
            WAIT_OBJECT_0 => FindNextChangeNotification(watch.handle) != 0,
            _ => false,
        }
    });
}
