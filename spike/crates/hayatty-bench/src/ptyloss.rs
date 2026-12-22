//! 疑似コンソールを通した出力が、終わりぎわに欠けないかを確かめる。
//!
//! 子プロセスに、番号を付けた行を書かせて、すぐ終わらせる。届いたバイト列を hayatty-vt に流して、
//! 履歴と画面に全部の行が順に残っているかを見る。届いたバイト列の末尾を、そのまま比べることは
//! しない。疑似コンソールは、終わりぎわに自分の制御シーケンスを足し、その順は毎回変わる。
//!
//! 試すのは、次の場合である。
//!
//! - 最後の行に改行がある場合と、無い場合
//! - 行が、右端ちょうどで終わる場合、1 つ手前で終わる場合、1 つ先まである場合
//! - 全角文字が、右端に入り切らない場合と、ちょうど収まる場合
//! - 子プロセスが孫プロセスを起こして、先に終わる場合

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hayatty_pty::{
    Backend, ClosePath, EnvPlan, ReaderEvent, Session, SessionOptions, command_line, pinned_bundle,
};
use hayatty_vt::{HistoryConfig, Terminal};

use crate::census::{int, obj};
use crate::engines::{COLS, ROWS};
use crate::json::Json;
use crate::measure::{fmt_int, table};
use crate::paths;
use crate::ptystage::{Conn, lines_of};

/// 子プロセスが `lines` で書く行。
fn numbered_lines(count: usize, width: usize) -> Vec<String> {
    (1..=count)
        .map(|i| {
            let mut line = format!("L{i:06}:");
            for k in line.len()..width {
                line.push(char::from(b'a' + ((i + k) % 26) as u8));
            }
            line
        })
        .collect()
}

/// 子プロセスが `edge` で書く行。
fn edge_lines(cols: usize) -> Vec<String> {
    let fill = |label: &str, total: usize| -> String {
        let mut s = String::from(label);
        for k in s.len()..total {
            s.push(char::from(b'a' + (k % 26) as u8));
        }
        s
    };
    vec![
        fill("E1:", cols),
        fill("E2:", cols - 1),
        fill("E3:", cols + 1),
        format!("{}あ", fill("E4:", cols - 1)),
        format!("{}あ", fill("E5:", cols - 2)),
        "END".to_string(),
    ]
}

/// 試す場合。
struct Case {
    name: &'static str,
    label: &'static str,
    /// 子プロセスの引数（報告のファイルの後ろ）。
    args: Vec<String>,
    expected: Vec<String>,
}

fn cases(cols: usize, work: &Path) -> Vec<Case> {
    let s = |v: &[&str]| -> Vec<String> { v.iter().map(|x| (*x).to_string()).collect() };
    let second = work
        .join(format!("loss-grandchild-{}.txt", std::process::id()))
        .display()
        .to_string();
    vec![
        Case {
            name: "lines",
            label: "3,000 行。最後の行に改行あり",
            args: s(&["lines", "3000"]),
            expected: numbered_lines(3000, 40),
        },
        Case {
            name: "lines-nofinal",
            label: "3,000 行。最後の行に改行なし",
            args: s(&["lines", "3000", "nofinal"]),
            expected: numbered_lines(3000, 40),
        },
        Case {
            name: "width-edge",
            label: "右端ちょうどで終わる行を 300 行",
            args: vec![
                "lines".to_string(),
                "300".to_string(),
                format!("width={cols}"),
            ],
            expected: numbered_lines(300, cols),
        },
        Case {
            name: "width-edge-nofinal",
            label: "右端ちょうどで終わる行を 300 行。最後の行に改行なし",
            args: vec![
                "lines".to_string(),
                "300".to_string(),
                format!("width={cols}"),
                "nofinal".to_string(),
            ],
            expected: numbered_lines(300, cols),
        },
        Case {
            name: "width-before",
            label: "右端の 1 つ手前で終わる行を 300 行",
            args: vec![
                "lines".to_string(),
                "300".to_string(),
                format!("width={}", cols - 1),
            ],
            expected: numbered_lines(300, cols - 1),
        },
        Case {
            name: "width-past",
            label: "右端より 1 つ長い行を 300 行",
            args: vec![
                "lines".to_string(),
                "300".to_string(),
                format!("width={}", cols + 1),
            ],
            expected: numbered_lines(300, cols + 1),
        },
        Case {
            name: "edge",
            label: "右端の前後で終わる行と、右端の全角文字",
            args: vec!["edge".to_string(), cols.to_string()],
            expected: edge_lines(cols),
        },
        Case {
            name: "grandchild",
            label: "孫プロセスが 200 行を書く。子は 150 ms 待ってから終わる",
            args: vec![
                "grandchild".to_string(),
                "200".to_string(),
                "300".to_string(),
                second.clone(),
                "linger=150".to_string(),
            ],
            expected: numbered_lines(200, 40),
        },
        Case {
            name: "grandchild-now",
            label: "孫プロセスが 200 行を書く。子は待たずに終わる",
            args: vec![
                "grandchild".to_string(),
                "200".to_string(),
                "300".to_string(),
                second,
            ],
            expected: numbered_lines(200, 40),
        },
    ]
}

