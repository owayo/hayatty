//! Read-only command output. There is no PTY, line editor or input worker.
#[cfg(test)]
mod tests;
use super::{Destination, Output, Shell, Sink, Source, Wake, Worker};
use std::{
    cell::Cell,
    ffi::OsString,
    io::{self, PipeReader, PipeWriter, Read},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex, mpsc},
};

#[cfg(windows)]
const CHUNK: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const CHUNK: usize = 16 * 1024;
// Pass one chunk to the UI while reading ahead. A deeper queue lets a busy
// log monopolize a tab switch, especially with many short writes.
const SLOTS: usize = 2;
const _: () = assert!(SLOTS <= super::OUTPUT_SLOTS);
#[cfg(target_os = "macos")]
const _: () = assert!(SLOTS * CHUNK <= super::pty::LIMIT);

enum State {
    Starting,
    Running(platform::Group),
    Cancelled,
    Finished,
}

#[derive(Clone)]
pub(crate) struct Control(Arc<Mutex<State>>);

impl Control {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(State::Starting)))
    }

    /// Run one command with a private process group, keeping it cancellable
    /// until both the stdout reader and the child have finished. It gets no
    /// input, and its error output is dropped.
    pub(crate) fn capture<T>(
        &self,
        cmd: Command,
        parse: impl FnOnce(PipeReader) -> Option<T>,
    ) -> Option<(bool, T)> {
        if matches!(*self.0.lock().unwrap(), State::Cancelled) {
            return None;
        }
        let (reader, writer) = platform::pipe().ok()?;
        let (mut child, group) = platform::spawn(cmd, writer, None).ok()?;
        self.attach(group);
        let result = parse(reader);
        let (status, cancelled) = platform::wait(&mut child, self).ok()?;
        (!cancelled).then_some((status.success(), result?))
    }

    pub(crate) fn cancel(&self) {
        let mut state = self.0.lock().unwrap();
        if matches!(*state, State::Finished | State::Cancelled) {
            return;
        }
        if let State::Running(group) = std::mem::replace(&mut *state, State::Cancelled) {
            group.stop();
        }
    }

    fn attach(&self, group: platform::Group) {
        // Never hold this lock across spawn or a blocking read/wait.
        let mut state = self.0.lock().unwrap();
        if matches!(*state, State::Cancelled) {
            group.stop();
        } else {
            *state = State::Running(group);
        }
    }

    fn finish(&self) -> State {
        // Either cancellation or completion takes ownership of the group, never both.
        std::mem::replace(&mut *self.0.lock().unwrap(), State::Finished)
    }
}

pub(super) fn open(command: PathBuf, args: Vec<OsString>, dir: PathBuf, wake: Wake) -> Shell {
    let (tx, output) = mpsc::sync_channel(SLOTS);
    let sink = Sink { output: tx, wake };
    let control = Control::new();
    let input = Destination::Log(control.clone());
    let worker = Worker::start();
    std::thread::spawn(move || {
        let _worker = worker;
        #[cfg(feature = "measure-ui")]
        if !crate::measure::pipeline::wait_for_window() {
            return;
        }
        let mut cmd = Command::new(command);
        cmd.args(args).current_dir(dir);
        let result = run(cmd, &control, &sink);
        #[cfg(feature = "measure-ui")]
        crate::measure::pipeline::reader_finished();
        sink.send(Output::End(result.unwrap_or_else(|err| err.to_string())));
    });
    Shell {
        input,
        motion: Cell::new(None),
        output: Source::Channel(output),
    }
}

fn run(cmd: Command, control: &Control, sink: &Sink) -> io::Result<String> {
    let (mut reader, writer) = io::pipe()?;
    let errors = writer.try_clone()?;
    if matches!(*control.0.lock().unwrap(), State::Cancelled) {
        return Ok("Cancelled".into());
    }
    let (mut child, group) = platform::spawn(cmd, writer, Some(errors))?;
    control.attach(group);

    let mut buf = [0; CHUNK];
    let result = loop {
        match reader.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                #[cfg(all(target_os = "macos", feature = "measure-ui"))]
                if crate::measure::pipeline::active() {
                    crate::measure::pipeline::record_read(n);
                }
                if !sink.bytes(&buf[..n]) {
                    break Err(io::ErrorKind::BrokenPipe.into());
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => break Err(err),
        }
    };
    drop(reader);
    if result.is_err() {
        control.cancel();
    }
    let (status, cancelled) = platform::wait(&mut child, control)?;
    result?;
    Ok(if cancelled {
        "Cancelled".into()
    } else if let Some(code) = status.code() {
        format!("Exit {code}")
    } else {
        status.to_string()
    })
}

