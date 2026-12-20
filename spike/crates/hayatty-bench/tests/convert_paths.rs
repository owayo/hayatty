//! 計測に使う 4 つの入力で、行を論理行へ直す 2 つの方法が、同じ履歴を作ること。
//!
//! 「まとめて直す」（既定）と「1 セルずつ直す」（まとめて直す方法を入れる前の方法）の端末に、
//! 同じ入力の先頭を流す。保存したバイト列、そのための確保量、画面が一致することを確かめる。
//! 行を直すときの作業用の領域は、まとめて直す方法だけが使うので、確保量の比較からは除く。

use hayatty_bench::inputs::{Kind, generate};
use hayatty_bench::suite::bench_row_kinds;
use hayatty_vt::{Convert, HistoryConfig, Terminal};

/// 入力 1 つの大きさ。日本語の入力で、約 8,700 行になる。
const INPUT_BYTES: usize = 1024 * 1024;

fn run(data: &[u8], convert: Convert, cols: usize, rows: usize) -> Terminal {
    // 計測と同じ既定の設定（64 KiB のブロック、追記の経路で圧縮）で、上限だけを外す。
    let cfg = HistoryConfig {
        budget_bytes: 256 * 1024 * 1024,
        convert,
        ..HistoryConfig::default()
    };
    let mut term = Terminal::new(cols, rows, cfg);
    for chunk in data.chunks(64 * 1024) {
        term.feed(chunk);
    }
    term
}

#[test]
fn bench_inputs_give_the_same_history_with_both_paths() {
    for kind in Kind::ALL {
        let data = generate(kind, INPUT_BYTES);
        // 計測の大きさ、よくある大きさ、全角文字が右端に入り切らないことの多い奇数の幅。
        for (cols, rows) in [(120usize, 40usize), (80, 24), (33, 5)] {
            let context = format!("{} {cols}x{rows}", kind.name());
            let old = run(&data, Convert::PerCell, cols, rows);
            let new = run(&data, Convert::Bulk, cols, rows);

            for r in 0..rows {
                assert_eq!(old.row_text(r), new.row_text(r), "{context} row={r}");
            }
            assert_eq!(old.cursor(), new.cursor(), "{context}");
            let (a, b) = (old.history(), new.history());
            assert!(a.line_count() > 1000, "{context}");
            assert_eq!(a.line_count(), b.line_count(), "{context}");
            assert_eq!(a.open_cells(), b.open_cells(), "{context}");
            // 確保量は、行を直すときの作業用の領域（まとめて直す方法だけが使う）を除いて比べる。
            assert_eq!(
                a.total_bytes() - a.scratch_bytes(),
                b.total_bytes() - b.scratch_bytes(),
                "{context}"
            );
            assert_eq!(a.debug_checksum(), b.debug_checksum(), "{context}");
            // 4 つの入力では、作業用の領域を使わない。日本語の入力には色の指定が無く、
            // ほかの 3 つは ASCII だけの行の経路を通る。計測の確保量は、2 つの方法で同じになる。
            assert_eq!(a.scratch_bytes(), 0, "{context}");
            assert_eq!(b.scratch_bytes(), 0, "{context}");
            assert!(a.stats().compressed_blocks > 0, "{context}");

            // 1 セルずつ直す設定では、まとめて直す経路を通らない。
            assert_eq!(a.stats().bulk_rows, 0, "{context}");
            // 4 つの入力は結合文字を含まないので、まとめて直す設定では、1 セルずつに任せる行が無い。
            assert_eq!(b.stats().per_cell_rows, 0, "{context}");
            if kind == Kind::Japanese {
                // 日本語の入力では、ほとんどの行をまとめて直している。
                assert!(
                    b.stats().bulk_rows * 10 > b.stats().pushed_rows * 9,
                    "{context}: bulk_rows={} pushed_rows={}",
                    b.stats().bulk_rows,
                    b.stats().pushed_rows
                );
                assert_eq!(a.stats().per_cell_rows, b.stats().bulk_rows, "{context}");
            } else {
                // ほかの 3 つの入力は ASCII だけなので、どちらの設定でも同じ経路を通る。
                assert_eq!(a.stats().per_cell_rows, 0, "{context}");
                assert_eq!(b.stats().bulk_rows, 0, "{context}");
            }
        }
    }
}

#[test]
fn history_text_is_the_same_line_by_line() {
    // 保存したバイト列の比較に加えて、論理行の文字列とスタイルの区間を 1 行ずつ読んで比べる。
    let data = generate(Kind::Japanese, 256 * 1024);
    let mut old = run(&data, Convert::PerCell, 60, 10);
    let mut new = run(&data, Convert::Bulk, 60, 10);
    let (first, next) = (old.history().first_id(), old.history().next_id());
    assert_eq!(
        (first, next),
        (new.history().first_id(), new.history().next_id())
    );
    for id in first..next {
        let read = |t: &mut Terminal| {
            t.history_mut().with_line(id, |v| {
                (v.text.to_string(), v.resolved_spans(), v.flags, v.out_width)
            })
        };
        assert_eq!(read(&mut old), read(&mut new), "id={id}");
    }
}

#[test]
fn other_kinds_of_rows_give_the_same_history() {
    // 計測に使う入力に無い種類の行（幅 1 の ASCII でない文字、絵文字、色が細かく変わる行）。
    // 行を履歴へ直接渡して、2 つの方法の結果を比べる。時間は見ない。
    let results = bench_row_kinds(300, 1);
    assert_eq!(results.len(), 9);
    for kind in &results {
        for (m, every) in kind.by_color.iter().zip(hayatty_bench::suite::COLOR_EVERY) {
            let context = format!("{} 色の変化 {every}", kind.key);
            assert_eq!(m.rows, 300, "{context}");
            assert!(m.same_history, "{context}");
            // どの種類も、まとめて直す経路で扱える。1 セルずつに任せる行は無い。
            assert_eq!(m.fallback_rows, 0, "{context}");
            assert!(
                m.bulk_rows * 10 >= m.rows as u64 * 9,
                "{context}: {}",
                m.bulk_rows
            );
        }
    }
}
