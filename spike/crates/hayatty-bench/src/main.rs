//! 計測の入口。`RESULTS.md` の先頭に、実行のしかたを書いてある。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use hayatty_bench::affinity::{PinMode, Pinned, pin_threads};
use hayatty_bench::engines::{COLS, ROWS, alacritty_history_rows, feed_alacritty, new_alacritty};
use hayatty_bench::inputs::{GEN_VERSION, Kind, shape_of};
use hayatty_bench::json::Json;
use hayatty_bench::measure::{
    Stats, fmt_bytes, fmt_int, fmt_load, private_bytes, raise_priority, table, wait_until_quiet,
};
use hayatty_bench::paths::{self, Dirs};
use hayatty_bench::suite::{
    AResult, AlacrittyResize, BCase, CCase, COLOR_EVERY, DCase, EResult, MicroResult, Options,
    RowKindResult, SpareEntry, ViewTiming, bench_a, bench_b, bench_c, bench_c_alacritty, bench_d,
    bench_e, bench_micro, bench_row_kinds, bench_spare, feed_cycled,
};
use hayatty_vt::{Convert, HistoryConfig, Terminal};

const USAGE: &str = "\
使い方: hayatty-bench [all|a|b|c|d|e|inputs] [オプション]

  all      A〜D を全部測る（既定）
  a        A. 解析の速さ
  b        B. 履歴のメモリ
  c        C. 幅の変更と、履歴の表示
  d        D. 追記の速さ
  e        E. 行を履歴へ移す処理の、対策の前後（all には含まない）
  e-micro  E の補足（行を履歴へ渡す処理だけを繰り返す計測）だけを測る
  inputs   入力を作るだけ

オプション:
  --quick              小さい規模で動作だけを確かめる（数字は報告に使わない）
  --runs N             A で数える回数（既定 7）
  --json PATH          結果を書く JSON の場所（既定 target/bench-data/results.json。e は results-e.json）
  --convert HOW        A で、ASCII だけでない行を論理行へ直す方法。bulk（既定、まとめて直す）か
                       per-cell（1 セルずつ直す。対策 1 を入れる前の方法）
  --only INPUT         A と E で、入力を 1 つに絞る（ascii、japanese、sgr、scroll）
  --pin-threads MODE   解析のスレッドと圧縮のスレッドを、決まった論理 CPU に固定する
                         apart（別々のコア）、same-core（同じコアの 2 つの論理 CPU）
                       指定しなければ、置き場所を OS に任せる
  --priority LEVEL     プロセスの優先度。high（既定。優先度を上げる）か normal（上げない）。
                       製品は優先度を上げないので、スレッドの置き場所を調べるときは normal でも測る
  --max-rounds N       A と E で、負荷の小さい巡を集めるために測る巡の数の上限（既定 28。入力 1 つあたり）
  --max-secs SECS      A と E で、負荷の小さい巡を待ち続ける秒数の上限（既定 240。入力 1 つあたり）
  --refresh-buildlog   ビルドログを取り直す
  --no-buildlog        ビルドログを使う計測を省く
  --no-probe           子プロセスでのプライベートバイトの計測を省く
  --wait-quiet SECS    測る前に、ほかのプロセスの負荷が 5% を下回るまで待つ秒数の上限（既定 5）
  --retries N          C と D で、計測中にほかのプロセスの負荷が 5% を超えたときにやり直す回数の上限（既定 5）
";

struct Cli {
    command: String,
    opt: Options,
    /// A と E で測る入力。指定が無ければ全部。
    only: Option<Kind>,
    /// 解析のスレッドと圧縮のスレッドを固定するときの、置き方。
    pin: Option<PinMode>,
    /// プロセスの優先度を上げるか。
    raise_priority: bool,
    json: Option<PathBuf>,
    refresh_buildlog: bool,
    use_buildlog: bool,
    probe: bool,
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut cli = Cli {
        command: "all".to_string(),
        opt: Options::full(),
        only: None,
        pin: None,
        raise_priority: true,
        json: None,
        refresh_buildlog: false,
        use_buildlog: true,
        probe: true,
    };
    let mut runs: Option<usize> = None;
    let mut wait_quiet: Option<u64> = None;
    let mut retries: Option<usize> = None;
    let mut convert: Option<Convert> = None;
    let mut max_rounds: Option<usize> = None;
    let mut max_secs: Option<u64> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--quick" => cli.opt = Options::quick(),
            "--runs" => {
                let v = it.next().ok_or("--runs には数が要る")?;
                runs = Some(
                    v.parse()
                        .map_err(|_| format!("--runs の値が数ではない: {v}"))?,
                );
            }
            "--json" => cli.json = Some(PathBuf::from(it.next().ok_or("--json には場所が要る")?)),
            "--retries" => {
                let v = it.next().ok_or("--retries には数が要る")?;
                retries = Some(
                    v.parse()
                        .map_err(|_| format!("--retries の値が数ではない: {v}"))?,
                );
            }
            "--convert" => {
                let v = it.next().ok_or("--convert には bulk か per-cell が要る")?;
                convert = Some(match v.as_str() {
                    "bulk" => Convert::Bulk,
                    "per-cell" => Convert::PerCell,
                    _ => return Err(format!("--convert の値は bulk か per-cell: {v}")),
                });
            }
            "--max-rounds" => {
                let v = it.next().ok_or("--max-rounds には数が要る")?;
                max_rounds = Some(
                    v.parse()
                        .map_err(|_| format!("--max-rounds の値が数ではない: {v}"))?,
                );
            }
            "--max-secs" => {
                let v = it.next().ok_or("--max-secs には秒数が要る")?;
                max_secs = Some(
                    v.parse()
                        .map_err(|_| format!("--max-secs の値が数ではない: {v}"))?,
                );
            }
            "--pin-threads" => {
                let v = it.next().ok_or("--pin-threads には置き方が要る")?;
                cli.pin = Some(match v.as_str() {
                    "apart" => PinMode::Apart,
                    "same-core" => PinMode::SameCore,
                    _ => return Err(format!("--pin-threads の値が正しくない: {v}")),
                });
            }
            "--priority" => {
                let v = it.next().ok_or("--priority には high か normal が要る")?;
                cli.raise_priority = match v.as_str() {
                    "high" => true,
                    "normal" => false,
                    _ => return Err(format!("--priority の値は high か normal: {v}")),
                };
            }
            "--only" => {
                let v = it.next().ok_or("--only には入力の名前が要る")?;
                cli.only = Some(
                    Kind::ALL
                        .into_iter()
                        .find(|k| k.name() == v.as_str())
                        .ok_or(format!(
                            "--only の値は ascii、japanese、sgr、scroll のどれか: {v}"
                        ))?,
                );
            }
            "--refresh-buildlog" => cli.refresh_buildlog = true,
            "--no-buildlog" => cli.use_buildlog = false,
            "--no-probe" => cli.probe = false,
            "--wait-quiet" => {
                let v = it.next().ok_or("--wait-quiet には秒数が要る")?;
                wait_quiet = Some(
                    v.parse()
                        .map_err(|_| format!("--wait-quiet の値が数ではない: {v}"))?,
                );
            }
            "-h" | "--help" => return Err(USAGE.to_string()),
            s if s.starts_with('-') => return Err(format!("知らないオプション: {s}\n\n{USAGE}")),
            s => cli.command = s.to_string(),
        }
    }
    if let Some(n) = runs {
        cli.opt.runs = n.max(1);
    }
    if let Some(n) = wait_quiet {
        cli.opt.wait_quiet_secs = n;
    }
    if let Some(n) = retries {
        cli.opt.retries = n;
    }
    if let Some(c) = convert {
        cli.opt.convert = c;
    }
    if let Some(n) = max_rounds {
        // 上限は「数える回数の何倍か」で持っている。切り上げて、指定した数を下回らないようにする。
        cli.opt.oversample = n.div_ceil(cli.opt.runs).max(1);
    }
    if let Some(n) = max_secs {
        cli.opt.max_retry_secs = n;
    }
    Ok(cli)
}

