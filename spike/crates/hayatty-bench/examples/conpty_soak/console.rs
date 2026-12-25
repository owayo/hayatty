//! 本体のタブと同じ経路でつないだ端末。1 本のスレッド（[`Hub`]）が、全部の端末を読み書きする。

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::AcqRel, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use hayatty_pty::hub::{Action, Client, Connection, Flow, Flush, Handle, Hub};
use hayatty_pty::{Backend, EnvPlan, SessionOptions};

/// 受け取っていない出力がこの量になったら、その端末を読むのを止める。本体の背面のタブと同じにする。
const FULL: usize = 128 * 1024;
/// 出力の知らせが、頼んだ時刻からこれより遅れたら異常とする。混んだ機械での遅れよりずっと長い。
const LATE: Duration = Duration::from_secs(1);

pub enum Event {
    Output(Vec<u8>),
    /// 出力の知らせが、頼んだ時刻よりこれだけ遅れた。
    Late(Duration),
    /// 終わった。終了コードか、続けられなかった理由。これより後には何も届かない。
    Ended(io::Result<Option<u32>>),
}

enum Command {
    Write(Vec<u8>),
    Resize(u16, u16),
}

/// 開いた端末の数。
static OPENED: AtomicUsize = AtomicUsize::new(0);

/// 入出力のスレッドの側。本体と同じように、届いた出力はためておき、頼んだ時刻に渡す。
struct Tab {
    started: Sender<u32>,
    events: Sender<Event>,
    commands: Receiver<Command>,
    waiting: Arc<AtomicUsize>,
    held: Vec<u8>,
    /// `held` を渡すように頼んだ時刻。
    due: Option<Instant>,
    /// 4 個に 1 個は、表示中のタブと同じにする。本体では多くて 1 個だが、同じ時刻に重なる場合も動かす。
    urgent: bool,
    /// 渡すまでの間、次を読まない。
    rest: bool,
}

impl Client for Tab {
    fn started(&mut self, pid: u32) {
        let _ = self.started.send(pid);
    }

    fn output(&mut self, bytes: &[u8]) -> Flow {
        let waiting = self.waiting.fetch_add(bytes.len(), AcqRel) + bytes.len();
        self.held.extend_from_slice(bytes);
        if waiting >= FULL {
            self.flush();
            return Flow {
                pause: true,
                flush: None,
            };
        }
        let wait = Duration::from_micros(if self.urgent { 400 } else { 16_000 });
        let at = *self.due.get_or_insert_with(|| Instant::now() + wait);
        let rest = self.rest;
        Flow {
            pause: false,
            flush: Some(Flush { at, rest }),
        }
    }

    fn next(&mut self, data: &mut Vec<u8>) -> Action {
        match self.commands.try_recv() {
            Ok(Command::Write(bytes)) => {
                data.extend_from_slice(&bytes);
                Action::Write
            }
            Ok(Command::Resize(cols, rows)) => Action::Resize(cols, rows),
            Err(_) => Action::Wait,
        }
    }

    fn answer(&mut self, _: bool) {}

    fn flush(&mut self) {
        let late = self.due.take().map(|at| at.elapsed());
        if let Some(late) = late.filter(|&late| late > LATE) {
            let _ = self.events.send(Event::Late(late));
        }
        if !self.held.is_empty() {
            let held = std::mem::take(&mut self.held);
            let _ = self.events.send(Event::Output(held));
        }
    }

    fn urgent(&self) -> bool {
        self.urgent
    }

    fn end(mut self: Box<Self>, result: io::Result<Option<u32>>) {
        self.flush();
        let _ = self.events.send(Event::Ended(result));
    }
}

/// 端末を使う側。捨てると、書き手の終了を待たずに閉じる。
pub struct Console {
    handle: Handle,
    commands: Sender<Command>,
    events: Receiver<Event>,
    waiting: Arc<AtomicUsize>,
    pub pid: u32,
}

impl Console {
    pub fn open(
        hub: &Hub,
        backend: &Backend,
        command: String,
        (cols, rows): (u16, u16),
    ) -> Result<Self, String> {
        let (started, pid) = channel();
        let (sender, events) = channel();
        let (commands, receiver) = channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let number = OPENED.fetch_add(1, Relaxed);
        let tab = Tab {
            started,
            events: sender,
            commands: receiver,
            waiting: waiting.clone(),
            held: Vec::new(),
            due: None,
            urgent: number.is_multiple_of(4),
            rest: number % 4 != 1,
        };
        let backend = backend.clone();
        let handle = hub.open(
            |_| Box::new(tab),
            move || {
                let env = EnvPlan::product();
                let mut options = SessionOptions::new(&backend, &command, &env);
                (options.cols, options.rows) = (cols, rows);
                Connection::open(&options)
            },
        );
        match pid.recv() {
            Ok(pid) => Ok(Self {
                handle,
                commands,
                events,
                waiting,
                pid,
            }),
            Err(_) => Err(match events.recv() {
                Ok(Event::Ended(Err(e))) => format!("始められない: {e}"),
                _ => "始められない".to_string(),
            }),
        }
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
        self.handle.notify();
    }

    pub fn write(&self, bytes: &[u8]) {
        self.send(Command::Write(bytes.to_vec()));
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.send(Command::Resize(cols, rows));
    }

    pub fn recv(&self, timeout: Duration) -> Option<Event> {
        let event = self.events.recv_timeout(timeout).ok()?;
        if let Event::Output(bytes) = &event {
            let before = self.waiting.fetch_sub(bytes.len(), AcqRel);
            if before >= FULL && before - bytes.len() < FULL {
                self.handle.resume();
            }
        }
        Some(event)
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.handle.close();
    }
}
