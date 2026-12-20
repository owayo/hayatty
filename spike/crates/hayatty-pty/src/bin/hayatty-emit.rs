//! PTY を含めた計測で、書き手になる小さな子プロセス。
//!
//! ファイルの中身を、標準出力へできるだけ速く書く。ほかには何も出さない。見えたことは、
//! `--report` で指定したファイルに書く。
//!
//! 使い方: `hayatty-emit <ファイル> [オプション]`
//!
//! | オプション | 内容 |
//! |---|---|
//! | `--mode writefile` | `WriteFile` でバイト列を書く（既定）。先にコードページを 65001 にする |
//! | `--mode writeconsole` | `WriteConsoleW` で書く。UTF-16 への変換は、時間を測る区間の外で済ませる |
//! | `--chunk BYTES` | 1 回に書く大きさ（元のバイト数。既定 65536） |
//! | `--small MIN MAX` | 1 回に書く大きさを、MIN から MAX バイトの乱数にする（画面の更新に似た書き方） |
//! | `--repeat N` | ファイルを N 回書く |
//! | `--no-cp` | コードページを変えない |
//! | `--no-vt` | 出力を仮想端末として扱う指定をしない |
//! | `--report PATH` | 書き始めと書き終わりの時刻、呼び出しの回数などを書くファイル |

#[cfg(not(windows))]
fn main() {
    eprintln!("hayatty-emit は Windows でだけ動く");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    std::process::exit(win::run());
}

#[cfg(windows)]
mod win {
    use std::fmt::Write as _;

    use hayatty_pty::console::{Std, code_pages, set_code_pages, std_handle};
    use hayatty_pty::system_time_100ns;

