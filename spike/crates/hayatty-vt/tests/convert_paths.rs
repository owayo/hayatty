//! 行を論理行へ直す 2 つの方法が、同じ履歴を作ること。
//!
//! 「まとめて直す」（既定）と「1 セルずつ直す」（まとめて直す方法を入れる前の方法）で、
//! 保存したバイト列（文字列、行の索引、スタイルの区間、スタイルの表）と、そのための確保量が
//! 一致することを確かめる。行は、履歴へ直接渡す場合と、端末に出力を流して作る場合の両方を試す。
//!
//! まとめて直す方法は、スタイルの変わり目を受け取る作業用の領域を別に持つ。この領域は
//! 保存するデータではないので、上の比較からは除き、数え方と手放し方を別の試験で確かめる。

mod common;

use common::{Rng, random_char, random_text};
use hayatty_vt::history::History;
use hayatty_vt::row::RowExtra;
use hayatty_vt::style::StyleTable;
use hayatty_vt::{Cell, Color, Convert, HistoryConfig, RowMeta, Style, Terminal, row_flag};

fn config(convert: Convert, block_bytes: usize, max_pending: usize) -> HistoryConfig {
    HistoryConfig {
        budget_bytes: 64 * 1024 * 1024,
        block_bytes,
        keep_raw: 1,
        max_pending,
        convert,
        ..HistoryConfig::default()
    }
}

#[test]
fn bulk_is_the_default() {
    assert_eq!(HistoryConfig::default().convert, Convert::Bulk);
}

// ---------------------------------------------------------------------------
// 行を履歴へ直接渡す
// ---------------------------------------------------------------------------

/// 乱数で作る行の種類。
#[derive(Clone, Copy, Debug)]
enum Shape {
    /// ASCII だけ。行の印だけを「ASCII 以外を書いたことがある」にして、同じ経路を通す。
    Ascii,
    /// 日本語（全角文字）が中心。
    Japanese,
    /// ASCII、全角、幅 1 の非 ASCII、絵文字を混ぜる。
    Mixed,
    /// 全角文字が右端に入り切らず、最後の 1 セルに詰め物を置いて折り返した行。
    EdgePad,
    /// アプリが書いた空白で終わる行。
    TrailingSpaces,
    /// 何も書かれていないセルが、途中と末尾にある行。
    Unwritten,
    /// 1 文字ごとにスタイルが変わる行。
    Styles,
    /// 結合文字を含む行。
    Combining,
    /// 端末が作らない並び（相手のいない右半分、右半分の無い左半分、途中の詰め物など）。
    Malformed,
    /// どのビットも立ちうる値。
    RandomBits,
}

const SHAPES: [Shape; 10] = [
    Shape::Ascii,
    Shape::Japanese,
    Shape::Mixed,
    Shape::EdgePad,
    Shape::TrailingSpaces,
    Shape::Unwritten,
    Shape::Styles,
    Shape::Combining,
    Shape::Malformed,
    Shape::RandomBits,
];

/// 画面の 1 行を組み立てる道具。端末がセルへ書くときの並びをまねる。
struct RowBuilder {
    cells: Vec<Cell>,
    col: usize,
    flags: u16,
    extra: Option<RowExtra>,
}

impl RowBuilder {
    fn new(cols: usize) -> Self {
        RowBuilder {
            cells: vec![Cell::EMPTY; cols],
            col: 0,
            flags: 0,
            extra: None,
        }
    }

    fn room(&self) -> usize {
        self.cells.len() - self.col
    }

    fn put(&mut self, c: char, wide: bool, style: u32) -> bool {
        let need = if wide { 2 } else { 1 };
        if self.room() < need {
            return false;
        }
        let mut cell = Cell::narrow(c as u32, style).0;
        if !c.is_ascii() {
            self.flags |= row_flag::NON_ASCII;
        }
        if wide {
            cell |= Cell::WIDE_LEFT;
            self.cells[self.col + 1] = Cell(Cell::blank(style).0 | Cell::WIDE_RIGHT);
            self.flags |= row_flag::HAS_WIDE;
        }
        self.cells[self.col] = Cell(cell);
        self.col += need;
        true
    }

