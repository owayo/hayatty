//! 文字と行の挿入・削除、繰り返し、タブ位置の移動、代替画面。
//!
//! 実際のセッションの記録を流して、画面が合わなくなる原因になっていたものを足した。

use hayatty_vt::{Color, HistoryConfig, Outcome, SeqKey, Terminal, WidthKind};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

fn rows_of(t: &Terminal) -> Vec<String> {
    (0..t.rows()).map(|r| t.row_text(r)).collect()
}

#[test]
fn wide_character_needs_two_columns_when_autowrap_is_off() {
    for chunk in [1, usize::MAX] {
        for prior in ["1234567", "12345678", "123456字"] {
            let mut t = term(8, 3);
            t.feed(b"\x1b[?7l");
            t.feed(prior.as_bytes());
            t.clear_dirty_rows();
            for part in "日\x1b[3b\x1b[6n".as_bytes().chunks(chunk) {
                t.feed(part);
            }
            assert_eq!(t.take_replies(), b"\x1b[1;8R");
            assert!(t.take_dirty_rows().is_empty());
            assert!(!t.pending_wrap());
            assert_eq!(t.row_text(0), prior);
            assert_eq!(
                t.extract_text(t.text_pos_of(0, 0), t.text_pos_of(1, 0)),
                format!("{prior}\n")
            );
            t.feed(b"X");
            assert_eq!(
                t.row_text(0),
                if prior.ends_with('字') {
                    "123456 X"
                } else {
                    "1234567X"
                }
            );
        }
        let mut t = term(8, 3);
        for part in "\x1b[?7l123456日\u{3099}本".as_bytes().chunks(chunk) {
            t.feed(part);
        }
        assert_eq!(t.row_text(0), "123456日\u{3099}");
        assert_eq!(t.cursor(), (0, 7));
        t.feed("\x1b[?7h本".as_bytes());
        assert_eq!(t.cursor(), (1, 2));
        assert_eq!(t.row_text(1), "本");
    }
}

#[test]
fn discarded_wide_character_does_not_break_an_existing_wrap() {
    let mut t = term(8, 3);
    t.feed("1234567日本\x1b[1;8H\x1b[?7l".as_bytes());
    t.clear_dirty_rows();
    t.feed("字".as_bytes());
    assert!(t.take_dirty_rows().is_empty());
    assert_eq!(t.row_cells(0)[7].kind(), WidthKind::WrapPad);
    assert_eq!(
        t.extract_text(t.text_pos_of(0, 0), t.text_pos_of(1, 4)),
        "1234567日本"
    );
}

#[test]
fn insert_mode_shifts_by_cell_width_and_preserves_clusters() {
    for chunk in [1, usize::MAX] {
        for (text, expected, cols) in [
            ("X", "XABC", 1),
            ("日", "日ABC", 2),
            ("abc", "abcABC", 3),
            ("aéαZ", "aéαZABC", 4),
            ("日本x", "日本xABC", 5),
            ("e\u{301}", "e\u{301}ABC", 1),
            ("👩‍💻", "👩‍💻ABC", 2),
            ("❤️", "❤️ABC", 2),
            ("x\x1b[2b", "xxxABC", 3),
            ("\x1b(0qq\x1b(B", "──ABC", 2),
        ] {
            let mut t = term(8, 3);
            for input in format!("ABC\r\x1b[4h{text}\x1b[4l")
                .as_bytes()
                .chunks(chunk)
            {
                t.feed(input);
            }
            assert_eq!(t.row_text(0), expected, "input={text:?} chunk={chunk}");
            assert_eq!(t.cursor(), (0, cols));
            t.feed(b"!");
            assert_eq!(t.row_text(0), expected.replace("ABC", "!BC"));
        }
    }
}

#[test]
fn widening_an_inserted_grapheme_keeps_the_next_style() {
    let mut t = term(8, 3);
    t.feed("ABC\r\x1b[4h❤\x1b[31m\u{fe0f}X".as_bytes());
    assert_eq!(t.row_text(0), "❤️XABC");
    assert_eq!(t.style_of(t.row_cells(0)[0]).fg, Color::DEFAULT);
    assert_eq!(t.style_of(t.row_cells(0)[2]).fg, Color::indexed(1));
}

#[test]
fn inserting_text_never_splits_a_wide_cell_or_moves_the_next_row() {
    let mut t = term(8, 3);
    t.feed("123456末\r\nnext\x1b[H\x1b[4hX".as_bytes());
    assert_eq!(t.row_text(0), "X123456");
    assert!(t.row_cells(0)[7].is_unwritten());
    assert_eq!(t.row_text(1), "next");
    t.feed("\x1b[8G日".as_bytes());
    assert_eq!(t.row_text(1), "日next");
    assert_eq!(t.row_cells(0)[7].kind(), WidthKind::WrapPad);
    t.feed(b"\x1b[2;2H!");
    assert_eq!(t.row_text(1), " ! next");
}

#[test]
fn insert_characters_shifts_the_rest_of_the_line() {
    let mut t = term(10, 3);
    t.feed(b"abcdef\x1b[1;3H\x1b[2@");
    assert_eq!(t.row_text(0), "ab  cdef");
    assert_eq!(t.cursor(), (0, 2));
    // 入れた所は、何も書かれていないセルになる。
    assert!(t.row_cells(0)[2].is_unwritten());
    // 右端から出たぶんは捨てる。
    t.feed(b"\r\n0123456789\x1b[2;4H\x1b[3@");
    assert_eq!(t.row_text(1), "012   3456");
    // 数が多すぎても、行末までで止まる。
    t.feed(b"\x1b[2;8H\x1b[99@");
    assert_eq!(t.row_text(1), "012   3");
    // カーソルより右に何も無ければ、何も変わらない。
    t.feed(b"\x1b[3;5H\x1b[2@");
    assert_eq!(t.row_text(2), "");
    // 背景色があれば、入れたセルにその色が付く。
    t.feed(b"\x1b[1;1H\x1b[44m\x1b[1@\x1b[0m");
    assert_eq!(t.row_text(0), " ab  cdef");
    assert_eq!(t.style_of(t.row_cells(0)[0]).bg, Color::indexed(4));
}

