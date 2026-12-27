//! 折り返しを表示のときまで遅らせても、中身が変わらないこと。
//!
//! - どの幅で折り返しても、表示行をつなげると元の論理行に戻る。
//! - 幅を変えて何度読んでも、保存してあるデータは変わらない。

mod common;

use common::{Rng, random_text, term_with_small_blocks};
use hayatty_vt::width::{char_width, str_width};
use hayatty_vt::wrap::{RowSeg, Wrap, row_count};
use hayatty_vt::{ViewPos, ViewRows};

fn check_rows(text: &str, ascii: bool, width: u16) -> Vec<RowSeg> {
    let rows: Vec<RowSeg> = Wrap::new(text, ascii, width).collect();
    assert!(!rows.is_empty());
    assert_eq!(rows.len() as u32, row_count(text, ascii, width));
    let mut joined = String::new();
    let mut cells = 0u32;
    for (i, r) in rows.iter().enumerate() {
        let part = &text[r.byte_start as usize..r.byte_end as usize];
        joined.push_str(part);
        assert_eq!(r.cell_start, cells, "width={width} row={i}");
        assert_eq!(
            usize::from(r.cells),
            str_width(part),
            "width={width} row={i}"
        );
        cells += u32::from(r.cells);
        let last = i + 1 == rows.len();
        assert_eq!(r.wraps, !last);
        // 行は幅を超えない。幅 1 に全角文字を置く場合だけは例外。
        if width >= 2 {
            assert!(r.cells <= width, "width={width} row={i} cells={}", r.cells);
        }
        if !last && width >= 2 {
            // 続きのある行は、右端まで埋まっているか、全角文字のために 1 セル空けている。
            if r.pad {
                assert_eq!(r.cells, width - 1);
                let next = &text[rows[i + 1].byte_start as usize..];
                assert_eq!(char_width(next.chars().next().unwrap()), 2);
            } else {
                assert_eq!(r.cells, width);
            }
        } else if last {
            assert!(!r.pad);
        }
    }
    assert_eq!(joined, text, "width={width}");
    assert_eq!(cells as usize, str_width(text));
    rows
}

#[test]
fn rows_concatenate_back_to_the_line_for_random_lines_and_widths() {
    let mut rng = Rng::new(0xA11CE);
    for round in 0..3000 {
        let ascii_percent = [100, 70, 30, 0][round % 4];
        let chars = rng.below(400);
        let text = random_text(&mut rng, chars, ascii_percent, round % 3 == 0);
        let ascii = text.is_ascii();
        for _ in 0..6 {
            let width = rng.range(1, 250) as u16;
            let rows = check_rows(&text, ascii, width);
            if ascii {
                // ASCII 用の近道と、幅の表を引く経路は、同じ結果になる。
                let general: Vec<RowSeg> = Wrap::new(&text, false, width).collect();
                assert_eq!(rows, general, "width={width}");
            }
        }
    }
}

/// 履歴の全部の表示行を、先頭から順に取り出す。
fn all_rows(t: &mut hayatty_vt::Terminal, width: u16) -> ViewRows {
    let mut out = ViewRows::new();
    let first = t.history().first_id();
    let end = t.history().end_pos();
    let stop = t.history_mut().rows_forward(
        ViewPos {
            line: first,
            row: 0,
        },
        width,
        usize::MAX,
        &mut out,
    );
    assert_eq!(stop, end);
    out
}

