//! 端末の本体。画面（固定幅のセルの配列）と履歴を持ち、パーサからの操作を受ける。
//!
//! 画面の行は、番号の輪で並びを持つ。スクロールでは番号を回すだけで、セルは動かさない。
//! 行ごとに、ソフトラップの印、全角文字が入り切らなかった印、出力されたときの幅、変更の印を持つ。
//!
//! 画面は 2 枚ある。ふだん使う主画面と、エディタやページャが使う代替画面である。表示していない
//! ほうの中身は [`OffScreen`] に置き、切り替えるときに入れ替える。履歴へ行を送るのは、主画面だけである。

use crate::PtyBytes;
use crate::audit::{AuditRecord, Unhandled};
use crate::bulk;
use crate::cell::{Cell, WidthKind};
use crate::clusters::{self, Cluster, Clusters};
use crate::graphics::Placeholder;
use crate::history::{History, HistoryConfig, MAX_LINE_CELLS, OpenLine};
use crate::palette::Palette;
use crate::parser::{Parser, ParserExt};
use crate::row::{RowExtra, RowMeta, row_flag, row_take_len};
use crate::style::{Color, Style, StyleTable, attr};
use crate::width::char_width;
use crate::wrap;

mod rectangle;
mod tabs;

/// 画面の大きさの範囲。
pub const MIN_COLS: usize = 2;
pub const MAX_COLS: usize = 4096;
pub const MAX_ROWS: usize = 4096;

/// スタイルの表がこの件数を超えたら、画面で使っているものだけを残して詰め直す。
const STYLE_COMPACT_MIN: usize = 1024;
/// 出力が止まったときに詰め直す、スタイルの表の大きさ。これより小さければ何もしない。
const SPARE_STYLE_BYTES: usize = 8 * 1024;

/// 直近に使ったスタイルを覚えておく数。色を頻繁に切り替える出力で、表を引く回数を減らす。
const STYLE_CACHE: usize = 32;

/// スタイルから、書き込みに使う雛形と消去に使うセルを引くための覚え書き。
#[derive(Clone, Copy)]
struct StyleCacheEntry {
    style: Style,
    tmpl: u64,
    erase: Cell,
}

impl StyleCacheEntry {
    // 既定スタイルは表の詰め直し後も必ず番号 0。初期値もそのままヒットに使える。
    const EMPTY: StyleCacheEntry = StyleCacheEntry {
        style: Style {
            fg: Color::DEFAULT,
            bg: Color::DEFAULT,
            ul: Color::DEFAULT,
            attrs: 0,
            link: 0,
        },
        tmpl: 0,
        erase: Cell::EMPTY,
    };

    /// スタイルを置く場所を決める。
    #[inline]
    fn slot(style: &Style) -> usize {
        let a = (u64::from(style.fg.0) << 32) | u64::from(style.bg.0);
        let b =
            (u64::from(style.ul.0) << 32) | (u64::from(style.attrs) << 16) | u64::from(style.link);
        let h = (a ^ b.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (h >> (64 - STYLE_CACHE.trailing_zeros())) as usize
    }
}

/// 行を消すときに「短い行」として扱うセル数。
const SHORT_ROW: usize = 16;

/// 選択やコピーで使う位置。論理行の通し番号と、行の中のセルの位置。幅を変えても指す先は変わらない。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPos {
    pub line: u64,
    pub cell: u32,
}

/// 印字時には選択中の集合のビットをそのまま調べる。
#[derive(Clone, Copy, Default)]
pub(crate) enum Charset {
    #[default]
    G0 = 1,
    G1 = 2,
    G2 = 4,
    G3 = 8,
}

/// G0〜G3 の各ビットが 1 なら DEC 特殊図形、0 なら ASCII。初期値はすべて ASCII。
#[derive(Clone, Copy, Default)]
pub(crate) struct Charsets {
    dec_special: u8,
    pub(crate) active: Charset,
    pub(crate) single_shift: Option<Charset>,
}

impl Charsets {
    pub(crate) fn designate(&mut self, slot: u8, graphics: bool) {
        let mask = 1u8 << slot;
        if graphics {
            self.dec_special |= mask;
        } else {
            self.dec_special &= !mask;
        }
    }

    pub(crate) fn graphics(self) -> bool {
        self.graphics_for(self.active)
    }

    fn graphics_for(self, slot: Charset) -> bool {
        self.dec_special & slot as u8 != 0
    }
}

/// DEC 特殊図形の 0x5F〜0x7E。下線の位置は空白で、制御文字の絵もすべて幅 1 である。
fn dec_special_graphic(b: u8) -> char {
    const GRAPHICS: [char; 32] = [
        ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻',
        '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    match b {
        b'_'..=b'~' => GRAPHICS[usize::from(b - b'_')],
        _ => char::from(b),
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SavedCursor {
    row: usize,
    col: usize,
    origin: bool,
    pending_wrap: bool,
    style: Style,
    charsets: Charsets,
}

/// 表示していないほうの画面の中身。大きさは、表示しているほうと同じに保つ。
struct OffScreen {
    // 47 と 1047 では DECSC の保存位置は主画面の出力末尾と一致しない。
    primary_cursor: TextPos,
    cells: Vec<Cell>,
    meta: Vec<RowMeta>,
    extras: Vec<Option<Box<RowExtra>>>,
    map: Vec<u16>,
    top: usize,
}

// 行ごとの表の並びと、それぞれの表が確保しているバイト数。
fn extras_bytes(extras: &Vec<Option<Box<RowExtra>>>) -> usize {
    extras.capacity() * std::mem::size_of::<Option<Box<RowExtra>>>()
        + extras
            .iter()
            .flatten()
            .map(|extra| extra.allocated_bytes())
            .sum::<usize>()
}

impl OffScreen {
    fn blank(cols: usize, rows: usize) -> Self {
        OffScreen {
            primary_cursor: TextPos { line: 0, cell: 0 },
            cells: vec![Cell::EMPTY; cols * rows],
            meta: vec![RowMeta::default(); rows],
            extras: (0..rows).map(|_| None).collect(),
            map: (0..rows as u16).collect(),
            top: 0,
        }
    }

    fn allocated_bytes(&self) -> usize {
        self.cells.capacity() * std::mem::size_of::<Cell>()
            + self.meta.capacity() * std::mem::size_of::<RowMeta>()
            + extras_bytes(&self.extras)
            + self.map.capacity() * std::mem::size_of::<u16>()
    }
}

/// 件数の記録。試験と計測で使う。
#[derive(Clone, Copy, Default, Debug)]
pub struct Counters {
    /// 最後まで読めた OSC の数。
    pub osc_accepted: u64,
    /// 長さの上限を超えて捨てた OSC の数。
    pub osc_dropped: u64,
    /// スタイルの表を詰め直した回数。
    pub style_compactions: u64,
    /// ためておける量を超えたので捨てた応答の数。
    pub replies_dropped: u64,
    /// ためておける件数を超えたので捨てた、シーケンスの扱いの記録の数。0 でなければ、
    /// [`Terminal::take_audit`] で取り出した記録は、全部ではない。
    pub audit_dropped: u64,
}

/// 書式の表を前回調べた結果と、その後に画面から消えた文字の数。
///
/// 使われなくなった書式の数は、消えた文字の数を超えない。これだけで、画面を調べ直しても減らないと
/// 分かることが多い。文字を書く経路では数えず、届いたバイト数で代える。
#[derive(Default)]
pub(crate) struct StylesSeen {
    /// 画面が使っていた書式の数。0 なら、調べ直すまで分からない。
    used: usize,
    /// 調べたときの [`Terminal::scrolled`]。その後に流れた行の数が分かる。
    scrolled: u64,
    /// 流れた行のほかに、その後に消えた文字の数の上限。
    pub(crate) lost: usize,
}

/// 端末内のアプリが要求したマウスイベント。座標の符号化は独立に切り替える。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseTracking {
    #[default]
    Off,
    /// 左・中・右のボタンを押したときだけ、修飾キーを含めずに報告する（?9）。
    X10,
    /// ボタンとホイール（?1000）。
    Buttons,
    /// ボタンを押しながら移動したときも報告する（?1002）。
    Drag,
    /// ボタンを押していないときの移動も要求する（?1003）。
    Any,
}

/// 最後に選んだ座標形式。有効な形式を解除すると従来の形式に戻る。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseEncoding {
    #[default]
    Legacy,
    /// ボタンとセル座標を UTF-8 で送る（?1005）。
    Utf8,
    /// SGR のセル単位（?1006）。
    Sgr,
    /// urxvt のセル単位（?1015）。
    Urxvt,
    /// 端末領域の左上を (1, 1) とする物理ピクセル単位（?1016）。
    SgrPixels,
}

/// アプリが要求したマウス操作と座標形式。モードや画面が切り替わったら、
/// 同じ受信データ内で元に戻った場合も、比較すると異なる値になる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseMode {
    pub tracking: MouseTracking,
    pub encoding: MouseEncoding,
    generation: u32,
}

impl MouseMode {
    pub(crate) fn mark_changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
}

/// DECSCUSR で選ぶ形状。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Bar,
    Block,
    Underline,
}

/// 入力と描画の側が見るモード。コアは、状態を持つだけである。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// 行指定と位置報告の原点をスクロール領域の上端にする（DECOM）。
    pub origin: bool,
    /// 表示するときだけ既定の文字色と背景色を入れ替える（DECSCNM）。
    pub reverse_video: bool,
    pub cursor_shape: CursorShape,
    /// DECSCUSR で選んだ点滅。既定の形に戻すと `None` になり、利用者の設定に従う。
    pub cursor_blink: Option<bool>,
    /// 点滅の要求（`?12`）。解除は要求の取り下げで、点灯に固定するものではない。
    ///
    /// xterm の terminfo は、カーソルを普通の状態に戻す cnorm で `?12l` を送る。点灯の指定と
    /// 解釈すると、ncurses でカーソルを隠すアプリを終えた後に点滅が止まったままになる。
    pub blink_requested: bool,
    /// カーソルを表示する（DECTCEM、`?25`）。
    pub cursor_visible: bool,
    /// 矢印キーを、アプリケーション用の符号で送る（DECCKM、`?1`）。
    pub app_cursor_keys: bool,
    /// マウス報告を求めていない代替画面で、ホイールを上下キーとして送る（?1007）。
    pub alternate_scroll: bool,
    /// テンキーを、アプリケーション用の符号で送る（DECKPAM と DECKPNM）。
    pub app_keypad: bool,
    /// 貼り付けを、前後の印で囲んで送る（`?2004`）。
    pub bracketed_paste: bool,
    /// フォーカスの出入りを報告する（`?1004`）。
    pub focus_events: bool,
    /// 同期出力の途中である（`?2026`）。描画の側は、解除されるまで表示を更新しない。
    pub sync_output: bool,
    /// 拡張書記素クラスタをまとめて表示する（DECSET 2027）。
    pub graphemes: bool,
    /// 端末の配色が明暗を切り替えたときに報告する（DECSET 2031）。
    pub color_scheme_updates: bool,
    /// ウィンドウやタブの表示状態が変わったら報告する（DECSET 2033）。
    pub visibility_updates: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Modes {
            origin: false,
            reverse_video: false,
            cursor_shape: CursorShape::default(),
            cursor_blink: None,
            blink_requested: false,
            cursor_visible: true,
            app_cursor_keys: false,
            alternate_scroll: false,
            app_keypad: false,
            bracketed_paste: false,
            focus_events: false,
            sync_output: false,
            graphemes: true,
            color_scheme_updates: false,
            visibility_updates: false,
        }
    }
}

/// 応答を作るときに使う値。色とセルの大きさは、描画の側が決めて渡す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplyConfig {
    /// 文字、背景、カーソルの色（赤、緑、青）。
    pub foreground: (u8, u8, u8),
    pub background: (u8, u8, u8),
    pub cursor: (u8, u8, u8),
    /// 描画の側がカーソルの点滅を許すか。偽なら、アプリが求めても点灯したままと答える。
    pub cursor_blink: bool,
    /// 暗い配色か。
    pub dark: bool,
    /// DA1 で OSC 52 の書き込み対応を知らせる。実際の書き込みは別に許可する。
    pub advertise_osc52: bool,
    /// セル 1 つの大きさ（ピクセル）。
    pub cell_width_px: u16,
    pub cell_height_px: u16,
    /// 端数を含む倍率ではグリッド全体の幅と高さを独立に丸める。
    /// (0, 0) ならセル寸法と行列数から計算する。
    pub grid_px: (u32, u32),
}

impl ReplyConfig {
    pub(crate) fn grid_pixels(&self, cols: usize, rows: usize) -> (usize, usize) {
        match self.grid_px {
            (0, 0) => (
                cols * usize::from(self.cell_width_px),
                rows * usize::from(self.cell_height_px),
            ),
            (w, h) => (w as usize, h as usize),
        }
    }
}

impl Default for ReplyConfig {
    fn default() -> Self {
        ReplyConfig {
            foreground: (0xD0, 0xD0, 0xD0),
            background: (0x1E, 0x1E, 0x1E),
            cursor: (0xD0, 0xD0, 0xD0),
            cursor_blink: true,
            dark: true,
            advertise_osc52: false,
            cell_width_px: 8,
            cell_height_px: 16,
            grid_px: (0, 0),
        }
    }
}

/// 表示中の画面と、各モードの最終指定を別のビットに保つ。
/// 例えば 1049 を設定して 47 を解除すると、主画面に戻っても 1049 は設定のまま。
#[derive(Default)]
pub(crate) struct ScreenState(u8);

impl ScreenState {
    const ALT_ACTIVE: u8 = 1;
    const REVERSE_WRAP: u8 = 1 << 5;
    const BELL: u8 = 1 << 6;
    const BACKSPACE: u8 = 1 << 7;

    fn mode_bit(mode: u16) -> Option<u8> {
        match mode {
            45 => Some(Self::REVERSE_WRAP),
            47 => Some(1 << 1),
            67 => Some(Self::BACKSPACE),
            1047 => Some(1 << 2),
            1048 => Some(1 << 3),
            1049 => Some(1 << 4),
            _ => None,
        }
    }

    pub(crate) fn record(&mut self, mode: u16, on: bool) {
        if let Some(bit) = Self::mode_bit(mode) {
            if on {
                self.0 |= bit;
            } else {
                self.0 &= !bit;
            }
        }
    }

    pub(crate) fn report(&self, mode: u16) -> Option<bool> {
        Self::mode_bit(mode).map(|bit| self.0 & bit != 0)
    }
}

/// DECSET 2048。描画側が画素数を決める場合、行列数だけが新しい間は通知を待つ。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SizeReports {
    Off,
    On,
    AwaitingPixels,
}

/// 右端まで書いた直後は、幅 0 の文字をカーソルのあるセルに付ける。
/// 次の幅のある文字を書くときは、保留があれば折り返し、なければ右端に重ねる。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RightEdge {
    Clear,
    Overwrite,
    Wrap,
}

impl RightEdge {
    fn from_pending(pending: bool) -> Self {
        if pending { Self::Wrap } else { Self::Clear }
    }
}

pub struct Terminal {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// 行 × 列のセル。行は物理的な並びで、表示の順は `map` と `top` で決まる。
    pub(crate) cells: Vec<Cell>,
    pub(crate) meta: Vec<RowMeta>,
    pub(crate) extras: Vec<Option<Box<RowExtra>>>,
    /// 消した行が使っていた表。次に要る行で使い回す。
    spare_extra: Option<Box<RowExtra>>,
    /// 番号の輪。表示上の r 行目は、物理的な `map[(top + r) % rows]` 行目にある。
    pub(crate) map: Vec<u16>,
    pub(crate) top: usize,

