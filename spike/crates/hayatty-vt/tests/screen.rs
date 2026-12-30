//! 画面とパーサの基本の動作。

mod common;

use common::Rng;
use hayatty_vt::style::attr;
use hayatty_vt::{Color, HistoryConfig, OSC_MAX_BYTES, Style, Terminal, WidthKind};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

fn style_at(t: &Terminal, row: usize, col: usize) -> Style {
    t.style_of(t.row_cells(row)[col])
}

#[test]
fn prints_text_and_moves_cursor() {
    let mut t = term(20, 5);
    t.feed(b"hello\r\nworld");
    assert_eq!(t.row_text(0), "hello");
    assert_eq!(t.row_text(1), "world");
    assert_eq!(t.cursor(), (1, 5));
}

#[test]
fn unwritten_cells_differ_from_written_spaces() {
    let mut t = term(20, 3);
    t.feed(b"ab  ");
    let row = t.row_cells(0);
    assert_eq!(row[2].codepoint(), 0x20);
    assert!(!row[2].is_unwritten());
    assert!(row[4].is_unwritten());
    // 書かれた空白は、行末にあっても取り出す。
    assert_eq!(t.row_text(0), "ab  ");
    // カーソルを右へ動かしただけのセルは、何も書かれていない。
    t.feed(b"\r\nab\x1b[5C");
    assert_eq!(t.row_text(1), "ab");
    // 間に挟まった、何も書かれていないセルは、空白として取り出す。
    t.feed(b"z");
    assert_eq!(t.row_text(1), "ab     z");
}

#[test]
fn autowrap_waits_for_the_next_character() {
    let mut t = term(5, 4);
    t.feed(b"abcde");
    // 右端まで書いても、まだ折り返さない。
    assert_eq!(t.cursor(), (0, 4));
    assert!(t.pending_wrap());
    assert!(!t.row_meta(0).is_wrapped());
    // 改行が来れば、折り返しは起きない。
    t.feed(b"\r\nfghij");
    assert_eq!(t.row_text(1), "fghij");
    assert!(!t.row_meta(0).is_wrapped());
    // 次の文字が来て、初めて折り返す。
    t.feed(b"k");
    assert!(t.row_meta(1).is_wrapped());
    assert_eq!(t.row_text(2), "k");
    assert_eq!(t.cursor(), (2, 1));
}

#[test]
fn rewriting_the_right_edge_clears_the_soft_wrap() {
    // 次の行へ続く印は、右端のセルを書き直すと消える。その後で折り返せば、また付く。
    // 決まりの全体は、tests/soft_wrap.rs で 1 つずつ確かめる。
    let mut t = term(5, 3);
    t.feed(b"abcdefg");
    assert!(t.row_meta(0).is_wrapped());
    t.feed(b"\x1b[1;1HABCDE\x1b[2;1H");
    assert!(!t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "ABCDE");
    assert_eq!(t.row_text(1), "fg");
    // 全角文字で右端を書き直した場合も同じ。
    let mut w = term(6, 3);
    w.feed("日本語日".as_bytes());
    assert!(w.row_meta(0).is_wrapped());
    w.feed("\x1b[1;1H端末幅\x1b[3;1H".as_bytes());
    assert!(!w.row_meta(0).is_wrapped());
    // 書き直した後に続けて書いて、折り返せば、また付く。
    t.feed(b"\x1b[1;1HABCDEF");
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(1), "Fg");
    // 右端の手前までの書き直しでは、消えない。
    t.feed(b"\x1b[1;1Hwxyz\x1b[3;1H");
    assert!(t.row_meta(0).is_wrapped());
    // 行末までを消すと、消える。
    t.feed(b"\x1b[1;3H\x1b[K");
    assert!(!t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "wx");
}

#[test]
fn autowrap_can_be_turned_off() {
    let mut t = term(5, 3);
    t.feed(b"\x1b[?7labcdefgh");
    // 折り返さないモードでは、残りの文字が最終桁に重なる。
    assert_eq!(t.row_text(0), "abcdh");
    assert_eq!(t.cursor(), (0, 4));
    assert!(!t.row_meta(0).is_wrapped());
    t.feed(b"\x1b[?7h\r\nabcdefgh");
    assert_eq!(t.row_text(1), "abcde");
    assert_eq!(t.row_text(2), "fgh");
    assert!(t.row_meta(1).is_wrapped());
}

#[test]
fn wide_characters_take_two_cells() {
    let mut t = term(10, 3);
    t.feed("aあb".as_bytes());
    let row = t.row_cells(0);
    assert_eq!(row[1].kind(), WidthKind::WideLeft);
    assert_eq!(row[1].codepoint(), 'あ' as u32);
    assert_eq!(row[2].kind(), WidthKind::WideRight);
    assert_eq!(row[3].codepoint(), 'b' as u32);
    assert_eq!(t.cursor(), (0, 4));
    assert_eq!(t.row_text(0), "aあb");
}

#[test]
fn wide_character_that_does_not_fit_leaves_one_cell_empty() {
    let mut t = term(6, 3);
    t.feed("abcdeあ".as_bytes());
    let m = t.row_meta(0);
    assert!(m.is_wrapped() && m.has_wide_pad());
    assert_eq!(t.row_cells(0)[5].kind(), WidthKind::WrapPad);
    assert_eq!(t.row_cells(1)[0].kind(), WidthKind::WideLeft);
    assert_eq!(t.row_text(0), "abcde");
    assert_eq!(t.row_text(1), "あ");
    assert_eq!(t.cursor(), (1, 2));
}

