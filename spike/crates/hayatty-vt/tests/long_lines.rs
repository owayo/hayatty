//! 1 行が 16,384 セルを超える出力。
//!
//! 長すぎる論理行を区切る所は、画面で折り返すときに決まる。履歴へ移っても、大きさを変えても動かない。
//! 記録したコマンドや選択の範囲は、番号のまま持っていれば、いつでも同じ文字を指す。

mod common;

use common::Rng;
use hayatty_vt::{HistoryConfig, Terminal, TextPos, history::MAX_LINE_CELLS};

const LIMIT: usize = MAX_LINE_CELLS as usize;

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

/// どこを切り出しても見分けられる、改行の無い文字列。
fn text(len: usize) -> String {
    let words = (0..).flat_map(|n: u32| format!("{n:x}.").into_bytes());
    words.take(len).map(char::from).collect()
}

/// シェル連携の印が付いたコマンド。
fn run(command: &str, output: &str) -> String {
    format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07")
}

/// コマンドごとの、打った文字と出力。
fn copied(t: &mut Terminal) -> Vec<(String, String)> {
    let blocks: Vec<_> = t
        .commands()
        .iter()
        .map(|b| (b.input, b.output, b.end.unwrap()))
        .collect();
    let read = |(input, output, end)| {
        let command = t.extract_text(input, output);
        (command, t.extract_text(output, end))
    };
    blocks.into_iter().map(read).collect()
}

/// 画面の全部の行を、いまの文字のまま左上から書き直す。折り返した行の後には、改行を送らない。
fn repaint(t: &mut Terminal) {
    let rows: Vec<_> = (0..t.rows()).map(|row| t.row_text(row)).collect();
    let mut bytes = String::from("\x1b7\x1b[H");
    for (row, text) in rows.iter().enumerate() {
        bytes += text;
        if !t.row_meta(row).is_wrapped() {
            bytes += "\x1b[K";
            if row + 1 < rows.len() {
                bytes += "\r\n";
            }
        }
    }
    t.feed((bytes + "\x1b8").as_bytes());
    let after: Vec<_> = (0..t.rows()).map(|row| t.row_text(row)).collect();
    assert_eq!(after, rows);
}

/// 画面の行の番号の数え方が、互いに食い違っていない。
fn check_numbers(t: &mut Terminal, context: &str) {
    let starts: Vec<_> = t.row_starts().collect();
    for (row, start) in starts.iter().enumerate() {
        assert_eq!(start.line, t.line_id_of_row(row), "{context}, row {row}");
        // 画面の行がつながって超えることはあっても、いちばん大きい画面の 1 枚分までである。
        assert!(start.cell < 4 * MAX_LINE_CELLS, "{context}, row {row}");
        let continued = t.line_continues_previous(start.line);
        if row == 0 {
            continue;
        }
        let above = t.row_meta(row - 1);
        assert_eq!(above.joins_next(), start.cell != 0, "{context}, row {row}");
        if start.cell == 0 {
            assert_eq!(above.is_split(), continued, "{context}, row {row}");
        }
    }
    // 履歴の側で、改めて区切ることはない。
    assert_eq!(t.history().row_paths().forced_splits, 0, "{context}");
}

#[test]
fn copies_stay_the_same_while_a_long_line_scrolls_away() {
    for newline in ["\r\n", ""] {
        let mut t = term(80, 24);
        let long = text(17_000);
        t.feed(run("long", &format!("{long}{newline}")).as_bytes());
        t.feed(run("echo next", "next\r\n").as_bytes());
        let end = newline.trim_start_matches('\r');
        let expected = [
            ("long\n".to_owned(), format!("{long}{end}")),
            ("echo next\n".to_owned(), "next\n".to_owned()),
        ];
        for line in 0..300 {
            check_numbers(&mut t, &format!("{line}"));
            assert_eq!(copied(&mut t), expected, "{line}");
            t.feed(b"more\r\n");
        }
    }
}

