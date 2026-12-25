//! 圧縮済みのブロックが使うメモリ。割り当て器で実際の確保を数え、履歴の集計と照らし合わせる。

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::{Rng, random_text};
use hayatty_vt::{HistoryConfig, Terminal};

/// 塊の大きさ。上限が 2 MiB 以上の履歴では、どれもこの大きさになる。
const CHUNK: usize = 64 * 1024;

/// 確保をスレッドごとに数える。並行して動くほかの試験とは混ざらない。
struct Counting;

const CLASSES: usize = 160;

thread_local! {
    /// 確保したままのバイト数。
    static LIVE: Cell<isize> = const { Cell::new(0) };
    /// これまでに解放した回数。
    static FREED: Cell<usize> = const { Cell::new(0) };
    /// 大きさの区分ごとの、確保したままの数と、その最大。
    static CLASS: [Cell<(isize, isize)>; CLASSES] = const { [const { Cell::new((0, 0)) }; CLASSES] };
}

/// 大きさの区分。2 倍になるごとに 4 つに分け、端数は切り上げる。
fn class_of(size: usize) -> usize {
    let size = size.max(16);
    let high = size.ilog2() as usize;
    high * 4 + (size - (1 << high)).div_ceil(1 << (high - 2))
}

/// その区分で確保する大きさ。
fn class_bytes(class: usize) -> usize {
    (4 + class % 4) << (class / 4 - 2)
}

fn count(size: usize, change: isize) {
    LIVE.set(LIVE.get() + size as isize * change);
    CLASS.with(|class| {
        let class = &class[class_of(size)];
        let live = class.get().0 + change;
        class.set((live, class.get().1.max(live)));
    });
}

