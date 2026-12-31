//! 子の VT 入力フラグと前面のアプリは、端末の出力には現れない。改行か画像を貼り付ける
//! ときだけ調べる。
use std::{
    ffi::OsStr,
    fs::File,
    ops::Range,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, ExitCode, Stdio},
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
/// 確認を待つ時間（ミリ秒）。混んだ機械で試験が打ち切られないよう、試験では長く待つ。
const TIMEOUT: u32 = if cfg!(test) { 10_000 } else { 500 };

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

/// 最長 0.5 秒待つので、入出力のスレッドでは呼ばない。
pub(super) fn confirmed(question: Question, pid: u32) -> bool {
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
    cmd.creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let spawned = {
        // 同時に作る Git のパイプを受け継がせない。待つ間は、ほかの起動を止めない。
        let _inheriting = hayatty_pty::inheritance_lock();
        cmd.spawn()
    };
    let Ok(mut child) = spawned else {
        return false;
    };
    // SAFETY: 子のハンドルを借りて待つ。応答がなければ通常の貼り付け確認に戻す。
    if unsafe { WaitForSingleObject(child.as_raw_handle(), TIMEOUT) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        return false;
    }
    child
        .wait()
        .is_ok_and(|s| s.code() == Some(i32::from(CONFIRMED)))
}

/// 返事は 1 回だけ伝わる。返事をせずに捨てると、取り消しとして伝わる。
pub struct Reply(Option<Box<dyn FnOnce(bool) + Send>>);

impl Reply {
    pub(super) fn new(send: impl FnOnce(bool) + Send + 'static) -> Self {
        Self(Some(Box::new(send)))
    }

    pub fn approve(mut self) {
        if let Some(send) = self.0.take() {
            send(true);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(send) = self.0.take() {
            send(false);
        }
    }
}

pub struct Review {
    pub confirm: bool,
    pub reply: Reply,
}

/// 貼り付けで次にすること。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    /// 子が VT 入力を受けるかを調べる。
    Probe,
    /// タブに尋ねる。`confirm` なら利用者の確認も取る。
    Review {
        confirm: bool,
    },
    /// 印付きの本文のうち、この範囲を書く。
    Write(Range<usize>),
    Drop,
}

enum Stage {
    Probe,
    /// 利用者が確認している。
    Confirm,
    /// 確認の間にモードが変わっていないかを調べている。
    Recheck,
    /// 送信先が変わっていないかをタブに尋ねている。
    Approve(Range<usize>),
}

/// 改行を含む貼り付け。確認できるまで、後続のキーと一緒に入力の待ち行列で待つ。
pub(super) struct Paste {
    wrapped: Box<[u8]>,
    stage: Stage,
}

impl Paste {
    const START: &[u8] = b"\x1b[200~";
    const END: &[u8] = b"\x1b[201~";

    pub(super) fn new(wrapped: Box<[u8]>) -> Self {
        Self {
            wrapped,
            stage: Stage::Probe,
        }
    }

    pub(super) fn wrapped(&self) -> &[u8] {
        &self.wrapped
    }

    fn body(&self) -> Range<usize> {
        Self::START.len()..self.wrapped.len().saturating_sub(Self::END.len())
    }

    fn approve(&mut self, range: Range<usize>) -> Step {
        self.stage = Stage::Approve(range);
        Step::Review { confirm: false }
    }

    /// 前の段階の答えから次を決める。
    pub(super) fn answer(&mut self, yes: bool) -> Step {
        match &self.stage {
            Stage::Probe if yes => self.approve(0..self.wrapped.len()),
            // 印付きのままキューで受け取り、確認できなかったときだけ本文を切り出す。
            Stage::Probe => {
                let range = self.body();
                let Some(body) = self.wrapped.get(range.clone()) else {
                    return Step::Drop;
                };
                match body.iter().position(|&b| b == b'\r') {
                    // 改行だけなら、渡すものは残らない。
                    None => Step::Drop,
                    Some(0) if body.len() == 1 => Step::Drop,
                    Some(first) if first + 1 == body.len() => {
                        self.approve(range.start..range.start + first)
                    }
                    Some(_) => {
                        self.stage = Stage::Confirm;
                        Step::Review { confirm: true }
                    }
                }
            }
            // 承認後もモードと送信先を再確認する。途中で有効になったら裸の改行を渡さない。
            Stage::Confirm if yes => {
                self.stage = Stage::Recheck;
                Step::Probe
            }
            Stage::Recheck if !yes => self.approve(self.body()),
            Stage::Approve(range) if yes => Step::Write(range.clone()),
            _ => Step::Drop,
        }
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

#[cfg(test)]
mod tests {
    use super::{
        Step::{Drop, Probe, Write},
        *,
    };
    use std::sync::mpsc;

    fn paste(text: &[u8]) -> Paste {
        Paste::new([Paste::START, text, Paste::END].concat().into())
    }

    const ASK: Step = Step::Review { confirm: true };
    const CHECK: Step = Step::Review { confirm: false };

    #[test]
    fn line_breaks_stay_marked_when_the_app_reads_vt_input() {
        let mut p = paste(b"A\rB");
        assert_eq!(p.answer(true), CHECK);
        let Write(range) = p.answer(true) else {
            panic!()
        };
        assert_eq!(&p.wrapped()[range], b"\x1b[200~A\rB\x1b[201~");
        let mut p = paste(b"A\rB");
        assert_eq!(p.answer(true), CHECK);
        assert_eq!(p.answer(false), Drop);
    }

    #[test]
    fn a_single_line_is_sent_without_its_line_break() {
        let mut p = paste(b"A\r");
        assert_eq!(p.answer(false), CHECK);
        let Write(range) = p.answer(true) else {
            panic!()
        };
        assert_eq!(&p.wrapped()[range], b"A");
        assert_eq!(paste(b"\r").answer(false), Drop);
        assert_eq!(paste(b"A").answer(false), Drop);
        assert_eq!(Paste::new(b"\x1b[200~"[..].into()).answer(false), Drop);
    }

    #[test]
    fn bare_line_breaks_need_a_confirmation_and_an_unchanged_mode() {
        let mut p = paste(b"A\rB");
        assert_eq!(p.answer(false), ASK);
        assert_eq!(p.answer(true), Probe);
        assert_eq!(p.answer(false), CHECK);
        let Write(range) = p.answer(true) else {
            panic!()
        };
        assert_eq!(&p.wrapped()[range], b"A\rB");

        let mut p = paste(b"A\rB");
        assert_eq!(p.answer(false), ASK);
        assert_eq!(p.answer(false), Drop);

        // The app turned on VT input while the user was reading the question.
        let mut p = paste(b"A\rB");
        assert_eq!(p.answer(false), ASK);
        assert_eq!(p.answer(true), Probe);
        assert_eq!(p.answer(true), Drop);
    }

    #[test]
    fn a_reply_is_sent_once_and_dropping_it_cancels() {
        let (tx, rx) = mpsc::channel();
        let sender = tx.clone();
        Reply::new(move |yes| sender.send(yes).unwrap()).approve();
        assert!(rx.try_recv().unwrap());
        drop(Reply::new(move |yes| tx.send(yes).unwrap()));
        assert!(!rx.try_recv().unwrap());
        assert!(rx.try_recv().is_err());
    }
}