#[test]
fn lines_around_the_limit_keep_their_ranges_on_every_screen() {
    for (cols, rows) in [(80, 24), (120, 40), (175, 44), (200, 60), (7, 5), (1000, 3)] {
        for len in [
            LIMIT - cols - 1,
            LIMIT - cols,
            LIMIT - cols + 1,
            LIMIT - 1,
            LIMIT,
            LIMIT + 1,
            LIMIT + cols,
            3 * LIMIT + 5,
        ] {
            let mut t = term(cols, rows);
            let long = text(len);
            t.feed(run("long", &format!("{long}\r\n")).as_bytes());
            t.feed(run("echo next", "next\r\n").as_bytes());
            let expected = [
                ("long\n".to_owned(), format!("{long}\n")),
                ("echo next\n".to_owned(), "next\n".to_owned()),
            ];
            let context = format!("{cols}x{rows}, {len}");
            for _ in 0..rows + 3 {
                check_numbers(&mut t, &context);
                assert_eq!(copied(&mut t), expected, "{context}");
                t.feed(b"\r\n");
            }
        }
    }
}

#[test]
fn wide_characters_and_padding_never_move_a_split() {
    // 奇数の幅では、全角文字が右端に入り切らない。
    for cols in [80, 81, 7] {
        for part in ["日本語", "a漢", "か\u{3099}x"] {
            let mut t = term(cols, 10);
            let long = part.repeat(LIMIT / 2);
            t.feed(run("long", &format!("{long}\r\n")).as_bytes());
            t.feed(run("echo next", "next\r\n").as_bytes());
            let before = copied(&mut t);
            assert_eq!(before[0].1, format!("{long}\n"), "{cols}, {part}");
            for _ in 0..13 {
                t.feed(b"\r\n");
                check_numbers(&mut t, part);
                assert_eq!(copied(&mut t), before, "{cols}, {part}");
            }
        }
    }
}

#[test]
fn resizing_never_moves_a_split_or_adds_blanks() {
    for newline in ["\r\n", ""] {
        let long = text(LIMIT + 700);
        let mut t = term(80, 24);
        t.feed(run("long", &format!("{long}{newline}")).as_bytes());
        t.feed(run("echo next", "next\r\n").as_bytes());
        let before = copied(&mut t);
        assert_eq!(before[0].1.trim_end(), long);
        let sizes = [
            (100, 24),
            (47, 24),
            (47, 1),
            (128, 40),
            (128, 3),
            (300, 60),
            (9, 9),
            (80, 24),
        ];
        for (cols, rows) in sizes {
            t.resize(cols, rows);
            let context = format!("{cols}x{rows}");
            check_numbers(&mut t, &context);
            assert_eq!(copied(&mut t), before, "{context}");
        }
        for _ in 0..30 {
            t.feed(b"\r\n");
            assert_eq!(copied(&mut t), before);
        }
        // 履歴へ移った後も、大きさを変えられる。
        t.resize(100, 50);
        assert_eq!(copied(&mut t), before);
    }
}

#[test]
fn text_added_after_a_resize_keeps_the_numbers() {
    // 128 桁でちょうど上限まで書き、幅を変えてから書き足す。最後の行は途中で終わっている。
    for cols in [100, 200, 61] {
        for added in [1, 15, 16, 500, LIMIT] {
            let mut t = term(128, 10);
            let long = text(LIMIT + added);
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07long\r\n\x1b]133;C\x07");
            t.feed(&long.as_bytes()[..LIMIT]);
            t.resize(cols, 10);
            t.feed(&long.as_bytes()[LIMIT..]);
            t.feed(b"\x1b]133;D;0\x07\r\n");
            t.feed(run("echo next", "next\r\n").as_bytes());
            let before = copied(&mut t);
            assert_eq!(before[0].1, long, "{cols}, {added}");
            for _ in 0..14 {
                t.feed(b"\r\n");
                check_numbers(&mut t, &format!("{cols}, {added}"));
                assert_eq!(copied(&mut t), before, "{cols}, {added}");
            }
        }
    }
}

#[test]
fn joining_long_lines_does_not_leave_a_split_for_the_history() {
    // 上限の近くまで書いた行を、その下にある、3 行に折り返した行とつなげる。合わせると上限を超える。
    let (cols, rows) = (80, 24);
    let mut t = term(cols, rows);
    let (first, second) = (text(LIMIT - 2 * cols), text(3 * cols - 5));
    t.feed(format!("{first}\r\n{second}").as_bytes());
    let row = t.cursor().0 - 3;
    let below = t.line_id_of_row(row + 1);
    t.feed(format!("\x1b7\x1b[{};{cols}Hab\x1b8\r\n", row + 1).as_bytes());
    assert_eq!(t.line_id_of_row(row + 1), below - 1);
    t.feed(run("echo next", "next\r\n").as_bytes());
    let before = copied(&mut t);
    let start = TextPos { line: 0, cell: 0 };
    let prompt = t.commands()[0].prompt;
    let above = t.extract_text(start, prompt);
    let gap = " ".repeat(cols - 1 - first.len() % cols);
    assert_eq!(above, format!("{first}{gap}ab{}\n", &second[1..]));
    assert!(above.len() > LIMIT);
    for _ in 0..rows + 3 {
        check_numbers(&mut t, "joined");
        assert_eq!(copied(&mut t), before);
        assert_eq!(t.extract_text(start, prompt), above);
        t.feed(b"\r\n");
    }
}

