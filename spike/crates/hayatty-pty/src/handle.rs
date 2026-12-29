//! ハンドルの持ち主と、パイプの読み書き。

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
    FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Globalization::{GetACP, GetOEMCP};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Pipes::{CreatePipe, GetNamedPipeInfo};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;

/// 持ち主のいるハンドル。捨てるときに閉じる。
#[derive(Debug)]
pub struct OwnedHandle(HANDLE);

// SAFETY: Windows のハンドルは、プロセスの中のどのスレッドからでも使える値である。
// ここで包むのは、パイプ、プロセス、スナップショットのハンドルで、スレッドに結び付いた状態を持たない。
unsafe impl Send for OwnedHandle {}
// SAFETY: 同上。同じハンドルへの同時の読み書きは、OS が順に処理する。
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    /// 生のハンドルを引き取る。無効な値（NULL と `INVALID_HANDLE_VALUE`）なら `None`。
    ///
    /// # Safety
    ///
    /// `raw` は、呼び出し側が持ち主である開いたハンドルか、無効な値であること。
    /// 引き取った後は、ほかの所で閉じないこと。
    pub unsafe fn from_raw(raw: HANDLE) -> Option<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(OwnedHandle(raw))
        }
    }

    /// 生のハンドル。持ち主は変わらない。
    pub fn as_raw(&self) -> HANDLE {
        self.0
    }

    /// 生のハンドルを渡す。受け取った側が閉じる。
    pub(crate) fn into_raw(self) -> HANDLE {
        std::mem::ManuallyDrop::new(self).0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: このハンドルの持ち主は自分で、ここで 1 回だけ閉じる。
        unsafe { CloseHandle(self.0) };
    }
}

/// 匿名のパイプを作る。返り値は（読む側、書く側）。どちらも子プロセスへ継承しない。
///
/// `buffer_bytes` は、パイプのバッファの大きさの希望である。0 なら OS の既定になる。
pub fn pipe(buffer_bytes: u32) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read: HANDLE = null_mut();
    let mut write: HANDLE = null_mut();
    // SAFETY: 2 つの出力先は有効な変数である。属性に NULL を渡すと、継承しないハンドルになる。
    let ok = unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), buffer_bytes) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、2 つとも、いま作った自分のハンドルである。
    let pair = unsafe { (OwnedHandle::from_raw(read), OwnedHandle::from_raw(write)) };
    match pair {
        (Some(r), Some(w)) => Ok((r, w)),
        _ => Err(io::Error::other(crate::PtyError::InvalidHandle(
            "CreatePipe",
        ))),
    }
}

/// パイプのバッファの大きさ（出る側, 入る側）。パイプでなければ `None`。
pub fn pipe_buffer_sizes(handle: &OwnedHandle) -> Option<(u32, u32)> {
    let (mut out_size, mut in_size) = (0u32, 0u32);
    // SAFETY: 出力先は有効な変数である。使わない出力先には NULL を渡してよい。
    let ok = unsafe {
        GetNamedPipeInfo(
            handle.0,
            null_mut(),
            &mut out_size,
            &mut in_size,
            null_mut(),
        )
    };
    (ok != 0).then_some((out_size, in_size))
}

/// OS の既定のコードページ（ANSI, OEM）。新しいコンソールのコードページは、OEM のほうで始まる。
pub fn system_code_pages() -> (u32, u32) {
    // SAFETY: 引数を取らない関数である。
    unsafe { (GetACP(), GetOEMCP()) }
}

/// 1 回の読み取りの結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    /// 読めたバイト数。相手が長さ 0 で書いたときは 0 になる。
    Data(usize),
    /// 相手が閉じた。これ以上は来ない。
    Eof,
}

/// ハンドルから読む。読めるまで待つ。
pub fn read(handle: &OwnedHandle, buf: &mut [u8]) -> io::Result<ReadOutcome> {
    let len = buf.len().min(u32::MAX as usize) as u32;
    let mut got = 0u32;
    // SAFETY: `buf` は `len` バイト以上の書き込める領域で、`got` は有効な変数である。
    // 重ね合わせ入出力は使わないので、最後の引数は NULL でよい。
    let ok = unsafe { ReadFile(handle.0, buf.as_mut_ptr(), len, &mut got, null_mut()) };
    if ok != 0 {
        return Ok(ReadOutcome::Data(got as usize));
    }
    // SAFETY: 直前の呼び出しの失敗の理由を読むだけである。
    let code = unsafe { GetLastError() };
    match code {
        ERROR_BROKEN_PIPE | ERROR_HANDLE_EOF | ERROR_PIPE_NOT_CONNECTED => Ok(ReadOutcome::Eof),
        _ => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// ハンドルへ、全部を書く。相手が閉じていたら `BrokenPipe` の誤りになる。
pub fn write_all(handle: &OwnedHandle, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let len = data.len().min(u32::MAX as usize) as u32;
        let mut wrote = 0u32;
        // SAFETY: `data` は `len` バイト以上の読める領域で、`wrote` は有効な変数である。
        let ok = unsafe { WriteFile(handle.0, data.as_ptr(), len, &mut wrote, null_mut()) };
        if ok == 0 {
            // SAFETY: 直前の呼び出しの失敗の理由を読むだけである。
            let code = unsafe { GetLastError() };
            return Err(match code {
                ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED => {
                    io::Error::new(io::ErrorKind::BrokenPipe, crate::PtyError::PipeClosed)
                }
                _ => io::Error::from_raw_os_error(code as i32),
            });
        }
        if wrote == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                crate::PtyError::WriteZero,
            ));
        }
        data = &data[wrote as usize..];
    }
    Ok(())
}

/// 高精度のカウンタの、いまの値。プロセスをまたいで比べられる。
pub fn qpc_now() -> i64 {
    let mut value = 0i64;
    // SAFETY: 出力先は有効な変数である。Windows XP より後では失敗しない。
    unsafe { QueryPerformanceCounter(&mut value) };
    value
}

/// 高精度のカウンタの、1 秒あたりの刻みの数。
pub fn qpc_frequency() -> i64 {
    let mut value = 0i64;
    // SAFETY: 出力先は有効な変数である。Windows XP より後では失敗しない。
    unsafe { QueryPerformanceFrequency(&mut value) };
    value.max(1)
}

/// いまの時刻。1601-01-01（UTC）からの 100 ナノ秒の数で、プロセスをまたいで比べられる。
pub fn system_time_100ns() -> u64 {
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: 出力先は有効な変数である。
    unsafe { GetSystemTimePreciseAsFileTime(&mut ft) };
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}
