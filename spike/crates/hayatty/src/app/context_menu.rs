//! 右クリックしたワークスペース、タブ、コマンドを記録する。出力本文は操作が決まるまで読まない。
use super::{Action, App, BAR, CloseScope, OverlayKey, Part, Target, TextPos, links::MenuLink};
use crate::paint::{Canvas, Font};

#[derive(Clone, Copy)]
enum Item {
    CopyLink,
    Copy(Part),
    Filter,
    Preview,
    Rename,
    ResetName,
    Mcp,
    Move(isize),
    Close,
    CloseRight,
    CloseBelow,
    CloseOthers,
    CloseAll,
}

const WORKSPACE_ITEMS: &[(crate::language::Label, Item)] = &[
    (
        label!("ワークスペース名を変更…", "Rename workspace…"),
        Item::Rename,
    ),
    (
        label!("名前をリセット", "Reset workspace name"),
        Item::ResetName,
    ),
    (label!("上へ移動", "Move up"), Item::Move(-1)),
    (label!("下へ移動", "Move down"), Item::Move(1)),
    (
        label!("このワークスペースを閉じる", "Close workspace"),
        Item::Close,
    ),
    (
        label!("下のワークスペースを閉じる", "Close workspaces below"),
        Item::CloseBelow,
    ),
    (
        label!("その他のワークスペースを閉じる", "Close other workspaces"),
        Item::CloseOthers,
    ),
];
const TAB_ITEMS: &[(crate::language::Label, Item)] = &[
    (label!("タブ名を変更…", "Rename tab…"), Item::Rename),
    (label!("MCP接続…", "MCP connection…"), Item::Mcp),
    (label!("左へ移動", "Move left"), Item::Move(-1)),
    (label!("右へ移動", "Move right"), Item::Move(1)),
    (label!("このタブを閉じる", "Close tab"), Item::Close),
    (
        label!("右のタブを閉じる", "Close tabs to the right"),
        Item::CloseRight,
    ),
    (
        label!("その他のタブを閉じる", "Close other tabs"),
        Item::CloseOthers,
    ),
    (
        label!("すべてのタブを閉じる", "Close all tabs"),
        Item::CloseAll,
    ),
];
const OUTPUT_ITEMS: &[(crate::language::Label, Item)] = &[
    (
        label!("リンク先をコピー", "Copy link address"),
        Item::CopyLink,
    ),
    (
        label!("コマンドをコピー", "Copy command"),
        Item::Copy(Part::Command),
    ),
    (
        label!("出力をコピー", "Copy output"),
        Item::Copy(Part::Output),
    ),
    (
        label!("コマンドと出力をコピー", "Copy command and output"),
        Item::Copy(Part::Both),
    ),
    (
        label!("プロンプトをコピー", "Copy prompt"),
        Item::Copy(Part::Prompt),
    ),
    (
        label!("作業フォルダをコピー", "Copy working folder"),
        Item::Copy(Part::Directory),
    ),
    (label!("出力をフィルタ", "Filter output"), Item::Filter),
    (
        label!("表示中の出力を MCP へ…", "Share visible output via MCP…"),
        Item::Preview,
    ),
];
const ROW: i32 = 32;
const HEADER: i32 = 32;

enum Subject {
    Workspace {
        index: usize,
        id: usize,
    },
    Link(MenuLink),
    Output {
        link: Option<MenuLink>,
        prompt: TextPos,
        generation: u64,
        visible: Option<(TextPos, TextPos)>,
    },
    Tab {
        workspace: usize,
        index: usize,
        id: usize,
    },
}

pub struct ContextMenu {
    x: i32,
    y: i32,
    title: &'static str,
    subject: Subject,
}

impl ContextMenu {
    pub(crate) fn targets_workspace(&self, i: usize, workspace: usize) -> bool {
        matches!(self.subject, Subject::Workspace { index, id } if index == i && id == workspace)
    }

    pub(crate) fn targets_tab(&self, i: usize) -> bool {
        matches!(self.subject, Subject::Tab { index, .. } if index == i)
    }

