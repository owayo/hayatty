//! 記録を、hayatty-vt と、比べる相手の端末コアに同時に流して、画面と履歴を比べる。
//!
//! 比べるのは、終わりの状態だけではない。次の時点で、そのつど比べる。
//!
//! - 代替画面に入る前と入った後、出る前と出た後
//! - 画面の大きさを変える前と後
//! - 同期出力（モード 2026）を解除した後
//! - 決まったバイト数を流すごと
//! - 記録の終わり
//!
//! 比べるものは、セルの文字と幅、表示属性（色と、太字などの印）、行が次へ続く印、カーソルの位置と
//! 折り返しの保留、代替画面かどうか、カーソルを表示するかどうか、履歴の直近の行である。
//!
//! 同期出力の枠（`CSI ? 2026 h` から `CSI ? 2026 l` まで）の中で比べた時点は、分けて数える。
//! 枠の中の出力を、枠が閉じるまで画面に反映しない実装がある（alacritty_terminal）。その相手とは、
//! 枠の途中では必ず違うので、枠の中の時点は、記録の分類の判定に使わない。
//!
//! 出すのは、件数と位置だけである。合わなかった所の前後に来たシーケンスの名前は出すが、
//! 画面に出た文字は出さない。

use std::collections::VecDeque;
use std::path::PathBuf;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, NamedColor};
use hayatty_rec::format::{EventBody, Recording};
use hayatty_vt::style::attr;
use hayatty_vt::{Color, HistoryConfig, Terminal, ViewRows, WidthKind};

use crate::census::{RecordingGroup, int, load, obj, parse_group_arg, recording_groups};
use crate::json::Json;
use crate::legacy::legacy_bytes;
use crate::measure::{fmt_int, table};
use crate::tokens::{Token, TokenKind, Tokenizer};

/// 色。端末コアごとの表し方を、同じ形にそろえたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// 表示属性の印。
pub mod snap_attr {
    pub const BOLD: u8 = 1 << 0;
    pub const DIM: u8 = 1 << 1;
    pub const ITALIC: u8 = 1 << 2;
    pub const UNDERLINE: u8 = 1 << 3;
    pub const REVERSE: u8 = 1 << 4;
    pub const HIDDEN: u8 = 1 << 5;
    pub const STRIKE: u8 = 1 << 6;
}

/// セル 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapCell {
    /// 文字。何も無いセルは空白。全角文字の右半分は `'\0'`。
    pub ch: char,
    /// 結び付いている幅 0 の文字。
    pub zero_width: String,
    /// 幅。全角文字の左半分が 2、右半分が 0、そのほかが 1。
    pub width: u8,
    pub fg: SnapColor,
    pub bg: SnapColor,
    pub attrs: u8,
}

impl SnapCell {
    fn same_text(&self, other: &SnapCell) -> bool {
        self.ch == other.ch && self.zero_width == other.zero_width && self.width == other.width
    }

    fn same_style(&self, other: &SnapCell) -> bool {
        self.fg == other.fg && self.bg == other.bg && self.attrs == other.attrs
    }
}

/// ある時点の画面。
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<SnapCell>,
    /// 行が、折り返して次の行へ続いているか。
    pub wrapped: Vec<bool>,
    pub cursor: (usize, usize),
    pub pending_wrap: bool,
    pub alt: bool,
    pub cursor_visible: bool,
}

/// 比べる端末コア。
pub trait Engine {
    fn name(&self) -> &'static str;
    fn feed(&mut self, bytes: &[u8]);
    /// 切り分けた 1 つを流す。実装に固有の動きを避けたいときに、置き換えて流す。
    fn feed_token(&mut self, token: &Token) {
        self.feed(&token.bytes);
    }
    /// 同期出力の枠の中の出力を、枠が閉じるまでためておき、画面に反映しない実装か。
    fn holds_sync_frames(&self) -> bool {
        false
    }
    /// ためている枠の中身があれば、画面に反映する。記録が枠の途中で終わったときに使う。
    /// 実際の端末は、枠が閉じないまま時間が経つと、ためたぶんを反映する。
    fn flush_frame(&mut self) {}
    fn resize(&mut self, cols: usize, rows: usize);
    fn snapshot(&mut self) -> Snapshot;
    /// 履歴の、新しいほうから `max` 行（表示上の行）。古い順に並べて返す。値は、文字列と、次の行へ
    /// 続くかどうか。
    fn history_tail(&mut self, max: usize) -> Vec<(String, bool)>;
}

// ----- hayatty-vt -----

pub struct Ours(pub Terminal);

fn our_color(c: Color) -> SnapColor {
    match c.0 >> 24 {
        1 => SnapColor::Indexed(c.0 as u8),
        2 => SnapColor::Rgb((c.0 >> 16) as u8, (c.0 >> 8) as u8, c.0 as u8),
        _ => SnapColor::Default,
    }
}

impl Engine for Ours {
    fn name(&self) -> &'static str {
        "hayatty-vt"
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.0.feed(bytes);
        // 応答は使わない。ためたままにしない。
        self.0.take_replies();
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.0.resize(cols, rows);
    }

    fn snapshot(&mut self) -> Snapshot {
        let t = &self.0;
        let (cols, rows) = (t.cols(), t.rows());
        let mut cells = Vec::with_capacity(cols * rows);
        let mut wrapped = Vec::with_capacity(rows);
        for r in 0..rows {
            for (c, cell) in t.row_cells(r).iter().enumerate() {
                let st = t.style_of(*cell);
                let (ch, zero_width, width) = match cell.kind() {
                    WidthKind::WideRight => ('\0', String::new(), 0),
                    WidthKind::WrapPad => (' ', String::new(), 1),
                    kind => {
                        let width = if kind == WidthKind::WideLeft { 2 } else { 1 };
                        if cell.is_unwritten() {
                            (' ', String::new(), width)
                        } else if cell.is_cluster() {
                            let text = t.cell_text(r, c);
                            let mut chars = text.chars();
                            let first = chars.next().unwrap_or(' ');
                            (first, chars.collect(), width)
                        } else {
                            (
                                char::from_u32(cell.codepoint()).unwrap_or(' '),
                                String::new(),
                                width,
                            )
                        }
                    }
                };
                let mut attrs = 0;
                for (bit, snap) in [
                    (attr::BOLD, snap_attr::BOLD),
                    (attr::DIM, snap_attr::DIM),
                    (attr::ITALIC, snap_attr::ITALIC),
                    (attr::UNDERLINE, snap_attr::UNDERLINE),
                    (attr::REVERSE, snap_attr::REVERSE),
                    (attr::HIDDEN, snap_attr::HIDDEN),
                    (attr::STRIKE, snap_attr::STRIKE),
                ] {
                    if st.attrs & bit != 0 {
                        attrs |= snap;
                    }
                }
                cells.push(SnapCell {
                    ch,
                    zero_width,
                    width,
                    fg: our_color(st.fg),
                    bg: our_color(st.bg),
                    attrs,
                });
            }
            wrapped.push(t.row_meta(r).is_wrapped());
        }
        Snapshot {
            cols,
            rows,
            cells,
            wrapped,
            cursor: t.cursor(),
            pending_wrap: t.pending_wrap(),
            alt: t.alternate_screen(),
            cursor_visible: t.modes().cursor_visible,
        }
    }

    fn history_tail(&mut self, max: usize) -> Vec<(String, bool)> {
        let cols = self.0.cols();
        // 開いた行（続きが画面にある行）の最後の行は、画面へ続いている。代替画面を表示している間も、
        // 主画面の先頭の行へ続いていることは変わらない。
        let open_line = self.0.history().open_line_id();
        let end = self.0.history().end_pos();
        let mut out = ViewRows::new();
        self.0
            .history_mut()
            .rows_backward(end, cols as u16, max, &mut out);
        let n = out.rows.len();
        (0..n)
            .map(|i| {
                let row = &out.rows[i];
                let last_of_open = i + 1 == n && open_line == Some(row.line);
                (
                    out.row_text(i).trim_end().to_string(),
                    row.wraps || last_of_open,
                )
            })
            .collect()
    }
}

