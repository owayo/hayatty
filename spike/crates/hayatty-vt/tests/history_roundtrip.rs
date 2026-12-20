//! 画面から履歴へ移った文字列が、書いたものと一致すること。
//!
//! アプリが書いた行末の空白は残り、何も書かれていないセルは残らない。
//! ASCII、日本語、右端に入り切らない全角文字、結合文字のそれぞれで確かめる。

mod common;

use common::{Rng, closed_history_lines, random_text, term_with_small_blocks};
use hayatty_vt::history::line_flag;
use hayatty_vt::style::attr;
use hayatty_vt::{Color, Style, Terminal};

/// 行を順に出力し、最後に画面の行数ぶんの改行を足して、全部を履歴へ送る。
fn feed_lines(t: &mut Terminal, lines: &[String]) {
    for l in lines {
        t.feed(l.as_bytes());
        t.feed(b"\r\n");
    }
    for _ in 0..t.rows() {
        t.feed(b"\r\n");
    }
}

/// 履歴の先頭から `lines` と同じ内容が並んでいることを確かめる。圧縮した後も同じであること。
fn assert_history_equals(t: &mut Terminal, lines: &[String]) {
    let got = closed_history_lines(t);
    assert!(
        got.len() >= lines.len(),
        "履歴の行数が足りない: {} < {}",
        got.len(),
        lines.len()
    );
    for (i, (g, w)) in got.iter().zip(lines).enumerate() {
        assert_eq!(g, w, "{i} 行目が違う");
    }
    // 残りは、最後に足した空行である。
    assert!(got[lines.len()..].iter().all(String::is_empty));

    // 圧縮して、手元の展開済みのブロックも捨ててから、もう一度読む。
    t.history_mut().compress_pending(0);
    t.history_mut().drop_cache();
    assert_eq!(closed_history_lines(t), got);
}

#[test]
fn ascii_lines_round_trip() {
    let mut rng = Rng::new(1);
    for &cols in &[80usize, 120, 33] {
        let mut t = term_with_small_blocks(cols, 24);
        let mut lines = Vec::new();
        for i in 0..600 {
            let len = if rng.chance(10) {
                rng.range(cols, cols * 4)
            } else {
                rng.below(cols)
            };
            let mut s = random_text(&mut rng, len, 100, false);
            if i % 7 == 0 {
                // アプリが書いた行末の空白。
                s.push_str("   ");
            }
            // 右端ちょうどで終わる行も混ぜる。
            if i % 11 == 0 {
                s = "x".repeat(cols * rng.range(1, 3));
            }
            lines.push(s);
        }
        feed_lines(&mut t, &lines);
        assert_history_equals(&mut t, &lines);
        // 全部が ASCII なので、どの行にも ASCII の印が付く。
        let first = t.history().first_id();
        for id in first..first + lines.len() as u64 {
            let (flags, width) = t
                .history_mut()
                .with_line(id, |l| (l.flags, l.out_width))
                .unwrap();
            assert_ne!(flags & line_flag::ASCII, 0);
            assert_eq!(usize::from(width), cols);
        }
    }
}

#[test]
fn japanese_lines_round_trip() {
    let mut rng = Rng::new(2);
    // 奇数の幅では、全角文字が右端に入り切らない場面が頻繁に起きる。
    for &cols in &[80usize, 37, 120, 11] {
        let mut t = term_with_small_blocks(cols, 12);
        let lines: Vec<String> = (0..400)
            .map(|_| {
                let chars = rng.below(cols * 2);
                random_text(&mut rng, chars, 30, false)
            })
            .collect();
        feed_lines(&mut t, &lines);
        assert_history_equals(&mut t, &lines);
    }
}

#[test]
fn wide_character_at_the_right_edge_round_trips_without_a_gap() {
    let mut t = term_with_small_blocks(10, 4);
    // 9 セルぶん書いた後の全角文字は入り切らない。1 セル空けて次の行へ送られる。
    let line = "123456789あいうえおかきく".to_string();
    t.feed(line.as_bytes());
    assert!(t.row_meta(0).has_wide_pad());
    assert!(t.row_meta(0).is_wrapped());
    feed_lines(&mut t, &[]);
    t.feed(b"\r\n");
    let got = closed_history_lines(&mut t);
    // 空けた 1 セルは、文字列には現れない。
    assert_eq!(got[0], line);
    assert!(!got[0].contains(' '));
}

#[test]
fn combining_sequences_round_trip() {
    let mut rng = Rng::new(3);
    for &cols in &[80usize, 23] {
        let mut t = term_with_small_blocks(cols, 10);
        let mut lines: Vec<String> = (0..300)
            .map(|_| {
                let chars = rng.range(1, cols * 2);
                random_text(&mut rng, chars, 50, true)
            })
            .collect();
        // 代表的な並びを、はっきり入れておく。
        lines.push("e\u{0301}a\u{0308}o\u{0302} cafe\u{0301}".to_string());
        lines.push("か\u{3099}き\u{3099}は\u{309A}".to_string());
        lines.push("☀\u{FE0F} ❤\u{FE0F}".to_string());
        lines.push("👨\u{200D}👩\u{200D}👧".to_string());
        feed_lines(&mut t, &lines);
        assert_history_equals(&mut t, &lines);
    }
}

