//! パーサ。
//!
//! DEC 互換端末の状態機械（通常、ESC、CSI、OSC、読み飛ばす文字列）に、高速経路を足したもの。
//! 通常の状態では、次の制御バイトまでを SIMD で探し、表示できる ASCII の連なりをまとめて画面へ書く。
//!
//! 状態はすべて `Parser` に持つので、入力がどこで分割されて届いても結果は変わらない。
//! 知らないシーケンスは、終わりまで読んで捨てる。捨てたものは、種類ごとに数える（[`crate::audit`]）。
//!
//! 端末への問い合わせには、解釈した順に応答を作る。応答は端末がためておき、呼び出し側が
//! [`Terminal::take_replies`] で取り出して、PTY へ書く。

use std::fmt::Write as _;
use std::io::{self, Write};

use crate::PtyBytes;
use crate::audit::{Outcome, SeqKey, SeqKind};
use crate::cell::{Cell, WidthKind};
use crate::palette::{FOREGROUND, parse_color};
use crate::row::row_flag;
use crate::scan;
use crate::style::{Color, Style, Underline, attr};
use crate::term::{Charset, MouseEncoding, MouseTracking, SizeReports, Terminal};

fn mouse_tracking_mode(mode: u16) -> Option<MouseTracking> {
    match mode {
        9 => Some(MouseTracking::X10),
        1000 => Some(MouseTracking::Buttons),
        1002 => Some(MouseTracking::Drag),
        1003 => Some(MouseTracking::Any),
        _ => None,
    }
}

fn mouse_encoding_mode(mode: u16) -> Option<MouseEncoding> {
    match mode {
        1005 => Some(MouseEncoding::Utf8),
        1006 => Some(MouseEncoding::Sgr),
        1015 => Some(MouseEncoding::Urxvt),
        1016 => Some(MouseEncoding::SgrPixels),
        _ => None,
    }
}

/// 既定値から現在の書式を再現する。DECSCA の消去保護は SGR には含めない。
fn write_sgr_reply(out: &mut impl Write, style: Style) -> io::Result<()> {
    out.write_all(b"\x1bP1$r0")?;
    for (flag, code) in [
        (attr::BOLD, b";1".as_slice()),
        (attr::DIM, b";2"),
        (attr::ITALIC, b";3"),
        (attr::UNDERLINE, b";4"),
        (attr::REVERSE, b";7"),
        (attr::HIDDEN, b";8"),
        (attr::STRIKE, b";9"),
        (attr::OVERLINE, b";53"),
    ] {
        if style.attrs & flag != 0 {
            out.write_all(code)?;
            if flag == attr::UNDERLINE && style.underline() != Underline::Single {
                write!(out, ":{}", style.underline() as u16)?;
            }
        }
    }
    for (code, color) in [(38, style.fg), (48, style.bg), (58, style.ul)] {
        match color.0.to_be_bytes() {
            [1, _, _, index] => write!(out, ";{code}:5:{index}")?,
            [2, r, g, b] => write!(out, ";{code}:2::{r}:{g}:{b}")?,
            _ => {}
        }
    }
    out.write_all(b"m\x1b\\")
}

/// CSI のパラメータの数の上限。超えた CSI は、先頭のぶんだけを使わずに、指示の全体を捨てる。
const MAX_PARAMS: usize = 32;

/// OSC の中身の長さの上限。超えた OSC は、途中までを使わずに全体を捨てる。
///
/// 製品では種類ごとに上限を変える（タイトルは数 KiB、クリップボードは 1 MiB など）。
/// この試作は OSC の中身を使わないので、1 つの値で代表させる。
pub const OSC_MAX_BYTES: usize = 4096;

/// ためておける応答のバイト数の上限。超えたぶんは捨てる。
///
/// 応答は、呼び出し側が [`Terminal::take_replies`] で取り出すまでたまる。問い合わせを大量に含む
/// 入力（壊れたファイルの表示など）で、際限なく増えないようにする。
pub const REPLY_BUFFER_MAX: usize = 4096;

/// 1 つの OSC 4 または OSC 21 で答える色の数の上限。
const MAX_PALETTE_ANSWERS: usize = 16;

// 未対応の色名は元のバイト列を返さず、パディングなしの Base64 に限る。
const OSC21_MAX_KEY: usize = 48;
const OSC21_MAX_FIELD: usize = b";unknown=".len() + (OSC21_MAX_KEY * 4).div_ceil(3);
const OSC21_MAX_REPLY: usize = b"\x1b]21\x1b\\".len() + MAX_PALETTE_ANSWERS * OSC21_MAX_FIELD;
const _: () = assert!(OSC21_MAX_FIELD >= b";foreground=rgb:ff/ff/ff".len());
const _: () = assert!(OSC21_MAX_REPLY <= REPLY_BUFFER_MAX);

// 通常は OSC 4 の 16 色分を残して PTY に渡す。1 つの CSI で 2048 を繰り返す
// 場合は、これより長い応答を作り得るため、モードの実行前にも確かめる。
const REPLY_RESERVE: usize = MAX_PALETTE_ANSWERS * b"\x1b]4;255;rgb:ffff/ffff/ffff\x1b\\".len();

fn palette_index(bytes: &[u8]) -> Option<u8> {
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// 応答を整形しながら、バッファの上限まで直接書き込む。
struct ReplyWriter<'a>(&'a mut PtyBytes);

impl std::fmt::Write for ReplyWriter<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if self.0.len() + text.len() > REPLY_BUFFER_MAX {
            return Err(std::fmt::Error);
        }
        self.0.append(text.as_bytes());
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum State {
    /// 通常。表示文字と C0 制御文字を受ける。
    Ground,
    /// ESC の直後。
    Escape,
    /// ESC の後に中間バイト（0x20〜0x2F）が来た。
    EscapeIntermediate,
    /// CSI の途中。
    Csi,
    /// OSC の中身を集めている。
    Osc,
    /// OSC の中で ESC が来た。次が `\` なら終端。
    OscEscape,
    /// DCS、SOS、PM、APC。設定の問い合わせだけを識別し、終端（ST）まで読む。
    IgnoreString,
    /// 読み飛ばす文字列の中で ESC が来た。
    IgnoreStringEscape,
}

pub(crate) struct Parser {
    pub(crate) state: State,

    // UTF-8 の途中の状態。`utf8_need` は、あと何バイト要るか。
    utf8_need: u8,
    utf8_lo: u8,
    utf8_hi: u8,
    utf8_cp: u32,

    // CSI の途中の状態。
    params: [u16; MAX_PARAMS],
    nparams: u8,
    /// i 番目のパラメータがコロンで前とつながっていれば、i 番目のビットが立つ。
    sub_mask: u32,
    cur: u32,
    has_digit: bool,
    private: u8,
    /// 中間バイトの数。ESC に続く中間バイトにも使う。中間バイトそのものは [`ParserExt`] にある。
    ninterm: u8,
    ignore: bool,

    // OSC の中身。
    osc: Vec<u8>,
    osc_overflow: bool,
}

/// XTGETTCAP は Co（色数）だけに対応する。途中で取り消せるように、
/// 終端までは各名前の照合結果を 1 ビットずつ持ち、入力そのものは残さない。
#[derive(Clone, Copy, Default)]
struct Termcap {
    colors: u8,
    count: u8,
    matched: u8,
}

impl Termcap {
    const MAX_NAMES: u8 = u8::BITS as u8;
    const CO: &[u8] = b"436f";

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.count == Self::MAX_NAMES {
                break;
            }
            if byte == b';' {
                self.finish_name();
            } else if Self::CO.get(usize::from(self.matched)) == Some(&byte.to_ascii_lowercase()) {
                self.matched += 1;
            } else {
                // 4 桁を超えた名前や一致しなかった名前は、次の区切りまで無効。
                self.matched = u8::MAX;
            }
        }
    }

    fn finish_name(&mut self) {
        if usize::from(self.matched) == Self::CO.len() {
            self.colors |= 1 << self.count;
        }
        self.count += 1;
        self.matched = 0;
    }
}

/// DECRQSS は引数のないヘッダーに続く `m`、`r`、` q` だけを受け付ける。
/// XTGETTCAP はセミコロンで区切られた名前ごとに判定する。
#[derive(Clone, Copy)]
enum StringPart {
    Head,
    OtherHead,
    Setting,
    Sgr,
    Margins,
    /// ` q` の空白まで読んだ。
    CursorHead,
    Cursor,
    Termcap(Termcap),
    /// 画像。中身は `Terminal::graphics` が受け取る。
    Graphics,
    Skip,
}

impl StringPart {
    fn dcs_body(self, head: [u8; 2], final_byte: u8) -> Self {
        match (self, head, final_byte) {
            (Self::Head, [b'$', 0], b'q') => Self::Setting,
            (Self::Head, [b'+', 0], b'q') => Self::Termcap(Termcap::default()),
            _ => Self::Skip,
        }
    }
}

/// パーサの状態のうち、めったに使わないもの。
///
/// 文字を書く経路が触る状態（[`Parser`]）とは別の場所に置く。[`Parser`] の大きさと並びを
/// 変えないためである。
pub(crate) struct ParserExt {
    /// モードごとに 2 ビット。0 は未保存、1 と 2 は DECRQM の設定・解除の値。
    pub(crate) saved_modes: u64,
    pub(crate) clipboard: crate::clipboard::Clipboard,
    pub(crate) notifications: Option<Box<crate::notification::Notifications>>,
    pub(crate) title: Option<Box<crate::title::Title>>,
    pub(crate) programs: Option<Box<crate::program::Programs>>,
    pub(crate) program_seen: bool,
    pub(crate) progress: Option<crate::Progress>,
    pub(crate) directory: Option<Box<crate::DirectoryReport>>,
    pub(crate) directory_changed: bool,
    osc_control: bool,
    /// 中間バイトの、先頭の 2 つ。`Parser::ninterm` より後ろの値は、前のシーケンスの残りである。
    interm: [u8; 2],
    /// 上限を超えて中身を捨てたときに、先に読み取っておいた OSC の番号。
    osc_number: u32,
    // 読み飛ばす文字列（DCS、SOS、PM、APC）の種類と、先頭の印。
    string_kind: SeqKind,
    string_head: [u8; 2],
    string_nhead: u8,
    string_final: u8,
    string_part: StringPart,
}

impl ParserExt {
    pub(crate) fn new() -> Self {
        ParserExt {
            saved_modes: 0,
            clipboard: Default::default(),
            notifications: None,
            title: None,
            programs: None,
            program_seen: false,
            progress: None,
            directory: None,
            directory_changed: false,
            osc_control: false,
            interm: [0; 2],
            osc_number: SeqKey::NO_NUMBER,
            string_kind: SeqKind::Dcs,
            string_head: [0; 2],
            string_nhead: 0,
            string_final: 0,
            string_part: StringPart::Skip,
        }
    }
}

impl Parser {
    pub(crate) fn new() -> Self {
        Parser {
            state: State::Ground,
            utf8_need: 0,
            utf8_lo: 0x80,
            utf8_hi: 0xBF,
            utf8_cp: 0,
            params: [0; MAX_PARAMS],
            nparams: 0,
            sub_mask: 0,
            cur: 0,
            has_digit: false,
            private: 0,
            ninterm: 0,
            ignore: false,
            osc: Vec::new(),
            osc_overflow: false,
        }
    }

    #[inline]
    fn csi_reset(&mut self) {
        self.nparams = 0;
        self.sub_mask = 0;
        self.cur = 0;
        self.has_digit = false;
        self.private = 0;
        self.ninterm = 0;
        self.ignore = false;
    }

    /// OSC の中身の先頭にある番号。数字で始まらなければ [`SeqKey::NO_NUMBER`]。
    fn osc_leading_number(&self) -> u32 {
        leading_number(&self.osc, &[])
    }

    #[inline]
    fn push_param(&mut self) {
        if usize::from(self.nparams) < MAX_PARAMS {
            self.params[usize::from(self.nparams)] = self.cur as u16;
            self.nparams += 1;
        } else {
            // パラメータが多すぎる。先頭のぶんだけで実行すると、送った側の意図と違う指示になる。
            // 終端まで読んでから、指示の全体を捨てる。
            self.ignore = true;
        }
        self.cur = 0;
        self.has_digit = false;
    }
}

/// 同じ受信データで閉じる枠は、写しを作らずに処理できる。
/// ESC は文字列や CSI の途中でも新しいシーケンスを開始する。確実に解除される
/// RIS と DEC リセットだけを拾い、それ以外の解釈は通常のパーサに任せる。
fn last_sync_end(mut bytes: &[u8]) -> Option<usize> {
    while let Some(start) = bytes.iter().rposition(|&b| b == 0x1b) {
        let seq = &bytes[start + 1..];
        bytes = &bytes[..start];
        if seq.starts_with(b"[?2026l") {
            return Some(start + 8);
        }
        if seq.starts_with(b"c") {
            return Some(start + 2);
        }
        let Some(params) = seq.strip_prefix(b"[?") else {
            continue;
        };
        let Some(end) = params
            .iter()
            .position(|b| !b.is_ascii_digit() && *b != b';')
        else {
            continue;
        };
        if params[end] != b'l' {
            continue;
        }
        // 複数モードの同時解除。パラメータが多すぎると CSI 全体が無効になる。
        let mut modes = params[..end].split(|&b| b == b';');
        if modes.clone().count() <= MAX_PARAMS && modes.any(|p| p == b"2026") {
            return Some(start + 4 + end);
        }
    }
    None
}

