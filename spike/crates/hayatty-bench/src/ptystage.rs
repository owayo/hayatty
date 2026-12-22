//! 疑似コンソールを通した速さの計測。
//!
//! 書き手（`hayatty-emit`）がコンソールへ書いた出力を、疑似コンソールから読む。どこまでを含めるかで、
//! 次の段に分ける。
//!
//! | 段 | 内容 |
//! |---|---|
//! | A | 端末コアだけ。疑似コンソールが実際に届けたバイト列を、あらかじめ採っておいて流す |
//! | B | 読んで捨てる。疑似コンソールと、読むスレッドの速さ |
//! | C | 読むスレッド → 上限のある待ち行列 → 解釈するスレッド → hayatty-vt |
//! | D | 読むことと解釈することを、同じスレッドで行う（切り分けのための段） |
//!
//! 時刻は、次の 5 つを採る。
//!
//! - T0: 書き手が書き始めた（書き手が自分で採る）
//! - T1: 書き手の最後の書き込みが戻った（同じ）
//! - T2: 端末の側が、最後の出力を読み終えた
//! - T3: 解釈と、履歴への追記が終わった
//! - T4: 残っていた圧縮が終わり、履歴に入った
//!
//! 速さは、T3 − T0（段 B では T2 − T0）で割って出す。T4 − T3 は、別に出す。
//!
//! 製品と同じ条件にするため、プロセスの優先度は上げず、スレッドの置き場所は OS に任せる。
//! ほかのプロセスの負荷は、機械の全体から、自分のプロセスと、書き手と、疑似コンソールの実体の
//! プロセス（その 1 つだけ）を引いて求める。

#![cfg(windows)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hayatty_pty::{
    Backend, CpuTimes, EnvPlan, OutputSink, ReaderEvent, Session, SessionOptions, command_line,
    current_thread_cpu_times, pinned_bundle, qpc_frequency, qpc_now, system_time_100ns,
};
use hayatty_vt::history::{CompressJob, Compressed};
use hayatty_vt::{HistoryConfig, Terminal};

use crate::census::{int, obj};
use crate::engines::{CHUNK, COLS, OursMode, ROWS};
use crate::inputs::{Kind, generate};
use crate::json::Json;
use crate::measure::{cpu_sample, fmt_int, raise_priority, stats, table, wait_until_quiet};
use crate::paths;

/// 段 A で流す量。採っておいたバイト列を、この量になるまで繰り返す。
const CORE_BYTES: usize = 64 * 1024 * 1024;

/// 圧縮を別のスレッドに任せる端末。圧縮のスレッドが使った CPU 時間を、終わりに受け取る。
pub struct BgTerm {
    pub term: Terminal,
    job_tx: Option<mpsc::Sender<CompressJob>>,
    done_rx: mpsc::Receiver<Compressed>,
    in_flight: usize,
    worker: Option<std::thread::JoinHandle<CpuTimes>>,
}

impl BgTerm {
    pub fn new(cols: usize, rows: usize, cfg: HistoryConfig) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<CompressJob>();
        let (done_tx, done_rx) = mpsc::channel::<Compressed>();
        let worker = std::thread::Builder::new()
            .name("compressor".to_string())
            .spawn(move || {
                for job in job_rx {
                    if done_tx.send(job.run()).is_err() {
                        break;
                    }
                }
                current_thread_cpu_times()
            })
            .expect("圧縮のスレッドを作れない");
        BgTerm {
            term: Terminal::new(cols, rows, cfg),
            job_tx: Some(job_tx),
            done_rx,
            in_flight: 0,
            worker: Some(worker),
        }
    }

    fn exchange(&mut self) {
        while let Ok(done) = self.done_rx.try_recv() {
            self.term.history_mut().install_compressed(done);
            self.in_flight -= 1;
        }
        while self.in_flight < 4 {
            let Some(job) = self.term.history_mut().next_compress_job() else {
                break;
            };
            match &self.job_tx {
                Some(tx) if tx.send(job).is_ok() => self.in_flight += 1,
                _ => break,
            }
        }
    }

    #[inline]
    pub fn feed(&mut self, bytes: &[u8]) {
        self.term.feed(bytes);
        if self.term.has_replies() {
            self.term.take_replies();
        }
        if self.term.history().enabled() {
            self.exchange();
        }
    }

    /// 残っている圧縮が終わるのを待つ。
    pub fn settle(&mut self) {
        loop {
            self.exchange();
            if self.in_flight == 0 {
                break;
            }
            match self.done_rx.recv() {
                Ok(done) => {
                    self.term.history_mut().install_compressed(done);
                    self.in_flight -= 1;
                }
                Err(_) => break,
            }
        }
    }

    /// 圧縮のスレッドを終わらせて、そのスレッドが使った CPU 時間を返す。
    pub fn finish(mut self) -> (Terminal, CpuTimes) {
        self.job_tx = None;
        let cpu = self
            .worker
            .take()
            .and_then(|w| w.join().ok())
            .unwrap_or_default();
        (self.term, cpu)
    }
}

/// 疑似コンソールの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Conn {
    Inbox,
    Bundled,
}

impl Conn {
    pub fn name(self) -> &'static str {
        match self {
            Conn::Inbox => "inbox",
            Conn::Bundled => "bundled",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Conn::Inbox => "OS 標準",
            Conn::Bundled => "同梱版",
        }
    }
}

/// 書き手の書き方。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Writer {
    /// `WriteFile` で UTF-8 のバイト列を書く。コードページは 65001。
    File,
    /// `WriteConsoleW` で UTF-16 を書く。
    Console,
}

impl Writer {
    pub fn name(self) -> &'static str {
        match self {
            Writer::File => "writefile",
            Writer::Console => "writeconsole",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Writer::File => "WriteFile（65001）",
            Writer::Console => "WriteConsoleW",
        }
    }
}

/// 1 回に書く大きさ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Chunk {
    Bytes(usize),
    /// 64〜512 バイトの乱数。画面の更新に似た書き方。
    Small,
}

impl Chunk {
    pub fn label(self) -> String {
        match self {
            Chunk::Bytes(n) => format!("{} KiB", n / 1024),
            Chunk::Small => "64〜512 B".to_string(),
        }
    }

    fn name(self) -> String {
        match self {
            Chunk::Bytes(n) => n.to_string(),
            Chunk::Small => "small".to_string(),
        }
    }
}

/// 段。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    A,
    B,
    C,
    D,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Stage::A => "A",
            Stage::B => "B",
            Stage::C => "C",
            Stage::D => "D",
        }
    }
}

/// 履歴の設定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hist {
    /// 段 B では使わない。
    None,
    /// 履歴 16 MiB。圧縮は別のスレッド。
    Background,
    /// 履歴なし。
    Off,
}

impl Hist {
    pub fn name(self) -> &'static str {
        match self {
            Hist::None => "-",
            Hist::Background => "bg16",
            Hist::Off => "off",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Hist::None => "—",
            Hist::Background => "履歴 16 MiB（別スレッドで圧縮）",
            Hist::Off => "履歴なし",
        }
    }

    fn config(self) -> HistoryConfig {
        match self {
            Hist::Off | Hist::None => OursMode::Off.config(),
            Hist::Background => OursMode::Background.config(),
        }
    }
}

