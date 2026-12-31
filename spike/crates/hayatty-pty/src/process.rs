//! 子プロセスの起動と、プロセスの情報。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle as StdHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{from_ref, null, null_mut};
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows_sys::Win32::Foundation::{
    ERROR_BAD_EXE_FORMAT, ERROR_FILE_NOT_FOUND, FILETIME, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{
    CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
};
use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows_sys::Win32::System::Console::HPCON;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetCurrentThread, GetExitCodeProcess, GetProcessTimes, GetThreadTimes,
    InitializeProcThreadAttributeList, OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::conpty::{PseudoConsole, hpcon_as_ptr};
use crate::handle::OwnedHandle;

/// 引数 1 つを、Windows の C ランタイムが元どおりに読める形に囲む。
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0B', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // 引用符の前の `\` は 2 倍にし、引用符そのものにも `\` を付ける。
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
            }
        }
        if c != '\\' {
            out.push(c);
        }
    }
    // 閉じる引用符の前の `\` は 2 倍にする。
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// 引数の並びから、コマンドラインを作る。
///
/// `cmd /c` に渡す文字列のように、相手が独自の読み方をする場合は、これを使わずに、
/// コマンドラインをそのまま [`SpawnOptions::command_line`] に渡す。
pub fn command_line<S: AsRef<str>>(args: &[S]) -> String {
    args.iter()
        .map(|a| quote_arg(a.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 環境変数を足し引きした結果。（名前, 値）の並びと、取り除いた変数の名前。
pub type ResolvedEnv = (Vec<(String, String)>, Vec<String>);

/// 子プロセスへ渡す環境変数の足し引き。親の環境を元にする。
#[derive(Clone, Debug, Default)]
pub struct EnvPlan {
    /// 設定する変数。同じ名前があれば置き換える。
    pub set: Vec<(String, String)>,
    /// 取り除く変数の名前。
    pub remove: Vec<String>,
    /// 取り除く変数の、名前の先頭。`VSCODE_` と書くと、`VSCODE_` で始まる全部を取り除く。
    pub remove_prefixes: Vec<String>,
}

impl EnvPlan {
    /// 親の環境を、そのまま渡す。
    pub fn inherit() -> Self {
        EnvPlan::default()
    }

    /// 製品と同じ条件にする。端末の種類を伝える変数を設定し、ほかの端末や道具が置いた変数を取り除く。
    pub fn product() -> Self {
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        EnvPlan {
            set: vec![
                pair("TERM", "xterm-256color"),
                pair("COLORTERM", "truecolor"),
                pair("TERM_PROGRAM", "hayatty"),
                pair("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
            ],
            remove: [
                "WT_SESSION",
                "WT_PROFILE_ID",
                "TMUX",
                "STY",
                "CI",
                "NO_COLOR",
                "FORCE_COLOR",
                "CLAUDECODE",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            remove_prefixes: vec!["VSCODE_".to_string(), "CLAUDE_CODE_".to_string()],
        }
    }

    /// 親の環境に足し引きした結果を返す。返り値は、（名前, 値）の並びと、取り除いた変数の名前。
    ///
    /// 名前か値が、環境のブロックに書けない形なら、誤りを返す（[`Self::resolve_from`]）。
    pub fn resolve(&self) -> io::Result<ResolvedEnv> {
        let parent: Vec<(String, String)> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        self.resolve_from(parent)
    }

    /// `parent` を親の環境として、足し引きした結果を返す。
    ///
    /// 返す並びは、そのまま環境のブロックにできる形である。
    ///
    /// - 名前は、Windows と同じ決まりで比べる。大文字と小文字を区別しない、文字コードの順である
    ///   （ASCII のほかの文字も、大文字にしてから比べる）
    /// - 同じ名前が重なったら、後のものを採る。設定する変数（`set`）は、親の環境より後である
    /// - 並びは、名前の順である。環境のブロックは、名前の順に並べる決まりになっている
    ///
    /// 次の場合は、誤りを返す。ブロックの中で、名前と値の区切り（`=`）や、変数の区切り（NUL）と
    /// 読み違えられるからである。
    ///
    /// - 名前か値に、NUL がある
    /// - 名前が空である
    /// - 設定する変数の名前に、`=` がある
    /// - 親の環境の変数の名前の、2 文字目より後ろに `=` がある。先頭の `=` は通す。Windows は、
    ///   ドライブごとの作業ディレクトリを、`=C:` のような名前の変数で持っている
    pub fn resolve_from(&self, parent: Vec<(String, String)>) -> io::Result<ResolvedEnv> {
        let remove: Vec<EnvName> = self.remove.iter().map(|n| EnvName::new(n)).collect();
        let prefixes: Vec<EnvName> = self
            .remove_prefixes
            .iter()
            .map(|n| EnvName::new(n))
            .collect();
        let mut removed = Vec::new();
        // 名前で引く表。同じ名前を入れ直すと、後のものに置き換わる。取り出すと、名前の順に並ぶ。
        let mut vars: BTreeMap<EnvName, (String, String)> = BTreeMap::new();
        for (name, value) in parent {
            check_env_pair(&name, &value, true)?;
            let key = EnvName::new(&name);
            if remove.contains(&key) || prefixes.iter().any(|p| key.starts_with(p)) {
                removed.push(name);
            } else {
                vars.insert(key, (name, value));
            }
        }
        for (name, value) in &self.set {
            check_env_pair(name, value, false)?;
            vars.insert(EnvName::new(name), (name.clone(), value.clone()));
        }
        removed.sort();
        Ok((vars.into_values().collect(), removed))
    }
}

/// 環境変数の名前を、Windows と同じ決まりで比べるための値。
///
/// Windows は、環境変数の名前の大文字と小文字を区別しない。環境のブロックは、「大文字と小文字を
/// 区別しない、文字コードの順（ロケールによらない）」に並べる決まりである。この比べ方は、OS の
/// `CompareStringOrdinal` と同じである。ASCII だけを大文字にして比べると、`é` と `É` が別の名前に
/// なり、並びも OS の求める順と食い違う。
#[derive(Clone, Debug)]
struct EnvName(Vec<u16>);

impl EnvName {
    fn new(name: &str) -> Self {
        EnvName(name.encode_utf16().collect())
    }

    /// `prefix` で始まるか。大文字と小文字を区別しない。
    fn starts_with(&self, prefix: &EnvName) -> bool {
        let n = prefix.0.len();
        self.0.len() >= n && compare_ordinal_ignore_case(&self.0[..n], &prefix.0).is_eq()
    }
}

impl PartialEq for EnvName {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for EnvName {}

impl PartialOrd for EnvName {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for EnvName {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_ordinal_ignore_case(&self.0, &other.0)
    }
}

/// UTF-16 の文字列を、大文字と小文字を区別しない、文字コードの順で比べる。
fn compare_ordinal_ignore_case(a: &[u16], b: &[u16]) -> Ordering {
    let (len_a, len_b) = (
        i32::try_from(a.len()).unwrap_or(i32::MAX),
        i32::try_from(b.len()).unwrap_or(i32::MAX),
    );
    // SAFETY: 2 つのポインタは、渡した長さぶんの読める領域を指す。長さが 0 のときは、読まれない。
    let result = unsafe { CompareStringOrdinal(a.as_ptr(), len_a, b.as_ptr(), len_b, 1) };
    match result {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_EQUAL => Ordering::Equal,
        CSTR_GREATER_THAN => Ordering::Greater,
        // 引数が正しければ、失敗しない。失敗したときは、文字コードの順で比べる。順が決まることが
        // 大事なので、ここで止めない。
        _ => a.cmp(b),
    }
}

/// 環境変数の名前と値が、環境のブロックに書ける形かを確かめる。
///
/// `from_parent` は、親の環境から来た変数か。真なら、名前の先頭の `=` を通す。
fn check_env_pair(name: &str, value: &str, from_parent: bool) -> io::Result<()> {
    use crate::PtyError;
    // 値は書かない。秘密の値が、誤りの文に出ないようにする。
    let bad = |reason: PtyError| io::Error::new(io::ErrorKind::InvalidInput, reason);
    if name.is_empty() {
        return Err(bad(PtyError::EmptyEnvName));
    }
    if name.contains('\0') {
        return Err(bad(PtyError::EnvNameNul(name.to_owned())));
    }
    if value.contains('\0') {
        return Err(bad(PtyError::EnvValueNul(name.to_owned())));
    }
    let rest = if from_parent && name.starts_with('=') {
        &name[1..]
    } else {
        name
    };
    if rest.contains('=') {
        return Err(bad(PtyError::EnvNameEquals(name.to_owned())));
    }
    Ok(())
}

/// （名前, 値）の並びを、`CreateProcessW` へ渡す UTF-16 のブロックにする。
///
/// 並びは、[`EnvPlan::resolve_from`] が返したものであること（名前の順に並び、名前と値に NUL が無い）。
fn env_block(vars: &[(String, String)]) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in vars {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_utf16());
        block.push(0);
    }
    if vars.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// 子プロセスの起動の指定。
pub struct SpawnOptions<'a> {
    /// コマンドラインの全体（プログラムと引数）。
    pub command_line: &'a str,
    /// 作業ディレクトリ。`None` なら親と同じ。
    pub cwd: Option<&'a Path>,
    pub env: &'a EnvPlan,
    /// 優先度の指定（`HIGH_PRIORITY_CLASS` など）。0 なら親に従う。
    pub priority_class: u32,
}

/// プロセスが使った CPU 時間。単位は 100 ナノ秒。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub kernel_100ns: u64,
    pub user_100ns: u64,
}

impl CpuTimes {
    /// カーネルとユーザーの合計（秒）。
    pub fn total_secs(&self) -> f64 {
        (self.kernel_100ns + self.user_100ns) as f64 / 1e7
    }

    /// `earlier` からの増分。
    pub fn since(&self, earlier: &CpuTimes) -> CpuTimes {
        CpuTimes {
            kernel_100ns: self.kernel_100ns.saturating_sub(earlier.kernel_100ns),
            user_100ns: self.user_100ns.saturating_sub(earlier.user_100ns),
        }
    }
}

fn filetime(ft: &FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

const ZERO_TIME: FILETIME = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
};

fn process_times_raw(handle: HANDLE) -> io::Result<CpuTimes> {
    let (mut created, mut exited, mut kernel, mut user) =
        (ZERO_TIME, ZERO_TIME, ZERO_TIME, ZERO_TIME);
    // SAFETY: 4 つの出力先は有効な変数である。ハンドルは、問い合わせの権限を持つプロセスのハンドルである。
    let ok = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(CpuTimes {
        kernel_100ns: filetime(&kernel),
        user_100ns: filetime(&user),
    })
}

/// プロセスが使った CPU 時間。終わったプロセスでも、ハンドルが開いていれば読める。
pub fn process_cpu_times(handle: &OwnedHandle) -> io::Result<CpuTimes> {
    process_times_raw(handle.as_raw())
}

/// プロセスが終わった時刻（1601-01-01 からの 100 ナノ秒の数）。まだ動いていれば `None`。
pub fn process_exit_time(handle: &OwnedHandle) -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) =
        (ZERO_TIME, ZERO_TIME, ZERO_TIME, ZERO_TIME);
    // SAFETY: 4 つの出力先は有効な変数である。ハンドルは、問い合わせの権限を持つプロセスのハンドルである。
    let ok = unsafe {
        GetProcessTimes(
            handle.as_raw(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let t = filetime(&exited);
    (ok != 0 && t != 0).then_some(t)
}

/// 自分のプロセスが使った CPU 時間。
pub fn self_cpu_times() -> CpuTimes {
    // SAFETY: 自分のプロセスの擬似ハンドルは、いつでも有効である。
    process_times_raw(unsafe { GetCurrentProcess() }).unwrap_or_default()
}

/// 呼び出したスレッドが使った CPU 時間。
pub fn current_thread_cpu_times() -> CpuTimes {
    let (mut created, mut exited, mut kernel, mut user) =
        (ZERO_TIME, ZERO_TIME, ZERO_TIME, ZERO_TIME);
    // SAFETY: 4 つの出力先は有効な変数で、自分のスレッドの擬似ハンドルは、いつでも有効である。
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return CpuTimes::default();
    }
    CpuTimes {
        kernel_100ns: filetime(&kernel),
        user_100ns: filetime(&user),
    }
}

/// 起動した子プロセス。
pub struct Child {
    process: OwnedHandle,
    pid: u32,
    /// 起動のときに取り除いた環境変数の名前。
    pub removed_env: Vec<String>,
}

impl Child {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn handle(&self) -> &OwnedHandle {
        &self.process
    }

    /// 終わっていれば、終了コードを返す。`timeout_ms` だけ待つ（0 なら待たない）。
    pub fn wait(&self, timeout_ms: u32) -> io::Result<Option<u32>> {
        wait_process(&self.process, timeout_ms)
    }

    /// 強制的に終わらせる。すでに終わっていれば何もしない。
    pub fn kill(&self, exit_code: u32) {
        // SAFETY: 起動のときに得た、終了させる権限を持つハンドルである。失敗しても害は無い。
        unsafe { TerminateProcess(self.process.as_raw(), exit_code) };
    }

    pub fn cpu_times(&self) -> io::Result<CpuTimes> {
        process_cpu_times(&self.process)
    }

    /// 終わった時刻。まだ動いていれば `None`。
    pub fn exit_time(&self) -> Option<u64> {
        process_exit_time(&self.process)
    }
}

/// プロセスが終わるのを、`timeout_ms` だけ待つ。終わっていれば終了コードを返す。
pub fn wait_process(process: &OwnedHandle, timeout_ms: u32) -> io::Result<Option<u32>> {
    // SAFETY: 待つ権限を持つ、開いたプロセスのハンドルである。
    let r = unsafe { WaitForSingleObject(process.as_raw(), timeout_ms) };
    match r {
        WAIT_OBJECT_0 => {
            let mut code = 0u32;
            // SAFETY: 出力先は有効な変数である。
            if unsafe { GetExitCodeProcess(process.as_raw(), &mut code) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(code))
        }
        WAIT_TIMEOUT => Ok(None),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        other => Err(io::Error::other(crate::PtyError::UnexpectedWait(other))),
    }
}

/// 属性の一覧。捨てるときに後始末をする。
pub(crate) struct AttributeList<'a> {
    /// 整列のために、ポインタの幅の整数で確保する。
    buf: Vec<usize>,
    /// 一覧が指す値。使い終えるまで、動かしても捨ててもいけない。
    values: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    /// 属性 `attributes` 個ぶんの一覧に要る、領域の大きさ（バイト）を尋ねる。
    fn required_bytes(attributes: u32) -> io::Result<usize> {
        let mut size = 0usize;
        // 要る大きさを尋ねるだけである。失敗として戻るのが正しい動作である。
        // SAFETY: 一覧に NULL を渡すと、`size` に要るバイト数だけを書く。
        unsafe { InitializeProcThreadAttributeList(null_mut(), attributes, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(size)
    }

    /// 確保した領域を、属性 `attributes` 個ぶんの一覧として初期化する。
    ///
    /// 領域は、初期化に成功するまで、ただの `Vec` として持つ。失敗したら、後始末
    /// （`DeleteProcThreadAttributeList`）をせずに、領域だけを解放する。初期化していない一覧に
    /// 後始末を呼ぶことも、領域を解放しないまま置くことも、しない。
    fn initialize(mut buf: Vec<usize>, attributes: u32) -> io::Result<Self> {
        let mut size = buf.len() * size_of::<usize>();
        // SAFETY: `buf` は `size` バイトの書き込める領域である。足りなければ、何も書かずに失敗する。
        let ok = unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), attributes, 0, &mut size)
        };
        if ok == 0 {
            // `buf` は、ここで解放される。
            return Err(io::Error::last_os_error());
        }
        // 初期化に成功した。ここから先は、捨てるときに後始末が要る。`Vec` を移しても、領域の
        // 場所は変わらない。
        Ok(AttributeList {
            buf,
            values: PhantomData,
        })
    }

    /// 属性を `attributes` 個まで足せる、空の一覧を作る。
    fn new(attributes: u32) -> io::Result<Self> {
        let size = Self::required_bytes(attributes)?;
        Self::initialize(vec![0usize; size.div_ceil(size_of::<usize>())], attributes)
    }

    /// 属性を 1 つ足す。
    ///
    /// # Safety
    ///
    /// `value` と `bytes` は、`attribute` の決まりどおりであること。`value` が指す領域は、一覧を
    /// 使い終えるまで有効であること。
    unsafe fn add(&mut self, attribute: u32, value: *const c_void, bytes: usize) -> io::Result<()> {
        // SAFETY: 一覧は初期化済みである。値と大きさは、呼び出し側が決まりどおりに渡す。
        let ok = unsafe {
            UpdateProcThreadAttribute(
                self.ptr(),
                0,
                attribute as usize,
                value,
                bytes,
                null_mut(),
                null(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn with_pseudoconsole(hpc: HPCON) -> io::Result<Self> {
        let mut list = Self::new(1)?;
        // SAFETY: 疑似コンソールの属性は、値そのもの（HPCON）をポインタの位置に渡す決まりである。
        // 大きさは HPCON の大きさを渡す。
        unsafe {
            list.add(
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                hpcon_as_ptr(hpc),
                size_of::<HPCON>(),
            )?;
        }
        Ok(list)
    }

    /// 子プロセスへ渡すハンドルを、並びにあるものだけに限る。
    pub(crate) fn with_handles(handles: &'a [HANDLE]) -> io::Result<Self> {
        let mut list = Self::new(1)?;
        list.add_handles(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles)?;
        Ok(list)
    }

    /// 渡すハンドルを並びにあるものだけに限り、子プロセスを作ると同時に `jobs` へ入れる。
    fn with_handles_in_jobs(handles: &'a [HANDLE], jobs: &'a [HANDLE]) -> io::Result<Self> {
        let mut list = Self::new(2)?;
        list.add_handles(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles)?;
        list.add_handles(PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs)?;
        Ok(list)
    }

    /// 値がハンドルの並びである属性を足す。
    fn add_handles(&mut self, attribute: u32, handles: &'a [HANDLE]) -> io::Result<()> {
        // SAFETY: 並びの先頭と、並び全体の大きさを渡す決まりである。並びは一覧より長く生きる。
        unsafe { self.add(attribute, handles.as_ptr().cast(), size_of_val(handles)) }
    }

    pub(crate) fn ptr(&mut self) -> *mut c_void {
        self.buf.as_mut_ptr().cast()
    }
}

impl Drop for AttributeList<'_> {
    fn drop(&mut self) {
        // SAFETY: 初期化に成功した一覧だけが、ここへ来る。
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

/// 疑似コンソールにつないだ子プロセスを起動する。
///
/// # 標準入出力の指定
///
/// 起動の情報に、標準入出力を「指定する」印（`STARTF_USESTDHANDLES`）だけを立てる。3 つのハンドルは
/// 空（NULL）のままにし、ハンドルの継承も無効（`bInheritHandles = FALSE`）にする。
///
/// Microsoft の文書（`STARTUPINFOW` の説明）は、この印を立てるなら、継承できるハンドルを 3 つ
/// 渡して、継承を有効にせよ、と書いている。ここでの指定は、その書き方とは違う。こうしているのは、
/// 次の 2 つを同時に満たすためである。
///
/// - 親の標準入出力が、パイプやファイルに向け直されていても、子がそれを引き継がない。印を立てずに
///   起動すると、継承を無効にしていても、親の標準入出力が子へ渡る。子の出力は、疑似コンソール
///   ではなく、親のパイプへ出る（試験や CI のように、親の出力が向け直されている場合に起きる）
/// - 親の、ほかの継承できるハンドルを、子へ渡さない。文書どおりに継承を有効にすると、親が開いて
///   いる継承できるハンドルの全部が、子へ渡る
///
/// この指定で起動した子は、標準入力・標準出力・標準エラー出力の 3 つが、疑似コンソールになる。
///
/// これは、文書に書かれた動作ではない。確かめた範囲で、そう動く、ということである。確かめている
/// 試験は、`tests/conpty.rs` の `the_child_is_attached_to_the_pseudoconsole` である。親（試験の
/// プロセス）の標準出力と標準エラー出力がパイプの状態で子を起動して、子の 3 つがどれもコンソールで
/// あることを、OS 標準と同梱版の両方で見る。印を外すと、この試験は失敗する。子の標準出力と
/// 標準エラー出力がパイプになり、標準入力もコンソールでなくなる（2026-12-19 に、Windows 11 の
/// conhost.exe 10.0.26100.10248 で確かめた）。ほかの版の Windows では、確かめていない。
/// この指定を変えるとき（印を外す、継承を有効にする）は、対象の版で、この試験が通ることを
/// 確かめること。
///
/// # 準備を待つ
///
/// 同梱版では、子を止めた状態で作り、OpenConsole の準備が終わってから動かす。準備より先に
/// つながると、その端末には何も入力できないからである（ADR-122）。子を作る時間と準備の時間は重なる。
pub fn spawn(pc: &PseudoConsole, options: &SpawnOptions<'_>) -> io::Result<Child> {
    // コマンドラインと作業ディレクトリは、NUL で終わる文字列として渡す。途中に NUL があると、
    // そこで切れて、違うコマンドや、違う場所になる。
    if options.command_line.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::PtyError::CommandNul,
        ));
    }
    let (vars, removed_env) = options.env.resolve()?;
    let block = env_block(&vars);
    let mut command: Vec<u16> = options.command_line.encode_utf16().chain(Some(0)).collect();
    let cwd: Option<Vec<u16>> = match options.cwd {
        Some(p) => {
            use std::os::windows::ffi::OsStrExt as _;
            let wide: Vec<u16> = p.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    crate::PtyError::DirectoryNul,
                ));
            }
            Some(wide.into_iter().chain(Some(0)).collect())
        }
        None => None,
    };
    let mut attributes = AttributeList::with_pseudoconsole(pc.raw())?;

    // SAFETY: この構造体は、整数とポインタだけからなる。全部のビットが 0 の値は正しい値である。
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    // 標準入出力を「指定する」印だけを立て、ハンドルは空のままにする（上の「標準入出力の指定」）。
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.lpAttributeList = attributes.ptr();
    let mut info = PROCESS_INFORMATION {
        hProcess: null_mut(),
        hThread: null_mut(),
        dwProcessId: 0,
        dwThreadId: 0,
    };
    // `CreateProcessW` は、起動の情報を、拡張版の大きさ（`cb`）ぶん読む。先頭の欄（`StartupInfo`）
    // への参照から作ったポインタは、その欄の範囲しか読めないと見なされうる。構造体の全体から
    // 作ったポインタを、先頭の欄の型に読み替えて渡す。
    let startup_ptr = std::ptr::from_ref(&startup).cast::<STARTUPINFOW>();
    // 子を作る間に実体が終了しても、子の処理を二度実行しないよう再開前に確認する。
    let host = pc.startup()?;
    let suspend = if host.is_some() { CREATE_SUSPENDED } else { 0 };
    // SAFETY: コマンドラインは書き換えてよい NUL 終わりの領域である。環境のブロックは NUL 2 つで
    // 終わる UTF-16 で、その印（CREATE_UNICODE_ENVIRONMENT）を付けている。起動の情報は拡張版で、
    // その印（EXTENDED_STARTUPINFO_PRESENT）を付けている。ポインタは、拡張版の構造体の全体を
    // 指していて、呼び出しの間、構造体は生きている。ハンドルは継承させない。
    let ok = unsafe {
        CreateProcessW(
            null(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | options.priority_class
                | suspend,
            block.as_ptr().cast(),
            cwd.as_ref().map_or(null(), |c| c.as_ptr()),
            startup_ptr,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、2 つとも、いま作られた自分のハンドルである。
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw(info.hProcess),
            OwnedHandle::from_raw(info.hThread),
        )
    };
    let process = process.ok_or_else(|| {
        io::Error::other(crate::PtyError::InvalidHandle("CreateProcessW (hProcess)"))
    })?;
    let child = Child {
        process,
        pid: info.dwProcessId,
        removed_env,
    };
    if let Some(host) = host {
        let thread = thread.ok_or_else(|| {
            io::Error::other(crate::PtyError::InvalidHandle("CreateProcessW (hThread)"))
        });
        let started = host.wait_ready().and(thread).and_then(|thread| {
            // SAFETY: いま止めた状態で作った、子の最初のスレッドである。
            match unsafe { ResumeThread(thread.as_raw()) } {
                u32::MAX => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        });
        if let Err(err) = started {
            // 止まったままの子を残さない。
            child.kill(1);
            return Err(err);
        }
    }
    Ok(child)
}

/// 標準ライブラリの型へ渡す。[`spawn_in_job`] に渡すパイプを、大きさを決めて作るのに使う。
impl From<OwnedHandle> for StdHandle {
    fn from(handle: OwnedHandle) -> Self {
        // SAFETY: 開いた自分のハンドルである。`into_raw` は閉じずに手放すので、持ち主は 1 つのままになる。
        unsafe { StdHandle::from_raw_handle(handle.into_raw()) }
    }
}

/// 継承できるハンドルを開いている間、持っておく鍵。
///
/// `std::process::Command` は、自分のプロセスの継承できるハンドルを全部、子へ渡す。[`spawn_in_job`] が
/// パイプの書く側を継承できるようにしている間に、ほかのスレッドが `Command` で子を作ると、その子も
/// 書く側を持つ。その子が終わるまで、パイプの終わりが読む側に届かない。動いたまま残る子を `Command` で
/// 作るときは、この鍵を取ってから作る。
pub fn inheritance_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 端末につながない子プロセスを、`job` に入れた状態で作る。
///
/// 標準入力は空にする。`errors` が無ければ、標準エラー出力は捨てる。コンソールのウィンドウは出さない。
/// `output` と `errors` は、戻るまでに閉じる。
///
/// # 作ると同時にジョブへ入れる
///
/// 作った後に `AssignProcessToJobObject` を呼ぶと、その間に自分のプロセスが終わったときに、ジョブに
/// 入っていない子が残る。ジョブを属性で渡せば、OS は子を作ると同時にジョブへ入れる。
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` を付けたジョブなら、自分がいつ終わっても子は残らない。
///
/// # 継承するハンドル
///
/// 子へ渡すのは標準入出力の 3 つだけである。自分が親から継承したハンドル（向け直された標準出力の
/// ファイルなど）は渡さない。
///
/// # `Command` の扱い
///
/// 実行ファイルの探し方、引数の囲み方、環境変数、作業ディレクトリは、`Command::spawn` と同じである。
/// `Command` から読み取れない指定（標準入出力、`creation_flags`、`env_clear`）は使わない。`raw_arg` も
/// ふつうの引数として囲む。バッチファイルは、引数の読み方が違うので断る。
pub fn spawn_in_job(
    command: &Command,
    job: &OwnedHandle,
    output: StdHandle,
    errors: Option<StdHandle>,
) -> io::Result<Child> {
    let program = resolve_program(command)?;
    let application = terminated(
        program.as_os_str().encode_wide(),
        crate::PtyError::CommandNul,
    )?;
    // 名前は囲むだけにする。パスに引用符は入らない。
    let mut line = vec![u16::from(b'"')];
    line.extend(command.get_program().encode_wide());
    line.push(u16::from(b'"'));
    for arg in command.get_args() {
        line.push(u16::from(b' '));
        push_arg(&mut line, arg);
    }
    let mut line = terminated(line, crate::PtyError::CommandNul)?;
    let directory = command
        .get_current_dir()
        .map(|dir| terminated(dir.as_os_str().encode_wide(), crate::PtyError::DirectoryNul))
        .transpose()?;
    let environment = changed_environment(command)?;

    let input = StdHandle::from(File::open(r"\\.\NUL")?);
    let errors = match errors {
        Some(errors) => errors,
        None => File::options().write(true).open(r"\\.\NUL")?.into(),
    };
    // 鍵を放すのは、継承できるハンドルを閉じた後である。後に作った変数から先に捨てられる。
    let _inheriting = inheritance_lock();
    let streams = [input, output, errors];
    let handles = streams.each_ref().map(|stream| stream.as_raw_handle());
    for handle in handles {
        // SAFETY: `streams` が持つ、開いたハンドルである。
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let jobs = [job.as_raw()];
    let mut attributes = AttributeList::with_handles_in_jobs(&handles, &jobs)?;
    // SAFETY: この構造体は、整数とポインタだけからなる。全部のビットが 0 の値は正しい値である。
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    let [input, output, errors] = handles;
    startup.StartupInfo.hStdInput = input;
    startup.StartupInfo.hStdOutput = output;
    startup.StartupInfo.hStdError = errors;
    startup.lpAttributeList = attributes.ptr();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 文字列はどれも NUL で終わり、コマンドラインは書き換えてよい領域にある。環境のブロックは
    // NUL 2 つで終わる UTF-16 で、その印を付けている。起動の情報は拡張版で、その印を付けている。
    // ポインタは拡張版の構造体の全体を指す。並びに入れたハンドルとジョブは、呼び出しの間、開いている。
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment.as_ref().map_or(null(), |e| e.as_ptr().cast()),
            directory.as_ref().map_or(null(), |d| d.as_ptr()),
            from_ref(&startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、2 つとも、いま作られた自分のハンドルである。スレッドは使わないので閉じる。
    let process = unsafe {
        drop(OwnedHandle::from_raw(info.hThread));
        OwnedHandle::from_raw(info.hProcess)
    };
    let process = process.ok_or_else(|| {
        io::Error::other(crate::PtyError::InvalidHandle("CreateProcessW (hProcess)"))
    })?;
    Ok(Child {
        process,
        pid: info.dwProcessId,
        removed_env: Vec::new(),
    })
}

/// NUL で終わる UTF-16 にする。途中に NUL があると、そこで切れて違う意味になるので断る。
fn terminated(text: impl IntoIterator<Item = u16>, nul: crate::PtyError) -> io::Result<Vec<u16>> {
    let mut text: Vec<u16> = text.into_iter().collect();
    if text.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, nul));
    }
    text.push(0);
    Ok(text)
}

/// 引数 1 つを、`std::process::Command` と同じ形で足す。
///
/// [`quote_arg`] は、空白が無くても囲むことがある。`cmd /c` に渡す文字列では、読まれ方が変わる。
fn push_arg(line: &mut Vec<u16>, arg: &OsStr) {
    let bytes = arg.as_encoded_bytes();
    let quote = bytes.is_empty() || bytes.iter().any(|b| matches!(b, b' ' | b'\t'));
    let (quotation, backslash) = (u16::from(b'"'), u16::from(b'\\'));
    if quote {
        line.push(quotation);
    }
    let mut backslashes = 0;
    for unit in arg.encode_wide() {
        if unit == backslash {
            backslashes += 1;
        } else {
            if unit == quotation {
                // 引用符の前の `\` は 2 倍にし、引用符そのものにも `\` を付ける。
                line.extend(std::iter::repeat_n(backslash, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    if quote {
        // 閉じる引用符の前の `\` は 2 倍にする。
        line.extend(std::iter::repeat_n(backslash, backslashes));
        line.push(quotation);
    }
}

/// `command` が環境変数を変えるなら、変えた結果のブロックを返す。変えないなら `None`（親と同じ）。
fn changed_environment(command: &Command) -> io::Result<Option<Vec<u16>>> {
    if command.get_envs().len() == 0 {
        return Ok(None);
    }
    let key = |name: &OsStr| EnvName(name.encode_wide().collect());
    let mut vars: BTreeMap<EnvName, OsString> = std::env::vars_os()
        .map(|(name, value)| (key(&name), value))
        .collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => vars.insert(key(name), value.to_owned()),
            None => vars.remove(&key(name)),
        };
    }
    let mut block = Vec::new();
    for (EnvName(name), value) in vars {
        let nul = crate::PtyError::EnvValueNul(String::from_utf16_lossy(&name));
        let equals = u16::from(b'=');
        let entry = name.into_iter().chain([equals]).chain(value.encode_wide());
        block.extend(terminated(entry, nul)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(Some(block))
}

/// [`spawn_in_job`] が起動する実行ファイル。`std::process::Command` と同じ順で探す。
///
/// `CreateProcessW` に名前だけを渡すと、`PATH` より先に、自分の作業ディレクトリを探す。そこに同じ
/// 名前のファイルがあれば、それを起動してしまう。
pub fn resolve_program(command: &Command) -> io::Result<PathBuf> {
    fn folders(paths: &OsStr) -> impl Iterator<Item = PathBuf> {
        std::env::split_paths(paths).filter(|path| !path.as_os_str().is_empty())
    }
    let program = command.get_program();
    let bytes = program.as_encoded_bytes();
    let separator = |b: &u8| matches!(b, b'\\' | b'/');
    if bytes.last().is_none_or(separator) || bytes.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let found = if bytes.iter().any(separator) {
        let named = bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe");
        let mut with_extension = program.to_owned();
        with_extension.push(".exe");
        if !named && exists(with_extension.as_ref()) {
            with_extension.into()
        } else {
            PathBuf::from(program)
        }
    } else {
        let mut changes = command.get_envs();
        let changed = changes.find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
        let own = std::env::current_exe().ok();
        let inherited = std::env::var_os("PATH");
        let extension = bytes.contains(&b'.');
        changed
            .and_then(|(_, paths)| paths)
            .into_iter()
            .flat_map(folders)
            .chain(own.as_deref().and_then(Path::parent).map(Path::to_owned))
            .chain(system_folder(GetSystemDirectoryW))
            .chain(system_folder(GetWindowsDirectoryW))
            .chain(inherited.as_deref().into_iter().flat_map(folders))
            .map(|folder| {
                let mut path = folder.join(program);
                if !extension {
                    path.set_extension("exe");
                }
                path
            })
            .find(|path| exists(path))
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))?
    };
    // 末尾の空白と点は、OS がファイルを開くときに落とす。落とした後の名前で見る。
    let batch = std::path::absolute(&found)?
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"));
    if batch {
        return Err(io::Error::from_raw_os_error(ERROR_BAD_EXE_FORMAT as i32));
    }
    Ok(found)
}

/// `path` があるか。リンクはたどらない。
fn exists(path: &Path) -> bool {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL で終わる文字列である。
    unsafe { GetFileAttributesW(path.as_ptr()) != INVALID_FILE_ATTRIBUTES }
}

/// Windows のフォルダを、`read` で尋ねる。
fn system_folder(read: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: 書き込める領域と、その長さ（文字の数）を渡す。足りなければ、要る長さが返る。
    let len = unsafe { read(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (1..buf.len())
        .contains(&len)
        .then(|| OsString::from_wide(&buf[..len]).into())
}

/// プロセスの一覧の 1 件。
#[derive(Clone, Debug)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent: u32,
    /// 実行ファイルの名前（パスを含まない）。
    pub exe: String,
}

#[cfg(test)]
thread_local! {
    pub(crate) static SNAPSHOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `parent` を親に持つプロセスの一覧。
pub fn child_processes(parent: u32) -> io::Result<Vec<ProcessEntry>> {
    #[cfg(test)]
    SNAPSHOTS.set(SNAPSHOTS.get() + 1);
    // SAFETY: 引数は定数と 0 である。
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功したので、いま作った自分のハンドルである。
    let snapshot = unsafe { OwnedHandle::from_raw(raw) }.ok_or_else(|| {
        io::Error::other(crate::PtyError::InvalidHandle("CreateToolhelp32Snapshot"))
    })?;
    // SAFETY: この構造体は整数と配列だけからなる。全部のビットが 0 の値は正しい値である。
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut out = Vec::new();
    // SAFETY: `entry` は大きさを書き込んだ有効な構造体である。
    let mut more = unsafe { Process32FirstW(snapshot.as_raw(), &mut entry) } != 0;
    while more {
        if entry.th32ParentProcessID == parent {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            out.push(ProcessEntry {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&entry.szExeFile[..len]),
            });
        }
        // SAFETY: 同上。
        more = unsafe { Process32NextW(snapshot.as_raw(), &mut entry) } != 0;
    }
    Ok(out)
}

/// CPU 時間の問い合わせと、終了の待ち合わせができるハンドルで、プロセスを開く。
pub fn open_process_for_query(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: 引数は定数と pid である。失敗すれば NULL が返る。
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    // SAFETY: 成功していれば、いま開いた自分のハンドルである。
    unsafe { OwnedHandle::from_raw(raw) }.ok_or_else(io::Error::last_os_error)
}

/// 疑似コンソールの実体のプロセス（`conhost.exe` か `OpenConsole.exe`）。
pub struct HostProcess {
    pub pid: u32,
    /// 実行ファイルの名前。
    pub exe: String,
    pub handle: OwnedHandle,
}

impl HostProcess {
    pub fn cpu_times(&self) -> io::Result<CpuTimes> {
        process_cpu_times(&self.handle)
    }

    /// 終わっていれば、終了コードを返す。
    pub fn wait(&self, timeout_ms: u32) -> io::Result<Option<u32>> {
        wait_process(&self.handle, timeout_ms)
    }

    /// 終わった時刻。まだ動いていれば `None`。
    pub fn exit_time(&self) -> Option<u64> {
        process_exit_time(&self.handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_like_the_c_runtime_expects() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("two words"), "\"two words\"");
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(r#"a\\"b"#), r#""a\\\\\"b""#);
        assert_eq!(quote_arg(r"C:\plain\path\"), r"C:\plain\path\");
        assert_eq!(
            command_line(&["prog.exe", "--name", "日本語 の 値", "x"]),
            "prog.exe --name \"日本語 の 値\" x"
        );
    }

    #[test]
    fn environment_changes_are_applied_without_regard_to_case() {
        let parent = vec![
            ("Path".to_string(), "C:\\bin".to_string()),
            ("term".to_string(), "dumb".to_string()),
            ("WT_SESSION".to_string(), "abc".to_string()),
            ("VSCODE_PID".to_string(), "1".to_string()),
            ("vscode_ipc".to_string(), "2".to_string()),
            ("CLAUDE_CODE_ENTRYPOINT".to_string(), "x".to_string()),
            ("CLAUDECODE".to_string(), "1".to_string()),
            ("KEEP".to_string(), "yes".to_string()),
        ];
        let (vars, removed) = EnvPlan::product().resolve_from(parent).unwrap();
        let get = |name: &str| {
            vars.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("TERM"), Some("xterm-256color"));
        assert_eq!(get("COLORTERM"), Some("truecolor"));
        assert_eq!(get("TERM_PROGRAM"), Some("hayatty"));
        assert_eq!(get("KEEP"), Some("yes"));
        assert_eq!(get("PATH"), Some("C:\\bin"));
        assert_eq!(
            vars.iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("term"))
                .count(),
            1
        );
        assert_eq!(
            removed,
            [
                "CLAUDECODE",
                "CLAUDE_CODE_ENTRYPOINT",
                "VSCODE_PID",
                "WT_SESSION",
                "vscode_ipc"
            ]
        );
        // 名前の順に並んでいる。
        let names: Vec<String> = vars.iter().map(|(k, _)| k.to_ascii_uppercase()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        // ブロックは、NUL 2 つで終わる。
        let block = env_block(&vars);
        assert_eq!(&block[block.len() - 2..], &[0, 0]);
        assert_eq!(env_block(&[]), [0, 0]);
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    fn plan(set: &[(&str, &str)], remove: &[&str], prefixes: &[&str]) -> EnvPlan {
        EnvPlan {
            set: set.iter().map(|(k, v)| pair(k, v)).collect(),
            remove: remove.iter().map(|s| s.to_string()).collect(),
            remove_prefixes: prefixes.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_name_that_appears_twice_keeps_the_later_value() {
        // 設定する変数の中で、同じ名前（大文字と小文字を区別しない）が重なる。後のものを採る。
        let env = plan(&[("Foo", "1"), ("BAR", "x"), ("FOO", "2")], &[], &[]);
        let (vars, _) = env.resolve_from(vec![pair("foo", "0")]).unwrap();
        assert_eq!(vars, [pair("BAR", "x"), pair("FOO", "2")]);
        // 親の環境の中で重なっていた場合も、後のものを採る。
        let (vars, _) = EnvPlan::inherit()
            .resolve_from(vec![pair("x", "1"), pair("Y", "y"), pair("X", "2")])
            .unwrap();
        assert_eq!(vars, [pair("X", "2"), pair("Y", "y")]);
        // 取り除く変数と同じ名前を設定した場合は、設定が後である。
        let env = plan(&[("ci", "1")], &["CI"], &[]);
        let (vars, removed) = env.resolve_from(vec![pair("CI", "true")]).unwrap();
        assert_eq!(vars, [pair("ci", "1")]);
        assert_eq!(removed, ["CI"]);
    }

    #[test]
    fn names_are_compared_without_regard_to_case_beyond_ascii() {
        // ASCII のほかの文字も、大文字と小文字を区別しない。
        let env = plan(&[("École", "new")], &["ÜBER"], &["ñandú_"]);
        let parent = vec![
            pair("éCOLE", "old"),
            pair("über", "1"),
            pair("ÑANDÚ_x", "2"),
            pair("ñandú", "kept"),
        ];
        let (vars, removed) = env.resolve_from(parent).unwrap();
        // 設定した `École` が、親の `éCOLE` を置き換える。`É` は `Ñ` より前に並ぶ。
        assert_eq!(vars, [pair("École", "new"), pair("ñandú", "kept")]);
        // `über` は名前で、`ÑANDÚ_x` は名前の先頭で、取り除かれる。`ñandú` は、先頭の指定より短い。
        assert_eq!(removed, ["ÑANDÚ_x", "über"]);
    }

    #[test]
    fn the_block_is_sorted_the_way_windows_compares_names() {
        // 大文字と小文字を区別しない、文字コードの順。小文字は、大文字にしてから比べる。
        let parent = vec![
            pair("b", "1"),
            pair("ÉB", "2"),
            pair("_x", "3"),
            pair("A", "4"),
            pair("éa", "5"),
            pair("Z", "6"),
            pair("=C:", "C:\\dir"),
            pair("a2", "7"),
        ];
        let (vars, _) = EnvPlan::inherit().resolve_from(parent).unwrap();
        let names: Vec<&str> = vars.iter().map(|(k, _)| k.as_str()).collect();
        // ASCII だけを大文字にして比べると、`ÉB` が `éa` より前に来る。
        assert_eq!(names, ["=C:", "A", "a2", "b", "Z", "_x", "éa", "ÉB"]);
        // ブロックにも、この順で入る。
        let block = String::from_utf16(&env_block(&vars)).unwrap();
        assert_eq!(
            block,
            "=C:=C:\\dir\0A=4\0a2=7\0b=1\0Z=6\0_x=3\0éa=5\0ÉB=2\0\0"
        );
    }

    #[test]
    fn names_and_values_that_cannot_be_written_to_the_block_are_refused() {
        let refused = |env: &EnvPlan, parent: Vec<(String, String)>| {
            let err = env.resolve_from(parent).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            err.to_string()
        };
        // 設定する変数。NUL と、名前の `=` と、空の名前。
        for (name, value) in [
            ("A\0B", "x"),
            ("A", "x\0y"),
            ("A=B", "x"),
            ("=A", "x"),
            ("A=", "x"),
            ("", "x"),
        ] {
            let message = refused(&plan(&[(name, value)], &[], &[]), Vec::new());
            // 誤りの文に、値は出さない。
            assert!(
                !message.contains("x\\0y") && !message.contains('\0'),
                "{message}"
            );
        }
        // 親の環境から来た変数。NUL と、2 文字目より後ろの `=` と、空の名前。
        for (name, value) in [
            ("A\0B", "x"),
            ("A", "x\0y"),
            ("A=B", "x"),
            ("=A=B", "x"),
            ("", "x"),
        ] {
            refused(&EnvPlan::inherit(), vec![pair(name, value)]);
        }
        // 親の環境の、`=` で始まる名前は通す。ドライブごとの作業ディレクトリが、この形である。
        let parent = vec![
            pair("=C:", "C:\\work"),
            pair("=::", "::\\"),
            pair("PATH", "p"),
        ];
        let (vars, _) = EnvPlan::inherit().resolve_from(parent).unwrap();
        assert_eq!(
            vars,
            [
                pair("=::", "::\\"),
                pair("=C:", "C:\\work"),
                pair("PATH", "p")
            ]
        );
        // 値の中の `=` は、そのまま通す。
        let env = plan(&[("OPTS", "a=b=c")], &[], &[]);
        let (vars, _) = env.resolve_from(Vec::new()).unwrap();
        assert_eq!(vars, [pair("OPTS", "a=b=c")]);
        // 取り除く変数は、形を確かめる前に取り除かない。形の正しくない名前は、取り除く指定が
        // あっても、誤りにする。
        refused(&plan(&[], &["A=B"], &[]), vec![pair("A=B", "x")]);
    }

    #[test]
    fn a_list_that_fails_to_initialize_is_released_without_cleanup() {
        // 要る大きさより小さい領域では、初期化は失敗する。後始末（DeleteProcThreadAttributeList）は
        // 呼ばれず、領域は、ふつうに解放される。
        let need = AttributeList::required_bytes(1).unwrap();
        assert!(need > size_of::<usize>());
        let err = AttributeList::initialize(vec![0usize; 1], 1).err().unwrap();
        assert!(err.raw_os_error().is_some(), "{err}");
        // 足りる大きさなら、成功する。捨てるときに、後始末をする。
        let list = AttributeList::initialize(vec![0usize; need.div_ceil(size_of::<usize>())], 1);
        assert!(list.is_ok());
    }
}
