//! 記録を、待ち時間を入れずに流して、解析の速さを測る。
//!
//! 記録は小さいので、決めた量（既定 16 MiB）になるまで繰り返して流す。繰り返しの先頭では、画面の
//! 大きさを記録の先頭の大きさへ戻す。端末の状態は、前の繰り返しから引き継ぐ。エディタのような
//! 画面を書き換える出力を繰り返し流しても、意味のある画面にはならない。測っているのは、その
//! バイト列を解釈する手間である。
//!
//! 流し方は 2 つある。
//!
//! - 読み取りごと: 記録したときの 1 回の読み取りを、1 回の呼び出しで渡す。
//! - まとめて: 大きさの変更に当たるまでをつなげて、64 KiB ずつ渡す。

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi;
use hayatty_rec::format::{EventBody, Recording};
use hayatty_vt::history::{CompressJob, Compressed};
use hayatty_vt::{HistoryConfig, Terminal};

use crate::census::{collect_recordings, int, load, obj};
use crate::engines::{CHUNK, OursMode};
use crate::json::Json;
use crate::measure::{Stats, fmt_int, fmt_load, mb_per_s, raise_priority, stats, table};
use crate::suite::{Options, collect_rounds};

/// 流すものの 1 つ。
#[derive(Clone, Debug)]
pub enum Step {
    Output(Vec<u8>),
    Resize(usize, usize),
}

