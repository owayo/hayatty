//! 疑似コンソール。OS 標準と同梱版の 2 通りを、同じ形で扱う。

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::{
    FreeLibrary, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HMODULE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
use windows_sys::core::HRESULT;

use crate::PtyError;
use crate::fileinfo::file_version;
use crate::handle::{OwnedHandle, pipe};
use crate::launch::launch;
use crate::process::{HostProcess, ProcessEntry, child_processes, open_process_for_query};
use crate::sha256;

// 配布スクリプトと同じ Directory.Packages.props の値をビルド時に埋め込む。
const PINNED_DLL_SHA256: &str = env!("HAYATTY_CONPTY_DLL_SHA256");
const PINNED_EXE_SHA256: &str = env!("HAYATTY_OPENCONSOLE_SHA256");

/// 照合の済んだ、同梱版のファイルの組。[`pinned_bundle`] だけが作る。
#[derive(Clone, Debug)]
pub struct BundledFiles {
    dir: PathBuf,
    /// `conpty.dll` と `OpenConsole.exe` の SHA-256（16 進の小文字）。
    pub dll_sha256: String,
    pub exe_sha256: String,
    /// 照合した 2 つのファイル。この組か複製がある間は開いておき、書き換え、削除、名前の変更を防ぐ。
    _files: Arc<[File; 2]>,
}

impl BundledFiles {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn dll(&self) -> PathBuf {
        self.dir.join("conpty.dll")
    }

    pub fn host_exe(&self) -> PathBuf {
        self.dir.join("OpenConsole.exe")
    }
}

/// `dir` にある `conpty.dll` と `OpenConsole.exe` が、確かめた版と同じかを照合する。
///
/// 同じでなければ誤りを返す。読み込む前に必ずここを通るので、確かめていないファイルは実行されない。
/// 照合には数ミリ秒かかる。返り値を持っていれば中身は変わらないので、複製して使い回せる。
pub fn pinned_bundle(dir: &Path) -> io::Result<BundledFiles> {
    let dir = dir.canonicalize()?;
    let open = |name| {
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let files = [open("conpty.dll")?, open("OpenConsole.exe")?];
    let dll_sha256 = sha256::reader_hex(&files[0])?;
    let exe_sha256 = sha256::reader_hex(&files[1])?;
    if dll_sha256 != PINNED_DLL_SHA256 || exe_sha256 != PINNED_EXE_SHA256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            PtyError::BundleMismatch {
                dll_sha256,
                exe_sha256,
            },
        ));
    }
    Ok(BundledFiles {
        dir,
        dll_sha256,
        exe_sha256,
        _files: Arc::new(files),
    })
}

/// 使う ConPTY の実体。
#[derive(Clone, Debug)]
pub enum Backend {
    /// OS に入っているもの。`kernel32.dll` の関数と `conhost.exe`。
    Inbox,
    /// 再配布用のパッケージのもの。`conpty.dll` と、その隣の `OpenConsole.exe`。
    Bundled(BundledFiles),
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::Inbox => "inbox",
            Backend::Bundled(_) => "bundled",
        }
    }

    /// 疑似コンソールの実体として動く実行ファイル。
    pub fn host_exe(&self) -> PathBuf {
        match self {
            Backend::Inbox => system_directory().join("conhost.exe"),
            Backend::Bundled(files) => files.host_exe(),
        }
    }

    /// 上の実行ファイルの版。読めなければ `None`。
    pub fn host_version(&self) -> Option<String> {
        file_version(&self.host_exe())
    }
}

