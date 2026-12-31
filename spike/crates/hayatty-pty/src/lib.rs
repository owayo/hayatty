//! Windows の疑似コンソール（ConPTY）を扱う。hayatty の技術検証（M0 の項目 5）のための試作である。
//!
//! ConPTY の実体は 2 つある。OS に入っているもの（`kernel32.dll` の `CreatePseudoConsole` と
//! `conhost.exe`）と、再配布用のパッケージのもの（`conpty.dll` と `OpenConsole.exe`）である。
//! 2 つは速さだけでなく、問い合わせへの答え方や出力の届き方も違う。別々の接続先として扱えるように、
//! 実行時に選べるようにしてある（[`Backend`]）。
//!
//! | 名前 | 内容 |
//! |---|---|
//! | [`PseudoConsole`] | 疑似コンソール。作る、大きさを変える、参照を手放す、閉じる |
//! | [`spawn`] | 疑似コンソールにつないだ子プロセスを起動する |
//! | [`spawn_in_job`] | 端末につながない子プロセスを、ジョブに入れた状態で起動する |
//! | [`hub`] | 1 本のスレッドで全部の疑似コンソールを読み書きする。製品のタブが使う |
//! | [`Session`] | 疑似コンソールごとにスレッドを持つ。記録と計測の道具が使う |
//! | [`EnvPlan`] | 子プロセスへ渡す環境変数の足し引き |
//! | [`OwnedHandle`] | 閉じ忘れないハンドル |
//!
//! Windows でない OS では、このライブラリは空である。

// 単体テストでも `tests/common` を使う。その中の `use` のために、自分をこの名前で見せる。
#[cfg(all(test, windows))]
extern crate self as hayatty_pty;
#[cfg(all(test, windows))]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(windows)]
mod conpty;
#[cfg(windows)]
pub mod console;
#[cfg(windows)]
mod fileinfo;
#[cfg(windows)]
mod handle;
#[cfg(windows)]
pub mod hub;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod overlapped;
#[cfg(windows)]
mod process;
#[cfg(windows)]
mod session;
pub mod sha256;

#[cfg(windows)]
pub use conpty::{
    Backend, BundledFiles, ConsoleError, PseudoConsole, PtyEnds, console_failed, pinned_bundle,
};
#[cfg(windows)]
pub use fileinfo::{file_version, os_version_string};
#[cfg(windows)]
pub use handle::{
    OwnedHandle, ReadOutcome, pipe, pipe_buffer_sizes, qpc_frequency, qpc_now, read,
    system_code_pages, system_time_100ns, write_all,
};
#[cfg(windows)]
pub use process::{
    Child, CpuTimes, EnvPlan, HostProcess, ProcessEntry, ResolvedEnv, SpawnOptions,
    child_processes, command_line, current_thread_cpu_times, inheritance_lock,
    open_process_for_query, process_cpu_times, process_exit_time, quote_arg, resolve_program,
    self_cpu_times, spawn, spawn_in_job, wait_process,
};
#[cfg(windows)]
pub use session::{
    ClosePath, Finished, OutputSink, ReaderEvent, Session, SessionOptions, TAIL_MAX_BYTES,
};

/// A PTY failure with the details the application needs to localize its message.
/// Environment errors retain only the variable name, never its value.
#[cfg(windows)]
#[derive(Debug)]
pub enum PtyError {
    Create(u32),
    Resize(u32),
    Release(u32),
    BundleMismatch {
        dll_sha256: String,
        exe_sha256: String,
    },
    MissingExport(String),
    HostTimeout,
    HostExited,
    StartupPanicked,
    TerminalPanicked,
    InvalidHandle(&'static str),
    PipeClosed,
    InputClosed,
    WriteZero,
    UnexpectedWait(u32),
    CommandNul,
    DirectoryNul,
    EmptyEnvName,
    EnvNameNul(String),
    EnvValueNul(String),
    EnvNameEquals(String),
}

// Diagnostics for stand-alone tools that have no application display language.
#[cfg(windows)]
impl std::fmt::Display for PtyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Create(hr) => write!(f, "CreatePseudoConsole failed (HRESULT {hr:#010x})"),
            Self::Resize(hr) => write!(f, "ResizePseudoConsole failed (HRESULT {hr:#010x})"),
            Self::Release(hr) => write!(f, "ReleasePseudoConsole failed (HRESULT {hr:#010x})"),
            Self::BundleMismatch {
                dll_sha256,
                exe_sha256,
            } => write!(
                f,
                "ConPTY version mismatch (conpty.dll {dll_sha256}, OpenConsole.exe {exe_sha256})"
            ),
            Self::MissingExport(name) => write!(f, "Missing conpty.dll export {name}"),
            Self::HostExited => f.write_str("OpenConsole exited during startup"),
            Self::HostTimeout => f.write_str("OpenConsole startup timed out"),
            Self::StartupPanicked => f.write_str("Shell startup panicked"),
            Self::TerminalPanicked => f.write_str("Terminal callback panicked"),
            Self::InvalidHandle(source) => write!(f, "Invalid handle from {source}"),
            Self::PipeClosed => f.write_str("Pipe peer closed"),
            Self::InputClosed => f.write_str("Input pipe closed"),
            Self::WriteZero => f.write_str("WriteFile returned 0 bytes"),
            Self::UnexpectedWait(result) => write!(f, "WaitForSingleObject returned {result}"),
            Self::CommandNul => f.write_str("NUL in command line"),
            Self::DirectoryNul => f.write_str("NUL in working directory"),
            Self::EmptyEnvName => f.write_str("Empty environment variable name"),
            Self::EnvNameNul(name) => write!(f, "NUL in environment variable name {name:?}"),
            Self::EnvValueNul(name) => {
                write!(f, "NUL in the value of environment variable {name:?}")
            }
            Self::EnvNameEquals(name) => {
                write!(f, "Invalid '=' in environment variable name {name:?}")
            }
        }
    }
}

#[cfg(windows)]
impl std::error::Error for PtyError {}
