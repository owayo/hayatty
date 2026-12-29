//! コンソールの中で動くプログラム（計測用の子プロセス）が使う、小さな道具。
//!
//! 標準入出力のハンドルは OS が持ち主なので、ここでは閉じない。

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{GetFileType, WriteFile};
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetConsoleProcessList, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents, GetStdHandle,
    INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleMode, SetConsoleOutputCP, WriteConsoleW,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

/// 標準入出力のどれか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Std {
    In,
    Out,
    Err,
}

impl Std {
    pub const ALL: [Std; 3] = [Std::In, Std::Out, Std::Err];

    pub fn name(self) -> &'static str {
        match self {
            Std::In => "stdin",
            Std::Out => "stdout",
            Std::Err => "stderr",
        }
    }
}

/// 標準入出力のハンドル。持ち主は OS で、閉じてはいけない。
#[derive(Clone, Copy, Debug)]
pub struct StdHandle(HANDLE);

/// 標準入出力のハンドルを得る。割り当てられていなければ `None`。
pub fn std_handle(which: Std) -> Option<StdHandle> {
    let id = match which {
        Std::In => STD_INPUT_HANDLE,
        Std::Out => STD_OUTPUT_HANDLE,
        Std::Err => STD_ERROR_HANDLE,
    };
    // SAFETY: 引数は定数である。
    let h = unsafe { GetStdHandle(id) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(StdHandle(h))
    }
}

impl StdHandle {
    /// ハンドルの種類（`GetFileType` の値。2 は文字デバイス、3 はパイプ、1 はディスク）。
    pub fn file_type(self) -> u32 {
        // SAFETY: 標準入出力として得たハンドルである。
        unsafe { GetFileType(self.0) }
    }

    /// コンソールのモード。コンソールのハンドルでなければ `None`。
    pub fn console_mode(self) -> Option<u32> {
        let mut mode = 0u32;
        // SAFETY: 出力先は有効な変数である。コンソールでないハンドルでは、失敗が返るだけである。
        if unsafe { GetConsoleMode(self.0, &mut mode) } == 0 {
            None
        } else {
            Some(mode)
        }
    }

    pub fn set_console_mode(self, mode: u32) -> io::Result<()> {
        // SAFETY: 標準入出力として得たハンドルである。
        if unsafe { SetConsoleMode(self.0, mode) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// `WriteFile` で 1 回だけ書く。返り値は、書けたバイト数。
    pub fn write_once(self, data: &[u8]) -> io::Result<usize> {
        let len = data.len().min(u32::MAX as usize) as u32;
        let mut wrote = 0u32;
        // SAFETY: `data` は `len` バイト以上の読める領域で、`wrote` は有効な変数である。
        let ok = unsafe { WriteFile(self.0, data.as_ptr(), len, &mut wrote, null_mut()) };
        if ok == 0 {
            // SAFETY: 直前の呼び出しの失敗の理由を読むだけである。
            return Err(io::Error::from_raw_os_error(
                unsafe { GetLastError() } as i32
            ));
        }
        Ok(wrote as usize)
    }

    /// `WriteFile` で全部を書く。返り値は、呼び出しの回数と、途中までしか書けなかった回数。
    pub fn write_all(self, mut data: &[u8]) -> io::Result<(u64, u64)> {
        let (mut calls, mut partial) = (0u64, 0u64);
        while !data.is_empty() {
            let n = self.write_once(data)?;
            calls += 1;
            if n < data.len() {
                partial += 1;
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    crate::PtyError::WriteZero,
                ));
            }
            data = &data[n..];
        }
        Ok((calls, partial))
    }

