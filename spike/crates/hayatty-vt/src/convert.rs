//! 画面の 1 行（セルの列）を、UTF-8 の文字列へまとめて直す。
//!
//! 行を履歴へ移すときに使う。行を、同じスタイルが続く範囲ごとに見て、よくある並びをまとめて直す。
//!
//! - ASCII の連なり。幅 1 で、クラスタでなく、コードポイントが 0x80 未満のセル。
//!   何も書かれていないセル（コードポイント 0）は空白にする。8 セルずつ直す。
//! - 3 バイトになる全角文字の連なり（かな、漢字、全角の記号など）。左半分と右半分のセルを
//!   組にして、4 文字（8 セル）ずつ直す。
//! - そのほかの文字（幅 1 の 3 バイト文字、2 バイトか 4 バイトになる文字）は、1 文字ずつ直す。
//!
//! それ以外の並びが 1 つでもあれば、何も足さずに `None` を返す。書記素クラスタ、相手のいない
//! 右半分、右端の詰め物、サロゲートや範囲の外のコードポイントが、これにあたる。呼び出し側は、
//! その行を 1 セルずつ直す経路に任せる。こうして、珍しい並びの扱いを 1 か所にまとめている。
//!
//! 8 セルずつの処理に x86_64 では SSE2、Apple silicon では NEON を使う。ほかに 1 個ずつの版を持つ。

use std::mem::MaybeUninit;

use crate::cell::Cell;

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
use self::neon as blocks;
#[cfg(not(any(
    target_arch = "x86_64",
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
)))]
use self::scalar as blocks;
#[cfg(target_arch = "x86_64")]
use self::sse2 as blocks;

/// 直した行の性質。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowText {
    /// 足した文字列が ASCII だけでできている。
    pub ascii: bool,
}

/// スタイルの変わり目。行の `start` 番目のセルから、スタイルの番号が `style` になる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StyleRun {
    pub start: u32,
    pub style: u32,
}

/// スタイルから上のビット（文字、幅の種別、クラスタの印を除いた全部）。
const META: u64 = !Cell::CONTENT_MASK;

/// 1 セルから出るバイト数の上限。
const MAX_BYTES_PER_CELL: usize = 4;

/// 8 セルずつ直すときの、セルの数。
const BLOCK: usize = 8;

/// `row` の先頭 `take` セルを UTF-8 に直して、`text` の末尾へ足す。
///
/// `row` には、画面の 1 行の全体を渡す。`take` より後ろのセルは文字列にしないが、8 セルずつの
/// 処理が行の終わりの近くでも使えるように、読むことがある。`take` が `row` の長さを超えていれば、
/// 行の全体を直す。
///
/// スタイルの変わり目は、`runs` に入れて返す。前に入っていた中身は消す。先頭のセルのスタイルは
/// 入れないので、行の全体が同じスタイルなら、`runs` は空になる。
///
/// 扱えない並びが混ざっていたら `None` を返す。そのとき `text` の長さと中身は変わらない
/// （容量だけは増えていることがある）。`runs` の中身には意味が無い。
///
/// 返り値が `Some` のとき、足した文字列が表すセルの数は、`take` と `row` の長さの小さいほうに
/// 等しい。全角文字は右半分のセルと組で 2 セル、ほかの文字は 1 セルを占める。右半分のセルは、
/// 左半分と同じスタイルを持つ。
#[inline]
pub(crate) fn append_row(
    row: &[Cell],
    take: usize,
    text: &mut Vec<u8>,
    runs: &mut Vec<StyleRun>,
) -> Option<RowText> {
    #[cfg(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    ))]
    {
        // SAFETY: x86_64 の基本機能 SSE2 またはコンパイル時に有効な NEON だけを使う。
        unsafe { append_row_impl(row, take, text, runs) }
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    )))]
    {
        append_row_impl(row, take, text, runs)
    }
}