    fn items(&self) -> &'static [(crate::language::Label, Item)] {
        match self.subject {
            Subject::Link(_) => &OUTPUT_ITEMS[..1],
            Subject::Output { link: None, .. } => &OUTPUT_ITEMS[1..],
            Subject::Output { .. } => OUTPUT_ITEMS,
            Subject::Tab { .. } => TAB_ITEMS,
            Subject::Workspace { .. } => WORKSPACE_ITEMS,
        }
    }

    fn height(&self) -> i32 {
        HEADER + self.items().len() as i32 * ROW + 5
    }

    fn bounds(&self, app: &App) -> (i32, i32, i32) {
        let columns = if crate::language::english() {
            17
        } else if matches!(self.subject, Subject::Workspace { .. }) {
            15 // その他のワークスペースを閉じる
        } else {
            12
        };
        let width = (app.font.size * columns + 32).max(228);
        (
            self.x.min(app.width - width - 8).max(1),
            self.y.min(app.height - self.height() - 6).max(1),
            width,
        )
    }

    fn current(&self, app: &App) -> bool {
        match self.subject {
            Subject::Workspace { index, id } => app.spaces.get(index).is_some_and(|w| w.id == id),
            Subject::Tab {
                workspace,
                index,
                id,
            } => {
                let ws = app.workspace();
                ws.id == workspace && ws.tabs.get(index).is_some_and(|t| t.id == id)
            }
            Subject::Link(ref link) => link.same_screen(app),
            Subject::Output {
                prompt, generation, ..
            } => {
                let tab = app.tab();
                tab.selected == Some(prompt)
                    && !tab.term.alternate_screen()
                    && tab.term.shell_directory().1 == generation
                    && app.command_at_prompt(prompt).is_some()
            }
        }
    }

    // An output block can expire while its link snapshot is still valid.
    fn item_current(&self, app: &App, item: Item, current: bool) -> bool {
        match (&self.subject, item) {
            (
                Subject::Output {
                    link: Some(link), ..
                },
                Item::CopyLink,
            ) => link.same_screen(app),
            _ => current,
        }
    }

    fn enabled(&self, app: &App, item: Item) -> bool {
        match (&self.subject, item) {
            (Subject::Workspace { index, .. }, Item::ResetName) => app
                .spaces
                .get(*index)
                .is_some_and(|space| space.custom_name.is_some()),
            (Subject::Tab { index, .. } | Subject::Workspace { index, .. }, Item::Move(-1)) => {
                *index > 0
            }
            (Subject::Tab { index, .. }, Item::CloseRight | Item::Move(1)) => {
                index + 1 < app.workspace().tabs.len()
            }
            (Subject::Tab { .. }, Item::CloseOthers) => app.workspace().tabs.len() > 1,
            (Subject::Workspace { index, .. }, Item::CloseBelow | Item::Move(1)) => {
                index + 1 < app.spaces.len()
            }
            (Subject::Workspace { .. }, Item::CloseOthers) => app.spaces.len() > 1,
            _ => true,
        }
    }

    pub(super) fn hit(&self, app: &App, x: i32, y: i32) -> Target {
        let (left, top, width) = self.bounds(app);
        let dy = y - top - HEADER;
        if (left..left + width).contains(&x)
            && dy >= 0
            && let Some((_, item)) = self.items().get((dy / ROW) as usize)
            && self.enabled(app, *item)
            && self.item_current(app, *item, self.current(app))
        {
            Target::Menu((dy / ROW) as usize)
        } else {
            Target::None
        }
    }

    pub(crate) fn draw(&self, app: &App, c: &mut impl Canvas) {
        let (x, y, width) = self.bounds(app);
        let ui = app.colors();
        let current = self.current(app);
        c.rect(x - 1, y - 1, width + 2, self.height() + 2, 9, ui.border);
        c.rect(x, y, width, self.height(), 8, ui.panel);
        if current {
            c.text(x + 15, y + 7, Font::Small, ui.muted, self.title);
            c.text(x + width - 38, y + 7, Font::Small, ui.muted, "Esc");
        } else {
            c.text(
                x + 15,
                y + 7,
                Font::Small,
                ui.warning,
                tr!("メニューを開き直してください", "Reopen the menu"),
            );
        }
        for (i, &(label, item)) in self.items().iter().enumerate() {
            let top = y + HEADER + ROW * i as i32;
            let enabled = self.item_current(app, item, current) && self.enabled(app, item);
            if matches!(item, Item::Close) {
                c.rect(x + 12, top, width - 24, 1, 0, ui.border);
            }
            let selected = enabled && app.hover == Target::Menu(i);
            if selected {
                c.rect(x + 4, top, width - 8, ROW, 5, ui.active);
                c.rect(x + 5, top + 7, 3, ROW - 14, 1, ui.on_highlight(ui.accent));
            }
            let color = match item {
                _ if !enabled => ui.muted,
                Item::Filter | Item::Preview | Item::Mcp => ui.accent,
                Item::CloseAll => ui.negative,
                _ => ui.fg,
            };
            c.text(
                x + 15,
                top + (ROW - app.font.size - 4) / 2,
                Font::Body,
                if selected {
                    ui.on_highlight(color)
                } else {
                    color
                },
                label.get(),
            );
        }
    }
}

impl App {
    pub fn open_output_menu(&mut self) {
        if self.settings
            || self.rename.is_some()
            || self.filtering()
            || self.mcp_panel.is_some()
            || self.grid_picker.is_some()
            || self.menu.is_some()
            || self.selecting
            || !self.marked.is_empty()
            || self.reporting_drag()
            || self.tab().term.alternate_screen()
        {
            return;
        }
        if let Some(pin) = self.pinned.as_ref().filter(|p| p.name.is_some()) {
            let x = self
                .pinned_actions()
                .find(|b| b.3 == Target::PinnedMenu)
                .map_or(self.width, |b| b.0);
            self.show_output_menu(
                x,
                BAR,
                pin.prompt,
                tr!("画面上端のコマンド", "Command at top"),
                None,
            );
        } else {
            let prompt = self.visible_blocks().flatten().last().map(|b| b.prompt);
            if let Some(prompt) = prompt {
                self.show_output_menu(
                    self.width,
                    BAR,
                    prompt,
                    tr!("画面内の最後のコマンド", "Last visible command"),
                    None,
                );
            }
        }
    }

    pub(super) fn show_cell_menu(&mut self, x: i32, y: i32) {
        let link = self.menu_link(x, y);
        let row = self.point(x, y).0;
        if let Some(prompt) = self.block_at(row).map(|b| b.prompt) {
            self.show_output_menu(
                x,
                y,
                prompt,
                tr!("選んだコマンド", "Selected command"),
                link,
            );
        } else if let Some(link) = link {
            self.menu = Some(Box::new(ContextMenu {
                x,
                y: self.window_y(y),
                title: tr!("リンク", "Link"),
                subject: Subject::Link(link),
            }));
            self.hover = Target::None;
        }
    }

    pub(super) fn show_output_menu(
        &mut self,
        x: i32,
        y: i32,
        prompt: TextPos,
        title: &'static str,
        link: Option<MenuLink>,
    ) {
        let tab = self.tab();
        let Some(block) = self.command_at_prompt(prompt) else {
            return;
        };
        let visible = if self.presentation.held() {
            None
        } else {
            let start = block.output.max(tab.pos((0, 0)));
            let bottom = tab.pos((tab.term.rows() - 1, tab.term.cols()));
            let end = block
                .end
                .unwrap_or_else(|| tab.term.cursor_position())
                .min(bottom);
            (start < end).then_some((start, end))
        };
        self.menu = Some(Box::new(ContextMenu {
            x,
            y: self.window_y(y),
            title,
            subject: Subject::Output {
                link,
                prompt,
                visible,
                generation: tab.term.shell_directory().1,
            },
        }));
        self.tab_mut().selected = Some(prompt);
        self.selection = None;
        self.hover = Target::None;
    }

