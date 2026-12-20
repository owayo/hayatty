//! 記録のときに、入力を自動で送るための台本。
//!
//! 1 行に 1 つの手順を書く。`#` で始まる行と空行は読み飛ばす。
//!
//! | 手順 | 内容 |
//! |---|---|
//! | `wait-quiet <ms> [上限 ms]` | 出力が `<ms>` だけ途切れるまで待つ。上限（既定 30000）を過ぎたら先へ進む |
//! | `wait-text "<文字列>" [上限 ms]` | 画面にその文字列が現れるまで待つ。上限（既定 30000）を過ぎたら先へ進む |
//! | `expect "<文字列>" [上限 ms]` | 画面にその文字列が現れるまで待つ。上限（既定 30000）を過ぎたら、記録を打ち切る |
//! | `expect-gone "<文字列>" [上限 ms]` | 画面からその文字列が消えるまで待つ。上限（既定 30000）を過ぎたら、記録を打ち切る |
//! | `forbid "<文字列>"` | この手順より後で、画面にその文字列が現れたら、それより後は何も送らずに記録を打ち切る |
//! | `send "<文字列>"` | 文字列を、まとめて送る |
//! | `type "<文字列>" [間隔 ms]` | 文字列を、1 文字ずつ送る。間隔の既定は 40 |
//! | `key <名前> [回数]` | キーを送る。`Enter`、`Tab`、`Esc`、`Up`、`Down`、`Left`、`Right`、`Home`、`End`、`Backspace`、`Delete`、`PageUp`、`PageDown`、`Space`、`Ctrl+<英字>`、`Ctrl+Space`。回数を書くと、30 ms おきに繰り返す |
//! | `resize <列> <行>` | 画面の大きさを変える |
//! | `sleep <ms>` | 待つ |
//! | `stop` | 記録を終える |
//!
//! 文字列の中では、`\r`、`\n`、`\t`、`\e`（ESC）、`\\`、`\"`、`\xNN` が使える。
//!
//! `wait-quiet` と `wait-text` は、上限を過ぎても先へ進む。相手が想定と違う画面を出している
//! ときにも、次の入力を送ってしまう。確認の問いかけ（信頼するか、許可するか、など）を出し得る
//! プログラムを相手にするときは、入力の前に `expect` を置き、出てはいけない文字列を `forbid` で
//! 並べる。打ち切った記録は、画面の写し（打ち切った時点のもの）を見れば、何が出ていたかが分かる。
//!
//! 見張りの決まりは、次のとおり。
//!
//! - `forbid` の文字列は、出力を画面へ反映するたびに探す。一度見つけたら、次の出力で画面から
//!   消えても、見つけたままにする。見つけた後は、台本の入力も、問い合わせへの応答も送らない。
//! - 入力を送る手順と、`expect`・`expect-gone`・`wait-text` の成立は、画面が最新のときにだけ進む。
//!   届いている出力を全部反映してあり、端末の実装がためているぶん（閉じていない同期出力の枠）も
//!   無いときである。
//! - 入力を書けなかったときと、画面の大きさを変えられなかったときも、打ち切る。
//!
//! 見張りには、限りがある。
//!
//! - 画面を確かめてから入力を書くまでの間に、相手が画面を変えた場合は、防げない。相手が何かを
//!   している途中には、入力を送らない台本にすること。入力の前に、待ち受けの状態を示す文字列を
//!   `expect` で確かめる。
//! - 1 回の読み取りの中で、文字列が現れて消えた場合は、見つからない。
//! - 文字列は、1 行の中と、隣り合う 2 行をつないだものから探す。3 行以上にまたがる文字列と、
//!   見た目が同じで符号の違う文字列は、見つからない。短い文字列を選ぶこと。
//! - `expect-gone` は、文字列が一度も現れていなくても成立する。

use hayatty_pty::sha256;

