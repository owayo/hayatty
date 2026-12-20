//! 比べる端末コアを、同じ形で動かすための薄い包み。

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi;
use hayatty_vt::history::{CompressJob, Compressed};
use hayatty_vt::{HistoryConfig, Terminal};

use crate::affinity::same_core;
use crate::measure::current_cpu;

/// 計測に使う画面の大きさ。
pub const COLS: usize = 120;
pub const ROWS: usize = 40;

/// 1 回に渡すバイト数。PTY から読むときのバッファの大きさを想定している。
pub const CHUNK: usize = 64 * 1024;

/// 裏方のスレッドに同時に渡しておく圧縮の数の上限。
const MAX_IN_FLIGHT: usize = 4;

/// hayatty-vt の動かし方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OursMode {
    /// 履歴を持たない。パーサと画面だけの速さになる。
    Off,
    /// 小さい上限（1 MiB）。行を論理行に直してブロックへ詰めるが、圧縮はしない。
    Small,
    /// 既定の上限（16 MiB）。圧縮は、解析と同じスレッドがその場で行う。
    Inline,
    /// 既定の上限（16 MiB）。圧縮は、別のスレッド 1 本に任せる。
    Background,
}

impl OursMode {
    pub const ALL: [OursMode; 4] = [
        OursMode::Off,
        OursMode::Small,
        OursMode::Inline,
        OursMode::Background,
    ];

    pub fn key(self) -> &'static str {
        match self {
            OursMode::Off => "off",
            OursMode::Small => "small",
            OursMode::Inline => "inline",
            OursMode::Background => "background",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OursMode::Off => "履歴なし",
            OursMode::Small => "履歴 1 MiB（圧縮なし）",
            OursMode::Inline => "履歴 16 MiB（同じスレッドで圧縮）",
            OursMode::Background => "履歴 16 MiB（別スレッドで圧縮）",
        }
    }

    pub fn config(self) -> HistoryConfig {
        match self {
            OursMode::Off => HistoryConfig::disabled(),
            OursMode::Small => HistoryConfig {
                budget_bytes: 1024 * 1024,
                max_pending: usize::MAX,
                cache_blocks: 1,
                ..HistoryConfig::default()
            },
            OursMode::Inline => HistoryConfig::default(),
            OursMode::Background => HistoryConfig {
                max_pending: 8,
                ..HistoryConfig::default()
            },
        }
    }
}

/// 別スレッドで圧縮したときの記録。
#[derive(Clone, Copy, Default, Debug)]
pub struct BackgroundInfo {
    /// 入力を流し終えた後、残りの圧縮が終わるまでの秒数。
    pub settle_secs: f64,
    /// 別のスレッドが圧縮したブロックの数と、そのうち、圧縮を始めたときに解析のスレッドと
    /// 同じコアにいた数。コアの構成が分からない環境では、どれも 0。
    ///
    /// 「同じコア」には、同じコアのもう 1 つの論理 CPU にいた場合と、同じ論理 CPU にいた場合の
    /// 両方を数える。後者だけの数が `same_cpu_jobs` である。
    ///
    /// 解析のスレッドの場所は、入力を 1 かたまり処理する前に調べた値である。入力を流し終えた後に
    /// 圧縮したブロックも数える。圧縮を始めた時点の場所を数えているだけで、2 つのスレッドが
    /// 同時に動いていた時間の割合ではない。
    pub jobs: u32,
    pub same_core_jobs: u32,
    pub same_cpu_jobs: u32,
}

impl BackgroundInfo {
    /// 状態の説明に足す文。
    pub fn note(&self) -> String {
        if self.jobs == 0 {
            return String::new();
        }
        format!(
            "、別スレッドの圧縮 {} 回のうち {} 回は解析と同じコア（うち {} 回は同じ論理 CPU）",
            self.jobs, self.same_core_jobs, self.same_cpu_jobs
        )
    }
}

/// hayatty-vt に入力を流し、かかった秒数と端末を返す。
pub fn run_ours(data: &[u8], cfg: HistoryConfig, cols: usize, rows: usize) -> (f64, Terminal) {
    let mut term = Terminal::new(cols, rows, cfg);
    let start = Instant::now();
    for chunk in data.chunks(CHUNK) {
        term.feed(chunk);
    }
    (start.elapsed().as_secs_f64(), term)
}

