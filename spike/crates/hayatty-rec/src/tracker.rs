//! 記録の間、画面の状態を追い、届いた問い合わせに答える端末。
//!
//! 記録する道具は、表示を持たない。それでも、アプリは端末に問い合わせ（カーソルの位置、端末の
//! 種類、色など）を送り、応答を待つ。応答が無いと、アプリは待ち続けるか、違う動きをする。
//! そこで、届いた出力を端末の実装に流して、応答を作る。
//!
//! 応答は、決まった種類だけを返す。クリップボードの読み出しや、タイトルの報告のように、
//! 画面の外の情報を入力として送り返すものには答えない。長すぎる応答も捨てる。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, Rgb};

use crate::format::ReplyKind;

/// 応答 1 つの長さの上限。超えたものは返さない。
pub const MAX_REPLY_BYTES: usize = 256;

/// セル 1 つの大きさ（ピクセル）。ピクセルでの大きさを尋ねられたときに使う、仮の値である。
pub const CELL_WIDTH_PX: u16 = 8;
pub const CELL_HEIGHT_PX: u16 = 16;

/// 端末が返す応答。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub kind: ReplyKind,
    pub bytes: Vec<u8>,
}

/// 記録の間に使う端末。
pub trait Tracker {
    /// 実装の名前と版。記録の見出しに書く。
    fn name(&self) -> String;

    /// 届いた出力を流す。
    fn feed(&mut self, bytes: &[u8]);

    fn resize(&mut self, cols: u16, rows: u16);

    /// たまっている応答を取り出す。届いた問い合わせの順に並ぶ。
    fn take_replies(&mut self) -> Vec<Reply>;

    /// 画面の行。行末の空白は取り除いてある。
    fn screen_rows(&self) -> Vec<String>;

    /// カーソルの位置（行、列）。0 始まり。
    fn cursor(&self) -> (usize, usize);

    /// 代替画面を表示しているか。
    fn alternate_screen(&self) -> bool;

    /// 答えないと決めた問い合わせの数。種類ごと。
    fn refused(&self) -> &BTreeMap<&'static str, u64>;

    /// 画面に文字列があるか。行をまたぐ文字列は探さない。
    fn screen_contains(&self, needle: &str) -> bool {
        self.screen_rows().iter().any(|row| row.contains(needle))
    }

    /// 同期出力の枠が閉じないまま、決めた時間が過ぎていたら、ためてあるぶんを画面へ反映する。
    /// 反映して画面が変わったら、真を返す。記録の主ループが、毎回呼ぶ。
    ///
    /// 受け取った出力をすぐ画面へ反映する実装では、何もしない。
    fn settle(&mut self) -> bool {
        false
    }

    /// 受け取ったが、まだ画面へ反映していないバイト数。0 でない間、画面は古い。
    fn pending_bytes(&self) -> usize {
        0
    }
}

/// 使う端末の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackerKind {
    /// alacritty_terminal で状態を追い、応答する（既定）。
    Alacritty,
    /// alacritty_terminal で状態を追うが、応答はしない。
    Silent,
    /// hayatty-vt で状態を追い、応答する。
    Hayatty,
}

impl TrackerKind {
    pub fn parse(name: &str) -> Option<TrackerKind> {
        match name {
            "alacritty" => Some(TrackerKind::Alacritty),
            "none" | "silent" => Some(TrackerKind::Silent),
            "hayatty" => Some(TrackerKind::Hayatty),
            _ => None,
        }
    }

    pub fn create(self, cols: u16, rows: u16) -> Box<dyn Tracker> {
        match self {
            TrackerKind::Alacritty => Box::new(AlacrittyTracker::new(cols, rows, true)),
            TrackerKind::Silent => Box::new(AlacrittyTracker::new(cols, rows, false)),
            TrackerKind::Hayatty => Box::new(HayattyTracker::new(cols, rows)),
        }
    }
}

/// 色の問い合わせに答えるときの色。暗い背景の配色である。
const FOREGROUND: Rgb = Rgb {
    r: 0xD0,
    g: 0xD0,
    b: 0xD0,
};
const BACKGROUND: Rgb = Rgb {
    r: 0x1E,
    g: 0x1E,
    b: 0x1E,
};