/// 手順。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    WaitQuiet {
        quiet_ms: u64,
        timeout_ms: u64,
    },
    WaitText {
        text: String,
        timeout_ms: u64,
    },
    /// 文字列が現れるまで待つ。時間切れなら、記録を打ち切る。
    Expect {
        text: String,
        timeout_ms: u64,
    },
    /// 文字列が消えるまで待つ。時間切れなら、記録を打ち切る。
    ExpectGone {
        text: String,
        timeout_ms: u64,
    },
    /// 以後、文字列が画面に現れたら、記録を打ち切る。
    Forbid {
        text: String,
    },
    Send {
        bytes: Vec<u8>,
    },
    Type {
        text: String,
        interval_ms: u64,
    },
    Key {
        name: String,
        bytes: Vec<u8>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Sleep {
        ms: u64,
    },
    Stop,
}

impl Step {
    /// 記録に残す説明。送る文字列の中身は書かない。
    pub fn describe(&self) -> String {
        match self {
            Step::WaitQuiet {
                quiet_ms,
                timeout_ms,
            } => format!("wait-quiet {quiet_ms} {timeout_ms}"),
            Step::WaitText { text, timeout_ms } => {
                format!("wait-text ({} 文字) {timeout_ms}", text.chars().count())
            }
            Step::Expect { text, timeout_ms } => {
                format!("expect ({} 文字) {timeout_ms}", text.chars().count())
            }
            Step::ExpectGone { text, timeout_ms } => {
                format!("expect-gone ({} 文字) {timeout_ms}", text.chars().count())
            }
            Step::Forbid { text } => format!("forbid ({} 文字)", text.chars().count()),
            Step::Send { bytes } => format!("send ({} バイト)", bytes.len()),
            Step::Type { text, interval_ms } => {
                format!("type ({} 文字) {interval_ms}", text.chars().count())
            }
            Step::Key { name, .. } => format!("key {name}"),
            Step::Resize { cols, rows } => format!("resize {cols} {rows}"),
            Step::Sleep { ms } => format!("sleep {ms}"),
            Step::Stop => "stop".to_string(),
        }
    }
}

/// 台本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub steps: Vec<Step>,
    /// 手順ごとの、台本での行番号（1 始まり）。`steps` と同じ長さである。
    pub lines: Vec<u32>,
    /// 台本の中身の SHA-256（16 進）。同じ台本で採った記録を見分けるのに使う。
    pub id: String,
}

/// キーの名前を、送るバイト列にする。
pub fn key_bytes(name: &str) -> Option<Vec<u8>> {
    let lower = name.to_ascii_lowercase();
    let fixed: Option<&[u8]> = match lower.as_str() {
        "enter" | "return" => Some(b"\r"),
        "tab" => Some(b"\t"),
        "esc" | "escape" => Some(b"\x1b"),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "backspace" => Some(b"\x7f"),
        "delete" => Some(b"\x1b[3~"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        "space" => Some(b" "),
        _ => None,
    };
    if let Some(bytes) = fixed {
        return Some(bytes.to_vec());
    }
    // Ctrl と英字の組み合わせは、英字の下位 5 ビットになる。Ctrl と空白は NUL になる。
    let letter = lower.strip_prefix("ctrl+")?;
    if letter == "space" {
        return Some(vec![0]);
    }
    let &[c] = letter.as_bytes() else {
        return None;
    };
    c.is_ascii_lowercase().then(|| vec![c & 0x1F])
}

/// 行を、空白で区切った語に分ける。引用符で囲んだ部分は 1 語になり、エスケープを戻す。
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        let mut word = String::new();
        if first == '"' {
            chars.next();
            loop {
                match chars.next() {
                    None => return Err("引用符が閉じていない".to_string()),
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some('r') => word.push('\r'),
                        Some('n') => word.push('\n'),
                        Some('t') => word.push('\t'),
                        Some('e') => word.push('\x1b'),
                        Some('\\') => word.push('\\'),
                        Some('"') => word.push('"'),
                        Some('x') => {
                            let hex: String = chars.by_ref().take(2).collect();
                            let v = u8::from_str_radix(&hex, 16)
                                .map_err(|_| format!("\\x の後ろが 16 進 2 桁でない: {hex}"))?;
                            if v >= 0x80 {
                                return Err("\\x は 7F までしか書けない".to_string());
                            }
                            word.push(char::from(v));
                        }
                        other => {
                            return Err(format!("知らないエスケープ: \\{}", other.unwrap_or(' ')));
                        }
                    },
                    Some(c) => word.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                word.push(c);
                chars.next();
            }
        }
        out.push(word);
    }
    Ok(out)
}

