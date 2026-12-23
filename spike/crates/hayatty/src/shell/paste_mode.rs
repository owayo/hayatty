//! 子の VT 入力フラグと前面のアプリは、端末の出力には現れない。改行か画像を貼り付ける
//! ときだけ調べる。
use super::{InputEvent, Output, PtyBytes, Sink, write_conpty_input};
use std::{
    ffi::OsStr,
    fs::File,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, ExitCode, Stdio},
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::{
        Console::{
            AttachConsole, ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetConsoleProcessList,
        },
        Threading::{
            DETACHED_PROCESS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

// 別の起動経路で正常終了した場合は、確認に成功したとみなさない。
const CONFIRMED: u8 = 42;

#[derive(Clone, Copy)]
pub enum Question {
    VtInput,
    ClaudeCode,
}

impl Question {
    pub fn from_flag(flag: &OsStr) -> Option<Self> {
        [Self::VtInput, Self::ClaudeCode]
            .into_iter()
            .find(|question| flag == question.flag())
    }

    fn flag(self) -> &'static str {
        match self {
            Self::VtInput => "--check-vt-input",
            Self::ClaudeCode => "--check-claude-code",
        }
    }

    fn holds(self) -> bool {
        match self {
            Self::VtInput => {
                let Ok(input) = File::open(r"\\.\CONIN$") else {
                    return false;
                };
                let mut mode = 0;
                // SAFETY: ファイルが入力ハンドルを所有し、mode は書き込み可能。
                (unsafe { GetConsoleMode(input.as_raw_handle(), &mut mode) }) != 0
                    && mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0
            }
            Self::ClaudeCode => {
                let mut pids = [0; 128];
                // SAFETY: 配列の長さまで書き込む。足りなければ、書き込まずに必要な数を返す。
                let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
                pids.get(..n as usize)
                    .is_some_and(|pids| pids.iter().any(|&pid| runs_claude_code(pid)))
            }
        }
    }
}

fn runs_claude_code(pid: u32) -> bool {
    let mut path = [0; 1024];
    let mut len = path.len() as u32;
    // SAFETY: 名前だけを読める権限で開き、読み終えたら閉じる。len は書き込める長さ。
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let read = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0;
        CloseHandle(process);
        if !read {
            return false;
        }
    }
    String::from_utf16_lossy(&path[..len as usize])
        .rsplit('\\')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("claude.exe"))
}

// AttachConsole はプロセス全体に作用する。専用の子で一度だけ呼び、終了時に切り離す。
pub fn check(question: Question, pid: &OsStr) -> ExitCode {
    let Some(pid) = pid.to_str().and_then(|s| s.parse::<u32>().ok()) else {
        return ExitCode::FAILURE;
    };
    // SAFETY: 接続の成否を調べ、失敗したら元のコンソールに触れない。
    if pid == 0 || pid == u32::MAX || unsafe { AttachConsole(pid) } == 0 {
        return ExitCode::FAILURE;
    }
    if question.holds() {
        ExitCode::from(CONFIRMED)
    } else {
        ExitCode::FAILURE
    }
}

fn confirmed(question: Question, pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut cmd = Command::new(exe);
    #[cfg(not(test))]
    cmd.arg(question.flag()).arg(pid.to_string());
    #[cfg(test)]
    cmd.args(["--exact", "shell::paste_mode::check_child"])
        .env("HAYATTY_TEST_PROBE", question.flag())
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
        .is_ok_and(|s| s.code() == Some(i32::from(CONFIRMED)))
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
        let pid = session.child().pid();
        if let Some(bytes) = self.checked_paste(sink, wrapped, || confirmed(Question::VtInput, pid))
        {
            session.write(bytes)?;
        }
        Ok(())
    }

    // Windows の Claude Code が画像を読むキーは Alt+V で、Ctrl+V や空の貼り付けには反応しない。
    // Alt+V を別の意味で使うアプリには送らないよう、同じコンソールで動いているかを調べる。
    pub(super) fn paste_image(
        &self,
        session: &hayatty_pty::Session,
        [claude, other]: &[PtyBytes; 2],
    ) -> std::io::Result<()> {
        let claude_code = confirmed(Question::ClaudeCode, session.child().pid());
        write_conpty_input(session, if claude_code { claude } else { other })
    }
}

#[test]
fn check_child() {
    if let Some(pid) = std::env::var_os("HAYATTY_TEST_PROBE_PID") {
        let question = std::env::var_os("HAYATTY_TEST_PROBE").unwrap();
        let answer = check(Question::from_flag(&question).unwrap(), &pid);
        std::process::exit(if answer == ExitCode::from(CONFIRMED) {
            i32::from(CONFIRMED)
        } else {
            1
        });
    }
}
