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
    // Remains set while the UI parses a batch, even if queued drops to zero.
    notified: AtomicBool,
    // One producer. The low 16 bits count bytes, the rest count messages.
    // A single snapshot suffices even when the UI drains concurrently.
    queued: AtomicUsize,
}

const SLOT: usize = 1 << 16;
pub(super) const LIMIT: usize = 32 * 1024;
const BATCH: usize = 16 * 1024;
const REFILL_RETRIES: usize = 32;

fn room(queued: usize) -> usize {
    if queued / SLOT >= OUTPUT_SLOTS {
        0
    } else {
        LIMIT - queued % SLOT
    }
}

struct Reader {
    buf: [u8; BATCH],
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
            buf: [0; BATCH],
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
            if start.elapsed() >= Duration::from_micros(250) {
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
            let _ = self.signal();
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
            tail = Some(64 * 1024);
        }
        let mut reader = Reader::new();
        let mut pending = None;
        let mut paused = false;
        #[cfg(feature = "measure-ui")]
        let mut blocked = None;
        while !self.0.closed.load(Ordering::Acquire) {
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
                match reader.read(master, &self.0, sink, space.min(left))? {
                    Some(n) if n > 0 && n < left => tail = Some(left - n),
                    _ => break,
                }
                continue;
            }
            match self.next()? {
                libc::EVFILT_PROC => {
                    child.wait()?;
                    tail = Some(64 * 1024);
                }
                libc::EVFILT_READ if !paused => {
                    if reader.read(master, &self.0, sink, space)?.is_none() {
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
        os::unix::{net::UnixStream, process::CommandExt},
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

    // Run the loop to EOF, then wait as serve does. A socket whose peer has gone
    // stays readable just like a closed PTY, whether or not the child still runs.
    fn wait_after_eof(mut child: Child, limit: Duration, close: bool) -> Wait {
        let cpu = || {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: time is writable during the call.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
            Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
        };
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
        let (start, used) = (Instant::now(), cpu());
        std::thread::scope(|scope| {
            if close {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    ready.close();
                });
            }
            ready.wait_for_exit(&master, &mut child, limit).unwrap();
        });
        let (elapsed, cpu) = (start.elapsed(), cpu() - used);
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
        let child = shell("exit");
        let mut info = std::mem::MaybeUninit::uninit();
        // SAFETY: info is writable during the call. WNOWAIT leaves the zombie to the loop.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(result, 0);
        let wait = wait_after_eof(child, LONG, false);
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
}
