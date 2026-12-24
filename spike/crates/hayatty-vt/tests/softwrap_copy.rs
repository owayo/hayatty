//! 端末が折り返した行を、改行を入れずに 1 行として取り出せること。
//!
//! cmux の Issue 3096 の場面（長い 1 行が数行に折り返され、コピーすると改行が入る）を、
//! そのまま試験にしたもの。行が画面にある間、履歴へ移る途中、履歴へ移った後、
//! 幅を変えた後のどこでも、同じ文字列が得られることを確かめる。

mod common;

use common::Rng;
use hayatty_vt::{HistoryConfig, Terminal, TextPos};

#[test]
fn screen_row_starts_skip_wide_padding_and_continue_open_lines() {
    let mut t = Terminal::new(6, 3, HistoryConfig::default());
    let positions = |t: &Terminal| {
        t.row_starts()
            .map(|pos| (pos.line, pos.cell))
            .collect::<Vec<_>>()
    };
    t.feed("abcde東fghijklmnop".as_bytes());
    assert_eq!(positions(&t), [(0, 5), (0, 11), (0, 17)]);
    t.feed(b"\r\nend");
    assert_eq!(positions(&t), [(0, 11), (0, 17), (1, 0)]);
    assert_eq!(t.text_pos_of(usize::MAX, 2), TextPos { line: 1, cell: 2 });
    t.feed(b"\x1b[?1049h");
    let first = t.first_screen_line_id();
    assert_eq!(positions(&t), [(first, 0), (first + 1, 0), (first + 2, 0)]);
    t.feed(b"\x1b[?1049l");
    assert_eq!(positions(&t), [(0, 11), (0, 17), (1, 0)]);
}

#[test]
fn copy_decompresses_each_block_once_even_without_a_cache() {
    let cfg = HistoryConfig {
        block_bytes: 512,
        keep_raw: 0,
        cache_blocks: 0,
        ..HistoryConfig::default()
    };
    let mut t = Terminal::new(12, 4, cfg);
    let lines: Vec<_> = (0..200)
        .map(|i| format!("行{i} e\u{301} 日本語の折り返し"))
        .collect();
    t.feed(lines.join("\r\n").as_bytes());
    let before = *t.history().stats();
    assert!(before.compressed_blocks > 1);
    let text = t.extract_text(TextPos { line: 0, cell: 2 }, TextPos { line: 199, cell: 5 });
    let expected = lines.join("\n");
    assert_eq!(text, &expected["行".len()..expected.rfind(" e").unwrap()]);
    assert_eq!(
        t.history().stats().unpacked - before.unpacked,
        before.compressed_blocks
    );
}

#[test]
fn text_scan_borrows_cached_blocks_without_reordering_or_growing_the_cache() {
    let mut t = Terminal::new(
        24,
        4,
        HistoryConfig {
            block_bytes: 512,
            cache_blocks: 2,
            ..Default::default()
        },
    );
    let lines: Vec<_> = (0..300)
        .map(|i| match i % 4 {
            0 => format!("{i} 色付きの行"),
            1 => String::new(),
            2 => format!("{i} e\u{301} 結合文字と全角の長い行"),
            _ => format!("{i} short"),
        })
        .collect();
    for line in &lines {
        t.feed(format!("\x1b[31m{line}\x1b[0m\r\n").as_bytes());
    }
    let start = TextPos { line: 0, cell: 0 };
    let end = t.cursor_position();
    let expected = lines.join("\n") + "\n";
    assert!(t.history().memory().packed_blocks > 3);
    assert!(t.history().memory().raw_blocks > 0);
    assert_eq!(t.extract_text(start, end), expected);
    assert_eq!(t.history().memory().cache, 0);
    assert!(t.extract_text_bounded(start, end, 32 * 1024, 200).is_none());
    assert_eq!(t.history().memory().cache, 0);

    let read = |t: &mut Terminal, id| {
        t.history_mut()
            .with_line(id, |line| assert_eq!(line.text, lines[id as usize]))
            .unwrap();
    };
    // スクロールで 70 行目、先頭の順に読んでおく。範囲の読み出しは逆順になる。
    read(&mut t, 70);
    read(&mut t, 0);
    let before = *t.history().stats();
    let memory = t.history().memory();
    assert_eq!(t.extract_text(start, end), expected);
    assert_eq!(t.history().stats().cache_hits - before.cache_hits, 2);
    assert_eq!(
        t.history().stats().unpacked - before.unpacked,
        memory.packed_blocks as u64 - 2
    );
    assert_eq!(t.history().memory().cache, memory.cache);

    // 140 行目を新たに読むと、先頭が残り、先に読んだ 70 行目が外れる。
    let loads = t.history().stats().unpacked;
    read(&mut t, 140);
    read(&mut t, 0);
    assert_eq!(t.history().stats().unpacked - loads, 1);
    read(&mut t, 70);
    assert_eq!(t.history().stats().unpacked - loads, 2);
}

