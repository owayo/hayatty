use super::*;
use crate::app::{KeyModifiers, TerminalKey, tests::app};

fn fixture(cols: usize, rows: usize, output: &str) -> App {
    let mut a = app();
    a.tab_mut().term = Terminal::new(cols, rows, Default::default());
    a.tab_mut().term.feed(output.as_bytes());
    a
}

fn settle(a: &mut App) {
    for _ in 0..a.tab().term.end_line_id() + 100 {
        if !a.search.as_ref().unwrap().pending() {
            return;
        }
        a.search_tick(false);
    }
    panic!("search did not yield a result or stop");
}

#[test]
fn searches_across_commands_without_changing_the_filter_target() {
    let mut a = fixture(
        18,
        3,
        "\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07alpha-旧\r\n\x1b]133;D;0\x07\r\n\
         \x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07beta-新\r\n\x1b]133;D;0\x07",
    );
    let selected = a.tab().term.commands().back().unwrap().prompt;
    a.tab_mut().selected = Some(selected);
    a.toggle_filter();
    assert!(a.filtering());
    a.toggle_history_search();
    assert!(!a.filtering());
    a.write("ALPHA");
    settle(&mut a);
    assert_eq!(a.copy(), "alpha");
    assert!(!a.tab().history.rows.is_empty());
    assert!(a.escape());
    assert!(a.search.is_none());
    assert_eq!(a.tab().selected, Some(selected));
    a.toggle_filter();
    assert_eq!(a.tab().filter.as_ref().unwrap().block, selected);
}

#[test]
fn visits_both_directions_across_wraps_without_prompt_marks() {
    let mut a = fixture(6, 2, "12345Ｈi\r\n---\r\nhi Hi");
    a.toggle_history_search();
    a.paste("hi");
    settle(&mut a);
    assert_eq!(a.copy(), "Hi");
    for expected in ["hi", "Ｈi", "Hi"] {
        a.send_key(TerminalKey::Cursor('A'), KeyModifiers::default());
        settle(&mut a);
        assert_eq!(a.copy(), expected);
    }
    a.send_key(TerminalKey::Enter, KeyModifiers::default());
    settle(&mut a);
    assert_eq!(a.copy(), "Ｈi");
    assert!(a.search_range().is_some_and(|(start, end)| start < end));
}

#[test]
fn folds_kana_and_combining_marks_but_copies_the_original_cells() {
    let mut a = fixture(20, 4, "か\u{3099}e\u{301} ｶﾞÉ ガé");
    a.toggle_history_search();
    a.write("ガé");
    settle(&mut a);
    assert_eq!(a.copy(), "ガé");
    a.search_action(SearchAction::Previous);
    settle(&mut a);
    assert_eq!(a.copy(), "ｶﾞÉ");
    a.search_action(SearchAction::Previous);
    settle(&mut a);
    assert_eq!(a.copy(), "ガé");
    a.search_action(SearchAction::Kana);
    settle(&mut a);
    for _ in 0..2 {
        a.search_action(SearchAction::Previous);
        settle(&mut a);
    }
    assert_eq!(a.copy(), "か\u{3099}e\u{301}");
    a.send_key(TerminalKey::Backspace, KeyModifiers::default());
    assert_eq!(a.search.as_ref().unwrap().query, "ガ");
}

#[test]
fn follows_new_output_after_a_miss_and_forgets_erased_history() {
    let mut a = fixture(16, 2, "old\r\nwait");
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    assert!(a.search_range().is_none());
    a.tab_mut().term.feed(b"\r\nneedle\r\nmore\r\nlast");
    a.search_tick(true);
    settle(&mut a);
    assert_eq!(a.copy(), "needle");
    a.tab_mut().term.feed(b"\x1b[3J");
    a.search_tick(true);
    settle(&mut a);
    assert!(a.search_range().is_none());
    assert!(!a.search_tick(false));
}

