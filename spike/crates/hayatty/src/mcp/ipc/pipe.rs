//! One outstanding operation per shared tab. Only the worker owns the pipe.
use super::{Phase, State};
use interprocess::os::windows::security_descriptor::{AsSecurityDescriptor, SecurityDescriptor};
use std::{
    io::{self, ErrorKind, Read},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
        WAIT_FAILED, WAIT_OBJECT_0,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
        WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS},
        Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects},
    },
};

fn event(manual: bool) -> io::Result<OwnedHandle> {
    // SAFETY: unnamed, non-inheritable event. A successful call transfers ownership.
    unsafe {
        let raw = CreateEventW(null(), manual.into(), 0, null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

pub(super) struct Control(Arc<OwnedHandle>);

impl Control {
    pub(super) fn signal(&self) {
        // SAFETY: the event stays open even if the worker has already exited.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

pub(super) struct Pipe {
    pipe: OwnedHandle,
    ready: OwnedHandle,
    control: Arc<OwnedHandle>,
}

enum Operation<'a> {
    Connect,
    Read(&'a mut [u8]),
    Write(Phase, &'a [u8]),
}

impl Pipe {
    pub(super) fn create(path: &Path) -> io::Result<(Self, Control)> {
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let sd = SecurityDescriptor::deserialize(widestring::u16cstr!("D:P(A;;GA;;;OW)"))?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.as_sd().cast_mut(),
            bInheritHandle: 0,
        };
        // SAFETY: name is terminated and the owner-only descriptor outlives creation.
        let pipe = unsafe {
            let raw = CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16 * 1024,
                1024,
                0,
                &attrs,
            );
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(raw)
        };
        let control = Arc::new(event(false)?);
        Ok((
            Self {
                pipe,
                ready: event(true)?,
                control: control.clone(),
            },
            Control(control),
        ))
    }

    pub(super) fn accept(mut self, shared: &Mutex<State>) -> io::Result<Self> {
        self.run(shared, None, Operation::Connect)?;
        Ok(self)
    }

    pub(super) fn receive(
        &mut self,
        shared: &Mutex<State>,
        byte: &mut [u8; 1],
    ) -> (io::Result<usize>, u64) {
        let result = self.run(shared, None, Operation::Read(byte));
        (result, shared.lock().unwrap().epoch)
    }

    pub(super) fn reader<'a>(
        &'a mut self,
        shared: &'a Mutex<State>,
        deadline: Instant,
    ) -> impl Read + 'a {
        Reader {
            pipe: self,
            shared,
            deadline,
        }
    }

    pub(super) fn write_chunk(
        &mut self,
        shared: &Mutex<State>,
        phase: Phase,
        deadline: Instant,
        buf: &[u8],
    ) -> io::Result<usize> {
        self.run(shared, Some(deadline), Operation::Write(phase, buf))
    }

    fn run(
        &mut self,
        shared: &Mutex<State>,
        frame: Option<Instant>,
        op: Operation<'_>,
    ) -> io::Result<usize> {
        let file = self.pipe.as_raw_handle();
        let events = [self.ready.as_raw_handle(), self.control.as_raw_handle()];
        let mut ov = OVERLAPPED {
            hEvent: events[0],
            ..Default::default()
        };
        let mut state = shared.lock().unwrap();
        let phase = state.phase();
        if phase == Phase::Closed || matches!(op, Operation::Write(p, _) if p != phase) {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        let deadline = match frame {
            Some(end) => end.min(state.deadline),
            None => state.inbox.as_ref().map_or(state.deadline, |i| i.deadline),
        };
        let writing = matches!(op, Operation::Write(..));
        let epoch = state.epoch;
        // SAFETY: the worker uses one manual-reset completion event exclusively. The
        // stack OVERLAPPED and borrowed frame stay in place through the final wait,
        // including when cancellation loses a race with successful completion.
        unsafe {
            if ResetEvent(events[0]) == 0 {
                return Err(io::Error::last_os_error());
            }
            let connect = matches!(op, Operation::Connect);
            let started = match op {
                Operation::Connect => ConnectNamedPipe(file, &raw mut ov),
                Operation::Read(buf) => ReadFile(
                    file,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    null_mut(),
                    &raw mut ov,
                ),
                Operation::Write(_, buf) => WriteFile(
                    file,
                    buf.as_ptr(),
                    buf.len() as u32,
                    null_mut(),
                    &raw mut ov,
                ),
            };
            let pending = if started == 0 {
                let e = io::Error::last_os_error();
                match e.raw_os_error().map(|n| n as u32) {
                    Some(ERROR_PIPE_CONNECTED) if connect => return Ok(0),
                    Some(ERROR_IO_PENDING) => true,
                    _ => return Err(e),
                }
            } else {
                false
            };
            drop(state);
            let mut failure = None;
            if pending {
                loop {
                    let timeout = deadline
                        .saturating_duration_since(Instant::now())
                        .as_nanos()
                        .div_ceil(1_000_000) as u32;
                    let result = WaitForMultipleObjects(2, events.as_ptr(), 0, timeout);
                    if result == WAIT_OBJECT_0 {
                        break;
                    }
                    // A review invitation wakes the worker but does not revoke the
                    // reply. Cancelling a pending write can lose the byte count for
                    // a prefix the client has already read. Keep the same operation
                    // and deadline. Do not panic on a poisoned lock while I/O is live.
                    if result == WAIT_OBJECT_0 + 1
                        && writing
                        && shared.lock().is_ok_and(|state| {
                            state.phase == phase
                                && state.epoch == epoch
                                && Instant::now() < deadline.min(state.deadline)
                        })
                    {
                        continue;
                    }
                    if result == WAIT_FAILED {
                        failure = Some(io::Error::last_os_error());
                    }
                    CancelIoEx(file, &raw const ov);
                    break;
                }
            }
            let mut count = 0;
            if GetOverlappedResult(file, &raw const ov, &mut count, 1) == 0 {
                let e = failure.unwrap_or_else(io::Error::last_os_error);
                if !writing && e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) {
                    // Recheck phase, review and deadlines before posting another operation.
                    return Err(ErrorKind::Interrupted.into());
                }
                return Err(e);
            }
            Ok(count as usize)
        }
    }
}

struct Reader<'a> {
    pipe: &'a mut Pipe,
    shared: &'a Mutex<State>,
    deadline: Instant,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.pipe
            .run(self.shared, Some(self.deadline), Operation::Read(buf))
    }
}
