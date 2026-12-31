use super::*;
mod log;
mod split;

impl Filter {
    pub(super) fn buffered(&self) -> &Buffered {
        let Index::Buffered(buffer) = &self.index else {
            panic!("expected buffered output")
        };
        buffer
    }

    pub(super) fn buffered_mut(&mut self) -> &mut Buffered {
        let Index::Buffered(buffer) = &mut self.index else {
            panic!("expected buffered output")
        };
        buffer
    }

    fn paged(&self) -> &Paged {
        let Index::Paged(scan) = &self.index else {
            panic!("expected paged output")
        };
        scan
    }

    pub(crate) fn result(&self) -> String {
        self.buffered().result()
    }
}

fn output(f: &Filter) -> String {
    let output = &f.buffered().output;
    output.parts(output.head..output.end()).collect()
}

#[test]
fn filter_wraps_graphemes_at_the_same_column_as_the_screen() {
    for unit in ["👩‍💻", "👍🏽", "🇯🇵", "か\u{3099}", "❤\u{fe0f}"] {
        let mut t = Terminal::new(60, 10, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        let line = format!("{}{unit}xrest", "a".repeat(57));
        t.feed(format!("{line}\r\n").as_bytes());
        let screen = [t.row_text(1), t.row_text(2)];
        assert_eq!(screen[1], "rest", "{unit}");
        let check = |f: &Filter| {
            assert!(
                f.visible_rows(2).eq(screen.iter().map(String::as_str)),
                "{unit}"
            );
        };
        let mut f = Filter::new(&mut t, &b, false, 60);
        check(&f);
        assert_eq!(f.copy_result(&mut t), line);

        // 多数の一致行をリサイズしたときだけ、表示範囲をその都度折り返す。
        t.feed(&b"other\r\n".repeat(1200));
        f.refresh(&mut t, &b, 120);
        f.reflow(60, 2);
        assert!(f.buffered().viewport.is_some());
        check(&f);
        f.scroll_by(-2, 2);
        f.scroll_by(1, 2);
        assert_eq!(f.visible_rows(1).next(), Some("rest"));

        t.feed(&b"other\r\n".repeat(paged::LINES - 1200));
        f.refresh(&mut t, &b, 60);
        assert!(matches!(f.index, Index::Paged(_)));
        f.extend_query("rest", 60);
        finish_scan(&mut f, &mut t);
        check(&f);
        assert_eq!(f.copy_result(&mut t), line);
    }
}

#[test]
fn live_split_line_switches_to_pages_after_a_line_break() {
    let mut t = Terminal::new(120, 8, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    t.feed(&vec![b'x'; paged::BYTES + 40_000]);
    let mut f = Filter::new(&mut t, &b, false, 120);
    assert!(f.buffered().prefix.as_ref().unwrap().split.is_some());
    t.feed(b"\r\nneedle\r\n");
    f.refresh(&mut t, &b, 120);
    assert!(matches!(f.index, Index::Paged(_)));
    f.extend_query("needle", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (2, 1));
    assert_eq!(f.copy_result(&mut t), "needle");
}

#[test]
fn changing_to_pages_preserves_query_options_and_grapheme_deletion() {
    let mut t = Terminal::new(48, 8, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    let group = b"A\r\na\r\n\r\nend\r\n";
    t.feed(group);
    let mut f = Filter::new(&mut t, &b, false, 48);
    f.extend_query("Ae\u{301}", 48);
    f.backspace(48);
    assert_eq!(f.query(), "A");
    assert_eq!(f.copy_result(&mut t), "A\na");
    f.toggle_case(48);
    f.toggle_exclude(48);
    assert_eq!(f.copy_result(&mut t), "a\n\nend");

    let groups = paged::LINES / 4 + 1;
    t.feed(&group.repeat(groups - 1));
    f.refresh(&mut t, &b, 48);
    assert!(f.scanning());
    assert_eq!(f.copy_result(&mut t), vec!["a\n\nend"; groups].join("\n"));
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (4 * groups, 3 * groups));
    assert!(f.visible_rows(3).eq(["a", "", "end"]));

    // 除外が有効でも、検索語を空に戻すと全行が表示される。
    f.backspace(48);
    assert_eq!((f.total(), f.matched()), (0, 0));
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (4 * groups, 4 * groups));
    assert_eq!(f.copy_result(&mut t), extract(&mut t, &b, Part::Output));
}

#[test]
fn clearing_history_fills_the_last_page_with_remaining_matches() {
    for query in ["", "2"] {
        let mut t = Terminal::new(48, 20, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        t.feed(numbers(200).as_bytes());
        let mut f = Filter::new(&mut t, &b, false, 48);
        f.extend_query(query, 48);
        f.scroll_by(-i32::MAX, 14);
        assert_eq!(f.visible_rows(14).count(), 14);

        t.feed(b"\x1b[3J");
        f.refresh(&mut t, &b, 48);
        assert_eq!(f.total(), 19);
        if query.is_empty() {
            assert!(f.visible_rows(14).eq((187..=200).map(|n| n.to_string())));
        } else {
            assert!(f.visible_rows(14).eq(["182", "192", "200"]));
        }
    }
}

#[test]
fn moving_the_cursor_keeps_the_first_visible_match_in_place() {
    let mut t = Terminal::new(48, 20, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    t.feed(numbers(200).as_bytes());
    let mut f = Filter::new(&mut t, &b, false, 48);
    f.scroll_by(-i32::MAX, 14);
    for (motion, count) in [(b"\x1b[A", 199), (b"\x1b[B", 200)] {
        t.feed(motion);
        f.refresh(&mut t, &b, 48);
        assert_eq!(f.total(), count);
        assert_eq!(f.visible_rows(1).next(), Some("187"));
    }
}

#[test]
fn changing_to_pages_keeps_the_visible_row_across_both_limits() {
    for (count, width, lost) in [(2000, 0, false), (2000, 0, true), (230, 1100, true)] {
        let mut t = Terminal::new(
            120,
            10,
            hayatty_vt::HistoryConfig {
                block_bytes: 1024,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let block = t.commands()[0].clone();
        let padding = "x".repeat(width);
        for i in 0..count {
            let kind = if i % 2 == 0 { "keep" } else { "skip" };
            t.feed(format!("{kind} {padding}{i:05}\r\n").as_bytes());
        }
        let mut f = Filter::new(&mut t, &block, false, 120);
        f.extend_query("keep", 120);
        // 1,000 行目か、1,100 文字の折り返しの末尾から読む。
        f.scroll_by(if width == 0 { -500 } else { -509 }, 10);
        let before = f.visible_rows(10).map(str::to_owned).collect::<Vec<_>>();
        assert!(before[0].ends_with(if width == 0 { "01000" } else { "00100" }));
        if lost {
            t.history_mut().discard_oldest_block();
            assert!(t.history().first_pos() > block.output);
        }
        t.feed(format!("keep {padding}added\r\n").repeat(200).as_bytes());
        f.refresh(&mut t, &block, 120);
        assert!(matches!(f.index, Index::Paged(_)));
        finish_scan(&mut f, &mut t);
        assert!(f.visible_rows(10).eq(before), "{count}, lost={lost}");
    }
}

#[test]
fn changing_to_pages_uses_the_filter_height_near_the_last_match() {
    let mut t = Terminal::new(48, 12, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    t.feed(&b"old\r\n".repeat(paged::LINES - 10));
    t.feed(b"match 1\r\nmatch 2\r\nmatch 3\r\nmatch 4\r\nmatch 5\r\n");
    let mut f = Filter::new(&mut t, &b, false, 48);
    f.extend_query("match", 48);
    f.scroll_by(-1, 3);
    t.feed(&b"other\r\n".repeat(10));
    f.refresh(&mut t, &b, 48);
    finish_scan(&mut f, &mut t);
    assert!(f.visible_rows(3).eq(["match 2", "match 3", "match 4"]));
}

#[test]
fn changing_to_pages_follows_the_end_after_scrolling_to_it() {
    let mut t = Terminal::new(48, 10, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    t.feed(&b"old\r\n".repeat(paged::LINES - 10));
    let mut f = Filter::new(&mut t, &b, false, 48);
    f.scroll_by(-i32::MAX, 3);
    t.feed(&b"new\r\n".repeat(20));
    t.feed(b"last\r\n");
    f.refresh(&mut t, &b, 48);
    finish_scan(&mut f, &mut t);
    assert!(f.visible_rows(3).eq(["new", "new", "last"]));
}

#[test]
fn large_filter_shows_the_first_rows_before_reading_the_whole_history() {
    check_large_filter(10_000);
}

#[test]
#[ignore = "large synthetic history"]
fn large_filter_keeps_the_same_limits_at_half_a_million_lines() {
    check_large_filter(100_000);
    check_large_filter(500_000);
}

fn check_large_filter(count: usize) {
    let mut t = Terminal::new(120, 40, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let line = "X".repeat(100);
    let data = format!("{line}\r\n").repeat(1000);
    for _ in 0..count / 1000 {
        t.feed(data.as_bytes());
    }
    t.feed(b"\x1b]133;D;0\x07");
    let block = t.commands().back().unwrap().clone();
    t.feed(&b"\r\n".repeat(45));
    let before = t.history().stats().unpacked;
    let mut f = Filter::new(&mut t, &block, false, 120);
    assert!(
        f.visible_rows(40)
            .eq(std::iter::repeat_n(line.as_str(), 40))
    );
    assert!(t.history().stats().unpacked - before <= 8);
    assert!(f.total() <= 256 && f.scanning());
    if count == 10_000 {
        assert_eq!(f.copy_result(&mut t), extract(&mut t, &block, Part::Output));
    }
    finish_scan(&mut f, &mut t);
    assert_eq!((f.matched(), f.total()), (count, count));
    assert_eq!(f.visible_rows(usize::MAX).count(), 40);
    f.extend_query("z", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.matched(), f.total()), (0, count));
    assert_eq!(f.visible_rows(usize::MAX).count(), 0);
}

fn finish_scan(f: &mut Filter, t: &mut Terminal) {
    for _ in 0..1000 {
        if !f.scanning() {
            return;
        }
        let before = f.total();
        f.step(t);
        assert!(f.total() - before <= paged::LINES);
    }
    panic!("filter did not settle");
}

#[test]
fn large_filter_rereads_primary_rows_while_a_pager_is_open() {
    let mut t = Terminal::new(40, 20, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let output = (0..2100)
        .map(|i| format!("line {i:05}\n"))
        .collect::<String>();
    t.feed(output.replace('\n', "\r\n").as_bytes());
    let block = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &block, false, 40);
    finish_scan(&mut f, &mut t);
    t.feed(b"\x1b[?1049h\x1b[H");
    t.feed(&b"pager\r\n".repeat(20));
    let cursor = t.cursor_position();
    let generation = t.scroll_generation();
    assert_eq!(f.copy_result(&mut t), output.trim_end());
    f.hide();
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("line 00000"));
    f.scroll_by(-100, 10);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("line 00100"));
    f.extend_query("line 0209", 40);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.matched(), f.total()), (10, 2100));
    f.scroll_by(-3, 2);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("line 02093"));
    assert_eq!(t.cursor_position(), cursor);
    assert_eq!(t.scroll_generation(), generation);
    assert!(t.alternate_screen());
    assert_eq!(t.row_text(0), "pager");
    t.feed(b"\x1b[?1049l");
    f.refresh(&mut t, &block, 40);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.matched(), f.total()), (10, 2100));
    assert_eq!(f.visible_rows(1).next(), Some("line 02093"));
}

