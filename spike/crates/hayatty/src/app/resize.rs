use super::{App, GridMetrics, Input, Tab};
use crate::shell::Shell;

// 大きさはウィンドウから、未反映かどうかは端末の列数と行数から分かる。
// 背面タブごとに途中のサイズやタイマーを持たない。
pub(super) struct Layout {
    pub(super) size: (usize, usize),
    filter_rows: usize,
    pub(super) metrics: GridMetrics,
}

impl Layout {
    // 端末と PTY を同じ順序で更新する。折り返しで履歴が増え得るときだけ true。
    pub(super) fn apply(&self, tab: &mut Tab, visible: bool) -> bool {
        if tab.deferred {
            self.metrics.apply(&mut tab.term);
            return false;
        }
        let (cols, rows) = self.size;
        let width_changed = cols != tab.term.cols();
        let changed = width_changed || rows != tab.term.rows();
        if changed {
            let reflows = tab.shell.as_ref().is_some_and(Shell::reflows);
            tab.term.set_host_reflows(reflows);
            tab.term.resize(cols, rows);
            tab.send(Input::Resize(cols as u16, rows as u16));
            tab.refresh_history(visible);
        }
        self.metrics.apply(&mut tab.term);
        tab.flush_replies();
        if let Some(filter) = &mut tab.filter {
            if width_changed {
                filter.reflow(cols, self.filter_rows);
            } else {
                filter.fit(self.filter_rows);
            }
        }
        changed
    }
}

impl App {
    pub(super) fn layout(&self) -> Layout {
        Layout {
            size: self.size(),
            filter_rows: self.filter_rows(),
            metrics: self.grid_metrics(),
        }
    }

    pub(super) fn tab_layout(&self, workspace: usize, index: usize) -> Layout {
        let ws = &self.spaces[workspace];
        let area = ws
            .splits
            .as_ref()
            .and_then(|s| s.area(ws.tabs[index].id))
            .unwrap_or_else(|| self.whole_area());
        Layout {
            size: area.size(self.font.cell_width(), self.font.line_height()),
            filter_rows: self.filter_rows(),
            metrics: GridMetrics {
                left: area.left + super::PAD,
                ..self.grid_metrics()
            },
        }
    }

    pub fn begin_live_resize(&mut self) {
        self.live_resize = true;
    }

    pub fn end_live_resize(&mut self) {
        if self.live_resize {
            self.live_resize = false;
            self.resize(self.width, self.height);
        }
    }

    pub(crate) fn sync_tab_size(&mut self, workspace: usize, index: usize) {
        if self.live_resize
            && self
                .tab_layout(workspace, index)
                .apply(&mut self.spaces[workspace].tabs[index], false)
        {
            self.enforce_scrollback();
        }
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        if w < 1 || h < 1 {
            return;
        }
        self.cancel_reorder();
        self.width = w;
        self.height = h;
        self.links = Default::default();
        self.grid_button.set(None);
        self.notices.button.set(None);
        self.arrange_panes();
        let layout = self.layout();
        let (cols, rows) = layout.size;
        if (cols, rows) != (self.tab().term.cols(), self.tab().term.rows()) {
            self.stop_mouse();
            self.selection = None;
            self.selecting = false;
            self.pinned = None;
            self.presentation.clear();
            self.tab_mut().term.cancel_sync_output();
        }
        if self.spaces.iter().any(|ws| ws.splits.is_some()) {
            self.chrome_dirty = true;
            for i in 0..self.spaces.len() {
                for j in 0..self.spaces[i].tabs.len() {
                    let ws = &self.spaces[i];
                    if ws
                        .splits
                        .as_ref()
                        .is_some_and(|s| s.area(ws.tabs[j].id).is_none())
                    {
                        continue;
                    }
                    let visible = i == self.current
                        && !self.presentation.hidden
                        && (ws.active == j
                            || ws
                                .splits
                                .as_ref()
                                .is_some_and(|s| s.selected(ws.tabs[j].id)));
                    let grid = self.tab_layout(i, j);
                    grid.apply(&mut self.spaces[i].tabs[j], visible);
                }
            }
            self.start_visible_panes();
        } else if self.live_resize {
            let visible = !self.presentation.hidden;
            layout.apply(self.tab_mut(), visible);
        } else {
            let foreground = (self.current, self.workspace().active);
            for (i, workspace) in self.spaces.iter_mut().enumerate() {
                for (j, tab) in workspace.tabs.iter_mut().enumerate() {
                    layout.apply(tab, (i, j) == foreground && !self.presentation.hidden);
                }
            }
        }
        self.enforce_scrollback();
        // Resizing only changes which tabs fit. It must not re-select the
        // current tab, cancel composition or start a Git refresh on every pixel.
        self.reveal_workspace();
        self.reveal_tab();
        self.search_tick(true);
        self.refresh_pinned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::tests::{app, grid},
        blocks::Filter,
        shell::{MotionReport, Output},
    };
    use std::sync::mpsc::{self, Receiver, Sender};

