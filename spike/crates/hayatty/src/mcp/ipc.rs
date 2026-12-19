//! One local, single-client endpoint per explicitly shared selection.
use crate::shell::Wake;
use interprocess::{
    ConnectWaitMode,
    local_socket::{
        ConnectOptions, ListenerNonblockingMode, ListenerOptions, Name, Stream, prelude::*,
    },
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::{
    fd::{AsFd, AsRawFd},
    unix::net::UnixStream,
};
use std::{
    io::{self, ErrorKind, Read, Write},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub const LIMIT: usize = 8;
const VERIFY_TIME: Duration = Duration::from_secs(120);
const SESSION_TIME: Duration = Duration::from_secs(900);
const IO_TIME: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 96 * 1024;

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn endpoint(id: &str) -> io::Result<Name<'static>> {
    if !valid_id(id) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        use std::{fs, path::PathBuf};
        // SAFETY: geteuid takes no arguments and always succeeds.
        let uid = unsafe { libc::geteuid() };
        let dir = PathBuf::from(format!("/tmp/hayatty-mcp-{uid}"));
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        dir.join(id)
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
    }
    #[cfg(windows)]
    {
        format!("hayatty-mcp-{id}").to_ns_name::<interprocess::local_socket::GenericNamespaced>()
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
    phase: Phase,
    deadline: Instant,
}

impl State {
    fn phase(&mut self) -> Phase {
        if Instant::now() >= self.deadline {
            self.phase = Phase::Closed;
        }
        self.phase
    }
}

pub struct Share {
    pub target: String,
    pub code: String,
    state: Arc<Mutex<State>>,
    #[cfg(windows)]
    worker: thread::Thread,
    // Closing this end releases poll even when the client never sends another byte.
    #[cfg(unix)]
    _cancel: UnixStream,
    last: Phase,
}

impl Share {
    pub fn start(workspace: usize, tab: usize, text: String, wake: Wake) -> io::Result<Box<Self>> {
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
        let opts = ListenerOptions::new()
            .name(endpoint(&target)?)
            .nonblocking(ListenerNonblockingMode::Both);
        #[cfg(windows)]
        let opts = {
            use interprocess::os::windows::{
                local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
            };
            opts.security_descriptor(SecurityDescriptor::deserialize(widestring::u16cstr!(
                "D:P(A;;GA;;;OW)"
            ))?)
        };
        let listener = opts.create_sync()?;
        let state = Arc::new(Mutex::new(State {
            phase: Phase::Waiting,
            deadline: Instant::now() + VERIFY_TIME,
        }));
        let shared = Arc::clone(&state);
        let number = code.clone();
        #[cfg(unix)]
        let (cancel, stopped) = UnixStream::pair()?;
        let _worker = thread::Builder::new().name("mcp-selection".into()).spawn(move || {
            let serve = || -> io::Result<()> {
                let mut stream = loop {
                    if shared.lock().unwrap().phase() == Phase::Closed {
                        return Ok(());
                    }
                    match listener.accept() {
                        Ok(s) => break s,
                        Err(e) if pending(&e) => {
                            #[cfg(unix)]
                            {
                                let interprocess::local_socket::Listener::UdSocket(socket) = &listener;
                                wait_input(socket, &stopped, &shared)?;
                            }
                            #[cfg(windows)]
                            thread::park_timeout(Duration::from_millis(200));
                        }
                        Err(e) => return Err(e),
                    }
                };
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
                    access.phase = Phase::Verify;
                }
                wake();
                loop {
                    if shared.lock().unwrap().phase() == Phase::Closed {
                        return Ok(());
                    }
                    let mut request = [0];
                    match stream.read(&mut request) {
                        Ok(1) if matches!(request[0], b'S' | b'R') => {}
                        Err(e) if pending(&e) => {
                            #[cfg(unix)]
                            {
                                let Stream::UdSocket(socket) = &stream;
                                wait_input(socket, &stopped, &shared)?;
                            }
                            #[cfg(windows)]
                            thread::park_timeout(Duration::from_millis(100));
                            continue;
                        }
                        _ => return Ok(()),
                    }
                    let phase = shared.lock().unwrap().phase();
                    let mut reply = match phase {
                        Phase::Verify => json!({"status":"verify", "match_code":number,
                            "instruction":"Show this code to the user. Wait for approval in Hayatty."}),
                        Phase::Paused => json!({"status":"paused", "workspace":workspace, "tab":tab}),
                        Phase::Connected => json!({"status":"connected", "workspace":workspace, "tab":tab}),
                        _ => return Ok(()),
                    };
                    if phase == Phase::Connected && request[0] == b'R' {
                        reply["untrusted_output"] = json!(text);
                    }
                    let bytes = serde_json::to_vec(&reply)?;
                    let deadline = Instant::now() + IO_TIME;
                    for chunk in [&(bytes.len() as u32).to_be_bytes()[..], &bytes] {
                        let mut rest = chunk;
                        while !rest.is_empty() {
                            if Instant::now() >= deadline {
                                return Err(ErrorKind::TimedOut.into());
                            }
                            // Serialize each nonblocking write with pause and stop.
                            let mut access = shared.lock().unwrap();
                            if access.phase() != phase {
                                return Ok(());
                            }
                            let result = stream.write(&rest[..rest.len().min(4096)]);
                            drop(access);
                            match result {
                                Ok(0) if cfg!(windows) => retry(deadline)?,
                                Ok(0) => return Ok(()),
                                Ok(n) => rest = &rest[n..],
                                Err(e) if pending(&e) => retry(deadline)?,
                                Err(e) => return Err(e),
                            }
                        }
                    }
                }
            };
            let _ = serve();
            shared.lock().unwrap().phase = Phase::Closed;
            wake();
        })?;
        Ok(Box::new(Self {
            target,
            code,
            state,
            #[cfg(windows)]
            worker: _worker.thread().clone(),
            #[cfg(unix)]
            _cancel: cancel,
            last: Phase::Waiting,
        }))
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase()
    }

    pub fn changed(&mut self) -> bool {
        let phase = self.phase();
        std::mem::replace(&mut self.last, phase) != phase
    }

    pub fn transition(&self, next: Phase) {
        let mut state = self.state.lock().unwrap();
        match (state.phase(), next) {
            (Phase::Verify, Phase::Connected) => state.deadline = Instant::now() + SESSION_TIME,
            (Phase::Connected, Phase::Paused)
            | (Phase::Paused, Phase::Connected)
            | (_, Phase::Closed) => {}
            _ => return,
        }
        state.phase = next;
        #[cfg(windows)]
        self.worker.unpark();
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.transition(Phase::Closed);
    }
}