#[test]
fn running_output_joins_history_and_primary_screen_in_each_alternate_mode() {
    for mode in [47, 1047, 1049] {
        let mut t = Terminal::new(8, 2, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let output = "12345678abcdefgh日本e\u{301}";
        t.feed(output.as_bytes());
        let block = t.commands()[0].clone();
        assert_eq!(extract(&mut t, &block, Part::Output), output);
        t.feed(format!("\x1b[?{mode}h\x1b[Hother").as_bytes());
        assert_eq!(extract(&mut t, &block, Part::Output), output, "{mode}");
        assert_eq!(t.row_text(0), "other");
    }
}

#[test]
fn large_filter_limits_bytes_and_joins_split_history_before_matching() {
    let mut t = Terminal::new(120, 8, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let line = "X".repeat(1200);
    t.feed(format!("{line}\r\n").repeat(230).as_bytes());
    let split = format!("head{}tail", "あ".repeat(20_000));
    t.feed(format!("{split}\r\n\r\nend\r\n\x1b]133;D;0\x07").as_bytes());
    let block = t.commands()[0].clone();
    t.feed(&b"\r\n".repeat(20));
    let mut f = Filter::new(&mut t, &block, false, 120);
    assert!(f.scanning() && f.total() < 230 && matches!(f.index, Index::Paged(_)));
    f.extend_query("tail", 120);
    assert_eq!(f.copy_result(&mut t), split);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (233, 1));
    f.toggle_exclude(120);
    finish_scan(&mut f, &mut t);
    assert_eq!(
        f.copy_result(&mut t),
        format!("{line}\n").repeat(230) + "\nend"
    );
}

#[test]
fn large_filter_scrolls_across_pages_and_reflows_at_the_same_character() {
    let mut t = Terminal::new(48, 10, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    for i in 0..5000 {
        t.feed(format!("{i:04}abcd日本語\r\n").as_bytes());
    }
    t.feed(b"\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 8);
    finish_scan(&mut f, &mut t);
    f.scroll_by(-511, 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(
        f.visible_rows(3).collect::<Vec<_>>(),
        ["日本語", "0256abcd", "日本語"]
    );
    f.reflow(32, 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("0255abcd日本語"));
    f.reflow(8, 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("日本語"));
    f.extend_query("999", 8);
    f.scroll_by(-i32::MAX, 2);
    finish_scan(&mut f, &mut t);
    assert_eq!(
        f.visible_rows(2).collect::<Vec<_>>(),
        ["4999abcd", "日本語"]
    );
}

#[test]
fn large_filter_drops_the_visible_head_even_in_its_last_page() {
    let mut t = Terminal::new(
        48,
        10,
        hayatty_vt::HistoryConfig {
            block_bytes: 1024,
            ..Default::default()
        },
    );
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    for i in 0..3000 {
        t.feed(format!("{i:04}\r\n").as_bytes());
    }
    t.feed(b"\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    t.feed(&b"\r\n".repeat(20));
    let mut f = Filter::new(&mut t, &b, false, 48);
    finish_scan(&mut f, &mut t);
    f.scroll_by(-2350, 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(1).next(), Some("2350"));
    while t.history().first_id() < b.output.line + 2400 {
        t.history_mut().discard_oldest_block();
    }
    f.refresh(&mut t, &b, 48);
    finish_scan(&mut f, &mut t);
    let raw = extract(&mut t, &b, Part::Output);
    assert!(f.visible_rows(3).eq(raw.lines().take(3)));
    assert_eq!(f.total(), raw.lines().count());
}

#[test]
fn large_filter_replaces_partial_results_and_tracks_the_live_range() {
    let mut t = Terminal::new(48, 10, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let running = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &running, false, 48);
    for i in 0..4200 {
        t.feed(format!("{i:05} 日本語の ERROR 行\r\n\r\nok\r\n").as_bytes());
    }
    f.refresh(&mut t, &running, 48);
    assert!(f.scanning());
    f.extend_query("err", 48);
    f.step(&mut t);
    f.extend_query("or", 48);
    f.toggle_exclude(48);
    t.feed(b"progress\rupdated");
    f.refresh(&mut t, &running, 48);
    // 実行中の出力の終端は現在のカーソル。書き残した末尾の s は含まない。
    let expected = "\nok\n".repeat(4200) + "updated";
    assert_eq!(f.copy_result(&mut t), expected);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (12601, 8401));
    t.feed(b"\r\x1b[Kerror\r\nlast\x1b]133;D;0\x07unrelated");
    let b = t.commands()[0].clone();
    f.refresh(&mut t, &b, 48);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.copy_result(&mut t), "\nok\n".repeat(4200) + "last");
    f.scroll_by(-i32::MAX, 3);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(3).collect::<Vec<_>>(), ["", "ok", "last"]);
    f.hide();
    assert_eq!(f.visible_rows(3).count(), 0);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.visible_rows(3).last(), Some("last"));
    f.toggle_case(48);
    f.step(&mut t);
    t.history_mut().discard_oldest_block();
    f.refresh(&mut t, &b, 48);
    finish_scan(&mut f, &mut t);
    let raw = extract(&mut t, &b, Part::Output);
    let kept: Vec<_> = raw.lines().filter(|s| !s.contains("error")).collect();
    assert_eq!((f.total(), f.matched()), (raw.lines().count(), kept.len()));
    assert_eq!(f.copy_result(&mut t), kept.join("\n"));
    t.feed(b"\r\n");
    t.feed(&b"next\r\n".repeat(100));
    t.history_mut().discard_oldest_block();
    f.detach(&mut t);
    finish_scan(&mut f, &mut t);
    let raw = extract(&mut t, &b, Part::Output);
    assert_eq!(f.total(), raw.lines().count());
    assert_eq!(
        f.copy_result(&mut t),
        raw.lines()
            .filter(|s| !s.contains("error"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    t.feed(b"\x1b[3J");
    f.detach(&mut t);
    assert!(!f.scanning() && f.total() == 0);
    assert!(f.copy_result(&mut t).is_empty());
}
#[test]
fn extending_a_query_agrees_with_a_full_search_while_output_changes() {
    let mut t = Terminal::new(12, 4, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    for _ in 0..12 {
        t.feed("OK\r\nERROR 日本語の長い行\r\nerror short\r\n".as_bytes());
    }
    let mut f = Filter::new(&mut t, &b, false, 12);
    for text in ["e", "r", "ror", " ", "日", "本語", "\t\r\n", "なし"] {
        let cols = t.cols();
        f.scroll_by(-3, 2);
        f.extend_query(text, cols);
        let check = |f: &Filter, t: &mut Terminal| {
            let mut all = Filter::new(t, &b, false, cols);
            all.query.text.clone_from(&f.query.text);
            all.apply(cols);
            assert_eq!(
                (f.total(), &f.buffered().lines),
                (all.total(), &all.buffered().lines)
            );
            assert_eq!(f.row_count(), all.row_count());
            assert_eq!(f.result(), all.result());
            if f.buffered().offset == 0 {
                assert!(f.visible_rows(usize::MAX).eq(all.visible_rows(usize::MAX)));
            }
        };
        check(&f, &mut t);
        t.feed("other\r\nerror 日本語\r\nERROR\r\n".as_bytes());
        f.refresh(&mut t, &b, cols);
        check(&f, &mut t);
        let width = if cols == 12 { 34 } else { 12 };
        t.resize(width, 4);
        f.reflow(width, 2);
    }
    assert_eq!(f.query.text, "error 日本語なし");
    assert_eq!(f.matched(), 0);
    f.extend_query(&"字".repeat(600), 12);
    assert_eq!(f.query.text.chars().count(), 512);
}

#[test]
fn final_sigma_and_exclusion_can_bring_back_a_hidden_line() {
    let mut t = Terminal::new(30, 10, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
    t.feed("ΑΣΑ\r\nΑΣ\r\nother\r\n".as_bytes());
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 30);
    f.extend_query("ΑΣ", 30);
    assert_eq!(f.result(), "ΑΣ");
    f.extend_query("Α", 30);
    assert_eq!(f.result(), "ΑΣΑ");
    f.toggle_exclude(30);
    assert_eq!(f.matched(), 2);
    f.extend_query("Α", 30);
    assert_eq!(f.matched(), 3);
}

#[test]
fn live_filter_only_reindexes_the_mutable_tail() {
    let mut t = Terminal::new(16, 4, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 16);
    for i in 0..80 {
        let text = match i % 5 {
            0 => "error 日本語の長い行を折り返す\r\n",
            1 => "\r\n\r\n",
            2 => "progress 12%",
            3 => "\r\x1b[KERROR 99%",
            _ => "\r\nok\r\n",
        };
        t.feed(text.as_bytes());
        if i == 22 || i == 50 {
            f.query.text = "error".into();
            f.query.exclude = i > 22;
            f.apply(t.cols());
        }
        if i == 40 {
            t.resize(10, 7);
            f.reflow(10, 4);
        }
        let cols = t.cols();
        f.refresh(&mut t, &b, cols);
        let expected = extract(&mut t, &b, Part::Output);
        assert_eq!(output(&f), expected, "step {i}");
        let source = output(&f);
        let mut full = source.lines();
        let total = full.clone().count();
        let matches = full
            .by_ref()
            .filter(|line| {
                f.query.text.is_empty()
                    || line.to_lowercase().contains(&f.query.text) != f.query.exclude
            })
            .collect::<Vec<_>>();
        assert_eq!((f.total(), f.matched()), (total, matches.len()));
        assert_eq!(f.result(), matches.join("\n"));
        let expected_rows: Vec<_> = matches
            .into_iter()
            .flat_map(|line| {
                Wrap::new(line, line.is_ascii(), cols as u16)
                    .map(move |seg| &line[seg.byte_start as usize..seg.byte_end as usize])
            })
            .collect();
        assert_eq!(
            f.visible_rows(usize::MAX).collect::<Vec<_>>(),
            expected_rows,
            "step {i}"
        );
    }
    assert!(f.buffered().prefix.as_ref().unwrap().bytes > f.buffered().output.end() / 2);
    t.feed(b"\x1b]133;D;0\x07other command");
    let b = t.commands()[0].clone();
    let cols = t.cols();
    f.refresh(&mut t, &b, cols);
    assert_eq!(output(&f), extract(&mut t, &b, Part::Output));
}

#[test]
fn live_filter_drops_only_expired_matches_and_wraps() {
    let mut t = Terminal::new(
        32,
        5,
        hayatty_vt::HistoryConfig {
            block_bytes: 128,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        },
    );
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    let b = t.commands()[0].clone();
    // 小さい出力を保持する経路でも、十分な回数の部分破棄を試す。
    for i in 0..640 {
        t.feed(format!("{i:05} 日本語の ERROR 行\r\n\r\nok\r\n").as_bytes());
    }
    let mut f = Filter::new(&mut t, &b, false, 12);
    let mut cols = 12;
    for i in 0..32 {
        if i % 5 == 0 {
            f.query.case = i % 2 == 0;
            f.query.exclude = i % 3 == 0;
            f.query.text = if i % 4 == 0 {
                "日本語".into()
            } else {
                "error".into()
            };
            f.apply(cols);
        } else if i % 5 == 1 {
            f.extend_query(" ", cols);
        }
        if i % 4 == 0 {
            cols = if cols == 12 { 31 } else { 12 };
            f.reflow(cols, 4);
        }
        f.scroll_by(-120, 4);
        let top = f.buffered().visible_ranges().next().map(|r| r.start);
        for _ in 0..4 {
            t.history_mut().discard_oldest_block();
        }
        t.feed("新しい日本語の error 行\r\n".as_bytes());
        let before = t.history().stats().unpacked;
        f.refresh(&mut t, &b, cols);
        assert!(t.history().stats().unpacked - before < 10);
        if let Some(top) = top
            && top >= f.buffered().output.head
        {
            assert_eq!(
                f.buffered().visible_ranges().next().map(|r| r.start),
                Some(top)
            );
        }
        assert_like_fresh(&mut t, &b, &f, cols);
    }
    t.feed(b"\x1b]133;D;0\x07other command");
    let b = t.commands()[0].clone();
    f.refresh(&mut t, &b, cols);
    assert_like_fresh(&mut t, &b, &f, cols);
    t.feed(b"\x1b[3J\x1b[2J");
    f.refresh(&mut t, &b, cols);
    assert_like_fresh(&mut t, &b, &f, cols);
}

fn assert_like_fresh(t: &mut Terminal, b: &CommandBlock, f: &Filter, cols: usize) {
    let mut all = Filter::new(t, b, f.query.case, cols);
    all.query.text.clone_from(&f.query.text);
    all.query.exclude = f.query.exclude;
    all.apply(cols);
    assert_eq!(output(f), extract(t, b, Part::Output));
    assert_eq!(
        (f.total(), f.matched(), f.row_count()),
        (all.total(), all.matched(), all.row_count())
    );
    assert_eq!(f.result(), all.result());
    assert_eq!(positions(f), positions(&all));
    all.buffered_mut().offset = f.buffered().offset;
    assert!(f.visible_rows(usize::MAX).eq(all.visible_rows(usize::MAX)));
}

/// 一致した行の範囲と、折り返しの続きが始まる行と位置。残っている出力の先頭から数える。
fn positions(f: &Filter) -> (Vec<Range<usize>>, Vec<(isize, usize)>) {
    let buffer = f.buffered();
    let head = buffer.output.head;
    let lines = buffer.lines.iter().map(|l| l.start - head..l.end - head);
    let breaks = buffer
        .breaks
        .iter()
        .map(|b| (b.row - buffer.row_base, b.byte - head));
    (lines.collect(), breaks.collect())
}

#[test]
fn a_finished_filter_drops_expired_lines_without_reading_the_history() {
    let mut state = 393_u32;
    let mut random = |n: u32| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 16) % n
    };
    let config = hayatty_vt::HistoryConfig {
        block_bytes: 512,
        keep_raw: 0,
        cache_blocks: 0,
        ..Default::default()
    };
    let (mut pruned, mut split) = (0, 0);
    for round in 0..80 {
        let mut t = Terminal::new([12, 31, 80][round % 3], 5, config);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let running = t.commands()[0].clone();
        let mut width = [9, 20, 80][random(3) as usize];
        // 実行中に開いたフィルタと、終わってから開いたフィルタ。
        let mut f = (round % 2 == 0).then(|| Filter::new(&mut t, &running, false, width));
        for i in 0..250 {
            let line = match random(12) {
                0 | 1 => String::new(),
                2 => "0123456789 abcdef ".repeat(random(8) as usize),
                3 | 4 => format!("{i} 日本語の ERROR 行"),
                5 => "漢字e\u{301}".repeat(random(20) as usize),
                // 長さの上限で、履歴の複数の行に分かれる。
                6 if random(40) == 0 => format!("ERROR {}", "あ".repeat(20_000)),
                7 => "  ".into(),
                _ => format!("{i} ok"),
            };
            t.feed(line.as_bytes());
            // 最後は、改行で終わる場合と終わらない場合、空の行の途中で終わる場合。
            let end = ["\r\n", "", "\r\n\x1b[4C"][if i < 249 { 0 } else { random(3) as usize }];
            t.feed(end.as_bytes());
            if i % 50 == 0
                && let Some(f) = &mut f
            {
                f.refresh(&mut t, &running, width);
            }
        }
        t.feed(b"\x1b]133;D;0\x07");
        t.feed("other\r\n".repeat(random(12) as usize).as_bytes());
        let b = t.commands()[0].clone();
        let mut f = match f {
            Some(mut f) => {
                f.refresh(&mut t, &b, width);
                f
            }
            None => Filter::new(&mut t, &b, false, width),
        };
        while f.total() > 0 {
            match random(7) {
                0 => {
                    f.query.text = ["", "error", "日本語", "o", "4 ", "漢字e\u{301}漢"]
                        [random(6) as usize]
                        .into();
                    f.query.case = random(2) == 0;
                    f.query.exclude = random(3) == 0;
                    f.apply(width);
                }
                1 => f.extend_query(["r", " ", "行"][random(3) as usize], width),
                2 => {
                    width = [9, 20, 80][random(3) as usize];
                    f.reflow(width, 4);
                }
                // 終わった後の出力が、画面に残っている末尾を書き換える。
                3 => t.feed(b"\x1b[1;1Hnew\x1b[5;1H"),
                4 => t.resize([12, 31, 80][random(3) as usize], 5),
                _ => t.feed("next\r\n".repeat(random(9) as usize).as_bytes()),
            }
            f.scroll_by(-(random(60) as i32), 4);
            f.refresh(&mut t, &b, width);
            let settled = b.end.unwrap().line < t.first_screen_line_id();
            let top = f.buffered().visible_ranges().next().map(|r| r.start);
            for _ in 0..=random(3) {
                t.history_mut().discard_oldest_block();
            }
            let unpacked = t.history().stats().unpacked;
            f.refresh(&mut t, &b, width);
            if settled && b.end.unwrap().line > t.history().first_id() {
                assert_eq!(t.history().stats().unpacked, unpacked, "round {round}");
                pruned += 1;
                let first = t.history().first_id();
                split += usize::from(t.line_continues_previous(first));
                // 読んでいた行が残っていれば、表示位置は動かない。
                if let Some(top) = top.filter(|&top| top >= f.buffered().output.head) {
                    assert_eq!(f.buffered().visible_ranges().next().unwrap().start, top);
                }
            }
            assert_like_fresh(&mut t, &b, &f, width);
        }
        assert!(f.result().is_empty() && f.row_count() == 0);
    }
    assert!(pruned >= 200 && split >= 5, "{pruned} {split}");
}

#[test]
fn pruning_part_of_a_split_line_can_add_or_remove_a_match() {
    for exclude in [true, false] {
        let mut t = Terminal::new(
            80,
            4,
            hayatty_vt::HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07HEAD");
        let b = t.commands()[0].clone();
        t.feed("日本語".repeat(14000).as_bytes());
        t.feed(b"\r\nHEAD other\r\nthird\r\n");
        t.feed(&b"ok\r\n".repeat(32));
        let mut f = Filter::new(&mut t, &b, false, 41);
        f.query.text = "HEAD".into();
        f.query.exclude = exclude;
        f.apply(41);
        assert!(f.buffered().splits.len() >= 4);
        for _ in 0..4 {
            t.history_mut().discard_oldest_block();
            let first = t.history().first_id();
            assert!(t.line_continues_previous(first));
            f.refresh(&mut t, &b, 41);
            assert_like_fresh(&mut t, &b, &f, 41);
            f.reflow(53, 3);
            assert_like_fresh(&mut t, &b, &f, 53);
            f.reflow(41, 3);
        }
    }
}

#[test]
fn live_filter_skips_old_compressed_blocks_and_recovers_after_eviction() {
    let mut t = Terminal::new(
        32,
        5,
        hayatty_vt::HistoryConfig {
            block_bytes: 256,
            budget_bytes: 32 * 1024,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        },
    );
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
    t.feed(&b"test 0123456789\r\n".repeat(200));
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 32);
    assert_eq!(f.total(), 200);
    let before = t.history().stats().unpacked;
    assert!(before > 10);
    t.feed(b"next\r\n");
    f.refresh(&mut t, &b, 32);
    assert_eq!(f.total(), 201);
    assert!(t.history().stats().unpacked - before <= 3);
    t.feed(&b"new data\r\n".repeat(10_000));
    assert!(t.history().first_id() > b.output.line);
    f.refresh(&mut t, &b, 32);
    finish_scan(&mut f, &mut t);
    let result = f.copy_result(&mut t);
    assert_eq!(result, extract(&mut t, &b, Part::Output));
    assert_eq!(f.total(), result.lines().count());
    assert!(!result.contains("test"));
}

#[test]
fn filter_reflows_from_the_same_text_and_keeps_empty_lines() {
    let mut t = Terminal::new(20, 4, Default::default());
    let text = "abcd日本語\n\néÉe\u{301}\n0123456789\n\nlast";
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07show\r\n\x1b]133;C\x07");
    t.feed(text.replace('\n', "\r\n").as_bytes());
    t.feed(b"\r\n\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 5);
    assert_eq!(f.result(), text);
    assert_eq!(
        f.visible_rows(4).collect::<Vec<_>>(),
        ["abcd", "日本", "語", ""]
    );
    f.scroll_by(-5, 2);
    f.reflow(10, 2);
    assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["0123456789", ""]);
    assert_eq!(f.result(), text);
    f.query.text = "É".into();
    f.apply(2);
    assert_eq!(f.result(), "éÉe\u{301}");
    f.query.text = "missing".into();
    f.apply(2);
    assert_eq!(f.matched(), 0);
    assert_eq!(f.result(), "");
    assert_eq!(f.visible_rows(1).count(), 0);
}

#[test]
fn copy_uses_each_prompts_last_symbol_once_and_preserves_output() {
    for (prompt, shell, symbol) in [
        ("PS C:\\開発\\Hayatty> ", "PowerShell", ">"),
        ("user@host:~$ ", "PowerShell", "$"),
        ("ホスト\r\n\x1b[32m%\x1b[0m ", "zsh", "%"),
        ("root# ", "zsh", "#"),
        ("❯ ", "PowerShell", ">"),
        ("❯ ", "zsh", "$"),
    ] {
        let mut t = Terminal::new(16, 5, Default::default());
        t.feed(format!("\x1b]133;A\x07{prompt}\x1b]133;B\x07echo 日本語の長いコマンド\r\n\x1b]133;C\x07first\r\nsecond\r\n\x1b]133;D;0\x07").as_bytes());
        let b = t.commands()[0].clone();
        let command = format!("{symbol} echo 日本語の長いコマンド");
        assert_eq!(with_prompt(&mut t, &b, Part::Command, shell), command);
        assert_eq!(
            with_prompt(&mut t, &b, Part::Both, shell),
            format!("{command}\nfirst\nsecond")
        );
        assert_eq!(extract(&mut t, &b, Part::Output), "first\nsecond");
        assert_eq!(
            extract(&mut t, &b, Part::Command),
            "echo 日本語の長いコマンド"
        );
    }
}

fn encode(command: &str) -> String {
    command.bytes().map(|b| format!("%{b:02X}")).collect()
}

// 右側に `1 I` を出す zsh で `lines` を実行したときの出力。右側は、入力を待つ前に書いてある。
fn run_in_zsh(t: &mut Terminal, lines: &[&str], output: &str) -> CommandBlock {
    let (right, back) = (t.cols() - 6, t.cols() - 3);
    let typed = lines.join("\r\r\n\r\x1b[Jfor> \x1b[K");
    let url = encode(&lines.join("\n"));
    t.feed(
        format!(
            "\x1b]133;A;cwd=/tmp\x07$ \x1b]133;B\x07\x1b[K\x1b[{right}C1 I\x1b[{back}D{typed}\r\r\n\
             \x1b]133;C;cmdline_url={url}\x07{output}\x1b]133;D;0\x07"
        )
        .as_bytes(),
    );
    t.commands().back().unwrap().clone()
}

#[test]
fn output_that_ends_at_the_right_edge_is_copied_to_the_last_character() {
    for output in ["1234567890", "日本語日本", "12345678901234567890"] {
        let mut t = Terminal::new(10, 8, Default::default());
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07{output}").as_bytes());
        for mark in ["", "\x1b]133;D;0\x07"] {
            t.feed(mark.as_bytes());
            let b = t.commands()[0].clone();
            assert_eq!(extract(&mut t, &b, Part::Output), output);
            assert_eq!(extract(&mut t, &b, Part::Both), format!("run\n{output}"));
            let mut filter = Filter::new(&mut t, &b, false, 10);
            assert_eq!(filter.result(), output);
            filter.query.text = output.into();
            filter.apply(10);
            assert_eq!(filter.result(), output);
        }
    }
}

#[test]
fn copies_and_filters_stay_the_same_while_a_very_long_line_leaves_the_screen() {
    for long in ["x".repeat(17_000), "日本語".repeat(6000)] {
        let mut t = Terminal::new(80, 24, Default::default());
        let runs = [("long", long.as_str()), ("echo next", "next")];
        for (command, output) in runs {
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n").as_bytes());
            t.feed(format!("\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07").as_bytes());
        }
        let blocks = [0, 1].map(|n| t.commands()[n].clone());
        let mut filters = blocks.each_ref().map(|b| Filter::new(&mut t, b, false, 80));
        for lines in 0..300 {
            for ((command, output), (b, f)) in runs.iter().zip(blocks.iter().zip(&mut filters)) {
                assert_eq!(extract(&mut t, b, Part::Command), *command, "{lines}");
                assert_eq!(extract(&mut t, b, Part::Output), *output, "{lines}");
                f.refresh(&mut t, b, 80);
                assert_eq!(f.result(), *output, "{lines}");
            }
            t.feed(b"more\r\n");
        }
    }
}

#[test]
fn right_and_continuation_prompts_are_left_out_of_a_copied_command() {
    for lines in [
        &["echo hello"][..],
        &["echo 日本語 100%"],
        &["for i in 1 2; do", "echo $i", "done"],
        &[
            "if true; then",
            "",
            "  echo 折り返して 2 行に分かれる長い行",
            "fi",
        ],
    ] {
        let mut t = Terminal::new(40, 12, Default::default());
        let b = run_in_zsh(&mut t, lines, "one\r\n\r\ntwo\r\n");
        let command = lines.join("\n");
        let both = format!("{command}\none\n\ntwo");
        assert_eq!(extract(&mut t, &b, Part::Command), command);
        assert_eq!(extract(&mut t, &b, Part::Both), both);
        assert_eq!(
            with_prompt(&mut t, &b, Part::Command, "zsh"),
            format!("$ {command}")
        );
        assert_eq!(
            with_prompt(&mut t, &b, Part::Both, "zsh"),
            format!("$ {both}")
        );
        assert_eq!(Filter::new(&mut t, &b, false, 40).command, command);
        assert_eq!(extract(&mut t, &b, Part::Output), "one\n\ntwo");
        assert_eq!(extract(&mut t, &b, Part::Prompt), "$ ");
        assert_eq!(extract(&mut t, &b, Part::Directory), "/tmp");
    }
}

#[test]
fn a_right_prompt_makes_no_other_difference_to_a_copy() {
    const PARTS: [Part; 4] = [Part::Command, Part::Output, Part::Both, Part::Prompt];
    for command in [
        "ls",
        "echo  日本語  ",
        "echo 折り返して 2 行に分かれる長いコマンド",
    ] {
        for output in ["", "\r\n", "one", "one\r\n", "\r\none\r\n\r\n"] {
            // シェルがコマンドを伝えても、右側のプロンプトが無ければ画面から取り出す。
            let [before, plain] = ["", &format!(";cmdline_url={}", encode(command))].map(|info| {
                let mut t = Terminal::new(40, 8, Default::default());
                t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n").as_bytes());
                t.feed(format!("\x1b]133;C{info}\x07{output}\x1b]133;D;0\x07").as_bytes());
                let b = t.commands()[0].clone();
                assert!(b.command.is_none());
                PARTS.map(|part| extract(&mut t, &b, part))
            });
            assert_eq!(plain, before);
            assert_eq!(plain[0], command);

            let mut t = Terminal::new(60, 8, Default::default());
            let b = run_in_zsh(&mut t, &[command], output);
            assert!(b.command.is_some());
            assert_eq!(PARTS.map(|part| extract(&mut t, &b, part)), before);
        }
    }
}

#[test]
fn a_command_whose_first_line_left_the_history_is_copied_like_any_other() {
    let mut t = Terminal::new(
        40,
        4,
        hayatty_vt::HistoryConfig {
            block_bytes: 256,
            ..Default::default()
        },
    );
    let b = run_in_zsh(&mut t, &["if true; then", "seq 1 90", "fi"], "");
    t.feed(&b"output\r\n".repeat(90));
    while t.history().first_id() <= b.input.line {
        t.history_mut().discard_oldest_block();
    }
    let end = Some(t.cursor_position());
    let b = CommandBlock { end, ..b };
    let screen = CommandBlock {
        command: None,
        ..b.clone()
    };
    for part in [Part::Command, Part::Both] {
        let copied = extract(&mut t, &b, part);
        assert_eq!(copied, extract(&mut t, &screen, part));
        assert_eq!(copied, with_prompt(&mut t, &b, part, "zsh"));
    }
}

/// zsh 5.9 と同じ順に書いて、アプリの表示とコピーを確かめる。プロンプトを描く前に、そこから下を
/// 消す。`133;B` は `PROMPT` の最後にあるので、描き直すたびに届く。
struct Zsh {
    app: crate::app::App,
    prompt: &'static str,
    /// 実行した行に描き直すプロンプト。`133;B` は無い。
    short: Option<&'static str>,
    right: &'static str,
    marks_only: bool,
}

impl Zsh {
    fn new(cols: usize, rows: usize, prompt: &'static str) -> Self {
        let mut app = crate::app::tests::app();
        app.tab_mut().term = Terminal::new(cols, rows, Default::default());
        app.tab_mut().term.feed(b"\x1b]133;A;cwd=/tmp\x07");
        let mut zsh = Self {
            app,
            prompt,
            short: None,
            right: "",
            marks_only: false,
        };
        zsh.draw_prompt();
        zsh
    }

    fn term(&mut self) -> &mut Terminal {
        &mut self.app.tab_mut().term
    }

    fn feed(&mut self, text: &str) {
        self.term().feed(text.as_bytes());
    }

    fn draw_prompt(&mut self) {
        self.feed(&format!("\r\x1b[J{}\x1b]133;B\x07\x1b[K", self.prompt));
        self.draw_right();
    }

    fn draw_right(&mut self) {
        let (right, col) = (self.right, self.term().cursor().1);
        if !right.is_empty() {
            let edge = self.term().cols() - 1;
            let (gap, back) = (edge - right.len() - col, edge - col);
            self.feed(&format!("\x1b[{gap}C{right}\x1b[{back}D"));
        }
    }

    /// `start` から描いたプロンプトを `short` に替えて、`line` と一緒に描き直す。
    fn redraw(&mut self, start: TextPos, short: &str, line: &str) {
        let t = self.term();
        let first = t.row_starts().position(|s| s >= start).unwrap();
        let up = t.cursor().0 - first;
        let up = (up > 0).then(|| format!("\x1b[{up}A"));
        self.feed(&format!("\r\r{}\x1b[J{short}", up.unwrap_or_default()));
        if short != "for> " {
            self.draw_right();
        }
        self.feed(&format!("{line}\x1b[K"));
    }

    /// `lines` を打って実行する。`output` を出して `status` で終わり、次のプロンプトを待つ。
    fn run(&mut self, lines: &[&str], output: &str, status: i32) -> CommandBlock {
        let up = self.prompt.matches('\n').count();
        let (row, _) = self.term().cursor();
        let mut start = self.term().text_pos_of(row - up, 0);
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                start = self.term().cursor_position();
                self.feed("\r\x1b[Jfor> \x1b[K");
            }
            self.feed(line);
            if let Some(short) = self.short {
                self.redraw(start, if i == 0 { short } else { "for> " }, line);
            }
            self.feed("\r\r\n");
        }
        let url = format!(";cmdline_url={}", encode(&lines.join("\n")));
        let url = if self.marks_only { "" } else { &url };
        // 出力の後に `%` と、画面の幅に足りない数の空白を書いて、行頭へ戻る。
        let blanks = " ".repeat(self.term().cols() - 1);
        self.feed(&format!(
            "\x1b]133;C{url}\x07{output}%{blanks}\r \r\
             \x1b]133;D;{status}\x07\x1b]133;A;cwd=/tmp\x07"
        ));
        let block = self.term().commands().back().unwrap().clone();
        self.draw_prompt();
        block
    }

    fn copy(&mut self, b: &CommandBlock, part: Part) -> String {
        extract(self.term(), b, part)
    }

    /// 左端の線が付く画面の行。
    fn guided_rows(&self, b: &CommandBlock) -> Vec<usize> {
        let guided = |row| self.app.block_at(row).is_some_and(|a| a.prompt == b.prompt);
        let rows = 0..self.app.tab().term.rows();
        rows.filter(|&row| guided(row)).collect()
    }

    /// コピーとフィルタの見出しに、打ったコマンドと出力だけが入り、その行に線が付くこと。
    fn check(&mut self, b: &CommandBlock, prompt: &str, command: &str, output: &str) {
        let both = format!("{command}\n{output}");
        let context = format!("{prompt:?} {command:?}");
        assert_eq!(self.copy(b, Part::Prompt), prompt, "{context}");
        assert_eq!(self.copy(b, Part::Command), command, "{context}");
        assert_eq!(self.copy(b, Part::Output), output, "{context}");
        assert_eq!(self.copy(b, Part::Both), both, "{context}");
        let symbol = prompt.trim_end().chars().next_back();
        let symbol = symbol.filter(|c| "$%".contains(*c)).unwrap_or('$');
        let [command_copy, both_copy] =
            [Part::Command, Part::Both].map(|part| self.app.copy_part(part));
        assert_eq!(command_copy, format!("{symbol} {command}"), "{context}");
        assert_eq!(both_copy, format!("{symbol} {both}"), "{context}");
        let cols = self.term().cols();
        assert_eq!(Filter::new(self.term(), b, false, cols).command, command);
        let range = b.prompt..b.end.unwrap();
        let starts = self.term().row_starts().enumerate();
        let rows: Vec<_> = starts
            .filter(|(_, start)| range.contains(start))
            .map(|(row, _)| row)
            .collect();
        assert_eq!(self.guided_rows(b), rows, "{context}");
    }
}