/// 測る条件。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Condition {
    pub conn: Conn,
    pub writer: Writer,
    pub chunk: Chunk,
    pub stage: Stage,
    pub hist: Hist,
    pub read_buffer: usize,
}

impl Condition {
    pub fn key(&self) -> String {
        format!(
            "{}/{}/{}/{}/{}/{}",
            self.conn.name(),
            self.writer.name(),
            self.chunk.name(),
            self.stage.name(),
            self.hist.name(),
            self.read_buffer
        )
    }
}

/// 入力。
pub struct Input {
    pub name: String,
    pub label: String,
    /// 書き手に渡すファイルと、繰り返す回数。
    pub path: PathBuf,
    pub repeat: usize,
    /// ファイルの中身。
    pub data: Vec<u8>,
}

impl Input {
    pub fn source_bytes(&self) -> u64 {
        (self.data.len() * self.repeat) as u64
    }
}

/// 読んだ出力の数え方。読み取りの回数と、大きさの分布（2 の累乗ごと）。
#[derive(Clone, Debug, Default)]
pub struct ReadStats {
    pub bytes: u64,
    pub reads: u64,
    /// 大きさが 2^i 以上 2^(i+1) 未満だった読み取りの数。
    pub buckets: [u64; 24],
    pub max: usize,
    pub first_qpc: i64,
    pub last_qpc: i64,
}

impl ReadStats {
    #[inline]
    fn add(&mut self, qpc: i64, n: usize) {
        if self.reads == 0 {
            self.first_qpc = qpc;
        }
        self.last_qpc = qpc;
        self.bytes += n as u64;
        self.reads += 1;
        self.max = self.max.max(n);
        let bucket = (usize::BITS - 1 - n.max(1).leading_zeros()) as usize;
        self.buckets[bucket.min(23)] += 1;
    }

    fn merge(&mut self, o: &ReadStats) {
        self.bytes += o.bytes;
        self.reads += o.reads;
        self.max = self.max.max(o.max);
        for (a, b) in self.buckets.iter_mut().zip(o.buckets) {
            *a += b;
        }
    }

    /// 読み取りの大きさの中央値が入る区間の下限。
    fn median_bucket(&self) -> usize {
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen * 2 >= self.reads.max(1) {
                return 1 << i;
            }
        }
        0
    }
}

/// 読むスレッドの上で動く受け取り口が、終わりに返すもの。
struct SinkDone {
    reads: ReadStats,
    /// 解釈が終わった時点と、残りの圧縮が終わった時点（段 D）。
    parsed_qpc: i64,
    settled_qpc: i64,
    term: Option<(Terminal, CpuTimes)>,
    captured: Option<Vec<u8>>,
}

/// 読んで捨てる（段 B）。`capture` があれば、捨てずにためる。
struct DiscardSink {
    reads: ReadStats,
    capture: Option<Vec<u8>>,
    tx: mpsc::Sender<SinkDone>,
}

impl OutputSink for DiscardSink {
    #[inline]
    fn data(&mut self, qpc: i64, bytes: &[u8]) {
        self.reads.add(qpc, bytes.len());
        if let Some(buf) = &mut self.capture {
            buf.extend_from_slice(bytes);
        }
    }

    fn end(self: Box<Self>, qpc: i64) {
        let _ = self.tx.send(SinkDone {
            reads: self.reads,
            parsed_qpc: qpc,
            settled_qpc: qpc,
            term: None,
            captured: self.capture,
        });
    }
}

/// 読んだその場で解釈する（段 D）。
struct ParseSink {
    reads: ReadStats,
    term: BgTerm,
    parsed_qpc: i64,
    tx: mpsc::Sender<SinkDone>,
}

impl OutputSink for ParseSink {
    #[inline]
    fn data(&mut self, qpc: i64, bytes: &[u8]) {
        self.reads.add(qpc, bytes.len());
        self.term.feed(bytes);
        self.parsed_qpc = qpc_now();
    }

    fn end(mut self: Box<Self>, _qpc: i64) {
        // 残りの圧縮にかかった時間だけを、T3 に足す。出力が閉じるのを待った時間は入れない。
        let before = qpc_now();
        self.term.settle();
        let settled_qpc = self.parsed_qpc + (qpc_now() - before);
        let _ = self.tx.send(SinkDone {
            reads: self.reads,
            parsed_qpc: self.parsed_qpc,
            settled_qpc,
            term: Some(self.term.finish()),
            captured: None,
        });
    }
}

/// 1 回の計測の結果。
#[derive(Clone, Debug)]
pub struct Run {
    pub cond: Condition,
    pub source_bytes: u64,
    pub delivered_bytes: u64,
    /// 秒。T0 からの長さ。段 A では、流し始めてからの長さ。
    pub t1: f64,
    pub t2: f64,
    pub t3: f64,
    pub t4: f64,
    /// 書き手を起動してから、書き手が書き始めるまで。
    pub startup: f64,
    /// CPU 秒。書き手、疑似コンソールの実体、読むスレッド、解釈するスレッド、圧縮のスレッド。
    pub cpu_writer: f64,
    pub cpu_host: f64,
    pub cpu_reader: f64,
    pub cpu_parser: f64,
    pub cpu_compressor: f64,
    /// 計測の間の、ほかのプロセスの負荷（0〜1）。
    pub other_load: f64,
    pub reads: ReadStats,
    /// 書き手の報告。
    pub writer_calls: u64,
    pub writer_partial: u64,
    pub writer_error: String,
    pub writer_mode: String,
    pub writer_cp: String,
    pub exit_code: Option<u32>,
    /// 履歴に入った論理行の数（段 C と D と A）。
    pub history_lines: u64,
}

impl Run {
    /// 速さを出すときに割る秒数。
    pub fn main_secs(&self) -> f64 {
        if self.cond.stage == Stage::B {
            self.t2
        } else {
            self.t3
        }
    }

    pub fn source_mbps(&self) -> f64 {
        self.source_bytes as f64 / 1e6 / self.main_secs()
    }

    pub fn delivered_mbps(&self) -> f64 {
        self.delivered_bytes as f64 / 1e6 / self.main_secs()
    }
}

fn secs_between(from_100ns: u64, to_100ns: u64) -> f64 {
    (to_100ns as f64 - from_100ns as f64) / 1e7
}

/// 高精度カウンタの値を、時刻（100 ナノ秒単位）に直す。
fn qpc_to_time(session_qpc: i64, session_time: u64, qpc: i64) -> u64 {
    let ticks = i128::from(qpc - session_qpc);
    let delta = ticks * 10_000_000 / i128::from(qpc_frequency());
    (i128::from(session_time) + delta).max(0) as u64
}

