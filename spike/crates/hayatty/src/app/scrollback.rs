use super::App;

impl App {
    /// Check once per output batch, never for each row. No index or allocation
    /// is needed in the common case where the total is within budget.
    pub(super) fn enforce_scrollback(&mut self) -> bool {
        let mut repaint = false;
        loop {
            let mut total = 0;
            let mut reserve = 0;
            let mut largest = None;
            let mut max = 0;
            for (i, space) in self.spaces.iter().enumerate() {
                for (j, tab) in space.tabs.iter().enumerate() {
                    let history = tab.term.history();
                    let bytes = history.shared_budget_bytes();
                    total += bytes;
                    reserve += history.compression_reserve();
                    if bytes > max && history.line_count() > 0 {
                        largest = Some((i, j));
                        max = bytes;
                    }
                }
            }
            // All terminals share a single cap on outstanding raw bytes.
            total -= reserve.saturating_sub(crate::compression::GLOBAL_LIMIT);
            if total <= self.scrollback.total {
                break;
            }
            let Some((i, j)) = largest else { break };
            let active = i == self.current && j == self.spaces[i].active;
            let tab = &mut self.spaces[i].tabs[j];
            tab.term.history_mut().discard_oldest_block();
            let first = tab.term.history().first_id();
            if tab
                .history_anchor
                .is_some_and(|anchor| anchor.line < first || tab.term.history().line_count() == 0)
            {
                tab.refresh_history(active && !self.presentation.hidden);
                if active {
                    self.selection = None;
                    self.selecting = false;
                    repaint = true;
                }
            }
            if let Some(filter) = &mut tab.filter {
                filter.pending = true;
                if active {
                    tab.refresh_filter();
                    repaint = true;
                }
            }
        }
        if repaint {
            self.pinned = None;
            self.refresh_pinned();
            self.chrome_dirty = true;
        }
        repaint
    }
}

#[cfg(test)]
mod tests {
    use crate::app::tests::{app, connect_output};
    use crate::{preferences::scrollback, shell::Output};
    use hayatty_vt::{HistoryConfig, Terminal};

    #[test]
    fn reads_mib_limits_and_rejects_invalid_or_overflowing_sizes() {
        let parse = |text: &str| scrollback(&text.parse().unwrap());
        let defaults = parse("");
        assert_eq!(defaults.per_terminal, 16 << 20);
        assert_eq!(defaults.total, 256 << 20);
        let changed = parse("[scrollback]\nlimit-per-terminal='8MiB'\nlimit-total='64MiB'");
        assert_eq!(changed.per_terminal, 8 << 20);
        assert_eq!(changed.total, 64 << 20);
        let invalid =
            parse("[scrollback]\nlimit-per-terminal='0MiB'\nlimit-total='18446744073709551615MiB'");
        assert_eq!(invalid.per_terminal, defaults.per_terminal);
        assert_eq!(invalid.total, defaults.total);
    }