/// hayatty-vt に入力を流す。圧縮は別のスレッド 1 本で行う。
///
/// 解析するスレッドは、入力を 1 かたまり処理するたびに、圧縮待ちのブロックを渡し、
/// 圧縮の終わったものを受け取る。秒数は、入力を流し終えるまでの時間である。
pub fn run_ours_background(
    data: &[u8],
    cfg: HistoryConfig,
    cols: usize,
    rows: usize,
) -> (f64, Terminal, BackgroundInfo) {
    let (job_tx, job_rx) = mpsc::channel::<CompressJob>();
    let (done_tx, done_rx) = mpsc::channel::<Compressed>();
    // 解析のスレッドがいる論理 CPU の番号。圧縮のスレッドが、同じコアにいるかどうかを数えるのに使う。
    let main_cpu = Arc::new(AtomicU32::new(u32::MAX));
    let worker = {
        let main_cpu = Arc::clone(&main_cpu);
        std::thread::spawn(move || {
            crate::affinity::pin_worker();
            let (mut jobs, mut same_core_jobs, mut same_cpu_jobs) = (0u32, 0u32, 0u32);
            for job in job_rx {
                let main = main_cpu.load(Ordering::Relaxed);
                if let Some(cpu) = current_cpu()
                    && let Some(same) = same_core(cpu, main)
                {
                    jobs += 1;
                    same_core_jobs += u32::from(same);
                    same_cpu_jobs += u32::from(cpu == main);
                }
                if done_tx.send(job.run()).is_err() {
                    break;
                }
            }
            (jobs, same_core_jobs, same_cpu_jobs)
        })
    };

    let mut term = Terminal::new(cols, rows, cfg);
    let mut in_flight = 0usize;
    let start = Instant::now();
    for chunk in data.chunks(CHUNK) {
        main_cpu.store(current_cpu().unwrap_or(u32::MAX), Ordering::Relaxed);
        term.feed(chunk);
        while let Ok(done) = done_rx.try_recv() {
            term.history_mut().install_compressed(done);
            in_flight -= 1;
        }
        while in_flight < MAX_IN_FLIGHT {
            let Some(job) = term.history_mut().next_compress_job() else {
                break;
            };
            if job_tx.send(job).is_err() {
                break;
            }
            in_flight += 1;
        }
    }
    let secs = start.elapsed().as_secs_f64();

    // 残りの圧縮が終わるのを待つ。この時間は、解析の速さには含めない。
    let settle = Instant::now();
    loop {
        while in_flight < MAX_IN_FLIGHT {
            let Some(job) = term.history_mut().next_compress_job() else {
                break;
            };
            if job_tx.send(job).is_err() {
                break;
            }
            in_flight += 1;
        }
        if in_flight == 0 {
            break;
        }
        match done_rx.recv() {
            Ok(done) => {
                term.history_mut().install_compressed(done);
                in_flight -= 1;
            }
            Err(_) => break,
        }
    }
    let settle_secs = settle.elapsed().as_secs_f64();
    drop(job_tx);
    let (jobs, same_core_jobs, same_cpu_jobs) = worker.join().unwrap_or((0, 0, 0));
    let info = BackgroundInfo {
        settle_secs,
        jobs,
        same_core_jobs,
        same_cpu_jobs,
    };
    (secs, term, info)
}

pub type Alacritty = Term<VoidListener>;

/// alacritty_terminal の端末を作る。`history_lines` は、履歴の行数の上限。
pub fn new_alacritty(cols: usize, rows: usize, history_lines: usize) -> Alacritty {
    let size = TermSize::new(cols, rows);
    let config = Config {
        scrolling_history: history_lines,
        ..Config::default()
    };
    Term::new(config, &size, VoidListener)
}

/// alacritty_terminal に入力を流し、かかった秒数と端末を返す。
pub fn run_alacritty(
    data: &[u8],
    history_lines: usize,
    cols: usize,
    rows: usize,
) -> (f64, Alacritty) {
    let mut term = new_alacritty(cols, rows, history_lines);
    let mut parser: ansi::Processor = ansi::Processor::new();
    let start = Instant::now();
    for chunk in data.chunks(CHUNK) {
        parser.advance(&mut term, chunk);
    }
    (start.elapsed().as_secs_f64(), term)
}

/// alacritty_terminal に入力を流す（時間は測らない）。
pub fn feed_alacritty(term: &mut Alacritty, parser: &mut ansi::Processor, data: &[u8]) {
    for chunk in data.chunks(CHUNK) {
        parser.advance(term, chunk);
    }
}

/// alacritty_terminal の 1 行を、文字列と「次の行へ続く」印にして返す。
///
/// `line` は 0 が画面の先頭で、負の数が履歴である。行末の空白は取り除く。
pub fn alacritty_row(term: &Alacritty, line: i32) -> (String, bool) {
    let grid = term.grid();
    let cols = grid.columns();
    let row = &grid[Line(line)];
    let mut text = String::new();
    for c in 0..cols {
        let cell = &row[Column(c)];
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        text.push(cell.c);
        if let Some(zero_width) = cell.zerowidth() {
            text.extend(zero_width);
        }
    }
    let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    (text.trim_end().to_string(), wraps)
}

/// alacritty_terminal が持っている履歴の行数。
pub fn alacritty_history_rows(term: &Alacritty) -> usize {
    term.grid().history_size()
}

/// libghostty-vt（Ghostty の端末コア）。`ghostty` の機能を有効にしてビルドしたときだけ使える。
#[cfg(feature = "ghostty")]
pub mod ghostty {
    use std::time::Instant;

    use ghostty_vt::build_info;
    use ghostty_vt::terminal::{Options, Terminal};

    use super::CHUNK;

    /// スクロールバックの上限（バイト）。無しと、Ghostty の既定値。
    pub const SCROLLBACK_BYTES: [usize; 2] = [0, 10_000_000];

    /// libghostty-vt に入力を流し、かかった秒数と端末を返す。
    pub fn run(data: &[u8], max_scrollback: usize, cols: usize, rows: usize) -> (f64, Terminal) {
        let options = Options {
            cols: cols as u16,
            rows: rows as u16,
            max_scrollback,
        };
        let mut term = Terminal::new(options).expect("libghostty-vt の端末を作れない");
        let start = Instant::now();
        for chunk in data.chunks(CHUNK) {
            term.vt_write(chunk);
        }
        (start.elapsed().as_secs_f64(), term)
    }

    /// リンクしているライブラリの版と、ビルドの設定。
    pub fn describe() -> String {
        let mode = match build_info::optimize_mode() {
            Ok(mode) => format!("{mode:?}"),
            Err(_) => "不明".to_string(),
        };
        format!(
            "libghostty-vt {}（最適化 {}、SIMD {}）",
            build_info::version_string().unwrap_or("不明"),
            mode,
            match build_info::supports_simd() {
                Ok(true) => "あり",
                Ok(false) => "なし",
                Err(_) => "不明",
            }
        )
    }
}