#[test]
fn overwriting_half_of_a_wide_character_clears_the_other_half() {
    let mut t = term(10, 2);
    t.feed("あい".as_bytes());
    // 「あ」の右半分に上書きすると、左半分も消える。
    t.feed(b"\x1b[1;2Hx");
    assert!(t.row_cells(0)[0].is_unwritten());
    assert_eq!(t.row_cells(0)[1].codepoint(), 'x' as u32);
    // 「い」の左半分に上書きすると、右半分も消える。
    t.feed(b"\x1b[1;3Hy");
    assert_eq!(t.row_cells(0)[2].codepoint(), 'y' as u32);
    assert!(t.row_cells(0)[3].is_unwritten());
    assert_eq!(t.row_text(0), " xy");
}

#[test]
fn control_characters() {
    let mut t = term(20, 3);
    t.feed(b"abc\x08\x08X\tY\rZ");
    assert_eq!(t.row_text(0), "ZXc     Y");
    t.feed(b"\x07\x00\x7f"); // BEL、NUL、DEL は何も起こさない
    assert_eq!(t.row_text(0), "ZXc     Y");
    assert_eq!(t.cursor(), (0, 1));
}

#[test]
fn dec_special_graphics_switch_between_g0_and_g1() {
    let input = b"\x1b(0lqk\x1b(Blqk\x1b)0x\x0ex\x0fx\x0emqj\x1b)Bmqj";
    for chunk in [input.len(), 1] {
        let mut t = term(20, 2);
        for part in input.chunks(chunk) {
            t.feed(part);
        }
        assert_eq!(t.row_text(0), "┌─┐lqkx│x└─┘mqj");
        assert_eq!(t.cursor(), (0, 15));
        assert_eq!(t.unhandled().iter().count(), 0);
    }
}

#[test]
fn dec_special_graphics_in_g2_and_g3_survive_every_split() {
    for (input, expected) in [
        ("\x1b*0\x1bNqq", "─q"),
        ("\x1b+0\x1bOxx", "│x"),
        ("\x1b*0\x1bnlqk\x0eq\x0fq", "┌─┐qq"),
        ("\x1b+0\x1bolqk\x0f!", "┌─┐!"),
        ("\x1b*0\x1bnq\x1bOqq\x1b*Bq", "─q─q"),
        ("\x1b+0\x1boq\x1bNqq\x1b+Bq", "─q─q"),
        ("\x1b)0\x0e\x1bNqq\x0fq", "q─q"),
        ("\x1b*0\x1bN\x1b[31mq\x1b[2bq", "───q"),
        ("\x1b*0\x1bN\x1bOqq", "qq"),
    ] {
        let bytes = input.as_bytes();
        for split in 0..=bytes.len() {
            let mut t = term(20, 2);
            t.feed(&bytes[..split]);
            t.feed(&bytes[split..]);
            assert_eq!(t.row_text(0), expected, "{input:?} at {split}");
            assert_eq!(t.cursor(), (0, expected.chars().count()));
            assert_eq!(t.unhandled().iter().count(), 0);
        }
    }
}

#[test]
fn utf8_consumes_the_single_shift_even_for_combining_marks() {
    for text in ["é", "日本", "👩", "\u{301}", "\u{3099}"] {
        let input = format!("\x1b*0a\x1bN{text}q\x1bn\x1bO{text}q");
        for split in 0..=input.len() {
            let mut t = term(20, 2);
            t.feed(&input.as_bytes()[..split]);
            t.feed(&input.as_bytes()[split..]);
            assert_eq!(
                t.row_text(0),
                format!("a{text}q{text}─"),
                "{text:?} at {split}"
            );
        }
    }
}

#[test]
fn g2_and_g3_restore_with_the_cursor_and_reset_to_ascii() {
    let mut t = term(20, 2);
    // G2 は罫線、G3 は ASCII。次の 1 文字だけ G3 を使う状態で保存する。
    t.feed(b"\x1b*0\x1bn\x1bO\x1b7q\x1b*B\x1b+0\x1bo\x1b8qq");
    assert_eq!(t.row_text(0), "q─");
    for reset in [b"\x1bc".as_slice(), b"\x1b[!p"] {
        let mut t = term(20, 2);
        t.feed(b"\x1b*0\x1b+0\x1bn\x1bO");
        t.feed(reset);
        t.feed(b"q\x1bnq\x1boq");
        assert_eq!(t.row_text(0), "qqq");
    }
}

#[test]
fn dec_special_graphics_keep_their_cells_across_wrap_history_and_copy() {
    for chunk in [1, usize::MAX] {
        let mut t = term(4, 2);
        for bytes in b"\x1b+0\x1bolqqk\x0f\x1bOxx".chunks(chunk) {
            t.feed(bytes);
        }
        assert!(t.row_meta(0).is_wrapped());
        assert_eq!(t.cursor(), (1, 2));
        assert!(
            t.row_cells(0)
                .iter()
                .all(|cell| cell.kind() == WidthKind::Narrow)
        );
        let start = t.text_pos_of(0, 0);
        let end = t.text_pos_of(1, 2);
        assert_eq!(t.extract_text(start, end), "┌──┐│x");
        t.feed(b"\r\n\r\n");
        assert_eq!(t.history_mut().line_text(0).as_deref(), Some("┌──┐│x"));
        assert_eq!(t.extract_text(start, end), "┌──┐│x");
    }
}