    pub(super) fn show_workspace_menu(&mut self, y: i32, index: usize) {
        self.menu = Some(Box::new(ContextMenu {
            // Keep the target row visible even when the click was on its icon.
            x: self.left(),
            y,
            title: tr!("ワークスペースの操作", "Workspace actions"),
            subject: Subject::Workspace {
                index,
                id: self.spaces[index].id,
            },
        }));
        self.hover = Target::None;
    }

    pub(super) fn show_tab_menu(&mut self, x: i32, y: i32, index: usize) {
        let ws = self.workspace();
        self.menu = Some(Box::new(ContextMenu {
            x,
            y,
            title: tr!("タブの操作", "Tab actions"),
            subject: Subject::Tab {
                workspace: ws.id,
                index,
                id: ws.tabs[index].id,
            },
        }));
        self.hover = Target::None;
    }

    pub(super) fn finish_menu(&mut self, target: Target) -> Action {
        let Some(menu) = self.menu.take() else {
            return Action::None;
        };
        self.hover = Target::None;
        if let Target::Menu(i) = target
            && let Some(&(_, item)) = menu.items().get(i)
            && menu.item_current(self, item, menu.current(self))
            && menu.enabled(self, item)
        {
            match (menu.subject, item) {
                (
                    Subject::Link(link)
                    | Subject::Output {
                        link: Some(link), ..
                    },
                    Item::CopyLink,
                ) => {
                    return link.into_url(self).map_or(Action::None, Action::CopyText);
                }
                (Subject::Output { .. }, Item::Copy(part)) => return Action::Copy(part),
                (Subject::Output { .. }, Item::Filter) => self.toggle_filter(),
                (Subject::Output { visible, .. }, Item::Preview) => self.preview_output(visible),
                (Subject::Workspace { index, .. }, Item::Rename) => {
                    self.begin_rename(Target::Workspace(index));
                }
                (Subject::Workspace { index, .. }, Item::ResetName) => {
                    self.spaces[index].custom_name = None;
                    self.chrome_dirty = true;
                }
                (Subject::Workspace { index, .. }, Item::Move(step)) => {
                    self.move_by(Target::Workspace(index), step)
                }
                (Subject::Tab { index, .. }, Item::Move(step)) => {
                    self.move_by(Target::Tab(index), step)
                }
                (Subject::Workspace { index, .. }, Item::Close) => {
                    return self.close_workspace(index);
                }
                (Subject::Workspace { index, .. }, Item::CloseBelow) => {
                    return self.request_close(index, CloseScope::WorkspacesBelow);
                }
                (Subject::Workspace { index, .. }, Item::CloseOthers) => {
                    return self.request_close(index, CloseScope::OtherWorkspaces);
                }
                (Subject::Tab { index, .. }, Item::Rename) => {
                    self.begin_rename(Target::Tab(index));
                }
                (Subject::Tab { index, .. }, Item::Mcp) => self.show_mcp(index),
                (Subject::Tab { index, .. }, Item::Close) => return self.close(index),
                (Subject::Tab { index, .. }, Item::CloseRight) => {
                    return self.request_close(self.current, CloseScope::Right(index));
                }
                (Subject::Tab { index, .. }, Item::CloseOthers) => {
                    return self.request_close(self.current, CloseScope::Others(index));
                }
                (Subject::Tab { .. }, Item::CloseAll) => return self.close_workspace(self.current),
                _ => unreachable!("menu item does not match its subject"),
            }
        } else if matches!(menu.subject, Subject::Output { .. }) {
            self.tab_mut().selected = None;
        }
        Action::None
    }

    pub(super) fn menu_key(&mut self, key: OverlayKey, repeat: bool) -> Action {
        let current = match self.hover {
            Target::Menu(i) => Some(i),
            _ => None,
        };
        let Some(menu) = &self.menu else {
            return Action::None;
        };
        let items = menu.items();
        let last = items.len() - 1;
        let (start, step) = match key {
            OverlayKey::Activate => {
                if repeat || current.is_none() {
                    return Action::None;
                }
                return self.finish_menu(self.hover);
            }
            OverlayKey::Home | OverlayKey::Page(1) => (0, 1),
            OverlayKey::End | OverlayKey::Page(_) => (last, last),
            OverlayKey::Scroll(1) | OverlayKey::Tab { reverse: true } => {
                ((current.unwrap_or(0) + last) % items.len(), last)
            }
            OverlayKey::Scroll(_) | OverlayKey::Tab { reverse: false } => {
                (current.map_or(0, |i| (i + 1) % items.len()), 1)
            }
        };
        self.hover = (0..items.len())
            .map(|n| (start + n * step) % items.len())
            .find(|&i| menu.enabled(self, items[i].1))
            .map_or(Target::None, Target::Menu);
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        ITEM, LIST, MouseButton, MouseModifiers,
        OverlayKey::*,
        PAD, TOP,
        tests::{app, connect_output},
    };
    use crate::shell::{Input, Shell};
    use std::sync::mpsc;

    fn four_tabs() -> App {
        let mut a = app();
        let ws = &mut a.spaces[0];
        for mut tab in app().spaces.remove(0).tabs {
            tab.id = ws.next_tab;
            ws.next_tab += 1;
            ws.tabs.push(tab);
        }
        a
    }

    fn send_tab_right_click(a: &mut App, index: usize) {
        let x = a.left() + 50 + (index - a.workspace().first) as i32 * a.tab_width();
        let y = BAR + 10;
        assert_eq!(a.hit(x, y), Target::Tab(index));
        assert!(!a.mouse_down(x, y, MouseButton::Right, MouseModifiers::default()));
        assert_eq!(
            a.local_right_click(x, y, MouseModifiers::default()),
            Action::None
        );
        assert!(!a.mouse_up(x, y, MouseButton::Right));
    }

