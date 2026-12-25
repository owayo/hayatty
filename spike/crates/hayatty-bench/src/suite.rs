//! 計測の本体。A（解析の速さ）、B（履歴のメモリ）、C（幅の変更）、D（追記の速さ）、
//! E（行を履歴へ移す処理の、対策の前後）。

use std::time::Instant;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::vte::ansi;
use hayatty_vt::{Convert, HistoryConfig, Terminal, ViewPos, ViewRows};

use crate::engines::{
    Alacritty, CHUNK, COLS, OursMode, ROWS, alacritty_history_rows, alacritty_row, feed_alacritty,
    new_alacritty, run_alacritty, run_ours, run_ours_background,
};
use crate::inputs::Kind;
use crate::measure::{LoadProbe, Stats, mb_per_s, stats, wait_until_quiet};

/// 計測の規模。
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// 入力 1 つの大きさ（下限）。
    pub input_bytes: usize,
    /// 捨てる回数と、数える回数。
    pub warmups: usize,
    pub runs: usize,
    /// 小さい規模で動作だけを確かめる。数字は報告に使わない。
    pub quick: bool,
    /// 測り始める前に、ほかのプロセスの負荷が収まるのを待つ秒数の上限。
    pub wait_quiet_secs: u64,
    /// 計測中のほかのプロセスの負荷がこれを超えたら、その計測をやり直す（0〜1）。
    pub max_other_load: f64,
    /// C と D で、1 つの計測をやり直す回数の上限。
    pub retries: usize,
    /// A で、負荷の小さい巡を集めるために、必要な回数の何倍まで実行するか。
    pub oversample: usize,
    /// A で、負荷の小さい巡を待ち続ける時間の上限（入力 1 つあたり、秒）。
    pub max_retry_secs: u64,
    /// A で、hayatty-vt が ASCII だけでない行を論理行へ直す方法。
    pub convert: Convert,
}

impl Options {
    pub fn full() -> Self {
        Options {
            input_bytes: 64 * 1024 * 1024,
            warmups: 1,
            runs: 7,
            quick: false,
            wait_quiet_secs: 5,
            max_other_load: 0.05,
            retries: 5,
            oversample: 4,
            max_retry_secs: 240,
            convert: Convert::default(),
        }
    }

    pub fn quick() -> Self {
        Options {
            input_bytes: 4 * 1024 * 1024,
            warmups: 1,
            runs: 3,
            quick: true,
            wait_quiet_secs: 0,
            max_other_load: 1.0,
            retries: 0,
            oversample: 1,
            max_retry_secs: 0,
            convert: Convert::default(),
        }
    }
}

/// 上限を気にせずに履歴をためるための、十分に大きい値。
const UNLIMITED: usize = usize::MAX / 4;

// ---------------------------------------------------------------------------
// 画面と履歴の照合
// ---------------------------------------------------------------------------

/// hayatty-vt と alacritty_terminal の結果を比べた記録。
#[derive(Clone, Debug, Default)]
pub struct Comparison {
    pub screen_rows: usize,
    pub screen_ok: bool,
    pub cursor_ok: bool,
    pub history_rows: usize,
    pub history_ok: bool,
    pub first_difference: Option<String>,
}

impl Comparison {
    pub fn all_ok(&self) -> bool {
        self.screen_ok && self.cursor_ok && self.history_ok
    }
}

/// 同じ入力を流した 2 つの端末の、画面と、履歴の直近 `max_history_rows` 行を比べる。
///
/// 比べるのは、行ごとの文字列（行末の空白は除く）、カーソルの位置、履歴の行の「次へ続く」印である。
/// hayatty-vt の履歴は論理行で持っているので、同じ幅で折り返してから比べる。
pub fn compare_with_alacritty(
    ours: &mut Terminal,
    alac: &Alacritty,
    max_history_rows: usize,
) -> Comparison {
    let mut c = Comparison {
        screen_ok: true,
        history_ok: true,
        ..Comparison::default()
    };
    let rows = ours.rows();
    let cols = ours.cols();
    c.screen_rows = rows;
    for r in 0..rows {
        let mine = ours.row_text(r);
        let (theirs, _) = alacritty_row(alac, r as i32);
        if mine.trim_end() != theirs {
            c.screen_ok = false;
            c.first_difference.get_or_insert_with(|| {
                format!("画面の {r} 行目: {:?} / {:?}", mine.trim_end(), theirs)
            });
        }
    }
    let point = alac.grid().cursor.point;
    c.cursor_ok = (point.line.0 as usize, point.column.0) == ours.cursor()
        && alac.grid().cursor.input_needs_wrap == ours.pending_wrap();
    if !c.cursor_ok {
        c.first_difference.get_or_insert_with(|| {
            format!(
                "カーソル: {:?} / ({}, {})",
                ours.cursor(),
                point.line.0,
                point.column.0
            )
        });
    }

    let want = alacritty_history_rows(alac).min(max_history_rows);
    let open_line = ours.history().open_line_id();
    let end = ours.history().end_pos();
    let mut out = ViewRows::new();
    ours.history_mut()
        .rows_backward(end, cols as u16, want, &mut out);
    let n = out.rows.len();
    c.history_rows = n;
    for (i, row) in out.rows.iter().enumerate() {
        let line = -((n - i) as i32);
        let (theirs, their_wrap) = alacritty_row(alac, line);
        let mine = out.row_text(i).trim_end();
        // 開いた行の最後の行は、画面へ続いている。
        let last_of_open = i + 1 == n && open_line == Some(row.line);
        let my_wrap = row.wraps || last_of_open;
        if mine != theirs || my_wrap != their_wrap {
            c.history_ok = false;
            c.first_difference.get_or_insert_with(|| {
                format!("履歴の {line} 行目: {mine:?} ({my_wrap}) / {theirs:?} ({their_wrap})")
            });
            break;
        }
    }
    c
}

// ---------------------------------------------------------------------------
// A. 解析の速さ
// ---------------------------------------------------------------------------

