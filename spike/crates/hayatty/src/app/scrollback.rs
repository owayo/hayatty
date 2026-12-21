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
            if tab.history.rows.first().is_some_and(|row| row.line < first) {
                tab.scroll(0);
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
            #[cfg(windows)]
            {
                self.chrome_dirty = true;
            }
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
