//! 履歴。
//!
//! 画面から流れ出た行を、ソフトラップでつながったぶんごとに 1 つの論理行にまとめ、
//! 64 KiB 前後のブロックに詰める。書き終えたブロックは LZ4 で圧縮し、端末ごとの記録に書き足して持つ。
//!
//! - 論理行は、UTF-8 の文字列と、連長で持つスタイルの区間と、印（出力されたときの幅など）を持つ。
//! - 論理行には通し番号を振る。古い行を捨てても、番号は詰め直さない。
//! - 幅を変えても、ここに保存したデータは書き換えない。表示する行だけを、そのときの幅で折り返す。
//! - 上限は、実際に確保しているバイト数で数える。超えたら古いブロックから捨てる。
//!
//! スレッドは作らない。圧縮は `CompressJob` として取り出せるので、呼び出し側が別のスレッドで
//! 実行して結果を戻せる。取り出されないまま圧縮待ちが増えたら、追記の経路が自分で圧縮する。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::bulk;
use crate::cell::Cell;
use crate::clusters::{Cluster, Clusters};
use crate::convert::{self, StyleRun};
use crate::row::{RowExtra, RowMeta, row_flag, row_take_len};
use crate::style::{Style, StyleMap, StyleTable};
use crate::term::TextPos;
use crate::wrap::{self, RowSeg, Wrap};

mod packed;

use packed::{PackedLog, PackedRef};

/// 端末ごとの上限の既定値（設計文書の案）。
pub const DEFAULT_BUDGET_BYTES: usize = 16 * 1024 * 1024;
/// ブロックの大きさの目安。
pub const DEFAULT_BLOCK_BYTES: usize = 64 * 1024;
/// 1 つの論理行に入れるセル数の上限。超える行は区切り、「続き」の印でつなぐ。
///
/// 区切る所は、画面で折り返すときに決める（[`crate::row::row_flag::SPLIT`]）。画面にある間と履歴へ
/// 移った後で、行の番号が変わらないようにするためである。
pub const MAX_LINE_CELLS: u32 = 16 * 1024;

/// 画面の行を論理行へ直す方法。どれを選んでも、できる論理行は同じである。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Convert {
    /// 文字の種類ごとにまとめて直す（既定）。
    #[default]
    Bulk,
    /// 1 セルずつ直す。まとめて直す方法を入れる前の方法で、速さを比べるために残してある。
    PerCell,
    /// 計測用。文字列も区間も作らず、行の索引だけを足す。履歴の中身は正しくならない。
    #[doc(hidden)]
    ProbeIndexOnly,
    /// 計測用。1 セルずつ直すが、スタイルの区間を作らない。履歴の中身は正しくならない。
    #[doc(hidden)]
    ProbePerCellNoSpans,
}

/// 履歴の設定。
#[derive(Clone, Copy, Debug)]
pub struct HistoryConfig {
    /// 履歴に使ってよいバイト数。0 なら履歴を持たない。
    pub budget_bytes: usize,
    /// 1 ブロックの大きさの目安。
    pub block_bytes: usize,
    /// 書き終えたブロックのうち、圧縮せずに置く直近の数。
    pub keep_raw: usize,
    /// 圧縮を待たせてよいブロックの数。超えたら、追記の経路がその場で圧縮する。
    /// `usize::MAX` にすると、追記の経路では圧縮しない。
    pub max_pending: usize,
    /// 展開したブロックを手元に残す数。
    pub cache_blocks: usize,
    /// 使い終えたブロックの入れ物を、次の書き込み用に取っておく数。0 なら毎回確保し直す。
    ///
    /// 既定は 0。計測では、取っておいても速さは変わらなかった（RESULTS.md の A）。
    /// 取っておくと、出力が続いている間の確保量が、入れ物の数だけ増える。
    pub spare_blocks: usize,
    /// ASCII だけでない行を、論理行へ直す方法。
    pub convert: Convert,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        HistoryConfig {
            budget_bytes: DEFAULT_BUDGET_BYTES,
            block_bytes: DEFAULT_BLOCK_BYTES,
            keep_raw: 2,
            max_pending: 0,
            cache_blocks: 4,
            spare_blocks: 0,
            convert: Convert::default(),
        }
    }
}

impl HistoryConfig {
    /// 履歴を持たない設定。
    pub fn disabled() -> Self {
        HistoryConfig {
            budget_bytes: 0,
            ..Self::default()
        }
    }

    /// 上限だけを変えた設定。
    pub fn with_budget(budget_bytes: usize) -> Self {
        HistoryConfig {
            budget_bytes,
            ..Self::default()
        }
    }
}

/// 論理行の印。
pub mod line_flag {
    /// 文字列が ASCII だけでできている。セルの位置とバイトの位置が一致する。
    pub const ASCII: u16 = 1 << 0;
    /// 長すぎて区切った行の続き。前の行との間に改行は無い。
    pub const CONT: u16 = 1 << 1;
    /// 長すぎて、この行の後で区切った。画面で続きを消していなければ、次の行に `CONT` がある。
    pub const SPLIT: u16 = 1 << 2;
}

/// ブロックの中の、論理行 1 つの索引（12 バイト）。開始位置は、前の行の終了位置である。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct LineEntry {
    pub text_end: u32,
    pub span_end: u32,
    /// 出力されたときの画面の幅。
    pub out_width: u16,
    pub flags: u16,
}

/// スタイルの区間（4 バイト）。「このスタイルが何セル続く」を表す。
///
/// 行の最後まで既定のスタイルが続く部分は、区間を置かずに省く。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Span {
    /// ブロックの中のスタイルの表への番号。
    pub style: u16,
    pub len: u16,
}

/// 展開した状態のブロック。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BlockData {
    pub clusters: Vec<Cluster>,
    /// 最初の論理行の通し番号。
    pub first_id: u64,
    pub text: Vec<u8>,
    pub lines: Vec<LineEntry>,
    pub spans: Vec<Span>,
    /// このブロックで使うスタイルの表。0 番は既定のスタイル。
    pub styles: Vec<Style>,
}

impl BlockData {
    fn with_capacity(first_id: u64, text: usize, lines: usize, spans: usize) -> Self {
        BlockData {
            first_id,
            clusters: Vec::new(),
            text: Vec::with_capacity(text),
            lines: Vec::with_capacity(lines),
            spans: Vec::with_capacity(spans),
            styles: vec![Style::default()],
        }
    }

    /// 実際に確保しているバイト数。
    pub fn allocated_bytes(&self) -> usize {
        self.text.capacity()
            + self.clusters.capacity() * std::mem::size_of::<Cluster>()
            + self.lines.capacity() * std::mem::size_of::<LineEntry>()
            + self.spans.capacity() * std::mem::size_of::<Span>()
            + self.styles.capacity() * std::mem::size_of::<Style>()
    }

    /// 中身が使っているバイト数。ブロックを閉じる判定に使う。
    pub fn used_bytes(&self) -> usize {
        self.text.len()
            + self.clusters.len() * std::mem::size_of::<Cluster>()
            + self.lines.len() * std::mem::size_of::<LineEntry>()
            + self.spans.len() * std::mem::size_of::<Span>()
            + self.styles.len() * std::mem::size_of::<Style>()
    }

    /// ブロックの中の `index` 番目の論理行。
    pub fn line(&self, index: usize) -> LineView<'_> {
        let entry = self.lines[index];
        let (text_start, span_start) = if index == 0 {
            (0, 0)
        } else {
            let prev = self.lines[index - 1];
            (prev.text_end as usize, prev.span_end as usize)
        };
        let bytes = &self.text[text_start..entry.text_end as usize];
        let text = match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                debug_assert!(false, "履歴の文字列が UTF-8 として正しくない");
                std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or("")
            }
        };
        LineView {
            id: self.first_id + index as u64,
            clusters: Clusters::new(&self.clusters).range(text_start as u32, entry.text_end),
            text,
            spans: &self.spans[span_start..entry.span_end as usize],
            styles: &self.styles,
            out_width: entry.out_width,
            flags: entry.flags,
        }
    }
}

/// 論理行 1 つを読むための参照。
#[derive(Clone, Copy, Debug)]
pub struct LineView<'a> {
    pub clusters: Clusters<'a>,
    /// 通し番号。
    pub id: u64,
    pub text: &'a str,
    pub spans: &'a [Span],
    /// `spans` の番号が指す表。
    pub styles: &'a [Style],
    pub out_width: u16,
    pub flags: u16,
}

