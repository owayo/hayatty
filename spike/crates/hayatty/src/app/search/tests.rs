use super::*;
use crate::app::{HistoryConfig, KeyModifiers, TerminalKey, tests::app};
use hayatty_vt::history::MAX_LINE_CELLS;
use std::cell::Cell;

thread_local! {
    // Tell a search which resumes from one which starts over.
    pub(super) static LINES_READ: Cell<u64> = const { Cell::new(0) };
    pub(super) static SPLITS_FOLDED: Cell<u64> = const { Cell::new(0) };
    pub(super) static SPLIT_LOOKUPS: Cell<u64> = const { Cell::new(0) };
}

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

fn output(a: &mut App, bytes: &[u8]) {
    a.tab_mut().term.feed(bytes);
    a.search_tick(true);
}

// Stop at the first look at the clock, however fast this machine is.
fn step(a: &mut App, received: bool) {
    a.search_until(received, Instant::now());
}

// Count the lines handed to the matcher until the search settles.
fn lines_read(a: &mut App, act: impl FnOnce(&mut App)) -> u64 {
    LINES_READ.set(0);
    act(a);
    settle(a);
    LINES_READ.get()
}

fn settled_line(a: &mut App) -> u64 {
    let reach = a.search.as_ref().unwrap().matcher.pattern().len();
    Blocks::default().settled(&mut a.tab_mut().term, reach)
}

fn visible_lines(a: &App) -> u64 {
    a.tab().term.end_line_id() - a.tab().term.first_screen_line_id()
}