/// alacritty_terminal の履歴の行数の設定。0、既定値、本体の設定で選べる最大値。
pub const ALACRITTY_HISTORY: [usize; 3] = [0, 10_000, 100_000];

#[derive(Clone, Debug)]
pub struct AEntry {
    pub engine: &'static str,
    pub key: String,
    pub config: String,
    /// MB/s（1 MB = 1,000,000 バイト）。採った巡のぶん。
    pub mbps: Stats,
    /// 測った全部の巡の中での最大（MB/s）。
    pub best_mbps: f64,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct AResult {
    pub input: Kind,
    pub bytes: usize,
    pub entries: Vec<AEntry>,
    pub comparison: Comparison,
    /// libghostty-vt を加えたとき、カーソルの位置が hayatty-vt と一致したか。
    pub ghostty_cursor_ok: Option<bool>,
    /// 採った巡のうち、ほかのプロセスが使っていた CPU の割合が最も大きかった巡の値
    /// （全部の論理 CPU に対する割合）。
    pub other_load: Option<f64>,
    /// 測った巡の数。このうち、負荷の小さい順に `runs` 巡を採る。
    pub measured_rounds: usize,
}

/// 集めた標本。
pub(crate) struct Rounds {
    /// 構成ごとの秒数（採った回のぶん）。
    pub(crate) secs: Vec<Vec<f64>>,
    /// 構成ごとの、測った全部の回の中で最も短かった秒数。
    pub(crate) best_secs: Vec<f64>,
    pub(crate) other_load: Option<f64>,
    pub(crate) measured: usize,
}

/// 全部の構成を 1 巡ずつ実行して、時間を集める。
///
/// 1 巡の中で全部の構成を続けて実行するので、どの構成もほぼ同じ条件で測られる。1 巡ごとに、
/// その間にほかのプロセスが使っていた CPU の割合を測る。割合が上限以下の巡が必要な数だけ
/// 集まったら終わる。集まらないときは、決めた時間と回数まで続け、割合の小さい順に必要な数を採る。
pub(crate) fn collect_rounds(
    configs: usize,
    opt: &Options,
    mut run_one: impl FnMut(usize) -> f64,
) -> Rounds {
    for _ in 0..opt.warmups {
        for i in 0..configs {
            run_one(i);
        }
    }
    let started = Instant::now();
    // (構成ごとの秒数, その巡の負荷)
    let mut samples: Vec<(Vec<f64>, f64)> = Vec::new();
    loop {
        let quiet = samples
            .iter()
            .filter(|(_, load)| *load <= opt.max_other_load)
            .count();
        if quiet >= opt.runs {
            break;
        }
        let in_budget = started.elapsed().as_secs() < opt.max_retry_secs
            && samples.len() < opt.runs * opt.oversample.max(1);
        if samples.len() >= opt.runs && !in_budget {
            break;
        }
        if in_budget && opt.wait_quiet_secs > 0 {
            wait_until_quiet(opt.wait_quiet_secs, opt.max_other_load);
        }
        let probe = LoadProbe::start();
        let round: Vec<f64> = (0..configs).map(&mut run_one).collect();
        samples.push((round, probe.finish().unwrap_or(0.0)));
    }
    let measured = samples.len();
    let mut best_secs = vec![f64::INFINITY; configs];
    for (round, _) in &samples {
        for (best, &s) in best_secs.iter_mut().zip(round) {
            *best = best.min(s);
        }
    }
    // 負荷の小さい順に、必要な数だけ採る。同じ負荷なら、先に測った巡を採る。
    samples.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut secs = vec![Vec::new(); configs];
    let mut other_load: Option<f64> = None;
    for (round, load) in samples.into_iter().take(opt.runs) {
        for (i, s) in round.into_iter().enumerate() {
            secs[i].push(s);
        }
        other_load = Some(other_load.map_or(load, |l: f64| l.max(load)));
    }
    Rounds {
        secs,
        best_secs,
        other_load,
        measured,
    }
}

fn ours_note(term: &Terminal) -> String {
    let h = term.history();
    if !h.enabled() {
        return String::new();
    }
    let s = h.stats();
    format!(
        "残った論理行 {}、破棄 {} ブロック、解析側での圧縮 {} 回、確保 {:.1} MiB",
        h.line_count(),
        s.evicted_blocks,
        s.compressed_inline,
        h.total_bytes() as f64 / (1024.0 * 1024.0)
    )
}

/// 入力を流して、かかった秒数と、状態の説明を返す関数。
type RunFn = Box<dyn Fn(&[u8]) -> (f64, String)>;

/// 1 つの構成。
struct Runner {
    engine: &'static str,
    key: String,
    config: String,
    run: RunFn,
}

fn runners(convert: Convert) -> Vec<Runner> {
    let mut list = Vec::new();
    for mode in OursMode::ALL {
        let cfg = HistoryConfig {
            convert,
            ..mode.config()
        };
        list.push(Runner {
            engine: "hayatty-vt",
            key: format!("hayatty-{}", mode.key()),
            config: mode.label().to_string(),
            run: Box::new(move |data| {
                if mode == OursMode::Background {
                    let (secs, term, info) = run_ours_background(data, cfg, COLS, ROWS);
                    let note = format!(
                        "{}、残りの圧縮に {:.0} ms{}",
                        ours_note(&term),
                        info.settle_secs * 1e3,
                        info.note()
                    );
                    (secs, note)
                } else {
                    let (secs, term) = run_ours(data, cfg, COLS, ROWS);
                    (secs, ours_note(&term))
                }
            }),
        });
    }
    for lines in ALACRITTY_HISTORY {
        list.push(Runner {
            engine: "alacritty_terminal",
            key: format!("alacritty-{lines}"),
            config: format!("履歴 {lines} 行"),
            run: Box::new(move |data| {
                let (secs, term) = run_alacritty(data, lines, COLS, ROWS);
                (secs, format!("履歴 {} 行", alacritty_history_rows(&term)))
            }),
        });
    }
    #[cfg(feature = "ghostty")]
    list.extend(ghostty_runners());
    list
}

/// libghostty-vt の構成（スクロールバックなしと、Ghostty の既定値）。
#[cfg(feature = "ghostty")]
fn ghostty_runners() -> Vec<Runner> {
    crate::engines::ghostty::SCROLLBACK_BYTES
        .into_iter()
        .map(|bytes| Runner {
            engine: "libghostty-vt",
            key: format!("ghostty-{bytes}"),
            config: if bytes == 0 {
                "スクロールバックなし".to_string()
            } else {
                format!("スクロールバック {} MB", bytes / 1_000_000)
            },
            run: Box::new(move |data| {
                let (secs, term) = crate::engines::ghostty::run(data, bytes, COLS, ROWS);
                let rows = term.scrollback_rows().unwrap_or(0);
                (secs, format!("スクロールバック {rows} 行"))
            }),
        })
        .collect()
}

/// 1 つの入力を、全部の構成で流して速さを測る。
pub fn bench_a(kind: Kind, data: &[u8], opt: &Options) -> AResult {
    let runners = runners(opt.convert);
    let mut notes: Vec<String> = vec![String::new(); runners.len()];
    let rounds = collect_rounds(runners.len(), opt, |i| {
        let (secs, note) = (runners[i].run)(data);
        notes[i] = note;
        secs
    });
    let entries = runners
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mbps: Vec<f64> = rounds.secs[i]
                .iter()
                .map(|&secs| mb_per_s(data.len(), secs))
                .collect();
            AEntry {
                engine: r.engine,
                key: r.key.clone(),
                config: r.config.clone(),
                mbps: stats(&mbps),
                best_mbps: mb_per_s(data.len(), rounds.best_secs[i]),
                note: notes[i].clone(),
            }
        })
        .collect();

    // 同じ仕事をしていることを確かめる。画面と、履歴の直近の行を比べる。
    let inline = HistoryConfig {
        convert: opt.convert,
        ..OursMode::Inline.config()
    };
    let (_, mut ours) = run_ours(data, inline, COLS, ROWS);
    let (_, alac) = run_alacritty(data, 10_000, COLS, ROWS);
    let comparison = compare_with_alacritty(&mut ours, &alac, 10_000);

    #[cfg(feature = "ghostty")]
    let ghostty_cursor_ok = {
        let (_, term) = crate::engines::ghostty::run(data, 10_000_000, COLS, ROWS);
        let cursor = (
            usize::from(term.cursor_y().unwrap_or(u16::MAX)),
            usize::from(term.cursor_x().unwrap_or(u16::MAX)),
        );
        Some(cursor == ours.cursor())
    };
    #[cfg(not(feature = "ghostty"))]
    let ghostty_cursor_ok = None;

    AResult {
        input: kind,
        bytes: data.len(),
        entries,
        comparison,
        ghostty_cursor_ok,
        other_load: rounds.other_load,
        measured_rounds: rounds.measured,
    }
}