#[test]
fn a_whole_screen_of_joined_lines_does_not_leave_a_split_for_the_history() {
    // 1 画面が 16,384 セルの 2 倍を超える。長い行を、下から順に 1 つにつなげる。
    let (cols, rows) = (400, 120);
    let mut t = term(cols, rows);
    let line = "x".repeat(cols * 20) + "\r\n";
    t.feed(line.repeat(5).as_bytes());
    for row in [80, 60, 40, 20] {
        t.feed(format!("\x1b[{row};{cols}Hyy").as_bytes());
    }
    t.feed(b"\x1b[101;1H");
    t.feed(run("echo next", "next\r\n").as_bytes());
    let before = copied(&mut t);
    for _ in 0..rows {
        t.feed(b"\x1b[120;1H\n");
        check_numbers(&mut t, "joined");
        assert_eq!(copied(&mut t), before);
    }
}

#[test]
fn a_repaint_keeps_the_splits() {
    // 80 桁の全角の行は右端まで埋まり、81 桁では 1 セルずつ空く。空いたセルは、履歴では数えない。
    for (cols, long) in [(80, text(16_600)), (81, "日".repeat(LIMIT / 2 - 40))] {
        // 全画面のアプリの中で流れた行数は、主画面の数え方に影響しない。
        for scrolled in 0..30 {
            let mut t = term(cols, 24);
            t.feed(run("long", &format!("{long}\r\n")).as_bytes());
            t.feed(run("echo next", "next\r\n").as_bytes());
            t.feed(format!("$ {}\r\n", "z".repeat(100)).as_bytes());
            let app = format!("\x1b[?1049h\x1b[24;1H{}\x1b[?1049l", "\n".repeat(scrolled));
            t.feed(app.as_bytes());
            let before = copied(&mut t);
            assert_eq!(before[1], ("echo next\n".into(), "next\n".into()));
            repaint(&mut t);
            let context = format!("{cols} columns, {scrolled} rows");
            check_numbers(&mut t, &context);
            assert_eq!(copied(&mut t), before, "{context}");
        }
    }
}

#[test]
fn a_command_after_a_long_output_is_not_split() {
    // zsh は、改行で終わらない出力の後ろを空白で埋めて次の行へ移り、そこにプロンプトを出す。
    let mut t = term(80, 24);
    let filler = format!("%{}\r \r", " ".repeat(79));
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07long\r\n\x1b]133;C\x07");
    t.feed((text(16_200) + &filler).as_bytes());
    t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07\r\x1b[J$ \x1b]133;B\x07");
    let command = format!("echo {}", "y".repeat(95));
    t.feed(command.as_bytes());
    let line = t.cursor_position().line;
    let shown = t.logical_line_text(line).unwrap();
    assert_eq!(shown, format!("$ {command}"));
}

#[test]
fn counting_starts_anew_on_every_line() {
    // 折り返した短い行を書いてから上へ戻り、長い行の続きを書く。それを繰り返す。
    let mut t = term(80, 24);
    t.feed(text(16_000).as_bytes());
    for len in [16_000, 2_000] {
        t.feed(format!("\r\n{}", "b".repeat(81)).as_bytes());
        t.feed(b"\x1b[?1049h\x1b[?1049l\x1b[2A\x1b[80G");
        t.feed(text(len).as_bytes());
    }
    t.feed(b"\r\n\x1b[J");
    t.feed(run("echo next", "next\r\n").as_bytes());
    let before = copied(&mut t);
    for _ in 0..27 {
        t.feed(b"\r\n");
        check_numbers(&mut t, "again");
        assert_eq!(copied(&mut t), before);
    }
}

#[test]
fn reverse_wrap_stops_at_the_last_cell_before_a_split() {
    let mut t = term(80, 24);
    t.feed(text(LIMIT + 10).as_bytes());
    let before = t.cursor_position();
    t.resize(100, 24);
    assert_eq!(t.cursor_position(), before);
    // 区切りは、100 桁では行の途中にある。
    let (row, col) = t.cursor();
    let split = t.row_meta(row - 1);
    assert!(split.is_split() && !split.is_wrapped());
    t.feed(b"\x1b[?45h");
    t.feed(&vec![8; col + 1]);
    assert_eq!(t.cursor(), (row - 1, usize::from(split.hw) - 1));
}

