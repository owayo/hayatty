//! 端末のセッションを記録する道具。
//!
//! ```text
//! hayatty-rec record --unattended [オプション] -- <プログラム> [引数...]
//! hayatty-rec info <記録>...
//! hayatty-rec dump <記録> [--limit N] [--output-to ファイル]
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use hayatty_rec::format::{EventBody, Recording, completeness};

const USAGE: &str = "\
使い方:
  hayatty-rec record --unattended [オプション] -- <プログラム> [引数...]
  hayatty-rec info <記録>...
  hayatty-rec dump <記録> [--limit N] [--output-to ファイル]

record のオプション:
  --unattended           表示を持たずに記録する（この版では必ず付ける）
  --backend NAME         inbox（OS 標準。既定）か bundled（同梱版）
  --conpty-dir DIR       同梱版の conpty.dll と OpenConsole.exe がある場所（既定 target/conpty-pkg/x64）
  --cols N --rows N      画面の大きさ（既定 120 × 40）
  --script FILE          入力を自動で送る台本
  --label TEXT           記録に付ける名前（既定はプログラムの名前）
  --out FILE             記録を書くファイル
  --out-dir DIR          記録を置くディレクトリ（既定 C:\\temp\\hayatty-recordings）
  --cwd DIR              プログラムの作業ディレクトリ
  --idle-timeout MS      台本が終わった後、出力がこの時間だけ途切れたら終える
  --max-duration MS      この時間が過ぎたら終える（既定 600000）
  --clients-timeout MS   プログラムが終わった後、残りのプロセスを待つ時間（既定 3000）
  --terminal NAME        問い合わせに答える端末。alacritty（既定）、hayatty、none
  --env NAME             product（製品と同じ条件。既定）か inherit（親のまま）
  --set NAME=VALUE       環境変数を設定する
  --unset NAME           環境変数を取り除く
  --raw-command LINE     コマンドラインを、そのまま渡す（`--` の代わり）

記録は入力の中身を含まないが、出力には画面に出た内容がそのまま入る。置き場所に注意すること。

台本の expect、expect-gone、forbid が記録を打ち切ったときは、終了コード 3 で終わる。記録と、
打ち切った時点の画面の写しは残る。";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("record") => record(&args[1..]),
        Some("info") => info(&args[1..]).map(|()| ExitCode::SUCCESS),
        Some("dump") => dump(&args[1..]).map(|()| ExitCode::SUCCESS),
        Some("--help" | "-h") | None => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        Some(other) => Err(format!("知らないコマンド: {other}\n\n{USAGE}")),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

fn kind_name(body: &EventBody) -> &'static str {
    match body {
        EventBody::Output(_) => "output",
        EventBody::Resize { .. } => "resize",
        EventBody::Reply { .. } => "reply",
        EventBody::Marker { .. } => "marker",
        EventBody::Gap { .. } => "gap",
        EventBody::Input { .. } => "input",
        EventBody::Exit { .. } => "exit",
        EventBody::Unknown { .. } => "unknown",
    }
}