/// 履歴のブロックの入れ物を使い回す場合と、毎回確保し直す場合の速さ。
#[derive(Clone, Debug)]
pub struct SpareEntry {
    pub config: String,
    pub spare_blocks: usize,
    pub mbps: Stats,
}

/// ブロックの入れ物を使い回す効果を測る。設定の違いは `spare_blocks` だけである。
/// 返り値は、結果と、数えた巡のうち最も大きかったほかのプロセスの負荷。
pub fn bench_spare(data: &[u8], opt: &Options) -> (Vec<SpareEntry>, Option<f64>) {
    let mut cases = Vec::new();
    for mode in [OursMode::Small, OursMode::Inline] {
        for spare_blocks in [0usize, 2] {
            cases.push((mode, spare_blocks));
        }
    }
    let rounds = collect_rounds(cases.len(), opt, |i| {
        let (mode, spare_blocks) = cases[i];
        let cfg = HistoryConfig {
            spare_blocks,
            ..mode.config()
        };
        run_ours(data, cfg, COLS, ROWS).0
    });
    let entries = cases
        .iter()
        .enumerate()
        .map(|(i, &(mode, spare_blocks))| {
            let mbps: Vec<f64> = rounds.secs[i]
                .iter()
                .map(|&secs| mb_per_s(data.len(), secs))
                .collect();
            SpareEntry {
                config: mode.label().to_string(),
                spare_blocks,
                mbps: stats(&mbps),
            }
        })
        .collect();
    (entries, rounds.other_load)
}

// ---------------------------------------------------------------------------
// B. 履歴のメモリ
// ---------------------------------------------------------------------------

/// 履歴にある、閉じた論理行の数。
pub fn closed_lines(term: &Terminal) -> u64 {
    let h = term.history();
    h.line_count() - u64::from(h.open_line_id().is_some())
}

/// 履歴の閉じた論理行が `target` 行になるまで、入力を 1 行ずつ流す。入力が尽きたら先頭に戻る。
/// 返り値は、流したバイト数。
pub fn fill_lines(term: &mut Terminal, data: &[u8], target: u64) -> u64 {
    let mut fed = 0u64;
    if target == 0 || data.is_empty() {
        return fed;
    }
    loop {
        for line in data.split_inclusive(|&b| b == b'\n') {
            term.feed(line);
            fed += line.len() as u64;
            if closed_lines(term) >= target {
                return fed;
            }
        }
    }
}

/// `data` を先頭から繰り返して、ちょうど `bytes` バイトを流す。
pub fn feed_cycled(term: &mut Terminal, data: &[u8], mut bytes: u64) {
    while bytes > 0 {
        let take = (bytes.min(data.len() as u64)) as usize;
        for chunk in data[..take].chunks(CHUNK) {
            term.feed(chunk);
        }
        bytes -= take as u64;
    }
}