fn numbers(count: usize) -> String {
    let lines: Vec<_> = (1..=count).map(|n| n.to_string()).collect();
    lines.join("\r\n") + "\r\n"
}

#[test]
fn a_command_after_clearing_the_screen_has_a_record_of_its_own() {
    for prompt in ["~/project main $ ", "~/project main\r\n$ "] {
        let shown = prompt.replace("\r\n", "\n");
        // 消す前のプロンプトが、画面の途中、一番下、履歴へ流した後の一番下にある。
        for count in [1, 5, 40] {
            let mut z = Zsh::new(30, 9, prompt);
            z.run(&["seq"], &numbers(count), 0);
            z.feed("\x1b[H\x1b[2J");
            z.draw_prompt();
            // 消した行に、前のコマンドの線は残らない。
            assert!((0..9).all(|row| z.app.block_at(row).is_none()));

            let b = z.run(&["seq 4; false"], &numbers(4), 1);
            z.check(&b, &shown, "seq 4; false", "1\n2\n3\n4");
            assert_eq!(b.status, Some(1));
            let height = shown.lines().count() + 4;
            assert_eq!(z.guided_rows(&b), (0..height).collect::<Vec<_>>());

            // 既に履歴にあった行も、画面を消すときに移した行も、前の出力として読める。
            assert_eq!(z.term().commands().len(), 2);
            let old = z.term().commands()[0].clone();
            assert_eq!(z.copy(&old, Part::Command), "seq");
            let kept = numbers(count).replace("\r\n", "\n");
            assert_eq!(z.copy(&old, Part::Output) + "\n", kept);
        }
    }
}