/// 論理行の全体を取り出す。
fn whole_line(t: &mut Terminal, line: u64) -> String {
    t.extract_text(
        TextPos { line, cell: 0 },
        TextPos {
            line,
            cell: u32::MAX,
        },
    )
}

fn long_command() -> String {
    let mut s = String::from("curl -sS -H 'Accept: application/json'");
    let mut i = 0;
    while s.len() < 300 {
        s.push_str(&format!(
            " --data-urlencode 'field{i}=value with spaces {i}'"
        ));
        i += 1;
    }
    s
}

#[test]
fn alternate_ed3_preserves_wraps_and_in_flight_history_compression() {
    for mode in [47, 1047, 1049] {
        for chunk in [1, usize::MAX] {
            let mut t = Terminal::new(
                8,
                4,
                HistoryConfig {
                    block_bytes: 512,
                    keep_raw: 0,
                    max_pending: usize::MAX,
                    ..Default::default()
                },
            );
            t.feed("履歴\r\n".repeat(200).as_bytes());
            let text = "長い日本語の行を折り返しながら残す".repeat(3);
            t.feed(text.as_bytes());
            let job = t.history_mut().next_compress_job().unwrap();
            let positions: Vec<_> = t.row_starts().collect();
            assert!(positions[0].cell > 0);
            let before = t.history().stats().unpacked;
            let bytes = t.history().total_bytes();
            for part in format!("\x1b[?{mode}h\x1b[3J\x1b[?{mode}l")
                .as_bytes()
                .chunks(chunk)
            {
                t.feed(part);
            }
            assert_eq!(t.history().stats().unpacked, before);
            assert_eq!(t.history().total_bytes(), bytes);
            assert_eq!(t.row_starts().collect::<Vec<_>>(), positions);
            t.history_mut().install_compressed(job.run());
            assert_eq!(t.history().memory().packed_blocks, 1);
            assert_eq!(whole_line(&mut t, 0), "履歴");
            assert_eq!(whole_line(&mut t, 200), text);
        }
    }
}

#[test]
fn dec_special_graphics_copy_across_wraps_and_history_with_japanese_text() {
    let mut t = Terminal::new(4, 3, HistoryConfig::default());
    t.feed("\x1b(0lqqqk日\x1b(B本語".as_bytes());
    assert_eq!(t.row_text(0), "┌───");
    assert_eq!(t.row_text(1), "┐日");
    assert!(t.row_meta(1).has_wide_pad());
    assert_eq!(t.row_text(2), "本語");
    let expected = "┌───┐日本語";
    assert_eq!(whole_line(&mut t, 0), expected);
    t.feed(b"\r\n");
    assert_eq!(whole_line(&mut t, 0), expected);
    t.feed(b"\r\n\r\n");
    assert_eq!(t.history_mut().line_text(0).unwrap(), expected);
    t.resize(6, 3);
    assert_eq!(whole_line(&mut t, 0), expected);
}

