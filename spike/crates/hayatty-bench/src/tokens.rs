//! 端末への出力を、文字の連なりと制御シーケンスに切り分ける。
//!
//! 端末コアのパーサとは別に書いた、1 バイトずつ進む単純な状態機械である。記録の内訳を数えるときに、
//! コアの高速経路に頼らずに済むようにしてある。切り分けた 1 つ 1 つを、そのままコアへ流すと、
//! コアがそれをどう扱ったかを 1 つずつ確かめられる。

use hayatty_vt::width::char_width;
use hayatty_vt::{SeqKey, SeqKind};

/// CSI のパラメータ 1 つ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    pub value: u16,
    /// 前のパラメータとコロンでつながっている。
    pub sub: bool,
}

/// 文字の連なりの内訳。数は文字数、`*_bytes` はバイト数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextStats {
    pub ascii: u32,
    /// ASCII 以外で、幅が 1 の文字。
    pub narrow: u32,
    pub narrow_bytes: u32,
    /// 幅が 2 の文字。
    pub wide: u32,
    pub wide_bytes: u32,
    /// 幅が 0 の文字（結合文字、異体字セレクタ、ZWJ など）。
    pub zero: u32,
    pub zero_bytes: u32,
    /// UTF-8 で書かれた C1 制御文字（U+0080〜U+009F）。
    pub c1: u32,
    /// 画面で占めるセルの数。
    pub cells: u32,
}

/// 切り分けたものの種類。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// 表示できる文字の連なり。制御文字か、正しくないバイトの手前までが 1 つになる。
    Text(TextStats),
    /// UTF-8 として正しくないバイト（1 バイト）。
    InvalidUtf8,
    /// C0 制御文字（ESC を除く）と DEL。
    Control(u8),
    /// ESC に、中間バイトと終端バイトが続くもの。
    Esc {
        interm: [u8; 2],
        ninterm: u8,
        fin: u8,
    },
    Csi {
        private: u8,
        interm: [u8; 2],
        ninterm: u8,
        fin: u8,
        params: Vec<Param>,
        /// 印や中間バイトの位置が正しくない。
        malformed: bool,
    },
    /// `number` は、中身の先頭の番号。`bel` は、終端が BEL だったか。
    Osc { number: Option<u32>, bel: bool },
    /// DCS、APC、PM、SOS。`head` は、DCS では中間バイト、そのほかでは中身の最初のバイト。
    Str {
        kind: SeqKind,
        head: [u8; 2],
        fin: u8,
    },
    /// 終端が来ないまま打ち切られたシーケンス。
    Aborted(SeqKind),
}

impl TokenKind {
    /// エスケープシーケンス（ESC で始まるもの）か。
    pub fn is_sequence(&self) -> bool {
        !matches!(
            self,
            TokenKind::Text(_) | TokenKind::InvalidUtf8 | TokenKind::Control(_)
        )
    }

    /// 端末コアが記録に使うのと同じ形の、種類の値。文字と制御文字には無い。
    pub fn key(&self) -> Option<SeqKey> {
        Some(match self {
            TokenKind::Text(_) | TokenKind::InvalidUtf8 => return None,
            TokenKind::Control(code) => SeqKey::c0(*code),
            TokenKind::Esc { interm, fin, .. } => SeqKey::esc(*interm, *fin),
            TokenKind::Csi {
                private,
                interm,
                fin,
                ..
            } => SeqKey::csi(*private, *interm, *fin),
            TokenKind::Osc { number, .. } => SeqKey::osc(number.unwrap_or(SeqKey::NO_NUMBER)),
            TokenKind::Str { kind, head, fin } => SeqKey::string(*kind, *head, *fin),
            TokenKind::Aborted(kind) => match kind {
                SeqKind::Csi => SeqKey::csi(0, [0; 2], 0),
                SeqKind::Osc => SeqKey::osc(SeqKey::NO_NUMBER),
                SeqKind::Esc => SeqKey::esc([0; 2], 0),
                other => SeqKey::string(*other, [0; 2], 0),
            },
        })
    }
}

/// 切り分けた 1 つ。`bytes` は、元のバイト列のその部分である。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    /// 文字列（OSC、DCS など）の中で ESC が来た。
    StringEscape,
    /// DCS の、終端バイトまでの部分。
    DcsHead,
    /// DCS、APC、PM、SOS の中身。
    Str,
}