fn read_report(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

/// 計測の入れ物。場所と、疑似コンソールの種類を持つ。
pub struct Rig {
    pub emit: PathBuf,
    pub work: PathBuf,
    pub inbox: Backend,
    pub bundled: Option<Backend>,
    pub cols: u16,
    pub rows: u16,
}

impl Rig {
    pub fn backend(&self, conn: Conn) -> Result<&Backend, String> {
        match conn {
            Conn::Inbox => Ok(&self.inbox),
            Conn::Bundled => self
                .bundled
                .as_ref()
                .ok_or_else(|| "同梱版の疑似コンソールが無い（--conpty-dir）".to_string()),
        }
    }

    fn captured_path(&self, input: &Input, conn: Conn, writer: Writer) -> PathBuf {
        self.work.join("captured").join(format!(
            "{}-{}-{}-{}.bin",
            input.name,
            input.source_bytes(),
            conn.name(),
            writer.name()
        ))
    }

    /// 書き手を疑似コンソールの下で動かし、出力を `sink` か待ち行列で受け取る。
    fn run_pty(
        &self,
        input: &Input,
        cond: Condition,
        capture: bool,
    ) -> Result<(Run, Option<Vec<u8>>), String> {
        let backend = self.backend(cond.conn)?;
        let report_path = self
            .work
            .join(format!("emit-report-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&report_path);
        let mut args: Vec<String> = vec![
            self.emit.display().to_string(),
            input.path.display().to_string(),
            "--mode".to_string(),
            cond.writer.name().to_string(),
            "--repeat".to_string(),
            input.repeat.to_string(),
            "--report".to_string(),
            report_path.display().to_string(),
        ];
        match cond.chunk {
            Chunk::Bytes(n) => args.extend(["--chunk".to_string(), n.to_string()]),
            Chunk::Small => {
                args.extend(["--small".to_string(), "64".to_string(), "512".to_string()])
            }
        }
        let command = command_line(&args);
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(backend, &command, &env);
        options.track_host = true;
        options.cols = self.cols;
        options.rows = self.rows;
        options.read_buffer = cond.read_buffer;

        let (done_tx, done_rx) = mpsc::channel::<SinkDone>();
        let sink: Option<Box<dyn OutputSink>> = match cond.stage {
            Stage::B => Some(Box::new(DiscardSink {
                reads: ReadStats::default(),
                capture: capture.then(Vec::new),
                tx: done_tx,
            })),
            Stage::D => Some(Box::new(ParseSink {
                reads: ReadStats::default(),
                term: BgTerm::new(
                    usize::from(self.cols),
                    usize::from(self.rows),
                    cond.hist.config(),
                ),
                parsed_qpc: 0,
                tx: done_tx,
            })),
            _ => None,
        };

        let cpu_before = cpu_sample();
        let main_cpu_before = current_thread_cpu_times();
        let started = system_time_100ns();
        let session = Session::start_with_sink(&options, sink).map_err(|e| e.to_string())?;
        let (session_qpc, session_time) = (session.started_qpc, session.started_time);

        // 段 C では、このスレッドが解釈する。
        let mut reads = ReadStats::default();
        let mut local: Option<BgTerm> = (cond.stage == Stage::C).then(|| {
            BgTerm::new(
                usize::from(self.cols),
                usize::from(self.rows),
                cond.hist.config(),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut last_parsed = 0u64;
        loop {
            match session.recv(Duration::from_millis(200)) {
                Some(ReaderEvent::Data { qpc, bytes }) => {
                    reads.add(qpc, bytes.len());
                    if let Some(term) = &mut local {
                        term.feed(&bytes);
                        // 解釈が終わった時刻。最後の出力のぶんが、T3 になる。
                        last_parsed = system_time_100ns();
                    }
                }
                Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => break,
                None => {
                    if Instant::now() > deadline {
                        return Err("10 分たっても出力が終わらない".to_string());
                    }
                }
            }
        }
        let mut parsed_time = if last_parsed != 0 {
            last_parsed
        } else {
            system_time_100ns()
        };
        let mut settled_time = parsed_time;
        let mut term_done: Option<(Terminal, CpuTimes)> = None;
        if let Some(mut term) = local.take() {
            // 残りの圧縮にかかった時間だけを、T3 に足す。出力が閉じるのを待った時間は入れない。
            let before = system_time_100ns();
            term.settle();
            settled_time = parsed_time + (system_time_100ns() - before);
            term_done = Some(term.finish());
        }
        let main_cpu = current_thread_cpu_times().since(&main_cpu_before);
        let finished = session
            .finish(Duration::from_secs(30))
            .map_err(|e| e.to_string())?;
        let mut captured = None;
        if let Ok(done) = done_rx.recv_timeout(Duration::from_secs(5)) {
            reads = done.reads;
            parsed_time = qpc_to_time(session_qpc, session_time, done.parsed_qpc);
            settled_time = qpc_to_time(session_qpc, session_time, done.settled_qpc);
            term_done = done.term;
            captured = done.captured;
        }
        let cpu_after = cpu_sample();

        let report = read_report(&report_path);
        let _ = std::fs::remove_file(&report_path);
        let field = |k: &str| report.get(k).cloned().unwrap_or_default();
        let number = |k: &str| field(k).parse::<u64>().unwrap_or(0);
        let (t0, t1) = (number("t0"), number("t1"));
        if t0 == 0 {
            return Err(format!(
                "書き手の報告が無い（終了コード {:?}）",
                finished.exit_code
            ));
        }
        let last_read = qpc_to_time(session_qpc, session_time, reads.last_qpc);
        let cpu_writer = finished.child_cpu.map_or(0.0, |c| c.total_secs());
        let cpu_host = finished.host_cpu.map_or(0.0, |c| c.total_secs());
        let cpu_reader = finished.reader_cpu.map_or(0.0, |c| c.total_secs());
        let (history_lines, cpu_compressor) = term_done.as_ref().map_or((0, 0.0), |(t, c)| {
            (t.history().line_count(), c.total_secs())
        });
        // ほかのプロセスの負荷。機械の全体から、自分と、書き手と、実体のプロセスを引く。
        let other_load = match (cpu_before, cpu_after) {
            (Some(a), Some(b)) => {
                let (busy, total, own) = a.delta(&b);
                let ours = own as f64 + (cpu_writer + cpu_host) * 1e7;
                if total == 0 {
                    0.0
                } else {
                    ((busy as f64 - ours) / total as f64).max(0.0)
                }
            }
            _ => 0.0,
        };
        let run = Run {
            cond,
            source_bytes: input.source_bytes(),
            delivered_bytes: reads.bytes,
            t1: secs_between(t0, t1),
            t2: secs_between(t0, last_read),
            t3: secs_between(t0, parsed_time),
            t4: secs_between(t0, settled_time),
            startup: secs_between(started, t0),
            cpu_writer,
            cpu_host,
            cpu_reader,
            cpu_parser: if cond.stage == Stage::C {
                main_cpu.total_secs()
            } else {
                0.0
            },
            cpu_compressor,
            other_load,
            reads,
            writer_calls: number("calls"),
            writer_partial: number("partial"),
            writer_error: field("error"),
            writer_mode: format!("{} → {}", field("mode.before"), field("mode.after")),
            writer_cp: format!("{} → {}", field("cp.before"), field("cp.after")),
            exit_code: finished.exit_code,
            history_lines,
        };
        Ok((run, captured))
    }

    /// 疑似コンソールが届けるバイト列を採って、ファイルに置く。すでにあれば、それを読む。
    pub fn captured(&self, input: &Input, conn: Conn, writer: Writer) -> Result<Vec<u8>, String> {
        let path = self.captured_path(input, conn, writer);
        if let Ok(data) = std::fs::read(&path)
            && !data.is_empty()
        {
            return Ok(data);
        }
        let cond = Condition {
            conn,
            writer,
            chunk: Chunk::Bytes(64 * 1024),
            stage: Stage::B,
            hist: Hist::None,
            read_buffer: 64 * 1024,
        };
        let (_, captured) = self.run_pty(input, cond, true)?;
        let data = captured.ok_or("届いたバイト列を採れなかった")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, &data).map_err(|e| e.to_string())?;
        Ok(data)
    }

    /// 段 A。採っておいたバイト列を、端末コアへ流す。
    fn run_core(&self, input: &Input, cond: Condition, data: &[u8]) -> Run {
        let cpu_before = cpu_sample();
        let main_before = current_thread_cpu_times();
        let mut term = BgTerm::new(
            usize::from(self.cols),
            usize::from(self.rows),
            cond.hist.config(),
        );
        let mut reads = ReadStats::default();
        // 1 回ぶんは短いので、決めた量になるまで繰り返して流す。
        let loops = (CORE_BYTES / data.len().max(1)).max(1);
        let start = Instant::now();
        for _ in 0..loops {
            for chunk in data.chunks(CHUNK) {
                reads.add(0, chunk.len());
                term.feed(chunk);
            }
        }
        let t3 = start.elapsed().as_secs_f64();
        term.settle();
        let t4 = start.elapsed().as_secs_f64();
        let main_cpu = current_thread_cpu_times().since(&main_before);
        let (terminal, compressor) = term.finish();
        let cpu_after = cpu_sample();
        let other_load = match (cpu_before, cpu_after) {
            (Some(a), Some(b)) => {
                let (busy, total, own) = a.delta(&b);
                if total == 0 {
                    0.0
                } else {
                    (busy.saturating_sub(own)) as f64 / total as f64
                }
            }
            _ => 0.0,
        };
        Run {
            cond,
            source_bytes: input.source_bytes() * loops as u64,
            delivered_bytes: (data.len() * loops) as u64,
            t1: 0.0,
            t2: 0.0,
            t3,
            t4,
            startup: 0.0,
            cpu_writer: 0.0,
            cpu_host: 0.0,
            cpu_reader: 0.0,
            cpu_parser: main_cpu.total_secs(),
            cpu_compressor: compressor.total_secs(),
            other_load,
            reads,
            writer_calls: 0,
            writer_partial: 0,
            writer_error: String::new(),
            writer_mode: String::new(),
            writer_cp: String::new(),
            exit_code: None,
            history_lines: terminal.history().line_count(),
        }
    }

    /// 1 つの条件を 1 回測る。
    pub fn run(&self, input: &Input, cond: Condition) -> Result<Run, String> {
        if cond.stage == Stage::A {
            let data = self.captured(input, cond.conn, cond.writer)?;
            Ok(self.run_core(input, cond, &data))
        } else {
            Ok(self.run_pty(input, cond, false)?.0)
        }
    }
}

/// 端末の中身を、行の文字列の並びにする。行末の空白と、前後の空の行は取り除く。
pub(crate) fn lines_of(term: &mut Terminal) -> Vec<String> {
    let mut out = Vec::new();
    let (first, next) = (term.history().first_id(), term.history().next_id());
    let open = term.history().open_line_id();
    for id in first..next {
        if Some(id) == open {
            continue;
        }
        if let Some(text) = term.history_mut().line_text(id) {
            out.push(text.trim_end().to_string());
        }
    }
    // 画面の行。折り返してつながった行は、1 行にまとめる。履歴から続いている行も、つなげる。
    let mut current = match open {
        Some(id) => term.history_mut().line_text(id).unwrap_or_default(),
        None => String::new(),
    };
    for r in 0..term.rows() {
        current.push_str(&term.row_text(r));
        if !term.row_meta(r).is_wrapped() {
            out.push(current.trim_end().to_string());
            current = String::new();
        }
    }
    if !current.is_empty() {
        out.push(current.trim_end().to_string());
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    let lead = out.iter().take_while(|l| l.is_empty()).count();
    out.drain(..lead);
    out
}

/// 届いたバイト列と、元のバイト列を、それぞれ端末へ流して比べた結果。
#[derive(Clone, Debug)]
pub struct Fidelity {
    pub conn: Conn,
    pub writer: Writer,
    pub source_bytes: u64,
    pub delivered_bytes: u64,
    pub source_lines: usize,
    pub delivered_lines: usize,
    /// 行の文字列が、全部同じだったか。
    pub same: bool,
    /// 違う行の数（同じ位置どうしを比べた数）と、最初に違った行の番号。
    pub different_lines: usize,
    pub first_difference: Option<usize>,
    /// 行の区切りを無視して、文字の並びだけを比べたときに同じか。
    pub same_text: bool,
    /// 違いの内訳。元の行を順にたどって数える。
    pub kinds: DiffKinds,
}

/// 元の行と、届いた行の違いの内訳。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffKinds {
    /// 届いた側で、2 つ以上の行に分かれていた元の行の数。
    pub split: usize,
    /// 空白の数だけが違っていた行の数。
    pub spaces: usize,
    /// どちらでもない違い。ここから先は、たどれない。
    pub other: usize,
}

/// 元の行（`a`）を順にたどって、届いた行（`b`）との違いを分ける。
fn classify(a: &[String], b: &[String]) -> DiffKinds {
    let strip = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
    let mut kinds = DiffKinds::default();
    let mut j = 0;
    for x in a {
        let Some(y) = b.get(j) else {
            kinds.other += 1;
            break;
        };
        if x == y {
            j += 1;
            continue;
        }
        let want = strip(x);
        if want == strip(y) {
            kinds.spaces += 1;
            j += 1;
            continue;
        }
        // 届いた側の行をいくつかつなげると、元の行になるか。
        let mut joined = strip(y);
        let mut parts = 1;
        while parts < 8 && joined.len() < want.len() {
            match b.get(j + parts) {
                Some(next) => joined.push_str(&strip(next)),
                None => break,
            }
            parts += 1;
        }
        if joined == want {
            kinds.split += 1;
            j += parts;
        } else {
            kinds.other += 1;
            break;
        }
    }
    kinds
}

impl Rig {
    /// 疑似コンソールを通した出力が、欠けたり、順が入れ替わったりしていないかを確かめる。
    pub fn fidelity(&self, input: &Input, conn: Conn, writer: Writer) -> Result<Fidelity, String> {
        let delivered = self.captured(input, conn, writer)?;
        Ok(self.compare_delivered(input, conn, writer, &delivered))
    }

    /// 1 回に書く大きさを指定して、書き手を 1 回動かし、届いたバイト列を元のバイト列と比べる。
    /// 時間は測らない。返り値は、比べた結果と、書き手の報告。
    pub fn fidelity_with(
        &self,
        input: &Input,
        conn: Conn,
        writer: Writer,
        chunk: Chunk,
    ) -> Result<(Fidelity, Run), String> {
        let cond = Condition {
            conn,
            writer,
            chunk,
            stage: Stage::B,
            hist: Hist::None,
            read_buffer: 64 * 1024,
        };
        let (run, captured) = self.run_pty(input, cond, true)?;
        let delivered = captured.ok_or("届いたバイト列を採れなかった")?;
        if chunk == Chunk::Bytes(64 * 1024) {
            // 段 A の入力として、後で使えるように置いておく。
            let path = self.captured_path(input, conn, writer);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, &delivered).map_err(|e| e.to_string())?;
        }
        Ok((self.compare_delivered(input, conn, writer, &delivered), run))
    }

    /// 届いたバイト列と、元のバイト列を、それぞれ端末へ流して比べる。
    fn compare_delivered(
        &self,
        input: &Input,
        conn: Conn,
        writer: Writer,
        delivered: &[u8],
    ) -> Fidelity {
        let cfg = HistoryConfig {
            budget_bytes: 1024 * 1024 * 1024,
            ..HistoryConfig::default()
        };
        let (cols, rows) = (usize::from(self.cols), usize::from(self.rows));
        let mut direct = Terminal::new(cols, rows, cfg);
        for _ in 0..input.repeat {
            for chunk in input.data.chunks(CHUNK) {
                direct.feed(chunk);
            }
        }
        let mut through = Terminal::new(cols, rows, cfg);
        for chunk in delivered.chunks(CHUNK) {
            through.feed(chunk);
        }
        let a = lines_of(&mut direct);
        let b = lines_of(&mut through);
        let mut different = 0;
        let mut first = None;
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            if x != y {
                different += 1;
                first.get_or_insert(i);
            }
        }
        if a.len() != b.len() {
            first.get_or_insert(a.len().min(b.len()));
        }
        let squash = |lines: &[String]| -> String {
            lines
                .iter()
                .flat_map(|l| l.chars())
                .filter(|c| !c.is_whitespace())
                .collect()
        };
        Fidelity {
            conn,
            writer,
            source_bytes: input.source_bytes(),
            delivered_bytes: delivered.len() as u64,
            source_lines: a.len(),
            delivered_lines: b.len(),
            same: a == b,
            different_lines: different + a.len().abs_diff(b.len()),
            first_difference: first,
            same_text: squash(&a) == squash(&b),
            kinds: classify(&a, &b),
        }
    }
}

/// 出力が欠けていないかだけを確かめて、表を書く。時間は測らない。
fn fidelity_report(rig: &Rig, input: &Input, json_path: Option<&Path>) -> Result<(), String> {
    println!("## 疑似コンソールを通した出力が、欠けていないか\n");
    println!(
        "入力は{}（{} バイト）。画面は {} 列 × {} 行。書き手を 1 回ずつ動かし、疑似コンソールが届けたバイト列と、元のバイト列を、それぞれ hayatty-vt に流して、履歴と画面の行を比べた。時間は測っていない。\n",
        input.label,
        fmt_int(input.source_bytes()),
        rig.cols,
        rig.rows
    );
    let mut conns = vec![Conn::Inbox];
    if rig.bundled.is_some() {
        conns.push(Conn::Bundled);
    }
    let k64 = Chunk::Bytes(64 * 1024);
    let cases = [
        (Writer::File, k64),
        (Writer::File, Chunk::Bytes(4 * 1024)),
        (Writer::File, Chunk::Small),
        (Writer::Console, k64),
        (Writer::Console, Chunk::Small),
    ];
    let mut rows = Vec::new();
    let mut items = Vec::new();
    for &conn in &conns {
        for &(writer, chunk) in &cases {
            let (f, run) = rig.fidelity_with(input, conn, writer, chunk)?;
            rows.push(vec![
                conn.label().to_string(),
                writer.label().to_string(),
                chunk.label(),
                fmt_int(run.writer_calls),
                fmt_int(run.writer_partial),
                if run.writer_error.is_empty() {
                    "なし".to_string()
                } else {
                    run.writer_error.clone()
                },
                fmt_int(f.delivered_bytes),
                format!("{:.3}", f.delivered_bytes as f64 / f.source_bytes as f64),
                fmt_int(run.reads.reads),
                fmt_int(run.reads.bytes / run.reads.reads.max(1)),
                fmt_int(f.source_lines as u64),
                fmt_int(f.delivered_lines as u64),
                if f.same { "同じ" } else { "違う" }.to_string(),
                fmt_int(f.kinds.split as u64),
                fmt_int(f.kinds.spaces as u64),
                fmt_int(f.kinds.other as u64),
                if f.same_text { "同じ" } else { "違う" }.to_string(),
            ]);
            items.push(obj(vec![
                ("conn", Json::Str(conn.name().to_string())),
                ("writer", Json::Str(writer.name().to_string())),
                ("chunk", Json::Str(chunk.name())),
                ("writer_calls", int(run.writer_calls)),
                ("writer_partial", int(run.writer_partial)),
                ("writer_error", Json::Str(run.writer_error.clone())),
                ("source_bytes", int(f.source_bytes)),
                ("delivered_bytes", int(f.delivered_bytes)),
                ("reads", int(run.reads.reads)),
                ("source_lines", int(f.source_lines as u64)),
                ("delivered_lines", int(f.delivered_lines as u64)),
                ("same", Json::Bool(f.same)),
                ("different_lines", int(f.different_lines as u64)),
                ("split_lines", int(f.kinds.split as u64)),
                ("space_lines", int(f.kinds.spaces as u64)),
                ("other_lines", int(f.kinds.other as u64)),
                ("same_text", Json::Bool(f.same_text)),
            ]));
        }
    }
    println!(
        "{}",
        table(
            &[
                "疑似コンソール",
                "書き方",
                "1 回に書く",
                "書いた回数",
                "途中までしか書けなかった回数",
                "誤り",
                "届いたバイト数",
                "届いた ÷ 元",
                "読み取りの回数",
                "読み取りの平均（バイト）",
                "元の行数",
                "届いた行数",
                "行ごとの比較",
                "2 行以上に分かれた行",
                "空白の数だけが違う行",
                "そのほかの違い",
                "空白を除いた文字の並び",
            ],
            &rows
        )
    );
    if let Some(path) = json_path {
        let json = obj(vec![
            ("input", Json::Str(input.name.clone())),
            ("source_bytes", int(input.source_bytes())),
            ("results", Json::Arr(items)),
        ]);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, json.to_pretty()).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("JSON: {}", path.display());
    }
    Ok(())
}

/// 入力を用意する。大きさは `bytes` 以上で、行の途中では切らない。
pub fn prepare_input(work: &Path, root: &Path, name: &str, bytes: usize) -> Result<Input, String> {
    let dir = work.join("inputs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (label, data, repeat): (String, Vec<u8>, usize) = match name {
        "markdown" => {
            // 日本語の Markdown。行末を CR LF にそろえる。端末へ直接流す場合と、コンソールが
            // 改行を補う場合とで、同じ結果になるようにするためである。
            let source = root
                .join("..")
                .join("docs")
                .join("adr")
                .join("07-japanese.md");
            let text = std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))?;
            let mut data = Vec::with_capacity(text.len() + text.len() / 40);
            for &b in &text {
                match b {
                    b'\r' => {}
                    b'\n' => data.extend_from_slice(b"\r\n"),
                    _ => data.push(b),
                }
            }
            let repeat = bytes.div_ceil(data.len().max(1)).max(1);
            ("日本語の Markdown".to_string(), data, repeat)
        }
        other => {
            let kind = Kind::ALL
                .into_iter()
                .find(|k| k.name() == other)
                .ok_or(format!("知らない入力: {other}"))?;
            let mut data = generate(kind, bytes);
            // 行の終わりで切る。
            if let Some(end) = data[..bytes.min(data.len())]
                .iter()
                .rposition(|&b| b == b'\n')
            {
                data.truncate(end + 1);
            }
            (kind.label().to_string(), data, 1)
        }
    };
    let path = dir.join(format!("{name}-{}.txt", data.len()));
    if std::fs::read(&path).map(|d| d != data).unwrap_or(true) {
        std::fs::write(&path, &data).map_err(|e| e.to_string())?;
    }
    Ok(Input {
        name: name.to_string(),
        label,
        path,
        repeat,
        data,
    })
}

