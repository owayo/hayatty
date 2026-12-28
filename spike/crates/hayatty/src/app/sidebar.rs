//! Keep the requested width when a smaller window temporarily limits the sidebar.
use super::{App, BAR, Target, preferences};

pub(super) struct Drag {
    offset: i32,
    width: i32,
}

fn limit(window_width: i32) -> i32 {
    // Even a small synthetic grid must still fit the default sidebar.
    (window_width / 2).max(preferences::DEFAULT_SIDEBAR_WIDTH)
}

impl App {
    pub(super) fn left_for(&self, window_width: i32) -> i32 {
        if !self.sidebar {
            return 0;
        }
        self.sidebar_drag
            .as_ref()
            .map_or(self.sidebar_width, |drag| drag.width)
            .min(limit(window_width))
    }

    pub(super) fn on_sidebar_edge(&self, x: i32, y: i32) -> bool {
        self.sidebar && (BAR..self.height).contains(&y) && (-5..=2).contains(&(x - self.left()))
    }

    pub(super) fn begin_sidebar_drag(&mut self, x: i32) {
        let width = self.left();
        self.sidebar_drag = Some(Drag {
            offset: x - width,
            width,
        });
        self.hover = Target::SidebarResize;
    }

    pub(super) fn drag_sidebar(&mut self, x: i32) -> bool {
        let Some(drag) = &mut self.sidebar_drag else {
            return false;
        };
        let width = x
            .saturating_sub(drag.offset)
            .clamp(preferences::MIN_SIDEBAR_WIDTH, limit(self.width));
        if width == drag.width {
            return false;
        }
        drag.width = width;
        self.begin_live_resize();
        self.resize(self.width, self.height);
        true
    }

    pub(super) fn cancel_sidebar_drag(&mut self) -> bool {
        if self.sidebar_drag.take().is_none() {
            return false;
        }
        self.end_live_resize();
        true
    }

    pub(crate) fn finish_layout_drag(&mut self, x: i32, y: i32) -> bool {
        if self.dragging_divider() {
            let moved = self.drag_divider(x, y);
            self.stop_divider();
            return moved;
        }
        if self.sidebar_drag.is_none() {
            return self.finish_reorder(x, y);
        }
        // The release may be farther along than the last motion event.
        let changed = self.drag_sidebar(x);
        let width = self.sidebar_drag.take().unwrap().width;
        if width != self.left() {
            self.sidebar_width = width;
            if !cfg!(test)
                && let Err(error) = preferences::save_sidebar_width(width)
            {
                self.message = Some(error.to_string());
            }
        }
        self.end_live_resize();
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Action, ITEM, LIST, PAD, TOP, panes::tests::split_app, tests::app};

    #[test]
    fn sidebar_drag_preserves_the_grab_offset_and_defers_background_tabs() {
        let mut a = app();
        a.resize(1000, 600);
        let old_cols = a.tab().term.cols();
        let y = LIST + ITEM + 10;
        let x = a.left() - 3;
        assert_eq!(a.hit(x, y), Target::SidebarResize);
        assert_eq!(a.click(x, y), Action::None);
        assert!(!a.drag(x, y + ITEM));
        assert!(a.drag(x + 100, y));
        assert_eq!(a.left(), 328);
        assert_eq!(a.current, 0);
        assert!(a.tab().term.cols() < old_cols);
        assert_eq!(a.spaces[1].tab().term.cols(), old_cols);
        assert_eq!(a.sidebar_width, 228);
        assert!(a.finish_layout_drag(x + 110, y));
        assert!(!a.finish_selection());
        assert!(!a.live_resize);
        assert_eq!(a.sidebar_width, 338);
        assert_eq!(a.spaces[1].tab().term.cols(), a.tab().term.cols());
        assert_eq!(a.hit(a.left() - 20, y), Target::CloseWorkspace(1));
        assert_eq!(a.hit(x, y), Target::Workspace(1));
        a.click(x, y);
        assert!(a.drag(x, LIST));
        assert_eq!(a.insertion_line().unwrap().2, a.left() - 20);
    }

    #[test]
    fn sidebar_limits_keep_the_requested_width_across_window_sizes_and_toggles() {
        let mut a = app();
        a.click(a.left(), TOP);
        assert!(a.drag(-100, TOP));
        assert_eq!(a.left(), preferences::MIN_SIDEBAR_WIDTH);
        assert!(!a.drag(-150, TOP));
        a.finish_layout_drag(2000, TOP);
        assert_eq!(a.left(), 500);
        a.resize(580, 500);
        assert_eq!(a.left(), 290);
        a.click(290, TOP);
        a.finish_layout_drag(290, TOP);
        a.toggle();
        assert_eq!(a.left(), 0);
        assert_eq!(a.hit(0, TOP), Target::Screen);
        a.resize(1200, 600);
        a.toggle();
        assert_eq!(a.left(), 500);
        for cols in [40, 100, 60] {
            let (w, h) = a.grid_window_size(cols, 24, (0, 0), (3000, 3000)).unwrap();
            a.resize(w, h);
            assert_eq!(a.size(), (cols as usize, 24));
        }
    }

    #[test]
    fn sidebar_edge_does_not_steal_title_dialog_or_terminal_input() {
        let mut a = app();
        let x = a.left();
        assert_ne!(a.hit(x, BAR - 1), Target::SidebarResize);
        a.open_grid_picker();
        assert_ne!(a.hit(x, TOP), Target::SidebarResize);
        a.escape();
        a.click(x + PAD, TOP);
        assert!(a.selecting);
        a.drag(x - 20, TOP);
        a.finish_selection();
        assert_eq!(a.left(), x);
        a.open_settings();
        assert_ne!(a.hit(x, TOP), Target::SidebarResize);
    }

    #[test]
    fn cancelling_a_sidebar_drag_restores_both_panes_without_changing_focus() {
        let mut a = split_app();
        let active = a.tab().id;
        let before = a.panes().collect::<Vec<_>>();
        let x = a.left() + 1;
        a.click(x, TOP);
        assert!(a.drag(x + 64, TOP));
        assert_eq!(a.tab().id, active);
        for (index, area) in a.panes() {
            let term = &a.workspace().tabs[index].term;
            assert_eq!(
                term.cols(),
                area.size(a.font.cell_width(), a.font.line_height()).0
            );
        }
        assert!(a.escape());
        assert!(!a.live_resize);
        assert_eq!(a.panes().collect::<Vec<_>>(), before);
        assert!(!a.drag(x + 90, TOP));
        a.click(x, TOP);
        a.drag(x + 32, TOP);
        a.set_focused(false);
        assert_eq!(a.left(), x - 1);
        assert!(!a.live_resize);
    }
}