// SAFETY: 確保と解放は System に任せ、大きさを数えるだけである。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size(), 1);
        // SAFETY: 引数は、呼び出し元から受け取ったままである。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(layout.size(), -1);
        FREED.set(FREED.get() + 1);
        // SAFETY: 引数は、呼び出し元から受け取ったままである。
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// 大きさの区分ごとに場所を分け、別の区分には使い回さない割り当て器が、OS から受け取る量。
/// 確保する大きさが入れ替わるたびに増える。macOS の割り当て器は、これに近い。
fn footprint() -> usize {
    CLASS.with(|class| {
        let peak = |n: usize| class[n].get().1.max(0) as usize;
        (16..CLASSES).map(|n| peak(n) * class_bytes(n)).sum()
    })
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

/// 縮み方の違う出力。同じ種類なら、いつも同じ中身になる。
fn output(kind: usize, bytes: usize) -> Vec<u8> {
    let mut rng = Rng::new(0x51CE + kind as u64);
    let mut out = Vec::with_capacity(bytes + 1024);
    for i in 0.. {
        if out.len() >= bytes {
            break;
        }
        let line = match kind {
            // 画面の文字をでたらめに並べた行。ほとんど縮まない。
            0 => random_text(&mut rng, 90, 100, false),
            1 => random_text(&mut rng, 45, 0, false),
            2 => format!("2026-12-24T10:00:00 worker-{} request {i} done", i % 7),
            3 => format!("\x1b[3{}m{:016x}\x1b[m ok", i % 8, rng.next_u64()),
            _ => "y".to_string(),
        };
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn feed(t: &mut Terminal, bytes: &[u8]) {
    bytes.chunks(16 * 1024).for_each(|part| t.feed(part));
}

#[test]
fn memory_is_reused_when_the_kind_of_output_changes() {
    grow_scratch();
    let budget = 4 * 1024 * 1024;
    let kinds: Vec<_> = (0..4).map(|kind| output(kind, 12 * 1024 * 1024)).collect();
    // 入力を作ったときの最大は数えない。
    CLASS.with(|class| class.iter().for_each(|c| c.set((c.get().0, c.get().0))));
    let (before, empty) = (LIVE.get(), footprint());
    let mut t = Terminal::new(100, 10, HistoryConfig::with_budget(budget));
    let mut seen = Vec::new();
    for round in 0..2 {
        for (kind, bytes) in kinds.iter().enumerate() {
            let evicted = t.history().stats().evicted_blocks;
            feed(&mut t, bytes);
            // どの種類も、履歴が満杯になるまで流す。
            assert!(
                t.history().stats().evicted_blocks > evicted,
                "{round} {kind}"
            );
            assert!(LIVE.get() - before < budget as isize + 256 * 1024);
            seen.push(footprint() - empty);
        }
    }
    // 縮み方が変わっても、捨てたブロックの場所を次の出力が使う。増えるのは、圧縮する前のブロックと
    // 最後の塊の分だけである。
    let first = seen[0];
    assert!(seen.iter().all(|&n| n < first + budget / 2), "{seen:?}");
}

#[test]
fn a_full_history_keeps_as_many_lines_as_small_pieces_did() {
    const MIB: usize = 1024 * 1024;
    let small = HistoryConfig {
        budget_bytes: 512 * 1024,
        block_bytes: 8 * 1024,
        ..HistoryConfig::default()
    };
    // 最後の値は、圧縮したブロックを 1 KiB の小片に分けていたときに残った行数。1 文字の行は、
    // 1 ブロックが数十バイトまで縮み、中身よりブロックの一覧のほうが上限を多く使う。
    for (kind, cfg, bytes, before) in [
        (0, HistoryConfig::default(), 20 * MIB, 178_149),
        (1, HistoryConfig::default(), 36 * MIB, 162_402),
        (3, HistoryConfig::default(), 36 * MIB, 935_930),
        (2, small, 6 * MIB, 50_294),
        (4, small, 12 * MIB, 2_470_605),
    ] {
        let part = output(kind, 2 * MIB);
        let mut t = Terminal::new(100, 10, cfg);
        for _ in 0..bytes / part.len() {
            feed(&mut t, &part);
        }
        assert!(t.history().stats().evicted_blocks > 0, "{kind}");
        let lines = t.history().line_count();
        assert!(lines >= before, "{kind}: {lines} < {before}");
    }
}

#[test]
fn each_result_leaves_the_history_within_its_limit() {
    // 縮まないブロックが塊をわずかに超えると、結果を写すために塊が 2 つ要る。手放すブロックより大きい。
    let block_bytes = 2048;
    let mut rng = Rng::new(0x11417);
    let lines = (0..250).map(|_| random_text(&mut rng, 520, 100, false) + "\r\n");
    let bytes = lines.collect::<String>().into_bytes();
    // 空きの残り方が変わるように、上限を少しずつずらす。
    for (i, budget_bytes) in (64 * 1024..68 * 1024).step_by(128).enumerate() {
        let cfg = HistoryConfig {
            budget_bytes,
            block_bytes,
            keep_raw: 0,
            max_pending: usize::MAX,
            cache_blocks: 0,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(100, 10, cfg);
        feed(&mut t, &bytes);
        assert!(t.history().stats().evicted_blocks > 0);
        // 次のブロックを書き終えるまでに増える分も、先に空けてある。
        let check = |t: &Terminal| {
            let m = t.history().memory();
            let full = m.total - m.active + m.active.max(block_bytes * 2);
            assert!(full <= budget_bytes, "{full} / {budget_bytes}");
        };
        check(&t);
        let raw = t.history().memory().raw_blocks;
        // 塊が 2 つ要るのは最初の結果なので、戻し方を交互に替える。
        if i % 2 == 0 {
            assert_eq!(t.history_mut().compress_pending(raw - 1), 1);
            check(&t);
        }
        while let Some(job) = t.history_mut().next_compress_job() {
            t.history_mut().install_compressed(job.run());
            check(&t);
        }
        let m = t.history().memory();
        assert!(
            m.raw_blocks == 0 && m.packed_blocks + 2 >= raw,
            "{raw} {m:?}"
        );
    }
}

#[test]
fn discarding_for_the_shared_limit_frees_memory_every_time() {
    let cfg = HistoryConfig {
        block_bytes: 8 * 1024,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(100, 10, cfg);
    feed(&mut t, &output(4, 3 * 1024 * 1024));
    let blocks = t.history().memory().packed_blocks;
    let mut held = t.history().shared_budget_bytes();
    // よく縮む出力では、1 個捨てても塊が空かない。
    t.history_mut().discard_oldest_block();
    assert_eq!(t.history().shared_budget_bytes(), held);
    let mut calls = 0;
    while t.history().line_count() > 0 {
        t.history_mut().discard_until_freed();
        assert!(t.history().shared_budget_bytes() < held);
        held = t.history().shared_budget_bytes();
        calls += 1;
    }
    assert!((2..blocks / 20).contains(&calls), "{calls} / {blocks}");
    // 捨てる行が無くなっても、戻ってくる。
    t.history_mut().discard_until_freed();
    assert_eq!(t.history().memory().packed, 0);
}

#[test]
fn a_closed_terminal_frees_its_history_in_whole_chunks() {
    grow_scratch();
    let kinds = [0, 1, 3].map(|kind| output(kind, 6 * 1024 * 1024));
    let before = LIVE.get();
    // 並行して出力し、書いた順を端末どうしで交互にする。
    let budget = 2 * 1024 * 1024;
    let mut terms: Vec<_> = (0..6)
        .map(|_| Terminal::new(100, 10, HistoryConfig::with_budget(budget)))
        .collect();
    for at in 0..kinds[0].len().div_ceil(16 * 1024) {
        for (i, t) in terms.iter_mut().enumerate() {
            if let Some(part) = kinds[i % 3].chunks(16 * 1024).nth(at) {
                t.feed(part);
            }
        }
    }
    terms.iter_mut().for_each(Terminal::trim);
    while let Some(t) = terms.pop() {
        let memory = t.history().memory();
        assert!(memory.packed > budget / 2, "{memory:?}");
        let (live, freed) = (LIVE.get(), FREED.get());
        drop(t);
        // 残っている端末と分け合う塊は無いので、確保していた量がすべて空く。
        assert!(live - LIVE.get() >= memory.total as isize);
        // 解放は塊ごとに 1 回で済む。ほかは、画面、圧縮する前のブロック、一覧である。
        let freed = FREED.get() - freed;
        assert!(freed <= memory.packed.div_ceil(CHUNK) + 40, "{freed}");
    }
    drop(terms);
    assert_eq!(LIVE.get(), before);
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

    let mut returned = 0;
    for keep_raw in [35, 25, 10] {
        t.history_mut().compress_pending(keep_raw);
        let packed = t.history().memory();
        assert_eq!(others(&t), expected, "圧縮した後");

        // 出力が止まれば、最後の塊の余りを返す。まだ 1 つも捨てていないので、残りは中身だけになる。
        t.history_mut().trim();
        let trimmed = t.history().memory();
        assert!(trimmed.packed_blocks > 0);
        assert!(trimmed.packed - trimmed.packed_data_bytes < 1024);
        assert_eq!(others(&t), expected, "縮めた後");
        returned += packed.packed - trimmed.packed;
    }
    assert!(returned > 0);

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