#[test]
fn dec_special_graphics_after_two_byte_letters_survive_every_split() {
    let input = "\x1b(0éΩlqkЯx日\x1b(Bélqk".as_bytes();
    for split in 0..=input.len() {
        let mut t = term(20, 2);
        t.feed(&input[..split]);
        t.feed(&input[split..]);
        assert_eq!(t.row_text(0), "éΩ┌─┐Я│日élqk", "split {split}");
        assert_eq!(t.cursor(), (0, 13));
    }
}

#[test]
fn dec_special_graphics_use_one_cell_per_byte() {
    let mut t = term(40, 2);
    t.feed(b"\x1b(0\x1b[31mA^_\x60abcdefghijklmnopqrstuvwxyz{|}~");
    let expected = "A^ ◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·";
    assert_eq!(t.row_text(0), expected);
    assert_eq!(t.cursor(), (0, expected.chars().count()));
    for (col, ch) in expected.chars().enumerate() {
        assert_eq!(t.row_cells(0)[col].kind(), WidthKind::Narrow);
        assert_eq!(hayatty_vt::width::char_width(ch), 1);
        assert_eq!(style_at(&t, 0, col).fg, Color::indexed(1));
    }
}

#[test]
fn dec_special_graphics_are_saved_with_the_cursor_and_reset_by_ris() {
    let mut t = term(20, 2);
    // G1 を選択したまま保存し、両方の文字集合と選択を変えてから戻す。
    t.feed(b"\x1b)0\x0e\x1b7\x1b)B\x1b(0\x0f\x1b8q\x0fq");
    assert_eq!(t.row_text(0), "─q");
    // G0 と G1、現在の選択と保存先のすべてを初期化する。
    t.feed(b"\x1b(0\x0e\x1bcq\x1b(0q\x0eq");
    assert_eq!(t.row_text(0), "q─q");
    t.feed(b"\x1b8q\x1b(0q\x0eq");
    assert_eq!(t.row_text(0), "q─q");
}

#[test]
fn dec_special_graphics_are_saved_separately_on_the_alternate_screen() {
    let mut t = term(20, 2);
    t.feed(b"\x1b(0\x1b[?1049h\x1b(B\x1b7\x1b(0\x1b8q");
    assert_eq!(t.row_text(0), "q");
    t.feed(b"\x1b[?1049lq");
    assert_eq!(t.row_text(0), "─");
}

#[test]
fn dec_special_graphics_repeat_the_printed_character_across_charset_changes() {
    let mut t = term(6, 3);
    t.feed(b"q\x1b(0\x1b[2bq\x1b(B\x1b[2b");
    assert_eq!(t.row_text(0), "qqq───");
    assert!(t.pending_wrap());
    t.feed(b"\r\n\x1b[?7l\x1b(0lqqqqqqk");
    assert_eq!(t.row_text(1), "┌────┐");
}

#[test]
fn sgr_colors_and_attributes() {
    let mut t = term(40, 3);
    t.feed(b"\x1b[31ma\x1b[1;4;48;5;200mb\x1b[38;2;10;20;30mc\x1b[0md");
    assert_eq!(
        style_at(&t, 0, 0),
        Style {
            fg: Color::indexed(1),
            ..Style::default()
        }
    );
    let b = style_at(&t, 0, 1);
    assert_eq!(b.fg, Color::indexed(1));
    assert_eq!(b.bg, Color::indexed(200));
    assert_eq!(b.attrs, attr::BOLD | attr::UNDERLINE);
    assert_eq!(style_at(&t, 0, 2).fg, Color::rgb(10, 20, 30));
    assert_eq!(style_at(&t, 0, 3), Style::default());
    // 同じスタイルのセルは、同じ番号を指す。
    t.feed(b"\x1b[31mx\x1b[0m \x1b[31my");
    let row = t.row_cells(0);
    assert_eq!(row[4].style(), row[6].style());
    assert_eq!(row[4].style(), row[0].style());
    assert_eq!(row[5].style(), 0);
}

#[test]
fn sgr_variants() {
    let mut t = term(40, 3);
    // 明るい色、反転、斜体、属性ごとの解除。
    t.feed(b"\x1b[93;104;3;7ma\x1b[23;27mb\x1b[39;49mc");
    let a = style_at(&t, 0, 0);
    assert_eq!((a.fg, a.bg), (Color::indexed(11), Color::indexed(12)));
    assert_eq!(a.attrs, attr::ITALIC | attr::REVERSE);
    assert_eq!(style_at(&t, 0, 1).attrs, 0);
    assert_eq!(style_at(&t, 0, 2), Style::default());
    // コロン区切りの形。色空間の欄は、あってもなくてもよい。
    t.feed(b"\r\n\x1b[38:2::1:2:3md\x1b[48:2:4:5:6me\x1b[38:5:99mf\x1b[4:3mg\x1b[4:0mh\x1b[m");
    assert_eq!(style_at(&t, 1, 0).fg, Color::rgb(1, 2, 3));
    assert_eq!(style_at(&t, 1, 1).bg, Color::rgb(4, 5, 6));
    assert_eq!(style_at(&t, 1, 2).fg, Color::indexed(99));
    assert_ne!(style_at(&t, 1, 3).attrs & attr::UNDERLINE, 0);
    assert_eq!(style_at(&t, 1, 4).attrs & attr::UNDERLINE, 0);
    // パラメータの無い SGR は、全部を既定に戻す。
    t.feed(b"i");
    assert_eq!(style_at(&t, 1, 5), Style::default());
    // 形の崩れた色指定でも、止まらない。
    t.feed(b"\x1b[38;5m\x1b[38;2;1mj\x1b[38;9;1;2;3mk");
    assert_eq!(t.row_text(1), "defghijk");
}

