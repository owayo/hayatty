//! One local, single-client endpoint per explicitly shared tab.
mod discovery;
pub(super) mod lifetime;
mod proposal;
mod terminal;
use super::room::{Call, Room, View};
use crate::shell::Wake;
use discovery::Announcement;
pub use discovery::list_pending;
use interprocess::ConnectWaitMode;
#[cfg(unix)]
use interprocess::local_socket::{
    ConnectOptions, GenericFilePath, ListenerNonblockingMode, ListenerOptions, Name, Stream,
    prelude::*,
};
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
use interprocess::os::windows::named_pipe::{DuplexPipeStream, pipe_mode::Bytes};
pub use terminal::{Command, Operation, Outcome, Permission};
#[cfg(windows)]
type Stream = DuplexPipeStream<Bytes>;
use proposal::Inbox;
pub(super) use proposal::{COMMAND_CHARS, validate_command};
pub use proposal::{COMMAND_LIMIT, HOST_LIMIT, Proposal, Review, ReviewStatus};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::{
    fd::{AsFd, AsRawFd},
    unix::net::UnixStream,
};
use std::{
    io::{self, ErrorKind, Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub const LIMIT: usize = 8;
const VERIFY_TIME: Duration = Duration::from_secs(5 * 60);
const SESSION_TIME: Duration = Duration::from_secs(900);
const IO_TIME: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 96 * 1024;
const MAX_BODY: usize = 512;
const ROOM_BODY: usize = 12 * 1024;

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(unix)]
fn endpoint(id: &str) -> io::Result<Name<'static>> {
    endpoint_path(id)?.to_fs_name::<GenericFilePath>()
}