#[derive(Clone, Debug, Default)]
pub struct BCase {
    pub input: String,
    pub target_lines: u64,
    /// 履歴にある論理行と、それを 120 桁で表示したときの行数。
    pub logical_lines: u64,
    pub visual_rows: u64,
    /// 流した入力のバイト数と、履歴の文字列（UTF-8）の合計。
    pub fed_bytes: u64,
    pub text_bytes: u64,
    /// 圧縮しない場合の確保量。
    pub raw_total: usize,
    /// 書き終えたブロックを全部圧縮した場合の確保量と、そのうち圧縮したブロックを書いた塊の分。
    pub packed_total: usize,
    pub packed_blocks_bytes: usize,
    /// 圧縮したブロックの、圧縮後と圧縮前の長さ。塊の余りは含まない。
    pub packed_data_bytes: usize,
    pub packed_plain_bytes: usize,
    pub raw_blocks_bytes_before: usize,
    pub active_bytes: usize,
    /// 既定の方針（直近 2 ブロックは圧縮しない）での確保量。
    pub default_total: usize,
    pub blocks: usize,
    /// 固定幅のセル配列で持った場合（計算値）。
    pub cells8_bytes: u64,
    pub cells24_bytes: u64,
    /// プロセスのプライベートバイトの増分（子プロセスで測る）。
    pub private_ours: Option<u64>,
    pub private_alacritty: Option<u64>,
}

fn sum_text_bytes(term: &mut Terminal) -> u64 {
    let (first, next) = (term.history().first_id(), term.history().next_id());
    let mut total = 0u64;
    for id in first..next {
        total += term
            .history_mut()
            .with_line(id, |l| l.text.len() as u64)
            .unwrap_or(0);
    }
    total
}

