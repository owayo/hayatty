use std::{
    cell::Cell,
    ffi::OsString,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, SyncSender},
    },
};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

// Closing a tab never waits for its children on the UI thread. On final exit,
// include workers whose tabs have already disappeared from the layout.
struct Worker;
static ACTIVE: Mutex<usize> = Mutex::new(0);
static FINISHED: std::sync::Condvar = std::sync::Condvar::new();

impl Worker {
    fn start() -> Self {
        *ACTIVE.lock().unwrap() += 1;
        Self
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let mut n = ACTIVE.lock().unwrap();
        *n -= 1;
        if *n == 0 {
            FINISHED.notify_all();
        }
    }
}

pub fn wait_for_shutdown() {
    let start = std::time::Instant::now();
    let limit = std::time::Duration::from_secs(2);
    #[cfg(windows)]
    console::wait_for_shutdown(limit);
    let _result = FINISHED
        .wait_timeout_while(
            ACTIVE.lock().unwrap(),
            limit.saturating_sub(start.elapsed()),
            |n| *n != 0,
        )
        .unwrap();
}

#[cfg(windows)]
mod console;
#[cfg(target_os = "macos")]
mod directory;
#[cfg(target_os = "macos")]
pub(crate) use directory::local_hostname;
#[cfg(windows)]
pub(crate) use windows_directory::{can_start_in, local_hostname};
mod log;
pub(crate) use log::Control as ProcessControl;
#[cfg(all(test, target_os = "macos"))]
mod macos_tests;
mod mailbox;
#[cfg(windows)]
mod output_wake;
#[cfg(target_os = "macos")]
mod pty;
mod query;
#[cfg(windows)]
mod windows_directory;
#[cfg(windows)]
use console::{self as terminal, Console};
#[cfg(target_os = "macos")]
use pty::{self as terminal, Console};

pub use hayatty_vt::PtyBytes;

// ESC [ <, three digits, two semicolons, two u32 coordinates and M/m.
pub const REPORT_BYTES: usize = 3 + 3 + 2 + 2 * 10 + 1;

pub struct MotionReport {
    bytes: [u8; REPORT_BYTES],
    len: u8,
}

impl MotionReport {
    pub fn new(bytes: [u8; REPORT_BYTES], len: usize) -> Self {
        assert!(len <= REPORT_BYTES);
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    #[cfg(test)]
    pub fn copy(data: &[u8]) -> Self {
        let mut bytes = [0; REPORT_BYTES];
        bytes[..data.len()].copy_from_slice(data);
        Self::new(bytes, data.len())
    }
}

// キューの末尾がポインタの移動なら、未処理の位置を最新の報告で置き換える。
// 書き込みスレッドは値を取り出してロックを離した後にだけ PTY を呼ぶ。
#[derive(Clone, Default)]
pub struct Motion(Arc<Mutex<Option<MotionReport>>>);

impl Motion {
    pub fn take(&self) -> Option<MotionReport> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn replace(&self, report: MotionReport) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(report)
            .is_some()
    }
}

pub enum Input {
    Write(PtyBytes),
    /// An answer to a query, which the user did not type.
    #[cfg(windows)]
    Reply(Box<[u8]>),
    // Write と同じ大きさの列挙子をもう 1 つ作ると、キューの要素が 24 バイトを超える。
    #[cfg(windows)]
    InlineReply {
        len: u8,
        bytes: [u8; PtyBytes::INLINE],
    },
    #[cfg(windows)]
    Paste(Box<[u8]>),
    /// クリップボードの画像を読ませるキー。Claude Code に送るものと、ほかのアプリに送るもの。
    #[cfg(windows)]
    PasteImage(Box<[PtyBytes; 2]>),
    Motion(Motion),
    Resize(u16, u16),
}

// PTY への書き込み中にたまったリサイズだけをまとめる。次の操作が来るのは待たず、
// キーやマウスなどを先に取り出したら、現在のサイズを適用した直後にその操作を渡す。
fn latest_queued_size(
    mut size: (u16, u16),
    commands: &Receiver<Input>,
    deferred: &mut Option<Input>,
) -> (u16, u16) {
    debug_assert!(deferred.is_none());
    for command in commands.try_iter() {
        match command {
            Input::Resize(cols, rows) => size = (cols, rows),
            other => {
                *deferred = Some(other);
                break;
            }
        }
    }
    size
}

const OUTPUT_SLOTS: usize = 32;

pub enum Output {
    Data(PtyBytes),
    Directory(PathBuf),
    End(String),
    #[cfg(windows)]
    ReviewPaste(paste_mode::Review),
}
impl Output {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::Data(PtyBytes::copy(bytes))
    }
}

#[test]
fn small_packets_fit_the_existing_queues_and_preserve_arbitrary_bytes() {
    assert!(size_of::<Input>() <= 24);
    assert!(size_of::<Output>() <= 32);
    let data: Vec<u8> = (0..=255).rev().collect();
    for n in 0..=data.len() {
        let bytes = PtyBytes::copy(&data[..n]);
        assert_eq!(bytes.as_slice(), &data[..n]);
        assert_eq!(matches!(bytes, PtyBytes::Inline { .. }), n <= 15);
    }
}

#[test]
fn queued_sizes_do_not_cross_a_key_or_pointer_event() {
    let (tx, rx) = mpsc::channel();
    let mut deferred = None;
    // 次の入力がまだなければ、最初のサイズをすぐに返す。
    assert_eq!(latest_queued_size((80, 24), &rx, &mut deferred), (80, 24));
    assert!(deferred.is_none());
    for col in 81..=120 {
        tx.send(Input::Resize(col, 25)).unwrap();
    }
    tx.send(Input::Write(PtyBytes::copy(b"x"))).unwrap();
    tx.send(Input::Resize(90, 40)).unwrap();
    let motion = Motion::default();
    motion.replace(MotionReport::copy(b"move"));
    tx.send(Input::Motion(motion)).unwrap();
    tx.send(Input::Resize(110, 48)).unwrap();
    tx.send(Input::Resize(101, 42)).unwrap();
    drop(tx);
    assert_eq!(latest_queued_size((80, 25), &rx, &mut deferred), (120, 25));
    let Some(Input::Write(key)) = deferred.take() else {
        panic!()
    };
    assert_eq!(key.as_slice(), b"x");
    let Input::Resize(w, h) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(latest_queued_size((w, h), &rx, &mut deferred), (90, 40));
    let Some(Input::Motion(m)) = deferred.take() else {
        panic!()
    };
    assert_eq!(m.take().unwrap().as_slice(), b"move");
    let Input::Resize(w, h) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(latest_queued_size((w, h), &rx, &mut deferred), (101, 42));
    assert!(deferred.is_none());
}

#[test]
fn pending_motion_reuses_storage_without_reordering_other_input() {
    let (tx, rx) = mpsc::channel();
    let (_, output) = mpsc::channel();
    let shell = Shell::mock(tx, output);
    assert!(shell.motion.take().is_none());
    let send = |b| shell.send_motion(MotionReport::copy(&[b]));
    send(1).unwrap();
    let Input::Motion(first) = rx.try_recv().unwrap() else {
        panic!()
    };
    // The writer has dequeued the entry but has not taken the coordinates.
    send(2).unwrap();
    assert_eq!(first.take().unwrap().as_slice(), &[2]);
    assert!(rx.try_recv().is_err());
    // A new move arriving during write_all needs another notification.
    send(3).unwrap();
    shell.send(Input::Resize(80, 25)).unwrap();
    send(4).unwrap();
    let Input::Motion(second) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(Arc::ptr_eq(&first.0, &second.0));
    assert_eq!(second.take().unwrap().as_slice(), &[3]);
    assert!(matches!(rx.try_recv(), Ok(Input::Resize(80, 25))));
    let Input::Motion(third) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(!Arc::ptr_eq(&second.0, &third.0));
    assert_eq!(third.take().unwrap().as_slice(), &[4]);
    drop(rx);
    assert_eq!(send(5).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    assert!(shell.motion.take().is_none());
}

#[derive(Clone)]
pub struct Launch {
    pub name: String,
    pub explicit: bool,
    pub dir: PathBuf,
    pub(crate) reported_dir: Option<PathBuf>,
    command: PathBuf,
    log_args: Option<Vec<OsString>>,
    #[cfg(windows)]
    batch: Option<PathBuf>,
}

impl Launch {
    pub fn transient(&self) -> bool {
        #[cfg(windows)]
        if self.batch.is_some() {
            return true;
        }
        self.is_log()
    }

    pub fn is_log(&self) -> bool {
        self.log_args.is_some()
    }

    pub fn log(command: PathBuf, args: Vec<OsString>) -> io::Result<Self> {
        let name = command.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        #[cfg(windows)]
        if command
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
        {
            if !cfg!(test) {
                crate::preferences::init_language();
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr!(
                    "実行ファイルを指定してください。.bat と .cmd は --batch を使います。",
                    "Specify an executable. Use --batch for .bat or .cmd files."
                ),
            ));
        }
        Ok(Self {
            name: format!("Log · {}", name.to_string_lossy()),
            explicit: true,
            dir: std::env::current_dir()?,
            reported_dir: None,
            command,
            log_args: Some(args),
            #[cfg(windows)]
            batch: None,
        })
    }
    pub fn directory(path: PathBuf) -> io::Result<Self> {
        let dir = std::path::absolute(path)?;
        if !dir.is_dir() {
            if !cfg!(test) {
                crate::preferences::init_language();
            }
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                tr!(
                    "指定したフォルダを開けません。",
                    "Cannot open the specified folder."
                ),
            ));
        }
        Ok(Self {
            dir,
            explicit: true,
            ..Self::shell()
        })
    }
    pub fn shell() -> Self {
        #[cfg(windows)]
        let command = {
            let folder = |name: &str| {
                let path = std::env::var_os(name).map(PathBuf::from);
                path.filter(|path| path.is_absolute())
            };
            newest_powershell(folder("ProgramFiles"), folder("LOCALAPPDATA")).unwrap_or_else(|| {
                folder("SystemRoot")
                    .unwrap_or_default()
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
            })
        };
        #[cfg(target_os = "macos")]
        let command = std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|s| s.is_absolute() && s.is_file())
            .unwrap_or_else(|| "/bin/zsh".into());
        let mut dir = std::env::current_dir().unwrap_or_default();
        if let Some(home) = std::env::home_dir()
            && (dir.parent().is_none()
                || Some(dir.as_path())
                    == std::env::current_exe()
                        .ok()
                        .as_deref()
                        .and_then(|e| e.parent()))
        {
            dir = home;
        }
        #[cfg(windows)]
        let name = "PowerShell".to_owned();
        #[cfg(target_os = "macos")]
        let name = command
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Self {
            name,
            explicit: false,
            command,
            log_args: None,
            dir,
            reported_dir: None,
            #[cfg(windows)]
            batch: None,
        }
    }

    #[cfg(windows)]
    pub fn batch(path: PathBuf) -> io::Result<Self> {
        if !path.is_file()
            || !path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd")
            })
        {
            if !cfg!(test) {
                crate::preferences::init_language();
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr!(
                    "既存の .bat または .cmd ファイルを指定してください。",
                    "Specify an existing .bat or .cmd file."
                ),
            ));
        }
        let path = std::path::absolute(path)?;
        Ok(Self {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            explicit: true,
            dir: path.parent().unwrap().into(),
            command: PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                .join(r"System32\cmd.exe"),
            reported_dir: None,
            batch: Some(path),
            log_args: None,
        })
    }

    /// Start a program instead of the shell, in its own folder as `batch` does.
    #[cfg(all(target_os = "macos", feature = "measure-ui"))]
    pub fn program(path: PathBuf) -> io::Result<Self> {
        let command = std::path::absolute(path)?;
        let dir = command.parent().ok_or(io::ErrorKind::NotFound)?.into();
        Ok(Self {
            name: command
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            command,
            ..Self::directory(dir)?
        })
    }
}