#[test]
fn long_line_at_width_80_copies_as_a_single_line() {
    let long = long_command();
    assert!(long.len() > 240 && !long.contains('\n'));
    let mut t = Terminal::new(80, 24, HistoryConfig::default());
    t.feed(b"$ echo start\r\n");
    t.feed(long.as_bytes());
    t.feed(b"\r\n$ ");

    // 1. まだ全部が画面にある。2 行目から折り返しが始まり、最後の行以外に印が付く。
    let rows = long.len().div_ceil(80);
    for r in 1..rows {
        assert!(t.row_meta(r).is_wrapped(), "row {r}");
    }
    assert!(!t.row_meta(rows).is_wrapped());
    let pos = t.text_pos_of(1, 0);
    assert_eq!(pos, TextPos { line: 1, cell: 0 });
    assert_eq!(t.text_pos_of(3, 5), TextPos { line: 1, cell: 165 });
    let copied = whole_line(&mut t, pos.line);
    assert_eq!(copied, long);
    assert!(!copied.contains('\n'));

    // 2. 行の前半だけが履歴へ移った状態。履歴の「開いた行」と、画面の続きを合わせて取り出す。
    let (cursor_row, _) = t.cursor();
    for _ in 0..(24 - 1 - cursor_row) + 3 {
        t.feed(b"\r\n");
    }
    assert_eq!(t.history().open_line_id(), Some(1));
    assert_eq!(t.history().open_cells(), 160);
    assert_eq!(whole_line(&mut t, 1), long);

    // 3. 全部が履歴へ移った後。
    for _ in 0..10 {
        t.feed(b"\r\n");
    }
    assert_eq!(t.history().open_line_id(), None);
    assert!(t.history().next_id() > 1);
    assert_eq!(whole_line(&mut t, 1), long);

    // 4. 幅を変えた後。論理行の番号は変わらないので、同じ位置で取り出せる。
    for (cols, rows) in [(53, 24), (120, 30), (20, 10), (80, 24)] {
        t.resize(cols, rows);
        assert_eq!(whole_line(&mut t, 1), long, "cols={cols}");
    }
}

#[test]
fn resizing_while_the_line_is_on_screen_keeps_it_joined() {
    let long = long_command();
    let mut t = Terminal::new(80, 24, HistoryConfig::default());
    t.feed(b"$ echo start\r\n");
    t.feed(long.as_bytes());
    t.feed(b"\r\n$ ");
    for (cols, rows) in [(40, 24), (100, 24), (33, 40), (200, 10), (80, 24)] {
        t.resize(cols, rows);
        // 何行に折り返されても、番号 1 の論理行は同じ内容である。
        assert_eq!(whole_line(&mut t, 1), long, "cols={cols}");
        assert_eq!(whole_line(&mut t, 0), "$ echo start", "cols={cols}");
        assert_eq!(whole_line(&mut t, 2), "$ ", "cols={cols}");
        // 画面の行は、新しい幅で折り返し直されている。
        let (row, col) = t.cursor();
        assert_eq!(t.row_text(row), "$ ");
        assert_eq!(col, 2);
    }
}

#[test]
fn resizing_with_the_line_half_in_history_rejoins_it_at_a_row_boundary() {
    let long = long_command();
    for new_cols in [30usize, 47, 64, 100, 150, 300] {
        let mut t = Terminal::new(80, 3, HistoryConfig::default());
        t.feed(b"$ echo start\r\n");
        t.feed(long.as_bytes());
        // 画面は 3 行。長い行の先頭の 1 行は、もう履歴へ移っている。
        assert_eq!(t.history().open_line_id(), Some(1));
        assert_eq!(t.history().open_cells(), 80);
        let before = whole_line(&mut t, 1);
        assert_eq!(before, long);

        t.resize(new_cols, 3);
        assert_eq!(whole_line(&mut t, 1), long, "new_cols={new_cols}");
        // 履歴へ移したぶんは、新しい幅のちょうど何行ぶんかになっている。
        // 履歴の表示と画面の表示が、行の途中でずれない。
        if t.history().open_line_id().is_some() {
            assert_eq!(
                t.history().open_cells() as usize % new_cols,
                0,
                "new_cols={new_cols}"
            );
        }
        // 続けて出力しても、同じ論理行につながる。
        t.feed(b" && echo done");
        assert_eq!(whole_line(&mut t, 1), format!("{long} && echo done"));
        t.feed(b"\r\nnext\r\n");
        assert_eq!(whole_line(&mut t, 2), "next");
        t.resize(80, 3);
        assert_eq!(whole_line(&mut t, 1), format!("{long} && echo done"));
    }
}

