//! One fresh process per sample. All hooks live behind the measure-ui feature.
use super::{CHANGED, Counts, START, Samples, now_ns, samples};
use crate::{
    measure_window, platform,
    shell::{Launch, Output, Shell},
};
use hayatty_vt::{HistoryConfig, Terminal};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::{Command, ExitCode},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(240);
const INPUTS: [&str; 4] = ["ascii", "japanese", "sgr", "gauge"];
const STAGES: [&str; 7] = [
    "core", "discard", "handoff", "parse", "history", "hidden", "window",
];

pub fn run(target: &Path) -> ExitCode {
    let id = format!("hayatty-pty-{}-{}", now_ns(), std::process::id());
    let root = env::temp_dir().join(&id);
    let report = target.join(format!("{id}.json"));
    match fs::create_dir(&root).and_then(|_| {
        let result = suite(&root, &report);
        result.and(fs::remove_dir_all(&root))
    }) {
        Ok(()) => {
            println!("{}", report.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("PTY measurement failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn parameter(name: &str, default: usize, max: usize) -> io::Result<usize> {
    match env::var(name) {
        Ok(s) => s
            .parse()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| io::Error::other(format!("{name} must be in 1..={max}"))),
        Err(_) => Ok(default),
    }
}

fn start_mode() -> io::Result<&'static str> {
    let mac = cfg!(target_os = "macos");
    match env::var("HAYATTY_PTY_START").as_deref() {
        Err(env::VarError::NotPresent) => Ok(if mac { "ready" } else { "first" }),
        Ok("first") => Ok("first"),
        Ok("ready") if mac => Ok("ready"),
        _ => Err(io::Error::other("invalid PTY start mode")),
    }
}

fn suite(root: &Path, report: &Path) -> io::Result<()> {
    let start = start_mode()?;
    let rounds = parameter("HAYATTY_PTY_ROUNDS", 5, 100)?;
    let mb = parameter("HAYATTY_PTY_MB", 150, 150)?;
    let only_input = env::var("HAYATTY_PTY_INPUT").ok();
    let only_stage = env::var("HAYATTY_PTY_STAGE").ok();
    let direct = env::var("HAYATTY_PTY_LOG").as_deref() == Ok("1");
    if only_input.as_deref().is_some_and(|s| !INPUTS.contains(&s))
        || only_stage.as_deref().is_some_and(|s| !STAGES.contains(&s))
    {
        return Err(io::Error::other("unknown PTY input or stage"));
    }
    let exe = env::current_exe()?;
    let release = exe.parent().unwrap();
    let inputs = root.join("inputs");
    if !Command::new(
        release
            .join("examples/throughput-inputs")
            .with_extension(env::consts::EXE_EXTENSION),
    )
    .arg(&inputs)
    .arg(mb.to_string())
    .status()?
    .success()
    {
        return Err(io::Error::other("input generation failed"));
    }
    #[cfg(windows)]
    fs::copy(release.join("hayatty-emit.exe"), root.join("writer.exe"))?;
    let mut rows = Vec::new();
    let mut excluded = Vec::new();
    for round in 0..rounds {
        for i in 0..INPUTS.len() {
            let input = INPUTS[(i + round) % INPUTS.len()];
            if only_input.as_deref().is_some_and(|s| s != input) {
                continue;
            }
            let log = inputs.join(format!("{input}.log"));
            let size = fs::metadata(&log)?.len();
            for stage in STAGES {
                if only_stage.as_deref().is_some_and(|s| s != stage) {
                    continue;
                }
                let modes: &[&str] = if direct && stage != "core" {
                    &["log"]
                } else if cfg!(target_os = "macos") && stage != "core" {
                    &["single", "drain", "batch", "retry", "native"]
                } else {
                    &["native"]
                };
                for &mode in modes {
                    println!("{} / {rounds}  {input}  {stage}  {mode}", round + 1);
                    let dir = root.join("trial");
                    fs::create_dir_all(dir.join("hayatty"))?;
                    fs::hard_link(&log, dir.join("input.log"))?;
                    fs::write(
                        dir.join("hayatty/config.toml"),
                        "single-window = false\nshow-git-diff = false\nshow-sidebar = false\nrestore-workspaces = false\nconfirm-workspace-close = false\nterminal-font-size = 13\nterminal-font-latin = \"Menlo\"\n[scrollback]\nlimit-per-terminal = \"16MiB\"\n",
                    )?;
                    fs::write(
                        dir.join("hayatty/window-size.json"),
                        measure_window::saved_size(),
                    )?;
                    #[cfg(windows)]
                    fs::write(
                        dir.join("run.cmd"),
                        "@..\\writer.exe input.log --report writer.txt\r\n",
                    )?;
                    let mut child = Command::new(&exe)
                        .current_dir(&dir)
                        .env("XDG_CONFIG_HOME", &dir)
                        .env("HAYATTY_READ_MODE", mode)
                        .env("HAYATTY_PTY_START", start)
                        .args(["--measure-pty-trial", stage])
                        .spawn()?;
                    let started = Instant::now();
                    loop {
                        if let Some(status) = child.try_wait()? {
                            if !status.success() {
                                return Err(io::Error::other(format!("{stage}: trial failed")));
                            }
                            break;
                        }
                        if started.elapsed() > LIMIT {
                            child.kill()?;
                            child.wait()?;
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    let metrics: Value =
                        serde_json::from_slice(&fs::read(dir.join("metrics.json"))?)?;
                    measure_window::check(&metrics["terminal"])
                        .map_err(|size| io::Error::other(format!("{stage}: {size}")))?;
                    #[cfg(windows)]
                    if stage != "core" {
                        let report = fs::read_to_string(dir.join("writer.txt"))?;
                        if !report.lines().any(|l| l == format!("source.bytes={size}"))
                            || !report.lines().any(|l| l == "error=")
                            || (mode == "log" && !report.lines().any(|l| l == "stdout.console=0"))
                        {
                            return Err(io::Error::other("incomplete or unexpected writer output"));
                        }
                    }
                    if (mode == "log" || cfg!(target_os = "macos"))
                        && stage != "core"
                        && metrics["read_bytes"] != size
                    {
                        return Err(io::Error::other("incomplete read"));
                    }
                    let seconds = metrics["seconds"].as_f64().unwrap();
                    let mut sample = json!({"round":round+1,"input":input,"stage":stage,
                        "mode":mode,"bytes":size,"metrics":metrics});
                    if sample["metrics"]["excluded"].is_string() {
                        excluded.push(sample);
                    } else {
                        sample["mb_s"] = json!(size as f64 / 1e6 / seconds);
                        rows.push(sample);
                    }
                    fs::remove_dir_all(dir)?;
                }
            }
        }
    }
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let data = json!({"schema":1, "head":head, "os":env::consts::OS,"arch":env::consts::ARCH,
        "version":crate::version(), "rounds":rounds,"window_start":start,"samples":rows,"excluded_samples":excluded});
    fs::File::create_new(report)?.write_all(&serde_json::to_vec_pretty(&data)?)
}

struct Trial {
    started: Instant,
    start: &'static str,
    stage: String,
    #[cfg(target_os = "macos")]
    mode: String,
}
static TRIAL: OnceLock<Trial> = OnceLock::new();
static FIRST_QUEUED: OnceLock<Instant> = OnceLock::new();
static STATS: Mutex<Stats> = Mutex::new(Stats::new());
static IN_QUEUE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static STALLS: AtomicU64 = AtomicU64::new(0);
static BLOCKED: AtomicU64 = AtomicU64::new(0);
static WAIT: AtomicU64 = AtomicU64::new(0);
static READ_BYTES: AtomicU64 = AtomicU64::new(0);
static READS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static READER_CPU: AtomicU64 = AtomicU64::new(0);
const BINS: [usize; 7] = [64, 512, 1024, 4096, 16384, 65536, usize::MAX];

pub fn active() -> bool {
    TRIAL.get().is_some()
}
pub fn is(stage: &str) -> bool {
    TRIAL.get().is_some_and(|t| t.stage == stage)
}
#[cfg(target_os = "macos")]
pub fn read_mode() -> &'static str {
    TRIAL.get().map_or("native", |t| &t.mode)
}

fn cpu_ns() -> u64 {
    #[cfg(windows)]
    {
        let time = hayatty_pty::current_thread_cpu_times();
        (time.kernel_100ns + time.user_100ns) * 100
    }
    #[cfg(target_os = "macos")]
    {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the output points to a writable timespec on this thread.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
            0
        );
        time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
    }
}

thread_local! {
    static READER_START: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn reader_finished() {
    if active() {
        READER_CPU.store(cpu_ns().saturating_sub(READER_START.get()), Relaxed);
    }
}
pub fn record_read(n: usize) {
    READ_BYTES.fetch_add(n as u64, Relaxed);
    READS[BINS.partition_point(|&max| max < n)].fetch_add(1, Relaxed);
}
#[cfg(target_os = "macos")]
pub fn waited(start: Instant) {
    WAIT.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
}
pub fn queued(n: usize) {
    FIRST_QUEUED.get_or_init(Instant::now);
    let size = IN_QUEUE.fetch_add(n as u64, Relaxed) + n as u64;
    PEAK.fetch_max(size, Relaxed);
}
pub fn stalled(start: Instant) {
    STALLS.fetch_add(1, Relaxed);
    BLOCKED.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
}

struct Stats {
    first_handoff: Option<Duration>,
    bytes: u64,
    drains: u64,
    empty: u64,
    empty_history: u64,
    empty_end: u64,
    last: u64,
    feed: Duration,
    terminal: Option<Value>,
    end: Option<String>,
    cpu_start: u64,
    cpu_end: u64,
}
impl Stats {
    const fn new() -> Self {
        Self {
            first_handoff: None,
            bytes: 0,
            drains: 0,
            empty: 0,
            empty_history: 0,
            empty_end: 0,
            last: 0,
            feed: Duration::ZERO,
            terminal: None,
            end: None,
            cpu_start: 0,
            cpu_end: 0,
        }
    }
}
pub fn consumed(n: usize) {
    IN_QUEUE.fetch_sub(n as u64, Relaxed);
    let mut s = STATS.lock().unwrap();
    if s.bytes == 0 {
        s.first_handoff = FIRST_QUEUED.get().map(Instant::elapsed);
    }
    s.bytes += n as u64;
}
pub fn fed(start: Instant) {
    let elapsed = start.elapsed();
    STATS.lock().unwrap().feed += elapsed;
}
pub fn drained(received: bool, history_changed: bool) {
    let mut s = STATS.lock().unwrap();
    s.drains += 1;
    if s.bytes == s.last {
        s.empty += 1;
        if received && s.end.is_some() {
            s.empty_end += 1;
        } else if history_changed {
            s.empty_history += 1;
        }
    }
    s.last = s.bytes;
}
fn terminal(term: &Terminal) -> Value {
    let h = term.history().stats();
    json!({"cols":term.cols(),"rows":term.rows(),"history_lines":term.history().line_count(),
        "pending_bytes":term.history().pending_bytes(),"compressed_inline":h.compressed_inline,"compressed_blocks":h.compressed_blocks,
        "inline_ms":h.inline_nanos as f64/1e6, "conversion_samples":h.conversion_samples,
        "conversion_sample_ns":h.conversion_sample_nanos,"bulk_rows":h.bulk_rows})
}
pub fn ended(status: &str, term: &Terminal) {
    let mut s = STATS.lock().unwrap();
    s.end = Some(status.to_owned());
    s.terminal = Some(terminal(term));
    s.cpu_end = cpu_ns();
    drop(s);
    let mut m = samples();
    m.end_received = true;
    if is("hidden") {
        m.window.finished = Some((Instant::now(), m.counts));
    }
    CHANGED.notify_all();
}

#[derive(Default)]
pub(super) struct WindowTiming {
    first: Option<Instant>,
    go: Option<Instant>,
    writer_waiting: bool,
    ready: Option<Instant>,
    finished: Option<(Instant, Counts)>,
}

// Called on the UI thread with the same mutex used by the waiting writer.
// Reset all counters before publishing GO, even when the driver has not run yet.
fn begin(m: &mut Samples) {
    m.counts = Counts::default();
    let mut stats = STATS.lock().unwrap();
    *stats = Stats::new();
    stats.cpu_start = cpu_ns();
    m.window.go = Some(Instant::now());
}

pub(super) fn painted(m: &mut Samples, end: Instant) {
    let Some(t) = TRIAL.get() else { return };
    if m.window.first.is_none() {
        m.window.first = Some(end);
        if t.start == "first" {
            begin(m);
        }
    }
    if m.end_received && is("window") && m.window.finished.is_none() {
        STATS.lock().unwrap().cpu_end = cpu_ns();
        m.window.finished = Some((end, m.counts));
    }
}

#[cfg(target_os = "macos")]
pub fn steady_start() -> bool {
    TRIAL.get().is_some_and(|t| t.start == "ready")
}

#[cfg(any(target_os = "macos", test))]
impl WindowTiming {
    fn settled(&self, previous: Option<u64>, paints: u64) -> bool {
        // In first-frame trials output is already flowing. Do not wait for
        // those paints to stop or the readiness time would include the run.
        self.writer_waiting
            && self.first.is_some()
            && previous.is_some_and(|p| self.go.is_some() || p == paints)
    }
}

#[cfg(target_os = "macos")]
pub fn ui_probe(previous: &mut Option<u64>) -> bool {
    let mut m = samples();
    if !m.window.settled(*previous, m.counts.paints) {
        *previous = m.window.first.map(|_| m.counts.paints);
        return false;
    }
    m.window.ready = Some(Instant::now());
    if m.window.go.is_none() {
        begin(&mut m);
    }
    CHANGED.notify_all();
    true
}

fn snapshot(seconds: f64, counts: Counts) -> Option<Value> {
    let s = STATS.lock().unwrap();
    if !is("core") && !matches!(s.end.as_deref(), Some("Exit 0" | "Exited")) {
        return None;
    }
    let read = READ_BYTES.load(Relaxed);
    if !is("core") && (read == 0 || (!is("discard") && s.bytes != read)) {
        return None;
    }
    Some(
        json!({"seconds":seconds,"read_bytes":read,"consumed_bytes":s.bytes,
        "end_status":s.end, "first_handoff_ms":s.first_handoff.map(|d| d.as_secs_f64()*1000.),
        "read_upper_bounds":BINS,"reads":READS.each_ref().map(|n|n.load(Relaxed)),
        "kevent_ms":WAIT.load(Relaxed) as f64/1e6,"queue_stalls":STALLS.load(Relaxed),
        "queue_wait_ms":BLOCKED.load(Relaxed) as f64/1e6,"peak_queued_and_sending_bytes":PEAK.load(Relaxed),
        "notifications":counts.notifications,"drains":s.drains,"empty_drains":s.empty,
        "empty_history":s.empty_history,"empty_end":s.empty_end,
        "bytes_per_drain":s.bytes as f64/s.drains.max(1) as f64,
        "feed_ms":s.feed.as_secs_f64()*1000.,"terminal":s.terminal,
        "reader_cpu_ms":READER_CPU.load(Relaxed) as f64/1e6,
        "consumer_cpu_ms":s.cpu_end.saturating_sub(s.cpu_start) as f64/1e6,
        "paints":counts.paints,"paint_ms":counts.paint_time.as_secs_f64()*1000.,
        "paints_per_s":counts.paints as f64 / seconds,
        "mean_paint_ms":counts.paint_time.as_secs_f64()*1000. / counts.paints.max(1) as f64}),
    )
}

impl WindowTiming {
    fn interval(&self, stage: &str) -> Option<(Duration, Counts)> {
        let (end, counts) = self.finished?;
        let elapsed = end.checked_duration_since(self.go?)?;
        if elapsed.is_zero() || (stage == "window" && counts.paints == 0) {
            return None;
        }
        Some((elapsed, counts))
    }
}

fn exclusion(stage: &str, paints: u64) -> Option<&'static str> {
    (stage == "hidden" && paints > 0).then_some("hidden_painted")
}

pub(super) fn window() -> Option<Value> {
    let trial = TRIAL.get()?;
    super::wait(|m| {
        m.window.go.is_some() && (!cfg!(target_os = "macos") || m.window.ready.is_some())
    })?;
    let (m, _) = CHANGED
        .wait_timeout_while(samples(), LIMIT, |m| m.window.finished.is_none())
        .unwrap();
    // Freeze the endpoint at the final paint (or EOF), not when this thread
    // is scheduled. A small first-frame trial can finish before UI readiness.
    let (elapsed, counts) = m.window.interval(&trial.stage)?;
    let first = m.window.first?;
    let ready = m.window.ready;
    let go = m.window.go?;
    drop(m);
    let ms = |instant: Instant| instant.duration_since(trial.started).as_secs_f64() * 1000.;
    let mut report = snapshot(elapsed.as_secs_f64(), counts)?;
    report["start"] = json!(trial.start);
    report["first_frame_ms"] = json!(ms(first));
    report["ui_ready_ms"] = json!(ready.map(ms));
    report["start_ms"] = json!(ms(go));
    report["excluded"] = json!(exclusion(&trial.stage, counts.paints));
    Some(report)
}

pub fn wait_for_window() -> bool {
    if is("window") || is("hidden") {
        let mut m = samples();
        m.window.writer_waiting = true;
        let (mut m, _) = CHANGED
            .wait_timeout_while(m, super::TIMEOUT, |m| m.window.go.is_none())
            .unwrap();
        if m.window.go.is_none() {
            m.window.writer_waiting = false;
            return false;
        }
    }
    if active() {
        READER_START.set(cpu_ns());
    }
    true
}

fn headless(launch: Launch) -> Option<Value> {
    let stage = TRIAL.get()?.stage.as_str();
    let (cols, rows) = measure_window::GRID;
    let mut term = Terminal::new(
        cols,
        rows,
        if stage == "parse" {
            HistoryConfig::disabled()
        } else {
            HistoryConfig::default()
        },
    );
    let wake: crate::shell::Wake = Arc::new(|| {});
    if launch.is_log() {
        term.feed(b"\x1b[20h");
    }
    if matches!(stage, "core" | "history") {
        crate::compression::enable(&mut term, &wake);
    }
    let data = if stage == "core" {
        Some(fs::read("input.log").ok()?)
    } else {
        None
    };
    STATS.lock().unwrap().cpu_start = cpu_ns();
    let start = Instant::now();
    if let Some(data) = data {
        for chunk in data.chunks(65536) {
            term.history_mut().install_ready();
            term.feed(chunk)
        }
        STATS.lock().unwrap().feed = start.elapsed();
        ended("core", &term);
    } else {
        let shell = Shell::open(launch, cols as u16, rows as u16, Arc::new(|| {}));
        loop {
            match shell.recv_output(LIMIT).ok()? {
                Output::Data(bytes) => {
                    consumed(bytes.as_slice().len());
                    if stage != "handoff" {
                        let start = Instant::now();
                        term.history_mut().install_ready();
                        term.feed(bytes.as_slice());
                        fed(start);
                    }
                }
                #[cfg(windows)]
                Output::ReviewPaste(_) => return None,
                #[cfg(target_os = "macos")]
                Output::Directory(_) => return None,
                Output::End(status) => {
                    ended(&status, &term);
                    break;
                }
            }
        }
    }
    snapshot(start.elapsed().as_secs_f64(), Counts::default())
}

pub fn trial(stage: &str) -> ExitCode {
    let Ok(dir) = env::current_dir() else {
        return ExitCode::FAILURE;
    };
    if !STAGES.contains(&stage)
        || dir.file_name().is_none_or(|name| name != "trial")
        || dir
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|name| !name.to_string_lossy().starts_with("hayatty-pty-"))
        || env::var_os("XDG_CONFIG_HOME")
            .and_then(|path| fs::canonicalize(path).ok())
            .is_none_or(|path| Some(path) != dir.canonicalize().ok())
    {
        return ExitCode::FAILURE;
    }
    TRIAL
        .set(Trial {
            started: Instant::now(),
            start: match start_mode() {
                Ok(mode) => mode,
                Err(_) => return ExitCode::FAILURE,
            },
            stage: stage.into(),
            #[cfg(target_os = "macos")]
            mode: env::var("HAYATTY_READ_MODE").unwrap_or_else(|_| "native".into()),
        })
        .ok()
        .unwrap();
    let launch = if env::var("HAYATTY_READ_MODE").as_deref() == Ok("log") {
        #[cfg(windows)]
        let (exe, args) = ("cmd.exe", vec!["/d".into(), "/c".into(), "run.cmd".into()]);
        #[cfg(target_os = "macos")]
        let (exe, args) = ("/bin/cat", vec!["input.log".into()]);
        Launch::log(exe.into(), args)
    } else {
        #[cfg(windows)]
        {
            Launch::batch(dir.join("run.cmd"))
        }
        #[cfg(target_os = "macos")]
        {
            Launch::directory(dir)
        }
    };
    let Ok(launch) = launch else {
        return ExitCode::FAILURE;
    };
    let result = if is("window") || is("hidden") {
        START.set(now_ns()).unwrap();
        if platform::run(launch) != ExitCode::SUCCESS {
            return ExitCode::FAILURE;
        }
        samples().report.take()
    } else {
        headless(launch)
    };
    match result {
        Some(value) if fs::write("metrics.json", value.to_string()).is_ok() => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

#[test]
fn read_buckets_are_inclusive() {
    for (n, i) in [(1, 0), (64, 0), (65, 1), (1024, 2), (1025, 3), (65537, 6)] {
        assert_eq!(BINS.partition_point(|&max| max < n), i);
    }
}

#[test]
fn a_ready_trial_waits_for_the_writer_and_two_quiet_probes() {
    let mut timing = WindowTiming::default();
    assert!(!timing.settled(Some(0), 0));
    timing.first = Some(Instant::now());
    assert!(!timing.settled(Some(1), 1));
    timing.writer_waiting = true;
    assert!(!timing.settled(None, 1));
    assert!(!timing.settled(Some(1), 2));
    assert!(timing.settled(Some(2), 2));
    timing.go = timing.first;
    assert!(timing.settled(Some(2), 3));
}

#[test]
fn a_missing_endpoint_or_final_paint_cannot_pass_as_a_complete_sample() {
    let start = Instant::now();
    let mut timing = WindowTiming {
        go: Some(start),
        ..Default::default()
    };
    assert!(timing.interval("hidden").is_none());
    let end = start + Duration::from_millis(1);
    timing.finished = Some((end, Counts::default()));
    assert!(timing.interval("window").is_none());
    assert!(timing.interval("hidden").is_some());
    assert_eq!(exclusion("hidden", 0), None);
    timing.finished.as_mut().unwrap().1.paints = 1;
    assert_eq!(
        timing.interval("window").unwrap().0,
        Duration::from_millis(1)
    );
    assert_eq!(exclusion("hidden", 1), Some("hidden_painted"));
    assert_eq!(exclusion("window", 1), None);
}