// ----- alacritty_terminal -----

pub struct Alacritty {
    term: Term<VoidListener>,
    parser: ansi::Processor,
    /// 画面の全体を消す指示を、履歴へ送らない形に置き換えて渡すか。
    plain_erase: bool,
}

impl Alacritty {
    pub fn new(cols: usize, rows: usize, plain_erase: bool) -> Self {
        let config = Config {
            scrolling_history: 100_000,
            ..Config::default()
        };
        Alacritty {
            term: Term::new(config, &TermSize::new(cols, rows), VoidListener),
            parser: ansi::Processor::new(),
            plain_erase,
        }
    }
}

fn alacritty_color(c: ansi::Color) -> SnapColor {
    match c {
        ansi::Color::Named(named) => {
            let index = named as usize;
            if index < 16 {
                SnapColor::Indexed(index as u8)
            } else if named == NamedColor::Foreground || named == NamedColor::Background {
                SnapColor::Default
            } else {
                // 明るい文字色や、暗くした色。セルには現れないが、既定として扱う。
                SnapColor::Default
            }
        }
        ansi::Color::Spec(rgb) => SnapColor::Rgb(rgb.r, rgb.g, rgb.b),
        ansi::Color::Indexed(i) => SnapColor::Indexed(i),
    }
}

fn alacritty_cell(cell: &alacritty_terminal::term::cell::Cell) -> SnapCell {
    let flags = cell.flags;
    let (ch, width) = if flags.contains(Flags::WIDE_CHAR_SPACER) {
        ('\0', 0)
    } else if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
        (' ', 1)
    } else if flags.contains(Flags::WIDE_CHAR) {
        (cell.c, 2)
    } else if cell.c == '\t' {
        // タブで飛び越した先頭のセルに、タブの文字を置く実装である。空白として比べる。
        (' ', 1)
    } else {
        (cell.c, 1)
    };
    let mut attrs = 0;
    for (flag, snap) in [
        (Flags::BOLD, snap_attr::BOLD),
        (Flags::DIM, snap_attr::DIM),
        (Flags::ITALIC, snap_attr::ITALIC),
        (Flags::ALL_UNDERLINES, snap_attr::UNDERLINE),
        (Flags::INVERSE, snap_attr::REVERSE),
        (Flags::HIDDEN, snap_attr::HIDDEN),
        (Flags::STRIKEOUT, snap_attr::STRIKE),
    ] {
        if flags.intersects(flag) {
            attrs |= snap;
        }
    }
    SnapCell {
        ch,
        zero_width: cell
            .zerowidth()
            .map(|z| z.iter().collect())
            .unwrap_or_default(),
        width,
        fg: alacritty_color(cell.fg),
        bg: alacritty_color(cell.bg),
        attrs,
    }
}

impl Engine for Alacritty {
    fn name(&self) -> &'static str {
        "alacritty_terminal"
    }

    fn holds_sync_frames(&self) -> bool {
        // パーサが、枠の始まりから終わりまでのバイト列をためて、終わりが来てから解釈する。
        true
    }

    fn flush_frame(&mut self) {
        self.parser.stop_sync(&mut self.term);
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    fn feed_token(&mut self, token: &Token) {
        // alacritty_terminal は、主画面で画面の全体を消す指示（ED 2）を受けると、消す前の中身を
        // 履歴へ送る。xterm と hayatty-vt は、消すだけである。この違いで履歴がずれると、ほかの
        // 違いが見えなくなるので、同じ結果になる 2 つの指示（先頭からカーソルまでを消す、カーソル
        // から終わりまでを消す）に置き換えて渡す。
        //
        // 意図して変えた点は、ほかにもある。折り返しの保留を解除する場面（LF、VT、FF、IND、RI、行と
        // 画面の消去、代替画面へ入るとき）と、表示属性のほかの指示の、コロンの副引数である。一覧は、
        // tests/editing_differential.rs にある。こちらは、置き換えていない。記録に出てくれば、
        // 違いとして数える（置き換えるには、相手のカーソルの状態を読んで、指示を足す必要がある。
        // 同期出力の枠の中では、相手の状態が読めない）。
        if self.plain_erase
            && let TokenKind::Csi {
                private: 0,
                ninterm: 0,
                fin: b'J',
                params,
                malformed: false,
                ..
            } = &token.kind
            && params.len() == 1
            && params[0].value == 2
        {
            self.feed(b"\x1b[1J\x1b[0J");
            return;
        }
        self.feed(&token.bytes);
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.term.resize(TermSize::new(cols, rows));
    }

    fn snapshot(&mut self) -> Snapshot {
        let grid = self.term.grid();
        let (cols, rows) = (grid.columns(), grid.screen_lines());
        let mut cells = Vec::with_capacity(cols * rows);
        let mut wrapped = Vec::with_capacity(rows);
        for line in 0..rows {
            let row = &grid[Line(line as i32)];
            for c in 0..cols {
                cells.push(alacritty_cell(&row[Column(c)]));
            }
            wrapped.push(row[Column(cols - 1)].flags.contains(Flags::WRAPLINE));
        }
        let point = grid.cursor.point;
        Snapshot {
            cols,
            rows,
            cells,
            wrapped,
            cursor: (point.line.0.max(0) as usize, point.column.0),
            pending_wrap: grid.cursor.input_needs_wrap,
            alt: self.term.mode().contains(TermMode::ALT_SCREEN),
            cursor_visible: self.term.mode().contains(TermMode::SHOW_CURSOR),
        }
    }

    fn history_tail(&mut self, max: usize) -> Vec<(String, bool)> {
        let grid = self.term.grid();
        let cols = grid.columns();
        let n = grid.history_size().min(max);
        (0..n)
            .map(|i| {
                let row = &grid[Line(-((n - i) as i32))];
                let mut text = String::new();
                for c in 0..cols {
                    let cell = alacritty_cell(&row[Column(c)]);
                    if cell.width == 0 {
                        continue;
                    }
                    // 右端に入り切らなかった全角文字のための空きは、文字列に入れない。
                    if row[Column(c)]
                        .flags
                        .contains(Flags::LEADING_WIDE_CHAR_SPACER)
                    {
                        continue;
                    }
                    text.push(cell.ch);
                    text.push_str(&cell.zero_width);
                }
                (
                    text.trim_end().to_string(),
                    row[Column(cols - 1)].flags.contains(Flags::WRAPLINE),
                )
            })
            .collect()
    }
}

// ----- libghostty-vt -----

