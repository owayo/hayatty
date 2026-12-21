//! One event loop per PTY. Closing a tab must wake the loop even if no
//! keystrokes arrive or a child has stopped consuming pasted input.
use super::*;
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    process::Child,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone)]
pub(super) struct InputEvent(Arc<Queue>);

struct Queue {
    fd: OwnedFd,
    closed: AtomicBool,
}

fn event(id: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident: id,
        filter,
        flags,
        fflags,
        data: 0,
        udata: ptr::null_mut(),
    }
}

impl InputEvent {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: kqueue returns a fresh descriptor, private to this process.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = Self(Arc::new(Queue {
            // SAFETY: take ownership of the successful kqueue result once.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            closed: AtomicBool::new(false),
        }));
        queue.register(event(
            0,
            libc::EVFILT_USER,
            libc::EV_ADD | libc::EV_CLEAR,
            0,
        ))?;
        Ok(queue)
    }

    fn register(&self, change: libc::kevent) -> io::Result<()> {
        loop {
            let fd = self.0.fd.as_raw_fd();
            // SAFETY: one initialized change, no output entries. This call does not wait.
            if unsafe { libc::kevent(fd, &change, 1, ptr::null_mut(), 0, ptr::null()) } >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub(super) fn signal(&self) -> io::Result<()> {
        self.register(event(0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER))
    }

    pub(super) fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
        let _ = self.signal();
    }

    fn next(&self) -> io::Result<i16> {
        let mut e = event(0, 0, 0, 0);
        loop {
            // SAFETY: the queue remains open and e has space for one event.
            #[cfg(feature = "measure-ui")]
            let start = crate::measure::pipeline::active().then(std::time::Instant::now);
            if unsafe {
                libc::kevent(
                    self.0.fd.as_raw_fd(),
                    ptr::null(),
                    0,
                    &mut e,
                    1,
                    ptr::null(),
                )
            } > 0
            {
                #[cfg(feature = "measure-ui")]
                if let Some(start) = start {
                    crate::measure::pipeline::waited(start);
                }
                return Ok(e.filter);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub(super) fn serve(
        &self,
        mut master: File,
        mut child: Child,
        input: Receiver<Input>,
        sink: &Sink,
    ) -> io::Result<()> {
        let result = self.pump(&mut master, &mut child, input, sink);
        // Always reap our own child, including on setup, read and write errors.
        if child.try_wait()?.is_none() {
            hangup(master.as_raw_fd(), child.id() as i32);
            // A shell can write from its HUP handler. macOS may wait for that
            // output to drain during exit, but the read loop has already stopped.
            drop(master);
            child.wait()?;
        }
        result
    }

    fn pump(
        &self,
        master: &mut File,
        child: &mut Child,
        input: Receiver<Input>,
        sink: &Sink,
    ) -> io::Result<()> {
        let fd = master.as_raw_fd();
        // SAFETY: fd is the owned PTY master. Nonblocking writes let close
        // and exit notifications interrupt even a large pending paste.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        self.register(event(fd as usize, libc::EVFILT_READ, libc::EV_ADD, 0))?;
        let process = event(
            child.id() as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT,
            libc::NOTE_EXIT,
        );
        if let Err(e) = self.register(process) {
            // A short-lived shell can exit between spawn and registration.
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
        } else {
            let mut pending = None;
            while !self.0.closed.load(Ordering::Acquire) {
                match self.next()? {
                    libc::EVFILT_PROC => break,
                    libc::EVFILT_READ => {
                        let chunks = 1;
                        #[cfg(feature = "measure-ui")]
                        let chunks = if crate::measure::pipeline::drain() {
                            64
                        } else {
                            chunks
                        };
                        if !Self::read_output(master, sink, chunks)? {
                            return Ok(());
                        }
                    }
                    libc::EVFILT_USER | libc::EVFILT_WRITE => {
                        self.write_pending(master, &input, &mut pending)?;
                    }
                    _ => {}
                }
            }
            if self.0.closed.load(Ordering::Acquire) {
                return Ok(());
            }
        }
        // Reap before draining. A background job can hold the slave open
        // indefinitely, so only collect the buffered tail (up to 64 KiB).
        child.wait()?;
        Self::read_output(master, sink, 4)?;
        Ok(())
    }

    // Read one chunk per readiness event to avoid starving input and exit.
    fn read_output(master: &mut File, sink: &Sink, chunks: usize) -> io::Result<bool> {
        let mut buf = [0; 16384];
        let mut remaining = chunks;
        while remaining > 0 {
            match master.read(&mut buf) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    if !sink.bytes(&buf[..n]) {
                        return Ok(false);
                    }
                    remaining -= 1;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn write_pending(
        &self,
        master: &mut File,
        input: &Receiver<Input>,
        pending: &mut Option<(PtyBytes, usize)>,
    ) -> io::Result<()> {
        let mut deferred = None;
        while !self.0.closed.load(Ordering::Acquire) {
            let (data, mut offset) = if let Some(part) = pending.take() {
                part
            } else {
                match deferred.take().or_else(|| input.try_recv().ok()) {
                    None => return Ok(()),
                    Some(Input::Write(bytes)) => (bytes, 0),
                    Some(Input::Motion(motion)) => match motion.take() {
                        Some(bytes) => (bytes, 0),
                        None => continue,
                    },
                    Some(Input::Resize(w, h)) => {
                        let (cols, rows) = latest_queued_size((w, h), input, &mut deferred);
                        let size = libc::winsize {
                            ws_col: cols,
                            ws_row: rows,
                            ws_xpixel: 0,
                            ws_ypixel: 0,
                        };
                        // SAFETY: size and the master both outlive the ioctl.
                        unsafe {
                            libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size);
                        }
                        continue;
                    }
                }
            };
            while offset < data.as_slice().len() && !self.0.closed.load(Ordering::Acquire) {
                match master.write(&data.as_slice()[offset..]) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        *pending = Some((data, offset));
                        return self.register(event(
                            master.as_raw_fd() as usize,
                            libc::EVFILT_WRITE,
                            libc::EV_ADD | libc::EV_ONESHOT,
                            0,
                        ));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
}

// The child creates a fresh session with setsid. Signal only its group
// and the foreground job still attached to this PTY, never a detached job.
fn hangup(fd: RawFd, pid: i32) {
    // SAFETY: fd stays open, and the unreaped session leader pins its PID.
    let foreground = unsafe { libc::tcgetpgrp(fd) };
    let signal = |sig| unsafe {
        if foreground > 1 && foreground != pid && libc::getsid(foreground) == pid {
            libc::killpg(foreground, sig);
        }
        libc::killpg(pid, sig);
    };
    signal(libc::SIGHUP);
    std::thread::sleep(Duration::from_millis(100));
    signal(libc::SIGKILL);
}