// The lines on the screen, and the ones which go on there.
fn open_lines(a: &mut App) -> u64 {
    let settled = settled_line(a);
    a.tab().term.end_line_id() - settled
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
fn starts_over_when_the_start_of_the_first_line_is_erased() {
    // Only the start of the line matched, and the scan has not finished the line.
    let text = "HIT".to_owned() + &"x".repeat(1037) + "BAD" + &"x".repeat(957);
    let mut a = fixture(80, 12, &text);
    a.toggle_history_search();
    a.write("HIT");
    step(&mut a, false);
    assert!(a.search.as_ref().unwrap().matcher.partial());
    a.tab_mut().term.history_mut().clear();
    settle(&mut a);
    assert!(a.search_range().is_none());

    // Without the letter before it, the mark at the start of the screen matches.
    let text = "x".repeat(79) + "ｶﾞz" + &"\r\n".repeat(11);
    let mut a = fixture(80, 12, &text);
    a.toggle_history_search();
    a.write("ﾞz");
    settle(&mut a);
    assert!(a.search_range().is_none());
    a.tab_mut().term.history_mut().clear();
    a.search_tick(false);
    settle(&mut a);
    assert_eq!(a.copy(), "ﾞz");
}

#[test]
fn a_partial_prefilter_restarts_after_edits_eviction_and_screen_writes() {
    // The scan stops with "hi" at the end of its first chunk.
    let line = "HIT".to_owned() + &"x".repeat(4091) + "hi" + &"x".repeat(1024);
    let mut a = fixture(80, 64, &line);
    a.toggle_history_search();
    a.write("hits");
    step(&mut a, false);
    assert!(a.search.as_ref().unwrap().matcher.partial());
    a.write("\x08");
    settle(&mut a);
    assert_eq!(a.copy(), "HIT");

    a.write("s");
    step(&mut a, false);
    assert!(a.search.as_ref().unwrap().matcher.partial());
    output(&mut a, b"\x1b[Hhits");
    settle(&mut a);
    assert_eq!(a.copy(), "hits");

    // Search forwards so the old line is still being checked when it disappears.
    let mut a = fixture(80, 2, &(line + "\r\nHits\r\nlast"));
    a.toggle_history_search();
    a.write("hits");
    a.search_action(SearchAction::Next);
    step(&mut a, false);
    assert!(a.search.as_ref().unwrap().matcher.partial());
    a.tab_mut().term.history_mut().clear();
    settle(&mut a);
    assert_eq!(a.copy(), "Hits");
}

#[test]
fn editing_or_switching_tabs_cancels_a_partial_scan() {
    let mut a = fixture(20, 2, &format!("old\r\n{}new", "row\r\n".repeat(5000)));
    a.toggle_history_search();
    a.write("old");
    step(&mut a, false);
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
fn pasting_skips_leading_controls_and_stops_after_the_first_line() {
    let mut a = fixture(16, 2, "needle");
    a.toggle_history_search();
    a.paste("\r\n\tneedle\r\nother");
    settle(&mut a);
    assert_eq!(a.search.as_ref().unwrap().query, "needle");
    assert!(a.search_hit().is_some());
    a.paste("\t\n");
    a.write("\x1b[5~");
    assert_eq!(a.search.as_ref().unwrap().query, "needle");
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
    let missed = |a: &App| a.search.as_ref().unwrap().missed.clone();
    let screen = a.tab().term.first_screen_line_id();
    a.toggle_history_search();
    a.write("q");
    LINES_READ.set(0);
    // Both live rows, then a part of the history. Output does not set it back.
    for _ in 0..3 {
        a.tab_mut().term.feed(b"\rlive");
        step(&mut a, true);
    }
    let remaining = a.search.as_ref().unwrap().scan.as_ref().unwrap().line;
    assert!((1..screen - 1).contains(&remaining));
    // The interrupted scan carries on from where it stopped.
    a.write("z");
    assert_eq!(missed(&a), remaining + 1..screen);
    settle(&mut a);
    assert_eq!(missed(&a), 0..screen);
    assert_eq!(LINES_READ.get(), screen + 2 * visible_lines(&a));
    assert_eq!(lines_read(&mut a, |a| _ = a.write("x")), visible_lines(&a));
    assert!(a.search_hit().is_none());

    // A shorter query must also see matches in the previously skipped range.
    a.write("\x08");
    assert_eq!(missed(&a), 0..0);
    assert_eq!(lines_read(&mut a, |_| {}), a.tab().term.end_line_id());
}

#[test]
fn extending_a_hit_rechecks_its_line_and_searches_older_lines() {
    let mut a = fixture(24, 2, "abc\r\nab a\r\n日本語\r\n1\r\n2");
    a.toggle_history_search();
    a.write("a");
    settle(&mut a);
    assert_eq!(a.search_hit().unwrap().0.cell, 3);
    a.write("b");
    assert_eq!(a.search.as_ref().unwrap().missed, 2..3);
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
    step(&mut a, false);
    a.write("z");
    a.tab_mut().term.feed(b"\r\nqzx\r\nmore\r\nlast");
    step(&mut a, true);
    assert!(a.search.as_ref().unwrap().pending());
    settle(&mut a);
    assert_eq!(a.copy(), "qz");
    a.write("x");
    a.tab_mut().term.feed(b"\x1b[3J\r\nQZX");
    a.search_tick(true);
    settle(&mut a);
    assert_eq!(a.copy(), "QZX");
}

#[test]
fn output_between_keystrokes_only_costs_the_new_and_visible_lines() {
    let mut a = fixture(20, 4, &"日本語 log\r\n".repeat(3000));
    a.toggle_history_search();
    assert_eq!(lines_read(&mut a, |a| _ = a.write("q")), 3001);
    for text in [
        "\x07",
        "\x1b]0;title\x07",
        "\rspinner",
        "\x1b[2;1H上書き\x1b[4;1H",
        "\r\nnext",
        "\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6",
        // The part of a wrapped line which has left the screen can still grow.
        "\r\n折り返して画面の外まで続く長い行のうち、まだ終わっていない部分",
        "も、続きが届いたら調べ直す。ここで、ようやく行が終わる。\r\n1\r\n2\r\n3",
    ] {
        let screen = a.tab().term.first_screen_line_id();
        let read = lines_read(&mut a, |a| output(a, text.as_bytes()));
        let added = a.tab().term.first_screen_line_id() - screen;
        assert_eq!(read, added + visible_lines(&a), "{text:?}");
        let read = lines_read(&mut a, |a| _ = a.write("z"));
        assert_eq!(read, visible_lines(&a), "{text:?}");
        assert!(a.search_hit().is_none());
    }
    // Neither moving on nor another width makes the finished lines match.
    for action in [SearchAction::Next, SearchAction::Previous] {
        let read = lines_read(&mut a, |a| a.search_action(action));
        assert_eq!(read, visible_lines(&a));
    }
    for cols in [7, 33] {
        let screen = a.tab().term.first_screen_line_id();
        a.tab_mut().term.resize(cols, 4);
        let read = lines_read(&mut a, |a| output(a, b""));
        let added = a.tab().term.first_screen_line_id() - screen;
        assert_eq!(read, added + visible_lines(&a), "{cols}");
    }
}

#[test]
fn a_match_in_the_history_is_checked_again_without_the_lines_after_it() {
    let mut a = fixture(
        20,
        4,
        &format!("needle\r\n{}", "日本語 log\r\n".repeat(3000)),
    );
    a.toggle_history_search();
    assert_eq!(lines_read(&mut a, |a| _ = a.write("n")), 3002);
    for text in ["e", "e", "d", "l", "e"] {
        // The match cannot change, so nothing is read before the next letter.
        assert_eq!(lines_read(&mut a, |a| output(a, "\r\n日本".as_bytes())), 0);
        let read = lines_read(&mut a, |a| _ = a.write(text));
        assert_eq!(read, 1 + visible_lines(&a) + 1, "{text:?}");
        assert_eq!(a.search_hit().unwrap().0.line, 0);
    }
    assert_eq!(a.copy(), "needle");
}

#[test]
fn a_new_match_next_to_the_known_lines_is_not_skipped() {
    let mut a = fixture(20, 3, &format!("needle\r\n{}", "log\r\n".repeat(20)));
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    let screen = a.tab().term.first_screen_line_id();
    assert_eq!(a.search.as_ref().unwrap().missed, 1..screen);
    output(&mut a, b"\x1b[1;1Hneedle\x1b[3;1H");
    for (action, line) in [
        (SearchAction::Next, screen),
        (SearchAction::Previous, 0),
        (SearchAction::Next, screen),
        (SearchAction::Next, 0),
        (SearchAction::Previous, screen),
    ] {
        a.search_action(action);
        settle(&mut a);
        assert_eq!(a.search_hit().unwrap().0.line, line);
    }
}

#[test]
fn a_match_which_comes_and_goes_on_the_screen_reads_the_history_once() {
    let mut a = fixture(20, 4, &"日本語 log\r\n".repeat(3000));
    output(&mut a, b"\x1b[2;1Hqz\x1b[4;1H");
    a.toggle_history_search();
    assert_eq!(lines_read(&mut a, |a| _ = a.write("q")), 3);
    // Go up from the old match, then come back from the last line to the new one.
    let moved = b"\x1b[2;1H\x1b[K\x1b[3;1Hqz\x1b[4;1H";
    assert_eq!(lines_read(&mut a, |a| output(a, moved)), 3001);
    assert_eq!(a.copy(), "q");
    for text in [
        "\x1b[3;1H\x1b[K\x1b[4;1H",
        "qz",
        "\r\x1b[K",
        "\x1b[1;1Hqz\x1b[4;1H",
        "\x1b[2J",
        "qz\r\n1",
        "\x1b[1A\r12\x1b[1B",
    ] {
        let read = lines_read(&mut a, |a| output(a, text.as_bytes()));
        assert_eq!(a.search_hit().is_some(), text.contains("qz"), "{text:?}");
        assert!(read <= 2 * visible_lines(&a), "{text:?}: {read}");
    }
}

#[test]
fn lines_dropped_from_the_history_do_not_restart_the_search() {
    let mut a = app();
    a.tab_mut().term = Terminal::new(
        20,
        4,
        HistoryConfig {
            budget_bytes: 32 * 1024,
            block_bytes: 512,
            ..Default::default()
        },
    );
    let mut n = 0;
    let mut lines = |count| {
        let from = n;
        n += count;
        (from..n).map(|i| format!("{i} 行\r\n")).collect::<String>()
    };
    a.tab_mut().term.feed(lines(4000).as_bytes());
    a.toggle_history_search();
    a.write("q");
    settle(&mut a);
    for _ in 0..5 {
        let first = a.tab().term.history().first_id();
        let screen = a.tab().term.first_screen_line_id();
        let read = lines_read(&mut a, |a| output(a, lines(200).as_bytes()));
        assert!(a.tab().term.history().first_id() > first);
        let added = a.tab().term.first_screen_line_id() - screen;
        assert_eq!(read, added + visible_lines(&a));
        let read = lines_read(&mut a, |a| _ = a.write("z"));
        assert_eq!(read, visible_lines(&a));
    }
    // Every line which the search knew about is gone.
    let read = lines_read(&mut a, |a| output(a, b"\x1b[3Jqzzzzz"));
    assert_eq!(read, 1);
    assert_eq!(a.copy(), "qzzzzz");
}

#[test]
fn a_scan_looks_at_the_clock_often_and_unpacks_each_block_once() {
    let long = "長い行".repeat(500);
    for (line, count) in [("", 20_000), ("日本語 log", 20_000), (&long, 100)] {
        let mut a = fixture(20, 2, &format!("{line}\r\n").repeat(count));
        a.toggle_history_search();
        a.write("q");
        let blocks = a.tab().term.history().memory().packed_blocks;
        assert!(blocks > 0);
        while a.search.as_ref().unwrap().pending() {
            LINES_READ.set(0);
            step(&mut a, false);
            let read = LINES_READ.get() as usize;
            assert!(read <= 1 + 2048 / (line.len() + 16), "{read}");
        }
        let history = a.tab().term.history();
        assert_eq!(history.stats().unpacked, blocks as u64);
        // Leave the blocks kept for scrolling alone.
        assert_eq!(history.memory().cache, 0);
    }
}

#[test]
fn finds_text_with_a_voiced_mark_after_each_of_several_splits() {
    let limit = MAX_LINE_CELLS as usize;
    let mut a = fixture(64, 5, &"x".repeat(limit - 9));
    let term = &mut a.tab_mut().term;
    term.feed("ｶﾞabｶﾞcdｶﾞz".as_bytes());
    // Writing the last cell again splits the line there, if it is long enough by then.
    for (cols, row) in [(70, 3), (89, 2)] {
        term.resize(cols, 5);
        term.feed(format!("\x1b[{row};{cols}Hｶﾞ").as_bytes());
    }
    let lines: Vec<_> = (0..term.end_line_id())
        .map(|line| term.logical_line_text(line).unwrap())
        .collect();
    let ends: Vec<_> = lines
        .iter()
        .map(|line| line.trim_start_matches('x'))
        .collect();
    assert_eq!(ends, ["ｶ", "ﾞabｶ", "ﾞcdｶ", "ﾞz"]);
    a.toggle_history_search();
    a.write("ガabガcdガz");
    settle(&mut a);
    assert_eq!(a.copy(), "ｶﾞabｶﾞcdｶﾞz");
}

#[test]
fn a_scan_of_a_line_that_was_split_unpacks_each_block_once() {
    // A single line, which goes on to the screen.
    let filler = "長い行の途中 and more ".repeat(100_000);
    let mut a = fixture(200, 50, &format!("needle {filler}needle"));
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    let blocks = a.tab().term.history().memory().packed_blocks as u64;
    assert!(blocks > 10);
    for action in [SearchAction::Previous, SearchAction::Next] {
        let hit = a.search.as_ref().unwrap().hit;
        // Showing a result reads the blocks around it. Only count those of the scan.
        a.tab_mut().latest();
        let before = a.tab().term.history().stats().unpacked;
        let search = a.search.as_mut().unwrap();
        (search.blocks, search.missed) = Default::default();
        a.search_action(action);
        while a.search.as_ref().unwrap().pending() {
            assert_eq!(a.tab().term.history().memory().cache, 0);
            step(&mut a, false);
        }
        assert_ne!(a.search.as_ref().unwrap().hit, hit);
        let read = a.tab().term.history().stats().unpacked - before;
        // The first split is found after the next block has gone.
        assert!(read <= blocks + 1, "{action:?}: {read}, {blocks}");
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }

    // Most lines are filler, so a search has to go through long misses.
    fn text(&mut self, cells: usize) -> String {
        let letters = match self.below(4) {
            0 => "a B b Ａ あ ア が か\u{3099} ｶﾞ 👩‍💻 -",
            1 => "- = 日 本 a - = 日 本 1",
            _ => "- = 日 本",
        };
        let letters: Vec<_> = letters.split(' ').collect();
        (0..self.below(cells + 1))
            .map(|_| self.pick(&letters))
            .collect()
    }

    fn output(&mut self, cols: usize, rows: usize) -> String {
        let row = 1 + self.below(rows);
        let end = format!("\x1b[{rows}H");
        match self.below(32) {
            0..=5 => (0..=self.below(3))
                .map(|_| self.text(cols * 2) + "\r\n")
                .collect(),
            6 | 7 => (0..20 + self.below(60))
                .map(|_| self.text(cols) + "\r\n")
                .collect(),
            8 => self.text(cols * rows * 3),
            9..=11 => format!("\r{}", self.text(cols)),
            12..=19 => format!("\x1b[{row}H{}\x1b[K{end}", self.text(cols)),
            20..=22 => self
                .pick(&["\x1b[2J", "\x1b[J", "\x1b[1J", "\x1b[H\x1b[J"])
                .into(),
            // Push the top row down, and end the line which leads to it.
            23 => format!("\x1b[H\x1bM{}{end}", self.text(cols)),
            // Scroll the upper rows only.
            24 => format!("\x1b[1;{row}r\x1b[{row}H\n{}\x1b[r{end}", self.text(cols)),
            25 | 26 => self.pick(&["\x07", "\x1b]0;title\x07", "\x1b[31m"]).into(),
            27 => format!("\x1b[?1049h{}\x1b[?1049l", self.text(cols * rows * 2)),
            // Long enough to be stored under two numbers. A match can end up
            // on either side or go across.
            28 => {
                let before = MAX_LINE_CELLS as usize - 3 * cols + self.below(2 * cols);
                let (around, after) = (self.text(4 * cols), self.below(cols * rows * 2));
                format!("{}{around}{}", "-".repeat(before), "-".repeat(after))
            }
            29 => "\x1b[3J".into(),
            _ => self.pick(&["\x1bc", "\r\n", "\r\n"]).into(),
        }
    }
}

// Read every line which is given. `full` never compresses or drops one, so it
// cannot share a mistake there.
fn first_match(
    search: &HistorySearch,
    full: &mut Terminal,
    previous: bool,
    parts: impl IntoIterator<Item = (u64, Range<u32>)>,
) -> Option<Hit> {
    let mut matcher = Matcher::new(&search.query, search.kana);
    let deadline = Instant::now() + Duration::from_secs(3600);
    parts.into_iter().find_map(|(line, starts)| {
        matcher.reset_line();
        // The text can start in the middle of the line.
        let first = full.history().first_cell(line);
        let within = starts.start.saturating_sub(first)..starts.end.saturating_sub(first);
        let found = full.with_logical_line(line, |text, ascii, clusters| {
            matcher.line(text, ascii, clusters, within, previous, deadline)
        });
        let Some(Poll::Ready(found)) = found else {
            panic!("line {line} is missing or takes too long");
        };
        let pos = |cell| TextPos {
            line,
            cell: first + cell,
        };
        let found = found.map(|(start, end)| (pos(start), pos(end)));
        if previous || found.is_none() {
            // It ends after the others.
            return match_across_lines(search, full, line, &starts, previous).or(found);
        }
        found
    })
}

// A match which starts in `line` and ends in one that continues it. Compare the whole text of the
// logical line at every position, without the matcher.
fn match_across_lines(
    search: &HistorySearch,
    full: &mut Terminal,
    line: u64,
    starts: &Range<u32>,
    previous: bool,
) -> Option<Hit> {
    if !full.line_continues_previous(line + 1) {
        return None;
    }
    let (mut text, mut ends) = (String::new(), Vec::new());
    let mut next = line;
    while next == line || full.line_continues_previous(next) {
        let mut cell = full.history().first_cell(next);
        full.with_logical_line(next, |part, _, clusters| {
            for (unit, width) in clusters.cells(part) {
                text += unit;
                let start = TextPos { line: next, cell };
                cell += u32::from(width);
                ends.resize(text.len(), (start, TextPos { line: next, cell }));
            }
        });
        next += 1;
    }
    let mut chars = Vec::new();
    for (index, grapheme) in text.grapheme_indices(true) {
        let (start, end) = (ends[index].0, ends[index + grapheme.len() - 1].1);
        chars.extend(matcher::fold(grapheme, search.kana).map(|ch| (ch, start, end)));
    }
    let pattern: Vec<_> = matcher::fold(&search.query, search.kana).collect();
    let mut hits = (0..chars.len()).filter_map(|at| {
        let found = chars.get(at..at + pattern.len())?;
        let (start, end) = (found.first()?.1, found.last()?.2);
        let across = start.line == line && end.line > line && starts.contains(&start.cell);
        (across && found.iter().zip(&pattern).all(|(a, b)| a.0 == *b)).then_some((start, end))
    });
    if previous {
        hits.next_back()
    } else {
        hits.next()
    }
}

// The same search without a shortcut, once around from `origin`.
fn full_search(
    a: &App,
    full: &mut Terminal,
    previous: bool,
    origin: Option<TextPos>,
) -> Option<Hit> {
    let term = &a.tab().term;
    let first = term.history().first_id();
    let mut parts: Vec<_> = (first..term.end_line_id())
        .map(|line| (line, 0..u32::MAX))
        .collect();
    // The line can be gone from the screen or the history.
    if let Some(p) = origin.filter(|p| (first..term.end_line_id()).contains(&p.line)) {
        let at = (p.line - first) as usize;
        let split = p.cell + u32::from(!previous);
        parts[at].1 = 0..split;
        parts.insert(at + 1, (p.line, split..u32::MAX));
        parts.rotate_left(at + 1);
    }
    if previous {
        parts.reverse();
    }
    first_match(a.search.as_ref().unwrap(), full, previous, parts)
}

#[derive(Default)]
struct Seen {
    // A longer query after a miss, and after an unfinished scan.
    resumed: usize,
    interrupted: usize,
    // Lines which the search knew about left the history.
    dropped: usize,
    // A line was stored under several numbers.
    split: usize,
    // The match on the screen was overwritten.
    lost: usize,
    // The match goes across the split of a long line.
    across: usize,
}

fn compare_with_full_searches(seed: u64, seen: &mut Seen) {
    let mut rng = Rng(seed);
    let (cols, rows) = (4 + rng.below(16), 1 + rng.below(6));
    let config = HistoryConfig {
        budget_bytes: rng.pick(&[6 << 10, 24 << 10, 1 << 20]),
        block_bytes: rng.pick(&[1, 64, 512, 64 << 10]),
        keep_raw: rng.pick(&[0, 2]),
        max_pending: rng.pick(&[0, 0, usize::MAX]),
        cache_blocks: rng.pick(&[0, 1, 4]),
        ..Default::default()
    };
    let unlimited = HistoryConfig {
        budget_bytes: 1 << 30,
        keep_raw: usize::MAX,
        ..Default::default()
    };
    let mut full = Terminal::new(cols, rows, unlimited);
    let mut a = app();
    a.tab_mut().term = Terminal::new(cols, rows, config);
    a.toggle_history_search();
    // The result to expect. Unknown if output arrived or lines were dropped during a scan.
    let mut expected = Some(None);
    for turn in 0..120 {
        let context = format!("seed {seed}, turn {turn}");
        let search = a.search.as_ref().unwrap();
        let (done, hit) = (!search.pending(), search.hit);
        let missing = done && hit.is_none() && !search.query.is_empty();
        let old = Matcher::new(&search.query, search.kana);
        let screen = settled_line(&mut a);
        let term = &a.tab().term;
        let (first, visible) = (term.history().first_id(), term.first_screen_line_id());
        let live = hit.is_some_and(|(_, p)| p.line >= visible);
        // The number of lines to read if no line of the history can match.
        let mut cost = None;
        let mut received = false;
        LINES_READ.set(0);
        match rng.below(20) {
            0..=7 => {
                if rng.below(8) == 0 {
                    let size = (cols + rng.below(3), rows + rng.below(2));
                    a.tab_mut().term.resize(size.0, size.1);
                    full.resize(size.0, size.1);
                } else {
                    let text = rng.output(cols, rows);
                    a.tab_mut().term.feed(text.as_bytes());
                    full.feed(text.as_bytes());
                }
                let term = &a.tab().term;
                assert_eq!(term.end_line_id(), full.end_line_id(), "{context}");
                assert!(term.first_screen_line_id() >= visible, "{context}");
                let kept = term.history().first_pos();
                let oldest = kept.line;
                expected = done.then(|| match hit {
                    // Only a match on the screen can change.
                    Some((p, end)) if p >= kept && end.line < visible => hit,
                    Some((p, _)) if p >= kept => {
                        let cell = p.cell + 1;
                        full_search(&a, &mut full, true, Some(TextPos { cell, ..p }))
                    }
                    _ => full_search(&a, &mut full, true, None),
                });
                if missing {
                    cost = Some(term.end_line_id() - screen.max(oldest));
                    seen.dropped += usize::from(first < oldest && oldest < screen);
                }
                received = true;
                step(&mut a, true);
            }
            8..=11 => {
                let text = ["a", "a", "b", "あ", "か", "\u{3099}", "が", "q", "-", "日"];
                a.write(rng.pick(&text));
                expected = Some(full_search(&a, &mut full, true, None));
                let search = a.search.as_ref().unwrap();
                if search.matcher.extends(&old) {
                    seen.resumed += usize::from(missing);
                    seen.interrupted += usize::from(!done && !search.missed.is_empty());
                    cost = missing.then(|| open_lines(&mut a));
                }
            }
            12 => {
                a.write("\x08");
                expected = Some(full_search(&a, &mut full, true, None));
            }
            13 => {
                a.toggle_history_search();
                a.toggle_history_search();
                expected = Some(None);
            }
            14 => {
                a.search_action(SearchAction::Kana);
                expected = Some(full_search(&a, &mut full, true, None));
            }
            15..=18 => {
                let previous = rng.below(2) == 0;
                a.search_action(if previous {
                    SearchAction::Previous
                } else {
                    SearchAction::Next
                });
                let origin = hit.map(|(p, _)| p);
                expected = Some(full_search(&a, &mut full, previous, origin));
                cost = missing.then(|| open_lines(&mut a));
            }
            // Look for what stands on both sides of a split.
            _ => {
                let mut lines = (first + 1..term.end_line_id()).rev();
                if let Some(line) = lines.find(|&line| full.line_continues_previous(line)) {
                    let (left, right) = (1 + rng.below(3), 1 + rng.below(3));
                    let near = full.with_logical_line(line - 1, |text, _, _| {
                        let skipped = text.graphemes(true).count().saturating_sub(left);
                        text.graphemes(true).skip(skipped).collect::<String>()
                    });
                    let far = full.with_logical_line(line, |text, _, _| {
                        text.graphemes(true).take(right).collect::<String>()
                    });
                    a.toggle_history_search();
                    a.toggle_history_search();
                    a.write(&(near.unwrap() + &far.unwrap()));
                    expected = Some(full_search(&a, &mut full, true, None));
                }
            }
        }
        // Leave half of the scans unfinished.
        let steps = rng.pick(&[0, 1, 3, 1_000_000, 1_000_000, 1_000_000]);
        let oldest = a.tab().term.history().first_id();
        for _ in 0..steps {
            // Compressing the last lines can drop the first ones, and a match with them. The next
            // wake notices that.
            let search = a.search.as_ref().unwrap();
            let first = a.tab().term.history().first_id();
            if !search.pending() && search.hit.is_none_or(|(p, _)| p.line >= first) {
                break;
            }
            step(&mut a, false);
        }

        let screen = settled_line(&mut a);
        let search = a.search.as_ref().unwrap();
        let first = a.tab().term.history().first_id();
        if first != oldest {
            expected = None;
        }
        let running = search.scan.as_ref().map_or(0..0, Scan::ruled_out);
        for range in [search.missed.clone(), running] {
            assert!(range.is_empty() || range.end <= screen, "{context}");
            let parts = (range.start.max(first)..range.end).map(|line| (line, 0..u32::MAX));
            assert_eq!(
                first_match(search, &mut full, true, parts),
                None,
                "{context}"
            );
        }
        if search.pending() || search.hit.is_some_and(|(p, _)| p.line < first) {
            assert!(steps < 1_000_000, "{context}: the search does not stop");
            continue;
        }
        // Any match will do in that case, but it has to be there.
        let origin = search.hit.map(|(p, _)| TextPos {
            cell: p.cell + 1,
            ..p
        });
        let expect = expected.unwrap_or_else(|| full_search(&a, &mut full, true, origin));
        assert_eq!(search.hit, expect, "{context}: {:?}", search.query);
        expected = Some(search.hit);
        seen.lost += usize::from(received && live && search.hit != hit);
        seen.across += usize::from(search.hit.is_some_and(|(a, b)| a.line != b.line));
        if search.hit.is_none() && !search.query.is_empty() {
            // Only the lines which can still change are left to check.
            let missed = search.missed.start.max(first)..search.missed.end;
            assert_eq!(missed, first..screen, "{context}");
            assert!(cost.is_none_or(|n| n == LINES_READ.get()), "{context}");
        }
    }
    let lines = full.history().first_id()..full.first_screen_line_id();
    seen.split += lines.filter(|&id| full.line_continues_previous(id)).count();
}

#[test]
fn resumed_searches_agree_with_full_ones_while_the_terminal_changes() {
    let mut seen = Seen::default();
    for seed in 0..60 {
        compare_with_full_searches(seed, &mut seen);
    }
    // Make sure that the cases above still come up.
    let Seen {
        resumed,
        dropped,
        split,
        lost,
        interrupted,
        across,
    } = seen;
    assert!(resumed.min(interrupted) > 100, "{resumed} {interrupted}");
    assert!(
        dropped.min(split).min(lost).min(across) > 10,
        "{dropped} {split} {lost} {across}"
    );
}

// The first cell which a line of 80 columns stores under the next number.
const SPLIT: usize = MAX_LINE_CELLS as usize / 80 * 80;

// Go through the matches in the first line in both directions.
fn check_matches(a: &mut App, query: &str, width: usize, starts: &[usize], context: &str) {
    let pos = |cell: usize, line: bool| TextPos {
        line: line.into(),
        cell: (cell - if line { SPLIT } else { 0 }) as u32,
    };
    // A match can end where the first part does, but it cannot start there.
    let hits: Vec<_> = starts
        .iter()
        .map(|&at| (pos(at, at >= SPLIT), pos(at + width, at + width > SPLIT)))
        .collect();
    a.toggle_history_search();
    a.write(query);
    settle(a);
    let last = hits.len() - 1;
    assert_eq!(a.search_hit(), Some(hits[last]), "{context}");
    let forward = (0..=last).map(|n| (SearchAction::Next, n));
    let back = (0..last).rev().chain([last]);
    for (action, n) in forward.chain(back.map(|n| (SearchAction::Previous, n))) {
        a.search_action(action);
        settle(a);
        assert_eq!(a.search_hit(), Some(hits[n]), "{context}, {action:?} {n}");
        assert_eq!(a.copy(), query, "{context}, {action:?} {n}");
    }
    a.toggle_history_search();
}

#[test]
fn matches_across_the_split_of_a_long_line_are_found_in_order() {
    // On the screen, partly in the history, and all in the history.
    for newlines in [0, 3, 10, 40] {
        let end = "\r\n".repeat(newlines);
        for (query, step) in [("needle", 1), ("日本語", 2)] {
            for before in (0..=6).step_by(step) {
                let starts = [6, SPLIT - 90, SPLIT - before, SPLIT + 60, SPLIT + 200];
                let mut text = String::new();
                let mut at = 0;
                for start in starts {
                    text += &("-".repeat(start - at) + query);
                    at = start + 6;
                }
                let mut a = fixture(80, 12, &(text + &end));
                assert!(a.tab_mut().term.line_continues_previous(1));
                let context = format!("{query}, {before} cells before, {newlines} newlines");
                check_matches(&mut a, query, 6, &starts, &context);
            }
        }
        // Matches can overlap.
        let text = format!("{}aaaaaaa{}", "-".repeat(SPLIT - 3), "-".repeat(100));
        let mut a = fixture(80, 12, &(text + &end));
        let starts: Vec<_> = (SPLIT - 3..SPLIT + 2).collect();
        check_matches(&mut a, "aaa", 3, &starts, &format!("{newlines} newlines"));
    }
}

#[test]
fn moving_past_overlapping_matches_does_not_locate_every_rejected_hit() {
    // Check both the maximum length ASCII query and matches in wide cells.
    for (unit, count, width) in [("a", 512, 1), ("Ａ", 160, 2)] {
        let text = "x".repeat(SPLIT - count * width) + &unit.repeat(2 * count);
        let mut a = fixture(80, 12, &text);
        a.toggle_history_search();
        a.search_input(&unit.repeat(count));
        settle(&mut a);
        for (action, line, cell) in [
            (SearchAction::Previous, 0, SPLIT - width),
            (SearchAction::Next, 1, 0),
        ] {
            SPLIT_LOOKUPS.set(0);
            a.search_action(action);
            settle(&mut a);
            let start = a.search.as_ref().unwrap().hit.unwrap().0;
            assert_eq!((start.line, start.cell), (line, cell as u32));
            assert!(SPLIT_LOOKUPS.get() <= 2);
        }
    }
}

#[test]
fn repeated_ascii_prefixes_at_a_split_are_ruled_out_before_folding() {
    let text = "a".repeat(SPLIT + 1) + &"\r\n".repeat(4);
    for len in [8, 128, 512] {
        let mut a = fixture(80, 5, &text);
        assert!(a.tab_mut().term.line_continues_previous(1));
        a.toggle_history_search();
        SPLITS_FOLDED.set(0);
        a.search_input(&("a".repeat(len - 1) + "b"));
        settle(&mut a);
        assert!(a.search_hit().is_none());
        assert_eq!(SPLITS_FOLDED.get(), 0, "{len}");

        // The first cell on the screen can still complete the match.
        output(&mut a, b"\x1b[HB");
        settle(&mut a);
        let (start, end) = a.search_hit().unwrap();
        assert_eq!((start.line, start.cell), (0, (SPLIT + 1 - len) as u32));
        assert_eq!((end.line, end.cell), (1, 1));
    }
}

#[test]
fn split_matches_keep_the_original_case_and_width_after_folding() {
    let cases = [(1, "Ab", "ＡＢ"), (2, "ＡＢ", "ab"), (1, "e\u{301}Z", "éz")];
    for (before, text, query) in cases {
        let mut a = fixture(80, 5, &("-".repeat(SPLIT - before) + text));
        assert!(a.tab_mut().term.line_continues_previous(1));
        check_copy(&mut a, query, Some(text), text);
    }
}

#[test]
fn a_match_across_a_split_follows_changes_on_the_screen() {
    // The history ends with the first part of the line. The rest is the first row on the screen.
    let line = "-".repeat(SPLIT - 3) + "needle";
    let mut a = fixture(80, 5, &(line + &"\r\n".repeat(4)));
    let (screen, across) = (a.tab().term.first_screen_line_id(), Some((0, 1)));
    assert!(screen == 1 && a.tab_mut().term.line_continues_previous(screen));
    a.toggle_history_search();
    a.write("needle");
    for (bytes, hit) in [
        (&b""[..], across),
        (b"\x1b[Hx", None),
        (b"\x1b[Hd", across),
        // A new row on top ends the line, so what follows is no longer a part of it.
        (b"\x1b[H\x1b[L", None),
        (b"\x1b[Hdle", None),
    ] {
        output(&mut a, bytes);
        settle(&mut a);
        let found = a.search_hit().map(|(start, end)| (start.line, end.line));
        assert_eq!(found, hit, "{bytes:?}");
    }
}

#[test]
fn a_match_goes_across_two_splits_and_follows_the_last_part() {
    // A wider screen keeps the first split. Another row in front of it gets a split of its own.
    let mut a = fixture(80, 5, &("-".repeat(SPLIT - 4) + "needle"));
    a.tab_mut().term.resize(82, 5);
    a.tab_mut().term.feed(b"\x1b[3;82Hee\x1b[4S");
    let term = &mut a.tab_mut().term;
    assert_eq!(term.first_screen_line_id(), 2);
    let parts = [1, 2].map(|line| term.logical_line_text(line).unwrap());
    assert_eq!(parts, ["ed", "le"]);
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    let across = Some((0, 2));
    for (bytes, hit) in [(&b""[..], across), (b"\x1b[Hx", None), (b"\x1b[Hl", across)] {
        output(&mut a, bytes);
        settle(&mut a);
        let found = a.search_hit().map(|(start, end)| (start.line, end.line));
        assert_eq!(found, hit, "{bytes:?}");
    }
}

#[test]
fn output_does_not_move_a_match_in_a_line_which_goes_on_on_the_screen() {
    // The match does not go across, so nothing on the screen can change it.
    let line = "needle".to_owned() + &"x".repeat(SPLIT - 5);
    let mut a = fixture(80, 5, &format!("NEEDLE\r\n{line}{}", "\r\n".repeat(4)));
    assert!(a.tab_mut().term.line_continues_previous(2));
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    let hit = a.search_hit();
    assert!(hit.is_some_and(|(start, _)| start.line == 1));
    for _ in 0..3 {
        a.tab_mut().term.feed(b"\x1b[31m");
        // The time is up before the end of the long line.
        step(&mut a, true);
        assert_eq!(a.search_hit(), hit);
    }
}

// Start each direction with a fresh scan so a previous miss cannot skip the history.
fn check_copy(a: &mut App, query: &str, expected: Option<&str>, context: &str) {
    for action in [SearchAction::Next, SearchAction::Previous] {
        a.toggle_history_search();
        a.write(query);
        a.search_action(action);
        settle(a);
        let copied = a.search_hit().map(|_| a.copy());
        assert_eq!(copied.as_deref(), expected, "{context}, {query} {action:?}");
        a.toggle_history_search();
    }
}

#[test]
fn a_voiced_mark_on_the_other_side_of_a_split_belongs_to_its_letter() {
    for newlines in [0, 40] {
        for before in [SPLIT - 2, SPLIT - 1, SPLIT] {
            let text = "-".repeat(before) + "ｶﾞ-" + &"\r\n".repeat(newlines);
            let mut a = fixture(80, 12, &text);
            assert!(a.tab_mut().term.line_continues_previous(1));
            let context = format!("{before} cells before, {newlines} newlines");
            for query in ["カ", "ﾞ", "-カ", "ﾞ-"] {
                check_copy(&mut a, query, None, &context);
            }
            for query in ["ガ", "-ガ", "ガ-"] {
                check_copy(&mut a, query, Some(&query.replace('ガ', "ｶﾞ")), &context);
            }
        }
    }
}

#[test]
fn rejecting_half_a_kana_at_a_split_keeps_other_matches_in_the_same_part() {
    // The last カ before the split is invalid, as is the first ﾞ after it.
    let text = "カ".to_owned() + &"-".repeat(SPLIT - 3) + "ｶﾞ-xﾞ-";
    let mut a = fixture(80, 12, &text);
    check_copy(&mut a, "カ", Some("カ"), "before");
    check_copy(&mut a, "ﾞ-", Some("xﾞ-"), "after");

    let mut a = fixture(80, 12, &("-".repeat(SPLIT - 1) + "ﾊﾟ-"));
    check_copy(&mut a, "ハ", None, "semi-voiced");
    check_copy(&mut a, "ﾟ", None, "semi-voiced");
    check_copy(&mut a, "パ", Some("ﾊﾟ"), "semi-voiced");
}

#[test]
fn a_mark_written_on_the_screen_can_change_the_last_kana_in_history() {
    let text = "-".repeat(SPLIT - 1) + "ｶx-" + &"\r\n".repeat(4);
    let mut a = fixture(80, 5, &text);
    assert_eq!(a.tab().term.first_screen_line_id(), 1);
    a.toggle_history_search();
    a.write("カ");
    settle(&mut a);
    assert_eq!(a.copy(), "ｶ");
    output(&mut a, "\x1b[Hﾞ".as_bytes());
    settle(&mut a);
    assert!(a.search_hit().is_none());
    output(&mut a, b"\x1b[Hx");
    settle(&mut a);
    assert_eq!(a.copy(), "ｶ");
}

#[test]
fn a_voiced_mark_after_a_newline_does_not_join_the_previous_line() {
    let mut a = fixture(80, 12, "-ｶ\r\nﾞ-");
    check_copy(&mut a, "ガ", None, "newline");
    check_copy(&mut a, "-カ", Some("-ｶ"), "newline");
    check_copy(&mut a, "ﾞ-", Some("ﾞ-"), "newline");
}

#[test]
fn output_never_moves_the_page_being_read() {
    let mut a = fixture(20, 4, &"old line\r\n".repeat(50));
    a.tab_mut().term.feed(b"needle\r\n");
    a.toggle_history_search();
    a.write("needle");
    settle(&mut a);
    assert!(a.search_hit().is_some() && a.tab().history_anchor.is_none());
    a.scroll(false, 10);
    let page = a.tab().history_anchor;
    assert!(page.is_some());
    // The hit stays on the screen, moves into the history, or goes away.
    for bytes in [
        &b"more\r\n"[..],
        b"\r\n\r\n\r\n\r\n",
        b"needle\r\n",
        b"\x1b[2J\x1b[H",
    ] {
        output(&mut a, bytes);
        settle(&mut a);
        assert_eq!(a.tab().history_anchor, page, "{bytes:?}");
    }
}
