//! 端末の中で行を書き続ける子プロセス。この実行ファイル自身を、[`ARG`] を付けて起動する。
//!
//! 受け取る指示は 2 つある。`?番号;` には、カーソル位置をコンソールの API と端末への問い合わせの両方で
//! 確かめ、応答が届いてから `@番号;` を返す。
//! `!コード;` には、残りの行と書いた行の数を続けて出し、その終了コードで終わる。

use std::time::{Duration, Instant};

use hayatty_pty::Backend;
use hayatty_pty::console::{Std, StdHandle, set_code_pages, std_handle};

use crate::stream::{Lines, mix};

pub const ARG: &str = "--writer";
/// 頼んでいない入力が届いたときの終了コード。
pub const UNEXPECTED_INPUT: u8 = 3;
/// わざと起こす異常（[`faults`]）が効く行。
const FAULT_AT: u64 = 300;
/// 何回の往復ごとに、同じ端末で別のプロセスを動かすか。
const VISIT_EVERY: u64 = 20;
/// 終わる直前に、続けて書く行の数。
const LAST_LINES: u64 = 500;

/// わざと起こす異常と、見つけたときの説明に含まれる語。
const FAULTS: [(&str, &str); 10] = [
    ("gap", "欠けた"),
    ("duplicate", "重複した"),
    ("swap", "入れ替わった"),
    ("corrupt", "中身が違う"),
    ("stall", "新しい行が届かない"),
    ("deaf", "入力が一度も処理されない"),
    ("mute", "往復の応答が無い（2 回目）"),
    ("quit", "途中で終わった"),
    ("code", "終了コードが違う"),
    ("tail", "終わりぎわの行が欠けた"),
];

/// 見つけられるはずの異常。OS 標準では、重複と書き換わりを画面の描き直しと見分けられない。
pub fn faults(backend: &Backend) -> impl Iterator<Item = (&'static str, &'static str)> {
    let inbox = matches!(backend, Backend::Inbox);
    FAULTS
        .into_iter()
        .filter(move |(name, _)| !inbox || !matches!(*name, "duplicate" | "corrupt"))
}

enum Input {
    Ping(u64),
    Position,
    Quit(u8),
    Unexpected,
}

/// 届いた文字の先頭から、そろった指示か応答を 1 つ取り出す。
fn take_input(typed: &mut Vec<u8>) -> Option<Input> {
    let end = match typed.first()? {
        0x1b => b'R',
        _ => b';',
    };
    let Some(at) = typed.iter().position(|&b| b == end) else {
        return (typed.len() > 32).then_some(Input::Unexpected);
    };
    let token: Vec<u8> = typed.drain(..=at).collect();
    let body = std::str::from_utf8(&token[1..at]).unwrap_or_default();
    Some(match token[0] {
        0x1b if body.starts_with('[') && body.contains(';') => Input::Position,
        b'?' => body.parse().map_or(Input::Unexpected, Input::Ping),
        b'!' => body.parse().map_or(Input::Unexpected, Input::Quit),
        _ => Input::Unexpected,
    })
}

struct Writer {
    output: StdHandle,
    lines: Lines,
    next: u64,
    fault: String,
}

impl Writer {
    /// 続く `count` 行を作る。
    fn take(&mut self, count: u64) -> String {
        let mut out = String::new();
        for _ in 0..count {
            let raw = self.lines.get(self.next).0;
            let fault = if self.next == FAULT_AT {
                self.fault.as_str()
            } else {
                ""
            };
            match fault {
                "gap" => {}
                "duplicate" => out.push_str(&raw.repeat(2)),
                "swap" => {
                    self.next += 1;
                    out.push_str(&self.lines.get(self.next).0);
                    out.push_str(&raw);
                }
                "corrupt" => out.push_str(&raw.replace(':', ":x")),
                _ => out.push_str(&raw),
            }
            self.next += 1;
        }
        out
    }

    /// 書き方を混ぜて出す。大半は 1 行ずつで、ときどきまとめて書く。返り値は書いたバイト数。
    fn step(&mut self) -> std::io::Result<usize> {
        let shape = mix(self.lines.seed ^ 1, self.next) % 64;
        let text = match shape {
            0 => {
                let mut text = String::new();
                while text.len() < 64 * 1024 {
                    text += &self.take(16);
                }
                text
            }
            1..=8 => self.take(20),
            _ => self.take(1),
        };
        let bytes = text.as_bytes();
        match shape {
            1..=4 => {
                let wide: Vec<u16> = text.encode_utf16().collect();
                let mut rest = wide.as_slice();
                while !rest.is_empty() {
                    rest = &rest[self.output.write_console_once(rest)?..];
                }
            }
            // 1 つの行を 2 回に分ける。区切りは、UTF-8 の文字や制御シーケンスの途中にも来る。
            9..=16 => {
                let (first, rest) = bytes.split_at(bytes.len() / 2);
                self.output.write_all(first)?;
                self.output.write_all(rest)?;
            }
            _ => {
                self.output.write_all(bytes)?;
            }
        }
        Ok(bytes.len())
    }
}