    /// 結合文字つきの文字を 1 セル（全角なら 2 セル）に置く。
    fn put_cluster(&mut self, text: &str, wide: bool, style: u32) -> bool {
        let first = text.chars().next().expect("空でない");
        if !self.put(first, wide, style) {
            return false;
        }
        let at = self.col - if wide { 2 } else { 1 };
        let extra = self.extra.get_or_insert_with(RowExtra::default);
        let index = extra.clusters.len() as u32;
        extra.clusters.push(text.to_string());
        self.cells[at] = self.cells[at].with_cluster(index);
        self.flags |= row_flag::HAS_EXTRA | row_flag::NON_ASCII;
        true
    }

    /// 何も書かれていないセルを `n` 個残す。`style` が 0 でなければ、背景色つきで消去したセルにする。
    fn skip(&mut self, n: usize, style: u32) {
        let n = n.min(self.room());
        for cell in &mut self.cells[self.col..self.col + n] {
            *cell = Cell::blank(style);
        }
        self.col += n;
    }

    fn raw(&mut self, cell: Cell) {
        if self.room() > 0 {
            self.cells[self.col] = cell;
            self.col += 1;
        }
    }

    fn finish(self, wrapped: bool) -> (Vec<Cell>, RowMeta, Option<RowExtra>) {
        let cols = self.cells.len();
        let mut flags = self.flags;
        if wrapped {
            flags |= row_flag::WRAPPED;
        }
        let meta = RowMeta {
            hw: self.col as u16,
            out_width: cols as u16,
            flags,
        };
        (self.cells, meta, self.extra)
    }
}

fn is_wide(c: char) -> bool {
    // 試験で使う文字のうち、全角として置くもの。
    matches!(c as u32, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD)
}

