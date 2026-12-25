//! One event loop per PTY. Closing a tab must wake the loop even if no
//! keystrokes arrive or a child has stopped consuming pasted input.
use super::*;
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::ExitStatusExt,
    },
    process::{Child, ExitStatus},
    ptr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct InputEvent(Arc<Queue>);

struct Queue {
    fd: OwnedFd,
    closed: AtomicBool,
    // Input or a close request is waiting. A batch ends early while this is set.
    signaled: AtomicBool,
    // Remains set while the UI parses a batch, even if queued drops to zero.
    notified: AtomicBool,
    // One producer. The low 32 bits count bytes, the rest count messages.
    // A single snapshot suffices even when the UI drains concurrently.
    queued: AtomicUsize,
}

const SLOT: usize = 1 << 32;
pub(super) const LIMIT: usize = 128 * 1024;
const BATCH: usize = 64 * 1024;
const REFILL_RETRIES: usize = 32;
// Read at most this much after the shell has ended. A background job may go on writing.
const TAIL: usize = 64 * 1024;

fn room(queued: usize) -> usize {
    if queued / SLOT >= OUTPUT_SLOTS {
        0
    } else {
        LIMIT - queued % SLOT
    }
}

struct Reader {
    // On the heap, so that a quiet tab only occupies the pages it has used.
    buf: Box<[u8]>,
    single: bool,
    drain: bool,
    retry: bool,
    discard: bool,
}

impl Reader {
    fn new() -> Self {
        #[cfg(feature = "measure-ui")]
        let (mode, discard) = (
            crate::measure::pipeline::read_mode(),
            crate::measure::pipeline::is("discard"),
        );
        #[cfg(not(feature = "measure-ui"))]
        let (mode, discard) = ("native", false);
        if mode == "native" {
            // SAFETY: only changes the current PTY thread. Failure leaves its inherited QoS.
            unsafe {
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
            }
        }
        Self {
            buf: vec![0; BATCH].into(),
            single: mode == "single",
            drain: mode == "drain",
            retry: matches!(mode, "retry" | "native"),
            discard,
        }
    }

    // Deliver the partial batch before reporting EOF, including EIO on hangup.
    fn read(
        &mut self,
        master: &mut File,
        queue: &Queue,
        sink: &Sink,
        limit: usize,
        yield_to_input: bool,
    ) -> io::Result<Option<usize>> {
        let start = Instant::now();
        let mut total = 0;
        let mut used = 0;
        let mut retries = 0;
        let mut eof = false;
        let mut failure = None;
        let mut reads = 0;
        let cap = limit.min(self.buf.len());
        while total < cap && reads < 64 {
            match master.read(&mut self.buf[used..used + cap - total]) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    #[cfg(feature = "measure-ui")]
                    if crate::measure::pipeline::active() {
                        crate::measure::pipeline::record_read(n);
                    }
                    retries = 0;
                    reads += 1;
                    used += n;
                    total += n;
                    if self.single {
                        break;
                    }
                    if self.drain {
                        if !self.send(queue, sink, used) {
                            return Ok(None);
                        }
                        used = 0;
                        if room(queue.queued.load(Ordering::Acquire)) == 0 {
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !self.retry
                        || total < 1024
                        || (used != 0 && used < 1024)
                        || retries == REFILL_RETRIES
                    {
                        break;
                    }
                    // Give an idle UI the first chunk before retrying. Once we
                    // have sent it (used < total), combine the remaining reads.
                    if used == total && !self.discard && queue.queued.load(Ordering::Acquire) == 0 {
                        if !self.send(queue, sink, used) {
                            return Ok(None);
                        }
                        used = 0;
                    }
                    retries += 1;
                }
                Err(e) => {
                    if e.raw_os_error() != Some(libc::EIO) {
                        failure = Some(e);
                    }
                    eof = true;
                    break;
                }
            }
            if start.elapsed() >= Duration::from_micros(250)
                || yield_to_input && queue.signaled.load(Ordering::Relaxed)
            {
                break;
            }
        }
        if used != 0 && !self.send(queue, sink, used) {
            return Ok(None);
        }
        if let Some(e) = failure {
            return Err(e);
        }
        Ok((!eof).then_some(total))
    }

