//! 画面を折り返し直すときの、結合文字つきのセル（書記素クラスタ）。
//!
//! 折り返し直しは、画面の全部のセルを 1 本の並びに集めてから、新しい幅で並べ直す。集めている間、
//! 結合文字つきのセルの文字列は、セルとは別に持つ。セルの番号の欄（21 ビット）に通し番号を入れると、
//! 画面の全体で 2,097,152 個を超えたときに、番号が欄からあふれて、幅の種別やスタイルの欄を壊す。

use hayatty_vt::{HistoryConfig, Terminal, WidthKind};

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
