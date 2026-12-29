//! 行の「次の行へ続く印」の決まり。
//!
//! 印は、折り返しを実行したときに、折り返す前の行に付く。右端のセルの中身が置き換わるか、
//! 行の並びが変わって下の行が別の行になると、消える。その後で実際に折り返せば、また付く。
//! カーソルの移動だけでは、消えない。
//!
//! 試験は、決まりの表（RESULTS-pty.md の「設計で決めること」）の 1 行ずつに対応する。

mod common;

use common::Rng;
use hayatty_vt::{HistoryConfig, Terminal, WidthKind};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

/// 10 列 × 5 行の画面で、0 行から 1 行へ折り返した状態を作る。
fn wrapped() -> Terminal {
    let mut t = term(10, 5);
    t.feed(b"0123456789WRAP");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "0123456789");
    assert_eq!(t.row_text(1), "WRAP");
    t
}

/// 折り返した状態に `tail` を流した後の、0 行の印。
fn mark_after(tail: &[u8]) -> bool {
    let mut t = wrapped();
    t.feed(tail);
    check_pads(&t);
    t.row_meta(0).is_wrapped()
}

/// 詰め物（全角文字が右端に入り切らずに空けたセル）は、次の行へ続く行の右端にだけある。
fn check_pads(t: &Terminal) {
    for r in 0..t.rows() {
        let m = t.row_meta(r);
        let cells = t.row_cells(r);
        if m.has_wide_pad() {
            assert!(m.is_wrapped(), "{r} 行: 詰め物の印があるのに、続く印が無い");
            assert_eq!(
                cells.last().map(|c| c.kind()),
                Some(WidthKind::WrapPad),
                "{r} 行: 詰め物の印があるのに、右端が詰め物でない"
            );
        }
        for (c, cell) in cells.iter().enumerate() {
            if cell.kind() == WidthKind::WrapPad {
                assert!(
                    m.has_wide_pad() && c + 1 == cells.len(),
                    "{r} 行 {c} 列に、意味の無い詰め物がある"
                );
            }
        }
    }
}

/// 画面の行が属する論理行の文字列。
fn line_of_row(t: &mut Terminal, row: usize) -> String {
    let id = t.line_id_of_row(row);
    t.logical_line_text(id).unwrap_or_default()
}

// ----- 最終桁まで書いた -----

#[test]
fn writing_the_last_column_clears_the_mark_and_arms_the_wrap() {
    // 折り返した行を、右端ちょうどまで書き直す。印は消え、折り返しは保留になる。
    let mut t = wrapped();
    t.feed(b"\x1b[1;1Habcdefghij");
    assert!(!t.row_meta(0).is_wrapped());
    assert!(t.pending_wrap());
    assert_eq!(t.cursor(), (0, 9));
    // 改行が来れば、折り返さない。印は消えたままである。
    t.feed(b"\r\n");
    assert!(!t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "abcdefghij");
    assert_eq!(t.row_text(1), "WRAP");
    // 2 つの行は、別の論理行になる。コピーしても、つながらない。
    assert_eq!(line_of_row(&mut t, 0), "abcdefghij");
    assert_eq!(line_of_row(&mut t, 1), "WRAP");

    // 改行の代わりに、カーソルを置き直しても同じ。
    assert!(!mark_after(b"\x1b[1;1Habcdefghij\x1b[3;1H"));
    // 右端のセルだけを書き直しても、消える。
    assert!(!mark_after(b"\x1b[1;10Hx"));
    assert!(!mark_after(b"\x1b[1;10Hx\x1b[3;1H"));
    // ASCII 以外の 1 セルの文字（1 文字ずつ書く経路）。
    assert!(!mark_after("\x1b[1;10Hé".as_bytes()));
    // 全角文字の右半分が、最終セルに入る（3 バイトの文字をまとめて書く経路と、1 文字ずつの経路）。
    assert!(!mark_after("\x1b[1;1H日本語日本".as_bytes()));
    assert!(!mark_after("\x1b[1;9H日".as_bytes()));
    assert!(!mark_after("\x1b[1;9H\u{1F600}".as_bytes()));
    // 半角カタカナ（3 バイトで幅 1）で、右端まで。
    assert!(!mark_after("\x1b[1;1Hｱｲｳｴｵｶｷｸｹｺ".as_bytes()));
    // 行末で折り返さないモードでも、右端のセルを書けば消える。
    let mut t = wrapped();
    t.feed(b"\x1b[?7l\x1b[1;1Habcdefghijk");
    assert!(!t.row_meta(0).is_wrapped());
    assert!(!t.pending_wrap());
    assert_eq!(t.row_text(0), "abcdefghik");
}

// ----- 次の表示文字で折り返した -----