#[test]
fn editing_or_switching_tabs_cancels_a_partial_scan() {
    let mut a = fixture(20, 2, &format!("old\r\n{}new", "row\r\n".repeat(5000)));
    a.toggle_history_search();
    a.write("old");
    a.search_tick(false);
    assert!(a.search.as_ref().unwrap().pending());
    a.write("er");
    settle(&mut a);
    assert!(a.search_range().is_none());
    a.send_key(TerminalKey::Backspace, KeyModifiers::default());
    assert!(a.search.as_ref().unwrap().pending());
    a.select_tab(0);
    assert!(a.search.is_none());
    assert!(!a.search_tick(false));
}

#[test]
fn the_match_stays_in_view_after_reflow_and_tab_switch() {
    let mut a = fixture(
        12,
        3,
        &format!("{}needle\r\n{}", "あ".repeat(200), "z\r\n".repeat(10)),
    );
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    for cols in [23, 7, 18] {
        a.resize(
            a.left() + 2 * crate::app::PAD + cols * a.font.cell_width(),
            crate::app::GRID_VERTICAL_INSETS + 3 * a.font.line_height(),
        );
        settle(&mut a);
        let (start, end) = a.search_range().unwrap();
        assert!(start < end);
        assert_eq!(a.copy(), "needle");
    }
    let top = a.tab().pos((0, 0));
    a.select_tab(0);
    a.select_tab(1);
    assert!(!a.searching());
    assert_eq!(a.tab().pos((0, 0)), top);
}

#[test]
fn closing_the_last_tab_in_the_strip_cancels_search_before_reselection() {
    let mut a = fixture(20, 2, "active");
    a.toggle_history_search();
    a.write("active");
    a.close(1);
    assert!(!a.searching());
    assert_eq!(a.workspace().active, 0);
    assert!(!a.search_tick(false));
}

#[test]
fn resumes_after_joined_emoji_in_a_compressed_line() {
    let line = format!("{}👩‍💻{}👩‍💻終了", "あ".repeat(127), "か".repeat(127));
    let mut term = Terminal::new(
        80,
        2,
        crate::app::HistoryConfig {
            block_bytes: 256,
            keep_raw: 0,
            ..Default::default()
        },
    );
    term.feed(line.as_bytes());
    term.feed(b"\r\n1\r\n2\r\n3\r\n");
    let mut matcher = Matcher::new("👩‍💻終了", false);
    let mut step = || {
        term.with_logical_line(0, |text, ascii, clusters| {
            matcher.line(text, ascii, clusters, 0..u32::MAX, true, Instant::now())
        })
        .unwrap()
    };
    assert_eq!(step(), Poll::Pending);
    assert_eq!(step(), Poll::Pending);
    assert_eq!(step(), Poll::Ready(Some((510, 516))));
}

#[test]
fn resumes_inside_a_match_without_replacing_the_source_offsets() {
    let text = format!("{}ｶﾞe\u{301}", "x".repeat(127));
    let mut matcher = Matcher::new("ガé", false);
    let mut step = || {
        matcher.line(
            &text,
            false,
            Default::default(),
            0..u32::MAX,
            true,
            Instant::now(),
        )
    };
    assert_eq!(step(), Poll::Pending);
    assert_eq!(step(), Poll::Ready(Some((127, 130))));
}

#[test]
fn overlapping_matches_retain_their_positions_and_ime_only_searches_on_commit() {
    let mut a = fixture(12, 2, "aaa");
    a.toggle_history_search();
    a.marked.push_str("aa");
    assert!(!a.search.as_ref().unwrap().pending());
    a.marked.clear();
    a.write("aa");
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.cell, 1);
    a.send_key(
        TerminalKey::Enter,
        KeyModifiers {
            shift: true,
            ..Default::default()
        },
    );
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.cell, 0);
    a.send_key(TerminalKey::Enter, KeyModifiers::default());
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.cell, 1);
    a.write("\x1b[5~");
    assert_eq!(a.search.as_ref().unwrap().query, "aa");
    assert!(a.escape());
    assert!(!a.searching());
}

#[test]
fn query_limit_preserves_utf8_and_closing_cancels_the_wake() {
    let mut a = fixture(12, 2, "");
    a.toggle_history_search();
    a.paste(&"あ".repeat(400));
    assert_eq!(a.search.as_ref().unwrap().query.len(), 510);
    a.escape();
    assert!(!a.search_tick(false));
}

