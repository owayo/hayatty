//! Take delay-loaded DLLs from System32 only. The helper in delayimp.lib searches the folder of
//! the executable first, so a file next to a portable copy could stand in for a Windows DLL.
//! `/DEPENDENTLOADFLAG` prevents this for the DLLs that load at startup, but not for these.
use std::{
    ffi::{CStr, c_void},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::HMODULE,
    System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA},
};

/// The first fields of `DelayLoadInfo` in delayimp.h.
#[repr(C)]
struct Info {
    size: u32,
    descriptor: *const c_void,
    entry: *const c_void,
    dll: *const u8,
}

const PRE_LOAD_LIBRARY: u32 = 1;

unsafe extern "system" fn notify(step: u32, info: *const Info) -> HMODULE {
    if step != PRE_LOAD_LIBRARY {
        return null_mut();
    }
    // SAFETY: the helper passes a complete structure with a NUL-terminated name.
    unsafe {
        let module = LoadLibraryExA((*info).dll, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        // This ends the process. A null result would send the helper to the default search.
        assert!(
            !module.is_null(),
            "cannot load {:?}",
            CStr::from_ptr((*info).dll.cast())
        );
        module
    }
}

/// The helper looks for a hook with this name.
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static __pfnDliNotifyHook2: unsafe extern "system" fn(u32, *const Info) -> HMODULE = notify;

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::{
        Win32::{
            Foundation::E_INVALIDARG,
            System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW},
            UI::Controls::{TASKDIALOGCONFIG, TaskDialogIndirect},
        },
        core::w,
    };

    #[test]
    fn dialogs_use_the_common_controls_in_the_manifest() {
        let mut path = [0; 512];
        // SAFETY: an empty configuration is refused before anything appears, but the call loads
        // the DLL. The path is written to a buffer of the given length.
        let length = unsafe {
            let empty = TASKDIALOGCONFIG::default();
            let result = TaskDialogIndirect(&empty, null_mut(), null_mut(), null_mut());
            assert_eq!(result, E_INVALIDARG);
            GetModuleFileNameW(
                GetModuleHandleW(w!("comctl32.dll")),
                path.as_mut_ptr(),
                path.len() as u32,
            )
        };
        let path = String::from_utf16_lossy(&path[..length as usize]).to_lowercase();
        assert!(
            path.contains("microsoft.windows.common-controls_6595b64144ccf1df_6."),
            "{path}"
        );
    }
}