// On both platforms, `spawn` gives the command no input and closes every copy of the write ends in
// this process, so that a reader sees the end once the command and its children are done.
#[cfg(windows)]
mod platform {
    use super::*;
    use hayatty_pty::{Child, OwnedHandle};
    use std::{
        os::windows::{io::OwnedHandle as StdHandle, process::ExitStatusExt},
        process::ExitStatus,
        ptr::null,
    };
    use windows_sys::Win32::System::{
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::INFINITE,
    };

    pub(super) struct Group(OwnedHandle);

    impl Group {
        pub(super) fn stop(self) {
            // The worker never retains a second handle to the job.
            drop(self.0);
        }
    }

    fn kill_on_close(job: &OwnedHandle, enabled: bool) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        if enabled {
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        // SAFETY: the class, structure and size match and both arguments live through the call.
        if unsafe {
            SetInformationJobObject(
                job.as_raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// A pipe as large as `Stdio::piped()`. The one of `io::pipe` is far smaller, so a command with
    /// a long output would stop for its reader more often.
    pub(super) fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
        let (reader, writer) = hayatty_pty::pipe(64 * 1024)?;
        Ok((
            StdHandle::from(reader).into(),
            StdHandle::from(writer).into(),
        ))
    }

    pub(super) fn spawn(
        cmd: Command,
        output: PipeWriter,
        errors: Option<PipeWriter>,
    ) -> io::Result<(Child, Group)> {
        // SAFETY: the unnamed job is not inherited. The owned handle closes exactly once.
        let job = unsafe { OwnedHandle::from_raw(CreateJobObjectW(null(), null())) }
            .ok_or_else(io::Error::last_os_error)?;
        kill_on_close(&job, true)?;
        // Windows creates the child inside the job. If this process ends at any point from here,
        // the child ends too, and a fast grandchild cannot escape.
        let child = hayatty_pty::spawn_in_job(&cmd, &job, output.into(), errors.map(Into::into))?;
        #[cfg(test)]
        if let Some(then) = tests::SPAWNED.take() {
            then();
        }
        Ok((child, Group(job)))
    }

    pub(super) fn wait(child: &mut Child, control: &Control) -> io::Result<(ExitStatus, bool)> {
        let status = child.wait(INFINITE);
        let previous = control.finish();
        // Keep cleanup armed on cancellation, a failed wait or an unexpected app exit.
        // A completed command can leave a server behind even with a nonzero exit code.
        let code = status?.ok_or(io::ErrorKind::TimedOut)?;
        if let State::Running(group) = &previous {
            kill_on_close(&group.0, false)?;
        }
        let status = ExitStatus::from_raw(code);
        Ok((status, matches!(previous, State::Cancelled)))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    pub(super) use std::io::pipe;
    use std::{
        os::unix::process::CommandExt,
        process::{Child, ExitStatus, Stdio},
    };

    pub(super) struct Group(libc::pid_t);

    impl Group {
        pub(super) fn stop(self) {
            // SAFETY: the unreaped leader pins this private process group until finish().
            unsafe {
                libc::kill(-self.0, libc::SIGKILL);
            }
        }
    }

    pub(super) fn spawn(
        mut cmd: Command,
        output: PipeWriter,
        errors: Option<PipeWriter>,
    ) -> io::Result<(Child, Group)> {
        cmd.stdin(Stdio::null())
            .stdout(output)
            .stderr(errors.map_or_else(Stdio::null, Stdio::from));
        let child = cmd.process_group(0).spawn()?;
        let group = Group(child.id() as libc::pid_t);
        Ok((child, group))
    }

    pub(super) fn wait(child: &mut Child, control: &Control) -> io::Result<(ExitStatus, bool)> {
        // The command may close both streams before exiting. Keep cancellation available
        // while waiting, then invalidate the group *before* its PID can be reused.
        let mut info = std::mem::MaybeUninit::uninit();
        loop {
            // SAFETY: waitid writes to siginfo_t and WNOWAIT leaves reaping to Child.
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.id(),
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOWAIT,
                )
            } == 0
            {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                control.cancel();
                let _ = child.wait();
                return Err(err);
            }
        }
        let cancelled = matches!(control.finish(), State::Cancelled);
        Ok((child.wait()?, cancelled))
    }
}