    const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        WriteFile,
        WriteConsole,
    }

    struct Options {
        path: String,
        mode: Mode,
        chunk: usize,
        small: Option<(usize, usize)>,
        repeat: usize,
        set_cp: bool,
        set_vt: bool,
        report: Option<String>,
    }

    fn parse(args: &[String]) -> Option<Options> {
        let mut o = Options {
            path: String::new(),
            mode: Mode::WriteFile,
            chunk: 65536,
            small: None,
            repeat: 1,
            set_cp: true,
            set_vt: true,
            report: None,
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--mode" => {
                    o.mode = match it.next()?.as_str() {
                        "writefile" => Mode::WriteFile,
                        "writeconsole" => Mode::WriteConsole,
                        _ => return None,
                    }
                }
                "--chunk" => o.chunk = it.next()?.parse().ok().filter(|&n| n > 0)?,
                "--small" => {
                    let lo: usize = it.next()?.parse().ok().filter(|&n| n > 0)?;
                    let hi: usize = it.next()?.parse().ok().filter(|&n| n >= lo)?;
                    o.small = Some((lo, hi));
                }
                "--repeat" => o.repeat = it.next()?.parse().ok().filter(|&n| n > 0)?,
                "--no-cp" => o.set_cp = false,
                "--no-vt" => o.set_vt = false,
                "--report" => o.report = Some(it.next()?.clone()),
                other if !other.starts_with("--") && o.path.is_empty() => {
                    o.path = other.to_string();
                }
                _ => return None,
            }
        }
        (!o.path.is_empty()).then_some(o)
    }

    /// 書く区切りの位置（元のバイト列での終わりの位置）を決める。
    ///
    /// `align` が真なら、UTF-8 の文字の途中では区切らない。
    fn boundaries(data: &[u8], options: &Options, align: bool) -> Vec<usize> {
        let mut out = Vec::new();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut at = 0usize;
        while at < data.len() {
            let want = match options.small {
                Some((lo, hi)) => {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    lo + (state % (hi - lo + 1) as u64) as usize
                }
                None => options.chunk,
            };
            let mut end = (at + want).min(data.len());
            if align {
                // 文字の途中なら、前へ戻す。戻り切ったら、先へ進める。
                while end > at && end < data.len() && data[end] & 0xC0 == 0x80 {
                    end -= 1;
                }
                if end == at {
                    end = (at + want).min(data.len());
                    while end < data.len() && data[end] & 0xC0 == 0x80 {
                        end += 1;
                    }
                }
            }
            out.push(end);
            at = end;
        }
        out
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let Some(options) = parse(&args) else {
            return 2;
        };
        let Ok(data) = std::fs::read(&options.path) else {
            return 3;
        };
        let Some(output) = std_handle(Std::Out) else {
            return 4;
        };

        let mut report = String::new();
        let mode_before = output.console_mode();
        let (cp_in_before, cp_out_before) = code_pages();
        if options.set_vt
            && let Some(mode) = mode_before
        {
            let _ = output.set_console_mode(
                mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            );
        }
        if options.set_cp {
            set_code_pages(65001, 65001);
        }
        let mode_after = output.console_mode();
        let (cp_in_after, cp_out_after) = code_pages();
        let show = |m: Option<u32>| m.map_or("none".to_string(), |v| format!("{v:#x}"));
        let _ = writeln!(report, "stdout.console={}", u8::from(mode_before.is_some()));
        let _ = writeln!(report, "stdout.type={}", output.file_type());
        let _ = writeln!(report, "mode.before={}", show(mode_before));
        let _ = writeln!(report, "mode.after={}", show(mode_after));
        let _ = writeln!(report, "cp.before={cp_in_before}/{cp_out_before}");
        let _ = writeln!(report, "cp.after={cp_in_after}/{cp_out_after}");

        // 書く区切りを、時間を測る区間の外で決めておく。
        let align = options.small.is_some() || options.mode == Mode::WriteConsole;
        let ends = boundaries(&data, &options, align);
        // `WriteConsoleW` 用に、区切りごとの UTF-16 を先に作る。区切りは文字の境目にあるので、
        // 1 つの文字が 2 つの書き込みに分かれることは無い。
        let wide: Vec<Vec<u16>> = if options.mode == Mode::WriteConsole {
            let mut start = 0usize;
            ends.iter()
                .map(|&end| {
                    let units = String::from_utf8_lossy(&data[start..end])
                        .encode_utf16()
                        .collect();
                    start = end;
                    units
                })
                .collect()
        } else {
            Vec::new()
        };

        let (mut calls, mut partial, mut units_written) = (0u64, 0u64, 0u64);
        let mut error: Option<String> = None;
        let t0 = system_time_100ns();
        'outer: for _ in 0..options.repeat {
            match options.mode {
                Mode::WriteFile => {
                    let mut start = 0usize;
                    for &end in &ends {
                        match output.write_all(&data[start..end]) {
                            Ok((c, p)) => {
                                calls += c;
                                partial += p;
                            }
                            Err(e) => {
                                error = Some(e.to_string());
                                break 'outer;
                            }
                        }
                        start = end;
                    }
                }
                Mode::WriteConsole => {
                    for chunk in &wide {
                        let mut rest: &[u16] = chunk;
                        while !rest.is_empty() {
                            match output.write_console_once(rest) {
                                Ok(0) => {
                                    error = Some("WriteConsoleW が 0 を返した".to_string());
                                    break 'outer;
                                }
                                Ok(n) => {
                                    calls += 1;
                                    units_written += n as u64;
                                    if n < rest.len() {
                                        partial += 1;
                                    }
                                    rest = &rest[n..];
                                }
                                Err(e) => {
                                    error = Some(e.to_string());
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
            }
        }
        let t1 = system_time_100ns();

        let _ = writeln!(
            report,
            "mode={}",
            match options.mode {
                Mode::WriteFile => "writefile",
                Mode::WriteConsole => "writeconsole",
            }
        );
        let _ = writeln!(report, "source.bytes={}", data.len() * options.repeat);
        let _ = writeln!(report, "chunks.per.pass={}", ends.len());
        let _ = writeln!(report, "calls={calls}");
        let _ = writeln!(report, "partial={partial}");
        let _ = writeln!(report, "utf16.units={units_written}");
        let _ = writeln!(report, "t0={t0}");
        let _ = writeln!(report, "t1={t1}");
        let _ = writeln!(report, "error={}", error.as_deref().unwrap_or(""));
        if let Some(path) = &options.report {
            let _ = std::fs::write(path, report);
        }
        if error.is_some() { 5 } else { 0 }
    }
}
