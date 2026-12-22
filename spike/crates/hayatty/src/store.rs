//! Load the packaged Explorer extension only during Windows integration calls.
use crate::preferences::Setting;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    Storage::Packaging::Appx::GetCurrentPackageFamilyName,
    System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    },
};

pub fn kind(setting: Setting) -> Option<u32> {
    match setting {
        Setting::StoreDesktop => Some(0),
        Setting::StoreMenu => Some(1),
        _ => None,
    }
}

pub struct Integration {
    module: HMODULE,
    call: unsafe extern "system" fn(u32, u32) -> i32,
}

impl Drop for Integration {
    fn drop(&mut self) {
        // SAFETY: open transfers exactly one LoadLibrary reference to this instance.
        unsafe { FreeLibrary(self.module) };
    }
}

impl Integration {
    pub fn open() -> Result<Self, String> {
        let mut family = [0u16; 128];
        let mut len = family.len() as u32;
        // SAFETY: family has len writable UTF-16 units.
        if unsafe { GetCurrentPackageFamilyName(&mut len, family.as_mut_ptr()) } != 0 {
            return Err(tr!(
                "Store 版をインストールしてから設定してください。",
                "Install the Store app first."
            )
            .into());
        }
        let path = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("Hayatty.Store.Explorer.dll");
        let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path is absolute, in the installed package and NUL-terminated.
        // Only the package directory and System32 may supply dependencies.
        unsafe {
            let module = LoadLibraryExW(
                path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let Some(symbol) = GetProcAddress(module, c"HayattyIntegration".as_ptr().cast()) else {
                FreeLibrary(module);
                return Err(tr!(
                    "Store 版の Windows 連携を読み込めません。",
                    "Could not load Store integration."
                )
                .into());
            };
            // HayattyIntegration is exported by command.cpp with this WINAPI signature.
            let call = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(u32, u32) -> i32,
            >(symbol);
            Ok(Self { module, call })
        }
    }

    pub fn apply(&self, kind: u32, change: Option<bool>) -> Result<bool, String> {
        let action = match change {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        };
        self.invoke(kind, action)
    }

    pub fn sync_language(&self, choice: crate::language::Choice) -> Result<(), String> {
        use crate::language::Choice;
        let action = match choice {
            Choice::Auto => 0,
            Choice::Japanese => 1,
            Choice::English => 2,
        };
        self.invoke(2, action).map(|_| ())
    }

    fn invoke(&self, kind: u32, action: u32) -> Result<bool, String> {
        // SAFETY: self keeps the module loaded for the entire synchronous call.
        match unsafe { (self.call)(kind, action) } as u32 {
            0 => Ok(true),
            1 => Ok(false),
            0x80070050 | 0x800700b7 => Err(tr!(
                "同名のファイルがあるため作成できません。",
                "A file with this name already exists."
            )
            .into()),
            0x80070005 => Err(tr!(
                "アクセスが拒否されました。権限を確認してください。",
                "Access denied. Check permissions."
            )
            .into()),
            0x80070020 => Err(tr!(
                "ファイルが使用中です。閉じてから再試行してください。",
                "File in use. Close it and try again."
            )
            .into()),
            hr => Err(tr_format!(
                "Windows 連携に失敗しました（0x{hr:08X}）。",
                "Windows integration failed (0x{hr:08X})."
            )),
        }
    }
}