    fn right_click(a: &mut App, index: usize) {
        send_tab_right_click(a, index);
        assert!(a.menu.as_ref().unwrap().targets_tab(index));
    }

    fn choose(a: &mut App, label: &str) -> Action {
        let menu = a.menu.as_ref().unwrap();
        let (x, y, _) = menu.bounds(a);
        let i = menu
            .items()
            .iter()
            .position(|row| row.0.get() == label)
            .unwrap();
        let point = (x + 20, y + HEADER + ROW * i as i32 + ROW / 2);
        assert_eq!(a.hit(point.0, point.1), Target::Menu(i));
        a.click(point.0, point.1)
    }

    fn four_workspaces() -> App {
        let mut a = app();
        for mut space in app().spaces {
            space.id = a.next_id;
            a.next_id += 1;
            a.spaces.push(space);
        }
        a
    }

    fn workspace_menu(a: &mut App, index: usize, on_close: bool) {
        let x = if on_close { a.left() - 20 } else { 50 };
        let y = LIST + ITEM * (index - a.first) as i32 + 20;
        let expected = if on_close {
            Target::CloseWorkspace(index)
        } else {
            Target::Workspace(index)
        };
        assert_eq!(a.hit(x, y), expected);
        let id = a.workspace().id;
        assert!(!a.mouse_down(x, y, MouseButton::Right, MouseModifiers::default()));
        assert_eq!(
            a.local_right_click(x, y, MouseModifiers::default()),
            Action::None
        );
        assert!(!a.mouse_up(x, y, MouseButton::Right));
        assert_eq!(a.workspace().id, id);
        assert!(
            a.menu
                .as_ref()
                .unwrap()
                .targets_workspace(index, a.spaces[index].id)
        );
    }

    #[test]
    fn workspace_menu_renames_the_clicked_row_and_respects_editors() {
        let mut a = app();
        workspace_menu(&mut a, 1, true);
        a.overlay_key(Scroll(-1), false);
        assert_eq!(a.hover, Target::Menu(0));
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        assert!(a.rename.is_some());
        a.context(50, LIST + 20);
        assert!(a.menu.is_none());
        a.write("new");
        a.finish_rename(true);
        assert_eq!(a.spaces[1].display_name(&a), "new");
        assert_eq!(a.current, 0);
        a.open_settings();
        a.context(50, LIST + 20);
        assert!(a.menu.is_none());
    }

    #[test]
    fn workspace_menu_disables_empty_groups_and_fits_both_languages() {
        use crate::language::Choice;
        let mut a = app();
        a.resize(520, 368);
        a.select(1); // One tab, but two workspaces.
        for language in [Choice::Japanese, Choice::English] {
            language.apply();
            for size in [12, 18] {
                a.font.size = size;
                workspace_menu(&mut a, 1, true);
                let menu = a.menu.as_ref().unwrap();
                let (x, y, w) = menu.bounds(&a);
                assert!(x > 0 && x + w < a.width && y > 0 && y + menu.height() < a.height);
                assert_eq!(menu.items().len(), 7);
                for (label, _) in menu.items() {
                    assert!(crate::app::action_width(label.get(), size) + 30 <= w);
                }
                for i in [1, 3, 5] {
                    assert_eq!(a.hit(x + 20, y + HEADER + i * ROW), Target::None);
                }
                a.overlay_key(Scroll(1), false);
                assert_eq!(a.hover, Target::Menu(6));
                a.overlay_key(Scroll(1), false);
                assert_eq!(a.hover, Target::Menu(4));
                assert!(a.escape());
            }
        }
        workspace_menu(&mut a, 0, false);
        let Action::ConfirmClose(request) = choose(&mut a, "Close workspaces below") else {
            panic!()
        };
        assert!(
            a.question(request)
                .starts_with("Close 1 workspace below?\nThis closes 1 tab ")
        );
        Choice::Japanese.apply();
        assert!(!a.remove_space(1));
        workspace_menu(&mut a, 0, false);
        a.overlay_key(End, false);
        assert_eq!(a.hover, Target::Menu(4)); // Two tabs, but only one workspace.
        assert!(a.escape());
    }

    #[test]
    fn reset_name_only_clears_the_clicked_workspaces_override() {
        let mut a = app();
        a.spaces[0].custom_name = Some("Keep".into());
        a.spaces[1].emoji = "🌱".into();
        a.spaces[1].tabs[0].folder = "src".into();
        a.spaces[1].tabs[0].custom_name = Some("Build".into());
        a.begin_rename(Target::Workspace(1));
        a.write("Project");
        a.finish_rename(true);
        a.workspace_name = crate::preferences::WorkspaceName::Directory;
        assert_eq!(a.spaces[1].display_name(&a), "Project");
        workspace_menu(&mut a, 1, false);
        assert_eq!(choose(&mut a, "名前をリセット"), Action::None);
        assert_eq!(a.current, 0);
        assert_eq!(a.workspace().display_name(&a), "Keep");
        assert_eq!(a.spaces[1].display_name(&a), "src");
        assert_eq!(a.spaces[1].emoji, "🌱");
        assert_eq!(a.spaces[1].tabs[0].display_name(), "Build");
    }

    #[test]
    fn bulk_close_includes_hidden_workspaces_and_preserves_the_surviving_selection() {
        let mut a = four_workspaces();
        a.resize(520, 368);
        assert!(a.visible() < a.spaces.len());
        a.tab_mut().term.feed(b"keep");
        let x = a.left() + PAD;
        a.click(x, TOP + 2);
        a.drag(x + 4 * a.font.cell_width(), TOP + 2);
        a.finish_selection();
        workspace_menu(&mut a, 1, false);
        let Action::ConfirmClose(request) = choose(&mut a, "下のワークスペースを閉じる")
        else {
            panic!()
        };
        assert_eq!(
            a.question(request),
            "下のワークスペース 2 個を閉じますか？\n中のタブ 3 個と実行中のプロセスも終了します。"
        );
        assert_eq!(a.spaces.len(), 4);
        assert!(!a.apply_close(request));
        assert_eq!((a.spaces.len(), a.spaces[1].id), (2, 2));
        assert_eq!(a.workspace().id, 1);
        assert_eq!(a.copy(), "keep");
        workspace_menu(&mut a, 1, true);
        let close = choose(&mut a, "このワークスペースを閉じる");
        assert_eq!(close, a.click(a.left() - 20, LIST + ITEM + 20));
        let Action::ConfirmClose(request) = close else {
            panic!()
        };
        assert!(!a.apply_close(request));
        assert_eq!(a.copy(), "keep");
    }