    pub(crate) row: usize,
    pub(crate) col: usize,
    /// カーソルのある行の物理的な番号。行を動かしたら必ず更新する。
    pub(crate) cur_phys: usize,
    right_edge: RightEdge,
    pub(crate) autowrap: bool,
    /// 印字幅だけ行の残りを右へ送る（IRM）。
    pub(crate) insert_mode: bool,
    /// LF で行頭へも戻るモード（LNM）。
    pub(crate) newline_mode: bool,
    /// スクロール領域（表示上の行、両端を含む）。
    pub(crate) region_top: usize,
    pub(crate) region_bot: usize,

    pub(crate) styles: StyleTable,
    pub(crate) hyperlinks: Option<Box<crate::hyperlinks::Links>>,
    pub(crate) cur_style: Style,
    /// `cur_style` を変えた後、`tmpl` と `erase_cell` をまだ作り直していない。
    pub(crate) style_dirty: bool,
    /// いまのスタイルの番号を入れた、セルの雛形。
    pub(crate) tmpl: u64,
    /// 消去に使うセル。背景色だけを引き継ぐ。
    pub(crate) erase_cell: Cell,
    style_limit: usize,
    style_cache: [StyleCacheEntry; STYLE_CACHE],
    /// 主画面で保存したカーソル。代替画面のぶんは、`saved_alt` にある。
    saved: SavedCursor,

    pub(crate) parser: Parser,
    pub(crate) hist: History,
    hist_on: bool,
    // 履歴へ移した行に未描画の変更や折り返しがあれば、移動前の画素を使えない。
    changed_scroll: bool,
    /// 画面の行の並びが変わった回数。描画側は、これが変わったら全体を描き直す。
    pub(crate) scrolled: u64,
    pub(crate) counters: Counters,

    pub(crate) modes: Modes,
    // Kitty のフラグ 1 を画面ごとに保持する。最下位が現在値で、1 ビットが 1 段。
    pub(crate) keyboard_stack: [u16; 2],
    pub(crate) modify_other_keys: u8,
    pub(crate) reply_config: ReplyConfig,
    pub(crate) size_reports: SizeReports,
    // 表示状態は端末のモードとは独立。RIS で購読を解除しても、隠れている事実は変わらない。
    pub(crate) visible: bool,
    pub(crate) palette: Palette,
    /// 端末への問い合わせに対する応答。解釈した順にたまる。
    pub(crate) replies: PtyBytes,
    /// 実行しなかったシーケンスの件数。
    pub(crate) unhandled: Unhandled,
    pub(crate) commands: crate::commands::Commands,
    /// 実行したものを含む、全部のシーケンスの記録を残すか。
    pub(crate) audit_on: bool,
    pub(crate) audit: Vec<AuditRecord>,

