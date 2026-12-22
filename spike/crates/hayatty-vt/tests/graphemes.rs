use hayatty_vt::{HistoryConfig, Terminal, TextPos, ViewPos, ViewRows, WidthKind};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(
        cols,
        rows,
        HistoryConfig {
            block_bytes: 128,
            keep_raw: 0,
            ..Default::default()
        },
    )
}

fn pos(line: u64, cell: u32) -> TextPos {
    TextPos { line, cell }
}

#[test]
fn mode_and_cursor_reports_survive_every_byte_split() {
    let request = "\x1b[?2027h\x1b[?2027$p👩‍💻X\x1b[6n".as_bytes();
    for split in 0..=request.len() {
        let mut t = term(80, 4);
        t.feed(&request[..split]);
        t.feed(&request[split..]);
        assert_eq!(
            t.take_replies(),
            b"\x1b[?2027;1$y\x1b[1;4R",
            "split {split}"
        );
        assert_eq!(t.cell_text(0, 0), "👩‍💻");
        assert_eq!(t.row_cells(0)[1].kind(), WidthKind::WideRight);
        assert_eq!(t.cell_text(0, 2), "X");
        assert_eq!(t.extract_text(pos(0, 1), pos(0, 2)), "👩‍💻");
        assert_eq!(t.extract_text(pos(0, 2), pos(0, 3)), "X");
    }
    let mut t = term(80, 4);
    t.feed("\x1b[?2027l\x1b[?2027$p👩‍💻X\x1b[6n".as_bytes());
    assert_eq!(t.take_replies(), b"\x1b[?2027;2$y\x1b[1;6R");
    t.feed(b"\x1bc\x1b[?2027$p");
    assert_eq!(t.take_replies(), b"\x1b[?2027;1$y");
}

#[test]
fn do_not_consume_pending_wrap_until_the_cluster_ends() {
    for unit in ["👩‍💻", "👨‍👩‍👧‍👦", "🐈‍⬛", "❤️", "🇯🇵", "👋🏽", "🏳️‍🌈", "か\u{3099}"]
    {
        let mut t = term(4, 3);
        t.feed(b"ab");
        for b in unit.bytes() {
            t.feed(&[b]);
        }
        assert_eq!(t.cell_text(0, 2), unit);
        t.feed(b"X");
        assert_eq!(t.cursor(), (1, 1), "{unit}");
        assert_eq!(t.extract_text(pos(0, 0), pos(0, 5)), format!("ab{unit}X"));
    }
    let mut t = term(4, 3);
    t.feed("abc❤️x".as_bytes());
    assert_eq!(t.row_cells(0)[3].kind(), WidthKind::WrapPad);
    assert_eq!(t.cell_text(1, 0), "❤️");
    assert_eq!(t.cursor(), (1, 3));
    t.feed("\r\na\u{fe0f}👩\u{fe0e}X".as_bytes());
    assert_eq!(t.cell_text(2, 3), "X");
}

#[test]
fn compressed_history_preserves_mixed_mode_cells() {
    let mut t = term(12, 2);
    let text = "👩‍💻X👩‍💻Y";
    t.feed("👩‍💻X\x1b[?2027l👩‍💻Y\x1b[?2027h\r\n".as_bytes());
    assert_eq!(t.extract_text(pos(0, 7), pos(0, 8)), "Y");
    t.feed(&b"next\r\n".repeat(100));
    t.history_mut().compress_pending(0);
    assert!(t.history().stats().compressed_blocks > 0);
    assert_eq!(t.logical_line_text(0).as_deref(), Some(text));
    assert_eq!(t.extract_text(pos(0, 2), pos(0, 3)), "X");
    assert_eq!(t.extract_text(pos(0, 3), pos(0, 5)), "👩‍");
    assert_eq!(t.extract_text(pos(0, 5), pos(0, 8)), "💻Y");
    let hist = t.history_mut();
    assert_eq!(hist.row_count(0, 3), Some(3));
    let mut rows = ViewRows::new();
    hist.rows_forward(ViewPos { line: 0, row: 0 }, 3, 3, &mut rows);
    assert_eq!(rows.row_cells(0).collect::<Vec<_>>(), [("👩‍💻", 2), ("X", 1)]);
    assert_eq!(rows.row_text(1), "👩‍");
    assert_eq!(rows.row_text(2), "💻Y");
    assert_eq!(rows.rows[2].cell_start, 5);
}

#[test]
fn reflow_of_an_open_history_line_preserves_clusters_and_cursor() {
    let mut t = term(5, 2);
    let line = "ab👩‍💻Xcd👩‍💻Yef👩‍💻Z";
    t.feed(line.as_bytes());
    assert!(t.history().open_line_id().is_some());
    t.resize(8, 4);
    assert_eq!(t.logical_line_text(0).as_deref(), Some(line));
    assert_eq!(t.extract_text(pos(0, 4), pos(0, 5)), "X");
    assert_eq!(t.extract_text(pos(0, 9), pos(0, 10)), "Y");
    assert_eq!(t.cursor(), (1, 7));
}

#[test]
fn cluster_growth_is_bounded_and_clear_releases_storage() {
    let mut t = term(8, 2);
    for _ in 0..64 {
        t.feed(b"\r");
        t.feed("👩‍💻".as_bytes());
        t.feed("\u{301}".repeat(1000).as_bytes());
        let clusters = &t.row_extra(0).unwrap().clusters;
        assert!(clusters.len() <= 16);
        assert!(clusters.iter().all(|s| s.len() <= 64));
    }
    t.feed(b"\x1b[2J");
    assert!(t.row_extra(0).is_none());
}

#[test]
fn run_boundaries_preserve_clusters_across_input_splits() {
    // 末尾が 2 バイトと 3 バイトの絵文字、インド系の母音記号、ハングル字母。
    for unit in [
        "👩\u{200d}©",
        "🐈‍⬛",
        "का",
        "가",
        "🇯🇵",
        "✌🏽",
        "❤️",
        "か\u{3099}",
    ] {
        let text = format!("Я{unit}日本─α");
        let mut whole = term(12, 3);
        whole.feed(text.as_bytes());
        assert_eq!(whole.cell_text(0, 1), unit);
        for split in 0..=text.len() {
            let mut t = term(12, 3);
            t.feed(&text.as_bytes()[..split]);
            t.feed(&text.as_bytes()[split..]);
            assert_eq!(t.debug_dump(), whole.debug_dump(), "{unit} at {split}");
        }
    }
}
