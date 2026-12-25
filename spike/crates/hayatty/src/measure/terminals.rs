//! Foreground echo while real terminals keep printing. Every terminal goes through ConPTY or
//! a PTY, so the results include reading, waking the UI and writing input.
use super::{Samples, samples, typing_trial};
use crate::{app::App, measure_window, platform, shell::Launch};
use os::Event;
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::{Command, ExitCode},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

const COUNTS: [usize; 2] = [1, 20];
const KEYS: usize = 200;
const FRAME: Duration = Duration::from_millis(33);
const LINE: Duration = Duration::from_micros(3_333);
const CHUNK: Duration = Duration::from_millis(1);
const UPDATE: Duration = Duration::from_millis(2);

/// The foreground terminal, the first one in the background and the others.
const ROLES: [&str; 3] = ["echo", "first", "load"];

/// What the terminals print. The first scene leaves them waiting.
#[derive(Clone, Copy)]
enum Load {
    /// Small writes that redraw a few rows 30 times a second, as agent CLIs do.
    Agent,
    /// 300 colored lines a second.
    Log,
    /// Large writes without a pause.
    Flood,
    /// 8 MB a second from a single terminal in the background.
    Stream,
    /// Small writes that update a line 500 times a second, in the foreground terminal itself.
    Status,
}
const LOADS: [(Load, &str); 5] = [
    (Load::Agent, "agent"),
    (Load::Log, "log"),
    (Load::Flood, "flood"),
    (Load::Stream, "stream"),
    (Load::Status, "status"),
];

impl Load {
    fn printed_by(self, role: &str) -> bool {
        match self {
            Self::Agent | Self::Log | Self::Flood => role != "echo",
            Self::Stream => role == "first",
            Self::Status => role == "echo",
        }
    }
}

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var("HAYATTY_MEASURE_TERMINALS").as_deref() == Ok("1"))
}

pub fn active() -> bool {
    super::active() && !super::pipeline::active() && enabled()
}

pub(super) fn suite(root: &Path) -> io::Result<Value> {
    let (exe, conpty) = os::install(root)?;
    let mut settings = "single-window = false\nconfirm-workspace-close = false\nshow-git-diff = false\nterminal-font-size = 13\nterminal-font-latin = \"Menlo\"\nshow-sidebar = false\n".to_owned();
    if let Some(conpty) = conpty {
        writeln!(settings, "bundled-conpty = {}", conpty == "bundled").unwrap();
    }
    let mut runs = Vec::new();
    for count in COUNTS {
        let dir = root.join(format!("hayatty-ui-{count}"));
        let config = dir.join("hayatty");
        fs::create_dir_all(&config)?;
        fs::write(config.join("config.toml"), &settings)?;
        fs::write(
            config.join("window-size.json"),
            measure_window::saved_size(),
        )?;
        fs::write(dir.join("count"), count.to_string())?;
        for role in ROLES {
            os::script(&dir, role)?;
        }
        runs.push(super::run_trial(&mut Command::new(&exe), &dir)?);
    }
    // Compare every scene with a window that has only one terminal.
    let p99 = |scene: &Value| scene["echo_ms"]["p99"].as_f64();
    let alone = p99(&runs[0]["idle"]);
    for run in &mut runs[1..] {
        for name in ["idle"].into_iter().chain(LOADS.map(|(_, name)| name)) {
            let scene = &mut run[name];
            scene["p99_delta_ms"] = json!(p99(scene).zip(alone).map(|(many, one)| many - one));
        }
    }
    let mut report = json!({
        "schema": 1, "os": env::consts::OS, "arch": env::consts::ARCH, "version": crate::version(),
        "keys": KEYS, "terminals": runs,
    });
    if let Some(conpty) = conpty {
        report["conpty"] = json!(conpty);
    }
    Ok(report)
}

pub(super) fn launch() -> io::Result<Launch> {
    os::launch("echo")
}

fn count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| fs::read_to_string("count").unwrap().parse().unwrap())
}

pub fn setup(app: &mut App) {
    if !active() {
        return;
    }
    for i in 1..count() {
        app.append_tab(os::launch(ROLES[i.min(2)]).unwrap(), false);
    }
    app.select_tab(0);
}

#[derive(Default)]
pub(super) struct Trial {
    background_bytes: u64,
}

