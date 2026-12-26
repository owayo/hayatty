//! 折り返しの保留を、いつ解除するか。
//!
//! 右端のセルまで文字を書くと、カーソルは右端に残り、「次の文字で折り返す」という保留が付く。
//! 保留はカーソルの状態で、行に付く「次の行へ続く印」とは別である（印の決まりは soft_wrap.rs）。
//!
//! 解除する場面は、xterm に合わせる。
//!
//! - カーソルを上下に動かす操作（LF、VT、FF、IND、NEL、RI、CUU、CUD など）
//! - 画面と行の消去（ED、EL、ECH）
//! - 代替画面への出入り（47、1047、1049）
//!
//! カーソルの復元（DECRC）は、復元した位置がいまの画面の右端にあり、自動折り返しが有効なときに
//! だけ、保留を戻す。

use hayatty_vt::{HistoryConfig, Terminal};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

fn rows_of(t: &Terminal) -> Vec<String> {
    (0..t.rows()).map(|r| t.row_text(r)).collect()
}

/// 幅 4、4 行の画面の 2 行目に `abcd` と書いた状態。カーソルは 2 行目の右端で、保留している。
fn armed() -> Terminal {
    let mut t = term(4, 4);
    t.feed(b"\x1b[2;1Habcd");
    assert_eq!(t.cursor(), (1, 3));
    assert!(t.pending_wrap());
    t
}

/// セルの文字。
fn char_at(t: &Terminal, row: usize, col: usize) -> char {
    char::from_u32(t.row_cells(row)[col].codepoint()).unwrap_or('?')
}

#[test]
fn a_line_feed_cancels_the_pending_wrap() {
    // 幅 4 で abcd、LF、X と書く。X は、2 行目の右端のセルに入る。3 行目の先頭ではない。
    let mut t = term(4, 4);
    t.feed(b"abcd");
    assert!(t.pending_wrap());
    t.feed(b"\n");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (1, 3));
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcd", "   X", "", ""]);
    assert_eq!(t.cursor(), (1, 3));
    // 右端に書いたので、また保留になる。
    assert!(t.pending_wrap());
    // 折り返していないので、1 行目に「次の行へ続く印」は付かない。
    assert!(!t.row_meta(0).is_wrapped());

    // 保留を解除しない作りでは、X の前にもう一度折り返して、3 行目の先頭に入っていた。
    assert_eq!(t.row_text(2), "");
}

#[test]
fn moving_the_cursor_up_or_down_cancels_the_pending_wrap() {
    // 動かす操作と、動いた後のカーソルの位置。
    let cases: [(&[u8], (usize, usize)); 12] = [
        (b"\n", (2, 3)),
        (b"\x0b", (2, 3)),
        (b"\x0c", (2, 3)),
        (b"\x1bD", (2, 3)),
        (b"\x1bM", (0, 3)),
        (b"\x1bE", (2, 0)),
        (b"\x1b[A", (0, 3)),
        (b"\x1b[B", (2, 3)),
        (b"\x1b[E", (2, 0)),
        (b"\x1b[F", (0, 0)),
        (b"\x1b[3d", (2, 3)),
        (b"\x1b[1;4H", (0, 3)),
    ];
    for (seq, at) in cases {
        let mut t = armed();
        t.feed(seq);
        assert!(!t.pending_wrap(), "{seq:?}");
        assert_eq!(t.cursor(), at, "{seq:?}");
        // 次の文字は、カーソルのあるセルに入る。折り返さない。
        t.feed(b"X");
        assert_eq!(char_at(&t, at.0, at.1), 'X', "{seq:?}");
        assert_eq!(t.row_text(1), "abcd", "{seq:?}");
        assert_eq!(t.row_text(3), "", "{seq:?}");
        // 行の印は、付かない。
        assert!(
            (0..4).all(|r| !t.row_meta(r).is_wrapped()),
            "{seq:?}: {:?}",
            rows_of(&t)
        );
    }
}

