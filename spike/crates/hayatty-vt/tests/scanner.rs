//! SIMD の走査が、1 バイトずつ調べる版と同じ答えを返すこと。

mod common;

use common::Rng;
use hayatty_vt::scan::{printable_run, printable_run_scalar};

/// 止まるバイトを、種類ごとに 1 つ返す（C0、DEL、0x80 以上）。
fn stop_byte(rng: &mut Rng) -> u8 {
    match rng.below(4) {
        0 => rng.below(0x20) as u8,
        1 => 0x7F,
        2 => 0x80 + rng.below(0x80) as u8,
        _ => [0x1B, b'\n', b'\r', 0x1F, 0x80, 0xFF, 0xE3][rng.below(7)],
    }
}

fn printable(rng: &mut Rng) -> u8 {
    0x20 + rng.below(0x5F) as u8
}

#[test]
fn simd_agrees_with_scalar_for_all_lengths_and_alignments() {
    let mut rng = Rng::new(0x5CA9);
    // 先頭の位置を 0〜15 バイトずらして、読み込みの整列を全部通す。
    let mut backing = vec![0u8; 16 + 300];
    for len in 0..=300usize {
        for align in 0..16usize {
            let buf = &mut backing[align..align + len];

            // 全部が表示できる文字。
            buf.iter_mut().for_each(|b| *b = printable(&mut rng));
            assert_eq!(printable_run(buf), len, "len={len} align={align}");

            // 止まるバイトを 1 つだけ、すべての位置に置く。
            for pos in 0..len {
                let saved = buf[pos];
                buf[pos] = stop_byte(&mut rng);
                assert_eq!(
                    printable_run(buf),
                    printable_run_scalar(buf),
                    "len={len} align={align} pos={pos} byte={:#x}",
                    buf[pos]
                );
                assert_eq!(printable_run(buf), pos);
                buf[pos] = saved;
            }
        }
    }
}

#[test]
fn simd_agrees_with_scalar_on_random_bytes() {
    let mut rng = Rng::new(0xF00D);
    let mut backing = vec![0u8; 16 + 300];
    for round in 0..200_000usize {
        let len = rng.below(301);
        let align = rng.below(16);
        let buf = &mut backing[align..align + len];
        // 止まるバイトの割合を、ほぼ無しから半分まで振る。
        let stop_percent = [0, 1, 5, 50][round % 4];
        for b in buf.iter_mut() {
            *b = if rng.chance(stop_percent) {
                stop_byte(&mut rng)
            } else {
                printable(&mut rng)
            };
        }
        assert_eq!(
            printable_run(buf),
            printable_run_scalar(buf),
            "round={round}"
        );
    }
}

#[test]
fn boundary_values_are_classified_correctly() {
    // 境界の値を 1 つずつ確かめる。0x20 と 0x7E は表示でき、0x1F、0x7F、0x80 は止まる。
    for (byte, stops) in [
        (0x1Fu8, true),
        (0x20, false),
        (0x7E, false),
        (0x7F, true),
        (0x80, true),
        (0xFF, true),
    ] {
        for len in [1usize, 15, 16, 17, 32, 33] {
            for pos in 0..len {
                let mut buf = vec![b'x'; len];
                buf[pos] = byte;
                let expected = if stops { pos } else { len };
                assert_eq!(
                    printable_run(&buf),
                    expected,
                    "byte={byte:#x} len={len} pos={pos}"
                );
            }
        }
    }
}