#[cfg(feature = "ghostty")]
pub mod ghostty_engine {
    use ghostty_vt::screen::{CellContentTag, CellWide, Screen};
    use ghostty_vt::style::{StyleColor, Underline};
    use ghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};

    use super::{Engine, SnapCell, SnapColor, Snapshot, snap_attr};

    pub struct Ghostty {
        term: Terminal,
        cols: usize,
        rows: usize,
    }

    impl Ghostty {
        pub fn new(cols: usize, rows: usize) -> Self {
            let term = Terminal::new(Options {
                cols: cols as u16,
                rows: rows as u16,
                max_scrollback: 256 * 1024 * 1024,
            })
            .expect("libghostty-vt の端末を作れない");
            Ghostty { term, cols, rows }
        }

        fn cell_at(&self, point: Point) -> Option<(SnapCell, bool, bool)> {
            let at = self.term.grid_ref(point).ok()?;
            let cell = at.cell().ok()?;
            let row = at.row().ok()?;
            let wide = cell.wide().ok()?;
            let tag = cell.content_tag().ok()?;
            let color = |c: StyleColor| match c {
                StyleColor::None => SnapColor::Default,
                StyleColor::Palette(i) => SnapColor::Indexed(i.0),
                StyleColor::Rgb(rgb) => SnapColor::Rgb(rgb.r, rgb.g, rgb.b),
            };
            let (mut fg, mut bg, mut attrs) = (SnapColor::Default, SnapColor::Default, 0u8);
            match tag {
                // 文字が無く、背景色だけを持つセル。
                CellContentTag::BgColorPalette => {
                    bg = SnapColor::Indexed(cell.bg_color_palette().ok()?.0);
                }
                CellContentTag::BgColorRgb => {
                    let rgb = cell.bg_color_rgb().ok()?;
                    bg = SnapColor::Rgb(rgb.r, rgb.g, rgb.b);
                }
                _ => {
                    if cell.has_styling().ok()? {
                        let st = at.style().ok()?;
                        fg = color(st.fg_color);
                        bg = color(st.bg_color);
                        for (on, bit) in [
                            (st.bold, snap_attr::BOLD),
                            (st.faint, snap_attr::DIM),
                            (st.italic, snap_attr::ITALIC),
                            (st.underline != Underline::None, snap_attr::UNDERLINE),
                            (st.inverse, snap_attr::REVERSE),
                            (st.invisible, snap_attr::HIDDEN),
                            (st.strikethrough, snap_attr::STRIKE),
                        ] {
                            if on {
                                attrs |= bit;
                            }
                        }
                    }
                }
            }
            let (ch, zero_width, width) = match wide {
                CellWide::SpacerTail => ('\0', String::new(), 0),
                CellWide::SpacerHead => (' ', String::new(), 1),
                other => {
                    let width = if other == CellWide::Wide { 2 } else { 1 };
                    let cp = cell.codepoint().ok()?;
                    let ch = if cp == 0 {
                        ' '
                    } else {
                        char::from_u32(cp).unwrap_or(' ')
                    };
                    let mut zero_width = String::new();
                    if tag == CellContentTag::CodepointGrapheme {
                        let mut buf = ['\0'; 32];
                        if let Ok(n) = at.graphemes(&mut buf) {
                            zero_width = buf[1..n.max(1)].iter().collect();
                        }
                    }
                    (ch, zero_width, width)
                }
            };
            Some((
                SnapCell {
                    ch,
                    zero_width,
                    width,
                    fg,
                    bg,
                    attrs,
                },
                row.is_wrapped().ok()?,
                wide == CellWide::SpacerHead,
            ))
        }
    }

    impl Engine for Ghostty {
        fn name(&self) -> &'static str {
            "libghostty-vt"
        }

        fn feed(&mut self, bytes: &[u8]) {
            self.term.vt_write(bytes);
            // 応答などの出来事は使わない。ためたままにしない。
            self.term.events().for_each(drop);
        }

        fn resize(&mut self, cols: usize, rows: usize) {
            let _ = self.term.resize(cols as u16, rows as u16, 8, 16);
            self.cols = cols;
            self.rows = rows;
        }

        fn snapshot(&mut self) -> Snapshot {
            let (cols, rows) = (self.cols, self.rows);
            let mut cells = Vec::with_capacity(cols * rows);
            let mut wrapped = Vec::with_capacity(rows);
            let blank = SnapCell {
                ch: ' ',
                zero_width: String::new(),
                width: 1,
                fg: SnapColor::Default,
                bg: SnapColor::Default,
                attrs: 0,
            };
            for y in 0..rows {
                let mut wraps = false;
                for x in 0..cols {
                    let point = Point::Active(PointCoordinate {
                        x: x as u16,
                        y: y as u32,
                    });
                    match self.cell_at(point) {
                        Some((cell, row_wraps, _)) => {
                            wraps = row_wraps;
                            cells.push(cell);
                        }
                        None => cells.push(blank.clone()),
                    }
                }
                wrapped.push(wraps);
            }
            Snapshot {
                cols,
                rows,
                cells,
                wrapped,
                cursor: (
                    usize::from(self.term.cursor_y().unwrap_or(0)),
                    usize::from(self.term.cursor_x().unwrap_or(0)),
                ),
                pending_wrap: self.term.is_cursor_pending_wrap().unwrap_or(false),
                alt: self.term.active_screen().ok() == Some(Screen::Alternate),
                cursor_visible: self.term.is_cursor_visible().unwrap_or(true),
            }
        }

        fn history_tail(&mut self, max: usize) -> Vec<(String, bool)> {
            let total = self.term.scrollback_rows().unwrap_or(0);
            let n = total.min(max);
            let cols = self.cols;
            ((total - n)..total)
                .map(|y| {
                    let mut text = String::new();
                    let mut wraps = false;
                    for x in 0..cols {
                        let point = Point::History(PointCoordinate {
                            x: x as u16,
                            y: y as u32,
                        });
                        if let Some((cell, row_wraps, pad)) = self.cell_at(point) {
                            wraps = row_wraps;
                            if cell.width == 0 || pad {
                                continue;
                            }
                            text.push(cell.ch);
                            text.push_str(&cell.zero_width);
                        }
                    }
                    (text.trim_end().to_string(), wraps)
                })
                .collect()
        }
    }
}

// ----- 比べる -----

/// 2 つの画面の違い。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    /// 大きさが違う（そのほかは比べない）。
    pub size: bool,
    /// 文字か幅が違うセルの数。
    pub text_cells: usize,
    /// 文字は同じで、色か印が違うセルの数。
    pub style_cells: usize,
    /// 次の行へ続く印が違う行の数。
    pub wrap_rows: usize,
    pub cursor: bool,
    pub pending_wrap: bool,
    pub alt: bool,
    pub cursor_visible: bool,
    /// 履歴の直近の行で、文字列が違う行の数と、続く印が違う行の数。行数そのものが違えば `history_len`。
    pub history_text: usize,
    pub history_wrap: usize,
    pub history_len: bool,
    /// 最初の違いの説明（位置と種類だけ）。
    pub first: Option<String>,
}

impl Diff {
    pub fn is_same(&self) -> bool {
        self.level() == Level::Same
    }

    /// 違いが、次の行へ続く印だけか。画面の行と、履歴の行の両方を見る。
    pub fn only_wrap_marks(&self) -> bool {
        self.level() == Level::Attribute
            && self.style_cells == 0
            && !self.cursor_visible
            && (self.wrap_rows != 0 || self.history_wrap != 0)
    }

    /// 違いの大きさ。
    pub fn level(&self) -> Level {
        if self.size
            || self.text_cells != 0
            || self.alt
            || self.history_text != 0
            || self.history_len
        {
            Level::Content
        } else if self.cursor || self.pending_wrap {
            Level::Cursor
        } else if self.style_cells != 0
            || self.wrap_rows != 0
            || self.cursor_visible
            || self.history_wrap != 0
        {
            Level::Attribute
        } else {
            Level::Same
        }
    }
}

/// 違いの大きさ。大きいほうが後ろ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Same,
    /// 色や印、行が続く印、カーソルの表示だけが違う。
    Attribute,
    /// カーソルの位置か、折り返しの保留が違う。
    Cursor,
    /// 文字、画面の種類、履歴の中身のどれかが違う。
    Content,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Same => "一致",
            Level::Attribute => "属性だけが違う",
            Level::Cursor => "カーソルが違う",
            Level::Content => "中身が違う",
        }
    }
}