fn main() {
    let mut args = Vec::new();
    for a in std::env::args_os().skip(1) {
        match a.into_string() {
            Ok(s) => args.push(s),
            Err(_) => {
                eprintln!("引数を UTF-8 として読めない");
                std::process::exit(2);
            }
        }
    }
    // 子プロセスとして呼ばれた場合（プライベートバイトの計測）。
    if args.first().map(String::as_str) == Some("probe-mem") {
        if let Err(e) = probe_mem(&args[1..]) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    // 記録を使う解析と、疑似コンソールを通した計測。オプションは、それぞれが自分で読む。
    let extra: Option<Result<(), String>> = match args.first().map(String::as_str) {
        Some("load") => Some(print_load(&args[1..])),
        Some("census") => Some(hayatty_bench::census::main(&args[1..])),
        Some("diff") => Some(hayatty_bench::diffcheck::main(&args[1..])),
        Some("replay") => Some(hayatty_bench::replay::main(&args[1..])),
        #[cfg(windows)]
        Some("pty") => Some(hayatty_bench::ptystage::main(&args[1..])),
        #[cfg(windows)]
        Some("pty-loss") => Some(hayatty_bench::ptyloss::main(&args[1..])),
        _ => None,
    };
    if let Some(result) = extra {
        if let Err(e) = result {
            eprintln!("エラー: {e}");
            std::process::exit(1);
        }
        return;
    }
    let cli = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(&cli) {
        eprintln!("エラー: {e}");
        std::process::exit(1);
    }
}

/// ほかのプロセスが使っている CPU の割合（0〜1）を、決めた秒数だけ測って書く。
///
/// 計測を始めてよいかを、外のスクリプトが確かめるのに使う。
fn print_load(args: &[String]) -> Result<(), String> {
    let secs: f64 = match args.first() {
        Some(v) => v.parse().map_err(|_| format!("秒数が数でない: {v}"))?,
        None => 1.0,
    };
    let probe = hayatty_bench::measure::LoadProbe::start();
    std::thread::sleep(std::time::Duration::from_secs_f64(secs.clamp(0.1, 60.0)));
    match probe.finish() {
        Some(load) => {
            println!("{load:.4}");
            Ok(())
        }
        None => Err("負荷を読めない".to_string()),
    }
}

fn run(cli: &Cli) -> Result<(), String> {
    let dirs = paths::locate()?;
    let started = Instant::now();
    let high_priority = cli.raise_priority && raise_priority();
    // スレッドを固定する場合は、計測より前に行う。
    let pinned = match cli.pin {
        Some(mode) => {
            Some(pin_threads(mode).ok_or("--pin-threads: スレッドを固定できなかった".to_string())?)
        }
        None => None,
    };
    let mut json = Json::obj().set(
        "machine",
        print_header(&dirs, &cli.opt, high_priority, pinned.as_ref()),
    );

    let want = |name: &str| cli.command == "all" || cli.command == name;
    if !["all", "a", "b", "c", "d", "e", "e-micro", "inputs"].contains(&cli.command.as_str()) {
        return Err(format!("知らないコマンド: {}\n\n{USAGE}", cli.command));
    }

    // 入力を用意する。
    let mut inputs: Vec<(Kind, Vec<u8>)> = Vec::new();
    let mut rows = Vec::new();
    let mut input_json = Vec::new();
    for kind in Kind::ALL {
        let data = paths::load_input(&dirs, kind, cli.opt.input_bytes)?;
        let shape = shape_of(&data);
        rows.push(vec![
            kind.label().to_string(),
            fmt_bytes(shape.bytes as f64),
            fmt_int(shape.lines as u64),
            format!("{:.1}", shape.avg_line_bytes),
            format!("{:.1}%", shape.long_line_ratio * 100.0),
        ]);
        input_json.push(
            Json::obj()
                .set("name", kind.name())
                .set("bytes", shape.bytes)
                .set("lines", shape.lines)
                .set("avg_line_bytes", shape.avg_line_bytes)
                .set("long_line_ratio", shape.long_line_ratio),
        );
        inputs.push((kind, data));
    }
    println!("## 入力\n");
    println!(
        "{}",
        table(
            &[
                "入力",
                "大きさ",
                "行数",
                "1 行の平均バイト（行末を除く）",
                "120 桁を超える行"
            ],
            &rows
        )
    );
    println!(
        "色指定の多いログの「120 桁を超える行」は、エスケープシーケンスも幅に数えた目安である。\n"
    );
    json = json
        .set("inputs", input_json)
        .set("generator_version", GEN_VERSION as usize);
    if cli.command == "inputs" {
        return Ok(());
    }
    let ascii = &inputs
        .iter()
        .find(|(k, _)| *k == Kind::Ascii)
        .expect("ASCII の入力がある")
        .1;

    let selected = |kind: Kind| cli.only.is_none_or(|k| k == kind);
    if want("a") {
        let mut results = Vec::new();
        for (kind, data) in inputs.iter().filter(|(k, _)| selected(*k)) {
            eprintln!("[A] {} を計測中 ...", kind.label());
            let r = bench_a(*kind, data, &cli.opt);
            eprintln!(
                "[A] {}: {} 巡を測り、負荷の小さい {} 巡を採った（採った巡の負荷の最大 {}）",
                kind.label(),
                r.measured_rounds,
                cli.opt.runs.min(r.measured_rounds),
                fmt_load(r.other_load)
            );
            results.push(r);
        }
        json = json.set("a", print_a(&results, &cli.opt));
        eprintln!("[A] ブロックの入れ物を使い回す効果を計測中 ...");
        let (spare, spare_load) = bench_spare(ascii, &cli.opt);
        json = json.set("a_spare", print_spare(&spare, spare_load));
    }

    if want("b") {
        let mut sources: Vec<(String, String, Vec<u8>, PathBuf)> = Vec::new();
        for (kind, data) in &inputs {
            if *kind == Kind::Scroll {
                continue;
            }
            let path = dirs.data.join(format!(
                "{}-v{GEN_VERSION}-{}.bin",
                kind.name(),
                cli.opt.input_bytes
            ));
            sources.push((
                kind.name().to_string(),
                kind.label().to_string(),
                data.clone(),
                path,
            ));
        }
        if cli.use_buildlog {
            eprintln!("[B] ビルドログを用意中 ...");
            match paths::load_build_log(&dirs, cli.refresh_buildlog) {
                Ok(log) => {
                    let shape = shape_of(&log);
                    println!(
                        "ビルドログ: {}、{} 行、1 行の平均 {:.0} バイト。同じログを繰り返して流す。\n",
                        fmt_bytes(shape.bytes as f64),
                        fmt_int(shape.lines as u64),
                        shape.avg_line_bytes
                    );
                    json = json.set(
                        "build_log",
                        Json::obj()
                            .set("bytes", shape.bytes)
                            .set("lines", shape.lines)
                            .set("avg_line_bytes", shape.avg_line_bytes),
                    );
                    sources.push((
                        "buildlog".to_string(),
                        "ビルドログ（実物）".to_string(),
                        log,
                        paths::build_log_path(&dirs),
                    ));
                }
                Err(e) => println!("ビルドログを取り込めなかったので、この入力は省く: {e}\n"),
            }
        }
        let targets: &[u64] = if cli.opt.quick {
            &[2_000, 10_000]
        } else {
            &[10_000, 100_000]
        };
        let mut cases = Vec::new();
        for (_, label, data, path) in &sources {
            for &target in targets {
                eprintln!("[B] {label} {target} 行 ...");
                let mut case = bench_b(label, data, target);
                if cli.probe {
                    case.private_ours = probe(path, "hayatty", case.fed_bytes, 0);
                    case.private_alacritty =
                        probe(path, "alacritty", case.fed_bytes, case.visual_rows as usize);
                }
                cases.push(case);
            }
        }
        let empty = Terminal::new(COLS, ROWS, HistoryConfig::default());
        json = json.set("b", print_b(&cases)).set(
            "empty_terminal",
            Json::obj()
                .set("screen_bytes", empty.screen_allocated_bytes())
                .set("history_bytes", empty.history().total_bytes()),
        );
    }

    if want("c") {
        let targets: &[u64] = if cli.opt.quick {
            &[0, 2_000, 20_000]
        } else {
            &[0, 10_000, 100_000, 1_000_000]
        };
        let mut cases = Vec::new();
        for &target in targets {
            let what = format!("[C] 履歴 {target} 行");
            cases.push(measure_quietly(&what, &cli.opt, || {
                let c = bench_c(ascii, target);
                let load = c.other_load;
                (c, load)
            }));
        }
        let alac_targets: &[usize] = if cli.opt.quick {
            &[2_000]
        } else {
            &[10_000, 100_000]
        };
        let mut alac = Vec::new();
        for &lines in alac_targets {
            let what = format!("[C] alacritty_terminal 履歴 {lines} 行");
            alac.push(measure_quietly(&what, &cli.opt, || {
                let r = bench_c_alacritty(ascii, lines);
                (r, r.other_load)
            }));
        }
        json = json.set("c", print_c(&cases, &alac));
    }

    if want("d") {
        let lines: u64 = if cli.opt.quick { 100_000 } else { 1_000_000 };
        let scroll = &inputs
            .iter()
            .find(|(k, _)| *k == Kind::Scroll)
            .expect("入力がある")
            .1;
        let small = HistoryConfig::with_budget(1024 * 1024);
        let plans: [(&str, &[u8], HistoryConfig); 3] = [
            ("短い行（平均 2 文字）", scroll, HistoryConfig::default()),
            ("短い行（平均 2 文字）", scroll, small),
            (
                "ASCII のログ（平均 60 文字前後）",
                ascii,
                HistoryConfig::default(),
            ),
        ];
        let mut cases = Vec::new();
        for (label, data, cfg) in plans {
            let what = format!("[D] {label}、上限 {}", fmt_bytes(cfg.budget_bytes as f64));
            cases.push(measure_quietly(&what, &cli.opt, || {
                let c = bench_d(label, data, cfg, lines);
                let load = c.other_load;
                (c, load)
            }));
        }
        json = json.set("d", print_d(&cases));
    }

    // E は、対策の前後を比べるための計測で、all には含めない。`e-micro` は、E の補足だけを測る。
    if cli.command == "e" || cli.command == "e-micro" {
        // 補足。行を履歴へ渡す処理だけを繰り返す。短い時間で済むので、先に測る。
        let (max_rows, passes) = if cli.opt.quick {
            (500, 20)
        } else {
            (2000, 200)
        };
        let micro: Vec<MicroResult> = inputs
            .iter()
            .filter(|(k, _)| selected(*k))
            .map(|(kind, data)| bench_micro(kind.label(), kind.name(), data, max_rows, passes))
            .collect();
        json = json.set("e_micro", print_micro(&micro, passes));
        // 計測に使う入力に無い種類の行。入力を絞ったときは測らない。
        if cli.only.is_none() {
            let kinds = bench_row_kinds(max_rows, passes / 2);
            json = json.set("e_row_kinds", print_row_kinds(&kinds, passes / 2));
        }
    }
    if cli.command == "e" {
        let mut results = Vec::new();
        for (kind, data) in inputs.iter().filter(|(k, _)| selected(*k)) {
            eprintln!("[E] {} を計測中 ...", kind.label());
            let r = bench_e(*kind, data, &cli.opt);
            eprintln!(
                "[E] {}: {} 巡を測り、負荷の小さい {} 巡を採った（採った巡の負荷の最大 {}）",
                kind.label(),
                r.measured_rounds,
                cli.opt.runs.min(r.measured_rounds),
                fmt_load(r.other_load)
            );
            results.push(r);
        }
        json = json.set("e", print_e(&results, &cli.opt));
    }

    let elapsed = started.elapsed().as_secs_f64();
    println!("計測の所要時間: {elapsed:.0} 秒");
    json = json
        .set("elapsed_secs", elapsed)
        .set("quick", cli.opt.quick);

    let default_name = match cli.command.as_str() {
        "e" => "results-e.json",
        "e-micro" => "results-e-micro.json",
        _ => "results.json",
    };
    let path = cli
        .json
        .clone()
        .unwrap_or_else(|| dirs.data.join(default_name));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("{} を作れない: {e}", parent.display()))?;
    }
    std::fs::write(&path, json.to_pretty())
        .map_err(|e| format!("{} に書けない: {e}", path.display()))?;
    eprintln!("結果を {} に書いた", path.display());
    Ok(())
}

