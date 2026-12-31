use super::*;
use hayatty_vt::{HistoryConfig, history::MAX_LINE_CELLS};

const BEGIN: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07";

#[test]
fn paged_line_matches_across_chunks_and_copies_the_entire_line() {
    let mut t = Terminal::new(128, 8, Default::default());
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    let boundary = 8 * MAX_LINE_CELLS as usize;
    let line = "x".repeat(boundary - 2) + "NeEdLe" + &"z".repeat(2 * paged::BYTES);
    t.feed(line.as_bytes());
    let mut f = Filter::new(&mut t, &b, false, 73);
    assert!(f.scanning());
    f.extend_query("needle", 73);
    assert_eq!(f.copy_result(&mut t), line);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (1, 1));
    assert_eq!(f.row_count(), line.len().div_ceil(73));
    let row = (boundary - 2) / 73;
    f.scroll_by(-(row as i32), 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(
        f.visible_rows(3).collect::<String>(),
        line[row * 73..(row + 3) * 73]
    );
    f.reflow(41, 3);
    finish_scan(&mut f, &mut t);
    let top = row * 73 / 41 * 41;
    assert_eq!(
        f.visible_rows(3).collect::<String>(),
        line[top..top + 3 * 41]
    );

    t.feed(b"\r\nother\r\nneedle again\r\n");
    f.refresh(&mut t, &b, 41);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (3, 2));
    assert_eq!(f.copy_result(&mut t), line + "\nneedle again");
    f.toggle_exclude(41);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.copy_result(&mut t), "other");
    assert!(f.visible_rows(3).eq(["other"]));
}

#[test]
fn paged_line_rechecks_only_the_mutable_tail_and_the_boundary() {
    check_paged_append(2);
}

#[test]
#[ignore = "large synthetic history"]
fn paged_line_append_cost_is_bounded_at_34_and_100_mib() {
    check_paged_append(34);
    check_paged_append(100);
}

fn check_paged_append(mib: usize) {
    let mut t = Terminal::new(
        128,
        8,
        HistoryConfig {
            block_bytes: 16_384,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        },
    );
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..mib * 16 {
        t.feed(&chunk);
    }
    let mut f = Filter::new(&mut t, &b, false, 73);
    f.extend_query("needle", 73);
    for _ in 0..mib * 32 {
        if !f.scanning() {
            break;
        }
        f.step(&mut t);
    }
    assert!(!f.scanning());
    assert_eq!((f.total(), f.matched()), (1, 0));
    assert!(f.paged().retained_text_bytes() < 4096);
    for _ in 0..6 {
        t.feed(&[b'x'; 4096]);
        let before = t.history().stats().unpacked;
        let start = std::time::Instant::now();
        f.refresh(&mut t, &b, 73);
        finish_scan(&mut f, &mut t);
        let elapsed = start.elapsed();
        let unpacked = t.history().stats().unpacked - before;
        if mib >= 34 {
            eprintln!("{mib} MiB + 4 KiB: {elapsed:?}, {unpacked} blocks unpacked");
        }
        assert!(unpacked < 16);
        assert_eq!((f.total(), f.matched()), (1, 0));
    }
    for (text, count) in [("needle", 1), ("\r\x1b[Kmiss", 0), ("\rneedle", 1)] {
        t.feed(text.as_bytes());
        f.refresh(&mut t, &b, 73);
        finish_scan(&mut f, &mut t);
        assert_eq!((f.total(), f.matched()), (1, count));
        assert_eq!(f.visible_rows(1).count(), count);
        if text == "needle" {
            let bytes = check_whole_line_copy(&f, &mut t, &b, mib);
            assert_eq!(bytes, mib * 1024 * 1024 + 6 * 4096 + text.len());
        }
        assert!(f.paged().retained_text_bytes() < 4096);
    }
    f.toggle_exclude(73);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (1, 0));
    t.feed(b"\r\x1b[Kmiss");
    f.refresh(&mut t, &b, 73);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (1, 1));
    check_whole_line_copy(&f, &mut t, &b, mib);
}

// 走査で一致した長い行は、全文を取り出すのと同じ回数の展開でコピーする。
fn check_whole_line_copy(f: &Filter, t: &mut Terminal, b: &CommandBlock, mib: usize) -> usize {
    let before = t.history().stats().unpacked;
    let line = extract(t, b, Part::Output);
    let blocks = t.history().stats().unpacked - before;
    for _ in 0..if mib >= 34 { 3 } else { 1 } {
        let before = t.history().stats().unpacked;
        let start = std::time::Instant::now();
        let copy = f.copy_result(t);
        let elapsed = start.elapsed();
        let unpacked = t.history().stats().unpacked - before;
        if mib >= 34 {
            eprintln!(
                "{mib} MiB: copied {} bytes in {elapsed:?}, {unpacked} of {blocks} blocks unpacked",
                copy.len()
            );
        }
        assert!(copy == line);
        assert!(unpacked <= blocks + 1, "{unpacked} of {blocks}");
    }
    line.len()
}