#[test]
fn partial_ranges_and_multiple_lines() {
    let long = long_command();
    let mut t = Terminal::new(80, 24, HistoryConfig::default());
    t.feed(b"first\r\n");
    t.feed(long.as_bytes());
    t.feed(b"\r\nlast line\r\n");

    let check = |t: &mut Terminal| {
        // 折り返しをまたぐ範囲。
        let part = t.extract_text(
            TextPos { line: 1, cell: 70 },
            TextPos { line: 1, cell: 170 },
        );
        assert_eq!(part, &long[70..170]);
        // 論理行の境目にだけ、改行が入る。
        let all = t.extract_text(TextPos { line: 0, cell: 0 }, TextPos { line: 3, cell: 0 });
        assert_eq!(all, format!("first\n{long}\nlast line\n"));
        let mid = t.extract_text(TextPos { line: 0, cell: 2 }, TextPos { line: 2, cell: 4 });
        assert_eq!(mid, format!("rst\n{long}\nlast"));
    };
    check(&mut t);
    for _ in 0..40 {
        t.feed(b"\r\n");
    }
    check(&mut t);
    t.resize(47, 24);
    check(&mut t);
}

#[test]
fn japanese_line_with_wide_characters_at_the_edge_copies_without_gaps() {
    // 幅 80 に、半角 1 文字 + 全角の並び。全角文字が右端に入り切らず、行ごとに 1 セル空く。
    let long = format!("x{}", "日本語の長い行を折り返して表示する。".repeat(12));
    let mut t = Terminal::new(80, 24, HistoryConfig::default());
    t.feed(b"prompt\r\n");
    t.feed(long.as_bytes());
    t.feed(b"\r\n");
    assert!(t.row_meta(1).has_wide_pad());

    let check = |t: &mut Terminal| {
        let copied = whole_line(t, 1);
        assert_eq!(copied, long);
        assert!(!copied.contains(' ') && !copied.contains('\n'));
    };
    check(&mut t);
    // 画面にある間に幅を変える。空けた 1 セルは、折り返し直すと別の位置に移る。
    t.resize(41, 24);
    check(&mut t);
    t.resize(80, 24);
    check(&mut t);
    assert!(t.row_meta(1).has_wide_pad());
    for _ in 0..22 {
        t.feed(b"\r\n");
    }
    assert_eq!(t.history().open_line_id(), Some(1));
    check(&mut t); // 途中まで履歴
    for _ in 0..10 {
        t.feed(b"\r\n");
    }
    check(&mut t); // 全部が履歴
    t.resize(41, 24);
    check(&mut t);
    t.resize(80, 24);
    check(&mut t);
}

#[test]
fn hard_newlines_are_kept_and_trailing_spaces_follow_the_cells() {
    let mut t = Terminal::new(20, 6, HistoryConfig::default());
    t.feed(b"abc  \r\ndef\x1b[5C\r\nghi");
    let all = t.extract_text(
        TextPos { line: 0, cell: 0 },
        TextPos {
            line: 2,
            cell: u32::MAX,
        },
    );
    // アプリが書いた行末の空白は残り、何も書かれていないセルは残らない。
    assert_eq!(all, "abc  \ndef\nghi");
}