    // ここから下は、この試作に後から足した状態である。文字を書く経路が触る欄の並びを変えない
    // ように、末尾に置いてある。
    /// 表示していないほうの画面。代替画面を初めて使うときに作る。
    off: Option<Box<OffScreen>>,
    pub(crate) screen: ScreenState,
    /// 代替画面で保存したカーソル。
    saved_alt: SavedCursor,
    /// パーサの状態のうち、めったに使わないもの。
    pub(crate) pext: ParserExt,
    /// 最後に書いた文字。REP（直前の文字の繰り返し）が使う。結合文字は入らない（基底の 1 文字だけ）。
    ///
    /// 文字を書く経路が、連なり 1 つにつき 1 回だけ書き込む。カーソルを動かしても、画面を消しても
    /// 変わらない。忘れるのは、端末を初期状態に戻したとき（RIS）だけである。
    pub(crate) last_printed: Option<char>,
    pub(crate) mouse: MouseMode,
    pub(crate) charsets: Charsets,
    tabs: tabs::TabStops,
    /// 画像を受け取るまでは作らない。
    pub(crate) graphics: Option<Box<crate::graphics::Graphics>>,
    pub(crate) styles_seen: StylesSeen,
    /// 最後に折り返した先の行（`map` の値）と、その行の先頭までにある、同じ論理行のセル数の上限。長い
    /// 1 行が続く間、折り返すたびに数え直さないように覚えておく。区切る前には、正確に数え直す。
    /// 番号は行と一緒に動くので、スクロールしても指す行は変わらない。
    wrapped_to: (usize, u32),
    /// [`Self::set_host_reflows`] の値。
    host_reflows: bool,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, history: HistoryConfig) -> Self {
        let cols = cols.clamp(MIN_COLS, MAX_COLS);
        let rows = rows.clamp(1, MAX_ROWS);
        let mut hist = History::new(history);
        hist.fit_screen(cols * rows);
        Terminal {
            cols,
            rows,
            cells: vec![Cell::EMPTY; cols * rows],
            meta: vec![RowMeta::default(); rows],
            extras: (0..rows).map(|_| None).collect(),
            map: (0..rows as u16).collect(),
            top: 0,
            row: 0,
            col: 0,
            cur_phys: 0,
            right_edge: RightEdge::Clear,
            autowrap: true,
            insert_mode: false,
            newline_mode: false,
            region_top: 0,
            region_bot: rows - 1,
            styles: StyleTable::new(),
            hyperlinks: None,
            cur_style: Style::default(),
            style_dirty: false,
            tmpl: 0,
            erase_cell: Cell::EMPTY,
            style_limit: STYLE_COMPACT_MIN,
            style_cache: [StyleCacheEntry::EMPTY; STYLE_CACHE],
            saved: SavedCursor::default(),
            parser: Parser::new(),
            hist_on: hist.enabled(),
            changed_scroll: false,
            hist,
            scrolled: 0,
            counters: Counters::default(),
            modes: Modes::default(),
            keyboard_stack: [0; 2],
            modify_other_keys: 0,
            reply_config: ReplyConfig::default(),
            size_reports: SizeReports::Off,
            visible: true,
            palette: Palette::default(),
            replies: PtyBytes::default(),
            unhandled: Unhandled::default(),
            commands: Default::default(),
            audit_on: false,
            audit: Vec::new(),
            off: None,
            screen: ScreenState::default(),
            saved_alt: SavedCursor::default(),
            pext: ParserExt::new(),
            last_printed: None,
            mouse: MouseMode::default(),
            charsets: Charsets::default(),
            tabs: tabs::TabStops::default(),
            graphics: None,
            styles_seen: StylesSeen::default(),
            wrapped_to: (usize::MAX, 0),
            host_reflows: false,
            spare_extra: None,
        }
    }

    // ----- 参照 -----

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// カーソルの位置（行、列）。
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    pub fn pending_wrap(&self) -> bool {
        self.right_edge == RightEdge::Wrap
    }

    pub(crate) fn set_autowrap(&mut self, on: bool) {
        self.autowrap = on;
        if !on && self.pending_wrap() {
            self.right_edge = RightEdge::Overwrite;
        }
    }

    pub fn history(&self) -> &History {
        &self.hist
    }

    pub fn history_mut(&mut self) -> &mut History {
        &mut self.hist
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// 入力と描画の側が見るモード。
    pub fn modes(&self) -> &Modes {
        &self.modes
    }

    /// 前面の画面で Kitty の曖昧なキーを区別するモードが有効か。
    pub fn disambiguate_keys(&self) -> bool {
        self.keyboard_stack[self.alternate_screen() as usize] & 1 != 0
    }

    /// xterm の modifyOtherKeys。0 は無効、1 と 2 は修飾キーの報告レベル。
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// DECBKM（?67）では従来の Backspace で DEL の代わりに BS を送る。
    pub fn backspace_mode(&self) -> bool {
        self.screen.0 & ScreenState::BACKSPACE != 0
    }

    /// LNM では Return が CR と LF を送る。
    pub fn newline_mode(&self) -> bool {
        self.newline_mode
    }

    pub fn mouse_mode(&self) -> MouseMode {
        self.mouse
    }

    /// いまの表示属性。次に書く文字に付く。
    pub fn current_style(&self) -> Style {
        self.cur_style
    }

    /// 行末で折り返すモード（DECAWM）か。
    pub fn autowrap(&self) -> bool {
        self.autowrap
    }

    /// 代替画面を表示しているか。
    pub fn alternate_screen(&self) -> bool {
        self.screen.0 & ScreenState::ALT_ACTIVE != 0
    }

    /// 最後に確認した後に BEL を受け取ったか。主画面と代替画面で共有する。
    pub fn has_bell(&self) -> bool {
        self.screen.0 & ScreenState::BELL != 0
    }

    pub(crate) fn ring_bell(&mut self) {
        self.screen.0 |= ScreenState::BELL;
    }

    /// タブを選択したときに、それまでの BEL をまとめて確認済みにする。
    pub fn clear_bell(&mut self) {
        self.screen.0 &= !ScreenState::BELL;
    }

    /// スクロール領域（表示上の行、両端を含む）。
    pub fn scroll_region(&self) -> (usize, usize) {
        (self.region_top, self.region_bot)
    }

    // ----- 応答 -----

    /// 隠れていることが分かる場合だけ false を渡す。初期値は表示の可能性あり。
    /// 購読中の変化を既存の応答の末尾に加えたときだけ true を返す。
    pub fn set_visible(&mut self, visible: bool) -> bool {
        if self.visible == visible {
            return false;
        }
        self.visible = visible;
        self.modes.visibility_updates && self.reply_visibility() == crate::Outcome::Executed
    }

    /// 明暗とグリッド寸法の変更は、購読中なら既存の応答の末尾に加える。
    /// 呼び出し側は take_replies で送る。
    pub fn set_reply_config(&mut self, config: ReplyConfig) {
        if self.size_reports != SizeReports::AwaitingPixels && self.reply_config == config {
            return;
        }
        let old = std::mem::replace(&mut self.reply_config, config);
        if old.dark != config.dark && self.modes.color_scheme_updates {
            self.reply_color_scheme();
        }
        let resized = match self.size_reports {
            SizeReports::Off => false,
            SizeReports::AwaitingPixels => true,
            SizeReports::On => {
                old.grid_pixels(self.cols, self.rows) != config.grid_pixels(self.cols, self.rows)
            }
        };
        if resized {
            self.size_reports = SizeReports::On;
            self.reply_size();
        }
    }

    pub fn reply_config(&self) -> &ReplyConfig {
        &self.reply_config
    }

    /// 描画の側の設定とアプリの指定を合わせて、カーソルを点滅させるか。
    pub fn cursor_blinks(&self) -> bool {
        self.reply_config.cursor_blink
            && (self.modes.blink_requested || self.modes.cursor_blink.unwrap_or(true))
    }

    /// 一時色を解除したときに戻る ANSI 16 色。全タブで同じ表を共有できる。
    pub fn set_ansi_colors(&mut self, ansi: &'static [u32; 16]) {
        self.palette.set_ansi(ansi);
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// 応答がたまっているか。
    pub fn has_replies(&self) -> bool {
        !self.replies.is_empty()
    }

    /// たまっている応答を取り出す。呼び出し側は、これを PTY へ書く。
    ///
    /// 応答は、問い合わせを解釈した順に並ぶ。[`Self::feed`] を呼ぶたびに取り出すこと。
    /// 取り出さずにためておける量には上限があり、超えたぶんは捨てる（[`Counters::replies_dropped`]）。
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.take_reply_bytes().into_vec()
    }

    /// [`Self::take_replies`] と同じ応答を、短いものはヒープに移さずに取り出す。
    pub fn take_reply_bytes(&mut self) -> PtyBytes {
        std::mem::take(&mut self.replies)
    }

    // ----- 扱いの記録 -----

    /// 実行しなかったシーケンスの件数。
    pub fn unhandled(&self) -> &Unhandled {
        &self.unhandled
    }

    /// 件数を 0 に戻す。
    pub fn clear_unhandled(&mut self) {
        self.unhandled.clear();
    }

    /// 実行したものを含む、全部のシーケンスの記録を残すかを決める。
    ///
    /// 記録は [`Self::take_audit`] で取り出す。ためておける件数には上限があるので
    /// （[`crate::audit::MAX_AUDIT_RECORDS`]）、こまめに取り出すこと。上限を超えたぶんは捨てて、
    /// 捨てた数を [`Counters::audit_dropped`] に数える。速さを測るときは、切っておく。
    pub fn set_audit(&mut self, on: bool) {
        self.audit_on = on;
        if !on {
            self.audit = Vec::new();
        }
    }

    /// たまっている記録を取り出す。解釈した順に並ぶ。
    pub fn take_audit(&mut self) -> Vec<AuditRecord> {
        std::mem::take(&mut self.audit)
    }

    /// たまっている記録を、`out` の末尾へ移す。確保を繰り返さずに済む。
    pub fn drain_audit_into(&mut self, out: &mut Vec<AuditRecord>) {
        out.append(&mut self.audit);
    }

    pub fn style_count(&self) -> usize {
        self.styles.len()
    }

    /// 画面の行の並びが変わった回数。
    pub fn scroll_generation(&self) -> u64 {
        self.scrolled
    }

    /// 書式の表を詰め直して、セルの番号を振り直した回数。違えば、前に読んだセルとは比べられない。
    pub fn style_generation(&self) -> u64 {
        self.counters.style_compactions
    }

    /// 変更の印を消してから、履歴と表示行の境目で再描画が必要な移動があったか。
    /// 履歴へ送った行数とスクロール世代の変化も呼び出し側で照合する。
    pub fn changed_scroll(&self) -> bool {
        self.changed_scroll
    }

    /// 画面（セル、行の情報、スタイルの表）のために確保しているバイト数。
    pub fn screen_allocated_bytes(&self) -> usize {
        self.cells.capacity() * std::mem::size_of::<Cell>()
            + self.meta.capacity() * std::mem::size_of::<RowMeta>()
            + extras_bytes(&self.extras)
            + self.map.capacity() * std::mem::size_of::<u16>()
            + self.styles.allocated_bytes()
            + self.palette.allocated_bytes()
            + self.spare_extra.as_ref().map_or(0, |e| e.allocated_bytes())
            + self.off.as_ref().map_or(0, |o| o.allocated_bytes())
    }

    #[inline]
    fn slot(&self, row: usize) -> usize {
        let i = self.top + row;
        if i >= self.rows { i - self.rows } else { i }
    }

    /// 表示上の行の、物理的な番号。
    #[inline]
    pub(crate) fn phys(&self, row: usize) -> usize {
        usize::from(self.row_id(row))
    }

    /// 行番号の輪で先頭を指す位置。全画面スクロールでだけ進退し、部分スクロールでは動かない。
    /// 同じ大きさの同じ画面に限り、[Self::scroll_generation] の差と照合して使う。
    pub fn row_ring_origin(&self) -> u16 {
        self.top as u16
    }

    /// 表示行に対応する物理行の番号。スクロールで動いた行の追跡に使う。
    /// 画面の切り替えやリサイズをまたいで比較せず、内容の変更は別に確認する。
    #[inline]
    pub fn row_id(&self, row: usize) -> u16 {
        self.map[self.slot(row)]
    }

    /// 表示上の行のセル。
    pub fn row_cells(&self, row: usize) -> &[Cell] {
        let p = self.phys(row);
        &self.cells[p * self.cols..(p + 1) * self.cols]
    }

    /// 表示上の行の情報。
    pub fn row_meta(&self, row: usize) -> RowMeta {
        self.meta[self.phys(row)]
    }

    /// この行の結合文字の表。セルの描画に必要な間だけ借りる。
    pub fn row_extra(&self, row: usize) -> Option<&RowExtra> {
        self.extras[self.phys(row)].as_deref()
    }

    /// セルのスタイル。
    pub fn style_of(&self, cell: Cell) -> Style {
        self.styles.get(cell.style())
    }

    /// 画面のセルが番号で指す、スタイルの表。
    pub fn styles(&self) -> &StyleTable {
        &self.styles
    }

    /// セルの文字列。何も書かれていないセル、全角の右半分、詰め物は空文字列になる。
    pub fn cell_text(&self, row: usize, col: usize) -> String {
        let p = self.phys(row);
        let c = self.cells[p * self.cols + col];
        let mut s = String::new();
        if c.is_cluster() {
            if let Some(e) = &self.extras[p] {
                s.push_str(e.cluster(c.codepoint()));
            }
        } else if c.codepoint() != 0 {
            s.push(char::from_u32(c.codepoint()).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        s
    }

    /// 表示上の行の文字列。行末の何も書かれていないセルは含めない。
    pub fn row_text(&self, row: usize) -> String {
        let mut out = String::new();
        self.append_row_text(self.phys(row), &mut out, None);
        out
    }

    /// 描画側が行の印を直接調べた場合は、行番号の配列を作らずに印を消す。
    pub fn clear_dirty_rows(&mut self) {
        self.changed_scroll = false;
        for meta in &mut self.meta {
            meta.flags &= !row_flag::DIRTY;
        }
    }

    /// 1 行の印を付け直す。描画側が、表示中の内容と行の中身を比べたときに使う。
    pub fn set_row_dirty(&mut self, row: usize, dirty: bool) {
        let phys = self.phys(row);
        let flags = &mut self.meta[phys].flags;
        if dirty {
            *flags |= row_flag::DIRTY;
        } else {
            *flags &= !row_flag::DIRTY;
        }
    }

    /// 変更の印が付いた行の一覧を返し、印を消す。
    pub fn take_dirty_rows(&mut self) -> Vec<usize> {
        self.changed_scroll = false;
        let mut out = Vec::new();
        for r in 0..self.rows {
            let p = self.phys(r);
            if self.meta[p].is_dirty() {
                self.meta[p].flags &= !row_flag::DIRTY;
                out.push(r);
            }
        }
        out
    }

    // ----- スタイル -----

    /// `cur_style` から、書き込みに使う雛形と消去に使うセルを作り直す。
    #[inline(never)]
    pub(crate) fn sync_style(&mut self) {
        self.style_dirty = false;
        let slot = StyleCacheEntry::slot(&self.cur_style);
        let hit = self.style_cache[slot];
        if hit.style == self.cur_style {
            self.tmpl = hit.tmpl;
            self.erase_cell = hit.erase;
            return;
        }
        if self.styles.len() > self.style_limit {
            self.compact_styles();
        }
        let id = self.styles.intern(self.cur_style);
        self.tmpl = u64::from(id) << Cell::STYLE_SHIFT;
        self.erase_cell = if self.cur_style.bg == Color::DEFAULT {
            Cell::EMPTY
        } else {
            let bg = Style {
                bg: self.cur_style.bg,
                ..Style::default()
            };
            // 背景色だけの書式なら、直前に引いた番号を消去用のセルにも使える。
            let erase_id = if bg == self.cur_style {
                id
            } else {
                self.styles.intern(bg)
            };
            Cell::blank(erase_id)
        };
        self.style_cache[slot] = StyleCacheEntry {
            style: self.cur_style,
            tmpl: self.tmpl,
            erase: self.erase_cell,
        };
    }

    /// スタイルの表を、画面のセルが使っているものだけにする。
    ///
    /// 履歴はブロックごとに自分の表を持つので、画面の表は画面のセルだけを見ればよい。
    /// 処理量は画面の大きさに比例する。
    fn compact_styles(&mut self) {
        let live = self.live_styles();
        self.renumber_styles(&live);
        // 表の確保は大きいまま残っている。次に落ち着いたときに調べて返す。
        self.styles_seen.used = 0;
    }

    /// 画面のセルが使っているスタイルの番号に印を付ける。
    fn live_styles(&self) -> Vec<bool> {
        let cols = self.cols;
        let mut live = vec![false; self.styles.len()];
        // 表示していないほうの画面も、同じ表を指している。
        let mark = |cells: &[Cell], meta: &[RowMeta], live: &mut [bool]| {
            for (p, m) in meta.iter().enumerate() {
                let hw = usize::from(m.hw);
                for c in &cells[p * cols..p * cols + hw] {
                    live[c.style() as usize] = true;
                }
            }
        };
        mark(&self.cells, &self.meta, &mut live);
        if let Some(off) = &self.off {
            mark(&off.cells, &off.meta, &mut live);
        }
        live
    }

    fn renumber_styles(&mut self, live: &[bool]) {
        let cols = self.cols;
        let remap = self.styles.compact(live);
        let apply = |cells: &mut [Cell], meta: &[RowMeta]| {
            for (p, m) in meta.iter().enumerate() {
                let hw = usize::from(m.hw);
                for c in &mut cells[p * cols..p * cols + hw] {
                    let old = c.style();
                    if old != 0 {
                        *c = c.with_style(remap[old as usize]);
                    }
                }
            }
        };
        apply(&mut self.cells, &self.meta);
        if let Some(off) = &mut self.off {
            apply(&mut off.cells, &off.meta);
        }
        self.hist.invalidate_style_ids();
        // 番号を振り直したので、番号を覚えているものは全部捨てる。
        self.style_cache = [StyleCacheEntry::EMPTY; STYLE_CACHE];
        self.style_limit = (self.styles.len() * 2).max(STYLE_COMPACT_MIN);
        self.counters.style_compactions += 1;
    }

    // ----- 余分な確保 -----

    /// 画面のために、使っていないかもしれない確保を持っているか。すぐに分かることだけで判断する。
    pub fn holds_spare_memory(&self) -> bool {
        self.styles_may_shrink()
            || (self.off.is_some() && !self.alternate_screen())
            || self.holds_erased_images()
    }

    /// 書式の表が、詰め直せば減るかもしれないか。
    ///
    /// 登録した書式の半分以上が画面に残っている間は減らない。調べ直さずにそう言えるなら、偽を返す。
    fn styles_may_shrink(&self) -> bool {
        let seen = &self.styles_seen;
        let rows = usize::try_from(self.scrolled - seen.scrolled).unwrap_or(usize::MAX);
        let lost = rows.saturating_mul(self.cols).saturating_add(seen.lost);
        self.styles.allocated_bytes() > SPARE_STYLE_BYTES
            && seen.used.saturating_sub(lost) * 2 < self.styles.len()
    }

    /// 履歴と画面が使わなくなった確保を返す。出力が止まって落ち着いたときに呼ぶ。
    /// 処理量は画面の大きさに比例する。
    pub fn trim(&mut self) {
        self.hist.trim();
        self.discard_erased_images();
        self.spare_extra = None;
        if !self.alternate_screen() && self.off.take().is_some() {
            // 主画面の大きさを変えたときと同じく、代替画面の内容は残さない。
            self.styles_seen.used = 0;
        }
        if self.styles_may_shrink() {
            let live = self.live_styles();
            let used = live.iter().filter(|&&used| used).count();
            // 多くが画面に残っている間は、詰め直しても減らない。
            if used * 2 < live.len() {
                self.renumber_styles(&live);
                // 番号が変わったので、書き込みと消去に使う雛形も作り直す。
                self.sync_style();
            }
            self.styles.shrink();
            self.styles_seen = StylesSeen {
                used,
                scrolled: self.scrolled,
                lost: 0,
            };
        }
    }

    // ----- 文字の書き込み -----

    #[inline]
    pub(crate) fn wrote_right_edge(&mut self) {
        self.col = self.cols - 1;
        self.right_edge = if self.autowrap {
            RightEdge::Wrap
        } else {
            RightEdge::Overwrite
        };
    }

    /// 表示できる ASCII の連なりを、まとめて画面へ書く。
    ///
    /// 出力のほとんどが通る。呼び出し元（`feed`）がどれだけ大きくなっても、必ずその中に展開させる。
    /// 展開されるかどうかをコンパイラに任せると、関係のない所を変えただけで、速さが数 % 変わる。
    #[inline(always)]
    pub(crate) fn print_ascii(&mut self, mut s: &[u8]) {
        if let Some(slot) = self.charsets.single_shift {
            self.charsets.single_shift = None;
            self.print_single_shift(slot, s[0]);
            s = &s[1..];
        }
        if self.charsets.graphics() {
            self.print_dec_special(s);
        } else {
            self.write_narrow_run::<false>(s);
        }
    }

    // SS2・SS3 は先頭の 1 文字だけに適用し、残りは通常の一括書き込みに戻す。
    #[inline(never)]
    fn print_single_shift(&mut self, slot: Charset, b: u8) {
        if self.charsets.graphics_for(slot) {
            self.print_dec_special(&[b]);
        } else {
            self.write_narrow_run::<false>(&[b]);
        }
    }

    // 通常の ASCII の経路に変換表を使うループまで展開しない。
    #[inline(never)]
    fn print_dec_special(&mut self, s: &[u8]) {
        self.write_narrow_run::<true>(s);
    }

    /// 1 バイトが 1 セルになる区間を書く。文字集合の分岐はコンパイル時に決まる。
    #[inline(always)]
    fn write_narrow_run<const GRAPHICS: bool>(&mut self, mut s: &[u8]) {
        let decode = |b| {
            if GRAPHICS {
                dec_special_graphic(b)
            } else {
                char::from(b)
            }
        };
        // REP では、文字集合を変えた後も同じ文字を繰り返す。
        if let Some(&last) = s.last() {
            self.last_printed = Some(decode(last));
        }
        if self.style_dirty {
            self.sync_style();
        }
        let cols = self.cols;
        let tmpl = self.tmpl;
        while !s.is_empty() {
            if self.pending_wrap() {
                self.wrap_to_next_row();
            }
            let col = self.col;
            let n = s.len().min(cols - col);
            let end = col + n;
            let phys = self.cur_phys;
            // 1 セル文字は、この行に収まる分をまとめて挿入する。
            if self.insert_mode && end < cols && col < usize::from(self.meta[phys].hw) {
                self.shift_right(n, Cell::EMPTY);
            }
            let base = phys * cols;
            let meta = &mut self.meta[phys];
            if meta.flags & row_flag::HAS_WIDE != 0 {
                fix_wide(&mut self.cells[base..base + cols], meta, col, end);
            }
            let dst = &mut self.cells[base + col..base + end];
            if GRAPHICS {
                for (cell, &b) in dst.iter_mut().zip(&s[..n]) {
                    *cell = Cell(tmpl | u64::from(decode(b) as u32));
                }
                // 履歴へ送るときに、変換したセルを UTF-8 として取り出す。
                meta.flags |= row_flag::NON_ASCII;
            } else {
                bulk::write_ascii(dst, &s[..n], tmpl);
            }
            meta.hw = meta.hw.max(end as u16);
            meta.out_width = cols as u16;
            meta.flags |= row_flag::DIRTY;
            s = &s[n..];
            if end == cols {
                // 右端のセルを書いた。この行から次の行へ続いていたなら、そのつながりは切れる。
                // このまま続けて書けば、折り返すときに印がまた付く。右端のセルは、いま書いた
                // 文字なので、詰め物は残っていない。印を落とすだけでよい。
                debug_assert!(self.cells[base + cols - 1].kind() != WidthKind::WrapPad);
                meta.cut_wrap_written();
                self.wrote_right_edge();
                if !self.autowrap
                    && let Some(&last) = s.last()
                {
                    // 折り返さないモードでは、残りの文字は最終桁に重ねて書かれる。
                    self.cells[base + cols - 1] = Cell(tmpl | u64::from(decode(last) as u32));
                    s = &[];
                }
            } else {
                self.col = end;
            }
        }
    }

    /// ASCII 以外の 1 文字を書く。
    pub(crate) fn print_char(&mut self, c: char) {
        let w = usize::from(char_width(c));
        // U+0900 未満の幅のある文字は、既存の書記素を延ばすときだけ前のセルを見る。
        // 幅 0 の結合文字は下で処理する。VS16 はセル幅を変え得るのでここで調べる。
        if self.modes.graphemes
            && (w > 0 || c == '\u{fe0f}')
            && (c >= '\u{900}' || self.meta[self.cur_phys].flags & row_flag::HAS_EXTRA != 0)
            && self.extend_grapheme(c)
        {
            return;
        }
        if w == 0 {
            // C1 制御文字は捨てる。それ以外の幅 0 の文字は、直前のセルに結び付ける。
            if (c as u32) >= 0xA0 {
                self.attach_zero_width(c);
            }
            return;
        }
        // REP のために、最後に書いた文字を覚える。幅 0 の文字は、上で戻っているので入らない。
        self.last_printed = Some(c);
        if self.style_dirty {
            self.sync_style();
        }
        self.write_cell(c, w, 0, self.tmpl);
    }

    fn write_cell(&mut self, c: char, w: usize, mut occupied: usize, tmpl: u64) {
        if self.pending_wrap() {
            self.wrap_to_next_row();
        }
        let cols = self.cols;
        if w == 2 && self.col + 1 >= cols {
            if self.autowrap {
                // 全角文字が右端に入り切らない。最後の 1 セルを空けて、次の行へ送る。
                let phys = self.cur_phys;
                let base = phys * cols;
                let col = self.col;
                // 次の行へ進めるか。スクロール領域の外の最下行では、同じ行の先頭へ戻るだけになる。
                let moves = self.row == self.region_bot || self.row + 1 < self.rows;
                let meta = &mut self.meta[phys];
                if meta.flags & row_flag::HAS_WIDE != 0 {
                    fix_wide(&mut self.cells[base..base + cols], meta, col, cols);
                }
                // カーソルは右端のセルにある（`col + 1 == cols`）。そのセルは、すぐ下で、詰め物か
                // 空のセルに書き換える。前のつながりは、ここで切れる。
                debug_assert_eq!(col + 1, cols);
                meta.cut_wrap_written();
                meta.hw = cols as u16;
                meta.out_width = cols as u16;
                meta.flags |= row_flag::DIRTY;
                if moves {
                    // 詰め物を置く。次の行へ続く印は、すぐ下の `wrap_to_next_row` が付ける。
                    self.cells[base + col] = Cell(tmpl | Cell::WRAP_PAD);
                    meta.flags |= row_flag::WIDE_PAD | row_flag::HAS_WIDE;
                } else {
                    // 続く先の行が無い。詰め物は、次の行へ続く行にだけ置くので、空のセルにする。
                    self.cells[base + col] = Cell(tmpl & Cell::STYLE_MASK);
                }
                self.wrap_to_next_row();
                occupied = 0;
            } else {
                // 残りは 1 セル。折り返せないときは左隣にも右端にも書かない。
                return;
            }
        }
        let phys = self.cur_phys;
        let base = phys * cols;
        let col = self.col;
        let end = col + w;
        if self.insert_mode && end < cols && col + occupied < usize::from(self.meta[phys].hw) {
            // 書記素が 1 セルから 2 セルに広がるときは、増えた分だけずらす。
            self.shift_right(w - occupied, Cell::EMPTY);
        }
        let meta = &mut self.meta[phys];
        if meta.flags & row_flag::HAS_WIDE != 0 {
            fix_wide(&mut self.cells[base..base + cols], meta, col, end);
        }
        if w == 2 {
            self.cells[base + col] = Cell(tmpl | Cell::WIDE_LEFT | u64::from(c as u32));
            self.cells[base + col + 1] = Cell(tmpl | Cell::WIDE_RIGHT);
            meta.flags |= row_flag::HAS_WIDE;
        } else {
            self.cells[base + col] = Cell(tmpl | u64::from(c as u32));
        }
        meta.hw = meta.hw.max(end as u16);
        meta.out_width = cols as u16;
        meta.flags |= row_flag::DIRTY | row_flag::NON_ASCII;
        if end >= cols {
            // 右端のセルを書いた（全角文字の右半分が入った場合を含む）。詰め物は残っていない。
            debug_assert!(self.cells[base + cols - 1].kind() != WidthKind::WrapPad);
            meta.cut_wrap_written();
            self.wrote_right_edge();
        } else {
            self.col = end;
        }
    }

    pub(crate) fn preceding_cell(&self) -> Option<(usize, Cell)> {
        let cols = self.cols;
        let phys = self.cur_phys;
        let base = phys * cols;
        let mut col = if self.right_edge != RightEdge::Clear {
            self.col
        } else if self.col == 0 {
            // 行頭には、結び付ける相手がいない。
            return None;
        } else {
            self.col - 1
        };
        if self.cells[base + col].kind() == WidthKind::WideRight && col > 0 {
            col -= 1;
        }
        let cell = self.cells[base + col];
        if cell.is_unwritten() || cell.kind() == WidthKind::WrapPad {
            return None;
        }
        Some((col, cell))
    }

    // A double-width scalar can still be part of the preceding emoji. Check
    // before consuming pending_wrap, including when the bytes arrived separately.
    // 個別に書く普通の文字には、書記素を組み立てるスタック領域を持たせない。
    #[inline(never)]
    fn extend_grapheme(&mut self, c: char) -> bool {
        use unicode_width::UnicodeWidthStr;
        let Some((col, cell)) = self.preceding_cell() else {
            return false;
        };
        let mut base = [0u8; 4];
        let text = if cell.is_cluster() {
            let Some(extra) = &self.extras[self.cur_phys] else {
                return false;
            };
            extra.cluster(cell.codepoint())
        } else {
            // Two positive-width scalars usually start separate graphemes.
            if !matches!(c,'\u{1f1e6}'..='\u{1f1ff}'|'\u{1f3fb}'..='\u{1f3ff}'|'\u{fe0f}')
                && !crate::width::may_join(c)
            {
                return false;
            }
            char::from_u32(cell.codepoint())
                .unwrap_or(char::REPLACEMENT_CHARACTER)
                .encode_utf8(&mut base)
        };
        if text.is_empty()
            || text.len() > RowExtra::MAX_CLUSTER_BYTES
            || !clusters::continues_grapheme(text, c)
        {
            return false;
        }
        let len = text.len() + c.len_utf8();
        if len > RowExtra::MAX_CLUSTER_BYTES {
            return true;
        }
        // 右端で折り返せないときは、幅を変えずに元のセルへ付ける。
        if cell.kind() != WidthKind::WideLeft && (col + 1 < self.cols || self.autowrap) {
            let mut bytes = [0u8; RowExtra::MAX_CLUSTER_BYTES];
            let joined = clusters::join(&mut bytes, text, c);
            if clusters::regional(c) || joined.width() >= 2 {
                // VS16 and regional indicators can promote a narrow cell. Rewrite
                // using the normal wide-character path so the last column wraps too.
                let first = joined.chars().next().unwrap();
                self.right_edge = RightEdge::Clear;
                self.col = col;
                // 折り返しでスクロールする前に次の文字の書式を確定する。
                // 同期で番号が変わることがあるので、書き直すセルの書式はその後で読む。
                if self.style_dirty {
                    self.sync_style();
                }
                let tmpl = self.cells[self.cur_phys * self.cols + col].0 & Cell::STYLE_MASK;
                self.write_cell(first, 2, 1, tmpl);
                for ch in joined.chars().skip(1) {
                    self.attach_zero_width(ch);
                }
                return true;
            }
        }
        self.attach(col, cell, c);
        true
    }

    /// 幅 0 の文字を直前のセルに記録する。
    pub(crate) fn attach_zero_width(&mut self, c: char) {
        if let Some((col, cell)) = self.preceding_cell() {
            self.attach(col, cell, c);
        }
    }

    /// 結合文字や、結合した絵文字の続きを、カーソル行のセルに足す。
    pub(crate) fn attach(&mut self, col: usize, cell: Cell, c: char) {
        let cols = self.cols;
        let phys = self.cur_phys;
        let extra =
            self.extras[phys].get_or_insert_with(|| self.spare_extra.take().unwrap_or_default());
        if cell.is_cluster() {
            extra.append(cell.codepoint(), c);
        } else {
            let base = char::from_u32(cell.codepoint()).unwrap_or(char::REPLACEMENT_CHARACTER);
            let index = extra.push_pair(base, c);
            self.cells[phys * cols + col] = cell.with_cluster(index);
        }
        let crowded = extra.clusters().len() > 2 * cols;
        self.meta[phys].flags |= row_flag::DIRTY | row_flag::HAS_EXTRA | row_flag::NON_ASCII;
        if crowded {
            self.compact_row_clusters(phys);
        }
    }
    /// 行のクラスタの表から、どのセルも指していないものを取り除く。
    fn compact_row_clusters(&mut self, phys: usize) {
        let cols = self.cols;
        compact_clusters(
            &mut self.cells[phys * cols..(phys + 1) * cols],
            &mut self.meta[phys],
            &mut self.extras[phys],
        );
    }

    /// 右端で保留していた折り返しを実行する。いまの行にソフトラップの印を付け、次の行の先頭へ移る。
    ///
    /// 次の行へ進めないとき（スクロール領域の外の最下行）は、同じ行の先頭へ戻るだけで、印は付けない。
    #[inline]
    fn wrap_to_next_row(&mut self) {
        self.right_edge = RightEdge::Clear;
        self.col = 0;
        let bottom = self.row == self.region_bot;
        if !bottom && self.row + 1 == self.rows {
            return;
        }
        let before = self.link_to_next_row();
        if !bottom {
            self.row += 1;
            self.cur_phys = self.phys(self.row);
        } else if self.region_top == 0 && self.row + 1 == self.rows {
            self.scroll_one_full();
        } else {
            // いま付けた印は、スクロールの後も、動いた行に残す。
            self.scroll_region_up(1, true);
        }
        if self.hist_on {
            self.wrapped_to = (self.cur_phys, before);
        }
    }

    /// カーソルのある行を、次の行へ続ける。次の行の先頭までにある、同じ論理行のセル数を返す。
    ///
    /// 次の 1 行まで足すと論理行が長くなりすぎるなら、ここで区切る。履歴へ移るときに区切ると、
    /// 記録したコマンドや選択の範囲が、1 行ずれた所を指すようになる。代替画面の行は履歴へ移らない
    /// ので、数えない。
    fn link_to_next_row(&mut self) -> u32 {
        let phys = self.cur_phys;
        self.meta[phys].flags |= row_flag::WRAPPED;
        if !self.hist_on {
            return 0;
        }
        let cols = self.cols as u32;
        let (known, before) = self.wrapped_to;
        let mut cells = cols
            + if known == phys {
                before
            } else {
                self.cells_before(self.row)
            };
        if cells + cols > MAX_LINE_CELLS {
            // 覚えた数は、上の行とのつながりを切った後などに、大きすぎることがある。
            cells = self.cells_before(self.row + 1);
            if cells + cols > MAX_LINE_CELLS && !self.meta[phys].stays_joined() {
                self.meta[phys].flags |= row_flag::SPLIT;
                cells = 0;
            }
        }
        cells
    }

    /// 画面の `row` 行目より前にある、同じ論理行のセル数。履歴と同じように、全角文字が入り切らずに
    /// 空けた 1 セルは数えない。
    fn cells_before(&self, row: usize) -> u32 {
        let mut cells = 0;
        for r in (0..row).rev() {
            let meta = self.meta[self.phys(r)];
            if !meta.joins_next() {
                return cells;
            }
            cells += self.cols as u32 - u32::from(meta.has_wide_pad());
        }
        cells + self.open_cells_before_screen()
    }

    /// 画面の行 `row` と、その下の行のつながりを切る。行の並びが変わって、下の行が別の行に
    /// なるときに呼ぶ。
    fn cut_wrap_below(&mut self, row: usize) {
        let p = self.phys(row);
        let cols = self.cols;
        self.meta[p].cut_wrap(&mut self.cells[p * cols + cols - 1]);
    }

    /// 画面の行 `row` から、新しい論理行を始める。すぐ上の行が、`row` へ続かないようにする。
    ///
    /// 画面の先頭の行なら、履歴に、続きが画面に残っている行があるかもしれない。
    pub(crate) fn begin_line_at(&mut self, row: usize) {
        if row > 0 {
            self.cut_wrap_below(row - 1);
        } else if self.hist_on && self.hist.end_open_line() {
            // 画面の行の数え方が、先頭から 1 行ずれる。
            let top = self.phys(0);
            self.meta[top].flags |= row_flag::DIRTY;
        }
    }

    // ----- カーソルと制御文字 -----

    /// 1 行下へ。スクロール領域の下端なら、領域を 1 行スクロールする。
    ///
    /// 折り返しの保留は、解除する（xterm と同じ）。カーソルを上下に動かす操作は、行が変わらなかった
    /// ときも含めて、保留を解除する。行に付いた「次の行へ続く印」は、変えない。
    #[inline(always)]
    pub(crate) fn index_down(&mut self) {
        // 行頭への復帰（CR）の直後に呼ばれることが多い。同じ欄への書き込みが続くように、先頭に置く。
        self.right_edge = RightEdge::Clear;
        if self.row == self.region_bot {
            if self.region_top == 0 && self.row + 1 == self.rows {
                self.scroll_one_full();
            } else {
                self.scroll_up(1);
            }
        } else if self.row + 1 < self.rows {
            self.row += 1;
            self.cur_phys = self.phys(self.row);
        }
    }

    /// 1 行上へ。スクロール領域の上端なら、領域を逆向きに 1 行スクロールする。
    /// 折り返しの保留は、解除する。
    pub(crate) fn reverse_index(&mut self) {
        self.right_edge = RightEdge::Clear;
        if self.row == self.region_top {
            self.scroll_down(1);
        } else if self.row > 0 {
            self.note_command_row(self.row - 1);
            self.row -= 1;
            self.cur_phys = self.phys(self.row);
        }
    }

    /// LF、VT、FF。1 行下へ移る。改行モード（LNM）が有効なら、行頭へも戻る。
    ///
    /// 折り返しの保留は、[`Self::index_down`] が解除する。右端まで書いてから LF だけを受けた
    /// ときは、次の文字は、下の行の右端のセルに入る（もう一度折り返すことはしない）。
    #[inline(always)]
    pub(crate) fn linefeed(&mut self) {
        self.index_down();
        if self.newline_mode {
            self.col = 0;
        }
    }

    #[inline(always)]
    pub(crate) fn carriage_return(&mut self) {
        self.col = 0;
        self.right_edge = RightEdge::Clear;
    }

    pub(crate) fn set_tab_stop(&mut self, enabled: bool) {
        self.tabs.set(self.col, enabled);
    }

    pub(crate) fn clear_tab_stops(&mut self) {
        self.tabs.clear();
    }

    pub(crate) fn reset_tab_stops(&mut self) {
        self.tabs = tabs::TabStops::default();
    }

    /// CUP・HVP・VPA の行番号だけを物理位置に直す。相対移動や復元には加算しない。
    pub(crate) fn cursor_address(&mut self, row: usize, col: usize) {
        let row = if self.modes.origin {
            (self.region_top + row).min(self.region_bot)
        } else {
            row
        };
        self.cursor_to(row, col);
    }

    pub(crate) fn cursor_to(&mut self, row: usize, col: usize) {
        if row < self.row {
            self.note_command_row(row);
        }
        self.row = row.min(self.rows - 1);
        self.col = col.min(self.cols - 1);
        self.cur_phys = self.phys(self.row);
        self.right_edge = RightEdge::Clear;
    }

    pub(crate) fn cursor_up(&mut self, n: usize) {
        let limit = if self.row >= self.region_top {
            self.region_top
        } else {
            0
        };
        self.cursor_to(self.row.saturating_sub(n).max(limit), self.col);
    }

    pub(crate) fn cursor_down(&mut self, n: usize) {
        let limit = if self.row <= self.region_bot {
            self.region_bot
        } else {
            self.rows - 1
        };
        self.cursor_to(self.row.saturating_add(n).min(limit), self.col);
    }

    pub(crate) fn cursor_right(&mut self, n: usize) {
        self.cursor_to(self.row, self.col.saturating_add(n));
    }

    /// BS と CUB はセル単位で左へ動く。逆折り返しは自動折り返しと併用したときだけ有効。
    pub(crate) fn cursor_left(&mut self, mut n: usize) {
        let pending = self.pending_wrap();
        self.right_edge = RightEdge::Clear;
        if self.screen.0 & ScreenState::REVERSE_WRAP == 0 || !self.autowrap {
            self.col = self.col.saturating_sub(n);
            return;
        }
        // 右端の次の位置から、まず右端へ戻る。
        n = n.saturating_sub(usize::from(pending));
        while n > self.col && self.row > self.region_top {
            let prev = self.phys(self.row - 1);
            let meta = self.meta[prev];
            if !meta.continues() {
                break;
            }
            n -= self.col + 1;
            self.row -= 1;
            self.cur_phys = prev;
            // 幅を変えて、行の途中に区切りが来た行は、区切りの手前へ戻る。
            self.col = if meta.is_wrapped() {
                self.cols - 1
            } else {
                usize::from(meta.hw).clamp(1, self.cols) - 1
            };
        }
        self.note_command_row(self.row);
        self.col = self.col.saturating_sub(n);
    }

    /// 次のタブ位置へ進む（HT、CHT）。右端の折り返し待ちは維持する。
    #[inline]
    pub(crate) fn tab_forward(&mut self, n: usize) {
        self.col = self.tabs.forward(self.col, self.cols - 1, n);
    }

    /// 前のタブ位置へ、`n` 回戻る（CBT）。
    pub(crate) fn tab_backward(&mut self, n: usize) {
        self.col = self.tabs.backward(self.col, n);
        self.right_edge = RightEdge::Clear;
    }

    /// カーソルを保存する。保存先は、主画面と代替画面で別になっている。
    pub(crate) fn save_cursor(&mut self) {
        let saved = SavedCursor {
            row: self.row,
            col: self.col,
            origin: self.modes.origin,
            pending_wrap: self.pending_wrap(),
            style: self.cur_style,
            charsets: self.charsets,
        };
        if self.alternate_screen() {
            self.saved_alt = saved;
        } else {
            self.saved = saved;
        }
    }

    /// カーソルを復元する（DECRC）。位置は、いまの画面の大きさに収める。
    ///
    /// 折り返しの保留は、保存したときに保留していて、復元した位置がいまの画面の右端にあり、自動
    /// 折り返しが有効なときにだけ戻す。保存した後に画面を広げた場合は、復元した位置が行の途中に
    /// なる。そこで保留を戻すと、行の途中で折り返してしまう。
    pub(crate) fn restore_cursor(&mut self) {
        let s = if self.alternate_screen() {
            self.saved_alt
        } else {
            self.saved
        };
        self.modes.origin = s.origin;
        // 保存位置は物理座標。保存後に領域が狭くなっていれば、現在の上下端に収める。
        let row = if s.origin {
            s.row.clamp(self.region_top, self.region_bot)
        } else {
            s.row
        };
        self.cursor_to(row, s.col);
        self.charsets = s.charsets;
        self.right_edge =
            RightEdge::from_pending(s.pending_wrap && self.autowrap && self.col + 1 == self.cols);
        // DECRC restores graphic rendition, not the OSC 8 scope.
        self.cur_style = Style {
            link: self.cur_style.link,
            ..s.style
        };
        self.style_dirty = true;
    }

    // ----- 代替画面 -----

    /// 表示している画面と、していない画面を入れ替える。カーソルは動かさない。
    fn swap_screens(&mut self) {
        self.set_link(0);
        let (cols, rows) = (self.cols, self.rows);
        let off = self
            .off
            .get_or_insert_with(|| Box::new(OffScreen::blank(cols, rows)));
        std::mem::swap(&mut self.cells, &mut off.cells);
        std::mem::swap(&mut self.meta, &mut off.meta);
        std::mem::swap(&mut self.extras, &mut off.extras);
        std::mem::swap(&mut self.map, &mut off.map);
        std::mem::swap(&mut self.top, &mut off.top);
        self.cur_phys = self.phys(self.row);
        for m in &mut self.meta {
            m.flags |= row_flag::DIRTY;
        }
        self.scrolled += 1;
    }

    /// 代替画面へ切り替える。すでに代替画面なら、何もしない。
    ///
    /// 切り替えたときは、折り返しの保留を解除する。保留は、書いた行の右端にいることを表す。
    /// 切り替えた先の画面の行とは、関係が無い。
    pub(crate) fn enter_alt_screen(&mut self) {
        if !self.alternate_screen() {
            self.mouse.mark_changed();
            let cursor = self.cursor_position();
            self.swap_screens();
            self.off.as_mut().unwrap().primary_cursor = cursor;
            self.screen.0 |= ScreenState::ALT_ACTIVE;
            self.right_edge = RightEdge::Clear;
            // 代替画面の行は、履歴へ送らない。
            self.hist_on = false;
        }
    }

    /// 主画面へ戻る。すでに主画面なら、何もしない。切り替えたときは、折り返しの保留を解除する。
    pub(crate) fn leave_alt_screen(&mut self) {
        if self.alternate_screen() {
            self.mouse.mark_changed();
            self.swap_screens();
            self.screen.0 &= !ScreenState::ALT_ACTIVE;
            self.right_edge = RightEdge::Clear;
            self.hist_on = self.hist.enabled();
        }
    }

    /// スクロール領域を決める（DECSTBM）。引数は 1 始まりで、両端を含む。返り値は、決めたか。
    ///
    /// 下端は、画面の行数に収める。上端が下端より上にあるときだけ、領域を変えて、カーソルを
    /// 左上へ移す。上下が逆か同じになる指定は、何もしない。いまの領域もカーソルも変えない
    /// （xterm と同じ）。全画面に戻してしまうと、アプリが決めた領域が、誤った指定 1 つで失われる。
    pub(crate) fn set_scroll_region(&mut self, top: usize, bottom: usize) -> bool {
        let bottom = bottom.min(self.rows);
        if top < 1 || top >= bottom {
            return false;
        }
        self.region_top = top - 1;
        self.region_bot = bottom - 1;
        self.cursor_address(0, 0);
        true
    }

    /// DECSTR。現在位置と画面の内容を保ったまま、以後の印字と入力の設定を戻す。
    pub(crate) fn soft_reset(&mut self) {
        self.cancel_notification_transfer();
        self.insert_mode = false;
        self.autowrap = true;
        self.screen.0 &= !ScreenState::REVERSE_WRAP;
        // DECSTBM や DECOM の通常の切り替えはカーソルを動かす。
        self.region_top = 0;
        self.region_bot = self.rows - 1;
        self.modes = Modes {
            cursor_shape: CursorShape::default(),
            cursor_blink: None,
            blink_requested: false,
            origin: false,
            cursor_visible: true,
            app_cursor_keys: false,
            app_keypad: false,
            ..self.modes
        };
        self.right_edge = RightEdge::Clear;
        self.charsets = Charsets::default();
        self.cur_style = Style {
            link: self.cur_style.link,
            ..Style::default()
        };
        self.style_dirty = true;
        // 1049 で退避した主画面のカーソルは代替画面からは変更しない。
        if self.alternate_screen() {
            self.saved_alt = SavedCursor::default();
        } else {
            self.saved = SavedCursor::default();
        }
    }

    /// 端末を初期状態に戻す（RIS）。主画面へ戻り、画面と履歴を消し、モードを初期値にする。
    ///
    /// 履歴も消すのは、xterm、alacritty_terminal、libghostty-vt に合わせたものである。
    pub(crate) fn full_reset(&mut self) {
        self.pext.saved_modes = 0;
        self.commands = Default::default();
        self.pext.notifications = None;
        self.pext.programs = None;
        self.pext.program_seen = false;
        self.pext.progress = None;
        self.clear_directory_report();
        self.clear_title();
        self.palette.reset();
        self.leave_alt_screen();
        self.off = None;
        self.styles_seen.used = 0;
        self.hist.end_open_line();
        self.hist.clear();
        self.graphics = None;
        self.hyperlinks = None;
        self.cur_style = Style::default();
        self.sync_style();
        for p in 0..self.rows {
            self.reset_row(p);
        }
        self.spare_extra = None;
        self.autowrap = true;
        self.insert_mode = false;
        self.newline_mode = false;
        self.region_top = 0;
        self.region_bot = self.rows - 1;
        self.saved = SavedCursor::default();
        self.saved_alt = SavedCursor::default();
        self.charsets = Charsets::default();
        self.reset_tab_stops();
        self.screen = ScreenState::default();
        self.modes = Modes::default();
        self.size_reports = SizeReports::Off;
        self.keyboard_stack = [0; 2];
        self.modify_other_keys = 0;
        self.mouse.mark_changed();
        self.mouse.tracking = MouseTracking::Off;
        self.mouse.encoding = MouseEncoding::Legacy;
        // 直前に書いた文字も忘れる。初期化の後の REP は、何も書かない。
        self.last_printed = None;
        self.cursor_to(0, 0);
        self.scrolled += 1;
    }

    // ----- スクロール -----

    /// 画面の全体を 1 行スクロールする。最もよく通る経路なので、単独の小さな処理にしてある。
    ///
    /// カーソルが最下行にあり、スクロール領域が画面の全体であること。
    #[inline(always)]
    fn scroll_one_full(&mut self) {
        if self.style_dirty {
            self.sync_style();
        }
        let cols = self.cols;
        let p = usize::from(self.map[self.top]);
        if self.hist_on {
            self.changed_scroll |= self.meta[p].flags & (row_flag::DIRTY | row_flag::LINK) != 0;
            let extra = if self.meta[p].flags & row_flag::HAS_EXTRA != 0 {
                self.extras[p].as_deref()
            } else {
                None
            };
            self.hist.push_row(
                &self.cells[p * cols..(p + 1) * cols],
                self.meta[p],
                extra,
                &self.styles,
            );
        }
        self.reset_row(p);
        // 輪の先頭を 1 つ進める。いま空けた行が、最下行になる。
        self.top += 1;
        if self.top == self.rows {
            self.top = 0;
        }
        self.cur_phys = p;
        self.scrolled += 1;
    }

    /// スクロール領域を上へ `n` 行スクロールする。領域が画面の上端から始まるなら、出た行を履歴へ送る。
    pub(crate) fn scroll_up(&mut self, n: usize) {
        self.scroll_region_up(n, false);
    }

    /// [`Self::scroll_up`] の本体。`wrapping` は、折り返しの実行に伴うスクロールのときに真にする。
    ///
    /// 領域の中の行は、一緒に動く。動かない行との境目では、行どうしのつながりが切れるので、
    /// 次の行へ続く印を消す。
    ///
    /// - 領域のすぐ上の行。続きだった行（領域の先頭の行）は、領域から出ていく
    /// - 領域の下端の行。続きだった行（領域のすぐ下の行）は、動かない。ただし、折り返しの実行に
    ///   伴うスクロールでは、下端の行の印はいま付けたもので、続きはこれから書く。消さない
    ///
    /// 画面の全体のスクロールには、境目が無い。上端から出た行は履歴へ移り、画面の先頭の行と
    /// 並んだままである。
    fn scroll_region_up(&mut self, n: usize, wrapping: bool) {
        if self.style_dirty {
            self.sync_style();
        }
        let (top, bot) = (self.region_top, self.region_bot);
        let n = n.min(bot - top + 1);
        if n == 0 {
            return;
        }
        let cols = self.cols;
        let full = top == 0 && bot == self.rows - 1;
        if !full {
            self.changed_scroll = true;
            if top > 0 {
                self.cut_wrap_below(top - 1);
            }
            if !wrapping && bot + 1 < self.rows {
                self.cut_wrap_below(bot);
            }
        }
        // 行番号を並べ替える前に、上端から出る行を順に履歴へ送る。
        for row in top..top + n {
            let p = self.phys(row);
            if top == 0 && self.hist_on {
                self.changed_scroll |= self.meta[p].flags & (row_flag::DIRTY | row_flag::LINK) != 0;
                self.hist.push_row(
                    &self.cells[p * cols..(p + 1) * cols],
                    self.meta[p],
                    self.extras[p].as_deref(),
                    &self.styles,
                );
            }
            self.reset_row(p);
        }
        self.rotate_region_left(n);
        self.cur_phys = self.phys(self.row);
        self.scrolled += n as u64;
    }

    /// スクロール領域を下へ `n` 行スクロールする。下端から出た行は捨てる。
    ///
    /// 動かない行や、捨てた行との境目では、行どうしのつながりが切れるので、次の行へ続く印を消す。
    ///
    /// - 領域のすぐ上の行。続きだった行（領域の先頭の行）は、下へ動く。領域が画面の上端から
    ///   始まるなら、履歴の最後の行が、これに当たる
    /// - 動いた後に領域の下端に来る行。続きだった行は、下端から出て捨てられる
    pub(crate) fn scroll_down(&mut self, n: usize) {
        if self.style_dirty {
            self.sync_style();
        }
        let (top, bot) = (self.region_top, self.region_bot);
        let n = n.min(bot - top + 1);
        if n == 0 {
            return;
        }
        self.begin_line_at(top);
        if n <= bot - top {
            self.cut_wrap_below(bot - n);
        }
        for row in (bot + 1 - n..=bot).rev() {
            self.reset_row(self.phys(row));
        }
        self.rotate_region_left(bot + 1 - top - n);
        self.cur_phys = self.phys(self.row);
        self.scrolled += n as u64;
    }

    /// スクロール領域の行番号だけを左へ n 個回す。全画面なら輪の先頭を動かすだけで済む。
    fn rotate_region_left(&mut self, n: usize) {
        let top = self.region_top;
        let len = self.region_bot + 1 - top;
        if n == 0 || n == len {
            return;
        }
        if len == self.rows {
            self.top = self.slot(n);
            return;
        }
        let start = self.slot(top);
        if start + len <= self.rows {
            self.map[start..start + len].rotate_left(n);
            return;
        }

        // 輪の末尾をまたぐ場合も、領域の外には触れない。移動先の番号を次に運び、
        // 出発点に戻ったら隣から始める。各番号を 1 回だけ書き換える。
        let mut moved = 0;
        let mut first = 0;
        while moved < len {
            let mut row = first;
            let mut id = self.row_id(top + first);
            loop {
                row = if row < n { row + len - n } else { row - n };
                let slot = self.slot(top + row);
                std::mem::swap(&mut id, &mut self.map[slot]);
                moved += 1;
                if row == first {
                    break;
                }
            }
            first += 1;
        }
    }

    /// 物理的な 1 行を、何も書かれていない状態に戻す。
    ///
    /// 書かれた範囲（`hw` まで）だけを消すので、短い行のスクロールは短い時間で済む。
    #[inline]
    fn reset_row(&mut self, phys: usize) {
        let cols = self.cols;
        let base = phys * cols;
        if self.meta[phys].flags & row_flag::HAS_EXTRA != 0 {
            self.drop_row_extra(phys);
        }
        let meta = &mut self.meta[phys];
        if self.erase_cell == Cell::EMPTY {
            let hw = usize::from(meta.hw);
            if hw <= SHORT_ROW && cols >= SHORT_ROW {
                // 短い行は、決まった長さを消す。長さが決まっていると、関数を呼ばずに済む。
                // `hw` より右はもともと空なので、余分に消しても結果は変わらない。
                self.cells[base..base + SHORT_ROW].fill(Cell::EMPTY);
            } else {
                self.cells[base..base + hw].fill(Cell::EMPTY);
            }
            *meta = RowMeta {
                hw: 0,
                out_width: 0,
                flags: row_flag::DIRTY,
            };
        } else {
            // 背景色つきの消去。行の全体をその色で埋める。
            self.cells[base..base + cols].fill(self.erase_cell);
            *meta = RowMeta {
                hw: cols as u16,
                out_width: 0,
                flags: row_flag::DIRTY,
            };
        }
    }

    /// 行のクラスタの表を捨てる。めったに通らないので、よく通る経路から切り離してある。
    #[cold]
    #[inline(never)]
    fn drop_row_extra(&mut self, phys: usize) {
        // 結合文字の多い出力では、消す行と書く行が交互に来る。小さな表を 1 つだけ残して使い回す。
        const SPARE_BYTES: usize = 768;
        if let Some(mut extra) = self.extras[phys].take()
            && extra.allocated_bytes() <= SPARE_BYTES
        {
            extra.truncate(0);
            self.spare_extra = Some(extra);
        }
    }

    // ----- 消去 -----

    /// 物理的な行の `[from, to)` を消去する。
    ///
    /// 書かれた範囲の外を既定の背景で消しても、セルは変わらない。その行には、変更の印を新しく
    /// 付けない。行末までの消去で次の行とのつながりが切れるときは、下の行が別の論理行になるので、
    /// セルが同じでも付ける。
    fn erase_range(&mut self, phys: usize, from: usize, to: usize) {
        if self.style_dirty {
            self.sync_style();
        }
        let cols = self.cols;
        let to = to.min(cols);
        if from >= to {
            return;
        }
        let meta = self.meta[phys];
        let written = usize::from(meta.hw);
        let changed =
            self.erase_cell != Cell::EMPTY || from < written || (to == cols && meta.continues());
        let dirty = if changed {
            row_flag::DIRTY
        } else {
            meta.flags & row_flag::DIRTY
        };
        self.styles_seen.lost += to.min(written).saturating_sub(from);
        if from == 0 && to == cols {
            self.reset_row(phys);
            self.meta[phys].flags = dirty;
            return;
        }
        let base = phys * cols;
        let meta = &mut self.meta[phys];
        if meta.flags & row_flag::HAS_WIDE != 0 {
            fix_wide(&mut self.cells[base..base + cols], meta, from, to);
        }
        let hw = usize::from(meta.hw);
        if self.erase_cell == Cell::EMPTY {
            // `hw` より右は、もともと空である。
            if from < hw {
                self.cells[base + from..base + to.min(hw)].fill(Cell::EMPTY);
                // 行の途中に区切りがある行では、消した所も区切りまでの中身として残す。
                if to >= hw && !meta.is_split() {
                    meta.hw = from as u16;
                }
            }
        } else {
            self.cells[base + from..base + to].fill(self.erase_cell);
            meta.hw = meta.hw.max(to as u16);
        }
        meta.flags |= dirty;
        if to == cols {
            // 行末まで消した。右端のセルの中身が変わったので、次の行へ続く印も消す。
            meta.cut_wrap(&mut self.cells[base + cols - 1]);
        }
    }

    fn is_protected(&self, cell: Cell) -> bool {
        !cell.is_unwritten() && self.style_of(cell).attrs & attr::PROTECTED != 0
    }

    /// DECSEL / DECSED。通常の消去経路には保護の判定を入れない。
    pub(crate) fn selective_erase(&mut self, mode: u16, display: bool) {
        self.right_edge = RightEdge::Clear;
        if self.style_dirty {
            self.sync_style();
        }
        let mut whole = display
            && match mode {
                0 => self.cursor() == (0, 0),
                1 => self.cursor() == (self.rows - 1, self.cols - 1),
                _ => true,
            };
        // 実行中のコマンドを消す場合だけ、文字を控える前に保護の有無を確かめる。
        let restart = whole
            && self.commands().back().is_some_and(|b| b.end.is_none())
            && !self.cells.iter().any(|&cell| self.is_protected(cell))
            && self.keep_command(0);
        let first = if display && mode != 0 { 0 } else { self.row };
        let last = if display && mode != 1 {
            self.rows - 1
        } else {
            self.row
        };
        for r in first..=last {
            let phys = self.phys(r);
            let base = phys * self.cols;
            let mut start = if r == self.row && mode == 0 {
                self.col
            } else {
                0
            };
            let mut end = if r == self.row && mode == 1 {
                self.col + 1
            } else {
                self.cols
            };
            // 全角の片側だけが範囲に入った場合も、背景色を含めて左右を一緒に扱う。
            if start > 0 && self.cells[base + start].kind() == WidthKind::WideRight {
                start -= 1;
            }
            if end < self.cols && self.cells[base + end].kind() == WidthKind::WideRight {
                end += 1;
            }
            // 連続した未保護部分だけを消す。空白も背景色が変わる場合は描き直す。
            let mut run_start = start;
            let mut changed = false;
            for col in start..end {
                let cell = self.cells[base + col];
                if self.is_protected(cell) {
                    whole = false;
                    if changed {
                        self.erase_range(phys, run_start, col);
                        changed = false;
                    }
                    run_start = col + 1;
                } else {
                    changed |= cell != self.erase_cell;
                }
            }
            // 空の行にも折り返しの印が残り得る。右端が保護されていれば消さない。
            if changed || (run_start < end && end == self.cols && self.meta[phys].continues()) {
                self.erase_range(phys, run_start, end);
            }
        }
        if whole {
            self.finish_screen_erase(restart);
        }
    }

    fn finish_screen_erase(&mut self, restart: bool) {
        self.begin_line_at(0);
        if restart {
            self.restart_output(0);
        }
        self.rows_erased(0, true);
    }

    /// EL。0: カーソルから行末、1: 行頭からカーソル、2: 行の全体。
    ///
    /// 行と画面の消去（EL、ED、ECH）は、折り返しの保留を解除する（xterm と同じ）。消去の後に
    /// 書く文字は、カーソルのあるセルに入る。
    pub(crate) fn erase_line(&mut self, mode: u16) {
        let phys = self.cur_phys;
        match mode {
            0 => self.erase_range(phys, self.col, self.cols),
            1 => self.erase_range(phys, 0, self.col + 1),
            2 => self.erase_range(phys, 0, self.cols),
            _ => return,
        }
        self.right_edge = RightEdge::Clear;
    }

    fn last_content_row(&self) -> Option<usize> {
        (0..self.rows).rfind(|&row| {
            let meta = self.row_meta(row);
            meta.continues() || row_take_len(self.row_cells(row), &meta) > 0
        })
    }

    /// アプリが設定したスクロール領域にかかわらず、画面全体を一度に動かす。
    fn scroll_screen_up(&mut self, n: usize) {
        let region = self.scroll_region();
        (self.region_top, self.region_bot) = (0, self.rows - 1);
        self.scroll_up(n);
        (self.region_top, self.region_bot) = region;
    }

    /// 画面の先頭から最後に文字のある行までを履歴へ送り、末尾の空行は画面に残す。
    pub(crate) fn scroll_clear(&mut self) {
        if let Some(last) = self.last_content_row() {
            let n = last + 1;
            self.scroll_screen_up(n);
            if self.row < n {
                self.cursor_to(0, 0);
            } else {
                self.cursor_to(self.row - n, self.col);
            }
        }
        // 折り返し先が空でも、次の出力を履歴の末尾につなげない。
        self.begin_line_at(0);
        self.right_edge = RightEdge::Clear;
    }

    /// ED。0: カーソルから画面の終わり、1: 画面の先頭からカーソル、2: 画面の全体、3: 履歴。
    ///
    /// 画面を消すもの（0〜2）は、折り返しの保留を解除する。履歴だけを消すもの（3）は、画面にも
    /// カーソルにも触らない。画面の全体を消したら、履歴の行の続きも無くなる。
    pub(crate) fn erase_display(&mut self, mode: u16) {
        match mode {
            0 => {
                let restart = self.col == 0 && self.keep_command(self.row);
                self.erase_range(self.cur_phys, self.col, self.cols);
                for r in self.row + 1..self.rows {
                    self.erase_range(self.phys(r), 0, self.cols);
                }
                if restart {
                    self.restart_output(self.row);
                }
                if self.col == 0 {
                    if self.row == 0 {
                        self.begin_line_at(0);
                    }
                    self.rows_erased(self.row, false);
                }
            }
            1 if self.cursor() != (self.rows - 1, self.cols - 1) => {
                for r in 0..self.row {
                    self.erase_range(self.phys(r), 0, self.cols);
                }
                self.erase_range(self.cur_phys, 0, self.col + 1);
            }
            1 | 2 => {
                // プロンプトの下に別の出力があれば通常の消去。ED はカーソルを動かさない。
                if mode == 2
                    && !self.alternate_screen()
                    && let Some(line) = self.commands.prompt_line()
                    && let Some(last) = self.last_content_row()
                    && self.text_pos_of(last, 0).line == line
                {
                    self.scroll_screen_up(last + 1);
                }
                let restart = self.keep_command(0);
                for r in 0..self.rows {
                    self.erase_range(self.phys(r), 0, self.cols);
                }
                self.finish_screen_erase(restart);
            }
            3 => {
                // 代替画面には履歴がない。保持中の主画面の履歴には触れない。
                if !self.alternate_screen() {
                    self.hist.clear();
                    self.commands.history_cleared = true;
                    self.history_erased();
                }
                return;
            }
            _ => return,
        }
        self.right_edge = RightEdge::Clear;
    }

    /// ECH。カーソルから `n` セルを消去する。折り返しの保留は、解除する。
    pub(crate) fn erase_chars(&mut self, n: usize) {
        self.erase_range(self.cur_phys, self.col, self.col.saturating_add(n));
        self.right_edge = RightEdge::Clear;
    }

    // ----- 挿入と削除 -----

    /// IL。カーソルのある行に、空の行を `n` 行入れる。下の行は下へずれ、スクロール領域の下端から
    /// 出たぶんは捨てる。カーソルがスクロール領域の外にあれば、何もしない。
    pub(crate) fn insert_lines(&mut self, n: usize) {
        if self.row < self.region_top || self.row > self.region_bot {
            return;
        }
        let top = self.region_top;
        self.region_top = self.row;
        self.scroll_down(n);
        self.region_top = top;
        self.col = 0;
        self.right_edge = RightEdge::Clear;
    }

    /// DL。カーソルのある行から `n` 行を消す。下の行は上へ詰まり、スクロール領域の下端に空の行が入る。
    ///
    /// カーソルが画面の先頭の行にあるときは、スクロールと同じ扱いになり、消した行は履歴へ移る。
    pub(crate) fn delete_lines(&mut self, n: usize) {
        if self.row < self.region_top || self.row > self.region_bot {
            return;
        }
        let top = self.region_top;
        self.region_top = self.row;
        self.scroll_up(n);
        self.region_top = top;
        self.col = 0;
        self.right_edge = RightEdge::Clear;
    }

    /// ICH。カーソルの位置に、空のセルを `n` 個入れる。右のセルは右へずれ、右端から出たぶんは捨てる。
    pub(crate) fn insert_chars(&mut self, n: usize) {
        if self.style_dirty {
            self.sync_style();
        }
        self.shift_right(n, self.erase_cell);
    }

    /// ICH では背景色付きの空欄を挿入し、IRM では印字対象の領域を空ける。
    fn shift_right(&mut self, n: usize, erase: Cell) {
        let cols = self.cols;
        let col = self.col;
        let n = n.min(cols - col);
        let phys = self.cur_phys;
        let base = phys * cols;
        let meta = &mut self.meta[phys];
        let hw = usize::from(meta.hw);
        self.right_edge = RightEdge::Clear;
        if col >= hw && erase == Cell::EMPTY {
            // カーソルより右には何も無い。
            return;
        }
        self.styles_seen.lost += n;
        let row = &mut self.cells[base..base + cols];
        if meta.flags & row_flag::HAS_WIDE != 0 {
            // カーソルが全角文字の右半分にあれば、その文字は 2 つに割れる。両方を空にする。
            fix_wide(row, meta, col, col);
        }
        // hw より右の空セルは動かさない。背景色を付けて空欄に挿入する場合もある。
        if col < hw {
            row.copy_within(col..hw.min(cols - n), col + n);
        }
        row[col..col + n].fill(erase);
        // 右端で、全角文字の左半分だけが残ることがある。
        let last = row[cols - 1];
        if last.kind() == WidthKind::WideLeft {
            row[cols - 1] = Cell::blank(last.style());
        }
        // 右端のセルには、左にあったセルが入った。右端にあった詰め物は、押し出されて無くなった。
        // 次の行とのつながりは切れる。
        meta.cut_wrap(&mut row[cols - 1]);
        meta.flags |= row_flag::DIRTY;
        let mut new_hw = if hw > col { (hw + n).min(cols) } else { hw };
        if erase != Cell::EMPTY {
            new_hw = new_hw.max(col + n);
        }
        meta.hw = new_hw as u16;
    }

    /// DCH。カーソルの位置から、セルを `n` 個消す。右のセルは左へ詰まり、右端に空のセルが入る。
    pub(crate) fn delete_chars(&mut self, n: usize) {
        if self.style_dirty {
            self.sync_style();
        }
        let cols = self.cols;
        let col = self.col;
        let n = n.min(cols - col);
        let phys = self.cur_phys;
        let base = phys * cols;
        let erase = self.erase_cell;
        let meta = &mut self.meta[phys];
        let hw = usize::from(meta.hw);
        self.right_edge = RightEdge::Clear;
        if col >= hw && erase == Cell::EMPTY {
            // カーソルより右には何も無い。右端のセルも変わらない。
            return;
        }
        self.styles_seen.lost += n;
        let row = &mut self.cells[base..base + cols];
        // 右端に空のセルが入るので、次の行とのつながりは切れる。右端の詰め物は、左へずれる前に、
        // 空のセルに戻す。
        meta.cut_wrap(&mut row[cols - 1]);
        if meta.flags & row_flag::HAS_WIDE != 0 {
            // 消す範囲の両端で割れる全角文字の、残る半分を空にする。
            fix_wide(row, meta, col, col + n);
        }
        row.copy_within(col + n..cols, col);
        row[cols - n..].fill(erase);
        meta.flags |= row_flag::DIRTY;
        meta.hw = if erase != Cell::EMPTY {
            cols as u16
        } else {
            hw.saturating_sub(n).max(col) as u16
        };
    }

    /// REP。直前に書いた文字を、`n` 回繰り返して書く。
    ///
    /// 直前の文字は、文字を書く経路が覚えている（[`Self::last_printed`]）。画面のセルからは読まない。
    /// カーソルを動かしても、画面を消しても、覚えている文字は変わらない（xterm、alacritty_terminal、
    /// libghostty-vt と同じ）。まだ何も書いていないか、端末を初期化した後なら、何もしない。
    ///
    /// 繰り返すのは、基底の 1 文字である。その文字に結び付いた結合文字は、繰り返さない。
    pub(crate) fn repeat_previous(&mut self, n: usize) {
        let Some(c) = self.last_printed else {
            return;
        };
        // 全角なら、1 文字で 2 セルに上書きする。右端に入り切らなければ、空ける 1 セルも消える。
        self.styles_seen.lost += n * 3;
        if c.is_ascii() {
            // 現在の文字集合で変換し直さず、保存済みの文字をまとめて書く。
            let run = [c as u8; 64];
            let mut left = n;
            while left > 0 {
                let take = left.min(run.len());
                self.write_narrow_run::<false>(&run[..take]);
                left -= take;
            }
        } else {
            for _ in 0..n {
                self.print_char(c);
            }
        }
    }

    // ----- 幅と行数の変更 -----

    /// 画面の大きさを変える。
    ///
    /// 折り返し直すのは画面のセルだけで、履歴には触らない（続きが画面に残っている「開いた行」
    /// だけは、いったん画面側へ戻してつなげる。[`Self::set_host_reflows`] で止められる）。
    /// 処理量は、画面の大きさと、開いた行の長さで決まる。
    /// 行数を増やしても、履歴から行を引き戻すことはしない。
    ///
    /// 代替画面を表示しているときは、代替画面を折り返さずに作り直す（はみ出たぶんは捨てる）。
    /// 主画面は、表示していなくても、同じように折り返し直す。
    ///
    /// [`ReplyConfig::grid_px`] を指定している場合、変更後に同じ画素数でも
    /// [`Self::set_reply_config`] で確定させると、行列数と画素数をまとめて報告する。
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.clamp(MIN_COLS, MAX_COLS);
        let new_rows = new_rows.clamp(1, MAX_ROWS);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        self.styles_seen.used = 0;
        self.wrapped_to.0 = usize::MAX;
        self.hist.fit_screen(new_cols * new_rows);
        self.resize_screen(new_cols, new_rows);
        if self.size_reports == SizeReports::On {
            if self.reply_config.grid_px == (0, 0) {
                self.reply_size();
            } else {
                self.size_reports = SizeReports::AwaitingPixels;
            }
        }
    }

    fn resize_screen(&mut self, new_cols: usize, new_rows: usize) {
        if !self.alternate_screen() {
            // 次に代替画面に入るまで空の画面を持たない。
            self.off = None;
            self.resize_primary(new_cols, new_rows);
            if !self.autowrap {
                self.right_edge = RightEdge::Clear;
            }
            return;
        }

        // 1. 代替画面を、新しい大きさで作り直す。
        let (alt, alt_cursor) = self.alt_resized(new_cols, new_rows);
        // 2. 主画面へ戻して、折り返し直す。カーソルの位置には、主画面で保存した位置を使う。
        //    代替画面から戻るときに、その位置へ戻るからである。
        self.leave_alt_screen();
        self.off = None;
        let s = self.saved;
        self.row = s.row.min(self.rows - 1);
        self.col = s.col.min(self.cols - 1);
        self.right_edge = RightEdge::from_pending(s.pending_wrap);
        self.cur_phys = self.phys(self.row);
        self.resize_primary(new_cols, new_rows);
        self.saved.row = self.row;
        self.saved.col = self.col;
        self.saved.pending_wrap = self.pending_wrap();
        // 3. 代替画面へ戻る。
        self.off = Some(Box::new(alt));
        self.enter_alt_screen();
        self.row = alt_cursor.0;
        self.col = alt_cursor.1;
        self.right_edge = RightEdge::from_pending(alt_cursor.2);
        self.cur_phys = self.phys(self.row);
    }

    /// いまの画面（代替画面）を、折り返さずに新しい大きさへ移したものを作る。
    ///
    /// 左上を基準に、収まるぶんだけを移す。行数が減ってカーソルがはみ出すときは、カーソルの行が
    /// 最下行に来るように、上の行を捨てる。返り値は、新しい画面と、カーソル（行、列、折り返しの保留）。
    fn alt_resized(
        &mut self,
        new_cols: usize,
        new_rows: usize,
    ) -> (OffScreen, (usize, usize, bool)) {
        let old_cols = self.cols;
        let shift = (self.row + 1).saturating_sub(new_rows);
        let mut out = OffScreen::blank(new_cols, new_rows);
        let keep = old_cols.min(new_cols);
        for r in 0..new_rows.min(self.rows - shift) {
            let p = self.phys(r + shift);
            let src = &self.cells[p * old_cols..p * old_cols + keep];
            let dst = &mut out.cells[r * new_cols..r * new_cols + keep];
            dst.copy_from_slice(src);
            let mut meta = self.meta[p];
            meta.hw = meta.hw.min(keep as u16);
            meta.flags |= row_flag::DIRTY;
            if new_cols != old_cols {
                // 右端が変わったので、次の行へ続く印は意味を持たなくなる。
                meta.flags &= !row_flag::LINK;
                if let Some(last) = dst.last_mut() {
                    match last.kind() {
                        // 右半分が切り落とされた全角文字と、右端でなくなった詰め物は、空のセルにする。
                        WidthKind::WideLeft if keep == new_cols => {
                            *last = Cell::blank(last.style());
                        }
                        WidthKind::WrapPad => *last = Cell::blank(last.style()),
                        _ => {}
                    }
                }
            }
            out.extras[r] = self.extras[p].take();
            // 切り落とした文字の結合文字列を、狭くなった画面に残さない。
            if new_cols < old_cols && out.extras[r].is_some() {
                compact_clusters(dst, &mut meta, &mut out.extras[r]);
            }
            out.meta[r] = meta;
        }
        let row = (self.row - shift).min(new_rows - 1);
        let col = self.col.min(new_cols - 1);
        let pending = self.pending_wrap() && new_cols == old_cols;
        (out, (row, col, pending))
    }

    /// つないだ相手が、大きさが変わると自分で折り返し直して、画面の全部を送り直してくるか。
    ///
    /// OS 標準の ConPTY がこれに当たる。相手は履歴を知らず、見えている行だけを折り返し直す。同じ配置に
    /// するために、履歴へ移った部分を画面へ戻さない。戻すと行の位置がずれ、送り直された文字が別の
    /// 文字に重なって、元の文字が失われる。
    pub fn set_host_reflows(&mut self, reflows: bool) {
        self.host_reflows = reflows;
    }

    /// 主画面の大きさを変える。画面のセルを、新しい幅で折り返し直す。
    fn resize_primary(&mut self, new_cols: usize, new_rows: usize) {
        let old_cols = self.cols;

        // カーソルより下に残った空行で、先頭が履歴に押し出されないようにする。
        let mut last = self.row;
        let mut last_painted = None;
        for r in (self.row + 1..self.rows).rev() {
            let meta = self.row_meta(r);
            if meta.continues() || row_take_len(self.row_cells(r), &meta) > 0 {
                last = r;
                break;
            }
            if old_cols == new_cols && meta.hw != 0 {
                last_painted.get_or_insert(r);
            }
        }

        // 履歴に残す場合は、画面の先頭の行を行頭から折り返し直す。続きであることは変わらない。
        let open = if self.host_reflows {
            None
        } else {
            self.hist.take_open_line()
        };
        let mut continued = open.is_some();
        let pending = self.pending_wrap();
        let mut out = Reflow::for_screen(
            new_cols,
            new_rows,
            new_rows < self.rows,
            self.hist_on.then_some(&mut self.hist),
            &mut self.styles,
        );
        if let Some(open) = open {
            out.append_open_line(open);
        }
        let order = self.map[self.top..].iter().chain(&self.map[..self.top]);
        for (r, &p) in order.take(last_painted.unwrap_or(last) + 1).enumerate() {
            // 背景色だけの末尾の空行は、新しい画面に収まる分だけ移す。
            if r > last && out.total >= new_rows {
                break;
            }
            if !continued && out.would_scroll_cursor() {
                break;
            }
            let p = usize::from(p);
            let meta = self.meta[p];
            let row = &self.cells[p * old_cols..(p + 1) * old_cols];
            let complete = !continued && !meta.continues();
            // 高さだけを変えるときは、折り返しのない行の末尾にある消去色も残す。
            // 履歴へ出るときは History::push_row が従来どおり文字のある範囲に絞る。
            let cells = if complete && old_cols == new_cols {
                &row[..usize::from(meta.hw)]
            } else {
                &row[..row_take_len(row, &meta)]
            };
            if !continued {
                out.begin_row(if meta.out_width == 0 {
                    old_cols as u16
                } else {
                    meta.out_width
                });
            }
            // 先に読んだ行の長さを数え直さず、カーソル行に着いてから残りを数える。
            if r == self.row {
                out.to_cursor = Some(self.col + usize::from(pending));
            }
            let extra = self.extras[p].take();
            if complete && cells.len() <= new_cols {
                out.copy_complete_row(cells, meta.flags, extra);
            } else {
                if !out.append_cells(cells, extra.as_deref()) {
                    break;
                }
                if !meta.joins_next() || r == last {
                    out.finish_line();
                }
                if meta.is_split() && r != last && !out.would_scroll_cursor() {
                    out.split_line();
                }
            }
            continued = meta.joins_next();
        }

        let overflow = out.total.saturating_sub(new_rows);
        let cursor = out.cursor.expect("カーソル行は必ず移す");
        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = out.screen.cells;
        self.meta = out.screen.meta;
        self.extras = out.screen.extras;
        self.map = out.screen.map;
        self.top = out.screen.top;
        for m in &mut self.meta {
            m.flags |= row_flag::DIRTY;
            // 相手は、いまと同じ文字を書き直す。行の番号が変わらないように、新しい区切りを付けさせない。
            if self.host_reflows && m.joins_next() {
                m.flags |= row_flag::STAYS_JOINED;
            }
        }
        self.region_top = 0;
        self.region_bot = new_rows - 1;
        self.row = cursor.0.saturating_sub(overflow).min(new_rows - 1);
        self.col = cursor.1.min(new_cols - 1);
        // 非表示の主画面では再配置後の保留をそのまま保存し、自動折り返しの設定は復元時に見る。
        self.right_edge = RightEdge::from_pending(cursor.2);
        self.cur_phys = self.phys(self.row);
        for s in [&mut self.saved, &mut self.saved_alt] {
            s.row = s.row.min(new_rows - 1);
            s.col = s.col.min(new_cols - 1);
        }
        self.scrolled += 1;
    }

    // ----- 文字列の取り出し -----

    /// 物理的な行の文字列を `out` に足す。取り出す範囲は `row_take_len` に従う。
    fn append_row_text(&self, phys: usize, out: &mut String, clusters: Option<&mut Vec<Cluster>>) {
        let cols = self.cols;
        let row = &self.cells[phys * cols..(phys + 1) * cols];
        Self::append_cells(
            row,
            &self.meta[phys],
            self.extras[phys].as_deref(),
            out,
            clusters,
        );
    }

    fn append_cells(
        row: &[Cell],
        meta: &RowMeta,
        extra: Option<&RowExtra>,
        out: &mut String,
        mut clusters: Option<&mut Vec<Cluster>>,
    ) {
        let n = row_take_len(row, meta);
        for &c in &row[..n] {
            match c.kind() {
                WidthKind::WideRight | WidthKind::WrapPad => continue,
                _ => {}
            }
            if c.is_cluster() {
                let s = extra.map_or("", |e| e.cluster(c.codepoint()));
                if let Some(list) = clusters.as_mut()
                    && !s.is_empty()
                {
                    list.push(Cluster::new(out.len(), s, c));
                }
                out.push_str(if s.is_empty() { " " } else { s });
            } else if c.codepoint() == 0 {
                // 間にある、何も書かれていないセルは空白として取り出す。
                out.push(' ');
            } else {
                out.push(char::from_u32(c.codepoint()).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
    }

    /// 画面の先頭の行が属する論理行の番号。
    ///
    /// 主画面を表示しているときは、履歴に開いた行（続きが画面に残っている行）があれば、その番号に
    /// なる。画面の先頭の行は、その行の続きだからである。
    ///
    /// 代替画面を表示しているときは、履歴の最後の行の、次の番号になる。代替画面の行は、主画面の
    /// 履歴とつながっていない。履歴に開いた行があっても、その続きは、表示していない主画面にある。
    /// 代替画面の行の番号は、表示している間だけ意味を持つ。主画面へ戻れば、同じ番号は、主画面の
    /// 行を指す。
    pub fn first_screen_line_id(&self) -> u64 {
        if self.alternate_screen() {
            // 先頭を捨てた行の残りだけが主画面にあるときも、その行の番号は使わない。
            return self.hist.next_id() + u64::from(self.hist.next_line_is_cut());
        }
        self.first_primary_line_id()
    }

    /// 代替画面に切り替わっても、コマンド出力の読み出しには主画面の境界を使う。
    pub fn first_primary_line_id(&self) -> u64 {
        self.hist
            .open_line_id()
            .unwrap_or_else(|| self.hist.next_id())
    }

    /// 実行中のコマンドが主画面に最後に出力した位置。
    pub fn primary_cursor_position(&self) -> TextPos {
        if self.alternate_screen() {
            self.off.as_ref().unwrap().primary_cursor
        } else {
            self.cursor_position()
        }
    }

    /// 履歴の開いた行のうち、画面の先頭の行へ続いているセルの数。
    ///
    /// 代替画面を表示しているときは、0 である。開いた行の続きは、表示していない主画面にある。
    fn open_cells_before_screen(&self) -> u32 {
        if self.alternate_screen() {
            0
        } else {
            self.hist.cells_before_screen()
        }
    }

    /// 画面の行が属する論理行の番号。
    pub fn line_id_of_row(&self, row: usize) -> u64 {
        let mut id = self.first_screen_line_id();
        for r in 0..row.min(self.rows) {
            if !self.meta[self.phys(r)].joins_next() {
                id += 1;
            }
        }
        id
    }

    /// 画面の最後の行が属する論理行の、次の番号。
    pub fn end_line_id(&self) -> u64 {
        self.line_id_of_row(self.rows - 1) + 1
    }

    /// 画面の各行の先頭を論理行の位置で順に返す。描画時に先頭から数え直さずに済む。
    pub fn row_starts(&self) -> impl Iterator<Item = TextPos> + '_ {
        let first = TextPos {
            line: self.first_screen_line_id(),
            cell: self.open_cells_before_screen(),
        };
        (0..self.rows).scan(first, |pos, row| {
            if row > 0 {
                let p = self.phys(row - 1);
                let m = self.meta[p];
                if m.joins_next() {
                    let cells = &self.cells[p * self.cols..(p + 1) * self.cols];
                    pos.cell += row_take_len(cells, &m) as u32;
                } else {
                    pos.line += 1;
                    pos.cell = 0;
                }
            }
            Some(*pos)
        })
    }

    /// 画面の位置（行、列）を、論理行の中の位置に直す。
    pub fn text_pos_of(&self, row: usize, col: usize) -> TextPos {
        let mut pos = self.row_starts().nth(row.min(self.rows - 1)).unwrap();
        pos.cell += col as u32;
        pos
    }

    /// 論理行の全体の文字列。履歴にある行も、画面にある行も、両方にまたがる行も同じように返す。
    ///
    /// 代替画面を表示しているときは、履歴の行と、代替画面の行を、別々の行として返す。履歴の
    /// 開いた行は、履歴へ移ったぶんだけを返す（続きは、表示していない主画面にある）。
    pub fn logical_line_text(&mut self, id: u64) -> Option<String> {
        self.line_text_and_clusters(id, None)
    }

    /// Read the original cell widths even if DECSET 2027 has changed since printing. The text starts
    /// at [`History::first_cell`].
    pub fn with_logical_line<R>(
        &mut self,
        id: u64,
        f: impl FnOnce(&str, bool, Clusters<'_>) -> R,
    ) -> Option<R> {
        if id < self.first_screen_line_id() {
            return self
                .hist
                .with_line(id, |l| f(l.text, l.is_ascii(), l.clusters));
        }
        let mut entries = Vec::new();
        let text = self.line_text_and_clusters(id, Some(&mut entries))?;
        Some(f(&text, text.is_ascii(), Clusters::new(&entries)))
    }

    fn line_text_and_clusters(
        &mut self,
        id: u64,
        mut clusters: Option<&mut Vec<Cluster>>,
    ) -> Option<String> {
        let first_screen = self.first_screen_line_id();
        if id < first_screen {
            return self.hist.line_text(id);
        }
        let mut out = String::new();
        if !self.alternate_screen() && id == first_screen && self.hist.open_line_id().is_some() {
            // 履歴に移ったぶんの後ろに、画面に残っているぶんをつなげる。
            self.hist.with_line(id, |l| {
                out.push_str(l.text);
                if let Some(ref mut list) = clusters {
                    l.clusters.append_to(list, 0);
                }
            })?;
        }
        let mut cur = first_screen;
        let mut found = false;
        for r in 0..self.rows {
            let p = self.phys(r);
            if cur == id {
                found = true;
                self.append_row_text(p, &mut out, clusters.as_deref_mut());
            }
            if !self.meta[p].joins_next() {
                if cur == id {
                    break;
                }
                cur += 1;
            }
        }
        found.then_some(out)
    }

    /// 論理行が、前の論理行の続き（長すぎて区切った行）か。
    pub fn line_continues_previous(&mut self, id: u64) -> bool {
        if id < self.hist.next_id() {
            self.hist
                .with_line(id, |l| l.continues_previous())
                .unwrap_or(false)
        } else if self.alternate_screen() {
            // 代替画面の行は、履歴の続きではない。長さでも区切らない。
            false
        } else if id == self.first_screen_line_id() {
            self.hist.next_line_continues()
        } else {
            // 画面の中で区切った行の次か。
            let mut line = self.first_screen_line_id();
            let mut ends = (0..self.rows - 1)
                .map(|row| self.meta[self.phys(row)])
                .filter(|meta| !meta.joins_next());
            ends.find(|_| {
                line += 1;
                line == id
            })
            .is_some_and(|meta| meta.is_split())
        }
    }

    /// `start` から `end`（`end` は含まない）までの文字列を取り出す。
    ///
    /// ソフトラップでつながった行は、改行を入れずにつなげる。論理行の境目にだけ改行を入れる。
    /// 履歴と画面にまたがる範囲も、同じ規則で取り出す。
    pub fn extract_text(&mut self, start: TextPos, end: TextPos) -> String {
        let mut out = String::new();
        let _ = self.visit_text(start, end, |newline, text| {
            if newline {
                out.push('\n');
            }
            out.push_str(text);
            Some(())
        });
        out
    }

    /// 上限内なら通常のコピーと同じ全文を返す。上限を超えたら途中で読み取りを止める。
    /// 行数の数え方は str::lines と同じで、末尾の改行だけでは次の行に進まない。
    pub fn extract_text_bounded(
        &mut self,
        start: TextPos,
        end: TextPos,
        max_bytes: usize,
        max_lines: usize,
    ) -> Option<String> {
        let mut out = String::new();
        let mut remaining = max_lines;
        self.visit_text(start, end, |newline, text| {
            remaining = remaining.checked_sub(usize::from(newline))?;
            if (remaining == 0 && !text.is_empty())
                || text.len() + usize::from(newline) > max_bytes - out.len()
            {
                return None;
            }
            if newline {
                out.push('\n');
            }
            out.push_str(text);
            Some(())
        })?;
        Some(out)
    }

    /// コピー対象を履歴の各行と画面の断片に分けて渡す。第 1 引数は直前に改行が必要かを表す。
    /// コールバックが None を返すと読み出しを止める。
    pub fn visit_text(
        &mut self,
        start: TextPos,
        end: TextPos,
        visit: impl FnMut(bool, &str) -> Option<()>,
    ) -> Option<()> {
        self.visit_text_on(start, end, self.alternate_screen(), visit)
    }

    /// コマンド出力を読む。代替画面の表示中も、画面を切り替えず主画面のセルを参照する。
    pub fn visit_primary_text(
        &mut self,
        start: TextPos,
        end: TextPos,
        visit: impl FnMut(bool, &str) -> Option<()>,
    ) -> Option<()> {
        self.visit_text_on(start, end, false, visit)
    }

    fn visit_text_on(
        &mut self,
        start: TextPos,
        end: TextPos,
        alternate: bool,
        mut visit: impl FnMut(bool, &str) -> Option<()>,
    ) -> Option<()> {
        let first = start.line.max(self.hist.first_id());
        let screen = if alternate {
            self.first_screen_line_id()
        } else {
            self.first_primary_line_id()
        };
        let [start, end] = [start, end].map(|pos| TextPos {
            cell: self.hist.cell_in_text(pos),
            ..pos
        });
        let mut append =
            |id: u64, text: &str, ascii: bool, continued: bool, clusters: Clusters<'_>| {
                let from = if id == start.line { start.cell } else { 0 };
                let to = if id == end.line { end.cell } else { u32::MAX };
                let piece = if from == 0 && to == u32::MAX {
                    text
                } else {
                    wrap::slice_with_clusters(text, ascii, from, to, clusters)
                };
                let newline = id > first && !continued;
                if ascii {
                    visit(newline, piece)
                } else {
                    visit(newline, &Placeholder::blank(piece))
                }
            };
        self.hist
            .try_for_each_line(first..screen.min(end.line.saturating_add(1)), |line| {
                append(
                    line.id,
                    line.text,
                    line.is_ascii(),
                    line.continues_previous(),
                    line.clusters,
                )
            })?;
        if end.line < screen || end.line < first {
            return Some(());
        }
        let mut id = screen;
        let mut line = String::new();
        let mut clusters = Vec::new();
        let mut continued = !alternate && id > first && self.hist.next_line_continues();
        if first <= screen && !alternate && self.hist.open_line_id().is_some() {
            self.hist.with_line(screen, |l| {
                line.push_str(l.text);
                l.clusters.append_to(&mut clusters, 0);
                continued = id > first && l.continues_previous();
            });
        }
        let (cells, meta, extras, map, top) = if !alternate && self.alternate_screen() {
            let off = self.off.as_ref().unwrap();
            (&off.cells, &off.meta, &off.extras, &off.map, off.top)
        } else {
            (&self.cells, &self.meta, &self.extras, &self.map, self.top)
        };
        for (row, &physical) in map[top..].iter().chain(&map[..top]).enumerate() {
            let p = usize::from(physical);
            let more = row + 1 < self.rows;
            let joins = meta[p].joins_next() && more;
            if id >= first {
                // セルの途中で切る行だけを連結する。全体を取る行は折り返しごとに渡せる。
                let partial = (id == start.line && start.cell != 0)
                    || (id == end.line && end.cell != u32::MAX);
                if id != end.line || end.cell != 0 {
                    Self::append_cells(
                        &cells[p * self.cols..(p + 1) * self.cols],
                        &meta[p],
                        extras[p].as_deref(),
                        &mut line,
                        partial.then_some(&mut clusters),
                    );
                }
                if !joins || !partial {
                    append(
                        id,
                        &line,
                        line.is_ascii(),
                        continued,
                        Clusters::new(&clusters),
                    )?;
                    clusters.clear();
                    line.clear();
                    // 長すぎて区切った所にも、改行は入れない。
                    continued = meta[p].continues() && more;
                }
            }
            if !joins {
                if id == end.line {
                    break;
                }
                id += 1;
            }
        }
        Some(())
    }

    // ----- 試験用 -----

    /// 画面と履歴の全部を、比較できる文字列にして返す。試験で、2 つの端末の状態が同じかを確かめる。
    pub fn debug_dump(&mut self) -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        if self.keyboard_stack != [0; 2] || self.modify_other_keys != 0 {
            let _ = writeln!(
                s,
                "keyboard={:?} modifyOtherKeys={}",
                self.keyboard_stack, self.modify_other_keys
            );
        }
        let _ = writeln!(
            s,
            "size={}x{} cursor=({},{}) pending={} autowrap={} lnm={} region={}..={} alt={} modes={:?} sgr={:?} last={:?}",
            self.cols,
            self.rows,
            self.row,
            self.col,
            self.pending_wrap(),
            self.autowrap,
            self.newline_mode,
            self.region_top,
            self.region_bot,
            self.alternate_screen(),
            self.modes,
            self.cur_style,
            self.last_printed,
        );
        for r in 0..self.rows {
            let p = self.phys(r);
            let m = self.meta[p];
            let _ = write!(
                s,
                "row {r}: wrapped={} split={} pad={} out_width={} |",
                m.is_wrapped(),
                m.is_split(),
                m.has_wide_pad(),
                m.out_width
            );
            let mut last_style: Option<Style> = None;
            for col in 0..self.cols {
                let c = self.cells[p * self.cols + col];
                if c == Cell::EMPTY {
                    s.push('\u{2400}');
                    last_style = None;
                    continue;
                }
                let st = self.styles.get(c.style());
                if last_style != Some(st) {
                    let _ = write!(
                        s,
                        "<{:x},{:x},{:x},{:x}>",
                        st.fg.0, st.bg.0, st.ul.0, st.attrs
                    );
                    last_style = Some(st);
                }
                match c.kind() {
                    WidthKind::WideRight => s.push('\u{21E5}'),
                    WidthKind::WrapPad => s.push('\u{21B5}'),
                    _ if c.is_unwritten() => s.push('\u{2423}'),
                    _ => s.push_str(&self.cell_text(r, col)),
                }
            }
            s.push_str("|\n");
        }
        let _ = writeln!(
            s,
            "history first={} next={} open={:?} open_cells={}",
            self.hist.first_id(),
            self.hist.next_id(),
            self.hist.open_line_id(),
            self.hist.open_cells()
        );
        for id in self.hist.first_id()..self.hist.next_id() {
            let line = self.hist.with_line(id, |l| {
                format!(
                    "line {id}: out_width={} flags={:#x} |{}| {:?}",
                    l.out_width,
                    l.flags,
                    l.text,
                    l.resolved_spans()
                        .iter()
                        .map(|(st, n)| format!(
                            "{:x},{:x},{:x},{:x}*{n}",
                            st.fg.0, st.bg.0, st.ul.0, st.attrs
                        ))
                        .collect::<Vec<_>>()
                )
            });
            let _ = writeln!(s, "{}", line.unwrap_or_default());
        }
        if let Some(g) = &self.graphics {
            g.dump(&mut s);
        }
        s
    }
}

/// `[start, end)` を上書きする前に、範囲の端で切れる全角文字の残り半分を空にする。
///
/// 空にしたのが右端のセルなら、行の右端の中身が変わったことになる。次の行とのつながりを切る。
/// 右端のセルは、いま空にした全角文字の右半分で、詰め物ではない。印を落とすだけでよい。
#[inline]
fn fix_wide(row: &mut [Cell], meta: &mut RowMeta, start: usize, end: usize) {
    if start > 0 && start < row.len() && row[start].kind() == WidthKind::WideRight {
        row[start - 1] = Cell::blank(row[start - 1].style());
    }
    if end > 0 && end < row.len() && row[end].kind() == WidthKind::WideRight {
        row[end] = Cell::blank(row[end].style());
        if end + 1 == row.len() {
            meta.cut_wrap_written();
        }
    }
}

/// 参照されている文字列だけを、セルの並び順に残す。連番なら表ごと使う。
fn compact_clusters(cells: &mut [Cell], meta: &mut RowMeta, extra: &mut Option<Box<RowExtra>>) {
    let Some(table) = extra.as_mut() else {
        return;
    };
    let mut live = 0;
    let mut ordered = true;
    for cell in cells.iter().filter(|c| c.is_cluster()) {
        ordered &= cell.codepoint() as usize == live;
        live += 1;
    }
    if live == 0 {
        *extra = None;
        meta.flags &= !row_flag::HAS_EXTRA;
        return;
    }
    meta.flags |= row_flag::HAS_EXTRA | row_flag::NON_ASCII;
    if ordered {
        if table.clusters().len() != live {
            table.truncate(live);
            table.shrink_to_fit();
        }
        return;
    }
    let mut packed = RowExtra::default();
    for cell in cells.iter_mut().filter(|c| c.is_cluster()) {
        *cell = cell.with_cluster(packed.push(table.cluster(cell.codepoint())));
    }
    **table = packed;
}

/// 新しい画面に直接、表示順に書く。画面が埋まった後にもう一行必要になったら、
/// 先頭の行を履歴に送ってから、その場所を次の行に使う。
struct Reflow<'a> {
    cols: usize,
    screen: OffScreen,
    history: Option<&'a mut History>,
    styles: &'a mut StyleTable,
    total: usize,
    phys: usize,
    col: usize,
    shrinking_height: bool,
    cursor: Option<(usize, usize, bool)>,
    /// 元のカーソル行の先頭から数え、まだ読み取っていないセル数。
    to_cursor: Option<usize>,
}

impl<'a> Reflow<'a> {
    fn for_screen(
        cols: usize,
        rows: usize,
        shrinking_height: bool,
        history: Option<&'a mut History>,
        styles: &'a mut StyleTable,
    ) -> Self {
        Self {
            cols,
            screen: OffScreen::blank(cols, rows),
            history,
            styles,
            total: 0,
            phys: 0,
            col: 0,
            shrinking_height,
            cursor: None,
            to_cursor: None,
        }
    }

    /// 高さを縮めるとき、次の行を作るとカーソル行が履歴に出るなら下端で打ち切る。
    fn would_scroll_cursor(&self) -> bool {
        self.shrinking_height
            && self
                .cursor
                .is_some_and(|(row, _, _)| self.total - row == self.screen.meta.len())
    }

    fn begin_row(&mut self, out_width: u16) {
        let screen = &mut self.screen;
        let rows = screen.meta.len();
        if self.total < rows {
            self.phys = self.total;
        } else {
            let p = screen.top;
            let row = &mut screen.cells[p * self.cols..(p + 1) * self.cols];
            if let Some(hist) = &mut self.history {
                hist.push_row(
                    row,
                    screen.meta[p],
                    screen.extras[p].as_deref(),
                    self.styles,
                );
            }
            row[..usize::from(screen.meta[p].hw)].fill(Cell::EMPTY);
            screen.extras[p] = None;
            self.phys = p;
            screen.top = if p + 1 == rows { 0 } else { p + 1 };
        }
        screen.meta[self.phys] = RowMeta {
            hw: 0,
            out_width,
            flags: 0,
        };
        self.total += 1;
        self.col = 0;
    }

    /// 履歴にある論理行の前半を、文字とスタイルの区間から直接並べ直す。
    /// 行末はまだ閉じず、画面の先頭行に続ける。
    fn append_open_line(&mut self, open: OpenLine) {
        self.begin_row(open.out_width);
        let mut spans = open.spans.into_iter();
        let mut left = 0u32;
        let mut style = 0;
        for (unit, width) in Clusters::new(&open.clusters).cells(&open.text) {
            let ch = unit.chars().next().unwrap();
            if width == 0 {
                continue;
            }
            if left == 0 {
                (style, left) = match spans.next() {
                    Some((st, len)) => (self.styles.intern(st), u32::from(len)),
                    None => (0, u32::MAX),
                };
            }
            left = left.saturating_sub(u32::from(width));
            let mut cell = Cell::narrow(ch as u32, style);
            if width == 2 {
                cell.0 |= Cell::WIDE_LEFT;
            }
            let text = (unit.len() > ch.len_utf8()).then_some(unit);
            if self.col + width as usize > self.cols {
                self.wrap_row(cell);
            }
            self.put(cell, width as usize, text);
        }
    }

    /// 折り返しが要らない論理行を一度に移す。
    fn copy_complete_row(&mut self, cells: &[Cell], flags: u16, extra: Option<Box<RowExtra>>) {
        let base = self.phys * self.cols;
        let dst = &mut self.screen.cells[base..base + cells.len()];
        dst.copy_from_slice(cells);
        let meta = &mut self.screen.meta[self.phys];
        meta.hw = cells.len() as u16;
        if extra.is_some() {
            let slot = &mut self.screen.extras[self.phys];
            *slot = extra;
            compact_clusters(dst, meta, slot);
        }
        // 過去の上書きで残った印は引き継がず、通常の折り返しと同じ印を付ける。
        if flags & (row_flag::NON_ASCII | row_flag::HAS_WIDE) != 0 {
            let bits = cells.iter().fold(0, |bits, cell| bits | cell.0);
            if bits & Cell::KIND_MASK != 0 {
                meta.flags |= row_flag::HAS_WIDE | row_flag::NON_ASCII;
            } else if bits & Cell::CP_MASK >= 0x80 {
                meta.flags |= row_flag::NON_ASCII;
            }
        }
        if let Some(off) = self.to_cursor.take() {
            let right_half = cells
                .get(off)
                .is_some_and(|c| c.kind() == WidthKind::WideRight);
            self.cursor = Some((
                self.total - 1,
                off.saturating_sub(usize::from(right_half))
                    .min(self.cols - 1),
                off == self.cols && cells.len() == self.cols,
            ));
        }
    }

    /// 論理行の一部分。結合文字の番号は入力の一行の中だけで使い、
    /// 文字列を移すときに出力先の行に合わせて振り直す。
    /// 下端で打ち切ったら false を返す。
    fn append_cells(&mut self, cells: &[Cell], extra: Option<&RowExtra>) -> bool {
        let mut k = 0;
        while k < cells.len() {
            let cell = cells[k];
            let width = match cell.kind() {
                WidthKind::WideLeft => 2,
                WidthKind::WideRight | WidthKind::WrapPad => {
                    k += 1;
                    continue;
                }
                WidthKind::Narrow => 1,
            };
            if self.col + width > self.cols {
                if self.would_scroll_cursor() {
                    return false;
                }
                self.wrap_row(cell);
            }
            let consumed = if width == 2
                && cells
                    .get(k + 1)
                    .is_some_and(|c| c.kind() == WidthKind::WideRight)
            {
                2
            } else {
                1
            };
            if let Some(left) = self.to_cursor {
                if left < width {
                    self.cursor = Some((self.total - 1, self.col, false));
                    self.to_cursor = None;
                } else {
                    self.to_cursor = Some(left - consumed);
                }
            }
            let text = cell
                .is_cluster()
                .then(|| extra.map_or("", |e| e.cluster(cell.codepoint())));
            debug_assert!(text != Some(""));
            self.put(cell, width, text);
            k += consumed;
        }
        true
    }

    fn finish_line(&mut self) {
        if let Some(beyond) = self.to_cursor.take() {
            self.cursor = Some((
                self.total - 1,
                (self.col + beyond).min(self.cols - 1),
                beyond == 0 && self.col == self.cols,
            ));
        }
    }

    /// いまの行で論理行を区切る。続きは、次の行の先頭から始まる。
    fn split_line(&mut self) {
        let meta = &mut self.screen.meta[self.phys];
        meta.flags |= row_flag::SPLIT;
        if self.col == self.cols {
            meta.flags |= row_flag::WRAPPED;
        }
    }

    fn wrap_row(&mut self, next: Cell) {
        let meta = &mut self.screen.meta[self.phys];
        if self.col < self.cols {
            // 全角文字が入り切らない。最後の 1 セルを詰め物にする。
            self.screen.cells[self.phys * self.cols + self.col] =
                Cell((next.0 & Cell::STYLE_MASK) | Cell::WRAP_PAD);
            meta.hw = self.cols as u16;
            meta.flags |= row_flag::WIDE_PAD | row_flag::HAS_WIDE;
        }
        meta.flags |= row_flag::WRAPPED;
        let out_width = meta.out_width;
        self.begin_row(out_width);
    }

    fn put(&mut self, mut cell: Cell, width: usize, text: Option<&str>) {
        let base = self.phys * self.cols + self.col;
        let meta = &mut self.screen.meta[self.phys];
        if let Some(s) = text {
            let extra = self.screen.extras[self.phys].get_or_insert_with(Default::default);
            cell = cell.with_cluster(extra.push(s));
            meta.flags |= row_flag::HAS_EXTRA | row_flag::NON_ASCII;
        } else if cell.codepoint() >= 0x80 {
            meta.flags |= row_flag::NON_ASCII;
        }
        self.screen.cells[base] = cell;
        if width == 2 {
            self.screen.cells[base + 1] = Cell((cell.0 & Cell::STYLE_MASK) | Cell::WIDE_RIGHT);
            meta.flags |= row_flag::HAS_WIDE | row_flag::NON_ASCII;
        }
        self.col += width;
        meta.hw = self.col as u16;
    }
}