#[test]
fn wrapping_on_the_next_character_sets_the_mark() {
    let mut t = term(10, 5);
    t.feed(b"0123456789");
    assert!(!t.row_meta(0).is_wrapped());
    assert!(t.pending_wrap());
    t.feed(b"X");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.cursor(), (1, 1));

    // 書き直して印が消えた後、続けて書いて折り返せば、また付く。
    let mut t = wrapped();
    t.feed(b"\x1b[1;1HabcdefghijY");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "abcdefghij");
    assert_eq!(t.row_text(1), "YRAP");
    assert_eq!(line_of_row(&mut t, 0), "abcdefghijYRAP");

    // 全角文字が右端に入り切らずに折り返した場合も、付く。右端には詰め物が入る。
    let mut t = term(10, 5);
    t.feed("012345678日".as_bytes());
    assert!(t.row_meta(0).is_wrapped() && t.row_meta(0).has_wide_pad());
    assert_eq!(t.row_cells(0)[9].kind(), WidthKind::WrapPad);
    assert_eq!(t.row_text(1), "日");
    check_pads(&t);
    assert_eq!(line_of_row(&mut t, 0), "012345678日");

    // 全角文字で書き直して、もう一度折り返す。
    let mut t = wrapped();
    t.feed("\x1b[1;1H日本語日本語".as_bytes());
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "日本語日本");
}

// ----- カーソルの移動だけ -----

#[test]
fn moving_the_cursor_keeps_the_mark() {
    for tail in [
        &b"\r"[..],
        b"\n",
        b"\r\n",
        b"\x1b[3;3H",
        b"\x1b[1;1H",
        b"\x1b[1;10H",
        b"\x1b[A",
        b"\x1b[B",
        b"\x1b[C",
        b"\x1b[D",
        b"\x1b[5G",
        b"\x1b[2d",
        b"\x08",
        b"\t",
        b"\x1b[Z",
        b"\x1b7\x1b[1;1H\x1b8",
        b"\x1bM",
        b"\x1bD",
        b"\x1bE",
    ] {
        assert!(mark_after(tail), "{tail:?}");
    }
    // 折り返しの保留を、カーソルの移動で取り消しても、前に付いた印は残る。
    let mut t = term(10, 5);
    t.feed(b"0123456789Xabcdefghi");
    assert!(t.row_meta(0).is_wrapped());
    assert!(!t.row_meta(1).is_wrapped());
    t.feed(b"\x1b[1;1H");
    assert!(t.row_meta(0).is_wrapped());
}

// ----- 行末までの消去、行の全体の消去 -----

#[test]
fn erasing_through_the_end_of_the_line_clears_the_mark() {
    for tail in [
        &b"\x1b[1;4H\x1b[K"[..],
        b"\x1b[1;10H\x1b[K",
        b"\x1b[1;4H\x1b[2K",
        b"\x1b[1;10H\x1b[1K",
        b"\x1b[1;4H\x1b[J",
        b"\x1b[1;1H\x1b[J",
        b"\x1b[3;1H\x1b[2J",
        b"\x1b[3;1H\x1b[1J",
        b"\x1b[1;6H\x1b[5X",
        b"\x1b[1;6H\x1b[99X",
        b"\x1b[1;10H\x1b[X",
    ] {
        assert!(!mark_after(tail), "{tail:?}");
    }
    // 消した後は、2 つの行はつながらない。
    let mut t = wrapped();
    t.feed(b"\x1b[1;4H\x1b[K");
    assert_eq!(line_of_row(&mut t, 0), "012");
    assert_eq!(line_of_row(&mut t, 1), "WRAP");
}

// ----- プロンプトの始まりと出力の始まり -----

#[test]
fn a_prompt_or_output_at_the_start_of_a_row_begins_a_line() {
    for mark in ["A", "A;cwd=/tmp", "C", "C;cmdline_url=ls"] {
        let mark = format!("\x1b]133;{mark}\x07");
        for before in ["\x1b[2;1H", "\r"] {
            assert!(
                !mark_after(format!("{before}{mark}").as_bytes()),
                "{mark:?}"
            );
        }
        // 行の途中では、上の行とのつながりは変わらない。折り返しの保留も、行頭とはみなさない。
        for before in ["", "\x1b[2;2H", "\x1b[1;1H", "\x1b[2;1Habcdefghij"] {
            assert!(mark_after(format!("{before}{mark}").as_bytes()), "{mark:?}");
        }
    }
    // 入力の始まりと、出力の終わりでは切らない。
    for mark in ["B", "D;0"] {
        let bytes = format!("\x1b[2;1H\x1b]133;{mark}\x07");
        assert!(mark_after(bytes.as_bytes()), "{mark}");
    }
}

// ----- 右端に届かない消去、右端に届かない上書き -----