fn code_points(cell: &SnapCell) -> String {
    let mut s = format!("U+{:04X}", cell.ch as u32);
    for c in cell.zero_width.chars() {
        s.push_str(&format!("+U+{:04X}", c as u32));
    }
    format!("{s}（幅 {}）", cell.width)
}

/// 2 つの画面と履歴を比べる。
pub fn compare(
    a: &Snapshot,
    b: &Snapshot,
    history_a: &[(String, bool)],
    history_b: &[(String, bool)],
) -> Diff {
    let mut d = Diff::default();
    let note = |d: &mut Diff, text: String| {
        if d.first.is_none() {
            d.first = Some(text);
        }
    };
    if (a.cols, a.rows) != (b.cols, b.rows) {
        d.size = true;
        note(
            &mut d,
            format!("大きさ: {}×{} / {}×{}", a.cols, a.rows, b.cols, b.rows),
        );
        return d;
    }
    for (i, (x, y)) in a.cells.iter().zip(&b.cells).enumerate() {
        let (row, col) = (i / a.cols, i % a.cols);
        if !x.same_text(y) {
            d.text_cells += 1;
            note(
                &mut d,
                format!(
                    "{row} 行 {col} 列の文字: {} / {}",
                    code_points(x),
                    code_points(y)
                ),
            );
        } else if !x.same_style(y) {
            d.style_cells += 1;
            note(
                &mut d,
                format!(
                    "{row} 行 {col} 列の属性: 文字色 {:?} / {:?}、背景色 {:?} / {:?}、印 {:#04x} / {:#04x}",
                    x.fg, y.fg, x.bg, y.bg, x.attrs, y.attrs
                ),
            );
        }
    }
    for (row, (x, y)) in a.wrapped.iter().zip(&b.wrapped).enumerate() {
        if x != y {
            d.wrap_rows += 1;
            note(&mut d, format!("{row} 行の、次の行へ続く印: {x} / {y}"));
        }
    }
    if a.cursor != b.cursor {
        d.cursor = true;
        note(
            &mut d,
            format!("カーソルの位置: {:?} / {:?}", a.cursor, b.cursor),
        );
    }
    if a.pending_wrap != b.pending_wrap {
        d.pending_wrap = true;
        note(
            &mut d,
            format!("折り返しの保留: {} / {}", a.pending_wrap, b.pending_wrap),
        );
    }
    if a.alt != b.alt {
        d.alt = true;
        note(&mut d, format!("代替画面: {} / {}", a.alt, b.alt));
    }
    if a.cursor_visible != b.cursor_visible {
        d.cursor_visible = true;
        note(
            &mut d,
            format!(
                "カーソルの表示: {} / {}",
                a.cursor_visible, b.cursor_visible
            ),
        );
    }
    if history_a.len() != history_b.len() {
        d.history_len = true;
        note(
            &mut d,
            format!("履歴の行数: {} / {}", history_a.len(), history_b.len()),
        );
    }
    // 新しいほうから、そろえて比べる。
    for (back, (x, y)) in history_a
        .iter()
        .rev()
        .zip(history_b.iter().rev())
        .enumerate()
    {
        if x.0 != y.0 {
            d.history_text += 1;
            note(
                &mut d,
                format!(
                    "履歴の、新しいほうから {} 行目の文字列（長さ {} 字 / {} 字）",
                    back + 1,
                    x.0.chars().count(),
                    y.0.chars().count()
                ),
            );
        } else if x.1 != y.1 {
            d.history_wrap += 1;
            note(
                &mut d,
                format!(
                    "履歴の、新しいほうから {} 行目の、次の行へ続く印: {} / {}",
                    back + 1,
                    x.1,
                    y.1
                ),
            );
        }
    }
    d
}

/// 比べた時点の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CheckKind {
    BeforeAlt,
    AfterAlt,
    BeforeResize,
    AfterResize,
    SyncEnd,
    Periodic,
    End,
}

impl CheckKind {
    pub const ALL: [CheckKind; 7] = [
        CheckKind::BeforeAlt,
        CheckKind::AfterAlt,
        CheckKind::BeforeResize,
        CheckKind::AfterResize,
        CheckKind::SyncEnd,
        CheckKind::Periodic,
        CheckKind::End,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CheckKind::BeforeAlt => "代替画面の出入りの直前",
            CheckKind::AfterAlt => "代替画面の出入りの直後",
            CheckKind::BeforeResize => "大きさの変更の直前",
            CheckKind::AfterResize => "大きさの変更の直後",
            CheckKind::SyncEnd => "同期出力の終わり",
            CheckKind::Periodic => "一定のバイト数ごと",
            CheckKind::End => "記録の終わり",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CheckKind::BeforeAlt => "before_alt",
            CheckKind::AfterAlt => "after_alt",
            CheckKind::BeforeResize => "before_resize",
            CheckKind::AfterResize => "after_resize",
            CheckKind::SyncEnd => "sync_end",
            CheckKind::Periodic => "periodic",
            CheckKind::End => "end",
        }
    }
}

/// 1 つの記録を、1 つの相手と比べた結果。
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub reference: String,
    /// 比べた回数と、違いの大きさごとの回数（並びは [`Level`] と同じ）。
    pub checks: usize,
    pub by_level: [usize; 4],
    /// 属性だけが違った時点のうち、違いが「次の行へ続く印」だけだった回数。
    pub wrap_only: usize,
    /// 比べた時点の種類ごとの、（比べた回数、一致しなかった回数）。
    pub by_kind: Vec<(CheckKind, usize, usize)>,
    /// 最初の大きさの変更より前に比べた回数と、そのうち一致しなかった回数。
    ///
    /// 記録にある出力は、記録したときの端末が大きさの変更の後に返した応答や、そのときの画面の
    /// 並びを前提にしている。折り返し直しのしかたが違う端末に流すと、変更の後は合わなくなる。
    pub before_resize: (usize, usize),
    /// 最初の大きさの変更より前で、中身かカーソルが違った回数（属性だけの違いは数えない）。
    pub before_resize_beyond_attribute: usize,
    /// 同期出力の枠の中で比べた回数と、そのうち一致しなかった回数。
    pub in_frame: (usize, usize),
    /// 枠の中の時点を、上の数と分類の判定から外したか。相手が、枠の中の出力をためる実装のときに
    /// 外す。外さない相手では、枠の中の時点も、上の数に入っている。
    pub frames_excluded: bool,
    /// 最初に一致しなかった時点。種類、流したバイト数、違いの説明、その前に来たものの名前。
    pub first: Option<FirstDiff>,
    /// 記録の終わりで、一致したか。
    pub end_level: Option<Level>,
    /// 最も大きかった違い。
    pub worst: Option<Level>,
}

#[derive(Clone, Debug)]
pub struct FirstDiff {
    pub kind: CheckKind,
    pub offset: u64,
    pub level: Level,
    pub what: String,
    pub trail: Vec<String>,
    /// 行ごとの形（文字のあるセルの数と、次の行へ続く印）と、カーソルの位置。違う行だけ。
    pub shape: Vec<String>,
}

/// 2 つの画面の、行ごとの形の違いを書く。文字そのものは書かない。
fn shape_diff(a: &Snapshot, b: &Snapshot) -> Vec<String> {
    let filled = |s: &Snapshot, row: usize| -> usize {
        s.cells[row * s.cols..(row + 1) * s.cols]
            .iter()
            .filter(|c| c.width != 0 && c.ch != ' ')
            .count()
    };
    let mut out = vec![format!(
        "カーソル {:?}（保留 {}） / {:?}（保留 {}）",
        a.cursor, a.pending_wrap, b.cursor, b.pending_wrap
    )];
    if (a.cols, a.rows) != (b.cols, b.rows) {
        return out;
    }
    for row in 0..a.rows {
        let (x, y) = (filled(a, row), filled(b, row));
        if x != y || a.wrapped[row] != b.wrapped[row] {
            out.push(format!(
                "{row} 行: 文字のあるセル {x}（続く {}） / {y}（続く {}）",
                a.wrapped[row], b.wrapped[row]
            ));
        }
    }
    out
}