/// 条件の組。
pub fn plan(name: &str, bundled: bool) -> Result<Vec<Condition>, String> {
    let conns: Vec<Conn> = if bundled {
        vec![Conn::Inbox, Conn::Bundled]
    } else {
        vec![Conn::Inbox]
    };
    let k64 = Chunk::Bytes(64 * 1024);
    let buf = 64 * 1024;
    let mut out = Vec::new();
    let mut push = |conn, writer, chunk, stage, hist, read_buffer| {
        out.push(Condition {
            conn,
            writer,
            chunk,
            stage,
            hist,
            read_buffer,
        });
    };
    match name {
        // 段ごとの比較。書き方 2 種類。
        "stages" => {
            for &conn in &conns {
                for writer in [Writer::File, Writer::Console] {
                    push(conn, writer, k64, Stage::A, Hist::Background, buf);
                    push(conn, writer, k64, Stage::A, Hist::Off, buf);
                    push(conn, writer, k64, Stage::B, Hist::None, buf);
                    push(conn, writer, k64, Stage::C, Hist::Background, buf);
                    push(conn, writer, k64, Stage::C, Hist::Off, buf);
                    push(conn, writer, k64, Stage::D, Hist::Background, buf);
                }
            }
        }
        // 段ごとの比較。書き方は WriteFile だけ。
        "stages-file" => {
            for &conn in &conns {
                push(conn, Writer::File, k64, Stage::A, Hist::Background, buf);
                push(conn, Writer::File, k64, Stage::A, Hist::Off, buf);
                push(conn, Writer::File, k64, Stage::B, Hist::None, buf);
                push(conn, Writer::File, k64, Stage::C, Hist::Background, buf);
                push(conn, Writer::File, k64, Stage::C, Hist::Off, buf);
                push(conn, Writer::File, k64, Stage::D, Hist::Background, buf);
            }
        }
        // 1 回に書く大きさ。
        "chunks" => {
            for &conn in &conns {
                for chunk in [
                    Chunk::Bytes(4 * 1024),
                    Chunk::Bytes(16 * 1024),
                    k64,
                    Chunk::Small,
                ] {
                    push(conn, Writer::File, chunk, Stage::B, Hist::None, buf);
                    push(conn, Writer::File, chunk, Stage::C, Hist::Background, buf);
                }
            }
        }
        // 1 回に読む大きさ。
        "readbuf" => {
            for &conn in &conns {
                for read_buffer in [4 * 1024, 64 * 1024, 1024 * 1024] {
                    push(conn, Writer::File, k64, Stage::B, Hist::None, read_buffer);
                }
            }
        }
        other => return Err(format!("知らない組: {other}")),
    }
    Ok(out)
}