    fn send(&self, queue: &Queue, sink: &Sink, n: usize) -> bool {
        if self.discard {
            return true;
        }
        queue.queued.fetch_add(SLOT + n, Ordering::Release);
        sink.bytes_with(&self.buf[..n], || {
            // Publish *after* try_send. The reservation above is not readable yet.
            if !queue.notified.swap(true, Ordering::Release) {
                (sink.wake)();
            }
        })
    }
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
            signaled: AtomicBool::new(false),
            notified: AtomicBool::new(false),
            queued: AtomicUsize::new(0),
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
        self.0.signaled.store(true, Ordering::Release);
        self.trigger()
    }

    fn trigger(&self) -> io::Result<()> {
        self.register(event(0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER))
    }

    pub(super) fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
        let _ = self.signal();
    }

    #[cfg(test)]
    pub(super) fn full(&self) -> bool {
        room(self.0.queued.load(Ordering::Acquire)) == 0
    }

    pub(super) fn retry_after_empty(&self) -> bool {
        // A send racing the empty read either published before this swap
        // (check again) or sees false and schedules a new wake.
        self.0.notified.swap(false, Ordering::Acquire) && self.0.queued.load(Ordering::Relaxed) != 0
    }

    pub(super) fn consumed(&self, n: usize) {
        // Only the full -> writable transition needs a syscall. EVFILT_USER
        // stays pending if the UI raced ahead of EV_DISABLE.
        let previous = self.0.queued.fetch_sub(SLOT + n, Ordering::AcqRel);
        if room(previous) == 0 {
            let _ = self.trigger();
        }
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
    ) -> io::Result<ExitStatus> {
        let result = self
            .pump(&mut master, &mut child, input, sink)
            .and_then(|()| self.wait_for_exit(&master, &mut child, Duration::from_millis(100)));
        // Always reap our own child, including on setup, read and write errors.
        let status = if let Some(status) = child.try_wait()? {
            status
        } else {
            hangup(master.as_raw_fd(), child.id() as i32);
            // A shell can write from its HUP handler. macOS may wait for that
            // output to drain during exit, but the read loop has already stopped.
            drop(master);
            child.wait()?
        };
        #[cfg(feature = "measure-ui")]
        if crate::measure::pipeline::active() && !status.success() {
            return Err(io::Error::other("measurement writer failed"));
        }
        result.map(|()| status)
    }

    // An exiting shell closes its PTY shortly before it can be reaped. Wait for
    // that here so that only a shell which keeps running is sent signals.
    fn wait_for_exit(&self, master: &File, child: &mut Child, limit: Duration) -> io::Result<()> {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        // EOF stays readable and would wake every wait below.
        self.register(event(
            master.as_raw_fd() as usize,
            libc::EVFILT_READ,
            libc::EV_DELETE,
            0,
        ))?;
        // A shell that began to exit before pump could watch it sends no event.
        // Look again every millisecond.
        self.register(libc::kevent {
            data: 1,
            ..event(0, libc::EVFILT_TIMER, libc::EV_ADD, 0)
        })?;
        let start = Instant::now();
        while !self.0.closed.load(Ordering::Acquire) && start.elapsed() < limit {
            match self.next()? {
                libc::EVFILT_PROC => {
                    child.wait()?;
                    break;
                }
                libc::EVFILT_TIMER if child.try_wait()?.is_some() => break,
                _ => {}
            }
        }
        Ok(())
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
        let mut tail = None;
        if let Err(e) = self.register(process) {
            // A short-lived shell can begin to exit between spawn and registration.
            // Do not wait for it here. It may not finish until its output is read.
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
            tail = Some(TAIL);
        }
        let mut reader = Reader::new();
        let mut pending = None;
        let mut paused = false;
        #[cfg(feature = "measure-ui")]
        let mut blocked = None;
        while !self.0.closed.load(Ordering::Acquire) {
            // Write before reading on. EVFILT_USER still reports the same input below, so
            // the flag cannot lose any, whatever the timing. A background job must not get
            // input meant for a shell that ended during the batch.
            if tail.is_none() && self.0.signaled.swap(false, Ordering::Acquire) {
                if child.try_wait()?.is_some() {
                    tail = Some(TAIL);
                } else {
                    self.write_pending(master, &input, &mut pending)?;
                }
            }
            let space = room(self.0.queued.load(Ordering::Acquire));
            if paused != (space == 0) {
                paused = !paused;
                let flag = if paused {
                    libc::EV_DISABLE
                } else {
                    libc::EV_ENABLE
                };
                self.register(event(fd as usize, libc::EVFILT_READ, flag, 0))?;
                #[cfg(feature = "measure-ui")]
                if crate::measure::pipeline::active() {
                    if paused {
                        blocked = Some(Instant::now());
                    } else if let Some(start) = blocked.take() {
                        crate::measure::pipeline::stalled(start);
                    }
                }
            }
            if let Some(left) = tail
                && space > 0
            {
                // Reap first. A background job may keep the slave open forever.
                match reader.read(master, &self.0, sink, space.min(left), false)? {
                    Some(n) if n > 0 && n < left => tail = Some(left - n),
                    _ => break,
                }
                continue;
            }
            match self.next()? {
                libc::EVFILT_PROC => {
                    child.wait()?;
                    tail = Some(TAIL);
                }
                libc::EVFILT_READ if !paused => {
                    if reader.read(master, &self.0, sink, space, true)?.is_none() {
                        break;
                    }
                }
                libc::EVFILT_USER | libc::EVFILT_WRITE if tail.is_none() => {
                    self.write_pending(master, &input, &mut pending)?;
                }
                _ => {}
            }
        }
        Ok(())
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
                    // Nobody has the terminal open any more. Drop the input and let
                    // the reads deliver the last output and EOF.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
}