/// ほかの仕事に邪魔されていない結果が取れるまで、計測をやり直す。
///
/// 測る前に、ほかのプロセスの負荷が収まるのを待つ。計測中の負荷が上限を超えていたら、
/// 決めた回数までやり直し、負荷が最も小さかった回の結果を返す。採った回の負荷は、結果と一緒に表に書く。
fn measure_quietly<T>(
    what: &str,
    opt: &Options,
    mut measure: impl FnMut() -> (T, Option<f64>),
) -> T {
    let mut best: Option<(T, f64)> = None;
    for attempt in 0..=opt.retries {
        let (load, waited) = wait_until_quiet(opt.wait_quiet_secs, opt.max_other_load);
        if waited > 0 {
            eprintln!(
                "{what}: ほかのプロセスの負荷が収まるのを {waited} 秒待った（いまの負荷 {}）",
                fmt_load(load)
            );
        }
        eprintln!("{what} を計測中 ...");
        let (value, load) = measure();
        let load = load.unwrap_or(0.0);
        let quiet = load <= opt.max_other_load;
        if best.as_ref().is_none_or(|(_, b)| load < *b) {
            best = Some((value, load));
        }
        if quiet {
            break;
        }
        if attempt < opt.retries {
            eprintln!(
                "{what}: 計測中にほかのプロセスが CPU を {:.1}% 使っていた。測り直す（{} 回目）",
                load * 100.0,
                attempt + 1
            );
        }
    }
    best.expect("少なくとも 1 回は測っている").0
}

// ---------------------------------------------------------------------------
// 機械と条件
// ---------------------------------------------------------------------------

fn command_output(program: &str, args: &[&str], dir: &Path) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn cpu_name(dir: &Path) -> String {
    if cfg!(windows) {
        let key = r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0";
        if let Some(out) = command_output("reg", &["query", key, "/v", "ProcessorNameString"], dir)
            && let Some(line) = out.lines().find(|l| l.contains("ProcessorNameString"))
            && let Some(name) = line.split("REG_SZ").nth(1)
        {
            return name.trim().to_string();
        }
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "不明".to_string())
}

#[cfg(windows)]
fn total_memory_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: 構造体は整数だけでできているので、0 で埋めた値は正しい値である。
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: 大きさを正しく伝えた出力先を渡している。
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    (ok != 0).then_some(status.ullTotalPhys)
}

#[cfg(not(windows))]
fn total_memory_bytes() -> Option<u64> {
    None
}