#[test]
fn cursor_movement() {
    let mut t = term(10, 5);
    t.feed(b"\x1b[3;4Ha");
    assert_eq!(t.cursor(), (2, 4));
    t.feed(b"\x1b[Ab\x1b[2Bc\x1b[3Dd\x1b[2Ce");
    assert_eq!(t.row_text(1), "    b");
    assert_eq!(t.row_text(3), "   d ce");
    // 範囲の外へは出ない。
    t.feed(b"\x1b[99A\x1b[99D");
    assert_eq!(t.cursor(), (0, 0));
    t.feed(b"\x1b[99B\x1b[99C");
    assert_eq!(t.cursor(), (4, 9));
    t.feed(b"\x1b[H");
    assert_eq!(t.cursor(), (0, 0));
    t.feed(b"\x1b[2;99H\x1b[99;2f");
    assert_eq!(t.cursor(), (4, 1));
}

#[test]
fn erase_in_line_and_display() {
    let mut t = term(10, 4);
    t.feed(b"0123456789\r\nabcdefghij\r\nABCDEFGHIJ\r\nklmnopqrst");
    t.feed(b"\x1b[2;4H\x1b[K");
    assert_eq!(t.row_text(1), "abc");
    t.feed(b"\x1b[3;4H\x1b[1K");
    assert_eq!(t.row_text(2), "    EFGHIJ");
    t.feed(b"\x1b[1;1H\x1b[2K");
    assert_eq!(t.row_text(0), "");
    assert!(t.row_cells(0).iter().all(|c| c.is_unwritten()));
    t.feed(b"\x1b[3;6H\x1b[J");
    assert_eq!(t.row_text(2), "    E");
    assert_eq!(t.row_text(3), "");
    t.feed(b"\x1b[2J");
    for r in 0..4 {
        assert_eq!(t.row_text(r), "");
    }
}

#[test]
fn erase_to_end_of_line_clears_the_soft_wrap_flag() {
    let mut t = term(5, 4);
    t.feed(b"abcdefg");
    assert!(t.row_meta(0).is_wrapped());
    // 行の途中から行末までを消すと、次の行へ続く印も消える。
    t.feed(b"\x1b[1;3H\x1b[K");
    assert!(!t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(0), "ab");
}

#[test]
fn shrinking_height_keeps_the_cursor_above_a_long_list() {
    for up in [8, 11, 15] {
        let mut t = term(60, 20);
        for i in 0..30 {
            t.feed(format!("line {i:05}\r\n").as_bytes());
        }
        t.feed(format!("\x1b[{up}A").as_bytes());
        let line = 30 - up;
        t.resize(60, 8);
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.row_text(0), format!("line {line:05}"));
        assert_eq!(t.row_text(7), format!("line {:05}", line + 7));
        assert_eq!(t.history().line_count(), line);
        t.feed(b"X");
        assert_eq!(t.row_text(0), format!("Xine {line:05}"));
    }
}

#[test]
fn shrinking_height_scrolls_only_as_far_as_needed() {
    let mut t = term(10, 8);
    t.feed(b"one\r\ntwo\r\nprompt");
    t.resize(10, 5);
    assert_eq!(t.cursor(), (2, 6));
    assert_eq!(t.history().line_count(), 0);

    t.feed(b"\r\nitem\x1b[3;7H");
    t.resize(10, 3);
    assert_eq!(t.cursor(), (1, 6));
    assert_eq!(t.history().line_count(), 1);
    assert_eq!(t.row_text(0), "two");
    assert_eq!(t.row_text(1), "prompt");
    assert_eq!(t.row_text(2), "item");
}

#[test]
fn shrinking_height_keeps_the_cursor_inside_a_wrapped_line() {
    for (cols, col, first, second) in [
        (8, 2, "89Xbcdef", "ghijklmn"),
        (6, 4, "6789Xb", "cdefgh"),
        (10, 0, "Xbcdefghij", "klmnopqrs"),
    ] {
        let mut t = term(8, 8);
        t.feed(b"before\r\n0123456789abcdefghijklmnopqrs\r\nfoo\r\nbar\x1b[3;3H");
        let pos = t.cursor_position();
        t.resize(cols, 2);
        assert_eq!(t.cursor(), (0, col));
        assert_eq!(t.cursor_position(), pos);
        t.feed(b"X");
        assert_eq!(t.row_text(0), first);
        assert_eq!(t.row_text(1), second);
        assert!(t.row_meta(0).joins_next());
        assert!(!t.row_meta(1).continues());
    }
}

#[test]
fn shrinking_height_stops_before_a_wide_character_would_wrap_off_screen() {
    let mut t = term(12, 3);
    t.feed("abcd日本語\r".as_bytes());
    t.resize(5, 1);
    assert_eq!(t.row_text(0), "abcd");
    assert!(!t.row_meta(0).continues());
    assert!(!t.row_meta(0).has_wide_pad());
    assert_eq!(t.history().line_count(), 0);
}

#[test]
fn narrowing_without_shrinking_height_keeps_the_whole_line() {
    let mut t = term(20, 3);
    t.feed(b"abcdefghijklmnopqrst\r");
    t.resize(4, 3);
    assert_eq!(
        t.logical_line_text(0).as_deref(),
        Some("abcdefghijklmnopqrst")
    );
}