#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse2"))]
#[cfg_attr(
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ),
    target_feature(enable = "neon")
)]
fn append_row_impl(
    row: &[Cell],
    take: usize,
    text: &mut Vec<u8>,
    runs: &mut Vec<StyleRun>,
) -> Option<RowText> {
    runs.clear();
    let n = take.min(row.len());
    // 文字列にするセル。1 文字ずつ直すときは、この範囲の外を読まない。
    let src = &row[..n];
    let Some(first) = src.first() else {
        return Some(RowText { ascii: true });
    };
    let mut run_style = first.style();
    let old_len = text.len();
    // 最も長くなる場合（1 セル 4 バイト）の大きさを、先に 1 回だけ確保する。末尾の 4 バイトは、
    // 短い文字も 4 バイトの枠で書くための余白である。確保する大きさは、1 セルずつ直す経路と
    // 同じにしてある（どちらの経路でも、バッファの伸び方が同じになる）。
    let need = n * MAX_BYTES_PER_CELL + 4;
    text.reserve(need);
    let out = &mut text.spare_capacity_mut()[..need];

    let mut at = 0usize; // out へ書いたバイト数
    let mut i = 0usize; // 読み終えたセルの数
    let mut ascii = true;
    while i < n {
        // ここから、同じスタイルで、同じ種類の文字が続く範囲を処理する。範囲が終わると、ここへ戻る。
        let c = src[i].0;
        let meta = c & META;
        let style = Cell(meta).style();
        if style != run_style {
            runs.push(StyleRun {
                start: i as u32,
                style,
            });
            run_style = style;
        }
        // スタイルを打ち消した値。文字、幅の種別、クラスタの印だけが残る。同じ範囲のセルは、
        // `meta` との XOR で、スタイルから上のビットが全部 0 になる。
        let x = c ^ meta;

        if x < 0x80 {
            // ASCII。何も書かれていないセルを含む。
            if src.get(i + 1).is_none_or(|next| next.0 ^ meta >= 0x80) {
                // 1 セルだけ。スタイルが細かく変わる行で、8 セルぶんの処理を無駄にしない。
                out[at] = MaybeUninit::new(ascii_byte(x));
                at += 1;
                i += 1;
                continue;
            }
            // 2 セル以上続く。8 セルずつ直す。
            loop {
                let (Some(block), Some(frame)) =
                    (row[i..].first_chunk::<BLOCK>(), out.get_mut(at..at + BLOCK))
                else {
                    // 行の右端の近く（残りが 8 セル未満）。1 セルずつ直す。
                    while i < n {
                        let x = src[i].0 ^ meta;
                        if x >= 0x80 {
                            break;
                        }
                        out[at] = MaybeUninit::new(ascii_byte(x));
                        at += 1;
                        i += 1;
                    }
                    break;
                };
                let (bytes, valid) = blocks::ascii_x8(block, meta);
                frame.copy_from_slice(&bytes.map(MaybeUninit::new));
                if valid == BLOCK && i + BLOCK <= n {
                    // 8 セルとも直せた。進める量を定数にして、次の読み込みが判定の結果を待たないようにする。
                    at += BLOCK;
                    i += BLOCK;
                    continue;
                }
                // 文字列にしない範囲（`take` より後ろ）まで数えていたら、そこで切る。
                let valid = valid.min(n - i);
                at += valid;
                i += valid;
                break;
            }
            continue;
        }

        ascii = false;
        if x & Cell::WIDE_LEFT != 0 {
            // 全角文字の左半分。すぐ後ろに、同じスタイルの右半分が要る。
            if !is_spacer(src.get(i + 1), meta) {
                return None;
            }
            // 左半分の印を落とすと、コードポイントが残る。右端の詰め物とクラスタでは、
            // 0x40_0000 以上の値になり、下のどの範囲にも入らない。
            let cp = x ^ Cell::WIDE_LEFT;
            if !is_three_bytes(cp) {
                // 2 バイトか 4 バイトになる全角文字（絵文字など）。
                let (word, len) = encode_other(cp)?;
                put4(out, at, word);
                at += len;
                i += 2;
                continue;
            }
            // 3 バイトになる全角文字。次の文字も同じ種類なら、4 文字（8 セル）ずつ直す。
            let before = i;
            if src
                .get(i + 2)
                .is_some_and(|next| is_three_bytes(next.0 ^ (meta | Cell::WIDE_LEFT)))
            {
                while let (Some(block), Some(frame)) =
                    (row[i..].first_chunk::<BLOCK>(), out.get_mut(at..at + 14))
                {
                    let (head, tail, valid) = blocks::wide3_x4(block, meta);
                    // 6 バイトずつの 2 つを、8 バイトの枠で続けて書く。使うのは先頭の `3 * valid` バイト。
                    frame[..8].copy_from_slice(&head.map(MaybeUninit::new));
                    frame[6..].copy_from_slice(&tail.map(MaybeUninit::new));
                    if valid == BLOCK / 2 && i + BLOCK <= n {
                        // 4 文字とも直せた。進める量を定数にして、次の読み込みが判定の結果を待たないようにする。
                        at += 3 * (BLOCK / 2);
                        i += BLOCK;
                        continue;
                    }
                    // 組の両方のセルが、文字列にする範囲に入っているぶんだけを使う。
                    let valid = valid.min((n - i) / 2);
                    at += 3 * valid;
                    i += 2 * valid;
                    break;
                }
            }
            if i == before {
                // 1 文字だけ。次の文字が別の種類のときと、行の右端の近くで 8 セルを読めないとき。
                put4(out, at, encode3(cp as u32));
                at += 3;
                i += 2;
            }
            continue;
        }

        // 幅 1 の、ASCII でない文字（半角カナ、罫線、キリル文字など）。続くかぎり、1 文字ずつ直す。
        let mut x = x;
        loop {
            let (word, len) = if is_three_bytes(x) {
                (encode3(x as u32), 3)
            } else {
                // 相手のいない右半分、クラスタ、サロゲート、範囲の外の値は、ここで `None` になる。
                encode_other(x)?
            };
            put4(out, at, word);
            at += len;
            i += 1;
            let Some(next) = src.get(i) else { break };
            x = next.0 ^ meta;
            // ASCII、全角文字、スタイルの違うセルで、範囲が終わる。
            if !(0x80..Cell::WIDE_LEFT).contains(&x) {
                break;
            }
        }
    }

    // SAFETY: `out` は、上の `reserve(need)` で確保した余白の先頭 `need` バイトである。
    // 書き込みは `out[at] = ..`、`put4(out, at, ..)`、`out.get_mut(at..at + 8)`、
    // `out.get_mut(at..at + 14)` で取った範囲への書き込みのどれかを通り、どれも範囲を確かめてから書く。
    // `at` を進める量は、その位置から書いた量を超えない（1 バイト書いて 1、4 バイト書いて 4 以下、
    // 8 バイト書いて 8 以下、14 バイト書いて 12 以下）。したがって `out[..at]` の全部のバイトが書き込み済みで、
    // `at <= need` である。長さを `old_len + at` にしても、容量の中の初期化済みの範囲だけを指す。
    unsafe { text.set_len(old_len + at) };
    Some(RowText { ascii })
}

/// `next` が、スタイル `meta` の全角文字の右半分にあたるセルか。右半分は文字を持たない。
#[inline(always)]
fn is_spacer(next: Option<&Cell>, meta: u64) -> bool {
    next.is_some_and(|s| s.0 == (meta | Cell::WIDE_RIGHT))
}

/// 何も書かれていないセル（値 0）を空白にして、ASCII の 1 バイトにする。`x` は 0x80 未満であること。
#[inline(always)]
fn ascii_byte(x: u64) -> u8 {
    if x == 0 { b' ' } else { x as u8 }
}

/// 3 バイトになるコードポイント（0x800〜0xFFFF。サロゲートを除く）か。
#[inline(always)]
fn is_three_bytes(cp: u64) -> bool {
    cp.wrapping_sub(0x800) < 0xF800 && (cp & 0xF800) != 0xD800
}

/// 2 バイトか 4 バイトになるコードポイントを、UTF-8 にする。下位から順に詰めた値と、バイト数を返す。
///
/// ASCII、3 バイトになる値、サロゲート、範囲の外の値では `None` を返す。
#[inline(always)]
fn encode_other(cp: u64) -> Option<(u32, usize)> {
    if (0x80..0x800).contains(&cp) {
        let cp = cp as u32;
        Some(((0xC0 | (cp >> 6)) | ((0x80 | (cp & 0x3F)) << 8), 2))
    } else if (0x1_0000..0x11_0000).contains(&cp) {
        let cp = cp as u32;
        Some((
            (0xF0 | (cp >> 18))
                | ((0x80 | ((cp >> 12) & 0x3F)) << 8)
                | ((0x80 | ((cp >> 6) & 0x3F)) << 16)
                | ((0x80 | (cp & 0x3F)) << 24),
            4,
        ))
    } else {
        None
    }
}

