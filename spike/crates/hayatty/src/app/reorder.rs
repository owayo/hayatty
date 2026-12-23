//! Press selects immediately. Only releasing a valid drag changes the order.
use super::{App, BAR, ITEM, LIST, SIDEBAR, Target};

const THRESHOLD: u32 = 5;
const MARGIN: i32 = 24;
const EDGE: i32 = 20;
const SCROLL_MS: u32 = 120;

pub(super) struct Drag {
    workspace: usize,
    tab: Option<usize>,
    origin: (i32, i32),
    first: usize,
    layout: Option<u64>,
    // Boundary relative to the visible strip. Scrolling moves the items under it.
    slot: Option<usize>,
    scroll: isize,
}

impl Drag {
    fn current(&self, app: &App) -> bool {
        app.workspace().id == self.workspace
            && self.tab.is_none_or(|id| app.tab().id == id)
            && !app.searching()
            && app.menu.is_none()
            && app.mcp_panel.is_none()
            && app.grid_picker.is_none()
    }

    fn placement(&self, app: &App, x: i32, y: i32) -> (Option<usize>, isize) {
        let (along, across, extent, step, count) = if self.tab.is_some() {
            (
                x - app.left() - 4,
                y - BAR,
                42,
                app.tab_width(),
                app.capacity().min(app.workspace().tabs.len()),
            )
        } else {
            (
                y - LIST,
                x,
                SIDEBAR,
                ITEM,
                app.visible().min(app.spaces.len()),
            )
        };
        let length = step * count as i32;
        if !(-MARGIN..extent + MARGIN).contains(&across)
            || !(-MARGIN..=length + MARGIN).contains(&along)
        {
            return (None, 0);
        }
        let slot = (along.clamp(0, length) + step / 2) / step;
        let scroll = if along <= EDGE {
            -1
        } else if along >= length - EDGE {
            1
        } else {
            0
        };
        (Some(slot as usize), scroll)
    }

    fn scroll_to(&self, app: &App) -> Option<usize> {
        if self.scroll == 0 {
            return None;
        }
        let (first, limit) = if self.tab.is_some() {
            let ws = app.workspace();
            (ws.first, ws.tabs.len().saturating_sub(app.capacity()))
        } else {
            (app.first, app.spaces.len().saturating_sub(app.visible()))
        };
        let next = first.saturating_add_signed(self.scroll).min(limit);
        (next != first).then_some(next)
    }
}

// Move the existing objects in place. Only the shifted range can contain a
// changed active index. Reselecting would reset the terminal and start a shell.
fn relocate<T>(
    items: &mut [T],
    active: &mut usize,
    from: usize,
    to: usize,
    id: fn(&T) -> usize,
) -> bool {
    if from == to || from >= items.len() || to >= items.len() {
        return false;
    }
    let selected = id(&items[*active]);
    let start = from.min(to);
    let end = from.max(to);
    let range = &mut items[start..=end];
    if from < to {
        range.rotate_left(1);
    } else {
        range.rotate_right(1);
    }
    if (start..=end).contains(active) {
        *active = start + range.iter().position(|item| id(item) == selected).unwrap();
    }
    true
}

impl App {
    pub(crate) fn move_by(&mut self, target: Target, step: isize) {
        let (Target::Workspace(i) | Target::Tab(i)) = target else {
            return;
        };
        self.cancel_reorder();
        self.relocate(target, i.saturating_add_signed(step));
    }

    fn relocate(&mut self, target: Target, to: usize) {
        match target {
            Target::Tab(from) => {
                let ws = &mut self.spaces[self.current];
                if !relocate(&mut ws.tabs, &mut ws.active, from, to, |t| t.id) {
                    return;
                }
                if from == 0 || to == 0 {
                    self.directory_emojis.apply(&mut ws.emoji, &ws.tabs[0].dir);
                }
                self.reveal_tab();
            }
            Target::Workspace(from) => {
                // A right-click may target a row scrolled far from the active workspace.
                let reveal = from == self.current
                    || (self.first..self.first + self.visible()).contains(&self.current);
                if !relocate(&mut self.spaces, &mut self.current, from, to, |w| w.id) {
                    return;
                }
                if reveal {
                    self.reveal_workspace();
                }
            }
            _ => return,
        }
        self.hover = Target::None;
        self.chrome_dirty = true;
    }

    pub(super) fn press_reorder(&mut self, target: Target, x: i32, y: i32) {
        let ws = self.workspace();
        let (tab, first) = match target {
            Target::Tab(i) if ws.tabs.len() > 1 => (Some(ws.tabs[i].id), ws.first),
            Target::Workspace(_) if self.spaces.len() > 1 => (None, self.first),
            _ => return,
        };
        self.reorder = Some(Box::new(Drag {
            workspace: ws.id,
            tab,
            origin: (x, y),
            first,
            layout: None,
            slot: None,
            scroll: 0,
        }));
    }