/// 台本を読む。誤りがあれば、行番号つきの説明を返す。
pub fn parse(text: &str) -> Result<Script, String> {
    let mut steps = Vec::new();
    let mut lines = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |message: String| format!("{} 行目: {message}", index + 1);
        let w = words(line).map_err(at)?;
        let number = |i: usize, default: Option<u64>| -> Result<u64, String> {
            match w.get(i) {
                Some(v) => v.parse::<u64>().map_err(|_| at(format!("数でない: {v}"))),
                None => default.ok_or_else(|| at("数が足りない".to_string())),
            }
        };
        let string = |i: usize| -> Result<String, String> {
            w.get(i)
                .cloned()
                .ok_or_else(|| at("文字列が足りない".to_string()))
        };
        let step = match w[0].as_str() {
            "wait-quiet" => Step::WaitQuiet {
                quiet_ms: number(1, None)?,
                timeout_ms: number(2, Some(30_000))?,
            },
            "wait-text" => Step::WaitText {
                text: string(1)?,
                timeout_ms: number(2, Some(30_000))?,
            },
            "expect" | "expect-gone" | "forbid" => {
                let text = string(1)?;
                // 空の文字列は、どの画面にもある。見張りにならないので、誤りにする。
                if text.is_empty() {
                    return Err(at("文字列が空である".to_string()));
                }
                match w[0].as_str() {
                    "expect" => Step::Expect {
                        text,
                        timeout_ms: number(2, Some(30_000))?,
                    },
                    "expect-gone" => Step::ExpectGone {
                        text,
                        timeout_ms: number(2, Some(30_000))?,
                    },
                    _ => Step::Forbid { text },
                }
            }
            "send" => Step::Send {
                bytes: string(1)?.into_bytes(),
            },
            "type" => Step::Type {
                text: string(1)?,
                interval_ms: number(2, Some(40))?,
            },
            "key" => {
                let name = string(1)?;
                let bytes = key_bytes(&name).ok_or_else(|| at(format!("知らないキー: {name}")))?;
                // 回数が書いてあれば、間を空けて繰り返す。
                let repeat = number(2, Some(1))?.clamp(1, 1000);
                for _ in 1..repeat {
                    steps.push(Step::Key {
                        name: name.clone(),
                        bytes: bytes.clone(),
                    });
                    steps.push(Step::Sleep { ms: 30 });
                }
                Step::Key { name, bytes }
            }
            "resize" => Step::Resize {
                cols: number(1, None)?.clamp(2, 1000) as u16,
                rows: number(2, None)?.clamp(1, 1000) as u16,
            },
            "sleep" => Step::Sleep {
                ms: number(1, None)?,
            },
            "stop" => Step::Stop,
            other => return Err(at(format!("知らない手順: {other}"))),
        };
        steps.push(step);
        // `key` の繰り返しは、1 行が何個もの手順になる。どれにも、同じ行番号を付ける。
        lines.resize(steps.len(), index as u32 + 1);
    }
    Ok(Script {
        steps,
        lines,
        id: sha256::hex(&sha256::digest(text.as_bytes())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_is_read_step_by_step() {
        let text = r#"
# 始まるのを待つ
wait-text "PS " 15000
type "Get-ChildItem" 30
key Enter
wait-quiet 400
send "echo \"引用\"\r"
key Ctrl+C
key Up
resize 100 30
sleep 250
send "a\tb\e[A\x03\\"
stop
"#;
        let script = parse(text).unwrap();
        assert_eq!(
            script.steps,
            vec![
                Step::WaitText {
                    text: "PS ".to_string(),
                    timeout_ms: 15000
                },
                Step::Type {
                    text: "Get-ChildItem".to_string(),
                    interval_ms: 30
                },
                Step::Key {
                    name: "Enter".to_string(),
                    bytes: b"\r".to_vec()
                },
                Step::WaitQuiet {
                    quiet_ms: 400,
                    timeout_ms: 30_000
                },
                Step::Send {
                    bytes: "echo \"引用\"\r".as_bytes().to_vec()
                },
                Step::Key {
                    name: "Ctrl+C".to_string(),
                    bytes: vec![3]
                },
                Step::Key {
                    name: "Up".to_string(),
                    bytes: b"\x1b[A".to_vec()
                },
                Step::Resize {
                    cols: 100,
                    rows: 30
                },
                Step::Sleep { ms: 250 },
                Step::Send {
                    bytes: b"a\tb\x1b[A\x03\\".to_vec()
                },
                Step::Stop,
            ]
        );
        assert_eq!(script.id.len(), 64);
        assert_eq!(script.id, parse(text).unwrap().id);
        assert_ne!(script.id, parse("stop\n").unwrap().id);
    }

    #[test]
    fn mistakes_are_reported_with_the_line_number() {
        for (text, needle) in [
            ("wait-quiet\n", "1 行目"),
            ("\n\nkey Hyper\n", "3 行目: 知らないキー"),
            ("jump 3\n", "知らない手順"),
            ("send \"open\n", "引用符が閉じていない"),
            ("send \"\\q\"\n", "知らないエスケープ"),
            ("sleep ten\n", "数でない"),
            ("send \"\\xZZ\"\n", "16 進"),
        ] {
            let err = parse(text).unwrap_err();
            assert!(err.contains(needle), "{text:?} -> {err}");
        }
    }

    #[test]
    fn descriptions_do_not_contain_what_is_sent() {
        let script =
            parse("send \"secret-token\"\ntype \"password\" 10\nwait-text \"login:\"\n").unwrap();
        for step in &script.steps {
            let d = step.describe();
            assert!(!d.contains("secret"), "{d}");
            assert!(!d.contains("password"), "{d}");
            assert!(!d.contains("login"), "{d}");
        }
    }

    #[test]
    fn guard_steps_are_read_and_keep_their_text_out_of_the_description() {
        let script = parse(
            "expect \"ready>\" 5000\nexpect-gone \"working\"\nforbid \"Do you trust\"\nkey Left 2\nsend \"x\"\n",
        )
        .unwrap();
        assert_eq!(
            script.steps[..3],
            [
                Step::Expect {
                    text: "ready>".to_string(),
                    timeout_ms: 5000
                },
                Step::ExpectGone {
                    text: "working".to_string(),
                    timeout_ms: 30_000
                },
                Step::Forbid {
                    text: "Do you trust".to_string()
                },
            ]
        );
        for step in &script.steps[..3] {
            let d = step.describe();
            assert!(
                !d.contains("ready") && !d.contains("working") && !d.contains("trust"),
                "{d}"
            );
        }
        // 行番号は、手順ごとに付く。`key` の繰り返しは、同じ行になる。
        assert_eq!(script.lines, [1, 2, 3, 4, 4, 4, 5]);
        assert_eq!(script.lines.len(), script.steps.len());
        // 空の文字列は、見張りにならないので受け付けない。
        for text in ["expect \"\"\n", "expect-gone \"\" 10\n", "forbid \"\"\n"] {
            assert!(parse(text).unwrap_err().contains("空"), "{text:?}");
        }
        assert!(parse("forbid\n").unwrap_err().contains("文字列が足りない"));
    }

    #[test]
    fn keys_map_to_the_usual_sequences() {
        assert_eq!(key_bytes("Enter").unwrap(), b"\r");
        assert_eq!(key_bytes("ctrl+r").unwrap(), [0x12]);
        assert_eq!(key_bytes("Ctrl+D").unwrap(), [0x04]);
        assert_eq!(key_bytes("Delete").unwrap(), b"\x1b[3~");
        assert_eq!(key_bytes("Ctrl+Space").unwrap(), [0]);
        // 回数を書くと、その数だけ送る。
        let script = parse("key Left 3\n").unwrap();
        let keys = script
            .steps
            .iter()
            .filter(|s| matches!(s, Step::Key { .. }))
            .count();
        assert_eq!((keys, script.steps.len()), (3, 5));
        assert!(key_bytes("Ctrl+1").is_none());
        assert!(key_bytes("F13").is_none());
    }
}
