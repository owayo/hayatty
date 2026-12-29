//! 自分の側だけを重ね合わせ入出力にした、名前の無いパイプ。
//!
//! `CreatePipe` の端は重ね合わせに使えない。疑似コンソールに渡す端は同期でなければならない。
//! Rust の標準ライブラリが子プロセスとのパイプに使う作り方と同じである。

use std::io;
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
};
use windows_sys::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, HANDLE, NTSTATUS, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::handle::OwnedHandle;

#[link(name = "ntdll")]
unsafe extern "system" {
    // windows-sys には宣言が無い。
    fn NtCreateNamedPipeFile(
        filehandle: *mut HANDLE,
        desiredaccess: u32,
        objectattributes: *const OBJECT_ATTRIBUTES,
        iostatusblock: *mut IO_STATUS_BLOCK,
        shareaccess: u32,
        createdisposition: u32,
        createoptions: u32,
        namedpipetype: u32,
        readmode: u32,
        completionmode: u32,
        maximuminstances: u32,
        inboundquota: u32,
        outboundquota: u32,
        defaulttimeout: *const i64,
    ) -> NTSTATUS;
}

fn check(status: NTSTATUS, handle: HANDLE) -> io::Result<OwnedHandle> {
    if status < 0 {
        // SAFETY: 値を読み替えるだけである。
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // SAFETY: 成功したので、いま作った自分のハンドルである。
    unsafe { OwnedHandle::from_raw(handle) }
        .ok_or_else(|| io::Error::other(crate::PtyError::InvalidHandle("ConPTY")))
}

/// 返り値は（自分の端、相手の端）。`readable` なら自分が読み、相手が書く。
pub(crate) fn overlapped_pipe(
    readable: bool,
    quota: u32,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut status = IO_STATUS_BLOCK::default();
    let mut path: Vec<u16> = r"\??\PIPE\".encode_utf16().collect();
    let bytes = (path.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: path.as_mut_ptr(),
    };
    let empty = UNICODE_STRING::default();
    let mut attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        ObjectName: &name,
        ..Default::default()
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: 名前と属性は呼び出しの間、有効である。成功したときだけハンドルを引き取る。
    unsafe {
        let result = NtOpenFile(
            &mut handle,
            SYNCHRONIZE | GENERIC_READ,
            &attributes,
            &mut status,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_SYNCHRONOUS_IO_NONALERT,
        );
        let root = check(result, handle)?;
        attributes.ObjectName = &empty;
        attributes.RootDirectory = root.as_raw();
        let timeout = -500_000i64;
        let (ours, theirs, share) = if readable {
            (
                GENERIC_READ,
                GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_WRITE,
            )
        } else {
            (GENERIC_WRITE, GENERIC_READ, FILE_SHARE_READ)
        };
        let result = NtCreateNamedPipeFile(
            &mut handle,
            SYNCHRONIZE | ours,
            &attributes,
            &mut status,
            share,
            FILE_CREATE,
            0,
            0,
            0,
            0,
            1,
            quota,
            quota,
            &timeout,
        );
        let ours = check(result, handle)?;
        attributes.RootDirectory = ours.as_raw();
        let result = NtOpenFile(
            &mut handle,
            SYNCHRONIZE | theirs,
            &attributes,
            &mut status,
            0,
            FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
        );
        Ok((ours, check(result, handle)?))
    }
}
