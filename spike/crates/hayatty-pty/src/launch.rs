//! 同梱版の OpenConsole を起動する。
//!
//! `conpty.dll` の `ConptyCreatePseudoConsole` と同じことをする。違いは、最初のスレッドのハンドルを
//! 手放さないことだけである。OpenConsole は、子プロセスの接続を受けるスレッドを作った後で、入力を読む
//! 準備をする。準備より先に接続を処理すると、入力を読むスレッドが作られず、その端末には何も入力
//! できない（ADR-122）。最初のスレッドは準備を終えると終わるので、それを待ってから子を動かす。
//!
//! 起動の約束（引数とデバイスの名前）は公開されていない。同じ版の `conpty.dll` のソース
//! （microsoft/terminal の `src/winconpty/winconpty.cpp`）に合わせる。同梱版を更新したら見比べること。

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr::{from_ref, null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE,
    NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_INHERIT, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};

use crate::handle::{OwnedHandle, pipe};
use crate::process::AttributeList;

#[link(name = "ntdll")]
unsafe extern "system" {
    // windows-sys には宣言が無い。
    fn NtSetSystemInformation(class: i32, information: *const c_void, length: u32) -> NTSTATUS;
}

/// 起動した OpenConsole。
pub(crate) struct Host {
    /// 大きさの変更などの合図を送るパイプ。閉じると OpenConsole が終わる。
    pub signal: OwnedHandle,
    /// 子プロセスが受け継ぐ、コンソールへの参照。
    pub reference: OwnedHandle,
    pub process: OwnedHandle,
    pub pid: u32,
    /// 最初のスレッド。準備を終えると終わる。
    pub starting: OwnedHandle,
}

/// `input` を読み、`output` へ書く OpenConsole を起動する。渡した端は、自分用に複製して使う。
pub(crate) fn launch(
    exe: &Path,
    (cols, rows): (i16, i16),
    flags: u32,
    input: &OwnedHandle,
    output: &OwnedHandle,
) -> io::Result<Host> {
    let server = open_server()?;
    let reference = open_device(
        r"\Reference",
        Some(&server),
        GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE,
        0,
        FILE_SYNCHRONOUS_IO_NONALERT,
    )?;
    let (signal_read, signal) = pipe(0)?;
    let input = inheritable(input)?;
    let output = inheritable(output)?;
    let signal_read = inheritable(&signal_read)?;

    let application: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let arguments = format!(
        "\" --headless {}--width {cols} --height {rows} --signal {:#x} --server {:#x}\0",
        options(flags),
        signal_read.as_raw() as usize,
        server.as_raw() as usize,
    );
    let mut command = vec![u16::from(b'"')];
    command.extend(exe.as_os_str().encode_wide());
    command.extend(arguments.encode_utf16());

    // 要るハンドルだけを渡す。
    let handles = [&server, &input, &output, &signal_read].map(OwnedHandle::as_raw);
    let mut attributes = AttributeList::with_handles(&handles)?;
    // SAFETY: この構造体は、整数とポインタだけからなる。全部のビットが 0 の値は正しい値である。
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = input.as_raw();
    startup.StartupInfo.hStdOutput = output.as_raw();
    startup.StartupInfo.hStdError = output.as_raw();
    startup.lpAttributeList = attributes.ptr();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 2 つの文字列は NUL で終わり、コマンドラインは書き換えてよい領域にある。起動の情報は
    // 拡張版で、その印を付けている。並びに入れたハンドルは、呼び出しの間、開いている。
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            from_ref(&startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、2 つとも、いま作られた自分のハンドルである。
    let handles = unsafe {
        (
            OwnedHandle::from_raw(info.hProcess),
            OwnedHandle::from_raw(info.hThread),
        )
    };
    let (Some(process), Some(starting)) = handles else {
        return Err(io::Error::other(crate::PtyError::InvalidHandle(
            "OpenConsole",
        )));
    };
    Ok(Host {
        signal,
        reference,
        process,
        pid: info.dwProcessId,
        starting,
    })
}

/// `CreatePseudoConsole` の `dwFlags` に当たる引数。
fn options(flags: u32) -> String {
    let mut out = String::new();
    if flags & 0x01 != 0 {
        out.push_str("--inheritcursor ");
    }
    if flags & 0x20 != 0 {
        out.push_str("--ambiguousIsWide ");
    }
    out.push_str(match flags & 0x18 {
        0x08 => "--textMeasurement graphemes ",
        0x10 => "--textMeasurement wcswidth ",
        0x18 => "--textMeasurement console ",
        _ => "",
    });
    out
}

/// 子プロセスへ継承できる複製を作る。
fn inheritable(handle: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut copy: HANDLE = null_mut();
    // SAFETY: 開いている自分のハンドルを、自分のプロセスの中で複製する。
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle.as_raw(),
            GetCurrentProcess(),
            &mut copy,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、いま作った自分のハンドルである。
    unsafe { OwnedHandle::from_raw(copy) }
        .ok_or_else(|| io::Error::other(crate::PtyError::InvalidHandle("DuplicateHandle")))
}

fn open_server() -> io::Result<OwnedHandle> {
    let open = || open_device(r"\Device\ConDrv\Server", None, GENERIC_ALL, OBJ_INHERIT, 0);
    open().or_else(|_| {
        // コンソールを使うプログラムがまだ 1 つも動いていないと、ドライバーが読み込まれていない。
        // 132 は SystemConsoleInformation、値は「読み込む」の印である。
        let load = 1u32;
        // SAFETY: 渡した長さぶんの、読める領域である。失敗しても、次で開けずに分かる。
        unsafe { NtSetSystemInformation(132, from_ref(&load).cast(), size_of::<u32>() as u32) };
        open()
    })
}

fn open_device(
    name: &str,
    parent: Option<&OwnedHandle>,
    access: u32,
    flags: u32,
    options: u32,
) -> io::Result<OwnedHandle> {
    let mut name: Vec<u16> = name.encode_utf16().collect();
    let bytes = (name.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.map_or(null_mut(), OwnedHandle::as_raw),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | flags,
        ..Default::default()
    };
    let mut status = IO_STATUS_BLOCK::default();
    let mut handle: HANDLE = null_mut();
    // SAFETY: 名前と属性は、呼び出しの間、有効である。成功したときだけハンドルを引き取る。
    unsafe {
        let result = NtOpenFile(
            &mut handle,
            access,
            &attributes,
            &mut status,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            options,
        );
        if result < 0 {
            let code = RtlNtStatusToDosError(result);
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        OwnedHandle::from_raw(handle)
    }
    .ok_or_else(|| io::Error::other(crate::PtyError::InvalidHandle("NtOpenFile")))
}