/// 256 色の表の色。0〜15 は基本の 16 色、16〜231 は 6×6×6 の色、232〜255 は灰色である。
fn palette(index: usize) -> Rgb {
    const BASE: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00),
        (0xCD, 0x00, 0x00),
        (0x00, 0xCD, 0x00),
        (0xCD, 0xCD, 0x00),
        (0x00, 0x00, 0xEE),
        (0xCD, 0x00, 0xCD),
        (0x00, 0xCD, 0xCD),
        (0xE5, 0xE5, 0xE5),
        (0x7F, 0x7F, 0x7F),
        (0xFF, 0x00, 0x00),
        (0x00, 0xFF, 0x00),
        (0xFF, 0xFF, 0x00),
        (0x5C, 0x5C, 0xFF),
        (0xFF, 0x00, 0xFF),
        (0x00, 0xFF, 0xFF),
        (0xFF, 0xFF, 0xFF),
    ];
    match index {
        0..=15 => {
            let (r, g, b) = BASE[index];
            Rgb { r, g, b }
        }
        16..=231 => {
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            Rgb {
                r: level(i / 36),
                g: level(i / 6 % 6),
                b: level(i % 6),
            }
        }
        232..=255 => {
            let v = (8 + (index - 232) * 10) as u8;
            Rgb { r: v, g: v, b: v }
        }
        // 257 は背景。256（文字）、258（カーソル）と、そのほかは、文字の色で答える。
        257 => BACKGROUND,
        _ => FOREGROUND,
    }
}

/// alacritty_terminal からの出来事を受け取る。
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<Event>>>);

impl EventListener for Collector {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

/// 端末が書こうとした文字列を、応答の種類に分ける。返さないものは、理由の名前を返す。
fn classify_written(text: &str) -> Result<ReplyKind, &'static str> {
    let b = text.as_bytes();
    let Some(rest) = b.strip_prefix(b"\x1b[") else {
        return Err("other");
    };
    let Some(&last) = rest.last() else {
        return Err("other");
    };
    match (rest.first(), last) {
        // Alacritty を使う記録では、キーボードの拡張を通知しない。
        (Some(b'?'), b'u') => Err("kitty-keyboard"),
        (Some(b'?'), b'c') => Ok(ReplyKind::PrimaryAttributes),
        (Some(b'>'), b'c') => Ok(ReplyKind::SecondaryAttributes),
        (_, b'n') => Ok(ReplyKind::Status),
        (_, b'R') => Ok(ReplyKind::CursorPosition),
        (_, b'y') if rest.ends_with(b"$y") => Ok(ReplyKind::Mode),
        (_, b't') => Ok(ReplyKind::Size),
        _ => Err("other"),
    }
}

/// alacritty_terminal を使う端末。
pub struct AlacrittyTracker {
    term: Term<Collector>,
    parser: ansi::Processor,
    events: Collector,
    cols: u16,
    rows: u16,
    reply: bool,
    refused: BTreeMap<&'static str, u64>,
}

impl AlacrittyTracker {
    /// `reply` が偽なら、状態を追うだけで、応答を作らない。
    pub fn new(cols: u16, rows: u16, reply: bool) -> Self {
        let events = Collector::default();
        let size = TermSize::new(usize::from(cols.max(2)), usize::from(rows.max(1)));
        // 履歴は要らない。画面の状態だけを追う。
        let config = Config {
            scrolling_history: 0,
            ..Config::default()
        };
        AlacrittyTracker {
            term: Term::new(config, &size, events.clone()),
            parser: ansi::Processor::new(),
            events,
            cols,
            rows,
            reply,
            refused: BTreeMap::new(),
        }
    }
}