fn completeness_text(bits: u8) -> String {
    let mut parts = Vec::new();
    for (bit, text) in [
        (completeness::OUTPUT_DRAINED, "出力を読み切った"),
        (completeness::CHILD_KILLED, "子プロセスを強制終了した"),
        (completeness::CLIENTS_WAITED, "残りのプロセスを待った"),
        (completeness::HAD_GAP, "抜けがある"),
    ] {
        if bits & bit != 0 {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        "（印なし）".to_string()
    } else {
        parts.join("、")
    }
}

fn info(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(format!("記録のファイルを指定する\n\n{USAGE}"));
    }
    for path in args {
        let rec = Recording::open(&PathBuf::from(path)).map_err(|e| format!("{path}: {e}"))?;
        println!("{path}");
        for (k, v) in &rec.header.fields {
            println!("  {k} = {v}");
        }
        let mut counts: std::collections::BTreeMap<&str, (u64, u64)> = Default::default();
        let mut missing = 0u64;
        for e in &rec.events {
            let size = match &e.body {
                EventBody::Output(b) => b.len() as u64,
                EventBody::Reply { bytes, .. } => bytes.len() as u64,
                EventBody::Input { bytes, .. } => u64::from(*bytes),
                EventBody::Gap {
                    dropped_events,
                    dropped_bytes,
                    ..
                } => {
                    missing += u64::from(*dropped_events);
                    *dropped_bytes
                }
                _ => 0,
            };
            let slot = counts.entry(kind_name(&e.body)).or_insert((0, 0));
            slot.0 += 1;
            slot.1 += size;
        }
        println!(
            "  -- 出来事 {} 個、長さ {:.3} 秒{}",
            rec.events.len(),
            rec.duration_nanos() as f64 / 1e9,
            if rec.truncated {
                "（最後の出来事は途中で切れている）"
            } else {
                ""
            }
        );
        for (kind, (n, bytes)) in &counts {
            if *kind == "gap" {
                println!("  gap: {n} 区間で {missing} 個の出来事が抜けた（出力 {bytes} バイト）");
            } else {
                println!("  {kind}: {n} 個、{bytes} バイト");
            }
        }
        for e in &rec.events {
            if let EventBody::Exit {
                reason,
                exit_code,
                completeness,
            } = &e.body
            {
                println!(
                    "  終わり: {}、終了コード {}、{}",
                    reason.label(),
                    if *exit_code == u32::MAX {
                        "不明".to_string()
                    } else {
                        format!("{exit_code:#x}")
                    },
                    completeness_text(*completeness)
                );
            }
        }
    }
    Ok(())
}

fn dump(args: &[String]) -> Result<(), String> {
    let mut path: Option<&String> = None;
    let mut limit = usize::MAX;
    let mut output_to: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--limit" => {
                limit = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--limit には数が要る")?;
            }
            "--output-to" => {
                output_to = Some(PathBuf::from(
                    it.next().ok_or("--output-to には場所が要る")?,
                ));
            }
            other if path.is_none() && !other.starts_with("--") => path = Some(a),
            other => return Err(format!("知らない引数: {other}")),
        }
    }
    let path = path.ok_or_else(|| format!("記録のファイルを指定する\n\n{USAGE}"))?;
    let rec = Recording::open(&PathBuf::from(path)).map_err(|e| format!("{path}: {e}"))?;
    if let Some(out) = output_to {
        // 出力のバイト列だけを、届いた順につなげて書く。
        let mut all = Vec::new();
        for (_, bytes) in rec.outputs() {
            all.extend_from_slice(bytes);
        }
        std::fs::write(&out, &all).map_err(|e| format!("{}: {e}", out.display()))?;
        println!("{} バイトを {} に書いた", all.len(), out.display());
        return Ok(());
    }
    // 出来事の一覧。出力の中身は出さない（大きさだけ）。
    for e in rec.events.iter().take(limit) {
        let ms = rec.nanos_since_start(e.qpc) as f64 / 1e6;
        let detail = match &e.body {
            EventBody::Output(b) => format!("{} バイト", b.len()),
            EventBody::Resize { cols, rows } => format!("{cols} × {rows}"),
            EventBody::Reply {
                kind,
                queued_qpc,
                written_qpc,
                bytes,
            } => format!(
                "{}、{} バイト、書くのに {:.3} ms",
                kind.label(),
                bytes.len(),
                (written_qpc - queued_qpc) as f64 * 1e3 / rec.header.qpc_frequency() as f64
            ),
            EventBody::Marker { step, text } => {
                if *step == u32::MAX {
                    text.clone()
                } else {
                    format!("手順 {step}: {text}")
                }
            }
            EventBody::Gap {
                dropped_events,
                dropped_bytes,
                ..
            } => format!("{dropped_events} 個、{dropped_bytes} バイトを落とした"),
            EventBody::Input { source, bytes } => format!(
                "{bytes} バイト（{}）",
                if *source == 0 { "利用者" } else { "台本" }
            ),
            EventBody::Exit {
                reason,
                exit_code,
                completeness,
            } => format!(
                "{}、終了コード {exit_code:#x}、{}",
                reason.label(),
                completeness_text(*completeness)
            ),
            EventBody::Unknown { kind, payload } => {
                format!("種類 {kind}、{} バイト", payload.len())
            }
        };
        println!(
            "{:>6} {ms:>12.3} ms {:<7} {detail}",
            e.seq,
            kind_name(&e.body)
        );
    }
    if rec.truncated {
        println!("（最後の出来事は途中で切れている）");
    }
    Ok(())
}