    #[test]
    fn shared_limit_covers_background_tabs_and_other_workspaces() {
        let mut a = app();
        a.scrollback.total = 2 << 20;
        let senders: Vec<_> = a
            .spaces
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
            .map(connect_output)
            .collect();
        let mut state = 12345_u32;
        let mut bytes = Vec::new();
        for _ in 0..800 {
            for _ in 0..65 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                bytes.push(32 + ((state >> 24) % 95) as u8);
            }
            bytes.extend_from_slice(b"\r\n");
        }
        for _ in 0..24 {
            for sender in &senders {
                sender.send(Output::from_bytes(&bytes)).unwrap();
            }
            a.sync_output();
            let bytes: usize = a
                .spaces
                .iter()
                .flat_map(|w| &w.tabs)
                .map(|t| t.term.history().total_bytes())
                .sum();
            assert!(bytes <= a.scrollback.total);
        }
        for tab in a.spaces.iter().flat_map(|w| &w.tabs) {
            let history = tab.term.history();
            assert!(history.first_id() > 0 && history.line_count() > 0);
        }
    }

    #[test]
    fn idle_timer_releases_unused_capacity_once_without_a_prompt() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(&b"output\r\n".repeat(6000)))
            .unwrap();
        a.output_event(false, |_| true);
        let before = a.tab().term.history().total_bytes();
        assert!(a.tab().trim_after.is_some());
        a.tab_mut().trim_after = Some(std::time::Instant::now());
        assert!(!a.output_event(true, |_| panic!("idle timer repeated")));
        assert!(a.tab().term.history().total_bytes() < before);
        assert!(a.tab().trim_after.is_none());
    }

    #[test]
    fn the_screen_returns_its_spare_memory_at_a_prompt_or_when_output_stops() {
        for (last, prompt) in [("\x1b]133;A\x07$ ", true), ("done", false)] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let fresh = a.tab().term.screen_allocated_bytes();
            tx.send(Output::from_bytes(b"\x1b[?1049h\x1b[Hpager"))
                .unwrap();
            a.output_event(false, |_| true);
            assert!(a.tab().trim_after.is_none());
            tx.send(Output::from_bytes(format!("\x1b[?1049l{last}").as_bytes()))
                .unwrap();
            a.output_event(false, |_| true);
            assert_eq!(a.tab().trim_after.is_none(), prompt);
            if !prompt {
                assert!(a.tab().term.screen_allocated_bytes() > fresh);
                a.tab_mut().trim_after = Some(std::time::Instant::now());
                a.output_event(true, |_| panic!("idle timer repeated"));
            }
            assert_eq!(a.tab().term.screen_allocated_bytes(), fresh);
        }
    }

    #[test]
    fn a_background_filter_prunes_shared_evictions_when_selected() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = Terminal::new(
            32,
            4,
            HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        t.feed(&b"long-running command\r\n".repeat(1200));
        let command = t.commands()[0].clone();
        a.toggle_filter();
        let initial = a.tab().filter.as_ref().unwrap().total;
        a.select_tab(0);
        a.scrollback.total = a
            .spaces
            .iter()
            .flat_map(|w| &w.tabs)
            .map(|t| t.term.history().shared_budget_bytes())
            .sum::<usize>()
            - 1;
        assert!(!a.enforce_scrollback());
        assert!(a.spaces[0].tabs[1].filter.as_ref().unwrap().pending);
        a.select_tab(1);
        let tab = a.tab_mut();
        let f = tab.filter.as_ref().unwrap();
        assert!(!f.pending);
        assert!(f.total < initial);
        assert_eq!(
            f.result(),
            crate::blocks::extract(&mut tab.term, &command, crate::blocks::Part::Output)
        );
    }

    #[test]
    fn largest_history_loses_oldest_block_and_reanchors_the_view() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = Terminal::new(
            32,
            4,
            HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(&b"long-running command\r\n".repeat(1200));
        a.spaces[1].tabs[0].term.feed(&b"keep\r\n".repeat(25));
        a.scroll(false, 2000);
        let before = a.tab().term.history().first_id();
        a.scrollback.total = a
            .spaces
            .iter()
            .flat_map(|w| &w.tabs)
            .map(|t| t.term.history().shared_budget_bytes())
            .sum::<usize>()
            - 1;
        assert!(a.enforce_scrollback());
        let first = a.tab().term.history().first_id();
        assert!(first > before);
        assert_eq!(a.tab().history.rows[0].line, first);
        assert_eq!(a.spaces[1].tabs[0].term.history().first_id(), 0);
    }
}

#[cfg(test)]
mod deferred_tests {
    use super::App;
    use crate::app::{
        Selection,
        tests::{app, connect_output},
    };
    use crate::shell::Output;
    use hayatty_vt::{HistoryConfig, Terminal};

    fn read_page(a: &mut App) -> (String, String) {
        let first = a.tab().history.row_text(0).to_owned();
        a.selection = Some(Selection::Drag((0, 0), (2, 6)));
        (first, a.copy())
    }

    #[test]
    fn ten_hidden_evictions_restore_the_same_styled_page_once() {
        let run = |background: bool| {
            let mut a = app();
            let t = &mut a.tab_mut().term;
            *t = Terminal::new(
                80,
                40,
                HistoryConfig {
                    block_bytes: 2048,
                    keep_raw: 0,
                    ..Default::default()
                },
            );
            for n in 0..1500 {
                t.feed(format!("\x1b[1;31mrow {n:04} 日本語\x1b[0m\r\n").as_bytes());
            }
            a.scroll(false, i32::MAX);
            if background {
                a.select_tab(0);
            }
            let before = a.spaces[0].tabs[1].term.history().stats().unpacked;
            for _ in 0..10 {
                let first = a.spaces[0].tabs[1].term.history().first_id();
                a.scrollback.total = a
                    .spaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .map(|t| t.term.history().shared_budget_bytes())
                    .sum::<usize>()
                    - 1;
                assert_eq!(a.enforce_scrollback(), !background);
                let tab = &a.spaces[0].tabs[1];
                let h = tab.term.history();
                assert!(h.first_id() > first && h.line_count() >= 40);
                assert_eq!(tab.history_anchor.unwrap().line, h.first_id());
                if background {
                    assert_eq!(tab.history.text.capacity(), 0);
                    assert_eq!(tab.history.rows.capacity(), 0);
                    assert_eq!(h.stats().unpacked, before);
                }
            }
            if background {
                a.select_tab(1);
            }
            let tab = a.tab();
            assert_eq!(tab.history.rows.len(), 40);
            assert_eq!(tab.history.rows[0].line, tab.term.history().first_id());
            let style = tab.history.row_spans(0)[0].style;
            let unpacked = tab.term.history().stats().unpacked;
            a.select_tab(1);
            assert_eq!(a.tab().term.history().stats().unpacked, unpacked);
            (read_page(&mut a), style)
        };
        let reference = run(false);
        assert!(reference.0.1.contains("日本語"));
        assert_eq!(run(true), reference);
    }