#[test]
fn positions_stay_valid_for_random_content() {
    // 乱数で作った行について、画面にある間に取り出した文字列と、
    // 履歴へ移った後、幅を変えた後に取り出した文字列が一致する。
    let mut rng = Rng::new(0x3096);
    for round in 0..30 {
        let cols = rng.range(20, 120);
        let mut t = Terminal::new(cols, 20, HistoryConfig::default());
        let mut expected = Vec::new();
        for _ in 0..8 {
            let chars = rng.below(cols * 3);
            let text = common::random_text(&mut rng, chars, [100, 40][round % 2], round % 3 == 0);
            t.feed(text.as_bytes());
            t.feed(b"\r\n");
            expected.push(text);
        }
        let check = |t: &mut Terminal, when: &str| {
            for (i, want) in expected.iter().enumerate() {
                assert_eq!(
                    &whole_line(t, i as u64),
                    want,
                    "round={round} line={i} {when}"
                );
            }
        };
        check(&mut t, "画面");
        t.resize(rng.range(10, 150), 20);
        check(&mut t, "幅を変えた後");
        for _ in 0..rng.range(1, 60) {
            t.feed(b"\r\n");
        }
        check(&mut t, "スクロールの後");
        t.resize(rng.range(10, 150), rng.range(5, 30));
        check(&mut t, "もう一度幅を変えた後");
    }
}

#[test]
fn resizing_does_not_touch_closed_history() {
    // 幅を変えても、閉じた論理行のデータは 1 バイトも変わらない。
    // 履歴の最後の行が閉じている（続きが画面に残っていない）状態で確かめる。
    let mut t = Terminal::new(
        80,
        24,
        HistoryConfig {
            block_bytes: 4096,
            ..HistoryConfig::default()
        },
    );
    let mut rng = Rng::new(0x5151);
    for _ in 0..3000 {
        let chars = rng.below(300);
        t.feed(common::random_text(&mut rng, chars, 60, false).as_bytes());
        t.feed(b"\r\n");
    }
    // 画面を空行で埋めて、開いた行が無い状態にする。
    for _ in 0..24 {
        t.feed(b"\r\n");
    }
    assert_eq!(t.history().open_line_id(), None);
    let lines = t.history().line_count();
    let before = t.history().debug_checksum();
    for (cols, rows) in [(40, 24), (200, 24), (120, 30), (2, 24), (80, 24)] {
        t.resize(cols, rows);
        // 画面は空行だけなので、履歴へ送る行が無い。履歴は 1 バイトも変わらない。
        assert_eq!(t.history().line_count(), lines, "cols={cols} rows={rows}");
        assert_eq!(
            t.history().debug_checksum(),
            before,
            "cols={cols} rows={rows}"
        );
    }
    assert!(t.history().stats().compressed_blocks > 0);
}

/// 画面と履歴のすべてを取り出す。最後の改行と空の行は含めない。
fn everything(t: &mut Terminal) -> String {
    let first = t.history().first_id();
    let start = TextPos {
        line: first,
        cell: 0,
    };
    let end = t.text_pos_of(t.rows() - 1, t.cols());
    t.extract_text(start, end).trim_end().to_owned()
}