#[test]
fn changing_height_keeps_erased_backgrounds_on_screen_only() {
    let mut t = term(10, 3);
    t.feed(b"\x1b[41mab\x1b[K\x1b[m\r\n> \x1b[42m\x1b[K\x1b[m");
    for rows in [4, 2] {
        t.resize(10, rows);
        assert_eq!(t.cursor(), (1, 2));
        assert_eq!(t.row_text(0), "ab");
        assert!(t.row_cells(0)[9].is_unwritten());
        assert_eq!(style_at(&t, 0, 9).bg, Color::indexed(1));
        assert_eq!(style_at(&t, 1, 9).bg, Color::indexed(2));
    }
    t.resize(10, 1);
    assert_eq!(t.history().line_count(), 1);
    assert_eq!(t.logical_line_text(0).as_deref(), Some("ab"));
    assert_eq!(t.row_text(0), "> ");
    assert_eq!(style_at(&t, 0, 9).bg, Color::indexed(2));
}

#[test]
fn changing_height_keeps_blank_backgrounds_without_scrolling_the_cursor() {
    let mut t = term(10, 4);
    t.feed(b"prompt\x1b[44m\x1b[J\x1b[m");
    for rows in [5, 2] {
        t.resize(10, rows);
        assert_eq!(t.cursor(), (0, 6));
        assert_eq!(t.row_text(0), "prompt");
        assert_eq!(t.history().line_count(), 0);
        for row in 1..rows.min(4) {
            assert_eq!(t.row_text(row), "");
            assert_eq!(style_at(&t, row, 9).bg, Color::indexed(4));
        }
    }
}

#[test]
fn reflow_still_omits_erased_cells_from_the_end_of_a_line() {
    let mut t = term(5, 3);
    t.feed(b"abcdefg\x1b[41m\x1b[K\x1b[m\r\nxy\x1b[42m\x1b[K\x1b[m");
    t.resize(5, 4);
    assert!(t.row_meta(0).is_wrapped());
    assert_eq!(t.row_text(1), "fg");
    assert_eq!(style_at(&t, 1, 4), Style::default());
    t.resize(8, 4);
    assert_eq!(t.row_text(0), "abcdefg");
    assert_eq!(t.row_text(1), "xy");
    assert_eq!(style_at(&t, 1, 4), Style::default());
}

#[test]
fn erase_uses_background_color() {
    let mut t = term(8, 2);
    t.feed(b"abc\x1b[44m\x1b[K\x1b[0m");
    let cell = t.row_cells(0)[5];
    // 背景色つきで消したセルは、色を持つが、文字は書かれていない。
    assert!(cell.is_unwritten());
    let background = Style {
        bg: Color::indexed(4),
        ..Style::default()
    };
    assert_eq!(t.style_of(cell), background);
    assert_eq!(t.row_text(0), "abc");

    // 文字にも色や太字が付いていれば、消去したセルには背景色だけを残す。
    t.feed(b"\x1b[1;31;44mx\x1b[K");
    assert_eq!(style_at(&t, 0, 3).fg, Color::indexed(1));
    assert_eq!(style_at(&t, 0, 4), background);
}

#[test]
fn scrolling_rotates_rows_without_losing_content() {
    let mut t = term(10, 4);
    for i in 0..10 {
        t.feed(format!("line{i}\r\n").as_bytes());
    }
    assert_eq!(t.row_text(0), "line7");
    assert_eq!(t.row_text(1), "line8");
    assert_eq!(t.row_text(2), "line9");
    assert_eq!(t.row_text(3), "");
    assert_eq!(t.cursor(), (3, 0));
    assert_eq!(t.history().line_count(), 7);
    assert_eq!(t.history_mut().line_text(0).unwrap(), "line0");
    assert_eq!(t.history_mut().line_text(6).unwrap(), "line6");
}

#[test]
fn scroll_region_and_reverse_index() {
    let mut t = term(10, 5);
    t.feed(b"a\r\nb\r\nc\r\nd\r\ne");
    // 2〜4 行目だけをスクロール領域にする。
    t.feed(b"\x1b[2;4r\x1b[4;1H\n");
    assert_eq!(
        (0..5).map(|r| t.row_text(r)).collect::<Vec<_>>(),
        vec!["a", "c", "d", "", "e"]
    );
    // 領域の上端での逆向きの改行は、領域を下へずらす。
    t.feed(b"\x1b[2;1H\x1bM");
    assert_eq!(
        (0..5).map(|r| t.row_text(r)).collect::<Vec<_>>(),
        vec!["a", "", "c", "d", "e"]
    );
    // 領域が画面の上端から始まらないので、履歴には入らない。
    assert_eq!(t.history().line_count(), 0);
    // SU と SD。
    t.feed(b"\x1b[r\x1b[2S");
    assert_eq!(
        (0..5).map(|r| t.row_text(r)).collect::<Vec<_>>(),
        vec!["c", "d", "e", "", ""]
    );
    assert_eq!(t.history().line_count(), 2);
    t.feed(b"\x1b[1T");
    assert_eq!(
        (0..5).map(|r| t.row_text(r)).collect::<Vec<_>>(),
        vec!["", "c", "d", "e", ""]
    );
}

