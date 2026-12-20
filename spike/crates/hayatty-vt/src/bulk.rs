//! セルのまとめ書きと、まとめ読み。
//!
//! - [`write_ascii`]: 表示できる ASCII の連なりを、1 文字ごとに関数を呼ばずに、セルの列へ一括で書く。
//! - [`pack_ascii`]: ASCII だけの行のセルを、1 セル 1 バイトの文字列へ一括で詰める。履歴へ移すときに使う。
//!
//! x86_64 では SSE2 で 16 個ずつ処理する。ほかの CPU では、1 個ずつ処理する版を使う。
//! 16 個に満たない端数は、末尾の 16 個をもう一度処理して済ませる（同じ値を書くだけなので、重なってよい）。

use crate::cell::Cell;

/// `src` の各バイトを、雛形 `tmpl`（スタイルの番号など）を付けたセルにして `dst` へ書く。
///
/// `dst` と `src` の長さが違うときは、短いほうに合わせる。
#[inline]
pub fn write_ascii(dst: &mut [Cell], src: &[u8], tmpl: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 は x86_64 の基本機能で、必ず使える。
        unsafe { write_ascii_sse2(dst, src, tmpl) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        write_ascii_scalar(dst, src, tmpl)
    }
}

/// 1 文字ずつ書く版。SIMD 版の正しさを確かめる基準にも使う。
#[inline]
pub fn write_ascii_scalar(dst: &mut [Cell], src: &[u8], tmpl: u64) {
    for (cell, &b) in dst.iter_mut().zip(src) {
        *cell = Cell(tmpl | u64::from(b));
    }
}

/// SSE2 版。16 文字を 16 セル（128 バイト）に広げる。
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
fn write_ascii_sse2(dst: &mut [Cell], src: &[u8], tmpl: u64) {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi64x, _mm_setzero_si128,
        _mm_storeu_si128, _mm_unpackhi_epi8, _mm_unpackhi_epi16, _mm_unpackhi_epi32,
        _mm_unpacklo_epi8, _mm_unpacklo_epi16, _mm_unpacklo_epi32,
    };

    let n = dst.len().min(src.len());
    if n < 16 {
        write_ascii_scalar(&mut dst[..n], &src[..n], tmpl);
        return;
    }
    let zero = _mm_setzero_si128();
    let t = _mm_set1_epi64x(tmpl as i64);
    let mut i = 0;
    loop {
        // 最後の回は、末尾の 16 個に合わせる。
        let at = if i + 16 <= n { i } else { n - 16 };
        let s = &src[at..at + 16];
        let d = &mut dst[at..at + 16];
        // SAFETY: s はちょうど 16 バイトあり、整列を要求しない読み込みを使う。
        let v = unsafe { _mm_loadu_si128(s.as_ptr().cast::<__m128i>()) };
        // 0 を挟み込んで、8 → 16 → 32 → 64 ビットへ広げる。
        let lo = _mm_unpacklo_epi8(v, zero);
        let hi = _mm_unpackhi_epi8(v, zero);
        let quads = [
            _mm_unpacklo_epi16(lo, zero),
            _mm_unpackhi_epi16(lo, zero),
            _mm_unpacklo_epi16(hi, zero),
            _mm_unpackhi_epi16(hi, zero),
        ];
        let out = d.as_mut_ptr().cast::<__m128i>();
        for (k, q) in quads.into_iter().enumerate() {
            let a = _mm_or_si128(_mm_unpacklo_epi32(q, zero), t);
            let b = _mm_or_si128(_mm_unpackhi_epi32(q, zero), t);
            // SAFETY: d はちょうど 16 セル（128 バイト）ある。k は 0〜3 なので、書き込む先は
            // out から数えて 0〜7 番目の 16 バイトに収まる。Cell は u64 と同じ並びで、
            // 整列を要求しない書き込みを使う。
            unsafe {
                _mm_storeu_si128(out.add(2 * k), a);
                _mm_storeu_si128(out.add(2 * k + 1), b);
            }
        }
        if at + 16 >= n {
            break;
        }
        i += 16;
    }
}

/// `src` の各セルの下位 1 バイト（ASCII の文字）を `dst` へ詰める。値 0 のバイトは空白（0x20）にする。
///
/// 返り値は、全部のセルの OR と AND。呼び出し側は、これで「ASCII 以外が混ざっていないか」
/// 「全部が同じスタイルか」を判定する。`dst` と `src` の長さが違うときは、短いほうに合わせる。
#[inline]
pub fn pack_ascii(src: &[Cell], dst: &mut [u8]) -> (u64, u64) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 は x86_64 の基本機能で、必ず使える。
        unsafe { pack_ascii_sse2(src, dst) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        pack_ascii_scalar(src, dst)
    }
}

