//! ConPTY の試験と調査に使う子プロセス。
//!
//! 疑似コンソールの中で決まった動作をして、見えたことを報告のファイルに書く。標準出力は調べる
//! 対象そのものなので、報告には使わない。
//!
//! 使い方: `hayatty-ptychild <報告のファイル> <動作> [引数...]`
//!
//! | 動作 | 内容 |
//! |---|---|
//! | `handles` | 標準入出力がコンソールか、コードページは何か、だけを報告する |
//! | `query <待つミリ秒> <16 進>...` | 問い合わせを 1 つずつ送り、届いた応答を報告する |
//! | `order <待つミリ秒> <16 進>` | 問い合わせをまとめて送り、応答が届いた順を報告する |
//! | `sync <w か a>` | 同期出力の印を含む文字列を、1 回の書き込みで出す |
//! | `codepage` | コードページを 65001 に変える前と後に、日本語を書く |
//! | `lines <行数> [nofinal] [delay=<ミリ秒>] [width=<桁>]` | 番号つきの行を書いて、すぐ終わる |
//! | `edge <桁数>` | 右端ちょうど、1 つ手前、1 つ先で終わる行と、右端の全角文字を書く |
//! | `grandchild <行数> <遅れミリ秒> <報告のファイル> [linger=<ミリ秒>]` | 孫プロセスを起こして、先に終わる |
//! | `width` | 幅の判定が分かれる文字を書き、カーソルが進んだ桁数を報告する |
//! | `tail <0 か 1>` | `END` を書いて終わる。1 なら改行を付ける |
//! | `hold <ミリ秒>` | 何もせずに待つ |
//! | `flood <ミリ秒>` | 決めた時間、番号つきの行を、休まずに書き続ける |

#[cfg(not(windows))]
fn main() {
    eprintln!("hayatty-ptychild は Windows でだけ動く");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    std::process::exit(win::run());
}

#[cfg(windows)]
mod win {
    use std::fmt::Write as _;
    use std::fs::File;
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    use hayatty_pty::console::{
        Std, StdHandle, code_pages, console_process_count, set_code_pages, std_handle,
    };

    // コンソールのモードの値（wincon.h）。
    const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
    const ENABLE_WRAP_AT_EOL_OUTPUT: u32 = 0x2;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;

    /// 報告のファイル。1 行ずつ `名前=値` を書き、そのつど書き出す。
    struct Report(File);

    impl Report {
        fn kv(&mut self, key: &str, value: impl std::fmt::Display) {
            let _ = writeln!(self.0, "{key}={value}");
            let _ = self.0.flush();
        }
    }

