//! Read-only command output. There is no PTY, line editor or input worker.
#[cfg(test)]
mod tests;
use super::{Destination, Output, Shell, Sink, Wake, Worker};
use std::{
    cell::Cell,
    ffi::OsString,
    io::{self, Read},
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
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
    /// until both the stdout reader and the child have finished.
    pub(crate) fn capture<T>(
        &self,
        mut cmd: Command,
        parse: impl FnOnce(ChildStdout) -> Option<T>,
    ) -> Option<(bool, T)> {
        if matches!(*self.0.lock().unwrap(), State::Cancelled) {
            return None;
        }
        let (mut child, group) = platform::spawn(cmd.stdout(Stdio::piped())).ok()?;
        self.attach(group);
        let result = child.stdout.take().and_then(parse);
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
        output,
        ready: None,
    }
}

fn run(mut cmd: Command, control: &Control, sink: &Sink) -> io::Result<String> {
    let (mut reader, writer) = io::pipe()?;
    cmd.stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    if matches!(*control.0.lock().unwrap(), State::Cancelled) {
        return Ok("Cancelled".into());
    }
    let (mut child, group) = platform::spawn(&mut cmd)?;
    drop(cmd); // Both parent copies of the write end must close before reading to EOF.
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

#[cfg(windows)]
mod platform {
    use super::*;
    use hayatty_pty::OwnedHandle;
    use std::{
        os::windows::{
            io::AsRawHandle,
            process::{ChildExt, CommandExt},
        },
        process::ExitStatus,
        ptr::null,
    };
    use windows_sys::Win32::System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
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

    pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Group)> {
        // SAFETY: the unnamed job is not inherited. The owned handle closes exactly once.
        let job = unsafe { OwnedHandle::from_raw(CreateJobObjectW(null(), null())) }
            .ok_or_else(io::Error::last_os_error)?;
        kill_on_close(&job, true)?;
        // Assign before the first instruction so a fast grandchild cannot escape the job.
        let mut child = cmd
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()?;
        // SAFETY: Child owns both handles, and the main thread was created suspended.
        if unsafe {
            AssignProcessToJobObject(job.as_raw(), child.as_raw_handle()) == 0
                || ResumeThread(child.main_thread_handle().as_raw_handle()) == u32::MAX
        } {
            let err = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        Ok((child, Group(job)))
    }

    pub(super) fn wait(child: &mut Child, control: &Control) -> io::Result<(ExitStatus, bool)> {
        let status = child.wait();
        let previous = control.finish();
        // Keep cleanup armed on cancellation, a failed wait or an unexpected app exit.
        // A completed command can leave a server behind even with a nonzero exit code.
        let status = status?;
        if let State::Running(group) = &previous {
            kill_on_close(&group.0, false)?;
        }
        Ok((status, matches!(previous, State::Cancelled)))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{os::unix::process::CommandExt, process::ExitStatus};

    pub(super) struct Group(libc::pid_t);

    impl Group {
        pub(super) fn stop(self) {
            // SAFETY: the unreaped leader pins this private process group until finish().
            unsafe {
                libc::kill(-self.0, libc::SIGKILL);
            }
        }
    }

    pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Group)> {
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