fn make_row(rng: &mut Rng, shape: Shape, styles: &[u32]) -> (Vec<Cell>, RowMeta, Option<RowExtra>) {
    let cols = rng.range(2, 160);
    let mut b = RowBuilder::new(cols);
    let style = *rng.pick(styles);
    let mut wrapped = rng.chance(25);
    match shape {
        Shape::Ascii => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                b.put((b' ' + rng.below(95) as u8) as char, false, style);
            }
            // 上書きや消去の後では、印だけが残ることがある。
            if rng.chance(70) {
                b.flags |= *rng.pick(&[
                    row_flag::NON_ASCII,
                    row_flag::HAS_WIDE,
                    row_flag::NON_ASCII | row_flag::HAS_WIDE,
                ]);
            }
        }
        Shape::Japanese => {
            let n = rng.below(cols / 2 + 1);
            for _ in 0..n {
                let c = random_char(rng, 10);
                b.put(c, is_wide(c), style);
            }
        }
        Shape::Mixed => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                let c = random_char(rng, 50);
                let style = if rng.chance(10) {
                    *rng.pick(styles)
                } else {
                    style
                };
                b.put(c, is_wide(c), style);
            }
        }
        Shape::EdgePad => {
            // 右端の 1 セルを残して埋め、そこに詰め物を置く。
            while b.room() > 1 {
                let c = random_char(rng, 30);
                if !b.put(c, is_wide(c), style) || (b.room() == 2 && rng.chance(50)) {
                    b.put('x', false, style);
                }
            }
            if b.room() == 1 {
                b.raw(Cell(Cell::blank(style).0 | Cell::WRAP_PAD));
                b.flags |= row_flag::WIDE_PAD | row_flag::HAS_WIDE | row_flag::NON_ASCII;
            }
            // 詰め物のある行は折り返している。たまに、印の無い行も作る（消去の後など）。
            wrapped = rng.chance(90);
        }
        Shape::TrailingSpaces => {
            let n = rng.below(cols);
            for _ in 0..n {
                let c = random_char(rng, 60);
                b.put(c, is_wide(c), style);
            }
            let spaces = rng.range(1, 6);
            for _ in 0..spaces {
                b.put(' ', false, style);
            }
        }
        Shape::Unwritten => {
            while b.room() > 0 && rng.chance(92) {
                if rng.chance(30) {
                    let blank_style = if rng.chance(50) { 0 } else { *rng.pick(styles) };
                    b.skip(rng.range(1, 5), blank_style);
                } else {
                    let c = random_char(rng, 50);
                    b.put(c, is_wide(c), style);
                }
            }
            // 末尾に、背景色つきで消去したセルを残す場合がある。
            if rng.chance(40) {
                b.skip(rng.range(1, 8), *rng.pick(styles));
            }
        }
        Shape::Styles => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                let c = random_char(rng, 40);
                b.put(c, is_wide(c), *rng.pick(styles));
            }
        }
        Shape::Combining => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                let c = random_char(rng, 50);
                if rng.chance(25) {
                    let mut text = c.to_string();
                    for _ in 0..rng.range(1, 3) {
                        text.push(*rng.pick(&['\u{0301}', '\u{3099}', '\u{FE0F}', '\u{200D}']));
                    }
                    b.put_cluster(&text, is_wide(c), style);
                } else {
                    b.put(c, is_wide(c), style);
                }
            }
            // 表を持つ印が落ちている行と、表そのものが無い行も作る。
            if rng.chance(15) {
                b.flags &= !row_flag::HAS_EXTRA;
            }
            if rng.chance(10) {
                b.extra = None;
            }
        }
        Shape::Malformed => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                let c = random_char(rng, 40);
                let other = *rng.pick(styles);
                match rng.below(14) {
                    // 相手のいない右半分。
                    0 => b.raw(Cell(Cell::blank(style).0 | Cell::WIDE_RIGHT)),
                    // 右半分の無い左半分。
                    1 => b.raw(Cell(Cell::narrow('漢' as u32, style).0 | Cell::WIDE_LEFT)),
                    // 途中の詰め物。
                    2 => b.raw(Cell(Cell::blank(style).0 | Cell::WRAP_PAD)),
                    // スタイルの違う右半分。
                    3 => {
                        b.raw(Cell(Cell::narrow('字' as u32, style).0 | Cell::WIDE_LEFT));
                        b.raw(Cell(Cell::blank(other).0 | Cell::WIDE_RIGHT));
                    }
                    // 文字を持つ右半分。
                    4 => {
                        b.raw(Cell(Cell::narrow('字' as u32, style).0 | Cell::WIDE_LEFT));
                        b.raw(Cell(Cell::narrow('z' as u32, style).0 | Cell::WIDE_RIGHT));
                    }
                    // サロゲートと、範囲の外のコードポイント。
                    5 => b.raw(Cell::narrow(0xD800 + rng.below(0x800) as u32, style)),
                    6 => b.raw(Cell::narrow(0x11_0000 + rng.below(0xF_0000) as u32, style)),
                    // 全角の印が付いた ASCII。
                    7 => b.raw(Cell(Cell::narrow('a' as u32, style).0 | Cell::WIDE_LEFT)),
                    // 表に無い番号を指すクラスタ。
                    8 => b.raw(Cell::narrow(0, style).with_cluster(rng.below(5) as u32)),
                    // 幅の種別とクラスタの印の組み合わせ。
                    9 => b.raw(Cell(
                        Cell::narrow(c as u32, style).0
                            | (rng.below(4) as u64) << Cell::KIND_SHIFT
                            | if rng.chance(30) { Cell::CLUSTER_BIT } else { 0 },
                    )),
                    _ => {
                        b.put(c, is_wide(c), style);
                    }
                }
            }
            b.flags |= *rng.pick(&[
                row_flag::NON_ASCII,
                row_flag::HAS_WIDE,
                row_flag::NON_ASCII | row_flag::HAS_WIDE,
                row_flag::NON_ASCII | row_flag::HAS_WIDE | row_flag::HAS_EXTRA,
            ]);
            if rng.chance(30) {
                let extra = b.extra.get_or_insert_with(RowExtra::default);
                extra.clusters.push("e\u{0301}".to_string());
                extra.clusters.push(String::new());
            }
        }
        Shape::RandomBits => {
            let n = rng.below(cols + 1);
            for _ in 0..n {
                // スタイルの番号は、表にあるものと無いものの両方が出る。
                let mut v = rng.next_u64();
                if rng.chance(70) {
                    v &= Cell::CONTENT_MASK | (0x3F << Cell::STYLE_SHIFT);
                }
                b.raw(Cell(v));
            }
            b.flags |= row_flag::NON_ASCII | row_flag::HAS_WIDE;
            if rng.chance(50) {
                b.flags |= row_flag::HAS_EXTRA;
                b.extra = Some(RowExtra {
                    clusters: vec!["a\u{0308}".to_string(), "か\u{3099}".to_string()],
                });
            }
        }
    }
    b.finish(wrapped)
}

