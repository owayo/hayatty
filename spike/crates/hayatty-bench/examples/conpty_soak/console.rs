//! 本体のタブと同じ経路でつないだ端末。1 本のスレッド（[`Hub`]）が、全部の端末を読み書きする。

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::AcqRel};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use hayatty_pty::hub::{Action, Client, Connection, Flow, Handle, Hub};
use hayatty_pty::{Backend, EnvPlan, SessionOptions};

/// 受け取っていない出力がこの量になったら、その端末を読むのを止める。本体の背面のタブと同じにする。
const FULL: usize = 128 * 1024;

pub enum Event {
    Output(Vec<u8>),
    /// 終わった。終了コードか、続けられなかった理由。これより後には何も届かない。
    Ended(io::Result<Option<u32>>),
}

enum Command {
    Write(Vec<u8>),
    Resize(u16, u16),
}

/// 入出力のスレッドの側。
struct Tab {
    started: Sender<u32>,
    events: Sender<Event>,
    commands: Receiver<Command>,
    waiting: Arc<AtomicUsize>,
}

impl Client for Tab {
    fn started(&mut self, pid: u32) {
        let _ = self.started.send(pid);
    }

    fn output(&mut self, bytes: &[u8]) -> Flow {
        let waiting = self.waiting.fetch_add(bytes.len(), AcqRel) + bytes.len();
        let _ = self.events.send(Event::Output(bytes.to_vec()));
        Flow {
            pause: waiting >= FULL,
            flush: None,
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

    fn flush(&mut self) {}

    fn end(self: Box<Self>, result: io::Result<Option<u32>>) {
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
        let tab = Tab {
            started,
            events: sender,
            commands: receiver,
            waiting: waiting.clone(),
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
