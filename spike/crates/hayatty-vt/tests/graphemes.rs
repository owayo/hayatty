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
fn combining_at_the_right_margin_uses_the_last_written_cell() {
    for chunk in [usize::MAX, 1] {
        for screen in ["", "\x1b[?1049h"] {
            for (mode, input, left, right, pending) in [
                ("\x1b[?7l", "abcx\u{301}", "c", "x\u{301}", false),
                ("\x1b[?7l", "abc\u{301}", "c\u{301}", "", false),
                ("\x1b[?7l", "abか\u{3099}", "か\u{3099}", "", false),
                ("\x1b[?7l", "abcα\u{301}", "c", "α\u{301}", false),
                ("\x1b[?7l", "abc❤️", "c", "❤️", false),
                (
                    "\x1b[?7l",
                    "abcxy\u{301}\u{302}",
                    "c",
                    "y\u{301}\u{302}",
                    false,
                ),
                ("\x1b[?7h", "abcx\u{301}", "c", "x\u{301}", true),
            ] {
                let mut t = term(4, 2);
                for bytes in format!("{screen}{mode}{input}").as_bytes().chunks(chunk) {
                    t.feed(bytes);
                }
                let expected = format!("ab{left}{right}");
                let context = format!("{screen:?} {mode:?} {input:?} chunk={chunk}");
                assert_eq!(t.cursor(), (0, 3), "{context}");
                assert_eq!(t.pending_wrap(), pending, "{context}");
                assert_eq!(t.cell_text(0, 2), left, "{context}");
                assert_eq!(t.cell_text(0, 3), right, "{context}");
                assert_eq!(t.extract_text(pos(0, 0), pos(0, 4)), expected, "{context}");
                if !t.alternate_screen() {
                    t.feed(b"\r\n\r\n");
                    assert_eq!(
                        t.history_mut().line_text(0).as_deref(),
                        Some(expected.as_str()),
                        "{context}"
                    );
                    assert_eq!(t.extract_text(pos(0, 0), pos(0, 4)), expected, "{context}");
                }
            }
        }
    }
}

#[test]
fn changing_autowrap_keeps_the_base_without_rearming_wrap() {
    let mut t = term(4, 2);
    t.feed("abcx\x1b[?7l\u{301}\x1b[?7h\u{302}".as_bytes());
    assert_eq!(t.cell_text(0, 3), "x\u{301}\u{302}");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor_position(), pos(0, 3));
    t.feed(b"Yz");
    assert_eq!(t.row_text(0), "abcY");
    assert_eq!(t.row_text(1), "z");
}