fn run_json(r: &Run) -> Json {
    obj(vec![
        ("key", Json::Str(r.cond.key())),
        ("conn", Json::Str(r.cond.conn.name().to_string())),
        ("writer", Json::Str(r.cond.writer.name().to_string())),
        ("chunk", Json::Str(r.cond.chunk.name())),
        ("stage", Json::Str(r.cond.stage.name().to_string())),
        ("history", Json::Str(r.cond.hist.name().to_string())),
        ("read_buffer", int(r.cond.read_buffer as u64)),
        ("source_bytes", int(r.source_bytes)),
        ("delivered_bytes", int(r.delivered_bytes)),
        ("t1", Json::Num(r.t1)),
        ("t2", Json::Num(r.t2)),
        ("t3", Json::Num(r.t3)),
        ("t4", Json::Num(r.t4)),
        ("startup", Json::Num(r.startup)),
        ("source_mbps", Json::Num(r.source_mbps())),
        ("delivered_mbps", Json::Num(r.delivered_mbps())),
        ("cpu_writer", Json::Num(r.cpu_writer)),
        ("cpu_host", Json::Num(r.cpu_host)),
        ("cpu_reader", Json::Num(r.cpu_reader)),
        ("cpu_parser", Json::Num(r.cpu_parser)),
        ("cpu_compressor", Json::Num(r.cpu_compressor)),
        ("other_load", Json::Num(r.other_load)),
        ("reads", int(r.reads.reads)),
        ("read_max", int(r.reads.max as u64)),
        ("read_median_bucket", int(r.reads.median_bucket() as u64)),
        (
            "read_buckets",
            Json::Arr(r.reads.buckets.iter().map(|&n| int(n)).collect()),
        ),
        ("writer_calls", int(r.writer_calls)),
        ("writer_partial", int(r.writer_partial)),
        ("writer_error", Json::Str(r.writer_error.clone())),
        ("writer_mode", Json::Str(r.writer_mode.clone())),
        ("writer_cp", Json::Str(r.writer_cp.clone())),
        (
            "exit_code",
            r.exit_code.map_or(Json::Null, |c| int(u64::from(c))),
        ),
        ("history_lines", int(r.history_lines)),
    ])
}

