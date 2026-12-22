//! 子の VT 入力フラグは端末の出力には現れない。改行を貼り付けるときだけ調べる。
use super::{InputEvent, Output, Sink};
use std::{
    ffi::OsStr,
    fs::File,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, ExitCode, Stdio},
    sync::{atomic::Ordering, mpsc},
    time::Duration,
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

fn vt_input_enabled(pid: u32) -> bool {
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

/// 返事の送信側は 1 件だけに対応し、取り消したときはそのまま捨てる。
pub struct Review {
    pub confirm: bool,
    pub reply: mpsc::Sender<()>,
}

impl InputEvent {
    fn approve(&self, sink: &Sink, confirm: bool) -> bool {
        let (reply, answer) = mpsc::channel();
        if self.closed.load(Ordering::Acquire)
            || !sink.send(Output::ReviewPaste(Review { confirm, reply }))
        {
            return false;
        }
        // ダイアログが返事を保持したままタブを閉じても、入力スレッドを残さない。
        while !self.closed.load(Ordering::Acquire) {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(()) => return !self.closed.load(Ordering::Acquire),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        false
    }

    // 印付きのままキューで受け取り、確認できなかったときだけ本文を切り出す。
    // 後続のキーは、ここから戻って書き込みを終えるまでキューに残す。
    pub(super) fn checked_paste<'a>(
        &self,
        sink: &Sink,
        wrapped: &'a [u8],
        mut probe: impl FnMut() -> bool,
    ) -> Option<&'a [u8]> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        if probe() {
            return self.approve(sink, false).then_some(wrapped);
        }
        let body = wrapped
            .strip_prefix(b"\x1b[200~")?
            .strip_suffix(b"\x1b[201~")?;
        let first = body.iter().position(|&b| b == b'\r')?;
        if first + 1 == body.len() {
            return (first != 0 && self.approve(sink, false)).then_some(&body[..first]);
        }
        // 承認後もモードと送信先を再確認する。途中で有効になったら裸の改行を渡さない。
        (self.approve(sink, true) && !probe() && self.approve(sink, false)).then_some(body)
    }

    pub(super) fn paste(
        &self,
        sink: &Sink,
        session: &hayatty_pty::Session,
        wrapped: &[u8],
    ) -> std::io::Result<()> {
        if let Some(bytes) =
            self.checked_paste(sink, wrapped, || vt_input_enabled(session.child().pid()))
        {
            session.write(bytes)?;
        }
        Ok(())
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
