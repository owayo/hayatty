//! 実行ファイルの版と、OS の版。

use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};

/// ファイルの版（`10.0.26100.10248` の形）。版の情報を持たないファイルでは `None`。
pub fn file_version(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt as _;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut unused = 0u32;
    // SAFETY: `wide` は NUL で終わる。`unused` は有効な変数である。
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut unused) };
    if size == 0 {
        return None;
    }
    // 整列のために、4 バイトの整数で確保する。
    let mut data = vec![0u32; (size as usize).div_ceil(4)];
    // SAFETY: `data` は `size` バイト以上の書き込める領域である。
    let ok = unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) };
    if ok == 0 {
        return None;
    }
    let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
    let mut info: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `data` は上で埋めた版の情報で、`root` は NUL で終わる。出力先は有効な変数である。
    let ok = unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) };
    if ok == 0 || info.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    // SAFETY: 成功したとき、`info` は `data` の中の `VS_FIXEDFILEINFO` を指す。`data` はまだ生きている。
    // 整列していない可能性に備えて、写し取って読む。
    let fixed = unsafe { std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>()) };
    let (mut major, mut minor) = (fixed.dwFileVersionMS >> 16, fixed.dwFileVersionMS & 0xFFFF);
    let (build, revision) = (fixed.dwFileVersionLS >> 16, fixed.dwFileVersionLS & 0xFFFF);
    // Windows 10 以降に対応する宣言（マニフェスト）を持たないプログラムが OS のファイルの版を
    // 読むと、先頭の 2 つが 6.2 に書き換えられて返る。ビルド番号は書き換えられない。
    // 6.2 の本物（Windows 8）のビルド番号は 9200 なので、それより大きければ 10.0 と分かる。
    if (major, minor) == (6, 2) && build >= 10240 {
        (major, minor) = (10, 0);
    }
    Some(format!("{major}.{minor}.{build}.{revision}"))
}

/// OS の版の文字列（`cmd /c ver` の出力）。得られなければ空文字列。
pub fn os_version_string() -> String {
    std::process::Command::new("cmd")
        .args(["/c", "ver"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}
