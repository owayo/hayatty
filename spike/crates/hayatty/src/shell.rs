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

// Closing a tab never joins its worker on the UI thread. On final exit,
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
    let _result = FINISHED
        .wait_timeout_while(
            ACTIVE.lock().unwrap(),
            std::time::Duration::from_secs(2),
            |n| *n != 0,
        )
        .unwrap();
}

#[cfg(target_os = "macos")]
mod directory;
mod log;
#[cfg(all(test, target_os = "macos"))]
mod macos_tests;
#[cfg(target_os = "macos")]
mod pty;
#[cfg(target_os = "macos")]
use pty::InputEvent;
#[cfg(windows)]
mod output_wake;

// 1 キーの入力やエコーはキューの要素に直接収める。
// 貼り付けや端末の応答で既に確保した Vec はそのまま渡す。
const INLINE: usize = 15;
pub enum PtyBytes {
    Inline { len: u8, bytes: [u8; INLINE] },
    Owned(Vec<u8>),
}
impl PtyBytes {
    pub fn copy(data: &[u8]) -> Self {
        if data.len() > INLINE {
            return Self::Owned(data.to_vec());
        }
        let mut bytes = [0; INLINE];
        bytes[..data.len()].copy_from_slice(data);
        Self::Inline {
            len: data.len() as u8,
            bytes,
        }
    }
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { len, bytes } => &bytes[..*len as usize],
            Self::Owned(data) => data,
        }
    }
}

// キューの末尾がポインタの移動なら、未処理の位置を最新のセルで置き換える。
// 書き込みスレッドは値を取り出してロックを離した後にだけ PTY を呼ぶ。
#[derive(Clone, Default)]
pub struct Motion(Arc<Mutex<Option<PtyBytes>>>);

impl Motion {
    pub fn take(&self) -> Option<PtyBytes> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn replace(&self, bytes: PtyBytes) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(bytes)
            .is_some()
    }
}

