//! Shells on the shared ConPTY thread. No tab owns a thread, so a paste waiting for an
//! answer or a program that stopped reading delays only the input of its own tab.
use super::{
    Input, Launch, Output, PtyBytes, Wake, conpty_backend, latest_queued_size,
    mailbox::Mailbox,
    output_wake::Wakes,
    paste_mode::{Paste, Question, Reply, Review, Step, confirmed},
};
use hayatty_pty::{
    Backend, EnvPlan, PtyError, SessionOptions, command_line, console_failed,
    hub::{Action, Client, Connection, Flow, Handle, Hub},
};
use std::{
    cell::Cell,
    io,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Console::{LEFT_ALT_PRESSED, SHIFT_PRESSED},
    UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW, VK_ESCAPE, VkKeyScanW},
};

static HUB: OnceLock<Hub> = OnceLock::new();

/// The I/O thread starts with the first tab. If that fails, the next tab tries again.
fn hub() -> io::Result<&'static Hub> {
    match HUB.get() {
        Some(hub) => Ok(hub),
        None => {
            let hub = Hub::new()?;
            Ok(HUB.get_or_init(|| hub))
        }
    }
}

/// Wait for the children of closed tabs, too.
pub(super) fn wait_for_shutdown(timeout: Duration) {
    if let Some(hub) = HUB.get() {
        hub.wait_idle(timeout);
    }
}

/// The tab's side of a live console. Dropping it closes the console.
pub(super) struct Console {
    output: Arc<Mailbox>,
    more: Cell<bool>,
    answer: Cell<bool>,
    /// Set when the console has been connected.
    reflows: Arc<AtomicBool>,
    /// `None` if the I/O thread could not start.
    handle: Option<Handle>,
}

impl Console {
    pub(super) fn take(&self) -> Option<Output> {
        let taken = self.output.take();
        self.more
            .set(taken.as_ref().is_some_and(|taken| taken.more));
        let taken = taken?;
        self.answer.set(taken.answer);
        if taken.resume
            && let Some(handle) = &self.handle
        {
            handle.resume();
        }
        Some(taken.event)
    }

    /// Whether the last [`Self::take`] left something behind.
    pub(super) fn has_more(&self) -> bool {
        self.more.get()
    }

    /// Whether the last [`Self::take`] may contain the answer to the last input.
    pub(super) fn may_answer(&self) -> bool {
        self.answer.get()
    }

    /// Whether ConPTY wraps the visible rows again after a new size and sends them all.
    pub(super) fn reflows(&self) -> bool {
        self.reflows.load(Relaxed)
    }