#[test]
fn a_command_keeps_its_record_when_its_prompt_is_shortened() {
    for prompt in ["~/project main $ ", "~/project main\r\n$ "] {
        for (short, right) in [
            ("% ", ""),
            ("❯ ", "12:34"),
            ("[12:34:56] $ ", ""),
            ("\r\n❯ ", ""),
        ] {
            for lines in [
                &["ls"][..],
                &["echo hello, a command longer than the prompt"],
                &["echo 日本語の長いコマンドは画面の右端で折り返して次の行に続く"],
                &["for i in 1 2; do", "echo $i", "done"],
            ] {
                let mut z = Zsh::new(60, 16, prompt);
                (z.short, z.right) = (Some(short), right);
                for (count, status) in [(1, 0), (3, 1), (20, 2)] {
                    let b = z.run(lines, &numbers(count), status);
                    let output = numbers(count).replace("\r\n", "\n");
                    let short = short.replace("\r\n", "\n");
                    z.check(&b, &short, &lines.join("\n"), output.trim_end());
                    assert_eq!(b.status, Some(status));
                }
                assert_eq!(z.term().commands().len(), 3);
            }
        }
    }
}

#[test]
fn output_is_recorded_even_if_the_start_of_the_command_is_unknown() {
    let mut z = Zsh::new(40, 12, "~/project main\r\n$ ");
    z.marks_only = true;
    let b = z.run(&["for i in 1; do", "done"], "1\r\n", 1);
    assert_eq!(z.copy(&b, Part::Command), "for i in 1; do\nfor> done");
    // 短く描き直すと、印だけではコマンドの始まりが分からない。
    z.short = Some("% ");
    let b = z.run(&["echo hello"], "hello\r\n", 3);
    assert_eq!(b.status, Some(3));
    assert_eq!(z.copy(&b, Part::Command), "");
    for part in [Part::Output, Part::Both] {
        assert_eq!(z.app.copy_part(part), "hello");
    }
    assert_eq!(z.guided_rows(&b).len(), 2);
}