#[test]
fn a_line_feed_that_cannot_move_still_cancels_the_pending_wrap() {
    // 最下行での LF。画面の全体がスクロールして、カーソルは最下行に残る。
    let mut t = term(4, 2);
    t.feed(b"\x1b[2;1Habcd\n");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (1, 3));
    assert_eq!(rows_of(&t), ["abcd", ""]);
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcd", "   X"]);

    // スクロール領域の下端での LF。領域がスクロールして、カーソルは下端に残る。
    let mut t = term(4, 4);
    t.feed(b"\x1b[1;2r\x1b[2;1Habcd\n");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (1, 3));
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcd", "   X", "", ""]);

    // スクロール領域の外の最下行での LF。カーソルは動かない。それでも、保留は解除する。
    let mut t = term(4, 4);
    t.feed(b"\x1b[1;2r\x1b[4;1Habcd\n");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (3, 3));
    t.feed(b"X");
    assert_eq!(t.row_text(3), "abcX");

    // 画面の先頭の行での、逆向きの改行。画面が下へスクロールして、カーソルは先頭の行に残る。
    let mut t = term(4, 3);
    t.feed(b"abcd\x1bM");
    assert!(!t.pending_wrap());
    assert_eq!(t.cursor(), (0, 3));
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["   X", "abcd", ""]);
}

#[test]
fn a_line_feed_in_new_line_mode_goes_to_the_start_of_the_next_row() {
    let mut t = term(4, 4);
    t.feed(b"\x1b[20habcd\nX");
    assert_eq!(rows_of(&t), ["abcd", "X", "", ""]);
    assert!(!t.row_meta(0).is_wrapped());
}

#[test]
fn cancelling_the_pending_wrap_does_not_touch_the_marks_of_the_rows() {
    // 1 行目から 2 行目へ、実際に折り返す。1 行目に印が付く。2 行目も右端まで書いて、保留にする。
    let mut t = term(4, 4);
    t.feed(b"abcdEFGH");
    assert!(t.row_meta(0).is_wrapped());
    assert!(!t.row_meta(1).is_wrapped());
    assert!(t.pending_wrap());
    // LF で保留を解除しても、前に付いた印は残る。新しい印は付かない。
    t.feed(b"\n");
    assert!(!t.pending_wrap());
    assert!(t.row_meta(0).is_wrapped());
    assert!(!t.row_meta(1).is_wrapped());
    assert_eq!(t.cursor(), (2, 3));
    // 行を消した場合は、印の決まり（行末までの消去で消す）に従う。保留とは関係が無い。
    let mut t = term(4, 4);
    t.feed(b"abcdEFGH\x1b[1;1H\x1b[1K");
    assert!(t.row_meta(0).is_wrapped());
}

#[test]
fn erasing_cancels_the_pending_wrap() {
    for seq in [
        "\x1b[K", "\x1b[0K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[0J", "\x1b[1J", "\x1b[2J",
        "\x1b[X", "\x1b[3X",
    ] {
        let mut t = armed();
        t.feed(seq.as_bytes());
        assert!(!t.pending_wrap(), "{seq:?}");
        assert_eq!(t.cursor(), (1, 3), "{seq:?}");
        // 消去の後に書く文字は、カーソルのあるセル（右端）に入る。次の行へは行かない。
        t.feed(b"X");
        assert_eq!(char_at(&t, 1, 3), 'X', "{seq:?}");
        assert_eq!(t.cursor(), (1, 3), "{seq:?}");
        assert_eq!(t.row_text(2), "", "{seq:?}");
        assert!(!t.row_meta(1).is_wrapped(), "{seq:?}");
    }
    // 履歴だけを消す指示（ED 3）は、画面にもカーソルにも触らない。保留は残る。
    let mut t = armed();
    t.feed(b"\x1b[3J");
    assert!(t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["", "abcd", "X", ""]);
    assert!(t.row_meta(1).is_wrapped());
    // 知らない番号の消去は、何もしない。
    let mut t = armed();
    t.feed(b"\x1b[7K\x1b[9J");
    assert!(t.pending_wrap());
}