    fn hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    fn unhex(text: &str) -> Option<Vec<u8>> {
        if !text.len().is_multiple_of(2) {
            return None;
        }
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok())
            .collect()
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let (Some(report_path), Some(action)) = (args.first(), args.get(1)) else {
            return 2;
        };
        let Ok(file) = File::create(report_path) else {
            return 3;
        };
        let mut report = Report(file);
        report.kv("pid", std::process::id());
        for which in Std::ALL {
            let name = which.name();
            match std_handle(which) {
                Some(h) => {
                    report.kv(&format!("{name}.type"), h.file_type());
                    match h.console_mode() {
                        Some(mode) => {
                            report.kv(&format!("{name}.console"), 1);
                            report.kv(&format!("{name}.mode"), format!("{mode:#x}"));
                        }
                        None => report.kv(&format!("{name}.console"), 0),
                    }
                }
                None => report.kv(&format!("{name}.console"), "none"),
            }
        }
        let (cp_in, cp_out) = code_pages();
        report.kv("cp.in", cp_in);
        report.kv("cp.out", cp_out);
        report.kv("console.processes", console_process_count());
        // 端末の種類を伝える変数の値と、取り除かれるはずの変数が残っているか（名前だけ）。
        for name in ["TERM", "COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"] {
            report.kv(
                &format!("env.{name}"),
                std::env::var(name).unwrap_or_default(),
            );
        }
        let leaked: Vec<String> = std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().to_ascii_uppercase())
            .filter(|k| {
                [
                    "WT_SESSION",
                    "WT_PROFILE_ID",
                    "TMUX",
                    "STY",
                    "CI",
                    "NO_COLOR",
                    "FORCE_COLOR",
                    "CLAUDECODE",
                ]
                .contains(&k.as_str())
                    || k.starts_with("VSCODE_")
                    || k.starts_with("CLAUDE_CODE_")
            })
            .collect();
        report.kv("env.leaked", leaked.join(","));

        let rest = &args[2..];
        let code = match action.as_str() {
            "handles" => 0,
            "query" => query(&mut report, rest),
            "order" => order(&mut report, rest),
            "sync" => sync(&mut report, rest),
            "codepage" => codepage(&mut report),
            "lines" => lines(&mut report, rest),
            "edge" => edge(&mut report, rest),
            "grandchild" => grandchild(&mut report, rest),
            "width" => width(&mut report),
            "tail" => tail(rest),
            "hold" => {
                let ms = rest.first().and_then(|s| s.parse().ok()).unwrap_or(1000);
                std::thread::sleep(Duration::from_millis(ms));
                0
            }
            "flood" => flood(&mut report, rest),
            _ => 2,
        };
        report.kv("done", code);
        code
    }

    /// 出力を仮想端末として扱わせ、入力を応答が読める形にする。返り値は（入力, 出力）のハンドル。
    fn vt_handles(report: &mut Report) -> Option<(StdHandle, StdHandle)> {
        let input = std_handle(Std::In)?;
        let output = std_handle(Std::Out)?;
        let out_mode = output.console_mode()?;
        let wanted = out_mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        report.kv("vt.out.set", output.set_console_mode(wanted).is_ok());
        // 行の編集とエコーを止め、端末からの応答をそのまま受け取る。
        report.kv(
            "vt.in.set",
            input
                .set_console_mode(ENABLE_VIRTUAL_TERMINAL_INPUT)
                .is_ok(),
        );
        report.kv(
            "vt.out.mode",
            format!("{:#x}", output.console_mode().unwrap_or(0)),
        );
        report.kv(
            "vt.in.mode",
            format!("{:#x}", input.console_mode().unwrap_or(0)),
        );
        Some((input, output))
    }

    /// 問い合わせを 1 つずつ送り、応答を待つ。
    fn query(report: &mut Report, args: &[String]) -> i32 {
        let Some(wait_ms) = args.first().and_then(|s| s.parse::<u64>().ok()) else {
            return 2;
        };
        let Some((input, output)) = vt_handles(report) else {
            return 4;
        };
        // 文字を含む問い合わせも、書いたとおりに届ける。
        set_code_pages(65001, 65001);
        for (i, text) in args[1..].iter().enumerate() {
            let Some(bytes) = unhex(text) else { return 2 };
            report.kv(&format!("q{i}.query"), text);
            report.kv(&format!("q{i}.sent_qpc"), hayatty_pty::qpc_now());
            let start = Instant::now();
            if output.write_all(&bytes).is_err() {
                report.kv(&format!("q{i}.write"), "failed");
                continue;
            }
            let mut reply = Vec::new();
            let mut first_ms: Option<u128> = None;
            let mut last = Instant::now();
            loop {
                let waited = start.elapsed();
                // 何も届かなければ `wait_ms` まで待つ。届き始めたら、50 ms 途切れた所で区切る。
                let limit = if first_ms.is_some() {
                    Duration::from_millis(50).saturating_sub(last.elapsed())
                } else {
                    Duration::from_millis(wait_ms).saturating_sub(waited)
                };
                if limit.is_zero() {
                    break;
                }
                match input.read_input_chars(limit.as_millis().max(1) as u32, &mut reply) {
                    Ok(true) => {
                        first_ms.get_or_insert(start.elapsed().as_millis());
                        last = Instant::now();
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
            report.kv(&format!("q{i}.reply"), hex(&reply));
            report.kv(
                &format!("q{i}.first_ms"),
                first_ms.map_or("-".to_string(), |v| v.to_string()),
            );
        }
        0
    }

    /// 問い合わせをまとめて送り、応答が届いた順を記録する。
    fn order(report: &mut Report, args: &[String]) -> i32 {
        let (Some(wait_ms), Some(bytes)) = (
            args.first().and_then(|s| s.parse::<u64>().ok()),
            args.get(1).and_then(|s| unhex(s)),
        ) else {
            return 2;
        };
        let Some((input, output)) = vt_handles(report) else {
            return 4;
        };
        report.kv("order.sent_qpc", hayatty_pty::qpc_now());
        let start = Instant::now();
        if output.write_all(&bytes).is_err() {
            return 5;
        }
        let mut n = 0;
        while start.elapsed() < Duration::from_millis(wait_ms) {
            let left = Duration::from_millis(wait_ms).saturating_sub(start.elapsed());
            let mut chunk = Vec::new();
            if let Ok(true) = input.read_input_chars(left.as_millis().max(1) as u32, &mut chunk) {
                report.kv(&format!("chunk{n}.ms"), start.elapsed().as_millis());
                report.kv(&format!("chunk{n}.hex"), hex(&chunk));
                n += 1;
            }
        }
        report.kv("chunks", n);
        0
    }

    /// 同期出力の印を含む文字列を、1 回の書き込みで出す。
    fn sync(report: &mut Report, args: &[String]) -> i32 {
        let Some((_, output)) = vt_handles(report) else {
            return 4;
        };
        let text = "X\x1b[31mY\x1b[0mZ\x1b[?2026h!\x1b[?2026l\r\n";
        let ok = if args.first().map(String::as_str) == Some("a") {
            output.write_all(text.as_bytes()).is_ok()
        } else {
            let wide: Vec<u16> = text.encode_utf16().collect();
            matches!(output.write_console_once(&wide), Ok(n) if n == wide.len())
        };
        report.kv("sync.written", ok);
        0
    }

    /// コードページを 65001 に変える前と後に、同じ日本語を書く。
    fn codepage(report: &mut Report) -> i32 {
        let Some(output) = std_handle(Std::Out) else {
            return 4;
        };
        let text = "あいう漢字ｶﾅ";
        let before = format!("CP1:{text}:END\r\n");
        report.kv("cp1.write", output.write_all(before.as_bytes()).is_ok());
        let (ok_in, ok_out) = set_code_pages(65001, 65001);
        report.kv("cp.set.in", ok_in);
        report.kv("cp.set.out", ok_out);
        let (cp_in, cp_out) = code_pages();
        report.kv("cp.after.in", cp_in);
        report.kv("cp.after.out", cp_out);
        let after = format!("CP2:{text}:END\r\n");
        report.kv("cp2.write", output.write_all(after.as_bytes()).is_ok());
        // `WriteConsoleW` は、コードページに関係なく UTF-16 を受け取る。
        let wide: Vec<u16> = format!("CP3:{text}:END\r\n").encode_utf16().collect();
        report.kv(
            "cp3.write",
            matches!(output.write_console_once(&wide), Ok(n) if n == wide.len()),
        );
        0
    }

    /// 番号つきの行を書いて、すぐ終わる。
    fn lines(report: &mut Report, args: &[String]) -> i32 {
        let Some(count) = args.first().and_then(|s| s.parse::<usize>().ok()) else {
            return 2;
        };
        let mut no_final = false;
        let mut delay_ms = 0u64;
        let mut width = 40usize;
        for a in &args[1..] {
            if a == "nofinal" {
                no_final = true;
            } else if let Some(v) = a.strip_prefix("delay=") {
                delay_ms = v.parse().unwrap_or(0);
            } else if let Some(v) = a.strip_prefix("width=") {
                width = v.parse().unwrap_or(40);
            }
        }
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        report.kv("lines.begin", console_process_count());
        let Some(output) = std_handle(Std::Out) else {
            return 4;
        };
        let (ok_in, ok_out) = set_code_pages(65001, 65001);
        report.kv("lines.cp", format!("{ok_in}/{ok_out}"));
        let mut text = String::new();
        for i in 1..=count {
            let head = format!("L{i:06}:");
            text.push_str(&head);
            for k in head.len()..width {
                text.push(char::from(b'a' + ((i + k) % 26) as u8));
            }
            if i < count || !no_final {
                text.push_str("\r\n");
            }
        }
        let mut calls = 0u64;
        let mut partial = 0u64;
        for chunk in text.as_bytes().chunks(4096) {
            match output.write_all(chunk) {
                Ok((c, p)) => {
                    calls += c;
                    partial += p;
                }
                Err(e) => {
                    report.kv("lines.error", e);
                    return 5;
                }
            }
        }
        report.kv("lines.bytes", text.len());
        report.kv("lines.calls", calls);
        report.kv("lines.partial", partial);
        0
    }

    /// 右端の前後で終わる行を書く。
    fn edge(report: &mut Report, args: &[String]) -> i32 {
        let Some(cols) = args.first().and_then(|s| s.parse::<usize>().ok()) else {
            return 2;
        };
        let Some((_, output)) = vt_handles(report) else {
            return 4;
        };
        set_code_pages(65001, 65001);
        let fill = |label: &str, total: usize| -> String {
            let mut s = String::from(label);
            for k in s.len()..total {
                s.push(char::from(b'a' + (k % 26) as u8));
            }
            s
        };
        let mut text = String::new();
        // 右端ちょうど、1 つ手前、1 つ先。
        text.push_str(&fill("E1:", cols));
        text.push_str("\r\n");
        text.push_str(&fill("E2:", cols - 1));
        text.push_str("\r\n");
        text.push_str(&fill("E3:", cols + 1));
        text.push_str("\r\n");
        // 全角文字が右端に入り切らない場合と、ちょうど収まる場合。
        text.push_str(&fill("E4:", cols - 1));
        text.push_str("あ\r\n");
        text.push_str(&fill("E5:", cols - 2));
        text.push_str("あ\r\n");
        text.push_str("END\r\n");
        report.kv("edge.written", output.write_all(text.as_bytes()).is_ok());
        0
    }

    /// 孫プロセスを起こして、先に終わる。孫は、遅れてから行を書く。
    fn grandchild(report: &mut Report, args: &[String]) -> i32 {
        let (Some(count), Some(delay), Some(path)) = (args.first(), args.get(1), args.get(2))
        else {
            return 2;
        };
        let Ok(exe) = std::env::current_exe() else {
            return 6;
        };
        // 標準入出力は引き継ぐ。同じコンソールにつながる。
        let spawned = std::process::Command::new(exe)
            .args([path.as_str(), "lines", count.as_str()])
            .arg(format!("delay={delay}"))
            .spawn();
        match spawned {
            Ok(child) => {
                report.kv("grandchild.pid", child.id());
                // 孫がコンソールにつながるのを待ってから終わる指定。指定が無ければ、すぐ終わる。
                if let Some(ms) = args
                    .get(3)
                    .and_then(|a| a.strip_prefix("linger="))
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                0
            }
            Err(e) => {
                report.kv("grandchild.error", e);
                6
            }
        }
    }

    /// 幅の判定が分かれる文字を書いて、カーソルが進んだ桁数を見る。
    fn width(report: &mut Report) -> i32 {
        let Some((_, output)) = vt_handles(report) else {
            return 4;
        };
        set_code_pages(65001, 65001);
        let samples = [
            ("ascii", "a"),
            ("kanji", "漢"),
            ("hiragana", "あ"),
            ("half_kana", "ｶ"),
            ("circle", "○"),
            ("square", "■"),
            ("ellipsis", "…"),
            ("box", "─"),
            ("degree", "°"),
            ("greek", "α"),
            ("cyrillic", "д"),
            ("circled_digit", "①"),
            ("emoji", "😀"),
            ("emoji_vs16", "❤\u{FE0F}"),
            ("zwj_family", "👨\u{200D}👩\u{200D}👧"),
            ("flag", "🇯🇵"),
            ("combining", "e\u{0301}"),
            ("dakuten", "か\u{3099}"),
        ];
        for (name, text) in samples {
            let _ = output.write_all(b"\r\x1b[2K");
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = output.write_console_once(&wide);
            match output.cursor_and_size() {
                Some(((x, _), _)) => report.kv(&format!("width.{name}"), x),
                None => report.kv(&format!("width.{name}"), "?"),
            }
        }
        let _ = output.write_all(b"\r\x1b[2K");
        0
    }

    /// 決めた時間、番号つきの行を、休まずに書き続ける。出力が途切れない相手を作るのに使う。
    fn flood(report: &mut Report, args: &[String]) -> i32 {
        let ms = args.first().and_then(|s| s.parse().ok()).unwrap_or(1000);
        let Some(output) = std_handle(Std::Out) else {
            return 4;
        };
        let start = Instant::now();
        let mut line = 0u64;
        let mut text = String::new();
        while start.elapsed() < Duration::from_millis(ms) {
            // 1 回の書き込みに、数十行を入れる。
            text.clear();
            for _ in 0..64 {
                line += 1;
                let _ = write!(text, "F{line:09}:abcdefghijklmnopqrstuvwxyz0123456789\r\n");
            }
            if output.write_all(text.as_bytes()).is_err() {
                report.kv("flood.error", line);
                return 5;
            }
        }
        report.kv("flood.lines", line);
        0
    }

    /// `END` を書いて終わる。
    fn tail(args: &[String]) -> i32 {
        let Some(output) = std_handle(Std::Out) else {
            return 4;
        };
        let text: &[u8] = if args.first().map(String::as_str) == Some("1") {
            b"END\r\n"
        } else {
            b"END"
        };
        i32::from(output.write_all(text).is_err())
    }

    // 使っていない定数を残しておく（報告のモードの値を読むときの対応表になる）。
    const _: u32 = ENABLE_WRAP_AT_EOL_OUTPUT;
}