#[test]
fn mixed_language_filter_matches_unicode_lowercasing() {
    let mut t = Terminal::new(32, 5, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
    let text = "日本語 ERROR\nOK\nKelvin\nİstanbul\nΟΣ\nΟΣΑ\nログ末尾\n日本語K\n語İ\nＡＢＣ 123\nΟΣ\u{301}\nÉ語\nあア#1";
    t.feed(text.replace('\n', "\r\n").as_bytes());
    t.feed(b"\r\n\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 32);
    for query in [
        "error",
        "K",
        "K",
        "i",
        "ログ",
        "ος",
        "οσ",
        "日本語 k",
        "日本語K",
        "語i",
        "\u{307}",
        "ａｂ",
        "123",
        "É語",
        "あア#1",
        "日本語 error",
    ] {
        f.query.text = query.into();
        f.apply(32);
        let lower = query.to_lowercase();
        let expected = text
            .lines()
            .filter(|s| s.to_lowercase().contains(&lower))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(f.result(), expected, "{query}");
    }
}

#[test]
fn filter_preserves_logical_lines_and_original_output() {
    let mut t = Terminal::new(32, 5, Default::default());
    t.feed("\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07OK\r\nError 日本語\r\nerror two\r\n\x1b]133;D;1\x07".as_bytes());
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 6);
    f.query.text = "error".into();
    f.apply(6);
    assert_eq!(f.result(), "Error 日本語\nerror two");
    assert_eq!(f.matched(), 2);
    f.toggle_case(6);
    assert_eq!(f.result(), "error two");
    f.toggle_exclude(6);
    assert_eq!(f.result(), "OK\nError 日本語");
    assert_eq!(
        extract(&mut t, &b, Part::Output),
        "OK\nError 日本語\nerror two"
    );
}

#[test]
fn filter_restores_the_requested_position_after_width_and_height_changes() {
    let mut t = Terminal::new(32, 5, Default::default());
    t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07");
    t.feed("abc日本語e\u{301}--0123456789abcdefghij\r\n\r\nx\r\n".as_bytes());
    t.feed(b"\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 5);
    f.scroll_by(-3, 2);
    assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["34567", "89abc"]);
    for cols in [6, 7, 40, 10, 3, 2, 9, 5] {
        f.reflow(cols, 2);
    }
    assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["34567", "89abc"]);
    f.scroll_by(-1, 2);
    f.fit(30);
    assert_eq!(f.buffered().offset, 0);
    f.fit(2);
    assert_eq!(f.visible_rows(1).next(), Some("89abc"));
    f.reflow(40, 2);
    assert_eq!(f.row_count(), 3);
    f.query.text = "missing".into();
    f.apply(40);
    f.reflow(5, 2);
    assert_eq!(f.buffered().offset, 0);
    assert_eq!(f.visible_rows(2).next(), None);
}