    pub(super) fn drag_reorder(&mut self, x: i32, y: i32) -> bool {
        let drag = self.reorder.as_ref().unwrap();
        if !drag.current(self) {
            return self.cancel_reorder();
        }
        // Ordinary clicks and repeated pointer events never scan the tabs.
        if drag.layout.is_none()
            && x.abs_diff(drag.origin.0).max(y.abs_diff(drag.origin.1)) < THRESHOLD
        {
            return false;
        }
        let layout = drag.layout.unwrap_or_else(|| self.workspace_layout());
        let (slot, scroll) = drag.placement(self, x, y);
        let drag = self.reorder.as_mut().unwrap();
        drag.layout = Some(layout);
        drag.scroll = scroll;
        let changed = drag.slot != slot;
        drag.slot = slot;
        changed
    }

    pub(crate) fn insertion_line(&self) -> Option<(i32, i32, i32, i32)> {
        let drag = self.reorder.as_ref()?;
        let slot = drag.slot? as i32;
        Some(if drag.tab.is_some() {
            (
                self.left() + 4 + self.tab_width() * slot - 1,
                BAR + 3,
                3,
                36,
            )
        } else {
            (10, LIST + ITEM * slot - 1, SIDEBAR - 20, 3)
        })
    }

    pub(super) fn cancel_reorder(&mut self) -> bool {
        let Some(drag) = self.reorder.take() else {
            return false;
        };
        if drag.layout.is_some() {
            if drag.tab.is_some() {
                if let Some(ws) = self.spaces.iter_mut().find(|ws| ws.id == drag.workspace) {
                    ws.first = drag.first;
                }
            } else {
                self.first = drag.first;
            }
        }
        true
    }

    pub(crate) fn finish_reorder(&mut self, x: i32, y: i32) -> bool {
        if self.reorder.is_none() {
            return false;
        }
        let changed = self.drag_reorder(x, y);
        let Some(drag) = &self.reorder else {
            return changed;
        };
        let Some(slot) = drag.slot else {
            let dragged = drag.layout.is_some();
            self.cancel_reorder();
            return dragged;
        };
        let ws = self.workspace();
        if drag.layout != Some(self.workspace_layout()) {
            return self.cancel_reorder();
        }
        let (target, from, boundary) = if drag.tab.is_some() {
            (Target::Tab(ws.active), ws.active, ws.first + slot)
        } else {
            (
                Target::Workspace(self.current),
                self.current,
                self.first + slot,
            )
        };
        // Removing the dragged item shifts every later boundary one place left.
        let to = boundary - usize::from(boundary > from);
        if to == from {
            // Scrolling one slot may have hidden the unchanged active item.
            return self.cancel_reorder();
        }
        self.reorder = None;
        self.relocate(target, to);
        true
    }

    // Reuse the existing native timer. Selection and reordering are mutually exclusive.
    pub(crate) fn drag_scroll_interval(&self) -> Option<u32> {
        if let Some(drag) = &self.reorder {
            return drag.scroll_to(self).map(|_| SCROLL_MS);
        }
        self.wants_selection_scroll()
            .then_some(Self::SELECTION_SCROLL_MS)
    }