fn system_directory() -> PathBuf {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` は書き込める領域で、長さを正しく渡している。
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..len]))
}

/// 実体の準備を待つ長さの上限。ふつうは 10 ミリ秒ほどで終わる。
const READY_TIMEOUT_MS: u32 = 30_000;

/// 起動済みの実体（プロセス、参照、合図のパイプ）を、`HPCON` にまとめる関数。
type PackFn = unsafe extern "system" fn(HANDLE, HANDLE, HANDLE, *mut HPCON) -> HRESULT;
type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type CloseFn = unsafe extern "system" fn(HPCON);
type ReleaseFn = unsafe extern "system" fn(HPCON) -> HRESULT;

/// 読み込んだ DLL。捨てるときに手放す。
struct Library(HMODULE);

// SAFETY: モジュールのハンドルは、プロセスの中のどのスレッドからでも使える。
unsafe impl Send for Library {}
// SAFETY: 同上。
unsafe impl Sync for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: `LoadLibraryExW` が返した自分のハンドルを、1 回だけ手放す。
        unsafe { FreeLibrary(self.0) };
    }
}

/// ConPTY の関数の組。
pub(crate) struct Api {
    /// 同梱版だけが使う。OS 標準は `CreatePseudoConsole` で作る。
    pack: Option<PackFn>,
    resize: ResizeFn,
    close: CloseFn,
    /// 参照を手放す関数。無い版がある。
    release: Option<ReleaseFn>,
    /// 同梱版の DLL が、実体のプロセスのハンドルを複製する関数を持つか。
    has_duplicate_host_handle: bool,
    /// 関数の実体がある DLL。同梱版のとき、関数を使う間は読み込んだままにする。
    library: Option<Library>,
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// モジュールから関数を探す。`name` は NUL で終わること。
fn find(module: HMODULE, name: &[u8]) -> Option<unsafe extern "system" fn() -> isize> {
    debug_assert_eq!(name.last(), Some(&0));
    // SAFETY: `module` は読み込み済みのモジュールで、`name` は NUL で終わる。
    unsafe { GetProcAddress(module, name.as_ptr()) }
}

impl Api {
    fn load(backend: &Backend) -> io::Result<Api> {
        match backend {
            Backend::Inbox => {
                let name: Vec<u16> = "kernel32.dll".encode_utf16().chain(Some(0)).collect();
                // SAFETY: `name` は NUL で終わる。kernel32.dll は、どのプロセスにも読み込まれている。
                let kernel32 = unsafe { GetModuleHandleW(name.as_ptr()) };
                // 参照を手放す関数は、新しい Windows にだけある。
                let release = if kernel32.is_null() {
                    None
                } else {
                    find(kernel32, b"ReleasePseudoConsole\0").map(|f| {
                        // SAFETY: この名前の関数は `HRESULT ReleasePseudoConsole(HPCON)` である。
                        // 関数ポインタどうしの、形だけの読み替えである。
                        unsafe {
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, ReleaseFn>(
                                f,
                            )
                        }
                    })
                };
                Ok(Api {
                    pack: None,
                    resize: ResizePseudoConsole,
                    close: ClosePseudoConsole,
                    release,
                    has_duplicate_host_handle: false,
                    library: None,
                })
            }
            Backend::Bundled(files) => {
                let path = wide(&files.dll());
                // DLL の隣にあるものを先に探す指定で読み込む。パスは絶対パスである。
                // SAFETY: `path` は NUL で終わる。照合の済んだ DLL だけが、ここへ来る。
                let module = unsafe {
                    LoadLibraryExW(
                        path.as_ptr(),
                        std::ptr::null_mut(),
                        LOAD_WITH_ALTERED_SEARCH_PATH,
                    )
                };
                if module.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let library = Library(module);
                let need = |name: &[u8]| {
                    find(module, name).ok_or_else(|| {
                        io::Error::other(PtyError::MissingExport(
                            String::from_utf8_lossy(&name[..name.len() - 1]).into_owned(),
                        ))
                    })
                };
                // SAFETY: 3 つとも、パッケージのソース（winconpty.cpp）に書かれた形の関数である。
                // 関数ポインタどうしの、形だけの読み替えである。
                let (pack, resize, close) = unsafe {
                    (
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, PackFn>(need(
                            b"ConptyPackPseudoConsole\0",
                        )?),
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, ResizeFn>(
                            need(b"ConptyResizePseudoConsole\0")?,
                        ),
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseFn>(need(
                            b"ConptyClosePseudoConsole\0",
                        )?),
                    )
                };
                let release = find(module, b"ConptyReleasePseudoConsole\0").map(|f| {
                    // SAFETY: ヘッダに `HRESULT ConptyReleasePseudoConsole(HPCON)` とある。
                    unsafe {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, ReleaseFn>(f)
                    }
                });
                Ok(Api {
                    pack: Some(pack),
                    resize,
                    close,
                    release,
                    has_duplicate_host_handle: find(module, b"ConptyDuplicateHostProcessHandle\0")
                        .is_some(),
                    library: Some(library),
                })
            }
        }
    }
}

fn check(hr: HRESULT, failure: fn(u32) -> PtyError) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(failure(hr as u32)))
    } else {
        Ok(())
    }
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols.min(i16::MAX as u16) as i16,
        Y: rows.min(i16::MAX as u16) as i16,
    }
}

/// 端末の側が持つ、パイプの端。
pub struct PtyEnds {
    /// 端末から疑似コンソールへ書く側（キー入力と、問い合わせへの応答）。
    pub input: OwnedHandle,
    /// 疑似コンソールから端末が読む側（アプリの出力）。
    pub output: OwnedHandle,
}

/// 疑似コンソール。
///
/// 閉じ方には決まりがある（設計文書 05 の 8 章）。出力を読み続けたまま閉じること。読み手がいない
/// 状態で閉じると、古い Windows では閉じる処理が戻らない。捨てるとき（`Drop`）にも閉じるので、
/// 読み手のスレッドを先に止めないこと。
pub struct PseudoConsole {
    api: Arc<Api>,
    hpc: HPCON,
    backend: &'static str,
    /// 疑似コンソールの側の端。子プロセスを起動した後で閉じる。
    pty_ends: Option<(OwnedHandle, OwnedHandle)>,
    host: Option<HostProcess>,
    /// 子の起動中だけ、同梱版の準備と実体の終了を別々に監視する。
    starting: Option<Box<Startup>>,
    released: bool,
    closed: bool,
}

// SAFETY: `HPCON` は、プロセスの中のどのスレッドからでも使える値である。
// 大きさの変更と閉じる処理は、別のスレッドから呼ばれることを前提に作られている。
unsafe impl Send for PseudoConsole {}

/// 計測するセッション同士だけ、作成前後のプロセス一覧の比較が重ならないようにする。
static CREATE_LOCK: Mutex<()> = Mutex::new(());

fn new_host(before: &[ProcessEntry], after: Vec<ProcessEntry>) -> Option<ProcessEntry> {
    let mut added = after.into_iter().filter(|p| {
        (p.exe.eq_ignore_ascii_case("conhost.exe") || p.exe.eq_ignore_ascii_case("OpenConsole.exe"))
            && !before.iter().any(|old| old.pid == p.pid)
    });
    let host = added.next()?;
    // 計測しないセッションも同時に作られ、候補が複数あれば特定できない。
    added.next().is_none().then_some(host)
}

fn find_host(before: Vec<ProcessEntry>) -> Option<HostProcess> {
    let after = child_processes(std::process::id()).ok()?;
    let p = new_host(&before, after)?;
    Some(HostProcess {
        pid: p.pid,
        exe: p.exe,
        handle: open_process_for_query(p.pid).ok()?,
    })
}

/// 疑似コンソールの準備に失敗したときの誤り。[`console_failed`] で見分ける。
#[derive(Debug)]
pub struct ConsoleError(io::Error);

impl std::fmt::Display for ConsoleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ConsoleError {}

impl PtyError {
    /// Look through the creation-stage marker without changing the retry decision.
    pub fn from_io(err: &io::Error) -> Option<&Self> {
        let inner = err.get_ref()?;
        if let Some(created) = inner.downcast_ref::<ConsoleError>() {
            return created.0.get_ref()?.downcast_ref();
        }
        inner.downcast_ref()
    }
}

fn console_error(err: io::Error) -> io::Error {
    io::Error::new(err.kind(), ConsoleError(err))
}

/// 疑似コンソールの準備に失敗したか。真なら子はまだ動いていないので、別の実体でやり直せる。
pub fn console_failed(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<ConsoleError>())
}

/// 最初のスレッドが終了しても、プロセスごと終了していたら子を接続できない。
pub(crate) struct Startup {
    thread: OwnedHandle,
    process: std::os::windows::io::OwnedHandle,
    timeout_ms: u32,
}

impl Startup {
    fn check_host(&self) -> io::Result<()> {
        // SAFETY: 自分で起動した OpenConsole のプロセスハンドルの複製である。
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(()),
            WAIT_OBJECT_0 => Err(io::Error::other(PtyError::HostExited)),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// 止めておいた子を動かす直前に、準備と実体の両方を確かめる。
    pub(crate) fn wait_ready(&self) -> io::Result<()> {
        // SAFETY: 開いている自分のハンドルである。
        match unsafe { WaitForSingleObject(self.thread.as_raw(), self.timeout_ms) } {
            WAIT_OBJECT_0 => self.check_host(),
            WAIT_TIMEOUT => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                PtyError::HostTimeout,
            )),
            _ => Err(io::Error::last_os_error()),
        }
        .map_err(console_error)
    }
}

/// 作った疑似コンソールの値、計測用の実体のプロセス、子を動かすまでの監視用ハンドル。
type Created = (HPCON, Option<HostProcess>, Option<Box<Startup>>);

fn create_inbox(
    size: COORD,
    flags: u32,
    (input, output): &(OwnedHandle, OwnedHandle),
    track_host: bool,
) -> io::Result<Created> {
    let guard = track_host.then(|| CREATE_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
    let before = guard
        .as_ref()
        .and_then(|_| child_processes(std::process::id()).ok());
    let mut hpc: HPCON = 0;
    // SAFETY: 2 つのハンドルは開いたパイプの端で、`hpc` は有効な出力先である。
    // 疑似コンソールは、渡したハンドルを自分用に複製する。
    let hr = unsafe { CreatePseudoConsole(size, input.as_raw(), output.as_raw(), flags, &mut hpc) };
    check(hr, PtyError::Create)?;
    Ok((hpc, before.and_then(find_host), None))
}

fn create_bundled(
    pack: PackFn,
    exe: &Path,
    size: COORD,
    flags: u32,
    (input, output): &(OwnedHandle, OwnedHandle),
    track_host: bool,
) -> io::Result<Created> {
    let started = launch(exe, (size.X, size.Y), flags, input, output)?;
    // SAFETY: pack に引き渡す前の開いたハンドルを、この場で複製する。
    let process =
        unsafe { BorrowedHandle::borrow_raw(started.process.as_raw()) }.try_clone_to_owned()?;
    let host = if track_host {
        Some(HostProcess {
            pid: started.pid,
            exe: "OpenConsole.exe".into(),
            handle: open_process_for_query(started.pid)?,
        })
    } else {
        None
    };
    let mut hpc: HPCON = 0;
    // SAFETY: 3 つとも開いている自分のハンドルで、`hpc` は有効な出力先である。
    let hr = unsafe {
        pack(
            started.process.as_raw(),
            started.reference.as_raw(),
            started.signal.as_raw(),
            &mut hpc,
        )
    };
    check(hr, PtyError::Create)?;
    // 成功したら、閉じる関数が 3 つとも閉じる。
    started.process.into_raw();
    started.reference.into_raw();
    started.signal.into_raw();
    let startup = Startup {
        thread: started.starting,
        process,
        timeout_ms: READY_TIMEOUT_MS,
    };
    Ok((hpc, host, Some(Box::new(startup))))
}

impl PseudoConsole {
    /// 実体のプロセスを追跡せずに疑似コンソールを作る。
    ///
    /// `flags` は `CreatePseudoConsole` の `dwFlags` で、ふつうは 0 にする。カーソル位置を引き継ぐ
    /// 指定（`PSEUDOCONSOLE_INHERIT_CURSOR`）は使わない。`pipe_buffer` は、パイプのバッファの
    /// 大きさの希望である（0 は OS の既定）。
    pub fn create(
        backend: &Backend,
        cols: u16,
        rows: u16,
        flags: u32,
        pipe_buffer: u32,
    ) -> io::Result<(PseudoConsole, PtyEnds)> {
        Self::create_with_tracking(backend, cols, rows, flags, pipe_buffer, false)
    }

    pub(crate) fn create_with_tracking(
        backend: &Backend,
        cols: u16,
        rows: u16,
        flags: u32,
        pipe_buffer: u32,
        track_host: bool,
    ) -> io::Result<(PseudoConsole, PtyEnds)> {
        // 入力: 端末が書き、疑似コンソールが読む。出力: 疑似コンソールが書き、端末が読む。
        let (in_read, in_write) = pipe(pipe_buffer)?;
        let (out_read, out_write) = pipe(pipe_buffer)?;
        let ends = PtyEnds {
            input: in_write,
            output: out_read,
        };
        let pc = Self::create_on(backend, cols, rows, flags, (in_read, out_write), track_host)?;
        Ok((pc, ends))
    }

    /// 渡されたパイプの端（入力を読む側、出力を書く側）につなぐ。どちらも同期の端であること。
    ///
    /// 失敗は、すべて [`ConsoleError`] に包んで返す。
    pub(crate) fn create_on(
        backend: &Backend,
        cols: u16,
        rows: u16,
        flags: u32,
        (in_read, out_write): (OwnedHandle, OwnedHandle),
        track_host: bool,
    ) -> io::Result<PseudoConsole> {
        let size = coord(cols, rows);
        let ends = (in_read, out_write);
        let open = || -> io::Result<(Api, Created)> {
            let api = Api::load(backend)?;
            let created = match (backend, api.pack) {
                (Backend::Bundled(files), Some(pack)) => {
                    create_bundled(pack, &files.host_exe(), size, flags, &ends, track_host)?
                }
                _ => create_inbox(size, flags, &ends, track_host)?,
            };
            Ok((api, created))
        };
        let (api, (hpc, host, starting)) = open().map_err(console_error)?;
        let api = Arc::new(api);
        Ok(PseudoConsole {
            api,
            hpc,
            backend: backend.name(),
            pty_ends: Some(ends),
            host,
            starting,
            released: false,
            closed: false,
        })
    }

    /// 実体がまだ準備をしているか。
    fn starting(&self) -> bool {
        // SAFETY: 開いている自分のハンドルである。待たずに、終わったかだけを見る。
        self.starting
            .as_ref()
            .is_some_and(|s| unsafe { WaitForSingleObject(s.thread.as_raw(), 0) } != WAIT_OBJECT_0)
    }

    /// 子を作る前にも実体の終了を検出する。OS 標準の準備は Windows に任せる。
    pub(crate) fn startup(&self) -> io::Result<Option<&Startup>> {
        if let Some(startup) = &self.starting {
            startup.check_host().map_err(console_error)?;
        }
        Ok(self.starting.as_deref())
    }

    /// 読み込んだ `conpty.dll`。返り値がある間は、解放されない。OS 標準では `None`。
    pub(crate) fn library(&self) -> Option<Arc<Api>> {
        self.api.library.is_some().then(|| self.api.clone())
    }

    /// 子プロセスの起動に渡す値。
    pub(crate) fn raw(&self) -> HPCON {
        self.hpc
    }

    pub fn backend(&self) -> &'static str {
        self.backend
    }

    /// 実体のプロセス。追跡しないときや、見つけられなかったときは `None`。
    pub fn host(&self) -> Option<&HostProcess> {
        self.host.as_ref()
    }

    /// 同梱版の DLL が、実体のプロセスのハンドルを複製する関数を持つか。OS 標準では、常に偽。
    pub fn has_duplicate_host_handle(&self) -> bool {
        self.api.has_duplicate_host_handle
    }

    /// 大きさを変える。
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        // SAFETY: `hpc` は、まだ閉じていない自分の疑似コンソールである。
        let hr = unsafe { (self.api.resize)(self.hpc, coord(cols, rows)) };
        check(hr, PtyError::Resize)
    }

    /// 待たずに大きさを変える。前の変更が読まれずにたまり、書けば待つことになるなら、何もせずに
    /// 偽を返す。
    ///
    /// 実体は、出力を書き終えるまで変更を読まないことがある。出力を読むスレッドがここで待つと、
    /// 互いに待ち合う。
    pub(crate) fn try_resize(&self, cols: u16, rows: u16) -> io::Result<bool> {
        // 番号、列、行を 2 バイトずつ書く。
        if self.signal_room() < 6 {
            return Ok(false);
        }
        self.resize(cols, rows).map(|()| true)
    }

    /// 大きさの変更を伝えるパイプの空き（バイト）。調べられなければ、空いているとみなす。
    fn signal_room(&self) -> u32 {
        let mut info = FILE_PIPE_LOCAL_INFORMATION::default();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: `hpc` は、3 つのハンドルを並べた構造体を指す。OS と共有する形として決まっていて、
        // 先頭が合図のパイプである（winconpty.h の `PseudoConsole`）。出力先は有効な変数である。
        let result = unsafe {
            NtQueryInformationFile(
                *(self.hpc as *const HANDLE),
                &mut status,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                FilePipeLocalInformation,
            )
        };
        if result < 0 {
            u32::MAX
        } else {
            info.WriteQuotaAvailable
        }
    }

    /// 疑似コンソールの側の端（入力, 出力）が、子プロセスへ継承される状態になっているか。
    /// 調査用である。端を閉じた後は `None`。
    pub fn pty_ends_inheritable(&self) -> Option<(bool, bool)> {
        let (input, output) = self.pty_ends.as_ref()?;
        let flag = |h: &OwnedHandle| {
            let mut flags = 0u32;
            // SAFETY: 開いている自分のハンドルで、出力先は有効な変数である。
            let ok = unsafe { GetHandleInformation(h.as_raw(), &mut flags) };
            ok != 0 && flags & HANDLE_FLAG_INHERIT != 0
        };
        Some((flag(input), flag(output)))
    }

    /// 疑似コンソールの側のパイプの端を閉じる。子プロセスを起動した後で呼ぶ。
    ///
    /// 疑似コンソールは自分用の複製を持っているので、こちらの端は要らない。出力の側を閉じて
    /// おかないと、疑似コンソールが終わっても、読み手に「終わり」が届かない。
    pub fn close_pty_ends(&mut self) {
        self.pty_ends = None;
        self.starting = None;
    }

    /// 参照を手放す関数を持つか。
    pub fn can_release(&self) -> bool {
        self.api.release.is_some()
    }

    /// 疑似コンソールへの参照を手放す。子プロセスを起動した後で呼ぶ。
    ///
    /// 手放した後は、最後のクライアントが終わると、実体のプロセスが自分で終わり、出力のパイプが
    /// 閉じる。読み手は「終わり」まで読めばよい。関数が無い版では何もせず、`Ok(false)` を返す。
    pub fn release(&mut self) -> io::Result<bool> {
        let Some(release) = self.api.release else {
            return Ok(false);
        };
        if self.released {
            return Ok(true);
        }
        // SAFETY: `hpc` は、まだ閉じていない自分の疑似コンソールである。
        let hr = unsafe { release(self.hpc) };
        check(hr, PtyError::Release)?;
        self.released = true;
        Ok(true)
    }

    pub fn released(&self) -> bool {
        self.released
    }

    /// 閉じる。出力を読み続けているスレッドがある状態で呼ぶこと。
    pub fn close(mut self) {
        self.close_now();
    }

    fn close_now(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.pty_ends = None;
        if let Some(startup) = &self.starting
            && self.starting()
        {
            // 準備の途中で停止した実体は、合図のパイプを閉じても終了できない。
            // SAFETY: まだ子を動かしていない、自分が起動した OpenConsole だけを終了する。
            unsafe { TerminateProcess(startup.process.as_raw_handle(), 1) };
        }
        // SAFETY: `hpc` は自分の疑似コンソールで、ここで 1 回だけ閉じる。
        unsafe { (self.api.close)(self.hpc) };
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        self.close_now();
    }
}

/// 値がポインタとして渡される箇所のための変換。
pub(crate) fn hpcon_as_ptr(hpc: HPCON) -> *const c_void {
    hpc as *const c_void
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common;
    use crate::{EnvPlan, Session, SessionOptions, SpawnOptions, spawn};
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};

    /// 準備の途中で止めた OpenConsole。同梱版が無ければ `None`。
    fn stopped_host() -> Option<(PseudoConsole, PtyEnds)> {
        let backends = common::backends();
        let backend = backends.iter().find(|b| matches!(b, Backend::Bundled(_)))?;
        // 止める前に準備が終わることがあるので、止められるまで作り直す。
        for _ in 0..20 {
            let (console, ends) = PseudoConsole::create(backend, 80, 24, 0, 0).unwrap();
            let starting = console.starting.as_ref().unwrap();
            // SAFETY: 開いている自分のハンドルである。
            unsafe { SuspendThread(starting.thread.as_raw()) };
            thread::sleep(Duration::from_millis(100));
            if console.starting() {
                return Some((console, ends));
            }
        }
        panic!("準備の途中で止められない");
    }

    fn go_on(console: &PseudoConsole) {
        // SAFETY: `stopped_host` で止めた、自分のハンドルである。
        unsafe { ResumeThread(console.starting.as_ref().unwrap().thread.as_raw()) };
    }

    #[test]
    fn a_resize_that_would_wait_is_refused() {
        let Some((console, _ends)) = stopped_host() else {
            return;
        };
        // 合図を読むスレッドが、まだいない。パイプがいっぱいになっても戻る。
        let accepted = (0..5000)
            .take_while(|n| console.try_resize(80 + n % 40, 24).unwrap())
            .count();
        assert!((1..5000).contains(&accepted), "{accepted}");
        assert!(!console.try_resize(100, 30).unwrap());
        go_on(&console);
        let start = std::time::Instant::now();
        while !console.try_resize(100, 30).unwrap() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// 準備より先につながった端末は、入力を読むスレッドを持たない。
    #[test]
    fn the_child_waits_until_the_bundled_host_is_ready() {
        let Some((console, _ends)) = stopped_host() else {
            return;
        };
        let env = EnvPlan::product();
        let options = SpawnOptions {
            command_line: "cmd.exe /d /c exit 0",
            cwd: None,
            env: &env,
            priority_class: 0,
        };
        let (early, child) = thread::scope(|scope| {
            let worker = scope.spawn(|| spawn(&console, &options));
            thread::sleep(Duration::from_millis(300));
            let early = worker.is_finished();
            go_on(&console);
            (early, worker.join().unwrap().unwrap())
        });
        assert!(!early, "準備の前に子が動いた");
        assert!(!console.starting());
        assert_eq!(child.wait(10_000).unwrap(), Some(0));
    }

    /// 同梱版の無い環境でも、起動と再開の間に失敗する経路を通す。
    fn pending_console() -> (PseudoConsole, PtyEnds) {
        use std::os::windows::io::{AsHandle, IntoRawHandle};
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

        if let Some(pair) = stopped_host() {
            return pair;
        }
        let (mut console, ends) = PseudoConsole::create(&Backend::Inbox, 80, 24, 0, 0).unwrap();
        // OS 標準の疑似コンソールに、起動中の実体の代わりとして停止中のプロセスを持たせる。
        let host = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let process = host.as_handle().try_clone_to_owned().unwrap();
        // SAFETY: 待ち合わせ専用。プロセスの終了を最初のスレッドの終了とみなす。
        let thread = unsafe { OwnedHandle::from_raw(host.into_raw_handle()) }.unwrap();
        console.starting = Some(Box::new(Startup {
            thread,
            process,
            timeout_ms: READY_TIMEOUT_MS,
        }));
        (console, ends)
    }

    #[test]
    fn a_terminated_or_stuck_host_fails_before_the_child_runs() {
        let env = EnvPlan::product();
        let options = SpawnOptions {
            command_line: "cmd.exe /d /c exit 0",
            cwd: None,
            env: &env,
            priority_class: 0,
        };
        for terminated in [true, false] {
            let (mut console, ends) = pending_console();
            let startup = console.starting.as_mut().unwrap();
            let process = startup.process.try_clone().unwrap();
            // SAFETY: この試験で起動した実体のハンドルである。
            let exited =
                || unsafe { WaitForSingleObject(process.as_raw_handle(), 10_000) } == WAIT_OBJECT_0;
            if terminated {
                // SAFETY: この試験で起動した実体に限る。
                unsafe { TerminateProcess(process.as_raw_handle(), 1) };
                assert!(exited());
                assert!(console_failed(&startup.wait_ready().unwrap_err()));
            } else {
                startup.timeout_ms = 0;
            }
            let result = spawn(&console, &options);
            drop(ends);
            console.close();
            assert!(exited(), "実体が残った");
            let err = result.err().expect("実体が準備を終えていない");
            assert!(console_failed(&err), "{err}");
            assert_eq!(err.kind() == io::ErrorKind::TimedOut, !terminated);
        }
    }

    #[test]
    fn console_creation_preserves_the_operation_and_hresult() {
        let cause = check(0x8007_0005u32 as i32, PtyError::Create).unwrap_err();
        assert!(!console_failed(&cause));
        let err = io::Error::new(cause.kind(), ConsoleError(cause));
        assert!(console_failed(&err));
        assert!(matches!(
            PtyError::from_io(&err),
            Some(PtyError::Create(0x8007_0005))
        ));
        assert!(err.to_string().contains("0x80070005"));
        assert!(check(0, PtyError::Create).is_ok());
    }

    #[test]
    fn only_failures_before_the_child_starts_are_console_failures() {
        let env = EnvPlan::product();
        let fail = |backend: &Backend, command: &str| {
            let started = Session::start(&SessionOptions::new(backend, command, &env));
            started.err().expect("始められない")
        };
        let me = std::env::current_exe().unwrap();
        let dir = std::env::temp_dir().join(format!("hayatty-conpty-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // 照合の後でファイルを読み込めなくなった同梱版。
        let broken = Backend::Bundled(BundledFiles {
            dir: dir.clone(),
            dll_sha256: String::new(),
            exe_sha256: String::new(),
            _files: Arc::new([File::open(&me).unwrap(), File::open(&me).unwrap()]),
        });
        let err = fail(&broken, "cmd.exe /d /c exit 0");
        assert!(console_failed(&err), "conpty.dll が無い: {err}");
        for backend in common::backends() {
            if let Backend::Bundled(files) = &backend {
                std::fs::copy(files.dll(), dir.join("conpty.dll")).unwrap();
                let err = fail(&broken, "cmd.exe /d /c exit 0");
                assert!(console_failed(&err), "OpenConsole.exe が無い: {err}");
                assert_eq!(err.kind(), io::ErrorKind::NotFound);
            }
            let err = fail(&backend, r"C:\no-such-directory\no-such-program.exe");
            assert!(!console_failed(&err), "{}: {err}", backend.name());
            let mut options = SessionOptions::new(&backend, "cmd.exe /d /c exit 0", &env);
            let missing = dir.join("missing");
            options.cwd = Some(&missing);
            let err = Session::start(&options).err().expect("作業フォルダが無い");
            assert!(!console_failed(&err), "{}: {err}", backend.name());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ordinary_sessions_skip_both_snapshots_and_the_tracking_lock() {
        let guard = CREATE_LOCK.lock().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let env = EnvPlan::product();
            let options = SessionOptions::new(&Backend::Inbox, "cmd.exe /d /c exit 0", &env);
            let session = Session::start(&options).unwrap();
            send.send((crate::process::SNAPSHOTS.get(), session.host().is_some()))
                .unwrap();
            session.finish(Duration::from_secs(10)).unwrap()
        });
        let result = recv.recv_timeout(Duration::from_secs(15));
        drop(guard);
        let finished = worker.join().unwrap();
        assert_eq!(result.unwrap(), (0, false));
        assert_eq!(finished.exit_code, Some(0));
        assert!(finished.host_cpu.is_none());
        assert!(finished.host_exit_time.is_none());
        assert!(finished.host_exit_qpc.is_none());
    }

    #[test]
    fn only_a_unique_new_console_host_can_be_identified() {
        let entry = |pid, exe: &str| ProcessEntry {
            pid,
            parent: 1,
            exe: exe.into(),
        };
        let before = [entry(2, "conhost.exe")];
        let mut after = vec![before[0].clone(), entry(3, "cmd.exe")];
        assert!(new_host(&before, after.clone()).is_none());
        after.push(entry(4, "OPENCONSOLE.EXE"));
        assert_eq!(new_host(&before, after.clone()).unwrap().pid, 4);
        after.push(entry(5, "ConHost.exe"));
        assert!(new_host(&before, after).is_none());
    }
}