/// 切り分ける状態機械。入力は、どこで区切って渡してもよい。
pub struct Tokenizer {
    state: State,
    /// いま集めているもののバイト列。
    cur: Vec<u8>,
    text: TextStats,
    /// UTF-8 の文字の途中。あと何バイト要るかと、次のバイトに許される範囲。
    utf8_need: u8,
    utf8_lo: u8,
    utf8_hi: u8,
    utf8_cp: u32,
    utf8_start: usize,

    private: u8,
    interm: [u8; 2],
    ninterm: u8,
    params: Vec<Param>,
    cur_param: u32,
    has_digit: bool,
    next_sub: bool,
    malformed: bool,

    str_kind: SeqKind,
    str_head: [u8; 2],
    str_nhead: u8,
    str_fin: u8,
    str_first: bool,
    /// ESC が来たときにいた文字列が OSC か。
    escape_from_osc: bool,
}

impl Default for Tokenizer {
    fn default() -> Self {
        Tokenizer::new()
    }
}

impl Tokenizer {
    pub fn new() -> Self {
        Tokenizer {
            state: State::Ground,
            cur: Vec::new(),
            text: TextStats::default(),
            utf8_need: 0,
            utf8_lo: 0x80,
            utf8_hi: 0xBF,
            utf8_cp: 0,
            utf8_start: 0,
            private: 0,
            interm: [0; 2],
            ninterm: 0,
            params: Vec::new(),
            cur_param: 0,
            has_digit: false,
            next_sub: false,
            malformed: false,
            str_kind: SeqKind::Dcs,
            str_head: [0; 2],
            str_nhead: 0,
            str_fin: 0,
            str_first: true,
            escape_from_osc: false,
        }
    }

    /// まだ切り分け終えていないバイトがあるか。
    pub fn has_pending(&self) -> bool {
        !self.cur.is_empty()
    }

    fn emit(&mut self, kind: TokenKind, out: &mut Vec<Token>) {
        out.push(Token {
            kind,
            bytes: std::mem::take(&mut self.cur),
        });
    }

    /// 集めている文字の連なりを、1 つとして出す。文字の途中のバイトは、次へ持ち越す。
    fn flush_text(&mut self, out: &mut Vec<Token>) {
        if self.state != State::Ground {
            return;
        }
        let keep = if self.utf8_need != 0 {
            self.cur.split_off(self.utf8_start)
        } else {
            Vec::new()
        };
        if !self.cur.is_empty() {
            let stats = std::mem::take(&mut self.text);
            self.emit(TokenKind::Text(stats), out);
        }
        self.cur = keep;
        self.utf8_start = 0;
    }

    /// 文字の途中で、続きとして正しくないバイトが来た。そこまでのバイトを、正しくないバイトとして出す。
    fn fail_utf8(&mut self, out: &mut Vec<Token>) {
        let bad = self.cur.split_off(self.utf8_start);
        self.utf8_need = 0;
        self.flush_text(out);
        for b in bad {
            out.push(Token {
                kind: TokenKind::InvalidUtf8,
                bytes: vec![b],
            });
        }
    }

    fn count_char(&mut self, cp: u32, len: u32) {
        let c = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
        if (0x80..0xA0).contains(&cp) {
            self.text.c1 += 1;
            return;
        }
        match char_width(c) {
            0 => {
                self.text.zero += 1;
                self.text.zero_bytes += len;
            }
            2 => {
                self.text.wide += 1;
                self.text.wide_bytes += len;
                self.text.cells += 2;
            }
            _ => {
                self.text.narrow += 1;
                self.text.narrow_bytes += len;
                self.text.cells += 1;
            }
        }
    }

    fn start_sequence(&mut self, out: &mut Vec<Token>) {
        self.flush_text(out);
        self.state = State::Escape;
        self.cur.push(0x1B);
    }

    fn reset_csi(&mut self) {
        self.private = 0;
        self.interm = [0; 2];
        self.ninterm = 0;
        self.params.clear();
        self.cur_param = 0;
        self.has_digit = false;
        self.next_sub = false;
        self.malformed = false;
    }

    fn push_param(&mut self) {
        self.params.push(Param {
            value: self.cur_param.min(0xFFFF) as u16,
            sub: self.next_sub,
        });
        self.cur_param = 0;
        self.has_digit = false;
        self.next_sub = false;
    }

