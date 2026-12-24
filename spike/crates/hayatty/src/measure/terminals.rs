//! Foreground echo while other real terminals keep printing. Every terminal goes
//! through ConPTY, so the results include reading, waking the UI and writing input.
use super::{Samples, samples, typing_trial};
use crate::{app::App, measure_window, platform, shell::Launch};
use hayatty_pty::OwnedHandle;
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Command, ExitCode},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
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

const COUNTS: [usize; 2] = [1, 20];
const KEYS: usize = 200;
const FRAME: Duration = Duration::from_millis(33);
const LINE: Duration = Duration::from_micros(3_333);

/// What the background terminals do. The first scene leaves them waiting.
#[derive(Clone, Copy)]
enum Load {
    /// Small writes that redraw a few rows 30 times a second, as agent CLIs do.
    Agent,
    /// 300 colored lines a second.
    Log,
    /// Large writes without a pause.
    Flood,
}
const LOADS: [(Load, &str); 3] = [
    (Load::Agent, "agent"),
    (Load::Log, "log"),
    (Load::Flood, "flood"),
];

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var("HAYATTY_MEASURE_TERMINALS").as_deref() == Ok("1"))
}

pub fn active() -> bool {
    super::active() && !super::pipeline::active() && enabled()
}

pub(super) fn suite(root: &Path) -> io::Result<Value> {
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
    let mut runs = Vec::new();
    for count in COUNTS {
        let dir = root.join(format!("hayatty-ui-{count}"));
        let config = dir.join("hayatty");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("config.toml"),
            format!(
                "single-window = false\nconfirm-workspace-close = false\nshow-git-diff = false\nterminal-font-size = 13\nterminal-font-latin = \"Menlo\"\nshow-sidebar = false\nbundled-conpty = {}\n",
                conpty.is_some()
            ),
        )?;
        fs::write(
            config.join("window-size.json"),
            measure_window::saved_size(),
        )?;
        fs::write(dir.join("count"), count.to_string())?;
        for role in ["echo", "load"] {
            fs::write(
                dir.join(format!("{role}.cmd")),
                format!("@..\\bin\\hayatty.exe --measure-terminal {role}\r\n"),
            )?;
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
    Ok(json!({
        "schema": 1, "os": env::consts::OS, "arch": env::consts::ARCH, "version": crate::version(),
        "conpty": if conpty.is_some() {"bundled"} else {"inbox"}, "keys": KEYS, "terminals": runs,
    }))
}

pub(super) fn launch() -> io::Result<Launch> {
    Launch::batch("echo.cmd".into())
}

fn count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| fs::read_to_string("count").unwrap().parse().unwrap())
}

pub fn setup(app: &mut App) {
    if !active() {
        return;
    }
    for _ in 1..count() {
        app.append_tab(Launch::batch("load.cmd".into()).unwrap(), false);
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
        // No background output contains this letter, and neither does the setup of either ConPTY.
        s.echoed |= bytes.contains(&b'x');
    } else {
        s.terminals.background_bytes += bytes.len() as u64;
    }
}

fn threads() -> Option<u32> {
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
                return Some(entry.cntThreads);
            }
            more = Process32NextW(snapshot.as_raw(), &mut entry);
        }
    }
    None
}

/// One manual-reset event per step. The trial directory makes the names unique.
fn event(step: usize) -> io::Result<OwnedHandle> {
    let dir = env::current_dir()?;
    let run = dir.parent().and_then(Path::file_name);
    let run = run.ok_or(io::ErrorKind::NotFound)?.to_string_lossy();
    let name: Vec<u16> = format!("Local\\{run}-{}-{step}\0", count())
        .encode_utf16()
        .collect();
    // SAFETY: the name is NUL-terminated, and the handle is owned once.
    unsafe { OwnedHandle::from_raw(CreateEventW(std::ptr::null(), 1, 0, name.as_ptr())) }
        .ok_or_else(io::Error::last_os_error)
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    let steps: Vec<_> = (0..2 * LOADS.len())
        .map(|step| event(step).ok())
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
        "count": count(), "grid": samples().grid, "threads": threads()?,
        "ready_after_first_paint_ms": ready.as_secs_f64() * 1000.
    });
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
        typing["threads"] = json!(threads()?);
        Some(typing)
    };
    report["idle"] = trial()?;
    if count() == 1 {
        return Some(report);
    }
    for (i, (_, name)) in LOADS.into_iter().enumerate() {
        let signal = |step: usize| unsafe {
            // SAFETY: the vector owns the event for the whole session.
            SetEvent(steps[step].as_raw()) != 0
        };
        signal(2 * i).then_some(())?;
        thread::sleep(Duration::from_millis(500));
        report[name] = trial()?;
        signal(2 * i + 1).then_some(())?;
        thread::sleep(Duration::from_secs(1));
    }
    Some(report)
}

/// Run inside a terminal under test. Neither role reads the shell or the user's files.
pub fn child(role: &str) -> ExitCode {
    platform::attach_console();
    let run = || -> io::Result<()> {
        let open = |name| File::options().read(true).write(true).open(name);
        let (mut input, output) = (open(r"\\.\CONIN$")?, open(r"\\.\CONOUT$")?);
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
        (&output).write_all(b"$ ")?;
        fs::create_dir_all("ready")?;
        File::create(format!("ready/{}", std::process::id()))?;
        if role == "echo" {
            let mut buf = [0; 64];
            loop {
                let n = input.read(&mut buf)?;
                (&output).write_all(&buf[..n])?;
            }
        }
        for (i, (load, _)) in LOADS.into_iter().enumerate() {
            let (begin, end) = (event(2 * i)?, event(2 * i + 1)?);
            // SAFETY: both events outlive their waits.
            let wait = |e: &OwnedHandle, ms| unsafe {
                WaitForSingleObject(e.as_raw(), ms) == WAIT_OBJECT_0
            };
            wait(&begin, INFINITE);
            print(load, &output, || wait(&end, 0))?;
        }
        loop {
            thread::park();
        }
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn print(load: Load, mut output: &File, stop: impl Fn() -> bool) -> io::Result<()> {
    // Spread the terminals over a period instead of starting all of them at once.
    let id = std::process::id();
    let mut next = Instant::now() + FRAME * (id / 4 % 19) / 19;
    let mut frame = 0u64;
    let block = (0..700)
        .map(|n| format!("\x1b[3{}mline {n:06} abcdefghijklmnopqrstuvw 0123456789 abcdefghijklmnopqrstuvw\x1b[0m\r\n", 1 + n % 6))
        .collect::<String>();
    while !stop() {
        frame += 1;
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
        }
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    Ok(())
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
}