impl Outcome {
    /// 記録の分類。
    ///
    /// - 1: どの時点でも、画面と履歴が一致した。速さ、メモリ、圧縮の計測に使える。
    /// - 2: 違いが、属性とカーソルにとどまる。使い道が限られる。
    /// - 3: 文字か履歴が違う時点がある。内訳を数えることと、壊れないことの確認にだけ使う。
    pub fn class(&self) -> u8 {
        match self.worst {
            None | Some(Level::Same) => 1,
            Some(Level::Attribute) | Some(Level::Cursor) => 2,
            Some(Level::Content) => 3,
        }
    }
}

/// 履歴を比べる行数。途中の時点では直近だけ、記録の終わりでは全部を比べる。
const HISTORY_TAIL: usize = 200;
const HISTORY_ALL: usize = 100_000;

/// 比べ方の指定。
#[derive(Clone, Debug)]
pub struct DiffOptions {
    /// 何バイトごとに比べるか。
    pub every: u64,
    /// hayatty-vt に、この回の変更の前のコアが実行したものだけを流す。
    pub legacy: bool,
    /// 最初の違いの前に来たものを、いくつ覚えておくか。
    pub trail: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions {
            every: 2048,
            legacy: false,
            trail: 24,
        }
    }
}

fn token_label(token: &Token) -> String {
    match &token.kind {
        TokenKind::Text(s) => format!("文字 {} セル", s.cells),
        TokenKind::InvalidUtf8 => "正しくないバイト".to_string(),
        TokenKind::Csi {
            private,
            fin: b'h' | b'l',
            params,
            ..
        } => {
            let mark = if *private == 0 {
                String::new()
            } else {
                char::from(*private).to_string()
            };
            let list: Vec<String> = params.iter().map(|p| p.value.to_string()).collect();
            let fin = token.bytes.last().map_or(' ', |b| char::from(*b));
            format!("CSI {mark}{} {fin}", list.join(";"))
        }
        TokenKind::Csi { params, .. } if !matches!(token.bytes.last(), Some(b'm')) => {
            let list: Vec<String> = params.iter().map(|p| p.value.to_string()).collect();
            let key = token.kind.key().map_or(String::new(), |k| k.label());
            format!("{key}（{}）", list.join(";"))
        }
        other => other.key().map_or("?".to_string(), |k| k.label()),
    }
}

/// 代替画面の出入りを指示するシーケンスか。
fn is_alt_switch(token: &Token) -> bool {
    matches!(
        &token.kind,
        TokenKind::Csi {
            private: b'?',
            ninterm: 0,
            fin: b'h' | b'l',
            params,
            ..
        } if params.iter().any(|p| matches!(p.value, 47 | 1047 | 1049))
    )
}

fn is_sync_begin(token: &Token) -> bool {
    matches!(
        &token.kind,
        TokenKind::Csi {
            private: b'?',
            ninterm: 0,
            fin: b'h',
            params,
            ..
        } if params.iter().any(|p| p.value == 2026)
    )
}

fn is_sync_end(token: &Token) -> bool {
    matches!(
        &token.kind,
        TokenKind::Csi {
            private: b'?',
            ninterm: 0,
            fin: b'l',
            params,
            ..
        } if params.iter().any(|p| p.value == 2026)
    )
}

/// 記録を流して、相手ごとに比べる。
pub fn diff_recording(
    rec: &Recording,
    references: &mut [Box<dyn Engine>],
    opt: &DiffOptions,
) -> Vec<Outcome> {
    let cols = usize::from(rec.header.cols());
    let rows = usize::from(rec.header.rows());
    let cfg = HistoryConfig {
        budget_bytes: 256 * 1024 * 1024,
        ..HistoryConfig::default()
    };
    let mut ours = Ours(Terminal::new(cols, rows, cfg));
    let mut outcomes: Vec<Outcome> = references
        .iter()
        .map(|r| Outcome {
            reference: r.name().to_string(),
            by_kind: CheckKind::ALL.iter().map(|&k| (k, 0, 0)).collect(),
            ..Outcome::default()
        })
        .collect();
    let mut tokenizer = Tokenizer::new();
    let mut tokens: Vec<Token> = Vec::new();
    let mut trail: VecDeque<String> = VecDeque::new();
    let mut offset = 0u64;
    let mut since_check = 0u64;
    // 大きさの変更が、もう来たか。
    let resized = std::cell::Cell::new(false);
    // 同期出力の枠の中にいるか。
    let in_frame = std::cell::Cell::new(false);

    let check = |kind: CheckKind,
                 ours: &mut Ours,
                 references: &mut [Box<dyn Engine>],
                 outcomes: &mut Vec<Outcome>,
                 offset: u64,
                 trail: &VecDeque<String>| {
        let tail = if kind == CheckKind::End {
            HISTORY_ALL
        } else {
            HISTORY_TAIL
        };
        let mine = ours.snapshot();
        let my_history = ours.history_tail(tail);
        for (reference, out) in references.iter_mut().zip(outcomes.iter_mut()) {
            let theirs = reference.snapshot();
            let their_history = reference.history_tail(tail);
            let d = compare(&mine, &theirs, &my_history, &their_history);
            let level = d.level();
            if in_frame.get() {
                out.in_frame.0 += 1;
                if level != Level::Same {
                    out.in_frame.1 += 1;
                }
                if reference.holds_sync_frames() {
                    // この相手は、枠の中の出力をまだ画面に反映していない。違っていて当たり前なので、
                    // 判定には使わない。
                    out.frames_excluded = true;
                    continue;
                }
            }
            out.checks += 1;
            out.by_level[level as usize] += 1;
            if d.only_wrap_marks() {
                out.wrap_only += 1;
            }
            if !resized.get() {
                out.before_resize.0 += 1;
                if level != Level::Same {
                    out.before_resize.1 += 1;
                }
                if level > Level::Attribute {
                    out.before_resize_beyond_attribute += 1;
                }
            }
            if let Some(slot) = out.by_kind.iter_mut().find(|(k, _, _)| *k == kind) {
                slot.1 += 1;
                if level != Level::Same {
                    slot.2 += 1;
                }
            }
            out.worst = Some(out.worst.map_or(level, |w| w.max(level)));
            if kind == CheckKind::End {
                out.end_level = Some(level);
            }
            if level != Level::Same && out.first.is_none() {
                out.first = Some(FirstDiff {
                    kind,
                    offset,
                    level,
                    what: d.first.unwrap_or_default(),
                    trail: trail.iter().cloned().collect(),
                    shape: shape_diff(&mine, &theirs),
                });
            }
        }
    };

    let run_tokens = |tokens: &mut Vec<Token>,
                      ours: &mut Ours,
                      references: &mut [Box<dyn Engine>],
                      outcomes: &mut Vec<Outcome>,
                      offset: &mut u64,
                      since_check: &mut u64,
                      trail: &mut VecDeque<String>| {
        for token in tokens.drain(..) {
            let alt = is_alt_switch(&token);
            if alt {
                check(
                    CheckKind::BeforeAlt,
                    ours,
                    references,
                    outcomes,
                    *offset,
                    trail,
                );
            }
            if opt.legacy {
                if let (_, Some(bytes)) = legacy_bytes(&token) {
                    ours.feed(&bytes);
                }
            } else {
                ours.feed(&token.bytes);
            }
            for r in references.iter_mut() {
                r.feed_token(&token);
            }
            *offset += token.bytes.len() as u64;
            *since_check += token.bytes.len() as u64;
            if trail.len() == opt.trail {
                trail.pop_front();
            }
            trail.push_back(token_label(&token));
            if is_sync_begin(&token) {
                in_frame.set(true);
            } else if is_sync_end(&token) {
                in_frame.set(false);
            }
            if alt {
                check(
                    CheckKind::AfterAlt,
                    ours,
                    references,
                    outcomes,
                    *offset,
                    trail,
                );
                *since_check = 0;
            } else if is_sync_end(&token) {
                check(
                    CheckKind::SyncEnd,
                    ours,
                    references,
                    outcomes,
                    *offset,
                    trail,
                );
                *since_check = 0;
            } else if *since_check >= opt.every {
                check(
                    CheckKind::Periodic,
                    ours,
                    references,
                    outcomes,
                    *offset,
                    trail,
                );
                *since_check = 0;
            }
        }
    };

    for event in &rec.events {
        match &event.body {
            EventBody::Output(bytes) => {
                tokenizer.feed(bytes, &mut tokens);
                run_tokens(
                    &mut tokens,
                    &mut ours,
                    references,
                    &mut outcomes,
                    &mut offset,
                    &mut since_check,
                    &mut trail,
                );
            }
            EventBody::Resize { cols, rows } => {
                check(
                    CheckKind::BeforeResize,
                    &mut ours,
                    references,
                    &mut outcomes,
                    offset,
                    &trail,
                );
                resized.set(true);
                let (cols, rows) = (usize::from(*cols), usize::from(*rows));
                ours.resize(cols, rows);
                for r in references.iter_mut() {
                    r.resize(cols, rows);
                }
                if trail.len() == opt.trail {
                    trail.pop_front();
                }
                trail.push_back(format!("大きさの変更 {cols}×{rows}"));
                check(
                    CheckKind::AfterResize,
                    &mut ours,
                    references,
                    &mut outcomes,
                    offset,
                    &trail,
                );
                since_check = 0;
            }
            _ => {}
        }
    }
    tokenizer.finish(&mut tokens);
    run_tokens(
        &mut tokens,
        &mut ours,
        references,
        &mut outcomes,
        &mut offset,
        &mut since_check,
        &mut trail,
    );
    // 記録が枠の途中で終わっていても、終わりの状態は比べる。相手がためているぶんは、反映させる。
    if in_frame.get() {
        for reference in references.iter_mut() {
            reference.flush_frame();
        }
        in_frame.set(false);
    }
    check(
        CheckKind::End,
        &mut ours,
        references,
        &mut outcomes,
        offset,
        &trail,
    );
    outcomes
}

