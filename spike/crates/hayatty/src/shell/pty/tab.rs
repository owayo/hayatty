//! A terminal on the I/O thread, from the start of its shell until that has been reaped.
//! Nothing here waits. What has to happen later gets a deadline instead.
use super::{Outbox, hub::event, launch::Started, process::Process, reader::Reader};
use crate::shell::{Input, MotionReport, Output, PtyBytes, Worker, ZshStartup, latest_queued_size};
use std::{
    fs::File,
    io::{self, Write},
    os::{fd::AsRawFd, unix::process::ExitStatusExt},
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Relaxed},
        },
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

/// Read at most this much of what a shell left behind.
const TAIL: usize = 64 * 1024;
/// The time a shell gets to exit after its terminal is gone, and after a hangup.
const GRACE: Duration = Duration::from_millis(100);
/// How soon to look again for the end of a shell that no event will report.
const RETRY: Duration = Duration::from_millis(1);
/// Other tabs get a turn after this much writing. A terminal that nobody reads can take a
/// long paste in one call, so write it in pieces.
const TURN: Duration = Duration::from_micros(250);
const PIECE: usize = 4 * 1024;

// Keep the larger report on the writer's stack, out of the per-tab pending slot.
enum WriteData {
    Bytes(PtyBytes),
    Motion(MotionReport),
}

impl WriteData {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes.as_slice(),
            Self::Motion(report) => report.as_slice(),
        }
    }

    fn pending(self, offset: usize) -> (PtyBytes, usize) {
        match self {
            Self::Bytes(bytes) => (bytes, offset),
            Self::Motion(report) => (PtyBytes::copy(&report.as_slice()[offset..]), 0),
        }
    }
}