/// 履歴が `target` 行になるまで入力を流し、確保量を数える。
pub fn bench_b(label: &str, data: &[u8], target: u64) -> BCase {
    // 1. 圧縮しない設定でためる。
    let raw_cfg = HistoryConfig {
        budget_bytes: UNLIMITED,
        keep_raw: 0,
        max_pending: usize::MAX,
        cache_blocks: 0,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(COLS, ROWS, raw_cfg);
    let fed = fill_lines(&mut term, data, target);
    let raw = term.history().memory();
    let logical_lines = term.history().line_count();
    let visual_rows = term.history().stats().pushed_rows;
    let text_bytes = sum_text_bytes(&mut term);

    // 2. 書き終えたブロックを全部圧縮する。使い回し用に取ってある入れ物は手放す。
    term.history_mut().compress_pending(0);
    term.history_mut().trim();
    let packed = term.history().memory();
    drop(term);

    // 3. 既定の方針。同じ入力を、圧縮しながらためる。
    let default_cfg = HistoryConfig {
        budget_bytes: UNLIMITED,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(COLS, ROWS, default_cfg);
    feed_cycled(&mut term, data, fed);
    // 出力が止まって落ち着いた状態にする。使い回し用の入れ物と、展開済みのブロックを手放す。
    term.history_mut().trim();
    let default_total = term.history().total_bytes();
    debug_assert_eq!(term.history().line_count(), logical_lines);

    BCase {
        input: label.to_string(),
        target_lines: target,
        logical_lines,
        visual_rows,
        fed_bytes: fed,
        text_bytes,
        raw_total: raw.total,
        packed_total: packed.total,
        packed_blocks_bytes: packed.packed,
        packed_data_bytes: packed.packed_data_bytes,
        packed_plain_bytes: packed.packed_plain_bytes,
        raw_blocks_bytes_before: raw.raw,
        active_bytes: packed.active,
        default_total,
        blocks: packed.packed_blocks,
        cells8_bytes: visual_rows * COLS as u64 * 8,
        cells24_bytes: visual_rows * COLS as u64 * 24,
        private_ours: None,
        private_alacritty: None,
    }
}

// ---------------------------------------------------------------------------
// C. 幅の変更
// ---------------------------------------------------------------------------

/// 表示行を取り出す時間。単位はマイクロ秒。
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewTiming {
    /// 展開済みのブロックを捨ててから読む（ブロックの展開を含む）。
    pub cold_us: Stats,
    /// 続けてもう一度読む（展開済みのブロックを使う）。
    pub warm_us: Stats,
}

#[derive(Clone, Debug, Default)]
pub struct CCase {
    pub target_lines: u64,
    /// 実際に持っている論理行と表示行、確保量、上限。
    pub retained_lines: u64,
    pub visual_rows: u64,
    pub history_bytes: usize,
    pub budget_bytes: usize,
    pub evicted_blocks: u64,
    /// 幅を 120 → 80、80 → 120 に変える時間。単位はマイクロ秒。
    pub narrow_us: Stats,
    pub widen_us: Stats,
    /// 幅 80 で、1 画面ぶん（40 行）を取り出す時間。
    pub bottom: ViewTiming,
    pub middle: ViewTiming,
    pub top: ViewTiming,
    /// 計測の間に、ほかのプロセスが使っていた CPU の割合。
    pub other_load: Option<f64>,
}

const RESIZE_ROUNDS: usize = 41;
const VIEW_SAMPLES: usize = 101;
const WARM_BATCH: usize = 16;

fn time_us(f: impl FnOnce()) -> f64 {
    let t = Instant::now();
    f();
    t.elapsed().as_secs_f64() * 1e6
}

fn time_view(
    term: &mut Terminal,
    width: u16,
    read: impl Fn(&mut Terminal, u16, &mut ViewRows),
) -> ViewTiming {
    let mut out = ViewRows::new();
    let mut cold = Vec::with_capacity(VIEW_SAMPLES);
    for _ in 0..VIEW_SAMPLES {
        term.history_mut().drop_cache();
        out.clear();
        cold.push(time_us(|| read(term, width, &mut out)));
        assert_eq!(out.rows.len(), ROWS, "1 画面ぶんの行が取れていない");
    }
    let mut warm = Vec::with_capacity(VIEW_SAMPLES);
    for _ in 0..VIEW_SAMPLES {
        // 1 回が短いので、まとめて測って割る。
        let t = time_us(|| {
            for _ in 0..WARM_BATCH {
                out.clear();
                read(term, width, &mut out);
            }
        });
        warm.push(t / WARM_BATCH as f64);
    }
    ViewTiming {
        cold_us: stats(&cold),
        warm_us: stats(&warm),
    }
}

/// 履歴が `target` 行の状態で、幅の変更と、表示行の取り出しにかかる時間を測る。
pub fn bench_c(data: &[u8], target: u64) -> CCase {
    // 100 万行は既定の上限を超えるので、上限を引き上げる。実際に持てた行数は結果に書く。
    let budget = 1usize << 30;
    let cfg = HistoryConfig {
        budget_bytes: budget,
        ..HistoryConfig::default()
    };
    let build = || {
        let mut term = Terminal::new(COLS, ROWS, cfg);
        if target == 0 {
            // 履歴は空のまま、画面だけを埋める。折り返す行は飛ばして、スクロールを起こさない。
            let mut rows = 0;
            for line in data.split_inclusive(|&b| b == b'\n') {
                if rows + 1 >= ROWS {
                    break;
                }
                if line.len() > COLS {
                    continue;
                }
                term.feed(line);
                rows += 1;
            }
        } else {
            fill_lines(&mut term, data, target);
        }
        term
    };

    let mut term = build();
    let retained_lines = term.history().line_count();
    let visual_rows = term.history().stats().pushed_rows;
    let history_bytes = term.history().total_bytes();
    let evicted_blocks = term.history().stats().evicted_blocks;

    // 幅の変更。毎回、画面を文字で埋め直してから測る（埋め直しは時間に入れない）。
    let probe = LoadProbe::start();
    let mut narrow = Vec::with_capacity(RESIZE_ROUNDS);
    let mut widen = Vec::with_capacity(RESIZE_ROUNDS);
    let mut refill = data.split_inclusive(|&b| b == b'\n').cycle().skip(1000);
    for _ in 0..RESIZE_ROUNDS {
        if target == 0 {
            term = build();
        } else {
            for line in refill.by_ref().take(ROWS + 20) {
                term.feed(line);
            }
        }
        narrow.push(time_us(|| term.resize(80, ROWS)));
        widen.push(time_us(|| term.resize(COLS, ROWS)));
    }

    let mut case = CCase {
        target_lines: target,
        retained_lines,
        visual_rows,
        history_bytes,
        budget_bytes: budget,
        evicted_blocks,
        narrow_us: stats(&narrow),
        widen_us: stats(&widen),
        ..CCase::default()
    };

    // 幅を変えた後の表示。履歴が 1 画面ぶんに満たないときは測らない。
    if target >= 1000 {
        term.resize(80, ROWS);
        let first = term.history().first_id();
        let next = term.history().next_id();
        let middle = ViewPos {
            line: first + (next - first) / 2,
            row: 0,
        };
        let top = ViewPos {
            line: first,
            row: 0,
        };
        case.bottom = time_view(&mut term, 80, |t, w, out| {
            let end = t.history().end_pos();
            t.history_mut().rows_backward(end, w, ROWS, out);
        });
        case.middle = time_view(&mut term, 80, |t, w, out| {
            t.history_mut().rows_forward(middle, w, ROWS, out);
        });
        case.top = time_view(&mut term, 80, |t, w, out| {
            t.history_mut().rows_forward(top, w, ROWS, out);
        });
    }
    case.other_load = probe.finish();
    case
}

/// alacritty_terminal の幅の変更の時間。単位はミリ秒。
#[derive(Clone, Copy, Debug, Default)]
pub struct AlacrittyResize {
    pub history_rows: usize,
    pub narrow_ms: Stats,
    pub widen_ms: Stats,
    pub other_load: Option<f64>,
}

/// 比較のために、alacritty_terminal の幅の変更の時間を測る。
///
/// alacritty_terminal は、幅が変わると履歴の全部の行を折り返し直す。
pub fn bench_c_alacritty(data: &[u8], history_lines: usize) -> AlacrittyResize {
    let mut term = new_alacritty(COLS, ROWS, history_lines);
    let mut parser: ansi::Processor = ansi::Processor::new();
    // 履歴が上限まで埋まるだけの量を流す。
    let need = (history_lines + ROWS) * 80;
    let mut fed = 0usize;
    while fed < need {
        let take = data.len().min(need - fed);
        feed_alacritty(&mut term, &mut parser, &data[..take]);
        fed += take;
    }
    let rows = alacritty_history_rows(&term);
    let probe = LoadProbe::start();
    let mut narrow = Vec::new();
    let mut widen = Vec::new();
    for _ in 0..5 {
        narrow.push(time_us(|| term.resize(TermSize::new(80, ROWS))) / 1e3);
        widen.push(time_us(|| term.resize(TermSize::new(COLS, ROWS))) / 1e3);
    }
    debug_assert_eq!(term.grid().columns(), COLS);
    AlacrittyResize {
        history_rows: rows,
        narrow_ms: stats(&narrow),
        widen_ms: stats(&widen),
        other_load: probe.finish(),
    }
}

// ---------------------------------------------------------------------------
// D. 追記の速さ
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct DCase {
    pub label: String,
    pub budget_bytes: usize,
    pub lines: u64,
    pub bytes: u64,
    pub total_secs: f64,
    /// 区間（全体の 10 分の 1）ごとの、1 行あたりのナノ秒。
    pub segment_ns_per_line: Vec<f64>,
    /// 区間ごとの、その時点までに捨てたブロックの数。
    pub segment_evicted: Vec<u64>,
    pub retained_lines: u64,
    pub evicted_blocks: u64,
    pub history_bytes: usize,
    /// 計測の間に、ほかのプロセスが使っていた CPU の割合。
    pub other_load: Option<f64>,
}

/// `lines` 行を足し、全体の 10 分の 1 ごとの時間を測る。履歴が上限に達して古いブロックを
/// 捨て始めても、1 行あたりの時間が伸びないことを確かめる。
pub fn bench_d(label: &str, data: &[u8], cfg: HistoryConfig, lines: u64) -> DCase {
    // 全体を 10 の区間に分ける。入力が足りなければ先頭に戻る。
    let segment = (lines / 10).max(1);
    let mut segments: Vec<Vec<u8>> = Vec::new();
    let mut current = Vec::new();
    let mut count = 0u64;
    'outer: loop {
        for line in data.split_inclusive(|&b| b == b'\n') {
            current.extend_from_slice(line);
            count += 1;
            if count.is_multiple_of(segment) {
                segments.push(std::mem::take(&mut current));
            }
            if count == lines {
                break 'outer;
            }
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }

    let mut term = Terminal::new(COLS, ROWS, cfg);
    let mut case = DCase {
        label: label.to_string(),
        budget_bytes: cfg.budget_bytes,
        lines,
        ..DCase::default()
    };
    let probe = LoadProbe::start();
    let start = Instant::now();
    for seg in &segments {
        let t = Instant::now();
        for chunk in seg.chunks(CHUNK) {
            term.feed(chunk);
        }
        let seg_lines = seg.iter().filter(|&&b| b == b'\n').count().max(1);
        case.segment_ns_per_line
            .push(t.elapsed().as_secs_f64() * 1e9 / seg_lines as f64);
        case.segment_evicted
            .push(term.history().stats().evicted_blocks);
        case.bytes += seg.len() as u64;
    }
    case.total_secs = start.elapsed().as_secs_f64();
    case.other_load = probe.finish();
    case.retained_lines = term.history().line_count();
    case.evicted_blocks = term.history().stats().evicted_blocks;
    case.history_bytes = term.history().total_bytes();
    case
}

// ---------------------------------------------------------------------------
// E. 行を履歴へ移す処理（対策の前後）
// ---------------------------------------------------------------------------

/// E の 1 つの構成の結果。
#[derive(Clone, Debug)]
pub struct EEntry {
    pub engine: &'static str,
    pub key: String,
    pub config: String,
    /// MB/s（1 MB = 1,000,000 バイト）。採った巡のぶん。
    pub mbps: Stats,
    /// 1 行あたりのナノ秒（採った巡の中央値）。
    pub ns_per_line: f64,
    /// ブロックを閉じる処理にかかった時間（最後の実行での、1 行あたりのナノ秒）。
    /// hayatty-vt の、同じスレッドだけで動く構成にだけある。
    pub seal_ns_per_line: Option<f64>,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct EResult {
    pub input: Kind,
    pub bytes: usize,
    pub lines: usize,
    pub entries: Vec<EEntry>,
    /// 1 セルずつ直した履歴と、まとめて直した履歴が、保存したバイト列まで一致したか。
    pub same_history: bool,
    /// 採った巡のうち、ほかのプロセスが使っていた CPU の割合が最も大きかった巡の値。
    pub other_load: Option<f64>,
    pub measured_rounds: usize,
}

/// E の構成。`convert` と `background` 以外は、A の同じ名前の構成と同じである。
struct ECase {
    key: &'static str,
    config: &'static str,
    mode: OursMode,
    convert: Convert,
}

const E_CASES: [ECase; 7] = [
    ECase {
        key: "off",
        config: "履歴なし",
        mode: OursMode::Off,
        convert: Convert::Bulk,
    },
    ECase {
        key: "small-index",
        config: "履歴 1 MiB（圧縮なし）、索引だけ（計測用）",
        mode: OursMode::Small,
        convert: Convert::ProbeIndexOnly,
    },
    ECase {
        key: "small-nospans",
        config: "履歴 1 MiB（圧縮なし）、1 セルずつ、区間なし（計測用）",
        mode: OursMode::Small,
        convert: Convert::ProbePerCellNoSpans,
    },
    ECase {
        key: "small-percell",
        config: "履歴 1 MiB（圧縮なし）、1 セルずつ（対策の前）",
        mode: OursMode::Small,
        convert: Convert::PerCell,
    },
    ECase {
        key: "small-bulk",
        config: "履歴 1 MiB（圧縮なし）、まとめて（対策の後）",
        mode: OursMode::Small,
        convert: Convert::Bulk,
    },
    ECase {
        key: "background-percell",
        config: "履歴 16 MiB（別スレッドで圧縮）、1 セルずつ（対策の前）",
        mode: OursMode::Background,
        convert: Convert::PerCell,
    },
    ECase {
        key: "background-bulk",
        config: "履歴 16 MiB（別スレッドで圧縮）、まとめて（対策の後）",
        mode: OursMode::Background,
        convert: Convert::Bulk,
    },
];

/// 1 つの入力を、行を履歴へ移す方法を変えた構成で流して、速さを比べる。
///
/// 全部の構成を同じ巡の中で続けて実行する。巡の選び方は A と同じである。
/// `ghostty` の機能を有効にしていれば、libghostty-vt も同じ巡に加える。
pub fn bench_e(kind: Kind, data: &[u8], opt: &Options) -> EResult {
    let lines = data.iter().filter(|&&b| b == b'\n').count().max(1);
    let mut runners: Vec<Runner> = Vec::new();
    for case in &E_CASES {
        let cfg = HistoryConfig {
            convert: case.convert,
            ..case.mode.config()
        };
        let background = case.mode == OursMode::Background;
        runners.push(Runner {
            engine: "hayatty-vt",
            key: case.key.to_string(),
            config: case.config.to_string(),
            run: Box::new(move |data| {
                if background {
                    let (secs, term, info) = run_ours_background(data, cfg, COLS, ROWS);
                    (secs, format!("{}{}", ours_note(&term), info.note()))
                } else {
                    let (secs, term) = run_ours(data, cfg, COLS, ROWS);
                    // ブロックを閉じる処理の時間を、説明の先頭に入れて返す。
                    let seal = term.history().stats().seal_nanos;
                    (secs, format!("seal_nanos={seal} {}", ours_note(&term)))
                }
            }),
        });
    }
    #[cfg(feature = "ghostty")]
    runners.extend(ghostty_runners());

    let mut notes: Vec<String> = vec![String::new(); runners.len()];
    let rounds = collect_rounds(runners.len(), opt, |i| {
        let (secs, note) = (runners[i].run)(data);
        notes[i] = note;
        secs
    });
    let entries = runners
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mbps: Vec<f64> = rounds.secs[i]
                .iter()
                .map(|&secs| mb_per_s(data.len(), secs))
                .collect();
            let ns: Vec<f64> = rounds.secs[i]
                .iter()
                .map(|&secs| secs * 1e9 / lines as f64)
                .collect();
            let (seal, note) = match notes[i].strip_prefix("seal_nanos=") {
                Some(rest) => {
                    let (num, tail) = rest.split_once(' ').unwrap_or((rest, ""));
                    let nanos: f64 = num.parse().unwrap_or(0.0);
                    (Some(nanos / lines as f64), tail.to_string())
                }
                None => (None, notes[i].clone()),
            };
            EEntry {
                engine: r.engine,
                key: r.key.clone(),
                config: r.config.clone(),
                mbps: stats(&mbps),
                ns_per_line: stats(&ns).median,
                seal_ns_per_line: seal,
                note,
            }
        })
        .collect();

    // 2 つの方法で、できる履歴が同じであることを確かめる。保存したバイト列と、画面を比べる。
    let build = |convert: Convert| {
        let cfg = HistoryConfig {
            convert,
            ..OursMode::Inline.config()
        };
        let (_, mut term) = run_ours(data, cfg, COLS, ROWS);
        let rows: Vec<String> = (0..term.rows()).map(|r| term.row_text(r)).collect();
        term.history_mut().drop_cache();
        (
            term.history().debug_checksum(),
            term.history().line_count(),
            // 行を直すときの作業用の領域は、まとめて直す方法だけが使うので、除いて比べる。
            term.history().total_bytes() - term.history().scratch_bytes(),
            rows,
        )
    };
    let same_history = build(Convert::PerCell) == build(Convert::Bulk);

    EResult {
        input: kind,
        bytes: data.len(),
        lines,
        entries,
        same_history,
        other_load: rounds.other_load,
        measured_rounds: rounds.measured,
    }
}

// ---------------------------------------------------------------------------
// E の補足。行を履歴へ渡す処理だけを繰り返す
// ---------------------------------------------------------------------------

/// 画面から写し取った 1 行。
struct CapturedRow {
    cells: Vec<hayatty_vt::Cell>,
    meta: hayatty_vt::RowMeta,
}

/// 行を履歴へ渡す処理だけを繰り返したときの、1 行あたりの時間。
#[derive(Clone, Debug)]
pub struct MicroResult {
    /// 表に書く名前と、JSON に書く名前。
    pub label: String,
    pub key: String,
    /// 写し取った行の数。
    pub rows: usize,
    /// 行を論理行へ直す方法ごとの、1 行あたりのナノ秒（繰り返した中での最小）。
    pub index_only_ns: f64,
    pub per_cell_ns: f64,
    pub bulk_ns: f64,
    /// まとめて直した行と、1 セルずつに任せた行の数（まとめて直す設定での 1 回ぶん）。
    pub bulk_rows: u64,
    pub fallback_rows: u64,
    /// 2 つの方法でできた履歴が同じか（保存したバイト列、論理行の数、作業用の領域を除いた確保量）。
    pub same_history: bool,
}

/// 入力の先頭を端末に流し、画面にできた行を写し取る。その行を、端末を通さずに履歴へ渡す処理だけを
/// 繰り返して、時間を測る。解析と画面の時間を含まないので、行を論理行へ直す処理の差が、そのまま出る。
///
/// 測る値は、繰り返した中での最小である。ほかのプロセスに邪魔されなかった回の値にあたる。
pub fn bench_micro(
    label: &str,
    key: &str,
    data: &[u8],
    max_rows: usize,
    passes: usize,
) -> MicroResult {
    // 1 行ずつ画面に出して、その行（折り返した行は全部の行）を写し取る。
    let mut term = Terminal::new(COLS, ROWS, HistoryConfig::disabled());
    let mut rows: Vec<CapturedRow> = Vec::new();
    for line in data.split_inclusive(|&b| b == b'\n') {
        if rows.len() >= max_rows {
            break;
        }
        term.feed(b"\x1b[2J\x1b[H");
        term.feed(line);
        let (cursor_row, _) = term.cursor();
        if cursor_row + 1 >= ROWS {
            // 画面に入り切らない行は、写し取れない。
            continue;
        }
        for r in 0..cursor_row {
            let meta = term.row_meta(r);
            if meta.flags & hayatty_vt::row_flag::HAS_EXTRA != 0 {
                continue;
            }
            rows.push(CapturedRow {
                cells: term.row_cells(r).to_vec(),
                meta,
            });
        }
    }

    // 3 つの方法を 1 回ずつ順に回す。時間による揺れが、どの方法にも同じようにかかる。
    let modes = [Convert::ProbeIndexOnly, Convert::PerCell, Convert::Bulk];
    let mut best = [f64::INFINITY; 3];
    let (mut bulk_rows, mut fallback_rows) = (0, 0);
    let passes = passes.max(1);
    for _ in 0..passes {
        for (slot, &convert) in modes.iter().enumerate() {
            let cfg = HistoryConfig {
                convert,
                ..OursMode::Small.config()
            };
            let mut history = hayatty_vt::History::new(cfg);
            let start = Instant::now();
            for row in &rows {
                history.push_row(&row.cells, row.meta, None, term.styles());
            }
            let secs = start.elapsed().as_secs_f64();
            best[slot] = best[slot].min(secs * 1e9 / rows.len().max(1) as f64);
            if convert == Convert::Bulk {
                let stats = history.stats();
                (bulk_rows, fallback_rows) = (stats.bulk_rows, stats.per_cell_rows);
            }
        }
    }
    // 2 つの方法でできた履歴を比べる。比べるための履歴は、時間を測った履歴とは別に、上限を外して作る。
    // まとめて直す方法は、スタイルの変わり目を受け取る作業用の領域を持つ。その大きさも確保量に
    // 数えるので、上限があると、古いブロックを捨てる時点が 2 つの方法でずれることがある。
    let summary = |convert: Convert| {
        let cfg = HistoryConfig {
            convert,
            budget_bytes: usize::MAX / 2,
            ..OursMode::Small.config()
        };
        let mut history = hayatty_vt::History::new(cfg);
        for row in &rows {
            history.push_row(&row.cells, row.meta, None, term.styles());
        }
        (
            history.debug_checksum(),
            history.line_count(),
            // 作業用の領域は、まとめて直す方法だけが使うので、除いて比べる。
            history.total_bytes() - history.scratch_bytes(),
        )
    };
    let same_history = summary(Convert::PerCell) == summary(Convert::Bulk);
    let [index_only_ns, per_cell_ns, bulk_ns] = best;
    MicroResult {
        label: label.to_string(),
        key: key.to_string(),
        rows: rows.len(),
        index_only_ns,
        per_cell_ns,
        bulk_ns,
        bulk_rows,
        fallback_rows,
        same_history,
    }
}

/// 行の種類ごとの計測に使う、文字の集まり。1 行は、この中から文字を選んで作る。
struct RowKind {
    label: &'static str,
    key: &'static str,
    /// 文字の集まり。同じものを何回も並べると、その文字が選ばれやすくなる。
    alphabets: &'static [&'static str],
    /// 1 行の文字数の中心。
    chars: usize,
}