fn print_header(dirs: &Dirs, opt: &Options, high_priority: bool, pinned: Option<&Pinned>) -> Json {
    let cpu = cpu_name(&dirs.root);
    let threads = std::thread::available_parallelism().map_or(0, usize::from);
    let memory = total_memory_bytes();
    let os = if cfg!(windows) {
        command_output("cmd", &["/c", "ver"], &dirs.root).unwrap_or_else(|| "Windows".to_string())
    } else {
        std::env::consts::OS.to_string()
    };
    let rustc =
        command_output("rustc", &["--version"], &dirs.root).unwrap_or_else(|| "不明".to_string());
    let profile = if cfg!(debug_assertions) {
        "debug（計測には使えない）"
    } else {
        "release"
    };

    println!("# hayatty-vt の計測結果\n");
    if opt.quick {
        println!("**小さい規模（--quick）で動かした結果である。数字は報告に使わない。**\n");
    }
    println!("## 機械と条件\n");
    let rows = vec![
        vec![
            "CPU".to_string(),
            format!("{cpu}（論理 {threads} スレッド）"),
        ],
        vec![
            "メモリ".to_string(),
            memory.map_or("不明".to_string(), |m| fmt_bytes(m as f64)),
        ],
        vec!["OS".to_string(), os.clone()],
        vec!["コンパイラ".to_string(), rustc.clone()],
        vec![
            "ビルド".to_string(),
            format!("{profile}（opt-level 3、thin LTO、codegen-units 1）"),
        ],
        vec!["画面".to_string(), format!("{COLS} 列 × {ROWS} 行")],
        vec![
            "入力の渡し方".to_string(),
            "64 KiB ずつ。1 スレッド（別スレッドで圧縮する構成だけ 2 スレッド）".to_string(),
        ],
        vec![
            "回数".to_string(),
            format!(
                "捨てる {} 回、数える {} 回。表の値は中央値",
                opt.warmups, opt.runs
            ),
        ],
        vec![
            "速さの単位".to_string(),
            "MB/s（1 MB = 1,000,000 バイト）".to_string(),
        ],
        vec![
            "スレッドの置き場所".to_string(),
            match pinned {
                Some(p) => format!(
                    "固定する。解析のスレッドは論理 CPU {}、圧縮のスレッドは論理 CPU {}（{}）",
                    p.main_cpu,
                    p.worker_cpu,
                    match p.mode {
                        PinMode::Apart => "別のコア",
                        PinMode::SameCore => "同じコア",
                    }
                ),
                None => "OS に任せる".to_string(),
            },
        ],
        vec![
            "行を論理行へ直す方法（A）".to_string(),
            match opt.convert {
                Convert::PerCell => "1 セルずつ（対策 1 を入れる前の方法）".to_string(),
                _ => "まとめて直す（既定）".to_string(),
            },
        ],
        vec![
            "ほかの仕事への備え".to_string(),
            format!(
                "プロセスの優先度を上げる（{}）。計測のたびに、その間にほかのプロセスが使っていた CPU の割合を測る。A は、全部の構成を 1 巡ずつ実行し、割合が {:.0}% 以下の巡を {} 巡集める。集まらないときは、入力 1 つにつき {} 秒、{} 巡まで続け、割合の小さい順に採る。C と D は、割合が上限を超えたらその計測をやり直す（{} 回まで。割合が最も小さかった回を採る）。採った計測での割合は表に書く",
                if high_priority { "有効" } else { "無効" },
                opt.max_other_load * 100.0,
                opt.runs,
                opt.max_retry_secs,
                opt.runs * opt.oversample,
                opt.retries
            ),
        ],
    ];
    println!("{}", table(&["項目", "内容"], &rows));
    #[cfg(feature = "ghostty")]
    println!(
        "比較に加えた libghostty-vt: {}\n",
        hayatty_bench::engines::ghostty::describe()
    );
    Json::obj()
        .set("cpu", cpu)
        .set("threads", threads)
        .set("memory_bytes", memory)
        .set("os", os)
        .set("rustc", rustc)
        .set("profile", profile)
        .set("cols", COLS)
        .set("rows", ROWS)
        .set("warmups", opt.warmups)
        .set("runs", opt.runs)
        .set("high_priority", high_priority)
        .set("wait_quiet_secs", opt.wait_quiet_secs)
        .set("max_other_load", opt.max_other_load)
        .set("retries", opt.retries)
        .set("oversample", opt.oversample)
        .set("max_retry_secs", opt.max_retry_secs)
        .set(
            "convert",
            match opt.convert {
                Convert::PerCell => "per-cell",
                _ => "bulk",
            },
        )
        .set("pin_threads", pinned.map_or("none", |p| p.mode.name()))
}

fn stats_json(s: &Stats) -> Json {
    Json::obj()
        .set("median", s.median)
        .set("min", s.min)
        .set("max", s.max)
        .set("n", s.n)
}

// ---------------------------------------------------------------------------
// A
// ---------------------------------------------------------------------------

