//! 表示できる ASCII（0x20〜0x7E）が先頭から何バイト続くかを数える。
//!
//! パーサの高速経路は、この長さぶんをまとめて画面へ書く。止まるのは、
//! C0 制御文字（0x00〜0x1F）、DEL（0x7F）、UTF-8 の構成バイト（0x80 以上）である。

/// 1 バイトずつ調べる版。SIMD 版の正しさを確かめる基準にも使う。
#[inline]
pub fn printable_run_scalar(buf: &[u8]) -> usize {
    buf.iter()
        .position(|&b| !(0x20..=0x7E).contains(&b))
        .unwrap_or(buf.len())
}

/// その CPU で使える最も速い版を呼ぶ。
#[inline]
pub fn printable_run(buf: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 は x86_64 の基本機能で、必ず使える。
        unsafe { printable_run_sse2(buf) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON は aarch64 の基本機能で、必ず使える。
        unsafe { printable_run_neon(buf) }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        printable_run_scalar(buf)
    }
}

/// SSE2 版。16 バイトずつ調べ、端数は 1 バイトずつ調べる。
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
fn printable_run_sse2(buf: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_cmplt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8,
    };

    let lo = _mm_set1_epi8(0x20);
    let del = _mm_set1_epi8(0x7F);
    let mut done = 0;
    let (chunks, rest) = buf.as_chunks::<16>();
    for chunk in chunks {
        // SAFETY: chunk は 16 バイトの配列で、整列を要求しない読み込みを使う。
        let v = unsafe { _mm_loadu_si128(chunk.as_ptr().cast::<__m128i>()) };
        // 符号つきの比較なので、0x80 以上（負の数）も「0x20 より小さい」に入る。
        let stop = _mm_or_si128(_mm_cmplt_epi8(v, lo), _mm_cmpeq_epi8(v, del));
        let mask = _mm_movemask_epi8(stop) as u32;
        if mask != 0 {
            return done + mask.trailing_zeros() as usize;
        }
        done += 16;
    }
    done + printable_run_scalar(rest)
}

/// NEON 版。16 バイトずつ調べ、端数は 1 バイトずつ調べる。
#[cfg(target_arch = "aarch64")]
#[inline]
#[target_feature(enable = "neon")]
fn printable_run_neon(buf: &[u8]) -> usize {
    use std::arch::aarch64::{
        vceqq_u8, vcltq_s8, vdupq_n_s8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8,
        vreinterpret_u64_u8, vreinterpretq_s8_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };

    let lo = vdupq_n_s8(0x20);
    let del = vdupq_n_u8(0x7F);
    let mut done = 0;
    let (chunks, rest) = buf.as_chunks::<16>();
    for chunk in chunks {
        // SAFETY: chunk は 16 バイトの配列である。
        let v = unsafe { vld1q_u8(chunk.as_ptr()) };
        // 符号つきの比較なので、0x80 以上（負の数）も「0x20 より小さい」に入る。
        let stop = vorrq_u8(vcltq_s8(vreinterpretq_s8_u8(v), lo), vceqq_u8(v, del));
        // 16 バイトのマスクを、1 バイトあたり 4 ビットの 64 ビット値に詰める。
        let nibbles = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
            vreinterpretq_u16_u8(stop),
        )));
        if nibbles != 0 {
            return done + (nibbles.trailing_zeros() / 4) as usize;
        }
        done += 16;
    }
    done + printable_run_scalar(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_stops_at_each_class() {
        assert_eq!(printable_run_scalar(b""), 0);
        assert_eq!(printable_run_scalar(b"abc"), 3);
        assert_eq!(printable_run_scalar(b"ab\ncd"), 2);
        assert_eq!(printable_run_scalar(b"ab\x1b[m"), 2);
        assert_eq!(printable_run_scalar(b"ab\x7fcd"), 2);
        assert_eq!(printable_run_scalar("ab漢".as_bytes()), 2);
        assert_eq!(printable_run_scalar(b" ~"), 2);
    }

    #[test]
    fn dispatch_matches_scalar_on_every_byte_value() {
        // 各位置に全部の値を置き、SIMD の本体と端数の両方を通す。
        for pos in [0usize, 5, 15, 16, 17, 31, 32, 40] {
            for b in 0..=255u8 {
                let mut buf = vec![b'a'; 48];
                buf[pos] = b;
                assert_eq!(
                    printable_run(&buf),
                    printable_run_scalar(&buf),
                    "pos={pos} b={b:#x}"
                );
            }
        }
    }
}