/// 履歴の最後が区切った行の前半で、画面の先頭から後半が始まる端末。
fn split_at_the_top() -> (Terminal, u64) {
    let mut t = term(80, 5);
    t.feed(text(LIMIT + 200).as_bytes());
    for _ in 0..5 {
        if !t.history().next_line_continues() {
            t.feed(b"\n");
        }
    }
    assert!(t.history().next_line_continues());
    let first = t.first_screen_line_id();
    assert!(t.line_continues_previous(first));
    (t, first)
}

#[test]
fn a_new_first_row_does_not_continue_the_history() {
    for (name, bytes) in [
        ("erase the screen", "\x1b[2J"),
        ("erase below", "\x1b[H\x1b[J"),
        ("insert a line", "\x1b[H\x1b[L"),
        ("scroll down", "\x1b[T"),
        ("a prompt", "\x1b[H\x1b]133;A\x07"),
        ("an output", "\x1b[H\x1b]133;C\x07"),
    ] {
        let (mut t, first) = split_at_the_top();
        t.feed(bytes.as_bytes());
        assert!(!t.line_continues_previous(first), "{name}");
        t.feed(b"\x1b[Hnew\x1b[K");
        let from = TextPos {
            line: first - 1,
            cell: 0,
        };
        let to = TextPos {
            line: first,
            cell: 3,
        };
        assert!(t.extract_text(from, to).ends_with("\nnew"), "{name}");
    }
    // 先頭の行を書き直しただけなら、続きのままになる。
    let (mut t, first) = split_at_the_top();
    t.feed(b"\x1b[H\x1b[2Kx");
    assert!(t.line_continues_previous(first));
}

#[test]
fn editing_the_split_row_cuts_the_line_only_where_a_wrap_would_be_cut() {
    for (name, edit, cut) in [
        ("erase to the end", "\x1b[5G\x1b[K", true),
        ("erase the row", "\x1b[2K", true),
        ("erase a few cells", "\x1b[5G\x1b[3X", false),
        ("delete a character", "\x1b[5G\x1b[P", true),
        ("insert a character", "\x1b[5G\x1b[@", true),
        ("overwrite the last cell", "\x1b[80Gz", true),
        ("overwrite the first cell", "\rz", false),
    ] {
        // 幅を変えて、行の途中に区切りが来た場合も調べる。
        for cols in [80, 100] {
            let mut t = term(80, 24);
            t.feed(text(LIMIT + 200).as_bytes());
            t.resize(cols, 24);
            let row = (0..24).find(|&r| t.row_meta(r).is_split()).unwrap();
            let line = t.line_id_of_row(row);
            t.feed(format!("\x1b[{}H{edit}", row + 1).as_bytes());
            // 100 桁では 20 セル目で区切ってあり、80 桁目は右端ではない。
            let cut = cut && (cols == 80 || name != "overwrite the last cell");
            assert_eq!(t.row_meta(row).is_split(), !cut, "{name}, {cols}");
            assert_eq!(t.line_continues_previous(line + 1), !cut, "{name}, {cols}");
            assert_eq!(t.line_id_of_row(row + 1), line + 1, "{name}, {cols}");
            check_numbers(&mut t, name);
        }
    }
}

#[test]
fn the_notice_after_a_shell_that_ended_at_a_split_is_a_line_of_its_own() {
    // 区切りの直後の、まだ何も書いていない行で終わる。
    let (cols, len) = (80, LIMIT / 80 * 80);
    let mut t = term(cols, 6);
    t.feed(run("true", "").as_bytes());
    t.feed(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07long\r\n\x1b]133;C\x07");
    t.feed(text(len).as_bytes());
    t.feed(b"y\x1b[2K");
    assert!(t.line_continues_previous(t.cursor_position().line));
    assert_eq!(t.cursor_position().cell, 1);
    t.feed(b"\r");
    t.finish_shell(Some(1), "ended", hayatty_vt::Color::rgb(1, 2, 3));
    let block = t.commands().back().unwrap().clone();
    let output = t.extract_text(block.output, block.end.unwrap());
    assert!(!output.contains("ended"));
    let notice = t.cursor_position();
    assert_eq!(notice.cell, 5);
    assert!(!t.line_continues_previous(notice.line));
}