impl LineView<'_> {
    #[inline]
    pub fn is_ascii(&self) -> bool {
        self.flags & line_flag::ASCII != 0
    }

    fn row_count(&self, width: u16) -> u32 {
        if self.clusters.is_empty() {
            wrap::row_count(self.text, self.is_ascii(), width)
        } else {
            Wrap::new(self.text, false, width)
                .with_clusters(self.clusters)
                .count() as u32
        }
    }

    /// 前の論理行の続きか（長すぎて区切った行）。
    #[inline]
    pub fn continues_previous(&self) -> bool {
        self.flags & line_flag::CONT != 0
    }

    /// 長すぎて、この行の後で区切ったか。続きがあるかは、次の行の [`Self::continues_previous`] で確かめる。
    #[inline]
    pub fn is_split(&self) -> bool {
        self.flags & line_flag::SPLIT != 0
    }

    /// スタイルの区間を、番号ではなくスタイルそのものにして返す。
    pub fn resolved_spans(&self) -> Vec<(Style, u16)> {
        self.spans
            .iter()
            .map(|s| {
                (
                    self.styles
                        .get(usize::from(s.style))
                        .copied()
                        .unwrap_or_default(),
                    s.len,
                )
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// ブロックの直列化
// ---------------------------------------------------------------------------

const FORMAT_VERSION: u8 = 2;

/// 直列化したブロックを読めなかった。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    Truncated,
    BadVersion,
    Inconsistent,
    Lz4,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Result<u64, CodecError> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = *self.buf.get(self.pos).ok_or(CodecError::Truncated)?;
            self.pos += 1;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err(CodecError::Inconsistent);
            }
        }
    }

    fn count(&mut self) -> Result<usize, CodecError> {
        let v = self.varint()?;
        // 件数は、残りのバイト数を超えない。壊れた入力で巨大な確保をしないための確認。
        if v > self.buf.len() as u64 {
            return Err(CodecError::Inconsistent);
        }
        Ok(v as usize)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        let s = self.buf.get(self.pos..end).ok_or(CodecError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
}

/// ブロックを、圧縮に向いた並びのバイト列にする。
///
/// 行ごとの値を種類別にまとめ（長さ、区間の数、印）、位置ではなく長さで書く。
/// 同じ値が並ぶので、LZ4 がよく縮める。
pub fn encode_block(block: &BlockData, out: &mut Vec<u8>) {
    out.push(FORMAT_VERSION);
    put_varint(out, block.lines.len() as u64);
    put_varint(out, block.spans.len() as u64);
    put_varint(out, block.styles.len() as u64);
    put_varint(out, block.text.len() as u64);

    let mut prev = 0u32;
    for l in &block.lines {
        put_varint(out, u64::from(l.text_end - prev));
        prev = l.text_end;
    }
    prev = 0;
    for l in &block.lines {
        put_varint(out, u64::from(l.span_end - prev));
        prev = l.span_end;
    }
    // 幅は、前の行から変わったときだけ書く。変わったかどうかは、印の最下位ビットに入れる。
    let mut prev_width = 0u16;
    for l in &block.lines {
        let changed = u64::from(l.out_width != prev_width);
        put_varint(out, (u64::from(l.flags) << 1) | changed);
        prev_width = l.out_width;
    }
    prev_width = 0;
    for l in &block.lines {
        if l.out_width != prev_width {
            put_varint(out, u64::from(l.out_width));
            prev_width = l.out_width;
        }
    }
    for s in &block.spans {
        put_varint(out, u64::from(s.style));
    }
    for s in &block.spans {
        put_varint(out, u64::from(s.len));
    }
    for st in &block.styles {
        st.encode(out);
    }
    put_varint(out, block.clusters.len() as u64);
    let mut previous = 0;
    for unit in &block.clusters {
        put_varint(out, u64::from(unit.byte - previous));
        previous = unit.byte;
        out.push(unit.len);
        out.push(unit.width);
    }
    out.extend_from_slice(&block.text);
}

/// `encode_block` の逆。確保量は中身にちょうど合わせる。
pub fn decode_block(first_id: u64, data: &[u8]) -> Result<BlockData, CodecError> {
    let mut decoder = BlockDecoder::default();
    decode_into(&mut decoder, first_id, data)?;
    Ok(decoder.block)
}

/// 範囲を読む間だけ、展開先と幅の差分を示す配列を使い回す。
#[derive(Default)]
struct BlockDecoder {
    block: BlockData,
    changed: Vec<bool>,
}

fn prepare_buffer<T>(buf: &mut Vec<T>, len: usize) {
    buf.clear();
    if buf.capacity() == 0 {
        // 1 回だけ展開してキャッシュに置く場合は余分に確保しない。
        buf.reserve_exact(len);
    } else {
        buf.reserve(len);
    }
}

fn decode_into(decoder: &mut BlockDecoder, first_id: u64, data: &[u8]) -> Result<(), CodecError> {
    let mut r = Reader { buf: data, pos: 0 };
    if *r.bytes(1)?.first().ok_or(CodecError::Truncated)? != FORMAT_VERSION {
        return Err(CodecError::BadVersion);
    }
    let n_lines = r.count()?;
    let n_spans = r.count()?;
    let n_styles = r.count()?;
    let text_len = r.count()?;

    let BlockDecoder { block, changed } = decoder;
    let lines = &mut block.lines;
    prepare_buffer(lines, n_lines);
    let mut acc = 0u64;
    for _ in 0..n_lines {
        acc = acc
            .checked_add(r.varint()?)
            .ok_or(CodecError::Inconsistent)?;
        if acc > text_len as u64 {
            return Err(CodecError::Inconsistent);
        }
        lines.push(LineEntry {
            text_end: acc as u32,
            span_end: 0,
            out_width: 0,
            flags: 0,
        });
    }
    if n_lines > 0 && acc != text_len as u64 {
        return Err(CodecError::Inconsistent);
    }
    acc = 0;
    for l in lines.iter_mut() {
        acc = acc
            .checked_add(r.varint()?)
            .ok_or(CodecError::Inconsistent)?;
        if acc > n_spans as u64 {
            return Err(CodecError::Inconsistent);
        }
        l.span_end = acc as u32;
    }
    if n_lines > 0 && acc != n_spans as u64 {
        return Err(CodecError::Inconsistent);
    }
    prepare_buffer(changed, n_lines);
    for l in lines.iter_mut() {
        let v = r.varint()?;
        l.flags = u16::try_from(v >> 1).map_err(|_| CodecError::Inconsistent)?;
        changed.push(v & 1 != 0);
    }
    let mut width = 0u16;
    for (l, &c) in lines.iter_mut().zip(changed.iter()) {
        if c {
            width = u16::try_from(r.varint()?).map_err(|_| CodecError::Inconsistent)?;
        }
        l.out_width = width;
    }

    let spans = &mut block.spans;
    prepare_buffer(spans, n_spans);
    for _ in 0..n_spans {
        let style = u16::try_from(r.varint()?).map_err(|_| CodecError::Inconsistent)?;
        if usize::from(style) >= n_styles {
            return Err(CodecError::Inconsistent);
        }
        spans.push(Span { style, len: 0 });
    }
    for s in spans {
        s.len = u16::try_from(r.varint()?).map_err(|_| CodecError::Inconsistent)?;
    }

    let styles = &mut block.styles;
    prepare_buffer(styles, n_styles);
    for _ in 0..n_styles {
        let raw: &[u8; Style::ENCODED_LEN] = r
            .bytes(Style::ENCODED_LEN)?
            .try_into()
            .map_err(|_| CodecError::Truncated)?;
        styles.push(Style::decode(raw));
    }

    let count = r.count()?;
    prepare_buffer(&mut block.clusters, count);
    let mut byte = 0u32;
    for _ in 0..count {
        let delta = u32::try_from(r.varint()?).map_err(|_| CodecError::Inconsistent)?;
        byte = byte.checked_add(delta).ok_or(CodecError::Inconsistent)?;
        let pair = r.bytes(2)?;
        block.clusters.push(Cluster {
            byte,
            len: pair[0],
            width: pair[1],
        });
    }
    let text = r.bytes(text_len)?;
    let utf8 = std::str::from_utf8(text).map_err(|_| CodecError::Inconsistent)?;
    if r.pos != data.len() {
        return Err(CodecError::Inconsistent);
    }
    let mut units = block.clusters.iter().peekable();
    let mut end = 0;
    // 行の境目が文字の途中に来ていないことも確かめる。
    for l in lines {
        let at = l.text_end as usize;
        if at < text.len() && (text[at] & 0xC0) == 0x80 {
            return Err(CodecError::Inconsistent);
        }
        while let Some(unit) = units.next_if(|c| c.byte < l.text_end) {
            let start = unit.byte as usize;
            let stop = start + usize::from(unit.len);
            if start < end
                || stop > at
                || unit.len == 0
                || usize::from(unit.len) > RowExtra::MAX_CLUSTER_BYTES
                || !(1..=2).contains(&unit.width)
                || utf8.get(start..stop).is_none()
                || l.flags & line_flag::ASCII != 0
            {
                return Err(CodecError::Inconsistent);
            }
            end = stop;
        }
    }
    if units.next().is_some() {
        return Err(CodecError::Inconsistent);
    }
    prepare_buffer(&mut block.text, text_len);
    block.text.extend_from_slice(text);
    block.first_id = first_id;
    Ok(())
}

thread_local! {
    /// 直列化した中身と、圧縮後のひと続きのバイト列を置く作業バッファ。圧縮と展開の両方で使う。
    /// スレッドごとに 1 組で、端末の数には比例しない。
    static SCRATCH: RefCell<(Vec<u8>, Vec<u8>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

/// 呼び出したスレッドの作業バッファを手放す。仕事がしばらく無いスレッドで呼ぶ。
pub fn release_scratch() {
    SCRATCH.take();
}

/// ブロックを直列化して LZ4 で圧縮する。返り値は、圧縮後のバイト列と、圧縮前の長さ。
///
/// 圧縮後のバイト列は、記録に写すまで待つことがあるので、余分な容量を持たせない。
fn pack_block(block: &BlockData) -> (Box<[u8]>, u32) {
    SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (plain, packed) = &mut *guard;
        plain.clear();
        encode_block(block, plain);
        let need = lz4_flex::block::get_maximum_output_size(plain.len());
        if packed.len() < need {
            packed.resize(need, 0);
        }
        // 出力先は最大の長さで確保してあるので、失敗しない。
        let n = lz4_flex::block::compress_into(plain, packed)
            .expect("LZ4 の出力先は最大の長さで確保している");
        (packed[..n].into(), plain.len() as u32)
    })
}

/// 記録に書いたブロックを読む。`pack_block` の逆。
fn unpack_into(
    decoder: &mut BlockDecoder,
    first_id: u64,
    log: &PackedLog,
    at: &PackedRef,
) -> Result<(), CodecError> {
    SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (plain, joined) = &mut *guard;
        let len = at.plain_len as usize;
        if plain.len() < len {
            plain.resize(len, 0);
        }
        let plain = &mut plain[..len];
        let n = lz4_flex::block::decompress_into(log.read(at, joined), plain)
            .map_err(|_| CodecError::Lz4)?;
        if n != len {
            return Err(CodecError::Lz4);
        }
        decode_into(decoder, first_id, plain)
    })
}

// ---------------------------------------------------------------------------
// 圧縮の受け渡し
// ---------------------------------------------------------------------------

/// 圧縮待ちのブロック 1 つ。どのスレッドで `run` してもよい。
pub struct CompressJob {
    seq: u64,
    data: Arc<BlockData>,
}

/// A queue belongs to one history. Rejected jobs run on the caller.
pub trait CompressionQueue:
    Send + Sync + std::panic::RefUnwindSafe + std::panic::UnwindSafe
{
    fn submit(&mut self, job: CompressJob) -> Result<(), CompressJob>;
    /// Take a block of a history that stopped growing. It can wait, so leave
    /// the queue free for histories that are still growing.
    fn submit_idle(&mut self, job: CompressJob) -> Result<(), Refused>;
    fn try_recv(&mut self) -> Option<Compressed>;
}

/// Why a queue did not take an idle block.
pub enum Refused {
    /// Other blocks are waiting. Offer it again later.
    Busy(CompressJob),
    /// Nothing will ever run it. The block stays as it is.
    Never(CompressJob),
}

impl CompressJob {
    pub fn bytes(&self) -> usize {
        raw_bytes(&self.data)
    }

    /// 圧縮する。
    pub fn run(self) -> Compressed {
        let (data, plain_len) = pack_block(&self.data);
        Compressed {
            seq: self.seq,
            data,
            plain_len,
        }
    }
}

/// 圧縮の結果。`History::install_compressed` に戻す。
pub struct Compressed {
    seq: u64,
    data: Box<[u8]>,
    plain_len: u32,
}

// ---------------------------------------------------------------------------
// 表示用の出力
// ---------------------------------------------------------------------------

/// 履歴の中の位置。論理行の通し番号と、その行をある幅で折り返したときの何行目か。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViewPos {
    pub line: u64,
    pub row: u32,
}

/// 表示上の 1 行。文字列とスタイルは `ViewRows` の中の範囲で指す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub line: u64,
    pub row: u32,
    pub text_start: u32,
    pub text_end: u32,
    pub span_start: u32,
    pub span_end: u32,
    /// 論理行の先頭から数えたセルの位置。
    pub cell_start: u32,
    pub cells: u16,
    /// 全角文字が入り切らず、右端を 1 セル空けたか。
    pub pad: bool,
    /// 次の表示行へ続くか。
    pub wraps: bool,
}

/// 表示用のスタイルの区間。番号ではなくスタイルそのものを持つ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewSpan {
    pub style: Style,
    pub cells: u16,
}

/// 表示先頭の論理行内での位置。書式は表示の先頭行を読み終えた時点の区間。
#[derive(Clone, Copy, Debug)]
struct PageStart {
    generation: u64,
    first_id: u64,
    line: u64,
    row: u32,
    width: u16,
    byte: u32,
    cell: u32,
    span: u32,
    span_start: u32,
}

/// 結合文字か折り返しがある画面でだけ確保する。
#[derive(Default, Debug)]
struct ViewExtra {
    clusters: Vec<Cluster>,
    start: Option<PageStart>,
    previous: Vec<ViewRow>,
}

/// 表示行をまとめて受け取る入れ物。使い回せる。
#[derive(Default, Debug)]
pub struct ViewRows {
    pub text: String,
    extra: Option<Box<ViewExtra>>,
    pub spans: Vec<ViewSpan>,
    pub rows: Vec<ViewRow>,
}

impl ViewRows {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.spans.clear();
        if let Some(extra) = &mut self.extra {
            extra.clusters.clear();
            // 次の読み出しまで表示行の位置を残す。行の配列は移すだけで複製しない。
            if extra.start.is_some() && !self.rows.is_empty() {
                extra.previous = std::mem::take(&mut self.rows);
            }
        }
        self.rows.clear();
    }

    fn take_start(&mut self, from: ViewPos, width: u16, history: &History) -> Option<PageStart> {
        let extra = self.extra.as_mut()?;
        let mut start = extra.start.take()?;
        if !self.rows.is_empty() {
            // 既存の表示行へ追記するときは幅や読み出し元が混在し得る。
            extra.previous.clear();
            return None;
        }
        self.rows = std::mem::take(&mut extra.previous);
        let target = from
            .row
            .checked_sub(start.row)
            .and_then(|i| self.rows.get(i as usize))
            .copied();
        self.rows.clear();
        let target = target?;
        if start.generation != history.generation
            || start.width != width
            || start.line != from.line
            || target.line != from.line
            || target.row != from.row
            || from.row <= start.row
        {
            return None;
        }
        // text_start は前画面の先頭からの距離。cell_start は破棄した桁も含む。
        let cell = target
            .cell_start
            .checked_sub(history.first_cell(from.line))?;
        if cell <= start.cell || target.text_start == 0 {
            return None;
        }
        start.byte = start.byte.checked_add(target.text_start)?;
        start.cell = cell;
        Some(start)
    }

    pub fn row_text(&self, index: usize) -> &str {
        let r = &self.rows[index];
        &self.text[r.text_start as usize..r.text_end as usize]
    }

    pub fn row_cells(&self, index: usize) -> impl Iterator<Item = (&str, u8)> {
        let r = &self.rows[index];
        Clusters::new(self.extra.as_ref().map_or(&[], |e| e.clusters.as_slice()))
            .range(r.text_start, r.text_end)
            .cells(self.row_text(index))
    }

    pub fn row_spans(&self, index: usize) -> &[ViewSpan] {
        let r = &self.rows[index];
        &self.spans[r.span_start as usize..r.span_end as usize]
    }

    /// `first` は、`view` の文字が始まる桁。
    fn push(
        &mut self,
        view: &LineView<'_>,
        first: u32,
        row: u32,
        seg: RowSeg,
        cursor: &mut SpanCursor<'_>,
    ) {
        let text_start = self.text.len() as u32;
        if !view.clusters.is_empty() {
            view.clusters.range(seg.byte_start, seg.byte_end).append_to(
                &mut self.extra.get_or_insert_default().clusters,
                self.text.len(),
            );
        }
        self.text
            .push_str(&view.text[seg.byte_start as usize..seg.byte_end as usize]);
        let span_start = self.spans.len() as u32;
        cursor.emit(seg.cell_start, u32::from(seg.cells), &mut self.spans);
        self.rows.push(ViewRow {
            line: view.id,
            row,
            text_start,
            text_end: self.text.len() as u32,
            span_start,
            span_end: self.spans.len() as u32,
            cell_start: first + seg.cell_start,
            cells: seg.cells,
            pad: seg.pad,
            wraps: seg.wraps,
        });
    }
}

