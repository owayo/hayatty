use super::*;
use hayatty_vt::{HistoryConfig, history::MAX_LINE_CELLS};

const BEGIN: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07";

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