/// 実行中に画面を消しても、記録は前のコマンドと入れ替わらず、消した後の出力だけを指す。
#[test]
fn a_running_command_that_clears_the_screen_keeps_its_own_record() {
    const PROMPT: &str = "\x1b]133;A\x07$ \x1b]133;B\x07";
    let new = |range: Range<usize>| -> String { range.map(|n| format!("new {n}\r\n")).collect() };
    for erase in [
        "\x1b[H\x1b[2J",
        "\x1b[2J\x1b[H",
        "\x1b[H\x1b[J",
        "\x1b[H\x1b[2J\x1b[3J",
        "\x1b[3J\x1b[H\x1b[2J",
    ] {
        for old in [1, 3, 40] {
            let context = format!("{erase:?} after {old} lines");
            let mut app = crate::app::tests::app();
            app.tab_mut().term = Terminal::new(30, 12, Default::default());
            let mut feed = |text: &str| app.tab_mut().term.feed(text.as_bytes());
            feed(&format!(
                "{PROMPT}seq old\r\n\x1b]133;C\x07{}",
                numbers(old)
            ));
            feed(&format!("\x1b]133;D;0\x07{PROMPT}clear; make test\r\n"));
            feed("\x1b]133;C\x07");
            let term = &mut app.tab_mut().term;
            let previous = term.commands()[0].clone();
            // 画面の外にある行だけが、消した後も残る。
            let top = term.text_pos_of(0, 0);
            let kept = (top > previous.output && !erase.contains("3J"))
                .then(|| term.extract_text(previous.output, top));
            term.feed(erase.as_bytes());
            term.feed(new(1..4).as_bytes());

            let check = |app: &mut crate::app::App, lines: &str, status: bool| {
                let term = &mut app.tab_mut().term;
                let b = term.commands().back().unwrap().clone();
                assert_eq!(
                    (b.end.is_some(), b.status),
                    (status, status.then_some(1)),
                    "{context}"
                );
                let copied = with_prompt(term, &b, Part::Command, "zsh");
                assert_eq!(copied, "$ clear; make test", "{context}");
                let output = extract(term, &b, Part::Output);
                assert_eq!(output, lines.replace("\r\n", "\n").trim_end(), "{context}");
                assert_eq!(
                    app.block_at(0).map(|b| b.output),
                    Some(b.output),
                    "{context}"
                );
            };
            check(&mut app, &new(1..4), false);
            let term = &mut app.tab_mut().term;
            term.feed(new(4..10).as_bytes());
            term.feed(format!("\x1b]133;D;1\x07{PROMPT}").as_bytes());
            check(&mut app, &new(1..10), true);

            let term = &mut app.tab_mut().term;
            let left = term.commands().len() - 1;
            assert_eq!(left, usize::from(kept.is_some()), "{context}");
            if let Some(kept) = kept {
                let b = term.commands()[0].clone();
                assert_eq!(extract(term, &b, Part::Command), "seq old", "{context}");
                assert_eq!(
                    extract(term, &b, Part::Output),
                    kept.trim_end(),
                    "{context}"
                );
            }
        }
    }
}