const ASCII_CHARS: &str = "abcdefghijklmnopqrstuvwxyz 0123456789=:/-_.";
const KANA: &str = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをん、。";
const KANJI: &str = "日本語設定読込完了処理開始終了接続確認失敗成功再試行待機時間超過";
const CYRILLIC: &str = "абвгдежзийклмнопрстуфхцчшщъыьэюя ";
const BOX_DRAWING: &str = "─│┌┐└┘├┤┬┴┼";
const HALF_KANA: &str = "ｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄﾅﾆﾇﾈﾉ";
const EMOJI: &str = "😀😁😂🤣😃😄😅😆😉😊";
const ACCENTED: &str = "éèêàçùôîï";

const ROW_KINDS: [RowKind; 9] = [
    RowKind {
        label: "全角の日本語だけ",
        key: "wide",
        alphabets: &[KANA, KANJI],
        chars: 50,
    },
    RowKind {
        label: "日本語と ASCII が 1 文字ごとに不規則に入れ替わる",
        key: "wide-ascii",
        alphabets: &[KANA, KANJI, ASCII_CHARS, ASCII_CHARS],
        chars: 70,
    },
    RowKind {
        label: "日本語に、8 文字に 1 つの絵文字",
        key: "wide-emoji",
        alphabets: &[KANA, KANJI, KANA, KANJI, KANA, KANJI, KANA, EMOJI],
        chars: 50,
    },
    RowKind {
        label: "絵文字だけ（4 バイト、全角）",
        key: "emoji",
        alphabets: &[EMOJI],
        chars: 40,
    },
    RowKind {
        label: "キリル文字（2 バイト、幅 1）",
        key: "cyrillic",
        alphabets: &[CYRILLIC],
        chars: 80,
    },
    RowKind {
        label: "ASCII に、8 文字に 1 つのアクセント付きの文字",
        key: "ascii-accented",
        alphabets: &[
            ASCII_CHARS,
            ASCII_CHARS,
            ASCII_CHARS,
            ASCII_CHARS,
            ASCII_CHARS,
            ASCII_CHARS,
            ASCII_CHARS,
            ACCENTED,
        ],
        chars: 80,
    },
    RowKind {
        label: "罫線だけ（3 バイト、幅 1）",
        key: "box",
        alphabets: &[BOX_DRAWING],
        chars: 80,
    },
    RowKind {
        label: "ASCII と罫線が 1 文字ごとに不規則に入れ替わる",
        key: "ascii-box",
        alphabets: &[ASCII_CHARS, BOX_DRAWING],
        chars: 80,
    },
    RowKind {
        label: "半角カナだけ（3 バイト、幅 1）",
        key: "half-kana",
        alphabets: &[HALF_KANA],
        chars: 80,
    },
];