#[test]
fn osc_is_consumed_and_capped() {
    let mut t = term(20, 3);
    t.feed(b"a\x1b]0;title\x07b\x1b]2;other\x1b\\c");
    assert_eq!(t.row_text(0), "abc");
    assert_eq!(t.counters().osc_accepted, 2);
    // 上限を超える OSC は全体を捨てる。画面には何も出ない。
    let mut long = b"\x1b]52;c;".to_vec();
    long.extend(std::iter::repeat_n(b'A', OSC_MAX_BYTES + 100));
    long.extend_from_slice(b"\x07d");
    t.feed(&long);
    assert_eq!(t.row_text(0), "abcd");
    assert_eq!(t.counters().osc_dropped, 1);
    assert_eq!(t.counters().osc_accepted, 2);
    // 終端の無いまま別のシーケンスが始まったら、OSC は打ち切る。
    t.feed(b"\x1b]0;broken\x1b[31me");
    assert_eq!(t.row_text(0), "abcde");
    assert_eq!(t.style_of(t.row_cells(0)[4]).fg, Color::indexed(1));
}

#[test]
fn unknown_sequences_are_ignored() {
    let mut t = term(30, 3);
    // DCS、APC、PM、SOS、知らない CSI、文字集合の指定、知らない ESC。
    t.feed(b"a\x1bP1$r0m\x1b\\b\x1b_apc\x1b\\c\x1b^pm\x1b\\d\x1bXsos\x1b\\e");
    t.feed(b"\x1b[?2026hf\x1b[>4;2mg\x1b[5 qh\x1b(Bi\x1b=j\x1b[1;2;3;4;5;6zk");
    assert_eq!(t.row_text(0), "abcdefghijk");
    // パラメータが多すぎても、値が大きすぎても、止まらない。
    let many = format!("\x1b[{}m", vec!["1"; 200].join(";"));
    t.feed(many.as_bytes());
    t.feed(b"\x1b[99999999999999999999;1Hl");
    assert_eq!(t.cursor().0, 2);
    // CSI の途中の C0 制御文字は、その場で実行する。
    t.feed(b"\x1b[1;1Hxy\x1b[3\r1mz");
    assert_eq!(t.row_text(0), "zycdefghijk");
    // CAN は、シーケンスを打ち切る。
    t.feed(b"\x1b[31\x18m");
    assert_eq!(t.row_text(0), "zmcdefghijk");
}

#[test]
fn invalid_utf8_becomes_replacement_characters() {
    let mut t = term(40, 3);
    // 続きだけのバイト、長すぎる符号化、途中で切れた文字、サロゲート、範囲外。
    t.feed(b"a\x80b\xc0\xafc\xe3\x81d\xed\xa0\x80e\xf5f\xf0\x9f\x98g");
    assert_eq!(
        t.row_text(0),
        "a\u{FFFD}b\u{FFFD}\u{FFFD}c\u{FFFD}d\u{FFFD}\u{FFFD}\u{FFFD}e\u{FFFD}f\u{FFFD}g"
    );
    // 正しい 2、3、4 バイトの文字。
    t.feed("\r\né漢😀".as_bytes());
    assert_eq!(t.row_text(1), "é漢😀");
}

#[test]
fn combining_characters_attach_to_the_previous_cell() {
    let mut t = term(10, 3);
    t.feed("e\u{0301}x か\u{3099}".as_bytes());
    assert!(t.row_cells(0)[0].is_cluster());
    assert_eq!(t.cell_text(0, 0), "e\u{0301}");
    assert_eq!(t.cell_text(0, 3), "か\u{3099}");
    assert_eq!(t.cursor(), (0, 5));
    assert_eq!(t.row_text(0), "e\u{0301}x か\u{3099}");
    // 右端に書いた直後（折り返しを保留している間）でも、同じセルに付く。
    t.feed("\r\n123456789o\u{0308}".as_bytes());
    assert_eq!(t.cell_text(1, 9), "o\u{0308}");
    assert!(t.pending_wrap());
}

#[test]
fn dirty_rows_are_tracked() {
    let mut t = term(10, 4);
    assert!(t.take_dirty_rows().is_empty());
    t.feed(b"a\r\n\r\nb");
    assert_eq!(t.take_dirty_rows(), vec![0, 2]);
    assert!(t.take_dirty_rows().is_empty());
    t.feed(b"\x1b[1;1H\x1b[K");
    assert_eq!(t.take_dirty_rows(), vec![0]);
    // スクロールは、行ごとの印ではなく世代の番号で知らせる。
    let before = t.scroll_generation();
    t.feed(b"\x1b[4;1H\n");
    assert_ne!(t.scroll_generation(), before);
}