/// 論理行のスタイルの区間を、セルの位置の順にたどる。
struct SpanCursor<'a> {
    spans: &'a [Span],
    styles: &'a [Style],
    index: usize,
    /// `spans[index]` が始まるセルの位置。
    start: u32,
}

impl<'a> SpanCursor<'a> {
    fn new(view: &LineView<'a>) -> Self {
        SpanCursor {
            spans: view.spans,
            styles: view.styles,
            index: 0,
            start: 0,
        }
    }

    /// セルの範囲 `[from, from + cells)` にかかる区間を `out` へ足す。
    fn emit(&mut self, from: u32, cells: u32, out: &mut Vec<ViewSpan>) {
        let first = out.len();
        let end = from + cells;
        let mut pos = from;
        while pos < end {
            while let Some(s) = self.spans.get(self.index) {
                if self.start + u32::from(s.len) > pos {
                    break;
                }
                self.start += u32::from(s.len);
                self.index += 1;
            }
            let (style, span_end) = match self.spans.get(self.index) {
                Some(s) => (
                    self.styles
                        .get(usize::from(s.style))
                        .copied()
                        .unwrap_or_default(),
                    self.start + u32::from(s.len),
                ),
                // 区間が尽きた後は、行末まで既定のスタイルが続く。
                None => (Style::default(), end),
            };
            let take = (span_end.min(end) - pos) as u16;
            // 同じ表示行の中で同じスタイルが続くなら、1 つの区間にまとめる。
            let mergeable = out.len() > first;
            match out.last_mut() {
                Some(last) if mergeable && last.style == style => last.cells += take,
                _ => out.push(ViewSpan { style, cells: take }),
            }
            pos += u32::from(take);
        }
    }
}

// ---------------------------------------------------------------------------
// 履歴の本体
// ---------------------------------------------------------------------------

enum Body {
    /// 圧縮していない。
    Raw(Arc<BlockData>),
    /// LZ4 で圧縮済み。中身は `History::packed` にある。
    Packed(PackedRef),
}

/// 書き終えたブロック 1 つ。
struct Slot {
    first_id: u64,
    lines: u32,
    body: Body,
    /// 圧縮を外へ渡している間は真。
    in_flight: bool,
}

impl Slot {
    /// コピーや絞り込みで、スクロールに備えたブロックやその順番を変えない。
    fn read_for_scan<'a>(
        &'a self,
        log: &PackedLog,
        cache: &'a [Arc<BlockData>],
        stats: &mut HistoryStats,
        decoder: &'a mut BlockDecoder,
    ) -> Option<&'a BlockData> {
        match &self.body {
            Body::Raw(block) => Some(block),
            Body::Packed(at) => {
                if let Some(block) = cache.iter().find(|b| b.first_id == self.first_id) {
                    stats.cache_hits += 1;
                    return Some(block);
                }
                if unpack_into(decoder, self.first_id, log, at).is_err() {
                    debug_assert!(false, "自分で圧縮したブロックを展開できない");
                    return None;
                }
                stats.unpacked += 1;
                Some(&decoder.block)
            }
        }
    }
}

/// 圧縮していないブロック 1 つにつく、表以外の確保量（`Arc` の管理部と構造体）。
const RAW_OVERHEAD: usize = std::mem::size_of::<BlockData>() + 2 * std::mem::size_of::<usize>();

/// 圧縮していないブロック 1 つのために確保しているバイト数。
fn raw_bytes(block: &BlockData) -> usize {
    block.allocated_bytes() + RAW_OVERHEAD
}

const ID_CACHE: usize = 64;

/// 件数の記録。
#[derive(Clone, Copy, Default, Debug)]
pub struct HistoryStats {
    /// 画面から受け取った行（表示上の行）の数。
    pub pushed_rows: u64,
    /// 書き終えたブロックの数。
    pub sealed_blocks: u64,
    /// 追記の経路が自分で圧縮した回数。
    pub compressed_inline: u64,
    /// 圧縮したブロックの数（追記の経路のぶんを含む）。
    pub compressed_blocks: u64,
    /// 上限を超えて捨てたブロックと論理行の数。
    pub evicted_blocks: u64,
    pub evicted_lines: u64,
    /// 展開した回数と、手元のブロックで済んだ回数。
    pub unpacked: u64,
    pub cache_hits: u64,
    /// ブロックを閉じる処理（次のブロックの確保、追記の経路での圧縮、上限を超えたぶんの破棄）に
    /// かかった時間の合計（ナノ秒）。
    pub seal_nanos: u64,
    #[cfg(feature = "measure-stages")]
    pub inline_nanos: u64,
    #[cfg(feature = "measure-stages")]
    pub conversion_sample_nanos: u64,
    #[cfg(feature = "measure-stages")]
    pub conversion_samples: u64,
    /// ASCII だけでない行のうち、まとめて直した行と、1 セルずつ直した行の数。
    pub bulk_rows: u64,
    pub per_cell_rows: u64,
}

/// 画面から受け取った行を、文字列へ直した経路ごとに分けた数。
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RowPaths {
    /// 何も書かれていない行。
    pub empty: u64,
    /// ASCII だけの行として直した行。
    pub ascii: u64,
    /// ASCII だけでない行のうち、まとめて直した行。
    pub bulk: u64,
    /// 結合文字の表を持つので、初めから 1 セルずつ直した行。
    pub per_cell: u64,
    /// まとめて直そうとして直せず、1 セルずつ直した行。
    pub bulk_fallback: u64,
    /// ASCII だけの行として扱おうとして扱えず、1 セルずつ直した行。
    pub ascii_fallback: u64,
    /// 長すぎて、履歴の側で論理行を区切った回数。画面で先に区切るので、ふつうは増えない。
    pub forced_splits: u64,
}

/// 経路ごとの数のうち、[`HistoryStats`] に無いもの。
#[derive(Clone, Copy, Default)]
struct PathCounters {
    empty_rows: u64,
    bulk_fallback_rows: u64,
    ascii_fallback_rows: u64,
    forced_splits: u64,
}

/// メモリの内訳。どれも、実際に確保しているバイト数である。
#[derive(Clone, Copy, Default, Debug)]
pub struct HistoryMemory {
    pub total: usize,
    /// 圧縮済みのブロックを書いた塊。使い切っていない所と、捨てたブロックの跡も含む。
    pub packed: usize,
    /// 書き終えたが圧縮していないブロック。
    pub raw: usize,
    /// 書き込み中のブロック。
    pub active: usize,
    /// 展開して手元に残しているブロック。
    pub cache: usize,
    /// ブロックと塊の一覧、スタイルの対応表、使い回し用に取ってある入れ物、行を直すときの作業用の領域。
    pub overhead: usize,
    pub packed_blocks: usize,
    pub raw_blocks: usize,
    /// 圧縮済みのブロックの、圧縮後の長さの合計。確保量ではないので、圧縮率はこれで求める。
    pub packed_data_bytes: usize,
    /// 圧縮済みのブロックの、圧縮前（直列化した形）の合計。
    pub packed_plain_bytes: usize,
}

/// 画面へ戻すために取り出した、開いた行。
#[derive(Debug, Default)]
pub struct OpenLine {
    pub text: String,
    pub clusters: Vec<Cluster>,
    /// スタイルと、それが続くセル数。
    pub spans: Vec<(Style, u16)>,
    pub out_width: u16,
}

/// [`History::with_block`] で最後に展開したブロックと、その入れ物。
///
/// 同じブロックを続けて借りる間は、展開し直さない。ブロックは行の番号で見分けるので、
/// 別の履歴には使い回さない。
#[derive(Default)]
pub struct BlockReader(BlockDecoder);

impl BlockReader {
    /// 持っているブロックに、`id` の論理行が入っているか。
    pub fn holds(&self, id: u64) -> bool {
        let BlockData {
            first_id, lines, ..
        } = &self.0.block;
        (*first_id..first_id + lines.len() as u64).contains(&id)
    }
}

enum Loc {
    Active(usize),
    Slot(usize, usize),
}

pub struct History {
    // 別の履歴で同じ通し番号を使っていても、表示位置を引き継がない。
    generation: u64,
    cfg: HistoryConfig,
    slots: VecDeque<Slot>,
    /// `slots[0]` の通し番号（ブロックに振る番号）。
    front_seq: u64,
    /// これより前のブロックは、圧縮済みか破棄済みである。
    raw_floor: u64,
    raw_count: usize,
    inflight: usize,
    inflight_bytes: usize,
    queue: Option<Box<dyn CompressionQueue>>,
    reserve: usize,
    active: BlockData,
    /// 書き込み中のブロックの、スタイルから番号への対応。
    active_map: StyleMap<u16>,
    /// 画面側のスタイルの番号から、ブロックの中の番号への対応（直近のぶん）。
    id_cache: [(u32, u16); ID_CACHE],
    /// 最後の論理行が、まだ画面に続きを残しているか。
    open: bool,
    /// 開いた行の、これまでのセル数と、区間で覆ったセル数。
    open_cells: u32,
    open_covered: u32,
    /// 開いた行の区間が始まる位置。
    open_span_start: u32,
    /// 次に始める論理行に「続き」の印を付けるか。
    pending_cont: bool,
    /// 続きが画面に残っている間に先頭を捨てた行と、残った文字が始まる桁。
    ///
    /// 番号も桁も振り直さない。どこかで覚えている位置は、そのまま同じ文字を指す。覚えるのは最後の
    /// 1 行だけでよい。先頭を捨てるときには、それより前の行が全部なくなる。
    cut: TextPos,
    /// 画面で区切らなかった行を、履歴で区切るセル数。ふつうは届かない。
    ///
    /// カーソルを動かして長い行どうしをつなげたときや、幅を変えた後に書き足したときは、
    /// [`MAX_LINE_CELLS`] を超えることがある。超える量は、画面 1 枚分と、幅を変えるたびに 1 行分まで。
    hard_cells: u32,
    /// 展開したブロック。先頭が最も新しく使ったもの。
    cache: Vec<Arc<BlockData>>,
    /// 中身を空にした、使い回し用のブロック。
    spare: Vec<BlockData>,
    /// 圧縮したブロックの中身。
    packed: PackedLog,
    /// 書き終えたが圧縮していないブロックに確保しているバイト数。
    bytes_raw: usize,
    bytes_cache: usize,
    /// 行を直すときに、スタイルの変わり目を受け取る作業用の領域。行をまたいで使い回す。
    style_runs: Vec<StyleRun>,
    stats: HistoryStats,
    /// 経路ごとの数のうち、`stats` に無いもの。前からある欄の並びを変えないように、末尾に置く。
    paths: PathCounters,
}