    fn connect(tab: &mut Tab) -> (Receiver<Input>, Sender<Output>) {
        let (input, keys) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        tab.shell = Some(Shell::mock(input, output));
        (keys, tx)
    }

    #[test]
    fn rows_that_stay_in_the_history_still_join_the_screen() {
        let words: String = (0..600).map(|n| format!("{n:04}語 ")).collect();
        for (cols, rows) in [(128, 24), (61, 24), (80, 30), (80, 9)] {
            let mut a = app();
            grid(&mut a, 80, 24);
            let term = &mut a.tab_mut().term;
            term.set_host_reflows(true);
            term.feed(format!("{words}\r\nlast").as_bytes());
            let kept = term.history().open_cells();
            term.resize(cols as usize, rows as usize);
            // 広げたときに戻していれば、減る。
            assert!(term.history().open_cells() >= kept);
            grid(&mut a, cols, rows);
            a.scroll(false, 5);
            let tab = a.tab();
            let history = tab.history.rows.len();
            assert_eq!(history, 5);
            // 境目の行が途中で折り返して見えても、続けて読める。
            let shown: String = (0..rows as usize)
                .map(|row| match row.checked_sub(history) {
                    None => tab.history.row_text(row).to_owned(),
                    Some(row) => tab.term.row_text(row),
                })
                .collect();
            let shown = shown.replace(' ', "");
            let expected = words.replace(' ', "") + "last";
            assert!(
                expected.contains(shown.trim_end_matches("last")),
                "{cols}x{rows}"
            );
            // 境目をまたいで選んでも、1 行のまま写せる。
            a.selection = Some(crate::app::Selection::Drag((3, 0), (7, 6)));
            let copied = a.copy();
            assert!(
                words.contains(&copied) && copied.len() > cols as usize,
                "{copied:?}"
            );
        }
    }

    #[test]
    fn live_resize_skips_intermediate_sizes_and_round_trips() {
        let mut a = app();
        grid(&mut a, 80, 24);
        let (active, _) = connect(a.tab_mut());
        let (other, _) = connect(&mut a.spaces[1].tabs[0]);
        a.begin_live_resize();
        for n in 1..=40 {
            grid(&mut a, 80 + n, 30);
            assert!(matches!(active.try_recv(), Ok(Input::Resize(w, 30)) if w == 80 + n as u16));
            assert_eq!(a.spaces[1].tabs[0].term.cols(), 80);
        }
        assert!(other.try_recv().is_err());
        a.end_live_resize();
        assert!(active.try_recv().is_err());
        assert!(matches!(other.try_recv(), Ok(Input::Resize(120, 30))));
        for tab in a.spaces.iter().flat_map(|ws| &ws.tabs) {
            assert_eq!((tab.term.cols(), tab.term.rows()), (120, 30));
        }
        a.begin_live_resize();
        grid(&mut a, 64, 10);
        grid(&mut a, 120, 30);
        a.end_live_resize();
        assert!(other.try_recv().is_err());
        a.toggle();
        assert!(matches!(other.try_recv(), Ok(Input::Resize(_, 30))));
    }