    fn start_string(&mut self, kind: SeqKind) {
        self.str_kind = kind;
        self.str_head = [0; 2];
        self.str_nhead = 0;
        self.str_fin = 0;
        self.str_first = true;
        self.state = if kind == SeqKind::Dcs {
            State::DcsHead
        } else {
            State::Str
        };
    }

    fn osc_number(&self) -> Option<u32> {
        // 先頭の `ESC ]` の後ろから、数字が続くところまで。
        let body = self.cur.get(2..)?;
        let digits = body.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        Some(
            body[..digits]
                .iter()
                .fold(0u32, |n, b| n * 10 + u32::from(b - b'0')),
        )
    }

    fn finish_string(&mut self, complete: bool, bel: bool, out: &mut Vec<Token>) {
        let kind = if self.escape_from_osc || self.state == State::Osc {
            if complete {
                TokenKind::Osc {
                    number: self.osc_number(),
                    bel,
                }
            } else {
                TokenKind::Aborted(SeqKind::Osc)
            }
        } else if complete {
            TokenKind::Str {
                kind: self.str_kind,
                head: self.str_head,
                fin: self.str_fin,
            }
        } else {
            TokenKind::Aborted(self.str_kind)
        };
        self.emit(kind, out);
        self.state = State::Ground;
    }

    /// 入力の終わり。集めかけのものを、打ち切られたものとして出す。
    pub fn finish(&mut self, out: &mut Vec<Token>) {
        match self.state {
            State::Ground => {
                if self.utf8_need != 0 {
                    self.fail_utf8(out);
                }
                self.flush_text(out);
            }
            State::Escape | State::EscapeIntermediate => {
                self.emit(TokenKind::Aborted(SeqKind::Esc), out)
            }
            State::Csi => self.emit(TokenKind::Aborted(SeqKind::Csi), out),
            State::Osc => self.emit(TokenKind::Aborted(SeqKind::Osc), out),
            State::StringEscape if self.escape_from_osc => {
                self.emit(TokenKind::Aborted(SeqKind::Osc), out)
            }
            State::StringEscape | State::DcsHead | State::Str => {
                self.emit(TokenKind::Aborted(self.str_kind), out)
            }
        }
        self.state = State::Ground;
    }