/// `MEASURING` の印。作って、終わりに消す。印がある間、ほかの計測は待つ。
struct MeasuringFlag(PathBuf);

impl MeasuringFlag {
    fn create(root: &Path) -> Self {
        let path = root.join("target").join("MEASURING");
        let _ = std::fs::write(&path, format!("pid {}\n", std::process::id()));
        MeasuringFlag(path)
    }
}

impl Drop for MeasuringFlag {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn median(values: &[f64]) -> f64 {
    stats(values).median
}

/// `pty` コマンドの入口。
pub fn main(args: &[String]) -> Result<(), String> {
    let dirs = paths::locate()?;
    let mut input_name = "ascii".to_string();
    // 入力の大きさ。OS 標準の疑似コンソールは遅いので、小さくする。同梱版には、別の大きさを使う。
    let mut size_mib: f64 = 8.0;
    let mut bundled_size_mib: Option<f64> = None;
    let mut plan_name = "stages".to_string();
    let mut runs: usize = 10;
    let mut max_rounds: usize = 30;
    let mut max_secs: u64 = 900;
    let mut max_load: f64 = 0.06;
    let mut wait_quiet: u64 = 20;
    let mut json_path: Option<PathBuf> = None;
    let mut conpty_dir = dirs.root.join("target").join("conpty-pkg").join("x64");
    let mut high_priority = false;
    let mut only_inbox = false;
    let mut check_fidelity = true;
    let mut fidelity_only = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| -> Result<String, String> {
            it.next().cloned().ok_or(format!("{name} には値が要る"))
        };
        match a.as_str() {
            "--input" => input_name = value("--input")?,
            "--size-mib" => {
                size_mib = value("--size-mib")?
                    .parse()
                    .map_err(|_| "--size-mib の値が数でない")?;
            }
            "--bundled-size-mib" => {
                bundled_size_mib = Some(
                    value("--bundled-size-mib")?
                        .parse()
                        .map_err(|_| "--bundled-size-mib の値が数でない")?,
                );
            }
            "--plan" => plan_name = value("--plan")?,
            "--runs" => {
                runs = value("--runs")?
                    .parse()
                    .map_err(|_| "--runs の値が数でない")?
            }
            "--max-rounds" => {
                max_rounds = value("--max-rounds")?
                    .parse()
                    .map_err(|_| "--max-rounds の値が数でない")?;
            }
            "--max-secs" => {
                max_secs = value("--max-secs")?
                    .parse()
                    .map_err(|_| "--max-secs の値が数でない")?;
            }
            "--max-load" => {
                max_load = value("--max-load")?
                    .parse()
                    .map_err(|_| "--max-load の値が数でない")?;
            }
            "--wait-quiet" => {
                wait_quiet = value("--wait-quiet")?
                    .parse()
                    .map_err(|_| "--wait-quiet の値が数でない")?;
            }
            "--json" => json_path = Some(PathBuf::from(value("--json")?)),
            "--conpty-dir" => conpty_dir = PathBuf::from(value("--conpty-dir")?),
            "--priority" => match value("--priority")?.as_str() {
                "high" => high_priority = true,
                "normal" => high_priority = false,
                other => return Err(format!("--priority の値は high か normal: {other}")),
            },
            "--only-inbox" => only_inbox = true,
            "--no-fidelity" => check_fidelity = false,
            "--fidelity-only" => fidelity_only = true,
            other => return Err(format!("知らない引数: {other}")),
        }
    }
    let work = dirs.root.join("target").join("pty-data");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or("実行ファイルの場所が分からない")?;
    let mut emit = exe_dir.join("hayatty-emit.exe");
    if !emit.is_file() {
        emit = dirs
            .root
            .join("target")
            .join("release")
            .join("hayatty-emit.exe");
    }
    if !emit.is_file() {
        return Err(format!(
            "書き手が無い。先に cargo build --release -p hayatty-pty を実行する: {}",
            emit.display()
        ));
    }
    let bundled = if only_inbox {
        None
    } else {
        pinned_bundle(&conpty_dir).ok().map(Backend::Bundled)
    };
    let rig = Rig {
        emit,
        work: work.clone(),
        inbox: Backend::Inbox,
        bundled,
        cols: COLS as u16,
        rows: ROWS as u16,
    };
    let input_inbox = prepare_input(
        &work,
        &dirs.root,
        &input_name,
        (size_mib * 1024.0 * 1024.0) as usize,
    )?;
    let input_bundled = prepare_input(
        &work,
        &dirs.root,
        &input_name,
        (bundled_size_mib.unwrap_or(size_mib * 8.0) * 1024.0 * 1024.0) as usize,
    )?;
    let input_for = |conn: Conn| -> &Input {
        match conn {
            Conn::Inbox => &input_inbox,
            Conn::Bundled => &input_bundled,
        }
    };
    if fidelity_only {
        // 出力が欠けていないかだけを確かめる。時間を測らないので、計測中の印は置かない。
        return fidelity_report(&rig, &input_inbox, json_path.as_deref());
    }
    let conditions = plan(&plan_name, rig.bundled.is_some())?;
    let raised = high_priority && raise_priority();
    // 測っている間だけ、印を置く。静かになるのを待っている間は、置かない。
    let flag = MeasuringFlag::create(&dirs.root);