#[test]
fn moving_to_the_last_column_cancels_the_previous_write() {
    for motion in ["\x1b[1;4H", "\x08\x1b[C", "\n\x1b[A", "\x1b[?47h\x1b[?47l"] {
        let mut t = term(4, 2);
        t.feed(format!("\x1b[?7labcx{motion}\u{301}").as_bytes());
        assert_eq!(t.cell_text(0, 2), "c\u{301}", "{motion:?}");
        assert_eq!(t.cell_text(0, 3), "x", "{motion:?}");
    }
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
        let extra = t.row_extra(0).unwrap();
        assert!(extra.clusters().len() <= 16);
        assert!(extra.clusters().all(|s| s.len() <= 64));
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

#[test]
fn combining_runs_keep_the_base_for_rep_and_match_scalar_input() {
    // 1 バイトずつ渡すと、UTF-8 の状態機械から各文字を単独で書く。
    // 一括で受け取った場合も、連結後のセル番号・スタイル・右端での保留まで一致すること。
    for input in [
        "カ\u{3099}イト\u{3099}ラインハ\u{309a}\x1b[b\x1b[6n",
        "か\u{3099}\u{309a}き\u{3099}\x1b[31mく\x1b[0m\u{3099}け\u{3099}",
        "か\u{3099}は\u{309a}👨‍👩‍👧‍👦🇯🇵🇦🇺👍🏽❤\u{fe0f}",
        "\x1b[?2027lカ\u{3099}サ\u{3099}👨‍👩\x1b[?2027h👩\x1b[31m‍💻",
        "か\u{3099}\u{093e}का가👩‍©👩‍⬛\x1b[6n",
        "x\u{200d}👩👩\u{200d}あ\0👨\u{200d}\x1b[32m👩",
        "\x1b[?7lか\u{3099}た\u{3099}猫\u{3099}犬\u{3099}\x1b[b",
        "\x1b[4hケ\u{3099}フ\u{309a}\rは\u{309a}カ\u{3099}",
    ] {
        let bytes = input.as_bytes();
        let mut expected = term(8, 5);
        for b in bytes {
            expected.feed(std::slice::from_ref(b));
        }
        let replies = expected.take_replies();
        for split in 0..=bytes.len() {
            let mut actual = term(8, 5);
            actual.feed(&bytes[..split]);
            actual.feed(&bytes[split..]);
            let context = format!("{input:?}, split {split}");
            assert_eq!(actual.take_replies(), replies, "{context}");
            assert_eq!(actual.cursor(), expected.cursor(), "{context}");
            assert_eq!(actual.pending_wrap(), expected.pending_wrap(), "{context}");
            for row in 0..actual.rows() {
                assert_eq!(actual.row_cells(row), expected.row_cells(row), "{context}");
                assert_eq!(actual.row_extra(row), expected.row_extra(row), "{context}");
                assert_eq!(actual.row_meta(row), expected.row_meta(row), "{context}");
            }
        }
    }
    let mut t = term(12, 1);
    t.feed("ハ\u{309a}タ\u{3099}\x1b[2b".as_bytes());
    assert_eq!(t.row_text(0), "ハ\u{309a}タ\u{3099}タタ");
}

#[test]
fn scrolling_reuses_one_small_cluster_buffer_without_exposing_old_entries() {
    let mut t = term(40, 1);
    let base = t.screen_allocated_bytes();
    let line = "カ\u{3099}ハ\u{309a}キ\u{3099}".repeat(3);
    t.feed(line.as_bytes());
    let first = t.row_extra(0).unwrap().cluster(0).as_ptr();
    t.feed(b"\r\n");
    assert!(t.row_extra(0).is_none());
    assert!(t.screen_allocated_bytes() - base <= 768);

    t.feed("ク\u{3099}".as_bytes());
    let row = t.row_extra(0).unwrap();
    assert!(row.clusters().eq(["ク\u{3099}"]));
    assert_eq!(row.cluster(0).as_ptr(), first);
    assert_eq!(t.logical_line_text(0).as_deref(), Some(line.as_str()));
    t.feed(b"\x1bc");
    assert_eq!(t.screen_allocated_bytes(), base);

    // A row of long clusters is not worth keeping.
    let big = format!("か{}", "\u{3099}".repeat(20)).repeat(20);
    t.feed(big.as_bytes());
    assert!(t.screen_allocated_bytes() - base > 768);
    t.feed(b"\r\n");
    assert!(t.row_extra(0).is_none());
    assert_eq!(t.screen_allocated_bytes(), base);
}
#[test]
fn malformed_four_byte_input_keeps_the_following_controls() {
    for invalid in [
        b"\xf0\x8f\xbf\xbf".as_slice(), // 過長
        b"\xf4\x90\x80\x80",            // U+10FFFF を超える
        b"\xf0\x9f",                    // 制御列で中断
        b"\xf0\x9f\x91",
        b"\xf1\x80\xff\x80",
    ] {
        let bytes = ["👩‍".as_bytes(), invalid, b"\x1b[6n", "🇯🇵👍🏽".as_bytes()].concat();
        let mut scalar = term(24, 1);
        for b in &bytes {
            scalar.feed(std::slice::from_ref(b));
        }
        let replies = scalar.take_replies();
        assert!(!replies.is_empty());
        for split in 0..=bytes.len() {
            let mut t = term(24, 1);
            t.feed(&bytes[..split]);
            t.feed(&bytes[split..]);
            assert_eq!(t.take_replies(), replies);
            assert_eq!(t.row_cells(0), scalar.row_cells(0));
            assert_eq!(t.row_text(0), scalar.row_text(0));
        }
    }
}