#[test]
fn delete_characters_pulls_the_rest_of_the_line() {
    let mut t = term(10, 3);
    t.feed(b"abcdef\x1b[1;2H\x1b[2P");
    assert_eq!(t.row_text(0), "adef");
    assert_eq!(t.cursor(), (0, 1));
    t.feed(b"\x1b[99P");
    assert_eq!(t.row_text(0), "a");
    // 右端まで書いた行から消すと、右端に空のセルが入る。
    t.feed(b"\r\n0123456789\x1b[2;1H\x1b[3P");
    assert_eq!(t.row_text(1), "3456789");
    assert!(t.row_cells(1)[7].is_unwritten());
    // 背景色があれば、右端に入るセルにその色が付く。
    t.feed(b"\x1b[41m\x1b[1P\x1b[0m");
    // 色だけを持つセルは「書かれていない」セルなので、行末では文字列に入らない。
    assert_eq!(t.row_text(1), "456789");
    assert_eq!(t.style_of(t.row_cells(1)[9]).bg, Color::indexed(1));
    assert_eq!(t.row_meta(1).hw, 10);
}

#[test]
fn inserting_and_deleting_never_leaves_half_of_a_wide_character() {
    // 全角文字の右半分にカーソルがあるときに入れると、その文字は消える。
    let mut t = term(6, 2);
    t.feed("日本語\x1b[1;2H\x1b[1@".as_bytes());
    assert_eq!(t.row_text(0), "   本");
    for (col, cell) in t.row_cells(0).iter().enumerate() {
        match cell.kind() {
            WidthKind::WideLeft => {
                assert_eq!(t.row_cells(0)[col + 1].kind(), WidthKind::WideRight);
            }
            WidthKind::WideRight => {
                assert_eq!(t.row_cells(0)[col - 1].kind(), WidthKind::WideLeft);
            }
            _ => {}
        }
    }
    // 消す範囲の端で割れる全角文字は、残る半分が空白になる。
    let mut t = term(8, 2);
    t.feed("a日本b\x1b[1;3H\x1b[1P".as_bytes());
    assert_eq!(t.row_text(0), "a 本b");
    let mut t = term(8, 2);
    t.feed("a日本b\x1b[1;3H\x1b[2P".as_bytes());
    assert_eq!(t.row_text(0), "a  b");
    // 右端に入り切らずに折り返した行。詰め物は、左へずれると空白になる。
    let mut t = term(5, 3);
    t.feed("abcd日".as_bytes());
    assert!(t.row_meta(0).has_wide_pad());
    t.feed(b"\x1b[1;1H\x1b[1P");
    assert!(!t.row_meta(0).has_wide_pad());
    assert!(
        t.row_cells(0)
            .iter()
            .all(|c| c.kind() != WidthKind::WrapPad)
    );
}

#[test]
fn insert_and_delete_lines_work_inside_the_scroll_region() {
    let fill = |t: &mut Terminal| t.feed(b"1\r\n2\r\n3\r\n4\r\n5");
    let mut t = term(10, 5);
    fill(&mut t);
    t.feed(b"\x1b[2;3H\x1b[2L");
    assert_eq!(rows_of(&t), ["1", "", "", "2", "3"]);
    // カーソルは、行の先頭へ移る。
    assert_eq!(t.cursor(), (1, 0));

    let mut t = term(10, 5);
    fill(&mut t);
    t.feed(b"\x1b[2;3H\x1b[2M");
    assert_eq!(rows_of(&t), ["1", "4", "5", "", ""]);
    assert_eq!(t.cursor(), (1, 0));
    t.feed(b"\x1b[99M");
    assert_eq!(rows_of(&t), ["1", "", "", "", ""]);

    // スクロール領域の外の行は動かない。
    let mut t = term(10, 5);
    fill(&mut t);
    t.feed(b"\x1b[2;4r\x1b[3;1H\x1b[1L");
    assert_eq!(rows_of(&t), ["1", "2", "", "3", "5"]);
    t.feed(b"\x1b[2;1H\x1b[1M");
    assert_eq!(rows_of(&t), ["1", "", "3", "", "5"]);
    // カーソルが領域の外にあれば、何もしない。
    t.feed(b"\x1b[5;4H\x1b[1L\x1b[1M");
    assert_eq!(rows_of(&t), ["1", "", "3", "", "5"]);
    assert_eq!(t.cursor(), (4, 3));
    t.feed(b"\x1b[1;1H\x1b[3M");
    assert_eq!(rows_of(&t), ["1", "", "3", "", "5"]);
}

#[test]
fn scrolling_several_rows_preserves_row_ids_and_contents_across_the_ring_boundary() {
    for offset in [0, 3, 6] {
        for (first, last, alternate) in [(1, 8, false), (1, 6, false), (2, 7, false), (2, 7, true)]
        {
            let setup = || {
                let mut t = term(4, 8);
                if alternate {
                    t.feed(b"\x1b[?1049h");
                }
                if offset != 0 {
                    t.feed(format!("\x1b[{offset}S").as_bytes());
                }
                // 2 行ごとに改行し、その間は全角文字と結合文字を含む行を折り返す。
                t.feed(b"\x1b[31m\x1b]8;;https://example.com\x07");
                for row in 1..=8 {
                    if row > 1 && row % 2 == 1 {
                        t.feed(b"\r\n");
                    }
                    t.feed(format!("{row}日e\u{301}").as_bytes());
                }
                t.feed(b"\x1b]8;;\x07\x1b[44m");
                t.feed(format!("\x1b[{first};{last}r\x1b[{first};3H").as_bytes());
                t.clear_dirty_rows();
                t
            };
            for op in ['S', 'T', 'M', 'L'] {
                for count in [1, 2, 3, 5, 6, 65535] {
                    let mut batch = setup();
                    let mut single = setup();
                    let mut ids: Vec<_> = (0..8).map(|r| batch.row_id(r)).collect();
                    let n = count.min(last + 1 - first);
                    if matches!(op, 'S' | 'M') {
                        ids[first - 1..last].rotate_left(n);
                    } else {
                        ids[first - 1..last].rotate_right(n);
                    }
                    batch.feed(format!("\x1b[{count}{op}").as_bytes());
                    for _ in 0..n {
                        single.feed(format!("\x1b[1{op}").as_bytes());
                    }
                    assert_eq!(batch.scroll_generation(), single.scroll_generation());
                    assert_eq!(batch.changed_scroll(), single.changed_scroll());
                    for (row, id) in ids.into_iter().enumerate() {
                        assert_eq!(
                            batch.row_id(row),
                            id,
                            "offset={offset} {count}{op} row={row}"
                        );
                        assert_eq!(batch.row_meta(row), single.row_meta(row));
                        assert!(batch.row_cells(row) == single.row_cells(row));
                    }
                    assert_eq!(batch.debug_dump(), single.debug_dump());
                }
            }
        }
    }
}