    // 段 A の入力（疑似コンソールが届けたバイト列）を、先に採っておく。速さを測る回とは別である。
    let mut pairs: Vec<(Conn, Writer)> = conditions.iter().map(|c| (c.conn, c.writer)).collect();
    pairs.sort();
    pairs.dedup();
    let mut fidelity = Vec::new();
    for &(conn, writer) in &pairs {
        rig.captured(input_for(conn), conn, writer)?;
        if check_fidelity {
            fidelity.push(rig.fidelity(input_for(conn), conn, writer)?);
        }
    }

    // 慣らし。全部の条件を 1 回ずつ。
    for &cond in &conditions {
        rig.run(input_for(cond.conn), cond)?;
    }
    drop(flag);

    let mut adopted: BTreeMap<Condition, Vec<Run>> = BTreeMap::new();
    let mut rejected: Vec<Run> = Vec::new();
    let started = Instant::now();
    let mut rounds = 0;
    while rounds < max_rounds
        && started.elapsed().as_secs() < max_secs
        && conditions
            .iter()
            .any(|c| adopted.get(c).map_or(0, Vec::len) < runs)
    {
        // 機械が静かになるまで待つ。静かにならなければ、測らずに待ち直す。負荷のある間に測ると、
        // 採れない回が増えるだけで、ほかの仕事の邪魔にもなる。
        let (load, _) = wait_until_quiet(wait_quiet, max_load);
        if load.is_some_and(|l| l > max_load) {
            continue;
        }
        rounds += 1;
        let _flag = MeasuringFlag::create(&dirs.root);
        // 1 巡の中で、全部の条件を続けて測る。
        for &cond in &conditions {
            let run = rig.run(input_for(cond.conn), cond)?;
            if run.other_load <= max_load {
                adopted.entry(cond).or_default().push(run);
            } else {
                rejected.push(run);
            }
        }
    }
    let waited_secs = started.elapsed().as_secs();