#[test]
fn wrapped_match_keeps_its_cell_after_background_reflow() {
    let mut a = fixture(8, 3, "0123456789target-tail\r\n1\r\n2\r\n3\r\n4");
    a.toggle_history_search();
    a.write("target");
    settle(&mut a);
    assert_eq!(a.copy(), "target");
    let anchor = a.tab().history_anchor.unwrap();
    assert_eq!(anchor.cell, 10);
    assert_eq!(a.tab().history.row_text(0), "89target");
    a.escape();
    a.select_tab(0);
    let (w, h) = a
        .grid_window_size(10, 3, (0, 0), (i32::MAX, i32::MAX))
        .unwrap();
    a.resize(w, h);
    assert!(a.spaces[0].tabs[1].history.rows.is_empty());
    a.select_tab(1);
    assert_eq!(a.tab().history_anchor, Some(anchor));
    assert_eq!(a.tab().history.row_text(0), "target-tai");
}

#[test]
fn extending_a_miss_reuses_only_fully_checked_history_lines() {
    let mut a = fixture(20, 2, &format!("old\r\n{}live", "日本語\r\n".repeat(5000)));
    a.toggle_history_search();
    a.write("q");
    a.search_tick(false);
    let search = a.search.as_ref().unwrap();
    let remaining = search.scan.as_ref().unwrap().line;
    let missed = search.missed_from;
    assert_eq!(missed, (remaining + 1).min(search.screen));
    a.write("z");
    assert_eq!(a.search.as_ref().unwrap().missed_from, missed);
    settle(&mut a);
    let first = a.tab().term.history().first_id();
    assert_eq!(a.search.as_ref().unwrap().missed_from, first);
    a.write("x");
    assert_eq!(a.search.as_ref().unwrap().missed_from, first);
    // Two ticks cover both live rows even when each exhausts the deadline.
    // Their 2 x 2048 line budget cannot cover the full 5000-line history.
    a.search_tick(false);
    a.search_tick(false);
    assert!(!a.search.as_ref().unwrap().pending());
    assert!(a.search_hit().is_none());

    // A shorter query must also see matches in the previously skipped range.
    a.write("\x08");
    assert_eq!(
        a.search.as_ref().unwrap().missed_from,
        a.tab().term.first_screen_line_id()
    );
}

#[test]
fn extending_a_hit_rechecks_its_line_and_searches_older_lines() {
    let mut a = fixture(24, 2, "abc\r\nab a\r\n日本語\r\n1\r\n2");
    a.toggle_history_search();
    a.write("a");
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.cell, 3);
    a.write("b");
    assert_eq!(a.search.as_ref().unwrap().missed_from, 2);
    settle(&mut a);
    assert_eq!(a.copy(), "ab");
    a.write("c");
    settle(&mut a);
    assert_eq!(a.copy(), "abc");
    a.write("\x08");
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.line, 1);
}

#[test]
fn a_composing_suffix_or_kana_toggle_can_create_an_earlier_match() {
    let mut a = fixture(20, 2, "が\r\nガ\r\n1\r\n2");
    a.toggle_history_search();
    a.write("か");
    settle(&mut a);
    assert!(a.search_hit().is_none());
    a.write("\u{3099}");
    settle(&mut a);
    assert_eq!(a.copy(), "が");
    a.search_action(SearchAction::Kana);
    settle(&mut a);
    assert_eq!(a.copy(), "ガ");
}

#[test]
fn output_and_eviction_during_an_extended_scan_do_not_hide_new_matches() {
    let mut a = fixture(16, 2, &"行\r\n".repeat(5000));
    a.toggle_history_search();
    a.write("q");
    a.search_tick(false);
    a.write("z");
    a.tab_mut().term.feed(b"\r\nqzx\r\nmore\r\nlast");
    a.search_tick(true);
    settle(&mut a);
    assert_eq!(a.copy(), "qz");
    a.write("x");
    a.tab_mut().term.feed(b"\x1b[3J\r\nQZX");
    a.search_tick(true);
    settle(&mut a);
    assert_eq!(a.copy(), "QZX");
}
