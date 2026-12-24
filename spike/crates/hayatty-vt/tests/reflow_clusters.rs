//! 画面を折り返し直すときの、結合文字つきのセル（書記素クラスタ）。
//!
//! 結合文字の番号は行ごとに振る。画面全体で通し番号を振ると、2,097,152 個を超えたときに
//! セルの番号の欄（21 ビット）からあふれて、幅の種別やスタイルの欄を壊す。

use hayatty_vt::{HistoryConfig, Terminal, WidthKind, row_flag};

#[test]
fn a_short_row_moves_only_the_clusters_still_in_use() {
    let mut t = Terminal::new(12, 3, HistoryConfig::disabled());
    t.feed("a\u{301}b\u{308}\rZ\u{302}".as_bytes());
    t.resize(10, 4);
    assert!(
        t.row_extra(0)
            .unwrap()
            .clusters()
            .eq(["Z\u{302}", "b\u{308}"])
    );
    assert_eq!(t.row_text(0), "Z\u{302}b\u{308}");
    t.feed("\u{301}".as_bytes());
    assert_eq!(t.row_text(0), "Z\u{302}\u{301}b\u{308}");
}

#[test]
fn a_reused_row_keeps_no_suffix_or_clusters_from_the_previous_wrap() {
    let mut t = Terminal::new(20, 6, HistoryConfig::default());
    let line = "日\u{3099}x\u{301}本語abcde\u{308}".repeat(7);
    t.feed(format!("\x1b[32m{line}\x1b[0m\r\nend\r\nz").as_bytes());
    t.resize(4, 2);
    assert_eq!(t.row_text(0), "end");
    assert_eq!(t.row_text(1), "z");
    for r in 0..2 {
        assert!(t.row_extra(r).is_none());
        assert_eq!(t.row_meta(r).flags & row_flag::CONTENT, 0);
        let n = t.row_meta(r).hw as usize;
        assert!(
            t.row_cells(r)[n..]
                .iter()
                .all(|c| c.is_unwritten() && c.style() == 0)
        );
    }
    t.feed(b"\r\nmore");
    for (cols, rows) in [(3, 1), (2, 3), (20, 6)] {
        t.resize(cols, rows);
        for (id, expected) in [line.as_str(), "end", "z", "more"].into_iter().enumerate() {
            assert_eq!(t.logical_line_text(id as u64).as_deref(), Some(expected));
        }
    }
}

#[test]
fn a_short_row_places_the_cursor_on_the_left_half_or_at_the_margin() {
    let mut t = Terminal::new(8, 2, HistoryConfig::disabled());
    t.feed("ab東京".as_bytes());
    t.resize(6, 2);
    assert_eq!(t.cursor(), (0, 5));
    assert!(t.pending_wrap());
    t.feed(b"\x1b[1;4H");
    t.resize(9, 2);
    assert_eq!(t.cursor(), (0, 2));
    assert!(!t.pending_wrap());
}

#[test]
fn narrowing_the_alternate_screen_releases_clipped_clusters() {
    let mut t = Terminal::new(20, 3, HistoryConfig::disabled());
    t.feed("\x1b[?1049he\u{301}日\u{3099}a\u{301}Z\r\n12x\u{301}".as_bytes());
    t.resize(2, 3);
    assert_eq!(t.row_text(0), "e\u{301}");
    assert!(t.row_extra(0).unwrap().clusters().eq(["e\u{301}"]));
    assert_eq!(t.row_text(1), "12");
    assert!(t.row_extra(1).is_none());
    assert_eq!(t.row_meta(1).flags & row_flag::HAS_EXTRA, 0);
    t.resize(20, 3);
    t.feed("\rY\u{308}".as_bytes());
    assert_eq!(t.row_text(1), "Y\u{308}2");
}

#[test]
fn an_inactive_alternate_screen_is_recreated_on_demand_after_resize() {
    let mut t = Terminal::new(120, 40, HistoryConfig::disabled());
    t.feed(b"main\x1b[?47hother\x1b[?47l");
    t.resize(121, 40);
    let fresh = Terminal::new(121, 40, HistoryConfig::disabled());
    assert_eq!(t.screen_allocated_bytes(), fresh.screen_allocated_bytes());
    assert_eq!(t.row_text(0), "main");
    t.feed(b"\x1b[?47h");
    assert!(t.alternate_screen());
    assert!(t.row_text(0).is_empty());
    assert!(t.screen_allocated_bytes() > fresh.screen_allocated_bytes());
}