    println!("## 疑似コンソールを通した速さ\n");
    println!(
        "入力は{}。OS 標準の疑似コンソールには {} バイト、同梱版には {} バイトを書いた。画面は {} 列 × {} 行。プロセスの優先度は{}。スレッドの置き場所は OS に任せた。{} 巡を測り（待ち時間を含めて {} 秒）、ほかのプロセスの負荷が {:.0}% 以下だった回だけを採った（採った回の数は表にある）。速さは MB/s（1 MB = 1,000,000 バイト）で、元のバイト数を、段 B では T2 − T0、そのほかの段では T3 − T0 で割った値の中央値。段 A は、疑似コンソールが届けたバイト列を {} MiB になるまで繰り返して、端末コアだけに流した値。\n",
        input_inbox.label,
        fmt_int(input_inbox.source_bytes()),
        fmt_int(input_bundled.source_bytes()),
        rig.cols,
        rig.rows,
        if raised {
            "上げた（HIGH）"
        } else {
            "上げていない（NORMAL）"
        },
        rounds,
        waited_secs,
        max_load * 100.0,
        CORE_BYTES / (1024 * 1024)
    );
    let mut rows_out = Vec::new();
    for cond in &conditions {
        let list = adopted.get(cond).cloned().unwrap_or_default();
        if list.is_empty() {
            rows_out.push(vec![
                cond.conn.label().to_string(),
                cond.writer.label().to_string(),
                cond.chunk.label(),
                format!("{} KiB", cond.read_buffer / 1024),
                cond.stage.name().to_string(),
                cond.hist.label().to_string(),
                "0".to_string(),
            ]);
            continue;
        }
        let col = |f: &dyn Fn(&Run) -> f64| -> Vec<f64> { list.iter().map(f).collect() };
        let src = stats(&col(&|r| r.source_mbps()));
        let delivered = median(&col(&|r| r.delivered_mbps()));
        let ratio = median(&col(&|r| r.delivered_bytes as f64 / r.source_bytes as f64));
        let mut reads = ReadStats::default();
        for r in &list {
            reads.merge(&r.reads);
        }
        rows_out.push(vec![
            cond.conn.label().to_string(),
            cond.writer.label().to_string(),
            cond.chunk.label(),
            format!("{} KiB", cond.read_buffer / 1024),
            cond.stage.name().to_string(),
            cond.hist.label().to_string(),
            list.len().to_string(),
            format!("{:.1}", src.median),
            format!("{:.1}〜{:.1}", src.min, src.max),
            format!("{delivered:.1}"),
            format!("{ratio:.3}"),
            format!("{:.3}", median(&col(&|r| r.t1))),
            format!("{:.3}", median(&col(&|r| r.t2))),
            format!("{:.3}", median(&col(&|r| r.t3))),
            format!("{:.1}", median(&col(&|r| (r.t4 - r.t3) * 1e3))),
            format!("{:.2}", median(&col(&|r| r.cpu_writer))),
            format!("{:.2}", median(&col(&|r| r.cpu_host))),
            format!("{:.2}", median(&col(&|r| r.cpu_reader))),
            format!("{:.2}", median(&col(&|r| r.cpu_parser))),
            format!("{:.2}", median(&col(&|r| r.cpu_compressor))),
            fmt_int(reads.reads / list.len() as u64),
            fmt_int(reads.bytes / reads.reads.max(1)),
            fmt_int(reads.max as u64),
            format!(
                "{:.1}%",
                list.iter().map(|r| r.other_load).fold(0.0, f64::max) * 100.0
            ),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "疑似コンソール",
                "書き方",
                "1 回に書く",
                "1 回に読む",
                "段",
                "履歴",
                "採った回",
                "MB/s（元）",
                "最小〜最大",
                "MB/s（届いた）",
                "届いた ÷ 元",
                "T1 秒",
                "T2 秒",
                "T3 秒",
                "T4−T3 ms",
                "CPU 書き手",
                "CPU 実体",
                "CPU 読む",
                "CPU 解釈",
                "CPU 圧縮",
                "読み取りの回数",
                "平均の大きさ",
                "最大の大きさ",
                "ほかの負荷（最大）",
            ],
            &rows_out
        )
    );
    // 書き手の報告。
    let mut writer_rows = Vec::new();
    for cond in &conditions {
        if let Some(r) = adopted.get(cond).and_then(|l| l.first())
            && cond.stage != Stage::A
        {
            writer_rows.push(vec![
                cond.conn.label().to_string(),
                cond.writer.label().to_string(),
                cond.chunk.label(),
                cond.stage.name().to_string(),
                fmt_int(r.writer_calls),
                fmt_int(r.writer_partial),
                if r.writer_error.is_empty() {
                    "なし".to_string()
                } else {
                    r.writer_error.clone()
                },
                r.writer_mode.clone(),
                r.writer_cp.clone(),
                r.exit_code.map_or("?".to_string(), |c| c.to_string()),
            ]);
        }
    }
    writer_rows.dedup();
    println!("### 書き手の報告\n");
    println!(
        "{}",
        table(
            &[
                "疑似コンソール",
                "書き方",
                "1 回に書く",
                "段",
                "呼び出し",
                "途中までしか書けなかった回数",
                "誤り",
                "出力のモード（前 → 後）",
                "コードページ（前 → 後）",
                "終了コード",
            ],
            &writer_rows
        )
    );
    if !fidelity.is_empty() {
        println!("### 出力が欠けていないか\n");
        println!(
            "疑似コンソールが届けたバイト列と、元のバイト列を、それぞれ hayatty-vt に流して、履歴と画面の行を比べた。\n"
        );
        let rows: Vec<Vec<String>> = fidelity
            .iter()
            .map(|f| {
                vec![
                    f.conn.label().to_string(),
                    f.writer.label().to_string(),
                    fmt_int(f.source_bytes),
                    fmt_int(f.delivered_bytes),
                    fmt_int(f.source_lines as u64),
                    fmt_int(f.delivered_lines as u64),
                    if f.same { "同じ" } else { "違う" }.to_string(),
                    fmt_int(f.different_lines as u64),
                    f.first_difference
                        .map_or("—".to_string(), |i| fmt_int(i as u64)),
                    if f.same_text { "同じ" } else { "違う" }.to_string(),
                ]
            })
            .collect();
        println!(
            "{}",
            table(
                &[
                    "疑似コンソール",
                    "書き方",
                    "元のバイト数",
                    "届いたバイト数",
                    "元の行数",
                    "届いた行数",
                    "行ごとの比較",
                    "違う行",
                    "最初に違う行",
                    "空白を除いた文字の並び",
                ],
                &rows
            )
        );
    }
    println!(
        "採らなかった回: {}（ほかのプロセスの負荷が上限を超えた）\n",
        rejected.len()
    );

    if let Some(path) = json_path {
        let json = obj(vec![
            ("input", Json::Str(input_inbox.name.clone())),
            ("source_bytes_inbox", int(input_inbox.source_bytes())),
            ("source_bytes_bundled", int(input_bundled.source_bytes())),
            ("waited_secs", int(waited_secs)),
            ("plan", Json::Str(plan_name.clone())),
            ("high_priority", Json::Bool(raised)),
            ("max_load", Json::Num(max_load)),
            ("rounds", int(rounds as u64)),
            (
                "adopted",
                Json::Arr(
                    conditions
                        .iter()
                        .flat_map(|c| adopted.get(c).cloned().unwrap_or_default())
                        .map(|r| run_json(&r))
                        .collect(),
                ),
            ),
            (
                "rejected",
                Json::Arr(rejected.iter().map(run_json).collect()),
            ),
            (
                "fidelity",
                Json::Arr(
                    fidelity
                        .iter()
                        .map(|f| {
                            obj(vec![
                                ("conn", Json::Str(f.conn.name().to_string())),
                                ("writer", Json::Str(f.writer.name().to_string())),
                                ("source_bytes", int(f.source_bytes)),
                                ("delivered_bytes", int(f.delivered_bytes)),
                                ("source_lines", int(f.source_lines as u64)),
                                ("delivered_lines", int(f.delivered_lines as u64)),
                                ("same", Json::Bool(f.same)),
                                ("different_lines", int(f.different_lines as u64)),
                                ("same_text", Json::Bool(f.same_text)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&path, json.to_pretty()).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("JSON: {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn line_differences_are_classified() {
        let a = lines(&[
            "one",
            "two words",
            "a long line that was split",
            "four",
            "five",
        ]);
        assert_eq!(classify(&a, &a), DiffKinds::default());
        // 空白が増えた行と、2 行に分かれた行。
        let b = lines(&[
            "one",
            "two  words",
            "a long line ",
            "that was split",
            "four",
            "five",
        ]);
        assert_eq!(
            classify(&a, &b),
            DiffKinds {
                split: 1,
                spaces: 1,
                other: 0
            }
        );
        // 文字が違う行があれば、そこで止まる。
        let c = lines(&["one", "two words", "something else"]);
        assert_eq!(classify(&a, &c).other, 1);
        // 届いた側が短い。
        assert_eq!(classify(&a, &a[..2]).other, 1);
    }

    #[test]
    fn read_sizes_are_counted_in_power_of_two_buckets() {
        let mut r = ReadStats::default();
        for n in [1usize, 3, 4, 4096, 5000, 65536] {
            r.add(10, n);
        }
        assert_eq!((r.reads, r.bytes, r.max), (6, 74_640, 65_536));
        assert_eq!(r.buckets[0], 1);
        assert_eq!(r.buckets[1], 1);
        assert_eq!(r.buckets[2], 1);
        assert_eq!(r.buckets[12], 2);
        assert_eq!(r.buckets[16], 1);
        assert_eq!(r.median_bucket(), 4);
    }
}