/// 保存しているデータのために確保しているバイト数。行を直すときの作業用の領域は除く。
///
/// 作業用の領域は、まとめて直す経路だけが使うので、2 つの方法で大きさが違う。
/// その扱いは `scratch_is_counted_and_released` で確かめる。
fn stored_bytes(h: &History) -> usize {
    h.total_bytes() - h.scratch_bytes()
}

/// 2 つの履歴が、保存したバイト列と、そのための確保量まで同じであること。
fn assert_same_state(a: &History, b: &History, context: &str) {
    assert_eq!(a.first_id(), b.first_id(), "{context}");
    assert_eq!(a.next_id(), b.next_id(), "{context}");
    assert_eq!(a.open_line_id(), b.open_line_id(), "{context}");
    assert_eq!(a.open_cells(), b.open_cells(), "{context}");
    assert_eq!(stored_bytes(a), stored_bytes(b), "{context}");
    assert_eq!(a.debug_checksum(), b.debug_checksum(), "{context}");
}

/// 論理行を 1 つずつ読んで比べる。食い違いがあれば、どの行かが分かる。
fn assert_same_lines(a: &mut History, b: &mut History, context: &str) {
    let (first, next) = (a.first_id(), a.next_id());
    for id in first..next {
        let read = |h: &mut History| {
            h.with_line(id, |v| {
                (v.text.to_string(), v.resolved_spans(), v.flags, v.out_width)
            })
        };
        assert_eq!(read(a), read(b), "{context} id={id}");
    }
}

fn style_pool(table: &mut StyleTable) -> Vec<u32> {
    let mut ids = vec![0u32, 0];
    for i in 0..6u8 {
        ids.push(table.intern(Style {
            fg: Color::indexed(i + 1),
            bg: if i % 2 == 0 {
                Color::DEFAULT
            } else {
                Color::rgb(10 * i, 20, 30)
            },
            attrs: u16::from(i & 3),
            ..Style::default()
        }));
    }
    ids
}

fn compare_on_rows(seed: u64, shapes: &[Shape], rows: usize, block_bytes: usize) {
    let mut rng = Rng::new(seed);
    let mut table = StyleTable::new();
    let styles = style_pool(&mut table);
    // 追記の経路で圧縮する設定と、しない設定を、種で切り替える。
    let max_pending = if seed.is_multiple_of(2) {
        0
    } else {
        usize::MAX
    };
    let mut old = History::new(config(Convert::PerCell, block_bytes, max_pending));
    let mut new = History::new(config(Convert::Bulk, block_bytes, max_pending));
    for index in 0..rows {
        let shape = *rng.pick(shapes);
        let (cells, meta, extra) = make_row(&mut rng, shape, &styles);
        old.push_row(&cells, meta, extra.as_ref(), &table);
        new.push_row(&cells, meta, extra.as_ref(), &table);
        if old.open_cells() != new.open_cells() || stored_bytes(&old) != stored_bytes(&new) {
            assert_same_lines(
                &mut old,
                &mut new,
                &format!("seed={seed} row={index} {shape:?}"),
            );
            panic!("seed={seed} row={index} {shape:?}: 行の内容は同じだが、状態が違う");
        }
    }
    let context = format!("seed={seed} shapes={shapes:?}");
    assert_same_lines(&mut old, &mut new, &context);
    old.drop_cache();
    new.drop_cache();
    assert_same_state(&old, &new, &context);
    // まとめて直す経路を、実際に通っていること（行が全部 ASCII の印なら、通らない）。
    assert!(old.line_count() > 0, "{context}");
}