pub(super) fn received(s: &mut Samples, bytes: &[u8], foreground: bool) {
    if foreground {
        s.prompt_received = true;
        // No scene prints this letter, and neither does the setup of either ConPTY.
        s.echoed |= bytes.contains(&b'x');
    } else {
        s.terminals.background_bytes += bytes.len() as u64;
    }
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    // Hold every event for the whole session.
    let steps: Vec<_> = (0..2 * LOADS.len())
        .map(|step| Event::open(step).ok())
        .collect::<Option<_>>()?;
    let start = Instant::now();
    while fs::read_dir("ready").map_or(0, Iterator::count) != count() {
        if start.elapsed() > super::TIMEOUT {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let ready = start.elapsed();
    thread::sleep(Duration::from_secs(2));
    let mut report = json!({
        "count": count(), "grid": samples().grid,
        "ready_after_first_paint_ms": ready.as_secs_f64() * 1000.
    });
    for (name, threads) in os::threads()? {
        report[name] = json!(threads);
    }
    let trial = || {
        let bytes = samples().terminals.background_bytes;
        let cpu = platform::usage()?.0;
        let start = Instant::now();
        let mut typing = typing_trial(post, KEYS, |i| 23 + (i * 13 % 31) as u64)?;
        let seconds = start.elapsed().as_secs_f64();
        typing["seconds"] = json!(seconds);
        typing["cpu_percent"] = json!((platform::usage()?.0 - cpu) / (seconds * 10.));
        typing["background_mb_per_s"] =
            json!((samples().terminals.background_bytes - bytes) as f64 / 1e6 / seconds);
        for (name, threads) in os::threads()? {
            typing[name] = json!(threads);
        }
        Some(typing)
    };
    report["idle"] = trial()?;
    if count() == 1 {
        return Some(report);
    }
    for (i, (_, name)) in LOADS.into_iter().enumerate() {
        steps[2 * i].set().then_some(())?;
        thread::sleep(Duration::from_millis(500));
        report[name] = trial()?;
        steps[2 * i + 1].set().then_some(())?;
        thread::sleep(Duration::from_secs(1));
    }
    Some(report)
}

/// Run inside a terminal under test. No role reads the shell or the user's files.
pub fn child(role: &str) -> ExitCode {
    let run = || -> io::Result<()> {
        let (mut input, output) = os::terminal()?;
        (&output).write_all(b"$ ")?;
        fs::create_dir_all("ready")?;
        File::create(format!("ready/{}", std::process::id()))?;
        // A program that echoes a key and updates its screen does one after the other.
        let turn = Mutex::new(());
        let scenes = || -> io::Result<()> {
            for (i, (load, _)) in LOADS.into_iter().enumerate() {
                if !load.printed_by(role) {
                    continue;
                }
                let (begin, end) = (Event::open(2 * i)?, Event::open(2 * i + 1)?);
                begin.wait();
                print(load, &output, &turn, || end.is_set())?;
            }
            Ok(())
        };
        if role == "echo" {
            return thread::scope(|scope| {
                scope.spawn(scenes);
                let mut buf = [0; 64];
                loop {
                    let n = input.read(&mut buf)?;
                    let _turn = turn.lock().unwrap();
                    (&output).write_all(&buf[..n])?;
                }
            });
        }
        scenes()?;
        loop {
            thread::park();
        }
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn print(
    load: Load,
    mut output: &File,
    turn: &Mutex<()>,
    stop: impl Fn() -> bool,
) -> io::Result<()> {
    // Spread the terminals over a period instead of starting all of them at once.
    let id = std::process::id() / os::PROCESS_ID_STEP;
    let mut next = Instant::now() + FRAME * (id % 19) / 19;
    let mut frame = 0u64;
    let block = (0..700)
        .map(|n| format!("\x1b[3{}mline {n:06} abcdefghijklmnopqrstuvw 0123456789 abcdefghijklmnopqrstuvw\x1b[0m\r\n", 1 + n % 6))
        .collect::<String>();
    while !stop() {
        frame += 1;
        let turn = turn.lock().unwrap();
        match load {
            Load::Flood => {
                output.write_all(block.as_bytes())?;
                continue;
            }
            Load::Log => {
                let line = format!(
                    "\x1b[32m{frame:08}\x1b[0m compiling module {} of 4096\r\n",
                    frame % 4096
                );
                output.write_all(line.as_bytes())?;
                next += LINE;
            }
            Load::Agent => {
                output.write_all(b"\x1b[?2026h")?;
                for row in 0..6 {
                    let mut text = String::new();
                    write!(text, "\x1b[{};1H\x1b[3{}m", 10 + row, 1 + (frame + row) % 6).unwrap();
                    output.write_all(text.as_bytes())?;
                    output.write_all(format!("step {frame:06}").as_bytes())?;
                    output.write_all(" 進行中 reading files\x1b[0m\x1b[K".as_bytes())?;
                }
                output.write_all(b"\x1b[?2026l")?;
                next += FRAME;
            }
            Load::Stream => {
                // 100 of the 700 lines, 81 bytes each.
                let part = block.len() / 7;
                let start = frame as usize % 7 * part;
                output.write_all(&block.as_bytes()[start..start + part])?;
                next += CHUNK;
            }
            Load::Status => {
                output.write_all(b"\x1b7\x1b[30;1H")?;
                output.write_all(b"\x1b[33m")?;
                output.write_all(format!("update {frame:08}").as_bytes())?;
                output.write_all(b"\x1b[0m\x1b8")?;
                next += UPDATE;
            }
        }
        drop(turn);
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    Ok(())
}

/// What each system does its own way. The scenes, the keys and the report are shared.
#[cfg(windows)]
mod os {
    use crate::{platform, shell::Launch};
    use hayatty_pty::OwnedHandle;
    use std::{
        env,
        fs::{self, File},
        io,
        os::windows::io::AsRawHandle,
        path::{Path, PathBuf},
    };
    use windows_sys::Win32::{
        Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        System::{
            Console::{
                ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
                ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WRAP_AT_EOL_OUTPUT, SetConsoleMode,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject},
        },
    };

    /// Process IDs are multiples of four.
    pub const PROCESS_ID_STEP: u32 = 4;

    /// Returns the program to measure and which ConPTY it uses.
    pub fn install(root: &Path) -> io::Result<(PathBuf, Option<&'static str>)> {
        let conpty = env::var_os("HAYATTY_CONPTY_DIR");
        // The app looks for ConPTY next to its executable. Leave the build output alone.
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        let exe = bin.join("hayatty.exe");
        fs::copy(env::current_exe()?, &exe)?;
        if let Some(dir) = &conpty {
            hayatty_pty::pinned_bundle(dir.as_ref())?;
            fs::create_dir(bin.join("ConPTY"))?;
            for name in ["conpty.dll", "OpenConsole.exe"] {
                fs::copy(Path::new(dir).join(name), bin.join("ConPTY").join(name))?;
            }
        }
        let kind = if conpty.is_some() { "bundled" } else { "inbox" };
        Ok((exe, Some(kind)))
    }

    pub fn script(dir: &Path, role: &str) -> io::Result<()> {
        fs::write(
            dir.join(format!("{role}.cmd")),
            format!("@..\\bin\\hayatty.exe --measure-terminal {role}\r\n"),
        )
    }

    pub fn launch(role: &str) -> io::Result<Launch> {
        Launch::batch(format!("{role}.cmd").into())
    }

    /// The console of this process, for its input and its output.
    pub fn terminal() -> io::Result<(File, File)> {
        platform::attach_console();
        let open = |name| File::options().read(true).write(true).open(name);
        let (input, output) = (open(r"\\.\CONIN$")?, open(r"\\.\CONOUT$")?);
        for (file, mode) in [
            (&input, ENABLE_VIRTUAL_TERMINAL_INPUT),
            (
                &output,
                ENABLE_PROCESSED_OUTPUT
                    | ENABLE_WRAP_AT_EOL_OUTPUT
                    | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            ),
        ] {
            // SAFETY: the file owns the console handle.
            if unsafe { SetConsoleMode(file.as_raw_handle(), mode) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((input, output))
    }

    /// A manual-reset event. The trial directory makes the name unique.
    pub struct Event(OwnedHandle);

    impl Event {
        pub fn open(step: usize) -> io::Result<Self> {
            let dir = env::current_dir()?;
            let run = dir.parent().and_then(Path::file_name);
            let run = run.ok_or(io::ErrorKind::NotFound)?.to_string_lossy();
            let name: Vec<u16> = format!("Local\\{run}-{}-{step}\0", super::count())
                .encode_utf16()
                .collect();
            // SAFETY: the name is NUL-terminated, and the handle is owned once.
            unsafe { OwnedHandle::from_raw(CreateEventW(std::ptr::null(), 1, 0, name.as_ptr())) }
                .map(Self)
                .ok_or_else(io::Error::last_os_error)
        }

        pub fn set(&self) -> bool {
            // SAFETY: self owns the event.
            unsafe { SetEvent(self.0.as_raw()) != 0 }
        }

        pub fn wait(&self) {
            self.reached(INFINITE);
        }

        pub fn is_set(&self) -> bool {
            self.reached(0)
        }

        fn reached(&self, ms: u32) -> bool {
            // SAFETY: self owns the event.
            unsafe { WaitForSingleObject(self.0.as_raw(), ms) == WAIT_OBJECT_0 }
        }
    }

    /// The names and values to report.
    pub fn threads() -> Option<[(&'static str, u32); 1]> {
        // SAFETY: the snapshot is owned, and every entry has the size the API expects.
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if raw == INVALID_HANDLE_VALUE {
                return None;
            }
            let snapshot = OwnedHandle::from_raw(raw)?;
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot.as_raw(), &mut entry);
            while more != 0 {
                if entry.th32ProcessID == std::process::id() {
                    return Some([("threads", entry.cntThreads)]);
                }
                more = Process32NextW(snapshot.as_raw(), &mut entry);
            }
        }
        None
    }
}

/// What each system does its own way. The scenes, the keys and the report are shared.
#[cfg(target_os = "macos")]
mod os {
    use crate::shell::Launch;
    use std::{
        env,
        ffi::CString,
        fs::{self, File},
        io::{self, Write},
        mem::MaybeUninit,
        os::{
            fd::{AsFd, AsRawFd},
            unix::fs::{OpenOptionsExt, symlink},
        },
        path::{Path, PathBuf},
    };

    pub const PROCESS_ID_STEP: u32 = 1;

    /// Returns the program to measure. There is no ConPTY.
    pub fn install(root: &Path) -> io::Result<(PathBuf, Option<&'static str>)> {
        let exe = env::current_exe()?;
        // Lets the scripts name the program without quoting its path.
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        symlink(&exe, bin.join("hayatty"))?;
        Ok((exe, None))
    }

    /// A tab starts its shell with -l alone. The script swaps that for the role.
    pub fn script(dir: &Path, role: &str) -> io::Result<()> {
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(dir.join(role))?;
        writeln!(
            file,
            "#!/bin/sh\nexec ../bin/hayatty --measure-terminal {role}"
        )
    }

    pub fn launch(role: &str) -> io::Result<Launch> {
        Launch::program(role.into())
    }

    /// The terminal of this process, for its input and its output.
    pub fn terminal() -> io::Result<(File, File)> {
        // nohup passes on an ignored SIGHUP. The program must still end with its terminal.
        // SAFETY: restores the default action.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
        let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        raw(&input)?;
        Ok((input, output))
    }

    // Otherwise the driver would echo the keys, hold them until Enter and add a CR to every LF.
    pub(super) fn raw(terminal: &File) -> io::Result<()> {
        let mut attr = MaybeUninit::uninit();
        // SAFETY: the file owns the descriptor, and tcgetattr initializes attr on success.
        unsafe {
            if libc::tcgetattr(terminal.as_raw_fd(), attr.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut attr = attr.assume_init();
            libc::cfmakeraw(&mut attr);
            if libc::tcsetattr(terminal.as_raw_fd(), libc::TCSANOW, &attr) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// A FIFO that nobody reads. The byte that sets it stays there for every terminal.
    pub struct Event(File);

    impl Event {
        pub fn open(step: usize) -> io::Result<Self> {
            Self::at(Path::new(&format!("step-{step}")))
        }

        pub(super) fn at(path: &Path) -> io::Result<Self> {
            let name = CString::new(path.as_os_str().as_encoded_bytes())?;
            // SAFETY: the name is NUL-terminated.
            if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
                let err = io::Error::last_os_error();
                // Whoever comes first creates it.
                if err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(err);
                }
            }
            // Holding both ends keeps the byte and never waits for the other side.
            File::options().read(true).write(true).open(path).map(Self)
        }

        pub fn set(&self) -> bool {
            (&self.0).write_all(b"1").is_ok()
        }

        pub fn wait(&self) {
            while !self.reached(-1) {}
        }

        pub fn is_set(&self) -> bool {
            self.reached(0)
        }

        fn reached(&self, ms: i32) -> bool {
            let mut fd = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd is the only entry and stays writable during the call.
            unsafe { libc::poll(&mut fd, 1, ms) == 1 }
        }
    }

    /// The names and values to report. Dispatch workers come and go with the load, so only
    /// the count without them compares exactly.
    pub fn threads() -> Option<[(&'static str, u32); 2]> {
        // From sys/proc_info.h. The first of its four numbers counts the workers.
        const PROC_PIDWORKQUEUEINFO: i32 = 12;
        let mut queue = [0u32; 4];
        let mut task = MaybeUninit::<libc::proc_taskinfo>::uninit();
        let size = size_of::<libc::proc_taskinfo>() as i32;
        // SAFETY: each call gets the size of its buffer. Check the returned length before
        // reading task.
        let all = unsafe {
            let pid = libc::getpid();
            // Leaves the zeros if there has been no worker yet.
            libc::proc_pidinfo(
                pid,
                PROC_PIDWORKQUEUEINFO,
                0,
                queue.as_mut_ptr().cast(),
                size_of_val(&queue) as i32,
            );
            let n = libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                task.as_mut_ptr().cast(),
                size,
            );
            (n == size).then(|| task.assume_init().pti_threadnum as u32)?
        };
        Some([
            ("threads", all),
            ("threads_without_workers", all.saturating_sub(queue[0])),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_foreground_can_complete_an_echo() {
        let mut s = Samples::default();
        received(&mut s, b"\x1b[31mline x", false);
        assert!(!s.echoed && !s.prompt_received);
        assert_eq!(s.terminals.background_bytes, 11);
        received(&mut s, b"$ ", true);
        assert!(!s.echoed && s.prompt_received);
        received(&mut s, b"\x1b[?25lx\x1b[?25h", true);
        assert!(s.echoed);
        assert_eq!(s.terminals.background_bytes, 11);
    }

    #[test]
    fn no_scene_prints_the_letter_of_an_echo() {
        let path = env::temp_dir().join(format!("hayatty-scene-{}", std::process::id()));
        for (load, name) in LOADS {
            let left = std::cell::Cell::new(3);
            let stop = || left.replace(left.get() - 1) == 0;
            print(load, &File::create(&path).unwrap(), &Mutex::new(()), stop).unwrap();
            let printed = fs::read(&path).unwrap();
            assert!(!printed.is_empty() && !printed.contains(&b'x'), "{name}");
            // Only the scene about the foreground itself makes it print.
            assert_eq!(load.printed_by(ROLES[0]), name == "status");
            assert_eq!(load.printed_by(ROLES[1]), name != "status");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_thread_count_covers_every_thread_of_the_process() {
        let barrier = std::sync::Barrier::new(41);
        let counts = thread::scope(|scope| {
            for _ in 0..40 {
                scope.spawn(|| barrier.wait());
            }
            let counts = os::threads();
            barrier.wait();
            counts
        });
        for (name, count) in counts.unwrap() {
            assert!(count > 40, "{name}: {count}");
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use crate::shell::{Output, Shell};
    use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, GlobalQueueIdentifier};
    use std::{
        cell::Cell,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::symlink,
        },
        path::PathBuf,
        ptr,
        sync::{Arc, Barrier, mpsc},
    };

    const LIMIT: Duration = Duration::from_secs(10);

    /// The scripts must work wherever the temporary folder is.
    fn folder() -> PathBuf {
        let name = format!("hayatty 'ui' {}", getrandom::u64().unwrap());
        let dir = env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn cpu() -> Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: time is writable during the call.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    #[test]
    fn an_event_stays_set_for_every_terminal_and_waiting_for_it_does_not_spin() {
        const WAIT: Duration = Duration::from_millis(200);
        let dir = folder();
        let open = || Event::at(&dir.join("step")).unwrap();
        let (done, waited) = mpsc::channel();
        // Whichever side comes first creates the event.
        for _ in 0..3 {
            let (event, done) = (open(), done.clone());
            assert!(!event.is_set());
            thread::spawn(move || {
                let start = cpu();
                event.wait();
                done.send(cpu() - start)
            });
        }
        let app = open();
        assert!(waited.recv_timeout(WAIT).is_err());
        assert!(app.set());
        for _ in 0..3 {
            let used = waited.recv_timeout(LIMIT).unwrap();
            assert!(used < WAIT / 10, "{used:?}");
        }
        for event in [app, open()] {
            assert!(event.is_set() && event.is_set());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    fn terminal() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        let null = ptr::null_mut();
        // SAFETY: openpty initializes two distinct descriptors on success.
        unsafe {
            assert_eq!(
                libc::openpty(&mut master, &mut slave, null, null.cast(), null.cast()),
                0
            );
            for fd in [master, slave] {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        }
    }

    #[test]
    fn the_terminal_delivers_each_scene_as_written() {
        let dir = folder();
        for ((load, name), steps) in LOADS.into_iter().zip([3, 9, 2, 9, 9]) {
            let run = |output: &File| {
                let left = Cell::new(steps);
                let stop = || left.replace(left.get() - 1) == 0;
                print(load, output, &Mutex::new(()), stop)
            };
            let file = File::create(dir.join(name)).unwrap();
            run(&file).unwrap();
            let expected = fs::read(dir.join(name)).unwrap();
            let (mut master, slave) = terminal();
            os::raw(&slave).unwrap();
            let mut bytes = vec![0; expected.len()];
            let (done, received) = mpsc::channel();
            thread::spawn(move || {
                // Leaving closes the terminal. A writer with more to say then fails.
                done.send(master.read_exact(&mut bytes).map(|()| bytes))
            });
            run(&slave).unwrap();
            let received = received.recv_timeout(LIMIT).unwrap().unwrap();
            assert!(received == expected, "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_key_reaches_the_program_at_once_and_only_the_program_echoes_it() {
        let (mut master, mut slave) = terminal();
        os::raw(&slave).unwrap();
        master.write_all(b"x").unwrap();
        let mut fd = libc::pollfd {
            fd: slave.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is the only entry and stays writable during the call.
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 2000) }, 1);
        let mut key = [0; 8];
        assert_eq!(slave.read(&mut key).unwrap(), 1);
        slave.write_all(b"[x]").unwrap();
        let mut echo = [0; 3];
        master.read_exact(&mut echo).unwrap();
        assert_eq!((key[0], &echo), (b'x', b"[x]"));
    }

    #[test]
    fn dispatch_workers_are_left_out_of_the_second_thread_count() {
        const WORKERS: usize = 4;
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::Default,
        ));
        let (started, waiting) = mpsc::channel();
        let barrier = Arc::new(Barrier::new(WORKERS + 1));
        for _ in 0..WORKERS {
            let (started, barrier) = (started.clone(), barrier.clone());
            queue.exec_async(move || {
                let _ = started.send(());
                barrier.wait();
            });
        }
        for _ in 0..WORKERS {
            waiting.recv_timeout(LIMIT).unwrap();
        }
        let [(_, all), (_, others)] = os::threads().unwrap();
        barrier.wait();
        assert!(all >= others + WORKERS as u32, "{all} {others}");
    }

    #[test]
    fn a_tab_runs_the_measured_program_with_its_role() {
        let root = folder();
        let (bin, dir) = (root.join("bin"), root.join("trial"));
        for dir in [&bin, &dir] {
            fs::create_dir(dir).unwrap();
        }
        // Stands in for the app and prints what it was given.
        symlink("/bin/echo", bin.join("hayatty")).unwrap();
        os::script(&dir, "load").unwrap();
        let launch = Launch::program(dir.join("load")).unwrap();
        assert_eq!((launch.name.as_str(), &launch.dir), ("load", &dir));
        let relative = Launch::program("load".into()).unwrap();
        assert_eq!(relative.dir, env::current_dir().unwrap());
        let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
        let mut text = Vec::new();
        while let Output::Data(bytes) = shell.recv_output(LIMIT).unwrap() {
            text.extend_from_slice(bytes.as_slice());
        }
        assert_eq!(text, b"--measure-terminal load\r\n");
        fs::remove_dir_all(root).unwrap();
    }
}