/// 1 個ずつ詰める版。SIMD 版の正しさを確かめる基準にも使う。
#[inline]
pub fn pack_ascii_scalar(src: &[Cell], dst: &mut [u8]) -> (u64, u64) {
    let mut all_or = 0u64;
    let mut all_and = u64::MAX;
    for (out, c) in dst.iter_mut().zip(src) {
        all_or |= c.0;
        all_and &= c.0;
        let b = c.0 as u8;
        *out = if b == 0 { 0x20 } else { b };
    }
    (all_or, all_and)
}

/// SSE2 版。16 セル（128 バイト）を 16 バイトに詰める。
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
fn pack_ascii_sse2(src: &[Cell], dst: &mut [u8]) -> (u64, u64) {
    use std::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_castps_si128, _mm_castsi128_ps, _mm_cmpeq_epi8,
        _mm_cvtsi128_si64, _mm_loadu_si128, _mm_or_si128, _mm_packs_epi32, _mm_packus_epi16,
        _mm_set1_epi8, _mm_set1_epi32, _mm_setzero_si128, _mm_shuffle_ps, _mm_storeu_si128,
        _mm_unpackhi_epi64,
    };

    let n = src.len().min(dst.len());
    if n < 16 {
        return pack_ascii_scalar(&src[..n], &mut dst[..n]);
    }
    let zero = _mm_setzero_si128();
    let low_byte = _mm_set1_epi32(0xFF);
    let space = _mm_set1_epi8(0x20);
    let mut acc_or = zero;
    let mut acc_and = _mm_set1_epi8(-1);
    let mut i = 0;
    loop {
        // 最後の回は、末尾の 16 個に合わせる。
        let at = if i + 16 <= n { i } else { n - 16 };
        let s = &src[at..at + 16];
        let d = &mut dst[at..at + 16];
        let p = s.as_ptr().cast::<__m128i>();
        let mut v = [zero; 8];
        for (k, slot) in v.iter_mut().enumerate() {
            // SAFETY: s はちょうど 16 セル（128 バイト）ある。k は 0〜7 なので、16 バイトずつ
            // 8 回の読み込みはその中に収まる。整列を要求しない読み込みを使う。
            *slot = unsafe { _mm_loadu_si128(p.add(k)) };
            acc_or = _mm_or_si128(acc_or, *slot);
            acc_and = _mm_and_si128(acc_and, *slot);
        }
        // 2 つのベクトル（64 ビット × 4）から、それぞれの下位 32 ビットを集めて 1 つにする。
        let low32 = |a: __m128i, b: __m128i| {
            let mixed = _mm_shuffle_ps::<0b10_00_10_00>(_mm_castsi128_ps(a), _mm_castsi128_ps(b));
            _mm_and_si128(_mm_castps_si128(mixed), low_byte)
        };
        // 32 → 16 → 8 ビットへ詰める。値は 0〜255 なので、飽和は起きない。
        let half0 = _mm_packs_epi32(low32(v[0], v[1]), low32(v[2], v[3]));
        let half1 = _mm_packs_epi32(low32(v[4], v[5]), low32(v[6], v[7]));
        let bytes = _mm_packus_epi16(half0, half1);
        let bytes = _mm_or_si128(bytes, _mm_and_si128(_mm_cmpeq_epi8(bytes, zero), space));
        // SAFETY: d はちょうど 16 バイトあり、整列を要求しない書き込みを使う。
        unsafe { _mm_storeu_si128(d.as_mut_ptr().cast::<__m128i>(), bytes) };
        if at + 16 >= n {
            break;
        }
        i += 16;
    }
    let all_or = _mm_cvtsi128_si64(acc_or) | _mm_cvtsi128_si64(_mm_unpackhi_epi64(acc_or, acc_or));
    let all_and =
        _mm_cvtsi128_si64(acc_and) & _mm_cvtsi128_si64(_mm_unpackhi_epi64(acc_and, acc_and));
    (all_or as u64, all_and as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 試験用の、種を固定した乱数。
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn simd_writes_the_same_cells_as_scalar() {
        let src: Vec<u8> = (0..400u32).map(|i| 0x20 + (i * 7 % 95) as u8).collect();
        let tmpl = Cell::narrow(0, 0xABCDEF).0;
        for len in 0..=300usize {
            for offset in 0..17usize {
                let s = &src[offset..offset + len];
                // 書き込む範囲の外に触れていないことも確かめるため、前後に番兵を置く。
                let sentinel = Cell(u64::MAX);
                let mut fast = vec![sentinel; len + 2];
                let mut slow = vec![sentinel; len + 2];
                write_ascii(&mut fast[1..len + 1], s, tmpl);
                write_ascii_scalar(&mut slow[1..len + 1], s, tmpl);
                assert_eq!(fast, slow, "len={len} offset={offset}");
                assert_eq!(fast[0], sentinel);
                assert_eq!(fast[len + 1], sentinel);
            }
        }
    }

    #[test]
    fn length_mismatch_uses_the_shorter_side() {
        let mut dst = vec![Cell::EMPTY; 40];
        write_ascii(&mut dst[..20], &[b'x'; 40], 0);
        assert!(dst[..20].iter().all(|c| c.codepoint() == u32::from(b'x')));
        assert!(dst[20..].iter().all(|c| *c == Cell::EMPTY));
        let mut dst = vec![Cell::EMPTY; 40];
        write_ascii(&mut dst, &[b'y'; 5], 0);
        assert!(dst[..5].iter().all(|c| c.codepoint() == u32::from(b'y')));
        assert!(dst[5..].iter().all(|c| *c == Cell::EMPTY));

        let cells = vec![Cell::narrow(u32::from(b'z'), 0); 40];
        let mut out = [0xEEu8; 40];
        pack_ascii(&cells, &mut out[..20]);
        assert!(out[..20].iter().all(|&b| b == b'z'));
        assert!(out[20..].iter().all(|&b| b == 0xEE));
    }

    #[test]
    fn every_byte_value_keeps_its_bits_when_written() {
        // 呼び出し側は ASCII しか渡さないが、どのバイトでも下位 8 ビットにそのまま入ること。
        let src: Vec<u8> = (0..=255u8).collect();
        let mut dst = vec![Cell::EMPTY; 256];
        let tmpl = Cell::narrow(0, 5).0;
        write_ascii(&mut dst, &src, tmpl);
        for (i, c) in dst.iter().enumerate() {
            assert_eq!(c.0, tmpl | i as u64);
        }
    }

    #[test]
    fn simd_packs_the_same_bytes_as_scalar() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for len in 0..=300usize {
            for variant in 0..6 {
                let cells: Vec<Cell> = (0..len)
                    .map(|_| {
                        let r = next(&mut state);
                        match variant {
                            // 全部が同じスタイルの ASCII。
                            0 => Cell::narrow(0x20 + (r % 95) as u32, 7),
                            // スタイルが混ざる。
                            1 => Cell::narrow(0x20 + (r % 95) as u32, (r >> 8) as u32 & 3),
                            // 何も書かれていないセルが混ざる。
                            2 if r.is_multiple_of(4) => Cell::EMPTY,
                            2 => Cell::narrow(0x20 + (r % 95) as u32, 0),
                            // 背景色つきで消去したセル（文字は無く、スタイルだけある）が混ざる。
                            3 if r.is_multiple_of(5) => Cell::blank(9),
                            3 => Cell::narrow(0x20 + (r % 95) as u32, 9),
                            // ASCII 以外が混ざる。詰めた結果は使われないが、OR で検出できること。
                            4 if r.is_multiple_of(7) => {
                                Cell(Cell::narrow(0x3042, 1).0 | Cell::WIDE_LEFT)
                            }
                            4 => Cell::narrow(0x20 + (r % 95) as u32, 1),
                            // どのビットも立ちうる値。
                            _ => Cell(r),
                        }
                    })
                    .collect();
                let mut fast = vec![0xAAu8; len + 2];
                let mut slow = vec![0xAAu8; len + 2];
                let a = pack_ascii(&cells, &mut fast[1..len + 1]);
                let b = pack_ascii_scalar(&cells, &mut slow[1..len + 1]);
                assert_eq!(a, b, "len={len} variant={variant}");
                assert_eq!(fast, slow, "len={len} variant={variant}");
                assert_eq!((fast[0], fast[len + 1]), (0xAA, 0xAA));
            }
        }
    }

    #[test]
    fn pack_turns_unwritten_cells_into_spaces() {
        let cells = [
            Cell::narrow(u32::from(b'a'), 0),
            Cell::EMPTY,
            Cell::narrow(u32::from(b'b'), 0),
        ];
        let mut out = [0u8; 3];
        let (all_or, all_and) = pack_ascii(&cells, &mut out);
        assert_eq!(&out, b"a b");
        assert_eq!(all_or, u64::from(b'a' | b'b'));
        assert_eq!(all_and, 0);
    }
}