#[test]
fn a_prompt_after_output_without_a_newline_is_a_line_of_its_own() {
    // zsh は、`%` の後ろを空白で埋めて次の行へ移る。
    let prompt = |t: &mut Terminal| {
        let blanks = " ".repeat(t.cols() - 1);
        t.feed(format!("\x1b[7m%\x1b[m{blanks}\r \r").as_bytes());
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07\r\x1b[J$ \x1b]133;B\x07\x1b[K");
    };
    for output in [
        "hello",
        "abcdefghijklmnopqrstuvwxyz",
        "日本語の出力は折り返して続く",
    ] {
        // 出力が履歴へ流れた後も、画面に残っているときと同じになる。
        for rows in [8, 2] {
            let mut t = Terminal::new(20, rows, HistoryConfig::default());
            prompt(&mut t);
            t.feed(format!("run\r\r\n\x1b]133;C\x07{output}").as_bytes());
            prompt(&mut t);
            t.feed(b"ls");
            let text = everything(&mut t);
            let lines: Vec<_> = text.split('\n').map(str::trim_end).collect();
            assert_eq!(lines, ["$ run", &format!("{output}%"), "$ ls"]);
            for cols in [50, 12, 33] {
                t.resize(cols, rows);
                assert_eq!(everything(&mut t), text);
                // zsh は、幅が変わると、プロンプトの行頭から下を消して描き直す。
                t.feed(b"\r\x1b[J$ \x1b]133;B\x07\x1b[Kls\x1b[K");
                assert_eq!(everything(&mut t), text);
            }
        }
    }
}

#[test]
fn a_prompt_drawn_over_unfinished_output_is_a_line_of_its_own() {
    // zsh で PROMPT_SP を無効にすると、出力の最後の行を消して、そこにプロンプトを描く。
    for rows in [8, 2] {
        let mut t = Terminal::new(20, rows, HistoryConfig::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07abcdefghijklmnopqrstuvwxyz");
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07\r\x1b[J$ \x1b]133;B\x07\x1b[Kls");
        assert_eq!(everything(&mut t), "$ run\nabcdefghijklmnopqrst\n$ ls");
        t.resize(50, rows);
        assert_eq!(t.row_text(t.cursor().0), "$ ls");
        // コマンドの記録も、描いた行から始まる。
        t.feed(b"\r\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
        let b = t.commands().back().unwrap().clone();
        assert_eq!(t.extract_text(b.prompt, b.output), "$ ls\n");
        let b = t.commands().front().unwrap().clone();
        let output = t.extract_text(b.output, b.end.unwrap());
        assert_eq!(output.trim_end(), "abcdefghijklmnopqrst");
    }
}

#[test]
fn clearing_the_screen_ends_the_line_that_continues_from_the_history() {
    let long = "abcdefghijklmnopqrstuvwxyz0123456789";
    for clear in ["\x1b[H\x1b[2J", "\x1b[2J\x1b[H", "\x1b[H\x1b[J"] {
        let mut t = Terminal::new(20, 3, HistoryConfig::default());
        t.feed(format!("{long}\r\n1\r\n2").as_bytes());
        assert_eq!(t.text_pos_of(0, 0), TextPos { line: 0, cell: 20 });
        t.feed(format!("{clear}$ ls").as_bytes());
        assert_eq!(
            everything(&mut t),
            "abcdefghijklmnopqrst\n$ ls",
            "{clear:?}"
        );
        t.resize(50, 3);
        assert_eq!(t.row_text(t.cursor().0), "$ ls", "{clear:?}");
    }
    // 画面の一部だけを消したときと、代替画面を消したときは、つながったままにする。
    for keep in [
        "\x1b[2;1H\x1b[J",
        "\x1b[1;2H\x1b[J",
        "\x1b[?1049h\x1b[H\x1b[2J\x1b[?1049l",
    ] {
        let mut t = Terminal::new(20, 3, HistoryConfig::default());
        t.feed(format!("{long}\r\n1\r\n2{keep}").as_bytes());
        assert_eq!(
            t.text_pos_of(0, 0),
            TextPos { line: 0, cell: 20 },
            "{keep:?}"
        );
    }
}

#[test]
fn the_alternate_screen_is_not_joined_to_the_open_line_of_the_history() {
    // 主画面で、折り返した行の前半が履歴へ移り、後半が画面の先頭に残っている。
    let mut t = Terminal::new(10, 3, HistoryConfig::default());
    t.feed(b"0123456789WRAP\r\nb\r\nc");
    assert_eq!(t.history().open_line_id(), Some(0));
    assert_eq!(t.history().open_cells(), 10);
    assert_eq!(t.first_screen_line_id(), 0);
    assert_eq!(t.text_pos_of(0, 2), TextPos { line: 0, cell: 12 });
    assert_eq!(whole_line(&mut t, 0), "0123456789WRAP");
    let history_before = t.history().debug_checksum();

    // 代替画面へ入って、先頭の 2 行に書く。
    t.feed(b"\x1b[?1049h\x1b[Halt\r\nsecond");
    assert!(t.alternate_screen());
    // 代替画面の行は、履歴の最後の行の、次の番号から数える。履歴の開いた行とは、つながらない。
    assert_eq!(t.history().next_id(), 1);
    assert_eq!(t.first_screen_line_id(), 1);
    assert_eq!(t.line_id_of_row(0), 1);
    assert_eq!(t.line_id_of_row(1), 2);
    assert_eq!(t.end_line_id(), 4);
    // 行の中の位置に、履歴へ移ったセルの数（10）が足されない。
    assert_eq!(t.text_pos_of(0, 2), TextPos { line: 1, cell: 2 });
    assert_eq!(t.text_pos_of(1, 3), TextPos { line: 2, cell: 3 });
    assert_eq!(t.logical_line_text(1).as_deref(), Some("alt"));
    assert_eq!(t.logical_line_text(2).as_deref(), Some("second"));
    // 履歴の行は、履歴へ移ったぶんだけを返す。主画面の続き（WRAP）も、代替画面の行も、混ざらない。
    assert_eq!(t.logical_line_text(0).as_deref(), Some("0123456789"));
    assert_eq!(whole_line(&mut t, 0), "0123456789");
    assert_eq!(whole_line(&mut t, 1), "alt");
    // 範囲の取り出しでも、履歴の行と代替画面の行の間には、改行が入る。
    let all = t.extract_text(TextPos { line: 0, cell: 0 }, TextPos { line: 2, cell: 6 });
    assert_eq!(all, "0123456789\nalt\nsecond");
    let (from, to) = (t.text_pos_of(0, 0), t.text_pos_of(0, 3));
    assert_eq!(t.extract_text(from, to), "alt");

    // 代替画面で折り返した行は、代替画面の中でだけつながる。
    t.feed(b"\x1b[2J\x1b[Habcdefghijklmn");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.line_id_of_row(0), 1);
    assert_eq!(t.line_id_of_row(1), 1);
    assert_eq!(t.text_pos_of(1, 2), TextPos { line: 1, cell: 12 });
    assert_eq!(whole_line(&mut t, 1), "abcdefghijklmn");

    // 主画面の履歴は、そのままである。
    assert_eq!(t.history().open_line_id(), Some(0));
    assert_eq!(t.history().open_cells(), 10);
    assert_eq!(t.history().debug_checksum(), history_before);

    // 主画面へ戻ると、元どおりに、履歴の行と画面の先頭の行がつながる。
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.first_screen_line_id(), 0);
    assert_eq!(t.text_pos_of(0, 2), TextPos { line: 0, cell: 12 });
    assert_eq!(whole_line(&mut t, 0), "0123456789WRAP");
    assert_eq!(whole_line(&mut t, 1), "b");
    assert_eq!(t.history().debug_checksum(), history_before);
}

#[test]
fn a_split_line_does_not_continue_into_the_alternate_screen() {
    // 長すぎて区切った行の、区切りより後ろの全部が、主画面にある状態を作る。履歴の最後の行と、
    // 画面の先頭の行は、番号は別でも、同じ行の続きである。
    let mut t = Terminal::new(100, 2, HistoryConfig::default());
    let long = "x".repeat(hayatty_vt::history::MAX_LINE_CELLS as usize + 250);
    t.feed(long.as_bytes());
    t.resize(100, 4);
    assert_eq!(t.history().open_line_id(), None);
    assert!(t.history().next_line_continues());
    let first = t.first_screen_line_id();
    assert_eq!(first, t.history().next_id());
    let both = |t: &mut Terminal| {
        t.extract_text(
            TextPos {
                line: first - 1,
                cell: 0,
            },
            TextPos {
                line: first,
                cell: u32::MAX,
            },
        )
    };
    // 主画面では、2 つの行の間に改行が入らない。
    assert_eq!(both(&mut t), long);

    // 代替画面へ入る。代替画面の先頭の行は、同じ番号になるが、履歴の行の続きではない。
    t.feed(b"\x1b[?1049h\x1b[Halt");
    assert_eq!(t.first_screen_line_id(), first);
    assert_eq!(whole_line(&mut t, first), "alt");
    let text = both(&mut t);
    assert!(text.ends_with("x\nalt"), "{:?}", &text[text.len() - 8..]);
    assert_eq!(text.len(), long.len() - 334 + "\nalt".len());

    // 主画面へ戻ると、また続きになる。
    t.feed(b"\x1b[?1049l");
    assert_eq!(both(&mut t), long);
}

#[test]
fn bounded_copy_obeys_both_limits_at_wrapped_selection_boundaries() {
    let mut t = Terminal::new(8, 5, HistoryConfig::default());
    let data = "ab日本語cde\u{301}fghijklmnopqrstuvwxyz".repeat(3);
    t.feed(format!("{data}\r\n\r\n東京\r\nx").as_bytes());
    assert_eq!(t.first_screen_line_id(), 0);
    let first = TextPos { line: 0, cell: 0 };
    let last = TextPos { line: 3, cell: 1 };
    let expected = format!("{data}\n\n東京\nx");
    assert_eq!(t.extract_text(first, last), expected);
    assert_eq!(
        t.extract_text_bounded(first, last, expected.len(), 4),
        Some(expected)
    );
    for start in [
        first,
        TextPos { line: 0, cell: 3 },
        TextPos { line: 1, cell: 0 },
    ] {
        for end in [
            TextPos { line: 0, cell: 5 },
            TextPos {
                line: 0,
                cell: u32::MAX,
            },
            TextPos { line: 1, cell: 0 },
            TextPos { line: 2, cell: 0 },
            TextPos { line: 2, cell: 2 },
            TextPos { line: 3, cell: 0 },
            last,
        ] {
            if end.line < start.line {
                continue;
            }
            let full = t.extract_text(start, end);
            let bytes = full.len();
            let lines = full.lines().count();
            assert_eq!(
                t.extract_text_bounded(start, end, bytes, lines).as_ref(),
                Some(&full)
            );
            if bytes > 0 {
                assert!(
                    t.extract_text_bounded(start, end, bytes - 1, lines)
                        .is_none()
                );
                assert!(
                    t.extract_text_bounded(start, end, bytes, lines - 1)
                        .is_none()
                );
            }
        }
    }
}

#[test]
fn large_rejected_copy_skips_later_compressed_blocks() {
    let cfg = HistoryConfig {
        block_bytes: 512,
        keep_raw: 0,
        cache_blocks: 0,
        ..Default::default()
    };
    let mut t = Terminal::new(20, 4, cfg);
    t.feed("0123456789abcdef\r\n".repeat(2000).as_bytes());
    let start = TextPos { line: 0, cell: 0 };
    let end = t.cursor_position();
    let before = *t.history().stats();
    assert!(before.compressed_blocks > 1);
    assert!(t.extract_text_bounded(start, end, 32 * 1024, 200).is_none());
    assert!(t.history().stats().unpacked - before.unpacked < before.compressed_blocks);
    let before = t.history().stats().unpacked;
    assert!(t.extract_text_bounded(start, end, 10, 2000).is_none());
    assert_eq!(t.history().stats().unpacked - before, 1);
    let line200 = TextPos { line: 200, cell: 0 };
    assert_eq!(
        t.extract_text_bounded(start, line200, 3400, 200).unwrap(),
        "0123456789abcdef\n".repeat(200)
    );
    assert!(
        t.extract_text_bounded(start, TextPos { line: 200, cell: 1 }, 3401, 200)
            .is_none()
    );
    assert_eq!(t.extract_text(start, end).len(), 34000);
}