    #[test]
    fn closing_other_workspaces_keeps_the_clicked_row_and_only_its_live_tabs() {
        use crate::{mcp::Share, shell::Output};
        use std::sync::Arc;
        let mut a = four_workspaces();
        a.select(3);
        a.set_focused(false);
        let share = |id| {
            let share = Share::start(id, 1, "sample".into(), Arc::new(|| {})).unwrap();
            let (_, snapshot) = share.local_snapshot().unwrap();
            (share, Arc::downgrade(&snapshot))
        };
        let (keep_share, kept_snapshot) = share(2);
        let (remove_share, removed_snapshot) = share(3);
        a.spaces[1].tabs[0].share = Some(keep_share);
        a.spaces[2].tabs[0].share = Some(remove_share);
        let keep = connect_output(&mut a.spaces[1].tabs[0]);
        let removed = connect_output(&mut a.spaces[2].tabs[0]);
        for tx in [&keep, &removed] {
            tx.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        }
        a.sync_output();
        assert!(a.notices.unread((2, 1)) && a.notices.unread((3, 1)));
        workspace_menu(&mut a, 1, false);
        let Action::ConfirmClose(request) = choose(&mut a, "その他のワークスペースを閉じる")
        else {
            panic!()
        };
        assert!(a.question(request).contains("その他のワークスペース 3 個"));
        assert!(a.question(request).contains("タブ 5 個"));
        // Cancelling the first confirmation leaves all four workspaces untouched.
        assert_eq!((a.spaces.len(), a.workspace().id), (4, 4));
        workspace_menu(&mut a, 1, false);
        a.overlay_key(End, false);
        assert_eq!(
            a.overlay_key(Activate, false),
            Action::ConfirmClose(request)
        );
        assert!(!a.apply_close(request));
        assert_eq!((a.spaces.len(), a.current, a.workspace().id), (1, 0, 2));
        assert!(!a.notices.unread((3, 1)));
        assert!(a.notices.unread((2, 1)));
        assert!(removed_snapshot.upgrade().is_none());
        assert!(kept_snapshot.upgrade().is_some());
        assert!(removed.send(Output::from_bytes(b"closed")).is_err());
        assert!(keep.send(Output::from_bytes(b"open")).is_ok());
    }