fn endpoint_path(id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        Ok(discovery::directory()?.join(id))
    }
    #[cfg(windows)]
    {
        Ok(PathBuf::from(format!(r"\\.\pipe\hayatty-mcp-{id}")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Verify,
    Connected,
    Paused,
    Closed,
}

struct State {
    announcement: Option<Announcement>,
    permission: Permission,
    epoch: u64,
    pending: Option<terminal::Pending>,
    phase: Phase,
    deadline: Instant,
    revision: u64,
    snapshot: Option<Arc<String>>,
    inbox: Option<Box<Inbox>>,
    review_changed: bool,
    room: Option<Room>,
}

impl State {
    fn finish(&mut self) {
        self.phase = Phase::Closed;
        self.announcement = None;
        self.pending = None;
        self.inbox = None;
        self.snapshot = None;
        self.room = None;
    }

    fn phase(&mut self) -> Phase {
        if Instant::now() >= self.deadline {
            self.finish();
        }
        self.phase
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ShareReply<'a> {
    Verify {
        match_code: &'a str,
        instruction: &'static str,
    },
    Paused {
        workspace: usize,
        tab: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<&'static str>,
    },
    Connected {
        workspace: usize,
        tab: usize,
        permission: Permission,
        source: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<&'static str>,
        revision: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        untrusted_output: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        proposal: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        instruction: Option<&'static str>,
    },
}

enum Request {
    Status,
    Read,
    Propose(Proposal),
    Send(Command),
    Room(Call),
}

// Resolve interfaces on the IPC worker, never while holding the UI lock.
// A second, explicit GUI confirmation is required before binding or dialing.
fn room_reply(
    shared: &Mutex<State>,
    call: Call,
    epoch: u64,
    wake: &Wake,
) -> io::Result<Option<(Phase, Vec<u8>)>> {
    let mut state = shared.lock().unwrap();
    let allowed = state.phase() == Phase::Connected
        && state.epoch == epoch
        && state.permission == Permission::Room;
    // Retrying initial participation still needs fresh LAN and peer approval.
    // The original tab deadline remains unchanged.
    if allowed
        && matches!(call, Call::Open { .. })
        && state.room.as_ref().is_some_and(Room::reopenable)
    {
        state.room = None;
    }
    let reply = if !allowed {
        json!({"error":"Requires active room-only permission."})
    } else if let Some(room) = &state.room {
        if let Call::Wait { timeout_ms } = call {
            let session = room.shared.clone();
            drop(state);
            let result = session.wait(timeout_ms);
            state = shared.lock().unwrap();
            if state.phase() != Phase::Connected || state.epoch != epoch {
                return Ok(None);
            }
            result
        } else {
            room.call(call)
        }
    } else if let Call::Open {
        name,
        local_ip,
        join,
    } = call
    {
        let deadline = state.deadline;
        drop(state);
        let result = Room::start(name, local_ip, join, deadline, wake.clone());
        state = shared.lock().unwrap();
        if state.phase() != Phase::Connected || state.epoch != epoch {
            return Ok(None);
        }
        match result {
            Ok(room) => {
                state.room = Some(room);
                state.review_changed = true;
                drop(state);
                wake();
                state = shared.lock().unwrap();
                json!({"status":"pending","instruction":"Confirm addresses and fingerprints in Hayatty. Use room_status."})
            }
            Err(_) => {
                json!({"error":"Check the name, private IPv4 interface and on-link peer address (port >= 1024). Tabs on the same PC cannot connect to each other."})
            }
        }
    } else {
        json!({"error":"Use room_open first."})
    };
    Ok(Some((state.phase(), serde_json::to_vec(&reply)?)))
}

fn encode_reply(
    shared: &Mutex<State>,
    workspace: usize,
    tab: usize,
    code: &str,
    request: Request,
    epoch: u64,
    wake: &Wake,
) -> io::Result<Option<(Phase, Vec<u8>)>> {
    let read = matches!(request, Request::Read);
    let (outcome, proposal) = match request {
        Request::Room(call) => return room_reply(shared, call, epoch, wake),
        Request::Status => (None, None),
        Request::Propose(p) => (None, Some(p)),
        Request::Read => (terminal::request(shared, epoch, None, wake), None),
        Request::Send(cmd) => (terminal::request(shared, epoch, Some(cmd), wake), None),
    };
    // Capture one revision under the lock. Encode directly from that snapshot
    // outside the lock, without copying the selected text into a JSON tree.
    let mut state = shared.lock().unwrap();
    let phase = state.phase();
    let revision = state.revision;
    let permission = state.permission;
    let source = if permission == Permission::Room {
        "room"
    } else if state.snapshot.is_some() {
        "selection"
    } else {
        "screen"
    };
    let snapshot = if phase == Phase::Connected && state.epoch == epoch && read {
        state.snapshot.clone()
    } else {
        None
    };
    let offered = proposal
        .filter(|_| state.epoch == epoch)
        .and_then(|p| state.offer(p).ok());
    let current = state.epoch == epoch;
    drop(state);
    if offered == Some(true) {
        wake();
    }
    let output = match &outcome {
        Some(Outcome::Screen(text)) if current => Some(text.as_str()),
        _ => snapshot.as_ref().map(|s| s.as_str()),
    };
    // A pause cancels pending operations but cannot undo input already queued by the UI.
    let input = matches!(outcome, Some(Outcome::Queued)).then_some("queued");
    let reply = match phase {
        Phase::Verify => ShareReply::Verify {
            match_code: code,
            instruction: "Show this code to the user. Wait for approval in Hayatty.",
        },
        Phase::Paused => ShareReply::Paused {
            workspace,
            tab,
            input,
        },
        Phase::Connected => ShareReply::Connected {
            workspace,
            tab,
            permission,
            source,
            input,
            revision,
            untrusted_output: output,
            proposal: offered.map(|_| "pending_review"),
            instruction: offered.map(
                |_| "For manual review only. Do not assume the command was copied or executed.",
            ),
        },
        _ => return Ok(None),
    };
    let mut bytes = Vec::with_capacity(160 + output.map_or(0, str::len));
    serde_json::to_writer(&mut bytes, &reply)?;
    Ok(Some((phase, bytes)))
}

pub struct Share {
    pub target: String,
    pub code: String,
    state: Arc<Mutex<State>>,
    #[cfg(windows)]
    control: pipe::Control,
    // Interrupt poll on shutdown or when the panel requests a shorter deadline.
    #[cfg(unix)]
    control: UnixStream,
    last: Phase,
}

impl Share {
    #[cfg(test)]
    pub fn start(workspace: usize, tab: usize, text: String, wake: Wake) -> io::Result<Box<Self>> {
        Self::prepare(workspace, tab, Some(text), Permission::default(), wake)
    }

    pub fn prepare(
        workspace: usize,
        tab: usize,
        selection: Option<String>,
        permission: Permission,
        wake: Wake,
    ) -> io::Result<Box<Self>> {
        if permission == Permission::Room && selection.is_some() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut random = [0; 20];
        getrandom::fill(&mut random).map_err(|_| ErrorKind::Other)?;
        let target = format!(
            "{:032x}",
            u128::from_be_bytes(random[..16].try_into().unwrap())
        );
        let code = format!(
            "{:06}",
            u32::from_be_bytes(random[16..].try_into().unwrap()) % 1_000_000
        );
        #[cfg(unix)]
        let listener = ListenerOptions::new()
            .name(endpoint(&target)?)
            .nonblocking(ListenerNonblockingMode::Both)
            .create_sync()?;
        #[cfg(windows)]
        let (listener, control) = pipe::Pipe::create(&endpoint_path(&target)?)?;
        let state = Arc::new(Mutex::new(State {
            announcement: Some(Announcement::new(&target, workspace, tab)?),
            permission,
            epoch: 0,
            pending: None,
            phase: Phase::Waiting,
            deadline: Instant::now() + VERIFY_TIME,
            revision: u64::from(selection.is_some()),
            snapshot: selection.map(Arc::new),
            inbox: None,
            review_changed: false,
            room: None,
        }));
        let shared = Arc::clone(&state);
        let number = code.clone();
        let id = target.clone();
        #[cfg(unix)]
        let (control, stopped) = UnixStream::pair()?;
        #[cfg(unix)]
        control.set_nonblocking(true)?;
        thread::Builder::new()
            .name("mcp-tab".into())
            .spawn(move || {
                discovery::remove_stale();
                let serve = || -> io::Result<()> {
                    #[cfg(windows)]
                    let mut stream = listener.accept(&shared)?;
                    #[cfg(unix)]
                    let mut stream = loop {
                        if shared.lock().unwrap().phase() == Phase::Closed {
                            return Ok(());
                        }
                        match listener.accept() {
                            Ok(s) => break s,
                            Err(e) if pending(&e) => {
                                let interprocess::local_socket::Listener::UdSocket(socket) =
                                    &listener;
                                wait_input(socket, &stopped, &shared)?;
                            }
                            Err(e) => return Err(e),
                        }
                    };
                    #[cfg(unix)]
                    drop(listener);
                    #[cfg(unix)]
                    // SAFETY: geteuid takes no arguments and always succeeds.
                    if stream.peer_creds()?.euid() != Some(unsafe { libc::geteuid() }) {
                        return Err(ErrorKind::PermissionDenied.into());
                    }
                    {
                        let mut access = shared.lock().unwrap();
                        if access.phase() != Phase::Waiting {
                            return Ok(());
                        }
                        access.announcement = None;
                        access.phase = Phase::Verify;
                    }
                    wake();
                    loop {
                        {
                            let mut access = shared.lock().unwrap();
                            if access.phase() == Phase::Closed {
                                return Ok(());
                            }
                            if access.expire_review() {
                                drop(access);
                                wake();
                            }
                        }
                        let mut request = [0];
                        #[cfg(windows)]
                        let (result, epoch) = stream.receive(&shared, &mut request);
                        #[cfg(unix)]
                        let (result, epoch) = {
                            let access = shared.lock().unwrap();
                            (SocketReader(&stream).read(&mut request), access.epoch)
                        };
                        match result {
                            Ok(1) if matches!(request[0], b'S' | b'R' | b'P' | b'W' | b'M') => {}
                            #[cfg(unix)]
                            Err(e) if pending(&e) => {
                                let Stream::UdSocket(socket) = &stream;
                                wait_input(socket, &stopped, &shared)?;
                                continue;
                            }
                            #[cfg(windows)]
                            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                            _ => return Ok(()),
                        }
                        let request = if matches!(request[0], b'P' | b'W' | b'M') {
                            let deadline = Instant::now() + IO_TIME;
                            #[cfg(unix)]
                            let mut reader = SocketReader(&stream);
                            #[cfg(windows)]
                            let mut reader = stream.reader(&shared, deadline);
                            let limit = if request[0] == b'M' {
                                ROOM_BODY
                            } else {
                                MAX_BODY
                            };
                            let bytes = read_frame(&mut reader, limit, deadline)?;
                            if request[0] == b'M' {
                                Request::Room(serde_json::from_slice(&bytes)?)
                            } else if request[0] == b'P' {
                                Request::Propose(serde_json::from_slice(&bytes)?)
                            } else {
                                let command: Command = serde_json::from_slice(&bytes)?;
                                if command.target_id != id {
                                    return Err(ErrorKind::InvalidInput.into());
                                }
                                Request::Send(command)
                            }
                        } else if request[0] == b'R' {
                            Request::Read
                        } else {
                            Request::Status
                        };
                        let Some((phase, bytes)) =
                            encode_reply(&shared, workspace, tab, &number, request, epoch, &wake)?
                        else {
                            return Ok(());
                        };
                        let deadline = Instant::now() + IO_TIME;
                        for chunk in [&(bytes.len() as u32).to_be_bytes()[..], &bytes] {
                            let mut rest = chunk;
                            while !rest.is_empty() {
                                if Instant::now() >= deadline {
                                    return Err(ErrorKind::TimedOut.into());
                                }
                                let part = &rest[..rest.len().min(4096)];
                                #[cfg(windows)]
                                let result = stream.write_chunk(&shared, phase, deadline, part);
                                #[cfg(unix)]
                                let result = {
                                    // Serialize each nonblocking write with pause and stop.
                                    let mut access = shared.lock().unwrap();
                                    if access.phase() != phase {
                                        return Ok(());
                                    }
                                    stream.write(part)
                                };
                                match result {
                                    Ok(0) => return Ok(()),
                                    Ok(n) => rest = &rest[n..],
                                    // Windows waits for completion in write_chunk. Never
                                    // replay an aborted write or retry a closed pipe.
                                    #[cfg(unix)]
                                    Err(e) if pending(&e) => retry(deadline)?,
                                    Err(e) => return Err(e),
                                }
                            }
                        }
                    }
                };
                let _ = serve();
                shared.lock().unwrap().finish();
                wake();
            })?;
        Ok(Box::new(Self {
            target,
            code,
            state,
            control,
            last: Phase::Waiting,
        }))
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase()
    }

    pub fn revision(&self) -> u64 {
        self.state.lock().unwrap().revision
    }

    /// パネルでの確認用。AI 側の読み取り許可や期限は変更しない。
    pub(crate) fn local_snapshot(&self) -> Option<(u64, Arc<String>)> {
        let mut state = self.state.lock().unwrap();
        if state.phase() == Phase::Closed {
            return None;
        }
        Some((state.revision, Arc::clone(state.snapshot.as_ref()?)))
    }

    pub fn replace_selection(&self, revision: u64, text: String) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.phase() != Phase::Connected
            || state.revision != revision
            || state.snapshot.is_none()
        {
            return false;
        }
        state.inbox = None;
        state.snapshot = Some(Arc::new(text));
        state.revision += 1;
        true
    }

    pub fn room_view(&self) -> Option<View> {
        let mut s = self.state.lock().unwrap();
        if s.phase() != Phase::Connected {
            return None;
        }
        s.room.as_ref().map(Room::view)
    }

    pub fn room_notice(&self) -> Option<super::room::Notice> {
        self.phase_with_notice().1
    }

    pub fn phase_with_notice(&self) -> (Phase, Option<super::room::Notice>) {
        let mut s = self.state.lock().unwrap();
        let phase = s.phase();
        (phase, s.room.as_ref().and_then(Room::notice))
    }

    pub fn retry_room(&self) {
        let mut s = self.state.lock().unwrap();
        if s.phase() == Phase::Connected
            && let Some(room) = &s.room
        {
            room.retry();
        }
    }

    pub fn decide_room(&self, token: u64, allow: bool) {
        let mut s = self.state.lock().unwrap();
        if s.phase() == Phase::Connected
            && let Some(room) = &s.room
        {
            room.decide(token, allow);
        }
    }

    pub fn changed(&mut self) -> bool {
        let mut state = self.state.lock().unwrap();
        let phase = state.phase();
        let review = std::mem::take(&mut state.review_changed)
            | state.room.as_ref().is_some_and(Room::changed);
        std::mem::replace(&mut self.last, phase) != phase || review
    }

    pub fn transition(&self, next: Phase) {
        let mut state = self.state.lock().unwrap();
        if state.permission == Permission::Room && next == Phase::Paused {
            return;
        }
        match (state.phase(), next) {
            (Phase::Verify, Phase::Connected) => state.deadline = Instant::now() + SESSION_TIME,
            (Phase::Connected, Phase::Paused)
            | (Phase::Paused, Phase::Connected)
            | (_, Phase::Closed) => {}
            _ => return,
        }
        if next == Phase::Closed {
            state.finish();
        } else {
            state.phase = next;
            state.epoch += 1;
            state.pending = None;
            state.inbox = None;
        }
        drop(state);
        self.interrupt_wait();
    }

    fn interrupt_wait(&self) {
        #[cfg(windows)]
        self.control.signal();
        #[cfg(unix)]
        {
            // A full control socket already has a notification pending.
            let _ = (&self.control).write_all(&[1]);
        }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.transition(Phase::Closed);
    }
}

#[cfg(unix)]
fn wait_input(
    socket: &impl AsFd,
    mut stopped: &UnixStream,
    state: &Mutex<State>,
) -> io::Result<()> {
    let deadline = {
        let state = state.lock().unwrap();
        state.inbox.as_ref().map_or(state.deadline, |b| b.deadline)
    };
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .max(1) as i32;
    let mut fds = [socket.as_fd(), stopped.as_fd()].map(|fd| libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    // SAFETY: both descriptors are borrowed for the call. poll writes only to these two entries.
    if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    } else if fds[1].revents & libc::POLLIN != 0 {
        let _ = stopped.read(&mut [0; 64])?;
    }
    Ok(())
}

fn pending(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
        || (cfg!(windows) && e.raw_os_error() == Some(232)) // ERROR_NO_DATA
}

fn retry(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(ErrorKind::TimedOut.into());
    }
    thread::sleep(Duration::from_millis(3));
    Ok(())
}

pub struct Connection {
    pub id: String,
    stream: Stream,
}

impl Connection {
    pub fn open(id: &str) -> io::Result<Self> {
        #[cfg(unix)]
        let stream = ConnectOptions::new()
            .name(endpoint(id)?)
            .nonblocking_stream(true)
            .wait_mode(ConnectWaitMode::Timeout(IO_TIME))
            .connect_sync()?;
        #[cfg(windows)]
        let stream = {
            // The local socket adapter in interprocess 2.4.11 ignores wait_mode.
            // A busy single-client pipe will never accept a second client.
            let pipe = Stream::connect_by_path_with_wait_mode(
                endpoint_path(id)?,
                ConnectWaitMode::Timeout(Duration::ZERO),
            )?;
            pipe.set_nonblocking(true)?;
            pipe
        };
        Ok(Self {
            id: id.into(),
            stream,
        })
    }

    pub fn request(&mut self, read: bool) -> io::Result<Value> {
        self.exchange(if read { b"R" } else { b"S" })
    }

    pub fn propose(&mut self, proposal: &Proposal) -> io::Result<Value> {
        self.send_frame(b'P', proposal)
    }

    pub fn send_command(&mut self, command: &Command) -> io::Result<Value> {
        self.send_frame(b'W', command)
    }

    pub fn room(&mut self, call: &Call) -> io::Result<Value> {
        self.send_frame(b'M', call)
    }

    fn send_frame(&mut self, kind: u8, body: &impl serde::Serialize) -> io::Result<Value> {
        let mut frame = Vec::with_capacity(MAX_BODY + 5);
        frame.extend_from_slice(&[kind, 0, 0, 0, 0]);
        serde_json::to_writer(&mut frame, body)?;
        let len = frame.len() - 5;
        let limit = if kind == b'M' { ROOM_BODY } else { MAX_BODY };
        if len > limit {
            return Err(ErrorKind::InvalidInput.into());
        }
        frame[1..5].copy_from_slice(&(len as u32).to_be_bytes());
        self.exchange(&frame)
    }

    #[cfg(unix)]
    fn await_room_reply(&self, deadline: Instant) -> io::Result<()> {
        let Stream::UdSocket(socket) = &self.stream;
        let mut fd = libc::pollfd {
            fd: socket.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as i32;
        // SAFETY: the socket stays open and fd is a single initialized poll descriptor.
        match unsafe { libc::poll(&mut fd, 1, millis) } {
            0 => Err(ErrorKind::TimedOut.into()),
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    #[cfg(windows)]
    fn await_room_reply(&self, deadline: Instant) -> io::Result<()> {
        let mut delay = Duration::from_millis(2);
        while Instant::now() < deadline {
            if pipe_available(&self.stream)? > 0 {
                return Ok(());
            }
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(50));
        }
        Err(ErrorKind::TimedOut.into())
    }

    fn exchange(&mut self, request: &[u8]) -> io::Result<Value> {
        let deadline = Instant::now() + IO_TIME;
        let mut rest = request;
        while !rest.is_empty() {
            if Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            match self.stream.write(&rest[..rest.len().min(1024)]) {
                // A nonblocking Windows byte pipe can accept zero bytes when
                // full. Keep the original deadline and retry only the unwritten tail.
                #[cfg(windows)]
                Ok(0) => {
                    pipe_available(&self.stream)?;
                    retry(deadline)?;
                }
                #[cfg(not(windows))]
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => rest = &rest[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    retry(deadline)?;
                }
                Err(e) => return Err(e),
            }
        }
        // A room_wait can hold the reply for a full second. Avoid retrying
        // at the 3 ms interval used for partial frames during this time.
        if request.first() == Some(&b'M') {
            self.await_room_reply(deadline)?;
        }
        let bytes = read_frame(&mut SocketReader(&self.stream), MAX_REPLY, deadline)?;
        let mut response: Value = serde_json::from_slice(&bytes)?;
        let object = response.as_object_mut().ok_or(ErrorKind::InvalidData)?;
        object.insert("target_id".into(), json!(self.id));
        Ok(response)
    }
}

#[cfg(windows)]
fn pipe_available(stream: &Stream) -> io::Result<u32> {
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    let mut available = 0;
    // SAFETY: the borrowed pipe stays open. Only available is written.
    let ok = unsafe {
        PeekNamedPipe(
            stream.as_handle().as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

struct SocketReader<'a>(&'a Stream);

impl Read for SocketReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        #[cfg(windows)]
        // interprocess maps both ERROR_NO_DATA and a broken pipe to EOF.
        // A successful peek means the pipe is still open.
        if n == 0 && !buf.is_empty() && pipe_available(self.0).is_ok() {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(n)
    }
}

fn read_frame(stream: &mut impl Read, limit: usize, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut receive = |mut buf: &mut [u8]| -> io::Result<()> {
        while !buf.is_empty() {
            if Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            match stream.read(buf) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => buf = &mut buf[n..],
                Err(e) if pending(&e) => retry(deadline)?,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    let mut size = [0; 4];
    receive(&mut size)?;
    let len = u32::from_be_bytes(size) as usize;
    if len > limit {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    receive(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_minutes_cover_both_discovery_and_verification() {
        let started = Instant::now();
        let share = Share::start(1, 1, "sample".into(), Arc::new(|| {})).unwrap();
        let deadline = share.state.lock().unwrap().deadline;
        assert!(deadline >= started + Duration::from_secs(300));
        assert!(deadline <= Instant::now() + Duration::from_secs(300));
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        let mut state = share.state.lock().unwrap();
        assert_eq!(state.deadline, deadline);
        state.deadline = Instant::now();
        drop(state);
        share.transition(Phase::Connected);
        assert_eq!(share.phase(), Phase::Closed);
        assert!(client.request(true).is_err());
    }

    #[test]
    fn pending_input_cannot_survive_pause_resume_or_expiry() {
        for expire in [false, true] {
            let (tx, rx) = std::sync::mpsc::channel();
            let share = Share::prepare(
                1,
                2,
                None,
                Permission::WriteAndSend,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
            .unwrap();
            let mut client = Connection::open(&share.target).unwrap();
            assert_eq!(client.request(false).unwrap()["status"], "verify");
            rx.recv_timeout(IO_TIME).unwrap();
            share.transition(Phase::Connected);
            let command = Command {
                target_id: share.target.clone(),
                command: "echo sample".into(),
                enter: true,
            };
            let response = thread::spawn(move || client.send_command(&command));
            rx.recv_timeout(IO_TIME).unwrap();
            assert!(share.state.lock().unwrap().pending.is_some());
            if expire {
                share.state.lock().unwrap().deadline = Instant::now();
            } else {
                share.transition(Phase::Paused);
                share.transition(Phase::Connected);
            }
            share.service(|_| panic!("revoked command reached the terminal"));
            assert!(
                !response
                    .join()
                    .unwrap()
                    .is_ok_and(|r| r["input"] == "queued")
            );
        }
    }

    #[test]
    fn busy_endpoint_rejects_a_second_client_without_waiting_for_the_first() {
        let share = Share::start(1, 1, "text".into(), Arc::new(|| {})).unwrap();
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        share.transition(Phase::Connected);
        let id = share.target.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(Connection::open(&id).is_err());
        });
        assert!(rx.recv_timeout(IO_TIME).unwrap());
        assert_eq!(client.request(true).unwrap()["untrusted_output"], "text");
    }

    #[cfg(windows)]
    #[test]
    fn pipe_wait_ends_on_expiry_or_stop_during_a_partial_frame() {
        for partial in [false, true] {
            let (tx, rx) = std::sync::mpsc::channel();
            let share = Share::start(
                1,
                1,
                "text".into(),
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
            .unwrap();
            let mut client = Connection::open(&share.target).unwrap();
            rx.recv_timeout(IO_TIME).unwrap();
            if partial {
                client.stream.write_all(b"P\x00").unwrap();
                share.transition(Phase::Closed);
            } else {
                share.state.lock().unwrap().deadline = Instant::now() + Duration::from_millis(30);
                share.interrupt_wait();
            }
            rx.recv_timeout(IO_TIME / 2).unwrap();
            assert_eq!(share.phase(), Phase::Closed);
            assert!(client.request(false).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_full_pipe_does_not_delay_stop_or_disconnect() {
        for stop in [true, false] {
            let (tx, rx) = std::sync::mpsc::channel();
            let share = Share::start(
                1,
                1,
                "x".repeat(32 * 1024),
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
            .unwrap();
            let mut client = Connection::open(&share.target).unwrap();
            assert_eq!(client.request(false).unwrap()["status"], "verify");
            rx.recv_timeout(IO_TIME).unwrap();
            share.transition(Phase::Connected);
            // Do not drain the reply. After the header and three chunks, a fourth
            // 4 KiB write cannot fit in the pipe until the client reads.
            client.stream.write_all(b"R").unwrap();
            let end = Instant::now() + IO_TIME;
            while pipe_available(&client.stream).unwrap() < 12 * 1024 {
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(1));
            }
            if stop {
                share.transition(Phase::Closed);
            } else {
                drop(client);
            }
            // The worker wakes the UI on exit, well before the frame deadline.
            rx.recv_timeout(IO_TIME / 2).unwrap();
            assert_eq!(share.phase(), Phase::Closed);
        }
    }

    #[test]
    fn idle_connection_can_send_its_first_request_then_disconnect() {
        let (tx, rx) = std::sync::mpsc::channel();
        let share = Share::start(
            1,
            1,
            "text".into(),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let mut client = Connection::open(&share.target).unwrap();
        rx.recv_timeout(IO_TIME).unwrap();
        let mut reader = SocketReader(&client.stream);
        assert!(pending(&reader.read(&mut [0]).unwrap_err()));
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        drop(client);
        rx.recv_timeout(IO_TIME).unwrap();
        assert_eq!(share.phase(), Phase::Closed);
    }

    #[test]
    fn review_times_out_while_client_is_idle_without_stopping_the_share() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut share = Share::start(
            1,
            1,
            "text".into(),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        share.transition(Phase::Connected);
        assert!(share.changed());
        let review = share.invite().unwrap();
        let expiry = share.state.lock().unwrap().deadline;
        {
            let mut state = share.state.lock().unwrap();
            let inbox = state.inbox.as_mut().unwrap();
            assert!(inbox.deadline < expiry);
            inbox.deadline = Instant::now() + Duration::from_millis(20);
        }
        share.interrupt_wait();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(review.status(), ReviewStatus::Ended));
        assert!(share.changed());
        assert!(!share.changed());
        assert_eq!(share.state.lock().unwrap().deadline, expiry);
        assert_eq!(client.request(true).unwrap()["untrusted_output"], "text");
        let next = share.invite().unwrap();
        drop(review);
        assert!(matches!(next.status(), ReviewStatus::Waiting));
    }

    #[test]
    fn partial_and_oversized_frames_never_block_or_allocate_the_reported_size() {
        for malformed in [&[0u8, 0, 0][..], &[0, 0, 0, 2, 1], &[255; 4]] {
            let mut reader = malformed;
            assert!(read_frame(&mut reader, MAX_BODY, Instant::now() + IO_TIME).is_err());
        }
        assert!(read_frame(&mut &[0u8; 4][..], MAX_BODY, Instant::now()).is_err());
    }

    #[test]
    fn inspecting_a_snapshot_is_local_and_does_not_extend_access() {
        let share = Share::start(1, 1, "one".into(), Arc::new(|| {})).unwrap();
        let (rev, snapshot) = share.local_snapshot().unwrap();
        assert_eq!((rev, snapshot.as_str()), (1, "one"));
        assert_eq!(share.phase(), Phase::Waiting);
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(true).unwrap()["status"], "verify");
        assert!(Arc::ptr_eq(&snapshot, &share.local_snapshot().unwrap().1));
        assert!(
            client
                .request(true)
                .unwrap()
                .get("untrusted_output")
                .is_none()
        );
        share.transition(Phase::Connected);
        let deadline = share.state.lock().unwrap().deadline;
        assert!(share.replace_selection(rev, "two".into()));
        share.transition(Phase::Paused);
        let (rev, current) = share.local_snapshot().unwrap();
        assert_eq!((rev, current.as_str()), (2, "two"));
        assert_eq!(client.request(true).unwrap()["status"], "paused");
        assert_eq!(share.state.lock().unwrap().deadline, deadline);
        share.state.lock().unwrap().deadline = Instant::now();
        assert!(share.local_snapshot().is_none());
    }

    #[test]
    fn updates_keep_the_original_deadline_and_invalidate_old_requests() {
        let share = Share::start(1, 1, "one".into(), Arc::new(|| {})).unwrap();
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        assert!(!share.replace_selection(1, "unapproved".into()));
        share.transition(Phase::Connected);
        let expires = share.state.lock().unwrap().deadline;
        let review = share.invite().unwrap();
        assert!(share.replace_selection(1, "two".into()));
        assert!(matches!(review.status(), ReviewStatus::Ended));
        assert!(!share.replace_selection(1, "stale".into()));
        assert_eq!(share.state.lock().unwrap().deadline, expires);
        share.transition(Phase::Paused);
        assert!(!share.replace_selection(2, "paused".into()));
        share.transition(Phase::Connected);
        let reply = client.request(true).unwrap();
        assert_eq!(reply["revision"], 2);
        assert_eq!(reply["untrusted_output"], "two");
        share.state.lock().unwrap().deadline = Instant::now();
        assert!(!share.replace_selection(2, "expired".into()));
    }

    #[test]
    fn deadline_expires_even_while_paused_and_cannot_be_extended() {
        let share = Share::start(1, 1, "data".into(), Arc::new(|| {})).unwrap();
        let mut client = Connection::open(&share.target).unwrap();
        assert_eq!(client.request(false).unwrap()["status"], "verify");
        share.transition(Phase::Connected);
        let deadline = share.state.lock().unwrap().deadline;
        share.transition(Phase::Paused);
        share.transition(Phase::Connected);
        assert_eq!(share.state.lock().unwrap().deadline, deadline);
        share.transition(Phase::Paused);
        share.state.lock().unwrap().deadline = Instant::now();
        share.transition(Phase::Connected);
        assert_eq!(share.phase(), Phase::Closed);
        assert!(client.request(true).is_err());
    }

    #[test]
    fn stop_releases_unclaimed_listener_and_drops_payload() {
        let (tx, rx) = std::sync::mpsc::channel();
        let share = Share::start(
            1,
            1,
            "data".into(),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let id = share.target.clone();
        drop(share);
        assert!(
            !list_pending().unwrap()["tabs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["target_id"] == id)
        );
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(Connection::open(&id).is_err());
    }
}