impl Tracker for AlacrittyTracker {
    fn name(&self) -> String {
        if self.reply {
            "alacritty_terminal 0.26.0".to_string()
        } else {
            "alacritty_terminal 0.26.0（応答なし）".to_string()
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
        self.term.resize(TermSize::new(
            usize::from(cols.max(2)),
            usize::from(rows.max(1)),
        ));
    }

    fn take_replies(&mut self) -> Vec<Reply> {
        let events: Vec<Event> = {
            let mut guard = self.events.0.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut out = Vec::new();
        for event in events {
            let made: Result<Reply, &'static str> = match event {
                Event::PtyWrite(text) => classify_written(&text).map(|kind| Reply {
                    kind,
                    bytes: text.into_bytes(),
                }),
                Event::ColorRequest(index, format) => Ok(Reply {
                    kind: ReplyKind::Color,
                    bytes: format(palette(index)).into_bytes(),
                }),
                Event::TextAreaSizeRequest(format) => Ok(Reply {
                    kind: ReplyKind::Size,
                    bytes: format(WindowSize {
                        num_lines: self.rows,
                        num_cols: self.cols,
                        cell_width: CELL_WIDTH_PX,
                        cell_height: CELL_HEIGHT_PX,
                    })
                    .into_bytes(),
                }),
                // クリップボードの中身は、決して送り返さない。
                Event::ClipboardLoad(..) => Err("clipboard-read"),
                // タイトル、ベル、描き直しの合図などは、応答ではない。
                _ => continue,
            };
            match made {
                Ok(reply) if !self.reply => {
                    let _ = reply;
                    *self.refused.entry("replies-disabled").or_insert(0) += 1;
                }
                Ok(reply) if reply.bytes.len() > MAX_REPLY_BYTES => {
                    *self.refused.entry("too-long").or_insert(0) += 1;
                }
                Ok(reply) => out.push(reply),
                Err(why) => *self.refused.entry(why).or_insert(0) += 1,
            }
        }
        out
    }

    fn screen_rows(&self) -> Vec<String> {
        let grid = self.term.grid();
        let cols = grid.columns();
        (0..grid.screen_lines())
            .map(|line| {
                let row = &grid[Line(line as i32)];
                let mut text = String::new();
                for c in 0..cols {
                    let cell = &row[Column(c)];
                    if cell
                        .flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                    {
                        continue;
                    }
                    text.push(cell.c);
                    if let Some(zero_width) = cell.zerowidth() {
                        text.extend(zero_width);
                    }
                }
                text.trim_end().to_string()
            })
            .collect()
    }

    fn cursor(&self) -> (usize, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    fn alternate_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    fn refused(&self) -> &BTreeMap<&'static str, u64> {
        &self.refused
    }

    // alacritty_terminal のパーサは、同期出力の枠（`CSI ? 2026 h` から `l` まで）の中のバイト列を
    // ためておき、枠が閉じたときに画面へ反映する。枠が閉じないときの打ち切り（150 ms）は、
    // 使う側が時刻を見て行う決まりである。ここで行わないと、画面が古いままになる。
    fn settle(&mut self) -> bool {
        match self.parser.sync_timeout().sync_timeout() {
            Some(deadline) if std::time::Instant::now() >= deadline => {
                self.parser.stop_sync(&mut self.term);
                true
            }
            _ => false,
        }
    }

    fn pending_bytes(&self) -> usize {
        self.parser.sync_bytes_count()
    }
}

/// hayatty-vt を使う端末。
pub struct HayattyTracker {
    term: hayatty_vt::Terminal,
    refused: BTreeMap<&'static str, u64>,
}

impl HayattyTracker {
    pub fn new(cols: u16, rows: u16) -> Self {
        HayattyTracker {
            term: hayatty_vt::Terminal::new(
                usize::from(cols),
                usize::from(rows),
                hayatty_vt::HistoryConfig::disabled(),
            ),
            refused: BTreeMap::new(),
        }
    }
}

impl Tracker for HayattyTracker {
    fn name(&self) -> String {
        format!("hayatty-vt {}", env!("CARGO_PKG_VERSION"))
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.term.feed(bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(usize::from(cols), usize::from(rows));
    }

    fn take_replies(&mut self) -> Vec<Reply> {
        let mut out = Vec::new();
        for bytes in split_replies(&self.term.take_replies()) {
            if bytes.len() > MAX_REPLY_BYTES {
                *self.refused.entry("too-long").or_insert(0) += 1;
                continue;
            }
            out.push(Reply {
                kind: classify_reply(bytes),
                bytes: bytes.to_vec(),
            });
        }
        out
    }

    fn screen_rows(&self) -> Vec<String> {
        (0..self.term.rows())
            .map(|r| self.term.row_text(r).trim_end().to_string())
            .collect()
    }

    fn cursor(&self) -> (usize, usize) {
        self.term.cursor()
    }

    fn alternate_screen(&self) -> bool {
        self.term.alternate_screen()
    }

    fn refused(&self) -> &BTreeMap<&'static str, u64> {
        &self.refused
    }
}

/// つながった応答を、1 つずつに分ける。
///
/// 応答は、CSI（`ESC [` から終端バイトまで）か、OSC と DCS（`ESC ]` か `ESC P` から、BEL か
/// `ESC \` まで）のどれかである。
fn split_replies(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let len = match bytes {
            [0x1B, b'[', rest @ ..] => rest
                .iter()
                .position(|b| (0x40..=0x7E).contains(b))
                .map_or(bytes.len(), |i| i + 3),
            [0x1B, b']' | b'P', rest @ ..] => {
                let mut end = bytes.len();
                for (i, &b) in rest.iter().enumerate() {
                    if b == 0x07 {
                        end = i + 3;
                        break;
                    }
                    if b == 0x1B && rest.get(i + 1) == Some(&b'\\') {
                        end = i + 4;
                        break;
                    }
                }
                end
            }
            _ => bytes.len(),
        };
        let (one, rest) = bytes.split_at(len.min(bytes.len()));
        out.push(one);
        bytes = rest;
    }
    out
}