#[test]
fn erasing_or_overwriting_short_of_the_right_edge_keeps_the_mark() {
    for tail in [
        // 行頭からカーソルまで。
        &b"\x1b[1;4H\x1b[1K"[..],
        b"\x1b[1;9H\x1b[1K",
        // 文字の消去が、右端の手前で終わる。
        b"\x1b[1;4H\x1b[3X",
        b"\x1b[1;1H\x1b[9X",
        // 画面の先頭からカーソルまで（カーソルは 0 行の途中）。
        b"\x1b[1;4H\x1b[1J",
        // 右端の手前までの上書き。
        b"\x1b[1;1Habcdefghi",
        b"\x1b[1;1Habcdefghi\r\n",
        b"\x1b[1;5Hxy",
        // 次の行での操作。
        b"\x1b[2;1H\x1b[K",
        b"\x1b[2;1H\x1b[2K",
        b"\x1b[2;1Hxyz",
        b"\x1b[2;1H\x1b[2@",
        b"\x1b[2;1H\x1b[2P",
    ] {
        assert!(mark_after(tail), "{tail:?}");
    }
    assert!(mark_after("\x1b[1;1H日本語日".as_bytes()));
    assert!(mark_after("\x1b[1;1Hｱｲｳｴｵｶｷｸｹ".as_bytes()));
    assert!(mark_after("\x1b[1;8Hé".as_bytes()));
    // 右端の手前までを書き直した行は、次の行とつながったままである。
    let mut t = wrapped();
    t.feed(b"\x1b[1;1Habcdefghi\r\n");
    assert_eq!(line_of_row(&mut t, 0), "abcdefghi9WRAP");
}

// ----- 文字の挿入と削除 -----

#[test]
fn inserting_or_deleting_characters_clears_the_mark() {
    for tail in [
        &b"\x1b[1;4H\x1b[2@"[..],
        b"\x1b[1;1H\x1b[@",
        b"\x1b[1;10H\x1b[@",
        b"\x1b[1;4H\x1b[99@",
        b"\x1b[1;4H\x1b[2P",
        b"\x1b[1;1H\x1b[P",
        b"\x1b[1;10H\x1b[P",
        b"\x1b[1;4H\x1b[99P",
    ] {
        assert!(!mark_after(tail), "{tail:?}");
    }
    // 文字を消した行は、折り返し直しても、次の行とつながらない。
    let mut t = wrapped();
    t.feed(b"\x1b[1;4H\x1b[2P");
    assert_eq!(t.row_text(0), "01256789");
    t.resize(20, 5);
    assert_eq!(t.row_text(0), "01256789");
    assert_eq!(t.row_text(1), "WRAP");
}

// ----- 全角文字が割れて、最終セルにあった右半分が空になった -----

#[test]
fn splitting_a_wide_character_at_the_right_edge_clears_the_mark() {
    // 8〜9 列に全角文字を置いて、折り返す。
    let start = || {
        let mut t = term(10, 5);
        t.feed("01234567日WRAP".as_bytes());
        assert!(t.row_meta(0).is_wrapped());
        assert!(!t.row_meta(0).has_wide_pad());
        assert_eq!(t.row_cells(0)[9].kind(), WidthKind::WideRight);
        t
    };
    for tail in [
        // 左半分を、半角の文字で上書きする。右半分（最終セル）は、空になる。
        "\x1b[1;9Hx",
        "\x1b[1;8Hxy",
        // ASCII 以外の 1 セルの文字で（1 文字ずつの経路と、3 バイトの文字をまとめる経路）。
        "\x1b[1;9Hé",
        "\x1b[1;9Hｱ",
        // 全角文字で、左半分にだけ重なるように上書きする。
        "\x1b[1;8H本",
        // 左半分だけを消去する。
        "\x1b[1;9H\x1b[1X",
        "\x1b[1;9H\x1b[1K",
        // 右半分（最終セル）を上書きする。
        "\x1b[1;10Hx",
    ] {
        let mut t = start();
        t.feed(tail.as_bytes());
        check_pads(&t);
        assert!(!t.row_meta(0).is_wrapped(), "{tail:?}");
        assert_ne!(t.row_cells(0)[9].kind(), WidthKind::WideRight, "{tail:?}");
    }
    // 割れない上書きでは、消えない。
    let mut t = start();
    t.feed(b"\x1b[1;7Hxy");
    assert!(t.row_meta(0).is_wrapped());
}

// ----- 行の挿入と削除、スクロール領域の中だけのスクロール -----