/// 記録から、流す順の一覧を作る。`coalesce` が真なら、出力をつなげて 64 KiB ずつに切る。
pub fn steps_of(rec: &Recording, coalesce: bool) -> Vec<Step> {
    let mut out = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let flush = |pending: &mut Vec<u8>, out: &mut Vec<Step>| {
        for chunk in pending.chunks(CHUNK) {
            out.push(Step::Output(chunk.to_vec()));
        }
        pending.clear();
    };
    for event in &rec.events {
        match &event.body {
            EventBody::Output(bytes) if coalesce => pending.extend_from_slice(bytes),
            EventBody::Output(bytes) => {
                if !bytes.is_empty() {
                    out.push(Step::Output(bytes.clone()));
                }
            }
            EventBody::Resize { cols, rows } => {
                flush(&mut pending, &mut out);
                out.push(Step::Resize(usize::from(*cols), usize::from(*rows)));
            }
            _ => {}
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// 測る相手。
trait Target {
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, cols: usize, rows: usize);
    /// 流し終えた後の後始末（残りの圧縮など）。時間には入れない。
    fn settle(&mut self) {}
}

struct Ours(Terminal);

impl Target for Ours {
    #[inline]
    fn feed(&mut self, bytes: &[u8]) {
        self.0.feed(bytes);
        // 応答は、呼び出し側が取り出して PTY へ書く。ここでは捨てる。
        if self.0.has_replies() {
            self.0.take_replies();
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.0.resize(cols, rows);
    }
}

/// 圧縮を別のスレッドに任せる hayatty-vt。
struct OursBackground {
    term: Terminal,
    job_tx: Option<mpsc::Sender<CompressJob>>,
    done_rx: mpsc::Receiver<Compressed>,
    in_flight: usize,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl OursBackground {
    fn new(cols: usize, rows: usize, cfg: HistoryConfig) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<CompressJob>();
        let (done_tx, done_rx) = mpsc::channel::<Compressed>();
        let worker = std::thread::spawn(move || {
            for job in job_rx {
                if done_tx.send(job.run()).is_err() {
                    break;
                }
            }
        });
        OursBackground {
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
}

impl Target for OursBackground {
    #[inline]
    fn feed(&mut self, bytes: &[u8]) {
        self.term.feed(bytes);
        if self.term.has_replies() {
            self.term.take_replies();
        }
        self.exchange();
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.term.resize(cols, rows);
    }

    fn settle(&mut self) {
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
}

impl Drop for OursBackground {
    fn drop(&mut self) {
        self.job_tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Alacritty {
    term: Term<VoidListener>,
    parser: ansi::Processor,
}

impl Target for Alacritty {
    #[inline]
    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.term.resize(TermSize::new(cols, rows));
    }
}

#[cfg(feature = "ghostty")]
struct Ghostty(ghostty_vt::terminal::Terminal);

#[cfg(feature = "ghostty")]
impl Target for Ghostty {
    #[inline]
    fn feed(&mut self, bytes: &[u8]) {
        self.0.vt_write(bytes);
        // 応答などの出来事は、呼び出し側が取り出す。ここでは捨てる。
        if self.0.has_events() {
            self.0.events().for_each(drop);
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        let _ = self.0.resize(cols as u16, rows as u16, 8, 16);
    }
}

/// 測る構成。
struct Runner {
    engine: &'static str,
    key: String,
    config: String,
    make: Box<dyn Fn(usize, usize) -> Box<dyn Target>>,
}

fn runners() -> Vec<Runner> {
    let mut list = Vec::new();
    for mode in OursMode::ALL {
        let background = mode == OursMode::Background;
        list.push(Runner {
            engine: "hayatty-vt",
            key: format!("hayatty-{}", mode.key()),
            config: mode.label().to_string(),
            make: Box::new(move |cols, rows| {
                if background {
                    Box::new(OursBackground::new(cols, rows, mode.config()))
                } else {
                    Box::new(Ours(Terminal::new(cols, rows, mode.config())))
                }
            }),
        });
    }
    for lines in crate::suite::ALACRITTY_HISTORY {
        list.push(Runner {
            engine: "alacritty_terminal",
            key: format!("alacritty-{lines}"),
            config: if lines == 0 {
                "履歴なし".to_string()
            } else {
                format!("履歴 {} 行", fmt_int(lines as u64))
            },
            make: Box::new(move |cols, rows| {
                let config = Config {
                    scrolling_history: lines,
                    ..Config::default()
                };
                Box::new(Alacritty {
                    term: Term::new(config, &TermSize::new(cols, rows), VoidListener),
                    parser: ansi::Processor::new(),
                })
            }),
        });
    }
    #[cfg(feature = "ghostty")]
    for bytes in crate::engines::ghostty::SCROLLBACK_BYTES {
        list.push(Runner {
            engine: "libghostty-vt",
            key: format!("ghostty-{bytes}"),
            config: if bytes == 0 {
                "スクロールバックなし".to_string()
            } else {
                format!("スクロールバック {} MB", bytes / 1_000_000)
            },
            make: Box::new(move |cols, rows| {
                let term = ghostty_vt::terminal::Terminal::new(ghostty_vt::terminal::Options {
                    cols: cols as u16,
                    rows: rows as u16,
                    max_scrollback: bytes,
                })
                .expect("libghostty-vt の端末を作れない");
                Box::new(Ghostty(term))
            }),
        });
    }
    list
}

/// 1 つの構成で、一覧を `loops` 回流す。返り値は秒数。
fn run_once(
    runner: &Runner,
    steps: &[Step],
    cols: usize,
    rows: usize,
    loops: usize,
    has_resize: bool,
) -> f64 {
    let mut target = (runner.make)(cols, rows);
    let start = Instant::now();
    for _ in 0..loops {
        if has_resize {
            target.resize(cols, rows);
        }
        for step in steps {
            match step {
                Step::Output(bytes) => target.feed(bytes),
                Step::Resize(c, r) => target.resize(*c, *r),
            }
        }
    }
    let secs = start.elapsed().as_secs_f64();
    target.settle();
    secs
}

/// 1 つの記録を、1 つの流し方で測った結果。
struct Entry {
    engine: &'static str,
    key: String,
    config: String,
    mbps: Stats,
    ns_per_byte: f64,
}

struct Measured {
    label: String,
    backend: String,
    /// 流し方。`read`（読み取りごと）か `joined`（まとめて）。
    feeding: &'static str,
    bytes: u64,
    calls: usize,
    loops: usize,
    entries: Vec<Entry>,
    other_load: Option<f64>,
    rounds: usize,
}

fn measure(rec: &Recording, coalesce: bool, target_bytes: u64, opt: &Options) -> Measured {
    let steps = steps_of(rec, coalesce);
    let bytes: u64 = steps
        .iter()
        .map(|s| match s {
            Step::Output(b) => b.len() as u64,
            Step::Resize(..) => 0,
        })
        .sum();
    let calls = steps
        .iter()
        .filter(|s| matches!(s, Step::Output(_)))
        .count();
    let has_resize = steps.iter().any(|s| matches!(s, Step::Resize(..)));
    let loops = (target_bytes.div_ceil(bytes.max(1)) as usize).max(1);
    let cols = usize::from(rec.header.cols());
    let rows = usize::from(rec.header.rows());
    let list = runners();
    let rounds = collect_rounds(list.len(), opt, |i| {
        run_once(&list[i], &steps, cols, rows, loops, has_resize)
    });
    let total = bytes as usize * loops;
    let entries = list
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mbps: Vec<f64> = rounds.secs[i].iter().map(|&s| mb_per_s(total, s)).collect();
            let st = stats(&mbps);
            Entry {
                engine: r.engine,
                key: r.key.clone(),
                config: r.config.clone(),
                mbps: st,
                ns_per_byte: if st.median > 0.0 {
                    1000.0 / st.median
                } else {
                    0.0
                },
            }
        })
        .collect();
    Measured {
        label: rec.header.get("label").unwrap_or("?").to_string(),
        backend: rec.header.get("backend").unwrap_or("?").to_string(),
        feeding: if coalesce { "joined" } else { "read" },
        bytes,
        calls,
        loops,
        entries,
        other_load: rounds.other_load,
        rounds: rounds.measured,
    }
}

fn feeding_label(feeding: &str) -> &'static str {
    if feeding == "read" {
        "読み取りごと"
    } else {
        "まとめて"
    }
}

/// `replay` コマンドの入口。
pub fn main(args: &[String]) -> Result<(), String> {
    let mut paths: Vec<String> = Vec::new();
    let mut json_path: Option<PathBuf> = None;
    let mut opt = Options::full();
    opt.max_other_load = 0.05;
    let mut target_bytes: u64 = 16 * 1024 * 1024;
    let mut high_priority = true;
    let mut feedings: Vec<bool> = vec![false, true];
    let mut it = args.iter();
    let number = |name: &str, v: Option<&String>| -> Result<u64, String> {
        v.and_then(|v| v.parse::<u64>().ok())
            .ok_or(format!("{name} には数が要る"))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json_path = Some(PathBuf::from(it.next().ok_or("--json には場所が要る")?)),
            "--runs" => opt.runs = number("--runs", it.next())?.max(1) as usize,
            "--target-mib" => target_bytes = number("--target-mib", it.next())? * 1024 * 1024,
            "--max-rounds" => {
                opt.oversample = (number("--max-rounds", it.next())? as usize)
                    .div_ceil(opt.runs)
                    .max(1);
            }
            "--max-secs" => opt.max_retry_secs = number("--max-secs", it.next())?,
            "--wait-quiet" => opt.wait_quiet_secs = number("--wait-quiet", it.next())?,
            "--max-load" => {
                opt.max_other_load = it
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                    .ok_or("--max-load には 0〜1 の数が要る")?;
            }
            "--priority" => match it.next().map(String::as_str) {
                Some("high") => high_priority = true,
                Some("normal") => high_priority = false,
                _ => return Err("--priority の値は high か normal".to_string()),
            },
            "--feeding" => match it.next().map(String::as_str) {
                Some("read") => feedings = vec![false],
                Some("joined") => feedings = vec![true],
                Some("both") => feedings = vec![false, true],
                _ => return Err("--feeding の値は read、joined、both のどれか".to_string()),
            },
            "--quick" => {
                opt = Options::quick();
                target_bytes = 1024 * 1024;
            }
            s if s.starts_with("--") => return Err(format!("知らないオプション: {s}")),
            s => paths.push(s.to_string()),
        }
    }
    if paths.is_empty() {
        paths.push(r"C:\temp\hayatty-recordings".to_string());
    }
    let files = collect_recordings(&paths)?;
    let raised = high_priority && raise_priority();

    println!("## 記録を流す速さ\n");
    println!(
        "1 つの記録を、{} MiB になるまで繰り返して流した。数える巡は {} で、ほかのプロセスの負荷が {:.0}% 以下の巡を採った。プロセスの優先度は{}。スレッドの置き場所は OS に任せた。\n",
        target_bytes / (1024 * 1024),
        opt.runs,
        opt.max_other_load * 100.0,
        if raised {
            "上げた（HIGH）"
        } else {
            "上げていない（NORMAL）"
        }
    );

    let mut all: Vec<Measured> = Vec::new();
    for path in &files {
        let rec = load(path)?;
        for &coalesce in &feedings {
            all.push(measure(&rec, coalesce, target_bytes, &opt));
        }
    }

    // 構成の並び。最初の結果から取る。
    let keys: Vec<(String, String)> = all.first().map_or(Vec::new(), |m| {
        m.entries
            .iter()
            .map(|e| (e.key.clone(), format!("{}<br>{}", e.engine, e.config)))
            .collect()
    });
    for feeding in ["read", "joined"] {
        let rows: Vec<Vec<String>> = all
            .iter()
            .filter(|m| m.feeding == feeding)
            .map(|m| {
                let mut row = vec![
                    m.label.clone(),
                    m.backend.clone(),
                    fmt_int(m.bytes),
                    fmt_int(m.calls as u64),
                    fmt_int(m.loops as u64),
                ];
                for e in &m.entries {
                    row.push(format!("{:.0}", e.mbps.median));
                }
                row.push(fmt_load(m.other_load));
                row
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        println!("### {}（MB/s、中央値）\n", feeding_label(feeding));
        let mut headers: Vec<&str> = vec!["記録", "接続", "バイト", "呼び出し", "繰り返し"];
        headers.extend(keys.iter().map(|(_, label)| label.as_str()));
        headers.push("ほかの負荷");
        println!("{}", table(&headers, &rows));
    }

    // 相手に対する比。hayatty-vt（履歴 16 MiB、同じスレッドで圧縮）を、ほかの構成で割る。
    let base_key = "hayatty-inline";
    for feeding in ["read", "joined"] {
        let list: Vec<&Measured> = all.iter().filter(|m| m.feeding == feeding).collect();
        if list.is_empty() {
            continue;
        }
        let mut rows = Vec::new();
        for (key, label) in &keys {
            if key == base_key {
                continue;
            }
            let mut ratios: Vec<f64> = list
                .iter()
                .filter_map(|m| {
                    let base = m.entries.iter().find(|e| e.key == base_key)?.mbps.median;
                    let other = m.entries.iter().find(|e| &e.key == key)?.mbps.median;
                    (other > 0.0).then_some(base / other)
                })
                .collect();
            ratios.sort_by(f64::total_cmp);
            if ratios.is_empty() {
                continue;
            }
            let st = stats(&ratios);
            rows.push(vec![
                label.replace("<br>", "、"),
                format!("{:.2}", st.median),
                format!("{:.2}", st.min),
                format!("{:.2}", st.max),
                ratios.iter().filter(|&&r| r >= 1.0).count().to_string(),
                ratios.len().to_string(),
            ]);
        }
        println!(
            "### hayatty-vt（履歴 16 MiB、同じスレッドで圧縮）の速さ ÷ ほかの構成の速さ（{}）\n",
            feeding_label(feeding)
        );
        println!(
            "{}",
            table(
                &[
                    "割る相手",
                    "中央値",
                    "最小",
                    "最大",
                    "1 以上だった記録",
                    "記録の数"
                ],
                &rows
            )
        );
    }

    if let Some(path) = json_path {
        let json = obj(vec![
            ("target_bytes", int(target_bytes)),
            ("runs", int(opt.runs as u64)),
            ("max_other_load", Json::Num(opt.max_other_load)),
            ("high_priority", Json::Bool(raised)),
            (
                "results",
                Json::Arr(
                    all.iter()
                        .map(|m| {
                            obj(vec![
                                ("label", Json::Str(m.label.clone())),
                                ("backend", Json::Str(m.backend.clone())),
                                ("feeding", Json::Str(m.feeding.to_string())),
                                ("bytes", int(m.bytes)),
                                ("calls", int(m.calls as u64)),
                                ("loops", int(m.loops as u64)),
                                ("other_load", m.other_load.map_or(Json::Null, Json::Num)),
                                ("rounds", int(m.rounds as u64)),
                                (
                                    "entries",
                                    Json::Arr(
                                        m.entries
                                            .iter()
                                            .map(|e| {
                                                obj(vec![
                                                    ("key", Json::Str(e.key.clone())),
                                                    ("engine", Json::Str(e.engine.to_string())),
                                                    ("config", Json::Str(e.config.clone())),
                                                    ("mbps", Json::Num(e.mbps.median)),
                                                    ("mbps_min", Json::Num(e.mbps.min)),
                                                    ("mbps_max", Json::Num(e.mbps.max)),
                                                    ("ns_per_byte", Json::Num(e.ns_per_byte)),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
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