#[test]
fn style_table_is_compacted_when_it_grows() {
    let mut t = term(20, 4);
    // 1 文字ごとに違う色を使い続けても、表は画面の大きさで頭打ちになる。
    for i in 0..20_000u32 {
        let (r, g, b) = (i & 0xFF, (i >> 8) & 0xFF, 7);
        t.feed(format!("\x1b[38;2;{r};{g};{b}mx").as_bytes());
    }
    assert!(t.counters().style_compactions > 0);
    assert!(t.style_count() < 4096, "styles={}", t.style_count());
    // 詰め直した後も、画面のセルは正しいスタイルを指す。
    let (row, col) = t.cursor();
    // 右端に書いた直後は、カーソルが最後に書いたセルの上にいる。
    let last_col = if t.pending_wrap() { col } else { col - 1 };
    let last = t.style_of(t.row_cells(row)[last_col]);
    let i = 20_000u32 - 1;
    assert_eq!(
        last.fg,
        Color::rgb((i & 0xFF) as u8, ((i >> 8) & 0xFF) as u8, 7)
    );
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(0xBAD5EED);
    for round in 0..300 {
        let mut t = Terminal::new(
            rng.range(2, 40),
            rng.range(1, 12),
            HistoryConfig {
                block_bytes: 512,
                ..HistoryConfig::with_budget(64 * 1024)
            },
        );
        let len = rng.range(1, 4000);
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            match rng.below(6) {
                // 制御文字とエスケープシーケンスの材料を多めに混ぜる。
                0 => data.push(rng.below(256) as u8),
                1 => data.extend_from_slice(b"\x1b["),
                2 => data.push(*rng.pick(b"0123456789;:?>!$ \"'mHJKABCDrSTXhlfdGEF")),
                3 => data.push(*rng.pick(&[
                    0x1B, b']', b'P', b'\\', 0x07, 0x18, b'\r', b'\n', 0x08, b'\t',
                ])),
                4 => data.extend_from_slice("日本語😀e\u{0301}".as_bytes()),
                _ => data.push(b' ' + rng.below(95) as u8),
            }
        }
        // 途中で大きさも変える。
        let cut = rng.below(data.len());
        t.feed(&data[..cut]);
        t.resize(rng.range(1, 50), rng.range(1, 14));
        t.feed(&data[cut..]);
        let dump = t.debug_dump();
        assert!(!dump.is_empty(), "round={round}");
    }
}

#[test]
fn widths_of_the_samples_used_in_the_pseudoconsole_probe() {
    // 疑似コンソールの調査（RESULTS-pty.md）で使った文字を書いて、カーソルが進む桁数を見る。
    // 書記素モードを解除して、文字を 1 つずつ幅の表で引く。値は、同梱版の
    // 疑似コンソールに幅の指定 0x10 を付けたときの値と同じである。
    let samples: [(&str, usize); 18] = [
        ("a", 1),
        ("漢", 2),
        ("あ", 2),
        ("ｶ", 1),
        ("○", 1),
        ("■", 1),
        ("…", 1),
        ("─", 1),
        ("°", 1),
        ("α", 1),
        ("д", 1),
        ("①", 1),
        ("😀", 2),
        ("❤\u{FE0F}", 1),
        ("👨\u{200D}👩\u{200D}👧", 6),
        ("🇯🇵", 2),
        ("e\u{0301}", 1),
        ("か\u{3099}", 2),
    ];
    for (text, width) in samples {
        let mut t = term(40, 3);
        t.feed(b"\x1b[?2027l");
        t.feed(text.as_bytes());
        assert_eq!(t.cursor(), (0, width), "{text:?}");
    }
}

#[test]
fn palette_storage_is_bounded_and_does_not_affect_default_style() {
    let mut t = term(20, 4);
    let initial = t.screen_allocated_bytes();
    t.feed(b"\x1b]11;#abcdef\x07");
    let one = t.screen_allocated_bytes();
    assert_eq!(one - initial, 259 * size_of::<Color>());
    for i in 0..=255 {
        t.feed(format!("\x1b]4;{i};#123456\x07").as_bytes());
        assert_eq!(t.palette().indexed(i), 0x123456);
    }
    t.feed(b"\x1b]10;#ff0000;#00ff00;#0000ff\x07");
    assert_eq!(t.screen_allocated_bytes(), one);
    t.feed(b"\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07");
    assert_eq!(t.screen_allocated_bytes(), initial);
    t.feed(b"\x1b[41m\x1b[mX\x1b[K");
    assert_eq!(t.row_cells(0)[0].style(), 0);
    assert_eq!(t.row_cells(0)[1], hayatty_vt::Cell::EMPTY);
}

// Text drawn with a different pair of colors in every cell, as image viewers do.
fn picture(cols: usize, rows: usize) -> String {
    let mut out = String::from("\x1b[H");
    for i in 0..cols * rows {
        let (r, g, b) = (i % 251, i / 251 % 251, i * 7 % 251);
        out += &format!("\x1b[38;2;{r};{g};{b};48;2;{b};{r};{g}m▀");
    }
    out + "\x1b[0m"
}

#[test]
fn trimming_returns_the_styles_of_a_picture_that_left_the_screen() {
    for (cols, rows) in [(120, 40), (280, 76)] {
        let mut t = Terminal::new(cols, rows, HistoryConfig::default());
        let fresh = t.screen_allocated_bytes();
        t.feed(picture(cols, rows).as_bytes());
        assert!(t.style_count() > 4000 && t.holds_spare_memory());
        // The picture is still visible, so its colors have to stay.
        let before: Vec<_> = (0..rows)
            .map(|r| {
                t.row_cells(r)
                    .iter()
                    .map(|c| t.styles().get(c.style()))
                    .collect::<Vec<_>>()
            })
            .collect();
        t.trim();
        let compactions = t.counters().style_compactions;
        t.trim();
        assert_eq!(t.counters().style_compactions, compactions);
        for (row, styles) in before.iter().enumerate() {
            let now = t.row_cells(row).iter().map(|c| t.styles().get(c.style()));
            assert!(now.eq(styles.iter().copied()), "row {row}");
        }
        t.feed(b"\x1b[0m\x1b[2J\x1b[H\x1b[32mgreen\x1b[0m and \x1b[1;44mbold");
        t.trim();
        assert!(t.style_count() < 16, "{}", t.style_count());
        assert!(t.screen_allocated_bytes() - fresh < 2048);
        assert!(!t.holds_spare_memory());
        // Output continues with the style that was current.
        t.feed(b" blue\x1b[K\r\nnext");
        assert_eq!(t.row_text(0).trim_end(), "green and bold blue");
        let style = |row, col: usize| t.styles().get(t.row_cells(row)[col].style());
        assert_eq!(style(0, 0).fg, style(0, 4).fg);
        assert_ne!(style(0, 0).fg, style(0, 6).fg);
        assert_eq!(style(0, 11), style(0, 17));
        assert_eq!(style(0, 11).bg, style(1, 2).bg);
        assert_eq!(style(0, 30).bg, style(0, 11).bg);
    }
}