#[cfg(unix)]
fn wait_input(socket: &impl AsFd, stopped: &UnixStream, state: &Mutex<State>) -> io::Result<()> {
    let deadline = state.lock().unwrap().deadline;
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
        let stream = ConnectOptions::new()
            .name(endpoint(id)?)
            .nonblocking_stream(true)
            .wait_mode(ConnectWaitMode::Timeout(IO_TIME))
            .connect_sync()?;
        Ok(Self {
            id: id.into(),
            stream,
        })
    }

    pub fn request(&mut self, read: bool) -> io::Result<Value> {
        let deadline = Instant::now() + IO_TIME;
        let op = if read { b'R' } else { b'S' };
        self.stream.write_all(&[op])?;
        let mut receive = |mut buf: &mut [u8]| -> io::Result<()> {
            while !buf.is_empty() {
                if Instant::now() >= deadline {
                    return Err(ErrorKind::TimedOut.into());
                }
                match self.stream.read(buf) {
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
        if len > MAX_REPLY {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; len];
        receive(&mut bytes)?;
        let mut response: Value = serde_json::from_slice(&bytes)?;
        let object = response.as_object_mut().ok_or(ErrorKind::InvalidData)?;
        object.insert("target_id".into(), json!(self.id));
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(Connection::open(&id).is_err());
    }
}