#[test]
fn deleting_lines_at_the_top_of_the_screen_moves_them_to_history() {
    // 先頭の行での行の削除は、スクロールと同じ扱いになる。
    let mut t = term(10, 4);
    t.feed(b"one\r\ntwo\r\nthree\r\nfour\x1b[1;1H\x1b[2M");
    assert_eq!(rows_of(&t), ["three", "four", "", ""]);
    assert_eq!(t.history().line_count(), 2);
    assert_eq!(t.history_mut().line_text(0).as_deref(), Some("one"));
    assert_eq!(t.history_mut().line_text(1).as_deref(), Some("two"));
    // 2 行目からの削除は、履歴へ送らない。
    t.feed(b"\x1b[2;1H\x1b[1M");
    assert_eq!(rows_of(&t), ["three", "", "", ""]);
    assert_eq!(t.history().line_count(), 2);
}

#[test]
fn repeat_writes_the_previous_character_again() {
    let mut t = term(10, 3);
    t.feed(b"ab\x1b[3b");
    assert_eq!(t.row_text(0), "abbbb");
    assert_eq!(t.cursor(), (0, 5));
    // 右端では、文字を書いたときと同じように折り返す。
    t.feed(b"\x1b[8b");
    assert_eq!(t.row_text(0), "abbbbbbbbb");
    assert_eq!(t.row_text(1), "bbb");
    assert!(t.row_meta(0).is_wrapped());
    // 全角文字と、色の付いた文字。
    t.feed("\r\n\x1b[31m日\x1b[2b".as_bytes());
    assert_eq!(t.row_text(2), "日日日");
    assert_eq!(t.style_of(t.row_cells(2)[4]).fg, Color::indexed(1));
    // まだ何も書いていなければ、繰り返す文字が無い。
    let mut t = term(10, 2);
    t.feed(b"\x1b[5b");
    assert_eq!(t.row_text(0), "");
    assert_eq!(t.cursor(), (0, 0));
}

#[test]
fn repeat_uses_the_character_the_terminal_remembers() {
    // 繰り返す文字は、端末が覚えている。カーソルのまわりのセルからは読まない。
    //
    // 折り返さないモードで、右端の 1 つ前まで書く。カーソルは右端にいるが、右端のセルは空である。
    // 繰り返すのは、最後に書いた c である。
    let mut t = term(4, 3);
    t.feed(b"\x1b[?7labc\x1b[b");
    assert_eq!(t.row_text(0), "abcc");
    assert_eq!(t.cursor(), (0, 3));

    // カーソルを動かした後でも、覚えている文字を繰り返す。
    let mut t = term(10, 3);
    t.feed(b"ab\x1b[3;1H\x1b[3b");
    assert_eq!(rows_of(&t), ["ab", "", "bbb"]);
    // 画面を消した後でも同じ。
    let mut t = term(10, 3);
    t.feed(b"ab\x1b[2J\x1b[2b");
    assert_eq!(t.row_text(0), "  bb");
    // 行頭に戻った後でも同じ（カーソルの左にセルが無い）。
    let mut t = term(10, 3);
    t.feed(b"ab\r\n\x1b[2b");
    assert_eq!(rows_of(&t), ["ab", "bb", ""]);

    // 繰り返すのは、基底の 1 文字である。結び付いた結合文字は、繰り返さない。
    let mut t = term(10, 2);
    t.feed("e\u{301}\x1b[2b".as_bytes());
    assert_eq!(t.row_text(0), "e\u{301}ee");
    assert!(t.row_cells(0)[0].is_cluster());
    assert!(!t.row_cells(0)[1].is_cluster());
    assert!(!t.row_cells(0)[2].is_cluster());

    // 文字を書く経路ごとに、最後の文字を覚えている。
    // ASCII の連なりの、最後の 1 バイト。
    let mut t = term(10, 2);
    t.feed("日ab\x1b[2b".as_bytes());
    assert_eq!(t.row_text(0), "日abbb");
    // 3 バイトの文字の連なり（まとめて書く経路）の、最後の文字。全角と、幅 1 の文字。
    let mut t = term(10, 2);
    t.feed("日本\x1b[b".as_bytes());
    assert_eq!(t.row_text(0), "日本本");
    let mut t = term(10, 2);
    t.feed("日ｱ\x1b[2b".as_bytes());
    assert_eq!(t.row_text(0), "日ｱｱｱ");
    // 1 文字ずつ書く経路（2 バイトの文字、4 バイトの文字、置き換えの文字）。
    let mut t = term(10, 2);
    t.feed("é\x1b[2b".as_bytes());
    assert_eq!(t.row_text(0), "ééé");
    let mut t = term(10, 2);
    t.feed("\u{1F600}\x1b[b".as_bytes());
    assert_eq!(t.row_text(0), "\u{1F600}\u{1F600}");
    let mut t = term(10, 2);
    t.feed(b"a\xff\x1b[b");
    assert_eq!(t.row_text(0), "a\u{FFFD}\u{FFFD}");

    // 代替画面への出入りでは、忘れない。覚えているのは端末で、画面ではない。
    let mut t = term(10, 2);
    t.feed(b"z\x1b[?1049h\x1b[H\x1b[2b");
    assert_eq!(t.row_text(0), "zz");
    // 端末を初期化すると、忘れる。
    let mut t = term(10, 2);
    t.feed(b"ab\x1bc\x1b[3b");
    assert_eq!(t.row_text(0), "");
    assert_eq!(t.cursor(), (0, 0));
}

#[test]
fn repeating_many_times_is_the_same_as_writing_the_characters() {
    // 回数が多くても、同じ文字を 1 つずつ書いた場合と、画面も履歴も同じになる。
    for prefix in ["", "\x1b[?7l", "\x1b[2;4r", "\x1b[31m"] {
        for count in [1usize, 63, 64, 65, 200, 1000] {
            let mut a = term(7, 4);
            a.feed(format!("{prefix}x\x1b[{count}b").as_bytes());
            let mut b = term(7, 4);
            b.feed(format!("{prefix}{}", "x".repeat(count + 1)).as_bytes());
            assert!(
                a.debug_dump() == b.debug_dump(),
                "prefix={prefix:?} count={count}"
            );
        }
        // 全角文字。
        let mut a = term(7, 4);
        a.feed(format!("{prefix}日\x1b[40b").as_bytes());
        let mut b = term(7, 4);
        b.feed(format!("{prefix}{}", "日".repeat(41)).as_bytes());
        assert!(a.debug_dump() == b.debug_dump(), "prefix={prefix:?}");
    }
}

#[test]
fn the_remembered_character_does_not_depend_on_how_the_input_is_split() {
    for input in [
        "ab日\x1b[2b",
        "日本語\x1b[3;1H\x1b[2b",
        "e\u{301}\x1b[2b",
        "\u{1F600}x\u{1F600}\x1b[b",
        "abc\r\n\x1b[5b\x1bc\x1b[2b",
    ] {
        let input = input.as_bytes();
        let mut whole = term(10, 4);
        whole.feed(input);
        let expected = whole.debug_dump();
        for cut in 0..=input.len() {
            let mut t = term(10, 4);
            t.feed(&input[..cut]);
            t.feed(&input[cut..]);
            assert!(t.debug_dump() == expected, "cut={cut}");
        }
    }
}

