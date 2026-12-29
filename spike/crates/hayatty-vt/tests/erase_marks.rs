//! 消去で、どの行に変更の印を付けるか。
//!
//! 何も書かれていない所を既定の背景で消しても、画面は変わらない。そのときは印を新しく付けない。
//! 変わるのは印だけで、消去の結果（セル、折り返し、履歴、コピー）は変わらない。

mod common;

use common::Rng;
use hayatty_vt::{Cell, HistoryConfig, Terminal};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

/// `before` を流して印を消した後、`erase` で印が付いた行。
fn marked(before: &str, erase: &str) -> Vec<usize> {
    let mut t = term(8, 4);
    t.feed(before.as_bytes());
    t.clear_dirty_rows();
    t.feed(erase.as_bytes());
    t.take_dirty_rows()
}

#[test]
fn erasing_blank_cells_marks_no_row() {
    // 何も書かれていない画面と、短い行の右側。
    for before in ["\x1b[2;3H", "ab\r\ncd\x1b[1;5H"] {
        for erase in ["\x1b[K", "\x1b[2X", "\x1b[99X"] {
            assert!(
                marked(before, erase).is_empty(),
                "{before:?}, then {erase:?}"
            );
        }
    }
    for erase in ["\x1b[J", "\x1b[1J", "\x1b[2J", "\x1b[1K", "\x1b[2K"] {
        assert!(marked("\x1b[2;3H", erase).is_empty(), "{erase:?}");
    }
    // zsh がプロンプトを出すときの書き方。下の空いた行には付けない。
    assert_eq!(marked("$ ls", "\r\x1b[J$ ls"), [0]);
}

#[test]
fn erasing_text_or_filling_a_background_marks_the_row() {
    for (before, erase, rows) in [
        ("ab", "\x1b[2K", &[0][..]),
        ("ab", "\x1b[1;2H\x1b[K", &[0]),
        ("ab", "\x1b[1;1H\x1b[X", &[0]),
        ("ab\r\ncd", "\x1b[2J", &[0, 1]),
        // 書かれた空白も、書かれていないセルに変わる。
        ("  ", "\x1b[2K", &[0]),
        ("", "\x1b[44m\x1b[3;5H\x1b[K", &[2]),
        ("", "\x1b[44m\x1b[2K", &[0]),
        // 背景色だけのセルは文字を持たないが、消えれば見た目が変わる。
        ("\x1b[44m\x1b[2K\x1b[m", "\x1b[2K", &[0]),
        ("\x1b[44m\x1b[2K\x1b[m", "\x1b[1;5H\x1b[K", &[0]),
        ("\x1b[44m\x1b[2K\x1b[m", "\x1b[45m\x1b[2K", &[0]),
        // 全角文字の右半分から後ろを消すと、左半分も空になる。
        ("abあ", "\x1b[1;4H\x1b[K", &[0]),
        ("abあ", "\x1b[1;3H\x1b[X", &[0]),
    ] {
        assert_eq!(marked(before, erase), rows, "{before:?}, then {erase:?}");
    }
}

#[test]
fn erasing_a_row_again_keeps_the_mark_from_its_last_change() {
    for erase in ["\x1b[2K", "\x1b[2J", "\x1b[1;5H\x1b[K", "\x1b[1;1H\x1b[J"] {
        let mut t = term(8, 4);
        t.feed(b"ab");
        t.clear_dirty_rows();
        // 描く前に消えた文字は、まだウィンドウに見えている。
        t.feed(b"\x1b[2K");
        t.feed(erase.as_bytes());
        assert_eq!(t.take_dirty_rows(), [0], "{erase:?}");
    }
}