#[test]
fn rewrapping_history_at_any_width_never_changes_stored_data() {
    let mut rng = Rng::new(0xB0B);
    let mut t = term_with_small_blocks(60, 8);
    let mut lines = Vec::new();
    for i in 0..500 {
        let chars = rng.below(200);
        let text = random_text(&mut rng, chars, [100, 40, 80][i % 3], i % 5 == 0);
        // 色も付けて、スタイルの区間が折り返しで切られる場面を作る。
        if i % 4 == 0 {
            t.feed(format!("\x1b[3{}m", i % 8).as_bytes());
        }
        t.feed(text.as_bytes());
        t.feed(b"\x1b[0m\r\n");
        lines.push(text);
    }
    for _ in 0..8 {
        t.feed(b"\r\n");
    }
    t.history_mut().compress_pending(0);
    t.history_mut().drop_cache();

    let before = t.debug_dump();
    let checksum_before = t.history().debug_checksum();
    let memory_before = t.history().memory();
    let first = t.history().first_id();

    for _ in 0..40 {
        let width = rng.range(1, 200) as u16;
        let out = all_rows(&mut t, width);
        // 表示行を論理行ごとにつなげると、元の行に戻る。
        let mut joined: Vec<String> = Vec::new();
        for (i, row) in out.rows.iter().enumerate() {
            let index = (row.line - first) as usize;
            if joined.len() <= index {
                joined.resize(index + 1, String::new());
                assert_eq!(row.row, 0);
            }
            joined[index].push_str(out.row_text(i));
            // スタイルの区間は、その行のセル数をちょうど覆う。
            let covered: u32 = out.row_spans(i).iter().map(|s| u32::from(s.cells)).sum();
            assert_eq!(covered, u32::from(row.cells));
            if width >= 2 {
                assert!(row.cells <= width);
            }
        }
        for (i, want) in lines.iter().enumerate() {
            assert_eq!(&joined[i], want, "width={width} line={i}");
        }

        // 下から上へ読んでも、同じ行が同じ順で得られる。
        let n = rng.range(1, 60);
        let mut back = ViewRows::new();
        let end = t.history().end_pos();
        let top = t.history_mut().rows_backward(end, width, n, &mut back);
        let take = n.min(out.rows.len());
        assert_eq!(back.rows.len(), take, "width={width} n={n}");
        let tail = &out.rows[out.rows.len() - take..];
        assert_eq!(
            ViewPos {
                line: tail[0].line,
                row: tail[0].row
            },
            top
        );
        for (i, want) in tail.iter().enumerate() {
            assert_eq!((back.rows[i].line, back.rows[i].row), (want.line, want.row));
            assert_eq!(back.row_text(i), out.row_text(out.rows.len() - take + i));
        }

        // 途中の位置から、上にも下にも同じだけ動ける。
        let k = rng.below(out.rows.len());
        let mid = ViewPos {
            line: out.rows[k].line,
            row: out.rows[k].row,
        };
        let up = rng.below(50);
        let pos = t.history_mut().seek_back(mid, width, up);
        let want = &out.rows[k.saturating_sub(up)];
        assert_eq!(
            pos,
            ViewPos {
                line: want.line,
                row: want.row
            }
        );
        let mut some = ViewRows::new();
        t.history_mut().rows_forward(mid, width, 5, &mut some);
        for (i, r) in some.rows.iter().enumerate() {
            assert_eq!((r.line, r.row), (out.rows[k + i].line, out.rows[k + i].row));
            assert_eq!(some.row_text(i), out.row_text(k + i));
        }
    }

    // 何度読んでも、保存してあるデータは 1 バイトも変わっていない。
    // 圧縮済みのバイト列と、圧縮していないブロックの中身から求めた値を比べる。
    assert_eq!(t.history().debug_checksum(), checksum_before);
    t.history_mut().drop_cache();
    assert_eq!(t.debug_dump(), before);
    let memory_after = t.history().memory();
    assert_eq!(memory_after.packed, memory_before.packed);
    assert_eq!(memory_after.raw, memory_before.raw);
    assert_eq!(memory_after.active, memory_before.active);
}