#[test]
fn vpr_uses_the_bottom_margin_only_in_origin_mode() {
    // 3〜6 行目をスクロール領域とする。行番号は 1 始まり。
    for (position, start, movement, end) in [
        ("\x1b[4;3H", 4, "5e", 9),
        ("\x1b[4;3H", 4, "5B", 6),
        ("\x1b[1;3H", 1, "7e", 8),
        ("\x1b[7;3H", 7, "2e", 9),
        ("\x1b[7;3H", 7, "99e", 10),
        ("\x1b[6;3H", 6, "e", 7),
        ("\x1b[6;3H", 6, "0e", 7),
        ("\x1b[?6h\x1b[2;3H", 4, "e", 5),
        ("\x1b[?6h\x1b[2;3H", 4, "5e", 6),
        // 先頭の文字を履歴に送ると、原点モードでも現在行が領域の上に出る。
        ("\x1b[?6h\x1b[1;3H\x1b[22J", 2, "9e", 6),
    ] {
        let mut t = term(10, 10);
        t.feed(b"X\x1b[3;6r");
        t.feed(position.as_bytes());
        assert_eq!(t.cursor(), (start - 1, 2), "{position:?}");
        t.feed(format!("\x1b[{movement}").as_bytes());
        assert_eq!(t.cursor(), (end - 1, 2), "{position:?} {movement}");
    }
}

#[test]
fn an_invalid_scroll_region_changes_nothing() {
    let mut t = term(10, 6);
    t.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6\x1b[2;4r\x1b[3;5H");
    assert_eq!(t.scroll_region(), (1, 3));
    assert_eq!(t.cursor(), (2, 4));
    // 上下が逆のもの、同じもの。下端は画面の行数に収めるので、9;9 は 9;6 と同じで、逆になる。
    // どれも、領域もカーソルも変えない（xterm と同じ）。
    let bad = [
        "\x1b[4;2r",
        "\x1b[3;3r",
        "\x1b[6;6r",
        "\x1b[9;9r",
        "\x1b[5;1r",
    ];
    for seq in bad {
        t.feed(seq.as_bytes());
        assert_eq!(t.scroll_region(), (1, 3), "{seq:?}");
        assert_eq!(t.cursor(), (2, 4), "{seq:?}");
    }
    // 記録には「形が正しくない」として残る。
    assert_eq!(
        t.unhandled()
            .count(SeqKey::csi(0, [0; 2], b'r'), Outcome::Malformed),
        bad.len() as u64
    );
    // 領域が残っているので、行の挿入は、領域の中だけを動かす。
    t.feed(b"\x1b[3;1H\x1b[L");
    assert_eq!(rows_of(&t), ["1", "2", "", "3", "5", "6"]);

    // 正しい指定は、領域を変えて、カーソルを左上へ移す。下端は、画面の行数に収める。
    t.feed(b"\x1b[3;99r");
    assert_eq!(t.scroll_region(), (2, 5));
    assert_eq!(t.cursor(), (0, 0));
    // 引数の無い指定は、全画面に戻す。
    t.feed(b"\x1b[4;4H\x1b[r");
    assert_eq!(t.scroll_region(), (0, 5));
    assert_eq!(t.cursor(), (0, 0));
    // 1 行だけの画面では、どの指定も上下が同じになる。
    let mut t = term(10, 1);
    t.feed(b"abc\x1b[r\x1b[1;1r");
    assert_eq!(t.scroll_region(), (0, 0));
    assert_eq!(t.cursor(), (0, 3));
}

#[test]
fn horizontal_tabs_use_the_declared_columns_in_every_chunking() {
    let input = b"\x1b[3g\x1b[5G\x1bH\r\tX\x1b[6n";
    for split in 0..=input.len() {
        let mut t = term(80, 2);
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(t.row_text(0), "    X");
        assert_eq!(t.take_replies(), b"\x1b[1;6R");
        t.feed(b"\x1b[Z");
        assert_eq!(t.cursor(), (0, 4));
        t.feed(b"\x1b[g\r\x1b[I");
        assert_eq!(t.cursor(), (0, 79));
        t.feed(b"\x1b[Z");
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.unhandled().iter().count(), 0);
    }
}

#[test]
fn ctc_changes_horizontal_tab_stops_in_every_chunking() {
    for (command, column, reply) in [
        ("\x1b[5G\x1b[W", 5, "\x1b[1;6R"),
        ("\x1b[5G\x1b[0W", 5, "\x1b[1;6R"),
        ("\x1b[9G\x1b[2W", 17, "\x1b[1;18R"),
        ("\x1b[5W", 80, "\x1b[1;80R"),
    ] {
        let input = format!("{command}\r\tX\x1b[6n");
        for split in 0..=input.len() {
            let mut t = term(80, 2);
            let (first, rest) = input.as_bytes().split_at(split);
            t.feed(first);
            t.feed(rest);
            assert_eq!(t.row_text(0), format!("{:>column$}", "X"));
            assert_eq!(t.take_replies(), reply.as_bytes());
            assert_eq!(t.unhandled().iter().count(), 0);
        }
    }
}

#[test]
fn ctc_rejects_unknown_modes_and_multiple_parameters() {
    let key = SeqKey::csi(0, [0; 2], b'W');
    for (params, outcome) in [
        ("1", Outcome::Unsupported),
        ("3", Outcome::Unsupported),
        ("4", Outcome::Unsupported),
        ("0;2", Outcome::Malformed),
        ("5;", Outcome::Malformed),
    ] {
        let mut t = term(80, 2);
        t.feed(format!("\x1b[5G\x1b[{params}W\r\tX\x1b[6n").as_bytes());
        assert_eq!(t.row_text(0), "        X");
        assert_eq!(t.take_replies(), b"\x1b[1;10R");
        assert_eq!(t.unhandled().count(key, outcome), 1, "{params}");
    }
}

#[test]
fn ctc_tab_stops_belong_to_each_terminal() {
    let mut t = term(10, 2);
    let mut other = term(10, 2);
    t.feed(b"1234567890\x1b[5W\x1b[W");
    assert!(t.pending_wrap());
    assert_eq!(t.row_text(0), "1234567890");
    other.feed(b"\t");
    assert_eq!(other.cursor(), (0, 8));

    t.resize(20, 2);
    t.feed(b"\r\x1b[I");
    assert_eq!(t.cursor(), (0, 9));
    t.feed(b"\x1b[I\x1b[Z");
    assert_eq!(t.cursor(), (0, 9));
    t.feed(b"\x1b[?5W\r\x1b[2I");
    assert_eq!(t.cursor(), (0, 16));
    t.feed(b"\x1b[5W\x1bc\t");
    assert_eq!(t.cursor(), (0, 8));
}

#[test]
fn tab_stops_retain_explicit_positions_across_resize_and_word_boundaries() {
    let mut t = term(130, 2);
    t.feed(b"\x1b[3g\x1b[64G\x1bH\x1b[65G\x1bH\x1b[129G\x1bH\r\x1b[2I");
    assert_eq!(t.cursor(), (0, 64));
    t.feed(b"\t");
    assert_eq!(t.cursor(), (0, 128));
    t.feed(b"\x1b[2Z");
    assert_eq!(t.cursor(), (0, 63));
    t.feed(b"\x1b[0g\r");
    t.resize(40, 2);
    t.feed(b"\t");
    assert_eq!(t.cursor(), (0, 39));
    t.resize(180, 2);
    t.feed(b"\r\t");
    assert_eq!(t.cursor(), (0, 64));
    t.feed(b"\x1b[999I");
    assert_eq!(t.cursor(), (0, 179));
    t.feed(b"\x1b[999Z");
    assert_eq!(t.cursor(), (0, 0));
    t.feed(b"\x1b[?5W\t");
    assert_eq!(t.cursor(), (0, 8));
    t.feed(b"\x1b[g\r\t");
    assert_eq!(t.cursor(), (0, 16));
    t.feed(b"\x1bc\t");
    assert_eq!(t.cursor(), (0, 8));
}

#[test]
fn tab_commands_keep_cells_and_ignore_unknown_clear_requests() {
    let mut t = term(10, 2);
    t.feed(b"\x1b[3g\x1b[5G\x1bH\x1b[1g\x1b[3;0g\r1234567890\t");
    assert!(t.pending_wrap());
    t.feed(b"\x1b[Z");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (0, 4));
    assert_eq!(t.row_text(0), "1234567890");
}