    /// バイト列を読んで、切り分け終えたものを `out` に足す。
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<Token>) {
        for &b in input {
            self.step(b, out);
        }
        // 文字の連なりは、入力の区切りでいったん出す。1 回の読み取りが 1 つの連なりを超えない。
        self.flush_text(out);
    }

    fn step(&mut self, b: u8, out: &mut Vec<Token>) {
        match self.state {
            State::Ground => self.ground(b, out),
            State::Escape => {
                match b {
                    0x1B => {
                        // ESC が続いた。前の ESC は打ち切られた。
                        self.emit(TokenKind::Aborted(SeqKind::Esc), out);
                        self.cur.push(b);
                    }
                    0x18 | 0x1A => {
                        self.cur.push(b);
                        self.emit(TokenKind::Aborted(SeqKind::Esc), out);
                        self.state = State::Ground;
                    }
                    0x00..=0x1F => self.embedded_control(b, out),
                    b'[' => {
                        self.cur.push(b);
                        self.reset_csi();
                        self.state = State::Csi;
                    }
                    b']' => {
                        self.cur.push(b);
                        self.state = State::Osc;
                    }
                    b'P' | b'X' | b'^' | b'_' => {
                        self.cur.push(b);
                        self.start_string(match b {
                            b'P' => SeqKind::Dcs,
                            b'X' => SeqKind::Sos,
                            b'^' => SeqKind::Pm,
                            _ => SeqKind::Apc,
                        });
                    }
                    0x20..=0x2F => {
                        self.cur.push(b);
                        self.interm = [b, 0];
                        self.ninterm = 1;
                        self.state = State::EscapeIntermediate;
                    }
                    0x30..=0x7E => {
                        self.cur.push(b);
                        self.emit(
                            TokenKind::Esc {
                                interm: [0; 2],
                                ninterm: 0,
                                fin: b,
                            },
                            out,
                        );
                        self.state = State::Ground;
                    }
                    // DEL と 0x80 以上は、読み飛ばす。
                    _ => self.cur.push(b),
                }
            }
            State::EscapeIntermediate => match b {
                0x1B => {
                    self.emit(TokenKind::Aborted(SeqKind::Esc), out);
                    self.cur.push(b);
                    self.state = State::Escape;
                }
                0x18 | 0x1A => {
                    self.cur.push(b);
                    self.emit(TokenKind::Aborted(SeqKind::Esc), out);
                    self.state = State::Ground;
                }
                0x00..=0x1F => self.embedded_control(b, out),
                0x20..=0x2F => {
                    self.cur.push(b);
                    if self.ninterm < 2 {
                        self.interm[usize::from(self.ninterm)] = b;
                    }
                    self.ninterm = self.ninterm.saturating_add(1);
                }
                0x30..=0x7E => {
                    self.cur.push(b);
                    let (interm, ninterm) = (self.interm, self.ninterm);
                    self.emit(
                        TokenKind::Esc {
                            interm,
                            ninterm,
                            fin: b,
                        },
                        out,
                    );
                    self.state = State::Ground;
                }
                _ => self.cur.push(b),
            },
            State::Csi => match b {
                0x1B => {
                    self.emit(TokenKind::Aborted(SeqKind::Csi), out);
                    self.cur.push(b);
                    self.state = State::Escape;
                }
                0x18 | 0x1A => {
                    self.cur.push(b);
                    self.emit(TokenKind::Aborted(SeqKind::Csi), out);
                    self.state = State::Ground;
                }
                0x00..=0x1F => self.embedded_control(b, out),
                b'0'..=b'9' => {
                    self.cur.push(b);
                    self.cur_param = (self.cur_param * 10 + u32::from(b - b'0')).min(0xFFFF);
                    self.has_digit = true;
                    if self.ninterm != 0 {
                        self.malformed = true;
                    }
                }
                b';' | b':' => {
                    self.cur.push(b);
                    if self.ninterm != 0 {
                        self.malformed = true;
                    }
                    self.push_param();
                    self.next_sub = b == b':';
                }
                0x3C..=0x3F => {
                    self.cur.push(b);
                    let at_start = self.params.is_empty()
                        && !self.has_digit
                        && self.ninterm == 0
                        && self.private == 0;
                    if at_start {
                        self.private = b;
                    } else {
                        self.malformed = true;
                    }
                }
                0x20..=0x2F => {
                    self.cur.push(b);
                    if self.ninterm < 2 {
                        self.interm[usize::from(self.ninterm)] = b;
                    }
                    self.ninterm = self.ninterm.saturating_add(1);
                }
                0x40..=0x7E => {
                    self.cur.push(b);
                    if self.has_digit || !self.params.is_empty() {
                        self.push_param();
                    }
                    let kind = TokenKind::Csi {
                        private: self.private,
                        interm: self.interm,
                        ninterm: self.ninterm,
                        fin: b,
                        params: std::mem::take(&mut self.params),
                        malformed: self.malformed,
                    };
                    self.emit(kind, out);
                    self.state = State::Ground;
                }
                _ => self.cur.push(b),
            },
            State::Osc => match b {
                0x07 => {
                    self.cur.push(b);
                    self.escape_from_osc = false;
                    self.finish_string(true, true, out);
                }
                0x1B => {
                    self.escape_from_osc = true;
                    self.state = State::StringEscape;
                }
                0x18 | 0x1A => {
                    self.cur.push(b);
                    self.escape_from_osc = false;
                    self.finish_string(false, false, out);
                }
                _ => self.cur.push(b),
            },
            State::DcsHead => match b {
                0x1B => {
                    self.escape_from_osc = false;
                    self.state = State::StringEscape;
                }
                0x18 | 0x1A => {
                    self.cur.push(b);
                    self.finish_string(false, false, out);
                }
                0x20..=0x2F => {
                    self.cur.push(b);
                    if self.str_nhead < 2 {
                        self.str_head[usize::from(self.str_nhead)] = b;
                    }
                    self.str_nhead = self.str_nhead.saturating_add(1);
                }
                0x40..=0x7E => {
                    self.cur.push(b);
                    self.str_fin = b;
                    self.state = State::Str;
                    self.str_first = false;
                }
                _ => self.cur.push(b),
            },
            State::Str => match b {
                0x1B => {
                    self.escape_from_osc = false;
                    self.state = State::StringEscape;
                }
                0x18 | 0x1A => {
                    self.cur.push(b);
                    self.finish_string(false, false, out);
                }
                _ => {
                    self.cur.push(b);
                    if self.str_first && self.str_kind != SeqKind::Dcs {
                        self.str_head[0] = b;
                        self.str_first = false;
                    }
                }
            },
            State::StringEscape => {
                if b == b'\\' {
                    self.cur.push(0x1B);
                    self.cur.push(b);
                    self.finish_string(true, false, out);
                    self.escape_from_osc = false;
                } else {
                    // 文字列は打ち切られた。この ESC から、新しいシーケンスが始まる。
                    self.finish_string(false, false, out);
                    self.escape_from_osc = false;
                    self.state = State::Escape;
                    self.cur.push(0x1B);
                    self.step(b, out);
                }
            }
        }
    }

    /// ESC や CSI の途中に来た C0 制御文字。その場で実行されるので、別のものとして先に出す。
    fn embedded_control(&mut self, b: u8, out: &mut Vec<Token>) {
        out.push(Token {
            kind: TokenKind::Control(b),
            bytes: vec![b],
        });
    }

    fn ground(&mut self, b: u8, out: &mut Vec<Token>) {
        if self.utf8_need != 0 {
            if b < self.utf8_lo || b > self.utf8_hi {
                self.fail_utf8(out);
                // このバイトは、新しい文字の始まりとして読み直す。
                self.ground(b, out);
                return;
            }
            self.cur.push(b);
            self.utf8_cp = (self.utf8_cp << 6) | u32::from(b & 0x3F);
            self.utf8_lo = 0x80;
            self.utf8_hi = 0xBF;
            self.utf8_need -= 1;
            if self.utf8_need == 0 {
                let len = (self.cur.len() - self.utf8_start) as u32;
                self.count_char(self.utf8_cp, len);
            }
            return;
        }
        match b {
            0x1B => self.start_sequence(out),
            0x00..=0x1F | 0x7F => {
                self.flush_text(out);
                out.push(Token {
                    kind: TokenKind::Control(b),
                    bytes: vec![b],
                });
            }
            0x20..=0x7E => {
                self.cur.push(b);
                self.text.ascii += 1;
                self.text.cells += 1;
            }
            _ => {
                let (need, lo, hi, cp) = match b {
                    0xC2..=0xDF => (1, 0x80, 0xBF, u32::from(b & 0x1F)),
                    0xE0 => (2, 0xA0, 0xBF, u32::from(b & 0x0F)),
                    0xE1..=0xEC | 0xEE..=0xEF => (2, 0x80, 0xBF, u32::from(b & 0x0F)),
                    0xED => (2, 0x80, 0x9F, u32::from(b & 0x0F)),
                    0xF0 => (3, 0x90, 0xBF, u32::from(b & 0x07)),
                    0xF1..=0xF3 => (3, 0x80, 0xBF, u32::from(b & 0x07)),
                    0xF4 => (3, 0x80, 0x8F, u32::from(b & 0x07)),
                    _ => {
                        // 先頭に来られないバイト。
                        self.flush_text(out);
                        out.push(Token {
                            kind: TokenKind::InvalidUtf8,
                            bytes: vec![b],
                        });
                        return;
                    }
                };
                self.utf8_start = self.cur.len();
                self.cur.push(b);
                self.utf8_need = need;
                self.utf8_lo = lo;
                self.utf8_hi = hi;
                self.utf8_cp = cp;
            }
        }
    }
}

