//! 疑似コンソール。OS 標準と同梱版の 2 通りを、同じ形で扱う。

use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{
    FreeLibrary, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HMODULE,
};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::core::HRESULT;

use crate::fileinfo::file_version;
use crate::handle::{OwnedHandle, pipe};
use crate::process::{HostProcess, child_processes, open_process_for_query};
use crate::sha256;

/// 確かめた同梱版（Microsoft.Windows.Console.ConPTY 1.25.261109001、x64）の SHA-256。
///
/// パッケージを取得した後、`conpty.dll` と `OpenConsole.exe` の署名（Microsoft Corporation、
/// 状態は Valid）を確かめ、そのときの値をここに写した。値が違うファイルは読み込まない。
const PINNED_DLL_SHA256: &str = "e971856f89748dc3b458125e9afdd79b5e9574a7c937676116d3cbbd3b71f492";
const PINNED_EXE_SHA256: &str = "b17e48b07ef153b420f0a6e178bacd31fb4c3390e21ae746586213fc0719a775";

/// 照合の済んだ、同梱版のファイルの組。[`pinned_bundle`] だけが作る。
#[derive(Clone, Debug)]
pub struct BundledFiles {
    dir: PathBuf,
    /// `conpty.dll` と `OpenConsole.exe` の SHA-256（16 進の小文字）。
    pub dll_sha256: String,
    pub exe_sha256: String,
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
pub fn pinned_bundle(dir: &Path) -> io::Result<BundledFiles> {
    let dir = dir.canonicalize()?;
    let dll_sha256 = sha256::file_hex(&dir.join("conpty.dll"))?;
    let exe_sha256 = sha256::file_hex(&dir.join("OpenConsole.exe"))?;
    if dll_sha256 != PINNED_DLL_SHA256 || exe_sha256 != PINNED_EXE_SHA256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "同梱版の ConPTY が、確かめた版と違う（conpty.dll {dll_sha256}、OpenConsole.exe {exe_sha256}）"
            ),
        ));
    }
    Ok(BundledFiles {
        dir,
        dll_sha256,
        exe_sha256,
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

type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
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
struct Api {
    create: CreateFn,
    resize: ResizeFn,
    close: CloseFn,
    /// 参照を手放す関数。無い版がある。
    release: Option<ReleaseFn>,
    /// 同梱版の DLL が、実体のプロセスのハンドルを複製する関数を持つか。
    has_duplicate_host_handle: bool,
    /// 関数の実体がある DLL。同梱版のとき、関数を使う間は読み込んだままにする。
    _library: Option<Library>,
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
                    create: CreatePseudoConsole,
                    resize: ResizePseudoConsole,
                    close: ClosePseudoConsole,
                    release,
                    has_duplicate_host_handle: false,
                    _library: None,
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
                        io::Error::other(format!(
                            "conpty.dll に {} が無い",
                            String::from_utf8_lossy(&name[..name.len() - 1])
                        ))
                    })
                };
                // SAFETY: 3 つとも、パッケージのヘッダ（inc/conpty.h）に書かれた形の関数である。
                // 関数ポインタどうしの、形だけの読み替えである。
                let (create, resize, close) = unsafe {
                    (
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFn>(
                            need(b"ConptyCreatePseudoConsole\0")?,
                        ),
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
                    create,
                    resize,
                    close,
                    release,
                    has_duplicate_host_handle: find(module, b"ConptyDuplicateHostProcessHandle\0")
                        .is_some(),
                    _library: Some(library),
                })
            }
        }
    }
}

fn check(hr: HRESULT, what: &str) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(format!(
            "{what} が失敗した（HRESULT {:#010x}）",
            hr as u32
        )))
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
    released: bool,
    closed: bool,
}

// SAFETY: `HPCON` は、プロセスの中のどのスレッドからでも使える値である。
// 大きさの変更と閉じる処理は、別のスレッドから呼ばれることを前提に作られている。
unsafe impl Send for PseudoConsole {}

/// 疑似コンソールを作る間、ほかのスレッドが同時に作らないようにする。
/// 実体のプロセスを「作る前には無く、作った後にある子プロセス」として見分けるためである。
static CREATE_LOCK: Mutex<()> = Mutex::new(());

impl PseudoConsole {
    /// 疑似コンソールを作る。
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
        let api = Arc::new(Api::load(backend)?);
        // 入力: 端末が書き、疑似コンソールが読む。出力: 疑似コンソールが書き、端末が読む。
        let (in_read, in_write) = pipe(pipe_buffer)?;
        let (out_read, out_write) = pipe(pipe_buffer)?;

        let guard = CREATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let me = std::process::id();
        let before: Vec<u32> = child_processes(me)
            .unwrap_or_default()
            .iter()
            .map(|p| p.pid)
            .collect();
        let mut hpc: HPCON = 0;
        // SAFETY: 2 つのハンドルは開いたパイプの端で、`hpc` は有効な出力先である。
        // 疑似コンソールは、渡したハンドルを自分用に複製する。
        let hr = unsafe {
            (api.create)(
                coord(cols, rows),
                in_read.as_raw(),
                out_write.as_raw(),
                flags,
                &mut hpc,
            )
        };
        check(hr, "疑似コンソールの作成")?;
        // 実体のプロセス（conhost.exe か OpenConsole.exe）を、いま増えた子プロセスの中から探す。
        let host = child_processes(me)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !before.contains(&p.pid))
            .find(|p| {
                let name = p.exe.to_ascii_lowercase();
                name == "conhost.exe" || name == "openconsole.exe"
            })
            .and_then(|p| {
                open_process_for_query(p.pid)
                    .ok()
                    .map(|handle| HostProcess {
                        pid: p.pid,
                        exe: p.exe,
                        handle,
                    })
            });
        drop(guard);

        Ok((
            PseudoConsole {
                api,
                hpc,
                backend: backend.name(),
                pty_ends: Some((in_read, out_write)),
                host,
                released: false,
                closed: false,
            },
            PtyEnds {
                input: in_write,
                output: out_read,
            },
        ))
    }

    /// 子プロセスの起動に渡す値。
    pub(crate) fn raw(&self) -> HPCON {
        self.hpc
    }

    pub fn backend(&self) -> &'static str {
        self.backend
    }

    /// 実体のプロセス。見つけられなかったときは `None`。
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
        check(hr, "疑似コンソールの大きさの変更")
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
        check(hr, "疑似コンソールの参照を手放す処理")?;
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