#[test]
fn seek_back_fetches_each_block_once() {
    use hayatty_vt::{HistoryConfig, Terminal};

    for cache_blocks in [4, 0] {
        let cfg = HistoryConfig {
            cache_blocks,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(80, 40, cfg);
        t.feed(&b"x\r\n".repeat(20_000));
        let h = t.history_mut();
        let from = ViewPos { line: 100, row: 0 };
        // 幅変更で行末を越えた位置の補正も、同じブロックの取得に含める。
        for start in [from, ViewPos { line: 99, row: 9 }] {
            h.drop_cache();
            let before = *h.stats();
            let top = h.seek_back(start, 80, 40);
            assert_eq!(top, ViewPos { line: 60, row: 0 });
            let seek = *h.stats();
            assert_eq!(seek.unpacked - before.unpacked, 1);
            assert_eq!(seek.cache_hits - before.cache_hits, 0);
            let cache = h.memory().cache;
            assert_eq!(cache > 0, cache_blocks > 0);

            let mut page = ViewRows::new();
            assert_eq!(h.rows_forward(top, 80, 40, &mut page), from);
            assert_eq!(page.rows.len(), 40);
            for (i, row) in page.rows.iter().enumerate() {
                assert_eq!(
                    (row.line, row.row, page.row_text(i)),
                    (60 + i as u64, 0, "x")
                );
            }
            assert_eq!(
                h.stats().unpacked - seek.unpacked,
                u64::from(cache_blocks == 0)
            );
            assert_eq!(
                h.stats().cache_hits - seek.cache_hits,
                u64::from(cache_blocks > 0)
            );
            assert_eq!(h.memory().cache, cache);
        }
    }
}

#[test]
fn seek_back_matches_rewrapped_rows_and_selection() {
    use hayatty_vt::{HistoryConfig, Terminal, TextPos};

    for cache_blocks in [4, 0] {
        let cfg = HistoryConfig {
            block_bytes: 512,
            cache_blocks,
            ..HistoryConfig::default()
        };
        let mut t = Terminal::new(16, 2, cfg);
        t.feed("ab界e\u{301}Z\r\n\r\n".repeat(100).as_bytes());
        t.feed(b"\r\n");
        t.history_mut().discard_oldest_block();
        let h = t.history_mut();
        let first = ViewPos {
            line: h.first_id(),
            row: 0,
        };
        let end = h.end_pos();
        assert!(first.line > 0);
        assert_eq!(h.seek_back(ViewPos { line: 0, row: 0 }, 3, 1), first);
        let memory = h.memory();
        assert!(memory.packed_blocks > 1 && memory.raw_blocks > 0);
        h.drop_cache();
        let before = *h.stats();
        assert_eq!(h.seek_back(end, 3, usize::MAX), first);
        assert_eq!(
            h.stats().unpacked - before.unpacked,
            memory.packed_blocks as u64
        );
        assert_eq!(h.stats().cache_hits, before.cache_hits);

        for width in [3, 6, 2] {
            let all = all_rows(&mut t, width);
            for n in [1, 2, 17, 40, all.rows.len()] {
                let top = t.history_mut().seek_back(end, width, n);
                let want = all.rows[all.rows.len() - n];
                assert_eq!((top.line, top.row), (want.line, want.row));
            }
        }

        // 幅 3 の最終 2 組は「ab / 界é / Z / 空行」が 2 回。全角文字から選択する。
        let mut page = ViewRows::new();
        let top = t.history_mut().rows_backward(end, 3, 7, &mut page);
        let start = TextPos {
            line: top.line,
            cell: page.rows[0].cell_start,
        };
        let stop = TextPos {
            line: end.line - 2,
            cell: 6,
        };
        assert_eq!(t.extract_text(start, stop), "界e\u{301}Z\n\nab界e\u{301}Z");
    }
}

#[test]
fn styles_survive_rewrapping() {
    use hayatty_vt::{Color, Style};
    let mut t = term_with_small_blocks(20, 3);
    // 赤 10、既定 5、緑 10 の 25 セルを 1 行として出す。
    t.feed(b"\x1b[31mRRRRRRRRRR\x1b[0m.....\x1b[32mGGGGGGGGGG\x1b[0m\r\n\r\n\r\n\r\n");
    let red = Style {
        fg: Color::indexed(1),
        ..Style::default()
    };
    let green = Style {
        fg: Color::indexed(2),
        ..Style::default()
    };
    let mut out = ViewRows::new();
    t.history_mut()
        .rows_forward(ViewPos { line: 0, row: 0 }, 8, 4, &mut out);
    // 幅 8 では、RRRRRRRR / RR.....G / GGGGGGGG / G になる。
    let spans: Vec<Vec<(Style, u16)>> = (0..4)
        .map(|i| {
            out.row_spans(i)
                .iter()
                .map(|s| (s.style, s.cells))
                .collect()
        })
        .collect();
    assert_eq!(out.row_text(0), "RRRRRRRR");
    assert_eq!(spans[0], vec![(red, 8)]);
    assert_eq!(out.row_text(1), "RR.....G");
    assert_eq!(spans[1], vec![(red, 2), (Style::default(), 5), (green, 1)]);
    assert_eq!(spans[2], vec![(green, 8)]);
    assert_eq!(out.row_text(3), "G");
    assert_eq!(spans[3], vec![(green, 1)]);
}