#[test]
fn each_kind_of_row_gives_the_same_logical_lines() {
    for (i, shape) in SHAPES.iter().enumerate() {
        for round in 0..6u64 {
            compare_on_rows(0x1000 + i as u64 * 16 + round, &[*shape], 400, 1024);
        }
    }
}

#[test]
fn mixed_kinds_of_rows_give_the_same_logical_lines() {
    for seed in 0..40u64 {
        let block_bytes = [512usize, 2048, 64 * 1024][seed as usize % 3];
        compare_on_rows(0x2000 + seed, &SHAPES, 600, block_bytes);
    }
}

#[test]
fn scratch_is_counted_and_released() {
    // まとめて直す方法は、スタイルの変わり目を作業用の領域に受け取る。この領域は、確保量に数え、
    // 落ち着いたときに手放す。大きさは、1 行のスタイルの変わり目の数で決まり、行数では増えない。
    let mut table = StyleTable::new();
    let styles = style_pool(&mut table);
    let cols = 160usize;
    // 1 セルごとにスタイルが変わる行。変わり目は cols - 1 個ある。
    let mut b = RowBuilder::new(cols);
    for i in 0..cols {
        let c = if i % 2 == 0 { 'ｶ' } else { 'ﾅ' };
        assert!(b.put(c, false, styles[2 + i % 2]));
    }
    let (cells, meta, extra) = b.finish(false);

    let mut old = History::new(config(Convert::PerCell, 64 * 1024, usize::MAX));
    let mut new = History::new(config(Convert::Bulk, 64 * 1024, usize::MAX));
    assert_eq!(new.scratch_bytes(), 0);
    for _ in 0..50 {
        old.push_row(&cells, meta, extra.as_ref(), &table);
        new.push_row(&cells, meta, extra.as_ref(), &table);
    }
    assert_eq!(new.stats().bulk_rows, 50);

    // 1 セルずつ直す方法は、作業用の領域を使わない。
    assert_eq!(old.scratch_bytes(), 0);
    // まとめて直す方法は、変わり目の数だけ使う。1 つ 8 バイトで、確保の単位で切り上がる。
    let scratch = new.scratch_bytes();
    assert!(scratch >= (cols - 1) * 8, "scratch={scratch}");
    assert!(scratch <= cols.next_power_of_two() * 8, "scratch={scratch}");
    // 確保量の差は、作業用の領域だけである。内訳にも含まれる。
    assert_eq!(new.total_bytes(), old.total_bytes() + scratch);
    assert_eq!(new.memory().total, new.total_bytes());
    assert_eq!(new.memory().overhead, old.memory().overhead + scratch);
    assert_eq!(old.debug_checksum(), new.debug_checksum());

    // 行を足し続けても、作業用の領域は伸びない。
    for _ in 0..50 {
        new.push_row(&cells, meta, extra.as_ref(), &table);
    }
    assert_eq!(new.scratch_bytes(), scratch);

    // 落ち着いたときに手放す。保存したデータは変わらない。
    let checksum = new.debug_checksum();
    new.trim();
    assert_eq!(new.scratch_bytes(), 0);
    assert_eq!(new.debug_checksum(), checksum);
    // 手放した後も、次の行は直せる。
    new.push_row(&cells, meta, extra.as_ref(), &table);
    assert_eq!(new.stats().bulk_rows, 101);
}