    #[test]
    fn live_resize_keeps_replies_motion_and_input_in_order() {
        let mut a = app();
        grid(&mut a, 80, 24);
        let (keys, output) = connect(&mut a.spaces[0].tabs[0]);
        a.begin_live_resize();
        grid(&mut a, 100, 30);
        output.send(Output::from_bytes(b"abc\x1b[18t")).unwrap();
        a.sync_output();
        let target = &a.spaces[0].tabs[0];
        assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice()==b"\x1b[8;24;80t"));
        target
            .shell
            .as_ref()
            .unwrap()
            .send_motion(MotionReport::copy(b"old"))
            .unwrap();
        a.select_tab(0);
        assert_eq!(a.tab().term.cols(), 100);
        a.tab()
            .shell
            .as_ref()
            .unwrap()
            .send_motion(MotionReport::copy(b"new"))
            .unwrap();
        a.write("x");
        output.send(Output::from_bytes(b"\x1b[18t")).unwrap();
        a.sync_output();
        assert!(
            matches!(keys.try_recv(),Ok(Input::Motion(m)) if m.take().unwrap().as_slice()==b"old")
        );
        assert!(matches!(keys.try_recv(), Ok(Input::Resize(100, 30))));
        assert!(
            matches!(keys.try_recv(),Ok(Input::Motion(m)) if m.take().unwrap().as_slice()==b"new")
        );
        assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice()==b"x"));
        assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice()==b"\x1b[8;30;100t"));
        a.end_live_resize();
        assert!(keys.try_recv().is_err());
    }

    fn writes(keys: &Receiver<Input>) -> Vec<u8> {
        let mut data = Vec::new();
        for input in keys.try_iter() {
            if let Input::Write(bytes) = input {
                data.extend_from_slice(bytes.as_slice());
            }
        }
        data
    }

    #[test]
    fn visibility_reports_reach_hidden_tabs_in_input_order_without_focus_events() {
        let mut a = app();
        let (keys, output) = connect(&mut a.spaces[0].tabs[0]);
        let (other, _output) = connect(&mut a.spaces[1].tabs[0]);
        output
            .send(Output::from_bytes(b"\x1b[?998n\x1b[?2033h\x1b[?2033$p"))
            .unwrap();
        a.sync_output();
        assert_eq!(writes(&keys), b"\x1b[?999;2n\x1b[?999;2n\x1b[?2033;1$y");
        a.select_tab(0);
        a.write("K");
        a.set_focused(false);
        a.set_focused(true);
        a.select_tab(0);
        a.change_visibility(false);
        a.change_visibility(false);
        output
            .send(Output::from_bytes(b"\x1b[?998n\x1b[5n"))
            .unwrap();
        a.sync_output();
        assert_eq!(
            writes(&keys),
            b"\x1b[?999;1nK\x1b[?999;2n\x1b[?999;2n\x1b[0n"
        );
        a.select(1);
        a.change_visibility(true);
        assert!(writes(&keys).is_empty());
        assert!(writes(&other).is_empty());
        a.select(0);
        a.move_by(crate::app::Target::Tab(0), 1);
        a.select(1);
        assert_eq!(writes(&keys), b"\x1b[?999;1n\x1b[?999;2n");
        output.send(Output::from_bytes(b"\x1b[?2033l")).unwrap();
        a.sync_output();
        a.select(0);
        assert!(writes(&keys).is_empty());
    }

    #[test]
    fn visibility_tracks_displayed_panes_during_focus_zoom_and_resize() {
        let mut a = app();
        grid(&mut a, 120, 36);
        let (left, _left_output) = connect(a.tab_mut());
        a.tab_mut().feed_output(b"\x1b[?2033h");
        assert!(a.pane_key('d', false));
        let (right, _right_output) = connect(a.tab_mut());
        a.tab_mut().feed_output(b"\x1b[?2033h");
        a.select_tab(1);
        a.select_tab(2);
        assert_eq!(writes(&left), b"\x1b[?999;1n");
        assert_eq!(writes(&right), b"\x1b[?999;1n");
        assert!(a.pane_key('z', false));
        assert_eq!(writes(&left), b"\x1b[?999;2n");
        assert!(writes(&right).is_empty());
        assert!(a.pane_key('z', false));
        a.resize(100, 140);
        grid(&mut a, 120, 36);
        assert_eq!(writes(&left), b"\x1b[?999;1n\x1b[?999;2n\x1b[?999;1n");
        assert!(writes(&right).is_empty());
        a.select_tab(0);
        assert_eq!(writes(&left), b"\x1b[?999;2n");
        assert!(writes(&right).is_empty());
        a.select_tab(1);
        a.select(1);
        a.select(0);
        assert_eq!(writes(&left), b"\x1b[?999;1n\x1b[?999;2n\x1b[?999;1n");
        assert_eq!(writes(&right), b"\x1b[?999;2n\x1b[?999;1n");
        a.tab_mut().feed_output(
            b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07done\r\n\x1b]133;D;0\x07",
        );
        a.toggle_filter();
        assert!(a.filtering());
        assert!(a.escape());
        assert!(writes(&left).is_empty());
        assert_eq!(writes(&right), b"\x1b[?999;2n\x1b[?999;1n");
        a.change_visibility(false);
        a.change_visibility(true);
        for keys in [&left, &right] {
            assert_eq!(writes(keys), b"\x1b[?999;2n\x1b[?999;1n");
        }
    }

    fn check_report(keys: &Receiver<Input>, tab: &Tab) {
        let (w, h) = tab.term.reply_config().grid_px;
        let (cols, rows) = (tab.term.cols(), tab.term.rows());
        let report = format!("\x1b[48;{rows};{cols};{h};{w}t");
        assert!(
            matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice() == report.as_bytes())
        );
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn in_band_resize_follows_the_applied_tab_size_before_input() {
        let mut a = app();
        grid(&mut a, 80, 24);
        let tab = &mut a.spaces[0].tabs[0];
        let (keys, _output) = connect(tab);
        tab.feed_output(b"\x1b[?2048h");
        check_report(&keys, tab);
        a.begin_live_resize();
        grid(&mut a, 90, 25);
        grid(&mut a, 100, 30);
        assert!(keys.try_recv().is_err());
        a.select_tab(0);
        assert!(matches!(keys.try_recv(), Ok(Input::Resize(100, 30))));
        check_report(&keys, a.tab());
        a.write("x");
        a.end_live_resize();
        assert!(matches!(keys.try_recv(), Ok(Input::Write(b)) if b.as_slice() == b"x"));
        assert!(keys.try_recv().is_err());
        a.set_display_scale(2.0);
        check_report(&keys, a.tab());
        grid(&mut a, 100, 30);
        assert!(keys.try_recv().is_err());
        a.tab_mut().feed_output(b"\x1b[?2048l");
        grid(&mut a, 80, 24);
        assert!(matches!(keys.try_recv(), Ok(Input::Resize(80, 24))));
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn in_band_resize_uses_the_pane_grid_after_split_and_drag() {
        let mut a = app();
        grid(&mut a, 120, 36);
        a.set_display_scale(1.25);
        let (keys, _output) = connect(a.tab_mut());
        a.tab_mut().feed_output(b"\x1b[?2048h");
        check_report(&keys, a.tab());
        let index = a.workspace().active;
        assert!(a.pane_key('d', false));
        let bar = a.dividers().next().unwrap();
        for drag in [false, true] {
            if drag {
                a.click(bar.left + 1, bar.top + 4);
                assert!(a.drag(bar.left - 70, bar.top + 3));
                a.finish_selection();
            }
            let tab = &a.workspace().tabs[index];
            assert!(matches!(keys.try_recv(), Ok(Input::Resize(w, h))
                if (w as usize, h as usize) == (tab.term.cols(), tab.term.rows())));
            check_report(&keys, tab);
        }
    }

    #[test]
    fn live_resize_reflows_filter_on_selection_and_leaves_unstarted_tabs_alone() {
        let mut a = app();
        grid(&mut a, 40, 10);
        let tab = &mut a.spaces[0].tabs[0];
        let (_, output) = connect(tab);
        tab.term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x070123456789abcdef\r\n\x1b]133;D;0\x07");
        let command = tab.term.commands()[0].clone();
        tab.filter = Some(Box::new(Filter::new(&mut tab.term, &command, false, 40)));
        let deferred = &mut a.spaces[1].tabs[0];
        deferred.deferred = true;
        a.begin_live_resize();
        grid(&mut a, 10, 8);
        output.send(Output::End("done".into())).unwrap();
        a.sync_output();
        assert_eq!(a.spaces[0].tabs[0].term.cols(), 40);
        a.select_tab(0);
        assert!(a.tab().shell.is_none());
        assert_eq!(a.tab().term.cols(), 10);
        assert_eq!(
            a.tab()
                .filter
                .as_ref()
                .unwrap()
                .visible_rows(2)
                .collect::<Vec<_>>(),
            ["0123456789", "abcdef"]
        );
        a.end_live_resize();
        let deferred = &a.spaces[1].tabs[0];
        assert!(deferred.deferred && deferred.shell.is_none());
        assert_eq!(deferred.term.cols(), 40);
    }
}