/// 比べる相手を作る。
pub fn make_references(
    names: &[String],
    cols: usize,
    rows: usize,
) -> Result<Vec<Box<dyn Engine>>, String> {
    let mut list: Vec<Box<dyn Engine>> = Vec::new();
    for name in names {
        match name.as_str() {
            "alacritty" => list.push(Box::new(Alacritty::new(cols, rows, true))),
            // 置き換えをせずに、そのまま渡す。違いの大きさを確かめるのに使う。
            "alacritty-raw" => list.push(Box::new(Alacritty::new(cols, rows, false))),
            #[cfg(feature = "ghostty")]
            "ghostty" => list.push(Box::new(ghostty_engine::Ghostty::new(cols, rows))),
            #[cfg(not(feature = "ghostty"))]
            "ghostty" => {
                return Err(
                    "libghostty-vt と比べるには、--features ghostty を付けてビルドする".to_string(),
                );
            }
            other => return Err(format!("知らない相手: {other}")),
        }
    }
    Ok(list)
}

/// 使える相手の名前。
pub fn default_references() -> Vec<String> {
    let mut names = vec!["alacritty".to_string()];
    if cfg!(feature = "ghostty") {
        names.push("ghostty".to_string());
    }
    names
}

fn outcome_json(o: &Outcome) -> Json {
    obj(vec![
        ("reference", Json::Str(o.reference.clone())),
        ("class", int(u64::from(o.class()))),
        ("checks", int(o.checks as u64)),
        ("same", int(o.by_level[0] as u64)),
        ("attribute", int(o.by_level[1] as u64)),
        ("cursor", int(o.by_level[2] as u64)),
        ("content", int(o.by_level[3] as u64)),
        ("before_resize_checks", int(o.before_resize.0 as u64)),
        ("before_resize_diverged", int(o.before_resize.1 as u64)),
        (
            "before_resize_beyond_attribute",
            int(o.before_resize_beyond_attribute as u64),
        ),
        ("wrap_only", int(o.wrap_only as u64)),
        ("in_frame_checks", int(o.in_frame.0 as u64)),
        ("in_frame_diverged", int(o.in_frame.1 as u64)),
        ("frames_excluded", Json::Bool(o.frames_excluded)),
        (
            "diverged_share",
            Json::Num(if o.checks == 0 {
                0.0
            } else {
                (o.checks - o.by_level[0]) as f64 / o.checks as f64
            }),
        ),
        (
            "by_kind",
            Json::Arr(
                o.by_kind
                    .iter()
                    .map(|(k, n, bad)| {
                        obj(vec![
                            ("kind", Json::Str(k.name().to_string())),
                            ("checks", int(*n as u64)),
                            ("diverged", int(*bad as u64)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "end",
            Json::Str(o.end_level.map_or("?", |l| l.label()).to_string()),
        ),
        (
            "first",
            match &o.first {
                Some(f) => obj(vec![
                    ("kind", Json::Str(f.kind.name().to_string())),
                    ("offset", int(f.offset)),
                    ("level", Json::Str(f.level.label().to_string())),
                    ("what", Json::Str(f.what.clone())),
                ]),
                None => Json::Null,
            },
        ),
    ])
}

/// 1 つの組を突き合わせて、表を書く。返り値は、JSON に書く値。
fn diff_group(
    group: &RecordingGroup,
    names: &[String],
    opt: &DiffOptions,
    show_trail: bool,
) -> Result<Json, String> {
    let mut rows_out: Vec<Vec<String>> = Vec::new();
    let mut json_items = Vec::new();
    // 相手ごとの、分類ごとの記録の数と、比べた回数の合計。
    let mut class_counts: Vec<[usize; 3]> = vec![[0; 3]; names.len()];
    let mut totals: Vec<(usize, usize)> = vec![(0, 0); names.len()];
    let mut frame_totals: Vec<(usize, usize, bool)> = vec![(0, 0, false); names.len()];
    let mut kind_totals: Vec<Vec<(CheckKind, usize, usize)>> =
        vec![CheckKind::ALL.iter().map(|&k| (k, 0, 0)).collect(); names.len()];
    let mut details: Vec<String> = Vec::new();
    for path in &group.files {
        let rec = load(path)?;
        let label = rec.header.get("label").unwrap_or("?").to_string();
        let backend = rec.header.get("backend").unwrap_or("?").to_string();
        let mut references = make_references(
            names,
            usize::from(rec.header.cols()),
            usize::from(rec.header.rows()),
        )?;
        let outcomes = diff_recording(&rec, &mut references, opt);
        for (i, o) in outcomes.iter().enumerate() {
            class_counts[i][usize::from(o.class()) - 1] += 1;
            totals[i].0 += o.checks;
            totals[i].1 += o.checks - o.by_level[0];
            frame_totals[i].0 += o.in_frame.0;
            frame_totals[i].1 += o.in_frame.1;
            frame_totals[i].2 |= o.frames_excluded;
            for (slot, (_, n, bad)) in kind_totals[i].iter_mut().zip(&o.by_kind) {
                slot.1 += n;
                slot.2 += bad;
            }
            rows_out.push(vec![
                label.clone(),
                backend.clone(),
                o.reference.clone(),
                fmt_int(o.checks as u64),
                fmt_int(o.by_level[0] as u64),
                fmt_int(o.by_level[1] as u64),
                fmt_int(o.wrap_only as u64),
                fmt_int(o.by_level[2] as u64),
                fmt_int(o.by_level[3] as u64),
                if o.before_resize.0 == o.checks {
                    "—".to_string()
                } else {
                    format!(
                        "{} / {}（属性だけでない違い {}）",
                        o.before_resize.1, o.before_resize.0, o.before_resize_beyond_attribute
                    )
                },
                if o.in_frame.0 == 0 {
                    "—".to_string()
                } else {
                    format!(
                        "{} / {}{}",
                        fmt_int(o.in_frame.1 as u64),
                        fmt_int(o.in_frame.0 as u64),
                        if o.frames_excluded {
                            "（外した）"
                        } else {
                            ""
                        }
                    )
                },
                o.end_level.map_or("?", |l| l.label()).to_string(),
                o.class().to_string(),
            ]);
            if let Some(f) = &o.first {
                let mut text = format!(
                    "- {label}（{backend}）と {}: 最初の違いは {} バイト目（{}）。{}。{}",
                    o.reference,
                    fmt_int(f.offset),
                    f.kind.label(),
                    f.level.label(),
                    f.what
                );
                if show_trail {
                    text.push_str(&format!("\n  - 直前に来たもの: {}", f.trail.join(" → ")));
                    text.push_str(&format!("\n  - 行の形: {}", f.shape.join("、")));
                }
                details.push(text);
            }
            json_items.push(obj(vec![
                ("label", Json::Str(label.clone())),
                ("backend", Json::Str(backend.clone())),
                ("outcome", outcome_json(o)),
            ]));
        }
    }
    println!("### {}（記録 {} 個）\n", group.name, group.files.len());
    println!(
        "{}",
        table(
            &[
                "記録",
                "接続",
                "相手",
                "比べた回数",
                "一致",
                "属性だけ",
                "うち、続く印だけ",
                "カーソル",
                "中身",
                "大きさの変更より前（違い / 回数）",
                "同期出力の枠の中（違い / 回数）",
                "記録の終わり",
                "分類",
            ],
            &rows_out
        )
    );
    let mut summary = Vec::new();
    for (i, name) in names.iter().enumerate() {
        summary.push(vec![
            name.clone(),
            class_counts[i][0].to_string(),
            class_counts[i][1].to_string(),
            class_counts[i][2].to_string(),
            format!(
                "{} / {}（{:.2}%）",
                fmt_int(totals[i].1 as u64),
                fmt_int(totals[i].0 as u64),
                if totals[i].0 == 0 {
                    0.0
                } else {
                    totals[i].1 as f64 * 100.0 / totals[i].0 as f64
                }
            ),
            if frame_totals[i].0 == 0 {
                "—".to_string()
            } else {
                format!(
                    "{} / {}{}",
                    fmt_int(frame_totals[i].1 as u64),
                    fmt_int(frame_totals[i].0 as u64),
                    if frame_totals[i].2 {
                        "（判定から外した）"
                    } else {
                        "（左の数に入っている）"
                    }
                )
            },
        ]);
    }
    println!(
        "{}",
        table(
            &[
                "相手",
                "分類 1（一致）",
                "分類 2（属性かカーソル）",
                "分類 3（中身）",
                "一致しなかった回数 / 比べた回数",
                "同期出力の枠の中（違い / 回数）",
            ],
            &summary
        )
    );
    let mut kind_rows = Vec::new();
    for (i, name) in names.iter().enumerate() {
        for (kind, n, bad) in &kind_totals[i] {
            kind_rows.push(vec![
                name.clone(),
                kind.label().to_string(),
                fmt_int(*n as u64),
                fmt_int(*bad as u64),
            ]);
        }
    }
    println!(
        "{}",
        table(
            &["相手", "比べた時点", "比べた回数", "一致しなかった回数"],
            &kind_rows
        )
    );
    if !details.is_empty() {
        println!("最初の違い:\n");
        for d in &details {
            println!("{d}");
        }
        println!();
    }
    Ok(obj(vec![
        ("name", Json::Str(group.name.clone())),
        ("results", Json::Arr(json_items)),
    ]))
}

/// `diff` コマンドの入口。
pub fn main(args: &[String]) -> Result<(), String> {
    let mut paths: Vec<String> = Vec::new();
    let mut named: Vec<(String, String)> = Vec::new();
    let mut json_path: Option<PathBuf> = None;
    let mut opt = DiffOptions::default();
    let mut names = default_references();
    let mut show_trail = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json_path = Some(PathBuf::from(it.next().ok_or("--json には場所が要る")?)),
            "--every" => {
                opt.every = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|&n: &u64| n > 0)
                    .ok_or("--every には 1 以上の数が要る")?;
            }
            "--core" => match it.next().map(String::as_str) {
                Some("current") => opt.legacy = false,
                Some("head") => opt.legacy = true,
                _ => return Err("--core の値は current か head".to_string()),
            },
            "--against" => {
                names = it
                    .next()
                    .ok_or("--against には相手の名前が要る")?
                    .split(',')
                    .map(str::to_string)
                    .collect();
            }
            "--group" => named.push(parse_group_arg(
                it.next().ok_or("--group には 名前=場所 が要る")?,
            )?),
            "--trail" => show_trail = true,
            s if s.starts_with("--") => return Err(format!("知らないオプション: {s}")),
            s => paths.push(s.to_string()),
        }
    }
    let groups = recording_groups(&paths, &named)?;

    println!("## 画面と履歴の突き合わせ\n");
    println!(
        "hayatty-vt は{}。比べる相手は {}。{} バイトごとと、代替画面の出入り、大きさの変更、同期出力の終わり、記録の終わりで比べた。同期出力の枠の中で比べた時点は、別の列に数えた。枠の中の出力をためる相手（alacritty_terminal）では、枠の中の時点を、ほかの列と分類の判定から外した。\n",
        if opt.legacy {
            "、この回の変更の前のコアが実行したものだけを流した（前のコアの動きの再現）"
        } else {
            "、いまのコア"
        },
        names.join("、"),
        fmt_int(opt.every)
    );
    // 組ごとに、別々に集計する。
    let mut items = Vec::new();
    for group in &groups {
        items.push(diff_group(group, &names, &opt, show_trail)?);
    }
    if let Some(path) = json_path {
        let json = obj(vec![
            (
                "core",
                Json::Str(if opt.legacy { "head" } else { "current" }.to_string()),
            ),
            ("every", int(opt.every)),
            ("groups", Json::Arr(items)),
        ]);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&path, json.to_pretty()).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("JSON: {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayatty_rec::format::{Event, Header};

    /// 出力だけの記録を作る。
    fn recording(cols: u16, rows: u16, chunks: &[&[u8]]) -> Recording {
        let mut header = Header::default();
        header
            .set("cols", cols)
            .set("rows", rows)
            .set("qpc_frequency", 10_000_000)
            .set("start_qpc", 0);
        Recording {
            version: 1,
            header,
            events: chunks
                .iter()
                .enumerate()
                .map(|(i, bytes)| Event {
                    seq: i as u64,
                    qpc: i as i64,
                    body: EventBody::Output(bytes.to_vec()),
                })
                .collect(),
            truncated: false,
        }
    }

    /// 画面の全体を何度も描き直す出力。`frames` が真なら、1 回の描き直しを同期出力の枠で囲む。
    fn redraws(frames: bool) -> Vec<u8> {
        let mut out = b"before the first frame\r\n".to_vec();
        for frame in 0..5 {
            if frames {
                out.extend_from_slice(b"\x1b[?2026h");
            }
            out.extend_from_slice(b"\x1b[H\x1b[2J");
            for row in 0..10 {
                out.extend_from_slice(
                    format!(
                        "\x1b[{};1H\x1b[3{}mframe {frame} row {row}\x1b[0m some text to fill the line",
                        row + 1,
                        row % 8
                    )
                    .as_bytes(),
                );
            }
            if frames {
                out.extend_from_slice(b"\x1b[?2026l");
            }
            out.extend_from_slice(b"\x1b[12;1Hbetween the frames");
        }
        out
    }

    fn against_alacritty(rec: &Recording, every: u64) -> Outcome {
        let cols = usize::from(rec.header.cols());
        let rows = usize::from(rec.header.rows());
        let mut references: Vec<Box<dyn Engine>> = vec![Box::new(Alacritty::new(cols, rows, true))];
        let opt = DiffOptions {
            every,
            legacy: false,
            trail: 4,
        };
        diff_recording(rec, &mut references, &opt).remove(0)
    }

    #[test]
    fn checkpoints_inside_a_synchronized_frame_do_not_change_the_class() {
        // 枠の中の出力を、alacritty_terminal は、枠が閉じるまで画面に反映しない。枠の途中で
        // 比べると必ず違うが、それで記録の分類が変わってはいけない。
        let stream = redraws(true);
        let out = against_alacritty(&recording(60, 14, &[&stream]), 32);
        assert!(out.in_frame.0 > 20, "{:?}", out.in_frame);
        assert!(out.in_frame.1 > 0, "{:?}", out.in_frame);
        assert!(out.frames_excluded);
        assert_eq!(out.class(), 1, "{:?}", out.first);
        assert!(out.first.is_none());
        assert_eq!(out.by_level[0], out.checks);
        // 枠の終わりと、枠の外の時点は、比べている。
        let sync_ends = out
            .by_kind
            .iter()
            .find(|(k, _, _)| *k == CheckKind::SyncEnd)
            .map(|(_, n, bad)| (*n, *bad));
        assert_eq!(sync_ends, Some((5, 0)));
        assert_eq!(out.end_level, Some(Level::Same));

        // 記録が読み取りの区切りで細かく分かれていても、同じ結果になる。
        let pieces: Vec<&[u8]> = stream.chunks(7).collect();
        let split = against_alacritty(&recording(60, 14, &pieces), 32);
        assert_eq!(split.class(), 1, "{:?}", split.first);
        assert!(split.in_frame.0 > 20);
        assert!(split.frames_excluded);
    }

    #[test]
    fn alacritty_holds_the_output_of_a_frame_until_the_frame_ends() {
        // 突き合わせで枠の中の時点を外す理由を、相手そのもので確かめる。
        let first_row = |e: &mut Alacritty| -> String {
            let s = e.snapshot();
            let text: String = s.cells[..s.cols]
                .iter()
                .filter(|c| c.width != 0)
                .map(|c| c.ch)
                .collect();
            text.trim_end().to_string()
        };
        let mut a = Alacritty::new(20, 4, true);
        assert!(a.holds_sync_frames());
        a.feed(b"\x1b[?2026hinside");
        assert_eq!(first_row(&mut a), "");
        a.feed(b"\x1b[?2026l");
        assert_eq!(first_row(&mut a), "inside");
        // 枠が閉じないまま終わったときは、ためたぶんを反映させてから比べる。
        let mut a = Alacritty::new(20, 4, true);
        a.feed(b"\x1b[?2026hnever closed");
        assert_eq!(first_row(&mut a), "");
        a.flush_frame();
        assert_eq!(first_row(&mut a), "never closed");
        // hayatty-vt は、届いた時点で反映する。
        let mut ours = Ours(Terminal::new(20, 4, HistoryConfig::default()));
        ours.feed(b"\x1b[?2026hinside");
        assert_eq!(ours.0.row_text(0), "inside");
        assert!(!ours.holds_sync_frames());
    }

    #[cfg(feature = "ghostty")]
    #[test]
    fn libghostty_vt_applies_the_output_of_a_frame_at_once() {
        use super::ghostty_engine::Ghostty;
        let mut g = Ghostty::new(20, 4);
        assert!(!g.holds_sync_frames());
        g.feed(b"\x1b[?2026hinside");
        let s = g.snapshot();
        let text: String = s.cells[..s.cols]
            .iter()
            .filter(|c| c.width != 0)
            .map(|c| c.ch)
            .collect();
        assert_eq!(text.trim_end(), "inside");
    }

    #[test]
    fn a_recording_that_ends_inside_a_frame_is_compared_at_its_end() {
        let mut stream = redraws(true);
        stream.extend_from_slice(b"\x1b[?2026h\x1b[2;1Hlast words");
        let out = against_alacritty(&recording(60, 14, &[&stream]), 32);
        assert_eq!(out.end_level, Some(Level::Same), "{:?}", out.first);
        assert_eq!(out.class(), 1);
    }

    #[test]
    fn without_frames_every_checkpoint_is_compared() {
        // 同じ描き直しを、枠で囲まずに流す。全部の時点を比べて、全部が一致する。
        let stream = redraws(false);
        let out = against_alacritty(&recording(60, 14, &[&stream]), 32);
        assert_eq!(out.in_frame, (0, 0));
        assert!(!out.frames_excluded);
        assert_eq!(out.class(), 1, "{:?}", out.first);
        assert!(out.checks > 40);
        assert_eq!(out.by_level[0], out.checks);
    }

    #[test]
    fn differences_in_the_soft_wrap_mark_alone_are_counted_apart() {
        // 0 行から 1 行へ折り返した後、1〜3 行だけを上へスクロールする。続きの行が別の行に替わるので、
        // hayatty-vt は、0 行の「次の行へ続く印」を消す。alacritty_terminal は残す。文字と色は同じ
        // なので、違いは印だけである。
        let stream = b"\x1b[1;1H0123456789abcdefghijWRAP\x1b[2;4r\x1b[S\x1b[5;1Hend";
        let out = against_alacritty(&recording(20, 6, &[stream]), 1_000_000);
        assert_eq!(out.checks, 1);
        assert_eq!(out.class(), 2, "{:?}", out.first);
        assert_eq!(out.by_level[Level::Attribute as usize], 1);
        assert_eq!(out.wrap_only, 1);
        // 色も違えば、印だけの違いには数えない。
        let d = Diff {
            wrap_rows: 1,
            style_cells: 1,
            ..Diff::default()
        };
        assert!(!d.only_wrap_marks());
        let d = Diff {
            history_wrap: 2,
            ..Diff::default()
        };
        assert!(d.only_wrap_marks());
        assert!(!Diff::default().only_wrap_marks());
    }

    #[test]
    fn a_real_difference_outside_the_frames_is_still_reported() {
        // 枠の外の違いは、これまでどおり見つける。行の挿入の後のカーソルの位置は、
        // alacritty_terminal と違う（hayatty-vt は行の先頭へ移す）。
        let mut stream = redraws(true);
        stream.extend_from_slice(b"\x1b[5;9H\x1b[1Lx");
        let out = against_alacritty(&recording(60, 14, &[&stream]), 32);
        assert_ne!(out.class(), 1);
        assert!(out.first.is_some());
        assert_ne!(out.end_level, Some(Level::Same));
    }
}