#[test]
fn tab_stops_can_be_walked_in_both_directions() {
    let mut t = term(40, 2);
    t.feed(b"\x1b[2I");
    assert_eq!(t.cursor(), (0, 16));
    t.feed(b"x\x1b[Z");
    assert_eq!(t.cursor(), (0, 16));
    t.feed(b"\x1b[Z");
    assert_eq!(t.cursor(), (0, 8));
    t.feed(b"\x1b[5Z");
    assert_eq!(t.cursor(), (0, 0));
    // 右端より先へは進まない。
    t.feed(b"\x1b[99I");
    assert_eq!(t.cursor(), (0, 39));
}

#[test]
fn the_alternate_screen_keeps_the_primary_screen_intact() {
    let mut t = term(20, 4);
    t.feed(b"line one\r\nline two\x1b[31m");
    assert!(!t.alternate_screen());
    t.feed(b"\x1b[?1049h");
    assert!(t.alternate_screen());
    // 入った直後の代替画面は空で、カーソルの位置は変わらない。
    assert_eq!(rows_of(&t), ["", "", "", ""]);
    assert_eq!(t.cursor(), (1, 8));
    // 代替画面でいくらスクロールしても、履歴は増えない。
    for i in 0..50 {
        t.feed(format!("\x1b[0malt {i}\r\n").as_bytes());
    }
    assert_eq!(t.history().line_count(), 0);
    assert_eq!(t.row_text(2), "alt 49");
    t.feed(b"\x1b[?1049l");
    assert!(!t.alternate_screen());
    assert_eq!(rows_of(&t), ["line one", "line two", "", ""]);
    // カーソルと表示属性は、入る前のものに戻る。
    assert_eq!(t.cursor(), (1, 8));
    assert_eq!(t.current_style().fg, Color::indexed(1));
    // 主画面では、また履歴へ移る。
    t.feed(b"\r\n3\r\n4\r\n5");
    assert_eq!(t.history().line_count(), 1);
    // もう一度入ると、前の中身は残っていない。
    t.feed(b"\x1b[?1049h");
    assert_eq!(rows_of(&t), ["", "", "", ""]);
    // 2 回続けて出ても、何も起きない。
    t.feed(b"\x1b[?1049l\x1b[?1049l");
    assert!(!t.alternate_screen());
    assert_eq!(t.row_text(3), "5");
}

#[test]
fn the_older_alternate_screen_modes() {
    // 47 は、切り替えるだけ。消さないし、カーソルも保存しない。
    let mut t = term(10, 3);
    t.feed(b"main\x1b[?47h");
    assert_eq!(t.row_text(0), "");
    t.feed(b"\x1b[2;1Halt\x1b[?47l");
    assert_eq!(rows_of(&t), ["main", "", ""]);
    assert_eq!(t.cursor(), (1, 3));
    t.feed(b"\x1b[?47h");
    assert_eq!(rows_of(&t), ["", "alt", ""]);
    // 1047 は、入るときは切り替えるだけ（xterm と同じ）。47 で書いた中身が、そのまま見える。
    t.feed(b"\x1b[?47l\x1b[?1047h");
    assert!(t.alternate_screen());
    assert_eq!(rows_of(&t), ["", "alt", ""]);
    // 出るときに、代替画面を消してから、主画面へ戻る。主画面の中身は変わらない。
    t.feed(b"again\x1b[?1047l");
    assert!(!t.alternate_screen());
    assert_eq!(rows_of(&t), ["main", "", ""]);
    t.feed(b"\x1b[?47h");
    assert_eq!(rows_of(&t), ["", "", ""]);
    t.feed(b"\x1b[?47l");
    // 主画面にいるときの 1047 の解除は、何も消さない。
    t.feed(b"\x1b[?1047l");
    assert_eq!(rows_of(&t), ["main", "", ""]);
    // 1049 は、入るときに消す。47 で書いた中身は、残らない。
    t.feed(b"\x1b[?47h\x1b[2;1Hkept\x1b[?47l\x1b[?1049h");
    assert_eq!(rows_of(&t), ["", "", ""]);
    t.feed(b"\x1b[?1049l");
    // 1048 は、カーソルの保存と復元だけ。
    t.feed(b"\x1b[3;5H\x1b[?1048h\x1b[1;1H\x1b[?1048l");
    assert_eq!(t.cursor(), (2, 4));
    assert!(!t.alternate_screen());
}

#[test]
fn each_screen_has_its_own_saved_cursor() {
    let mut t = term(20, 10);
    t.feed(b"\x1b[3;4H\x1b7\x1b[?47h\x1b[6;7H\x1b7\x1b[1;1H\x1b8");
    assert_eq!(t.cursor(), (5, 6));
    t.feed(b"\x1b[?47l\x1b[1;1H\x1b8");
    assert_eq!(t.cursor(), (2, 3));
}

