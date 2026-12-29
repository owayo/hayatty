//! Check an OSC 9;9 hint only on the ConPTY launch worker.
use super::Launch;
use std::{
    fs::File,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::{
    Foundation::MAX_PATH,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_TRAVERSE, QueryDosDeviceW,
    },
};

pub(crate) fn local_hostname() -> String {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNameDnsHostname, GetComputerNameExW,
    };
    let mut name = [0u16; 256];
    let mut len = name.len() as u32;
    // SAFETY: len is the buffer capacity in WCHARs. On success it excludes the NUL.
    if unsafe { GetComputerNameExW(ComputerNameDnsHostname, name.as_mut_ptr(), &mut len) } == 0 {
        return String::new();
    }
    String::from_utf16(&name[..len as usize]).unwrap_or_default()
}

// A drive letter can denote a network redirector or an alias to another path.
// Check the current DOS device mapping before opening even the root.
fn local_drive(letter: u8) -> bool {
    let drive = [u16::from(letter), u16::from(b':'), 0];
    let mut targets = [0u16; 512];
    // SAFETY: drive is NUL-terminated. The length is the writable capacity in WCHARs.
    let len =
        unsafe { QueryDosDeviceW(drive.as_ptr(), targets.as_mut_ptr(), targets.len() as u32) };
    let Some(end) = targets[..len as usize].iter().position(|&n| n == 0) else {
        return false;
    };
    String::from_utf16(&targets[..end]).is_ok_and(|s| local_volume(&s))
}

fn local_volume(target: &str) -> bool {
    target
        .strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn open_directory(path: &Path) -> Option<File> {
    let dir = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_TRAVERSE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let info = dir.metadata().ok()?;
    (info.is_dir() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0).then_some(dir)
}

/// CreateProcessW takes a starting directory of up to 258 UTF-16 units. It adds a separator and the
/// terminator to the path.
fn fits(path: &Path) -> bool {
    path.as_os_str().encode_wide().count() <= MAX_PATH as usize - 2
}

/// Whether the next shell can start in the folder of this one. The UI thread asks, so a shared
/// folder is turned down by its name, without reaching for the network.
pub(crate) fn can_start_in(path: &Path) -> bool {
    let first = path.components().next();
    matches!(first, Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        && fits(path)
}

// Open one component at a time without following its final link. Deny renames
// and writes to every checked component until the child has started.
fn checked_directories(path: &Path) -> Option<Vec<File>> {
    if !fits(path) {
        return None;
    }
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    if parts.next()? != Component::RootDir || !local_drive(letter) {
        return None;
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push(r"\");
    let mut held = vec![open_directory(&current)?];
    for part in parts {
        let Component::Normal(name) = part else {
            return None;
        };
        current.push(name);
        held.push(open_directory(&current)?);
    }
    Some(held)
}

pub(super) fn inherit(launch: &mut Launch) -> Option<Vec<File>> {
    if launch.explicit || launch.transient() {
        return None;
    }
    let path = launch.reported_dir.take()?;
    let held = checked_directories(&path)?;
    launch.dir = path;
    Some(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_volume_mappings_are_eligible() {
        assert!(local_volume(r"\Device\HarddiskVolume42"));
        for target in [
            "",
            r"\Device\Mup\server\share",
            r"\Device\LanmanRedirector\server\share",
            r"\??\C:\alias",
            r"\Device\HarddiskVolume1\mount",
        ] {
            assert!(!local_volume(target));
        }
    }

    #[test]
    fn only_a_validated_hint_replaces_the_starting_directory() {
        let root = std::env::temp_dir();
        let dir = root.join(format!("hayatty conemu 猫 {}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let mut launch = Launch::directory(root.clone()).unwrap();
        launch.reported_dir = Some(dir.clone());
        assert!(inherit(&mut launch).is_none());
        assert_eq!(launch.dir, root);
        launch.explicit = false;
        for invalid in [dir.join("missing"), std::env::current_exe().unwrap()] {
            launch.reported_dir = Some(invalid);
            assert!(inherit(&mut launch).is_none());
            assert_eq!(launch.dir, root);
        }
        let link = dir.join("link");
        if std::os::windows::fs::symlink_dir(&root, &link).is_ok() {
            assert!(checked_directories(&link).is_none());
            assert!(checked_directories(&link.join(dir.file_name().unwrap())).is_none());
            std::fs::remove_dir(link).unwrap();
        }
        launch.reported_dir = Some(dir.clone());
        let handles = inherit(&mut launch).unwrap();
        assert_eq!(launch.dir, dir);
        drop(handles);
        std::fs::remove_dir(dir).unwrap();
    }
}