/// 仮名（U+3040〜30FF）か、よく使う漢字（U+4E00〜9FFF）で始まるか。濁点と半濁点を除けば、
/// 直前の文字とは必ず別の書記素になる。
fn starts_kana_or_kanji(input: &[u8]) -> bool {
    matches!(
        input,
        [0xE3, 0x81..=0x83, ..] | [0xE4, 0xB8..=0xBF, ..] | [0xE5..=0xE9, ..]
    )
}
impl Terminal {
    /// PTY から届いたバイト列を処理する。どこで区切って渡してもよい。
    pub fn feed(&mut self, input: &[u8]) {
        self.parse_input::<false>(input, &mut |_| {});
    }

    /// 応答を上限に達する前と入力の末尾で順に渡す。途中で表示を確定しない。
    pub fn feed_with_replies(&mut self, input: &[u8], mut send: impl FnMut(Vec<u8>)) {
        self.feed_with_reply_bytes(input, |bytes| send(bytes.into_vec()));
    }

    /// [`Self::feed_with_replies`] と同じ順で、短い応答はヒープに移さずに渡す。
    pub fn feed_with_reply_bytes(&mut self, input: &[u8], mut send: impl FnMut(PtyBytes)) {
        self.parse_input::<false>(input, &mut |t| send(t.take_reply_bytes()));
        if self.has_replies() {
            send(self.take_reply_bytes());
        }
    }

    /// 同期出力中なら最初の解除まで、それ以外は保留が必要な開始位置まで処理する。
    /// 消費したバイト数を返す。残りを渡す前に表示中の画面を保存できる。
    pub fn feed_display_segment(&mut self, input: &[u8]) -> usize {
        self.display_segment(input, &mut |_| {})
    }

    /// [`Self::feed_display_segment`] と同じ境界で止まり、処理済みの応答をすべて渡す。
    pub fn feed_display_segment_with_replies(
        &mut self,
        input: &[u8],
        mut send: impl FnMut(Vec<u8>),
    ) -> usize {
        self.feed_display_segment_with_reply_bytes(input, |bytes| send(bytes.into_vec()))
    }

    /// [`Self::feed_display_segment_with_replies`] と同じ境界で、短い応答はヒープに移さずに渡す。
    pub fn feed_display_segment_with_reply_bytes(
        &mut self,
        input: &[u8],
        mut send: impl FnMut(PtyBytes),
    ) -> usize {
        let used = self.display_segment(input, &mut |t| send(t.take_reply_bytes()));
        if self.has_replies() {
            send(self.take_reply_bytes());
        }
        used
    }

    fn display_segment(&mut self, input: &[u8], drain: &mut impl FnMut(&mut Self)) -> usize {
        let holding = self.modes.sync_output;
        let used = self.parse_input::<true>(input, drain);
        if holding || !self.modes.sync_output {
            return used;
        }
        let rest = &input[used..];
        let Some(end) = last_sync_end(rest) else {
            return used;
        };
        self.parse_input::<false>(&rest[..end], drain);
        debug_assert!(!self.modes.sync_output);
        used + end + self.parse_input::<true>(&rest[end..], drain)
    }

    /// 描画側の待ち時間を過ぎた場合も、モードの問い合わせに解除済みと答える。
    pub fn cancel_sync_output(&mut self) {
        self.modes.sync_output = false;
    }

    fn parse_input<const STOP_AT_SYNC: bool>(
        &mut self,
        mut input: &[u8],
        drain: &mut impl FnMut(&mut Self),
    ) -> usize {
        let initial_len = input.len();
        let sync = self.modes.sync_output;
        while !input.is_empty() {
            if self.parser.state != State::Ground {
                if self.replies.len() > REPLY_BUFFER_MAX - REPLY_RESERVE {
                    drain(self);
                }
                let used = self.advance_sequence(input, drain);
                input = &input[used..];
                if STOP_AT_SYNC && self.modes.sync_output != sync {
                    break;
                }
                continue;
            }
            if self.parser.utf8_need != 0 {
                let used = self.utf8_continue(input);
                input = &input[used..];
                continue;
            }
            // 表示できる ASCII の連なりを、まとめて画面へ書く。
            let run = scan::printable_run(input);
            if run != 0 {
                self.print_ascii(&input[..run]);
                input = &input[run..];
                if input.is_empty() {
                    break;
                }
            }
            let b = input[0];
            if b < 0x20 {
                input = &input[1..];
                // 行末の CR・LF と、表の列を区切る HT はここで直接処理する。
                match b {
                    b'\t' => self.tab_forward(1),
                    b'\r' => {
                        self.carriage_return();
                        if input.first() == Some(&b'\n') {
                            input = &input[1..];
                            self.linefeed();
                        }
                    }
                    b'\n' => self.linefeed(),
                    0x1B => {
                        // ESC [ は、状態機械を 1 バイトずつ回さずに、CSI の読み取りへ直接入る。
                        // 状態の移り方は同じなので、途中で入力が切れても結果は変わらない。
                        if input.first() == Some(&b'[') {
                            if self.replies.len() > REPLY_BUFFER_MAX - REPLY_RESERVE {
                                drain(self);
                            }
                            self.parser.csi_reset();
                            self.parser.state = State::Csi;
                            let used = self.advance_csi(&input[1..], drain);
                            input = &input[1 + used..];
                            if STOP_AT_SYNC && self.modes.sync_output != sync {
                                break;
                            }
                        } else {
                            self.parser.state = State::Escape;
                        }
                    }
                    _ => self.execute(b),
                }
            } else if b >= 0x80 {
                let used = self.print_utf8(input);
                input = &input[used..];
            } else {
                // DEL は捨てる。
                input = &input[1..];
            }
        }
        let used = initial_len - input.len();
        // 1 文字は 1 バイト以上なので、上書きで消える文字は、届いたバイト数より多くない。
        self.styles_seen.lost += used;
        used
    }

    /// 通常の出力を伴わず、BEL だけを実行する入力か。OSC 終端などは通常の解析に任せる。
    #[inline]
    pub fn is_bell_run(&self, bytes: &[u8]) -> bool {
        matches!(bytes, [0x07, rest @ ..] if self.parser.state == State::Ground
            && self.parser.utf8_need == 0 && rest.iter().all(|&b| b == 0x07))
    }

