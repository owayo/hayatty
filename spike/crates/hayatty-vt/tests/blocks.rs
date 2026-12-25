//! 履歴のブロック。圧縮して展開した内容が一致することと、上限を守って古いブロックを捨てること。

mod common;

use std::sync::{Arc, Mutex};

use common::{Rng, closed_history_lines, random_text, term_with_small_blocks};
use hayatty_vt::history::{BlockReader, CompressJob, Compressed, CompressionQueue, Refused};
use hayatty_vt::{HistoryConfig, Terminal, TextPos, ViewPos, ViewRows};

/// 色つきの行、日本語の行、長い行を混ぜて出力する。
fn feed_mixed(t: &mut Terminal, rng: &mut Rng, lines: usize) {
    for i in 0..lines {
        match i % 5 {
            0 => {
                let n = rng.below(100);
                t.feed(random_text(rng, n, 100, false).as_bytes());
            }
            1 => {
                let n = rng.below(60);
                t.feed(random_text(rng, n, 20, true).as_bytes());
            }
            2 => {
                t.feed(format!("\x1b[38;5;{}m", rng.below(256)).as_bytes());
                t.feed(b"colored ");
                t.feed(format!("\x1b[1;48;2;{};0;{}m", rng.below(256), rng.below(256)).as_bytes());
                let n = rng.below(30);
                t.feed(random_text(rng, n, 80, false).as_bytes());
                t.feed(b"\x1b[0m tail");
            }
            3 => {
                let n = rng.range(100, 500);
                t.feed(random_text(rng, n, 60, false).as_bytes());
            }
            _ => {}
        }
        t.feed(b"\r\n");
    }
}