pub enum Input {
    Write(PtyBytes),
    #[cfg(windows)]
    Paste(Box<[u8]>),
    /// クリップボードの画像を読ませるキー。Claude Code に送るものと、ほかのアプリに送るもの。
    #[cfg(windows)]
    PasteImage(Box<[PtyBytes; 2]>),
    Motion(Motion),
    Resize(u16, u16),
    #[cfg(windows)]
    Close,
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
    #[cfg(target_os = "macos")]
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
    motion.replace(PtyBytes::copy(b"move"));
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

#[cfg(windows)]
#[test]
fn the_last_size_precedes_the_close_request() {
    let (tx, rx) = mpsc::channel();
    tx.send(Input::Resize(110, 41)).unwrap();
    tx.send(Input::Close).unwrap();
    let mut deferred = None;
    assert_eq!(latest_queued_size((100, 40), &rx, &mut deferred), (110, 41));
    assert!(matches!(deferred, Some(Input::Close)));
}

#[test]
fn pending_motion_reuses_storage_without_reordering_other_input() {
    let (tx, rx) = mpsc::channel();
    let (_, output) = mpsc::channel();
    let shell = Shell::mock(tx, output);
    let send = |b| shell.send_motion(PtyBytes::copy(&[b]));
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
    #[cfg(target_os = "macos")]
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
            #[cfg(target_os = "macos")]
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
            let pwsh = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
                .join(r"PowerShell\7\pwsh.exe");
            if pwsh.is_file() {
                pwsh
            } else {
                PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
            }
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
            #[cfg(target_os = "macos")]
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
            batch: Some(path),
            log_args: None,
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

pub struct Shell {
    input: Destination,
    motion: Cell<Option<Motion>>,
    #[cfg(windows)]
    ready: Option<Arc<InputEvent>>,
    #[cfg(target_os = "macos")]
    ready: Option<InputEvent>,
    output: Receiver<Output>,
}
impl Shell {
    pub fn try_output(&self) -> Option<Output> {
        let event = self.output.try_recv().ok();
        #[cfg(target_os = "macos")]
        {
            let event = event.or_else(|| {
                if self.ready.as_ref()?.retry_after_empty() {
                    self.output.try_recv().ok()
                } else {
                    None
                }
            })?;
            self.consumed(&event);
            Some(event)
        }
        #[cfg(windows)]
        event
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub fn recv_output(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Output, mpsc::RecvTimeoutError> {
        let event = self.output.recv_timeout(timeout)?;
        #[cfg(target_os = "macos")]
        self.consumed(&event);
        Ok(event)
    }

    #[cfg(target_os = "macos")]
    fn consumed(&self, event: &Output) {
        if let (Some(ready), Output::Data(bytes)) = (&self.ready, event) {
            ready.consumed(bytes.as_slice().len());
        }
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub fn mock(input: Sender<Input>, output: Receiver<Output>) -> Self {
        Self {
            input: Destination::Pty(input),
            motion: Cell::new(None),
            output,
            ready: None,
        }
    }

    #[cfg(windows)]
    pub fn is_conpty(&self) -> bool {
        self.ready.is_some()
    }

    pub fn is_log(&self) -> bool {
        matches!(self.input, Destination::Log(_))
    }

    pub fn cancel_log(&self) {
        if let Destination::Log(control) = &self.input {
            control.cancel();
        }
    }

    pub fn send_reply(&self, bytes: Vec<u8>) {
        // Only a live ConPTY has an input event. Keep synthetic shells and
        // user input (including pasted escape sequences) byte-for-byte intact.
        #[cfg(windows)]
        let bytes = if self.ready.is_some() {
            conpty_reply(bytes)
        } else {
            bytes
        };
        let _ = self.send(Input::Write(PtyBytes::Owned(bytes)));
    }

    pub fn send(&self, command: Input) -> io::Result<()> {
        // キー、ボタン、リサイズ、端末の応答をまたいで前の位置を上書きしない。
        self.motion.take();
        self.enqueue(command)
    }

    pub fn send_motion(&self, bytes: PtyBytes) -> io::Result<()> {
        let motion = self.motion.take().unwrap_or_default();
        if !motion.replace(bytes) {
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
        input.send(command).map_err(|_| io::ErrorKind::BrokenPipe)?;
        if let Some(ready) = &self.ready {
            ready.signal()?;
        }
        Ok(())
    }

    pub fn open(mut launch: Launch, cols: u16, rows: u16, wake: Wake) -> Self {
        if let Some(args) = launch.log_args.take() {
            return log::open(launch.command, args, launch.dir, wake);
        }
        let (input, commands) = mpsc::channel();
        let (tx, output) = mpsc::sync_channel(OUTPUT_SLOTS);
        let sink = Sink { output: tx, wake };
        #[cfg(feature = "measure-ui")]
        if crate::measure::active() && !crate::measure::pipeline::active() {
            std::thread::spawn(move || crate::measure::echo(commands, |event| sink.send(event)));
            return Self {
                input: Destination::Pty(input),
                output,
                motion: Cell::new(None),
                ready: None,
            };
        }
        let event = InputEvent::new();
        let ready = event.as_ref().ok().cloned();
        let worker = Worker::start();
        std::thread::spawn(move || {
            let _worker = worker;
            #[cfg(feature = "measure-ui")]
            if !crate::measure::pipeline::wait_for_window() {
                return;
            }
            #[cfg(windows)]
            let result = event
                .and_then(|event| run_conpty(launch, cols, rows, commands, sink.clone(), event));
            #[cfg(target_os = "macos")]
            let result =
                event.and_then(|event| run_pty(launch, cols, rows, commands, sink.clone(), event));
            if let Err(err) = result {
                sink.send(Output::End(err.to_string()));
            }
        });
        Self {
            input: Destination::Pty(input),
            motion: Cell::new(None),
            output,
            ready,
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.cancel_log();
        // タブを閉じたときも、子プロセスと入力を待っているスレッドを起こす。
        #[cfg(target_os = "macos")]
        if let Some(ready) = &self.ready {
            ready.close();
        }
        #[cfg(windows)]
        if let Some(ready) = &self.ready {
            ready
                .closed
                .store(true, std::sync::atomic::Ordering::Release);
            let _ = self.send(Input::Close);
        }
    }
}

#[cfg(windows)]
struct InputEvent {
    handle: hayatty_pty::OwnedHandle,
    closed: std::sync::atomic::AtomicBool,
}

#[cfg(windows)]
impl InputEvent {
    fn new() -> io::Result<Arc<Self>> {
        use std::ptr::null;
        use windows_sys::Win32::System::Threading::CreateEventW;
        // SAFETY: 名前なしで継承しない自動リセットイベント。所有権を一度だけ移す。
        let event =
            unsafe { hayatty_pty::OwnedHandle::from_raw(CreateEventW(null(), 0, 0, null())) };
        Ok(Arc::new(Self {
            handle: event.ok_or_else(io::Error::last_os_error)?,
            closed: Default::default(),
        }))
    }

    fn signal(&self) -> io::Result<()> {
        use windows_sys::Win32::System::Threading::SetEvent;
        // SAFETY: 呼び出し中は Arc がイベントを保持する。
        if unsafe { SetEvent(self.handle.as_raw()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn wait_for_input(
        &self,
        child: &hayatty_pty::OwnedHandle,
        timer: Option<&output_wake::Timer>,
    ) -> io::Result<bool> {
        use windows_sys::Win32::{
            Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
            System::Threading::{INFINITE, WaitForMultipleObjects},
        };
        // 同時に通知されたら、終了した子プロセスに入力を書き込まないよう終了を優先する。
        let mut handles = [child.as_raw(), self.handle.as_raw(), std::ptr::null_mut()];
        let count = if let Some(t) = timer {
            handles[2] = t.handle.as_raw();
            3
        } else {
            2
        };
        loop {
            // SAFETY: 先頭 count 個はすべて待ち終わるまで借用する。
            match unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE) } {
                WAIT_OBJECT_0 => return Ok(false),
                n if n == WAIT_OBJECT_0 + 1 => return Ok(true),
                n if n == WAIT_OBJECT_0 + 2 => timer.unwrap().expire(),
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                _ => return Err(io::Error::other("Unexpected process wait result")),
            }
        }
    }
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
mod conpty_tests;

#[cfg(windows)]
pub mod paste_mode;

#[cfg(windows)]
const ESC: &[u8] = b"\x1b[0;0;27;1;0;1_";

#[cfg(windows)]
fn conpty_reply(data: Vec<u8>) -> Vec<u8> {
    // The system ConPTY consumes OSC 4 responses as console commands. Send
    // the opening ESC as a key event and keep BEL/ST and adjacent replies intact.
    let mut start = 0;
    let mut encoded = Vec::new();
    for (i, seq) in data.windows(4).enumerate() {
        if seq == b"\x1b]4;" {
            if start == 0 {
                encoded.reserve(data.len() + ESC.len());
            }
            encoded.extend_from_slice(&data[start..i]);
            encoded.extend_from_slice(ESC);
            start = i + 1;
        }
    }
    if start == 0 {
        return data;
    }
    encoded.extend_from_slice(&data[start..]);
    encoded
}

#[cfg(windows)]
fn write_conpty_input(session: &hayatty_pty::Session, bytes: &PtyBytes) -> io::Result<()> {
    let data = bytes.as_slice();
    if matches!(bytes, PtyBytes::Inline { .. })
        && matches!(
            data,
            [27, b'[', .., b'u'] | [27, b'[', b'2', b'7', b';', .., b'~']
        )
    {
        // VT 入力が無効だと ConPTY が未対応の CSI を消費する。先頭の ESC だけを
        // win32-input-mode の文字イベントにして、後続を CSI として解釈させない。
        let mut buf = [0; ESC.len() + INLINE - 1];
        let len = ESC.len() + data.len() - 1;
        buf[..ESC.len()].copy_from_slice(ESC);
        buf[ESC.len()..len].copy_from_slice(&data[1..]);
        return session.write(&buf[..len]);
    }
    session.write(data)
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

#[cfg(windows)]
fn start_conpty(
    backend: &hayatty_pty::Backend,
    launch: &Launch,
    cols: u16,
    rows: u16,
    sink: &Sink,
) -> io::Result<(hayatty_pty::Session, Option<Arc<output_wake::Timer>>)> {
    use hayatty_pty::{EnvPlan, Session, SessionOptions, command_line};
    let mut env = EnvPlan::product();
    let exe = launch.command.to_string_lossy();
    // EnvPlan removes inherited Claude sessions. Preserve explicit preview preferences.
    if matches!(backend, hayatty_pty::Backend::Bundled(_)) && launch.batch.is_none() {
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
                hayatty_pty::Backend::Bundled(_) => concat!(
                    "$global:HayattyKittyGraphics = $true\n",
                    include_str!("integration.ps1")
                ),
                _ => concat!(
                    "$global:HayattyKittyGraphics = $false\n",
                    include_str!("integration.ps1")
                ),
            },
        ])
    };
    let mut options = SessionOptions::new(backend, &command, &env);
    options.cwd = Some(&launch.dir);
    options.cols = cols;
    options.rows = rows;
    let timer = output_wake::Timer::new(sink.wake.clone());
    let reader = output_wake::Reader::new(sink.clone(), timer.clone());
    let session = Session::start_with_sink(&options, Some(Box::new(reader)))?;
    Ok((session, timer))
}

#[cfg(windows)]
fn run_conpty(
    launch: Launch,
    cols: u16,
    rows: u16,
    commands: Receiver<Input>,
    sink: Sink,
    ready: Arc<InputEvent>,
) -> io::Result<()> {
    use hayatty_pty::{Backend, console_failed};
    use std::time::Duration;
    let backend = conpty_backend(crate::preferences::read(
        crate::preferences::Setting::BundledConpty,
    ));
    let (session, timer) = match start_conpty(&backend, &launch, cols, rows, &sink) {
        // App control or antivirus software can block the verified files. The shell
        // has not started yet, so nothing runs twice.
        Err(err) if matches!(backend, Backend::Bundled(_)) && console_failed(&err) => {
            start_conpty(&Backend::Inbox, &launch, cols, rows, &sink)?
        }
        started => started?,
    };
    while ready.wait_for_input(session.child().handle(), timer.as_deref())? {
        if let Some(t) = &timer {
            t.begin_input();
        }
        // 自動リセットイベントでは複数の送信が一つの通知にまとまる。
        let mut deferred = None;
        while let Some(input) = deferred.take().or_else(|| commands.try_recv().ok()) {
            match input {
                Input::Write(bytes) => write_conpty_input(&session, &bytes)?,
                Input::PasteImage(keys) => ready.paste_image(&session, &keys)?,
                Input::Paste(bytes) => {
                    ready.paste(&sink, &session, &bytes)?;
                    if ready.closed.load(std::sync::atomic::Ordering::Acquire) {
                        return Ok(());
                    }
                }
                Input::Motion(motion) => {
                    if let Some(bytes) = motion.take() {
                        session.write(bytes.as_slice())?;
                    }
                }
                Input::Resize(w, h) => {
                    let (w, h) = latest_queued_size((w, h), &commands, &mut deferred);
                    session.resize(w, h)?;
                }
                Input::Close => return Ok(()),
            }
        }
        if let Some(t) = &timer {
            t.end_input();
        }
    }
    // Closing ConPTY drains the reader before publishing the exit code.
    let result = session.finish(Duration::from_secs(1))?;
    let status = result.read_error.unwrap_or_else(|| match result.exit_code {
        Some(code) => format!("Exit {code}"),
        None => "Exited".into(),
    });
    sink.send(Output::End(status));
    Ok(())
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
fn run_pty(
    launch: Launch,
    cols: u16,
    rows: u16,
    commands: Receiver<Input>,
    sink: Sink,
    ready: InputEvent,
) -> io::Result<()> {
    use std::{
        fs::File,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::process::CommandExt,
        },
        process::Command,
    };
    let size = |ws_col, ws_row| libc::winsize {
        ws_col,
        ws_row,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes two distinct descriptors on success. Both become owned Files.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size(cols, rows),
        )
    } == -1
    {
        return Err(io::Error::last_os_error());
    }
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    let mut cmd = Command::new(&launch.command);
    cmd.arg("-l");
    #[cfg(feature = "measure-ui")]
    if crate::measure::pipeline::active() {
        // Synthetic files already contain CRLF. Disable output translation.
        let mut attr = std::mem::MaybeUninit::uninit();
        // SAFETY: the slave is open, and tcgetattr initializes attr on success.
        unsafe {
            if libc::tcgetattr(slave.as_raw_fd(), attr.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut attr = attr.assume_init();
            attr.c_oflag &= !libc::OPOST;
            if libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &attr) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        cmd = Command::new("/bin/cat");
        cmd.arg("input.log");
    }
    let _startup = if std::path::Path::new(cmd.get_program())
        .file_name()
        .is_some_and(|s| s == "zsh")
    {
        Some(ZshStartup::prepare(&mut cmd)?)
    } else {
        None
    };
    set_terminal_environment(&mut cmd);
    let inherited = launch.reported_dir.as_deref().and_then(directory::open);
    let used_report = inherited.is_some();
    cmd.current_dir(&launch.dir)
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    // SAFETY: fd 0 is the slave. The closure owns the checked directory until exec.
    // All operations after fork are async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(dir) = &inherited
                && libc::fchdir(dir.as_raw_fd()) == -1
            {
                return Err(io::Error::last_os_error());
            }
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY.into(), 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    drop(cmd);
    if used_report && let Some(path) = launch.reported_dir {
        sink.send(Output::Directory(path));
    }
    ready.serve(master, child, commands, &sink)?;
    #[cfg(feature = "measure-ui")]
    crate::measure::pipeline::reader_finished();
    sink.send(Output::End("Exited".into()));
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn input_event_merges_writes_wakes_on_close_and_prefers_child_exit() {
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };

        let ready = InputEvent::new().unwrap();
        let (input, commands) = mpsc::channel();
        let (_, output) = mpsc::channel();
        let shell = Shell {
            input: Destination::Pty(input),
            motion: Cell::new(None),
            output,
            ready: Some(ready.clone()),
        };
        // SAFETY: ready がハンドルを所有している。テストでは通知を待たずに判定する。
        let poll = || unsafe { WaitForSingleObject(ready.handle.as_raw(), 0) };
        assert_eq!(poll(), WAIT_TIMEOUT);
        shell.send(Input::Resize(80, 25)).unwrap();
        shell.send(Input::Write(PtyBytes::copy(b"x"))).unwrap();
        assert_eq!(poll(), WAIT_OBJECT_0);
        assert_eq!(poll(), WAIT_TIMEOUT);
        assert!(matches!(commands.try_recv(), Ok(Input::Resize(80, 25))));
        assert!(matches!(commands.try_recv(), Ok(Input::Write(_))));
        drop(shell);
        assert_eq!(poll(), WAIT_OBJECT_0);
        assert!(matches!(commands.try_recv(), Ok(Input::Close)));

        let exited = InputEvent::new().unwrap();
        exited.signal().unwrap();
        ready.signal().unwrap();
        assert!(!ready.wait_for_input(&exited.handle, None).unwrap());
        assert!(ready.wait_for_input(&exited.handle, None).unwrap());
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
        use hayatty_pty::{EnvPlan, Session, SessionOptions, command_line};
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
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(backend, &command, &env);
        options.cols = 140;
        let (tx, rx) = mpsc::sync_channel(OUTPUT_SLOTS);
        let sink = Sink {
            output: tx,
            wake: Arc::new(|| {}),
        };
        let reader = output_wake::Reader::new(sink, None);
        let session = Session::start_with_sink(&options, Some(Box::new(reader))).unwrap();
        let wait_for = |needle: &str| {
            let mut raw = Vec::new();
            while let Ok(Output::Data(bytes)) = rx.recv_timeout(Duration::from_secs(5)) {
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
            session.write(b"\x10").unwrap();
            assert!(wait_for("READY[History]"));
        };
        let check = |key: &[u8], line: &str, cursor: usize| {
            session.write(key).unwrap();
            session.write(b"\x07").unwrap();
            assert!(wait_for(&format!("BUF[{line}]@{cursor}!")));
        };
        reset();
        session.write(b"echo haya").unwrap();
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
        session.write(b"echo haya").unwrap();
        assert!(wait_for("two words"));
        check(b"\t", full, full.len());
        reset();
        check(b"Get-ChildIte\t", "Get-ChildItem", 13);
    }

    #[test]
    fn interactive_shell_marks_commands() {
        let shell = Shell::open(Launch::shell(), 100, 26, Arc::new(|| {}));
        let mut raw = Vec::new();
        let mut sent = false;
        while let Ok(Output::Data(bytes)) = shell.recv_output(Duration::from_secs(8)) {
            raw.extend_from_slice(bytes.as_slice());
            let text = String::from_utf8_lossy(&raw);
            if !sent && (text.contains("133;B") || text.contains("> ")) {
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
exec /bin/zsh "$@"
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
        let (_, output) = output.split_once("\x1b]133;C\x07").unwrap();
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