#[test]
fn erasing_a_blank_row_to_its_end_still_cuts_the_line() {
    for (erase, cut) in [
        ("\x1b[1;2H\x1b[K", true),
        ("\x1b[1;2H\x1b[2K", true),
        ("\x1b[1;2H\x1b[?K", true),
        ("\x1b[1;2H\x1b[?2K", true),
        ("\x1b[1;4H\x1b[?1K", true),
        ("\x1b[1;2H\x1b[9X", true),
        ("\x1b[1;4H\x1b[1K", true),
        // 右端に届かない消去では、つながったままになる。
        ("\x1b[1;2H\x1b[1K", false),
        ("\x1b[1;2H\x1b[?1K", false),
        ("\x1b[1;2H\x1b[X", false),
    ] {
        // 折り返しの保留を戻してから書くと、空の行が次の行へ続く。
        let mut t = term(4, 3);
        t.feed(b"abcd\x1b7\x1b[2K\x1b8X");
        assert_eq!([0, 1].map(|r| t.row_text(r)), ["    ", "X"]);
        assert_eq!((t.row_meta(0).hw, t.row_meta(0).is_wrapped()), (0, true));
        t.clear_dirty_rows();
        t.feed(erase.as_bytes());
        assert_eq!(t.row_meta(0).is_wrapped(), !cut, "{erase:?}");
        // つながりが切れると、下の行は別の論理行になる。セルが同じでも印を付ける。
        let rows: &[usize] = if cut { &[0] } else { &[] };
        assert_eq!(t.take_dirty_rows(), rows, "{erase:?}");

        let line = t.line_id_of_row(1);
        let copied = t.logical_line_text(line).unwrap();
        let expected = if cut { "X" } else { "    X" };
        assert_eq!(copied, expected, "{erase:?}");
        // 幅を広げたときと、履歴へ移ったときも、同じつながりになる。
        t.resize(8, 3);
        let row = usize::from(cut);
        assert_eq!(t.row_text(row), expected, "{erase:?}");
        t.feed(b"\x1b[3;1H\n\n\n");
        let first = t.history().first_id();
        let line = t.history_mut().line_text(first + row as u64);
        assert_eq!(line.as_deref(), Some(expected), "{erase:?}");
    }
}

#[test]
fn a_blank_first_row_cut_from_the_history_is_marked() {
    for (erase, cut) in [
        ("\x1b[2J", true),
        ("\x1b[H\x1b[J", true),
        ("\x1b[?2J", true),
        ("\x1b[H\x1b[?J", true),
        ("\x1b[3;4H\x1b[1J", true),
        ("\x1b[3;4H\x1b[?1J", true),
        // 画面の途中から下を消しても、先頭の行は履歴から続いたままになる。
        ("\x1b[2;1H\x1b[J", false),
        ("\x1b[1;2H\x1b[?J", false),
        ("\x1b[3;3H\x1b[1J", false),
        ("\x1b[3;3H\x1b[?1J", false),
        ("\x1b[H\x1b[2K", false),
        ("\x1b[H\x1b[?2K", false),
    ] {
        // 履歴の最後の行の続きだけが画面に残り、その文字も消えている。
        let mut t = term(4, 3);
        t.feed(b"abcdef\r\n\n\x1b[H\x1b[2K");
        let first = |t: &Terminal| t.row_starts().next().unwrap();
        let before = first(&t);
        assert_eq!(before.cell, 4);
        t.clear_dirty_rows();
        t.feed(erase.as_bytes());
        // 先頭の行が新しい論理行になり、下の行の番号も 1 つずつ増える。
        assert_eq!(first(&t) != before, cut, "{erase:?}");
        let rows: &[usize] = if cut { &[0] } else { &[] };
        assert_eq!(t.take_dirty_rows(), rows, "{erase:?}");
    }
}

#[test]
fn clearing_the_screen_separates_new_text_from_history() {
    for erase in [
        "\x1b[2J",
        "\x1b[?2J",
        "\x1b[H\x1b[?J",
        "\x1b[2;5H\x1b[1J",
        "\x1b[2;5H\x1b[?1J",
    ] {
        let mut t = term(5, 2);
        t.feed(b"aaaaabbbbbcccccdddd");
        let start = t.history().first_pos();
        t.feed(erase.as_bytes());
        t.feed(b"\x1b[Hnew");
        let end = t.cursor_position();
        assert_eq!(t.extract_text(start, end), "aaaaabbbbb\nnew", "{erase:?}");
        t.resize(15, 2);
        assert_eq!(t.row_text(0), "new", "{erase:?}");
        assert_eq!(t.extract_text(start, end), "aaaaabbbbb\nnew", "{erase:?}");
    }
}

#[test]
fn selective_erase_keeps_protected_text_connected_to_history() {
    for erase in ["\x1b[?2J", "\x1b[H\x1b[?J", "\x1b[2;4H\x1b[?1J"] {
        let mut t = term(4, 2);
        t.feed(b"abcd\x1b[1\"qEFGHI\x1b[0\"qjk");
        t.feed(erase.as_bytes());
        let first = t.history().first_id();
        assert_eq!(
            t.logical_line_text(first).as_deref(),
            Some("abcdEFGHI"),
            "{erase:?}"
        );
    }
}

#[test]
fn clearing_the_screen_keeps_the_running_command_at_the_new_output() {
    for erase in [
        "\x1b[?2J",
        "\x1b[H\x1b[?J",
        "\x1b[3;8H\x1b[1J",
        "\x1b[3;8H\x1b[?1J",
    ] {
        let mut t = term(8, 3);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed(erase.as_bytes());
        let top = t.text_pos_of(0, 0);
        let command = t.commands().back().unwrap();
        assert_eq!(command.output, top, "{erase:?}");
        assert_eq!(command.command.as_deref(), Some("run"), "{erase:?}");
    }
}