    pub(crate) fn drag_scroll_tick(&mut self) -> bool {
        let Some(drag) = &self.reorder else {
            return self.selection_scroll_tick();
        };
        if !drag.current(self) {
            return self.cancel_reorder();
        }
        let Some(next) = drag.scroll_to(self) else {
            return false;
        };
        if drag.tab.is_some() {
            self.spaces[self.current].first = next;
        } else {
            self.first = next;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        PAD, TOP,
        tests::{app, connect_output},
    };

    fn crowded() -> App {
        let mut a = app();
        for _ in 0..4 {
            let mut space = app().spaces.remove(0);
            let mut tab = space.tabs.pop().unwrap();
            space.active = 0;
            space.id = a.next_id;
            a.next_id += 1;
            a.spaces.push(space);
            let ws = &mut a.spaces[0];
            tab.id = ws.next_tab;
            ws.next_tab += 1;
            ws.tabs.push(tab);
        }
        a.resize(580, 370);
        assert_eq!((a.capacity(), a.visible()), (2, 3));
        a
    }

    fn tabs(a: &App) -> Vec<usize> {
        a.workspace().tabs.iter().map(|t| t.id).collect()
    }

    fn spaces(a: &App) -> Vec<usize> {
        a.spaces.iter().map(|w| w.id).collect()
    }

    #[test]
    fn tab_drag_commits_once_at_the_shown_boundary() {
        let mut a = crowded();
        a.resize(1050, 600);
        let left = a.left() + 4;
        let width = a.tab_width();
        let y = BAR + 15;
        a.click(left + 50, y);
        assert_eq!(a.tab().id, 1); // Selection still happens on press.
        assert!(!a.drag(left + 52, y));
        assert_eq!(a.insertion_line(), None);
        a.finish_reorder(left + 52, y);
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);
        a.click(left + 50, y);
        let boundary = left + 4 * width;
        assert!(a.drag(boundary - 12, y));
        let line = a.insertion_line().unwrap();
        assert!(line.0 <= boundary && boundary < line.0 + line.2);
        assert!(!a.drag(boundary + 12, y));
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);
        assert!(a.finish_reorder(boundary, BAR - 24));
        assert_eq!(a.insertion_line(), None);
        assert_eq!(tabs(&a), [2, 3, 4, 1, 5, 6]);
        assert_eq!((a.workspace().active, a.tab().id), (3, 1));
        a.click(left + 3 * width + 50, y);
        a.drag(left, y);
        assert!(a.finish_reorder(left, y));
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);
        assert_eq!(a.workspace().active, 0);
    }

    #[test]
    fn hold_the_edge_to_cross_both_lists_in_either_direction() {
        let mut a = crowded();
        let left = a.left() + 4;
        let width = a.tab_width();
        let y = BAR + 20;
        let right = left + 2 * width;
        let bottom = LIST + 3 * ITEM;
        for reverse in [false, true] {
            let x = if reverse { left } else { right };
            a.click(left + 50 + if reverse { width } else { 0 }, y);
            assert!(a.drag(x, y));
            for n in 1..=4 {
                assert!(a.drag_scroll_interval().is_some());
                assert!(a.drag_scroll_tick());
                assert_eq!(a.workspace().first, if reverse { 4 - n } else { n });
            }
            assert_eq!(a.drag_scroll_interval(), None);
            assert!(a.finish_reorder(x, y));
            assert!(!a.drag_scroll_tick());
            assert_eq!(a.tab().id, 1);
            assert_eq!(a.workspace().active, if reverse { 0 } else { 5 });

            let edge = if reverse { LIST } else { bottom };
            a.click(48, LIST + 18 + if reverse { 2 * ITEM } else { 0 });
            assert!(a.drag(48, edge));
            let line = a.insertion_line().unwrap();
            assert!(line.1 <= edge && edge < line.1 + line.3);
            for n in 1..=3 {
                assert!(a.drag_scroll_tick());
                assert_eq!(a.first, if reverse { 3 - n } else { n });
            }
            assert_eq!(a.drag_scroll_interval(), None);
            assert!(a.finish_reorder(48, edge));
            assert!(!a.drag_scroll_tick());
            assert_eq!(a.workspace().id, 1);
            assert_eq!(a.current, if reverse { 0 } else { 5 });
        }
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);
        assert_eq!(spaces(&a), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn cancellation_restores_scroll_and_disarms_the_timer_and_release() {
        for reason in 0..5 {
            let mut a = crowded();
            let right = a.left() + 4 + 2 * a.tab_width();
            a.click(a.left() + 50, BAR + 20);
            a.drag(right, BAR + 20);
            assert!(a.drag_scroll_tick());
            assert_eq!(a.workspace().first, 1);
            match reason {
                0 => assert!(a.escape()),
                1 => a.set_focused(false),
                2 => {
                    assert!(a.drag(right, BAR - 25));
                    assert!(a.insertion_line().is_none());
                    a.finish_reorder(right, BAR - 25);
                }
                3 => {
                    a.append_space();
                    a.append_tab(crate::shell::Launch::shell(), true);
                }
                _ => a.resize(600, 400),
            }
            assert_eq!(a.spaces[0].first, 0);
            assert_eq!(a.drag_scroll_interval(), None);
            assert!(!a.finish_reorder(right, BAR + 20));
            assert_eq!(a.spaces[0].tabs[0].id, 1);
        }
        let mut a = crowded();
        a.first = 1;
        a.click(45, LIST + 20);
        a.drag(45, LIST + ITEM * 3);
        assert!(a.drag_scroll_tick());
        assert!(a.escape());
        assert_eq!(a.first, 1);
        assert_eq!(spaces(&a), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn original_slot_after_scrolling_keeps_the_active_item_in_view() {
        let mut a = crowded();
        let left = a.left() + 4;
        let right = left + 2 * a.tab_width();
        let y = BAR + 16;
        a.click(left + 45, y);
        a.drag(right, y);
        assert!(a.drag_scroll_tick());
        assert!(a.finish_reorder(left, y));
        assert_eq!((a.workspace().first, a.workspace().active), (0, 0));
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);

        a.click(45, LIST + 10);
        a.drag(45, LIST + 3 * ITEM);
        assert!(a.drag_scroll_tick());
        assert!(a.finish_reorder(45, LIST));
        assert_eq!((a.first, a.current), (0, 0));
        assert_eq!(spaces(&a), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn selection_from_another_source_cancels_edge_scrolling() {
        let mut a = crowded();
        let y = BAR + 16;
        let right = a.left() + 4 + 2 * a.tab_width();
        a.click(a.left() + 50, y);
        a.drag(right, y);
        assert!(a.drag_scroll_tick());
        a.select(1);
        assert!(!a.drag_scroll_tick());
        assert_eq!(a.spaces[0].first, 0);
        assert_eq!(a.workspace().id, 2);
        assert!(!a.finish_reorder(right, y));
    }

    #[test]
    fn layout_changes_in_another_workspace_reject_the_drop() {
        let mut a = crowded();
        let right = a.left() + 4 + 2 * a.tab_width();
        a.click(a.left() + 50, BAR + 20);
        a.drag(right, BAR + 20);
        assert!(a.drag_scroll_tick());
        a.spaces[1].tabs[0].id += 1;
        a.finish_reorder(right, BAR + 20);
        assert_eq!(a.workspace().first, 0);
        assert_eq!(tabs(&a), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn moving_the_selection_does_not_reselect_or_wrap() {
        use crate::automation::{Arguments, Reply, execute};
        let mut a = app();
        a.tab_mut().term.feed(b"keep");
        let x = a.left() + PAD;
        let y = TOP + 1;
        a.click(x, y);
        a.drag(x + 4 * a.font.cell_width(), y);
        a.finish_selection();
        a.spaces[0].tabs[0].deferred = true;
        a.spaces[1].tabs[0].deferred = true;
        a.hover = Target::Close(0);
        for _ in 0..2 {
            a.move_by(Target::Tab(a.workspace().active), -1);
            a.move_by(Target::Workspace(a.current), 1);
        }
        assert_eq!(a.hover, Target::None);
        assert_eq!(a.copy(), "keep");
        assert_eq!(a.workspace().id, 1);
        assert_eq!(a.tab().id, 2);
        assert!(a.spaces[0].tabs[0].deferred && a.spaces[1].tabs[1].deferred);
        for event in [b"LstW", b"LstT"] {
            assert_eq!(
                execute(&mut a, event, Arguments::default()),
                Ok(Reply::Ids(vec![2, 1]))
            );
        }
        a.spaces[1].tabs[1].deferred = false;
        a.select_tab(1);
        assert_eq!(a.tab().id, 1);
    }

    #[test]
    fn the_live_shell_notifications_and_share_follow_their_ids() {
        use crate::{mcp::Share, shell::Output};
        use std::sync::Arc;
        let mut a = app();
        let tab = &mut a.spaces[0].tabs[0];
        let tx = connect_output(tab);
        tab.share = Some(Share::start(1, 1, "sample".into(), Arc::new(|| {})).unwrap());
        tx.send(Output::from_bytes(b"still\x1b]9;Running\x07"))
            .unwrap();
        a.sync_output();
        assert!(a.notices.unread((1, 1)));
        a.move_by(Target::Tab(0), 1);
        a.move_by(Target::Workspace(0), 1);
        tx.send(Output::from_bytes(b" here")).unwrap();
        a.sync_output();
        let moved = &a.spaces[1].tabs[1];
        assert!(moved.share.is_some() && moved.unread);
        assert_eq!(moved.term.row_text(0), "still here");
        assert!(a.notices.unread((1, 1)));
        assert_eq!(a.tab().id, 2);
        a.open_latest_notification();
        assert_eq!((a.workspace().id, a.tab().id), (1, 1));
    }

    #[test]
    fn no_drag_on_close_rename_or_mcp_badge() {
        use crate::mcp::Share;
        use std::sync::Arc;
        let mut a = app();
        let x = a.left() + 10;
        let y = BAR + 15;
        a.spaces[0].tabs[0].share =
            Some(Share::start(1, 1, "sample".into(), Arc::new(|| {})).unwrap());
        assert_eq!(a.hit(x, y), Target::Mcp(0));
        a.click(x, y);
        assert!(a.mcp_panel.is_some() && a.reorder.is_none());
        assert!(a.escape());
        assert!(a.begin_rename(a.hit(x + 40, y)));
        assert!(a.rename.is_some() && a.reorder.is_none());
        assert!(a.escape());
        a.click(a.left() + a.tab_width() - 10, y);
        assert!(a.reorder.is_none());
        assert_eq!(tabs(&a), [2]);
    }
}