#[test]
fn a_picture_that_stays_is_not_examined_every_time_output_stops() {
    let (cols, rows) = (120, 40);
    let mut t = Terminal::new(cols, rows, HistoryConfig::default());
    t.feed(picture(cols, rows).as_bytes());
    t.trim();
    assert!(t.style_count() > 4000);
    // Echoes, a spinner and line editing destroy too few cells to matter.
    for part in [
        "a",
        "\x1b[Kb",
        "\x1b[38;5;9m*\x1b[m\x1b[D",
        "\x1b[2@",
        "\x1b[2P",
    ]
    .repeat(20)
    {
        t.feed(part.as_bytes());
        assert!(!t.holds_spare_memory(), "{part:?}");
    }
    let compactions = t.counters().style_compactions;
    t.trim();
    assert_eq!(t.counters().style_compactions, compactions);

    // Every way to lose the picture makes another look worthwhile. None of them
    // adds a style, and most take only a few bytes.
    let plain = "x".repeat(cols * rows);
    let each_row = |edit: &str| -> String {
        let row = |r| format!("\x1b[{r}H\x1b[{cols}{edit}");
        (1..=rows).map(row).collect()
    };
    let (insert, delete) = (each_row("@"), each_row("P"));
    let (scroll, overwrite) = ("\r\n".repeat(rows), format!("\x1b[H{plain}"));
    for (name, bytes) in [
        ("erase", "\x1b[2J"),
        ("erase below", "\x1b[H\x1b[J"),
        ("reset", "\x1bc"),
        ("scroll up", "\x1b[40S"),
        ("scroll down", "\x1b[40T"),
        ("delete lines", "\x1b[H\x1b[40M"),
        ("line feeds", &scroll),
        ("text", &overwrite),
        ("repeat", "\x1b[Hx\x1b[4799b"),
        ("insert characters", &insert),
        ("delete characters", &delete),
    ] {
        let mut t = Terminal::new(cols, rows, HistoryConfig::default());
        t.feed(picture(cols, rows).as_bytes());
        t.trim();
        assert!(!t.holds_spare_memory(), "{name}");
        t.feed(bytes.as_bytes());
        assert!(t.holds_spare_memory(), "{name}");
        t.trim();
        assert!(t.style_count() < 16, "{name}: {}", t.style_count());
        assert!(!t.holds_spare_memory(), "{name}");
    }

    // Repeating a wide character overwrites two cells each. 40% of the picture stays.
    let mut t = Terminal::new(cols, rows, HistoryConfig::default());
    t.feed(picture(cols, rows).as_bytes());
    t.trim();
    t.feed("\x1b[H漢\x1b[1439b".as_bytes());
    t.trim();
    assert!(t.style_count() < 2000, "{}", t.style_count());

    // If one does not fit at the right edge, it also clears the last cell.
    let mut t = Terminal::new(3, 400, HistoryConfig::default());
    t.feed(picture(3, 400).as_bytes());
    t.trim();
    let styles = t.style_count();
    t.feed("\x1b[H漢\x1b[209b".as_bytes());
    t.trim();
    assert!(t.style_count() < styles / 2, "{}", t.style_count());

    // The same holds for cells that go away with the screen they were on.
    let mut t = Terminal::new(cols, rows, HistoryConfig::default());
    t.feed(format!("\x1b[?1049h{}", picture(cols, rows)).as_bytes());
    t.trim();
    assert!(!t.holds_spare_memory());
    t.feed(b"\x1b[?1049l");
    t.trim();
    assert!(t.style_count() < 16, "{}", t.style_count());
    let mut t = Terminal::new(cols, rows, HistoryConfig::default());
    t.feed(picture(cols, rows).as_bytes());
    t.trim();
    t.resize(20, 5);
    assert!(t.holds_spare_memory());
    t.trim();
    assert!(t.style_count() < 200, "{}", t.style_count());
}

#[test]
fn trimming_returns_the_alternate_screen_only_while_it_is_hidden() {
    let mut t = Terminal::new(120, 40, HistoryConfig::default());
    t.feed(b"primary");
    let fresh = t.screen_allocated_bytes();
    for (enter, leave) in [
        ("\x1b[?1049h", "\x1b[?1049l"),
        ("\x1b[?1047h", "\x1b[?1047l"),
    ] {
        t.feed(format!("{enter}\x1b[Hpager").as_bytes());
        t.trim();
        assert_eq!(t.row_text(0).trim_end(), "pager");
        t.feed(leave.as_bytes());
        assert_eq!(t.row_text(0).trim_end(), "primary");
        assert!(t.holds_spare_memory());
        t.trim();
        assert_eq!(t.screen_allocated_bytes(), fresh);
        assert!(!t.holds_spare_memory());
        // Entering again starts from an empty screen.
        t.feed(b"\x1b[?47h");
        assert_eq!(t.row_text(0), "");
        t.feed(b"\x1b[?47l");
        assert_eq!(t.row_text(0).trim_end(), "primary");
        t.trim();
    }
}