    /// The user sends input.
    pub(super) fn sent(&self) {
        self.output.sent();
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub(super) fn wait(&self, timeout: Duration) -> Option<Output> {
        self.output.wait(timeout);
        self.take()
    }

    /// A console without a process. The function adds what the I/O thread would.
    #[cfg(test)]
    pub(super) fn mock() -> (Self, impl Fn(Output)) {
        let output = Arc::new(Mailbox::new(true));
        let mailbox = output.clone();
        let console = Self {
            output,
            more: Cell::new(false),
            answer: Cell::new(false),
            reflows: Arc::default(),
            handle: None,
        };
        let add = move |event| match event {
            Output::Data(bytes) => {
                mailbox.push(bytes.as_slice());
            }
            event => mailbox.send(event),
        };
        (console, add)
    }

    #[cfg(test)]
    pub(super) fn writing(&self) {
        self.output.writing(0);
    }

    #[cfg(test)]
    pub(super) fn stopped(&self) -> bool {
        self.output.full()
    }

    pub(super) fn notify(&self) {
        if let Some(handle) = &self.handle {
            handle.notify();
        }
    }

    pub(super) fn set_foreground(&self, foreground: bool) {
        // Output that waited with the background tabs is on the screen now.
        if self.output.set_foreground(foreground)
            && let Some(handle) = &self.handle
        {
            handle.flush();
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.close();
        }
    }
}

pub(super) fn open(
    launch: Launch,
    cols: u16,
    rows: u16,
    commands: Receiver<Input>,
    wake: Wake,
) -> Console {
    let notify = wake.clone();
    start(commands, wake, move |output| {
        let mut launch = launch;
        // Keep the checked directories open until CreateProcessW has used the path.
        let inherited = super::windows_directory::inherit(&mut launch);
        let connection = connect(&launch, cols, rows)?;
        if inherited.is_some() {
            output.send(Output::Directory(launch.dir));
            notify();
        }
        Ok(connection)
    })
}

/// `connect` runs on a helper thread. A slow disk or an unreachable folder never stops the UI.
pub(super) fn start(
    commands: Receiver<Input>,
    wake: Wake,
    connect: impl FnOnce(&Mailbox) -> io::Result<Connection> + Send + 'static,
) -> Console {
    let output = Arc::new(Mailbox::new(true));
    let reflows = Arc::new(AtomicBool::new(false));
    let mut outbox = Outbox {
        mailbox: output.clone(),
        wake,
        wakes: Wakes::default(),
    };
    let hub = match hub() {
        Ok(hub) => hub,
        Err(err) => {
            outbox.send(Output::End(error_message(&err)));
            return Console {
                output,
                more: Cell::new(false),
                answer: Cell::new(false),
                reflows,
                handle: None,
            };
        }
    };
    let (connected, told) = (reflows.clone(), reflows.clone());
    let starting = output.clone();
    let handle = hub.open(
        |handle| {
            Box::new(Terminal {
                commands,
                deferred: None,
                output: outbox,
                handle,
                reflows: told,
                pid: 0,
                held: None,
                waiting: false,
                typed: false,
                #[cfg(feature = "measure-ui")]
                paused: None,
            })
        },
        move || {
            let connection = connect(&starting)?;
            connected.store(connection.reflows(), Relaxed);
            Ok(connection)
        },
    );
    Console {
        output,
        more: Cell::new(false),
        answer: Cell::new(false),
        reflows,
        handle: Some(handle),
    }
}

fn connect(launch: &Launch, cols: u16, rows: u16) -> io::Result<Connection> {
    #[cfg(feature = "measure-ui")]
    if !crate::measure::pipeline::wait_for_window() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let backend = conpty_backend(crate::preferences::read(
        crate::preferences::Setting::BundledConpty,
    ));
    match connect_to(&backend, launch, cols, rows) {
        // App control or antivirus software can block the verified files. The shell
        // has not started yet, so nothing runs twice.
        Err(err) if matches!(backend, Backend::Bundled(_)) && console_failed(&err) => {
            connect_to(&Backend::Inbox, launch, cols, rows)
        }
        result => result,
    }
}

fn connect_to(backend: &Backend, launch: &Launch, cols: u16, rows: u16) -> io::Result<Connection> {
    let mut env = EnvPlan::product();
    let exe = launch.command.to_string_lossy();
    // EnvPlan removes inherited Claude sessions. Preserve explicit preview preferences.
    if matches!(backend, Backend::Bundled(_)) && launch.batch.is_none() {
        for name in [
            "CLAUDE_CODE_FORCE_TERMINAL_IMAGES",
            "CLAUDE_CODE_IMAGE_THUMBNAILS",
        ] {
            if let Ok(value) = std::env::var(name) {
                env.set.push((name.into(), value));
            }
        }
    }
    let command = if let Some(batch) = &launch.batch {
        // cmd expands this variable once. Characters in the filename remain inside quotes.
        env.set.push((
            "HAYATTY_BATCH_PATH".into(),
            batch.to_string_lossy().into_owned(),
        ));
        format!(r#""{exe}" /d /v:off /s /c ""%HAYATTY_BATCH_PATH%"""#)
    } else {
        command_line(&[
            exe.as_ref(),
            "-NoLogo",
            "-NoExit",
            "-Command",
            match backend {
                Backend::Bundled(_) => concat!(
                    "$global:HayattyKittyGraphics = $true\n",
                    include_str!("../integration.ps1")
                ),
                _ => concat!(
                    "$global:HayattyKittyGraphics = $false\n",
                    include_str!("../integration.ps1")
                ),
            },
        ])
    };
    let mut options = SessionOptions::new(backend, &command, &env);
    options.cwd = Some(&launch.dir);
    options.cols = cols;
    options.rows = rows;
    Connection::open(&options)
}

/// Puts output into the mailbox and decides when to tell the UI.
struct Outbox {
    mailbox: Arc<Mailbox>,
    wake: Wake,
    wakes: Wakes,
}

impl Outbox {
    fn receive(&mut self, bytes: &[u8], now: Instant) -> Flow {
        let delay = self.wakes.delay(bytes, self.mailbox.foreground(), now);
        let pause = self.mailbox.push(bytes);
        let flush = delay.filter(|_| !pause);
        if flush.is_none() {
            self.flush(now);
        }
        Flow { pause, flush }
    }

    fn flush(&mut self, now: Instant) {
        self.wakes.woken(now);
        (self.wake)();
    }

    fn send(&mut self, event: Output) {
        self.mailbox.send(event);
        (self.wake)();
    }
}

/// Input that needs an answer before it can be written. Later keys stay in the queue.
enum Held {
    Paste(Paste),
    Image(Box<[PtyBytes; 2]>),
}

/// The I/O thread's side of a tab.
struct Terminal {
    commands: Receiver<Input>,
    deferred: Option<Input>,
    output: Outbox,
    handle: Handle,
    reflows: Arc<AtomicBool>,
    pid: u32,
    held: Option<(Held, Step)>,
    /// The tab is reviewing the paste.
    waiting: bool,
    /// The next write is input of the user.
    typed: bool,
    #[cfg(feature = "measure-ui")]
    paused: Option<Instant>,
}

impl Terminal {
    /// Continue with the held input. `None` once it has been dropped.
    fn advance(&mut self, data: &mut Vec<u8>) -> Option<Action> {
        if self.waiting {
            return Some(Action::Wait);
        }
        let (held, step) = self.held.as_ref()?;
        match step {
            Step::Probe => {
                let pid = self.pid;
                let question = match held {
                    Held::Paste(_) => Question::VtInput,
                    // Claude Code reads an image with Alt+V. Other apps may use that key
                    // for something else.
                    Held::Image(_) => Question::ClaudeCode,
                };
                Some(Action::Ask(Box::new(move || confirmed(question, pid))))
            }
            &Step::Review { confirm } => {
                let handle = self.handle.clone();
                let review = Review {
                    confirm,
                    reply: Reply::new(move |yes| handle.answer(yes)),
                };
                self.waiting = true;
                self.output.send(Output::ReviewPaste(review));
                Some(Action::Wait)
            }
            Step::Write(range) => {
                if let Held::Paste(paste) = held {
                    data.extend_from_slice(&paste.wrapped()[range.clone()]);
                }
                self.held = None;
                self.typed = true;
                Some(Action::Write)
            }
            Step::Drop => {
                self.held = None;
                self.output.mailbox.dropped();
                None
            }
        }
    }
}

fn error_message(err: &io::Error) -> String {
    let Some(cause) = PtyError::from_io(err) else {
        return err.to_string();
    };
    match cause {
        PtyError::Create(hr) => tr_format!(
            "疑似コンソールを作成できませんでした（HRESULT {hr:#010x}）。",
            "Could not create the pseudoconsole (HRESULT {hr:#010x})."
        ),
        PtyError::Resize(hr) => tr_format!(
            "疑似コンソールのサイズを変更できませんでした（HRESULT {hr:#010x}）。",
            "Could not resize the pseudoconsole (HRESULT {hr:#010x})."
        ),
        PtyError::Release(hr) => tr_format!(
            "疑似コンソールの参照を解放できませんでした（HRESULT {hr:#010x}）。",
            "Could not release the pseudoconsole reference (HRESULT {hr:#010x})."
        ),
        PtyError::BundleMismatch {
            dll_sha256,
            exe_sha256,
        } => tr_format!(
            "同梱の ConPTY が確認済みの版と異なります（conpty.dll {dll_sha256}、OpenConsole.exe {exe_sha256}）。",
            "The bundled ConPTY does not match the expected version (conpty.dll {dll_sha256}, OpenConsole.exe {exe_sha256})."
        ),
        PtyError::MissingExport(name) => tr_format!(
            "conpty.dll に {name} がありません。",
            "The function {name} is missing from conpty.dll."
        ),
        PtyError::HostExited => tr!(
            "OpenConsole が起動中に終了しました。",
            "OpenConsole exited during startup."
        )
        .into(),
        PtyError::HostTimeout => tr!(
            "OpenConsole の起動が時間内に完了しませんでした。",
            "OpenConsole did not start in time."
        )
        .into(),
        PtyError::StartupPanicked => tr!(
            "シェルの起動処理が異常終了しました。",
            "Shell startup stopped unexpectedly."
        )
        .into(),
        PtyError::TerminalPanicked => tr!(
            "端末の処理が異常終了しました。",
            "Terminal processing stopped unexpectedly."
        )
        .into(),
        PtyError::InvalidHandle(source) => tr_format!(
            "{source} のハンドルが無効です。",
            "Invalid handle from {source}."
        ),
        PtyError::PipeClosed => tr!(
            "パイプの接続先が閉じています。",
            "The other end of the pipe is closed."
        )
        .into(),
        PtyError::InputClosed => tr!(
            "入力用のパイプが閉じています。",
            "The input pipe is closed."
        )
        .into(),
        PtyError::WriteZero => tr!(
            "WriteFile が 0 バイトを返しました。",
            "WriteFile returned 0 bytes."
        )
        .into(),
        PtyError::UnexpectedWait(result) => tr_format!(
            "WaitForSingleObject が予期しない値 {result} を返しました。",
            "WaitForSingleObject returned an unexpected value ({result})."
        ),
        PtyError::CommandNul => tr!(
            "コマンドラインに NUL が含まれています。",
            "The command line contains a NUL character."
        )
        .into(),
        PtyError::DirectoryNul => tr!(
            "作業ディレクトリに NUL が含まれています。",
            "The working directory contains a NUL character."
        )
        .into(),
        PtyError::EmptyEnvName => tr!(
            "環境変数の名前が空です。",
            "An environment variable has an empty name."
        )
        .into(),
        PtyError::EnvNameNul(name) => tr_format!(
            "環境変数 {name:?} の名前に NUL が含まれています。",
            "The environment variable name {name:?} contains a NUL character."
        ),
        PtyError::EnvValueNul(name) => tr_format!(
            "環境変数 {name:?} の値に NUL が含まれています。",
            "The value of environment variable {name:?} contains a NUL character."
        ),
        PtyError::EnvNameEquals(name) => tr_format!(
            "環境変数 {name:?} の名前に = が含まれています。",
            "The environment variable name {name:?} contains '='."
        ),
    }
}

impl Client for Terminal {
    fn started(&mut self, pid: u32) {
        self.pid = pid;
    }

    fn output(&mut self, bytes: &[u8]) -> Flow {
        #[cfg(feature = "measure-ui")]
        if crate::measure::pipeline::active() {
            use crate::measure::pipeline;
            pipeline::record_read(bytes.len());
            if pipeline::is("discard") {
                return Flow::default();
            }
            pipeline::queued(bytes.len());
            if let Some(start) = self.paused.take() {
                pipeline::stalled(start);
            }
        }
        let flow = self.output.receive(bytes, Instant::now());
        #[cfg(feature = "measure-ui")]
        if flow.pause {
            self.paused = Some(Instant::now());
        }
        flow
    }

    fn next(&mut self, data: &mut Vec<u8>) -> Action {
        loop {
            if let Some(action) = self.advance(data) {
                return action;
            }
            let Some(input) = self
                .deferred
                .take()
                .or_else(|| self.commands.try_recv().ok())
            else {
                return Action::Wait;
            };
            match input {
                Input::Write(bytes) => {
                    encode_input(&bytes, data);
                    self.typed = true;
                }
                // Neither replies nor pointer motion should trigger a wait for an echo.
                Input::Reply(bytes) => data.extend_from_slice(&bytes),
                Input::InlineReply { len, bytes } => {
                    data.extend_from_slice(&bytes[..usize::from(len)])
                }
                Input::Motion(motion) => match motion.take() {
                    Some(bytes) => data.extend_from_slice(bytes.as_slice()),
                    None => continue,
                },
                Input::Resize(mut w, mut h) => {
                    // A console that rewraps the screen itself has to follow every step of the
                    // terminal. Skipping one leaves the two with different rows at the top.
                    if !self.reflows.load(Relaxed) {
                        (w, h) = latest_queued_size((w, h), &self.commands, &mut self.deferred);
                    }
                    return Action::Resize(w, h);
                }
                Input::Paste(bytes) => {
                    self.held = Some((Held::Paste(Paste::new(bytes)), Step::Probe));
                    continue;
                }
                Input::PasteImage(keys) => {
                    self.held = Some((Held::Image(keys), Step::Probe));
                    continue;
                }
            }
            return Action::Write;
        }
    }

    fn writing(&mut self, unread: usize) {
        if std::mem::take(&mut self.typed) {
            self.output.wakes.typed(Instant::now());
            self.output.mailbox.writing(unread);
        }
    }

    fn answer(&mut self, yes: bool) {
        self.waiting = false;
        match self.held.take() {
            Some((Held::Paste(mut paste), _)) => {
                let step = paste.answer(yes);
                self.held = Some((Held::Paste(paste), step));
            }
            Some((Held::Image(keys), _)) => {
                let [claude, other] = *keys;
                self.deferred = Some(Input::Write(if yes { claude } else { other }));
            }
            None => {}
        }
    }

    fn flush(&mut self) {
        self.output.flush(Instant::now());
    }

    fn urgent(&self) -> bool {
        self.output.mailbox.foreground()
    }

    fn end(mut self: Box<Self>, result: io::Result<Option<u32>>) {
        #[cfg(feature = "measure-ui")]
        crate::measure::pipeline::reader_finished();
        let status = match result {
            Ok(Some(code)) => format!("Exit {code}"),
            Ok(None) => "Exited".into(),
            Err(err) => error_message(&err),
        };
        self.output.send(Output::End(status));
    }
}

const ESC: &[u8] = b"\x1b[0;0;27;1;0;1_";

pub(super) fn reply(bytes: PtyBytes) -> Input {
    let data = bytes.as_slice();
    // The system ConPTY can consume OSC responses as console commands. Send
    // the opening ESC as a key event and keep BEL/ST and adjacent replies intact.
    let mut start = 0;
    let mut encoded = Vec::new();
    for (i, seq) in data.windows(4).enumerate() {
        if seq == b"\x1b]4;"
            || (seq == b"\x1b]21" && data.get(i + 4) == Some(&b';'))
            || (seq == b"\x1b]75" && data[i..].starts_with(b"\x1b]7501;"))
        {
            if start == 0 {
                encoded.reserve(data.len() + ESC.len());
            }
            encoded.extend_from_slice(&data[start..i]);
            encoded.extend_from_slice(ESC);
            start = i + 1;
        }
    }
    if start != 0 {
        encoded.extend_from_slice(&data[start..]);
        return Input::Reply(encoded.into_boxed_slice());
    }
    match bytes {
        PtyBytes::Inline { len, bytes, .. } => Input::InlineReply { len, bytes },
        PtyBytes::Owned(data) => Input::Reply(data.into_boxed_slice()),
    }
}

/// 1 つのキーを押して離したことを、完結した win32-input-mode の列で伝える。
fn key_press(ch: u8, alt: bool, data: &mut Vec<u8>) {
    use std::io::Write as _;
    // SAFETY: どちらも値だけを受け取る。
    let (key, scan) = unsafe {
        let key = match ch {
            0x1b => VK_ESCAPE,
            _ => VkKeyScanW(ch.into()) as u16,
        };
        (key, MapVirtualKeyW((key & 0xff).into(), MAPVK_VK_TO_VSC))
    };
    // VkKeyScanW の上位バイトのビット 0 は、文字を打つのに Shift が要ることを示す。
    let shift = if key & 0x100 != 0 { SHIFT_PRESSED } else { 0 };
    let state = shift | if alt { LEFT_ALT_PRESSED } else { 0 };
    for down in [1, 0] {
        write!(data, "\x1b[{};{scan};{ch};{down};{state};1_", key & 0xff)
            .expect("writing to a Vec cannot fail");
    }
}

fn encode_input(bytes: &PtyBytes, data: &mut Vec<u8>) {
    let input = bytes.as_slice();
    // win32-input-mode の列を一度受け取った ConPTY は、途中で終わった列を続きが届くまで渡さない。
    // Esc と、列の始まりに見える Alt の組は、完結した列にする。Alt + Esc のイベントは ConPTY が
    // 捨てるので、同じ 2 バイトになる Ctrl + Alt + [ は、Esc を 2 回押した形で送る。
    if input.iter().all(|&byte| byte == 0x1b) {
        for &esc in input {
            key_press(esc, false, data);
        }
        return;
    }
    if let &[0x1b, ch @ (b'[' | b']' | b'O' | b'P' | b'X' | b'^' | b'_')] = input {
        return key_press(ch, true, data);
    }
    if matches!(bytes, PtyBytes::Inline { .. })
        && matches!(
            input,
            [27, b'[', .., b'u'] | [27, b'[', b'2', b'7', b';', .., b'~']
        )
    {
        debug_assert!(input.len() <= PtyBytes::INLINE);
        // VT 入力が無効だと ConPTY が未対応の CSI を消費する。先頭の ESC だけを
        // win32-input-mode の文字イベントにして、後続を CSI として解釈させない。
        data.extend_from_slice(ESC);
        data.extend_from_slice(&input[1..]);
    } else {
        data.extend_from_slice(input);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{Motion, MotionReport};
    use hayatty_pty::hub::Flush;
    use std::sync::mpsc;

    #[test]
    fn pty_failures_follow_the_display_language_and_keep_diagnostics() {
        use crate::language::Choice;
        for (choice, create, startup, terminal, directory) in [
            (
                Choice::English,
                "create the pseudoconsole",
                "Shell startup",
                "Terminal processing",
                "working directory",
            ),
            (
                Choice::Japanese,
                "疑似コンソール",
                "起動",
                "端末",
                "作業ディレクトリ",
            ),
        ] {
            choice.apply();
            let reason = |cause| error_message(&io::Error::other(cause));
            for (cause, expected) in [
                (PtyError::Create(0x8007_0005), create),
                (PtyError::StartupPanicked, startup),
                (PtyError::TerminalPanicked, terminal),
                (PtyError::DirectoryNul, directory),
            ] {
                let message = reason(cause);
                assert!(message.contains(expected), "{message}");
                if choice == Choice::English {
                    assert!(message.is_ascii(), "{message}");
                }
            }
            for cause in [
                PtyError::Create(0x8007_0005),
                PtyError::Resize(0x8007_0005),
                PtyError::Release(0x8007_0005),
            ] {
                assert!(reason(cause).contains("HRESULT 0x80070005"));
            }
            assert_eq!(
                error_message(&io::Error::other("external error")),
                "external error"
            );
        }
    }

    struct Tab {
        outbox: Outbox,
        wakes: Receiver<()>,
        now: Instant,
    }

    impl Tab {
        fn new(foreground: bool) -> Self {
            let (tx, wakes) = mpsc::channel();
            Self {
                outbox: Outbox {
                    mailbox: Arc::new(Mailbox::new(foreground)),
                    wake: Arc::new(move || tx.send(()).unwrap()),
                    wakes: Wakes::default(),
                },
                wakes,
                now: Instant::now(),
            }
        }

        fn read(&mut self, bytes: &[u8]) -> Flow {
            self.outbox.receive(bytes, self.now)
        }

        fn take(&self) -> Vec<u8> {
            let Some(Output::Data(bytes)) = self.outbox.mailbox.take().map(|taken| taken.event)
            else {
                panic!("output is missing")
            };
            bytes.as_slice().to_vec()
        }

        fn woken(&self) -> usize {
            self.wakes.try_iter().count()
        }
    }

    #[test]
    fn background_reads_wait_for_the_timer_and_arrive_as_one_piece() {
        let mut tab = Tab::new(false);
        for part in [b"\x1b[?2026h".as_slice(), b"step 1", b"\x1b[?2026l"] {
            let flow = tab.read(part);
            assert!(!flow.pause && flow.flush.is_some_and(|flush| flush.rest));
        }
        assert_eq!(tab.woken(), 0);
        assert_eq!(tab.take(), b"\x1b[?2026hstep 1\x1b[?2026l");
        // Output of a tab that has just been selected is shown at once.
        tab.read(b"old ");
        tab.outbox.mailbox.set_foreground(true);
        assert_eq!(tab.read(b"new"), Flow::default());
        assert_eq!((tab.woken(), tab.take()), (1, b"old new".to_vec()));
    }

    #[test]
    fn queries_and_the_end_wake_at_once() {
        let mut tab = Tab::new(false);
        tab.read(b"text");
        assert_eq!(tab.read(b"\x1b[6n"), Flow::default());
        assert_eq!((tab.woken(), tab.take()), (1, b"text\x1b[6n".to_vec()));
        tab.read(b"last words");
        tab.outbox.send(Output::End("Exit 0".into()));
        assert_eq!((tab.woken(), tab.take()), (1, b"last words".to_vec()));
        let end = tab.outbox.mailbox.take().unwrap();
        assert!(matches!(end.event, Output::End(_)) && !end.more);
    }

    #[test]
    fn a_full_mailbox_wakes_and_stops_reading() {
        for foreground in [true, false] {
            let mut tab = Tab::new(foreground);
            let read = vec![b'x'; 64 * 1024];
            let flow = loop {
                tab.woken();
                let flow = tab.read(&read);
                if flow.pause {
                    break flow;
                }
            };
            assert_eq!((flow.flush, tab.woken()), (None, 1));
        }
    }

    #[test]
    fn every_kind_of_wake_postpones_the_next_one() {
        let mut tab = Tab::new(true);
        let step = Duration::from_micros(400);
        let next = |tab: &mut Tab| tab.read(b"x").flush.map(|flush| flush.at);
        // The first read of a burst.
        assert_eq!(next(&mut tab), None);
        assert_eq!(next(&mut tab), Some(tab.now + step));
        // The end of a wait.
        tab.now += 2 * step;
        tab.outbox.flush(tab.now);
        assert_eq!(next(&mut tab), Some(tab.now + step));
        // A full mailbox.
        tab.now += step / 2;
        while !tab.read(&[b'x'; 64 * 1024]).pause {}
        while tab.outbox.mailbox.take().is_some() {}
        assert_eq!(next(&mut tab), Some(tab.now + step));
    }

    /// Rests after its first output until long after the test.
    struct Patient(mpsc::Sender<&'static str>);

    impl Client for Patient {
        fn started(&mut self, _: u32) {}
        fn output(&mut self, _: &[u8]) -> Flow {
            let _ = self.0.send("output");
            Flow {
                pause: false,
                flush: Some(Flush {
                    at: Instant::now() + Duration::from_secs(3600),
                    rest: true,
                }),
            }
        }
        fn next(&mut self, _: &mut Vec<u8>) -> Action {
            Action::Wait
        }
        fn answer(&mut self, _: bool) {}
        fn flush(&mut self) {
            let _ = self.0.send("flush");
        }
        fn end(self: Box<Self>, _: io::Result<Option<u32>>) {}
    }

    #[test]
    fn selecting_a_tab_ends_the_wait_of_its_output() {
        // Background tabs on the same thread are told together. Other tests must not end the wait.
        let hub = Hub::new().unwrap();
        let (tx, events) = mpsc::channel();
        let connect = || {
            let env = EnvPlan::product();
            let command = "cmd.exe /d /q /k";
            Connection::open(&SessionOptions::new(&Backend::Inbox, command, &env))
        };
        let console = Console {
            output: Arc::new(Mailbox::new(true)),
            more: Cell::new(false),
            answer: Cell::new(false),
            reflows: Arc::default(),
            handle: Some(hub.open(|_| Box::new(Patient(tx)), connect)),
        };
        let limit = Duration::from_secs(30);
        assert_eq!(events.recv_timeout(limit).unwrap(), "output");
        // Every drain passes on whether the tab is selected.
        for foreground in [true, false, false] {
            console.set_foreground(foreground);
        }
        assert!(events.recv_timeout(limit / 100).is_err());
        console.set_foreground(true);
        while events.recv_timeout(limit).unwrap() != "flush" {}
    }

    fn terminal(input: Vec<Input>, reflows: bool) -> Terminal {
        let failed = || Err(io::ErrorKind::NotFound.into());
        let client = |_| Box::new(Patient(mpsc::channel().0)) as Box<dyn Client>;
        let (tx, commands) = mpsc::channel();
        for input in input {
            tx.send(input).unwrap();
        }
        Terminal {
            commands,
            deferred: None,
            output: Tab::new(true).outbox,
            handle: hub().unwrap().open(client, failed),
            reflows: Arc::new(AtomicBool::new(reflows)),
            pid: 0,
            held: None,
            waiting: false,
            typed: false,
            #[cfg(feature = "measure-ui")]
            paused: None,
        }
    }

    #[test]
    fn a_console_that_rewraps_the_screen_itself_gets_every_size() {
        let sizes = [(80, 3), (128, 5), (100, 30)];
        for (reflows, expected) in [(false, &sizes[2..]), (true, &sizes[..])] {
            let input = sizes.map(|(w, h)| Input::Resize(w, h)).into();
            let mut terminal = terminal(input, reflows);
            let mut data = Vec::new();
            let mut told = Vec::new();
            while let Action::Resize(w, h) = terminal.next(&mut data) {
                told.push((w, h));
            }
            assert_eq!(told, expected);
        }
    }

    #[test]
    fn inline_replies_bypass_key_encoding_and_preserve_input_order() {
        let query = b"\x1b[?0u";
        let short = reply(PtyBytes::copy(query));
        assert!(matches!(short, Input::InlineReply { .. }));
        let key = Input::Write(PtyBytes::copy(query));
        let mut terminal = terminal(vec![short, key], false);
        let mut data = Vec::new();
        assert!(matches!(terminal.next(&mut data), Action::Write));
        assert_eq!(data, query);
        assert!(!terminal.typed);
        data.clear();
        assert!(matches!(terminal.next(&mut data), Action::Write));
        assert_eq!(data, [ESC, &query[1..]].concat());
        assert!(terminal.typed);
    }

    #[test]
    fn only_palette_and_program_replies_escape_the_opening_byte() {
        let input = b"\x1b[1;1R\x1b]4;1;rgb:ffff/7373/7f7f\x07\x1b]21;1=rgb:ff/73/7f\x1b\\\
                      \x1b]210;other\x07\x1b]7501;answer\x1b\\\x1b[?0u";
        let Input::Reply(encoded) = reply(PtyBytes::copy(input)) else {
            panic!()
        };
        let expected = [
            b"\x1b[1;1R".as_slice(),
            ESC,
            b"]4;1;rgb:ffff/7373/7f7f\x07",
            ESC,
            b"]21;1=rgb:ff/73/7f\x1b\\\x1b]210;other\x07",
            ESC,
            b"]7501;answer\x1b\\\x1b[?0u",
        ]
        .concat();
        assert_eq!(&*encoded, expected);
        let mut data = Vec::new();
        encode_input(&PtyBytes::copy(input), &mut data);
        assert_eq!(data, input);
    }

    #[test]
    fn keys_that_look_unfinished_are_sent_as_whole_key_events() {
        let encode = |input: &[u8]| {
            let mut data = Vec::new();
            encode_input(&PtyBytes::copy(input), &mut data);
            String::from_utf8(data).unwrap()
        };
        let escape = "\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_";
        assert_eq!(encode(b"\x1b"), escape);
        assert_eq!(encode(b"\x1b\x1b"), escape.repeat(2));
        for ch in *b"[]OPX^_" {
            let sent = encode(&[0x1b, ch]);
            let fields: Vec<Vec<u32>> = sent
                .split_terminator('_')
                .map(|event| {
                    let event = event.strip_prefix("\x1b[").unwrap();
                    event.split(';').map(|n| n.parse().unwrap()).collect()
                })
                .collect();
            // キーの番号は配列で変わる。0 だと、同梱版の ConPTY が Alt を落とす。
            assert_eq!(fields.len(), 2, "{sent:?}");
            for (event, down) in fields.iter().zip([1, 0]) {
                assert_ne!(event[0], 0, "{sent:?}");
                assert_eq!((event[2], event[3]), (ch.into(), down), "{sent:?}");
                assert_ne!(event[4] & LEFT_ALT_PRESSED, 0, "{sent:?}");
            }
        }
        // 1 文字で終わる組と、完結した列はそのまま送る。
        for input in [b"\x1bb".as_slice(), b"\x1b\x7f", b"\x1b[A", b"\x1bOA", b"["] {
            assert_eq!(encode(input).as_bytes(), input);
        }
    }

    #[test]
    fn motion_writes_preserve_pixel_reports_on_both_sides_of_a_reply() {
        let (tx, rx) = mpsc::channel();
        let shell = crate::shell::Shell::mock(tx, mpsc::channel().1);
        let send = |report| shell.send_motion(MotionReport::copy(report)).unwrap();
        let first = b"\x1b[<32;999;1000M";
        let last = b"\x1b[<32;1001;1000M";
        send(first);
        shell.send(reply(PtyBytes::copy(b"\x1b[1;1R"))).unwrap();
        send(b"\x1b[<32;1000;1000M");
        send(last);
        let mut terminal = terminal(rx.try_iter().collect(), false);
        let mut data = Vec::with_capacity(last.len());
        for expected in [first.as_slice(), b"\x1b[1;1R", last] {
            data.clear();
            assert!(matches!(terminal.next(&mut data), Action::Write));
            assert_eq!(data, expected);
            assert!(!terminal.typed);
        }
        assert!(matches!(terminal.next(&mut data), Action::Wait));
    }

    #[test]
    fn only_input_of_the_user_is_followed_by_an_echo() {
        let motion = Motion::default();
        motion.replace(MotionReport::copy(b"\x1b[<35;1;1M"));
        for (input, written, echo) in [
            (Input::Write(PtyBytes::copy(b"x")), b"x".as_slice(), true),
            (reply(PtyBytes::copy(b"\x1b[1;1R")), b"\x1b[1;1R", false),
            (reply(PtyBytes::copy(&[b'r'; 16])), &[b'r'; 16], false),
            (Input::Motion(motion), b"\x1b[<35;1;1M", false),
        ] {
            let mut terminal = terminal(vec![input], false);
            let mut data = Vec::new();
            assert!(matches!(terminal.next(&mut data), Action::Write));
            terminal.writing(0);
            assert_eq!(data, written);
            let now = Instant::now();
            terminal.output.wakes.woken(now);
            let delay = terminal.output.wakes.delay(b"x", true, now);
            assert_eq!(delay.is_none(), echo, "{written:?}");
        }
    }
}