#[test]
fn switching_screens_cancels_the_pending_wrap() {
    // 47 と 1047。入るときも、出るときも、保留を解除する。カーソルの位置は変わらない。
    for (enter, leave) in [("\x1b[?47h", "\x1b[?47l"), ("\x1b[?1047h", "\x1b[?1047l")] {
        let mut t = armed();
        t.feed(enter.as_bytes());
        assert!(t.alternate_screen());
        assert!(!t.pending_wrap(), "{enter:?}");
        assert_eq!(t.cursor(), (1, 3));
        // 代替画面の、カーソルのあるセルに入る。保留が残っていると、次の行の先頭に入る。
        t.feed(b"X");
        assert_eq!(rows_of(&t), ["", "   X", "", ""], "{enter:?}");
        assert!(t.pending_wrap());
        t.feed(leave.as_bytes());
        assert!(!t.alternate_screen());
        assert!(!t.pending_wrap(), "{leave:?}");
        t.feed(b"Y");
        assert_eq!(rows_of(&t), ["", "abcY", "", ""], "{leave:?}");
    }

    // 1049 は、入る前にカーソルを保存して、出た後に復元する。入った先では、保留は無い。
    let mut t = armed();
    t.feed(b"\x1b[?1049h");
    assert!(!t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["", "   X", "", ""]);
    // 出ると、保存したカーソルが戻る。保存したのは右端で保留していたときなので、保留も戻る。
    t.feed(b"\x1b[3;1H\x1b[?1049l");
    assert_eq!(t.cursor(), (1, 3));
    assert!(t.pending_wrap());
    t.feed(b"Y");
    assert_eq!(rows_of(&t), ["", "abcd", "Y", ""]);
    assert!(t.row_meta(1).is_wrapped());

    // すでに代替画面にいるときの「入る」指示は、切り替えない。保留も変えない。
    let mut t = term(4, 4);
    t.feed(b"\x1b[?47habcd\x1b[?47h");
    assert!(t.pending_wrap());
    // 主画面にいるときの「出る」指示も同じ。
    let mut t = term(4, 4);
    t.feed(b"abcd\x1b[?47l");
    assert!(t.pending_wrap());
}