#[test]
fn live_split_line_keeps_the_committed_output() {
    let mut t = Terminal::new(
        120,
        40,
        HistoryConfig {
            block_bytes: 16_384,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        },
    );
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    t.feed(&vec![b'X'; 240_000]);
    let mut f = Filter::new(&mut t, &b, false, 119);
    for i in 0..12 {
        let before = t.history().stats().unpacked;
        t.feed(&[b'x'; 4096]);
        f.refresh(&mut t, &b, 119);
        assert!(t.history().stats().unpacked - before < 6);
        let p = f.buffered().prefix.as_ref().unwrap();
        assert!(f.buffered().output.end() - p.bytes < 3 * MAX_LINE_CELLS as usize);
        assert!(f.buffered().breaks.len() - p.breaks < 3 * MAX_LINE_CELLS as usize / 119);
        assert_eq!((f.total(), f.matched()), (1, 1));
        assert_eq!(f.result().len(), 240_000 + (i + 1) * 4096);
    }
}

#[test]
fn live_match_crosses_a_split_and_survives_reflow_and_pruning() {
    let limit = MAX_LINE_CELLS as usize / 80 * 80;
    for exclude in [false, true] {
        let mut t = Terminal::new(
            80,
            4,
            HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(BEGIN);
        let b = t.commands()[0].clone();
        t.feed(b"before\r\n");
        t.feed(&vec![b'x'; limit - 2]);
        t.feed("KeLVIN日本".as_bytes());
        t.feed(&vec![b'x'; limit + 1000]);
        let mut f = Filter::new(&mut t, &b, false, 41);
        f.query.exclude = exclude;
        f.extend_query("kel", 41);
        assert_eq!(
            f.buffered().prefix.as_ref().unwrap().bytes,
            "before\n".len() + limit + 2
        );
        f.extend_query("vin日", 41);
        assert_eq!(f.result().starts_with('x'), !exclude);
        assert_like_fresh(&mut t, &b, &f, 41);
        for width in [53, 19, 43] {
            f.reflow(width, 7);
            t.feed("é日e\u{301}".repeat(4_000).as_bytes());
            f.refresh(&mut t, &b, width);
            assert_like_fresh(&mut t, &b, &f, width);
        }
        while t.history().first_id() <= b.output.line + 1 {
            t.history_mut().discard_oldest_block();
        }
        f.refresh(&mut t, &b, 43);
        assert_like_fresh(&mut t, &b, &f, 43);
        assert_eq!(f.matched(), usize::from(exclude));
        for step in [
            "\r\nKelVin日",
            "\r\x1b[Kother",
            "\rKelVin日",
            "\r\nlast\r\n",
            "\x1b]133;D;0\x07",
        ] {
            t.feed(step.as_bytes());
            f.refresh(&mut t, &b, 43);
            assert_like_fresh(&mut t, &b, &f, 43);
        }
    }
}

#[test]
fn overwriting_the_end_can_hide_or_restore_the_whole_line() {
    let mut t = Terminal::new(80, 4, Default::default());
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    t.feed(&vec![b'X'; 80_000]);
    let mut f = Filter::new(&mut t, &b, false, 37);
    f.extend_query("hit", 37);
    for exclude in [false, true] {
        f.query.exclude = exclude;
        f.apply(37);
        for (step, hit) in [("\rHIT", true), ("\r\x1b[Kmiss", false), ("\rHit", true)] {
            t.feed(step.as_bytes());
            f.refresh(&mut t, &b, 37);
            assert_like_fresh(&mut t, &b, &f, 37);
            assert_eq!(f.matched(), usize::from(hit != exclude));
        }
    }
}

#[test]
fn split_search_uses_the_word_context_for_final_sigma() {
    let limit = MAX_LINE_CELLS as usize / 80 * 80;
    for next in ["α", " "] {
        let mut t = Terminal::new(80, 4, Default::default());
        t.feed(BEGIN);
        let b = t.commands()[0].clone();
        t.feed(&vec![b'x'; limit - 2]);
        t.feed("ΟΣ".as_bytes());
        t.feed(next.as_bytes());
        t.feed(&vec![b'X'; limit + 1000]);
        let mut f = Filter::new(&mut t, &b, false, 53);
        let expected = extract(&mut t, &b, Part::Output);
        for query in ["ος", "οσ", "ΟΣ", "ΣΑ"] {
            f.query.text = query.to_owned();
            f.apply(53);
            f.refresh(&mut t, &b, 53);
            let found = expected.to_lowercase().contains(&query.to_lowercase());
            assert_eq!(f.matched(), usize::from(found), "{query} {next}");
        }
    }
}

#[test]
fn pruning_a_live_line_keeps_the_visible_text() {
    let mut t = Terminal::new(
        80,
        4,
        HistoryConfig {
            block_bytes: 512,
            ..Default::default()
        },
    );
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    t.feed(&vec![b'x'; 320_000]);
    let mut f = Filter::new(&mut t, &b, false, 47);
    f.scroll_by(-5000, 4);
    let top = f.buffered().visible_ranges().next().unwrap().start;
    for _ in 0..10 {
        t.history_mut().discard_oldest_block();
    }
    f.refresh(&mut t, &b, 47);
    assert!(f.buffered().output.head > 64 * 1024);
    assert!(f.buffered().visible_ranges().next().unwrap().contains(&top));
    assert_like_fresh(&mut t, &b, &f, 47);
    t.resize(53, 7);
    f.reflow(53, 4);
    t.feed(b"\r\n\r\n");
    f.refresh(&mut t, &b, 53);
    assert_like_fresh(&mut t, &b, &f, 53);
    t.feed(b"\x1b]133;D;0\x07");
    let done = CommandBlock {
        end: Some(t.cursor_position()),
        ..b
    };
    t.feed(&b"next\r\n".repeat(12));
    f.refresh(&mut t, &done, 53);
    assert_like_fresh(&mut t, &done, &f, 53);
}

// 走査の後に出力が変わっても、覚えている判定をそのまま使わず、読んだ内容で決める。
#[test]
fn copying_long_lines_agrees_with_the_output_when_the_scan_is_out_of_date() {
    let long = "é日e\u{301}x".repeat(paged::BYTES / 14);
    for (query, hit, miss) in [("ΟΣ", "οςα", "οσα"), ("hit", "HIT", "mis")] {
        for exclude in [false, true] {
            for tail in ["\r\nmiddle\r\n\r\n", &"\r\nother".repeat(12)] {
                let mut t = Terminal::new(
                    80,
                    6,
                    HistoryConfig {
                        block_bytes: 4096,
                        ..Default::default()
                    },
                );
                t.feed(BEGIN);
                let b = t.commands()[0].clone();
                t.feed(format!("{hit}\r\n{long}{hit}{tail}").as_bytes());
                t.feed(format!("{hit}{long}\r\n{long}\r\n{long}{hit}").as_bytes());
                let mut f = Filter::new(&mut t, &b, false, 73);
                f.query.exclude = exclude;
                f.extend_query(query, 73);
                let check = |f: &Filter, t: &mut Terminal| {
                    let text = extract(t, &b, Part::Output);
                    let mut keep = f.query.predicate();
                    let lines: Vec<_> = text.lines().filter(|line| keep(line)).collect();
                    // 食い違っても長い行を全部は印字しない。
                    let copy = f.copy_result(t);
                    assert!(
                        copy == lines.join("\n"),
                        "{query} {exclude} {} {}",
                        copy.len(),
                        lines.len()
                    );
                    lines.len()
                };
                check(&f, &mut t);
                while f.scanning() {
                    f.step(&mut t);
                    check(&f, &mut t);
                }
                // 終端の位置を変えずに、末尾の一致だけを消したり戻したりする。
                let matched = check(&f, &mut t);
                for (text, changed) in [(miss, true), (hit, false), (miss, true)] {
                    t.feed(format!("\x1b[3D{text}").as_bytes());
                    let now = check(&f, &mut t);
                    assert_eq!(now != matched, changed, "{query} {exclude}");
                }
                f.refresh(&mut t, &b, 73);
                finish_scan(&mut f, &mut t);
                t.feed(format!("\x1b[3D{hit}").as_bytes());
                assert_eq!(check(&f, &mut t), matched);
                // 長い行の続きの行も画面にある。
                t.feed(format!("\r\n{hit}\r\n\r\nend").as_bytes());
                f.refresh(&mut t, &b, 73);
                finish_scan(&mut f, &mut t);
                assert_eq!(check(&f, &mut t), matched + if exclude { 2 } else { 1 });
                // 一致した長い行の先頭と、行全体が、更新の前に履歴から消える。
                for line in [b.output.line + 2, t.history().next_id() - 1] {
                    while t.history().first_id() < line {
                        t.history_mut().discard_oldest_block();
                    }
                    check(&f, &mut t);
                }
                t.feed(b"\x1b[3J");
                check(&f, &mut t);
            }
        }
    }
}