#[test]
fn selective_erase_leaves_a_protected_command_in_place() {
    let mut t = term(8, 3);
    t.feed(b"\x1b[1\"q\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07\x1b[0\"qout");
    t.feed(b"\x1b[?2J");
    let command = t.commands().back().unwrap();
    assert_eq!(command.output, t.text_pos_of(1, 0));
    assert!(command.command.is_none());
    assert_eq!(t.row_text(0), "$ run");
    assert_eq!(t.row_text(1), "");
}

#[test]
fn a_blank_row_cut_from_the_output_above_a_prompt_is_marked() {
    // 改行で終わらない出力の続きが、2 行目で消えている。プロンプトは、その行を消してから描く。
    let mut t = term(4, 3);
    t.feed(b"abcdX\r\x1b[2K\x1b[2C\x1b]133;A\x07");
    let second = |t: &Terminal| t.row_starts().nth(1).unwrap();
    assert_eq!(second(&t).cell, 4);
    t.clear_dirty_rows();
    t.feed(b"\r\x1b[J");
    assert_eq!(second(&t).cell, 0);
    assert_eq!(t.take_dirty_rows(), [0]);
}

/// 行のセルと、結合文字を持つセルの文字列、次の行へ続く印。
fn row_state(t: &Terminal, row: usize) -> (Vec<Cell>, Vec<String>, bool) {
    let cells = t.row_cells(row);
    let clusters = (0..cells.len()).filter(|&col| cells[col].is_cluster());
    let texts = clusters.map(|col| t.cell_text(row, col)).collect();
    (cells.to_vec(), texts, t.row_meta(row).is_wrapped())
}

#[test]
fn a_row_that_changes_is_always_marked() {
    // 1 回に 1 つだけ流し、直前の画面と比べる。
    const WRITE: [&str; 12] = [
        "a",
        "ab cd",
        "0123456789",
        "あ",
        "漢字かな",
        "か\u{3099}",
        "\u{301}",
        " ",
        "\u{1F600}",
        "\t",
        "\x1b[4b",
        "\x1b[31m",
    ];
    const OTHER: [&str; 20] = [
        "\r",
        "\n",
        "\x1b[A",
        "\x1b[3D",
        "\x1b[H",
        "\x1b[2;4H",
        "\x1b[4;9H",
        "\x1b[5;10H",
        "\x1b7",
        "\x1b8",
        "\x1b[44m",
        "\x1b[m",
        "\x1b[m",
        "\x1b[2@",
        "\x1b[2P",
        "\x1b[L",
        "\x1b[M",
        "\x1b[2;4r",
        "\x1b[r",
        "\x1b[?1049h\x1b[?1049l",
    ];
    const ERASE: [&str; 11] = [
        "\x1b[K", "\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J",
        "\x1b[X", "\x1b[4X", "\x1b[99X",
    ];
    let (mut changed, mut quiet) = (0, 0);
    for seed in 0..60 {
        let mut rng = Rng::new(seed);
        let mut t = term(10, 5);
        let mut log = Vec::new();
        for _ in 0..500 {
            let erase = rng.chance(40);
            let text = if erase {
                rng.pick(&ERASE)
            } else if rng.chance(50) {
                rng.pick(&WRITE)
            } else {
                rng.pick(&OTHER)
            };
            log.push(*text);
            let before: Vec<_> = (0..t.rows()).map(|row| row_state(&t, row)).collect();
            let scroll = t.scroll_generation();
            t.clear_dirty_rows();
            t.feed(text.as_bytes());
            if t.scroll_generation() != scroll {
                continue; // 行の並びの変化は、世代の番号で知らせる。
            }
            for (row, before) in before.iter().enumerate() {
                let after = row_state(&t, row);
                let same = before.0 == after.0 && before.1 == after.1;
                // 文字を書いたときの折り返しは、続きを書いた行の印で分かる。
                if !same || (erase && before.2 != after.2) {
                    changed += 1;
                    let from = log.len().saturating_sub(12);
                    let marked = t.row_meta(row).is_dirty();
                    assert!(marked, "seed {seed}, row {row}, {:?}", &log[from..]);
                } else if erase && !t.row_meta(row).is_dirty() {
                    quiet += 1;
                }
            }
        }
    }
    assert!(changed > 1000 && quiet > 1000, "{changed} {quiet}");
}