#[test]
fn restoring_wrap_after_resizing_the_alternate_screen() {
    let mut t = term(4, 3);
    t.feed(b"abcd\x1b[?1049h\x1b[?7l");
    t.resize(4, 4);
    assert!(!t.pending_wrap());

    t.feed(b"\x1b[?7h\x1b[?1049l");
    assert_eq!(t.cursor(), (0, 3));
    assert!(t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcd", "X", "", ""]);
    assert!(t.row_meta(0).is_wrapped());
}

#[test]
fn returning_with_autowrap_disabled_after_an_alternate_screen_resize() {
    let mut t = term(4, 3);
    t.feed(b"abcd\x1b[?1049h\x1b[?7l");
    t.resize(4, 4);
    t.feed(b"\x1b[?1049l");
    assert_eq!(t.cursor(), (0, 3));
    assert!(!t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcX", "", "", ""]);
}

#[test]
fn widening_the_alternate_screen_moves_the_saved_cursor_off_the_edge() {
    let mut t = term(4, 3);
    t.feed(b"abcd\x1b[?1049h\x1b[?7l");
    t.resize(8, 3);
    t.feed(b"\x1b[?7h\x1b[?1049l");
    assert_eq!(t.cursor(), (0, 4));
    assert!(!t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcdX", "", ""]);
}

#[test]
fn resizing_the_visible_primary_screen_respects_autowrap() {
    // 幅を狭めて文字が右端まで埋まっても、自動折り返しが無効なら保留しない。
    let mut t = term(8, 3);
    t.feed(b"abcd\x1b[?7l");
    t.resize(4, 3);
    assert_eq!(t.cursor(), (0, 3));
    assert!(!t.pending_wrap());
    t.feed(b"X");
    assert_eq!(rows_of(&t), ["abcX", "", ""]);
}

#[test]
fn restoring_the_cursor_brings_the_pending_wrap_back_only_at_the_right_edge() {
    // 右端で保留したまま保存して、カーソルを動かして、復元する。保留も戻る。
    for (save, restore) in [
        ("\x1b7", "\x1b8"),
        ("\x1b[s", "\x1b[u"),
        ("\x1b[?1048h", "\x1b[?1048l"),
    ] {
        let mut t = armed();
        t.feed(format!("{save}\x1b[4;2H{restore}").as_bytes());
        assert_eq!(t.cursor(), (1, 3), "{save:?}");
        assert!(t.pending_wrap(), "{save:?}");
        t.feed(b"X");
        assert_eq!(rows_of(&t), ["", "abcd", "X", ""], "{save:?}");
    }

    // 保留していないときに保存したカーソルは、右端にあっても、保留を付けない。
    let mut t = term(4, 4);
    t.feed(b"abc\x1b[C\x1b7\x1b[3;1H\x1b8");
    assert_eq!(t.cursor(), (0, 3));
    assert!(!t.pending_wrap());

    // 保存した後に、画面を広げる。復元した位置は、行の途中になる。保留は戻さない。
    let mut t = armed();
    t.feed(b"\x1b7");
    t.resize(8, 4);
    t.feed(b"\x1b[4;1H\x1b8");
    assert_eq!(t.cursor(), (1, 3));
    assert!(!t.pending_wrap());
    // 次の文字は、カーソルのあるセルに入る。行の途中で折り返さない。
    t.feed(b"XY");
    assert_eq!(rows_of(&t), ["", "abcXY", "", ""]);

    // 保存した後に、行数だけを変える。復元した位置は、右端のままである。保留を戻す。
    let mut t = term(8, 4);
    t.feed(b"abcdefgh\x1b7");
    assert!(t.pending_wrap());
    t.resize(8, 5);
    t.feed(b"\x1b[5;1H\x1b8");
    assert_eq!(t.cursor(), (0, 7));
    assert!(t.pending_wrap());

    // 保存した後に、画面を狭める。保存した位置は、新しい右端に収める。右端なので、保留を戻す。
    let mut t = term(8, 4);
    t.feed(b"abcdefgh\x1b7");
    t.resize(6, 4);
    t.feed(b"\x1b[4;1H\x1b8");
    assert_eq!(t.cursor(), (0, 5));
    assert!(t.pending_wrap());

    // 自動折り返しを無効にした後は、戻さない。
    let mut t = armed();
    t.feed(b"\x1b7\x1b[?7l\x1b8");
    assert_eq!(t.cursor(), (1, 3));
    assert!(!t.pending_wrap());
    t.feed(b"X");
    assert_eq!(t.row_text(1), "abcX");
}

#[test]
fn the_pending_wrap_does_not_depend_on_how_the_input_is_split() {
    let inputs: [&[u8]; 8] = [
        b"abcd\nX\x0bY\x0cZ",
        b"abcd\x1bDX\x1bMY\x1bEZ",
        b"\x1b[2;1Habcd\x1b[KX\x1b[2;1Hwxyz\x1b[1JY",
        b"abcd\x1b[XQ\x1b[2JR",
        b"abcd\x1b[?1049hX\x1b[?1049lY",
        b"abcd\x1b[?47hefgh\x1b[?1047lZ",
        b"abcd\x1b7\x1b[3;2H\x1b8X\x1b[?7l\x1b8Y",
        b"\x1b[1;2r\x1b[4;1Habcd\nX\x1b[r\x1b[4;1Hwxyz\nY",
    ];
    for input in inputs {
        let mut whole = term(4, 4);
        whole.feed(input);
        let expected = whole.debug_dump();
        for cut in 0..=input.len() {
            let mut t = term(4, 4);
            t.feed(&input[..cut]);
            t.feed(&input[cut..]);
            assert!(
                t.debug_dump() == expected,
                "{:?} cut={cut}",
                String::from_utf8_lossy(input)
            );
        }
        let mut one = term(4, 4);
        for b in input {
            one.feed(std::slice::from_ref(b));
        }
        assert!(one.debug_dump() == expected);
    }
}