/// 0x800〜0xFFFF のコードポイントを、UTF-8 の 3 バイトにする。下位から順に詰めた値を返す。
#[inline(always)]
fn encode3(cp: u32) -> u32 {
    0x0080_80E0 | (cp >> 12) | ((cp & 0x0FC0) << 2) | ((cp & 0x3F) << 16)
}

/// `word` の 4 バイトを、下位から順に `out[at..at + 4]` へ書く。
#[inline(always)]
fn put4(out: &mut [MaybeUninit<u8>], at: usize, word: u32) {
    out[at..at + 4].copy_from_slice(&word.to_le_bytes().map(MaybeUninit::new));
}

/// 8 セルずつ直す処理の、1 個ずつの版。SIMD 版の正しさを確かめる基準にも使う。
///
/// どちらの関数も、先頭から数えて「直せるセル」が続く数を返す。返したバイト列のうち、
/// その数に対応する先頭の部分だけが意味を持つ。
#[cfg(any(
    test,
    not(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    ))
))]
mod scalar {
    use super::{Cell, encode3};

    /// 8 セルを、スタイル `meta` の ASCII として 8 バイトにする。
    ///
    /// 返り値の数は、先頭から続く「スタイルが `meta` で、幅 1 で、クラスタでなく、コードポイントが
    /// 0x80 未満」のセルの数（0〜8）。
    pub(super) fn ascii_x8(cells: &[Cell; 8], meta: u64) -> ([u8; 8], usize) {
        let mut bytes = [0u8; 8];
        let mut valid = 8;
        for (j, cell) in cells.iter().enumerate() {
            let x = cell.0 ^ meta;
            if x >= 0x80 {
                valid = valid.min(j);
            }
            bytes[j] = if x as u8 == 0 { b' ' } else { x as u8 };
        }
        (bytes, valid)
    }

    /// 8 セルを、スタイル `meta` の全角文字 4 つ（左半分と右半分の組）として、3 バイトずつにする。
    ///
    /// 1 つめの返り値の先頭 6 バイトが 1〜2 文字目、2 つめの先頭 6 バイトが 3〜4 文字目。
    /// 返り値の数は、先頭から続く「左半分が 0x800〜0xFFFF（サロゲートを除く）のコードポイントを持ち、
    /// 右半分が文字を持たず、どちらもスタイルが `meta`」の組の数（0〜4）。
    pub(super) fn wide3_x4(cells: &[Cell; 8], meta: u64) -> ([u8; 8], [u8; 8], usize) {
        let mut out = [0u8; 16];
        let mut valid = 4;
        for j in 0..4 {
            let cp = cells[2 * j].0 ^ (meta | Cell::WIDE_LEFT);
            let spacer = cells[2 * j + 1].0 ^ (meta | Cell::WIDE_RIGHT);
            let ok = cp.wrapping_sub(0x800) < 0xF800 && (cp & 0xF800) != 0xD800 && spacer == 0;
            if !ok {
                valid = valid.min(j);
            }
            let word = encode3(cp as u32 & 0xFFFF).to_le_bytes();
            let at = if j < 2 { 3 * j } else { 8 + 3 * (j - 2) };
            out[at..at + 3].copy_from_slice(&word[..3]);
        }
        let mut head = [0u8; 8];
        let mut tail = [0u8; 8];
        head.copy_from_slice(&out[..8]);
        tail.copy_from_slice(&out[8..]);
        (head, tail, valid)
    }
}

/// 8 セルずつ直す NEON 版。返り値の意味はスカラー版と同じ。
#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon {
    use super::Cell;
    use std::arch::aarch64::{
        uint32x4_t, uint64x2_t, vandq_u32, vbicq_u32, vbsl_u8, vceq_u8, vceqq_u32, vcltq_u32,
        vcombine_u8, vcreate_u8, vdup_n_u8, vdupq_n_u32, vdupq_n_u64, veorq_u64, vget_lane_u64,
        vgetq_lane_u64, vld1q_u64_x4, vld2q_u64, vmovn_u32, vorrq_u32, vqmovn_high_u32,
        vqmovn_high_u64, vqmovn_u16, vqmovn_u32, vqmovn_u64, vqtbl1q_u8, vreinterpret_u64_u8,
        vreinterpret_u64_u16, vreinterpretq_u8_u32, vreinterpretq_u64_u8, vshlq_n_u32, vshrq_n_u32,
        vsubq_u32,
    };

    // 飽和させて縮めると、上位ビットにあるスタイルの違いも範囲外の値として残る。
    #[inline]
    #[target_feature(enable = "neon")]
    fn narrow(a: uint64x2_t, b: uint64x2_t, expected: u64) -> uint32x4_t {
        let m = vdupq_n_u64(expected);
        vqmovn_high_u64(vqmovn_u64(veorq_u64(a, m)), veorq_u64(b, m))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn ascii_x8(cells: &[Cell; 8], meta: u64) -> ([u8; 8], usize) {
        // SAFETY: Cell は u64 と同じ表現。配列からちょうど 8 個読む。
        let v = unsafe { vld1q_u64_x4(cells.as_ptr().cast()) };
        let lo = narrow(v.0, v.1, meta);
        let hi = narrow(v.2, v.3, meta);
        let bytes = vqmovn_u16(vqmovn_high_u32(vqmovn_u32(lo), hi));
        let high = vget_lane_u64::<0>(vreinterpret_u64_u8(bytes)) & 0x8080_8080_8080_8080;
        let valid = high.trailing_zeros() / 8;
        let padded = vbsl_u8(vceq_u8(bytes, vdup_n_u8(0)), vdup_n_u8(b' '), bytes);
        (
            vget_lane_u64::<0>(vreinterpret_u64_u8(padded)).to_le_bytes(),
            valid as usize,
        )
    }

    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn wide3_x4(cells: &[Cell; 8], meta: u64) -> ([u8; 8], [u8; 8], usize) {
        // SAFETY: Cell は u64 と同じ表現。4 個ずつ 2 回読み、偶数番と奇数番を分ける。
        let (a, b) = unsafe {
            (
                vld2q_u64(cells.as_ptr().cast()),
                vld2q_u64(cells.as_ptr().add(4).cast()),
            )
        };
        let cp = narrow(a.0, b.0, meta | Cell::WIDE_LEFT);
        let spacer = narrow(a.1, b.1, meta | Cell::WIDE_RIGHT);
        let in_range = vcltq_u32(vsubq_u32(cp, vdupq_n_u32(0x800)), vdupq_n_u32(0xf800));
        let surrogate = vceqq_u32(vandq_u32(cp, vdupq_n_u32(0xf800)), vdupq_n_u32(0xd800));
        let ok = vandq_u32(
            vbicq_u32(in_range, surrogate),
            vceqq_u32(spacer, vdupq_n_u32(0)),
        );
        // 有効な組は 16 ビットすべてが 1 になる。先頭から連続する組だけを数える。
        let valid = vget_lane_u64::<0>(vreinterpret_u64_u16(vmovn_u32(ok))).trailing_ones() / 16;

        // encode3 と同じ 3 バイトを各レーンに作り、2 文字ずつ 8 バイトの枠に詰める。
        let b0 = vorrq_u32(vdupq_n_u32(0x0080_80e0), vshrq_n_u32::<12>(cp));
        let b1 = vshlq_n_u32::<2>(vandq_u32(cp, vdupq_n_u32(0xfc0)));
        let b2 = vshlq_n_u32::<16>(vandq_u32(cp, vdupq_n_u32(0x3f)));
        let words = vreinterpretq_u8_u32(vorrq_u32(b0, vorrq_u32(b1, b2)));
        let indices = vcombine_u8(
            vcreate_u8(u64::from_le_bytes([0, 1, 2, 4, 5, 6, 255, 255])),
            vcreate_u8(u64::from_le_bytes([8, 9, 10, 12, 13, 14, 255, 255])),
        );
        let packed = vreinterpretq_u64_u8(vqtbl1q_u8(words, indices));
        (
            vgetq_lane_u64::<0>(packed).to_le_bytes(),
            vgetq_lane_u64::<1>(packed).to_le_bytes(),
            valid as usize,
        )
    }
}