#[derive(Clone)]
struct Sink {
    output: SyncSender<Output>,
    wake: Wake,
}
impl Sink {
    fn bytes(&self, bytes: &[u8]) -> bool {
        self.bytes_with(bytes, || (self.wake)())
    }

    fn bytes_with(&self, bytes: &[u8], notify: impl FnOnce()) -> bool {
        #[cfg(feature = "measure-ui")]
        if crate::measure::pipeline::active() {
            use crate::measure::pipeline;
            #[cfg(windows)]
            pipeline::record_read(bytes.len());
            if pipeline::is("discard") {
                return true;
            }
            pipeline::queued(bytes.len());
        }
        match self.output.try_send(Output::from_bytes(bytes)) {
            Ok(()) => {
                notify();
                true
            }
            Err(mpsc::TrySendError::Full(event)) => {
                // Wake before blocking, even if the last notification was deferred.
                (self.wake)();
                #[cfg(feature = "measure-ui")]
                let start = crate::measure::pipeline::active().then(std::time::Instant::now);
                let sent = self.send(event);
                #[cfg(feature = "measure-ui")]
                if let Some(start) = start {
                    crate::measure::pipeline::stalled(start);
                }
                sent
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }

    fn send(&self, event: Output) -> bool {
        if self.output.send(event).is_err() {
            return false;
        }
        (self.wake)();
        true
    }
}

enum Destination {
    Pty(Sender<Input>),
    Log(log::Control),
}

/// A live terminal already has a mailbox. Only logs and synthetic shells need a channel.
enum Source {
    Terminal(Console),
    Channel(Receiver<Output>),
}

pub struct Shell {
    input: Destination,
    motion: Cell<Option<Motion>>,
    output: Source,
}
impl Shell {
    fn with_console(input: Sender<Input>, console: Console) -> Self {
        Self {
            input: Destination::Pty(input),
            motion: Cell::new(None),
            output: Source::Terminal(console),
        }
    }

    fn console(&self) -> Option<&Console> {
        match &self.output {
            Source::Terminal(console) => Some(console),
            Source::Channel(_) => None,
        }
    }

    pub fn try_output(&self) -> Option<Output> {
        match &self.output {
            Source::Terminal(console) => console.take(),
            Source::Channel(output) => output.try_recv().ok(),
        }
    }

    /// Whether the last [`Self::try_output`] left something behind. `None` if only another try
    /// can tell.
    pub fn has_more(&self) -> Option<bool> {
        #[cfg(windows)]
        if let Some(console) = self.console() {
            return Some(console.has_more());
        }
        // On macOS, new output wakes the UI only after a try has found nothing (ADR-81).
        None
    }

    /// Whether the last [`Self::try_output`] may contain the answer to the last input. All of it
    /// can have arrived before that input was written.
    pub fn may_answer(&self) -> bool {
        #[cfg(windows)]
        if let Some(console) = self.console() {
            return console.may_answer();
        }
        true
    }

    /// Whether the other side wraps the visible rows again after a new size and sends them all.
    pub fn reflows(&self) -> bool {
        #[cfg(windows)]
        return self.console().is_some_and(Console::reflows);
        #[cfg(not(windows))]
        false
    }

    /// Output of the selected tab is shown at once. Other tabs share fewer wakes.
    pub fn set_foreground(&self, foreground: bool) {
        if let Some(console) = self.console() {
            console.set_foreground(foreground);
        }
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub fn recv_output(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Output, mpsc::RecvTimeoutError> {
        match &self.output {
            Source::Terminal(console) => {
                console.wait(timeout).ok_or(mpsc::RecvTimeoutError::Timeout)
            }
            Source::Channel(output) => output.recv_timeout(timeout),
        }
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub fn mock(input: Sender<Input>, output: Receiver<Output>) -> Self {
        Self {
            input: Destination::Pty(input),
            motion: Cell::new(None),
            output: Source::Channel(output),
        }
    }

    #[cfg(windows)]
    pub fn is_conpty(&self) -> bool {
        self.console().is_some()
    }

    pub fn is_log(&self) -> bool {
        matches!(self.input, Destination::Log(_))
    }

    pub fn cancel_log(&self) {
        if let Destination::Log(control) = &self.input {
            control.cancel();
        }
    }

    pub fn send_reply(&self, bytes: PtyBytes) {
        // Keep synthetic shells and user input (including pasted escape
        // sequences) byte-for-byte intact.
        #[cfg(windows)]
        if self.is_conpty() {
            let _ = self.send(console::reply(bytes));
            return;
        }
        let _ = self.send(Input::Write(bytes));
    }

    pub fn send(&self, command: Input) -> io::Result<()> {
        // キー、ボタン、リサイズ、端末の応答をまたいで前の位置を上書きしない。
        self.motion.take();
        self.enqueue(command)
    }

    pub fn send_motion(&self, report: MotionReport) -> io::Result<()> {
        let motion = self.motion.take().unwrap_or_default();
        if !motion.replace(report) {
            self.enqueue(Input::Motion(motion.clone()))?;
        }
        self.motion.set(Some(motion));
        Ok(())
    }

    pub fn discard_motion(&self) {
        if let Some(motion) = self.motion.take() {
            motion.take();
        }
    }

    fn enqueue(&self, command: Input) -> io::Result<()> {
        let Destination::Pty(input) = &self.input else {
            // Automation must not report that it sent input to a read-only log.
            return Err(io::ErrorKind::Unsupported.into());
        };
        // Before the I/O thread can write it.
        #[cfg(windows)]
        if let Some(console) = self.console()
            && matches!(
                command,
                Input::Write(_) | Input::Paste(_) | Input::PasteImage(_)
            )
        {
            console.sent();
        }
        input.send(command).map_err(|_| io::ErrorKind::BrokenPipe)?;
        if let Some(console) = self.console() {
            console.notify();
        }
        Ok(())
    }

    pub fn open(mut launch: Launch, cols: u16, rows: u16, wake: Wake) -> Self {
        if let Some(args) = launch.log_args.take() {
            return log::open(launch.command, args, launch.dir, wake);
        }
        let (input, commands) = mpsc::channel();
        #[cfg(feature = "measure-ui")]
        if crate::measure::synthetic() {
            let (tx, output) = mpsc::sync_channel(OUTPUT_SLOTS);
            let sink = Sink { output: tx, wake };
            std::thread::spawn(move || crate::measure::echo(commands, |event| sink.send(event)));
            return Self::mock(input, output);
        }
        Self::with_console(input, terminal::open(launch, cols, rows, commands, wake))
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // 端末の子プロセスの後始末は、Console を捨てるときに頼む。
        self.cancel_log();
    }
}

#[test]
fn shell_keeps_room_for_only_one_output_source() {
    // The old layout retained the receiver of an unused channel in every live tab.
    type Both = (
        Destination,
        Cell<Option<Motion>>,
        Option<Console>,
        Receiver<Output>,
    );
    assert!(size_of::<Shell>() < size_of::<Both>());
}

#[test]
fn queued_output_delivers_the_last_bytes_and_exit_before_disconnect() {
    use std::time::Duration;
    let (tx, rx) = mpsc::channel();
    let shell = Shell::mock(mpsc::channel().0, rx);
    assert!(shell.console().is_none());
    assert!(shell.try_output().is_none());
    tx.send(Output::from_bytes(b"tail")).unwrap();
    tx.send(Output::End("Exit 0".into())).unwrap();
    drop(tx);
    assert!(matches!(shell.try_output(), Some(Output::Data(bytes)) if bytes.as_slice() == b"tail"));
    assert!(
        matches!(shell.recv_output(Duration::ZERO), Ok(Output::End(status)) if status == "Exit 0")
    );
    assert!(matches!(
        shell.recv_output(Duration::ZERO),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
}

#[test]
fn a_full_queue_wakes_before_blocking_and_disconnect_releases_the_reader() {
    use std::time::Duration;
    let (output, data) = mpsc::sync_channel(1);
    let (tx, wakes) = mpsc::channel();
    let sink = Sink {
        output,
        wake: Arc::new(move || tx.send(()).unwrap()),
    };
    assert!(sink.bytes_with(b"first", || {}));
    let reader = std::thread::spawn(move || sink.bytes(b"second"));
    wakes.recv_timeout(Duration::from_secs(2)).unwrap();
    let Output::Data(first) = data.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(first.as_slice(), b"first");
    assert!(reader.join().unwrap());
    wakes.recv_timeout(Duration::from_secs(2)).unwrap();
    let Output::Data(second) = data.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(second.as_slice(), b"second");

    let (output, data) = mpsc::sync_channel(1);
    let (tx, wakes) = mpsc::channel();
    let sink = Sink {
        output,
        wake: Arc::new(move || tx.send(()).unwrap()),
    };
    assert!(sink.bytes_with(b"full", || {}));
    let reader = std::thread::spawn(move || sink.bytes(b"last"));
    wakes.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(data);
    assert!(!reader.join().unwrap());
}

#[cfg(all(windows, test))]
pub(crate) mod conpty_tests;
#[cfg(all(windows, test))]
mod powershell_tests;

#[cfg(windows)]
pub mod paste_mode;

/// PowerShell 7 from the MSI package, or else the alias of the MSIX package, which winget and Microsoft
/// Store install. Only these two places are trusted. A search of PATH could find another program.
#[cfg(windows)]
fn newest_powershell(
    program_files: Option<PathBuf>,
    local_data: Option<PathBuf>,
) -> Option<PathBuf> {
    let msi = program_files.map(|root| root.join(r"PowerShell\7\pwsh.exe"));
    let alias = local_data.map(|root| {
        root.join(r"Microsoft\WindowsApps\Microsoft.PowerShell_8wekyb3d8bbwe\pwsh.exe")
    });
    [msi, alias]
        .into_iter()
        .flatten()
        .find(|path| path.is_file())
}

#[cfg(windows)]
fn conpty_backend(bundled: bool) -> hayatty_pty::Backend {
    use hayatty_pty::{Backend, BundledFiles, pinned_bundle};
    // Hashing both files takes several milliseconds. Keep the verified files open,
    // which also stops them from changing, and skip the hash for later shells.
    static VERIFIED: Mutex<Option<BundledFiles>> = Mutex::new(None);
    if !bundled {
        return Backend::Inbox;
    }
    let mut verified = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    if verified.is_none()
        && let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        *verified = pinned_bundle(&dir.join("ConPTY")).ok();
    }
    verified.clone().map_or(Backend::Inbox, Backend::Bundled)
}

#[cfg(target_os = "macos")]
fn set_terminal_environment(cmd: &mut std::process::Command) {
    // Windows と同様、起動元の色指定は新しい端末に持ち込まない。
    // シェルの起動ファイルや個々のコマンドでは改めて指定できる。
    cmd.env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "hayatty")
        .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"))
        .env("COLORTERM", "truecolor")
        .env_remove("NO_COLOR")
        .env_remove("FORCE_COLOR");
}

#[cfg(target_os = "macos")]
fn set_shell_lang(vars: &mut std::collections::BTreeMap<OsString, OsString>) {
    if vars
        .get(std::ffi::OsStr::new("LANG"))
        .is_some_and(|s| !s.is_empty())
    {
        return;
    }

    // Finder and Dock launches may have no LANG. Read the OS locale once on the
    // shell launch thread, independently of Hayatty's display language.
    static LANG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        objc2::rc::autoreleasepool(|_| {
            let locale = objc2_foundation::NSLocale::currentLocale();
            let region = locale.regionCode().map(|code| code.to_string());
            shell_locale(&locale.languageCode().to_string(), region.as_deref())
        })
    });
    vars.insert("LANG".into(), LANG.as_str().into());
}

#[cfg(target_os = "macos")]
fn shell_locale(language: &str, region: Option<&str>) -> String {
    // macOS allows language/region combinations for which libc has no locale.
    if let Some(region) = region
        && let Ok(name) = std::ffi::CString::new(format!("{language}_{region}.UTF-8"))
    {
        // SAFETY: name is NUL-terminated. A null base creates a private locale
        // without changing the current thread or process locale.
        let locale =
            unsafe { libc::newlocale(libc::LC_ALL_MASK, name.as_ptr(), std::ptr::null_mut()) };
        if !locale.is_null() {
            // SAFETY: the private locale was created above and has no other users.
            unsafe { libc::freelocale(locale) };
            return name.into_string().unwrap();
        }
    }
    "en_US.UTF-8".into()
}

#[cfg(all(test, windows))]
impl Shell {
    /// A console without a process. The function adds what the I/O thread would.
    pub fn mock_console() -> (Self, impl Fn(Output)) {
        let (console, add) = console::Console::mock();
        (Self::with_console(mpsc::channel().0, console), add)
    }

    /// The I/O thread writes one input to the mock console.
    pub fn mock_writing(&self) {
        self.console().unwrap().writing();
    }

    /// Run a command in a console of its own, on the I/O thread that tabs use.
    fn command(
        backend: &hayatty_pty::Backend,
        command: String,
        vars: &[(&str, String)],
        cols: u16,
        wake: Wake,
    ) -> Self {
        use hayatty_pty::{EnvPlan, SessionOptions, hub::Connection};
        let backend = backend.clone();
        let mut env = EnvPlan::product();
        env.set
            .extend(vars.iter().map(|(k, v)| (k.to_string(), v.clone())));
        let (input, commands) = mpsc::channel();
        let console = console::start(commands, wake, move |_| {
            let mut options = SessionOptions::new(&backend, &command, &env);
            options.cols = cols;
            Connection::open(&options)
        });
        Self::with_console(input, console)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Many shells start at once here, and a busy machine takes seconds to start one.
    const LIMIT: Duration = Duration::from_secs(30);

    #[test]
    fn a_tab_that_stops_taking_output_resumes_in_order() {
        for backend in conpty_tests::backends() {
            stop_and_resume(&backend);
        }
    }

    fn stop_and_resume(backend: &hayatty_pty::Backend) {
        const LAST: usize = 12_000;
        let text = "0123456789".repeat(6);
        let command =
            format!("cmd.exe /d /q /c for /l %i in (1,1,{LAST}) do @echo [line %i] {text}");
        let (tx, wakes) = mpsc::channel();
        let shell = Shell::command(
            backend,
            command,
            &[],
            80,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        );
        wakes.recv_timeout(Duration::from_secs(20)).unwrap();
        if matches!(backend, hayatty_pty::Backend::Bundled(_)) {
            // Let the mailbox fill up. The program then blocks until the tab catches up.
            let start = std::time::Instant::now();
            while !shell.console().unwrap().stopped() {
                assert!(start.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // The system ConPTY sends only what is visible, which is too little to fill it.
        std::thread::sleep(Duration::from_millis(300));
        let mut raw = Vec::new();
        let status = loop {
            match shell.recv_output(LIMIT).unwrap() {
                Output::Data(bytes) => raw.extend_from_slice(bytes.as_slice()),
                Output::End(status) => break status,
                Output::ReviewPaste(_) => panic!("unexpected paste"),
                Output::Directory(_) => panic!("unexpected inherited directory"),
            }
        };
        assert_eq!(status, "Exit 0");
        let text = String::from_utf8_lossy(&raw);
        let mut previous = 0;
        for part in text.split("[line ").skip(1) {
            if let Some((n, _)) = part.split_once(']')
                && let Ok(n) = n.parse::<usize>()
            {
                assert!(n > previous, "{n} after {previous}");
                previous = n;
            }
        }
        assert_eq!(previous, LAST);
    }

    #[test]
    fn the_msi_package_of_powershell_comes_before_the_msix_package() {
        let root = std::env::temp_dir().join(format!("hayatty-pwsh-{}", std::process::id()));
        let (files, data) = (root.join("files"), root.join("data"));
        let find = || newest_powershell(Some(files.clone()), Some(data.clone()));
        assert_eq!(find(), None);
        assert_eq!(newest_powershell(None, None), None);
        for path in [
            data.join(r"Microsoft\WindowsApps\Microsoft.PowerShell_8wekyb3d8bbwe\pwsh.exe"),
            files.join(r"PowerShell\7\pwsh.exe"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            assert_eq!(find(), Some(path));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_bundled_files_fall_back_to_the_system_conpty() {
        // The test executable has no ConPTY folder next to it.
        for bundled in [true, false, true] {
            assert!(matches!(
                conpty_backend(bundled),
                hayatty_pty::Backend::Inbox
            ));
        }
    }

    #[test]
    fn only_direct_powershell_launches_using_bundled_conpty_offer_image_support() {
        let script = concat!(
            r#"
            $ErrorActionPreference='Stop'
            function global:prompt { 'test> ' }
            function global:PSConsoleHostReadLine { $global:Example }
            "#,
            include_str!("integration.ps1"),
            r#"
            function Check-Line([string]$line, [string]$expected) {
                $global:Example=$line
                $received=PSConsoleHostReadLine
                if ($received -cne $line) {throw 'editor changed line'}
                if ("$env:CLAUDE_CODE_FORCE_TERMINAL_IMAGES$env:CLAUDE_CODE_IMAGE_THUMBNAILS" -cne $expected) {
                    throw "unexpected environment for $line"
                }
                $null=prompt
                if ($env:CLAUDE_CODE_IMAGE_THUMBNAILS) {throw 'leaked option'}
            }
            $global:HayattyKittyGraphics=$false
            Check-Line 'claude' ''
            $global:HayattyKittyGraphics=$true
            foreach ($line in 'claude', ' CLAUDE.exe --continue', 'claude --resume "a b"') {
                Check-Line $line '11'
            }
            foreach ($line in 'echo claude','ssh host claude','claudette','claude | cat','claude; echo x','claude $(whoami)','claude "incomplete') {
                Check-Line $line ''
            }
            $env:TMUX='yes'
            Check-Line 'claude' ''
            Remove-Item -LiteralPath env:TMUX
            $env:CLAUDE_CODE_FORCE_TERMINAL_IMAGES='0'
            Check-Line 'claude' '01'
            Check-Line 'echo' '0'
            "#,
        );
        let output = std::process::Command::new(Launch::shell().command)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .env_remove("CLAUDE_CODE_FORCE_TERMINAL_IMAGES")
            .env_remove("CLAUDE_CODE_IMAGE_THUMBNAILS")
            .env_remove("TMUX")
            .env_remove("STY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn powershell_accepts_predictions_by_step_or_in_full() {
        for backend in conpty_tests::backends() {
            accept_predictions(&backend);
        }
    }

    fn accept_predictions(backend: &hayatty_pty::Backend) {
        use hayatty_pty::command_line;
        let exe = Launch::shell().command;
        let script = concat!(
            r#"
            Import-Module PSReadLine
            if (![Microsoft.PowerShell.PSConsoleReadLine].GetMethod('AcceptSuggestion')) {
                [Console]::WriteLine('NO_PREDICTIONS')
                exit
            }
            Set-PSReadLineOption -HistorySaveStyle SaveNothing -PredictionSource History
            Set-PSReadLineKeyHandler -Chord Ctrl+p -ScriptBlock {
                [Microsoft.PowerShell.PSConsoleReadLine]::RevertLine()
                [Microsoft.PowerShell.PSConsoleReadLine]::ClearHistory()
                [Microsoft.PowerShell.PSConsoleReadLine]::AddToHistory('echo hayatty42 C:\my\src\file "two words" end')
                [Console]::WriteLine("READY[$((Get-PSReadLineOption).PredictionSource)]")
            }
            function prompt { 'test> ' }
            Set-PSReadLineKeyHandler -Chord Ctrl+g -ScriptBlock {
                $line = $null
                $pos = 0
                [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line,[ref]$pos)
                [Console]::WriteLine("BUF[$line]@$pos!")
            }
            "#,
            include_str!("integration.ps1")
        );
        let command = command_line(&[
            &exe.to_string_lossy(),
            "-NoProfile",
            "-NoLogo",
            "-NoExit",
            "-Command",
            script,
        ]);
        let shell = Shell::command(backend, command, &[], 140, Arc::new(|| {}));
        let write = |bytes: &[u8]| {
            shell
                .send(Input::Write(PtyBytes::Owned(bytes.to_vec())))
                .unwrap();
        };
        let wait_for = |needle: &str| {
            let mut raw = Vec::new();
            while let Ok(Output::Data(bytes)) = shell.recv_output(LIMIT) {
                raw.extend_from_slice(bytes.as_slice());
                let text = String::from_utf8_lossy(&raw);
                if text.contains("NO_PREDICTIONS") {
                    return false;
                }
                if text.contains(needle) {
                    return true;
                }
            }
            panic!("missing {needle:?} in {:?}", String::from_utf8_lossy(&raw))
        };
        if !wait_for("133;B") {
            return;
        }
        let reset = || {
            write(b"\x10");
            assert!(wait_for("READY[History]"));
        };
        let check = |key: &[u8], line: &str, cursor: usize| {
            write(key);
            write(b"\x07");
            assert!(wait_for(&format!("BUF[{line}]@{cursor}!")));
        };
        reset();
        write(b"echo haya");
        assert!(wait_for("two words"));
        check(b"\x1b[C", "echo hayatty42", 14);
        check(b"\x1b[C", r"echo hayatty42 C:\", 18);
        check(b"\x1b[C", r"echo hayatty42 C:\my\", 21);
        check(b"\x1b[C", r"echo hayatty42 C:\my\src\", 25);
        check(b"\x1b[C", r"echo hayatty42 C:\my\src\file", 29);
        check(
            b"\x1b[C",
            r#"echo hayatty42 C:\my\src\file "two words""#,
            41,
        );
        let full = r#"echo hayatty42 C:\my\src\file "two words" end"#;
        check(b"\t", full, full.len());
        check(b"\x1b[D\x1b[D\x1b[C", full, full.len() - 1);
        check(b"\x1b[C", full, full.len());
        check(b"\x1b[C", full, full.len());
        reset();
        write(b"echo haya");
        assert!(wait_for("two words"));
        check(b"\t", full, full.len());
        reset();
        check(b"Get-ChildIte\t", "Get-ChildItem", 13);
    }

    fn powershell_commands(script: &str) -> impl Iterator<Item = std::process::Command> {
        let inbox = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut shells = vec![inbox, Launch::shell().command];
        shells.dedup();
        shells.into_iter().map(move |exe| {
            let mut command = std::process::Command::new(exe);
            command.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]);
            command
        })
    }

    #[test]
    fn powershell_prompt_sees_the_previous_command_status() {
        let script = concat!(
            r#"
            $ErrorActionPreference='Stop'
            function global:prompt {
                if ($?) { Write-Host -NoNewline 'ok' } else { Write-Host -NoNewline 'fail' }
                "[$LASTEXITCODE/$($Error.Count)]> "
            }
            "#,
            include_str!("integration.ps1"),
            r#"
            $Error.Clear()
            cmd.exe /d /c 'exit 7'
            $result = prompt
            [Console]::Write($result)
            cmd.exe /d /c 'exit 0'
            $result = prompt
            [Console]::Write($result)
            Write-Error 'synthetic failure' -ErrorAction SilentlyContinue
            $result = prompt
            [Console]::Write($result)
            if ($LASTEXITCODE -ne 0 -or $Error.Count -ne 1 -or $Error[0].Exception.Message -ne 'synthetic failure') {
                throw 'prompt changed the exit code or error history'
            }
            "#,
        );
        for mut command in powershell_commands(script) {
            let output = command.output().unwrap();
            let exe = command.get_program();
            assert!(
                output.status.success() && output.stderr.is_empty(),
                "{exe:?}: {output:?}"
            );
            let text = String::from_utf8(output.stdout).unwrap();
            let mut marks = text.split('\x07');
            for (code, prompt) in [(7, "fail[7/0]> "), (0, "ok[0/0]> "), (1, "fail[0/1]> ")] {
                assert_eq!(marks.next().unwrap(), format!("\x1b]133;D;{code}"));
                assert!(marks.next().unwrap().starts_with("\x1b]133;A;cwd-uri="));
                assert_eq!(marks.next().unwrap(), format!("{prompt}\x1b]133;B"));
            }
            assert!(marks.eq([""]), "{exe:?}: {text:?}");
        }
    }

    #[test]
    fn powershell_sends_each_command_with_its_mark() {
        use crate::blocks::{Part, extract};
        let lines = [
            "echo hello",
            "echo \"日本語 100%; a+b\"",
            "foreach ($i in 1, 2) {\n    \"$i 番目\"\n}",
        ];
        let script = concat!(
            r#"
            $ErrorActionPreference='Stop'
            function global:PSConsoleHostReadLine { $global:Example }
            "#,
            include_str!("integration.ps1"),
            r#"
            foreach ($i in 0..2) {
                $global:Example=[Environment]::GetEnvironmentVariable("HAYATTY_TEST_LINE$i")
                if ((PSConsoleHostReadLine) -cne $global:Example) {throw 'editor changed line'}
            }
            # Too long as it is, too long once encoded, and half of a surrogate pair.
            foreach ($line in ('x' * 5000), ([string][char]0x3042 * 500), [string][char]0xd83c) {
                $global:Example=$line
                $null=PSConsoleHostReadLine
            }
            "#,
        );
        for mut command in powershell_commands(script) {
            let output = command
                .envs((0..).map(|i| format!("HAYATTY_TEST_LINE{i}")).zip(lines))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let marks: Vec<_> = output.stdout.split_inclusive(|&b| b == 7).collect();
            assert_eq!(marks.len(), 6);
            for (line, mark) in lines.iter().zip(&marks) {
                assert!(mark.is_ascii(), "{line}");
                let mut term = hayatty_vt::Terminal::new(60, 8, Default::default());
                // A theme draws its right prompt first. PSReadLine marks continued lines.
                let typed = line.replace('\n', "\r\n>> ");
                let screen = format!("\x1b7\x1b[50G12:34\x1b8> \x1b]133;B\x07{typed}\r\n");
                term.feed(b"\x1b]133;A\x07");
                term.feed(screen.as_bytes());
                term.feed(mark);
                let block = term.commands()[0].clone();
                assert_eq!(extract(&mut term, &block, Part::Command), *line);
            }
            assert_eq!(marks[3..5], [b"\x1b]133;C\x07"; 2]);
            assert!(marks[5].starts_with(b"\x1b]133;C"));
        }
    }

    #[test]
    fn a_command_typed_in_powershell_is_copied_without_its_prompts() {
        for backend in conpty_tests::backends() {
            copy_continued_command(&backend);
        }
    }

    fn copy_continued_command(backend: &hayatty_pty::Backend) {
        use crate::blocks::{Part, extract};
        use hayatty_pty::command_line;
        let script = concat!(
            r#"
            [Console]::OutputEncoding=[Text.Encoding]::UTF8
            Import-Module PSReadLine
            Set-PSReadLineOption -HistorySaveStyle SaveNothing
            # Draw a right prompt the way themes do.
            function prompt { "$([char]27)7$([char]27)[50G12:34$([char]27)8test> " }
            "#,
            include_str!("integration.ps1")
        );
        let exe = Launch::shell().command;
        let command = command_line(&[
            &exe.to_string_lossy(),
            "-NoProfile",
            "-NoLogo",
            "-NoExit",
            "-Command",
            script,
        ]);
        let shell = Shell::command(backend, command, &[], 60, Arc::new(|| {}));
        let mut term = hayatty_vt::Terminal::new(60, 40, Default::default());
        let mut read_until = |mark: &str| {
            let mut raw = Vec::new();
            while !String::from_utf8_lossy(&raw).contains(mark) {
                let Ok(Output::Data(bytes)) = shell.recv_output(Duration::from_secs(10)) else {
                    panic!("missing {mark:?} in {:?}", String::from_utf8_lossy(&raw));
                };
                raw.extend_from_slice(bytes.as_slice());
                term.feed(bytes.as_slice());
            }
        };
        read_until("133;B");
        let mut run = |lines: &[&str]| {
            for (i, line) in lines.iter().enumerate() {
                let line = PtyBytes::Owned(format!("{line}\r").into());
                shell.send(Input::Write(line)).unwrap();
                read_until(if i + 1 < lines.len() { ">> " } else { "133;D" });
            }
        };
        run(&["if (1) {", "  '日本語 100%'", "}"]);
        // Typed as far as the middle of the right prompt.
        let long = format!("'{}'", "x".repeat(44));
        run(&[&long]);

        let [first, second] = [0, 1].map(|i| {
            let block = term.commands()[i].clone();
            [
                term.extract_text(block.input, block.output),
                extract(&mut term, &block, Part::Command),
                extract(&mut term, &block, Part::Both),
            ]
        });
        assert!(
            first[0].contains(" 12:34\n>>   '日本語 100%'\n>> }"),
            "{first:?}"
        );
        assert_eq!(first[1], "if (1) {\n  '日本語 100%'\n}");
        assert_eq!(first[2], format!("{}\n日本語 100%", first[1]));
        assert!(second[0].starts_with(&format!("{long}34")), "{second:?}");
        assert_eq!(second[1], long);
    }

    #[test]
    fn powershell_records_a_command_whose_prompt_is_drawn_again() {
        for backend in conpty_tests::backends() {
            shorten_prompts(&backend, &Launch::shell().command);
        }
    }

    #[test]
    fn windows_powershell_records_a_command_whose_prompt_is_drawn_again() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let exe = windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        for backend in conpty_tests::backends() {
            shorten_prompts(&backend, &exe);
        }
    }

    // Themes replace the prompt of the line being run with a short one, drawn in the same place.
    fn shorten_prompts(backend: &hayatty_pty::Backend, exe: &std::path::Path) {
        use crate::blocks::{Part, extract};
        use hayatty_pty::command_line;
        use hayatty_vt::Terminal;
        fn drawn(raw: &str, _: &Terminal) -> bool {
            raw.contains("133;B")
        }
        fn ran(raw: &str, _: &Terminal) -> bool {
            raw.split_once("133;C")
                .is_some_and(|(_, raw)| raw.contains("133;B"))
        }
        fn shows(term: &Terminal, text: &str) -> bool {
            (0..term.rows()).any(|row| term.row_text(row).contains(text))
        }
        let script = concat!(
            r#"
            [Console]::OutputEncoding=[Text.Encoding]::UTF8
            Import-Module PSReadLine
            Set-PSReadLineOption -HistorySaveStyle SaveNothing
            $global:Lines=1
            function f { '日本語' }
            function prompt {
                if ($global:Short) { $global:Short=$false; '> ' }
                elseif ($global:Lines -eq 1) { 'C:\project main PS> ' }
                else { "C:\project main`nPS> " }
            }
            Set-PSReadLineKeyHandler -Key Enter -ScriptBlock {
                $editor=[Microsoft.PowerShell.PSConsoleReadLine]
                $errors=$null
                $editor::GetBufferState([ref]$null, [ref]$null, [ref]$errors, [ref]$null)
                if (!$errors.Count) { $global:Short=$true; $editor::InvokePrompt() }
                $editor::AcceptLine()
            }
            "#,
            include_str!("integration.ps1")
        );
        let command = command_line(&[
            &exe.to_string_lossy(),
            "-NoProfile",
            "-NoLogo",
            "-NoExit",
            "-Command",
            script,
        ]);
        let shell = Shell::command(backend, command, &[], 60, Arc::new(|| {}));
        let mut term = Terminal::new(60, 40, Default::default());
        // Type the keys and wait for what the shell writes and shows.
        let mut send = |keys: &str, done: &dyn Fn(&str, &Terminal) -> bool| {
            let input = PtyBytes::copy(keys.as_bytes());
            shell.send(Input::Write(input)).unwrap();
            let mut raw = Vec::new();
            loop {
                let text = String::from_utf8_lossy(&raw);
                if done(&text, &term) {
                    break;
                }
                let Ok(Output::Data(bytes)) = shell.recv_output(LIMIT) else {
                    panic!("no more output after {keys:?} and {text:?}");
                };
                raw.extend_from_slice(bytes.as_slice());
                term.feed(bytes.as_slice());
            }
            let block = term.commands().back()?.clone();
            let parts = [Part::Prompt, Part::Command, Part::Output];
            let [prompt, command, output] = parts.map(|part| extract(&mut term, &block, part));
            Some((block, prompt, command, output))
        };
        send("", &drawn);
        for lines in [1, 2] {
            let context = format!("{} {} {lines}", backend.name(), exe.display());
            for (typed, output, status) in [
                ("echo hello", "hello", 0),
                ("echo 'longer than the prompt'", "longer than the prompt", 0),
                ("cmd /c exit 3", "", 3),
            ] {
                let (block, prompt, command, shown) = send(&format!("{typed}\r"), &ran).unwrap();
                assert_eq!((&*prompt, &*command), ("> ", typed), "{context}");
                assert_eq!(shown, output, "{context}");
                assert_eq!(block.status, Some(status), "{context}");
            }
            // PSReadLine erases text by writing blanks over it, here on the next row too.
            let long = format!("echo {}end", "long ".repeat(12));
            for (keys, typed, output) in [
                ("echo short\r", "echo short", "short"),
                ("if (1) {\rf\r}\r", "if (1) {\nf\n}", "日本語"),
            ] {
                send(&long, &|_, term| shows(term, "long end"));
                send("\x1b", &|_, term| !shows(term, "long end"));
                let (block, prompt, command, shown) = send(keys, &ran).unwrap();
                assert_eq!((&*prompt, &*command), ("> ", typed), "{context}");
                assert_eq!((&*shown, block.status), (output, Some(0)), "{context}");
            }
            // Ctrl+L moves the previous output into scrollback. The top of
            // the screen is no longer the first logical line of the terminal.
            let top = std::cell::Cell::new(None);
            let (_, _, previous, output) = send("\x0c", &|raw, term| {
                top.set(Some(term.text_pos_of(0, 0)));
                drawn(raw, term)
            })
            .expect("the previous command is still in scrollback");
            assert_eq!(&*previous, "if (1) {\nf\n}", "{context}");
            assert_eq!(&*output, "日本語", "{context}");
            let (block, prompt, command, _) = send("echo top\r", &ran).unwrap();
            assert_eq!((&*prompt, &*command), ("> ", "echo top"), "{context}");
            assert_eq!(Some(block.prompt), top.get(), "{context}");
            if lines == 1 {
                let two = "$global:Lines=2; Set-PSReadLineOption -ExtraPromptLineCount 1\r";
                send(two, &ran);
            }
        }
    }

    #[test]
    fn interactive_shell_marks_commands() {
        let exe = Launch::shell().command;
        let script = concat!(
            "Import-Module PSReadLine -ErrorAction Stop\n",
            "Set-PSReadLineOption -HistorySaveStyle SaveNothing -ErrorAction Stop\n",
            include_str!("integration.ps1")
        );
        let command = hayatty_pty::command_line(&[
            &exe.to_string_lossy(),
            "-NoProfile",
            "-NoLogo",
            "-NoExit",
            "-Command",
            script,
        ]);
        let shell = Shell::command(&conpty_backend(true), command, &[], 100, Arc::new(|| {}));
        let mut raw = Vec::new();
        let mut sent = false;
        while let Ok(Output::Data(bytes)) = shell.recv_output(LIMIT) {
            raw.extend_from_slice(bytes.as_slice());
            let text = String::from_utf8_lossy(&raw);
            // 履歴を無効にしてシェル統合が読み込まれるまで、コマンドを送らない。
            if !sent && text.contains("133;B") {
                shell
                    .send(Input::Write(PtyBytes::copy(b"echo hello123\r")))
                    .unwrap();
                sent = true;
            }
            if sent && text.matches("133;B").count() > 1 {
                break;
            }
        }
        let out = String::from_utf8_lossy(&raw);
        assert!(
            out.contains("133;C") && out.contains("hello123") && out.contains("133;A;cwd-uri="),
            "{out:?}"
        );
        let mut term = hayatty_vt::Terminal::new(100, 26, Default::default());
        term.feed(&raw);
        let block = term.commands().back().unwrap().clone();
        assert_eq!(
            term.extract_text(block.input, block.output).trim_end(),
            "echo hello123"
        );
        assert_eq!(
            term.extract_text(block.output, block.end.unwrap())
                .trim_end(),
            "hello123"
        );
    }

    #[test]
    fn explorer_starts_powershell_in_the_selected_directory() {
        let dir = std::env::temp_dir().join(format!(
            "Hayatty folder 日本語 & 100% {}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let launch = Launch::directory(dir.join(".")).unwrap();
        assert_eq!(launch.dir, dir);
        assert!(launch.batch.is_none());
        assert!(Launch::directory(dir.join("missing")).is_err());
        let shell = Shell::open(launch, 120, 26, Arc::new(|| {}));
        let mut term = hayatty_vt::Terminal::new(120, 26, Default::default());
        while let Ok(Output::Data(bytes)) = shell.recv_output(Duration::from_secs(10)) {
            term.feed(bytes.as_slice());
            if !term.shell_directory().0.is_empty() {
                break;
            }
        }
        let reported = PathBuf::from(term.shell_directory().0);
        drop(shell);
        assert_eq!(
            std::fs::canonicalize(&reported)
                .unwrap_or_else(|e| panic!("Reported {reported:?}: {e}")),
            std::fs::canonicalize(&dir).unwrap()
        );
        // The process may still have the directory open until ConPTY drains.
        for _ in 0..100 {
            if std::fs::remove_dir(&dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn batch_runs_from_its_directory_and_reports_exit_code() {
        let dir =
            std::env::temp_dir().join(format!("Hayatty 日本語 & 100% {}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("確認 & 100%.cmd");
        std::fs::write(
            &script,
            "@echo off\r\nchcp 65001 >nul\r\nif exist marker.txt echo batch-ok 日本語の確認\r\nexit /b 7\r\n",
        )
        .unwrap();
        let marker = dir.join("marker.txt");
        std::fs::write(&marker, "").unwrap();
        assert!(Launch::batch(marker.clone()).is_err());
        let shell = Shell::open(
            Launch::batch(script.clone()).unwrap(),
            80,
            25,
            Arc::new(|| {}),
        );
        let mut raw = Vec::new();
        let result = loop {
            match shell.recv_output(Duration::from_secs(10)).unwrap() {
                Output::Data(bytes) => raw.extend_from_slice(bytes.as_slice()),
                Output::End(status) => break status,
                Output::ReviewPaste(_) => panic!("unexpected paste in batch"),
                Output::Directory(_) => panic!("unexpected inherited directory in batch"),
            }
        };
        drop(shell);
        std::fs::remove_file(marker).unwrap();
        std::fs::remove_file(script).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(result, "Exit 7");
        assert!(String::from_utf8_lossy(&raw).contains("batch-ok 日本語の確認"));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zsh_steps_keep_quoted_paths_and_escaped_spaces_together() {
    let check = concat!(
        include_str!("integration.zsh"),
        r#"
        [[ $(bindkey '^I') == *' _hayatty_accept' &&
           $(bindkey '^[[C') == *' _hayatty_accept' &&
           $(bindkey '^[OC') == *' _hayatty_accept' ]] || exit 1
        line='echo h'
        for part in 'ello' ' /usr/' 'local/' 'bin' ' "my dir/' 'a b"' ' one\ two' ' end'; do
            _hayatty_step 'echo hello /usr/local/bin "my dir/a b" one\ two end' "${#line}"
            [[ $REPLY == "$part" ]] || { print -r -- "got $REPLY, expected $part"; exit 1; }
            line+=$part
        done
        "#
    );
    let output = std::process::Command::new("/bin/zsh")
        .args(["-fc", check])
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zsh_keeps_its_history_where_other_terminals_do() {
    let home = std::env::temp_dir().join(format!("hayatty-home-{}", getrandom::u64().unwrap()));
    std::fs::create_dir_all(home.join("custom")).unwrap();
    for (zdotdir, zshrc, expected) in [
        (None, "", ".zsh_history"),
        (Some("custom"), "", "custom/.zsh_history"),
        (None, "HISTFILE=$HOME/chosen", "chosen"),
    ] {
        std::fs::write(home.join(".zshrc"), zshrc).unwrap();
        let history = home.join(expected);
        std::fs::write(&history, "from another terminal\n").unwrap();
        // The real /etc/zshrc names the history file.
        let mut cmd = std::process::Command::new("/bin/zsh");
        cmd.args(["-lic", "print -s from this tab"]);
        let startup = ZshStartup::prepare(&mut cmd).unwrap();
        let private = startup.0.clone();
        let zdotdir = zdotdir.map(|name| home.join(name)).unwrap_or_default();
        let output = cmd
            .env("HOME", &home)
            .env("HAYATTY_ZDOTDIR", zdotdir)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(history).unwrap(),
            "from another terminal\nfrom this tab\n",
            "{expected}"
        );
        drop(startup);
        assert!(!private.exists(), "{expected}");
    }
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zsh_runs_the_users_startup_files_before_the_integration() {
    use std::os::unix::fs::PermissionsExt;
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
    let root = std::env::temp_dir().join(format!("hayatty-zsh-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&root).unwrap();
    // A tab prepares any shell named zsh. This one enters a synthetic home first.
    let command = root.join("zsh");
    let script = r#"#!/bin/sh
export HOME="$PWD" HAYATTY_ZDOTDIR=
[ ! -e outer ] || HAYATTY_ZDOTDIR="$PWD/dot"
echo "$ZDOTDIR" >private
# Keep inherited variables such as the release job's HAYATTY_VERSION out of the cleanup check.
exec /usr/bin/env -i HOME="$HOME" PATH="$PATH" TERM="$TERM" \
  ZDOTDIR="$ZDOTDIR" HAYATTY_ZDOTDIR="$HAYATTY_ZDOTDIR" /bin/zsh "$@"
"#;
    std::fs::write(&command, script).unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Print which files ran, where zsh keeps things, what the startup left and what Tab does.
    let check = r#"() {
  emulate -L zsh
  print -r -- $ran
  print -r -- ${(D)ZDOTDIR-unset} ${(t)ZDOTDIR}
  print -r -- ${(D)HISTFILE}
  print -r -- left: ${(k)parameters[(I)HAYATTY*|PERIOD]} ${(k)functions[(I)_hayatty_(first*|integrate)]}
  bindkey '^I'
}
"#;
    // A line of its own for one of the files, where zsh finds each file, and ZDOTDIR.
    let (h, d) = ("~", "~/dot");
    let names = [".zshenv", ".zprofile", ".zshrc", ".zlogin"];
    let tabs = [
        ("", "", [h; 4], "unset"),
        // Hayatty itself runs with ZDOTDIR.
        ("outer", "", [d; 4], "~/dot scalar-export"),
        (".zshenv", "ZDOTDIR=$HOME/dot", [h, d, d, d], "~/dot scalar"),
        (
            ".zshenv",
            "export ZDOTDIR=${ZDOTDIR:-$HOME/dot}",
            [h, d, d, d],
            "~/dot scalar-export",
        ),
        (
            ".zprofile",
            "ZDOTDIR=$HOME/dot",
            [h, h, d, d],
            "~/dot scalar",
        ),
        // Hooks that are replaced, a prompt that is built anew, aliases and options.
        (
            ".zshrc",
            "precmd() { PROMPT='1> ' }; hook() { PROMPT='2> ' }; precmd_functions=(hook)
            alias printf=false local=false; setopt ksh_arrays",
            [h; 4],
            "unset",
        ),
    ];
    let tabs = tabs.into_iter().enumerate().map(|(i, tab)| {
        let (file, line, dirs, zdotdir) = tab;
        let home = root.join(i.to_string());
        for dir in [home.clone(), home.join("dot")] {
            std::fs::create_dir(&dir).unwrap();
            for name in names {
                let mut text = "ran+=(${(D)${(%):-%x}})\n".to_owned();
                if dir == home && name == file {
                    text += line;
                }
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        std::fs::write(home.join("check"), check).unwrap();
        if file == "outer" {
            std::fs::write(home.join(file), "").unwrap();
        }
        let launch = Launch {
            command: command.clone(),
            dir: home.clone(),
            ..Launch::shell()
        };
        let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
        let ran = std::array::from_fn::<_, 4, _>(|i| format!("{}/{}", dirs[i], names[i]));
        let ran = ran.join(" ");
        let expected = format!("{ran}\n{zdotdir}\n{}/.zsh_history\n", dirs[2]);
        (shell, home, expected)
    });
    // Start them all at once.
    for (shell, home, expected) in tabs.collect::<Vec<_>>() {
        let read_until = |mark: &str| {
            let mut text = String::new();
            while !text.contains(mark) {
                match shell.recv_output(LIMIT) {
                    Ok(Output::Data(data)) => text += &String::from_utf8_lossy(data.as_slice()),
                    _ => panic!("{expected}: no {mark:?} in {text:?}"),
                }
            }
            text
        };
        let enter = |line: &str| {
            let line = PtyBytes::Owned(format!("{line}\r").into());
            shell.send(Input::Write(line)).unwrap();
        };
        // The very first prompt is marked.
        let first = read_until("\x1b]133;B\x07");
        assert!(first.contains("\x1b]133;A;cwd=/"), "{expected}: {first:?}");
        enter(". ~/check");
        let output = read_until("\x1b]133;D;0\x07").replace("\r\n", "\n");
        let (_, output) = output
            .split_once("\x1b]133;C;cmdline_url=.%20~/check\x07")
            .unwrap();
        let expected = expected + "left:\n\"^I\" _hayatty_accept\n";
        assert!(output.starts_with(&expected), "{expected:?}\n{output:?}");
        enter("exit");
        while !matches!(shell.recv_output(LIMIT).unwrap(), Output::End(_)) {}
        // The tab removes its own directory once the shell is gone.
        let private = std::fs::read_to_string(home.join("private")).unwrap();
        let start = std::time::Instant::now();
        while std::path::Path::new(private.trim_end()).exists() {
            assert!(start.elapsed() < LIMIT, "{private} is still there");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(all(test, target_os = "macos"))]
mod zsh_tests {
    use super::*;
    use crate::blocks::{Part, extract};

    #[test]
    fn zsh_sends_each_command_with_its_mark() {
        // zsh keeps some bytes of UTF-8 as two.
        let lines = [
            "echo hello",
            "echo \"日本語 ムー 100%; a+b\"",
            "for i in 1 2; do\n\techo $i\ndone",
        ];
        let check = concat!(
            include_str!("integration.zsh"),
            r#"
        for line; do _hayatty_preexec "$line" '' ''; done
        # Not in the history, too long as it is, and too long once encoded.
        for line in '' ${(l:5000::x:)} ${(l:2000:: :)}; do _hayatty_preexec "$line" '' ''; done
        # Options set in .zshrc change nothing.
        setopt ksh_arrays sh_word_split no_unset no_multibyte
        for line in "$@"; do _hayatty_preexec "$line" '' ''; done
        [[ -z ${MATCH-}${MBEGIN-}${MEND-} ]] || exit 1
        "#
        );
        let output = std::process::Command::new("/bin/zsh")
            .args(["-fc", check, "zsh"])
            .args(lines)
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        let mut marks: Vec<_> = output.stdout.split_inclusive(|&b| b == 7).collect();
        assert!(marks.drain(3..6).eq([b"\x1b]133;C\x07"; 3]));
        assert_eq!(marks.len(), 6);
        for (line, mark) in lines.iter().chain(&lines).zip(marks) {
            assert!(mark.is_ascii(), "{line}");
            let mut term = hayatty_vt::Terminal::new(60, 8, Default::default());
            let typed = line.replace('\n', "\r\nfor> ");
            let screen = format!("$ \x1b]133;B\x07\x1b[54C1 I\x1b[57D{typed}\r\n");
            term.feed(b"\x1b]133;A\x07");
            term.feed(screen.as_bytes());
            term.feed(mark);
            let block = term.commands()[0].clone();
            assert_eq!(extract(&mut term, &block, Part::Command), *line);
        }
    }

    /// Type each line when zsh is ready for one. Show what it sent until it was ready again.
    fn type_in_zsh(zshrc: &str, lines: &[&str]) -> hayatty_vt::Terminal {
        use std::os::unix::fs::PermissionsExt;
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
        let home = std::env::temp_dir().join(format!("hayatty-zsh-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&home).unwrap();
        // A tab prepares any shell named zsh. This one enters a synthetic home first.
        let command = home.join("zsh");
        let script = r#"#!/bin/sh
export HOME="$PWD" HAYATTY_ZDOTDIR= LC_ALL=en_US.UTF-8
exec /bin/zsh "$@"
"#;
        std::fs::write(&command, script).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(home.join(".zshrc"), format!("PROMPT='$ '\n{zshrc}\n")).unwrap();
        let launch = Launch {
            command,
            dir: home.clone(),
            ..Launch::shell()
        };
        let shell = Shell::open(launch, 60, 24, Arc::new(|| {}));
        let mut raw = Vec::new();
        let mut seen = 0;
        for line in lines.iter().chain([&"exit"]) {
            // The line editor turns this on when it is ready for a line.
            let ready = b"\x1b[?2004h";
            while !raw[seen..].windows(ready.len()).any(|s| s == ready) {
                match shell.recv_output(LIMIT) {
                    Ok(Output::Data(data)) => raw.extend_from_slice(data.as_slice()),
                    _ => panic!("no prompt in {:?}", String::from_utf8_lossy(&raw)),
                }
            }
            seen = raw.len();
            let line = PtyBytes::Owned(format!("{line}\r").into());
            shell.send(Input::Write(line)).unwrap();
        }
        // zsh saves its history in the synthetic home before it exits.
        while !matches!(shell.recv_output(LIMIT).unwrap(), Output::End(_)) {}
        std::fs::remove_dir_all(home).unwrap();
        let mut term = hayatty_vt::Terminal::new(60, 24, Default::default());
        term.feed(&raw);
        term
    }

    #[test]
    fn a_command_typed_in_zsh_is_copied_without_its_prompts() {
        let lines = ["for i in 1 2; do", "  echo \"$i 番目 100%\"", "done"];
        let mut term = type_in_zsh("RPROMPT='1 I' RPS2='<%_'", &lines);
        let block = term.commands()[0].clone();
        let screen = term.extract_text(block.input, block.output);
        assert!(
            screen.contains(" 1 I\nfor>   echo ") && screen.contains("<for\nfor> done"),
            "{screen:?}"
        );
        assert_eq!(extract(&mut term, &block, Part::Command), lines.join("\n"));
        assert_eq!(
            extract(&mut term, &block, Part::Both),
            format!("{}\n1 番目 100%\n2 番目 100%", lines.join("\n"))
        );
    }

    #[test]
    fn a_line_that_zsh_changes_is_copied_as_the_command_it_became() {
        let lines = [
            "echo a b",
            "!!",
            "^b^c",
            "echo  !$",
            "echo d \\",
            "  e",
            "echo  '*' !$",
        ];
        let commands = [
            ("echo a b", "a b"),
            ("echo a b", "a b"),
            ("echo a c", "a c"),
            ("echo  c", "c"),
            ("echo d \\\n  e", "d e"),
            ("echo  '*' e", "* e"),
        ];
        for zshrc in [
            "RPROMPT='1 I'",
            "RPROMPT='1 I'; setopt hist_reduce_blanks hist_ignore_space",
            // The hook of another plugin keeps every line out of the history.
            "HISTFILE=$HOME/history SAVEHIST=9; autoload -Uz add-zsh-hook
            add-zsh-hook zshaddhistory keep; keep() { return 2 }
            RPROMPT='1 I'; setopt hist_reduce_blanks glob_assign glob_subst",
        ] {
            let mut term = type_in_zsh(zshrc, &lines);
            let blocks = term.commands().clone();
            assert_eq!(blocks.len(), commands.len());
            for (block, (command, output)) in blocks.iter().zip(commands) {
                assert_eq!(extract(&mut term, block, Part::Command), command, "{zshrc}");
                assert_eq!(extract(&mut term, block, Part::Output), output);
            }
        }
    }

    #[test]
    fn the_mark_zsh_writes_after_an_unfinished_line_is_not_output() {
        let full = "x".repeat(60);
        let fill = format!("printf {full}");
        let commands = [
            ("printf hello", "hello", 0),
            ("printf 100%%", "100%", 0),
            ("printf '日本語\\nno'; (exit 7)", "日本語\nno", 7),
            (fill.as_str(), full.as_str(), 0),
            ("echo line; (exit 3)", "line", 3),
        ];
        let options = "setopt prompt_subst no_unset sh_word_split warn_create_global";
        for (zshrc, mark) in [
            ("", "%"),
            ("PROMPT_EOL_MARK=", ""),
            ("PROMPT_EOL_MARK='%F{red}no newline%f'", "no newline"),
            (options, "%"),
        ] {
            let mut term = type_in_zsh(zshrc, &commands.map(|c| c.0));
            let blocks = term.commands().clone();
            assert_eq!(blocks.len(), commands.len());
            for (block, (command, output, status)) in blocks.iter().zip(commands) {
                assert_eq!(extract(&mut term, block, Part::Command), command);
                assert_eq!(extract(&mut term, block, Part::Output), output, "{zshrc}");
                assert_eq!(block.status, Some(status), "{command}");
            }
            // The mark is still on the screen, right after the output.
            let shown = term.extract_text(blocks[0].output, blocks[1].prompt);
            assert_eq!(shown.trim_end(), format!("hello{mark}"));
        }
    }

    #[test]
    fn an_exported_mark_does_not_end_a_running_command() {
        // The first line writes the value as it is. A shell that does not read .zshrc inherits it.
        let lines = [
            "printenv PROMPT_EOL_MARK; echo last; (exit 3)",
            "zsh -f",
            "printf inner",
            "exit 4",
        ];
        let mut term = type_in_zsh("export PROMPT_EOL_MARK=!", &lines);
        let blocks = term.commands().clone();
        assert_eq!(blocks.len(), 2);
        for (block, (output, status)) in blocks.iter().zip([("!\nlast", 3), ("\ninner!", 4)]) {
            let copied = extract(&mut term, block, Part::Output);
            assert!(copied.contains(output), "{copied:?}");
            assert_eq!(block.status, Some(status));
        }
    }

    #[test]
    fn tab_uses_the_users_directory_and_hidden_file_completion_options() {
        // The first Tab needs AUTO_CD at command position. In the resulting
        // directory, the only file can be completed only with GLOB_DOTS.
        let zshrc = r#"
            bindkey -e
            mkdir Documents-sample
            : > Documents-sample/.hidden-sample
            autoload -Uz compinit
            compinit -i -D
            setopt auto_cd glob_dots
        "#;
        let mut term = type_in_zsh(zshrc, &["Documents-s\t", "ls \t"]);
        let blocks = term.commands().clone();
        assert_eq!(blocks.len(), 2);
        let directory = extract(&mut term, &blocks[0], Part::Command);
        assert_eq!(
            directory.trim_end().trim_end_matches('/'),
            "Documents-sample"
        );
        let hidden = extract(&mut term, &blocks[1], Part::Command);
        assert_eq!(hidden.trim_end(), "ls .hidden-sample");
    }

    #[test]
    fn tab_falls_back_with_strict_options_and_accepts_plugin_suggestions_first() {
        let zshrc = r#"
            bindkey -e
            _zsh_autosuggest_start() { : }
            typeset -a ZSH_AUTOSUGGEST_IGNORE_WIDGETS=()
            complete_here() {
                [[ -o ksh_arrays && -o no_unset && -o sh_word_split ]] && LBUFFER+=fallback
            }
            suggest_here() { POSTDISPLAY='one two' }
            zle -N complete_here
            zle -N suggest_here
            bindkey '^I' complete_here
            bindkey '^G' suggest_here
            setopt ksh_arrays no_unset sh_word_split
        "#;
        let mut term = type_in_zsh(zshrc, &["echo \t", "echo \x07\t", "echo \x07\x1b[C"]);
        let blocks = term.commands().clone();
        assert_eq!(blocks.len(), 3);
        for (block, expected) in blocks.iter().zip(["fallback", "one two", "one"]) {
            assert_eq!(extract(&mut term, block, Part::Output), expected);
        }
    }

    #[test]
    fn options_in_zshrc_make_the_integration_show_no_errors() {
        // zsh suggests the rest of the first line while the second one is typed.
        let lines = ["echo hello", "echo hel"];
        for options in ["ksh_arrays", "no_unset", "ksh_arrays no_unset"] {
            let mut term = type_in_zsh(&format!("setopt {options}"), &lines);
            let start = term.commands()[0].prompt;
            let shown = term.extract_text(start, term.cursor_position());
            // Spaces are left where a suggestion was.
            let shown: Vec<_> = shown.lines().map(str::trim_end).collect();
            let expected = ["$ echo hello", "hello", "$ echo hel", "hel", "$"];
            assert_eq!(shown, expected, "{options}");
        }
    }

    #[test]
    fn clearing_a_suggestion_keeps_the_highlights_of_other_plugins() {
        let check = concat!(
            include_str!("integration.zsh"),
            r#"
        POSTDISPLAY=
        others=('0 4 bold' '5 6 fg=red memo=other')
        for set in '' ksh_arrays no_unset 'ksh_arrays no_unset'; do
            for count in 0 1 2; do
                region_highlight=($others[1,count] '6 9 fg=8 memo=hayatty')
                () { (( ! $# )) || setopt $@; _hayatty_clear } ${=set}
                emulate zsh
                [[ ${(j:|:)region_highlight} == ${(j:|:)others[1,count]} ]] &&
                    (( $#region_highlight == count )) || { print -r -- "$set: $count"; exit 1 }
            done
        done
        "#
        );
        let output = std::process::Command::new("/bin/zsh")
            .args(["-fc", check])
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
    }

    // powerlevel10k keeps its own hook last in the same way, and builds PROMPT there.
    #[test]
    fn commands_are_recorded_with_a_theme_that_moves_its_hook_to_the_end() {
        let theme = r#"
theme() {
  emulate -L zsh
  precmd_functions=(${precmd_functions:#theme} theme)
  PROMPT='> '
}
other() { : }
precmd_functions+=(theme other)"#;
        let lines = [
            "echo 1",
            "(exit 3)",
            "echo 3; false",
            "echo $precmd_functions",
        ];
        let expected = [
            ("1", 0),
            ("", 3),
            ("3", 1),
            ("other theme _hayatty_precmd", 0),
        ];
        let mut term = type_in_zsh(theme, &lines);
        let blocks = term.commands().clone();
        assert_eq!(blocks.len(), lines.len());
        for ((block, line), (output, status)) in blocks.iter().zip(lines).zip(expected) {
            assert_eq!(extract(&mut term, block, Part::Command), line);
            assert_eq!(extract(&mut term, block, Part::Output), output);
            assert_eq!(block.status, Some(status), "{line}");
        }
    }

    #[test]
    fn the_mark_of_zsh_is_changed_once_and_only_if_it_can_be() {
        let check = concat!(
            include_str!("integration.zsh"),
            r#"
        wrong() { print -r -- "$1: ${(q+)PROMPT_EOL_MARK}"; exit 1; }
        # The value before and after two prompts, and after the level of the shell has changed.
        twice() {
            _hayatty_precmd >/dev/null
            (( SHLVL += 1 ))
            _hayatty_precmd >/dev/null
            [[ $PROMPT_EOL_MARK == "$1" ]] || wrong "$1"
        }
        setopt no_unset warn_create_global
        twice "$_hayatty_end%B%S%#%s%b"
        for value in '' '!' 'a b'; do
            PROMPT_EOL_MARK=$value
            twice "$_hayatty_end$value"
        done
        typeset -l PROMPT_EOL_MARK=lower
        twice lower
        typeset +l -r PROMPT_EOL_MARK
        twice lower
        "#
        );
        let output = std::process::Command::new("/bin/zsh")
            .args(["-fc", check])
            .env_remove("PROMPT_EOL_MARK")
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zsh_offers_images_only_to_a_direct_launch_of_claude_code() {
    let check = concat!(
        include_str!("integration.zsh"),
        r#"
        both=(CLAUDE_CODE_FORCE_TERMINAL_IMAGES CLAUDE_CODE_IMAGE_THUMBNAILS)
        run() {
            _hayatty_preexec "$1" "$1" "$1" >/dev/null
            print -r -- "$(printenv $both[1]) $(printenv $both[2])"
        }
        wrong() { print -r -- "$1"; exit 1; }
        for line in claude '~/bin/claude -c "a b"' '"$HOME/x/claude-work.sh"' 'cd x && claude' \
            'A=1 B="x y" env -i C=2 claude' 'command claude | tee log' '(cd x; exec claude)' \
            $'cd x\nclaude' 'if true; then claude; fi' 'nohup claude &'; do
            [[ $(run "$line") == '1 1' ]] || wrong "$line"
        done
        for line in '' ls 'echo claude' 'vim ~/.claude/settings.json' 'cat claude.md' './claude/run.sh' \
            claudette 'ssh host claude' 'A=/bin/claude ls' 'echo "open claude' \
            'tmux new claude' 'exec tmux new claude' 'claude; tmux attach' 'screen claude'; do
            [[ $(run "$line") == ' ' ]] || wrong "$line"
        done
        # Only the process started from this line sees it.
        run claude >/dev/null
        _hayatty_precmd >/dev/null
        [[ $(printenv $both) == '' ]] || wrong unset
        # The user's own value always wins, and does not affect the other one.
        for value in 0 1; do
            for i in 1 2; do
                run "export $both[i]=$value; claude" >/dev/null
                export $both[i]=$value
                _hayatty_precmd >/dev/null
                expected=(1 1)
                expected[i]=$value
                [[ $(run claude) == "$expected" ]] || wrong "$both[i]=$value"
                run claude >/dev/null
                _hayatty_precmd >/dev/null
                [[ $(printenv $both[i]) == $value && -z $(printenv $both[3-i]) ]] || wrong "$both[i] kept"
                unset $both[i]
            done
        done
        # Options set in .zshrc change neither the offer nor its end.
        setopt ksh_arrays sh_word_split no_unset
        _hayatty_preexec claude claude claude >/dev/null
        [[ $CLAUDE_CODE_FORCE_TERMINAL_IMAGES$CLAUDE_CODE_IMAGE_THUMBNAILS == 11 ]] || wrong options
        _hayatty_precmd >/dev/null
        unsetopt ksh_arrays sh_word_split
        setopt unset
        [[ $(printenv $both) == '' ]] || wrong options
        TMUX=x
        [[ $(run claude) == ' ' ]] || wrong tmux
        "#
    );
    let output = std::process::Command::new("/bin/zsh")
        .args(["-fc", check])
        .env_remove("CLAUDE_CODE_FORCE_TERMINAL_IMAGES")
        .env_remove("CLAUDE_CODE_IMAGE_THUMBNAILS")
        .env_remove("TMUX")
        .env_remove("STY")
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
}

#[cfg(target_os = "macos")]
struct ZshStartup(PathBuf);
#[cfg(target_os = "macos")]
impl ZshStartup {
    fn prepare(cmd: &mut std::process::Command) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hayatty-{}-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let startup = Self(dir);
        // A function is parsed here, before the user's aliases can change what it means.
        std::fs::write(
            startup.0.join(".zshenv"),
            concat!(
                "_hayatty_integrate() {\n",
                include_str!("integration.zsh"),
                "}\n",
                include_str!("zshenv.zsh")
            ),
        )?;
        cmd.env(
            "HAYATTY_ZDOTDIR",
            std::env::var_os("ZDOTDIR").unwrap_or_default(),
        )
        .env("ZDOTDIR", &startup.0);
        Ok(startup)
    }
}
#[cfg(target_os = "macos")]
impl Drop for ZshStartup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join(".zshenv"));
        let _ = std::fs::remove_dir(&self.0);
    }
}