#[test]
fn well_formed_rows_become_their_characters() {
    // 端末が作る並びの行では、できた文字列が、書いた文字をそのまま並べたものになる。
    // 2 つの方法を比べるだけでなく、まとめて直した結果そのものを確かめる。
    let mut rng = Rng::new(0xB01C);
    let table = StyleTable::new();
    for _ in 0..300 {
        let cols = rng.range(4, 120);
        let mut b = RowBuilder::new(cols);
        let mut expected = String::new();
        let mut cells = 0u32;
        for _ in 0..rng.below(cols) {
            let c = random_char(&mut rng, 40);
            if b.put(c, is_wide(c), 0) {
                expected.push(c);
                cells += if is_wide(c) { 2 } else { 1 };
            }
        }
        let (row, meta, extra) = b.finish(true);
        let mut h = History::new(config(Convert::Bulk, 64 * 1024, usize::MAX));
        h.push_row(&row, meta, extra.as_ref(), &table);
        // 折り返した行なので、右端までの何も書かれていないセルは空白になる。
        let pad = cols as u32 - cells;
        expected.extend(std::iter::repeat_n(' ', pad as usize));
        assert_eq!(h.open_cells(), cols as u32);
        let id = h.open_line_id().expect("開いた行がある");
        assert_eq!(h.line_text(id).as_deref(), Some(expected.as_str()));
        // 端末が作る並びの行は、1 セルずつ直す経路に任せない。
        assert_eq!(h.stats().per_cell_rows, 0);
        assert_eq!(h.stats().bulk_rows, u64::from(!expected.is_ascii()));
    }
}

#[test]
fn terminal_output_takes_the_bulk_path() {
    // 端末に流した出力では、結合文字を含む行を除いて、全部の行をまとめて直す。
    let mut rng = Rng::new(0xFA57);
    let mut t = Terminal::new(40, 6, config(Convert::Bulk, 4096, 0));
    for _ in 0..2000 {
        let n = rng.below(120);
        let ascii = *rng.pick(&[0usize, 30, 80]);
        t.feed(random_text(&mut rng, n, ascii, false).as_bytes());
        if rng.chance(30) {
            t.feed(format!("\x1b[38;5;{}m", rng.below(256)).as_bytes());
        }
        t.feed(b"\r\n");
    }
    let s = *t.history().stats();
    assert!(s.bulk_rows > 1000, "bulk_rows={}", s.bulk_rows);
    assert_eq!(s.per_cell_rows, 0);

    // 結合文字を含む行は、1 セルずつ直す。
    t.feed("e\u{0301}を含む行\r\n".as_bytes());
    for _ in 0..6 {
        t.feed(b"\r\n");
    }
    assert_eq!(t.history().stats().per_cell_rows, 1);

    // 1 セルずつ直す設定では、まとめて直す経路を通らない。
    let mut old = Terminal::new(40, 6, config(Convert::PerCell, 4096, 0));
    old.feed("日本語の行\r\n".repeat(20).as_bytes());
    assert_eq!(old.history().stats().bulk_rows, 0);
    assert!(old.history().stats().per_cell_rows > 0);
}

// ---------------------------------------------------------------------------
// 端末に出力を流す
// ---------------------------------------------------------------------------