fn print_a(results: &[AResult], opt: &Options) -> Json {
    println!("## A. 解析の速さ（MB/s）\n");
    println!(
        "中央値（最小〜最大）。{} 回ぶん。どの構成も、実行のたびに新しい端末を作って入力の全部を流す。\n",
        opt.runs
    );
    // 行が構成、列が入力の表にする。
    let mut headers = vec!["端末コア".to_string(), "構成".to_string()];
    headers.extend(results.iter().map(|r| r.input.label().to_string()));
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
    let mut rows = Vec::new();
    if let Some(first) = results.first() {
        for (i, e) in first.entries.iter().enumerate() {
            let mut row = vec![e.engine.to_string(), e.config.clone()];
            for r in results {
                let m = &r.entries[i].mbps;
                row.push(format!("{:.0}（{:.0}〜{:.0}）", m.median, m.min, m.max));
            }
            rows.push(row);
        }
    }
    println!("{}", table(&header_refs, &rows));

    // ほかの仕事に最も邪魔されなかった回の値として、測った全部の巡の中での最大も出す。
    let mut best_rows = Vec::new();
    if let Some(first) = results.first() {
        for (i, e) in first.entries.iter().enumerate() {
            let mut row = vec![e.engine.to_string(), e.config.clone()];
            for r in results {
                row.push(format!("{:.0}", r.entries[i].best_mbps));
            }
            best_rows.push(row);
        }
    }
    println!(
        "測った全部の巡の中での最大（MB/s）。ほかの仕事の影響が最も小さかった回の値にあたる。\n"
    );
    println!("{}", table(&header_refs, &best_rows));

    // 比を出す。履歴を持たない構成どうしと、履歴を持つ構成どうし。
    let has_ghostty = results
        .first()
        .is_some_and(|r| r.entries.iter().any(|e| e.engine == "libghostty-vt"));
    let mut ratio_headers = vec![
        "入力",
        "履歴なし ÷ alacritty 履歴 0 行",
        "16 MiB 同じスレッドで圧縮 ÷ alacritty 履歴 1 万行",
        "16 MiB 別スレッドで圧縮 ÷ alacritty 履歴 1 万行",
        "1 MiB 圧縮なし ÷ 履歴なし",
        "16 MiB 同じスレッドで圧縮 ÷ 履歴なし",
        "16 MiB 別スレッドで圧縮 ÷ 履歴なし",
    ];
    if has_ghostty {
        ratio_headers.extend([
            "履歴なし ÷ libghostty-vt スクロールバックなし",
            "16 MiB 同じスレッドで圧縮 ÷ libghostty-vt 10 MB",
            "16 MiB 別スレッドで圧縮 ÷ libghostty-vt 10 MB",
        ]);
    }
    let mut ratio_rows = Vec::new();
    for r in results {
        let get = |key: &str| {
            r.entries
                .iter()
                .find(|e| e.key == key)
                .map_or(f64::NAN, |e| e.mbps.median)
        };
        let mut row = vec![
            r.input.label().to_string(),
            format!("{:.2}", get("hayatty-off") / get("alacritty-0")),
            format!("{:.2}", get("hayatty-inline") / get("alacritty-10000")),
            format!("{:.2}", get("hayatty-background") / get("alacritty-10000")),
            format!("{:.2}", get("hayatty-small") / get("hayatty-off")),
            format!("{:.2}", get("hayatty-inline") / get("hayatty-off")),
            format!("{:.2}", get("hayatty-background") / get("hayatty-off")),
        ];
        if has_ghostty {
            row.push(format!("{:.2}", get("hayatty-off") / get("ghostty-0")));
            row.push(format!(
                "{:.2}",
                get("hayatty-inline") / get("ghostty-10000000")
            ));
            row.push(format!(
                "{:.2}",
                get("hayatty-background") / get("ghostty-10000000")
            ));
        }
        ratio_rows.push(row);
    }
    println!("速さの比（中央値どうし）。\n");
    println!("{}", table(&ratio_headers, &ratio_rows));

    println!("同じ入力を流した後の、画面と履歴の照合（hayatty-vt と alacritty_terminal）。\n");
    let mut check_rows = Vec::new();
    for r in results {
        let c = &r.comparison;
        check_rows.push(vec![
            r.input.label().to_string(),
            if c.screen_ok { "一致" } else { "不一致" }.to_string(),
            if c.cursor_ok { "一致" } else { "不一致" }.to_string(),
            format!(
                "{}（{} 行）",
                if c.history_ok { "一致" } else { "不一致" },
                fmt_int(c.history_rows as u64)
            ),
            match r.ghostty_cursor_ok {
                Some(true) => "一致".to_string(),
                Some(false) => "不一致".to_string(),
                None => "比べていない".to_string(),
            },
            fmt_load(r.other_load),
            r.measured_rounds.to_string(),
            c.first_difference.clone().unwrap_or_default(),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "入力",
                "画面の文字",
                "カーソル",
                "履歴の直近の行と折り返しの印",
                "libghostty-vt とのカーソルの照合",
                "採った巡での、ほかのプロセスの負荷の最大",
                "測った巡の数",
                "最初の違い"
            ],
            &check_rows
        )
    );

    println!("各構成の、最後の実行での状態。\n");
    let mut note_rows = Vec::new();
    for r in results {
        for e in r.entries.iter().filter(|e| !e.note.is_empty()) {
            note_rows.push(vec![
                r.input.label().to_string(),
                e.engine.to_string(),
                e.config.clone(),
                e.note.clone(),
            ]);
        }
    }
    println!(
        "{}",
        table(&["入力", "端末コア", "構成", "状態"], &note_rows)
    );

    Json::Arr(
        results
            .iter()
            .map(|r| {
                Json::obj()
                    .set("input", r.input.name())
                    .set("bytes", r.bytes)
                    .set(
                        "entries",
                        r.entries
                            .iter()
                            .map(|e| {
                                Json::obj()
                                    .set("key", e.key.as_str())
                                    .set("engine", e.engine)
                                    .set("config", e.config.as_str())
                                    .set("mb_per_s", stats_json(&e.mbps))
                                    .set("best_mb_per_s", e.best_mbps)
                                    .set("note", e.note.as_str())
                            })
                            .collect::<Vec<_>>(),
                    )
                    .set("screen_match", r.comparison.screen_ok)
                    .set("cursor_match", r.comparison.cursor_ok)
                    .set("history_match", r.comparison.history_ok)
                    .set("history_rows_compared", r.comparison.history_rows)
                    .set("ghostty_cursor_match", r.ghostty_cursor_ok)
                    .set("other_load", r.other_load)
                    .set("measured_rounds", r.measured_rounds)
            })
            .collect(),
    )
}

