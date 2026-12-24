//! 圧縮済みのブロックが使うメモリ。割り当て器で実際の確保を数え、履歴の集計と照らし合わせる。

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};

use common::{Rng, random_text};
use hayatty_vt::{HistoryConfig, Terminal};

/// 確保をスレッドごとに数える。並行して動くほかの試験とは混ざらない。
struct Counting;

thread_local! {
    /// 確保したままのバイト数。
    static LIVE: Cell<isize> = const { Cell::new(0) };
    /// `kept_by` の間に確保して、まだ解放していない大きさ。空きは 0。
    static KEPT: RefCell<Option<[usize; 256]>> = const { RefCell::new(None) };
}

fn replace_kept(old: usize, new: usize) {
    KEPT.with_borrow_mut(|kept| {
        let slot = kept
            .as_mut()
            .and_then(|k| k.iter_mut().find(|size| **size == old));
        if let Some(slot) = slot {
            *slot = new;
        }
    });
}

// SAFETY: 確保と解放は System に任せ、大きさを数えるだけである。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.set(LIVE.get() + layout.size() as isize);
        replace_kept(0, layout.size());
        // SAFETY: 引数は、呼び出し元から受け取ったままである。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size() as isize);
        replace_kept(layout.size(), 0);
        // SAFETY: 引数は、呼び出し元から受け取ったままである。
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `f` が確保して、戻った後も持ち続けている大きさ。大きい順に並べる。
fn kept_by<T>(f: impl FnOnce() -> T) -> (T, Vec<usize>) {
    KEPT.set(Some([0; 256]));
    let out = f();
    let kept = KEPT.take().unwrap();
    let mut sizes: Vec<_> = kept.into_iter().filter(|&size| size > 0).collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    (out, sizes)
}