/// 応答 1 つの種類。
fn classify_reply(bytes: &[u8]) -> ReplyKind {
    match bytes {
        [0x1B, b']', b'4', b';', ..] | [0x1B, b']', b'1', b'0' | b'1' | b'2', b';', ..] => {
            ReplyKind::Color
        }
        [0x1B, b'P', b'>', b'|', ..] => ReplyKind::Version,
        [0x1B, b'P', b'0', b'$' | b'+', b'r', ..] => ReplyKind::Invalid,
        [0x1B, b'[', b'?', b'9', b'9', b'7', b';', ..] => ReplyKind::ColorScheme,
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => classify_written(text).unwrap_or(ReplyKind::Other),
            Err(_) => ReplyKind::Other,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replies(tracker: &mut dyn Tracker, input: &[u8]) -> Vec<(ReplyKind, String)> {
        tracker.feed(input);
        tracker
            .take_replies()
            .into_iter()
            .map(|r| (r.kind, String::from_utf8(r.bytes).unwrap()))
            .collect()
    }

    #[test]
    fn queries_are_answered_from_an_allow_list() {
        let mut t = AlacrittyTracker::new(100, 30, true);
        assert_eq!(
            replies(&mut t, b"\x1b[c"),
            [(ReplyKind::PrimaryAttributes, "\x1b[?6c".to_string())]
        );
        let da2 = replies(&mut t, b"\x1b[>c");
        assert_eq!(da2.len(), 1);
        assert_eq!(da2[0].0, ReplyKind::SecondaryAttributes);
        assert_eq!(
            replies(&mut t, b"\x1b[5n"),
            [(ReplyKind::Status, "\x1b[0n".to_string())]
        );
        assert_eq!(
            replies(&mut t, b"abc\r\n\x1b[6n"),
            [(ReplyKind::CursorPosition, "\x1b[2;1R".to_string())]
        );
        assert_eq!(
            replies(&mut t, b"\x1b[?25$p"),
            [(ReplyKind::Mode, "\x1b[?25;1$y".to_string())]
        );
        assert_eq!(
            replies(&mut t, b"\x1b[18t"),
            [(ReplyKind::Size, "\x1b[8;30;100t".to_string())]
        );
        // ピクセルでの大きさは、仮のセルの大きさから作る。
        assert_eq!(
            replies(&mut t, b"\x1b[14t"),
            [(ReplyKind::Size, "\x1b[4;480;800t".to_string())]
        );
        // 色の問い合わせには、尋ねたときの終端で答える。
        assert_eq!(
            replies(&mut t, b"\x1b]11;?\x1b\\"),
            [(
                ReplyKind::Color,
                "\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\".to_string()
            )]
        );
        assert_eq!(
            replies(&mut t, b"\x1b]10;?\x07"),
            [(
                ReplyKind::Color,
                "\x1b]10;rgb:d0d0/d0d0/d0d0\x07".to_string()
            )]
        );
        assert_eq!(
            replies(&mut t, b"\x1b]4;1;?\x07"),
            [(
                ReplyKind::Color,
                "\x1b]4;1;rgb:cdcd/0000/0000\x07".to_string()
            )]
        );
        assert!(t.refused().is_empty());
    }

    #[test]
    fn replies_come_in_the_order_of_the_queries() {
        let mut t = AlacrittyTracker::new(80, 24, true);
        let got = replies(&mut t, b"\x1b[5n\x1b]11;?\x07x\x1b[6n\x1b[c");
        let kinds: Vec<ReplyKind> = got.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            kinds,
            [
                ReplyKind::Status,
                ReplyKind::Color,
                ReplyKind::CursorPosition,
                ReplyKind::PrimaryAttributes
            ]
        );
        assert_eq!(got[2].1, "\x1b[1;2R");
    }

    #[test]
    fn clipboard_and_keyboard_queries_are_not_answered() {
        let mut t = AlacrittyTracker::new(80, 24, true);
        // OSC 52 の読み出し、タイトルの報告、Kitty のキーボードの問い合わせ。
        assert!(replies(&mut t, b"\x1b]52;c;?\x07").is_empty());
        assert!(replies(&mut t, b"\x1b[21t").is_empty());
        assert!(replies(&mut t, b"\x1b[?u").is_empty());
        // 何も返していないことと、断った理由が残ることを確かめる。
        assert!(t.refused().values().sum::<u64>() <= 2);
        assert_eq!(classify_written("\x1b[?0u"), Err("kitty-keyboard"));
        assert_eq!(classify_written("pasted text"), Err("other"));
        assert_eq!(classify_written("\x1b]52;c;aGVsbG8=\x07"), Err("other"));
    }

    #[test]
    fn a_silent_tracker_follows_the_screen_without_replying() {
        let mut t = AlacrittyTracker::new(40, 5, false);
        assert!(replies(&mut t, b"hello\r\n\x1b[6n\x1b[c").is_empty());
        assert_eq!(t.refused()["replies-disabled"], 2);
        assert_eq!(t.screen_rows()[0], "hello");
        assert_eq!(t.cursor(), (1, 0));
        assert!(t.screen_contains("ell"));
        assert!(!t.screen_contains("world"));
    }

    #[test]
    fn the_screen_follows_resizes_and_the_alternate_screen() {
        let mut t = AlacrittyTracker::new(20, 4, true);
        t.feed("日本語 text\r\n".as_bytes());
        assert_eq!(t.screen_rows()[0], "日本語 text");
        assert!(!t.alternate_screen());
        t.feed(b"\x1b[?1049h\x1b[2;3Halt");
        assert!(t.alternate_screen());
        assert_eq!(t.screen_rows()[1], "  alt");
        t.feed(b"\x1b[?1049l");
        assert!(!t.alternate_screen());
        assert_eq!(t.screen_rows()[0], "日本語 text");
        t.resize(30, 6);
        assert_eq!(t.screen_rows().len(), 6);
        assert_eq!(replies(&mut t, b"\x1b[18t")[0].1, "\x1b[8;6;30t");
    }

    #[test]
    fn an_unclosed_synchronized_update_is_applied_after_its_time_limit() {
        let mut t = AlacrittyTracker::new(40, 5, true);
        t.feed(b"before\r\n");
        assert_eq!(t.pending_bytes(), 0);
        assert!(!t.settle());

        // 枠が開いたまま、中身が届く。画面には、まだ出ない。
        t.feed(b"\x1b[?2026hDo you trust this folder?");
        assert!(t.pending_bytes() > 0);
        assert!(!t.screen_contains("Do you trust"));
        // 時間が過ぎる前は、何もしない。
        assert!(!t.settle());
        assert!(t.pending_bytes() > 0);

        // 上限（150 ms）を過ぎたら、ためてあるぶんを画面へ反映する。
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(t.settle());
        assert_eq!(t.pending_bytes(), 0);
        assert!(t.screen_contains("Do you trust"));
        assert!(!t.settle());

        // 枠が閉じた場合は、その場で反映されている。
        t.feed(b"\r\n\x1b[?2026hframe\x1b[?2026l");
        assert_eq!(t.pending_bytes(), 0);
        assert!(t.screen_contains("frame"));

        // hayatty-vt は、ためずに反映する。
        let mut h = HayattyTracker::new(40, 5);
        h.feed(b"\x1b[?2026hDo you trust");
        assert_eq!(h.pending_bytes(), 0);
        assert!(h.screen_contains("Do you trust"));
        assert!(!h.settle());
    }

    #[test]
    fn the_hayatty_tracker_classifies_the_replies_of_the_core() {
        let mut t = HayattyTracker::new(100, 30);
        let got = replies(
            &mut t,
            b"\x1b[c\x1b[>c\x1b[5n\x1b[6n\x1b[?6n\x1b[?25$p\x1b[18t\x1b[14t\x1b]11;?\x07\x1b]10;?\x1b\\\x1b]4;1;?\x07\x1b[>0q\x1b[?996n\x1bP$qx\x1b\\\x1b[?u\x1b]52;c;?\x07",
        );
        let kinds: Vec<ReplyKind> = got.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            kinds,
            [
                ReplyKind::PrimaryAttributes,
                ReplyKind::SecondaryAttributes,
                ReplyKind::Status,
                ReplyKind::CursorPosition,
                ReplyKind::CursorPosition,
                ReplyKind::Mode,
                ReplyKind::Size,
                ReplyKind::Size,
                ReplyKind::Color,
                ReplyKind::Color,
                ReplyKind::Color,
                ReplyKind::Version,
                ReplyKind::ColorScheme,
                ReplyKind::Invalid,
                ReplyKind::Other,
            ]
        );
        assert_eq!(got[13].1, "\x1bP0$r\x1b\\");
        // 記録形式に専用の番号がない設定の取得成功とキーボードの応答は Other に残す。
        assert_eq!(
            replies(&mut t, b"\x1bP$qm\x1b\\\x1bP$qr\x1b\\"),
            [
                (ReplyKind::Other, "\x1bP1$r0m\x1b\\".into()),
                (ReplyKind::Other, "\x1bP1$r1;30r\x1b\\".into()),
            ]
        );
        assert_eq!(got[14].1, "\x1b[?0u");
        assert_eq!(
            replies(&mut t, b"\x1b[>1u\x1b[?u\x1b[>4;2m\x1b[?4m"),
            [
                (ReplyKind::Other, "\x1b[?1u".into()),
                (ReplyKind::Other, "\x1b[>4;2m".into())
            ]
        );
        assert_eq!(got[8].1, "\x1b]11;rgb:1e1e/1e1e/1e1e\x07");
        assert_eq!(got[9].1, "\x1b]10;rgb:d0d0/d0d0/d0d0\x1b\\");
        assert_eq!(got[6].1, "\x1b[8;30;100t");
        // 画面と、代替画面の状態も追う。
        t.feed("日本語\x1b[?1049h".as_bytes());
        assert!(t.alternate_screen());
        t.feed(b"\x1b[?1049l");
        assert_eq!(t.screen_rows()[0], "日本語");
        assert_eq!(TrackerKind::parse("hayatty"), Some(TrackerKind::Hayatty));
    }

    #[test]
    fn replies_are_split_at_their_terminators() {
        let joined = b"\x1b[?62;22c\x1b]11;rgb:0000/0000/0000\x07\x1bP>|x 1\x1b\\\x1b[1;1R\x1b]10;rgb:1/2/3\x1b\\";
        let parts = split_replies(joined);
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0], b"\x1b[?62;22c");
        assert_eq!(parts[1], b"\x1b]11;rgb:0000/0000/0000\x07");
        assert_eq!(parts[2], b"\x1bP>|x 1\x1b\\");
        assert_eq!(parts[3], b"\x1b[1;1R");
        assert_eq!(parts[4], b"\x1b]10;rgb:1/2/3\x1b\\");
        assert_eq!(parts.concat(), joined);
        assert!(split_replies(b"").is_empty());
    }

    #[test]
    fn the_palette_follows_the_256_colour_layout() {
        assert_eq!(palette(0), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(palette(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(palette(21), Rgb { r: 0, g: 0, b: 255 });
        assert_eq!(palette(196), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(
            palette(231),
            Rgb {
                r: 255,
                g: 255,
                b: 255
            }
        );
        assert_eq!(palette(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(
            palette(255),
            Rgb {
                r: 238,
                g: 238,
                b: 238
            }
        );
        assert_eq!(palette(257), BACKGROUND);
        assert_eq!(palette(256), FOREGROUND);
    }
}