    #[test]
    fn hidden_partial_page_tracks_output_resize_clear_and_alternate_screen() {
        let mut a = app();
        let tab = a.tab_mut();
        tab.term = Terminal::new(8, 3, Default::default());
        let tx = connect_output(tab);
        tab.term
            .feed(b"0123456789abcdefghijklmnopqrst\r\n1\r\n2\r\n3\r\n4\r\n5");
        a.scroll(false, 5);
        let anchor = a.tab().history_anchor.unwrap();
        assert!(anchor.cell > 0);
        a.select_tab(0);
        for width in [13, 9, 8] {
            let (w, h) = a
                .grid_window_size(width, 3, (0, 0), (i32::MAX, i32::MAX))
                .unwrap();
            a.resize(w, h);
            let tab = &a.spaces[0].tabs[1];
            assert_eq!(tab.history_anchor, Some(anchor));
            assert!(tab.history.rows.is_empty());
        }
        a.select_tab(1);
        assert_eq!(a.tab().history.rows[0].cell_start, anchor.cell);
        a.scroll(false, -4);
        assert_eq!(a.tab().history.rows.len(), 1);
        a.select_tab(0);
        let send = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.sync_output();
        };
        send(&mut a, b"\r\n6\r\n7");
        assert!(a.spaces[0].tabs[1].history.rows.is_empty());
        a.select_tab(1);
        assert_eq!(a.tab().history.rows.len(), 3);
        assert_eq!(a.tab().history.row_text(2), "4");
        for clear in [b"\x1b[3J".as_slice(), b"\x1b[?1049h"] {
            a.tab_mut().latest();
            a.scroll(false, 1);
            assert_eq!(a.tab().history.rows.len(), 1);
            a.select_tab(0);
            send(&mut a, b"\r\n8\r\n9");
            assert!(a.spaces[0].tabs[1].history_anchor.is_some());
            send(&mut a, clear);
            send(&mut a, b"\x1b[?1049l\r\n10\r\n11\r\n12");
            a.select_tab(1);
            assert!(a.tab().history_anchor.is_none());
            assert!(a.tab().history.rows.is_empty());
        }
    }

    #[test]
    fn per_tab_limit_discards_history_without_decoding_it_in_the_background() {
        let mut a = app();
        let tab = a.tab_mut();
        tab.term = Terminal::new(
            80,
            40,
            HistoryConfig {
                budget_bytes: 64 << 10,
                block_bytes: 2048,
                keep_raw: 0,
                ..Default::default()
            },
        );
        let tx = connect_output(tab);
        let lines = |start: usize, count: usize| {
            (start..start + count)
                .map(|n| {
                    format!(
                        "{n:06} {:016x}\r\n",
                        (n as u64).wrapping_mul(0xabcdef987654321)
                    )
                })
                .collect::<String>()
        };
        tab.term.feed(lines(0, 3000).as_bytes());
        a.scroll(false, i32::MAX);
        let before = a.tab().term.history().stats().to_owned();
        assert!(before.evicted_blocks > 0);
        a.select_tab(0);
        for i in 0..10 {
            tx.send(Output::from_bytes(lines(3000 + i * 180, 180).as_bytes()))
                .unwrap();
            a.sync_output();
            let tab = &a.spaces[0].tabs[1];
            assert_eq!(
                tab.history_anchor.unwrap().line,
                tab.term.history().first_id()
            );
            assert!(tab.history.rows.is_empty());
            assert_eq!(tab.term.history().stats().unpacked, before.unpacked);
        }
        a.select_tab(1);
        let tab = a.tab();
        let h = tab.term.history();
        assert!(h.stats().compressed_blocks > before.compressed_blocks);
        assert_eq!(tab.history.rows.len(), 40);
        assert_eq!(tab.history.rows[0].line, h.first_id());
        assert!(
            tab.history
                .row_text(0)
                .starts_with(&format!("{:06} ", h.first_id()))
        );
    }

    #[test]
    fn hidden_window_restores_history_for_copy_or_presentation() {
        for copy_first in [false, true] {
            let mut a = app();
            let tab = a.tab_mut();
            let tx = connect_output(tab);
            tab.term = Terminal::new(12, 3, Default::default());
            tab.term.feed(b"one\r\ntwo\r\nthree\r\nfour");
            a.scroll(false, 1);
            a.change_visibility(false);
            tx.send(Output::from_bytes(b"\r\nfive\r\nsix")).unwrap();
            a.sync_output();
            assert!(a.tab().history.rows.is_empty());
            if copy_first {
                a.selection = Some(Selection::Drag((0, 0), (2, 5)));
                assert_eq!(a.copy(), "one\ntwo\nthree");
                assert_eq!(a.tab().history.rows.len(), 3);
            }
            a.change_visibility(true);
            assert_eq!(a.tab().history.row_text(0), "one");
            assert_eq!(a.tab().history.row_text(2), "three");
        }
    }
}