#[test]
fn a_full_reset_returns_to_the_primary_screen() {
    let mut t = term(10, 3);
    t.feed(b"main\x1b[?1049h\x1b[?25l\x1b[2;4r alt\x1bc");
    assert!(!t.alternate_screen());
    assert!(t.modes().cursor_visible);
    assert_eq!(t.scroll_region(), (0, 2));
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(rows_of(&t), ["", "", ""]);
}

#[test]
fn scroll_clear_moves_only_written_rows() {
    let input = b"A\r\nB\x1b[22J";
    for cut in 0..=input.len() {
        let mut t = term(10, 5);
        t.feed(&input[..cut]);
        t.feed(&input[cut..]);
        assert_eq!(rows_of(&t), ["", "", "", "", ""], "cut={cut}");
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.history().line_count(), 2);
        assert_eq!(t.history_mut().line_text(0).as_deref(), Some("A"));
        assert_eq!(t.history_mut().line_text(1).as_deref(), Some("B"));
        t.feed(b"\x1b[22J");
        assert_eq!(t.history().stats().pushed_rows, 2);
    }
}

#[test]
fn scroll_clear_preserves_region_and_cursor_below_output() {
    let mut t = term(8, 6);
    t.feed(b"\x1b[6;4H\x1b[22J");
    assert_eq!(t.cursor(), (5, 3));
    assert_eq!(t.history().line_count(), 0);

    // 領域の上下にある文字と間の空行を送り、カーソルは同じ行、同じ桁に残す。
    t.feed(b"\x1b[2;3r\x1b[HA\x1b[4;1HB\x1b[6;4H");
    let id = t.row_id(5);
    t.feed(b"\x1b[22J");
    assert_eq!(t.scroll_region(), (1, 2));
    assert_eq!(t.cursor(), (1, 3));
    assert_eq!(t.row_id(1), id);
    assert_eq!(t.history().line_count(), 4);
    for (i, text) in ["A", "", "", "B"].into_iter().enumerate() {
        assert_eq!(t.history_mut().line_text(i as u64).as_deref(), Some(text));
    }
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["", "   X", "", "", "", ""]);
}

#[test]
fn scroll_clear_retains_styled_wrapped_text() {
    let mut t = term(4, 3);
    t.feed(b"\x1b[31;44m\x1b]8;;https://example.com\x07");
    t.feed("abcd日e\u{301} ".as_bytes());
    let style = t.current_style();
    t.feed(b"\x1b[?22J\x1b[22;1J");
    assert!(t.pending_wrap());
    assert_eq!(t.history().line_count(), 0);
    t.feed(b"\x1b[22J\x1b[22J");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(t.history().stats().pushed_rows, 2);
    assert_eq!(t.history().line_count(), 1);
    let spans = t.history_mut().with_line(0, |line| {
        assert_eq!(line.text, "abcd日e\u{301} ");
        line.resolved_spans()
    });
    assert_eq!(spans, Some(vec![(style, 8)]));
    assert_eq!(t.hyperlink(style.link), Some("https://example.com"));
    t.feed(b"X");
    assert_eq!(t.style_of(t.row_cells(0)[0]), style);
}

#[test]
fn scroll_clear_closes_a_wrap_into_an_empty_row() {
    let mut t = term(4, 3);
    t.feed(b"abcde\x1b[2K\x1b[22J");
    assert_eq!(t.history().stats().pushed_rows, 1);
    assert_eq!(t.cursor(), (0, 1));
    t.feed(b"X\x1b[22J");
    assert_eq!(t.history_mut().line_text(0).as_deref(), Some("abcd"));
    assert_eq!(t.history_mut().line_text(1).as_deref(), Some(" X"));
}

#[test]
fn scroll_clear_is_local_to_the_active_screen() {
    let mut t = term(8, 2);
    t.feed(b"old\r\none\r\ntwo\x1b[?1049h\x1b[Halt\x1b[22J");
    assert_eq!(rows_of(&t), ["", ""]);
    t.feed(b"\x1b[?1049l");
    assert_eq!(rows_of(&t), ["one", "two"]);
    assert_eq!(t.history().line_count(), 1);
    assert_eq!(t.history_mut().line_text(0).as_deref(), Some("old"));
}

#[test]
fn erase_saved_lines_is_local_to_the_active_screen() {
    for mode in [47, 1047, 1049] {
        for chunk in [1, usize::MAX] {
            let mut t = term(8, 4);
            t.feed(b"1\r\n2\r\n3\r\n4\r\n5");
            assert_eq!(t.history().line_count(), 1);
            let before = t.history().total_bytes();
            for part in format!("\x1b[?{mode}h\x1b[Habcdefgh\x1b[3J")
                .as_bytes()
                .chunks(chunk)
            {
                t.feed(part);
            }
            assert_eq!(t.row_text(0), "abcdefgh");
            assert!(t.pending_wrap());
            for part in format!("\x1b[?{mode}l").as_bytes().chunks(chunk) {
                t.feed(part);
            }
            assert_eq!(rows_of(&t), ["2", "3", "4", "5"]);
            assert_eq!(t.history().total_bytes(), before);
            assert_eq!(t.history_mut().line_text(0).as_deref(), Some("1"));
            t.feed(b"\x1b[3J");
            assert_eq!(t.history().line_count(), 0);
            assert_eq!(rows_of(&t), ["2", "3", "4", "5"]);
            t.feed(b"\r\n6\x1b[?1049h\x1bc");
            assert!(!t.alternate_screen());
            assert_eq!(t.history().line_count(), 0);
            assert_eq!(rows_of(&t), ["", "", "", ""]);
        }
    }
}

#[test]
fn private_mode_slots_are_independent_of_each_other_and_the_saved_cursor() {
    for chunk in [1, usize::MAX] {
        let mut t = term(10, 4);
        let data=b"\x1b[2;3H\x1b[s\x1b[H\x1b[?2004h\x1b[?25;65535;2004s\x1b[?25;2004l\x1b[?1h\x1b[?25;1;65535;2004r\x1b[?25$p\x1b[?2004$p\x1b[?1$p\x1b[u";
        for bytes in data.chunks(chunk) {
            t.feed(bytes);
        }
        assert_eq!(t.take_replies(), b"\x1b[?25;1$y\x1b[?2004;1$y\x1b[?1;1$y");
        assert_eq!(t.cursor(), (1, 2));
        t.feed(b"\x1b[?25l\x1b[?25s\x1b[?25h\x1b[?25r");
        assert!(!t.modes().cursor_visible);
        t.feed(b"\x1b[?25h\x1b[?25r");
        assert!(!t.modes().cursor_visible);
        t.feed(b"\x1bc\x1b[?25;2004r");
        assert!(t.modes().cursor_visible);
        assert!(!t.modes().bracketed_paste);
    }
}