/// 8 セルずつ直す処理の、SSE2 版。返り値の意味は [`scalar`] の同じ名前の関数と同じ。
///
/// `unsafe` は、2 セルを 16 バイトとして読む [`pair`] の 1 か所だけである。結果は値で返すので、
/// 書き込みにはポインタを使わない。
#[cfg(target_arch = "x86_64")]
mod sse2 {
    use std::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_andnot_si128, _mm_castps_si128, _mm_castsi128_ps,
        _mm_cmpeq_epi8, _mm_cmpeq_epi32, _mm_cmplt_epi32, _mm_cvtsi128_si64, _mm_loadu_si128,
        _mm_movemask_ps, _mm_or_si128, _mm_packs_epi32, _mm_packus_epi16, _mm_set_epi64x,
        _mm_set1_epi8, _mm_set1_epi32, _mm_set1_epi64x, _mm_setzero_si128, _mm_shuffle_ps,
        _mm_slli_epi32, _mm_srli_epi32, _mm_srli_epi64, _mm_unpackhi_epi32, _mm_unpackhi_epi64,
        _mm_unpacklo_epi32, _mm_unpacklo_epi64, _mm_xor_si128,
    };

    use super::Cell;

    /// `cells` の `k` 番目の組（2 セル）を、64 ビット × 2 のベクトルとして読む。
    #[inline]
    #[target_feature(enable = "sse2")]
    fn pair(cells: &[Cell; 8], k: usize) -> __m128i {
        let two: &[Cell; 2] = &cells.as_chunks::<2>().0[k];
        // SAFETY: `two` はちょうど 2 セル（16 バイト）を指す。`Cell` は `u64` と同じ並び
        // （`repr(transparent)`）なので、16 バイトをそのまま読める。整列を要求しない読み込みを使う。
        unsafe { _mm_loadu_si128(std::ptr::from_ref(two).cast::<__m128i>()) }
    }

    /// 2 つのベクトル（64 ビット × 2 ずつ）を、下位 32 ビット × 4 と、上位 32 ビット × 4 に分ける。
    #[inline]
    #[target_feature(enable = "sse2")]
    fn split(a: __m128i, b: __m128i) -> (__m128i, __m128i) {
        let (a, b) = (_mm_castsi128_ps(a), _mm_castsi128_ps(b));
        (
            _mm_castps_si128(_mm_shuffle_ps::<0b10_00_10_00>(a, b)),
            _mm_castps_si128(_mm_shuffle_ps::<0b11_01_11_01>(a, b)),
        )
    }

    /// 32 ビット × 4 の比較結果から、先頭から続く「真」の数を返す。
    #[inline]
    #[target_feature(enable = "sse2")]
    fn leading_true(mask: __m128i) -> u32 {
        (!(_mm_movemask_ps(_mm_castsi128_ps(mask)) as u32)).trailing_zeros()
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    pub(super) fn ascii_x8(cells: &[Cell; 8], meta: u64) -> ([u8; 8], usize) {
        // スタイルを打ち消す。直せるセルでは、下位 7 ビットのほかが全部 0 になる。
        let m = _mm_set1_epi64x(meta as i64);
        let (lo0, hi0) = split(
            _mm_xor_si128(pair(cells, 0), m),
            _mm_xor_si128(pair(cells, 1), m),
        );
        let (lo1, hi1) = split(
            _mm_xor_si128(pair(cells, 2), m),
            _mm_xor_si128(pair(cells, 3), m),
        );
        let zero = _mm_setzero_si128();
        let high = _mm_set1_epi32(!0x7F);
        let ok0 = _mm_cmpeq_epi32(_mm_or_si128(_mm_and_si128(lo0, high), hi0), zero);
        let ok1 = _mm_cmpeq_epi32(_mm_or_si128(_mm_and_si128(lo1, high), hi1), zero);
        let first = leading_true(ok0);
        let valid = if first < 4 {
            first
        } else {
            4 + leading_true(ok1)
        };
        // 32 → 16 → 8 ビットへ詰める。直せるセルの値は 0〜127 なので、飽和は起きない。
        let words = _mm_packs_epi32(lo0, lo1);
        let bytes = _mm_packus_epi16(words, words);
        // 何も書かれていないセル（値 0）は空白にする。
        let space = _mm_and_si128(_mm_cmpeq_epi8(bytes, zero), _mm_set1_epi8(0x20));
        let bytes = _mm_or_si128(bytes, space);
        (
            (_mm_cvtsi128_si64(bytes) as u64).to_le_bytes(),
            valid as usize,
        )
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    pub(super) fn wide3_x4(cells: &[Cell; 8], meta: u64) -> ([u8; 8], [u8; 8], usize) {
        // 左半分と右半分の、スタイルと幅の種別を打ち消す。直せる組は、32 ビット × 4 で見て
        // [コードポイント, 0, 0, 0] になる。
        let k = _mm_set_epi64x(
            (meta | Cell::WIDE_RIGHT) as i64,
            (meta | Cell::WIDE_LEFT) as i64,
        );
        let x0 = _mm_xor_si128(pair(cells, 0), k);
        let x1 = _mm_xor_si128(pair(cells, 1), k);
        let x2 = _mm_xor_si128(pair(cells, 2), k);
        let x3 = _mm_xor_si128(pair(cells, 3), k);
        // 4 × 4 の転置。組ごとの 32 ビット × 4 を、位置ごとの 32 ビット × 4 に並べ替える。
        let t0 = _mm_unpacklo_epi32(x0, x1);
        let t1 = _mm_unpacklo_epi32(x2, x3);
        let t2 = _mm_unpackhi_epi32(x0, x1);
        let t3 = _mm_unpackhi_epi32(x2, x3);
        let cp = _mm_unpacklo_epi64(t0, t1); // 各組の 0 番目。コードポイントにあたる
        let d1 = _mm_unpackhi_epi64(t0, t1);
        let d2 = _mm_unpacklo_epi64(t2, t3);
        let d3 = _mm_unpackhi_epi64(t2, t3);

        // コードポイントのほかのビットが全部 0 で、値が 0x800〜0xFFFF、サロゲートでないこと。
        let zero = _mm_setzero_si128();
        let rest = _mm_or_si128(_mm_or_si128(d1, d2), d3);
        let rest = _mm_or_si128(rest, _mm_and_si128(cp, _mm_set1_epi32(!0xFFFF)));
        let small = _mm_cmplt_epi32(cp, _mm_set1_epi32(0x800));
        let surrogate = _mm_cmpeq_epi32(
            _mm_and_si128(cp, _mm_set1_epi32(0xF800)),
            _mm_set1_epi32(0xD800),
        );
        let ok = _mm_andnot_si128(_mm_or_si128(small, surrogate), _mm_cmpeq_epi32(rest, zero));
        let valid = leading_true(ok);

        // 3 バイトに直す。32 ビットごとに、下位から順に 3 バイトを詰める。
        let b0 = _mm_srli_epi32::<12>(cp);
        let b1 = _mm_and_si128(_mm_slli_epi32::<2>(cp), _mm_set1_epi32(0x3F00));
        let b2 = _mm_and_si128(_mm_slli_epi32::<16>(cp), _mm_set1_epi32(0x3F_0000));
        let w = _mm_or_si128(
            _mm_or_si128(b0, b1),
            _mm_or_si128(b2, _mm_set1_epi32(0x0080_80E0)),
        );
        let w = _mm_and_si128(w, _mm_set1_epi32(0x00FF_FFFF));
        // 32 ビットごとの 3 バイトを、64 ビットごとの 6 バイトへ詰める（上位の 3 バイトを 1 バイト下げる）。
        let low32 = _mm_set1_epi64x(0xFFFF_FFFF);
        let q = _mm_or_si128(
            _mm_and_si128(w, low32),
            _mm_srli_epi64::<8>(_mm_andnot_si128(low32, w)),
        );
        let head = _mm_cvtsi128_si64(q) as u64;
        let tail = _mm_cvtsi128_si64(_mm_unpackhi_epi64(q, q)) as u64;
        (head.to_le_bytes(), tail.to_le_bytes(), valid as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn narrow(c: char, style: u32) -> Cell {
        Cell::narrow(c as u32, style)
    }

    fn wide(c: char, style: u32) -> [Cell; 2] {
        let left = Cell(Cell::narrow(c as u32, style).0 | Cell::WIDE_LEFT);
        let right = Cell(Cell::blank(style).0 | Cell::WIDE_RIGHT);
        [left, right]
    }

    /// 文字列から、正しい並びの行を作る。`is_wide` が真の文字は全角にする。
    fn row_of(text: &str, is_wide: impl Fn(char) -> bool, style: u32) -> Vec<Cell> {
        let mut row = Vec::new();
        for c in text.chars() {
            if is_wide(c) {
                row.extend(wide(c, style));
            } else {
                row.push(narrow(c, style));
            }
        }
        row
    }

    /// セルを 1 つずつ見て求めた、スタイルの変わり目。
    fn runs_by_cell(cells: &[Cell]) -> Vec<StyleRun> {
        let mut runs = Vec::new();
        for i in 1..cells.len() {
            if cells[i].style() != cells[i - 1].style() {
                runs.push(StyleRun {
                    start: i as u32,
                    style: cells[i].style(),
                });
            }
        }
        runs
    }

    /// `append_row` を呼ぶ。直せたときは、スタイルの変わり目が、セルを 1 つずつ見た結果と同じことも確かめる。
    fn append(row: &[Cell], take: usize, text: &mut Vec<u8>) -> Option<RowText> {
        // 前に入っていた変わり目を消すことも確かめる。
        let mut runs = vec![StyleRun {
            start: 99,
            style: 99,
        }];
        let got = append_row(row, take, text, &mut runs)?;
        assert_eq!(runs, runs_by_cell(&row[..take.min(row.len())]), "{row:?}");
        Some(got)
    }

    fn convert(row: &[Cell]) -> Option<(String, RowText)> {
        // 前に入っていた中身を壊さないことも確かめる。
        let mut text = b"<<".to_vec();
        let got = append(row, row.len(), &mut text)?;
        assert_eq!(&text[..2], b"<<");
        Some((String::from_utf8(text[2..].to_vec()).expect("UTF-8"), got))
    }

    /// 直した行の、スタイルの変わり目。
    fn runs_of(row: &[Cell]) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        append_row(row, row.len(), &mut Vec::new(), &mut runs).expect("扱える行");
        runs.iter().map(|r| (r.start, r.style)).collect()
    }

    /// 試験用の、種を固定した乱数。
    #[cfg(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    ))]
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn empty_row_adds_nothing() {
        let mut text = b"abc".to_vec();
        let got = append(&[], 0, &mut text).unwrap();
        assert_eq!(text, b"abc");
        assert!(got.ascii);
    }

    #[test]
    fn ascii_japanese_and_other_lengths() {
        let is_wide = |c: char| c >= '\u{1100}' && c != '\u{FF76}' && c != '\u{2514}';
        for text in [
            "hello, world",
            "日本語のログ",
            "12:34:56 [情報] 設定を読み込みました。 (12 件)",
            "é and ß are two bytes, ｶ is half-width, └ is narrow",
            "絵文字 😀 と 𠮷野家 と 𝒜",
            "a",
            "あ",
            "😀",
            "全角だけが長く続く行は四文字ずつまとめて直すので端数の扱いも確かめる",
            "ascii only, long enough to take the eight-cell path more than once.",
        ] {
            for style in [0, 3] {
                let row = row_of(text, is_wide, style);
                let (got, info) = convert(&row).unwrap_or_else(|| panic!("{text:?} は扱えるはず"));
                assert_eq!(got, text);
                assert_eq!(info.ascii, text.is_ascii(), "{text:?}");
                assert!(runs_of(&row).is_empty(), "{text:?}");
            }
        }
    }

    #[test]
    fn every_prefix_and_suffix_of_a_mixed_row() {
        // 8 セルずつの処理と 1 つずつの処理の境目を、全部の位置で通す。
        let is_wide = |c: char| c >= '\u{1100}' && c != '\u{FF76}';
        let text =
            "12:34:56 [情報] 設定ファイルを読み込みました。ｶﾅ (12 件) /var/log/app.log é😀終わり";
        let chars: Vec<char> = text.chars().collect();
        for start in 0..chars.len() {
            for end in start..=chars.len() {
                let part: String = chars[start..end].iter().collect();
                let row = row_of(&part, is_wide, 1);
                let (got, info) = convert(&row).unwrap();
                assert_eq!(got, part, "{start}..{end}");
                assert_eq!(info.ascii, part.is_ascii());
            }
        }
    }

    #[test]
    fn cells_after_the_taken_part_do_not_change_the_result() {
        // 行の先頭 `take` セルを直した結果は、その後ろに何があっても、先頭の部分だけを直した結果と同じ。
        // 8 セルずつの処理は後ろのセルまで読むので、後ろに「直せる並び」が続く場合を特に確かめる。
        let is_wide = |c: char| c >= '\u{1100}' && c != '\u{FF76}';
        let text = "12:34:56 [情報] 設定を読み込みました。ｶﾅ id=1f é😀 終わり";
        let head = row_of(text, is_wide, 1);
        let tails: Vec<(&str, Vec<Cell>)> = vec![
            ("何も無い", Vec::new()),
            ("何も書かれていないセル", vec![Cell::EMPTY; 20]),
            (
                "同じスタイルの、背景色つきで消去したセル",
                vec![Cell::blank(1); 20],
            ),
            (
                "同じスタイルの ASCII",
                row_of("more ascii text follows", |_| false, 1),
            ),
            (
                "同じスタイルの全角文字",
                row_of("全角文字が続く場合", |_| true, 1),
            ),
            (
                "違うスタイルの全角文字",
                row_of("全角文字が続く場合", |_| true, 2),
            ),
            (
                "右端の詰め物",
                vec![Cell(Cell::blank(1).0 | Cell::WRAP_PAD)],
            ),
            (
                "右半分だけ",
                vec![Cell(Cell::blank(1).0 | Cell::WIDE_RIGHT); 9],
            ),
        ];
        for (name, tail) in &tails {
            let mut row = head.clone();
            row.extend(tail.iter().copied());
            for take in 0..=head.len() {
                let mut whole = b"<".to_vec();
                let mut alone = b"<".to_vec();
                let a = append(&row, take, &mut whole);
                let b = append(&row[..take], take, &mut alone);
                assert_eq!(a, b, "{name} take={take}");
                assert_eq!(whole, alone, "{name} take={take}");
                // 全角文字の途中で切った場合だけ、扱えない並びになる。
                let cut_in_pair = take > 0
                    && take < row.len()
                    && (row[take - 1].0 & Cell::CONTENT_MASK & Cell::WIDE_LEFT) != 0
                    && row[take - 1].kind() == crate::cell::WidthKind::WideLeft;
                assert_eq!(a.is_none(), cut_in_pair, "{name} take={take}");
            }
            // 長さを超える指定は、行の全体を直す。
            let mut over = Vec::new();
            let mut exact = Vec::new();
            assert_eq!(
                append(&row, row.len() + 5, &mut over),
                append(&row, row.len(), &mut exact),
                "{name}"
            );
            assert_eq!(over, exact, "{name}");
        }
    }

    #[test]
    fn dense_rows_fit_in_the_reserved_space() {
        // 1 セルが 4 バイトになる文字が続いた後に、8 セルずつの処理が使える並びが来る場合。
        // 出力の余白が足りないときは、1 文字ずつの手順で直す。
        for lead in 0..12usize {
            for tail_pairs in 0..6usize {
                for extra in [0usize, 3, 9] {
                    let mut row = vec![Cell::narrow(0x1D49C, 0); lead];
                    let mut expected = "\u{1D49C}".repeat(lead);
                    for _ in 0..tail_pairs {
                        row.extend(wide('終', 0));
                        expected.push('終');
                    }
                    let take = row.len();
                    row.extend(std::iter::repeat_n(Cell::EMPTY, extra));
                    let mut text = Vec::new();
                    let got = append(&row, take, &mut text);
                    assert!(got.is_some() || take == 0, "lead={lead} tail={tail_pairs}");
                    assert_eq!(String::from_utf8(text).unwrap(), expected);
                    // ASCII が続く場合も同じ。
                    let mut row = vec![Cell::narrow(0x1D49C, 0); lead];
                    row.extend(row_of("abcdefghij", |_| false, 0));
                    let take = row.len();
                    row.extend(std::iter::repeat_n(Cell::EMPTY, extra));
                    let mut text = Vec::new();
                    append(&row, take, &mut text).unwrap();
                    assert_eq!(
                        String::from_utf8(text).unwrap(),
                        format!("{}abcdefghij", "\u{1D49C}".repeat(lead))
                    );
                }
            }
        }
    }

    #[test]
    fn unwritten_cells_become_spaces() {
        let row = [
            narrow('a', 0),
            Cell::EMPTY,
            Cell::blank(7),
            narrow('b', 0),
            Cell::EMPTY,
        ];
        let (got, info) = convert(&row).unwrap();
        assert_eq!(got, "a  b ");
        assert!(info.ascii);
        // 背景色つきで消去したセルは、スタイルが違う。
        assert_eq!(runs_of(&row), [(2, 7), (3, 0)]);

        // 8 セルずつの処理でも同じになる。
        let mut row = vec![Cell::blank(4); 20];
        row[3] = narrow('x', 4);
        row[17] = narrow('y', 4);
        let (got, info) = convert(&row).unwrap();
        assert_eq!(got, "   x             y  ");
        assert!(info.ascii);
        assert!(runs_of(&row).is_empty());
    }

    #[test]
    fn style_changes_are_reported() {
        let mut row = row_of("abc", |_| false, 1);
        row.extend(wide('漢', 1));
        assert!(runs_of(&row).is_empty());
        row.extend(wide('字', 2));
        row.extend(wide('で', 2));
        row.push(narrow('!', 0));
        let (got, _) = convert(&row).unwrap();
        assert_eq!(got, "abc漢字で!");
        // 変わり目の位置は、セルで数える。全角文字は 2 セルである。
        assert_eq!(runs_of(&row), [(5, 2), (9, 0)]);
        // スタイルより上のビットが違っても、スタイルが同じなら、変わり目にしない。
        let mut row = row_of("abc", |_| false, 1);
        row.push(Cell(narrow('d', 1).0 | 1 << 48));
        row.push(narrow('e', 1));
        let (got, _) = convert(&row).unwrap();
        assert_eq!(got, "abcde");
        assert!(runs_of(&row).is_empty());
        // スタイルが細かく変わる長い行。文字の種類が同じでも違っても、変わり目を落とさない。
        let text = "色が一文字ごとに変わる行も、文字列は同じになる。abcdefghijklmnop ｶﾅ éß 😀😁";
        for period in [1usize, 2, 3, 5, 8] {
            let mut row = Vec::new();
            for (i, c) in text.chars().enumerate() {
                let style = ((i / period) % 3) as u32;
                if c.is_ascii() || matches!(c, 'ｶ' | 'ﾅ' | 'é' | 'ß') {
                    row.push(narrow(c, style));
                } else {
                    row.extend(wide(c, style));
                }
            }
            // `convert` が、変わり目を、セルを 1 つずつ見た結果と比べる。
            let (got, _) = convert(&row).unwrap();
            assert_eq!(got, text);
            assert!(!runs_of(&row).is_empty());
        }
    }

    #[test]
    fn unusual_rows_are_left_to_the_caller() {
        let [left, right] = wide('漢', 5);
        let cases: Vec<(&str, Vec<Cell>)> = vec![
            (
                "クラスタ",
                vec![narrow('a', 0), narrow('e', 0).with_cluster(0)],
            ),
            ("全角のクラスタ", vec![left.with_cluster(0), right]),
            ("相手のいない右半分", vec![narrow('a', 0), right]),
            ("右半分の無い左半分（行末）", vec![narrow('a', 0), left]),
            ("右半分の無い左半分（途中）", vec![left, narrow('a', 5)]),
            (
                "スタイルの違う右半分",
                vec![left, Cell(Cell::blank(6).0 | Cell::WIDE_RIGHT)],
            ),
            ("文字を持つ右半分", vec![left, Cell(right.0 | 0x41)]),
            ("詰め物", vec![narrow('a', 0), Cell(Cell::WRAP_PAD)]),
            ("サロゲート", vec![Cell::narrow(0xD800, 0)]),
            ("サロゲートの終わり", vec![Cell::narrow(0xDFFF, 0)]),
            ("範囲の外", vec![Cell::narrow(0x11_0000, 0)]),
            ("最大の値", vec![Cell::narrow(0x1F_FFFF, 0)]),
            (
                "全角の印が付いた ASCII",
                vec![Cell(narrow('a', 0).0 | Cell::WIDE_LEFT), right],
            ),
            (
                "4 バイトの全角で、右半分が無い",
                vec![Cell(Cell::narrow(0x1F600, 0).0 | Cell::WIDE_LEFT)],
            ),
        ];
        for (name, bad) in cases {
            // 珍しい並びを、行の先頭、8 セルずつ直す範囲の途中、行の終わりに置く。
            for lead in [0usize, 3, 8, 13] {
                for trail in [0usize, 9] {
                    let mut row = Vec::new();
                    for _ in 0..lead {
                        row.extend(wide('前', 5));
                    }
                    row.extend(bad.iter().copied());
                    for _ in 0..trail {
                        row.push(narrow('z', 5));
                    }
                    let mut text = b"keep".to_vec();
                    assert_eq!(
                        append(&row, row.len(), &mut text),
                        None,
                        "{name} lead={lead} trail={trail}"
                    );
                    assert_eq!(text, b"keep", "{name}");
                }
            }
        }
    }

    #[test]
    fn boundary_codepoints_encode_like_std() {
        // 長さが変わる境目と、サロゲートの前後。
        for cp in [
            0x01u32, 0x20, 0x7E, 0x7F, 0x80, 0x7FF, 0x800, 0xFFF, 0x1000, 0xD7FF, 0xE000, 0xFFFD,
            0xFFFF, 0x1_0000, 0x1_F600, 0x10_FFFF,
        ] {
            let c = char::from_u32(cp).expect("正しいコードポイント");
            for as_wide in [false, true] {
                if as_wide && cp < 0x80 {
                    continue;
                }
                // 1 文字だけの行と、8 セルずつ直す長さの行。
                for count in [1usize, 4, 9] {
                    let mut row = Vec::new();
                    for _ in 0..count {
                        if as_wide {
                            row.extend(wide(c, 9));
                        } else {
                            row.push(narrow(c, 9));
                        }
                    }
                    let (got, info) = convert(&row).unwrap();
                    assert_eq!(
                        got,
                        c.to_string().repeat(count),
                        "U+{cp:04X} wide={as_wide}"
                    );
                    assert_eq!(info.ascii, cp < 0x80);
                }
            }
        }
    }

    #[test]
    fn every_codepoint_matches_std_encoding() {
        // 全部のコードポイントを、幅 1 のセルと、全角の組として直す。標準ライブラリの符号化と一致すること。
        let mut text = Vec::new();
        let mut expected = Vec::new();
        for cp in 1..=0x10_FFFFu32 {
            let std_char = char::from_u32(cp);
            for as_wide in [false, true] {
                if as_wide && cp < 0x80 {
                    continue;
                }
                // 全角は 4 組並べて、8 セルずつ直す処理を通す。
                let row: Vec<Cell> = if as_wide {
                    let [l, r] = [
                        Cell(Cell::narrow(cp, 2).0 | Cell::WIDE_LEFT),
                        Cell(Cell::blank(2).0 | Cell::WIDE_RIGHT),
                    ];
                    vec![l, r, l, r, l, r, l, r]
                } else {
                    vec![Cell::narrow(cp, 2)]
                };
                text.clear();
                let got = append(&row, row.len(), &mut text);
                match std_char {
                    Some(c) => {
                        let mut buf = [0u8; 4];
                        let one = c.encode_utf8(&mut buf).as_bytes();
                        expected.clear();
                        for _ in 0..if as_wide { 4 } else { 1 } {
                            expected.extend_from_slice(one);
                        }
                        assert_eq!(text, expected, "U+{cp:04X} wide={as_wide}");
                        assert!(got.is_some());
                    }
                    None => {
                        assert_eq!(got, None, "U+{cp:04X} wide={as_wide}");
                        assert!(text.is_empty());
                    }
                }
            }
        }
    }

    /// 乱数で、8 セルの並びを作る。先頭の何個かは直せる並びで、その後ろに、直せないセルや
    /// どのビットも立ちうる値を置く。
    #[cfg(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    ))]
    fn random_block(state: &mut u64, meta: u64, wide: bool) -> [Cell; 8] {
        let mut block = [Cell::EMPTY; 8];
        let good = (next(state) % 9) as usize;
        for (j, cell) in block.iter_mut().enumerate() {
            let r = next(state);
            let valid = if !wide {
                meta | (r % 0x80)
            } else if j % 2 == 0 {
                // 全角の左半分。
                let cp = 0x800 + r % 0xF800;
                let cp = if (0xD800..0xE000).contains(&cp) {
                    0x3042
                } else {
                    cp
                };
                meta | Cell::WIDE_LEFT | cp
            } else {
                meta | Cell::WIDE_RIGHT
            };
            let value = if j < good {
                valid
            } else {
                match r >> 60 {
                    // 直せる並びが、そのまま続く。
                    0..=5 => valid,
                    // スタイルから上のビットが 1 つ違う。
                    6 => valid ^ (1 << (24 + (r >> 8) % 40)),
                    // 中身のビットが 1 つ違う。
                    7..=9 => valid ^ (1 << ((r >> 8) % 24)),
                    // サロゲート。
                    10 => (valid & !Cell::CP_MASK) | (0xD800 + (r >> 8) % 0x800),
                    // 長さが変わる境目。
                    11 => {
                        let edges = [0x7Fu64, 0x80, 0x7FF, 0x800, 0xFFFF, 0x1_0000];
                        (valid & !Cell::CP_MASK) | edges[(r >> 8) as usize % edges.len()]
                    }
                    // どのビットも立ちうる値。
                    _ => next(state),
                }
            };
            *cell = Cell(value);
        }
        block
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )
    ))]
    #[test]
    fn simd_blocks_agree_with_scalar_blocks() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for round in 0..200_000u32 {
            let meta = match round % 4 {
                0 => 0,
                1 => 7 << Cell::STYLE_SHIFT,
                2 => next(&mut state) & META,
                _ => (0xFF_FFFF << Cell::STYLE_SHIFT) | (1 << 63),
            };
            let block = random_block(&mut state, meta, false);
            // SAFETY: x86_64 の基本機能 SSE2 またはコンパイル時に有効な NEON だけを使う。
            let (fast, fast_valid) = unsafe { blocks::ascii_x8(&block, meta) };
            let (slow, slow_valid) = scalar::ascii_x8(&block, meta);
            assert_eq!(fast_valid, slow_valid, "ascii {block:?}");
            assert_eq!(fast[..fast_valid], slow[..slow_valid], "ascii {block:?}");

            let block = random_block(&mut state, meta, true);
            // SAFETY: 同上。
            let (fast_head, fast_tail, fast_valid) = unsafe { blocks::wide3_x4(&block, meta) };
            let (slow_head, slow_tail, slow_valid) = scalar::wide3_x4(&block, meta);
            assert_eq!(fast_valid, slow_valid, "wide {block:?}");
            let join = |head: [u8; 8], tail: [u8; 8]| {
                let mut all = head[..6].to_vec();
                all.extend_from_slice(&tail[..6]);
                all
            };
            assert_eq!(
                join(fast_head, fast_tail)[..3 * fast_valid],
                join(slow_head, slow_tail)[..3 * slow_valid],
                "wide {block:?}"
            );
        }
    }

    #[test]
    fn scalar_blocks_count_the_valid_prefix() {
        // 基準にする 1 個ずつの版そのものを、標準ライブラリの符号化と照らす。
        let meta = 9 << Cell::STYLE_SHIFT;
        let text = "あいうえ";
        let mut block = [Cell::EMPTY; 8];
        for (j, c) in text.chars().enumerate() {
            block[2 * j] = Cell(meta | Cell::WIDE_LEFT | c as u64);
            block[2 * j + 1] = Cell(meta | Cell::WIDE_RIGHT);
        }
        let (head, tail, valid) = scalar::wide3_x4(&block, meta);
        assert_eq!(valid, 4);
        assert_eq!([&head[..6], &tail[..6]].concat(), text.as_bytes());
        // 3 つめの組の右半分が違うと、そこで止まる。
        block[5] = Cell(meta | Cell::WIDE_RIGHT | 1);
        assert_eq!(scalar::wide3_x4(&block, meta).2, 2);
        // スタイルが違うと、先頭で止まる。
        assert_eq!(scalar::wide3_x4(&block, 0).2, 0);

        let mut block = [Cell(meta); 8];
        for (j, b) in b"ab d".iter().enumerate() {
            block[j] = Cell(meta | if *b == b' ' { 0 } else { u64::from(*b) });
        }
        block[5] = Cell(meta | 0x80);
        let (bytes, valid) = scalar::ascii_x8(&block, meta);
        assert_eq!(valid, 5);
        assert_eq!(&bytes[..5], b"ab d ");
    }
}