impl History {
    pub fn new(cfg: HistoryConfig) -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        History {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            packed: PackedLog::new(cfg.budget_bytes, cfg.block_bytes),
            cfg,
            slots: VecDeque::new(),
            front_seq: 0,
            raw_floor: 0,
            raw_count: 0,
            inflight: 0,
            inflight_bytes: 0,
            queue: None,
            reserve: 0,
            active: BlockData::with_capacity(0, 0, 0, 0),
            active_map: StyleMap::default(),
            id_cache: [(u32::MAX, 0); ID_CACHE],
            open: false,
            open_cells: 0,
            open_covered: 0,
            open_span_start: 0,
            pending_cont: false,
            cut: TextPos {
                line: u64::MAX,
                cell: 0,
            },
            hard_cells: MAX_LINE_CELLS,
            cache: Vec::new(),
            spare: Vec::new(),
            bytes_raw: 0,
            bytes_cache: 0,
            style_runs: Vec::new(),
            stats: HistoryStats::default(),
            paths: PathCounters::default(),
        }
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        self.cfg.budget_bytes > 0
    }

    pub fn config(&self) -> &HistoryConfig {
        &self.cfg
    }

    pub fn stats(&self) -> &HistoryStats {
        &self.stats
    }

    /// 受け取った行を、文字列へ直した経路ごとに分けた数。
    ///
    /// ASCII だけの行は、行ごとには数えていない。受け取った行から、ほかの経路の行を引いて求める。
    /// 計測用の変換（`Convert::ProbeIndexOnly`）を使った場合は、正しい値にならない。
    pub fn row_paths(&self) -> RowPaths {
        let s = &self.stats;
        let p = &self.paths;
        RowPaths {
            empty: p.empty_rows,
            ascii: s
                .pushed_rows
                .saturating_sub(p.empty_rows + s.bulk_rows + s.per_cell_rows),
            bulk: s.bulk_rows,
            per_cell: s
                .per_cell_rows
                .saturating_sub(p.bulk_fallback_rows + p.ascii_fallback_rows),
            bulk_fallback: p.bulk_fallback_rows,
            ascii_fallback: p.ascii_fallback_rows,
            forced_splits: p.forced_splits,
        }
    }

    /// 残っている最も古い論理行の番号。
    pub fn first_id(&self) -> u64 {
        self.slots
            .front()
            .map_or(self.active.first_id, |s| s.first_id)
    }

    /// 次に始まる論理行に振る番号。開いた行があれば、その次の番号になる。
    pub fn next_id(&self) -> u64 {
        self.active.first_id + self.active.lines.len() as u64
    }

    /// 持っている論理行の数。開いた行も 1 つに数える。
    pub fn line_count(&self) -> u64 {
        self.next_id() - self.first_id()
    }

    /// 論理行の、残っている最初の文字の桁。先頭を捨てた行でなければ 0 である。
    #[inline]
    pub fn first_cell(&self, id: u64) -> u32 {
        if id == self.cut.line {
            self.cut.cell
        } else {
            0
        }
    }

    /// 残った文字の先頭から数えた、`pos` の桁。捨てた文字を指していたら 0 を返す。
    pub fn cell_in_text(&self, pos: TextPos) -> u32 {
        pos.cell.saturating_sub(self.first_cell(pos.line))
    }

    /// 残っている最初の位置。これより前の位置が指していた文字は、もう無い。
    pub fn first_pos(&self) -> TextPos {
        let line = self.first_id();
        TextPos {
            line,
            cell: self.first_cell(line),
        }
    }

    /// 次に始まる論理行が、先頭を捨てた行の残りか。残りは全部、画面にある。
    pub(crate) fn next_line_is_cut(&self) -> bool {
        !self.open && self.next_id() == self.cut.line
    }

    /// 画面の先頭の行より前にある、同じ論理行のセル数。捨てた分も数える。
    pub(crate) fn cells_before_screen(&self) -> u32 {
        if self.open {
            self.open_cells
        } else {
            self.first_cell(self.next_id())
        }
    }

    /// 開いた行（続きが画面に残っている論理行）の番号。
    pub fn open_line_id(&self) -> Option<u64> {
        self.open.then(|| self.next_id() - 1)
    }

    /// 開いた行のうち、履歴へ移し終えたセルの数。捨てた分も数える。
    pub fn open_cells(&self) -> u32 {
        if self.open { self.open_cells } else { 0 }
    }

    /// 次に始まる論理行が、直前の論理行の続き（長すぎて区切った行）になるか。
    pub fn next_line_continues(&self) -> bool {
        !self.open && self.pending_cont
    }

    // ----- 追記 -----

    /// 画面の上端から出た 1 行を足す。
    ///
    /// `cells` は画面の幅ぶんのセル、`meta` はその行の情報である。行にソフトラップの印があれば、
    /// 論理行を開いたままにして、次に来る行をつなげる。
    pub fn push_row(
        &mut self,
        cells: &[Cell],
        meta: RowMeta,
        extra: Option<&RowExtra>,
        styles: &StyleTable,
    ) {
        if !self.enabled() {
            return;
        }
        self.stats.pushed_rows += 1;
        let cols = cells.len();
        let wrapped = meta.is_wrapped();
        // 履歴へ移すセルの数。折り返した行は右端まで、そうでない行は書かれた所まで。
        let n = row_take_len(cells, &meta);

        let total = self.open_cells + n as u32;
        if self.open && total > MAX_LINE_CELLS && total > self.hard_cells {
            // 長すぎる行は、ここで区切って「続き」の印でつなぐ。
            self.paths.forced_splits += 1;
            self.split_line();
        }
        if !self.open {
            let width = if meta.out_width == 0 {
                cols as u16
            } else {
                meta.out_width
            };
            self.begin_line(width);
        }

        let src = &cells[..n];
        let not_plain = row_flag::NON_ASCII | row_flag::HAS_WIDE | row_flag::HAS_EXTRA;
        if src.is_empty() {
            // 空行。文字列も区間も増えない。
            self.paths.empty_rows += 1;
        } else if self.cfg.convert == Convert::ProbeIndexOnly {
            // 計測用。索引だけを足す。
        } else if meta.flags & not_plain == 0 {
            self.append_ascii(src, extra, styles);
        } else {
            match self.cfg.convert {
                // 結合文字の表を持つ行は、1 セルずつ直す。
                Convert::Bulk if meta.flags & row_flag::HAS_EXTRA == 0 => {
                    self.append_bulk(cells, n, extra, styles)
                }
                Convert::Bulk | Convert::PerCell | Convert::ProbeIndexOnly => {
                    self.append_general::<true>(src, extra, styles)
                }
                Convert::ProbePerCellNoSpans => self.append_general::<false>(src, extra, styles),
            }
        }

        let entry = self
            .active
            .lines
            .last_mut()
            .expect("論理行は begin_line で作ってある");
        entry.text_end = self.active.text.len() as u32;
        entry.span_end = self.active.spans.len() as u32;

        if meta.is_split() {
            // 画面で決めた区切りを、そのまま引き継ぐ。
            self.split_line();
        } else if !wrapped {
            self.close_line();
        }
    }

    #[inline]
    fn begin_line(&mut self, out_width: u16) {
        let mut flags = line_flag::ASCII;
        if self.pending_cont {
            flags |= line_flag::CONT;
            self.pending_cont = false;
        }
        let cell = self.first_cell(self.next_id());
        self.open_span_start = self.active.spans.len() as u32;
        self.active.lines.push(LineEntry {
            text_end: self.active.text.len() as u32,
            span_end: self.open_span_start,
            out_width,
            flags,
        });
        self.open = true;
        self.open_cells = cell;
        self.open_covered = cell;
    }

    #[inline]
    fn close_line(&mut self) {
        self.open = false;
        if self.active.used_bytes() >= self.cfg.block_bytes {
            self.seal_active();
        }
    }

    /// 開いた行をここで区切り、次に来る行を続きにする。
    fn split_line(&mut self) {
        if let Some(entry) = self.active.lines.last_mut() {
            entry.flags |= line_flag::SPLIT;
        }
        self.close_line();
        self.pending_cont = true;
    }

    /// 画面のセルの数を伝える。画面の行が全部つながっても、履歴の側では区切らないようにする。
    pub(crate) fn fit_screen(&mut self, cells: usize) {
        // 画面を小さくした後も、大きかったときにつながった行が届く。小さい画面でも、幅を変えながら
        // 書き足した分が収まるように、もう 1 本分の長さは残す。
        let spare = MAX_LINE_CELLS.max(cells as u32);
        self.hard_cells = self.hard_cells.max(MAX_LINE_CELLS + spare);
    }

    /// 続きが画面に残っている行（開いた行か、区切った行）があれば、そこで終わらせる。
    ///
    /// 画面の先頭に空の行が入って、続きだった行が下へ動いたときに呼ぶ。この後に画面から来る行は、
    /// 新しい論理行になる。開いた行があったら真を返す。画面の行の番号が 1 つずつ増える。
    pub(crate) fn end_open_line(&mut self) -> bool {
        self.pending_cont = false;
        if self.next_line_is_cut() {
            // 履歴には何も残っていない。番号だけを使い終える。
            self.active.first_id += 1;
            return true;
        }
        let open = self.open;
        if open {
            self.close_line();
        }
        open
    }

    /// ASCII だけの行を足す。文字はまとめて 1 バイトへ詰める。`src` は空でないこと。
    #[inline]
    fn append_ascii(&mut self, src: &[Cell], extra: Option<&RowExtra>, styles: &StyleTable) {
        let text_start = self.active.text.len();
        // 何も書かれていないセル（値 0）は、詰めるときに空白になる。
        let (all_or, all_and) = if src.len() < 16 {
            // 短い行は、1 文字ずつ足すほうが速い。
            let mut all_or = 0u64;
            let mut all_and = u64::MAX;
            for c in src {
                all_or |= c.0;
                all_and &= c.0;
                let b = c.0 as u8;
                self.active.text.push(if b == 0 { 0x20 } else { b });
            }
            (all_or, all_and)
        } else {
            self.active.text.resize(text_start + src.len(), 0);
            bulk::pack_ascii(src, &mut self.active.text[text_start..])
        };
        if all_or & (Cell::CONTENT_MASK & !0x7F) != 0 {
            // 行の印に反して ASCII 以外が入っていた。詰めたぶんを取り消して、1 セルずつ直す。
            self.active.text.truncate(text_start);
            self.paths.ascii_fallback_rows += 1;
            self.append_general::<true>(src, extra, styles);
            return;
        }
        let start = self.open_cells;
        if (all_or ^ all_and) & Cell::META_MASK == 0 {
            // 行の全体が同じスタイル。既定のスタイルなら、区間は書かない。
            let style = src[0].style();
            if style != 0 {
                self.add_span(style, start, src.len() as u32, styles);
            }
        } else {
            let mut run_style = src[0].style();
            let mut run_start = 0usize;
            for (i, c) in src.iter().enumerate().skip(1) {
                let st = c.style();
                if st != run_style {
                    self.add_span(
                        run_style,
                        start + run_start as u32,
                        (i - run_start) as u32,
                        styles,
                    );
                    run_style = st;
                    run_start = i;
                }
            }
            self.add_span(
                run_style,
                start + run_start as u32,
                (src.len() - run_start) as u32,
                styles,
            );
        }
        self.open_cells = start + src.len() as u32;
    }

    /// ASCII だけでない行を足す。文字の種類ごとにまとめて文字列へ直す。
    ///
    /// `cells` は画面の 1 行の全体で、先頭の `take` セル（1 以上）を文字列にする。できる論理行は、
    /// 1 セルずつ直す [`Self::append_general`] と同じである。まとめて直せない並びが混ざっている
    /// 行は、そちらに任せる。
    #[inline]
    fn append_bulk(
        &mut self,
        cells: &[Cell],
        take: usize,
        extra: Option<&RowExtra>,
        styles: &StyleTable,
    ) {
        let src = &cells[..take];
        // 作業用の領域を、いったん取り出して使う。確保はしない。
        let mut runs = std::mem::take(&mut self.style_runs);
        // Sample only one in 128 rows to keep the clock out of most conversions.
        #[cfg(feature = "measure-stages")]
        let timer = self
            .stats
            .pushed_rows
            .is_multiple_of(128)
            .then(std::time::Instant::now);
        let converted = convert::append_row(cells, take, &mut self.active.text, &mut runs);
        #[cfg(feature = "measure-stages")]
        if let Some(start) = timer {
            self.stats.conversion_sample_nanos += start.elapsed().as_nanos() as u64;
            self.stats.conversion_samples += 1;
        }
        let Some(row) = converted else {
            self.style_runs = runs;
            self.paths.bulk_fallback_rows += 1;
            self.append_general::<true>(src, extra, styles);
            return;
        };
        self.stats.bulk_rows += 1;
        // ここへ来る行は、全角文字が右半分のセルと組になっていて、文字を持たないセルがほかに無い。
        // 論理行でのセルの位置は、行の中のセルの位置と一致する。
        //
        // スタイルの変わり目ごとに、区間を足す。行の全体が同じスタイルなら、変わり目は無く、
        // 区間は 1 つである（既定のスタイルなら、書かない）。
        let start = self.open_cells;
        let mut run_start = 0u32;
        let mut run_style = src[0].style();
        for run in &runs {
            self.add_span(run_style, start + run_start, run.start - run_start, styles);
            run_start = run.start;
            run_style = run.style;
        }
        self.add_span(
            run_style,
            start + run_start,
            src.len() as u32 - run_start,
            styles,
        );
        self.style_runs = runs;
        if !row.ascii
            && let Some(entry) = self.active.lines.last_mut()
        {
            entry.flags &= !line_flag::ASCII;
        }
        self.open_cells = start + src.len() as u32;
    }

    /// 全角文字や結合文字を含む行を足す。1 セルずつ文字列へ直す。
    ///
    /// `SPANS` が偽の版は計測用で、スタイルの区間を作らない。
    fn append_general<const SPANS: bool>(
        &mut self,
        src: &[Cell],
        extra: Option<&RowExtra>,
        styles: &StyleTable,
    ) {
        self.stats.per_cell_rows += 1;
        // 先に、最も長くなる場合の大きさ（1 セル 4 バイト）まで広げておき、最後に切り詰める。
        // 1 文字ごとに容量を確かめずに済む。文字は 4 バイトの枠へまとめて書き、進める量で長さを決める。
        let mut at = self.active.text.len();
        self.active.text.resize(at + src.len() * 4 + 4, 0);
        let mut pos = self.open_cells;
        let mut run_style = u32::MAX; // まだ区間が始まっていない印
        let mut run_from = pos;
        let mut ascii = true;
        let mut index = 0;
        while index < src.len() {
            let c = src[index];
            let kind = c.0 & Cell::KIND_MASK;
            if kind >= Cell::WIDE_RIGHT {
                // 相手のいない右半分と、詰め物は、文字を持たない。
                index += 1;
                continue;
            }
            let st = c.style();
            if SPANS && st != run_style {
                if run_style != u32::MAX {
                    self.add_span(run_style, run_from, pos - run_from, styles);
                }
                run_style = st;
                run_from = pos;
            }
            if c.is_cluster() {
                // 結合文字つきのセル。4 バイトを超えるので、残りのセルの分が足りなければ広げる。
                let s = extra.map_or("", |e| e.cluster(c.codepoint()));
                let s = if s.is_empty() { " " } else { s };
                if !s.is_ascii() {
                    self.active.clusters.push(Cluster::new(at, s, c));
                }
                ascii &= s.is_ascii();
                let end = at + s.len();
                let needed = end + (src.len() - index) * 4 + 4;
                if self.active.text.len() < needed {
                    self.active.text.resize(needed, 0);
                }
                self.active.text[at..end].copy_from_slice(s.as_bytes());
                at = end;
            } else {
                let mut cp = c.codepoint();
                // UTF-8 の 1〜4 バイトを、下位から順に詰めた 32 ビットの値にする。
                let (word, len) = if cp < 0x80 {
                    // 何も書かれていないセル（値 0）は空白にする。
                    (if cp == 0 { 0x20 } else { cp }, 1)
                } else {
                    ascii = false;
                    if (0xD800..0xE000).contains(&cp) || cp > 0x10_FFFF {
                        cp = 0xFFFD;
                    }
                    if cp < 0x800 {
                        ((0xC0 | (cp >> 6)) | ((0x80 | (cp & 0x3F)) << 8), 2)
                    } else if cp < 0x1_0000 {
                        (
                            (0xE0 | (cp >> 12))
                                | ((0x80 | ((cp >> 6) & 0x3F)) << 8)
                                | ((0x80 | (cp & 0x3F)) << 16),
                            3,
                        )
                    } else {
                        (
                            (0xF0 | (cp >> 18))
                                | ((0x80 | ((cp >> 12) & 0x3F)) << 8)
                                | ((0x80 | ((cp >> 6) & 0x3F)) << 16)
                                | ((0x80 | (cp & 0x3F)) << 24),
                            4,
                        )
                    }
                };
                self.active.text[at..at + 4].copy_from_slice(&word.to_le_bytes());
                at += len;
            }
            // 全角文字は 2 セルを占める。右半分のセルは、ここで一緒に飛ばす。
            let wide = usize::from(kind == Cell::WIDE_LEFT);
            pos += 1 + wide as u32;
            index += 1;
            if wide == 1
                && src
                    .get(index)
                    .is_some_and(|n| n.0 & Cell::KIND_MASK == Cell::WIDE_RIGHT)
            {
                index += 1;
            }
        }
        self.active.text.truncate(at);
        if run_style != u32::MAX {
            self.add_span(run_style, run_from, pos - run_from, styles);
        }
        if !ascii && let Some(entry) = self.active.lines.last_mut() {
            entry.flags &= !line_flag::ASCII;
        }
        self.open_cells = pos;
    }

    /// 開いた行に、セルの位置 `from` から `len` セルぶんの区間を足す。
    #[inline]
    fn add_span(&mut self, global_style: u32, from: u32, len: u32, styles: &StyleTable) {
        if global_style == 0 || len == 0 {
            // 既定のスタイルは、後ろに別の区間が来るまで書かない。
            return;
        }
        let local = self.local_style(global_style, styles);
        if local == 0 {
            return;
        }
        if from > self.open_covered {
            self.push_span(0, from - self.open_covered);
        }
        self.push_span(local, len);
        self.open_covered = from + len;
    }

    #[inline]
    fn push_span(&mut self, style: u16, mut len: u32) {
        if self.active.spans.len() as u32 > self.open_span_start
            && let Some(last) = self.active.spans.last_mut()
            && last.style == style
        {
            let room = u32::from(u16::MAX - last.len);
            let take = len.min(room);
            last.len += take as u16;
            len -= take;
        }
        while len > 0 {
            let take = len.min(u32::from(u16::MAX));
            self.active.spans.push(Span {
                style,
                len: take as u16,
            });
            len -= take;
        }
    }

    /// 画面側のスタイルの番号を、書き込み中のブロックの中の番号に直す。
    #[inline]
    fn local_style(&mut self, global: u32, styles: &StyleTable) -> u16 {
        let slot = (global as usize) & (ID_CACHE - 1);
        if self.id_cache[slot].0 == global {
            return self.id_cache[slot].1;
        }
        self.local_style_slow(global, slot, styles)
    }

    #[inline(never)]
    fn local_style_slow(&mut self, global: u32, slot: usize, styles: &StyleTable) -> u16 {
        let style = styles.get(global);
        let local = if style.is_default() {
            0
        } else if let Some(&l) = self.active_map.get(&style) {
            l
        } else if self.active.styles.len() >= usize::from(u16::MAX) {
            // ブロックの中の番号が尽きた。既定のスタイルで代用する。
            0
        } else {
            let l = self.active.styles.len() as u16;
            self.active.styles.push(style);
            self.active_map.insert(style, l);
            l
        };
        self.id_cache[slot] = (global, local);
        local
    }

    /// 画面側のスタイルの番号が振り直されたときに呼ぶ。
    pub fn invalidate_style_ids(&mut self) {
        self.id_cache = [(u32::MAX, 0); ID_CACHE];
    }

    /// 書き込み中のブロックを閉じ、新しいブロックを始める。
    #[inline(never)]
    fn seal_active(&mut self) {
        let started = std::time::Instant::now();
        let next_first = self.next_id();
        // 次のブロックは、いまのブロックの実績に少し余裕を足して確保する。
        // 出力の性質が変わらない限り、途中で確保し直さずに済む。
        let a = &self.active;
        let (text, lines, spans) = (
            a.text.len() + a.text.len() / 8 + 256,
            a.lines.len() + a.lines.len() / 8 + 16,
            a.spans.len() + a.spans.len() / 8 + 16,
        );
        let fresh = match self.spare.pop() {
            Some(mut block) => {
                block.first_id = next_first;
                block.text.reserve(text);
                block.lines.reserve(lines);
                block.spans.reserve(spans);
                block
            }
            None => BlockData::with_capacity(next_first, text, lines, spans),
        };
        let full = std::mem::replace(&mut self.active, fresh);
        self.active_map.clear();
        self.invalidate_style_ids();

        self.bytes_raw += raw_bytes(&full);
        if self.slots.len() == self.slots.capacity() {
            // よく縮む出力では、ブロックの一覧が上限の多くを使う。倍に伸ばすと、その半分が空きになる。
            self.slots.reserve_exact(self.slots.len() / 8 + 4);
        }
        self.slots.push_back(Slot {
            first_id: full.first_id,
            lines: full.lines.len() as u32,
            body: Body::Raw(Arc::new(full)),
            in_flight: false,
        });
        self.raw_count += 1;
        self.stats.sealed_blocks += 1;
        self.packed.resume();

        self.collect_compressed();
        if self.cfg.max_pending != usize::MAX {
            let limit = self.cfg.keep_raw.saturating_add(self.cfg.max_pending);
            // 圧縮待ちが多すぎる。出力の経路が自分で圧縮して、メモリを上限の中に保つ。
            while self.raw_count - self.inflight > limit {
                let Some(job) = self.take_job(self.cfg.keep_raw) else {
                    break;
                };
                let job = if let Some(queue) = &mut self.queue {
                    match queue.submit(job) {
                        Ok(()) => continue,
                        Err(job) => job,
                    }
                } else {
                    job
                };
                #[cfg(feature = "measure-stages")]
                let start = std::time::Instant::now();
                let done = job.run();
                self.install(done);
                #[cfg(feature = "measure-stages")]
                {
                    self.stats.inline_nanos += start.elapsed().as_nanos() as u64;
                }
                self.stats.compressed_inline += 1;
            }
        }
        self.enforce_budget();
        self.stats.seal_nanos += started.elapsed().as_nanos() as u64;
    }

    // ----- 圧縮 -----

    /// Reserve queue space inside the history limit. Install once, before the first job.
    pub fn set_compression_queue(&mut self, queue: Box<dyn CompressionQueue>, reserve: usize) {
        assert!(self.queue.is_none() && self.inflight == 0 && reserve <= self.cfg.budget_bytes);
        self.cfg.max_pending = 0;
        self.queue = Some(queue);
        self.reserve = reserve;
    }

    pub fn pending_bytes(&self) -> usize {
        self.inflight_bytes
    }

    fn collect_compressed(&mut self) -> bool {
        let mut changed = false;
        while let Some(done) = self.queue.as_mut().and_then(|q| q.try_recv()) {
            self.install(done);
            changed = true;
        }
        changed
    }

    /// Apply late results even if the shell has stopped writing.
    pub fn install_ready(&mut self) -> bool {
        let changed = self.collect_compressed();
        if changed {
            self.enforce_budget();
        }
        changed
    }

    /// Count outstanding blocks against a fixed allowance so that the
    /// eviction watermark does not depend on when the worker was scheduled.
    pub fn compression_reserve(&self) -> usize {
        if self.slots.len() > self.cfg.keep_raw {
            self.reserve
        } else {
            0
        }
    }

    fn reserved_bytes(&self) -> usize {
        self.compression_reserve()
            .saturating_sub(self.inflight_bytes)
    }

    /// 圧縮待ちのブロックを 1 つ取り出す。直近の `keep_raw` 個は取り出さない。
    pub fn next_compress_job(&mut self) -> Option<CompressJob> {
        self.take_job(self.cfg.keep_raw)
    }

    fn take_job(&mut self, keep_raw: usize) -> Option<CompressJob> {
        if self.raw_count - self.inflight <= keep_raw {
            return None;
        }
        let end = self.front_seq + self.slots.len() as u64;
        let mut seq = self.raw_floor.max(self.front_seq);
        let mut only_packed_so_far = true;
        while seq < end {
            let slot = &mut self.slots[(seq - self.front_seq) as usize];
            match &slot.body {
                Body::Packed(_) => {
                    if only_packed_so_far {
                        self.raw_floor = seq + 1;
                    }
                }
                Body::Raw(data) => {
                    only_packed_so_far = false;
                    if !slot.in_flight {
                        slot.in_flight = true;
                        self.inflight += 1;
                        self.inflight_bytes += raw_bytes(data);
                        return Some(CompressJob {
                            seq,
                            data: Arc::clone(data),
                        });
                    }
                }
            }
            seq += 1;
        }
        None
    }

    /// 取り出した仕事を、圧縮せずに戻す。
    fn put_back(&mut self, job: &CompressJob) {
        let slot = &mut self.slots[(job.seq - self.front_seq) as usize];
        slot.in_flight = false;
        self.inflight -= 1;
        self.inflight_bytes -= job.bytes();
    }

    /// 閉じたのに、まだ圧縮に出していないブロックがあるか。出す先が無ければ偽。
    pub fn has_idle_blocks(&self) -> bool {
        self.queue.is_some() && self.raw_count > self.inflight
    }

    /// 出力が止まった後に、残っている未圧縮のブロックを圧縮に出す。
    ///
    /// 急がないので、キューが混んでいれば残し、真を返す。後でもう一度呼ぶ。書き込み中のブロックは
    /// 出さない。続きの行を書き足せるようにしておく。
    pub fn compress_idle(&mut self) -> bool {
        while self.has_idle_blocks()
            && let Some(job) = self.take_job(0)
            && let Some(queue) = &mut self.queue
        {
            let (job, busy) = match queue.submit_idle(job) {
                Ok(()) => continue,
                Err(Refused::Busy(job)) => (job, true),
                Err(Refused::Never(job)) => (job, false),
            };
            self.put_back(&job);
            return busy;
        }
        false
    }

    /// 出力が止まっていて、閉じたブロックがすべて圧縮済みか。
    pub fn is_settled(&self) -> bool {
        self.packed.is_settled() && self.raw_count == 0
    }

    /// 圧縮の結果を戻す。そのブロックが既に捨てられていれば、何もしない。
    pub fn install_compressed(&mut self, done: Compressed) {
        self.install(done);
        self.enforce_budget();
    }

    /// 圧縮の結果を記録に写す。塊を新しく確保して増えることもあるので、続けて `enforce_budget` を呼ぶ。
    fn install(&mut self, done: Compressed) {
        if done.seq < self.front_seq {
            return;
        }
        let Some(slot) = self.slots.get_mut((done.seq - self.front_seq) as usize) else {
            return;
        };
        if !matches!(slot.body, Body::Raw(_)) {
            return;
        }
        let at = self.packed.push(&done.data, done.plain_len);
        let old = std::mem::replace(&mut slot.body, Body::Packed(at));
        let in_flight = std::mem::take(&mut slot.in_flight);
        self.stats.compressed_blocks += 1;
        if let Body::Raw(data) = old {
            self.drop_raw(data, in_flight);
        }
    }

    /// 書き終えた圧縮前のブロックを、一覧から外した後に手放す。
    fn drop_raw(&mut self, data: Arc<BlockData>, in_flight: bool) {
        let bytes = raw_bytes(&data);
        self.bytes_raw -= bytes;
        self.raw_count -= 1;
        if in_flight {
            self.inflight -= 1;
            self.inflight_bytes -= bytes;
        }
        self.recycle(data);
    }

    /// 使い終えたブロックの入れ物を、次の書き込み用に取っておく。ほかに読み手がいれば何もしない。
    fn recycle(&mut self, data: Arc<BlockData>) {
        if self.spare.len() >= self.cfg.spare_blocks {
            return;
        }
        if let Ok(mut block) = Arc::try_unwrap(data) {
            block.text.clear();
            block.clusters.clear();
            block.lines.clear();
            block.spans.clear();
            block.styles.clear();
            block.styles.push(Style::default());
            self.spare.push(block);
        }
    }

    /// 使い回し用に取っておいた入れ物と、展開済みのブロックを手放し、書き込み中のブロックと、
    /// 圧縮したブロックの記録を、使っているぶんだけに縮める。
    ///
    /// 出力が止まって落ち着いたときに呼ぶ。次に出力が来たら、必要なぶんを確保し直す。
    pub fn trim(&mut self) {
        self.spare = Vec::new();
        self.cache = Vec::new();
        self.bytes_cache = 0;
        // 書き込み中のブロックは、次のブロックに備えて多めに確保してある。使っているぶんだけに縮める。
        self.active.text.shrink_to_fit();
        self.active.clusters.shrink_to_fit();
        self.active_map.shrink_to_fit();
        self.active.lines.shrink_to_fit();
        self.active.spans.shrink_to_fit();
        self.active.styles.shrink_to_fit();
        self.packed.trim();
        // 行を直すときの作業用の領域も手放す。次に要るときに確保し直す。
        self.style_runs = Vec::new();
    }

    /// 書き終えたブロックを、直近の `keep_raw` 個を残して、その場で全部圧縮する。
    /// 返り値は圧縮したブロックの数。
    pub fn compress_pending(&mut self, keep_raw: usize) -> usize {
        let mut n = 0;
        while let Some(job) = self.take_job(keep_raw) {
            let done = job.run();
            self.install(done);
            n += 1;
        }
        self.enforce_budget();
        n
    }

    // ----- 上限と破棄 -----

    fn overhead_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<Slot>()
            + self.packed.index_bytes()
            + self.active_map.capacity() * (std::mem::size_of::<Style>() + 3)
            + self.cache.capacity() * std::mem::size_of::<Arc<BlockData>>()
            + self.spare.iter().map(raw_bytes).sum::<usize>()
            + self.scratch_bytes()
    }

    /// 行を直すときの作業用の領域（スタイルの変わり目を受け取る所）に確保しているバイト数。
    ///
    /// まとめて直す経路だけが使う。1 行のスタイルの変わり目の数で伸び、多くても、画面の列数 ×
    /// 8 バイトである。保存するデータではないが、確保しているので [`Self::total_bytes`] に含める。
    pub fn scratch_bytes(&self) -> usize {
        self.style_runs.capacity() * std::mem::size_of::<StyleRun>()
    }

    /// 履歴のために確保しているバイト数の合計。
    pub fn total_bytes(&self) -> usize {
        self.bytes_raw
            + self.packed.allocated_bytes()
            + self.bytes_cache
            + self.active.allocated_bytes()
            + self.overhead_bytes()
    }

    fn cache_reserve(&self) -> usize {
        let block = self.cfg.block_bytes;
        self.cfg.cache_blocks * (block + block / 4 + RAW_OVERHEAD)
    }

    /// Room to keep for reading compressed blocks. Never more than compression
    /// has freed, or packing a short history would push out another terminal's.
    fn read_allowance(&self) -> usize {
        let list = self.cfg.cache_blocks.saturating_mul(2) * size_of::<Arc<BlockData>>();
        self.packed.saved_bytes().min(self.cache_reserve() + list)
    }

    /// Count actual allocations and reserve room for reading compressed blocks.
    pub fn shared_budget_bytes(&self) -> usize {
        let cache = self.bytes_cache + self.cache.capacity() * size_of::<Arc<BlockData>>();
        self.total_bytes() + self.reserved_bytes() + self.read_allowance().saturating_sub(cache)
    }

    /// Reclaim one block for a shared budget. Only discard the active block
    /// when even the unfinished blocks of all terminals no longer fit.
    pub fn discard_oldest_block(&mut self) {
        if !self.slots.is_empty() {
            self.evict_front();
        } else {
            self.stats.evicted_lines += self.line_count();
            self.clear();
        }
        if self.slots.is_empty() {
            self.slots.shrink_to_fit();
            self.trim();
        }
    }

    /// Discard the oldest blocks until this history really holds less memory.
    /// Packed blocks share chunks, so dropping one may free nothing. A chunk
    /// holds more than a hundred blocks of output that packs well.
    pub fn discard_until_freed(&mut self) {
        let before = self.shared_budget_bytes();
        while self.line_count() > 0 && self.shared_budget_bytes() >= before {
            self.discard_oldest_block();
        }
    }

    /// メモリの内訳。
    pub fn memory(&self) -> HistoryMemory {
        let mut m = HistoryMemory {
            total: self.total_bytes(),
            packed: self.packed.allocated_bytes(),
            packed_data_bytes: self.packed.stored_bytes(),
            active: self.active.allocated_bytes(),
            cache: self.bytes_cache,
            overhead: self.overhead_bytes(),
            ..HistoryMemory::default()
        };
        for s in &self.slots {
            match &s.body {
                Body::Raw(data) => {
                    m.raw += raw_bytes(data);
                    m.raw_blocks += 1;
                }
                Body::Packed(at) => {
                    m.packed_blocks += 1;
                    m.packed_plain_bytes += at.plain_len as usize;
                }
            }
        }
        m
    }

    /// 上限を超えていたら、古いブロックから捨てる。
    ///
    /// 呼ぶのは、ブロックを閉じたとき、圧縮の結果を戻したとき、展開したブロックを手元に置いた
    /// ときである。その間に増えるぶんは、先に空けておく。
    ///
    /// - 書き込み中のブロックは、次に閉じるまで伸びる。ブロック 2 個ぶんを見込む。
    /// - 展開したブロックは、`cache_blocks` 個まで手元に置く。その分を見込んでおくので、
    ///   履歴をさかのぼって読んだだけで古い行が捨てられることはない。
    fn enforce_budget(&mut self) {
        let block = self.cfg.block_bytes;
        let active = self.active.allocated_bytes().max(block * 2);
        let cache = self.bytes_cache.max(self.cache_reserve());
        // 塊は、残っているブロックが無くなるまで空かない。捨てるたびに数え直す。
        while self.bytes_raw
            + self.packed.allocated_bytes()
            + self.overhead_bytes()
            + self.reserved_bytes()
            + active
            + cache
            > self.cfg.budget_bytes
            && !self.slots.is_empty()
        {
            self.evict_front();
        }
    }

    fn evict_front(&mut self) {
        let Some(slot) = self.slots.pop_front() else {
            return;
        };
        // よく縮む出力で伸びた一覧に、その後の行の置き場所を取らせ続けない。
        if self.slots.capacity() / 2 > self.slots.len().max(16) {
            self.slots
                .shrink_to(self.slots.len() + self.slots.len() / 8 + 4);
        }
        self.front_seq += 1;
        match slot.body {
            Body::Raw(data) => self.drop_raw(data, slot.in_flight),
            Body::Packed(at) => self.packed.release(at),
        }
        if let Some(i) = self.cache.iter().position(|b| b.first_id == slot.first_id) {
            let dropped = self.cache.remove(i);
            self.bytes_cache -= raw_bytes(&dropped);
        }
        self.stats.evicted_blocks += 1;
        self.stats.evicted_lines += u64::from(slot.lines);
    }

    /// 保存してあるデータの全部のバイトから求めた値（FNV-1a）。
    ///
    /// 試験で、読み出しや幅の変更が保存済みのデータを書き換えていないことを確かめるために使う。
    /// 圧縮済みのブロックは圧縮後のバイト列を、そうでないブロックは文字列・索引・区間・スタイルの表を数える。
    /// 展開して手元に残したブロックは数えない。
    pub fn debug_checksum(&self) -> u64 {
        fn mix(hash: &mut u64, bytes: &[u8]) {
            for &b in bytes {
                *hash ^= u64::from(b);
                *hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
        fn mix_block(hash: &mut u64, block: &BlockData) {
            mix(hash, &block.first_id.to_le_bytes());
            mix(hash, &block.text);
            for l in &block.lines {
                mix(hash, &l.text_end.to_le_bytes());
                mix(hash, &l.span_end.to_le_bytes());
                mix(hash, &l.out_width.to_le_bytes());
                mix(hash, &l.flags.to_le_bytes());
            }
            for sp in &block.spans {
                mix(hash, &sp.style.to_le_bytes());
                mix(hash, &sp.len.to_le_bytes());
            }
            let mut encoded = Vec::with_capacity(block.styles.len() * Style::ENCODED_LEN);
            for st in &block.styles {
                st.encode(&mut encoded);
            }
            mix(hash, &encoded);
        }
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        for slot in &self.slots {
            mix(&mut hash, &slot.first_id.to_le_bytes());
            mix(&mut hash, &slot.lines.to_le_bytes());
            match &slot.body {
                Body::Raw(block) => mix_block(&mut hash, block),
                Body::Packed(at) => {
                    mix(&mut hash, &at.plain_len.to_le_bytes());
                    for piece in self.packed.pieces(at) {
                        mix(&mut hash, piece);
                    }
                }
            }
        }
        mix_block(&mut hash, &self.active);
        hash
    }

    /// 履歴を全部捨てる。通し番号は続きから振る。
    ///
    /// 続きが画面に残っている行は、番号も桁も変えずに、残った文字の所から続ける。
    pub fn clear(&mut self) {
        while !self.slots.is_empty() {
            self.evict_front();
        }
        let mut next = self.next_id();
        if self.open {
            next -= 1;
            self.cut = TextPos {
                line: next,
                cell: self.open_cells,
            };
        }
        self.active = BlockData::with_capacity(next, 0, 0, 0);
        self.active_map.clear();
        self.invalidate_style_ids();
        self.open = false;
        self.open_cells = 0;
        self.open_covered = 0;
        self.open_span_start = 0;
        self.pending_cont = false;
        self.trim();
    }

    /// 展開して手元に残したブロックを手放す。
    pub fn drop_cache(&mut self) {
        self.cache.clear();
        self.bytes_cache = 0;
    }

    // ----- 読み出し -----

    fn locate(&self, id: u64) -> Option<Loc> {
        if id >= self.active.first_id {
            let i = (id - self.active.first_id) as usize;
            return (i < self.active.lines.len()).then_some(Loc::Active(i));
        }
        let first = self.slots.front()?.first_id;
        if id < first {
            return None;
        }
        let idx = self.slots.partition_point(|s| s.first_id <= id) - 1;
        Some(Loc::Slot(idx, (id - self.slots[idx].first_id) as usize))
    }

    /// 書き終えたブロックを、読める形で借りる。圧縮済みなら展開して手元に残す。
    fn fetch(&mut self, slot_index: usize) -> Option<Arc<BlockData>> {
        let slot = &self.slots[slot_index];
        let at = match &slot.body {
            Body::Raw(d) => return Some(Arc::clone(d)),
            Body::Packed(at) => at,
        };
        let first_id = slot.first_id;
        if let Some(i) = self.cache.iter().position(|b| b.first_id == first_id) {
            self.stats.cache_hits += 1;
            let hit = self.cache.remove(i);
            self.cache.insert(0, Arc::clone(&hit));
            return Some(hit);
        }
        let mut decoder = BlockDecoder::default();
        if unpack_into(&mut decoder, first_id, &self.packed, at).is_err() {
            debug_assert!(false, "自分で圧縮したブロックを展開できない");
            return None;
        }
        let block = Arc::new(decoder.block);
        self.stats.unpacked += 1;
        if self.cfg.cache_blocks > 0 {
            self.bytes_cache += raw_bytes(&block);
            self.cache.insert(0, Arc::clone(&block));
            // A single unusually long line can exceed the normal block size.
            // Reading it must not retain more than the shared cache reserve.
            // Keep one block of a short history, as reading goes line by line.
            while self.cache.len() > self.cfg.cache_blocks
                || self.bytes_cache > self.cache_reserve()
                || self.cache.len() > 1 && self.bytes_cache > self.read_allowance()
            {
                if let Some(old) = self.cache.pop() {
                    self.bytes_cache -= raw_bytes(&old);
                }
            }
            self.enforce_budget();
        }
        Some(block)
    }

    /// 論理行を 1 つ読む。捨てられた行や、まだ無い行なら `None`。
    pub fn with_line<R>(&mut self, id: u64, f: impl FnOnce(&LineView<'_>) -> R) -> Option<R> {
        match self.locate(id)? {
            Loc::Active(i) => Some(f(&self.active.line(i))),
            Loc::Slot(si, i) => {
                let block = self.fetch(si)?;
                Some(f(&block.line(i)))
            }
        }
    }

    /// 範囲をブロック単位で借りる。展開キャッシュが無効でも各ブロックを一度だけ読む。
    /// 呼び出し側が `None` を返したら、以降のブロックは展開しない。
    pub(crate) fn try_for_each_line(
        &mut self,
        range: std::ops::Range<u64>,
        mut visit: impl FnMut(LineView<'_>) -> Option<()>,
    ) -> Option<()> {
        let mut id = range.start.max(self.first_id());
        let mut decoder = BlockDecoder::default();
        while id < range.end {
            let (block, start) = match self.locate(id) {
                Some(Loc::Active(index)) => (&self.active, index),
                Some(Loc::Slot(slot, index)) => {
                    let Some(data) = self.slots[slot].read_for_scan(
                        &self.packed,
                        &self.cache,
                        &mut self.stats,
                        &mut decoder,
                    ) else {
                        break;
                    };
                    (data, index)
                }
                None => break,
            };
            for i in start..block.lines.len() {
                visit(block.line(i))?;
                id += 1;
                if id == range.end {
                    return Some(());
                }
            }
        }
        Some(())
    }

    /// `id` の論理行を含むブロックを借りる。中の行は、どちらの向きにも続けて読める。
    ///
    /// 書き込み中のブロックには、続きが画面に残っている行も入っている。
    /// スクロールに備えたキャッシュは変えない。
    pub fn with_block<R>(
        &mut self,
        id: u64,
        reader: &mut BlockReader,
        f: impl FnOnce(&BlockData) -> R,
    ) -> Option<R> {
        let slot = match self.locate(id)? {
            Loc::Active(_) => return Some(f(&self.active)),
            Loc::Slot(index, _) => &self.slots[index],
        };
        let held = &reader.0.block;
        if held.first_id == slot.first_id && !held.lines.is_empty() {
            return Some(f(held));
        }
        let read = slot
            .read_for_scan(&self.packed, &self.cache, &mut self.stats, &mut reader.0)
            .map(f);
        if read.is_none() {
            // 途中まで展開した中身を、次に使わない。
            *reader = BlockReader::default();
        }
        read
    }

    /// 論理行の文字列を写して返す。
    pub fn line_text(&mut self, id: u64) -> Option<String> {
        self.with_line(id, |l| l.text.to_string())
    }

    /// その論理行が、ある幅で何行になるか。
    pub fn row_count(&mut self, id: u64, width: u16) -> Option<u32> {
        self.with_line(id, |l| l.row_count(width))
    }

    /// 履歴の末尾の次の位置。
    pub fn end_pos(&self) -> ViewPos {
        ViewPos {
            line: self.next_id(),
            row: 0,
        }
    }

    /// `from` から下へ、表示行を最大 `max_rows` 行ぶん `out` に足す。
    ///
    /// 返り値は、足した最後の行の次の位置。履歴の末尾まで来たら `end_pos()` と同じ値になる。
    /// 幅 `width` は呼ぶたびに変えてよい。保存してあるデータは変わらない。
    pub fn rows_forward(
        &mut self,
        from: ViewPos,
        width: u16,
        max_rows: usize,
        out: &mut ViewRows,
    ) -> ViewPos {
        let limit = out.rows.len().saturating_add(max_rows);
        let mut pos = from;
        if pos.line < self.first_id() {
            // 捨てられた行を指していたら、残っている最も古い行へ寄せる。
            pos = ViewPos {
                line: self.first_id(),
                row: 0,
            };
        }
        let start = out.take_start(pos, width, self);
        while out.rows.len() < limit {
            let fetched;
            let block = match self.locate(pos.line) {
                None => break,
                Some(Loc::Active(_)) => &self.active,
                Some(Loc::Slot(si, _)) => {
                    let Some(data) = self.fetch(si) else { break };
                    fetched = data;
                    &fetched
                }
            };
            if emit_rows(self, block, &mut pos, width, limit, out, start.as_ref()) {
                break;
            }
        }
        pos
    }

    /// `from` から表示行で `rows` 行ぶん上の位置を返す。最も古い行より上へは行かない。
    pub fn seek_back(&mut self, from: ViewPos, width: u16, rows: usize) -> ViewPos {
        let first = ViewPos {
            line: self.first_id(),
            row: 0,
        };
        let pos = from.clamp(first, self.end_pos());
        if rows == 0 && pos.row == 0 {
            return pos;
        }

        // 行頭なら直前の論理行から、途中なら開始行も含めて逆順に数える。
        let mut line = pos.line + u64::from(pos.row > 0);
        let mut need = rows;
        while line > first.line {
            let held;
            let (block, index) = match self.locate(line - 1) {
                Some(Loc::Active(i)) => (Some(&self.active), i),
                Some(Loc::Slot(si, i)) => {
                    held = self.fetch(si);
                    (held.as_deref(), i)
                }
                None => break,
            };
            for i in (0..=index).rev() {
                line -= 1;
                let mut count = block.map_or(1, |b| b.line(i).row_count(width));
                if line == pos.line {
                    // 幅が変わって開始位置が行末を越えていたら、行末に寄せる。
                    count = count.min(pos.row);
                }
                if count as usize >= need {
                    return ViewPos {
                        line,
                        row: count - need as u32,
                    };
                }
                need -= count as usize;
            }
        }
        first
    }

    /// `end` の直前の表示行を、最大 `max_rows` 行ぶん、上から順に `out` に足す。
    /// 返り値は、足した最初の行の位置。
    pub fn rows_backward(
        &mut self,
        end: ViewPos,
        width: u16,
        max_rows: usize,
        out: &mut ViewRows,
    ) -> ViewPos {
        let top = self.seek_back(end, width, max_rows);
        let before = out.rows.len();
        self.rows_forward(top, width, max_rows, out);
        // 最も古い行で止まったときは、`end` より後ろまで進んでいる。そのぶんを取り除く。
        while out.rows.len() > before {
            let last = out.rows[out.rows.len() - 1];
            if (ViewPos {
                line: last.line,
                row: last.row,
            }) < end
            {
                break;
            }
            out.rows.pop();
            out.text.truncate(last.text_start as usize);
            if let Some(extra) = &mut out.extra {
                extra
                    .clusters
                    .truncate(extra.clusters.partition_point(|c| c.byte < last.text_start));
            }
            out.spans.truncate(last.span_start as usize);
        }
        top
    }

    // ----- 開いた行 -----

    /// 開いた行を履歴から取り出す。画面を折り返し直すときに、画面側の続きとつなげるために使う。
    pub fn take_open_line(&mut self) -> Option<OpenLine> {
        if !self.open {
            return None;
        }
        let entry = self.active.lines.pop()?;
        let (text_start, span_start) = self
            .active
            .lines
            .last()
            .map_or((0, 0), |p| (p.text_end as usize, p.span_end as usize));
        let text = String::from_utf8(self.active.text[text_start..].to_vec()).unwrap_or_default();
        let spans = self.active.spans[span_start..]
            .iter()
            .map(|s| {
                (
                    self.active
                        .styles
                        .get(usize::from(s.style))
                        .copied()
                        .unwrap_or_default(),
                    s.len,
                )
            })
            .collect();
        let mut clusters = Vec::new();
        let first = self
            .active
            .clusters
            .partition_point(|c| (c.byte as usize) < text_start);
        for mut c in self.active.clusters.drain(first..) {
            c.byte -= text_start as u32;
            clusters.push(c);
        }
        self.active.text.truncate(text_start);
        self.active.spans.truncate(span_start);
        self.open = false;
        self.open_cells = 0;
        self.open_covered = 0;
        // 区切った行の続きだった場合は、戻すときにも同じ印を付ける。
        self.pending_cont = entry.flags & line_flag::CONT != 0;
        Some(OpenLine {
            text,
            clusters,
            spans,
            out_width: entry.out_width,
        })
    }
}

#[cfg(test)]
thread_local! {
    static WRAPPED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// ブロックの中を `pos` から下へ進み、表示行を `out` に足す。
///
/// `out` の行数が `limit` に達したら真を返す。`pos` は、次に読む位置へ進める。
fn emit_rows(
    history: &History,
    block: &BlockData,
    pos: &mut ViewPos,
    width: u16,
    limit: usize,
    out: &mut ViewRows,
    start: Option<&PageStart>,
) -> bool {
    let mut index = (pos.line - block.first_id) as usize;
    while index < block.lines.len() {
        let view = block.line(index);
        let first = history.first_cell(view.id);
        let mut cursor = SpanCursor::new(&view);
        let mut wrap = Wrap::new(view.text, view.is_ascii(), width).with_clusters(view.clusters);
        let mut row_start = 0;
        if pos.row != 0
            && let Some(saved) = start
            && saved.first_id == history.first_id()
            && history.open_line_id() != Some(view.id)
            && (saved.byte as usize) < view.text.len()
            && view.text.is_char_boundary(saved.byte as usize)
            && saved.cell <= saved.byte.saturating_mul(2)
        {
            wrap.resume(saved.byte, saved.cell);
            cursor.index = saved.span as usize;
            cursor.start = saved.span_start;
            row_start = pos.row;
        }
        for (row, seg) in (row_start..).zip(wrap) {
            #[cfg(test)]
            WRAPPED_ROWS.set(WRAPPED_ROWS.get() + 1);
            if row >= pos.row {
                out.push(&view, first, row, seg, &mut cursor);
                if out.rows.len() == 1
                    && seg.wraps
                    && !view.is_ascii()
                    && history.open_line_id() != Some(view.id)
                {
                    // 次に進むときは、今回の先頭行を読み終えた書式の区間からでよい。
                    out.extra.get_or_insert_default().start = Some(PageStart {
                        generation: history.generation,
                        first_id: history.first_id(),
                        line: view.id,
                        row,
                        width,
                        byte: seg.byte_start,
                        cell: seg.cell_start,
                        span: cursor.index as u32,
                        span_start: cursor.start,
                    });
                }
                if out.rows.len() >= limit {
                    *pos = if seg.wraps {
                        ViewPos {
                            line: view.id,
                            row: row + 1,
                        }
                    } else {
                        ViewPos {
                            line: view.id + 1,
                            row: 0,
                        }
                    };
                    return true;
                }
            }
        }
        index += 1;
        *pos = ViewPos {
            line: block.first_id + index as u64,
            row: 0,
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    #[test]
    fn trimming_releases_unused_cluster_space_without_losing_graphemes() {
        let mut term = crate::Terminal::new(80, 2, Default::default());
        let line = "e\u{301}".repeat(80);
        term.feed(format!("{line}\r\n").repeat(54).as_bytes());
        term.trim();
        let h = term.history();
        assert!(!h.active.clusters.is_empty());
        assert_eq!(h.active.clusters.len(), h.active.clusters.capacity());
        term.feed(b"next\r\n");
        assert_eq!(
            term.extract_text(TextPos { line: 0, cell: 0 }, TextPos { line: 0, cell: 80 }),
            line
        );
    }

    #[test]
    fn clearing_scrollback_releases_the_style_index() {
        let mut term = crate::Terminal::new(80, 2, Default::default());
        for i in 0..1024 {
            term.feed(format!("\x1b[38;2;0;{};{}mx", i / 256, i % 256).as_bytes());
        }
        term.feed(b"\r\n\r\n");
        assert!(term.history().active_map.capacity() >= 1024);
        term.feed(b"\x1b[3J");
        assert_eq!(term.history().line_count(), 0);
        assert_eq!(term.history().active_map.capacity(), 0);
    }

    #[test]
    fn scrolling_down_wraps_only_the_visible_rows() {
        let mut term = crate::Terminal::new(80, 40, HistoryConfig::default());
        term.feed("あ".repeat(8000).as_bytes());
        term.feed(b"\r\n");
        term.feed(&b"B\r\n".repeat(39));
        let h = term.history_mut();
        let start = h.seek_back(h.end_pos(), 80, 41);
        assert_eq!(start, ViewPos { line: 0, row: 159 });
        let mut out = ViewRows::new();
        h.rows_forward(start, 80, 40, &mut out);
        let second = out.rows[1];
        let from = ViewPos {
            line: second.line,
            row: second.row,
        };
        out.clear();
        let unpacked = h.stats().unpacked;
        WRAPPED_ROWS.set(0);
        assert_eq!(h.rows_forward(from, 80, 40, &mut out), h.end_pos());
        assert_eq!(h.stats().unpacked, unpacked);
        assert_eq!(out.text, "あ".repeat(1600));
        assert_eq!(out.rows.len(), 40);
        for (i, row) in out.rows.iter().enumerate() {
            assert_eq!((row.line, row.row), (0, 160 + i as u32));
            assert_eq!(row.cell_start, row.row * 80);
            assert_eq!(
                out.row_spans(i),
                &[ViewSpan {
                    style: Style::default(),
                    cells: 80
                }]
            );
        }
        let pos = |cell| TextPos { line: 0, cell };
        assert_eq!(
            term.extract_text(pos(second.cell_start), pos(16000)),
            out.text
        );
        assert_eq!(WRAPPED_ROWS.get(), 40);
    }

    /// 同じ範囲を新しい入れ物へ読み直して、位置、詰め物、書式、クラスタも比べる。
    fn check_page(h: &mut History, out: &mut ViewRows, from: ViewPos, width: u16, reused: bool) {
        out.clear();
        WRAPPED_ROWS.set(0);
        let end = h.rows_forward(from, width, 8, out);
        let wrapped = WRAPPED_ROWS.get();
        let mut fresh = ViewRows::new();
        WRAPPED_ROWS.set(0);
        assert_eq!(end, h.rows_forward(from, width, 8, &mut fresh));
        assert_eq!(
            wrapped,
            if reused {
                out.rows.len()
            } else {
                WRAPPED_ROWS.get()
            }
        );
        assert_eq!(out.rows, fresh.rows);
        assert_eq!(out.text, fresh.text);
        assert_eq!(out.spans, fresh.spans);
        for i in 0..out.rows.len() {
            assert!(out.row_cells(i).eq(fresh.row_cells(i)));
        }
    }

    #[test]
    fn scrolling_preserves_clusters_padding_and_styles_across_pages() {
        let mut t = crate::Terminal::new(
            20,
            3,
            HistoryConfig {
                block_bytes: 1024,
                keep_raw: 0,
                ..HistoryConfig::default()
            },
        );
        t.feed("先頭\r\n".as_bytes());
        t.feed(
            "\x1b[31mあい👩‍💻\x1b[32mうえおe\u{301}\x1b[0mか"
                .repeat(40)
                .as_bytes(),
        );
        t.feed(b"\r\n\r\n\r\n");
        let h = t.history_mut();
        h.compress_pending(0);
        assert!(h.stats().compressed_blocks > 0);
        let mut out = ViewRows::new();
        let at = |row| ViewPos { line: 1, row };
        check_page(h, &mut out, at(10), 5, false);
        assert!(out.rows.iter().any(|r| r.pad));
        let unpacked = h.stats().unpacked;
        check_page(h, &mut out, at(13), 5, true);
        check_page(h, &mut out, at(14), 5, true);
        assert_eq!(h.stats().unpacked, unpacked);
        check_page(h, &mut out, at(12), 5, false);
        check_page(h, &mut out, at(13), 6, false);
        check_page(h, &mut out, at(24), 6, false);
        check_page(h, &mut out, at(25), 1, false);
        check_page(h, &mut out, at(32), 1, true);
    }

    #[test]
    fn scrolling_rejects_open_discarded_and_unrelated_lines() {
        let mut t = crate::Terminal::new(20, 2, HistoryConfig::default());
        t.feed("あ".repeat(200).as_bytes());
        let mut out = ViewRows::new();
        let at = |row| ViewPos { line: 0, row };
        assert_eq!(t.history().open_line_id(), Some(0));
        check_page(t.history_mut(), &mut out, at(2), 5, false);
        check_page(t.history_mut(), &mut out, at(3), 5, false);
        t.history_mut().clear();
        t.feed("い".repeat(200).as_bytes());
        t.feed(b"\r\n\r\n");
        assert!(t.history().first_cell(0) > 0);
        check_page(t.history_mut(), &mut out, at(4), 5, false);
        check_page(t.history_mut(), &mut out, at(5), 5, true);

        let mut other = crate::Terminal::new(20, 2, HistoryConfig::default());
        other.feed("aう".repeat(200).as_bytes());
        other.feed(b"\r\n\r\n");
        check_page(other.history_mut(), &mut out, at(6), 5, false);
        other.history_mut().clear();
        other.feed("文字".repeat(200).as_bytes());
        other.feed(b"\r\n\r\n");
        check_page(other.history_mut(), &mut out, at(7), 5, false);
        assert_eq!(out.rows[0].line, 1);
    }

    #[test]
    fn scrolling_across_a_split_restarts_the_next_line() {
        let mut t = crate::Terminal::new(80, 2, HistoryConfig::default());
        t.feed("あ".repeat(MAX_LINE_CELLS as usize / 2 + 500).as_bytes());
        t.feed(b"\r\n\r\n");
        let h = t.history_mut();
        assert!(h.with_line(0, |l| l.is_split()).unwrap());
        let count = h.row_count(0, 79).unwrap();
        let mut out = ViewRows::new();
        let at = |row| ViewPos { line: 0, row };
        check_page(h, &mut out, at(count - 6), 79, false);
        check_page(h, &mut out, at(count - 2), 79, true);
        assert_eq!(out.rows[2].line, 1);
        check_page(h, &mut out, ViewPos { line: 1, row: 2 }, 79, false);
    }

    fn sample_block() -> BlockData {
        let mut b = BlockData::with_capacity(100, 0, 0, 0);
        b.styles.push(Style {
            fg: Color::indexed(2),
            ..Style::default()
        });
        b.text.extend_from_slice("hello".as_bytes());
        b.lines.push(LineEntry {
            text_end: 5,
            span_end: 0,
            out_width: 80,
            flags: line_flag::ASCII,
        });
        b.text.extend_from_slice("日本語".as_bytes());
        b.spans.push(Span { style: 1, len: 4 });
        b.lines.push(LineEntry {
            text_end: 14,
            span_end: 1,
            out_width: 80,
            flags: 0,
        });
        b.lines.push(LineEntry {
            text_end: 14,
            span_end: 1,
            out_width: 120,
            flags: line_flag::ASCII,
        });
        b
    }

    /// 圧縮して、小さな塊に分かれた記録へ書く。
    fn store(bytes: &[u8], plain_len: u32) -> (PackedLog, PackedRef) {
        let mut log = PackedLog::new(usize::MAX, 256);
        let at = log.push(bytes, plain_len);
        (log, at)
    }

    fn unpack(bytes: &[u8], plain_len: u32) -> Result<BlockData, CodecError> {
        let (log, at) = store(bytes, plain_len);
        let mut decoder = BlockDecoder::default();
        unpack_into(&mut decoder, 100, &log, &at)?;
        Ok(decoder.block)
    }

    #[test]
    fn index_entries_are_small() {
        assert_eq!(std::mem::size_of::<LineEntry>(), 12);
        assert_eq!(std::mem::size_of::<Span>(), 4);
        // よく縮む出力では、ブロックの一覧が上限の多くを使う。
        assert_eq!(std::mem::size_of::<Slot>(), 40);
    }

    #[test]
    fn encode_decode_round_trip() {
        let b = sample_block();
        let mut buf = Vec::new();
        encode_block(&b, &mut buf);
        let d = decode_block(100, &buf).unwrap();
        assert_eq!(d, b);
        assert_eq!(d.line(1).text, "日本語");
        assert_eq!(d.line(2).text, "");
        assert_eq!(d.line(2).out_width, 120);
    }

    #[test]
    fn pack_unpack_round_trip() {
        let b = sample_block();
        let (packed, plain_len) = pack_block(&b);
        assert_eq!(unpack(&packed, plain_len), Ok(b));
    }

    #[test]
    fn decoder_reuses_buffers_after_shrink_and_failed_decode() {
        let mut decoder = BlockDecoder::default();
        let large = sample_block();
        let (packed, len) = pack_block(&large);
        let (mut log, at) = store(&packed, len);
        unpack_into(&mut decoder, large.first_id, &log, &at).unwrap();
        assert_eq!(decoder.block, large);

        let mut invalid = Vec::new();
        encode_block(&large, &mut invalid);
        *invalid.last_mut().unwrap() = 0xff;
        assert_eq!(
            decode_into(&mut decoder, 200, &invalid),
            Err(CodecError::Inconsistent)
        );
        let mut wrong = at;
        wrong.plain_len += 1;
        assert_eq!(
            unpack_into(&mut decoder, 200, &log, &wrong),
            Err(CodecError::Lz4)
        );

        let mut small = BlockData::with_capacity(300, 0, 0, 0);
        small.lines.push(LineEntry {
            text_end: 0,
            span_end: 0,
            out_width: 0,
            flags: 0,
        });
        let (other, other_len) = pack_block(&small);
        let other = log.push(&other, other_len);
        unpack_into(&mut decoder, small.first_id, &log, &other).unwrap();
        assert_eq!(decoder.block, small);
        unpack_into(&mut decoder, large.first_id, &log, &at).unwrap();
        assert_eq!(decoder.block, large);
    }

    #[test]
    fn unpack_rejects_damage_in_any_chunk() {
        // 圧縮しても、いくつもの塊にまたがる中身にする。
        let mut b = BlockData::with_capacity(100, 0, 0, 0);
        for i in 0..400u32 {
            let line = format!("{:08x} request {i} done", i.wrapping_mul(0x9E37_79B9));
            b.text.extend_from_slice(line.as_bytes());
            b.lines.push(LineEntry {
                text_end: b.text.len() as u32,
                span_end: 0,
                out_width: 80,
                flags: line_flag::ASCII,
            });
        }
        let (packed, len) = pack_block(&b);
        let (log, at) = store(&packed, len);
        assert!(log.pieces(&at).count() > 3);
        assert_eq!(unpack(&packed, len).as_ref(), Ok(&b));
        for wrong in [0, len - 1, len + 1] {
            assert_eq!(unpack(&packed, wrong), Err(CodecError::Lz4), "{wrong}");
        }
        for i in 0..packed.len() {
            // 途中で切れていれば、どこで切れていても誤りとして返す。
            if i > 0 {
                assert_eq!(unpack(&packed[..i], len), Err(CodecError::Lz4), "{i}");
            }
            // どこを 1 バイト壊しても、異常終了しない。
            let mut bad = packed.clone();
            bad[i] ^= 0xFF;
            let _ = unpack(&bad, len);
        }
    }

    #[test]
    fn decode_rejects_overflowing_line_offsets() {
        // 2 行目で文字列か区間の累積位置が u64 に収まらなくなる。
        for mut data in [
            vec![FORMAT_VERSION, 2, 0, 0, 1, 1],
            vec![FORMAT_VERSION, 2, 1, 0, 0, 0, 0, 1],
        ] {
            put_varint(&mut data, u64::MAX);
            assert_eq!(decode_block(0, &data), Err(CodecError::Inconsistent));
        }
    }

    #[test]
    fn decode_rejects_damaged_input() {
        let b = sample_block();
        let mut buf = Vec::new();
        encode_block(&b, &mut buf);
        assert_eq!(
            decode_block(100, &buf[..buf.len() - 1]),
            Err(CodecError::Truncated)
        );
        let mut bad = buf.clone();
        bad[0] = 99;
        assert_eq!(decode_block(100, &bad), Err(CodecError::BadVersion));
        // どこを 1 バイト壊しても、異常終了しない。
        for i in 0..buf.len() {
            let mut bad = buf.clone();
            bad[i] ^= 0xFF;
            let _ = decode_block(100, &bad);
        }
    }
}
