//! Shells on the shared ConPTY thread. No tab owns a thread, so a paste waiting for an
//! answer or a program that stopped reading delays only the input of its own tab.
use super::{
    INLINE, Input, Launch, Output, PtyBytes, Wake, conpty_backend, latest_queued_size,
    mailbox::Mailbox,
    output_wake::Wakes,
    paste_mode::{Paste, Question, Reply, Review, Step, confirmed},
};
use hayatty_pty::{
    Backend, EnvPlan, SessionOptions, command_line, console_failed,
    hub::{Action, Client, Connection, Flow, Handle, Hub},
};
use std::{
    io,
    sync::{Arc, OnceLock, mpsc::Receiver},
    time::{Duration, Instant},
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
    /// `None` if the I/O thread could not start.
    handle: Option<Handle>,
}

impl Console {
    pub(super) fn take(&self) -> Option<Output> {
        let (event, resume) = self.output.take()?;
        if resume && let Some(handle) = &self.handle {
            handle.resume();
        }
        Some(event)
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub(super) fn wait(&self, timeout: Duration) -> Option<Output> {
        self.output.wait(timeout);
        self.take()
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
        self.output.set_foreground(foreground);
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
    start(commands, wake, move || connect(&launch, cols, rows))
}

/// `connect` runs on a helper thread. A slow disk or an unreachable folder never stops the UI.
pub(super) fn start(
    commands: Receiver<Input>,
    wake: Wake,
    connect: impl FnOnce() -> io::Result<Connection> + Send + 'static,
) -> Console {
    let output = Arc::new(Mailbox::new(true));
    let mut outbox = Outbox {
        mailbox: output.clone(),
        wake,
        wakes: Wakes::default(),
    };
    let hub = match hub() {
        Ok(hub) => hub,
        Err(err) => {
            outbox.send(Output::End(err.to_string()));
            return Console {
                output,
                handle: None,
            };
        }
    };
    let handle = hub.open(
        |handle| {
            Box::new(Terminal {
                commands,
                deferred: None,
                output: outbox,
                handle,
                pid: 0,
                held: None,
                waiting: false,
                #[cfg(feature = "measure-ui")]
                paused: None,
            })
        },
        connect,
    );
    Console {
        output,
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
            (self.wake)();
        }
        Flow { pause, flush }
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
    pid: u32,
    held: Option<(Held, Step)>,
    /// The tab is reviewing the paste.
    waiting: bool,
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
                self.output.wakes.typed();
                Some(Action::Write)
            }
            Step::Drop => {
                self.held = None;
                None
            }
        }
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
                Input::Write(bytes) => encode_input(&bytes, data),
                Input::Motion(motion) => match motion.take() {
                    Some(bytes) => data.extend_from_slice(bytes.as_slice()),
                    None => continue,
                },
                Input::Resize(w, h) => {
                    let (w, h) = latest_queued_size((w, h), &self.commands, &mut self.deferred);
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
            self.output.wakes.typed();
            return Action::Write;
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
        (self.output.wake)();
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
            Err(err) => err.to_string(),
        };
        self.output.send(Output::End(status));
    }
}

const ESC: &[u8] = b"\x1b[0;0;27;1;0;1_";

pub(super) fn reply(data: Vec<u8>) -> Vec<u8> {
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

fn encode_input(bytes: &PtyBytes, data: &mut Vec<u8>) {
    let input = bytes.as_slice();
    if matches!(bytes, PtyBytes::Inline { .. })
        && matches!(
            input,
            [27, b'[', .., b'u'] | [27, b'[', b'2', b'7', b';', .., b'~']
        )
    {
        debug_assert!(input.len() <= INLINE);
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
    use std::sync::mpsc;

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
            let Some((Output::Data(bytes), _)) = self.outbox.mailbox.take() else {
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
            assert!(!flow.pause && flow.flush.is_some());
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
        assert!(matches!(
            tab.outbox.mailbox.take(),
            Some((Output::End(_), false))
        ));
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
}