/// 文字、色の指定、消去、カーソルの移動を混ぜた出力を作る。
fn random_output(rng: &mut Rng, out: &mut Vec<u8>) {
    match rng.below(20) {
        0..=7 => {
            let n = rng.below(80);
            let ascii = *rng.pick(&[0usize, 20, 60, 95, 100]);
            let combining = rng.chance(25);
            out.extend_from_slice(random_text(rng, n, ascii, combining).as_bytes());
        }
        8..=10 => out.extend_from_slice(b"\r\n"),
        11 => out.extend_from_slice(format!("\x1b[38;5;{}m", rng.below(256)).as_bytes()),
        12 => out.extend_from_slice(
            format!(
                "\x1b[{};48;2;{};{};0m",
                rng.range(1, 9),
                rng.below(256),
                rng.below(256)
            )
            .as_bytes(),
        ),
        13 => out.extend_from_slice(b"\x1b[0m"),
        // 行末までの消去と、行全体の消去（背景色が付いていることがある）。
        14 => out.extend_from_slice(rng.pick(&[&b"\x1b[K"[..], b"\x1b[2K", b"\x1b[1K"])),
        // カーソルを右へ動かすと、何も書かれていないセルが途中に残る。
        15 => out.extend_from_slice(format!("\x1b[{}C", rng.range(1, 12)).as_bytes()),
        16 => out.extend_from_slice(format!("\x1b[{}D", rng.range(1, 12)).as_bytes()),
        17 => out.extend_from_slice(format!("\x1b[{}X", rng.range(1, 6)).as_bytes()),
        18 => out.extend_from_slice(rng.pick(&[
            &b"\x08"[..],
            b"\r",
            b"\x1b[A",
            b"\x1b[?7l",
            b"\x1b[?7h",
        ])),
        _ => {
            // 全角文字だけの長い行。右端の詰め物を作りやすい。
            let n = rng.range(20, 200);
            out.extend_from_slice(random_text(rng, n, 0, false).as_bytes());
        }
    }
}

#[test]
fn terminals_with_both_paths_stay_identical() {
    for seed in 0..60u64 {
        let mut rng = Rng::new(0x3000 + seed);
        let cols = rng.range(2, 140);
        let rows = rng.range(1, 12);
        let block_bytes = [512usize, 4096][seed as usize % 2];
        let mut old = Terminal::new(cols, rows, config(Convert::PerCell, block_bytes, 0));
        let mut new = Terminal::new(cols, rows, config(Convert::Bulk, block_bytes, 0));
        let mut chunk = Vec::new();
        for step in 0..400 {
            chunk.clear();
            for _ in 0..rng.range(1, 6) {
                random_output(&mut rng, &mut chunk);
            }
            old.feed(&chunk);
            new.feed(&chunk);
            if rng.chance(2) {
                let (c, r) = (rng.range(2, 140), rng.range(1, 12));
                old.resize(c, r);
                new.resize(c, r);
            }
            if step % 50 == 49 {
                let context = format!("seed={seed} step={step}");
                assert_same_state(old.history(), new.history(), &context);
            }
        }
        let context = format!("seed={seed}");
        assert_eq!(old.debug_dump(), new.debug_dump(), "{context}");
        assert_same_lines(old.history_mut(), new.history_mut(), &context);
        old.history_mut().drop_cache();
        new.history_mut().drop_cache();
        assert_same_state(old.history(), new.history(), &context);
        assert!(old.history().line_count() > 0, "{context}");
    }
}

#[test]
fn wide_character_at_the_right_edge_gives_the_same_line() {
    // 幅 9 で、全角文字が右端に入り切らない並びを流す。詰め物は論理行に残らない。
    for convert in [Convert::PerCell, Convert::Bulk] {
        let mut t = Terminal::new(9, 3, config(convert, 4096, 0));
        t.feed("abcdefgh漢字のあとも続く長い行です\r\n".as_bytes());
        t.feed("\x1b[31m色つき\x1b[0mの行  \r\n".as_bytes());
        for _ in 0..4 {
            t.feed(b"\r\n");
        }
        let first = t.history().first_id();
        // 1 行目は、右端の詰め物を挟まずにつながる。
        assert_eq!(
            t.history_mut().line_text(first).as_deref(),
            Some("abcdefgh漢字のあとも続く長い行です"),
            "{convert:?}"
        );
        // 2 行目は、アプリが書いた行末の空白を保つ。
        assert_eq!(
            t.history_mut().line_text(first + 1).as_deref(),
            Some("色つきの行  "),
            "{convert:?}"
        );
        let spans = t
            .history_mut()
            .with_line(first + 1, |v| v.resolved_spans())
            .expect("行がある");
        assert_eq!(spans.len(), 1, "{convert:?}");
        assert_eq!(spans[0].0.fg, Color::indexed(1), "{convert:?}");
        // 「色つき」は全角 3 文字で、6 セルを占める。
        assert_eq!(spans[0].1, 6, "{convert:?}");
    }
}