/// 同じ端末で、すぐ終わるプロセスを 1 つ動かす。シェルからコマンドを実行する場合にあたる。
fn visit() -> std::io::Result<bool> {
    let exe = std::env::current_exe()?;
    Ok(std::process::Command::new(exe).arg(ARG).status()?.success())
}

pub fn run(args: &[String]) -> u8 {
    if args.is_empty() {
        let attached = std_handle(Std::Out).and_then(StdHandle::console_mode);
        return u8::from(attached.is_none());
    }
    let [backend, seed, rate, burst, fault] = args else {
        return 2;
    };
    let (Ok(seed), Ok(rate), Ok(burst)) = (seed.parse(), rate.parse(), burst.parse()) else {
        return 2;
    };
    let inbox = backend == "inbox";
    write_lines(Lines { seed, inbox }, rate, burst, fault.clone()).unwrap_or(5)
}

fn write_lines(lines: Lines, rate: f64, burst: f64, fault: String) -> std::io::Result<u8> {
    use windows_sys::Win32::System::Console::{
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        ENABLE_WRAP_AT_EOL_OUTPUT,
    };
    let (Some(input), Some(output)) = (std_handle(Std::In), std_handle(Std::Out)) else {
        return Ok(4);
    };
    output.set_console_mode(
        ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    )?;
    input.set_console_mode(ENABLE_VIRTUAL_TERMINAL_INPUT)?;
    set_code_pages(65001, 65001);

    let mut writer = Writer {
        output,
        lines,
        next: 0,
        fault,
    };
    let start = Instant::now();
    let (mut sent, mut typed) = (0.0, Vec::new());
    let (mut asked, mut quit) = (None, None);
    loop {
        // 始めの `burst` バイトは絞らずに書き、その後は 1 秒あたり `rate` バイトに抑える。
        let ahead = sent - burst - rate * start.elapsed().as_secs_f64();
        let stalled = writer.fault == "stall" && writer.next > FAULT_AT;
        let mut wait = Duration::ZERO;
        if ahead > 0.0 || stalled {
            wait = Duration::from_secs_f64((ahead / rate).clamp(0.001, 0.05));
        } else {
            sent += writer.step()? as f64;
        }
        if writer.fault == "quit" && writer.next > FAULT_AT {
            return Ok(9);
        }
        input.read_input_chars(wait.as_millis() as u32, &mut typed)?;
        if writer.fault == "deaf" {
            typed.clear();
        }
        while let Some(command) = take_input(&mut typed) {
            match command {
                // 親は応答を受け取ってから次の番号を送る。出力が先行しても初回には必ず答える。
                Input::Ping(id) if writer.fault == "mute" && id > 1 => {}
                Input::Ping(id) if asked.is_none() => {
                    asked = Some(id);
                    // 大きさが変わった後の最初の呼び出しでは、同梱版が端末に位置を尋ねて待つ。
                    output.cursor_and_size();
                    output.write_all(b"\x1b[6n")?;
                }
                Input::Position if asked.is_some() => {
                    let id = asked.take().unwrap_or_default();
                    output.write_all(format!("@{id};\r\n").as_bytes())?;
                    if id % VISIT_EVERY == 0 && !visit()? {
                        return Ok(6);
                    }
                }
                Input::Quit(code) => quit = Some(code),
                Input::Ping(_) | Input::Position | Input::Unexpected => {
                    return Ok(UNEXPECTED_INPUT);
                }
            }
        }
        // 異常を起こす指定があれば、起こす前には終わらない。
        if let (Some(code), None) = (quit, asked)
            && (writer.fault.is_empty() || writer.next > FAULT_AT)
        {
            let mut text = writer.take(LAST_LINES);
            let count = writer.next + u64::from(writer.fault == "tail");
            text.push_str(&format!("={count};\r\n"));
            output.write_all(text.as_bytes())?;
            return Ok(code + u8::from(writer.fault == "code"));
        }
    }
}