#[test]
fn the_alternate_screen_never_splits() {
    let mut t = term(80, 300);
    t.feed(b"\x1b[?1049h");
    t.feed(text(LIMIT + 5000).as_bytes());
    assert!((0..300).all(|row| !t.row_meta(row).is_split()));
    assert_eq!(t.line_id_of_row(250), t.line_id_of_row(0));
}

#[test]
fn a_split_does_not_depend_on_how_the_output_arrives() {
    let long = format!("{}\r\n{}", text(LIMIT + 300), "漢字".repeat(LIMIT / 3));
    let mut whole = term(80, 24);
    whole.feed(long.as_bytes());
    let expected = whole.debug_dump();
    for part in [1, 7, 4096] {
        let mut t = term(80, 24);
        for bytes in long.as_bytes().chunks(part) {
            t.feed(bytes);
        }
        assert_eq!(t.debug_dump(), expected, "{part}");
    }
}

#[test]
fn ranges_survive_any_mix_of_output_and_sizes() {
    for seed in 0..25 {
        let mut rng = Rng::new(seed);
        let mut t = term(80, 24);
        // 覚えた範囲と、そのときの文字。
        let mut ranges: Vec<(TextPos, TextPos, String)> = Vec::new();
        for step in 0..160 {
            match rng.below(10) {
                0..=3 => {
                    let len = rng.range(1, 3000);
                    let wide = rng.chance(20);
                    let s = if wide {
                        "漢字x".repeat(len / 5 + 1)
                    } else {
                        text(len)
                    };
                    t.feed(s.as_bytes());
                }
                4 => t.feed(text(LIMIT).as_bytes()),
                5 => t.feed("\r\n".repeat(rng.range(1, 12)).as_bytes()),
                6 => t.feed(b"\r\nshort line\r\n"),
                7 => t.feed(b"\x1b[31mred\x1b[m"),
                _ => t.resize(rng.range(5, 220), rng.range(1, 60)),
            }
            let context = format!("seed {seed}, step {step}");
            check_numbers(&mut t, &context);
            for (from, to, expected) in &ranges {
                assert_eq!(t.extract_text(*from, *to), *expected, "{context}");
            }
            // 画面のどこかから、カーソルの手前までを覚える。
            let row = rng.below(t.cursor().0 + 1);
            let from = t.text_pos_of(row, 0);
            let to = t.cursor_position();
            if from < to {
                let shown = t.extract_text(from, to);
                ranges.push((from, to, shown));
            }
            if ranges.len() > 12 {
                ranges.remove(rng.below(ranges.len()));
            }
        }
    }
}

#[test]
fn edits_anywhere_never_make_the_history_split_a_line() {
    const EDITS: [&str; 22] = [
        "\x1b[A",
        "\x1b[5A",
        "\x1b[B",
        "\x1b[H",
        "\x1b[99;1H",
        "\x1b[99C",
        "\r",
        "\n",
        "\x1b[K",
        "\x1b[J",
        "\x1b[2J",
        "\x1b[L",
        "\x1b[M",
        "\x1b[3@",
        "\x1b[3P",
        "\x1b[3;8r\x1b[8;1H\n\n\x1b[r",
        "\x1b[2;4r\x1b[4;1H\n\x1b[r",
        "\x1b[H\x1bM",
        "\x1b[2T",
        "\x1b[?1049h\x1b[99;1H\n\n\x1b[?1049l",
        "\x1b[99;1H\x1b[2A\x1b[999C",
        "\x1b[?45h\r\x08\x08",
    ];
    for seed in 0..25 {
        let mut rng = Rng::new(1000 + seed);
        let (cols, rows) = (rng.range(20, 160), rng.range(4, 50));
        let mut t = term(cols, rows);
        for step in 0..400 {
            if rng.chance(45) {
                let most = if rng.chance(10) { LIMIT } else { 4 * cols };
                let len = rng.range(1, most);
                if rng.chance(20) {
                    t.feed("漢字x".repeat(len / 5 + 1).as_bytes());
                } else {
                    t.feed(text(len).as_bytes());
                }
            } else if rng.chance(4) {
                t.resize(rng.range(20, 160), rng.range(4, 50));
            } else {
                t.feed(rng.pick(&EDITS).as_bytes());
            }
            check_numbers(&mut t, &format!("seed {seed}, step {step}"));
        }
    }
}