/// 10 列 × 6 行。行ごとに違う文字を置く。`wrap_row` 行は右端まで書いて、次の行へ折り返す。
fn rows_with_wrap(wrap_row: usize) -> Terminal {
    let mut t = term(10, 6);
    for r in 0..6 {
        if r == wrap_row + 1 {
            continue;
        }
        let c = char::from(b'a' + r as u8);
        if r == wrap_row {
            t.feed(format!("\x1b[{};1H{}xy", r + 1, c.to_string().repeat(10)).as_bytes());
        } else {
            t.feed(format!("\x1b[{};1H{c}{c}{c}", r + 1).as_bytes());
        }
    }
    assert!(t.row_meta(wrap_row).is_wrapped());
    assert_eq!(t.row_text(wrap_row + 1), "xy");
    t
}

fn marks(t: &Terminal) -> Vec<bool> {
    (0..t.rows()).map(|r| t.row_meta(r).is_wrapped()).collect()
}

#[test]
fn scrolling_a_region_cuts_the_mark_of_the_row_above_it() {
    // 0 行から 1 行へ折り返した後、1〜3 行だけを上へスクロールする。1 行（続き）は無くなり、
    // もとの 2 行が 1 行へ上がる。0 行は、もとの 2 行とは、つながっていない。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;4r\x1b[S");
    assert_eq!(t.row_text(1), "ccc");
    assert_eq!(marks(&t), [false; 6]);
    assert_eq!(line_of_row(&mut t, 0), "aaaaaaaaaa");
    assert_eq!(line_of_row(&mut t, 1), "ccc");

    // 下へスクロールした場合。1 行は空になり、続きは 2 行へ下がる。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;4r\x1b[T");
    assert_eq!(t.row_text(1), "");
    assert_eq!(t.row_text(2), "xy");
    assert_eq!(marks(&t), [false; 6]);

    // 領域の上端での、逆向きの改行でも同じ。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;4r\x1b[2;1H\x1bM");
    assert_eq!(t.row_text(1), "");
    assert_eq!(marks(&t), [false; 6]);

    // 領域の下端での改行で、領域が上へ動く場合。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;4r\x1b[4;1H\n");
    assert_eq!(t.row_text(1), "ccc");
    assert_eq!(marks(&t), [false; 6]);
}