    #[test]
    fn bulk_close_never_selects_an_intermediate_workspace() {
        let mut a = four_workspaces();
        a.select(3);
        a.set_focused(true);
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        let middle = &mut a.spaces[2].tabs[1];
        middle.shell = Some(Shell::mock(input, output));
        middle.term.feed(b"\x1b[?1004h");
        a.spaces[0].tabs[1].deferred = true;
        workspace_menu(&mut a, 1, false);
        let Action::ConfirmClose(request) = choose(&mut a, "下のワークスペースを閉じる")
        else {
            panic!()
        };
        assert!(!a.apply_close(request));
        assert_eq!(a.workspace().id, 2);
        assert!(a.spaces[0].tab().deferred);
        assert!(matches!(
            keys.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn a_stale_workspace_menu_or_confirmation_cannot_close_replacements() {
        let mut a = four_workspaces();
        workspace_menu(&mut a, 1, false);
        a.overlay_key(End, false);
        a.spaces.swap(0, 1);
        assert!(!a.menu.as_ref().unwrap().current(&a));
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        for change in 0..5 {
            let mut a = four_workspaces();
            workspace_menu(&mut a, 1, false);
            let Action::ConfirmClose(request) = choose(&mut a, "下のワークスペースを閉じる")
            else {
                panic!()
            };
            match change {
                0 => a.spaces.swap(2, 3),
                1 => a.spaces[2].tabs.swap(0, 1),
                2 => a.spaces[0].tabs[0].id = 7,
                3 => {
                    a.spaces[2].active = 0;
                    a.spaces[2].tabs.pop();
                }
                _ => {
                    let mut extra = app().spaces.remove(0);
                    extra.id = a.next_id;
                    a.next_id += 1;
                    a.spaces.push(extra);
                }
            }
            let count = a.spaces.len();
            assert!(!a.apply_close(request));
            assert_eq!(a.spaces.len(), count);
        }
    }

    #[test]
    fn right_and_other_tabs_close_once_in_the_clicked_workspace() {
        for (active, expected) in [(0, 1), (3, 2)] {
            let mut a = four_tabs();
            a.select_tab(active);
            right_click(&mut a, 1);
            assert_eq!(a.workspace().active, active);
            let Action::ConfirmClose(request) = choose(&mut a, "右のタブを閉じる") else {
                panic!()
            };
            assert!(a.question(request).contains("2 個"));
            assert_eq!(a.workspace().tabs.len(), 4);
            assert!(!a.apply_close(request));
            assert_eq!(a.workspace().tabs.len(), 2);
            assert_eq!(a.tab().id, expected);
            assert_eq!(a.spaces[1].tabs.len(), 1);
        }

        let mut a = four_tabs();
        right_click(&mut a, 2);
        let Action::ConfirmClose(request) = choose(&mut a, "その他のタブを閉じる") else {
            panic!()
        };
        assert!(a.question(request).contains("3 個"));
        assert!(!a.apply_close(request));
        assert_eq!(a.workspace().tabs.len(), 1);
        assert_eq!(a.tab().id, 3);
        assert_eq!(a.workspace().first, 0);
        assert_eq!(a.workspace().next_tab, 5);
        right_click(&mut a, 0);
        let Action::ConfirmClose(request) = choose(&mut a, "すべてのタブを閉じる") else {
            panic!()
        };
        assert_eq!(a.spaces.len(), 2);
        assert!(!a.apply_close(request));
        assert_eq!(a.workspace().id, 2);
        assert_eq!(a.spaces.len(), 1);
        right_click(&mut a, 0);
        let Action::ConfirmClose(request) = choose(&mut a, "このタブを閉じる") else {
            panic!()
        };
        assert!(a.apply_close(request));
    }

    #[test]
    fn menu_moves_the_clicked_item_without_activating_it() {
        let mut a = app();
        a.spaces[0].tabs[0].deferred = true;
        a.spaces[1].tabs[0].deferred = true;
        right_click(&mut a, 0);
        choose(&mut a, "右へ移動");
        assert_eq!(a.tab().id, 2);
        assert!(a.spaces[0].tabs[1].deferred);
        right_click(&mut a, 1);
        choose(&mut a, "左へ移動");
        assert_eq!(a.tab().id, 2);
        assert!(a.spaces[0].tabs[0].deferred);
        workspace_menu(&mut a, 1, false);
        choose(&mut a, "上へ移動");
        assert_eq!(a.workspace().id, 1);
        assert!(a.spaces[0].tabs[0].deferred);
        workspace_menu(&mut a, 0, false);
        choose(&mut a, "下へ移動");
        assert_eq!(a.workspace().id, 1);
        assert!(a.spaces[1].tabs[0].deferred);
    }

    #[test]
    fn reordering_alone_invalidates_pending_tab_group_closures() {
        for label in ["右のタブを閉じる", "その他のタブを閉じる"] {
            let mut a = four_tabs();
            right_click(&mut a, 1);
            let Action::ConfirmClose(request) = choose(&mut a, label) else {
                panic!()
            };
            a.move_by(Target::Tab(1), 1);
            assert!(!a.apply_close(request));
            assert_eq!(a.workspace().tabs.len(), 4);
            assert_eq!(a.tab().id, 2);
        }
    }

    #[test]
    fn a_replaced_tab_cannot_be_closed_by_a_stale_menu_or_confirmation() {
        let mut a = app();
        right_click(&mut a, 0);
        a.overlay_key(End, false);
        a.spaces[0].tabs[0].id = 3;
        a.spaces[0].next_tab = 4;
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        right_click(&mut a, 0);
        let Action::ConfirmClose(request) = choose(&mut a, "右のタブを閉じる") else {
            panic!()
        };
        a.spaces[0].tabs[1].id = 4;
        a.spaces[0].next_tab = 5;
        assert!(!a.apply_close(request));
        assert_eq!(a.workspace().tabs.len(), 2);
        assert_eq!(a.tab().id, 4);
    }

    #[test]
    fn tab_right_click_keeps_the_ime_commit_in_the_original_terminal() {
        for index in [1, 0] {
            let mut a = app();
            let (input, keys) = mpsc::channel();
            a.tab_mut().shell = Some(Shell::mock(input, mpsc::channel().1));
            a.marked = "へんかん".into();
            send_tab_right_click(&mut a, index);
            assert!(a.menu.is_none());
            assert_eq!(a.workspace().active, 1);
            assert_eq!(a.marked, "へんかん");
            assert!(keys.try_recv().is_err());

            // Match the order in the macOS insertText callback.
            a.marked.clear();
            a.write("変換");
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!("expected the committed text");
            };
            assert_eq!(bytes.as_slice(), "変換".as_bytes());
            assert!(keys.try_recv().is_err());
            right_click(&mut a, index);
        }
    }

    #[test]
    fn context_menus_preserve_composition_in_history_search() {
        let mut a = app();
        feed(&mut a, "first", "one");
        a.toggle_history_search();
        a.marked = "けん".into();
        a.context(50, LIST + 20);
        assert!(a.menu.is_none());
        shift_right_click(&mut a, 0, 0);
        assert!(a.menu.is_none());
        let x = a.pane_area().command_margin(false, 0).start;
        assert_eq!(a.hit(x, TOP), Target::More(0));
        assert_eq!(a.click(x, TOP), Action::None);
        assert!(a.menu.is_none());
        assert!(a.searching());
        assert_eq!(a.marked, "けん");
        a.marked.clear();
        a.click(x, TOP);
        assert!(a.menu.is_some());
    }

    #[test]
    fn pinned_menu_leaves_the_ime_composition_and_selection_alone() {
        let mut a = app();
        feed(&mut a, "first", &"日本語\r\n".repeat(25));
        feed(&mut a, "second", "short");
        let (x, width, _, _) = a
            .pinned_actions()
            .find(|b| b.3 == Target::PinnedMenu)
            .unwrap();
        let x = x + width / 2;
        assert_eq!(a.hit(x, BAR / 2), Target::PinnedMenu);
        a.marked = "へん".into();
        assert_eq!(a.click(x, BAR / 2), Action::None);
        assert!(a.menu.is_none());
        assert_eq!(a.marked, "へん");
        assert_eq!(a.copy_part(Part::Command), "$ second");
        a.marked.clear();
        a.click(x, BAR / 2);
        assert!(a.menu.is_some());
        assert_eq!(a.copy_part(Part::Command), "$ first");
    }

    #[test]
    fn tab_menu_skips_disabled_rows_and_leaves_the_terminal_untouched() {
        let mut a = app();
        a.select(1);
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        a.mouse_enabled = true;
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut().term.feed(b"\x1b[?1049h\x1b[?1000h");
        right_click(&mut a, 0);
        let (x, y, _) = a.menu.as_ref().unwrap().bounds(&a);
        for i in [2, 3, 5, 6] {
            assert_eq!(a.hit(x + 10, y + HEADER + ROW * i), Target::None);
        }
        a.overlay_key(End, false);
        a.overlay_key(Scroll(1), false);
        assert_eq!(a.hover, Target::Menu(4));
        a.overlay_key(Scroll(-1), false);
        assert_eq!(a.hover, Target::Menu(7));
        assert_eq!(a.overlay_key(Activate, true), Action::None);
        assert!(a.escape());
        assert!(a.menu.is_none());
        assert!(a.tab().term.alternate_screen());
        right_click(&mut a, 0);
        assert_eq!(a.click(0, 0), Action::None);
        assert!(a.menu.is_none());
        a.context(a.width - 10, BAR + 10);
        assert!(a.menu.is_none());
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn tab_actions_use_the_background_tab_and_never_start_sharing() {
        let mut a = app();
        right_click(&mut a, 0);
        choose(&mut a, "タブ名を変更…");
        a.write("new");
        a.finish_rename(true);
        assert_eq!(a.workspace().tabs[0].display_name(), "new");
        assert_eq!(a.tab().id, 2);
        right_click(&mut a, 0);
        choose(&mut a, "MCP接続…");
        assert!(a.mcp_panel.is_some());
        assert_eq!(a.tab().id, 1);
        assert!(a.tab().share.is_none());
        assert!(a.escape());
        right_click(&mut a, 1);
        assert_eq!(choose(&mut a, "このタブを閉じる"), Action::None);
        assert_eq!(a.workspace().tabs.len(), 1);
        assert_eq!(a.tab().id, 1);
    }

    fn feed(app: &mut App, name: &str, text: &str) {
        app.tab_mut().term.feed(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{text}\r\n\x1b]133;D;0\x07"
            )
            .as_bytes(),
        );
        app.sync_output();
    }

    const WEB_LINK: &str = "\x1b]8;;https://example.invalid/a%20b\x1b\\資料\x1b]8;;\x1b\\";
    const URL: &str = "https://example.invalid/a%20b";

    fn shift_right_click(a: &mut App, row: i32, col: i32) {
        let x = a.pane_area().left + PAD + (col + 1) * a.font.cell_width() - 1;
        let y = a.pane_area().top + row * a.font.line_height() + 1;
        let mods = MouseModifiers {
            local: true,
            ..Default::default()
        };
        assert!(!a.mouse_down(x, y, MouseButton::Right, mods));
        assert_eq!(a.local_right_click(x, y, mods), Action::None);
        assert!(!a.mouse_up(x, y, MouseButton::Right));
    }

    #[test]
    fn link_menu_copies_the_uri_without_changing_selection_paste_or_mouse_reports() {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut().term.feed(WEB_LINK.as_bytes());
        let x = a.left() + PAD;
        a.click_count(x, TOP, 2);
        a.finish_selection();
        assert_eq!(a.copy(), "資料");
        let mods = MouseModifiers::default();
        assert_eq!(a.local_right_click(x, TOP, mods), Action::Paste);
        a.mouse_enabled = true;
        a.tab_mut().term.feed(b"\x1b[?1000;1006h");
        shift_right_click(&mut a, 0, 3);
        assert_eq!(a.menu.as_ref().unwrap().items().len(), 1);
        assert_eq!(
            choose(&mut a, "リンク先をコピー"),
            Action::CopyText(URL.into())
        );
        assert!(a.menu.is_none());
        assert_eq!(a.copy(), "資料");
        assert!(keys.try_recv().is_err());
        assert!(a.mouse_down(x, TOP, MouseButton::Right, mods));
        assert!(a.mouse_up(x, TOP, MouseButton::Right));
        assert!(keys.try_recv().is_ok());
    }

    #[test]
    fn link_menu_resolves_wrapped_wide_cells_in_live_rows_and_scrollback() {
        let mut a = app();
        a.tab_mut().term = hayatty_vt::Terminal::new(12, 3, Default::default());
        a.tab_mut()
            .term
            .feed(format!("0123456789{WEB_LINK}").as_bytes());
        for history in [false, true] {
            if history {
                a.tab_mut().term.feed(b"\r\nx\r\ny\r\nz");
                a.scroll(false, 2);
                assert_eq!(a.tab().history.rows.len(), 2);
            }
            for (row, col) in [(0, 11), (1, 1)] {
                shift_right_click(&mut a, row, col);
                a.overlay_key(Home, false);
                assert_eq!(a.overlay_key(Activate, false), Action::CopyText(URL.into()));
            }
        }
    }

    #[test]
    fn link_menu_shares_command_actions_in_the_clicked_pane() {
        let mut a = app();
        crate::app::tests::grid(&mut a, 150, 40);
        assert!(a.pane_key('d', false));
        let right = a.pane_area();
        feed(&mut a, "show", WEB_LINK);
        assert!(a.focus_pane(a.left() + PAD, TOP));
        assert!(a.focus_pane(right.left + PAD, right.top));
        shift_right_click(&mut a, 1, 1);
        assert_eq!(
            choose(&mut a, "コマンドをコピー"),
            Action::Copy(Part::Command)
        );
        assert_eq!(a.copy_part(Part::Command), "$ show");
        shift_right_click(&mut a, 1, 1);
        assert_eq!(
            choose(&mut a, "リンク先をコピー"),
            Action::CopyText(URL.into())
        );
    }

    #[test]
    fn link_snapshot_outlives_its_command_but_does_not_enable_stale_actions() {
        let mut a = app();
        feed(&mut a, "show", WEB_LINK);
        shift_right_click(&mut a, 1, 1);
        feed(&mut a, "next", "more");
        let menu = a.menu.as_ref().unwrap();
        assert!(!menu.current(&a));
        assert!(!menu.item_current(&a, Item::Copy(Part::Command), false));
        assert_eq!(
            choose(&mut a, "リンク先をコピー"),
            Action::CopyText(URL.into())
        );
    }

    #[test]
    fn link_menu_keeps_the_original_address_after_scroll_reset_and_id_eviction() {
        use crate::shell::Output;

        for change in [
            b"\r".as_slice(),
            b"\x1bc",
            b"\r\n\r\n\r\n",
            b"\r\n\r\n\r\n\x1b[3J",
        ] {
            let mut a = app();
            a.tab_mut().term = hayatty_vt::Terminal::new(12, 3, Default::default());
            let tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(WEB_LINK.as_bytes());
            shift_right_click(&mut a, 0, 0);
            a.overlay_key(Home, false);
            let other = b"\x1b]8;;https://example.invalid/other\x07new\x1b]8;;\x07";
            tx.send(Output::from_bytes(&[change, other].concat()))
                .unwrap();
            a.handle_wake();
            assert_eq!(a.overlay_key(Activate, false), Action::CopyText(URL.into()));
            assert!(a.menu.is_none());
        }

        let mut a = app();
        a.tab_mut().term.feed(WEB_LINK.as_bytes());
        shift_right_click(&mut a, 0, 0);
        a.overlay_key(Home, false);
        let id = a.tab().term.style_of(a.tab().term.row_cells(0)[0]).link;
        for i in 0..4096 {
            a.tab_mut()
                .term
                .feed(format!("\x1b]8;;https://example.invalid/{i}\x07").as_bytes());
        }
        assert!(a.tab().term.hyperlink(id).is_none());
        assert_eq!(a.overlay_key(Activate, false), Action::CopyText(URL.into()));
        shift_right_click(&mut a, 0, 0);
        assert!(a.menu.is_none());
    }

    #[test]
    fn link_menu_does_not_copy_across_screen_changes() {
        let mut a = app();
        a.tab_mut().term.feed(WEB_LINK.as_bytes());
        shift_right_click(&mut a, 0, 0);
        a.overlay_key(Home, false);
        a.tab_mut().term.feed(b"\x1b[?1049h");
        assert_eq!(a.overlay_key(Activate, false), Action::None);
    }

    #[test]
    fn link_menu_closes_with_the_tab_and_ignores_hidden_or_unsupported_targets() {
        let mut a = app();
        a.tab_mut().term.feed(WEB_LINK.as_bytes());
        shift_right_click(&mut a, 0, 0);
        a.overlay_key(Home, false);
        a.select_tab(0);
        a.tab_mut().term.feed(WEB_LINK.as_bytes());
        assert!(a.menu.is_none());
        assert_eq!(a.overlay_key(Activate, false), Action::None);

        for text in [
            "https://example.invalid/plain",
            "\x1b]8;;file:///C:/example.txt\x07file",
            "\x1b]8;;javascript:alert(1)\x07script",
            "\x1b]8;;https://example.invalid/hidden\x07\x1b[8mhidden",
        ] {
            let mut a = app();
            a.tab_mut().term.feed(text.as_bytes());
            shift_right_click(&mut a, 0, 0);
            assert!(a.menu.is_none());
        }
    }

    #[test]
    fn keyboard_menu_prefers_the_pinned_output_and_keeps_repeats_out_of_the_shell() {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        let long = "日本語\r\n".repeat(25);
        feed(&mut a, "first", &long);
        feed(&mut a, "second", "short");
        assert_eq!(a.pinned_name(), Some("first"));
        a.open_output_menu();
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        a.write("ignored");
        a.paste("ignored");
        a.overlay_key(Scroll(1), false);
        let items = a.menu.as_ref().unwrap().items();
        assert_eq!(a.hover, Target::Menu(items.len() - 1));
        a.overlay_key(Tab { reverse: false }, false);
        assert_eq!(a.hover, Target::Menu(0));
        a.overlay_key(Scroll(-1), false);
        assert_eq!(a.overlay_key(Activate, true), Action::None);
        assert!(a.overlay_active(true, false));
        assert_eq!(a.overlay_key(Activate, false), Action::Copy(Part::Output));
        assert!(a.menu.is_none());
        assert!(a.overlay_active(true, true));
        assert_eq!(a.overlay_key(Activate, true), Action::None);
        assert!(!a.overlay_active(true, false));
        assert!(keys.try_recv().is_err());
        assert_eq!(a.copy_part(Part::Output), long.replace("\r\n", "\n"));

        a.open_output_menu();
        a.overlay_key(End, false);
        a.overlay_key(Tab { reverse: true }, false);
        a.overlay_key(Activate, false);
        assert!(a.filtering());
        assert_eq!(a.copy(), long.trim_end().replace("\r\n", "\n"));
        assert!(a.escape());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        a.open_output_menu();
        assert!(a.menu.is_none());
    }

    #[test]
    fn hit_testing_tracks_the_menu_after_resize_and_rejects_a_new_prompt() {
        let mut a = app();
        feed(&mut a, "first", "one");
        feed(&mut a, "second", "two");
        a.open_output_menu();
        a.overlay_key(Home, false);
        assert_eq!(a.overlay_key(Activate, false), Action::Copy(Part::Command));
        assert_eq!(a.copy_part(Part::Command), "$ second");
        a.context(950, TOP + 5);
        a.resize(520, 368);
        let menu = a.menu.as_ref().unwrap();
        let (x, y, w) = menu.bounds(&a);
        assert!(x > 0 && x + w < a.width && y > 0 && y + menu.height() < a.height);
        for i in 0..menu.items().len() {
            assert_eq!(a.hit(x + 5, y + HEADER + ROW * i as i32), Target::Menu(i));
        }
        let point = (x + 5, y + HEADER + ROW);
        assert_eq!(a.click(point.0, point.1), Action::Copy(Part::Output));
        assert_eq!(a.copy_part(Part::Output), "one");
        a.open_output_menu();
        a.overlay_key(End, false);
        feed(&mut a, "third", "three");
        assert!(!a.menu.as_ref().unwrap().current(&a));
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        assert!(a.mcp_panel.is_none() && a.menu.is_none());
    }
}