#[test]
fn the_filter_and_the_selection_follow_a_command_that_clears_the_screen() {
    use crate::{app::tests::connect_output, shell::Output};
    let mut a = crate::app::tests::app();
    let output = connect_output(a.tab_mut());
    let print = |a: &mut crate::app::App, text: &str| {
        output.send(Output::from_bytes(text.as_bytes())).unwrap();
        a.sync_output();
    };
    let prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
    print(
        &mut a,
        &format!("{prompt}watch\r\n\x1b]133;C\x07new 0\r\nother\r\n"),
    );
    a.toggle_filter();
    a.write("new");
    let selected = a.tab().term.commands()[0].prompt;
    a.tab_mut().selected = Some(selected);
    let rows = |a: &crate::app::App| -> Vec<String> {
        let filter = a.tab().filter.as_ref().unwrap();
        filter.visible_rows(9).map(str::to_owned).collect()
    };
    assert_eq!(rows(&a), ["new 0"]);
    // 監視するツールは、同じコマンドの中で何度も画面を消す。
    for n in [1, 3] {
        let text = format!("\x1b[H\x1b[2Jnew {n}\r\nother\r\nnew {}\r\n", n + 1);
        print(&mut a, &text);
        assert_eq!(rows(&a), [format!("new {n}"), format!("new {}", n + 1)]);
        let b = a.tab().term.commands().back().unwrap();
        assert_eq!(a.tab().selected, Some(b.prompt));
        assert_eq!(a.block().map(|b| b.output), Some(b.output));
    }
    // 打った文字が画面に残っていなくても、上に固定する見出しにはコマンドの名前を出す。
    a.toggle_filter();
    print(&mut a, &"line\r\n".repeat(40));
    assert_eq!(a.pinned_name(), Some("watch"));
}
