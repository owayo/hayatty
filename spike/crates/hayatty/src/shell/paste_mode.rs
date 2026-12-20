//! 子の VT 入力フラグは端末の出力には現れない。改行を貼り付けるときだけ調べる。
use super::Shell;
use std::{
    ffi::OsStr,
    fs::File,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, ExitCode, Stdio},
    sync::atomic::Ordering,
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::{
        Console::{AttachConsole, ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode},
        Threading::{DETACHED_PROCESS, WaitForSingleObject},
    },
};

// 別の起動経路で正常終了した場合は、入力モードの確認に成功したとみなさない。
const VT_ENABLED: u8 = 42;

// AttachConsole はプロセス全体に作用する。専用の子で一度だけ呼び、終了時に切り離す。
pub fn check(pid: &OsStr) -> ExitCode {
    let Some(pid) = pid.to_str().and_then(|s| s.parse::<u32>().ok()) else {
        return ExitCode::FAILURE;
    };
    // SAFETY: 接続の成否を調べ、失敗したら元のコンソールに触れない。
    if pid == 0 || pid == u32::MAX || unsafe { AttachConsole(pid) } == 0 {
        return ExitCode::FAILURE;
    }
    let Ok(input) = File::open(r"\\.\CONIN$") else {
        return ExitCode::FAILURE;
    };
    let mut mode = 0;
    // SAFETY: ファイルが入力ハンドルを所有し、mode は書き込み可能。
    if unsafe { GetConsoleMode(input.as_raw_handle(), &mut mode) } != 0
        && mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0
    {
        ExitCode::from(VT_ENABLED)
    } else {
        ExitCode::FAILURE
    }
}

impl Shell {
    pub fn vt_input_enabled(&self) -> bool {
        let Some(ready) = &self.ready else {
            // モックの入出力は ConPTY を経由しない。
            return cfg!(test);
        };
        let pid = ready.child_pid.load(Ordering::Relaxed);
        if pid == 0 {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let mut cmd = Command::new(exe);
        #[cfg(not(test))]
        cmd.arg("--check-vt-input").arg(pid.to_string());
        #[cfg(test)]
        cmd.args(["--exact", "shell::paste_mode::check_child"])
            .env("HAYATTY_TEST_PROBE_PID", pid.to_string());
        let Ok(mut child) = cmd
            .creation_flags(DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        // SAFETY: 子のハンドルを借りて待つ。応答がなければ通常の貼り付け確認に戻す。
        if unsafe { WaitForSingleObject(child.as_raw_handle(), 500) } != WAIT_OBJECT_0 {
            let _ = child.kill();
            return false;
        }
        child
            .wait()
            .is_ok_and(|s| s.code() == Some(i32::from(VT_ENABLED)))
    }
}

#[test]
fn check_child() {
    if let Some(pid) = std::env::var_os("HAYATTY_TEST_PROBE_PID") {
        std::process::exit(if check(&pid) == ExitCode::from(VT_ENABLED) {
            i32::from(VT_ENABLED)
        } else {
            1
        });
    }
}