#[test]
fn restoring_private_modes_runs_their_normal_side_effects() {
    let mut t = term(8, 4);
    t.feed(b"\x1b[2;4r\x1b[?6h\x1b[?7l\x1b[?6;7s\x1b[?6l\x1b[?7h12345678");
    assert!(t.pending_wrap());
    t.feed(b"\x1b[?7r");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (0, 7));
    t.feed(b"\x1b[?6r");
    assert_eq!(t.cursor(), (1, 0));
    assert!(t.modes().origin);
}

#[test]
fn soft_reset_changes_only_future_output_and_preserves_the_screen() {
    use hayatty_vt::style::attr;
    for chunk in [1, usize::MAX] {
        let mut t = term(8, 4);
        t.feed(b"old\r\n1\r\n2\r\n3\r\n4");
        t.feed(b"\x1b[2;3r\x1b[?6;1;66;2004h\x1b[?25l\x1b[2;2HA\x1b[1;31mB\x1b7\x1b(0");
        let before = rows_of(&t);
        assert_eq!(t.cursor(), (2, 3));
        t.clear_dirty_rows();
        for part in b"\x1b[!p\x1b[?25$p\x1b[?1$p\x1b[?6$p\x1b[?66$p\x1b[6n".chunks(chunk) {
            t.feed(part);
        }
        assert_eq!(
            t.take_replies(),
            b"\x1b[?25;1$y\x1b[?1;2$y\x1b[?6;2$y\x1b[?66;2$y\x1b[3;4R"
        );
        assert_eq!(t.cursor(), (2, 3));
        assert!(t.take_dirty_rows().is_empty());
        assert_eq!(rows_of(&t), before);
        assert_eq!(t.history_mut().line_text(0).as_deref(), Some("old"));
        assert!(t.modes().bracketed_paste);
        t.feed(b"Cq");
        assert_eq!(t.row_text(2), "3ABCq");
        let style = |col: usize| t.style_of(t.row_cells(2)[col]);
        assert_eq!(style(2).attrs, attr::BOLD);
        assert_eq!(style(2).fg, Color::indexed(1));
        assert_eq!(style(3), style(1));
        t.feed(b"\n");
        assert_eq!(t.cursor(), (3, 5));
        t.feed(b"\x1b8");
        assert_eq!(t.cursor(), (0, 0));
        t.feed(b"\x1bc");
        assert_eq!(t.history().line_count(), 0);
        assert_eq!(rows_of(&t), ["", "", "", ""]);
    }
}

#[test]
fn soft_reset_on_alternate_screen_keeps_the_primary_save_slot() {
    let mut t = term(8, 4);
    t.feed(b"shell\x1b[?1049h\x1b[Habcdefgh\x1b7");
    assert!(t.pending_wrap());
    t.feed(b"\x1b[!p");
    assert!(t.alternate_screen());
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (0, 7));
    assert_eq!(t.row_text(0), "abcdefgh");
    t.feed(b"\x1b8");
    assert_eq!(t.cursor(), (0, 0));
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.cursor(), (0, 5));
    assert_eq!(t.row_text(0), "shell");
}