/// 台本が記録を打ち切ったときの終了コード。記録そのものは、打ち切った所まで残る。
const EXIT_SCRIPT_ABORT: u8 = 3;

#[cfg(not(windows))]
fn record(_args: &[String]) -> Result<ExitCode, String> {
    let _ = EXIT_SCRIPT_ABORT;
    Err("記録は Windows でだけ動く".to_string())
}

#[cfg(windows)]
fn record(args: &[String]) -> Result<ExitCode, String> {
    use std::time::Duration;

    use hayatty_pty::{Backend, EnvPlan, command_line, pinned_bundle};
    use hayatty_rec::record::{
        RecordOptions, RecordOutput, find_program, record_unattended, safe_name, timestamp,
    };
    use hayatty_rec::script;
    use hayatty_rec::tracker::TrackerKind;

    let mut unattended = false;
    let mut backend_name = "inbox".to_string();
    let mut conpty_dir = PathBuf::from("target/conpty-pkg/x64");
    let (mut cols, mut rows) = (120u16, 40u16);
    let mut script_path: Option<PathBuf> = None;
    let mut label: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut out_dir = PathBuf::from(r"C:\temp\hayatty-recordings");
    let mut cwd: Option<PathBuf> = None;
    let mut idle_timeout: Option<Duration> = None;
    let mut max_duration = Duration::from_secs(600);
    let mut clients_timeout = Duration::from_secs(3);
    let mut tracker = TrackerKind::Alacritty;
    let mut env_name = "product".to_string();
    let mut sets: Vec<(String, String)> = Vec::new();
    let mut unsets: Vec<String> = Vec::new();
    let mut raw_command: Option<String> = None;
    let mut program_args: Vec<String> = Vec::new();

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| -> Result<String, String> {
            it.next().cloned().ok_or(format!("{name} には値が要る"))
        };
        let number = |name: &str, text: String| -> Result<u64, String> {
            text.parse::<u64>()
                .map_err(|_| format!("{name} の値が数でない: {text}"))
        };
        match a.as_str() {
            "--unattended" => unattended = true,
            "--backend" => backend_name = value("--backend")?,
            "--conpty-dir" => conpty_dir = PathBuf::from(value("--conpty-dir")?),
            "--cols" => cols = number("--cols", value("--cols")?)?.clamp(2, 1000) as u16,
            "--rows" => rows = number("--rows", value("--rows")?)?.clamp(1, 1000) as u16,
            "--script" => script_path = Some(PathBuf::from(value("--script")?)),
            "--label" => label = Some(value("--label")?),
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--out-dir" => out_dir = PathBuf::from(value("--out-dir")?),
            "--cwd" => cwd = Some(PathBuf::from(value("--cwd")?)),
            "--idle-timeout" => {
                idle_timeout = Some(Duration::from_millis(number(
                    "--idle-timeout",
                    value("--idle-timeout")?,
                )?));
            }
            "--max-duration" => {
                max_duration =
                    Duration::from_millis(number("--max-duration", value("--max-duration")?)?);
            }
            "--clients-timeout" => {
                clients_timeout = Duration::from_millis(number(
                    "--clients-timeout",
                    value("--clients-timeout")?,
                )?);
            }
            "--terminal" => {
                let name = value("--terminal")?;
                tracker = TrackerKind::parse(&name)
                    .ok_or(format!("--terminal の値が正しくない: {name}"))?;
            }
            "--env" => env_name = value("--env")?,
            "--set" => {
                let pair = value("--set")?;
                let (k, v) = pair
                    .split_once('=')
                    .ok_or(format!("--set は NAME=VALUE の形で書く: {pair}"))?;
                sets.push((k.to_string(), v.to_string()));
            }
            "--unset" => unsets.push(value("--unset")?),
            "--raw-command" => raw_command = Some(value("--raw-command")?),
            "--" => {
                program_args = it.by_ref().cloned().collect();
                break;
            }
            other => return Err(format!("知らない引数: {other}\n\n{USAGE}")),
        }
    }
    if !unattended {
        return Err(
            "この版には、表示を持たない記録（--unattended）だけがある。自分の端末の中で記録する形は、まだ作っていない"
                .to_string(),
        );
    }
    let (command, program) = match (&raw_command, program_args.first()) {
        (Some(line), _) => {
            let first = line
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"');
            (line.clone(), first.to_string())
        }
        (None, Some(first)) => (command_line(&program_args), first.clone()),
        (None, None) => return Err(format!("動かすプログラムを `--` の後ろに書く\n\n{USAGE}")),
    };
    let program_path = find_program(&program);
    let program_name = PathBuf::from(&program)
        .file_name()
        .map_or(program.clone(), |n| n.to_string_lossy().into_owned());

    let backend = match backend_name.as_str() {
        "inbox" => Backend::Inbox,
        "bundled" => Backend::Bundled(
            pinned_bundle(&conpty_dir).map_err(|e| format!("同梱版を使えない: {e}"))?,
        ),
        other => return Err(format!("--backend の値が正しくない: {other}")),
    };
    let mut env = match env_name.as_str() {
        "product" => EnvPlan::product(),
        "inherit" => EnvPlan::inherit(),
        other => return Err(format!("--env の値が正しくない: {other}")),
    };
    env.set.extend(sets);
    env.remove.extend(unsets);

    let script = match &script_path {
        Some(path) => {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            Some(script::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?)
        }
        None => None,
    };
    let label = label.unwrap_or_else(|| {
        PathBuf::from(&program_name)
            .file_stem()
            .map_or("recording".to_string(), |s| {
                s.to_string_lossy().into_owned()
            })
    });
    let out = match out {
        Some(path) => RecordOutput::Explicit(path),
        None => {
            std::fs::create_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            RecordOutput::Default {
                dir: out_dir,
                stem: format!(
                    "{}-{}-{}",
                    safe_name(&label),
                    backend.name(),
                    timestamp(secs)
                ),
            }
        }
    };

    let options = RecordOptions {
        backend,
        cols,
        rows,
        command_line: command,
        program: program_name,
        program_path,
        cwd,
        env,
        env_name,
        script,
        label,
        out,
        idle_timeout,
        max_duration,
        clients_timeout,
        tracker,
        pipe_buffer: 0,
        read_buffer: 64 * 1024,
    };
    let summary = record_unattended(&options).map_err(|e| format!("記録できなかった: {e}"))?;
    println!("記録: {}", summary.path.display());
    println!("画面: {}", summary.screen_path.display());
    println!(
        "出力 {} バイト（読み取り {} 回）、{:.1} 秒",
        summary.output_bytes,
        summary.reads,
        summary.duration.as_secs_f64()
    );
    println!(
        "終わり: {}、終了コード {}、{}",
        summary.reason.label(),
        summary
            .exit_code
            .map_or("不明".to_string(), |c| format!("{c:#x}")),
        completeness_text(summary.completeness)
    );
    let replies: Vec<String> = summary
        .replies
        .iter()
        .map(|(k, n)| format!("{} {n}", k.label()))
        .collect();
    println!(
        "応答: {}",
        if replies.is_empty() {
            "なし".to_string()
        } else {
            replies.join("、")
        }
    );
    if !summary.refused.is_empty() {
        let refused: Vec<String> = summary
            .refused
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect();
        println!("答えなかった問い合わせ: {}", refused.join("、"));
    }
    if summary.dropped_events > 0 {
        println!("記録から抜けた出来事: {}", summary.dropped_events);
    }
    if summary.script_timeouts > 0 {
        println!(
            "台本の手順のうち、上限の時間を過ぎたもの: {}",
            summary.script_timeouts
        );
    }
    if let Some(reason) = &summary.script_abort {
        println!("台本が記録を打ち切った: {reason}");
        println!(
            "打ち切った時点の画面は {} にある",
            summary.screen_path.display()
        );
        return Ok(ExitCode::from(EXIT_SCRIPT_ABORT));
    }
    if summary.reason == hayatty_rec::format::ExitReason::RecorderError {
        return Err("出力の読み取りに失敗した。読み取れた分まで記録した。".to_string());
    }
    Ok(ExitCode::SUCCESS)
}