/// 色を変える間隔（文字数）。0 は、色を変えない。
pub const COLOR_EVERY: [usize; 4] = [0, 8, 3, 1];

/// 行の種類 1 つぶんの結果。`by_color[k]` は、色を `COLOR_EVERY[k]` 文字ごとに変えた行での値。
#[derive(Clone, Debug)]
pub struct RowKindResult {
    pub label: &'static str,
    pub key: &'static str,
    pub by_color: Vec<MicroResult>,
}

/// 行の種類 1 つの入力を作る。乱数の種は固定なので、毎回同じバイト列になる。
fn row_kind_input(kind: &RowKind, color_every: usize, lines: usize) -> Vec<u8> {
    const COLORS: [&str; 4] = [
        "\x1b[38;5;244m",
        "\x1b[1;32m",
        "\x1b[0m",
        "\x1b[38;2;152;195;121m",
    ];
    let mut rng = crate::inputs::Rng::new(0x524F_574B_494E_4453);
    let alphabets: Vec<Vec<char>> = kind.alphabets.iter().map(|a| a.chars().collect()).collect();
    let mut out = String::new();
    let mut color = 0usize;
    for _ in 0..lines {
        let n = kind.chars - 8 + rng.below(16);
        for i in 0..n {
            if color_every != 0 && i % color_every == 0 {
                out.push_str(COLORS[color % COLORS.len()]);
                color += 1;
            }
            let alphabet = &alphabets[rng.below(alphabets.len())];
            out.push(alphabet[rng.below(alphabet.len())]);
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// ASCII だけでない行を種類ごとに作り、行を履歴へ渡す処理の時間を、対策の前後で比べる。
///
/// 計測に使う 4 つの入力のうち、ASCII でない文字を含むのは日本語の入力だけである。そこに無い種類の
/// 行（幅 1 の ASCII でない文字、絵文字、色が細かく変わる行）で、対策の後の経路が遅くならないかを見る。
pub fn bench_row_kinds(max_rows: usize, passes: usize) -> Vec<RowKindResult> {
    ROW_KINDS
        .iter()
        .map(|kind| RowKindResult {
            label: kind.label,
            key: kind.key,
            by_color: COLOR_EVERY
                .iter()
                .map(|&every| {
                    let data = row_kind_input(kind, every, max_rows + max_rows / 2);
                    bench_micro(kind.label, kind.key, &data, max_rows, passes)
                })
                .collect(),
        })
        .collect()
}
