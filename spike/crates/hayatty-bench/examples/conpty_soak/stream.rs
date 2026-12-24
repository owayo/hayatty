//! 書き手が出す行と、端末に届いた出力の照合。

use std::fmt::Write as _;

/// 種から決まる乱数。書き手と照合の側が、同じ並びを作る。
pub fn mix(seed: u64, n: u64) -> u64 {
    let mut z = seed ^ n.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

const JAPANESE: [&str; 8] = [
    "端末",
    "日本語の行",
    "かな",
    "ｶﾅ",
    "罫線─│┐",
    "出力○",
    "漢字",
    "続く。",
];

/// 番号つきの行の並び。
#[derive(Clone, Copy)]
pub struct Lines {
    pub seed: u64,
    /// OS 標準に出す行か。折り返す行の右端の文字を 2 回送ってくるので、画面の幅に収まる行だけにする。
    pub inbox: bool,
}

impl Lines {
    /// `n` 番目の行。色などの指定を含む書き込む内容と、画面に出る文字を返す。
    ///
    /// `#`、`@`、`=`、`;` は区切りに使う。空白は入れない。OS 標準は、描き直すときに空白を増減させる。
    pub fn get(self, n: u64) -> (String, String) {
        let random = mix(self.seed, n);
        let mut text = format!("#{n}:");
        let mut raw = String::new();
        let (mut pieces, frame) = match random % 8 {
            0 | 1 => (1, false),
            2..=5 => (4 + (random >> 8) % 8, false),
            // 画面の幅を超えて折り返す行。
            6 => (60, false),
            // 同期出力の枠に入れ、タイトルも変える行。
            _ => (10, true),
        };
        if self.inbox {
            pieces = pieces.min(6);
        }
        if frame {
            let _ = write!(raw, "\x1b[?2026h\x1b]0;{n}\x07");
        }
        raw.push_str(&text);
        for i in 0..pieces {
            let v = mix(random, i);
            let _ = match v % 4 {
                0 => write!(raw, "\x1b[38;5;{}m", (v >> 8) as u8),
                1 => write!(raw, "\x1b[48;2;{};80;120m", (v >> 8) as u8),
                2 => write!(raw, "\x1b[1;32m"),
                _ => Ok(()),
            };
            let piece = if v & 16 == 0 {
                JAPANESE[(v >> 16) as usize % JAPANESE.len()].to_string()
            } else {
                format!("{:x}", v >> 40)
            };
            raw.push_str(&piece);
            text.push_str(&piece);
            raw.push_str("\x1b[m");
        }
        raw.push(';');
        text.push(';');
        if frame {
            raw.push_str("\x1b[?2026l");
        }
        raw.push_str("\r\n");
        // 代替画面に出す行。OS 標準は、すぐに戻ると中身を送らない。
        if !self.inbox && random.is_multiple_of(61) {
            raw = format!("\x1b[?1049h{raw}\x1b[?1049l");
        }
        (raw, text)
    }
}

#[derive(Clone, Copy)]
enum Escape {
    Text,
    Start,
    CsiStart,
    Csi,
    String,
    StringEnd,
}

/// OS 標準が大きさの変更後に描き直す行の上限。画面に出ている行だけが、もう一度届く。
const REPAINTED: u64 = 64;

/// 届いた出力から制御シーケンスを除き、行が書いた順に 1 回ずつ届いたかを確かめる。
///
/// OS 標準は画面を描き直して送るので、改行と空白の違いと、画面に出ている行の再送を認める。
pub struct Checker {
    lines: Lines,
    escape: Escape,
    token: Vec<u8>,
    /// 次に届くはずの行。
    pub next: u64,
    /// `next` の代わりに届いた行。続く行を見て、欠けか順番の入れ替わりかを決める。
    ahead: Option<u64>,
    /// 書き手が終わる前に知らせる、書いた行の数。
    written: Option<u64>,
    /// 端末の種類の問い合わせ（DA1）が届いたか。書き手は送らない。同梱版は、始まりに必ず送ってくる。
    pub greeted: bool,
}

impl Checker {
    pub fn new(lines: Lines) -> Self {
        Checker {
            lines,
            escape: Escape::Text,
            token: Vec::new(),
            next: 0,
            ahead: None,
            written: None,
            greeted: false,
        }
    }

    /// 往復の応答が届いたら、その番号を `pong` に渡す。
    pub fn feed(&mut self, bytes: &[u8], mut pong: impl FnMut(u64)) -> Result<(), String> {
        for &b in bytes {
            self.escape = match (self.escape, b) {
                (Escape::Text, 0x1b) => Escape::Start,
                (Escape::Text, _) => {
                    self.visible(b, &mut pong)?;
                    Escape::Text
                }
                (Escape::Start, b'[') => Escape::CsiStart,
                (Escape::CsiStart, b'c') => {
                    self.greeted = true;
                    Escape::Text
                }
                (Escape::CsiStart, 0x20..=0x3f) => Escape::Csi,
                (Escape::Start, b']' | b'P' | b'_' | b'^' | b'X') => Escape::String,
                (Escape::Start, 0x20..=0x2f) => Escape::Start,
                (Escape::CsiStart | Escape::Csi, 0x40..=0x7e) | (Escape::String, 7) => Escape::Text,
                (Escape::String, 0x1b) => Escape::StringEnd,
                (Escape::Start | Escape::StringEnd, _) => Escape::Text,
                (state, _) => state,
            };
        }
        Ok(())
    }

    fn visible(&mut self, b: u8, pong: &mut impl FnMut(u64)) -> Result<(), String> {
        let inbox = self.lines.inbox;
        let outside = self.token.is_empty();
        match b {
            b'\r' | b'\n' if inbox || outside => return Ok(()),
            b' ' if inbox => return Ok(()),
            b'#' | b'@' | b'=' if inbox || outside => self.token.clear(),
            0x20.. if !outside => {}
            _ if inbox => return Ok(()),
            _ => {
                return Err(format!(
                    "行 {} の前か途中に、余分な文字 {b:#04x} が届いた",
                    self.next
                ));
            }
        }
        self.token.push(b);
        if b != b';' {
            return Ok(());
        }
        let token = std::mem::take(&mut self.token);
        let text = String::from_utf8_lossy(&token);
        let (kind, rest) = text.split_at(1);
        let digits = rest.split([':', ';']).next().unwrap_or_default();
        match (kind, digits.parse()) {
            ("#", Ok(n)) => self.numbered(n, &text)?,
            ("@", Ok(id)) => pong(id),
            ("=", Ok(count)) => self.written = Some(count),
            // OS 標準の描きかけの行。続きは描き直しで届く。
            _ if inbox => {}
            _ => return Err(format!("行 {} の辺りで中身が崩れた: {text}", self.next)),
        }
        Ok(())
    }

    fn numbered(&mut self, n: u64, text: &str) -> Result<(), String> {
        if let Some(ahead) = self.ahead {
            return Err(if n == self.next {
                format!("行 {n} と {ahead} の順番が入れ替わった")
            } else {
                self.lost(ahead)
            });
        }
        if n > self.next {
            self.ahead = Some(n);
        } else if n < self.next {
            if !self.lines.inbox || n + REPAINTED < self.next {
                return Err(format!("行 {n} が重複した（次は {}）", self.next));
            }
        } else if self.lines.get(n).1 == text {
            self.next += 1;
        } else if !self.lines.inbox {
            return Err(format!("行 {n} の中身が違う: {text}"));
        }
        Ok(())
    }

    fn lost(&self, ahead: u64) -> String {
        format!("行 {} から {} が欠けた", self.next, ahead - 1)
    }

    /// 出力を終わりまで読んだ後に呼ぶ。終わりぎわの行も届いているかを確かめる。
    pub fn finish(&self) -> Result<(), String> {
        match (self.ahead, self.written) {
            (Some(ahead), _) => Err(self.lost(ahead)),
            (_, None) => Err("書き手が最後に出す印が届いていない".to_string()),
            (_, Some(written)) if written != self.next => Err(format!(
                "終わりぎわの行が欠けた（書いた {written} 行、届いた {} 行）",
                self.next
            )),
            _ => Ok(()),
        }
    }
}