fn print_spare(entries: &[SpareEntry], load: Option<f64>) -> Json {
    println!(
        "履歴のブロックの入れ物を使い回す効果（ASCII のログ）。違いは、使い終えた入れ物を取っておく数だけである。採った巡での、ほかのプロセスの負荷の最大は {}。\n",
        fmt_load(load)
    );
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|e| {
            vec![
                e.config.clone(),
                if e.spare_blocks == 0 {
                    "毎回確保し直す（既定）".to_string()
                } else {
                    format!("{} 個まで使い回す", e.spare_blocks)
                },
                format!(
                    "{:.0}（{:.0}〜{:.0}）",
                    e.mbps.median, e.mbps.min, e.mbps.max
                ),
            ]
        })
        .collect();
    println!("{}", table(&["構成", "入れ物", "MB/s"], &rows));
    Json::Arr(
        entries
            .iter()
            .map(|e| {
                Json::obj()
                    .set("config", e.config.as_str())
                    .set("spare_blocks", e.spare_blocks)
                    .set("mb_per_s", stats_json(&e.mbps))
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// E
// ---------------------------------------------------------------------------

fn print_e(results: &[EResult], opt: &Options) -> Json {
    println!("## E. 行を履歴へ移す処理の、対策の前後（MB/s）\n");
    println!(
        "中央値（最小〜最大）。{} 巡ぶん。全部の構成を同じ巡の中で続けて実行する。巡の選び方は A と同じである。\n",
        opt.runs
    );
    let mut headers = vec!["端末コア".to_string(), "構成".to_string()];
    headers.extend(results.iter().map(|r| r.input.label().to_string()));
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
    let mut rows = Vec::new();
    if let Some(first) = results.first() {
        for (i, e) in first.entries.iter().enumerate() {
            let mut row = vec![e.engine.to_string(), e.config.clone()];
            for r in results {
                let m = &r.entries[i].mbps;
                row.push(format!("{:.0}（{:.0}〜{:.0}）", m.median, m.min, m.max));
            }
            rows.push(row);
        }
    }
    println!("{}", table(&header_refs, &rows));

    let get = |r: &EResult, key: &str| -> Option<(f64, f64, f64)> {
        r.entries.iter().find(|e| e.key == key).map(|e| {
            (
                e.mbps.median,
                e.ns_per_line,
                e.seal_ns_per_line.unwrap_or(0.0),
            )
        })
    };
    let has_ghostty = results
        .first()
        .is_some_and(|r| r.entries.iter().any(|e| e.engine == "libghostty-vt"));

    // 対策の前後の比。
    let mut ratio_headers = vec![
        "入力",
        "1 MiB 圧縮なし: 後 ÷ 前",
        "16 MiB 別スレッドで圧縮: 後 ÷ 前",
    ];
    if has_ghostty {
        ratio_headers.extend([
            "16 MiB 別スレッドで圧縮（前）÷ libghostty-vt 10 MB",
            "16 MiB 別スレッドで圧縮（後）÷ libghostty-vt 10 MB",
            "1 MiB 圧縮なし（後）÷ libghostty-vt 10 MB",
        ]);
    }
    let mut ratio_rows = Vec::new();
    for r in results {
        let m = |key: &str| get(r, key).map_or(f64::NAN, |v| v.0);
        let mut row = vec![
            r.input.label().to_string(),
            format!("{:.2}", m("small-bulk") / m("small-percell")),
            format!("{:.2}", m("background-bulk") / m("background-percell")),
        ];
        if has_ghostty {
            row.push(format!(
                "{:.2}",
                m("background-percell") / m("ghostty-10000000")
            ));
            row.push(format!(
                "{:.2}",
                m("background-bulk") / m("ghostty-10000000")
            ));
            row.push(format!("{:.2}", m("small-bulk") / m("ghostty-10000000")));
        }
        ratio_rows.push(row);
    }
    println!("速さの比（中央値どうし）。\n");
    println!("{}", table(&ratio_headers, &ratio_rows));

    // 1 行あたりの時間の内訳。構成の差から求める。
    println!(
        "1 行あたりの時間の内訳（ナノ秒）。履歴 1 MiB（圧縮なし）の構成の、中央値の差から求めた。\n"
    );
    let mut breakdown_rows = Vec::new();
    let mut breakdown_json = Vec::new();
    for r in results {
        let v = |key: &str| get(r, key).unwrap_or((f64::NAN, f64::NAN, 0.0));
        let (_, off, _) = v("off");
        let (_, index_t, index_seal) = v("small-index");
        let (_, nospans_t, nospans_seal) = v("small-nospans");
        let (_, percell_t, percell_seal) = v("small-percell");
        let (_, bulk_t, bulk_seal) = v("small-bulk");
        let base = index_t - index_seal;
        let index = base - off;
        let text_old = (nospans_t - nospans_seal) - base;
        let spans_old = percell_t - nospans_t;
        let convert_new = (bulk_t - bulk_seal) - base;
        breakdown_rows.push(vec![
            r.input.label().to_string(),
            format!("{off:.0}"),
            format!("{index:.0}"),
            format!("{percell_seal:.1}"),
            format!("{text_old:.0}"),
            format!("{spans_old:.0}"),
            format!("{percell_t:.0}"),
            format!("{convert_new:.0}"),
            format!("{bulk_seal:.1}"),
            format!("{bulk_t:.0}"),
        ]);
        breakdown_json.push(
            Json::obj()
                .set("input", r.input.name())
                .set("parser_and_screen", off)
                .set("index", index)
                .set("seal_old", percell_seal)
                .set("text_old", text_old)
                .set("spans_old", spans_old)
                .set("total_old", percell_t)
                .set("convert_new", convert_new)
                .set("seal_new", bulk_seal)
                .set("total_new", bulk_t),
        );
    }
    println!(
        "{}",
        table(
            &[
                "入力",
                "解析と画面",
                "行の索引",
                "ブロックを閉じる処理（前）",
                "文字列への変換（前）",
                "区間（前）",
                "合計（前）",
                "変換と区間（後）",
                "ブロックを閉じる処理（後）",
                "合計（後）"
            ],
            &breakdown_rows
        )
    );

    println!("計測の確認。\n");
    let mut check_rows = Vec::new();
    for r in results {
        check_rows.push(vec![
            r.input.label().to_string(),
            fmt_int(r.lines as u64),
            if r.same_history {
                "一致"
            } else {
                "不一致"
            }
            .to_string(),
            fmt_load(r.other_load),
            r.measured_rounds.to_string(),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "入力",
                "行数",
                "2 つの方法でできた履歴（保存したバイト列、確保量、画面）",
                "採った巡での、ほかのプロセスの負荷の最大",
                "測った巡の数"
            ],
            &check_rows
        )
    );

    println!("各構成の、最後の実行での状態。\n");
    let mut note_rows = Vec::new();
    for r in results {
        for e in r.entries.iter().filter(|e| !e.note.is_empty()) {
            note_rows.push(vec![
                r.input.label().to_string(),
                e.engine.to_string(),
                e.config.clone(),
                e.note.clone(),
            ]);
        }
    }
    println!(
        "{}",
        table(&["入力", "端末コア", "構成", "状態"], &note_rows)
    );

    Json::obj()
        .set(
            "inputs",
            results
                .iter()
                .map(|r| {
                    Json::obj()
                        .set("input", r.input.name())
                        .set("bytes", r.bytes)
                        .set("lines", r.lines)
                        .set(
                            "entries",
                            r.entries
                                .iter()
                                .map(|e| {
                                    Json::obj()
                                        .set("key", e.key.as_str())
                                        .set("engine", e.engine)
                                        .set("config", e.config.as_str())
                                        .set("mb_per_s", stats_json(&e.mbps))
                                        .set("ns_per_line", e.ns_per_line)
                                        .set("seal_ns_per_line", e.seal_ns_per_line)
                                        .set("note", e.note.as_str())
                                })
                                .collect::<Vec<_>>(),
                        )
                        .set("same_history", r.same_history)
                        .set("other_load", r.other_load)
                        .set("measured_rounds", r.measured_rounds)
                })
                .collect::<Vec<_>>(),
        )
        .set("breakdown", breakdown_json)
}

fn print_micro(results: &[MicroResult], passes: usize) -> Json {
    println!("## E の補足。行を履歴へ渡す処理だけを繰り返した時間（ナノ秒/行）\n");
    println!(
        "入力の先頭を端末に流して画面の行を写し取り、その行を履歴へ渡す処理だけを {passes} 回繰り返した。値は、繰り返した中での最小である。解析と画面の時間は含まない。\n"
    );
    let rows: Vec<Vec<String>> = results
        .iter()
        .map(|r| {
            vec![
                r.label.clone(),
                fmt_int(r.rows as u64),
                format!("{:.1}", r.index_only_ns),
                format!("{:.1}", r.per_cell_ns),
                format!("{:.1}", r.bulk_ns),
                format!("{:.1}", r.per_cell_ns - r.index_only_ns),
                format!("{:.1}", r.bulk_ns - r.index_only_ns),
                fmt_int(r.bulk_rows),
                fmt_int(r.fallback_rows),
                same_label(r.same_history).to_string(),
            ]
        })
        .collect();
    println!(
        "{}",
        table(
            &[
                "入力",
                "写し取った行",
                "索引だけ（計測用）",
                "1 セルずつ（前）",
                "まとめて（後）",
                "変換のぶん（前）",
                "変換のぶん（後）",
                "まとめて直した行",
                "1 セルずつに任せた行",
                "2 つの方法でできた履歴"
            ],
            &rows
        )
    );
    Json::Arr(
        results
            .iter()
            .map(|r| {
                Json::obj()
                    .set("input", r.key.as_str())
                    .set("rows", r.rows)
                    .set("index_only_ns", r.index_only_ns)
                    .set("per_cell_ns", r.per_cell_ns)
                    .set("bulk_ns", r.bulk_ns)
                    .set("bulk_rows", r.bulk_rows as usize)
                    .set("fallback_rows", r.fallback_rows as usize)
                    .set("same_history", r.same_history)
            })
            .collect(),
    )
}

fn same_label(same: bool) -> &'static str {
    if same { "一致" } else { "不一致" }
}

fn print_row_kinds(results: &[RowKindResult], passes: usize) -> Json {
    println!("## E の補足 2。行の種類ごとの、行を履歴へ渡す処理の時間（ナノ秒/行）\n");
    println!(
        "計測に使う入力に無い種類の行を、乱数で作って測った。測り方は上の表と同じで、繰り返しは {passes} 回である。値は「対策の前 → 対策の後（前 ÷ 後）」で、比が 1 より大きければ、対策の後のほうが速い。色は、書いてある文字数ごとに変えた。\n"
    );
    let cell = |r: &MicroResult| {
        format!(
            "{:.0} → {:.0}（{:.2}）",
            r.per_cell_ns,
            r.bulk_ns,
            r.per_cell_ns / r.bulk_ns
        )
    };
    let rows: Vec<Vec<String>> = results
        .iter()
        .map(|r| {
            let mut row = vec![r.label.to_string()];
            row.extend(r.by_color.iter().map(cell));
            row.push(fmt_int(r.by_color.iter().map(|m| m.fallback_rows).sum()));
            row.push(same_label(r.by_color.iter().all(|m| m.same_history)).to_string());
            row
        })
        .collect();
    let mut headers = vec!["行の種類".to_string()];
    headers.extend(COLOR_EVERY.iter().map(|&every| {
        if every == 0 {
            "色の変化なし".to_string()
        } else {
            format!("{every} 文字ごとに色を変える")
        }
    }));
    headers.push("1 セルずつに任せた行".to_string());
    headers.push("2 つの方法でできた履歴".to_string());
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    println!("{}", table(&headers, &rows));
    Json::Arr(
        results
            .iter()
            .map(|r| {
                Json::obj().set("kind", r.key).set(
                    "by_color",
                    Json::Arr(
                        r.by_color
                            .iter()
                            .zip(COLOR_EVERY)
                            .map(|(m, every)| {
                                Json::obj()
                                    .set("color_every", every)
                                    .set("rows", m.rows)
                                    .set("per_cell_ns", m.per_cell_ns)
                                    .set("bulk_ns", m.bulk_ns)
                                    .set("bulk_rows", m.bulk_rows as usize)
                                    .set("fallback_rows", m.fallback_rows as usize)
                                    .set("same_history", m.same_history)
                            })
                            .collect(),
                    ),
                )
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// B
// ---------------------------------------------------------------------------

/// 子プロセスで履歴をためて、プライベートバイトの増分を測る。
fn probe(path: &Path, engine: &str, bytes: u64, rows: usize) -> Option<u64> {
    let exe = std::env::current_exe().ok()?;
    let out = Command::new(exe)
        .arg("probe-mem")
        .arg(engine)
        .arg(path)
        .arg(bytes.to_string())
        .arg(rows.to_string())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| -> Option<u64> {
        text.split_whitespace()
            .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
    };
    Some(field("after")?.saturating_sub(field("baseline")?))
}

/// `probe-mem <engine> <入力の場所> <流すバイト数> <履歴の行数>`。
///
/// 入力を読み込んだ後のプライベートバイトを基準にして、履歴をためた後との差を出す。
fn probe_mem(args: &[String]) -> Result<(), String> {
    let [engine, path, bytes, rows] = args else {
        return Err("probe-mem の引数が足りない".to_string());
    };
    let bytes: u64 = bytes.parse().map_err(|_| "バイト数が数ではない")?;
    let rows: usize = rows.parse().map_err(|_| "行数が数ではない")?;
    let data = std::fs::read(path).map_err(|e| format!("{path} を読めない: {e}"))?;
    let baseline = private_bytes().ok_or("プライベートバイトを読めない")?;
    match engine.as_str() {
        "hayatty" => {
            // 既定の方針（直近 2 ブロックは圧縮しない）。上限だけを外す。
            let cfg = HistoryConfig {
                budget_bytes: usize::MAX / 4,
                ..HistoryConfig::default()
            };
            let mut term = Terminal::new(COLS, ROWS, cfg);
            feed_cycled(&mut term, &data, bytes);
            term.history_mut().trim();
            let after = private_bytes().ok_or("プライベートバイトを読めない")?;
            println!(
                "baseline={baseline} after={after} lines={}",
                term.history().line_count()
            );
        }
        "alacritty" => {
            let mut term = new_alacritty(COLS, ROWS, rows);
            let mut parser = alacritty_terminal::vte::ansi::Processor::new();
            let mut left = bytes;
            while left > 0 {
                let take = left.min(data.len() as u64) as usize;
                feed_alacritty(&mut term, &mut parser, &data[..take]);
                left -= take as u64;
            }
            let after = private_bytes().ok_or("プライベートバイトを読めない")?;
            println!(
                "baseline={baseline} after={after} lines={}",
                alacritty_history_rows(&term)
            );
        }
        other => return Err(format!("知らない種類: {other}")),
    }
    Ok(())
}

fn print_b(cases: &[BCase]) -> Json {
    println!("## B. 履歴のメモリ\n");
    let empty = Terminal::new(COLS, ROWS, HistoryConfig::default());
    println!(
        "何も出力していない端末（{COLS} 列 × {ROWS} 行）の確保量: 画面 {}、履歴 {}。\n",
        fmt_bytes(empty.screen_allocated_bytes() as f64),
        fmt_bytes(empty.history().total_bytes() as f64)
    );
    println!(
        "履歴のデータ構造が確保しているバイト数（バッファの容量）を数えたもの。画面のセル配列は含まない。\n"
    );
    let per = |bytes: usize, lines: u64| format!("{:.1}", bytes as f64 / lines.max(1) as f64);
    let mut rows = Vec::new();
    for c in cases {
        rows.push(vec![
            c.input.clone(),
            fmt_int(c.logical_lines),
            fmt_int(c.visual_rows),
            format!("{:.1}", c.text_bytes as f64 / c.logical_lines.max(1) as f64),
            fmt_bytes(c.raw_total as f64),
            per(c.raw_total, c.logical_lines),
            fmt_bytes(c.default_total as f64),
            per(c.default_total, c.logical_lines),
            fmt_bytes(c.packed_total as f64),
            per(c.packed_total, c.logical_lines),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "入力",
                "論理行",
                "表示行（120 桁）",
                "文字列 B/行",
                "圧縮なし",
                "B/行",
                "既定の方針（直近 2 ブロックは圧縮しない）",
                "B/行",
                "書き終えたブロックを全部圧縮",
                "B/行",
            ],
            &rows
        )
    );

    let mut rows = Vec::new();
    for c in cases {
        let lz4 = c.packed_data_bytes as f64 / c.packed_plain_bytes.max(1) as f64;
        let vs_raw = c.packed_data_bytes as f64 / c.raw_blocks_bytes_before.max(1) as f64;
        rows.push(vec![
            c.input.clone(),
            fmt_int(c.logical_lines),
            c.blocks.to_string(),
            fmt_bytes(c.raw_blocks_bytes_before as f64),
            fmt_bytes(c.packed_plain_bytes as f64),
            fmt_bytes(c.packed_data_bytes as f64),
            format!("{:.3}", lz4),
            format!("{:.3}", vs_raw),
            fmt_bytes(c.active_bytes as f64),
        ]);
    }
    println!("圧縮の内訳（書き終えたブロックのぶん）。\n");
    println!(
        "{}",
        table(
            &[
                "入力",
                "論理行",
                "ブロック数",
                "圧縮前（メモリ上の形）",
                "圧縮前（直列化した形）",
                "圧縮後",
                "圧縮後 ÷ 直列化した形",
                "圧縮後 ÷ メモリ上の形",
                "書き込み中のブロック",
            ],
            &rows
        )
    );

    let mut rows = Vec::new();
    for c in cases {
        let ratio = |bytes: u64| {
            format!(
                "{:.1}%",
                c.default_total as f64 / bytes.max(1) as f64 * 100.0
            )
        };
        rows.push(vec![
            c.input.clone(),
            fmt_int(c.logical_lines),
            fmt_bytes(c.cells8_bytes as f64),
            fmt_bytes(c.cells24_bytes as f64),
            fmt_bytes(c.default_total as f64),
            ratio(c.cells8_bytes),
            ratio(c.cells24_bytes),
            c.private_ours
                .map_or("未計測".to_string(), |b| fmt_bytes(b as f64)),
            c.private_alacritty
                .map_or("未計測".to_string(), |b| fmt_bytes(b as f64)),
        ]);
    }
    println!(
        "固定幅のセル配列との比較。セル配列の値は「表示行 × 120 列 × 1 セルの大きさ」の計算値である。\n"
    );
    println!(
        "{}",
        table(
            &[
                "入力",
                "論理行",
                "セル配列 8 B/セル（計算値）",
                "セル配列 24 B/セル（計算値）",
                "hayatty-vt（既定の方針）",
                "8 B/セルに対する割合",
                "24 B/セルに対する割合",
                "プライベートバイトの増分 hayatty-vt",
                "プライベートバイトの増分 alacritty_terminal",
            ],
            &rows
        )
    );
    println!(
        "プライベートバイトの増分は、子プロセスで同じ入力を流し、流す前後の差を取ったもの。画面のセル配列と、アロケータの管理分を含む。\n"
    );

    Json::Arr(
        cases
            .iter()
            .map(|c| {
                Json::obj()
                    .set("input", c.input.as_str())
                    .set("target_lines", c.target_lines)
                    .set("logical_lines", c.logical_lines)
                    .set("visual_rows", c.visual_rows)
                    .set("fed_bytes", c.fed_bytes)
                    .set("text_bytes", c.text_bytes)
                    .set("raw_total", c.raw_total)
                    .set("default_total", c.default_total)
                    .set("packed_total", c.packed_total)
                    .set("packed_blocks_bytes", c.packed_blocks_bytes)
                    .set("packed_data_bytes", c.packed_data_bytes)
                    .set("packed_plain_bytes", c.packed_plain_bytes)
                    .set("raw_blocks_bytes", c.raw_blocks_bytes_before)
                    .set("active_bytes", c.active_bytes)
                    .set("blocks", c.blocks)
                    .set("cells8_bytes", c.cells8_bytes)
                    .set("cells24_bytes", c.cells24_bytes)
                    .set("private_bytes_hayatty", c.private_ours)
                    .set("private_bytes_alacritty", c.private_alacritty)
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// C
// ---------------------------------------------------------------------------

fn print_c(cases: &[CCase], alac: &[AlacrittyResize]) -> Json {
    println!("## C. 幅の変更と、履歴の表示\n");
    println!("幅の変更（120 → 80 → 120）にかかる時間。中央値（最小〜最大）、マイクロ秒。\n");
    let us = |s: &Stats| format!("{:.1}（{:.1}〜{:.1}）", s.median, s.min, s.max);
    let mut rows = Vec::new();
    for c in cases {
        rows.push(vec![
            fmt_int(c.target_lines),
            fmt_int(c.retained_lines),
            fmt_int(c.visual_rows),
            fmt_bytes(c.history_bytes as f64),
            us(&c.narrow_us),
            us(&c.widen_us),
            fmt_load(c.other_load),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "履歴の論理行（狙い）",
                "実際に持っている論理行",
                "表示行（120 桁）",
                "履歴の確保量",
                "120 → 80（µs）",
                "80 → 120（µs）",
                "計測中のほかのプロセスの負荷",
            ],
            &rows
        )
    );

    println!(
        "幅を 80 にした後、1 画面ぶん（40 行）の表示行を取り出す時間。中央値（最小〜最大）、マイクロ秒。\n"
    );
    let view = |v: &ViewTiming| vec![us(&v.cold_us), us(&v.warm_us)];
    let mut rows = Vec::new();
    for c in cases.iter().filter(|c| c.bottom.cold_us.n > 0) {
        let mut row = vec![fmt_int(c.retained_lines)];
        row.extend(view(&c.bottom));
        row.extend(view(&c.middle));
        row.extend(view(&c.top));
        rows.push(row);
    }
    println!(
        "{}",
        table(
            &[
                "履歴の論理行",
                "末尾（展開から）",
                "末尾（展開済み）",
                "中央（展開から）",
                "中央（展開済み）",
                "先頭（展開から）",
                "先頭（展開済み）",
            ],
            &rows
        )
    );
    println!(
        "「展開から」は、展開済みのブロックを捨ててから読んだ時間（LZ4 の展開を含む）。「展開済み」は、続けてもう一度読んだ時間。\n"
    );

    println!("参考: alacritty_terminal の幅の変更。中央値（最小〜最大）、ミリ秒。\n");
    let ms = |s: &Stats| format!("{:.2}（{:.2}〜{:.2}）", s.median, s.min, s.max);
    let rows: Vec<Vec<String>> = alac
        .iter()
        .map(|a| {
            vec![
                fmt_int(a.history_rows as u64),
                ms(&a.narrow_ms),
                ms(&a.widen_ms),
                fmt_load(a.other_load),
            ]
        })
        .collect();
    println!(
        "{}",
        table(
            &[
                "履歴の行",
                "120 → 80（ms）",
                "80 → 120（ms）",
                "計測中のほかのプロセスの負荷"
            ],
            &rows
        )
    );

    let view_json = |v: &ViewTiming| {
        Json::obj()
            .set("cold_us", stats_json(&v.cold_us))
            .set("warm_us", stats_json(&v.warm_us))
    };
    Json::obj()
        .set(
            "hayatty",
            cases
                .iter()
                .map(|c| {
                    Json::obj()
                        .set("target_lines", c.target_lines)
                        .set("retained_lines", c.retained_lines)
                        .set("visual_rows", c.visual_rows)
                        .set("history_bytes", c.history_bytes)
                        .set("budget_bytes", c.budget_bytes)
                        .set("evicted_blocks", c.evicted_blocks)
                        .set("narrow_us", stats_json(&c.narrow_us))
                        .set("widen_us", stats_json(&c.widen_us))
                        .set("view_bottom", view_json(&c.bottom))
                        .set("view_middle", view_json(&c.middle))
                        .set("view_top", view_json(&c.top))
                        .set("other_load", c.other_load)
                })
                .collect::<Vec<_>>(),
        )
        .set(
            "alacritty",
            alac.iter()
                .map(|a| {
                    Json::obj()
                        .set("history_rows", a.history_rows)
                        .set("narrow_ms", stats_json(&a.narrow_ms))
                        .set("widen_ms", stats_json(&a.widen_ms))
                        .set("other_load", a.other_load)
                })
                .collect::<Vec<_>>(),
        )
}

// ---------------------------------------------------------------------------
// D
// ---------------------------------------------------------------------------

fn print_d(cases: &[DCase]) -> Json {
    println!("## D. 追記の速さ\n");
    println!(
        "行を足し続けたときの、区間（全体の 10 分の 1）ごとの 1 行あたりの時間。圧縮は解析と同じスレッドで行う。\n"
    );
    let mut rows = Vec::new();
    for c in cases {
        let ns: Vec<String> = c
            .segment_ns_per_line
            .iter()
            .map(|v| format!("{v:.0}"))
            .collect();
        let evicted: Vec<String> = c.segment_evicted.iter().map(u64::to_string).collect();
        rows.push(vec![
            c.label.clone(),
            fmt_bytes(c.budget_bytes as f64),
            fmt_int(c.lines),
            format!("{:.3}", c.total_secs),
            ns.join(" / "),
            evicted.join(" / "),
            fmt_int(c.retained_lines),
            fmt_bytes(c.history_bytes as f64),
            fmt_load(c.other_load),
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "入力",
                "上限",
                "行数",
                "合計（秒）",
                "区間ごとの ns/行",
                "その時点までに捨てたブロック",
                "最後に残った論理行",
                "最後の確保量",
                "計測中のほかのプロセスの負荷",
            ],
            &rows
        )
    );
    Json::Arr(
        cases
            .iter()
            .map(|c| {
                Json::obj()
                    .set("label", c.label.as_str())
                    .set("budget_bytes", c.budget_bytes)
                    .set("lines", c.lines)
                    .set("bytes", c.bytes)
                    .set("total_secs", c.total_secs)
                    .set(
                        "segment_ns_per_line",
                        c.segment_ns_per_line
                            .iter()
                            .map(|&v| Json::from(v))
                            .collect::<Vec<_>>(),
                    )
                    .set(
                        "segment_evicted_blocks",
                        c.segment_evicted
                            .iter()
                            .map(|&v| Json::from(v))
                            .collect::<Vec<_>>(),
                    )
                    .set("retained_lines", c.retained_lines)
                    .set("evicted_blocks", c.evicted_blocks)
                    .set("history_bytes", c.history_bytes)
                    .set("other_load", c.other_load)
            })
            .collect(),
    )
}