#[test]
fn rows_that_scroll_together_keep_the_mark() {
    // 2 行から 3 行へ折り返している。1〜4 行を上へスクロールすると、2 つの行は一緒に動く。
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[2;5r\x1b[S");
    assert_eq!(marks(&t), [false, true, false, false, false, false]);
    assert_eq!(t.row_text(2), "xy");
    assert_eq!(line_of_row(&mut t, 1), "ccccccccccxy");
    // 下へスクロールしても同じ。
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[2;5r\x1b[T");
    assert_eq!(marks(&t), [false, false, false, true, false, false]);
    assert_eq!(t.row_text(4), "xy");
    // 画面の全体のスクロールでも、印は行と一緒に動く。
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[6;1H\n");
    assert_eq!(marks(&t), [false, true, false, false, false, false]);
    // 領域の外の行は、動かない。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[3;6r\x1b[S\x1b[T\x1b[3;1H\x1bM\x1b[6;1H\n");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(1), "xy");
}

#[test]
fn scrolling_a_region_cuts_the_mark_at_its_lower_edge() {
    // 3 行から 4 行へ折り返している。1〜3 行だけを上へスクロールすると、もとの 3 行は 2 行へ
    // 上がり、続きの 4 行は動かない。
    let mut t = rows_with_wrap(3);
    t.feed(b"\x1b[2;4r\x1b[S");
    assert_eq!(t.row_text(2), "dddddddddd");
    assert_eq!(t.row_text(4), "xy");
    assert_eq!(marks(&t), [false; 6]);
    assert_eq!(line_of_row(&mut t, 2), "dddddddddd");

    // 下へスクロールして、続きの行が領域の下端から出た場合。2 行から 3 行へ折り返していて、
    // 1〜3 行を下へ動かすと、もとの 2 行は 3 行へ下がり、続き（もとの 3 行）は捨てられる。
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[2;4r\x1b[T");
    assert_eq!(t.row_text(3), "cccccccccc");
    assert_eq!(t.row_text(4), "eee");
    assert_eq!(marks(&t), [false; 6]);
}

#[test]
fn wrapping_at_the_lower_edge_of_a_region_keeps_the_new_mark() {
    // スクロール領域（0〜2 行）の下端で折り返す。領域が 1 行上へ動き、折り返した行と続きの行は、
    // 並んだままである。
    let mut t = term(10, 5);
    t.feed(b"\x1b[5;1Hstatus\x1b[1;3r\x1b[3;1H0123456789ab");
    assert_eq!(t.row_text(1), "0123456789");
    assert_eq!(t.row_text(2), "ab");
    assert_eq!(t.row_text(4), "status");
    assert_eq!(marks(&t), [false, true, false, false, false]);
    assert_eq!(line_of_row(&mut t, 1), "0123456789ab");
    // 全角文字が入り切らずに折り返した場合も同じ。詰め物も残る。
    let mut t = term(10, 5);
    t.feed("\x1b[1;3r\x1b[3;1H012345678日".as_bytes());
    assert!(t.row_meta(1).is_wrapped() && t.row_meta(1).has_wide_pad());
    assert_eq!(t.row_text(2), "日");
    check_pads(&t);
}

#[test]
fn inserting_or_deleting_lines_cuts_the_mark_where_the_neighbour_changes() {
    // 0 行から 1 行へ折り返している。1 行に空の行を入れると、続きは 2 行へ下がる。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;1H\x1b[L");
    assert_eq!(t.row_text(1), "");
    assert_eq!(t.row_text(2), "xy");
    assert_eq!(marks(&t), [false; 6]);
    // 1 行（続き）を消すと、もとの 2 行が上がってくる。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[2;1H\x1b[M");
    assert_eq!(t.row_text(1), "ccc");
    assert_eq!(marks(&t), [false; 6]);
    assert_eq!(line_of_row(&mut t, 0), "aaaaaaaaaa");
    // 折り返した 2 つの行より下での挿入と削除では、消えない。
    let mut t = rows_with_wrap(0);
    t.feed(b"\x1b[3;1H\x1b[L\x1b[M\x1b[2M\x1b[2L");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(1), "xy");
    // 折り返した 2 つの行より上での挿入と削除では、2 つの行は一緒に動く。
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[1;1H\x1b[L");
    assert_eq!(marks(&t), [false, false, false, true, false, false]);
    assert_eq!(t.row_text(4), "xy");
    let mut t = rows_with_wrap(2);
    t.feed(b"\x1b[1;1H\x1b[M");
    assert_eq!(marks(&t), [false, true, false, false, false, false]);
    assert_eq!(t.row_text(2), "xy");
    // 挿入で、続きの行が下端から出た場合。4 行から 5 行へ折り返していて、5 行に空の行を入れる。
    let mut t = rows_with_wrap(4);
    t.feed(b"\x1b[6;1H\x1b[L");
    assert_eq!(t.row_text(5), "");
    assert_eq!(marks(&t), [false; 6]);
    // 挿入で、折り返した行が下端に来て、続きが捨てられた場合。
    let mut t = rows_with_wrap(4);
    t.feed(b"\x1b[1;1H\x1b[L");
    assert_eq!(t.row_text(5), "eeeeeeeeee");
    assert_eq!(marks(&t), [false; 6]);
}

#[test]
fn a_reverse_scroll_at_the_top_ends_the_line_that_continues_from_the_history() {
    // 折り返した行の前半が履歴へ入り、後半が画面の先頭に残っている。
    let mut t = term(10, 3);
    t.feed(b"0123456789WRAP\r\nb\r\nc");
    assert_eq!(t.history().open_line_id(), Some(0));
    assert_eq!(t.row_text(0), "WRAP");
    assert_eq!(line_of_row(&mut t, 0), "0123456789WRAP");
    // 画面の先頭で逆向きに改行すると、先頭に空の行が入る。履歴の行は、そこで終わる。
    t.feed(b"\x1b[1;1H\x1bMnew");
    assert_eq!(t.history().open_line_id(), None);
    assert_eq!(t.row_text(0), "new");
    assert_eq!(t.row_text(1), "WRAP");
    assert_eq!(t.logical_line_text(0).as_deref(), Some("0123456789"));
    assert_eq!(line_of_row(&mut t, 0), "new");
    assert_eq!(line_of_row(&mut t, 1), "WRAP");
    // 画面の先頭に空の行を挿入した場合も同じ。
    let mut t = term(10, 3);
    t.feed(b"0123456789WRAP\r\nb\r\nc\x1b[1;1H\x1b[Lnew");
    assert_eq!(t.history().open_line_id(), None);
    assert_eq!(t.logical_line_text(0).as_deref(), Some("0123456789"));
    // 上へのスクロールでは、つながったままである。
    let mut t = term(10, 3);
    t.feed(b"0123456789WRAP\r\nb\r\nc\r\nd");
    assert_eq!(t.history().open_line_id(), None);
    assert_eq!(t.logical_line_text(0).as_deref(), Some("0123456789WRAP"));
}

// ----- 詰め物 -----

#[test]
fn a_pad_does_not_outlive_the_wrap() {
    // 9 列まで書いて全角文字を置くと、右端に詰め物が入り、全角文字は次の行へ行く。
    let start = || {
        let mut t = term(10, 6);
        t.feed("012345678日".as_bytes());
        assert!(t.row_meta(0).has_wide_pad() && t.row_meta(0).is_wrapped());
        t.feed(b"\x1b[3;1Hccc\x1b[4;1Hddd");
        t
    };
    for tail in [
        // 右端を書き直す。
        "\x1b[1;10Hx",
        "\x1b[1;1Habcdefghij",
        // 行末まで消去する。
        "\x1b[1;5H\x1b[K",
        "\x1b[1;10H\x1b[X",
        // 文字を挿入する、削除する。
        "\x1b[1;4H\x1b[@",
        "\x1b[1;4H\x1b[P",
        // 続きの行が、スクロールで別の行に替わる。
        "\x1b[2;4r\x1b[S",
        "\x1b[2;4r\x1b[T",
        // 続きの行の位置に、空の行が入る。続きの行が消える。
        "\x1b[2;1H\x1b[L",
        "\x1b[2;1H\x1b[M",
    ] {
        let mut t = start();
        t.feed(tail.as_bytes());
        check_pads(&t);
        let m = t.row_meta(0);
        assert!(!m.is_wrapped() && !m.has_wide_pad(), "{tail:?}");
        assert_ne!(t.row_cells(0)[9].kind(), WidthKind::WrapPad, "{tail:?}");
    }
    // 詰め物が空のセルに戻った行は、右端の手前までが文字列になる。
    let mut t = start();
    t.feed(b"\x1b[2;4r\x1b[S");
    assert_eq!(t.row_text(0), "012345678");
    assert_eq!(line_of_row(&mut t, 0), "012345678");
    // つながりが切れなければ、詰め物は残る。
    let mut t = start();
    t.feed(b"\x1b[1;1Hab\x1b[3;1H\x1b[L\x1b[5;1H\n");
    check_pads(&t);
    assert!(t.row_meta(0).has_wide_pad());
    assert_eq!(line_of_row(&mut t, 0), "ab2345678日");
}

#[test]
fn no_pad_is_left_when_the_wrap_cannot_move_down() {
    // スクロール領域（0〜1 行）の外の最下行では、折り返しても次の行が無い。カーソルは、同じ行の
    // 先頭へ戻る。続く先が無いので、詰め物も、次の行へ続く印も付けない。
    let mut t = term(10, 4);
    t.feed("\x1b[1;2r\x1b[4;1H012345678日".as_bytes());
    check_pads(&t);
    let m = t.row_meta(3);
    assert!(!m.is_wrapped() && !m.has_wide_pad());
    assert_eq!(t.cursor(), (3, 2));
    assert_eq!(t.row_text(3), "日2345678");
    // 半角の文字でも、印は付かない。
    let mut t = term(10, 4);
    t.feed(b"\x1b[1;2r\x1b[4;1H0123456789ab");
    assert!(!t.row_meta(3).is_wrapped());
    assert_eq!(t.row_text(3), "ab23456789");
}

// ----- 大きさの変更 -----

#[test]
fn resizing_rebuilds_the_marks_from_the_logical_lines() {
    // 主画面は、論理行から作り直す。
    let mut t = wrapped();
    t.resize(20, 5);
    assert_eq!(t.row_text(0), "0123456789WRAP");
    assert!(!t.row_meta(0).is_wrapped());
    t.resize(7, 5);
    assert_eq!(t.row_text(0), "0123456");
    assert_eq!(t.row_text(1), "789WRAP");
    assert_eq!(marks(&t), [true, false, false, false, false]);
    // 書き直して印が消えた行は、幅を広げても、次の行とつながらない。
    let mut t = wrapped();
    t.feed(b"\x1b[1;1Habcdefghij\r\n");
    t.resize(20, 5);
    assert_eq!(t.row_text(0), "abcdefghij");
    assert_eq!(t.row_text(1), "WRAP");
    // 代替画面は、幅が変わると印を消す。行数だけが変わったときは、残す。
    let mut t = term(10, 5);
    t.feed(b"\x1b[?1049h0123456789WRAP");
    assert!(t.row_meta(0).is_wrapped());
    t.resize(10, 4);
    assert!(t.row_meta(0).is_wrapped());
    t.resize(12, 4);
    assert!(!t.row_meta(0).is_wrapped());
}

// ----- 入力の分け方 -----

#[test]
fn the_marks_do_not_depend_on_how_the_input_is_split() {
    let inputs: [&[u8]; 8] = [
        b"0123456789X\x1b[1;1Habcdefghij\r\n",
        b"0123456789X\x1b[1;1HabcdefghijY",
        "01234567日WRAP\x1b[1;9Hｱ\x1b[3;1H日本語日本語".as_bytes(),
        "012345678日\x1b[1;4H\x1b[P\x1b[2;1H\x1b[L".as_bytes(),
        b"0123456789ab\x1b[2;4r\x1b[S\x1b[T\x1b[2;1H\x1bM",
        b"\x1b[1;3r\x1b[3;1H0123456789ab\r\n0123456789ab",
        "\x1b[1;2r\x1b[5;1H012345678日0123456789ab".as_bytes(),
        b"0123456789WRAP\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[1;1H\x1bMnew\x1b[2;1H\x1b[M",
    ];
    for input in inputs {
        let mut whole = term(10, 5);
        whole.feed(input);
        check_pads(&whole);
        let expected = whole.debug_dump();
        let mut one = term(10, 5);
        for b in input {
            one.feed(std::slice::from_ref(b));
        }
        assert_eq!(
            one.debug_dump(),
            expected,
            "{:?}",
            String::from_utf8_lossy(input)
        );
        for cut in 1..input.len() {
            let mut two = term(10, 5);
            two.feed(&input[..cut]);
            two.feed(&input[cut..]);
            assert_eq!(two.debug_dump(), expected, "{cut}");
        }
    }
}

/// 折り返しに関わる操作を、でたらめに並べた入力を作る。
fn random_ops(rng: &mut Rng, cols: usize, rows: usize, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < len {
        match rng.below(100) {
            0..=24 => {
                for _ in 0..rng.range(1, 2 * cols) {
                    out.push(b'a' + rng.below(26) as u8);
                }
            }
            25..=34 => {
                for _ in 0..rng.range(1, cols) {
                    out.extend_from_slice(
                        rng.pick(&["日", "本", "語", "ｱ", "é", "\u{1F600}"])
                            .as_bytes(),
                    );
                }
            }
            35..=49 => out.extend_from_slice(
                format!("\x1b[{};{}H", rng.range(1, rows), rng.range(1, cols)).as_bytes(),
            ),
            50..=57 => out.extend_from_slice(
                rng.pick(&["\r", "\n", "\r\n", "\x1bM", "\x1bD", "\x08"])
                    .as_bytes(),
            ),
            58..=65 => out.extend_from_slice(
                rng.pick(&[
                    "\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J",
                ])
                .as_bytes(),
            ),
            66..=77 => out.extend_from_slice(
                format!(
                    "\x1b[{}{}",
                    rng.range(1, cols + 1),
                    rng.pick(&["X", "@", "P", "X", "@", "P", "b"])
                )
                .as_bytes(),
            ),
            78..=87 => out.extend_from_slice(
                format!(
                    "\x1b[{}{}",
                    rng.range(1, 3),
                    rng.pick(&["L", "M", "S", "T"])
                )
                .as_bytes(),
            ),
            88..=92 => {
                if rng.chance(30) {
                    out.extend_from_slice(b"\x1b[r");
                } else {
                    let top = rng.range(1, rows - 1);
                    let bottom = rng.range(top + 1, rows);
                    out.extend_from_slice(format!("\x1b[{top};{bottom}r").as_bytes());
                }
            }
            93..=95 => {
                out.extend_from_slice(rng.pick(&["\x1b[44m", "\x1b[0m", "\x1b[7m"]).as_bytes())
            }
            96..=97 => out.extend_from_slice(rng.pick(&["\x1b[?7l", "\x1b[?7h"]).as_bytes()),
            _ => out.extend_from_slice(
                rng.pick(&["\x1b[?1049h", "\x1b[?1049l", "\x1b7", "\x1b8"])
                    .as_bytes(),
            ),
        }
    }
    out
}

#[test]
fn random_operations_keep_the_pads_consistent_and_do_not_depend_on_the_split() {
    for seed in 0..300u64 {
        let mut rng = Rng::new(0x50F7_0000 + seed);
        let (cols, rows) = (rng.range(4, 14), rng.range(3, 7));
        let mut whole = term(cols, rows);
        let mut pieces = term(cols, rows);
        let (mut cols, mut rows) = (cols, rows);
        for _ in 0..4 {
            let input = random_ops(&mut rng, cols, rows, 600);
            // 1 つは、操作 1 つぶんに近い短さで流して、そのたびに詰め物を確かめる。
            let mut at = 0;
            while at < input.len() {
                let n = rng.range(1, 9).min(input.len() - at);
                pieces.feed(&input[at..at + n]);
                check_pads(&pieces);
                at += n;
            }
            // もう 1 つは、まとめて流す。
            whole.feed(&input);
            check_pads(&whole);
            assert_eq!(whole.debug_dump(), pieces.debug_dump(), "種 {seed}");
            // 大きさを変えて、続ける。
            cols = rng.range(4, 14);
            rows = rng.range(3, 7);
            whole.resize(cols, rows);
            pieces.resize(cols, rows);
            check_pads(&whole);
            assert_eq!(
                whole.debug_dump(),
                pieces.debug_dump(),
                "種 {seed}（大きさの変更の後）"
            );
        }
    }
}

#[test]
fn reverse_wrap_moves_bs_and_cub_to_the_previous_soft_wrapped_row() {
    for movement in ["\x08", "\x1b[D"] {
        let mut t = term(8, 4);
        let input = format!("abcdefghX\r\x1b[?45h{movement}Y");
        for byte in input.bytes() {
            t.feed(&[byte]);
        }
        assert_eq!(t.row_text(0), "abcdefgY");
        assert_eq!(t.row_text(1), "X");
        assert!(t.pending_wrap());

        // 右端で折り返しを保留中なら、最初の 1 桁は保留の解除に使う。
        t.feed(movement.as_bytes());
        assert_eq!(t.cursor(), (0, 7));
        assert!(!t.pending_wrap());
        t.feed(movement.as_bytes());
        assert_eq!(t.cursor(), (0, 6));
        t.feed(b"\x1b[8GY\x1b[3D");
        assert_eq!(t.cursor(), (0, 5));
    }
}

#[test]
fn reverse_wrap_depends_on_both_modes_and_reset_clears_it() {
    let mut t = term(8, 4);
    t.feed(b"abcdefghX\r\x08\x1b[?45$p");
    assert_eq!(t.cursor(), (1, 0));
    assert_eq!(t.take_replies(), b"\x1b[?45;2$y");
    t.feed(b"\x1b[?45h\x1b[?7l\x1b[D\x1b[?45$p");
    assert_eq!(t.cursor(), (1, 0));
    assert_eq!(t.take_replies(), b"\x1b[?45;1$y");
    t.feed(b"\x1b[?7h\x1b[?45l\x08\x1b[?45$p");
    assert_eq!(t.cursor(), (1, 0));
    assert_eq!(t.take_replies(), b"\x1b[?45;2$y");
    t.feed(b"\x1b[?45h\x1b[?1049h\x1b[?1049l\x08");
    assert_eq!(t.cursor(), (0, 7));
    t.feed(b"\x1bc\x1b[?45$pabcdefgh\x08");
    assert_eq!(t.take_replies(), b"\x1b[?45;2$y");
    assert_eq!(t.cursor(), (0, 6));
}

#[test]
fn soft_reset_restores_wrap_modes_without_changing_mouse_or_paste() {
    // DECSTR 単独と、これを含む xterm-256color の初期化列（is2）。
    for reset in ["\x1b[!p", "\x1b[!p\x1b[?3;4l\x1b[4l\x1b>"] {
        let mut t = term(10, 3);
        t.feed(b"\x1b[?7l\x1b[?45;1000;2004h");
        t.feed(reset.as_bytes());
        t.feed(b"0123456789ABC\r\x08");
        assert_eq!(t.row_text(0), "0123456789");
        assert_eq!(t.row_text(1), "ABC");
        assert_eq!(t.cursor(), (1, 0));
        t.feed(b"\x1b[?7$p\x1b[?45$p\x1b[?1000$p\x1b[?2004$p");
        assert_eq!(
            t.take_replies(),
            b"\x1b[?7;1$y\x1b[?45;2$y\x1b[?1000;1$y\x1b[?2004;1$y"
        );
    }
}

#[test]
fn reverse_wrap_stops_at_hard_breaks_and_the_top_margin() {
    let mut t = term(8, 5);
    t.feed(b"\x1b[?45hhard\r\n12345678abcdefghX\x1b[10D");
    assert_eq!(t.cursor(), (1, 7));
    t.feed(b"\x1b[65535D");
    assert_eq!(t.cursor(), (1, 0));
    t.feed(b"\x1b[3;5r\x1b[4;1H\x1b[65535D");
    assert_eq!(t.cursor(), (2, 0));
    t.feed(b"\x08");
    assert_eq!(t.cursor(), (2, 0));

    // 右端の消去や行の挿入で折り返しの印が消えたら、上へ戻らない。
    for edit in ["\x1b[1;8H\x1b[K", "\x1b[2;1H\x1b[L"] {
        let mut t = wrapped();
        t.feed(edit.as_bytes());
        t.feed(b"\x1b[?45h\x1b[2;1H\x08");
        assert_eq!(t.cursor(), (1, 0));
    }
}

#[test]
fn reverse_wrap_counts_cells_and_respects_the_scrolled_row_order() {
    for (line, expected) in [("abcdef日", "abcdef Y"), ("abcdefg日", "abcdefgY")] {
        let mut t = term(8, 2);
        t.feed(b"\x1b[?45hfirst\r\n");
        t.feed(line.as_bytes());
        t.feed(b"X\r\x08");
        assert_eq!(t.cursor(), (0, 7));
        t.feed(b"Y");
        assert_eq!(t.row_text(0), expected);
        check_pads(&t);
        t.feed(b"\x1b[65535D");
        assert_eq!(t.cursor(), (0, 0));
    }
}