    /// タイトル、進捗、作業場所の受信では表示行を無効化しない。通常出力や別の制御列が
    /// 続いたときは、受信全体を通常の描画経路へ戻す。
    pub fn is_tab_status_run(&self, mut bytes: &[u8]) -> bool {
        // タイトルと進捗が同じ受信に混在する場合も、各 OSC の先頭で見分ける。
        fn status<'a>(mut bytes: impl Iterator<Item = &'a u8>) -> &'static [u8] {
            let (tag, second) = (bytes.next(), bytes.next());
            match tag {
                Some(b'2') => b"\x1b]2;",
                Some(b'9') if second == Some(&b'9') => b"\x1b]99;",
                Some(b'9') if cfg!(windows) && bytes.next() == Some(&b'9') => b"\x1b]9;9;",
                Some(b'9') => b"\x1b]9;4;",
                Some(b'7') if second != Some(&b';') => b"\x1b]7501;",
                Some(b'7') if cfg!(any(target_os = "macos", test)) => b"\x1b]7;",
                _ => b"\x1b]0;",
            }
        }
        // CSI 22/23 t の途中で受信が切れても、表示行や未読印を変えない。
        // 他の終端バイトや制御文字が来たら、通常の描画経路へ戻す。
        fn title_end(bytes: &[u8], mut mode: u32, mut selector: bool) -> Option<&[u8]> {
            for (i, &b) in bytes.iter().enumerate() {
                match b {
                    b'0'..=b'9' if !selector => {
                        mode = mode * 10 + u32::from(b - b'0');
                        if !matches!(mode, 0 | 2 | 22 | 23) {
                            return None;
                        }
                    }
                    b';' if !selector => selector = true,
                    b'0'..=b'2' if selector => {}
                    b't' if matches!(mode, 22 | 23) => return Some(&bytes[i + 1..]),
                    _ => return None,
                }
            }
            Some(&[])
        }
        let p = &self.parser;
        let mut head = match p.state {
            State::Ground if bytes.first() == Some(&0x1b) && p.utf8_need == 0 => None,
            State::Escape if bytes.starts_with(b"[") => {
                let Some(rest) = title_end(&bytes[1..], 0, false) else {
                    return false;
                };
                bytes = rest;
                None
            }
            State::Escape => Some(&status(bytes.iter().skip(1))[1..]),
            State::Csi if p.private == 0 && p.ninterm == 0 && p.nparams <= 1 => {
                let selector = p.nparams == 1;
                let mode = if selector {
                    u32::from(p.params[0])
                } else {
                    p.cur
                };
                let Some(rest) = title_end(bytes, mode, selector) else {
                    return false;
                };
                bytes = rest;
                None
            }
            State::Osc if !self.parser.osc_overflow => {
                let seen = &self.parser.osc;
                let prefix = status(seen.iter().chain(bytes));
                if seen.starts_with(&prefix[2..]) {
                    Some(&[][..])
                } else if prefix[2..].starts_with(seen) {
                    Some(&prefix[2 + seen.len()..])
                } else {
                    return false;
                }
            }
            State::OscEscape
                if self
                    .parser
                    .osc
                    .starts_with(&status(self.parser.osc.iter())[2..]) =>
            {
                let Some(rest) = bytes.strip_prefix(b"\\") else {
                    return false;
                };
                bytes = rest;
                None
            }
            _ => return false,
        };
        while !bytes.is_empty() {
            if head.is_none()
                && let Some(csi) = bytes.strip_prefix(b"\x1b[")
            {
                let Some(rest) = title_end(csi, 0, false) else {
                    return false;
                };
                bytes = rest;
                continue;
            }
            let prefix = head.take().unwrap_or_else(|| status(bytes.iter().skip(2)));
            let Some(body) = bytes.strip_prefix(prefix) else {
                return prefix.starts_with(bytes);
            };
            let Some(end) = body.iter().position(|&b| b < 0x20) else {
                return true;
            };
            bytes = match &body[end..] {
                [7, rest @ ..] | [27, b'\\', rest @ ..] => rest,
                [27] => return true,
                _ => return false,
            };
        }
        true
    }

    /// C0 制御文字を実行する。
    ///
    /// 通常状態の CR、LF、HT は入力ループが直接処理する。制御列の途中ではここを通る。
    #[inline(never)]
    fn execute(&mut self, b: u8) {
        match b {
            b'\n' | 0x0B | 0x0C => self.linefeed(),
            b'\r' => self.carriage_return(),
            0x08 => self.cursor_left(1),
            b'\t' => self.tab_forward(1),
            0x1B => self.parser.state = State::Escape,
            0x07 => {
                self.ring_bell();
                self.note(Outcome::Executed, || SeqKey::c0(b));
            }
            // SO で G1、SI で G0 を選ぶ。各文字集合の指定は保つ。
            0x0E | 0x0F => {
                self.charsets.active = if b == 0x0E { Charset::G1 } else { Charset::G0 };
                self.note(Outcome::Executed, || SeqKey::c0(b));
            }
            // NUL など。件数だけを数える。
            _ => self.note_c0(b),
        }
    }

    // ----- UTF-8 -----

    /// 0x80 以上のバイトで始まる部分を処理する。返り値は消費したバイト数。
    fn print_utf8(&mut self, input: &[u8]) -> usize {
        // UTF-8 は変換しない。結合文字や分割された文字でも次の ASCII に一時指定を残さない。
        self.charsets.single_shift = None;
        let mut i = 0;
        while i < input.len() && input[i] >= 0x80 {
            // 3 バイトの文字（日本語の大半）が丸ごと届いていれば、いまの行に収まるぶんをまとめて書く。
            // 受け付ける範囲は、下の状態機械と同じである。
            if input[i] & 0xF0 == 0xE0 && i + 2 < input.len() {
                i += self.print_three_byte_run::<false>(&input[i..]);
                // 続きがあれば、この区間には書けない文字である。同じ処理を繰り返さず、下へ進む。
                if i == input.len() || input[i] < 0x80 {
                    break;
                }
            }
            // ほかの文字は、別の関数でまとめて扱う。
            let used = self.print_other_utf8(&input[i..]);
            if used != 0 {
                i += used;
                continue;
            }
            // それ以外は、1 バイトずつ進める。
            self.utf8_start(input[i]);
            i += 1;
            i += self.utf8_continue(&input[i..]);
            if self.parser.utf8_need != 0 {
                // 文字の途中で入力が尽きた。続きは次の呼び出しで読む。
                break;
            }
        }
        i
    }

    /// 3 バイト文字の区間に入らない文字を書く。折り返しが要る文字、幅が 0 の文字、2 バイトと
    /// 4 バイトの文字が来る。返り値が 0 なら、1 バイトずつ進める処理に任せる。
    ///
    /// `print_utf8` に展開すると、そこを通る通常の日本語まで数 % 遅くなる。
    #[inline(never)]
    fn print_other_utf8(&mut self, input: &[u8]) -> usize {
        match *input {
            [0xc2..=0xdf, _, ..] => self.print_two_byte_run(input),
            [b0 @ 0xe0..=0xef, b1, b2, ..] if b1 & 0xc0 == 0x80 && b2 & 0xc0 == 0x80 => {
                let cp = (u32::from(b0 & 0x0f) << 12)
                    | (u32::from(b1 & 0x3f) << 6)
                    | u32::from(b2 & 0x3f);
                match char::from_u32(cp) {
                    Some(c @ ('\u{3099}' | '\u{309a}')) => {
                        self.attach_zero_width(c);
                        return 3 + self.print_voiced_run(&input[3..]);
                    }
                    Some(c @ '\u{200d}') => self.attach_zero_width(c),
                    Some(c) if cp >= 0x800 => self.print_char(c),
                    _ => return 0,
                }
                3
            }
            [0xf0..=0xff, ..] => self.print_four_byte_run(input),
            _ => 0,
        }
    }
    /// 折り返しや直前の書記素の処理が必要なら、1 文字ずつ書く処理に戻す。
    /// `separate` は、次の文字が直前のセルにつながらないと分かっているとき。
    /// 短い単語が並ぶ出力では何度も通るので、呼び出し元に展開させる。
    #[inline(always)]
    fn prepare_utf8_run(&mut self, separate: bool) -> bool {
        if self.pending_wrap() || self.insert_mode {
            return false;
        }
        // ZWJ に続く記号は直前の書記素に含まれる場合がある。
        if !separate
            && self.modes.graphemes
            && self.col > 0
            && self.meta[self.cur_phys].flags & row_flag::HAS_EXTRA != 0
            && self
                .preceding_cell()
                .is_some_and(|(_, cell)| cell.is_cluster())
        {
            return false;
        }
        if self.style_dirty {
            self.sync_style();
        }
        true
    }
    /// 2 バイト文字で始まり、途中に表示可能な ASCII を含む幅 1 の区間を書く。
    /// 不正な並びや幅 0 の文字は消費せず、次の反復で通常の復号処理に渡す。
    #[inline(never)]
    fn print_two_byte_run(&mut self, input: &[u8]) -> usize {
        if !self.prepare_utf8_run(false) {
            return 0;
        }
        // 特殊図形を選んでいる間は、後続の ASCII を print_ascii で変換する。
        let include_ascii = !self.charsets.graphics();
        let start = self.col;
        let base = self.cur_phys * self.cols;
        let row = &mut self.cells[base..base + self.cols];
        let mut col = start;
        let mut i = 0;
        while col < row.len() && i < input.len() {
            let b0 = input[i];
            let cp = if (0xc2..=0xdf).contains(&b0) {
                let Some(&b1) = input.get(i + 1) else { break };
                if b1 & 0xc0 != 0x80 {
                    break;
                }
                let cp = (u32::from(b0 & 0x1f) << 6) | u32::from(b1 & 0x3f);
                let Some(c) = char::from_u32(cp) else { break };
                if !crate::width::narrow_two_byte(c) {
                    break;
                }
                i += 2;
                cp
            } else if include_ascii && (0x20..0x7f).contains(&b0) {
                i += 1;
                u32::from(b0)
            } else {
                break;
            };
            row[col] = Cell(self.tmpl | u64::from(cp));
            col += 1;
        }
        if col > start {
            self.finish_utf8_run(col, false);
        }
        i
    }

    /// 3 バイト文字の列と後続の印字可能な ASCII を、いまの行に収まるぶんだけ、まとめて書く。
    ///
    /// 返り値は消費したバイト数。折り返しが要る文字、幅が 0 の文字、正しくない並びに当たったら、
    /// そこで止まる（その文字は消費しない）。結果は、1 文字ずつ `print_char` で書いた場合と同じである。
    ///
    /// `VOICED` は、分かれた濁点や半濁点の直後に使う。この区間では、続く濁点もその場で付ける。
    /// ふだんの日本語が通る側には、そのための分岐を持たせない。
    #[inline(never)]
    fn print_three_byte_run<const VOICED: bool>(&mut self, input: &[u8]) -> usize {
        if !self.prepare_utf8_run(VOICED) {
            return 0;
        }
        let cols = self.cols;
        let tmpl = self.tmpl;
        let phys = self.cur_phys;
        let start = self.col;
        let mut col = start;
        let mut wide = false;
        let mut i = 0;
        loop {
            let row = &mut self.cells[phys * cols..(phys + 1) * cols];
            while let [b0 @ 0xe0..=0xef, b1, b2, ..] = input[i..] {
                // 後続 2 バイトの上位 2 ビットがどちらも 10 かを一度に確かめる。
                if u16::from_ne_bytes([b1, b2]) & 0xc0c0 != 0x8080 {
                    break;
                }
                let cp = (u32::from(b0 & 0x0F) << 12)
                    | (u32::from(b1 & 0x3F) << 6)
                    | u32::from(b2 & 0x3F);
                if cp < 0x800 {
                    break;
                }
                let Some(c) = char::from_u32(cp) else { break };
                let w = usize::from(crate::width::run_width(c, self.modes.graphemes));
                if w == 0 || col + w > cols {
                    break;
                }
                if w == 2 {
                    row[col] = Cell(tmpl | Cell::WIDE_LEFT | u64::from(cp));
                    row[col + 1] = Cell(tmpl | Cell::WIDE_RIGHT);
                    wide = true;
                } else {
                    row[col] = Cell(tmpl | u64::from(cp));
                }
                col += w;
                i += 3;
            }
            if !VOICED {
                // ASCII も同じ行に収まる分だけ既存の一括書き込みを使う。
                // DEC 特殊図形の変換と行をまたぐ処理は print_ascii に任せる。
                if col == cols
                    || !matches!(input.get(i), Some(0x20..=0x7e))
                    || self.charsets.graphics()
                {
                    break;
                }
                let rest = &input[i..];
                let n = scan::printable_run(&rest[..rest.len().min(cols - col)]);
                crate::bulk::write_ascii(&mut row[col..col + n], &rest[..n], tmpl);
                col += n;
                i += n;
                continue;
            }
            if col == start || !self.attach_voiced_mark(&input[i..], col) {
                break;
            }
            i += 3;
            if !starts_kana_or_kanji(&input[i..]) {
                break;
            }
        }
        if col > start {
            self.finish_utf8_run(col, wide);
        }
        i
    }

    /// 絵文字などの 4 バイト文字を、続くかぎり書く。ZWJ と VS16 が間にあれば、それも直前のセルに付ける。
    /// 途中で切れた文字や正しくない並びは消費せず、1 バイトずつ進める処理に任せる。
    #[inline(never)]
    fn print_four_byte_run(&mut self, input: &[u8]) -> usize {
        let mut i = 0;
        loop {
            match input[i..] {
                [b0 @ 0xf0..=0xf4, b1, b2, b3, ..]
                    if [b1, b2, b3].iter().all(|b| b & 0xc0 == 0x80) =>
                {
                    let cp = (u32::from(b0 & 0x07) << 18)
                        | (u32::from(b1 & 0x3f) << 12)
                        | (u32::from(b2 & 0x3f) << 6)
                        | u32::from(b3 & 0x3f);
                    match char::from_u32(cp) {
                        Some(c) if cp >= 0x10000 => self.print_char(c),
                        _ => return i,
                    }
                    i += 4;
                }
                [0xe2, 0x80, 0x8d, ..] if i > 0 => {
                    self.attach_zero_width('\u{200d}');
                    i += 3;
                }
                _ => return i,
            }
        }
    }

    /// 分かれた濁点か半濁点の直後の区間を書く。続く濁点もその場で付け、読み直しを減らす。
    #[inline(never)]
    fn print_voiced_run(&mut self, input: &[u8]) -> usize {
        if !starts_kana_or_kanji(input) {
            return 0;
        }
        let used = self.print_three_byte_run::<true>(input);
        if used != 0
            && let Some((_, cell)) = self.preceding_cell().filter(|(_, c)| c.is_cluster())
        {
            // REP は、濁点を除いた元の文字を繰り返す。
            let extra = self.extras[self.cur_phys].as_ref();
            self.last_printed = extra.and_then(|e| e.cluster(cell.codepoint()).chars().next());
        }
        used
    }

    /// `input` が濁点か半濁点で始まれば、書いたばかりの `end` の手前のセルに付ける。
    #[inline(never)]
    fn attach_voiced_mark(&mut self, input: &[u8], end: usize) -> bool {
        let mark = match input {
            [0xE3, 0x82, 0x99, ..] => '\u{3099}',
            [0xE3, 0x82, 0x9A, ..] => '\u{309a}',
            _ => return false,
        };
        // 表の詰め直しは、行の書き込みを終えてから通常の経路で行う。
        let extra = self.extras[self.cur_phys].as_ref();
        if extra.is_some_and(|extra| extra.clusters().len() >= 2 * self.cols) {
            return false;
        }
        let base = self.cur_phys * self.cols;
        let mut col = end - 1;
        if self.cells[base + col].kind() == WidthKind::WideRight {
            col -= 1;
        }
        self.attach(col, self.cells[base + col], mark);
        true
    }
    /// 1 文字以上書いた後に、全角文字の境界、REP、行の印とカーソルを一度だけ更新する。
    fn finish_utf8_run(&mut self, col: usize, wide: bool) {
        let start = self.col;
        let cols = self.cols;
        let phys = self.cur_phys;
        let row = &mut self.cells[phys * cols..(phys + 1) * cols];
        if start > 0 && row[start - 1].kind() == WidthKind::WideLeft {
            // 区間が全角文字の右半分から始まった。残った左半分を空にする。
            row[start - 1] = Cell::blank(row[start - 1].style());
        }
        let last = if wide && row[col - 1].kind() == WidthKind::WideRight {
            col - 2
        } else {
            col - 1
        };
        self.last_printed = char::from_u32(row[last].codepoint());
        // 右端のセルの中身が変わったか。変わるのは、右端のセルまで書いた場合と、上書きの終わりが
        // 右端にある全角文字の左半分に当たって、右端の右半分を空にした場合である。どちらの場合も、
        // 右端のセルに詰め物は残らない。次の行とのつながりは、印を落とすだけで切れる。
        let mut edge_changed = col == cols;
        if col < cols && row[col].kind() == WidthKind::WideRight {
            // 上書きの終わりが全角文字の左半分に当たっていた。残る右半分を空にする。
            row[col] = Cell::blank(row[col].style());
            edge_changed = col + 1 == cols;
        }
        let meta = &mut self.meta[phys];
        meta.hw = meta.hw.max(col as u16);
        meta.out_width = cols as u16;
        meta.flags |= row_flag::DIRTY | row_flag::NON_ASCII;
        if wide {
            meta.flags |= row_flag::HAS_WIDE;
        }
        if edge_changed {
            debug_assert!(row[cols - 1].kind() != WidthKind::WrapPad);
            meta.cut_wrap_written();
        }
        if col == cols {
            // 右端のセルを書いた。`print_char` と同じ扱いである。
            self.wrote_right_edge();
        } else {
            self.col = col;
        }
    }

    /// 先頭バイトを受け取る。続きが要る場合は、受け付ける範囲を覚える。
    fn utf8_start(&mut self, b0: u8) {
        let (need, lo, hi, cp) = match b0 {
            0xC2..=0xDF => (1, 0x80, 0xBF, u32::from(b0 & 0x1F)),
            0xE0 => (2, 0xA0, 0xBF, u32::from(b0 & 0x0F)),
            0xE1..=0xEC | 0xEE..=0xEF => (2, 0x80, 0xBF, u32::from(b0 & 0x0F)),
            0xED => (2, 0x80, 0x9F, u32::from(b0 & 0x0F)),
            0xF0 => (3, 0x90, 0xBF, u32::from(b0 & 0x07)),
            0xF1..=0xF3 => (3, 0x80, 0xBF, u32::from(b0 & 0x07)),
            0xF4 => (3, 0x80, 0x8F, u32::from(b0 & 0x07)),
            _ => {
                // 先頭に来られないバイト。
                self.note_utf8();
                self.print_char(char::REPLACEMENT_CHARACTER);
                return;
            }
        };
        self.parser.utf8_need = need;
        self.parser.utf8_lo = lo;
        self.parser.utf8_hi = hi;
        self.parser.utf8_cp = cp;
    }

    /// 文字の続きのバイトを読む。返り値は消費したバイト数。
    ///
    /// 続きとして正しくないバイトが来たら、そこまでを U+FFFD にして、そのバイトは消費しない。
    fn utf8_continue(&mut self, input: &[u8]) -> usize {
        let mut i = 0;
        while self.parser.utf8_need != 0 {
            let Some(&b) = input.get(i) else { break };
            if b < self.parser.utf8_lo || b > self.parser.utf8_hi {
                self.parser.utf8_need = 0;
                self.note_utf8();
                self.print_char(char::REPLACEMENT_CHARACTER);
                break;
            }
            self.parser.utf8_cp = (self.parser.utf8_cp << 6) | u32::from(b & 0x3F);
            self.parser.utf8_lo = 0x80;
            self.parser.utf8_hi = 0xBF;
            self.parser.utf8_need -= 1;
            i += 1;
            if self.parser.utf8_need == 0 {
                let c = char::from_u32(self.parser.utf8_cp).unwrap_or(char::REPLACEMENT_CHARACTER);
                self.print_char(c);
            }
        }
        i
    }

    // ----- エスケープシーケンス -----

    /// 通常以外の状態を進める。通常の状態に戻るか、入力が尽きたら戻る。返り値は消費したバイト数。
    #[inline(never)]
    fn advance_sequence(&mut self, input: &[u8], drain: &mut dyn FnMut(&mut Self)) -> usize {
        let mut i = 0;
        while i < input.len() {
            let b = input[i];
            match self.parser.state {
                State::Ground => break,
                State::Escape => {
                    i += 1;
                    match b {
                        b'[' => {
                            self.parser.csi_reset();
                            self.parser.state = State::Csi;
                        }
                        b']' => {
                            self.pext.clipboard.begin();
                            self.pext.osc_control = false;
                            self.parser.osc.clear();
                            self.parser.osc_overflow = false;
                            self.parser.state = State::Osc;
                        }
                        b'P' => self.string_start(SeqKind::Dcs),
                        b'X' => self.string_start(SeqKind::Sos),
                        b'^' => self.string_start(SeqKind::Pm),
                        b'_' => self.string_start(SeqKind::Apc),
                        0x20..=0x2F => {
                            self.pext.interm = [b, 0];
                            self.parser.ninterm = 1;
                            self.parser.state = State::EscapeIntermediate;
                        }
                        0x30..=0x7E => {
                            self.parser.state = State::Ground;
                            self.esc_dispatch(b);
                        }
                        0x1B => {}
                        0x18 | 0x1A => {
                            self.parser.state = State::Ground;
                            self.note(Outcome::Malformed, || SeqKey::esc([0; 2], 0));
                        }
                        0x00..=0x1F => self.execute(b),
                        _ => {}
                    }
                }
                State::EscapeIntermediate => {
                    i += 1;
                    match b {
                        0x20..=0x2F => self.push_intermediate(b),
                        0x30..=0x7E => {
                            self.parser.state = State::Ground;
                            self.esc_intermediate_dispatch(b);
                        }
                        0x1B | 0x18 | 0x1A => {
                            // 終端バイトが来ないまま打ち切られた。
                            let interm = self.intermediates();
                            self.note(Outcome::Malformed, || SeqKey::esc(interm, 0));
                            self.parser.state = if b == 0x1B {
                                State::Escape
                            } else {
                                State::Ground
                            };
                        }
                        0x00..=0x17 | 0x19 | 0x1C..=0x1F => self.execute(b),
                        _ => {}
                    }
                }
                State::Csi => i += self.advance_csi(&input[i..], drain),
                State::Osc => i += self.advance_osc(&input[i..], drain),
                State::OscEscape => {
                    if b == b'\\' {
                        i += 1;
                        self.osc_end(false, drain);
                        self.parser.state = State::Ground;
                    } else {
                        // OSC は打ち切る。この ESC から新しいシーケンスが始まるので、b は読み直す。
                        self.cancel_osc();
                        self.parser.state = State::Escape;
                    }
                }
                State::IgnoreString => {
                    // 先頭の印を読む。DCS では、終端バイトまでの中間バイトと、終端バイトを覚える。
                    // そのほかでは、最初の 1 バイトを覚える。
                    while matches!(
                        self.pext.string_part,
                        StringPart::Head | StringPart::OtherHead
                    ) && i < input.len()
                    {
                        let h = input[i];
                        if matches!(h, 0x1B | 0x18 | 0x1A) {
                            break;
                        }
                        i += 1;
                        let p = &mut self.pext;
                        if p.string_kind != SeqKind::Dcs {
                            p.string_head[0] = h;
                            p.string_part = StringPart::Skip;
                            if p.string_kind == SeqKind::Apc && h == b'G' {
                                p.string_part = StringPart::Graphics;
                                self.graphics_begin();
                            }
                        } else {
                            match h {
                                0x20..=0x2F => {
                                    if p.string_nhead < 2 {
                                        p.string_head[usize::from(p.string_nhead)] = h;
                                    }
                                    p.string_nhead = p.string_nhead.saturating_add(1);
                                }
                                0x40..=0x7E => {
                                    p.string_final = h;
                                    p.string_part = p.string_part.dcs_body(p.string_head, h);
                                }
                                _ => p.string_part = StringPart::OtherHead,
                            }
                        }
                    }
                    // 終端の候補（ESC、CAN、SUB）まで読み飛ばす。
                    let len = input[i..]
                        .iter()
                        .position(|&x| matches!(x, 0x1B | 0x18 | 0x1A))
                        .unwrap_or(input.len() - i);
                    if len > 0 {
                        self.pext.string_part = match (self.pext.string_part, &input[i..i + len]) {
                            (StringPart::Setting, b"m") => StringPart::Sgr,
                            (StringPart::Setting, b"r") => StringPart::Margins,
                            (StringPart::Setting, b" ") => StringPart::CursorHead,
                            (StringPart::Setting, b" q") | (StringPart::CursorHead, b"q") => {
                                StringPart::Cursor
                            }
                            (StringPart::Termcap(mut names), bytes) => {
                                names.push(bytes);
                                StringPart::Termcap(names)
                            }
                            (StringPart::Graphics, bytes) => {
                                self.graphics_push(bytes);
                                StringPart::Graphics
                            }
                            _ => StringPart::Skip,
                        };
                        i += len;
                    }
                    if i < input.len() {
                        if input[i] == 0x1B {
                            self.parser.state = State::IgnoreStringEscape;
                        } else {
                            self.string_end(false);
                            self.parser.state = State::Ground;
                        }
                        i += 1;
                    }
                }
                State::IgnoreStringEscape => {
                    if b == b'\\' {
                        i += 1;
                        self.string_end(true);
                        self.parser.state = State::Ground;
                    } else {
                        // 文字列は打ち切る。この ESC から新しいシーケンスが始まる。
                        self.string_end(false);
                        self.parser.state = State::Escape;
                    }
                }
            }
        }
        i
    }

    /// CSI の中身を読む。終端のバイトが来たら実行して戻る。
    fn advance_csi(&mut self, input: &[u8], drain: &mut dyn FnMut(&mut Self)) -> usize {
        let mut i = 0;
        while i < input.len() {
            let b = input[i];
            i += 1;
            match b {
                b'0'..=b'9' => {
                    let p = &mut self.parser;
                    p.cur = (p.cur * 10 + u32::from(b - b'0')).min(0xFFFF);
                    p.has_digit = true;
                    if p.ninterm != 0 {
                        p.ignore = true;
                    }
                }
                b';' | b':' => {
                    let p = &mut self.parser;
                    if p.ninterm != 0 {
                        p.ignore = true;
                    }
                    p.push_param();
                    if b == b':' && usize::from(p.nparams) < MAX_PARAMS {
                        p.sub_mask |= 1 << p.nparams;
                    }
                }
                0x40..=0x7E => {
                    let p = &mut self.parser;
                    if p.has_digit || p.nparams != 0 {
                        p.push_param();
                    }
                    p.state = State::Ground;
                    if p.ignore {
                        // 印や中間バイトの位置が正しくないか、パラメータが多すぎる。
                        self.csi_malformed(b);
                    } else if b == b'm' && p.private == 0 && p.ninterm == 0 {
                        // 表示属性の指定。シーケンスのほとんどがこれである。ほかの指示をまとめた
                        // 大きな関数（`csi_dispatch`）を通さずに、ここから直接処理する。
                        self.sgr_dispatch();
                    } else if p.sub_mask != 0 {
                        // コロンの副引数を受け付けるのは、表示属性の指定だけである。ほかの指示で
                        // 副引数を別々のパラメータとして読むと、違う指示を実行してしまう。
                        self.csi_malformed(b);
                    } else {
                        // 設定・復元した 2033 と 2048 は 1 つずつ報告を返す。
                        // 長いほうの寸法報告で見積もる。行列数は最大 4096、画素数は u32。
                        const REPORT: usize = b"\x1b[48;4096;4096;4294967295;4294967295t".len();
                        const { assert!(REPORT * MAX_PARAMS <= REPLY_BUFFER_MAX) }
                        let n = usize::from(p.nparams);
                        if n > REPLY_RESERVE / REPORT
                            && p.private == b'?'
                            && p.ninterm == 0
                            && matches!(b, b'h' | b'r')
                            && self.replies.len()
                                + REPORT
                                    * p.params[..n]
                                        .iter()
                                        .filter(|&&v| matches!(v, 2033 | 2048))
                                        .count()
                                > REPLY_BUFFER_MAX
                        {
                            drain(self);
                        }
                        self.csi_dispatch(b);
                    }
                    return i;
                }
                0x3C..=0x3F => {
                    // `?` などの印は、先頭でだけ意味を持つ。
                    let p = &mut self.parser;
                    if p.nparams == 0 && !p.has_digit && p.ninterm == 0 && p.private == 0 {
                        p.private = b;
                    } else {
                        p.ignore = true;
                    }
                }
                0x20..=0x2F => self.push_intermediate(b),
                0x1B | 0x18 | 0x1A => {
                    // 終端バイトが来ないまま打ち切られた。
                    self.csi_malformed(0);
                    self.parser.state = if b == 0x1B {
                        State::Escape
                    } else {
                        State::Ground
                    };
                    return i;
                }
                // CSI の途中の C0 制御文字は、その場で実行する。
                0x00..=0x1F => self.execute(b),
                // DEL と 0x80 以上は捨てる。
                _ => {}
            }
        }
        i
    }

    /// 形が正しくない CSI を、実行せずに記録する。`final_byte` は、終端バイトである（終端が来ない
    /// まま打ち切られたときは 0）。
    ///
    /// めったに通らないので、CSI を読むループから切り離してある。ループの中で記録の値を組み立てると、
    /// 読んでいるバイトをメモリに置くことになり、1 バイトごとに書き込みが増える。
    #[cold]
    #[inline(never)]
    fn csi_malformed(&mut self, final_byte: u8) {
        let (private, interm) = (self.parser.private, self.intermediates());
        self.note_slow(SeqKey::csi(private, interm, final_byte), Outcome::Malformed);
    }

    /// OSC の中身を集める。終端（BEL か ST）が来たら戻る。
    fn advance_osc(&mut self, input: &[u8], drain: &mut dyn FnMut(&mut Self)) -> usize {
        let mut i = 0;
        while i < input.len() {
            // 次の制御文字までをまとめて取り込む。
            let run = input[i..]
                .iter()
                .position(|&x| x < 0x20)
                .unwrap_or(input.len() - i);
            if run != 0 {
                let p = &mut self.parser;
                if !p.osc_overflow && self.pext.clipboard.consume(&mut p.osc, &input[i..i + run]) {
                    i += run;
                    continue;
                }
                if !p.osc_overflow && p.osc.len() + run <= OSC_MAX_BYTES {
                    p.osc.extend_from_slice(&input[i..i + run]);
                } else {
                    // 上限を超えた。途中までの中身は使わない。番号だけは、数えるために覚えておく。
                    if !p.osc_overflow {
                        self.pext.osc_number = leading_number(&p.osc, &input[i..i + run]);
                    }
                    p.osc_overflow = true;
                    p.osc.clear();
                }
                i += run;
                continue;
            }
            let b = input[i];
            i += 1;
            match b {
                0x07 => {
                    self.osc_end(true, drain);
                    self.parser.state = State::Ground;
                    return i;
                }
                0x1B => {
                    self.parser.state = State::OscEscape;
                    return i;
                }
                0x18 | 0x1A => {
                    self.cancel_osc();
                    self.parser.state = State::Ground;
                    return i;
                }
                // 他の OSC は従来どおり C0 を無視する。Base64 の中では認めない。
                _ => {
                    self.pext.osc_control = true;
                    self.pext.clipboard.cancel();
                }
            }
        }
        i
    }

    /// 読み飛ばす文字列を始める。
    fn string_start(&mut self, kind: SeqKind) {
        let p = &mut self.pext;
        p.string_kind = kind;
        p.string_head = [0; 2];
        p.string_nhead = 0;
        p.string_final = 0;
        p.string_part = StringPart::Head;
        self.parser.state = State::IgnoreString;
    }

    /// 中間バイトを 1 つ覚える。覚えるのは、先頭の 2 つまで。
    fn push_intermediate(&mut self, b: u8) {
        let n = self.parser.ninterm;
        if n < 2 {
            self.pext.interm[usize::from(n)] = b;
        }
        self.parser.ninterm = n.saturating_add(1);
    }

    /// いまのシーケンスの中間バイト。来ていない所は 0。
    fn intermediates(&self) -> [u8; 2] {
        let n = self.parser.ninterm;
        let i = self.pext.interm;
        [if n >= 1 { i[0] } else { 0 }, if n >= 2 { i[1] } else { 0 }]
    }

    // ----- 扱いの記録と、応答 -----

    /// シーケンスをどう扱ったかを記録する。
    ///
    /// 実行したものは、全部の記録を頼まれているときだけ残す。それ以外のものは、いつも数える。
    /// `key` は、記録が要るときにだけ呼ばれる。
    #[inline]
    pub(crate) fn note(&mut self, outcome: Outcome, key: impl FnOnce() -> SeqKey) {
        if outcome != Outcome::Executed || self.audit_on {
            self.note_slow(key(), outcome);
        }
    }

    #[cold]
    #[inline(never)]
    fn note_slow(&mut self, key: SeqKey, outcome: Outcome) {
        if outcome != Outcome::Executed {
            self.unhandled.bump(key, outcome);
        }
        if self.audit_on {
            self.audit_push(key, outcome);
        }
    }

    /// 実行しなかった C0 制御文字を数える。
    ///
    /// ふつうの出力では、ほとんど通らない。文字を書く経路の近くに置かれないように、切り離してある。
    #[cold]
    #[inline(never)]
    fn note_c0(&mut self, code: u8) {
        self.unhandled.bump_c0(code);
        if self.audit_on {
            self.audit_push(SeqKey::c0(code), Outcome::Ignored);
        }
    }

    /// UTF-8 として正しくないバイトを数える。
    #[inline]
    fn note_utf8(&mut self) {
        self.unhandled.bump_utf8();
        if self.audit_on {
            self.audit_push(SeqKey::utf8(), Outcome::Malformed);
        }
    }

    /// 全部の記録に 1 件を足す。ためておける件数を超えたぶんは捨てて、捨てた数を数える
    /// （[`crate::Counters::audit_dropped`]）。
    #[cold]
    #[inline(never)]
    fn audit_push(&mut self, key: SeqKey, outcome: Outcome) {
        if self.audit.len() < crate::audit::MAX_AUDIT_RECORDS {
            self.audit.push(crate::audit::AuditRecord { key, outcome });
        } else {
            self.counters.audit_dropped += 1;
        }
    }

    /// 応答を足す。ためておける量を超えたら捨てる。
    pub(crate) fn reply(&mut self, bytes: &[u8]) -> Outcome {
        if self.replies.len() + bytes.len() > REPLY_BUFFER_MAX {
            self.counters.replies_dropped += 1;
            return Outcome::Dropped;
        }
        self.replies.append(bytes);
        Outcome::Executed
    }

    fn reply_fmt(&mut self, text: std::fmt::Arguments<'_>) -> Outcome {
        let start = self.replies.len();
        if std::fmt::write(&mut ReplyWriter(&mut self.replies), text).is_err() {
            // 整形の途中で上限に達しても、先にたまっていた応答だけは残す。
            self.replies.truncate(start);
            self.counters.replies_dropped += 1;
            return Outcome::Dropped;
        }
        Outcome::Executed
    }

    pub(crate) fn reply_size(&mut self) -> Outcome {
        let (rows, cols) = (self.rows, self.cols);
        let (w, h) = self.reply_config.grid_pixels(cols, rows);
        self.reply_fmt(format_args!("\x1b[48;{rows};{cols};{h};{w}t"))
    }

    pub(crate) fn reply_visibility(&mut self) -> Outcome {
        self.reply(if self.visible {
            b"\x1b[?999;1n"
        } else {
            b"\x1b[?999;2n"
        })
    }

    pub(crate) fn reply_color_scheme(&mut self) -> Outcome {
        self.reply(if self.reply_config.dark {
            b"\x1b[?997;1n"
        } else {
            b"\x1b[?997;2n"
        })
    }

    /// 端末の種類（DA1）。起動時に一度だけ尋ねるアプリもあるので、フォーカスに依存させない。
    fn reply_primary_attributes(&mut self) -> Outcome {
        self.reply(if self.reply_config.advertise_osc52 {
            b"\x1b[?62;22;52c"
        } else {
            b"\x1b[?62;22c"
        })
    }

    /// カーソルの位置（CPR）。`private` が真なら DECXCPR の形にする。
    fn reply_cursor_position(&mut self, private: bool) -> Outcome {
        let top = if self.modes.origin {
            self.region_top
        } else {
            0
        };
        let (row, col) = (self.row.saturating_sub(top) + 1, self.col + 1);
        // 行・列は 1 始まり。通常形の固定部分は ESC [ ; R、拡張形はさらに ? と ;1。
        let digits = (row.ilog10() + col.ilog10()) as usize + 2;
        let len = digits + if private { 7 } else { 4 };
        if self.replies.len() + len > REPLY_BUFFER_MAX {
            self.counters.replies_dropped += 1;
            return Outcome::Dropped;
        }
        // 1 件分を先に確保し、書きかけの応答を残さない。数値の一時文字列も不要。
        let start = self.replies.len();
        self.replies.reserve(len);
        if private {
            write!(self.replies, "\x1b[?{row};{col};1R")
        } else {
            write!(self.replies, "\x1b[{row};{col}R")
        }
        .expect("writing to PtyBytes cannot fail");
        debug_assert_eq!(self.replies.len() - start, len);
        Outcome::Executed
    }

    /// モードの状態（DECRQM の応答に使う値）。1 は設定、2 は解除、0 は「知らない」。
    ///
    /// この試作が持っていないモードには、0 を返す。2 を返すと「設定できる」と答えたことになる。
    fn private_mode_state(&self, mode: u16) -> u8 {
        let flag = |on: bool| if on { 1 } else { 2 };
        if let Some(on) = self.screen.report(mode) {
            return flag(on);
        }
        match mode {
            1 => flag(self.modes.app_cursor_keys),
            5 => flag(self.modes.reverse_video),
            6 => flag(self.modes.origin),
            7 => flag(self.autowrap),
            // Vim はこの値を読み、終了時に同じ状態へ戻す。要求の有無ではなく見えている状態を返す。
            12 => flag(self.cursor_blinks()),
            25 => flag(self.modes.cursor_visible),
            66 => flag(self.modes.app_keypad),
            9 | 1000 | 1002 | 1003 => flag(mouse_tracking_mode(mode) == Some(self.mouse.tracking)),
            1004 => flag(self.modes.focus_events),
            1005 | 1006 | 1015 | 1016 => {
                flag(mouse_encoding_mode(mode) == Some(self.mouse.encoding))
            }
            1007 => flag(self.modes.alternate_scroll),
            2004 => flag(self.modes.bracketed_paste),
            2026 => flag(self.modes.sync_output),
            2027 => flag(self.modes.graphemes),
            2031 => flag(self.modes.color_scheme_updates),
            2033 => flag(self.modes.visibility_updates),
            2048 => flag(self.size_reports != SizeReports::Off),
            _ => 0,
        }
    }

    fn ansi_mode_state(&self, mode: u16) -> u8 {
        let flag = |on: bool| if on { 1 } else { 2 };
        match mode {
            4 => flag(self.insert_mode),
            20 => flag(self.newline_mode),
            _ => 0,
        }
    }

    // ----- シーケンスの実行 -----

    fn cancel_osc(&mut self) {
        let number = if self.parser.osc_overflow {
            self.pext.osc_number
        } else {
            self.parser.osc_leading_number()
        };
        self.note(Outcome::Malformed, || SeqKey::osc(number));
        if number == 99 {
            self.cancel_notification_transfer();
        }
        self.pext.clipboard.cancel();
        self.parser.osc.clear();
    }

    /// OSC を読み終えた。`bel` は、終端が BEL だったか（偽なら ST）。
    fn osc_end(&mut self, bel: bool, drain: &mut dyn FnMut(&mut Self)) {
        let clipboard = self.pext.clipboard.finish();
        let overflow = self.parser.osc_overflow;
        let number = if overflow {
            self.pext.osc_number
        } else {
            self.parser.osc_leading_number()
        };
        let outcome = if overflow || clipboard == Some(Outcome::Dropped) {
            if number == 8 {
                self.set_link(0);
            }
            self.counters.osc_dropped += 1;
            Outcome::Dropped
        } else {
            self.counters.osc_accepted += 1;
            // 未対応の色名を含む応答は通常の予約量より長くなることがある。
            if number == 21 && self.replies.len() > REPLY_BUFFER_MAX - OSC21_MAX_REPLY {
                drain(self);
            }
            clipboard.unwrap_or_else(|| self.osc_dispatch(number, bel))
        };
        if number == 99 && outcome != Outcome::Executed {
            self.cancel_notification_transfer();
        }
        self.note(outcome, || SeqKey::osc(number));
        self.parser.osc.clear();
        self.parser.osc_overflow = false;
        self.pext.osc_number = SeqKey::NO_NUMBER;
    }

    fn osc_dispatch(&mut self, number: u32, bel: bool) -> Outcome {
        // 番号の後ろ（最初の `;` より後ろ）。
        let osc = std::mem::take(&mut self.parser.osc);
        let mut parts = osc.splitn(2, |&b| b == b';');
        let prefix = parts.next().unwrap_or_default();
        let rest = parts.next().unwrap_or_default();
        let outcome = match number {
            0 | 2 if matches!(prefix, b"0" | b"2") && osc.len() > 1 && !self.pext.osc_control => {
                self.osc_title(rest)
            }
            0 | 2 => Outcome::Malformed,
            7 if cfg!(any(target_os = "macos", test)) => {
                if osc.starts_with(b"7;") && !self.pext.osc_control {
                    self.osc_directory(rest)
                } else {
                    Outcome::Malformed
                }
            }
            8 => self.osc_link(rest),
            9 if prefix == b"9" && rest.starts_with(b"4;") => self.osc_progress(&rest[2..]),
            #[cfg(windows)]
            9 if prefix == b"9" && rest.starts_with(b"9;") => {
                if self.pext.osc_control {
                    Outcome::Malformed
                } else {
                    self.osc_windows_directory(&rest[2..])
                }
            }
            9 | 777 if prefix.iter().all(u8::is_ascii_digit) => self.osc_notification(number, rest),
            9 | 777 => Outcome::Malformed,
            99 if prefix == b"99" && !self.pext.osc_control => self.osc_kitty_notification(rest),
            99 => Outcome::Malformed,
            7501 if prefix == b"7501" && !self.pext.osc_control => self.osc_program(rest, bel),
            7501 => Outcome::Malformed,
            133 | 633 if self.shell_mark(rest) => Outcome::Executed,
            21 if prefix != b"21" || self.pext.osc_control => Outcome::Malformed,
            4 | 10..=12 | 21 | 104 | 110..=112 => {
                if prefix.iter().all(u8::is_ascii_digit) {
                    self.osc_colors(number, rest, if bel { "\x07" } else { "\x1b\\" })
                } else {
                    Outcome::Malformed
                }
            }
            // アイコン名、作業ディレクトリ、色の設定と初期化、クリップボードへの書き込み、プロンプトの印。
            // 画面の文字にも応答にも影響しない。クリップボードの読み出しには、決して答えない。
            1 | 7 | 13..=19 | 52 | 113..=119 | 133 | 633 => Outcome::Ignored,
            _ => Outcome::Unsupported,
        };
        self.parser.osc = osc;
        outcome
    }

    fn palette_rgb(&self, slot: usize) -> u32 {
        let rgb = |(r, g, b)| u32::from_be_bytes([0, r, g, b]);
        let config = &self.reply_config;
        match slot {
            0..=255 => self.palette.indexed(slot as u8),
            FOREGROUND => self.palette.foreground(rgb(config.foreground)),
            _ if slot == FOREGROUND + 1 => self.palette.background(rgb(config.background)),
            _ => self.palette.cursor(rgb(config.cursor)),
        }
    }

    /// 設定と照会を届いた順に処理する。応答数の上限を超えても、後続の設定は受け付ける。
    fn osc_colors(&mut self, number: u32, rest: &[u8], end: &str) -> Outcome {
        let mut fields = rest.split(|&b| b == b';');
        let mut seen = Seen::default();
        let mut dropped = false;
        match number {
            4 => {
                let mut answers = 0;
                while let Some(key) = fields.next() {
                    let Some(value) = fields.next() else {
                        seen.add(Outcome::Malformed);
                        break;
                    };
                    let Some(i) = palette_index(key) else {
                        seen.add(Outcome::Malformed);
                        continue;
                    };
                    if value == b"?" {
                        if answers == MAX_PALETTE_ANSWERS {
                            dropped = true;
                            continue;
                        }
                        answers += 1;
                        let [_, r, g, b] = self.palette.indexed(i).to_be_bytes();
                        let result = self.reply_fmt(format_args!(
                            "\x1b]4;{i};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}"
                        ));
                        dropped |= result == Outcome::Dropped;
                        seen.add(result);
                    } else if let Some(color) = parse_color(value) {
                        self.palette.set(usize::from(i), color);
                        seen.add(Outcome::Executed);
                    } else {
                        seen.add(Outcome::Malformed);
                    }
                }
            }
            104 if rest.is_empty() => {
                self.palette.reset_indexed();
                return Outcome::Executed;
            }
            104 => {
                for field in fields {
                    if let Some(i) = palette_index(field) {
                        self.palette.set(usize::from(i), Color::DEFAULT);
                        seen.add(Outcome::Executed);
                    } else {
                        seen.add(Outcome::Malformed);
                    }
                }
            }
            10..=12 => {
                for (code, value) in (number..=12).zip(fields) {
                    let slot = FOREGROUND + (code - 10) as usize;
                    if value == b"?" {
                        let [_, r, g, b] = self.palette_rgb(slot).to_be_bytes();
                        let result = self.reply_fmt(format_args!(
                            "\x1b]{code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}"
                        ));
                        dropped |= result == Outcome::Dropped;
                        seen.add(result);
                    } else if let Some(color) = parse_color(value) {
                        self.palette.set(slot, color);
                        seen.add(Outcome::Executed);
                    } else {
                        seen.add(Outcome::Malformed);
                    }
                }
            }
            21 => return self.osc_kitty_colors(rest, end),
            110..=112 if rest.is_empty() => {
                self.palette
                    .set(FOREGROUND + (number - 110) as usize, Color::DEFAULT);
                return Outcome::Executed;
            }
            _ => return Outcome::Malformed,
        }
        if dropped {
            Outcome::Dropped
        } else {
            seen.combined()
        }
    }

    /// OSC 21 は照会時点の色を質問順に並べ、1 つの応答として渡す。
    fn osc_kitty_colors(&mut self, rest: &[u8], end: &str) -> Outcome {
        use base64::{display::Base64Display, engine::general_purpose::STANDARD_NO_PAD};

        const NAMES: [&str; 3] = ["foreground", "background", "cursor"];

        let mut seen = Seen::default();
        let mut answers = 0;
        let mut dropped = false;
        let mut bytes = [0; OSC21_MAX_REPLY];
        let mut out = io::Cursor::new(bytes.as_mut_slice());
        for field in rest.split(|&b| b == b';') {
            let mut pair = field.splitn(2, |&b| b == b'=');
            let key = pair.next().unwrap_or_default();
            if key.is_empty() {
                seen.add(Outcome::Malformed);
                continue;
            }
            // キーだけなら既定色に戻す。空の値も従来どおり上書きを解除する。
            let value = pair.next().unwrap_or_default();
            let slot = palette_index(key).map(usize::from).or_else(|| {
                NAMES
                    .iter()
                    .position(|name| name.as_bytes() == key)
                    .map(|i| FOREGROUND + i)
            });
            if value == b"?" {
                if answers == MAX_PALETTE_ANSWERS || (slot.is_none() && key.len() > OSC21_MAX_KEY) {
                    dropped = true;
                    continue;
                }
                let prefix = if answers == 0 { "\x1b]21;" } else { ";" };
                if let Some(slot) = slot {
                    let [_, r, g, b] = self.palette_rgb(slot).to_be_bytes();
                    if slot < FOREGROUND {
                        write!(out, "{prefix}{slot}")
                    } else {
                        write!(out, "{prefix}{}", NAMES[slot - FOREGROUND])
                    }
                    .and_then(|_| write!(out, "=rgb:{r:02x}/{g:02x}/{b:02x}"))
                } else {
                    let encoded = Base64Display::new(key, &STANDARD_NO_PAD);
                    write!(out, "{prefix}unknown={encoded}")
                }
                .expect("bounded OSC 21 response");
                answers += 1;
            } else if let Some(slot) = slot {
                let color = if value.is_empty() {
                    Color::DEFAULT
                } else if let Some(color) = parse_color(value) {
                    color
                } else {
                    seen.add(Outcome::Malformed);
                    continue;
                };
                self.palette.set(slot, color);
            } else {
                seen.add(Outcome::Unsupported);
                continue;
            }
            seen.add(Outcome::Executed);
        }
        if answers != 0 {
            out.write_all(end.as_bytes())
                .expect("bounded OSC 21 terminator");
            let len = out.position() as usize;
            dropped |= self.reply(&bytes[..len]) == Outcome::Dropped;
        }
        if dropped {
            Outcome::Dropped
        } else {
            seen.combined()
        }
    }

    /// DCS、SOS、PM、APC を読み終えた。`complete` は、正しい終端（ST）で終わったか。
    fn string_end(&mut self, complete: bool) {
        let p = &self.pext;
        let (kind, head, final_byte) = (p.string_kind, p.string_head, p.string_final);
        let outcome = if (kind, head) == (SeqKind::Apc, [b'G', 0]) {
            self.graphics_end(complete)
        } else if !complete {
            Outcome::Malformed
        } else {
            match (kind, head, final_byte) {
                (SeqKind::Dcs, [b'$', 0], b'q') => self.reply_setting(),
                (SeqKind::Dcs, [b'+', 0], b'q') => self.reply_termcap(),
                // そのほかの DCS（Sixel など）と APC は、対応していない。
                (SeqKind::Dcs | SeqKind::Apc, _, _) => Outcome::Unsupported,
                // SOS と PM には、決まった使い道が無い。
                _ => Outcome::Ignored,
            }
        };
        self.note(outcome, || SeqKey::string(kind, head, final_byte));
    }

    fn reply_termcap(&mut self) -> Outcome {
        // Co = 256。応答は固定し、未知の名前も入力からは転記しない。
        const COLORS: &[u8] = b"\x1bP1+r436f=323536\x1b\\";
        const FAILURE: &[u8] = b"\x1bP0+r\x1b\\";
        const _: () = assert!(Termcap::MAX_NAMES as usize * COLORS.len() <= REPLY_RESERVE);

        let mut names = match self.pext.string_part {
            StringPart::Termcap(names) => names,
            // ヘッダーに引数が付いていた場合も、無効と答える。
            _ => Termcap::default(),
        };
        let mut dropped = names.count == Termcap::MAX_NAMES;
        if !dropped {
            names.finish_name();
        }
        let mut seen = Seen::default();
        for i in 0..names.count {
            let (reply, outcome) = if names.colors & (1 << i) != 0 {
                (COLORS, Outcome::Executed)
            } else {
                (FAILURE, Outcome::Unsupported)
            };
            seen.add(outcome);
            dropped |= self.reply(reply) == Outcome::Dropped;
        }
        if dropped {
            Outcome::Dropped
        } else {
            seen.combined()
        }
    }

    /// DECRQSS。全属性と 3 色分の RGB を付けても 96 バイトに収まる。
    /// 完成した応答だけを渡すので、上限を超えても途中まで送ることはない。
    fn reply_setting(&mut self) -> Outcome {
        let mut bytes = [0; 96];
        let mut out = io::Cursor::new(bytes.as_mut_slice());
        let result = match self.pext.string_part {
            StringPart::Sgr => write_sgr_reply(&mut out, self.cur_style),
            StringPart::Margins => {
                let (top, bottom) = self.scroll_region();
                write!(out, "\x1bP1$r{};{}r\x1b\\", top + 1, bottom + 1)
            }
            StringPart::Cursor => {
                use crate::CursorShape;
                let steady = match self.modes.cursor_shape {
                    CursorShape::Block => 2,
                    CursorShape::Underline => 4,
                    CursorShape::Bar => 6,
                };
                let style = steady - u8::from(self.cursor_blinks());
                write!(out, "\x1bP1$r{style} q\x1b\\")
            }
            _ => {
                return match self.reply(b"\x1bP0$r\x1b\\") {
                    Outcome::Executed => Outcome::Unsupported,
                    other => other,
                };
            }
        };
        if result.is_err() {
            self.counters.replies_dropped += 1;
            return Outcome::Dropped;
        }
        let len = out.position() as usize;
        self.reply(&bytes[..len])
    }

    /// ESC に続く 1 バイトのシーケンスを実行する。
    fn esc_dispatch(&mut self, b: u8) {
        let outcome = match b {
            b'D' => {
                self.index_down();
                Outcome::Executed
            }
            b'M' => {
                self.reverse_index();
                Outcome::Executed
            }
            b'E' => {
                self.carriage_return();
                self.index_down();
                Outcome::Executed
            }
            b'7' => {
                self.save_cursor();
                Outcome::Executed
            }
            b'8' => {
                self.restore_cursor();
                Outcome::Executed
            }
            b'c' => {
                self.full_reset();
                Outcome::Executed
            }
            // テンキーのモード。入力の側の話なので、状態を覚えるだけにする。
            b'=' => {
                self.modes.app_keypad = true;
                Outcome::Executed
            }
            b'>' => {
                self.modes.app_keypad = false;
                Outcome::Executed
            }
            // 端末の種類の問い合わせ（DECID）。DA1 と同じ答えを返す。
            b'Z' => self.reply_primary_attributes(),
            // ST（ESC \\）が単独で来た。
            b'\\' => Outcome::Ignored,
            b'H' => {
                self.set_tab_stop(true);
                Outcome::Executed
            }
            // SS2・SS3 は次の 1 文字だけ、LS2・LS3 は次に切り替えるまで使う。
            b'N' | b'O' => {
                self.charsets.single_shift =
                    Some(if b == b'N' { Charset::G2 } else { Charset::G3 });
                Outcome::Executed
            }
            b'n' | b'o' => {
                self.charsets.active = if b == b'n' { Charset::G2 } else { Charset::G3 };
                Outcome::Executed
            }
            _ => Outcome::Unsupported,
        };
        self.note(outcome, || SeqKey::esc([0; 2], b));
    }

    /// ESC に中間バイトが続くシーケンスを実行する。
    fn esc_intermediate_dispatch(&mut self, b: u8) {
        let (interm, n) = (self.intermediates(), self.parser.ninterm);
        let outcome = match (n, interm[0], b) {
            (3.., _, _) => Outcome::Malformed,
            // ( ) * + は順に G0〜G3。DEC 特殊図形（0）か ASCII（B）を指定する。
            (1, b'('..=b'+', b'0' | b'B') => {
                self.charsets.designate(interm[0] - b'(', b == b'0');
                Outcome::Executed
            }
            // 7 ビットと 8 ビットの制御文字の切り替えと、UTF-8 への切り替え。
            (1, b' ', b'F' | b'G') | (1, b'%', b'G') => Outcome::Ignored,
            _ => Outcome::Unsupported,
        };
        self.note(outcome, || SeqKey::esc(interm, b));
    }

    /// 表示属性の指定（印も中間バイトも無い `CSI ... m`）を実行する。
    #[inline]
    fn sgr_dispatch(&mut self) {
        let params = self.parser.params;
        let n = usize::from(self.parser.nparams);
        let sub_mask = self.parser.sub_mask;
        let outcome = if self.audit_on {
            self.sgr::<true>(&params[..n], sub_mask)
        } else {
            self.sgr::<false>(&params[..n], sub_mask)
        };
        self.note(outcome, || SeqKey::csi(0, [0; 2], b'm'));
    }

    /// CSI を実行する。表示属性の指定は、ここへは来ない（[`Self::sgr_dispatch`]）。
    ///
    /// 大きな関数なので、呼び出し元へ展開させない。展開されると、文字を書く経路（`feed`）まで
    /// 大きくなり、コンパイラがそちらの展開をやめることがある。
    #[inline(never)]
    fn csi_dispatch(&mut self, final_byte: u8) {
        let (private, ninterm) = (self.parser.private, self.parser.ninterm);
        // 中間バイトが無いシーケンスがほとんどなので、その場合は読みに行かない。
        let interm = if ninterm == 0 {
            [0; 2]
        } else {
            self.intermediates()
        };
        let outcome = if ninterm == 0 {
            match private {
                0 => self.csi_plain(final_byte),
                b'?' => self.csi_question(final_byte),
                _ => self.csi_other_private(private, final_byte),
            }
        } else if ninterm <= 2 {
            self.csi_intermediate(private, interm, final_byte)
        } else {
            Outcome::Malformed
        };
        self.note(outcome, || SeqKey::csi(private, interm, final_byte));
    }

    /// 印も中間バイトも無い CSI。
    #[inline]
    fn csi_plain(&mut self, final_byte: u8) -> Outcome {
        let params = self.parser.params;
        let n = usize::from(self.parser.nparams);
        // 省略と 0 は、既定値として扱う。
        let arg = |index: usize, default: usize| -> usize {
            if index < n && params[index] != 0 {
                usize::from(params[index])
            } else {
                default
            }
        };
        let mode = if n > 0 { params[0] } else { 0 };
        match final_byte {
            // 表示属性（`m`）は、ここへ来る前に `sgr_dispatch` が処理している。
            b'H' | b'f' => self.cursor_address(arg(0, 1) - 1, arg(1, 1) - 1),
            b'A' => self.cursor_up(arg(0, 1)),
            b'B' => self.cursor_down(arg(0, 1)),
            b'C' | b'a' => self.cursor_right(arg(0, 1)),
            b'D' => self.cursor_left(arg(0, 1)),
            b'E' => {
                self.cursor_down(arg(0, 1));
                self.carriage_return();
            }
            b'F' => {
                self.cursor_up(arg(0, 1));
                self.carriage_return();
            }
            b'G' | b'`' => {
                let row = self.cursor().0;
                self.cursor_to(row, arg(0, 1) - 1);
            }
            b'd' => {
                let col = self.cursor().1;
                self.cursor_address(arg(0, 1) - 1, col);
            }
            b'e' => {
                // VPR は原点モードのときだけスクロール領域の下端で止まる。
                let mut row = self.row.saturating_add(arg(0, 1));
                if self.modes.origin {
                    row = row.min(self.region_bot);
                }
                self.cursor_to(row, self.col);
            }
            b'J' if n == 1 && mode == 22 => self.scroll_clear(),
            b'J' => {
                if mode > 3 {
                    return Outcome::Unsupported;
                }
                self.erase_display(mode);
            }
            b'K' => {
                if mode > 2 {
                    return Outcome::Unsupported;
                }
                self.erase_line(mode);
            }
            b'X' => self.erase_chars(arg(0, 1)),
            b'@' => self.insert_chars(arg(0, 1)),
            b'P' => self.delete_chars(arg(0, 1)),
            b'L' => self.insert_lines(arg(0, 1)),
            b'M' => self.delete_lines(arg(0, 1)),
            b'b' => self.repeat_previous(arg(0, 1)),
            b'I' => self.tab_forward(arg(0, 1)),
            b'Z' => self.tab_backward(arg(0, 1)),
            b'W' | b'g' if n > 1 => return Outcome::Malformed,
            b'W' => match mode {
                0 => self.set_tab_stop(true),
                2 => self.set_tab_stop(false),
                5 => self.clear_tab_stops(),
                _ => return Outcome::Unsupported,
            },
            b'g' => match mode {
                0 => self.set_tab_stop(false),
                3 => self.clear_tab_stops(),
                _ => return Outcome::Unsupported,
            },
            b'S' => self.scroll_up(arg(0, 1)),
            b'T' => self.scroll_down(arg(0, 1)),
            b'r' => {
                let rows = self.rows();
                if !self.set_scroll_region(arg(0, 1), arg(1, rows)) {
                    // 上下が逆か同じになる指定。領域もカーソルも変えていない。
                    return Outcome::Malformed;
                }
            }
            b'h' | b'l' => return self.set_modes(0, &params[..n], final_byte == b'h'),
            // カーソルの保存と復元（SCOSC、SCORC）。引数つきの `s` は左右のマージンの指定で、対応していない。
            b's' if n == 0 => self.save_cursor(),
            b'u' if n == 0 => self.restore_cursor(),
            b'c' if mode == 0 => return self.reply_primary_attributes(),
            b'n' => {
                return match mode {
                    5 => self.reply(b"\x1b[0n"),
                    6 => self.reply_cursor_position(false),
                    _ => Outcome::Unsupported,
                };
            }
            b't' => {
                let (rows, cols) = (self.rows, self.cols);
                let (cw, ch) = (
                    usize::from(self.reply_config.cell_width_px),
                    usize::from(self.reply_config.cell_height_px),
                );
                return match mode {
                    14 => {
                        let (w, h) = self.reply_config.grid_pixels(cols, rows);
                        self.reply_fmt(format_args!("\x1b[4;{h};{w}t"))
                    }
                    16 => self.reply_fmt(format_args!("\x1b[6;{ch};{cw}t")),
                    18 => self.reply_fmt(format_args!("\x1b[8;{rows};{cols}t")),
                    // 画面全体の文字数は Ghostty と同じく現在の端末の行列数で答える。
                    19 if n == 1 => self.reply_fmt(format_args!("\x1b[9;{rows};{cols}t")),
                    22 | 23 if n <= 2 && matches!(arg(1, 0), 0 | 2) => {
                        if mode == 22 {
                            self.save_title();
                        } else {
                            self.restore_title();
                        }
                        Outcome::Executed
                    }
                    // アイコン名とウィンドウの操作。タイトルの報告には答えない。
                    _ => Outcome::Ignored,
                };
            }
            // キーボードのランプ。
            b'q' => return Outcome::Ignored,
            // 左右のマージンなど。
            _ => return Outcome::Unsupported,
        }
        Outcome::Executed
    }

    /// `?` の印が付いた CSI。
    fn csi_question(&mut self, final_byte: u8) -> Outcome {
        let params = self.parser.params;
        let n = usize::from(self.parser.nparams);
        let mode = if n > 0 { params[0] } else { 0 };
        match final_byte {
            b'h' | b'l' => self.set_modes(b'?', &params[..n], final_byte == b'h'),
            b's' | b'r' => self.save_or_restore_modes(&params[..n], final_byte == b'r'),
            b'W' if n == 1 && mode == 5 => {
                self.reset_tab_stops();
                Outcome::Executed
            }
            b'J' | b'K' if n <= 1 && mode <= 2 => {
                self.selective_erase(mode, final_byte == b'J');
                Outcome::Executed
            }
            b'n' => match mode {
                6 => self.reply_cursor_position(true),
                // 配色の明暗。1 は暗い配色、2 は明るい配色。
                996 => self.reply_color_scheme(),
                998 if n == 1 => self.reply_visibility(),
                _ => Outcome::Unsupported,
            },
            // 応答の CSI ? flags u を問い直さない。
            b'u' if n == 0 => {
                let flags = u8::from(self.disambiguate_keys());
                self.reply_fmt(format_args!("\x1b[?{flags}u"))
            }
            b'm' if n == 1 && mode == 4 => {
                let level = self.modify_other_keys;
                self.reply_fmt(format_args!("\x1b[>4;{level}m"))
            }
            b'u' | b'm' => Outcome::Ignored,
            _ => Outcome::Unsupported,
        }
    }

    /// `>`、`=`、`<` の印が付いた CSI。
    fn csi_other_private(&mut self, private: u8, final_byte: u8) -> Outcome {
        let mode = if self.parser.nparams > 0 {
            self.parser.params[0]
        } else {
            0
        };
        match (private, final_byte) {
            // 端末の版（DA2）。
            (b'>', b'c') if mode == 0 => self.reply(b"\x1b[>1;10;0c"),
            // 端末の名前と版（XTVERSION）。
            (b'>', b'q') if mode == 0 => self.reply_fmt(format_args!(
                "\x1bP>|hayatty-vt {}\x1b\\",
                env!("CARGO_PKG_VERSION")
            )),
            (b'>', b'm' | b'n') if mode == 4 => {
                let level = match (final_byte, self.parser.nparams) {
                    (_, 1) => 0,
                    (b'm', 2) if self.parser.params[1] <= 2 => self.parser.params[1] as u8,
                    _ => return Outcome::Ignored,
                };
                self.modify_other_keys = level;
                Outcome::Executed
            }
            (b'>', b'm' | b'n') => Outcome::Ignored,
            (b'>' | b'<' | b'=', b'u') => {
                let stack = &mut self.keyboard_stack[self.alternate_screen() as usize];
                // 実装しているフラグ 1 だけを受け入れる。満杯なら最古の値が落ちる。
                let flag = mode & 1;
                match (private, self.parser.nparams) {
                    (b'>', 0..=1) => *stack = (*stack << 1) | flag,
                    (b'<', 0..=1) => {
                        *stack = stack.checked_shr(u32::from(mode.max(1))).unwrap_or(0)
                    }
                    (b'=', 1) => *stack = (*stack & !1) | flag,
                    (b'=', 2) => match self.parser.params[1] {
                        1 => *stack = (*stack & !1) | flag,
                        2 => *stack |= flag,
                        3 => *stack &= !flag,
                        _ => return Outcome::Ignored,
                    },
                    _ => return Outcome::Ignored,
                }
                Outcome::Executed
            }
            _ => Outcome::Unsupported,
        }
    }

    /// 中間バイトが付いた CSI。
    fn csi_intermediate(&mut self, private: u8, interm: [u8; 2], final_byte: u8) -> Outcome {
        let mode = if self.parser.nparams > 0 {
            self.parser.params[0]
        } else {
            0
        };
        match (private, interm, final_byte) {
            (0, [b'!', 0], b'p') if self.parser.nparams == 0 => {
                self.soft_reset();
                Outcome::Executed
            }
            // DECSCA。以後に印字する文字を選択消去から保護する。
            (0, [b'"', 0], b'q') if self.parser.nparams <= 1 && mode <= 2 => {
                if mode == 1 {
                    self.cur_style.attrs |= attr::PROTECTED;
                } else {
                    self.cur_style.attrs &= !attr::PROTECTED;
                }
                self.style_dirty = true;
                Outcome::Executed
            }
            // モードの問い合わせ（DECRQM）。
            (b'?', [b'$', 0], b'p') => {
                let state = self.private_mode_state(mode);
                self.reply_fmt(format_args!("\x1b[?{mode};{state}$y"))
            }
            (0, [b'$', 0], b'p') => {
                let state = self.ansi_mode_state(mode);
                self.reply_fmt(format_args!("\x1b[{mode};{state}$y"))
            }
            // DECSCUSR。省略と 0 は Hayatty の既定の形に戻す。
            (0, [b' ', 0], b'q') => {
                use crate::CursorShape;
                if self.parser.nparams > 1 {
                    return Outcome::Malformed;
                }
                self.modes.cursor_shape = match mode {
                    0 => CursorShape::default(),
                    1 | 2 => CursorShape::Block,
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => return Outcome::Unsupported,
                };
                self.modes.cursor_blink = (mode != 0).then_some(mode % 2 == 1);
                self.modes.blink_requested = false;
                Outcome::Executed
            }
            _ => Outcome::Unsupported,
        }
    }

    /// XTSAVE / XTRESTORE。保存先はモード番号の大きさにかかわらず一定にする。
    fn save_or_restore_modes(&mut self, params: &[u16], restore: bool) -> Outcome {
        const MODES: &[u16] = &[
            1, 5, 6, 7, 9, 12, 25, 45, 47, 66, 67, 1000, 1002, 1003, 1004, 1005, 1006, 1007, 1015,
            1016, 1047, 1048, 1049, 2004, 2026, 2027, 2031, 2033, 2048,
        ];
        const {
            assert!(MODES.len() * 2 <= u64::BITS as usize);
        }
        let mut seen = Seen::default();
        for &mode in params {
            let Some(index) = MODES.iter().position(|&m| m == mode) else {
                seen.add(Outcome::Unsupported);
                continue;
            };
            let shift = index * 2;
            if restore {
                let value = (self.pext.saved_modes >> shift) & 3;
                // 未保存のモードは変更しない。設定時の副作用は通常の切り替えとそろえる。
                seen.add(if value == 0 {
                    Outcome::Ignored
                } else {
                    self.set_private_mode(mode, value == 1)
                });
            } else {
                let value = match mode {
                    // 問い合わせには実際の点滅を返すが、保存するのは要求の有無だけにする。
                    12 => 2 - u64::from(self.modes.blink_requested),
                    _ => u64::from(self.private_mode_state(mode)),
                };
                debug_assert!(matches!(value, 1 | 2));
                self.pext.saved_modes = (self.pext.saved_modes & !(3 << shift)) | (value << shift);
                seen.add(Outcome::Executed);
            }
        }
        seen.combined()
    }

    /// モードを設定する（`h`）か、解除する（`l`）。`private` は、先頭の印（無ければ 0）。
    ///
    /// モードごとの扱いも記録する。返り値は、シーケンスの全体としての扱いである。
    fn set_modes(&mut self, private: u8, params: &[u16], on: bool) -> Outcome {
        if params.is_empty() {
            return Outcome::Malformed;
        }
        let mut seen = Seen::default();
        for &p in params {
            let outcome = if private == b'?' {
                self.set_private_mode(p, on)
            } else {
                match p {
                    4 => {
                        self.insert_mode = on;
                        Outcome::Executed
                    }
                    20 => {
                        self.newline_mode = on;
                        Outcome::Executed
                    }
                    _ => Outcome::Unsupported,
                }
            };
            self.note(outcome, || SeqKey::mode(private, u32::from(p), on));
            seen.add(outcome);
        }
        seen.combined()
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) -> Outcome {
        self.screen.record(mode, on);
        if let Some(tracking) = mouse_tracking_mode(mode) {
            if on != (self.mouse.tracking == tracking) {
                self.mouse.mark_changed();
                self.mouse.tracking = if on { tracking } else { MouseTracking::Off };
            }
            return Outcome::Executed;
        }
        if let Some(encoding) = mouse_encoding_mode(mode) {
            if on != (self.mouse.encoding == encoding) {
                self.mouse.mark_changed();
                self.mouse.encoding = if on { encoding } else { MouseEncoding::Legacy };
            }
            return Outcome::Executed;
        }
        match mode {
            1 => self.modes.app_cursor_keys = on,
            5 => self.modes.reverse_video = on,
            6 => {
                self.modes.origin = on;
                self.cursor_address(0, 0);
            }
            66 => self.modes.app_keypad = on,
            7 => self.set_autowrap(on),
            12 => self.modes.blink_requested = on,
            25 => self.modes.cursor_visible = on,
            // 逆折り返しと DECBKM は上で記録した設定だけを使う。
            45 | 67 => {}
            // 代替画面。xterm と同じ動きにしてある。
            //
            // - 47 は、切り替えるだけ。どちらの画面も消さない
            // - 1047 は、入るときは切り替えるだけで、出るときに、代替画面を消してから戻る
            // - 1049 は、入るときにカーソルを保存して、切り替えて、代替画面を消す。出るときは、
            //   戻ってから、カーソルを復元する
            47 => {
                if on {
                    self.cancel_image_transfer();
                    self.enter_alt_screen();
                } else {
                    self.discard_alternate_images();
                    self.leave_alt_screen();
                }
            }
            1047 => {
                if on {
                    self.cancel_image_transfer();
                    self.enter_alt_screen();
                } else {
                    if self.alternate_screen() {
                        self.erase_display(2);
                    }
                    self.discard_alternate_images();
                    self.leave_alt_screen();
                }
            }
            1048 => {
                if on {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => {
                if on {
                    self.save_cursor();
                    self.cancel_image_transfer();
                    self.enter_alt_screen();
                    self.erase_display(2);
                } else {
                    self.discard_alternate_images();
                    self.leave_alt_screen();
                    self.restore_cursor();
                }
            }
            1004 => self.modes.focus_events = on,
            1007 => {
                // キーへ変換中の端数だけを捨てる。マウス報告中のドラッグは継続する。
                if self.modes.alternate_scroll != on
                    && self.mouse.tracking == MouseTracking::Off
                    && self.alternate_screen()
                {
                    self.mouse.mark_changed();
                }
                self.modes.alternate_scroll = on;
            }
            2004 => self.modes.bracketed_paste = on,
            2026 => self.modes.sync_output = on,
            2027 => self.modes.graphemes = on,
            2031 => self.modes.color_scheme_updates = on,
            2033 => {
                self.modes.visibility_updates = on;
                if on {
                    return self.reply_visibility();
                }
            }
            2048 => {
                if on {
                    self.size_reports = SizeReports::On;
                    return self.reply_size();
                }
                self.size_reports = SizeReports::Off;
            }
            // Windows のキー入力の形式。
            9001 => {
                return Outcome::Ignored;
            }
            _ => return Outcome::Unsupported,
        }
        Outcome::Executed
    }

    // 直前の SGR やリンクの変更が、まだセルに反映されていないこともある。
    #[inline]
    fn apply_sgr_style(&mut self, style: Style) {
        if style != self.cur_style {
            self.cur_style = style;
            self.style_dirty = true;
        }
    }

    /// SGR（表示属性）を実行する。返り値は、シーケンスの全体としての扱いである。
    ///
    /// `AUDIT` が真なら、指定 1 つごとに扱いを記録する。偽なら、扱えなかった指定だけを数える。
    /// 色の多い出力が通る経路なので、記録が要らないときの処理を増やさないように、型で分けてある。
    fn sgr<const AUDIT: bool>(&mut self, params: &[u16], sub_mask: u32) -> Outcome {
        if params.is_empty() {
            self.apply_sgr_style(self.cur_style.reset_sgr());
            if AUDIT {
                self.note_slow(SeqKey::sgr(0), Outcome::Executed);
            }
            return Outcome::Executed;
        }
        let mut st = self.cur_style;
        let mut i = 0;
        // 実行できた指定があったかと、実行できなかった指定の扱い。
        let mut any_ok = false;
        let mut bad = Outcome::Executed;
        while i < params.len() {
            let p = params[i];
            // このパラメータにコロンでつながる値の数。
            let mut subs = 0;
            while i + 1 + subs < params.len() && sub_mask & (1 << (i + 1 + subs)) != 0 {
                subs += 1;
            }
            let mut skip = 0;
            let mut outcome = Outcome::Executed;
            match p {
                0 => st = st.reset_sgr(),
                1 => st.attrs |= attr::BOLD,
                2 => st.attrs |= attr::DIM,
                3 => st.attrs |= attr::ITALIC,
                4 => {
                    let kind = match &params[i + 1..i + 1 + subs] {
                        [] | [1] => Underline::Single,
                        [0] => Underline::None,
                        [2] => Underline::Double,
                        [3] => Underline::Curly,
                        [4] => Underline::Dotted,
                        [5] => Underline::Dashed,
                        _ => {
                            outcome = Outcome::Partly;
                            Underline::Single
                        }
                    };
                    st.set_underline(kind);
                }
                7 => st.attrs |= attr::REVERSE,
                8 => st.attrs |= attr::HIDDEN,
                9 => st.attrs |= attr::STRIKE,
                21 => st.set_underline(Underline::Double),
                22 => st.attrs &= !(attr::BOLD | attr::DIM),
                23 => st.attrs &= !attr::ITALIC,
                24 => st.set_underline(Underline::None),
                27 => st.attrs &= !attr::REVERSE,
                28 => st.attrs &= !attr::HIDDEN,
                29 => st.attrs &= !attr::STRIKE,
                30..=37 => st.fg = Color::indexed((p - 30) as u8),
                39 => st.fg = Color::DEFAULT,
                40..=47 => st.bg = Color::indexed((p - 40) as u8),
                49 => st.bg = Color::DEFAULT,
                53 => st.attrs |= attr::OVERLINE,
                55 => st.attrs &= !attr::OVERLINE,
                59 => st.ul = Color::DEFAULT,
                90..=97 => st.fg = Color::indexed((p - 90 + 8) as u8),
                100..=107 => st.bg = Color::indexed((p - 100 + 8) as u8),
                38 | 48 | 58 => {
                    let color = if subs > 0 {
                        ext_color_colon(&params[i + 1..i + 1 + subs])
                    } else {
                        let (color, used) = ext_color_semicolon(&params[i + 1..]);
                        skip = used;
                        color
                    };
                    match color {
                        Some(c) => match p {
                            38 => st.fg = c,
                            48 => st.bg = c,
                            _ => st.ul = c,
                        },
                        None => outcome = Outcome::Malformed,
                    }
                }
                // 点滅、フォントの切り替えなど。
                _ => outcome = Outcome::Unsupported,
            }
            if outcome == Outcome::Executed {
                any_ok = true;
            } else {
                if outcome == Outcome::Partly {
                    any_ok = true;
                }
                bad = outcome;
            }
            if AUDIT || outcome != Outcome::Executed {
                self.note_slow(SeqKey::sgr(u32::from(p)), outcome);
            }
            i += 1 + subs + skip;
        }
        self.apply_sgr_style(st);
        match bad {
            Outcome::Executed => Outcome::Executed,
            _ if any_ok => Outcome::Partly,
            other => other,
        }
    }
}

/// 複数の指定を持つシーケンスの、全体としての扱いを決める。
#[derive(Default)]
struct Seen {
    executed: bool,
    ignored: bool,
    unsupported: bool,
    malformed: bool,
}

impl Seen {
    fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Executed => self.executed = true,
            Outcome::Partly => {
                self.executed = true;
                self.unsupported = true;
            }
            Outcome::Ignored => self.ignored = true,
            Outcome::Unsupported | Outcome::Dropped => self.unsupported = true,
            Outcome::Malformed => self.malformed = true,
        }
    }

    /// 扱えない指定が無ければ、実行したか、無視したかのどちらか。扱えない指定があれば、
    /// 実行できた指定があるかどうかで「一部」かどうかが決まる。
    fn combined(&self) -> Outcome {
        match (self.unsupported || self.malformed, self.executed) {
            (false, true) => Outcome::Executed,
            (false, false) => Outcome::Ignored,
            (true, true) => Outcome::Partly,
            (true, false) if self.unsupported => Outcome::Unsupported,
            (true, false) => Outcome::Malformed,
        }
    }
}