    /// `WriteConsoleW` で 1 回だけ書く。`text` は UTF-16 の符号単位の列。返り値は、書けた符号単位の数。
    pub fn write_console_once(self, text: &[u16]) -> io::Result<usize> {
        let len = text.len().min(u32::MAX as usize) as u32;
        let mut wrote = 0u32;
        // SAFETY: `text` は `len` 個以上の読める領域で、`wrote` は有効な変数である。
        let ok = unsafe { WriteConsoleW(self.0, text.as_ptr(), len, &mut wrote, std::ptr::null()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(wrote as usize)
    }

    /// カーソルの位置（列、行）と、バッファの大きさ（列、行）。コンソールの出力でなければ `None`。
    pub fn cursor_and_size(self) -> Option<((i16, i16), (i16, i16))> {
        // SAFETY: この構造体は整数だけからなる。全部のビットが 0 の値は正しい値である。
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: 出力先は有効な変数である。
        if unsafe { GetConsoleScreenBufferInfo(self.0, &mut info) } == 0 {
            return None;
        }
        Some((
            (info.dwCursorPosition.X, info.dwCursorPosition.Y),
            (info.dwSize.X, info.dwSize.Y),
        ))
    }

    /// 入力を `timeout_ms` だけ待ち、届いている文字を UTF-8 で `out` に足す。
    ///
    /// 仮想端末の入力（`ENABLE_VIRTUAL_TERMINAL_INPUT`）を有効にしてあると、端末からの応答は
    /// キーの押下として届く。押下の文字だけを集める。返り値は、文字が 1 つでも届いたか。
    pub fn read_input_chars(self, timeout_ms: u32, out: &mut Vec<u8>) -> io::Result<bool> {
        // SAFETY: コンソールの入力のハンドルは、入力が届くと合図の状態になる。
        if unsafe { WaitForSingleObject(self.0, timeout_ms) } != WAIT_OBJECT_0 {
            return Ok(false);
        }
        let mut pending = 0u32;
        // SAFETY: 出力先は有効な変数である。
        if unsafe { GetNumberOfConsoleInputEvents(self.0, &mut pending) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if pending == 0 {
            return Ok(false);
        }
        // SAFETY: この構造体は整数だけからなる。全部のビットが 0 の値は正しい値である。
        let mut records: Vec<INPUT_RECORD> = vec![unsafe { std::mem::zeroed() }; pending as usize];
        let mut got = 0u32;
        // SAFETY: `records` は `pending` 件ぶんの書き込める領域である。届いている件数だけを読むので、待たない。
        let ok = unsafe { ReadConsoleInputW(self.0, records.as_mut_ptr(), pending, &mut got) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut units: Vec<u16> = Vec::new();
        for record in &records[..got as usize] {
            if u32::from(record.EventType) != KEY_EVENT {
                continue;
            }
            // SAFETY: 種類がキーなので、共用体のこの枝が有効である。
            let key = unsafe { record.Event.KeyEvent };
            // SAFETY: 文字の共用体は、どちらの枝も 16 ビットの整数として読める。
            let unit = unsafe { key.uChar.UnicodeChar };
            if key.bKeyDown != 0 && unit != 0 {
                for _ in 0..key.wRepeatCount.max(1) {
                    units.push(unit);
                }
            }
        }
        if units.is_empty() {
            return Ok(false);
        }
        out.extend_from_slice(String::from_utf16_lossy(&units).as_bytes());
        Ok(true)
    }
}

/// コンソールのコードページ（入力、出力）。コンソールにつながっていなければ、どちらも 0。
pub fn code_pages() -> (u32, u32) {
    // SAFETY: 引数を取らない関数である。
    unsafe { (GetConsoleCP(), GetConsoleOutputCP()) }
}

/// コンソールのコードページを変える。返り値は、（入力, 出力）のそれぞれが成功したか。
pub fn set_code_pages(input: u32, output: u32) -> (bool, bool) {
    // SAFETY: 引数は整数である。
    unsafe { (SetConsoleCP(input) != 0, SetConsoleOutputCP(output) != 0) }
}

/// コンソールにつながっているプロセスの数。コンソールが無ければ 0。
pub fn console_process_count() -> u32 {
    let mut list = [0u32; 64];
    // SAFETY: `list` は 64 件ぶんの書き込める領域である。
    unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) }
}