#[test]
fn unwritten_cells_are_dropped_and_written_spaces_are_kept() {
    let mut t = term_with_small_blocks(20, 3);
    t.feed(b"trailing spaces   \r\n"); // 行末の空白は、アプリが書いたもの
    t.feed(b"cursor moved\x1b[5C\r\n"); // カーソルを動かしただけ
    t.feed(b"gap\x1b[4Cend\r\n"); // 間に、何も書かれていないセルがある
    t.feed(b"erased tail\x1b[5D\x1b[K\r\n"); // 行末を消去した
    t.feed(b"\x1b[44mcolored\x1b[K\x1b[0m\r\n"); // 背景色つきで行末を消去した
    t.feed(b"\r\n\r\n\r\n");
    let got = closed_history_lines(&mut t);
    assert_eq!(got[0], "trailing spaces   ");
    assert_eq!(got[1], "cursor moved");
    assert_eq!(got[2], "gap    end");
    assert_eq!(got[3], "erased");
    assert_eq!(got[4], "colored");
}

#[test]
fn styles_become_run_length_spans() {
    let mut t = term_with_small_blocks(20, 3);
    let red = Style {
        fg: Color::indexed(1),
        ..Style::default()
    };
    let bold_on_blue = Style {
        bg: Color::rgb(0, 0, 200),
        attrs: attr::BOLD,
        ..Style::default()
    };
    t.feed(b"\x1b[31mred\x1b[0m plain \x1b[1;48;2;0;0;200mbold\x1b[0m tail\r\n");
    // 折り返しをまたいで同じスタイルが続くときは、区間も 1 つにつながる。
    t.feed(b"\x1b[31m");
    t.feed("r".repeat(50).as_bytes());
    t.feed(b"\x1b[0m\r\n");
    // 既定のスタイルだけの行は、区間を持たない。
    t.feed(b"plain only\r\n");
    t.feed(b"\r\n\r\n\r\n");

    let spans = |t: &mut Terminal, id: u64| {
        t.history_mut()
            .with_line(id, |l| l.resolved_spans())
            .unwrap()
    };
    assert_eq!(
        spans(&mut t, 0),
        vec![(red, 3), (Style::default(), 7), (bold_on_blue, 4)],
        "行末の既定のスタイルは省かれる"
    );
    assert_eq!(spans(&mut t, 1), vec![(red, 50)]);
    assert_eq!(spans(&mut t, 2), vec![]);
    assert_eq!(t.history_mut().line_text(1).unwrap(), "r".repeat(50));

    // 圧縮しても同じ。
    t.history_mut().compress_pending(0);
    t.history_mut().drop_cache();
    assert_eq!(
        spans(&mut t, 0),
        vec![(red, 3), (Style::default(), 7), (bold_on_blue, 4)]
    );
    assert_eq!(spans(&mut t, 1), vec![(red, 50)]);
}

#[test]
fn line_ids_are_stable_and_increase_by_one() {
    let mut t = term_with_small_blocks(40, 5);
    for i in 0..2000 {
        t.feed(format!("entry {i:05}\r\n").as_bytes());
    }
    // 論理行の番号は、出力した順の通し番号と一致する。
    let first = t.history().first_id();
    let next = t.history().next_id();
    assert_eq!(first, 0);
    assert_eq!(next, 2000 - 4);
    for id in (first..next).step_by(97) {
        assert_eq!(
            t.history_mut().line_text(id).unwrap(),
            format!("entry {id:05}")
        );
    }
    assert!(t.history_mut().line_text(next).is_none());
}

#[test]
fn very_long_line_is_split_into_linked_chunks() {
    let mut t = term_with_small_blocks(100, 5);
    // 改行の無い 50,000 文字。論理行の上限（16,384 セル）を超えるので、区切られる。
    let line: String = (0..50_000)
        .map(|i| (b'a' + (i % 26) as u8) as char)
        .collect();
    t.feed(line.as_bytes());
    t.feed(b"\r\n");
    for _ in 0..6 {
        t.feed(b"\r\n");
    }
    let first = t.history().first_id();
    let next = t.history().next_id();
    let mut joined = String::new();
    let mut chunks = 0;
    for id in first..next {
        let (text, cont) = t
            .history_mut()
            .with_line(id, |l| (l.text.to_string(), l.continues_previous()))
            .unwrap();
        if id == first {
            assert!(!cont);
        }
        if cont || id == first {
            assert!(text.len() <= hayatty_vt::history::MAX_LINE_CELLS as usize);
            joined.push_str(&text);
            chunks += 1;
        }
    }
    assert_eq!(joined, line);
    assert!(chunks >= 4, "chunks={chunks}");
    // コピーでは、区切りに改行が入らない。
    let copied = t.extract_text(
        hayatty_vt::TextPos {
            line: first,
            cell: 0,
        },
        hayatty_vt::TextPos {
            line: first + chunks,
            cell: 0,
        },
    );
    assert_eq!(copied, format!("{line}\n"));
}