#[test]
fn compressed_blocks_decompress_to_the_same_content() {
    let mut rng = Rng::new(0xB10C);
    for block_bytes in [512usize, 4096, 64 * 1024] {
        // 追記の経路では圧縮しない設定にして、まず圧縮前の状態を写し取る。
        let cfg = HistoryConfig {
            budget_bytes: 256 * 1024 * 1024,
            block_bytes,
            keep_raw: 0,
            max_pending: usize::MAX,
            cache_blocks: 3,
            spare_blocks: 2,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(72, 10, cfg);
        feed_mixed(&mut t, &mut rng, 4000);
        let before = t.debug_dump();
        let raw = t.history().memory();
        assert_eq!(raw.packed_blocks, 0);
        assert!(raw.raw_blocks > 0);

        let compressed = t.history_mut().compress_pending(0);
        assert_eq!(compressed, raw.raw_blocks);
        let packed = t.history().memory();
        assert_eq!(packed.raw_blocks, 0);
        assert_eq!(packed.packed_blocks, raw.raw_blocks);
        assert!(
            packed.total < raw.total,
            "{} >= {}",
            packed.total,
            raw.total
        );

        // 展開した内容は、圧縮前と一致する。
        assert_eq!(t.debug_dump(), before);
        // 手元に残した展開済みのブロックを捨てて、もう一度。
        t.history_mut().drop_cache();
        assert_eq!(t.history().memory().cache, 0);
        assert_eq!(t.debug_dump(), before);
        assert!(t.history().stats().unpacked > 0);
    }
}

#[test]
fn a_block_reader_unpacks_each_block_once_and_leaves_the_cache_alone() {
    let cfg = HistoryConfig {
        block_bytes: 512,
        cache_blocks: 2,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(24, 4, cfg);
    let lines: Vec<_> = (0..400)
        .map(|i| match i % 3 {
            0 => format!("{i} e\u{301} 結合文字と、折り返す長さの行"),
            1 => String::new(),
            _ => format!("{i} short"),
        })
        .collect();
    t.feed(lines.join("\r\n").as_bytes());
    let end = t.first_screen_line_id();
    // スクロールで先頭のブロックを読んでおく。
    t.history_mut().line_text(0).unwrap();
    let memory = t.history().memory();
    assert!(memory.packed_blocks > 4 && memory.raw_blocks > 0);
    assert!(memory.cache > 0);

    let read = |t: &mut Terminal, reader: &mut BlockReader, id: u64| {
        t.history_mut().with_block(id, reader, |block| {
            let line = block.line((id - block.first_id) as usize);
            assert_eq!(line.id, id);
            line.text.to_owned()
        })
    };
    let newest_first: Vec<_> = (0..end).rev().collect();
    let oldest_first: Vec<_> = (0..end).collect();
    for ids in [newest_first, oldest_first] {
        // 1 行ごとに借り直しても、展開はブロックごとに 1 回で済む。
        let mut reader = BlockReader::default();
        let before = t.history().stats().unpacked;
        for id in ids {
            let text = read(&mut t, &mut reader, id);
            assert_eq!(text.as_deref(), Some(&*lines[id as usize]), "id={id}");
        }
        let unpacked = t.history().stats().unpacked - before;
        assert_eq!(unpacked, memory.packed_blocks as u64 - 1);
        assert_eq!(t.history().memory().cache, memory.cache);
    }

    // 読み手が持っているブロックでも、履歴から捨てた行と、まだ無い行は読めない。
    let mut reader = BlockReader::default();
    assert!(read(&mut t, &mut reader, 100).is_some());
    while t.history().first_id() <= 100 {
        t.history_mut().discard_oldest_block();
    }
    assert_eq!(read(&mut t, &mut reader, 100), None);
    let next = t.history().next_id();
    assert_eq!(read(&mut t, &mut reader, next), None);
}

#[test]
fn inline_compression_gives_the_same_history_as_no_compression() {
    let build = |max_pending: usize, keep_raw: usize| {
        let mut rng = Rng::new(77);
        let cfg = HistoryConfig {
            budget_bytes: 256 * 1024 * 1024,
            block_bytes: 2048,
            keep_raw,
            max_pending,
            cache_blocks: 2,
            spare_blocks: 2,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(60, 8, cfg);
        feed_mixed(&mut t, &mut rng, 3000);
        t
    };
    let mut plain = build(usize::MAX, 0);
    let mut inline = build(0, 2);
    assert_eq!(plain.history().stats().compressed_blocks, 0);
    assert!(inline.history().stats().compressed_inline > 0);
    // 直近の 2 ブロックは、圧縮せずに置いてある。
    assert_eq!(inline.history().memory().raw_blocks, 2);
    assert_eq!(plain.debug_dump(), inline.debug_dump());
}

#[test]
fn recycling_block_buffers_does_not_change_the_history() {
    // 使い終えた入れ物を次の書き込みに使い回しても、履歴の内容と通し番号は変わらない。
    let build = |budget_bytes: usize, spare_blocks: usize| {
        let mut rng = Rng::new(0x5FA2E);
        let cfg = HistoryConfig {
            budget_bytes,
            block_bytes: 2048,
            keep_raw: 2,
            max_pending: 0,
            cache_blocks: 2,
            spare_blocks,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(60, 8, cfg);
        feed_mixed(&mut t, &mut rng, 6000);
        t
    };

    // 上限に届かない場合。圧縮で空いた入れ物を使い回す。内容は、色と属性まで一致する。
    let mut fresh = build(64 * 1024 * 1024, 0);
    let mut reused = build(64 * 1024 * 1024, 3);
    assert!(fresh.history().stats().compressed_inline > 0);
    assert_eq!(fresh.history().stats().evicted_blocks, 0);
    assert_eq!(fresh.debug_dump(), reused.debug_dump());
    // 取っておいた入れ物は、落ち着いたときに手放せる。
    let before = reused.history().total_bytes();
    reused.history_mut().trim();
    assert!(reused.history().total_bytes() < before);
    assert_eq!(fresh.debug_dump(), reused.debug_dump());

    // 上限に届く場合。捨てた入れ物も使い回す。取っておいた入れ物も上限に数えるので、
    // 古い行を捨てる時期は変わるが、両方に残っている行は一致する。
    let budget = 96 * 1024;
    let mut fresh = build(budget, 0);
    let mut reused = build(budget, 3);
    assert!(fresh.history().stats().evicted_blocks > 0);
    assert!(reused.history().stats().evicted_blocks > 0);
    assert!(fresh.history().total_bytes() <= budget);
    assert!(reused.history().total_bytes() <= budget);
    let next = fresh.history().next_id();
    assert_eq!(reused.history().next_id(), next);
    let first = fresh.history().first_id().max(reused.history().first_id());
    assert!(first < next);
    for id in first..next {
        assert_eq!(
            fresh.history_mut().line_text(id),
            reused.history_mut().line_text(id),
            "id={id}"
        );
    }
}

#[test]
fn compression_jobs_can_run_on_another_thread() {
    let mut rng = Rng::new(0x7EAD);
    let cfg = HistoryConfig {
        budget_bytes: 256 * 1024 * 1024,
        block_bytes: 4096,
        keep_raw: 1,
        max_pending: usize::MAX,
        cache_blocks: 2,
        spare_blocks: 2,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(80, 10, cfg);
    feed_mixed(&mut t, &mut rng, 3000);
    let before = t.debug_dump();
    let raw_blocks = t.history().memory().raw_blocks;

    // 圧縮待ちのブロックを取り出し、別のスレッドで圧縮して、結果を戻す。
    let mut handles = Vec::new();
    while let Some(job) = t.history_mut().next_compress_job() {
        handles.push(std::thread::spawn(move || job.run()));
    }
    assert_eq!(handles.len(), raw_blocks - 1);
    // 取り出した後は、同じブロックを二重には渡さない。
    assert!(t.history_mut().next_compress_job().is_none());
    // 結果を、取り出した順と逆に戻す。戻す順が違っても、同じ結果になる。
    for h in handles.into_iter().rev() {
        let done = h.join().unwrap();
        t.history_mut().install_compressed(done);
    }
    let m = t.history().memory();
    assert_eq!(m.raw_blocks, 1);
    assert_eq!(m.packed_blocks, raw_blocks - 1);
    assert_eq!(t.debug_dump(), before);
}

#[test]
fn results_in_any_order_keep_every_remaining_line_readable() {
    let cfg = HistoryConfig {
        budget_bytes: 96 * 1024,
        block_bytes: 1024,
        keep_raw: 0,
        max_pending: usize::MAX,
        cache_blocks: 2,
        ..HistoryConfig::default()
    };
    for seed in 0..4 {
        let mut rng = Rng::new(0x0DD5 + seed);
        let mut t = Terminal::new(100, 5, cfg);
        let mut lines = Vec::new();
        let mut jobs = Vec::new();
        for _ in 0..4000 {
            // 縮み方を変えて、小さなブロックと、いくつもの塊にまたがる長い行を混ぜる。
            let text = match rng.below(60) {
                0 => random_text(&mut rng, 5000, 100, false),
                1..=25 => "=".repeat(rng.below(90)),
                n => random_text(&mut rng, n, 70, false),
            };
            t.feed(text.as_bytes());
            t.feed(b"\r\n");
            lines.push(text);
            while let Some(job) = t.history_mut().next_compress_job() {
                jobs.push(job);
            }
            // 取り出した順とは違う順に戻す。先に捨てられたブロックの結果も混ざる。
            while jobs.len() > rng.below(10) {
                let job = jobs.swap_remove(rng.below(jobs.len()));
                t.history_mut().install_compressed(job.run());
                assert!(t.history().total_bytes() <= cfg.budget_bytes);
            }
            // 行の途中で全部を消すと、その行は途中から始まる。
            let open = t.history().open_line_id();
            match rng.below(500) {
                0 if open.is_none() => t.history_mut().clear(),
                1..=25 if open.is_none() => t.history_mut().discard_oldest_block(),
                26..=50 => t.trim(),
                _ => {}
            }
            // 続きが画面に残っている行は、まだ途中までしか無い。
            let h = t.history_mut();
            let (first, end) = (h.first_id(), open.unwrap_or(h.next_id()));
            if first < end {
                let id = first + rng.below((end - first) as usize) as u64;
                assert_eq!(h.line_text(id).unwrap(), lines[id as usize], "{seed}");
            }
        }
        let stats = t.history().stats();
        assert!(stats.evicted_blocks > 100 && stats.compressed_blocks > 200);
        // 残っている行は、1 つも欠けていない。
        let first = t.history().first_id() as usize;
        let rest = closed_history_lines(&mut t);
        assert!(rest.iter().eq(&lines[first..first + rest.len()]), "{seed}");
        t.history_mut().clear();
        assert_eq!(t.history().memory().packed, 0);
    }
}

/// 圧縮の仕事をためておき、試験が決めた時に結果を渡すキュー。
#[derive(Clone, Default)]
struct Held(Arc<Mutex<HeldJobs>>);

#[derive(Default)]
struct HeldJobs {
    waiting: Vec<CompressJob>,
    done: Vec<Compressed>,
    /// 待機中の履歴から、あと何個まで受け取るか。`None` なら、いつまでも受け取らない。
    room: Option<usize>,
}

impl Held {
    fn attach(t: &mut Terminal, room: Option<usize>) -> Self {
        let queue = Held::default();
        queue.0.lock().unwrap().room = room;
        let reserve = t.history().config().budget_bytes / 16;
        t.history_mut()
            .set_compression_queue(Box::new(queue.clone()), reserve);
        queue
    }

    /// 受け取った仕事を全部済ませ、結果を履歴に戻す。
    fn finish(&self, t: &mut Terminal, room: usize) -> usize {
        let mut jobs = self.0.lock().unwrap();
        let waiting = std::mem::take(&mut jobs.waiting);
        let count = waiting.len();
        jobs.done.extend(waiting.into_iter().map(CompressJob::run));
        jobs.room = Some(room);
        drop(jobs);
        assert_eq!(t.history_mut().install_ready(), count > 0);
        count
    }
}

impl CompressionQueue for Held {
    fn submit(&mut self, job: CompressJob) -> Result<(), CompressJob> {
        self.0.lock().unwrap().waiting.push(job);
        Ok(())
    }

    fn submit_idle(&mut self, job: CompressJob) -> Result<(), Refused> {
        let mut jobs = self.0.lock().unwrap();
        match jobs.room {
            None => return Err(Refused::Never(job)),
            Some(0) => return Err(Refused::Busy(job)),
            Some(room) => jobs.room = Some(room - 1),
        }
        jobs.waiting.push(job);
        Ok(())
    }

    fn try_recv(&mut self) -> Option<Compressed> {
        self.0.lock().unwrap().done.pop()
    }
}

#[test]
fn a_quiet_history_packs_every_closed_block_and_keeps_growing() {
    let cfg = HistoryConfig {
        block_bytes: 1024,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(60, 5, cfg);
    let queue = Held::attach(&mut t, Some(1));
    // 比べる相手は、圧縮しないで同じ出力を受け取る。
    let mut plain = Terminal::new(
        60,
        5,
        HistoryConfig {
            max_pending: usize::MAX,
            ..cfg
        },
    );
    for round in 0..8 {
        for t in [&mut t, &mut plain] {
            feed_mixed(t, &mut Rng::new(round), 300);
            // 前半だけが履歴に入った行を残して止まる。
            t.feed("続きのある行 ".repeat(60).as_bytes());
        }
        assert!(t.history().open_line_id().is_some());
        queue.finish(&mut t, 1);
        // 出力が続く間は、直近の 2 個を圧縮しない。
        assert_eq!(t.history().memory().raw_blocks, 2, "{round}");
        t.trim();
        assert!(t.history().has_idle_blocks() && !t.history().is_settled());

        // 1 個ずつしか受け取らないキューでも、何度か呼べば全部が済む。
        let inline = t.history().stats().compressed_inline;
        let mut rounds = 0;
        while t.history_mut().compress_idle() {
            assert_eq!(queue.finish(&mut t, 1), 1);
            rounds += 1;
        }
        queue.finish(&mut t, 0);
        assert_eq!(rounds, 1, "{round}");
        let m = t.history().memory();
        assert_eq!((m.raw_blocks, m.raw), (0, 0));
        assert!(t.history().is_settled() && !t.history().has_idle_blocks());
        assert_eq!(t.history().stats().compressed_inline, inline);
        // 記録の最後の塊も、要る分だけになっている。
        assert!(m.packed - m.packed_data_bytes < 1024 / 8);

        // 書き込み中のブロックは残っていて、行の続きも、その後の行も、同じように入る。
        assert!(t.history().open_line_id().is_some());
        assert_eq!(t.debug_dump(), plain.debug_dump(), "{round}");
        for t in [&mut t, &mut plain] {
            t.feed("続き\r\n".as_bytes());
        }
        assert_eq!(t.debug_dump(), plain.debug_dump(), "{round}");
    }
}

#[test]
fn a_refused_idle_block_can_still_be_packed_later() {
    let cfg = HistoryConfig {
        block_bytes: 1024,
        ..HistoryConfig::default()
    };
    for (room, retry) in [(Some(0), true), (None, false)] {
        let mut t = Terminal::new(60, 5, cfg);
        let queue = Held::attach(&mut t, room);
        feed_mixed(&mut t, &mut Rng::new(9), 400);
        queue.finish(&mut t, 0);
        queue.0.lock().unwrap().room = room;
        let before = (t.debug_dump(), t.history().memory().raw_blocks);
        t.trim();
        for _ in 0..3 {
            // 受け取られなかった仕事は、取り出す前の状態に戻る。
            assert_eq!(t.history_mut().compress_idle(), retry);
            assert_eq!(t.history().pending_bytes(), 0);
            assert!(t.history().has_idle_blocks());
        }
        assert_eq!((t.debug_dump(), t.history().memory().raw_blocks), before);
        // 出力が再開すれば、ふつうの順番で圧縮される。
        let packed = t.history().stats().compressed_blocks;
        feed_mixed(&mut t, &mut Rng::new(10), 400);
        queue.finish(&mut t, 0);
        assert!(t.history().stats().compressed_blocks > packed + 2);
        assert_eq!(t.history().memory().raw_blocks, 2);
    }
    // 出す先が無ければ、何もしない。
    let mut t = Terminal::new(60, 5, cfg);
    feed_mixed(&mut t, &mut Rng::new(9), 400);
    assert!(!t.history().has_idle_blocks() && !t.history_mut().compress_idle());
    assert_eq!(t.history().memory().raw_blocks, 2);
}

#[test]
fn packing_a_quiet_history_never_adds_to_the_shared_total() {
    // 縮まない行、ふつうの行、同じ行、区切りの少ない長い行。
    let line = |kind: usize, rng: &mut Rng| match kind {
        0 => random_text(rng, 90, 100, false),
        1 => format!(
            "{:>6} 日本語のログ {:x}",
            rng.below(1000),
            rng.below(1 << 20)
        ),
        2 => "y".to_owned(),
        _ => random_text(rng, 6000, 100, false),
    };
    for block_bytes in [2048, 64 * 1024] {
        for kind in 0..4 {
            for blocks in 1..=8 {
                let cfg = HistoryConfig {
                    block_bytes,
                    ..HistoryConfig::default()
                };
                let mut rng = Rng::new(kind as u64);
                let mut t = Terminal::new(100, 5, cfg);
                let queue = Held::attach(&mut t, Some(usize::MAX));
                while t.history().stats().sealed_blocks < blocks {
                    t.feed(line(kind, &mut rng).as_bytes());
                    t.feed(b"\r\n");
                }
                queue.finish(&mut t, usize::MAX);
                t.trim();
                let context = format!("{block_bytes} {kind} {blocks}");
                let raw = t.history().shared_budget_bytes();
                assert!(!t.history_mut().compress_idle(), "{context}");
                assert!(t.history().shared_budget_bytes() <= raw, "{context}");
                assert!(queue.finish(&mut t, 0) > 0, "{context}");
                assert!(t.history().shared_budget_bytes() <= raw, "{context}");
                assert!(t.history().total_bytes() <= raw, "{context}");

                // 読み直しても、行ごとに展開し直さない。
                let before = t.history().stats().unpacked;
                for id in t.history().first_id()..t.history().next_id() {
                    t.history_mut().line_text(id).unwrap();
                }
                let packed = t.history().memory().packed_blocks as u64;
                assert_eq!(t.history().stats().unpacked - before, packed, "{context}");
            }
        }
    }
}

#[test]
fn late_result_for_a_discarded_block_is_ignored() {
    let cfg = HistoryConfig {
        budget_bytes: 64 * 1024,
        block_bytes: 2048,
        keep_raw: 0,
        max_pending: usize::MAX,
        cache_blocks: 1,
        spare_blocks: 2,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(80, 5, cfg);
    for i in 0..400 {
        t.feed(format!("first batch {i:06}\r\n").as_bytes());
    }
    let job = t.history_mut().next_compress_job().expect("圧縮待ちがある");
    // 結果を戻す前に、そのブロックが上限のために捨てられる。
    for i in 0..20_000 {
        t.feed(format!("second batch {i:06}\r\n").as_bytes());
    }
    assert!(t.history().stats().evicted_blocks > 0);
    let before = t.debug_dump();
    let memory = t.history().total_bytes();
    t.history_mut().install_compressed(job.run());
    assert_eq!(t.debug_dump(), before);
    assert_eq!(t.history().total_bytes(), memory);
    // 圧縮の受け渡しは、その後も続けられる。
    let n = t.history_mut().compress_pending(0);
    assert!(n > 0);
    assert_eq!(t.debug_dump(), before);
}

#[test]
fn eviction_keeps_allocated_bytes_within_the_budget() {
    for (budget, block_bytes, max_pending) in [
        (256 * 1024usize, 8 * 1024usize, 0usize),
        (1024 * 1024, 64 * 1024, 0),
        (1024 * 1024, 64 * 1024, usize::MAX),
        (300 * 1024, 16 * 1024, 3),
    ] {
        let cfg = HistoryConfig {
            budget_bytes: budget,
            block_bytes,
            keep_raw: 2,
            max_pending,
            cache_blocks: 2,
            spare_blocks: 2,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(100, 30, cfg);
        let mut out = ViewRows::new();
        let mut written = 0u64;
        let mut peak = 0usize;
        for step in 0..3000 {
            // 1 回に数十行ずつ足す。行の中身には、通し番号を入れておく。
            let mut chunk = String::new();
            for _ in 0..40 {
                chunk.push_str(&format!(
                    "entry {written:08} padding to make the line longer\r\n"
                ));
                written += 1;
            }
            t.feed(chunk.as_bytes());
            let total = t.history().total_bytes();
            peak = peak.max(total);
            assert!(total <= budget, "step={step} total={total} budget={budget}");

            if step % 100 == 50 {
                // 古い所を表示して、圧縮済みのブロックを展開させる。展開したぶんも上限に数える。
                let first = t.history().first_id();
                out.clear();
                t.history_mut().rows_forward(
                    ViewPos {
                        line: first,
                        row: 0,
                    },
                    100,
                    30,
                    &mut out,
                );
                assert_eq!(out.rows.len(), 30);
                assert!(t.history().total_bytes() <= budget, "step={step}");
            }
        }
        let h = t.history();
        assert!(h.stats().evicted_blocks > 0);
        assert!(peak > budget / 2, "上限の近くまで使っている: peak={peak}");
        // 古い行は捨てられたが、残った行の番号は詰め直されていない。
        let first = h.first_id();
        let next = h.next_id();
        assert!(first > 0);
        assert_eq!(next, written - 29);
        assert_eq!(h.stats().evicted_lines, first);
        for id in [first, first + 1, (first + next) / 2, next - 1] {
            assert_eq!(
                t.history_mut().line_text(id).unwrap(),
                format!("entry {id:08} padding to make the line longer")
            );
        }
        assert!(t.history_mut().line_text(first - 1).is_none());
        // 捨てられた行を指す位置は、残っている最も古い行へ寄せられる。
        out.clear();
        t.history_mut()
            .rows_forward(ViewPos { line: 0, row: 0 }, 100, 1, &mut out);
        assert_eq!(out.rows[0].line, t.history().first_id());
    }
}

#[test]
fn disabled_history_keeps_nothing() {
    let mut t = Terminal::new(80, 10, HistoryConfig::disabled());
    for i in 0..1000 {
        t.feed(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(t.history().line_count(), 0);
    assert_eq!(t.history().memory().packed + t.history().memory().raw, 0);
    assert_eq!(t.row_text(8), "line 999");
    let mut out = ViewRows::new();
    let end = t.history().end_pos();
    t.history_mut().rows_backward(end, 80, 10, &mut out);
    assert!(out.rows.is_empty());
}

#[test]
fn clearing_history_frees_memory_and_keeps_numbering() {
    let mut t = Terminal::new(80, 10, HistoryConfig::with_budget(4 * 1024 * 1024));
    for i in 0..50_000 {
        t.feed(format!("line {i}\r\n").as_bytes());
    }
    let next = t.history().next_id();
    assert!(t.history().total_bytes() > 100 * 1024);
    t.feed(b"\x1b[3J"); // 履歴の消去
    assert_eq!(t.history().line_count(), 0);
    assert!(
        t.history().total_bytes() < 16 * 1024,
        "{}",
        t.history().total_bytes()
    );
    // 消去の後も、番号は続きから振られる。
    assert_eq!(t.history().first_id(), next);
    t.feed(b"after\r\n");
    assert_eq!(t.history_mut().line_text(next).unwrap(), "line 49991");
    // 端末を初期化した後の行には、続きが画面に残っていた行の番号も使わない。
    t.feed("x".repeat(80 * 12).as_bytes());
    let open = t.history().open_line_id().unwrap();
    t.feed(b"\x1bc");
    assert_eq!(t.first_screen_line_id(), open + 1);
    assert_eq!(t.history().line_count(), 0);
}

/// 履歴の表示行ごとの、先頭の位置と文字。
fn history_rows(t: &mut Terminal, width: u16) -> Vec<(TextPos, String)> {
    let mut rows = ViewRows::new();
    let first = ViewPos {
        line: t.history().first_id(),
        row: 0,
    };
    t.history_mut()
        .rows_forward(first, width, usize::MAX, &mut rows);
    let pos = |i: usize| TextPos {
        line: rows.rows[i].line,
        cell: rows.rows[i].cell_start,
    };
    (0..rows.rows.len())
        .map(|i| (pos(i), rows.row_text(i).to_owned()))
        .collect()
}

/// コマンドごとの位置。`from` までに終わったものは、何も残っていないので除く。
fn command_positions(t: &Terminal, from: TextPos) -> Vec<[Option<TextPos>; 4]> {
    let left = |b: &&hayatty_vt::CommandBlock| b.end.is_none_or(|end| end > from);
    t.commands()
        .iter()
        .filter(left)
        .map(|b| [Some(b.prompt), Some(b.input), Some(b.output), b.end])
        .collect()
}

#[test]
fn erasing_the_history_never_moves_the_text_that_is_left() {
    let mut cuts = 0;
    for seed in 0..600 {
        let mut rng = Rng::new(seed);
        let (cols, rows) = (rng.range(5, 30), rng.range(2, 12));
        // 片方だけ、履歴を消す。
        let mut pair = [(); 2].map(|()| term_with_small_blocks(cols, rows));
        // 大きさを変えると画面に出る範囲が変わるので、カーソルを動かす操作とは分ける。
        let (resizes, moves) = (seed % 3 == 0, seed % 3 == 1);
        for step in 0..80 {
            let context = format!("{seed}, {step}");
            let mut bytes = String::new();
            match rng.below(14) {
                0..=5 => bytes = random_text(&mut rng, 80, 80, false),
                6..=8 => bytes += "\r\n",
                9 => bytes += "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
                10 => bytes += "\x1b]133;D;0\x07",
                11 if resizes => {
                    let (cols, rows) = (rng.range(5, 40), rng.range(2, 12));
                    pair.iter_mut().for_each(|t| t.resize(cols, rows));
                }
                11 if moves => {
                    bytes += rng.pick(&[
                        "\x1b[2J",
                        "\x1b[H\x1b[J",
                        "\x1b[H",
                        "\x1bM",
                        "\x1b[L",
                        "\x1b[?1049h",
                        "\x1b[?1049l",
                        "\x1bc",
                    ]);
                }
                n => {
                    let open = pair[0].history().open_line_id().is_some();
                    match (n, rng.below(3)) {
                        // 代替画面では、履歴に触らない。
                        (11 | 12, _) => pair[0].feed(b"\x1b[3J"),
                        (_, 0) => pair[0].history_mut().clear(),
                        _ => pair[0].history_mut().discard_until_freed(),
                    }
                    let left = pair[0].history();
                    cuts += usize::from(open && left.open_line_id().is_none());
                }
            }
            pair.iter_mut().for_each(|t| t.feed(bytes.as_bytes()));

            let [erased, whole] = &mut pair;
            let kept = erased.history().first_pos();
            assert!(kept >= whole.history().first_pos(), "{context}");
            assert_eq!(
                command_positions(erased, kept),
                command_positions(whole, kept),
                "{context}"
            );
            // カーソルより下の空の行は、大きさを変えると数が違ってくる。
            let end = |t: &Terminal| match resizes {
                true => t.cursor_position(),
                false => TextPos {
                    line: t.end_line_id(),
                    cell: 0,
                },
            };
            let end = [end(erased), end(whole)];
            assert_eq!(end[0], end[1], "{context}");
            let end = end[0];
            assert_eq!(
                erased.extract_text(kept, end),
                whole.extract_text(kept, end),
                "{context}"
            );
            if resizes {
                continue;
            }
            assert!(erased.row_starts().eq(whole.row_starts()), "{context}");
            // 矩形の選択は、表示行の先頭の位置で指す。
            let rectangle = |t: &mut Terminal, top, bottom| {
                t.extract_rectangle_bounded(top, bottom, 1..4, usize::MAX, usize::MAX)
            };
            let [top, bottom] = [0, rows - 1].map(|row| whole.text_pos_of(row, 0));
            let copied = rectangle(erased, top, bottom);
            assert!(copied.is_some(), "{context}");
            assert_eq!(copied, rectangle(whole, top, bottom), "{context}");
            if moves {
                // カーソルを動かしてつなげた行は、履歴では別の所で折り返す。
                continue;
            }
            let mut expected = history_rows(whole, cols as u16);
            expected.retain(|(pos, _)| *pos >= kept);
            assert_eq!(history_rows(erased, cols as u16), expected, "{context}");
            if let [(top, _), .., (bottom, _)] = expected[..] {
                let copied = rectangle(erased, top, bottom);
                assert!(copied.is_some(), "{context}");
                assert_eq!(copied, rectangle(whole, top, bottom), "{context}");
            }
        }
    }
    assert!(cuts > 500, "{cuts}");
}