/// 1 回ぶんの結果。
struct Trial {
    /// 行ごとに比べて、全部が順に残っていたか。
    exact: bool,
    /// 空白と行の区切りを無視して、文字の並びが同じか。
    same_text: bool,
    /// 見つからなかった行の数。
    missing: usize,
    delivered_bytes: usize,
    exit_code: Option<u32>,
    close_path: ClosePath,
    /// 子プロセスが終わってから、出力が閉じるまで（ミリ秒）。
    eof_ms: f64,
}

fn run_once(
    backend: &Backend,
    child: &Path,
    report: &Path,
    case: &Case,
    cols: u16,
    rows: u16,
) -> Result<Trial, String> {
    let mut argv = vec![child.display().to_string(), report.display().to_string()];
    argv.extend(case.args.iter().cloned());
    let command = command_line(&argv);
    let env = EnvPlan::product();
    let mut options = SessionOptions::new(backend, &command, &env);
    options.track_host = true;
    options.cols = cols;
    options.rows = rows;
    let session = Session::start(&options).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match session.recv(Duration::from_millis(100)) {
            Some(ReaderEvent::Data { bytes: b, .. }) => bytes.extend_from_slice(&b),
            Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => break,
            None => {
                if Instant::now() > deadline {
                    break;
                }
            }
        }
    }
    let finished = session
        .finish_with(Duration::from_secs(10), Duration::from_secs(10))
        .map_err(|e| e.to_string())?;
    for (_, b) in &finished.tail {
        bytes.extend_from_slice(b);
    }
    let cfg = HistoryConfig {
        budget_bytes: 256 * 1024 * 1024,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(usize::from(cols), usize::from(rows), cfg);
    term.feed(&bytes);
    let got = lines_of(&mut term);
    // 期待する行が、この順に全部あるかを見る。間に別の行が挟まっていてもよい。
    let mut at = 0;
    let mut missing = 0;
    for want in &case.expected {
        match got[at..].iter().position(|l| l == want) {
            Some(i) => at += i + 1,
            None => missing += 1,
        }
    }
    let squash = |lines: &[String]| -> String {
        lines
            .iter()
            .flat_map(|l| l.chars())
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    let wanted_text = squash(&case.expected);
    let same_text = squash(&got).contains(&wanted_text);
    // OS が記録した子プロセスの終了時刻から、出力のパイプが閉じた時刻まで。
    let eof_ms = match (finished.child_exit_time, finished.eof_time) {
        (Some(exit), Some(eof)) => (eof as f64 - exit as f64) / 1e4,
        _ => f64::NAN,
    };
    Ok(Trial {
        exact: missing == 0,
        same_text,
        missing,
        delivered_bytes: bytes.len(),
        exit_code: finished.exit_code,
        close_path: finished.close_path,
        eof_ms,
    })
}

/// `pty-loss` コマンドの入口。
pub fn main(args: &[String]) -> Result<(), String> {
    let dirs = paths::locate()?;
    let mut repeat = 20usize;
    let mut json_path: Option<PathBuf> = None;
    let mut conpty_dir = dirs.root.join("target").join("conpty-pkg").join("x64");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repeat" => {
                repeat = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|&n: &usize| n > 0)
                    .ok_or("--repeat には 1 以上の数が要る")?;
            }
            "--json" => json_path = Some(PathBuf::from(it.next().ok_or("--json には場所が要る")?)),
            "--conpty-dir" => {
                conpty_dir = PathBuf::from(it.next().ok_or("--conpty-dir には場所が要る")?);
            }
            other => return Err(format!("知らない引数: {other}")),
        }
    }
    let work = dirs.root.join("target").join("pty-data");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or("実行ファイルの場所が分からない")?;
    let mut child = exe_dir.join("hayatty-ptychild.exe");
    if !child.is_file() {
        child = dirs
            .root
            .join("target")
            .join("release")
            .join("hayatty-ptychild.exe");
    }
    if !child.is_file() {
        return Err(format!(
            "試験用の子プロセスが無い。先に cargo build --release -p hayatty-pty を実行する: {}",
            child.display()
        ));
    }
    let mut backends = vec![(Conn::Inbox, Backend::Inbox)];
    if let Ok(files) = pinned_bundle(&conpty_dir) {
        backends.push((Conn::Bundled, Backend::Bundled(files)));
    }
    let (cols, rows) = (COLS as u16, ROWS as u16);
    let report = work.join(format!("loss-report-{}.txt", std::process::id()));

    println!("## 終わりぎわの出力が欠けないか\n");
    println!(
        "画面は {cols} 列 × {rows} 行。場合ごとに {repeat} 回ずつ試した。届いたバイト列を hayatty-vt に流し、履歴と画面に、書いた行が順に全部残っているかを見た。\n"
    );
    let mut rows_out = Vec::new();
    let mut json_items = Vec::new();
    for (conn, backend) in &backends {
        for case in cases(usize::from(cols), &work) {
            let mut exact = 0;
            let mut same_text = 0;
            let mut missing_total = 0;
            let mut missing_max = 0;
            let mut bytes: Vec<usize> = Vec::new();
            let mut eof: Vec<f64> = Vec::new();
            let mut released = 0;
            let mut codes: Vec<String> = Vec::new();
            for _ in 0..repeat {
                let t = run_once(backend, &child, &report, &case, cols, rows)?;
                exact += usize::from(t.exact);
                same_text += usize::from(t.same_text);
                missing_total += t.missing;
                missing_max = missing_max.max(t.missing);
                bytes.push(t.delivered_bytes);
                if t.eof_ms.is_finite() {
                    eof.push(t.eof_ms);
                }
                released += usize::from(t.close_path == ClosePath::ReleasedThenEof);
                let code = t.exit_code.map_or("?".to_string(), |c| format!("{c:#x}"));
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
            bytes.sort_unstable();
            eof.sort_by(f64::total_cmp);
            let eof_median = eof.get(eof.len() / 2).copied().unwrap_or(f64::NAN);
            rows_out.push(vec![
                conn.label().to_string(),
                case.label.to_string(),
                repeat.to_string(),
                exact.to_string(),
                same_text.to_string(),
                fmt_int(missing_total as u64),
                fmt_int(missing_max as u64),
                format!(
                    "{}〜{}",
                    fmt_int(*bytes.first().unwrap_or(&0) as u64),
                    fmt_int(*bytes.last().unwrap_or(&0) as u64)
                ),
                format!("{eof_median:.1}"),
                released.to_string(),
                codes.join(" "),
            ]);
            json_items.push(obj(vec![
                ("conn", Json::Str(conn.name().to_string())),
                ("case", Json::Str(case.name.to_string())),
                ("runs", int(repeat as u64)),
                ("exact", int(exact as u64)),
                ("same_text", int(same_text as u64)),
                ("missing_lines", int(missing_total as u64)),
                ("missing_lines_max", int(missing_max as u64)),
                ("released_then_eof", int(released as u64)),
                ("eof_ms_median", Json::Num(eof_median)),
            ]));
        }
    }
    let _ = std::fs::remove_file(&report);
    println!(
        "{}",
        table(
            &[
                "疑似コンソール",
                "場合",
                "回数",
                "行が全部残った回",
                "文字の並びが残った回",
                "欠けた行（合計）",
                "欠けた行（最大）",
                "届いたバイト数",
                "子の終了から出力が閉じるまで（ms、中央値）",
                "自分から閉じた回",
                "終了コード",
            ],
            &rows_out
        )
    );
    if let Some(path) = json_path {
        let json = obj(vec![
            ("repeat", int(repeat as u64)),
            ("results", Json::Arr(json_items)),
        ]);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&path, json.to_pretty()).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("JSON: {}", path.display());
    }
    Ok(())
}