#[test]
fn a_full_reset_clears_the_history() {
    let mut t = term(10, 3);
    for i in 0..10 {
        t.feed(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(t.history().line_count(), 8);
    t.feed(b"\x1bc");
    assert_eq!(t.history().line_count(), 0);
    assert_eq!(rows_of(&t), ["", "", ""]);
    // 消した後も、行の通し番号は続きから振る。
    t.feed(b"a\r\nb\r\nc\r\nd");
    assert_eq!(t.history().line_count(), 1);
    assert_eq!(t.history().first_id(), 8);
    assert_eq!(t.history_mut().line_text(8).as_deref(), Some("a"));
}

#[test]
fn resizing_on_the_alternate_screen_reflows_the_primary_screen_behind_it() {
    let primary = "first line\r\nこの行は長いので、幅を狭くすると折り返す。0123456789\r\nlast";
    // 代替画面にいる間に幅を変えた場合と、主画面のままで変えた場合とで、主画面が同じになる。
    let mut a = term(60, 8);
    a.feed(primary.as_bytes());
    a.feed(b"\x1b[?1049h\x1b[2;3Halt screen\x1b[5;1Hbottom");
    a.resize(24, 6);
    assert!(a.alternate_screen());
    a.feed(b"\x1b[?1049l");

    let mut b = term(60, 8);
    b.feed(primary.as_bytes());
    b.resize(24, 6);
    assert_eq!(rows_of(&a), rows_of(&b));
    assert_eq!(a.cursor(), b.cursor());
    assert_eq!(a.history().line_count(), b.history().line_count());
    // 端末は、最後に書いた文字を覚えている（REP が使う）。代替画面で書いたぶんだけ違うので、
    // 同じ文字を書いて、そろえてから比べる。
    a.feed(b"!");
    b.feed(b"!");
    assert!(a.debug_dump() == b.debug_dump());

    // 広げた場合も同じ。
    a.feed(b"\x1b[?1049h");
    a.resize(80, 10);
    a.feed(b"\x1b[?1049l");
    b.resize(80, 10);
    assert!(a.debug_dump() == b.debug_dump());
}

#[test]
fn the_alternate_screen_is_cropped_not_reflowed() {
    let mut t = term(20, 6);
    t.feed(b"\x1b[?1049h");
    for r in 0..6 {
        t.feed(format!("\x1b[{};1Hrow{r} 0123456789abcd", r + 1).as_bytes());
    }
    // 行数を減らす。カーソルが最下行にあるので、上の行を捨てて、カーソルの行を残す。
    t.resize(20, 4);
    assert_eq!(
        rows_of(&t),
        [
            "row2 0123456789abcd",
            "row3 0123456789abcd",
            "row4 0123456789abcd",
            "row5 0123456789abcd"
        ]
    );
    assert_eq!(t.cursor(), (3, 19));
    // 幅を減らす。右にはみ出たぶんは捨てる。折り返さない。
    t.resize(8, 4);
    assert_eq!(
        rows_of(&t),
        ["row2 012", "row3 012", "row4 012", "row5 012"]
    );
    assert_eq!(t.cursor(), (3, 7));
    assert!((0..4).all(|r| !t.row_meta(r).is_wrapped()));
    // 広げると、右と下に空きができる。
    t.resize(12, 6);
    assert_eq!(
        rows_of(&t),
        ["row2 012", "row3 012", "row4 012", "row5 012", "", ""]
    );
    // 全角文字が右端で切れるときは、残る半分を空白にする。
    let mut t = term(10, 2);
    t.feed("\x1b[?1049hab日本".as_bytes());
    t.resize(5, 2);
    assert_eq!(t.row_text(0), "ab日");
    assert!(
        t.row_cells(0)
            .iter()
            .all(|c| c.kind() != WidthKind::WideLeft || c.codepoint() == '日' as u32)
    );
}

#[test]
fn compacting_the_style_table_keeps_the_hidden_screen_valid() {
    let mut t = term(20, 4);
    t.feed(b"\x1b[38;5;196mred\x1b[0m\x1b[?47h");
    // 代替画面で、スタイルを大量に作る。表が詰め直される。
    for i in 0..3000u32 {
        t.feed(format!("\x1b[1;1H\x1b[38;2;{};{};{}mx", i % 256, (i / 256) % 256, 7).as_bytes());
    }
    assert!(t.counters().style_compactions > 0);
    t.feed(b"\x1b[0m\x1b[?47l");
    // 主画面のセルは、詰め直しの後も、正しいスタイルを指している。
    assert_eq!(t.row_text(0), "red");
    for col in 0..3 {
        assert_eq!(t.style_of(t.row_cells(0)[col]).fg, Color::indexed(196));
    }
    assert_eq!(t.style_of(t.row_cells(0)[3]).fg, Color::DEFAULT);
}

#[test]
fn selective_erase_limits_rows_and_columns_and_keeps_protected_text() {
    for (op, rows, dirty) in [
        ("?K", ["abc", "ab", "abc"], &[1][..]),
        ("?1K", ["abc", " bc", "abc"], &[1]),
        ("?2K", ["abc", " b", "abc"], &[1]),
        ("?0J", ["abc", "ab", " b"], &[1, 2]),
        ("?1J", [" b", " bc", "abc"], &[0, 1]),
        ("?2J", [" b", " b", " b"], &[0, 1, 2]),
        ("2K", ["abc", "", "abc"], &[1]),
        ("2J", ["", "", ""], &[0, 1, 2]),
    ] {
        let mut t = term(3, 3);
        for &byte in b"a\x1b[1\"qb\x1b[0\"qc".repeat(3).iter() {
            t.feed(&[byte]);
        }
        t.feed(b"\x1b[2;2H");
        t.clear_dirty_rows();
        for byte in format!("\x1b[{op}").bytes() {
            t.feed(&[byte]);
        }
        assert_eq!(rows_of(&t), rows, "{op}");
        assert_eq!(t.take_dirty_rows(), dirty, "{op}");
        assert_eq!(t.cursor(), (1, 1));
    }
}

#[test]
fn selective_erase_preserves_both_halves_and_combining_marks() {
    for op in ["\x1b[3G\x1b[?K", "\x1b[2G\x1b[?1K"] {
        let mut t = term(8, 2);
        t.feed("a\x1b[1\"q界\u{301}\x1b[2\"qb".as_bytes());
        t.feed(op.as_bytes());
        assert_eq!(t.cell_text(0, 1), "界\u{301}");
        assert_eq!(t.row_cells(0)[2].kind(), WidthKind::WideRight);
        t.feed(b"\x1b[44m\x1b[?2K");
        assert_eq!(t.row_text(0), " 界\u{301}");
        for i in [0, 3, 7] {
            assert_eq!(t.style_of(t.row_cells(0)[i]).bg, Color::indexed(4));
        }
        assert_eq!(t.style_of(t.row_cells(0)[2]).bg, Color::DEFAULT);

        let mut t = term(8, 2);
        t.feed("a界b\x1b[44m".as_bytes());
        t.feed(op.as_bytes());
        for &cell in &t.row_cells(0)[1..3] {
            assert!(cell.is_unwritten());
            assert_eq!(t.style_of(cell).bg, Color::indexed(4));
        }
    }
}

#[test]
fn protection_survives_cursor_restore_sgr_reset_and_reflow_from_history() {
    let mut t = term(4, 2);
    t.feed(b"\x1b[1\"qA\x1b7\x1b[\"qX\x1b8\x1b[0mB\x1b[mCD\x1b[2\"qefghi");
    t.resize(10, 2);
    t.feed(b"\x1b[?2J");
    assert_eq!(t.row_text(0), "ABCD");
    t.feed(b"\x1b[1\"q\x1bcX\x1b[?2K");
    assert_eq!(t.row_text(0), "");
}

#[test]
fn selective_erase_skips_unchanged_rows_and_cancels_wrap() {
    let mut t = term(4, 2);
    t.feed(b"\x1b[1\"qABC ");
    assert!(t.pending_wrap());
    t.clear_dirty_rows();
    t.feed(b"\x1b[?3J\x1b[?1;2K");
    assert!(t.pending_wrap());
    t.feed(b"\x1b[?2J");
    assert!(!t.pending_wrap());
    assert_eq!(t.row_text(0), "ABC ");
    assert!(t.take_dirty_rows().is_empty());
}

#[test]
fn clearing_at_a_prompt_preserves_scrollback_across_every_input_split() {
    let input = b"before\r\n\x1b]133;A\x07$ \x1b]133;B\x07\x1b[H\x1b[2J";
    for cut in 0..=input.len() {
        let mut t = term(10, 5);
        t.feed(&input[..cut]);
        t.feed(&input[cut..]);
        assert_eq!(rows_of(&t), ["", "", "", "", ""], "cut={cut}");
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.history().line_count(), 2, "cut={cut}");
        assert_eq!(t.history_mut().line_text(0).as_deref(), Some("before"));
        t.feed(b"\x1b[2J");
        assert_eq!(t.history().line_count(), 2);
        t.feed(b"\x1b[3J");
        assert_eq!(t.history().line_count(), 0);
    }
}

#[test]
fn a_prompt_clear_keeps_the_cursor_and_wrapped_japanese_output() {
    let mut t = term(6, 6);
    t.feed("日本語の出力\r\n\x1b]133;A\x07$ \x1b]133;B\x07\x1b[2;4H\x1b[2J".as_bytes());
    assert_eq!(t.cursor(), (1, 3));
    assert_eq!(t.history().line_count(), 2);
    assert_eq!(
        t.history_mut().line_text(0).as_deref(),
        Some("日本語の出力")
    );
}

#[test]
fn only_the_last_line_of_an_idle_prompt_triggers_scrollback() {
    for suffix in [
        "\x1b]133;C\x07",
        "\r\noutput",
        "\x1b[3J",
        "\x1b[?1049hother",
    ] {
        let mut t = term(12, 5);
        t.feed(b"before\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        t.feed(suffix.as_bytes());
        t.feed(b"\x1b[2J");
        assert_eq!(t.history().line_count(), 0, "{suffix:?}");
    }
}
