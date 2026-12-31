//! Opt-in desktop measurements. Only the trial process substitutes a synthetic
//! echo worker for the shell. Neither the input nor terminal contents are saved.
use crate::{
    app::App,
    measure_window, platform,
    shell::{Input, Launch, Output},
};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::{Command, ExitCode},
    sync::{Condvar, Mutex, OnceLock, mpsc::Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
pub mod commands;
#[cfg(windows)]
pub mod drag;
mod echo_frames;
pub mod headers;
mod machine;
mod operations;
pub mod pipeline;
pub mod terminals;
mod updates;
mod validity;
// `make compare-ghostty-resources` plays the same clip.
#[path = "../../hayatty-bench/src/rain.rs"]
mod rain;
mod video;
#[cfg(windows)]
pub mod wheel;

const KEYS: usize = 40;
const BURST: usize = 400;
const LOG_ROWS: usize = 200;
const LOAD_CHUNKS: usize = 32 * 1024;
const LOAD_BYTES: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(10);
const STAMP: &str = "HAYATTY_MEASURE_START_NS";
const PROMPT: &[u8] = b"$ ";
const END: &[u8] = b"\r\ndone";

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

pub fn run(target: &Path) -> ExitCode {
    let id = format!("hayatty-ui-{}-{}", now_ns(), std::process::id());
    let root = env::temp_dir().join(&id);
    let report = target.join(format!("{id}.json"));
    let result = fs::create_dir(&root).and_then(|_| {
        let result = launch(&root, &report);
        // This invocation created the unique directory above.
        let cleanup = fs::remove_dir_all(&root);
        result.and(cleanup)
    });
    match result {
        Ok(()) => {
            println!("{}", report.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("UI measurement failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn collect(root: &Path, requested: Option<[i32; 2]>, clip: Option<&str>) -> io::Result<Value> {
    let config = root.join("hayatty");
    fs::create_dir(&config)?;
    let mut settings = format!(
        "single-window = false\nconfirm-workspace-close = false\nshow-git-diff = {}\n",
        requested.is_none()
    );
    if let Some(size) = requested {
        fs::write(config.join("window-size.json"), serde_json::to_vec(&size)?)?;
    } else if row_trial() {
        fs::write(config.join("window-size.json"), "[2510,1370]")?;
    }
    if clip.is_some() || requested.is_none() && fixed_log() {
        // 120 列 × 40 行で開く。固定ログでは、ほかの大きさの結果を painted が捨てる。
        fs::write(
            config.join("window-size.json"),
            measure_window::saved_size(),
        )?;
        settings.push_str(
            "show-sidebar = false\nterminal-font-size = 13\nterminal-font-latin = \"Menlo\"\n",
        );
    }
    #[cfg(windows)]
    if drag::requested() {
        settings.push_str("copy-on-select = false\n");
    }
    fs::write(config.join("config.toml"), settings)?;
    let mut git = Command::new("git");
    let mut child = Command::new(env::current_exe()?);
    for cmd in [&mut git, &mut child] {
        cmd.current_dir(root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR");
    }
    if requested.is_some() {
        fs::create_dir(root.join("repo"))?;
    } else if !git
        .args(["init", "--quiet", "--template=", "repo"])
        .status()?
        .success()
    {
        return Err(io::Error::other("git init failed"));
    }
    if let Some(clip) = clip {
        child.env(video::TRIAL, clip);
    }
    run_trial(&mut child, root)
}

fn run_trial(child: &mut Command, root: &Path) -> io::Result<Value> {
    child
        .arg("--measure-ui-trial")
        .current_dir(root)
        .env("XDG_CONFIG_HOME", root);
    if !child.env(STAMP, now_ns().to_string()).status()?.success() {
        return Err(io::Error::other(
            "trial did not complete; keep the window visible and untouched",
        ));
    }
    let report = fs::read(root.join("report.json"))?;
    Ok(serde_json::from_slice(&report)?)
}

fn launch(root: &Path, report: &Path) -> io::Result<()> {
    let mut data = if terminals::enabled() {
        terminals::suite(root)?
    } else if headers::enabled() {
        headers::suite(root)?
    } else {
        collect(root, None, None)?
    };
    if data.get("idle").is_some() {
        // Each clip plays in an app of its own, so it cannot affect the other samples.
        for clip in video::CLIPS {
            let dir = root.join(format!("hayatty-ui-{clip}"));
            fs::create_dir(&dir)?;
            data[clip] = collect(&dir, None, Some(clip))?;
        }
    }
    let incomplete = validity::incomplete(&data);
    if let Ok(head) = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        && head.status.success()
    {
        data["head"] = Value::String(String::from_utf8_lossy(&head.stdout).trim().to_owned());
    }
    fs::File::create_new(report)?.write_all(&serde_json::to_vec_pretty(&data)?)?;
    if incomplete {
        return Err(io::Error::other(format!(
            "trial did not complete; keep the window visible and untouched. {} has the reasons",
            report.display()
        )));
    }
    Ok(())
}

#[derive(Default, Copy, Clone)]
struct Counts {
    paints: u64,
    paint_time: Duration,
    notifications: u64,
    git: u64,
    full_paints: u64,
    header_updates: u64,
    blinks: u64,
}

impl Counts {
    fn delta(self, before: Self) -> Value {
        let mut events = json!({
            "paints": self.paints - before.paints,
            "paint_ms": (self.paint_time - before.paint_time).as_secs_f64() * 1000.,
            "output_notifications": self.notifications - before.notifications,
            "git_children": self.git - before.git,
            "blinks": self.blinks - before.blinks,
        });
        if headers::active() {
            events["full_paints"] = json!(self.full_paints - before.full_paints);
            events["header_updates"] = json!(self.header_updates - before.header_updates);
        }
        events
    }
}

#[derive(Default)]
struct Samples {
    grid: (usize, usize),
    window: pipeline::WindowTiming,
    headers: headers::Trial,
    #[cfg(windows)]
    drag: drag::Timing,
    #[cfg(windows)]
    wheel: wheel::Trial,
    #[cfg(windows)]
    commands: commands::Timing,
    terminals: terminals::Trial,
    counts: Counts,
    prompt_received: bool,
    first_ns: Option<u128>,
    focus: validity::Focus,
    producer: Option<Producer>,
    pending: Option<Instant>,
    echoed: bool,
    end_received: bool,
    end_painted: bool,
    keys: Vec<Duration>,
    burst_paints: Option<Vec<Duration>>,
    report: Option<Value>,
}

static START: OnceLock<u128> = OnceLock::new();
static SAMPLES: OnceLock<Mutex<Samples>> = OnceLock::new();
static CHANGED: Condvar = Condvar::new();

fn samples() -> std::sync::MutexGuard<'static, Samples> {
    SAMPLES.get_or_init(Default::default).lock().unwrap()
}

pub fn active() -> bool {
    START.get().is_some()
}

/// Whether a synthetic worker stands in for the shell.
pub fn synthetic() -> bool {
    operations::running() || active() && !pipeline::active() && !terminals::active()
}

pub fn trial() -> ExitCode {
    let Some(start) = env::var(STAMP).ok().and_then(|s| s.parse().ok()) else {
        return ExitCode::FAILURE;
    };
    let Ok(cwd) = env::current_dir() else {
        return ExitCode::FAILURE;
    };
    if !cwd
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("hayatty-ui-"))
        || env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .and_then(|p| p.canonicalize().ok())
            != cwd.canonicalize().ok()
    {
        return ExitCode::FAILURE;
    }
    let launch = if terminals::enabled() {
        terminals::launch()
    } else {
        Launch::directory("repo".into())
    };
    let Ok(launch) = launch else {
        return ExitCode::FAILURE;
    };
    START.set(start).unwrap();
    if crate::open_window(launch) != ExitCode::SUCCESS {
        return ExitCode::FAILURE;
    }
    let Some(report) = samples().report.take() else {
        return ExitCode::FAILURE;
    };
    if fs::File::create_new("report.json")
        .and_then(|mut f| f.write_all(&serde_json::to_vec_pretty(&report)?))
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn row_trial() -> bool {
    env::var_os("HAYATTY_MEASURE_ROWS").is_some()
}

fn fixed_log() -> bool {
    env::var_os("HAYATTY_MEASURE_LOG").is_some()
}

// 1 文字ずつ書体を探して描く記号・仮名・絵文字・アイコン・結合文字。全部で 25 桁。
const SYMBOLS: &str = "⏺ abcd · ⎿ ━━ ✻ ｶﾅ ✅ \u{f07b} e\u{301}";
const SYMBOL_SCENE: u8 = 7;

// Keep the same four glyphs in every colored run. Only the number of inks varies.
fn log_line(scene: u8, width: usize) -> String {
    match scene {
        0 => String::new(),
        SYMBOL_SCENE => {
            let mut line = SYMBOLS.to_owned();
            line.extend("abcd".chars().cycle().take(width - 25));
            line
        }
        1 => "abcd".repeat(width / 4),
        _ => {
            let mut line = String::new();
            for i in 0..width / 4 {
                line.push_str(&format!("\x1b[3{}mabcd", 1 + i % usize::from(scene)));
            }
            line + "\x1b[0m"
        }
    }
}

fn log_case(scene: u8) -> (u8, bool) {
    let symbols = scene == SYMBOL_SCENE;
    (if symbols { 1 } else { scene }, symbols)
}

pub fn echo(input: Receiver<Input>, send: impl Fn(Output) -> bool) {
    #[cfg(windows)]
    if commands::enabled() {
        return commands::echo(input, send);
    }
    if echo_frames::enabled() {
        return echo_frames::echo(input, send);
    }
    let emoji = !headers::enabled() && env::var_os("HAYATTY_MEASURE_EMOJI").is_some();
    let split = !headers::enabled() && env::var_os("HAYATTY_MEASURE_SPLIT").is_some();
    let mut next_line = false;
    let mut pair = false;
    send(Output::from_bytes(PROMPT));
    for command in input {
        let Input::Write(bytes) = command else {
            continue;
        };
        // Windows can deliver the row marker and the first key in one write.
        let mut keys = bytes.as_slice();
        if let Some(rest) = keys.strip_prefix(b"+") {
            pair = true;
            keys = rest;
        }
        match keys {
            #[cfg(windows)]
            b"W" if wheel::enabled() => wheel::echo(&send),
            #[cfg(windows)]
            b"F" if wheel::enabled() => wheel::pager(&send),
            #[cfg(windows)]
            b"D" if drag::requested() => {
                send(drag::log());
            }
            [0, index] if headers::enabled() => return headers::background(*index, send),
            b"H" if headers::enabled() => {
                send(Output::from_bytes(b"\x1b[2J\x1b[H$ "));
            }
            b"@" => {
                let fill = format!("\x1b[H{}\x1b[H", ("a".repeat(80) + "\r\n").repeat(80));
                send(Output::from_bytes(fill.as_bytes()));
            }
            b"x" if pair => {
                next_line = !next_line;
                let line: &[u8] = if next_line {
                    b"\x1b7\x1b[999Hx\x1b8x"
                } else {
                    b"\x1b7\x1b[999Hy\x1b8x"
                };
                send(Output::from_bytes(line));
            }
            b"A" | b"J" => {
                let text = if keys == b"A" { "abcd" } else { "日本" };
                let line = format!("\r\n{}", text.repeat(20));
                send(Output::from_bytes(b"\x1b[999H"));
                for _ in 0..LOG_ROWS {
                    if !send(Output::from_bytes(line.as_bytes())) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(16));
                }
                send(Output::from_bytes(END));
            }
            b"x" if split => {
                send(Output::from_bytes(b"\x1b[?25l"));
                thread::sleep(Duration::from_millis(1));
                send(Output::from_bytes(b"x"));
                send(Output::from_bytes(b"\x1b[?25h"));
            }
            b"?" if split => {
                let chunk = [b'a'; LOAD_BYTES];
                for _ in 0..LOAD_CHUNKS {
                    if !send(Output::from_bytes(&chunk)) {
                        return;
                    }
                }
                send(Output::from_bytes(END));
            }
            b"x" => {
                if emoji && next_line {
                    send(Output::from_bytes("\r\n✅ done\r\n".as_bytes()));
                }
                next_line = !next_line;
                send(Output::from_bytes(b"x"));
            }
            [scene @ b'0'..=b'7'] => {
                let line = log_line(scene - b'0', 96);
                let screen = format!("\x1b[0m\x1b[2J\x1b[H{}$ ", (line + "\r\n").repeat(39));
                send(Output::from_bytes(screen.as_bytes()));
            }
            b"!" => {
                let Some(producer) = burst(&send) else {
                    return;
                };
                samples().producer = Some(producer);
                send(Output::from_bytes(END));
            }
            b"V" => video::play(&send),
            _ => {}
        }
    }
}

/// What the synthetic shell spent on the lines, apart from the app that shows them.
struct Producer {
    total: Duration,
    /// Longer than requested if the system delays the thread, as it does in the background.
    slept: Duration,
}

fn burst(send: impl Fn(Output) -> bool) -> Option<Producer> {
    let start = Instant::now();
    let mut slept = Duration::ZERO;
    for _ in 0..BURST {
        if !send(Output::from_bytes(b"\r\noutput 0123456789")) {
            return None;
        }
        let pause = Instant::now();
        thread::sleep(Duration::from_millis(4));
        slept += pause.elapsed();
    }
    Some(Producer {
        total: start.elapsed(),
        slept,
    })
}

pub fn git_started() {
    if active() {
        samples().counts.git += 1;
    }
}

/// The cursor appeared or disappeared without a repaint of the text.
pub fn blinked() {
    if active() {
        samples().counts.blinks += 1;
    }
}

pub fn notification() {
    if active() {
        samples().counts.notifications += 1;
    }
}

pub fn key() {
    // These trials time from posting the key, including the queue.
    if active() && !timed_from_post() && !echo_frames::enabled() {
        samples().pending = Some(Instant::now());
    }
}

// Include any time spent waiting behind the output or paint of a background tab.
fn timed_from_post() -> bool {
    terminals::enabled() || headers::enabled()
}

pub fn received(bytes: &[u8], foreground: bool) {
    if active() && !pipeline::active() {
        let mut s = samples();
        if terminals::enabled() {
            return terminals::received(&mut s, bytes, foreground);
        }
        if headers::enabled() && bytes.starts_with(b"\x1b]") {
            s.counts.header_updates += 1;
        }
        s.prompt_received |= bytes == PROMPT;
        s.echoed |= bytes == b"x"
            || bytes.ends_with(b"\x1b8x")
            || (echo_frames::enabled() && echo_frames::is_echo(bytes));
        s.end_received |= bytes == END || bytes.ends_with(b"\r\n$ ");
    }
}

pub fn painted(begin: Instant, app: &App) {
    if !active() {
        return;
    }
    let end = Instant::now();
    let mut s = samples();
    s.counts.paints += 1;
    s.grid = (app.tab().term.cols(), app.tab().term.rows());
    let duration = end.duration_since(begin);
    s.counts.paint_time += duration;
    if let Some(paints) = &mut s.burst_paints {
        paints.push(duration);
    }
    // A window background alone does not complete the synthetic echo trial.
    if s.prompt_received {
        s.first_ns.get_or_insert_with(now_ns);
        s.focus.painted(app.focused);
    }
    let echo_row = headers::painted(&mut s, app);
    // Only the fixed-log trial sends keys after its setup marker.
    if s.echoed
        && s.end_received
        && (!app.focused || s.grid != measure_window::GRID || app.display_cursor().0.0 != 39)
    {
        // Reject the trial instead of timing a different scene.
        s.pending = None;
    }
    if s.echoed
        && echo_row
        && let Some(key) = s.pending.take()
    {
        s.keys.push(end.duration_since(key));
        s.echoed = false;
    }
    s.end_painted = s.end_received;
    #[cfg(windows)]
    wheel::painted(&mut s.wheel, end);
    #[cfg(windows)]
    commands::painted(&mut s, end);
    pipeline::painted(&mut s, end);
    CHANGED.notify_all();
}

fn wait(condition: impl Fn(&Samples) -> bool) -> Option<Counts> {
    let (s, _) = CHANGED
        .wait_timeout_while(samples(), TIMEOUT, |s| !condition(s))
        .unwrap();
    condition(&s).then_some(s.counts)
}

pub fn drive(post: impl Fn(Option<u8>) + Send + 'static) {
    if pipeline::active() {
        thread::spawn(move || {
            let result = pipeline::window();
            samples().report = result;
            post(None);
        });
        return;
    }
    if active() {
        thread::spawn(move || {
            let result = session(&post);
            samples().report = result;
            post(None);
        });
    }
}

/// Run a section of the trial and add how busy the machine was meanwhile.
fn measured(run: impl FnOnce() -> Option<Value>) -> Option<Value> {
    let section = machine::Section::begin()?;
    let mut report = run()?;
    section.end(&mut report)?;
    let in_front = machine::in_front();
    samples().focus.check(in_front);
    Some(report)
}

fn quiet(seconds: u64) -> Option<Value> {
    let before = samples().counts;
    let thread = machine::thread_cpu_ms()?;
    let (cpu, wakes) = platform::usage()?;
    let start = Instant::now();
    thread::sleep(Duration::from_secs(seconds));
    let elapsed = start.elapsed().as_secs_f64();
    let (cpu_end, wake_end) = platform::usage()?;
    let measuring = machine::thread_cpu_ms()? - thread;
    Some(json!({
        "seconds": elapsed, "cpu_ms": cpu_end - cpu, "wakes": wake_end - wakes,
        // The thread of the measurement and all the others. The first clock is read outside of
        // the second one, so rounding must not make the difference negative.
        "threads": {"measure_cpu_ms": measuring, "app_cpu_ms": (cpu_end - cpu - measuring).max(0.)},
        "source": if cfg!(windows) {"GetMessageW + MsgWaitForMultipleObjectsEx"} else {"ri_interrupt_wkups"},
        "wakes_per_s": (wake_end - wakes) as f64 / elapsed, "events": samples().counts.delta(before)
    }))
}

fn typing_trial(
    post: &impl Fn(Option<u8>),
    count: usize,
    pause_ms: impl Fn(usize) -> u64,
) -> Option<Value> {
    let start = samples().counts;
    for i in 1..=count {
        if timed_from_post() {
            samples().pending = Some(Instant::now());
        }
        post(Some(b'x'));
        wait(|s| s.keys.len() >= i)?;
        thread::sleep(Duration::from_millis(pause_ms(i)));
    }
    let mut s = samples();
    if s.keys.len() != count {
        return None;
    }
    let keys = std::mem::take(&mut s.keys);
    Some(json!({
        "count": count, "echo_ms": distribution(keys),
        "paints_per_key": (s.counts.paints - start.paints) as f64 / count as f64,
        "events": s.counts.delta(start)
    }))
}

// Send keys without an echo while a bounded queue supplies continuous output.
fn typing_under_load(post: &impl Fn(Option<u8>)) -> Option<Value> {
    let before = {
        let mut s = samples();
        s.end_received = false;
        s.end_painted = false;
        s.counts
    };
    let cpu = platform::usage()?.0;
    let start = Instant::now();
    post(Some(b'?'));
    let mut keys = 0;
    let after = loop {
        let (s, _) = CHANGED
            .wait_timeout_while(samples(), Duration::from_millis(83), |s| !s.end_painted)
            .unwrap();
        if s.end_painted {
            break s.counts;
        }
        drop(s);
        if start.elapsed() >= TIMEOUT {
            return None;
        }
        post(Some(b'%'));
        keys += 1;
    };
    let seconds = start.elapsed().as_secs_f64();
    Some(json!({
        "keys": keys, "seconds": seconds, "events": after.delta(before),
        "cpu_percent": (platform::usage()?.0 - cpu) / (seconds * 10.),
        "paints_per_s": (after.paints - before.paints) as f64 / seconds,
        "mb_per_s": (LOAD_CHUNKS * LOAD_BYTES) as f64 / 1e6 / seconds
    }))
}

fn output_trial(post: &impl Fn(Option<u8>)) -> Option<Value> {
    let before = {
        let mut s = samples();
        s.burst_paints = Some(Vec::with_capacity(BURST + 1));
        s.counts
    };
    let start = Instant::now();
    post(Some(b'!'));
    let after = wait(|s| s.end_painted)?;
    let seconds = start.elapsed().as_secs_f64();
    let mut s = samples();
    let draw = distribution(s.burst_paints.take()?);
    // The shell reports before it sends the marker that ends the trial.
    let producer = s.producer.take()?;
    Some(json!({
        "lines": BURST, "seconds": seconds, "draw_ms": draw,
        "producer_ms": producer.total.as_secs_f64() * 1000.,
        "producer_sleep_ms": producer.slept.as_secs_f64() * 1000.,
        "paints_per_s": (after.paints - before.paints) as f64 / seconds,
        "events": after.delta(before)
    }))
}

fn row_session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    post(Some(b'@'));
    thread::sleep(Duration::from_millis(200));
    let single = measured(|| typing_trial(post, KEYS, |_| 40))?;
    post(Some(b'+'));
    let pair = measured(|| typing_trial(post, KEYS, |_| 40))?;
    let mut report = json!({"schema": 1, "grid": samples().grid, "single": single, "pair": pair});
    for (key, name) in [(b'A', "ascii"), (b'J', "japanese")] {
        let before = {
            let mut s = samples();
            s.end_received = false;
            s.end_painted = false;
            s.counts
        };
        let cpu = platform::usage()?.0;
        let start = Instant::now();
        post(Some(key));
        let after = wait(|s| s.end_painted)?;
        let seconds = start.elapsed().as_secs_f64();
        report[name] = json!({
            "lines": LOG_ROWS, "seconds": seconds, "events": after.delta(before),
            "cpu_percent": (platform::usage()?.0 - cpu) / (seconds * 10.)
        });
    }
    Some(report)
}

fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    #[cfg(windows)]
    if commands::enabled() {
        return commands::session(post);
    }
    wait(|s| s.first_ns.is_some())?;
    if terminals::enabled() {
        return terminals::session(post);
    }
    if headers::enabled() {
        return headers::session(post);
    }
    if echo_frames::enabled() {
        return echo_frames::session(post);
    }
    thread::sleep(Duration::from_secs(2));
    let initial = samples().counts;
    if initial.git == 0 {
        return None;
    }
    #[cfg(windows)]
    if drag::requested() {
        return drag::session(post);
    }
    #[cfg(windows)]
    if wheel::enabled() {
        return wheel::session(post);
    }
    let in_front = machine::in_front();
    samples().focus.begin(in_front);
    let report = visible_session(post, initial);
    let in_front = machine::in_front();
    let mut s = samples();
    s.focus.check(in_front);
    // Even a trial that gave up tells why its window was not the one to measure.
    Some(validity::judge(report, &s.focus))
}

fn visible_session(post: &impl Fn(Option<u8>), initial: Counts) -> Option<Value> {
    if video::enabled() {
        return video::session(post);
    }
    if row_trial() {
        return row_session(post);
    }
    if fixed_log() {
        let mut runs = Vec::new();
        for scene in 0..=SYMBOL_SCENE {
            {
                let mut s = samples();
                s.end_received = false;
                s.end_painted = false;
            }
            post(Some(b'0' + scene));
            wait(|s| s.end_painted)?;
            thread::sleep(Duration::from_millis(100));
            let typing = measured(|| typing_trial(post, KEYS, |i| 8 + (i * 13 % 7) as u64))?;
            let (colors, symbols) = log_case(scene);
            runs.push(json!({"colors": colors, "symbols": symbols, "typing": typing}));
        }
        return Some(json!({"schema": 1, "fixed_log": runs}));
    }
    let first = samples().first_ns?;
    let process = platform::process_start_ns()?;
    let typing = measured(|| typing_trial(post, KEYS, |i| 35 + (i * 13 % 31) as u64))?;
    // On a 60 Hz display, these echoes can arrive within the previous frame interval.
    let rapid_typing = measured(|| typing_trial(post, KEYS, |i| 8 + (i * 13 % 7) as u64))?;
    thread::sleep(Duration::from_millis(35));
    let output = measured(|| output_trial(post))?;
    // Let the paint buffer and history timers expire before the idle samples.
    thread::sleep(Duration::from_secs(2));
    let blink = measured(|| quiet(10))?;
    // The cursor rests about 15 seconds after the last output.
    thread::sleep(Duration::from_secs(5));
    let idle = measured(|| quiet(10))?;
    let memory = machine::memory();
    let mut report = json!({
        "schema": 1,
        "os": env::consts::OS, "arch": env::consts::ARCH, "version": crate::version(),
        "budgets": { "first_ms": if cfg!(windows) {100} else {60}, "idle_wakes_per_s": 1,
                     "other_cpu_percent": validity::BUSY_PERCENT,
                     "median_delta_to_minimal_app_ms": if cfg!(windows) {5} else {3} },
        "launch_to_first_paint_ms": first.checked_sub(*START.get()?)? as f64 / 1e6,
        "process_to_first_paint_ms": first.checked_sub(process)? as f64 / 1e6,
        "initial_git_children": initial.git,
        "typing": typing, "rapid_typing": rapid_typing, "output": output,
        "blink": blink, "idle": idle, "memory": memory
    });
    if env::var_os("HAYATTY_MEASURE_SPLIT").is_some() {
        report["split_echo"] = json!(true);
        report["typing_under_load"] = measured(|| typing_under_load(post))?;
    }
    Some(report)
}

fn distribution(mut durations: Vec<Duration>) -> Value {
    durations.sort_unstable();
    let ms = |i: usize| durations[i].as_secs_f64() * 1000.;
    let n = durations.len();
    json!({"p50": (ms((n - 1) / 2) + ms(n / 2)) / 2., "p99": ms((n * 99).div_ceil(100) - 1)})
}

pub fn offscreen(app: &mut App) {
    #[cfg(windows)]
    if commands::enabled() {
        return;
    }
    #[cfg(windows)]
    if wheel::enabled() {
        return;
    }
    #[cfg(windows)]
    if drag::requested() {
        return;
    }
    if !active()
        || pipeline::active()
        || terminals::enabled()
        || headers::enabled()
        || echo_frames::enabled()
        || video::enabled()
        || row_trial()
        || samples().report.as_ref().is_none_or(validity::incomplete)
    {
        return;
    }
    let mut cases = Vec::new();
    let grid = app
        .grid_window_size(120, 40, (0, 0), (i32::MAX, i32::MAX))
        .expect("120x40 grid");
    if fixed_log() {
        for ((w, h), width) in [(grid, 96), ((3840, 2160), 384)] {
            app.resize(w, h);
            let cols = app.tab().term.cols();
            let rows = app.tab().term.rows();
            assert!(cols >= width);
            for scene in 1..=SYMBOL_SCENE {
                let mut term = hayatty_vt::Terminal::new(cols, rows, Default::default());
                term.feed(vec![log_line(scene, width); rows].join("\r\n").as_bytes());
                app.tab_mut().term = term;
                let (first, times) = platform::draw_samples(app);
                let (colors, symbols) = log_case(scene);
                cases.push(json!({"width": w, "height": h, "cols": cols, "rows": rows,
                    "colors": colors, "symbols": symbols, "cells": width, "count": times.len(),
                    "first_draw_ms": first.as_secs_f64() * 1000., "draw_ms": distribution(times)}));
            }
        }
        samples().report.as_mut().unwrap()["offscreen"] = Value::Array(cases);
        return;
    }
    let sizes = [grid, (1120, 710), (1920, 1080), (3840, 2160)];
    let mut updates = Vec::new();
    for (i, (w, h)) in sizes.into_iter().chain(sizes).enumerate() {
        // Once `rain` has been drawn, later scenes that mix half-width and wide text take
        // longer. Keep it after everything else, so that their samples stay comparable.
        let rain = i >= sizes.len();
        if i == sizes.len() {
            updates = updates::run(app);
        }
        app.resize(w, h);
        let cols = app.tab().term.cols();
        let rows = app.tab().term.rows();
        let extra = [
            "bold",
            "diff-color",
            "diff-japanese",
            "kana-decomposed",
            "kana-composed",
            "half-block",
            "hangul",
            #[cfg(windows)]
            "mixed-color",
            #[cfg(windows)]
            "mixed-bold",
            "background",
            "theme",
            "box",
            "line",
            "braille",
            "braille-sparse",
            "line-history",
            "line-corners",
            "line-table",
            "heavy",
            "double",
            "heavy-table",
            "cyrillic",
            "overline",
            "curly-partial",
            "curly",
            "italic",
            "bold-italic",
            "italic-japanese",
            "code-rule",
            "code-ascii",
            "split-rule",
            "split-ascii",
            "table-rule",
            "table-ascii",
            "command",
            "command-selected",
            "listing",
        ];
        let styles = env::var_os("HAYATTY_MEASURE_STYLES").is_some();
        let scenes: &[_] = if rain {
            &["rain"]
        } else {
            &[
                "prompt", "ascii", "color", "gauge", "japanese", "grouped", "mixed", "markers",
                "rainbow", "emoji",
            ]
        };
        for scene in scenes
            .iter()
            .copied()
            .chain(extra.into_iter().filter(|_| styles && !rain))
        {
            if scene == "emoji" && env::var_os("HAYATTY_MEASURE_EMOJI").is_none() {
                continue;
            }
            let mut term = hayatty_vt::Terminal::new(cols, rows, Default::default());
            let width = cols * 4 / 5;
            let line = match scene {
                "prompt" => "$ ".to_owned(),
                "diff-color" => format!("\x1b[48;5;22m{}\x1b[0m", "\x1b[31mabc \x1b[32mdef \x1b[33mghi \x1b[34mjkl \x1b[35mmno \x1b[36mpqr ".repeat(width / 24)),
                "diff-japanese" => format!("\x1b[48;5;22m{}\x1b[0m", "日本語 text ".repeat(width / 12)),
                "half-block" => (0..width).map(|i| format!("\x1b[38;5;{};48;5;{}m▀", 16 + i % 216, 16 + (i * 7) % 216)).collect::<String>() + "\x1b[0m",
                "hangul" => "한국어 텍스트 ".repeat(width / 14),
                "kana-decomposed" => "-rw-r--r--  1 sample staff  156 Dec 10 11:50 フ\u{309a}ロシ\u{3099}ェクトの一覧.txt".into(),
                "kana-composed" => "-rw-r--r--  1 sample staff  156 Dec 10 11:50 プロジェクトの一覧.txt".into(),
                "bold" => "\x1b[1mabcd\x1b[22mefgh".repeat(width / 8),
                "italic" => format!("\x1b[3m{}\x1b[0m", "a".repeat(width)),
                "bold-italic" => format!("\x1b[1;3m{}\x1b[0m", "a".repeat(width)),
                "italic-japanese" => format!("\x1b[3m{}\x1b[0m", "東京".repeat(width / 4)),
                "curly-partial" => format!(
                    "\x1b[4:3m{}\x1b[24m{}",
                    "a".repeat(width / 8),
                    "a".repeat(width - width / 8)
                ),
                "curly" => format!("\x1b[4:3m{}\x1b[24m", "a".repeat(width)),
                "overline" => format!("\x1b[53m{}\x1b[55m", "a".repeat(width)),
                "background" => "\x1b[48;5;236;31mabcd\x1b[32mefgh".repeat(width / 8) + "\x1b[0m",
                "theme" => format!("\x1b[48;5;236m{}\x1b[K\x1b[0m", "a".repeat(width)),
                "box" => "│ item 0001   │ value 0002  ".repeat(width / 28),
                "braille" => "⣿⣷⣯⣟".repeat(cols / 4),
                "braille-sparse" => "⠁⠂⠄⡀".repeat(cols / 4),
                "line" | "line-history" => "─".repeat(width),
                "line-corners" => format!("╭{}╮", "─".repeat(width - 2)),
                "line-table" => "├────┤name│東京│".repeat(width / 16),
                "heavy" => "━".repeat(width),
                "double" => "═".repeat(width),
                "heavy-table" => "┃ name   ┃ value  │ 0001 ┡━━━╇━━━┩ ".repeat(width / 36),
                "cyrillic" => "Привет, мир! ".repeat(width / 13),
                "emoji" => format!("✅ {}", "a".repeat(width - 3)),
                "color" => "\x1b[31mabcd\x1b[32mefgh\x1b[0m".repeat(width / 8),
                "japanese" => "日本語".repeat(width / 6),
                "mixed-color" => "\x1b[31m12:34:56 \x1b[32m[情報] \x1b[33mid=0042 \x1b[34m処理完了 0512 件を記録中\x1b[0m".repeat(width/48),
                "mixed-bold" => "\x1b[31m12:34:56 \x1b[1;32m[情報] \x1b[0;31mid=0042 \x1b[1;32m処理完了 0512 件を記録中\x1b[0m".repeat(width/48),
                "mixed" | "grouped" => {
                    // Keep the same characters and cell count, varying only run boundaries.
                    let line =
                        "12:34:56 [情報] id=0042 処理完了 0512 件を記録中".repeat(width / 48);
                    if scene == "mixed" {
                        line
                    } else {
                        let (ascii, wide): (String, String) =
                            line.chars().partition(char::is_ascii);
                        ascii + &wide
                    }
                }
                _ => "a".repeat(width),
            };
            let command = scene == "markers" || scene.starts_with("command");
            if command {
                term.feed(b"\x1b]133;A\x07\x1b]133;B\x07a\x1b]133;C\x07\r");
            }
            if scene == "gauge" {
                for row in 0..rows {
                    let n = row % 13;
                    let color = match n {
                        0..=8 => 35,
                        9..=10 => 208,
                        _ => 196,
                    };
                    if row != 0 {
                        term.feed(b"\r\n");
                    }
                    let gauge = format!(
                        "  week   \x1b[38;5;{color}m{}\x1b[38;5;242m{}\x1b[0m   {:3}%  reset  4h 25m",
                        "█".repeat(n),
                        "░".repeat(12 - n),
                        n * 100 / 12
                    );
                    term.feed(gauge.as_bytes());
                }
            } else if scene == "rainbow" {
                term.feed(video::frame(width, rows, 0).as_bytes());
            } else if scene == "rain" {
                term.feed(rain::clip(width, rows, 1)[0].as_bytes());
            } else if let Some(screen) = (0..rows)
                .map(|row| tool_row(scene, row, cols))
                .collect::<Option<Vec<_>>>()
            {
                term.feed(screen.join("\r\n").as_bytes());
            } else {
                term.feed(
                    vec![line; if scene == "prompt" { 1 } else { rows }]
                        .join("\r\n")
                        .as_bytes(),
                );
            }
            let history = scene == "line-history";
            if history {
                term.feed(&b"\r\n".repeat(rows));
            }
            let selected = scene == "command-selected";
            app.tab_mut().selected = selected.then(|| term.commands()[0].prompt);
            app.tab_mut().term = term;
            if history {
                app.scroll(false, rows as i32);
                assert_eq!(app.tab().history.rows.len(), rows);
            }
            let markers = app.visible_blocks().filter(Option::is_some).count();
            assert_eq!(markers, if command { rows } else { 0 });
            let before = platform::usage();
            let (first, durations) = platform::draw_samples(app);
            let cpu_ms = before
                .zip(platform::usage())
                .map(|((start, _), (end, _))| end - start);
            if history {
                app.scroll(false, -(rows as i32));
            }
            app.tab_mut().selected = None;
            let total = durations.iter().sum::<Duration>();
            cases.push(json!({ "width": w, "height": h, "cols": cols, "rows": rows,
                "scene": scene, "cpu_ms": cpu_ms, "first_draw_ms": first.as_secs_f64() * 1000.,
                "count": durations.len(), "total_draw_ms": total.as_secs_f64() * 1000.,
                "draw_ms": distribution(durations) }));
        }
    }
    // These open apps of their own. Keep them after the other samples, which stay comparable
    // with earlier versions that way.
    let operations = operations::run();
    // Receiving output takes the same lock, so finish every case first.
    if let Some(report) = samples().report.as_mut() {
        report["offscreen"] = Value::Array(cases);
        report["updates"] = Value::Array(updates);
        report["operations"] = Value::Array(operations);
    }
}

/// One row of a screen that ordinary tools show, with other text in every row. `None` for the
/// scenes that repeat a line. The `-ascii` scenes replace the rules with ASCII, to compare with.
fn tool_row(scene: &str, row: usize, cols: usize) -> Option<String> {
    let ascii = scene.ends_with("-ascii");
    let (bar, dash) = if ascii { ("|", "-") } else { ("│", "─") };
    let code = |n: usize| {
        let color = [141, 81, 186, 114, 215, 246, 253][n % 7];
        format!(
            "\x1b[38;5;{color}mlet\x1b[39m value_{n} = \x1b[38;5;81mcompute\x1b[39m(\x1b[38;5;186m\"項目 {}\"\x1b[39m, \x1b[38;5;141m{}\x1b[39m);",
            n % 50,
            n * 7 % 997
        )
    };
    Some(match scene {
        // A file with line numbers.
        "code-rule" | "code-ascii" => {
            format!("\x1b[38;5;238m{:4}   {bar}\x1b[39m {}", row + 1, code(row))
        }
        // Two panes side by side.
        "split-rule" | "split-ascii" => format!(
            "{}\x1b[{}G\x1b[38;5;238m{bar}\x1b[39m{}",
            code(row),
            cols / 2,
            code(row + 40)
        ),
        "table-rule" | "table-ascii" if row.is_multiple_of(4) => {
            let line = |n| dash.repeat(n);
            format!("{bar}{}{bar}{}{bar}{}{bar}", line(16), line(28), line(22))
        }
        "table-rule" | "table-ascii" => format!(
            "{bar} 項目 {row:<10}{bar} 処理 {:06} 完了 ok        {bar} {:>20} {bar}",
            row * 37,
            row * 91
        ),
        "command" | "command-selected" => format!(
            "\x1b[32m{row:06}\x1b[0m 行目 \x1b[36mmodule_{}\x1b[0m を処理しました \x1b[33m{} ms\x1b[0m 残り \x1b[35m{}\x1b[0m 件",
            row % 40,
            row * 7 % 997,
            row * 3
        ),
        // Only the names at the end are not plain ASCII.
        "listing" => format!(
            "-rw-r--r--  1 sample staff {:8} Dec 25 11:{:02} {}_{row:03}.txt",
            row * 7919,
            row % 60,
            ["報告書", "写真の一覧", "議事録", "見積もり", "設計の資料"][row % 5]
        ),
        _ => return None,
    })
}

pub fn timed(mut draw: impl FnMut()) -> (Duration, Vec<Duration>) {
    let start = Instant::now();
    draw();
    let first = start.elapsed();
    let steady = (0..31)
        .map(|_| {
            let start = Instant::now();
            draw();
            start.elapsed()
        })
        .collect();
    (first, steady)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_echo_keeps_the_first_key_when_windows_batches_it_with_the_marker() {
        let separate: &[&[u8]] = &[b"+", b"x", b"x"];
        let batched: &[&[u8]] = &[b"+x", b"x"];
        for writes in [separate, batched] {
            let (tx, input) = std::sync::mpsc::channel();
            for bytes in writes {
                tx.send(Input::Write(crate::shell::PtyBytes::copy(bytes)))
                    .unwrap();
            }
            drop(tx);

            let replies = std::cell::RefCell::new(Vec::new());
            echo(input, |output| {
                let Output::Data(bytes) = output else {
                    panic!("expected echo data")
                };
                replies.borrow_mut().push(bytes.as_slice().to_vec());
                true
            });
            assert_eq!(
                replies.into_inner(),
                [PROMPT, b"\x1b7\x1b[999Hx\x1b8x", b"\x1b7\x1b[999Hy\x1b8x"]
            );
        }
    }

    #[test]
    fn the_time_of_the_synthetic_shell_tells_sleep_from_sending() {
        const SLOW: Duration = Duration::from_millis(30);
        let sent = std::cell::Cell::new(0);
        let producer = burst(|_| {
            // One write waits, as it does when the app falls behind.
            if sent.replace(sent.get() + 1) == 0 {
                thread::sleep(SLOW);
            }
            true
        })
        .unwrap();
        assert_eq!(sent.get(), BURST);
        assert!(producer.slept >= Duration::from_millis(4) * BURST as u32);
        assert!(producer.total >= producer.slept + SLOW);
        assert!(burst(|_| false).is_none());
    }

    #[test]
    fn durations_use_milliseconds_and_keep_the_slowest_of_forty_keys() {
        for (n, median) in [(31, 16.), (40, 20.5)] {
            let times = (1..=n).rev().map(Duration::from_millis).collect();
            assert_eq!(distribution(times), json!({"p50": median, "p99": n as f64}));
        }
    }

    #[test]
    fn fixed_log_scenes_use_the_reported_cell_count() {
        for width in [96, 384] {
            for scene in 1..=SYMBOL_SCENE {
                let mut term = hayatty_vt::Terminal::new(width + 2, 2, Default::default());
                term.feed(log_line(scene, width).as_bytes());
                assert_eq!(term.cursor(), (0, width), "scene {scene}");
                if scene == SYMBOL_SCENE {
                    assert!(term.row_text(0).starts_with(SYMBOLS));
                }
            }
        }
    }

    #[test]
    fn tool_scenes_fit_the_smallest_window_and_match_their_ascii_twins() {
        let (cols, rows) = (97, 34);
        let used = |scene: &str| {
            let mut term = hayatty_vt::Terminal::new(cols, rows, Default::default());
            let screen: Option<Vec<_>> = (0..rows).map(|row| tool_row(scene, row, cols)).collect();
            term.feed(screen.unwrap().join("\r\n").as_bytes());
            let used: Vec<_> = (0..rows).map(|row| term.row_meta(row).hw).collect();
            // A row that wraps would fill all the columns.
            assert!(used.iter().all(|n| (16..97).contains(n)), "{scene}");
            used
        };
        for name in ["code", "split", "table"] {
            assert_eq!(
                used(&format!("{name}-rule")),
                used(&format!("{name}-ascii"))
            );
        }
        for scene in ["command", "command-selected", "listing"] {
            used(scene);
        }
    }

    #[test]
    fn idle_counts_exclude_startup_work() {
        let start = Counts {
            paints: 1,
            git: 3,
            notifications: 2,
            blinks: 4,
            paint_time: Duration::from_millis(10),
            ..Counts::default()
        };
        let idle = Counts {
            paints: 2,
            paint_time: Duration::from_millis(11),
            ..start
        };
        assert_eq!(
            idle.delta(start),
            json!({"paints":1, "git_children":0, "output_notifications":0, "paint_ms":1.0, "blinks":0})
        );
    }
}