/// How the shell ended. A signal counts as 128 plus its number, as `$?` does in shells.
pub(super) fn exit_reason(status: ExitStatus) -> String {
    let code = status.code().or_else(|| Some(128 + status.signal()?));
    code.map_or_else(|| "Exited".into(), |code| format!("Exit {code}"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::{
            net::{UnixDatagram, UnixStream},
            process::CommandExt,
        },
        process::Command,
    };

    #[test]
    fn arrivals_during_a_drain_share_the_wake_until_the_next_empty_read() {
        let ready = InputEvent::new().unwrap();
        let (output, rx) = mpsc::sync_channel(OUTPUT_SLOTS);
        let (tx, wakes) = mpsc::channel();
        let sink = Sink {
            output,
            wake: Arc::new(move || tx.send(()).unwrap()),
        };
        let mut shell = Shell::mock(mpsc::channel().0, rx);
        shell.ready = Some(ready.clone());
        let mut reader = Reader::new();
        reader.buf[..3].copy_from_slice(b"abc");
        let receive = || {
            let Some(Output::Data(bytes)) = shell.try_output() else {
                panic!("missing output");
            };
            assert_eq!(bytes.as_slice(), b"abc");
        };

        assert!(reader.send(&ready.0, &sink, 3));
        wakes.try_recv().unwrap();
        receive();
        // The UI is parsing the last message. The queue is temporarily empty.
        for _ in 0..OUTPUT_SLOTS {
            assert!(reader.send(&ready.0, &sink, 3));
        }
        assert!(ready.full());
        assert!(wakes.try_recv().is_err());
        for _ in 0..OUTPUT_SLOTS {
            receive();
        }
        assert!(!ready.full());
        assert!(shell.try_output().is_none());

        assert!(reader.send(&ready.0, &sink, 3));
        wakes.try_recv().unwrap();
        receive();
        // Interleave a send between the empty channel read and rearming.
        assert!(shell.output.try_recv().is_err());
        assert!(reader.send(&ready.0, &sink, 3));
        assert!(wakes.try_recv().is_err());
        assert!(ready.retry_after_empty());
        receive();
        assert!(!ready.retry_after_empty());

        assert!(sink.send(Output::End("done".into())));
        wakes.try_recv().unwrap();
        assert!(matches!(shell.try_output(), Some(Output::End(_))));
    }

    const LONG: Duration = Duration::from_secs(10);

    struct Wait {
        status: Option<ExitStatus>,
        elapsed: Duration,
        cpu: Duration,
    }

    fn shell(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .spawn()
            .unwrap()
    }

    // A shell that has ended but is not reaped yet.
    fn exited() -> Child {
        let child = shell("exit");
        wait_for_end(child.id());
        child
    }

    fn wait_for_end(pid: u32) {
        let mut info = std::mem::MaybeUninit::uninit();
        let options = libc::WEXITED | libc::WNOWAIT;
        // SAFETY: info is writable during the call. WNOWAIT leaves the zombie to the loop.
        let result = unsafe { libc::waitid(libc::P_PID, pid, info.as_mut_ptr(), options) };
        assert_eq!(result, 0);
    }

    fn thread_cpu() -> Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: time is writable during the call.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    // Run the loop to EOF, then wait as serve does. A socket whose peer has gone
    // stays readable just like a closed PTY, whether or not the child still runs.
    fn wait_after_eof(mut child: Child, limit: Duration, close: bool) -> Wait {
        let (master, peer) = UnixStream::pair().unwrap();
        drop(peer);
        let mut master = File::from(OwnedFd::from(master));
        let (output, _events) = mpsc::sync_channel(1);
        let sink = Sink {
            output,
            wake: Arc::new(|| {}),
        };
        let ready = InputEvent::new().unwrap();
        ready
            .pump(&mut master, &mut child, mpsc::channel().1, &sink)
            .unwrap();
        // Input can still arrive. It must neither end the wait nor keep it busy.
        ready.signal().unwrap();
        let (start, used) = (Instant::now(), thread_cpu());
        std::thread::scope(|scope| {
            if close {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    ready.close();
                });
            }
            ready.wait_for_exit(&master, &mut child, limit).unwrap();
        });
        let (elapsed, cpu) = (start.elapsed(), thread_cpu() - used);
        let status = child.try_wait().unwrap();
        if status.is_none() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        Wait {
            status,
            elapsed,
            cpu,
        }
    }

    #[test]
    fn exit_codes_and_signals_are_reported_as_shells_do() {
        for (script, reason) in [
            ("exit", "Exit 0"),
            ("exit 255", "Exit 255"),
            ("kill -TERM $$", "Exit 143"),
            ("kill -KILL $$", "Exit 137"),
        ] {
            let status = shell(script).wait().unwrap();
            assert_eq!(exit_reason(status), reason, "{script}");
        }
    }

    #[test]
    fn a_shell_that_is_already_exiting_ends_the_wait() {
        let wait = wait_after_eof(shell("sleep 0.1"), LONG, false);
        assert!(wait.status.unwrap().success());
        assert!(wait.elapsed < LONG / 2);
    }

    #[test]
    fn a_shell_that_ended_before_the_loop_needs_no_wait() {
        let wait = wait_after_eof(exited(), LONG, false);
        assert!(wait.status.unwrap().success());
        assert!(wait.elapsed < LONG / 2);
    }

    // A shell that has begun to exit but whose output is still in the PTY.
    fn exiting(name: &str, args: &[&str]) -> (File, Child) {
        let (mut master, mut slave) = (-1, -1);
        let null = ptr::null_mut();
        // SAFETY: openpty initializes two distinct descriptors on success.
        let (master, slave) = unsafe {
            assert_eq!(
                libc::openpty(&mut master, &mut slave, null, null.cast(), null.cast()),
                0
            );
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        for fd in [&master, &slave] {
            // SAFETY: both descriptors are open. Other tests spawn shells too.
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let mut command = Command::new(name);
        command
            .args(args)
            .args(["-c", "echo last"])
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: both calls are async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY.into(), 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        // Only the shell may keep the slave open, as in run.
        drop(command);
        let start = Instant::now();
        let watch = || {
            InputEvent::new().unwrap().register(event(
                child.id() as usize,
                libc::EVFILT_PROC,
                libc::EV_ADD | libc::EV_ONESHOT,
                libc::NOTE_EXIT,
            ))
        };
        while watch().is_ok() {
            assert!(start.elapsed() < LONG);
            std::thread::sleep(Duration::from_millis(1));
        }
        (master, child)
    }

    #[test]
    fn output_of_a_shell_that_ended_before_the_loop_is_delivered_without_delay() {
        let deliver = |name: &str, args: &[&str]| {
            let (master, child) = exiting(name, args);
            let (output, events) = mpsc::sync_channel(OUTPUT_SLOTS);
            let sink = Sink {
                output,
                wake: Arc::new(|| {}),
            };
            let start = Instant::now();
            // Dropping the sink closes the channel once serve has reaped the shell.
            std::thread::spawn(move || {
                InputEvent::new()
                    .unwrap()
                    .serve(master, child, mpsc::channel().1, &sink)
                    .unwrap();
            });
            let mut bytes = Vec::new();
            loop {
                match events.recv_timeout(LONG / 2) {
                    Ok(Output::Data(data)) => bytes.extend_from_slice(data.as_slice()),
                    Ok(_) => panic!("unexpected output"),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(e) => panic!("{name}: {e}"),
                }
            }
            assert_eq!(bytes, b"last\r\n", "{name}");
            start.elapsed()
        };
        for (name, args) in [
            ("/bin/bash", &["--noprofile", "--norc"][..]),
            ("/bin/zsh", &["-f"]),
        ] {
            // A hangup sleeps for 100 ms. Leave room for a slow machine.
            let quickest = (0..5).map(|_| deliver(name, args)).min().unwrap();
            assert!(quickest < Duration::from_millis(50), "{name}: {quickest:?}");
        }
    }

    #[test]
    fn a_shell_that_keeps_running_uses_up_the_wait_without_spinning() {
        let limit = Duration::from_millis(100);
        let wait = wait_after_eof(shell("exec sleep 12"), limit, false);
        assert_eq!(wait.status, None);
        assert!(wait.elapsed > limit * 9 / 10, "{:?}", wait.elapsed);
        assert!(wait.cpu < limit / 4, "{:?}", wait.cpu);
    }

    #[test]
    fn closing_the_tab_interrupts_the_wait() {
        let wait = wait_after_eof(shell("exec sleep 12"), LONG, true);
        assert_eq!(wait.status, None);
        assert!(wait.elapsed < LONG / 2);
    }

    // A tab without its shell, and the loop's ends of its queues.
    fn tab() -> (Shell, InputEvent, SyncSender<Output>, Receiver<Input>) {
        let (output, rx) = mpsc::sync_channel(OUTPUT_SLOTS);
        let (tx, input) = mpsc::channel();
        let ready = InputEvent::new().unwrap();
        let mut ui = Shell::mock(tx, rx);
        ui.ready = Some(ready.clone());
        (ui, ready, output, input)
    }

    fn quiet(output: SyncSender<Output>) -> Sink {
        let wake = Arc::new(|| {});
        Sink { output, wake }
    }

    fn type_in(ui: &Shell, bytes: &[u8]) {
        ui.send(Input::Write(PtyBytes::copy(bytes))).unwrap();
    }

    fn window_size(slave: &File) -> (u16, u16) {
        // SAFETY: winsize is plain data and stays writable during the call.
        let size = unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            let result = libc::ioctl(slave.as_raw_fd(), libc::TIOCGWINSZ, &mut size);
            assert_eq!(result, 0);
            size
        };
        (size.ws_col, size.ws_row)
    }

    // Both ends of a raw PTY. It holds at most 1 KiB of output. Reads and writes at
    // the shell's end do not block.
    fn raw_pty() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        let mut attr = std::mem::MaybeUninit::uninit();
        // SAFETY: openpty initializes both descriptors and tcgetattr the attributes.
        // Each descriptor gets one owner.
        unsafe {
            let (name, size) = (ptr::null_mut(), ptr::null_mut());
            let result = libc::openpty(&mut master, &mut slave, name, ptr::null_mut(), size);
            assert_eq!(result, 0);
            for fd in [master, slave] {
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            assert_eq!(libc::tcgetattr(slave, attr.as_mut_ptr()), 0);
            libc::cfmakeraw(attr.as_mut_ptr());
            assert_eq!(libc::tcsetattr(slave, libc::TCSANOW, attr.as_ptr()), 0);
            assert_eq!(libc::fcntl(slave, libc::F_SETFL, libc::O_NONBLOCK), 0);
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        }
    }

    // Run the loop on this thread. `step` plays both the UI and the shell. It runs each
    // time output is handed over, so its place among the reads is fixed: after the
    // first 1 KiB of a batch, and after the last read of a batch that ends short.
    // Return how often it ran, as the loop could end before the step that checks.
    fn drive(
        mut child: Child,
        step: impl Fn(usize, &Shell, &File) + Send + Sync + 'static,
    ) -> (usize, File, File) {
        let (mut master, mut slave) = raw_pty();
        let (ui, ready, output, input) = tab();
        slave.write_all(&[b'a'; 1024]).unwrap();
        let state = Mutex::new((ui, slave.try_clone().unwrap()));
        let steps = Arc::new(AtomicUsize::new(0));
        let ran = steps.clone();
        let wake = Arc::new(move || {
            let (ui, slave) = &*state.lock().unwrap();
            while ui.try_output().is_some() {}
            step(ran.fetch_add(1, Ordering::Relaxed), ui, slave);
        });
        ready
            .pump(&mut master, &mut child, input, &Sink { output, wake })
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        (steps.load(Ordering::Relaxed), master, slave)
    }

    #[test]
    fn input_during_or_after_a_batch_is_written_before_reading_on() {
        for at in [0, 1] {
            let (steps, ..) = drive(shell("exec sleep 12"), move |n, ui, mut slave| {
                if n < at {
                    slave.write_all(&[b'b'; 512]).unwrap();
                } else if n == at {
                    slave.write_all(&[b'c'; 1024]).unwrap();
                    type_in(ui, b"x");
                } else {
                    let mut input = [0; 8];
                    assert_eq!(slave.read(&mut input).unwrap(), 1);
                    let ready = ui.ready.as_ref().unwrap();
                    assert!(!ready.0.signaled.load(Ordering::Relaxed));
                    ready.close();
                }
            });
            assert_eq!(steps, at + 2);
        }
    }

    #[test]
    fn a_resize_during_a_batch_is_applied_before_reading_on() {
        let (steps, ..) = drive(shell("exec sleep 12"), |n, ui, mut slave| {
            if n == 0 {
                slave.write_all(&[b'b'; 1024]).unwrap();
                ui.send(Input::Resize(100, 30)).unwrap();
            } else {
                assert_eq!(window_size(slave), (100, 30));
                ui.ready.as_ref().unwrap().close();
            }
        });
        assert_eq!(steps, 2);
    }

    #[test]
    fn closing_the_tab_ends_a_batch() {
        drive(shell("exec sleep 12"), |n, ui, mut slave| {
            assert_eq!(n, 0, "the batch read on");
            slave.write_all(&[b'b'; 1024]).unwrap();
            ui.ready.as_ref().unwrap().close();
        });
    }

    #[test]
    fn input_after_the_shell_ended_is_not_written() {
        // A background job can still have the PTY open.
        let (_, _master, mut slave) = drive(exited(), |n, ui, mut slave| {
            if n == 0 {
                slave.write_all(&[b'b'; 1024]).unwrap();
            }
            type_in(ui, b"x");
        });
        let err = slave.read(&mut [0; 8]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn input_is_not_written_if_the_shell_ends_during_a_batch() {
        let child = shell("exec sleep 12");
        let pid = child.id();
        let (steps, _master, mut slave) = drive(child, move |n, ui, mut slave| {
            if n == 0 {
                slave.write_all(&[b'b'; 1024]).unwrap();
                // SAFETY: the loop has not reaped the child, so the ID is still its own.
                assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
                wait_for_end(pid);
                type_in(ui, b"x");
            }
        });
        assert!(steps > 0);
        let err = slave.read(&mut [0; 8]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    }

    // Read once from a source that returns `n` KiB in reads of 1 KiB, like a busy PTY.
    // Return the size of the batch and the number of messages.
    fn read_batch(ready: &InputEvent, n: usize, yield_to_input: bool) -> (Option<usize>, usize) {
        let (master, slave) = UnixDatagram::pair().unwrap();
        let size: libc::c_int = 256 * 1024;
        // SAFETY: the option value is an int that lives through the call.
        let result = unsafe {
            libc::setsockopt(
                master.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                ptr::from_ref(&size).cast(),
                size_of_val(&size) as libc::socklen_t,
            )
        };
        assert_eq!(result, 0);
        master.set_nonblocking(true).unwrap();
        for _ in 0..n {
            assert_eq!(slave.send(&[b'a'; 1024]).unwrap(), 1024);
        }
        let (output, rx) = mpsc::sync_channel(OUTPUT_SLOTS);
        let mut master = File::from(OwnedFd::from(master));
        let batch = Reader::new()
            .read(&mut master, &ready.0, &quiet(output), LIMIT, yield_to_input)
            .unwrap();
        (batch, rx.try_iter().count())
    }

    #[test]
    fn small_reads_reach_the_ui_as_one_large_batch() {
        // On a busy machine the time limit can end a batch early.
        assert!((0..100).any(|_| {
            let ready = InputEvent::new().unwrap();
            read_batch(&ready, 100, true) == (Some(64 * 1024), 1)
        }));
    }

    #[test]
    fn waiting_input_ends_a_batch_after_one_read_unless_the_shell_has_ended() {
        let ready = InputEvent::new().unwrap();
        ready.signal().unwrap();
        assert_eq!(read_batch(&ready, 3, true), (Some(1024), 1));
        assert!((0..100).any(|_| read_batch(&ready, 3, false) == (Some(3 * 1024), 1)));
    }

    #[test]
    fn the_queue_is_full_at_the_limit_of_bytes_or_messages() {
        let (ui, ready, output, _input) = tab();
        let (sink, reader) = (quiet(output), Reader::new());
        let left = || room(ready.0.queued.load(Ordering::Relaxed));
        // The most bytes, the most messages, then both at once.
        for (n, bytes) in [
            (LIMIT / BATCH, BATCH),
            (OUTPUT_SLOTS, 1),
            (OUTPUT_SLOTS, LIMIT / OUTPUT_SLOTS),
        ] {
            for i in 0..n {
                assert_eq!(left(), LIMIT - i * bytes);
                assert!(reader.send(&ready.0, &sink, bytes));
            }
            assert!(ready.full());
            for i in (0..n).rev() {
                assert!(ui.try_output().is_some());
                assert_eq!(left(), LIMIT - i * bytes);
            }
            // Making room wakes the loop, but must not cut the next batch short.
            assert!(!ready.0.signaled.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn a_full_queue_still_lets_input_and_a_resize_through() {
        let (mut master, mut slave) = raw_pty();
        let (ui, ready, output, input) = tab();
        let sink = quiet(output);
        let mut child = shell("exec sleep 60");
        let delivered = std::thread::scope(|scope| {
            // Dropping the tab ends the loop. Nothing reads the output until then.
            let ui = ui;
            scope.spawn(|| ready.pump(&mut master, &mut child, input, &sink).unwrap());
            let start = Instant::now();
            while !ready.full() && start.elapsed() < LONG {
                let _ = slave.write(&[b'a'; 1024]);
            }
            ui.send(Input::Resize(100, 30)).unwrap();
            type_in(&ui, b"x");
            let mut typed = [0; 8];
            loop {
                match slave.read(&mut typed) {
                    Ok(n) => break n == 1 && window_size(&slave) == (100, 30) && ready.full(),
                    Err(_) if start.elapsed() < LONG => {
                        std::thread::sleep(Duration::from_millis(1))
                    }
                    Err(_) => break false,
                }
            }
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(delivered);
    }

    #[test]
    fn a_blocked_write_sleeps_then_finishes_in_order() {
        let (mut master, mut slave) = raw_pty();
        let (ui, ready, output, input) = tab();
        let sink = quiet(output);
        let mut child = shell("exec sleep 12");
        let sent: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let (received, cpu) = std::thread::scope(|scope| {
            // Dropping the tab ends the loop, even if an assertion fails.
            let ui = ui;
            let worker = scope.spawn(|| {
                let used = thread_cpu();
                ready.pump(&mut master, &mut child, input, &sink).unwrap();
                thread_cpu() - used
            });
            // The PTY takes about 1 KiB. The rest waits until the shell reads, and
            // more input and output arrive in the meantime.
            for part in sent.chunks(1024) {
                type_in(&ui, part);
                slave.write_all(b"a").unwrap();
                assert!(ui.recv_output(LONG).is_ok());
                std::thread::sleep(Duration::from_millis(25));
            }
            let (start, mut received) = (Instant::now(), Vec::new());
            while received.len() < sent.len() && start.elapsed() < LONG {
                let mut buf = [0; 1024];
                match slave.read(&mut buf) {
                    Ok(n) => received.extend_from_slice(&buf[..n]),
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            drop(ui);
            (received, worker.join().unwrap())
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(received == sent);
        assert!(cpu < Duration::from_millis(25), "{cpu:?}");
    }

    #[test]
    fn nothing_is_lost_wherever_input_meets_the_loop() {
        let (mut master, mut slave) = raw_pty();
        let (ui, ready, output, input) = tab();
        let sink = quiet(output);
        let mut child = shell("exec sleep 60");
        let (seen, arrivals) = mpsc::channel();
        // Reads end at multiples of 1 KiB. A lost or repeated one breaks a cycle of 251.
        let text: Vec<u8> = (0..251).cycle().take(251 + 1024).collect();
        let pause = |time| {
            let start = Instant::now();
            while start.elapsed() < time {
                std::hint::spin_loop();
            }
        };
        let (lost, intact, flowing) = std::thread::scope(|scope| {
            // Dropping the tab ends both threads.
            let ui = ui;
            scope.spawn(|| ready.pump(&mut master, &mut child, input, &sink).unwrap());
            // A shell that never stops writing and reports each byte it reads.
            scope.spawn(|| {
                let mut at = 0;
                while !ready.0.closed.load(Ordering::Relaxed) {
                    at = (at + slave.write(&text[at..][..1024]).unwrap_or(0)) % 251;
                    let mut buf = [0; 8];
                    let n = slave.read(&mut buf).unwrap_or(0);
                    buf[..n].iter().for_each(|&b| seen.send(b).unwrap());
                }
            });
            let (mut byte, mut at, mut intact) = (0, 0, true);
            let mut check = |bytes: &[u8]| {
                for part in bytes.chunks(1024) {
                    intact &= *part == text[at..][..part.len()];
                    at = (at + part.len()) % 251;
                }
            };
            let lost = (0..2000).find(|round: &u64| {
                // Sweep the first byte across a batch, and the others across the
                // moment the loop has written the one before.
                pause(Duration::from_micros(round * 7 % 300));
                let sent = [byte, byte + 1, byte + 2];
                byte = (byte + 3) % 252;
                for b in sent {
                    type_in(&ui, &[b]);
                    pause(Duration::from_nanos(round * 13 % 4000));
                }
                let arrived = sent.iter().all(|&b| arrivals.recv_timeout(LONG) == Ok(b));
                // Half of the time, let the queue fill up and stay full.
                while round % 16 < 8
                    && let Some(Output::Data(bytes)) = ui.try_output()
                {
                    check(bytes.as_slice());
                }
                !arrived
            });
            // More than the queue holds, so the loop has to be reading still.
            let mut left = 4 * LIMIT;
            while left > 0
                && let Ok(Output::Data(bytes)) = ui.recv_output(LONG)
            {
                check(bytes.as_slice());
                left = left.saturating_sub(bytes.as_slice().len());
            }
            (lost, intact, left == 0)
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(lost, None);
        assert!(intact);
        assert!(flowing, "the output stopped");
    }
}