#[test]
fn a_partial_motion_write_retains_only_the_unwritten_bytes() {
    for report in [
        b"\x1b[<32;999;1000M".as_slice(),
        b"\x1b[<32;1000;1000M",
        b"\x1b[<255;4294967295;4294967295M",
    ] {
        for written in 0..report.len() {
            let data = WriteData::Motion(MotionReport::copy(report));
            let (rest, offset) = data.pending(written);
            assert_eq!(offset, 0);
            assert_eq!(rest.as_slice(), &report[written..]);
            assert_eq!(
                matches!(rest, PtyBytes::Inline { .. }),
                report.len() - written <= PtyBytes::INLINE
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    /// Read and write.
    Running,
    /// The shell has ended. Read at most this much more.
    Tail(usize),
    /// Everything has been read. Give the shell a moment to exit.
    Exiting,
    /// SIGHUP has been sent, also to this foreground job. SIGKILL is next.
    HungUp(libc::pid_t),
    /// SIGKILL has been sent and the terminal closed. Reap the shell.
    Killed,
    /// Nothing is left of the shell.
    Gone,
}

pub(super) struct Tab {
    id: usize,
    pub(super) phase: Phase,
    master: Option<File>,
    shell: Process,
    /// An event will report the end of the shell.
    pub(super) watched: bool,
    input: Receiver<Input>,
    /// The next input, taken from the queue while looking for more sizes.
    deferred: Option<Input>,
    /// An input that the terminal has not taken yet, and how much it did take.
    pending: Option<(PtyBytes, usize)>,
    pub(super) output: Outbox,
    #[cfg(feature = "measure-ui")]
    paused: Option<Instant>,
    /// There may be output to read.
    ready: bool,
    /// The tab waits for its turn to read.
    queued: bool,
    /// Report the next output, and when the terminal takes more input.
    await_output: bool,
    await_room: bool,
    /// The end of the current phase.
    pub(super) deadline: Option<Instant>,
    /// When to look for the end of the shell again, and how long to wait after that.
    retry: Option<Instant>,
    pause: Duration,
    failure: Option<io::Error>,
    directory: Option<std::path::PathBuf>,
    closed: Arc<AtomicBool>,
    startup: Option<ZshStartup>,
    worker: Worker,
}

impl Tab {
    pub(super) fn new(
        id: usize,
        started: Started,
        input: Receiver<Input>,
        output: Outbox,
        closed: Arc<AtomicBool>,
        worker: Worker,
    ) -> Self {
        Self {
            id,
            phase: Phase::Running,
            master: Some(started.master),
            shell: started.shell,
            watched: false,
            input,
            deferred: None,
            pending: None,
            output,
            #[cfg(feature = "measure-ui")]
            paused: None,
            ready: false,
            queued: false,
            await_output: false,
            await_room: false,
            deadline: None,
            retry: None,
            pause: RETRY,
            failure: None,
            directory: started.directory,
            closed,
            startup: started.startup,
            worker,
        }
    }

    pub(super) fn pid(&self) -> usize {
        self.shell.id() as usize
    }

    /// Begin. `watch` is what came of asking for the event at the end of the shell.
    pub(super) fn start(&mut self, watch: io::Result<()>) -> io::Result<()> {
        self.watched = watch.is_ok();
        if self.closed.load(Acquire) {
            // The tab was closed while its shell started.
            self.close();
            return Ok(());
        }
        if let Some(path) = self.directory.take() {
            self.output.send(Output::Directory(path));
        }
        if let Some(master) = &self.master
            // SAFETY: the descriptor is open. Reads and writes must never stop this thread.
            && unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        match watch {
            Ok(()) => self.await_output = true,
            // A short-lived shell can begin to exit before it can be watched.
            // Do not wait for it here. It may not finish until its output is read.
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => self.read_the_rest(),
            Err(err) => return Err(err),
        }
        Ok(())
    }

    /// Whether the tab should be put in line for a turn to read.
    pub(super) fn wants_turn(&mut self) -> bool {
        std::mem::take(&mut self.ready) && !std::mem::replace(&mut self.queued, true)
    }

    pub(super) fn selected(&self) -> bool {
        self.output.mailbox.foreground()
    }

    pub(super) fn wants_events(&self) -> bool {
        self.await_output || self.await_room
    }

    /// Ask for the next events. Each one turns itself off when it arrives, so a tab that
    /// may not read is never reported.
    pub(super) fn arm(&mut self, changes: &mut Vec<libc::kevent>) {
        let output = std::mem::take(&mut self.await_output);
        let room = std::mem::take(&mut self.await_room);
        if let (Phase::Running, Some(master)) = (self.phase, &self.master) {
            let flags = libc::EV_ADD | libc::EV_ENABLE | libc::EV_DISPATCH;
            for (wanted, filter) in [(output, libc::EVFILT_READ), (room, libc::EVFILT_WRITE)] {
                if wanted {
                    changes.push(event(
                        master.as_raw_fd() as usize,
                        filter,
                        flags,
                        0,
                        self.id,
                    ));
                }
            }
        }
    }

    /// The terminal may have output, or it was closed at the other end.
    pub(super) fn readable(&mut self) {
        self.ready = matches!(self.phase, Phase::Running | Phase::Tail(_)) && !self.output.full;
    }

    /// Read one batch.
    pub(super) fn read(
        &mut self,
        reader: &mut Reader,
        refill: bool,
        signaled: &AtomicBool,
    ) -> io::Result<()> {
        self.queued = false;
        let limit = match self.phase {
            Phase::Running => usize::MAX,
            Phase::Tail(left) => left,
            _ => return Ok(()),
        };
        let Some(master) = &mut self.master else {
            return Ok(());
        };
        let limit = limit.min(self.output.mailbox.room());
        debug_assert!(limit > 0, "nothing is read while the mailbox is full");
        let batch = reader.read(master, &mut self.output, limit, refill, signaled)?;
        #[cfg(feature = "measure-ui")]
        if self.output.full {
            self.paused = Some(Instant::now());
        }
        match (self.phase, batch) {
            (Phase::Running, Some(_)) => self.await_output = !self.output.full,
            (Phase::Tail(left), Some(n)) if n > 0 && n < left => {
                self.phase = Phase::Tail(left - n);
                self.readable();
            }
            _ => self.wait_for_exit(),
        }
        Ok(())
    }

    /// The mailbox has room again.
    pub(super) fn resume(&mut self) {
        if std::mem::take(&mut self.output.full) {
            #[cfg(feature = "measure-ui")]
            if let Some(start) = self.paused.take()
                && crate::measure::pipeline::active()
            {
                crate::measure::pipeline::stalled(start);
            }
            // The program has probably filled the terminal by now.
            self.readable();
        }
    }

    /// More input is queued. If the last one is not written yet, its turn has not come.
    pub(super) fn typed(&mut self, signaled: &AtomicBool) -> io::Result<()> {
        if self.pending.is_some() {
            return Ok(());
        }
        self.write(signaled)
    }

    /// Write what is queued until the terminal is full or it is another tab's turn.
    pub(super) fn write(&mut self, signaled: &AtomicBool) -> io::Result<()> {
        let (Phase::Running, Some(master)) = (self.phase, &mut self.master) else {
            return Ok(());
        };
        let start = Instant::now();
        let mut wrote = false;
        loop {
            let (data, mut offset) = if let Some((bytes, offset)) = self.pending.take() {
                (WriteData::Bytes(bytes), offset)
            } else {
                match self.deferred.take().or_else(|| self.input.try_recv().ok()) {
                    None => return Ok(()),
                    Some(Input::Write(bytes)) => (WriteData::Bytes(bytes), 0),
                    Some(Input::Motion(motion)) => match motion.take() {
                        Some(report) => (WriteData::Motion(report), 0),
                        None => continue,
                    },
                    Some(Input::Resize(w, h)) => {
                        let (cols, rows) =
                            latest_queued_size((w, h), &self.input, &mut self.deferred);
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
            // The event at the end of the shell may still be on its way. A job in the
            // background must not get input meant for the shell.
            if !wrote && self.shell.try_wait()?.is_some() {
                self.read_the_rest();
                return Ok(());
            }
            let bytes = data.as_slice();
            while offset < bytes.len() {
                let result = if wrote && (signaled.load(Relaxed) || start.elapsed() >= TURN) {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    let end = bytes.len().min(offset + PIECE);
                    master.write(&bytes[offset..end])
                };
                match result {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        offset += n;
                        wrote = true;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        self.pending = Some(data.pending(offset));
                        self.await_room = true;
                        return Ok(());
                    }
                    // Nobody has the terminal open any more. Drop the input and let
                    // the reads deliver the last output and EOF.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// The event at the end of the shell.
    pub(super) fn exited(&mut self) {
        // It can take a moment longer until the shell can be reaped.
        self.watched = false;
        match self.phase {
            Phase::Running => self.read_the_rest(),
            Phase::Exiting | Phase::Killed => self.look_again(Instant::now()),
            // The signals still need the PID.
            Phase::HungUp(_) | Phase::Tail(_) | Phase::Gone => {}
        }
    }

    fn read_the_rest(&mut self) {
        // Reap first. A background job may keep the slave open forever.
        self.reap();
        self.phase = Phase::Tail(TAIL);
        self.readable();
    }

    // An exiting shell closes its PTY shortly before it can be reaped. Wait for
    // that here so that only a shell which keeps running is sent signals.
    fn wait_for_exit(&mut self) {
        let now = Instant::now();
        self.phase = Phase::Exiting;
        self.deadline = Some(now + GRACE);
        self.look_again(now);
    }

    fn look_again(&mut self, now: Instant) {
        if self.reap() {
            self.phase = Phase::Gone;
        } else if !self.watched {
            self.retry = Some(now + self.pause);
        }
    }

    /// Whether the shell is gone. Another process may get its PID after this.
    fn reap(&mut self) -> bool {
        self.shell.try_wait().map_or_else(
            |err| {
                self.failure.get_or_insert(err);
                true
            },
            |status| status.is_some(),
        )
    }

    /// End a shell that still runs. Its output is dropped.
    pub(super) fn close(&mut self) {
        if matches!(self.phase, Phase::HungUp(_) | Phase::Killed | Phase::Gone) {
            return;
        }
        self.retry = None;
        self.output.flush = None;
        // Always reap our own child, including on setup, read and write errors.
        if self.reap() {
            self.phase = Phase::Gone;
            return;
        }
        let terminal = self.master.as_ref().map_or(-1, |master| master.as_raw_fd());
        // SAFETY: the descriptor stays open, and the unreaped session leader pins its PID.
        let foreground = unsafe { libc::tcgetpgrp(terminal) };
        self.phase = Phase::HungUp(foreground);
        self.deadline = Some(Instant::now() + GRACE);
        self.signal(libc::SIGHUP, foreground);
    }

    // The child creates a fresh session with setsid. Signal only its group
    // and the foreground job still attached to this PTY, never a detached job.
    fn signal(&self, signal: libc::c_int, foreground: libc::pid_t) {
        let pid = self.shell.id();
        // SAFETY: the shell has not been reaped, so the PIDs still name its processes.
        unsafe {
            if foreground > 1 && foreground != pid && has_job(pid, foreground) {
                libc::killpg(foreground, signal);
            }
            // The child of a tab that has just been opened may not lead a group yet.
            if libc::killpg(pid, signal) != 0 {
                libc::kill(pid, signal);
            }
        }
    }

    pub(super) fn fail(&mut self, err: io::Error) {
        self.failure.get_or_insert(err);
        self.close();
    }

    pub(super) fn due(&self) -> Option<Instant> {
        self.deadline.into_iter().chain(self.retry).min()
    }

    /// Do what `due` has announced.
    pub(super) fn expire(&mut self, now: Instant) {
        if self.retry.take_if(|at| *at <= now).is_some() {
            if self.phase == Phase::Killed {
                // The kernel may keep a process for long, for example until a disk answers.
                self.pause = (self.pause * 2).min(GRACE);
            }
            self.look_again(now);
        }
        if self.deadline.take_if(|at| *at <= now).is_some() {
            match self.phase {
                Phase::Exiting => self.close(),
                Phase::HungUp(foreground) => {
                    self.signal(libc::SIGKILL, foreground);
                    // A shell can write from its HUP handler. macOS may wait for that
                    // output to drain during exit, but nobody reads it any more.
                    self.master = None;
                    self.phase = Phase::Killed;
                    if !self.watched {
                        self.look_again(now);
                    }
                }
                _ => {}
            }
        }
    }

    /// Report the end unless the tab was closed. Return what may take time to clean up.
    pub(super) fn end(mut self) -> (Option<ZshStartup>, Worker) {
        self.master = None;
        #[cfg(feature = "measure-ui")]
        self.measured();
        if !self.closed.load(Acquire) {
            // The status of a reaped shell stays available.
            let status = match (self.failure, self.shell.try_wait()) {
                (Some(err), _) | (None, Err(err)) => err.to_string(),
                (None, Ok(status)) => status.map_or_else(|| "Exited".into(), exit_reason),
            };
            self.output.send(Output::End(status));
        }
        (self.startup, self.worker)
    }

    #[cfg(feature = "measure-ui")]
    fn measured(&mut self) {
        if !crate::measure::pipeline::active() {
            return;
        }
        if !matches!(self.shell.try_wait(), Ok(Some(status)) if status.success()) {
            self.failure = Some(io::Error::other("measurement writer failed"));
        } else if self.failure.is_none() {
            crate::measure::pipeline::reader_finished();
        }
    }
}

/// Whether any process of this job is in the session. The first one of a pipeline gives the
/// job its number, but can end before the others.
fn has_job(session: libc::pid_t, job: libc::pid_t) -> bool {
    let mut pids = [0; 64];
    let size = size_of_val(&pids) as libc::c_int;
    // SAFETY: the buffer is writable for its size. Asking for a session has no effect.
    unsafe {
        let count = libc::proc_listpgrppids(job, pids.as_mut_ptr().cast(), size);
        let pids = pids.iter().take(count.max(0) as usize);
        // Zombies are listed, too, but have no session any more.
        pids.into_iter().any(|&pid| libc::getsid(pid) == session)
    }
}

/// How the shell ended. A signal counts as 128 plus its number, as `$?` does in shells.
pub(super) fn exit_reason(status: ExitStatus) -> String {
    let code = status.code().or_else(|| Some(128 + status.signal()?));
    code.map_or_else(|| "Exited".into(), |code| format!("Exit {code}"))
}