#[test]
fn clusters_in_the_open_line_survive_a_reflow() {
    // 結合文字を含む行が折り返して、前半が履歴へ移っている。幅を変えるたびに、履歴の側のぶんを
    // 画面へ戻して、つなげ直す。結合文字は、どの幅でも、元のセルに付いたままである。
    let line: String = (0..14)
        .map(|i| format!("{}\u{301}", char::from(b'a' + i)))
        .chain(["x\u{308}\u{301}".to_string(), "日\u{3099}".to_string()])
        .collect();
    let mut t = Terminal::new(10, 3, HistoryConfig::default());
    t.feed(line.as_bytes());
    t.feed(b"\r\nb\r\nc");
    assert_eq!(t.history().open_line_id(), Some(0));
    assert_eq!(t.logical_line_text(0).as_deref(), Some(line.as_str()));
    let check = |t: &mut Terminal, cols: usize, rows: usize| {
        t.resize(cols, rows);
        assert_eq!(
            t.logical_line_text(0).as_deref(),
            Some(line.as_str()),
            "{cols}×{rows}"
        );
        // 続きの行も、そのままである。
        assert_eq!(
            t.logical_line_text(1).as_deref(),
            Some("b"),
            "{cols}×{rows}"
        );
        assert_eq!(
            t.logical_line_text(2).as_deref(),
            Some("c"),
            "{cols}×{rows}"
        );
    };
    // 狭める。行の前半は、履歴に残る。
    check(&mut t, 7, 3);
    assert_eq!(t.history().open_line_id(), Some(0));
    // 広げる。行の全体が、画面の 1 行に収まる。履歴の側のぶんを戻したセルも、画面にあったセルも、
    // 結合文字つきの印と、自分の文字列を持っている。
    check(&mut t, 20, 4);
    assert_eq!(t.history().line_count(), 0);
    for (col, c) in ('a'..='n').enumerate() {
        assert_eq!(t.cell_text(0, col), format!("{c}\u{301}"));
        assert!(t.row_cells(0)[col].is_cluster());
    }
    assert_eq!(t.cell_text(0, 14), "x\u{308}\u{301}");
    assert_eq!(t.cell_text(0, 15), "日\u{3099}");
    assert_eq!(t.row_cells(0)[15].kind(), WidthKind::WideLeft);
    assert_eq!(t.row_cells(0)[16].kind(), WidthKind::WideRight);
    // 全角文字が右端に入り切らない幅と、行の全体が履歴へ移る大きさ。
    for (cols, rows) in [(5, 6), (4, 2), (10, 3), (40, 3)] {
        check(&mut t, cols, rows);
    }
}

#[test]
fn a_reflow_keeps_more_clusters_than_the_index_field_of_a_cell_can_count() {
    // 4,096 列 × 513 行の画面の全部のセルに、結合文字を付ける。セルは 2,101,248 個で、セルの番号の
    // 欄で数えられる 2,097,152 個を超える。最後の行（513 行目）のセルが、あふれる番号に当たる。
    //
    // 画面の全体を使うので、メモリを数百 MiB 使う。試験の時間は、1〜2 秒である。
    const COLS: usize = 4096;
    const ROWS: usize = 513;
    const { assert!(COLS * ROWS > 1 << 21) };
    let base = |row: usize| char::from(b'a' + (row % 26) as u8);
    let expected = |row: usize| format!("{}\u{301}", base(row)).repeat(COLS);

    let mut input = Vec::with_capacity(COLS * ROWS * 3 + ROWS * 2);
    for row in 0..ROWS {
        if row > 0 {
            input.extend_from_slice(b"\r\n");
        }
        // 行ごとに、基底の文字を変える。別の行の文字列を指したら、分かる。
        input.extend_from_slice(expected(row).as_bytes());
    }
    let mut t = Terminal::new(COLS, ROWS, HistoryConfig::disabled());
    t.feed(&input);
    drop(input);
    for row in [0, 1, ROWS - 2, ROWS - 1] {
        assert_eq!(t.row_text(row), expected(row), "折り返し直す前の {row} 行");
    }

    // 行数だけを変える。幅は同じなので、行の中身は変わらないはずである。
    t.resize(COLS, ROWS + 1);
    assert_eq!((t.cols(), t.rows()), (COLS, ROWS + 1));
    for row in 0..ROWS {
        // 文字列を比べる前に、セルの形を確かめる。番号があふれると、幅の種別が変わる。
        let cells = t.row_cells(row);
        assert!(
            cells
                .iter()
                .all(|c| c.is_cluster() && c.kind() == WidthKind::Narrow && c.style() == 0),
            "{row} 行のセルの形が変わった"
        );
        assert!(
            t.row_text(row) == expected(row),
            "{row} 行の文字列が変わった"
        );
        assert!(!t.row_meta(row).is_wrapped(), "{row} 行");
    }
    assert_eq!(t.row_text(ROWS), "");
    // 最後のセルも、自分の文字列を指している。
    assert_eq!(
        t.cell_text(ROWS - 1, COLS - 1),
        format!("{}\u{301}", base(ROWS - 1))
    );
}