/// バイト列の全体を切り分ける。
pub fn tokenize(input: &[u8]) -> Vec<Token> {
    let mut t = Tokenizer::new();
    let mut out = Vec::new();
    t.feed(input, &mut out);
    t.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &[u8]) -> Vec<TokenKind> {
        tokenize(input).into_iter().map(|t| t.kind).collect()
    }

    fn text(ascii: u32, narrow: u32, wide: u32, zero: u32) -> TokenKind {
        // バイト数は、試験で使う文字に合わせて決め打ちする（幅 1 は 2 バイト、幅 2 と幅 0 は 3 バイト）。
        TokenKind::Text(TextStats {
            ascii,
            narrow,
            narrow_bytes: narrow * 2,
            wide,
            wide_bytes: wide * 3,
            zero,
            zero_bytes: zero * 3,
            c1: 0,
            cells: ascii + narrow + wide * 2,
        })
    }

    fn csi(private: u8, interm: [u8; 2], fin: u8, params: &[(u16, bool)]) -> TokenKind {
        TokenKind::Csi {
            private,
            interm,
            ninterm: interm.iter().filter(|&&b| b != 0).count() as u8,
            fin,
            params: params
                .iter()
                .map(|&(value, sub)| Param { value, sub })
                .collect(),
            malformed: false,
        }
    }

    #[test]
    fn text_controls_and_sequences_are_separated() {
        let input = "ab\r\n\x1b[1;31mé日本\u{FE0F}\x1b[0m\x07\x1b]0;title\x07\x1b(B\x1b=x";
        assert_eq!(
            kinds(input.as_bytes()),
            vec![
                text(2, 0, 0, 0),
                TokenKind::Control(b'\r'),
                TokenKind::Control(b'\n'),
                csi(0, [0; 2], b'm', &[(1, false), (31, false)]),
                text(0, 1, 2, 1),
                csi(0, [0; 2], b'm', &[(0, false)]),
                TokenKind::Control(0x07),
                TokenKind::Osc {
                    number: Some(0),
                    bel: true
                },
                TokenKind::Esc {
                    interm: [b'(', 0],
                    ninterm: 1,
                    fin: b'B'
                },
                TokenKind::Esc {
                    interm: [0; 2],
                    ninterm: 0,
                    fin: b'='
                },
                text(1, 0, 0, 0),
            ]
        );
        // バイト列をつなげると、元に戻る。
        let joined: Vec<u8> = tokenize(input.as_bytes())
            .into_iter()
            .flat_map(|t| t.bytes)
            .collect();
        assert_eq!(joined, input.as_bytes());
    }

    #[test]
    fn csi_parameters_marks_and_intermediates() {
        assert_eq!(
            kinds(b"\x1b[?25;1049h\x1b[38:2::1:2:3m\x1b[?2026$p\x1b[2 q\x1b[>0q\x1b[m\x1b[;5H"),
            vec![
                csi(b'?', [0; 2], b'h', &[(25, false), (1049, false)]),
                csi(
                    0,
                    [0; 2],
                    b'm',
                    &[
                        (38, false),
                        (2, true),
                        (0, true),
                        (1, true),
                        (2, true),
                        (3, true)
                    ]
                ),
                csi(b'?', [b'$', 0], b'p', &[(2026, false)]),
                csi(0, [b' ', 0], b'q', &[(2, false)]),
                csi(b'>', [0; 2], b'q', &[(0, false)]),
                csi(0, [0; 2], b'm', &[]),
                csi(0, [0; 2], b'H', &[(0, false), (5, false)]),
            ]
        );
        // 印が先頭に無い CSI は、形が正しくない。
        assert!(matches!(
            kinds(b"\x1b[1?h")[0],
            TokenKind::Csi {
                malformed: true,
                ..
            }
        ));
    }

    #[test]
    fn strings_end_with_st_or_bel() {
        assert_eq!(
            kinds(b"\x1b]133;A\x1b\\\x1bP$qm\x1b\\\x1bP+q544e\x1b\\\x1b_Gi=1\x1b\\\x1b^x\x1b\\\x1bPq#0\x1b\\"),
            vec![
                TokenKind::Osc {
                    number: Some(133),
                    bel: false
                },
                TokenKind::Str {
                    kind: SeqKind::Dcs,
                    head: [b'$', 0],
                    fin: b'q'
                },
                TokenKind::Str {
                    kind: SeqKind::Dcs,
                    head: [b'+', 0],
                    fin: b'q'
                },
                TokenKind::Str {
                    kind: SeqKind::Apc,
                    head: [b'G', 0],
                    fin: 0
                },
                TokenKind::Str {
                    kind: SeqKind::Pm,
                    head: [b'x', 0],
                    fin: 0
                },
                TokenKind::Str {
                    kind: SeqKind::Dcs,
                    head: [0; 2],
                    fin: b'q'
                },
            ]
        );
    }

    #[test]
    fn interrupted_sequences_are_reported_as_aborted() {
        assert_eq!(
            kinds(b"\x1b[1;\x1b[2J\x1b]0;t\x1b[m\x1b[3\x18a\x1bP1\x1ab\x1b"),
            vec![
                TokenKind::Aborted(SeqKind::Csi),
                csi(0, [0; 2], b'J', &[(2, false)]),
                TokenKind::Aborted(SeqKind::Osc),
                csi(0, [0; 2], b'm', &[]),
                TokenKind::Aborted(SeqKind::Csi),
                text(1, 0, 0, 0),
                TokenKind::Aborted(SeqKind::Dcs),
                text(1, 0, 0, 0),
                TokenKind::Aborted(SeqKind::Esc),
            ]
        );
    }

    #[test]
    fn controls_inside_a_sequence_come_out_first() {
        let tokens = tokenize(b"\x1b[3\n1mx");
        assert_eq!(tokens[0].kind, TokenKind::Control(b'\n'));
        assert_eq!(tokens[1].kind, csi(0, [0; 2], b'm', &[(31, false)]));
        assert_eq!(tokens[1].bytes, b"\x1b[31m");
        assert_eq!(tokens[2].kind, text(1, 0, 0, 0));
    }

    #[test]
    fn invalid_utf8_is_reported_byte_by_byte() {
        assert_eq!(
            kinds(b"a\xffb\xe3\x81c\xc0\xafd\xed\xa0\x80"),
            vec![
                text(1, 0, 0, 0),
                TokenKind::InvalidUtf8,
                text(1, 0, 0, 0),
                TokenKind::InvalidUtf8,
                TokenKind::InvalidUtf8,
                text(1, 0, 0, 0),
                TokenKind::InvalidUtf8,
                TokenKind::InvalidUtf8,
                text(1, 0, 0, 0),
                TokenKind::InvalidUtf8,
                TokenKind::InvalidUtf8,
                TokenKind::InvalidUtf8,
            ]
        );
        // 入力の終わりで文字が途中なら、正しくないバイトになる。
        assert_eq!(
            kinds(b"x\xe6\x97"),
            vec![
                text(1, 0, 0, 0),
                TokenKind::InvalidUtf8,
                TokenKind::InvalidUtf8
            ]
        );
    }

    #[test]
    fn splitting_the_input_gives_the_same_sequences() {
        let input =
            "ab日本\x1b[1;31mé\x1b]0;タイトル\x1b\\\x1bP$qm\x1b\\x\r\n\x1b[?25l終わり".as_bytes();
        let whole = tokenize(input);
        for cut in 0..=input.len() {
            let mut t = Tokenizer::new();
            let mut out = Vec::new();
            t.feed(&input[..cut], &mut out);
            t.feed(&input[cut..], &mut out);
            t.finish(&mut out);
            // 文字の連なりは、入力の区切りで 2 つに分かれる。シーケンスは分かれない。
            let seqs = |tokens: &[Token]| -> Vec<Token> {
                tokens
                    .iter()
                    .filter(|t| !matches!(t.kind, TokenKind::Text(_)))
                    .cloned()
                    .collect()
            };
            assert_eq!(seqs(&out), seqs(&whole), "cut={cut}");
            let joined: Vec<u8> = out.iter().flat_map(|t| t.bytes.clone()).collect();
            assert_eq!(joined, input, "cut={cut}");
            let cells = |tokens: &[Token]| -> u32 {
                tokens
                    .iter()
                    .map(|t| match &t.kind {
                        TokenKind::Text(s) => s.cells,
                        _ => 0,
                    })
                    .sum()
            };
            assert_eq!(cells(&out), cells(&whole), "cut={cut}");
        }
    }

    #[test]
    fn keys_match_the_form_the_core_uses() {
        let key = |input: &[u8]| tokenize(input)[0].kind.key().unwrap().label();
        assert_eq!(key(b"\x1b[?25h"), "CSI ? h");
        assert_eq!(key(b"\x1b[2 q"), "CSI SP q");
        assert_eq!(key(b"\x1b]133;A\x07"), "OSC 133");
        assert_eq!(key(b"\x1b(0"), "ESC ( 0");
        assert_eq!(key(b"\x1bP$qm\x1b\\"), "DCS $ q");
        assert_eq!(key(b"\x07"), "C0 BEL");
        assert!(tokenize(b"abc")[0].kind.key().is_none());
    }
}
