//! One opt-in conversation per approved local MCP connection. The receiver
//! lives in Hayatty. Dropping the owning Share cancels the entire network task.
mod chat;
mod network;
#[cfg(test)]
mod tests;
pub(super) mod tools;
mod wire;

use crate::shell::Wake;
use chat::{Chat, Message, Receipt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Call {
    Open {
        name: String,
        local_ip: Option<Ipv4Addr>,
        join: Option<SocketAddrV4>,
    },
    Status {
        request_id: Option<String>,
    },
    Send {
        request_id: String,
        to: String,
        text: String,
        reply_to: Option<String>,
    },
    Ack {
        message_id: String,
    },
    Wait {
        timeout_ms: u64,
    },
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Contact {
    addr: SocketAddrV4,
    key: [u8; 32],
}

#[derive(Serialize, Deserialize)]
enum Frame {
    Accept,
    Hello {
        name: String,
        port: u16,
        room_id: Option<String>,
    },
    Introduce(Contact),
    Withdraw(String),
    Chat(Message),
    Ack {
        request_id: String,
        receipt: Receipt,
    },
    Ping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirmation {
    Start {
        local: Ipv4Addr,
        join: Option<SocketAddrV4>,
    },
    Dial(SocketAddrV4),
    Match {
        peer: SocketAddrV4,
        code: u128,
    },
}

struct Pending {
    token: u64,
    check: Confirmation,
    answer: oneshot::Sender<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Notice {
    Approval,
    Check { unread: bool },
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Departure {
    Closed,
    Timeout,
    ConnectionError,
}

impl Departure {
    fn from_link(result: &io::Result<()>) -> Self {
        match result {
            Ok(()) => Self::Closed,
            // A normal TCP close ends the read waiting for the next frame.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Self::Closed,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Self::Timeout,
            Err(_) => Self::ConnectionError,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Failure {
    ApprovalDeclinedOrExpired,
    PairingInterrupted,
    InterfaceUnavailable,
    ConnectionTimeout,
    ConnectionRefused,
    ConnectionFailed,
}

impl From<io::ErrorKind> for Failure {
    fn from(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::PermissionDenied => Self::ApprovalDeclinedOrExpired,
            io::ErrorKind::AddrNotAvailable => Self::InterfaceUnavailable,
            io::ErrorKind::TimedOut => Self::ConnectionTimeout,
            io::ErrorKind::ConnectionRefused => Self::ConnectionRefused,
            _ => Self::ConnectionFailed,
        }
    }
}

pub(crate) struct View {
    pub name: String,
    pub address: Option<SocketAddrV4>,
    pub members: Vec<String>,
    pub departed: Vec<(String, Departure)>,
    pub unread: usize,
    pub prompt: Option<(u64, Confirmation)>,
    pub can_reopen: bool,
    pub ended: bool,
    pub failure: Option<Failure>,
    pub full: bool,
    pub missing: usize,
    pub retry: bool,
}

#[derive(Default)]
struct State {
    me: String,
    room_id: Option<String>,
    addr: Option<SocketAddrV4>,
    chat: Chat,
    prompt: Option<Pending>,
    serial: u64,
    stopped: bool,
    failure: Option<Failure>,
    changed: bool,
}

impl State {
    fn full(&self) -> bool {
        self.chat.peers.len() + self.chat.left.len() + self.chat.missing.len() >= chat::PEERS
    }

    fn connection_error(&self) -> bool {
        self.failure.is_some()
            || self.chat.retryable()
            || !self.chat.unreachable.is_empty()
            || self
                .chat
                .left
                .values()
                .any(|(_, reason)| *reason != Departure::Closed)
    }
}

pub(super) struct Shared {
    name: String,
    state: Mutex<State>,
    ready: Condvar,
    connect: tokio::sync::Notify,
    approval: tokio::sync::Mutex<()>,
    wake: Wake,
    until: Instant,
}

// The network task can abandon an approval when the remote closes.
struct Displayed<'a>(&'a Shared);

impl Drop for Displayed<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().prompt = None;
        self.0.notify();
    }
}

impl Shared {
    fn notify(&self) {
        self.state.lock().unwrap().changed = true;
        self.ready.notify_all();
        (self.wake)();
    }

    fn active(&self) -> bool {
        Instant::now() < self.until && !self.state.lock().unwrap().stopped
    }

    async fn confirm(&self, check: Confirmation) -> bool {
        // Start the approval timer when this request is actually displayed.
        // Serialise prompts, including address checks for introductions.
        let _guard = self.approval.lock().await;
        if !self.active() {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut s = self.state.lock().unwrap();
            s.serial += 1;
            s.prompt = Some(Pending {
                token: s.serial,
                check,
                answer: tx,
            });
        }
        let _displayed = Displayed(self);
        self.notify();
        let approved = matches!(
            tokio::time::timeout(Duration::from_secs(120), rx).await,
            Ok(Ok(true))
        );
        approved && self.active()
    }

    pub(super) fn wait(&self, timeout_ms: u64) -> Value {
        let end = (Instant::now() + Duration::from_millis(timeout_ms.min(1000))).min(self.until);
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stopped || Instant::now() >= self.until {
                return json!({"error":"Room ended."});
            }
            if let Some(mut event) = state.chat.next() {
                event["room_id"] = json!(state.room_id);
                return event;
            }
            let timeout = end.saturating_duration_since(Instant::now());
            if timeout.is_zero() {
                return json!({"event":"timeout"});
            }
            state = self.ready.wait_timeout(state, timeout).unwrap().0;
        }
    }
}

pub(super) struct Room {
    pub shared: Arc<Shared>,
    _stop: oneshot::Sender<()>,
}

impl Room {
    pub fn start(
        name: String,
        local_ip: Option<Ipv4Addr>,
        join: Option<SocketAddrV4>,
        until: Instant,
        wake: Wake,
    ) -> io::Result<Self> {
        if !chat::valid_name(&name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let lan = network::Lan::choose(local_ip, join)?;
        Self::launch(name, lan, join, until, wake)
    }

    fn launch(
        name: String,
        lan: network::Lan,
        join: Option<SocketAddrV4>,
        until: Instant,
        wake: Wake,
    ) -> io::Result<Self> {
        // High bits distinguish reopened rooms. Local parity alternates
        // button positions, independently of approvals in other tabs.
        static NEXT_ROOM: AtomicU64 = AtomicU64::new(1);
        let serial = NEXT_ROOM.fetch_add(1, Ordering::Relaxed) << 32;
        let shared = Arc::new(Shared {
            name,
            state: Mutex::new(State {
                serial,
                ..State::default()
            }),
            ready: Condvar::new(),
            connect: tokio::sync::Notify::new(),
            approval: tokio::sync::Mutex::new(()),
            until,
            wake,
        });
        let (stop, rx) = oneshot::channel();
        let task = shared.clone();
        std::thread::Builder::new()
            .name("hayatty-room".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                _ = rx => Ok(()),
                                _ = tokio::time::sleep_until(until.into()) => Ok(()),
                                result = network::run(task.clone(), lan, join) => result,
                            }
                        })
                    });
                {
                    let mut s = task.state.lock().unwrap();
                    if let Err(error) = result {
                        s.failure.get_or_insert_with(|| error.kind().into());
                    }
                    s.stopped = true;
                    s.prompt = None;
                    s.chat = Chat::default();
                    s.addr = None;
                }
                task.notify();
            })?;
        Ok(Self {
            shared,
            _stop: stop,
        })
    }

    pub fn view(&self) -> View {
        let s = self.shared.state.lock().unwrap();
        View {
            name: self.shared.name.clone(),
            address: s.addr,
            unread: s.chat.unread(),
            members: s
                .chat
                .peers
                .iter()
                .map(|(id, p)| format!("{}  ·  {}", p.name, &id[..8]))
                .collect(),
            departed: s
                .chat
                .left
                .iter()
                .map(|(id, (name, reason))| (format!("{name}  ·  {}", &id[..8]), *reason))
                .collect(),
            prompt: s.prompt.as_ref().map(|p| (p.token, p.check)),
            can_reopen: s.stopped && s.room_id.is_none(),
            ended: s.stopped,
            failure: s.failure,
            full: s.full(),
            missing: s.chat.missing.len() + s.chat.unreachable.len(),
            retry: s.chat.retryable(),
        }
    }

    pub fn decide(&self, token: u64, allow: bool) {
        let mut s = self.shared.state.lock().unwrap();
        if s.prompt.as_ref().is_some_and(|p| p.token == token)
            && let Some(p) = s.prompt.take()
        {
            let _ = p.answer.send(allow);
        }
    }

    pub fn notice(&self) -> Option<Notice> {
        let s = self.shared.state.lock().unwrap();
        if s.prompt.is_some() {
            Some(Notice::Approval)
        } else if s.connection_error() {
            Some(Notice::Check {
                unread: s.chat.unread() > 0,
            })
        } else if s.chat.unread() > 0 {
            Some(Notice::Unread)
        } else {
            None
        }
    }

    pub fn reopenable(&self) -> bool {
        let s = self.shared.state.lock().unwrap();
        s.stopped && s.room_id.is_none()
    }

    pub fn retry(&self) {
        self.shared.state.lock().unwrap().chat.retry();
        self.shared.connect.notify_one();
        self.shared.notify();
    }

    pub fn changed(&self) -> bool {
        std::mem::take(&mut self.shared.state.lock().unwrap().changed)
    }

    pub fn call(&self, call: Call) -> Value {
        let mut s = self.shared.state.lock().unwrap();
        if s.stopped && matches!(call, Call::Status { .. }) {
            return json!({"ended":true,"connection_error":s.failure.is_some(),"reason":s.failure,
                "can_reopen":s.room_id.is_none(),"listening":false});
        }
        if s.stopped || Instant::now() >= self.shared.until {
            return json!({"error":"Room ended. Stop sharing and reconnect."});
        }
        let State { me, chat, addr, .. } = &mut *s;
        let unread = chat.unread();
        let mut result = match call {
            Call::Open { .. } => {
                return json!({
                    "error":"Room already requested. To rejoin, stop sharing this tab, reconnect and request room_open again."
                });
            }
            Call::Wait { .. } => unreachable!("wait releases the tab lock"),
            Call::Ack { message_id } => chat.acknowledge(&message_id),
            Call::Send {
                request_id,
                to,
                text,
                reply_to,
            } => chat.send(
                me,
                Message {
                    request_id,
                    to,
                    text,
                    reply_to,
                },
            ),
            Call::Status { request_id } => {
                let mut info = chat.status(me, request_id.as_deref());
                info["listening"] = json!(addr.is_some());
                info["peer_id"] = json!(me);
                info["name"] = json!(self.shared.name);
                info["pending_approval"] = json!(s.prompt.is_some());
                info["connection_error"] = json!(s.connection_error());
                info["ended"] = json!(false);
                info
            }
        };
        result["room_id"] = json!(s.room_id);
        if s.chat.unread() != unread {
            drop(s);
            self.shared.notify();
        }
        result
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stopped = true;
        self.shared.ready.notify_all();
    }
}