/// 2 つに分かれたバイト列の先頭にある 10 進の数。数字で始まらないか、長すぎれば [`SeqKey::NO_NUMBER`]。
fn leading_number(head: &[u8], tail: &[u8]) -> u32 {
    let mut n = 0u32;
    let mut digits = 0;
    for &b in head.iter().chain(tail) {
        if !b.is_ascii_digit() {
            break;
        }
        digits += 1;
        if digits > 9 {
            return SeqKey::NO_NUMBER;
        }
        n = n * 10 + u32::from(b - b'0');
    }
    if digits == 0 { SeqKey::NO_NUMBER } else { n }
}

#[inline]
fn byte(v: u16) -> u8 {
    v.min(255) as u8
}

/// `38;5;n` と `38;2;r;g;b` の、38 より後ろを読む。返り値は、色と、消費したパラメータの数。
fn ext_color_semicolon(rest: &[u16]) -> (Option<Color>, usize) {
    match rest {
        [5, n, ..] => (Some(Color::indexed(byte(*n))), 2),
        [2, r, g, b, ..] => (Some(Color::rgb(byte(*r), byte(*g), byte(*b))), 4),
        // 形が崩れている。残りを全部読み捨てる。
        _ => (None, rest.len()),
    }
}

/// `38:5:n`、`38:2:r:g:b`、`38:2:色空間:r:g:b` の、38 より後ろを読む。
fn ext_color_colon(subs: &[u16]) -> Option<Color> {
    match subs {
        [5, n, ..] => Some(Color::indexed(byte(*n))),
        [2, r, g, b] => Some(Color::rgb(byte(*r), byte(*g), byte(*b))),
        [2, _, r, g, b, ..] => Some(Color::rgb(byte(*r), byte(*g), byte(*b))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_byte_run_includes_printable_ascii_up_to_a_control() {
        let mut t = Terminal::new(80, 2, Default::default());
        let mixed = "字1字ID=42 件12345678数1234567890123456末尾OK";
        let input = format!("{mixed}\r1234567890123456字");
        assert_eq!(
            t.print_three_byte_run::<false>(input.as_bytes()),
            mixed.len()
        );
        assert_eq!(t.row_text(0), mixed);
    }

    #[test]
    fn repeat_sgr_only_needs_one_style_sync() {
        for audit in [false, true] {
            let mut t = Terminal::new(120, 2, Default::default());
            t.set_audit(audit);
            let mut syncs = 0;
            for _ in 0..120 {
                t.feed(b"\x1b[31m");
                syncs += usize::from(t.style_dirty);
                t.feed(b"X");
                assert!(!t.style_dirty);
            }
            assert_eq!(syncs, 1);
            t.feed(b"\x1b[32;31m\x1b[999m");
            assert!(!t.style_dirty);
            t.feed(b"\x1b[mX\x1b[m");
            assert!(!t.style_dirty);
        }
    }

    #[test]
    fn repeated_sgr_preserves_history_reports_and_audit() {
        let input = "\x1b[31m\x1b[31m赤\x1b[31;999mX\x1bP$qm\x1b\\\r\n2\r\n3";
        for i in 0..=input.len() {
            let mut t = Terminal::new(12, 2, Default::default());
            t.set_audit(true);
            let first = t.first_screen_line_id();
            let (a, b) = input.as_bytes().split_at(i);
            t.feed(a);
            t.feed(b);
            assert!(t.first_screen_line_id() > first);
            assert_eq!(t.logical_line_text(first).as_deref(), Some("赤X"));
            assert_eq!(t.take_replies(), b"\x1bP1$r0;38:5:1m\x1b\\");
            let audit = t.take_audit();
            assert_eq!(
                audit
                    .iter()
                    .filter(|r| r.key == SeqKey::sgr(31) && r.outcome == Outcome::Executed)
                    .count(),
                3
            );
            assert!(
                audit
                    .iter()
                    .any(|r| r.key == SeqKey::sgr(999) && r.outcome == Outcome::Unsupported)
            );
        }
    }

    #[test]
    fn unchanged_sgr_preserves_pending_color_link_and_protection() {
        let input = "\x1b[31;44m\x1b[31;44mあ\x1b[K\x1b]8;;https://example.com\x07\x1b[31mA\x1b[1\"q\x1b[31mB\x1b[m\x1b[mC";
        for i in 0..=input.len() {
            let mut t = Terminal::new(12, 2, Default::default());
            let (a, b) = input.as_bytes().split_at(i);
            t.feed(a);
            t.feed(b);
            let style = |n| t.style_of(t.row_cells(0)[n]);
            assert_eq!(style(0).fg, Color::indexed(1));
            assert_eq!(style(0).bg, Color::indexed(4));
            assert_eq!(style(5).bg, Color::indexed(4));
            assert_ne!(style(2).link, 0);
            assert_eq!(style(2).attrs & attr::PROTECTED, 0);
            assert_ne!(style(3).attrs & attr::PROTECTED, 0);
            assert_eq!(style(4), style(3).reset_sgr());
        }
    }
}
