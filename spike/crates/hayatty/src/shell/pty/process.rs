//! Start a shell on its terminal, and look for its end.
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr},
    fs::File,
    io,
    mem::MaybeUninit,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, process::ExitStatusExt},
    },
    process::{Command, ExitStatus},
    ptr::{self, NonNull},
    sync::atomic::{AtomicI32, Ordering::Relaxed},
};

// The libc crate does not have it.
unsafe extern "C" {
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
    ) -> libc::c_int;
}

/// A child of this app. Nothing else waits for it.
pub(super) struct Process {
    pid: libc::pid_t,
    status: Option<ExitStatus>,
    /// Why the child could not run its program.
    error: Shared,
}

impl Process {
    pub(super) fn id(&self) -> libc::pid_t {
        self.pid
    }

    /// Reap the child if it has ended. Before that no other process can get its PID.
    /// It is an error if the child has ended without running its program.
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            let mut status = 0;
            // SAFETY: the status is writable, and the child has not been reaped.
            match unsafe { libc::waitpid(self.pid, &raw mut status, libc::WNOHANG) } {
                0 => return Ok(None),
                -1 => return Err(io::Error::last_os_error()),
                _ => self.status = Some(ExitStatus::from_raw(status)),
            }
        }
        check(self.error.number().load(Relaxed))?;
        Ok(self.status)
    }
}

/// A number that a child can still change after `fork`.
struct Shared(NonNull<AtomicI32>);

// SAFETY: this process has no other pointer to the memory, and the number is atomic.
unsafe impl Send for Shared {}

impl Shared {
    fn new() -> io::Result<Self> {
        // SAFETY: this maps new memory, which holds zero.
        let memory = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size_of::<AtomicI32>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_SHARED,
                -1,
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let memory = NonNull::new(memory.cast()).ok_or(io::ErrorKind::OutOfMemory)?;
        Ok(Self(memory))
    }

    fn number(&self) -> &AtomicI32 {
        // SAFETY: the memory stays mapped until the drop.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the memory was mapped with this size, and nothing refers to it any more.
        unsafe { libc::munmap(self.0.as_ptr().cast(), size_of::<AtomicI32>()) };
    }
}

struct Actions(libc::posix_spawn_file_actions_t);

impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: only initialized actions are wrapped.
        unsafe { libc::posix_spawn_file_actions_destroy(&raw mut self.0) };
    }
}

struct Attributes(libc::posix_spawnattr_t);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only initialized attributes are wrapped.
        unsafe { libc::posix_spawnattr_destroy(&raw mut self.0) };
    }
}

fn check(code: libc::c_int) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

fn c_string(text: &OsStr) -> io::Result<CString> {
    Ok(CString::new(text.as_bytes())?)
}

/// Start `command` as the leader of a session on `terminal`. An open `folder` takes the
/// place of the one that the command names.
///
/// The shell gets the terminal and no other descriptor. Other threads start programs at any
/// moment, and on macOS the pipes of the standard library are not close-on-exec from the
/// start. A shell that kept the end of one would keep its reader waiting for as long as it
/// runs. `Command::spawn` reads such a pipe to learn whether the program runs. Nothing waits
/// for that here. If it does not, `try_wait` tells why.
///
/// The program is a path. There is no search for it.
pub(super) fn spawn(
    command: &Command,
    terminal: &File,
    folder: Option<&File>,
) -> io::Result<Process> {
    let arguments = [command.get_program()]
        .into_iter()
        .chain(command.get_args())
        .map(c_string)
        .collect::<io::Result<Vec<_>>>()?;
    let mut variables: BTreeMap<_, _> = std::env::vars_os().collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => variables.insert(name.to_owned(), value.to_owned()),
            None => variables.remove(name),
        };
    }
    crate::shell::set_shell_lang(&mut variables);
    let variables = variables
        .into_iter()
        .map(|(mut variable, value)| {
            variable.push("=");
            variable.push(value);
            c_string(&variable)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let pointers = |strings: &[CString]| -> Vec<_> {
        let strings = strings.iter().map(|s| s.as_ptr().cast_mut());
        strings.chain([ptr::null_mut()]).collect()
    };
    let (argv, envp) = (pointers(&arguments), pointers(&variables));
    let path = command
        .get_current_dir()
        .map(|path| c_string(path.as_os_str()));
    let path = path.transpose()?;
    let (folder, terminal) = (folder.map(File::as_raw_fd), terminal.as_raw_fd());
    let error = Shared::new()?;
    // SAFETY: the calls get initialized objects, open descriptors, strings that end with NUL
    // and lists that end with a null pointer. Between fork and exec the child makes system
    // calls only. Another thread may have held a lock, and here nobody releases it.
    unsafe {
        let mut actions = ptr::null_mut();
        check(libc::posix_spawn_file_actions_init(&raw mut actions))?;
        let mut actions = Actions(actions);
        let actions = &raw mut actions.0;
        for fd in 0..3 {
            check(posix_spawn_file_actions_addinherit_np(actions, fd))?;
        }
        let mut attributes = ptr::null_mut();
        check(libc::posix_spawnattr_init(&raw mut attributes))?;
        let mut attributes = Attributes(attributes);
        let attributes = &raw mut attributes.0;
        // No signal is blocked or ignored, whatever holds for this app.
        let mut signals = MaybeUninit::uninit();
        let signals = signals.as_mut_ptr();
        libc::sigemptyset(signals);
        check(libc::posix_spawnattr_setsigmask(attributes, signals))?;
        libc::sigfillset(signals);
        check(libc::posix_spawnattr_setsigdefault(attributes, signals))?;
        let flags = libc::POSIX_SPAWN_SETEXEC
            | libc::POSIX_SPAWN_CLOEXEC_DEFAULT
            | libc::POSIX_SPAWN_SETSIGMASK
            | libc::POSIX_SPAWN_SETSIGDEF;
        check(libc::posix_spawnattr_setflags(attributes, flags as _))?;

        let pid = libc::fork();
        if pid == 0 {
            // `posix_spawn` alone can start a session, but not one that has a terminal.
            // The folder comes first. Its descriptor can be one that the terminal takes.
            let failed = libc::setsid() < 0
                || match (folder, &path) {
                    (Some(folder), _) => libc::fchdir(folder) < 0,
                    (None, Some(path)) => libc::chdir(path.as_ptr()) < 0,
                    (None, None) => false,
                }
                // The terminal can have one of these numbers already. Then `dup2` leaves it
                // close-on-exec, and `posix_spawn` would not find it any more.
                || (0..3).any(|fd| {
                    libc::dup2(terminal, fd) < 0 || libc::fcntl(fd, libc::F_SETFD, 0) < 0
                })
                || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0;
            let code = if failed {
                *libc::__error()
            } else {
                libc::posix_spawn(
                    ptr::null_mut(),
                    argv[0],
                    actions,
                    attributes,
                    argv.as_ptr(),
                    envp.as_ptr(),
                )
            };
            error.number().store(code, Relaxed);
            libc::_exit(127);
        }
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Process {
            pid,
            status: None,
            error,
        })
    }
}