/// 追記の経路では圧縮しない設定で、書き終えたブロックが `blocks` 個になるまで出力する。
fn with_raw_blocks(
    block_bytes: usize,
    blocks: u64,
    mut line: impl FnMut(usize) -> String,
) -> Terminal {
    let cfg = HistoryConfig {
        block_bytes,
        keep_raw: 0,
        max_pending: usize::MAX,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(100, 10, cfg);
    for i in 0.. {
        if t.history().stats().sealed_blocks == blocks {
            break;
        }
        t.feed(line(i).as_bytes());
        t.feed(b"\r\n");
    }
    t
}

/// スレッドに 1 組だけある作業用の領域を、先に伸ばしておく。履歴の集計には入らない。
fn grow_scratch() {
    let mut rng = Rng::new(1);
    let mut t = with_raw_blocks(256 * 1024, 1, |_| random_text(&mut rng, 90, 100, false));
    t.history_mut().compress_pending(0);
}

#[test]
fn packed_blocks_share_one_allocation_size_across_kinds_of_output() {
    grow_scratch();
    let mut rng = Rng::new(0x51CE);
    let mut other = Rng::new(0x51CF);
    let kinds: [(&str, &mut dyn FnMut(usize) -> String); 3] = [
        ("英数字", &mut |_| random_text(&mut rng, 90, 100, false)),
        ("日本語", &mut |_| random_text(&mut other, 45, 0, false)),
        ("ログ", &mut |i| {
            format!("2026-12-24T10:00:00 worker-{} request {i} done", i % 7)
        }),
    ];
    let mut seen = Vec::new();
    for (name, line) in kinds {
        let mut t = with_raw_blocks(64 * 1024, 1, line);
        let job = t.history_mut().next_compress_job().unwrap();
        let (done, sizes) = kept_by(|| job.run());
        let stored: usize = sizes.iter().sum();
        let size = sizes[0];
        let count = sizes.iter().filter(|&&s| s == size).count();
        // 圧縮後のほとんどを、同じ大きさの確保に分けて持つ。
        assert!(size * count * 10 >= stored * 9, "{name}: {sizes:?}");
        t.history_mut().install_compressed(done);
        assert_eq!(t.history().memory().packed, stored, "{name}");
        seen.push((name, stored, size));
    }
    // 縮み方は種類で違うが、確保する大きさは同じである。捨てたブロックの場所を、次の種類が使える。
    assert!(seen.windows(2).all(|w| w[0].1 != w[1].1), "{seen:?}");
    assert!(seen.windows(2).all(|w| w[0].2 == w[1].2), "{seen:?}");
}

/// 画面など、履歴の集計に入らない確保。履歴だけが変わる間は動かない。
fn others(t: &Terminal) -> isize {
    let m = t.history().memory();
    assert_eq!(m.packed + m.raw + m.active + m.cache + m.overhead, m.total);
    assert_eq!(m.total, t.history().total_bytes());
    LIVE.get() - m.total as isize
}

#[test]
fn counted_memory_stays_exact_while_output_is_compressed_and_evicted() {
    grow_scratch();
    let budget = 512 * 1024;
    let cfg = HistoryConfig {
        budget_bytes: budget,
        block_bytes: 8 * 1024,
        ..HistoryConfig::default()
    };
    let mut rng = Rng::new(0xF10);
    let mut t = Terminal::new(100, 10, cfg);
    let mut expected = None;
    for i in 0..12_000 {
        // 縮み方の違う行を、続けて流す。
        let line = match i / 3000 % 2 {
            0 => random_text(&mut rng, 90, 100, false),
            _ => format!("progress {:3}%", i % 100),
        };
        t.feed(line.as_bytes());
        t.feed(b"\r\n");
        drop(line);
        if i >= 20 {
            assert_eq!(
                others(&t),
                *expected.get_or_insert_with(|| others(&t)),
                "{i}"
            );
            assert!(t.history().total_bytes() <= budget, "{i}");
        }
    }
    let stats = t.history().stats();
    assert!(stats.compressed_inline > 0 && stats.evicted_blocks > 0);
}

#[test]
fn counted_memory_stays_exact_when_blocks_are_read_and_dropped() {
    grow_scratch();
    let mut rng = Rng::new(0xACC7);
    let mut t = with_raw_blocks(8 * 1024, 40, |_| random_text(&mut rng, 90, 100, false));
    let expected = others(&t);

    t.history_mut().compress_pending(10);
    assert!(t.history().memory().packed_blocks > 0);
    assert_eq!(others(&t), expected, "圧縮した後");

    let first = t.history().first_id();
    assert!(t.history_mut().line_text(first).is_some());
    assert!(t.history().memory().cache > 0);
    assert_eq!(others(&t), expected, "展開した後");

    t.history_mut().discard_oldest_block();
    assert_eq!(others(&t), expected, "古いブロックを捨てた後");

    t.history_mut().clear();
    assert_eq!(t.history().memory().packed, 0);
    assert_eq!(others(&t), expected, "消去した後");
}

#[test]
fn output_that_packs_well_leaves_room_for_what_follows() {
    // 1 文字の行は、圧縮すると 1 ブロックが 100 バイト前後になり、ブロックの一覧が大きく伸びる。
    let after = |short_lines: usize| {
        let cfg = HistoryConfig {
            budget_bytes: 512 * 1024,
            block_bytes: 8 * 1024,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(100, 10, cfg);
        t.feed(&b"y\r\n".repeat(short_lines));
        t
    };
    let kept = |mut t: Terminal| {
        let mut rng = Rng::new(0x51CD);
        for _ in 0..12_000 {
            t.feed(random_text(&mut rng, 90, 100, false).as_bytes());
            t.feed(b"\r\n");
        }
        assert!(t.history().stats().evicted_blocks > 0);
        t.history().line_count()
    };
    let fresh = kept(after(0));
    let reused = kept(after(4_000_000));
    assert!(reused * 100 > fresh * 95, "{reused} / {fresh}");

    let mut t = after(4_000_000);
    t.history_mut().clear();
    assert!(t.history().total_bytes() < 16 * 1024);
}
