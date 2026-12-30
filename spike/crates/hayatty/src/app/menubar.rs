//! AppKit と Win32 のメニューから、キーボードやマウスと共通の操作を呼び出す。
use super::{Action, App, Launch, PINNED_X, Part, panes::Axis, preferences};
#[cfg(windows)]
use super::{CONTROLS, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Menu {
    #[cfg(target_os = "macos")]
    Application,
    File,
    Edit,
    View,
    Window,
}

impl Menu {
    pub const ALL: &'static [Self] = &[
        #[cfg(target_os = "macos")]
        Self::Application,
        Self::File,
        Self::Edit,
        Self::View,
        Self::Window,
    ];

    pub fn label(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::Application => "Hayatty",
            Self::File => tr!("ファイル", "File"),
            Self::Edit => tr!("編集", "Edit"),
            Self::View => tr!("表示", "View"),
            Self::Window => tr!("ウィンドウ", "Window"),
        }
    }

    pub fn groups(self) -> &'static [&'static [Command]] {
        use Command::*;
        match self {
            #[cfg(target_os = "macos")]
            Self::Application => &[&[About], &[Settings]],
            Self::File => &[
                &[
                    #[cfg(target_os = "macos")]
                    NewWindow,
                    NewWorkspace,
                    NewTab,
                ],
                &[SplitRight, SplitDown],
                &[CloseTab, ClosePane, CloseWorkspace],
            ],
            Self::Edit => &[&[Copy, CopyOutput, Paste], &[Find]],
            Self::View => &[
                &[Larger, Smaller, ResetSize],
                &[Sidebar, ZoomPane, Equalize],
            ],
            Self::Window => &[
                &[PreviousTab, NextTab],
                #[cfg(windows)]
                &[RenameTab, RenameWorkspace],
                #[cfg(windows)]
                &[Minimize, Maximize, CloseWindow],
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    #[cfg(target_os = "macos")]
    About,
    #[cfg(target_os = "macos")]
    Settings,
    #[cfg(target_os = "macos")]
    NewWindow,
    NewWorkspace,
    NewTab,
    SplitRight,
    SplitDown,
    CloseTab,
    ClosePane,
    CloseWorkspace,
    Copy,
    CopyOutput,
    Paste,
    Find,
    Larger,
    Smaller,
    ResetSize,
    Sidebar,
    ZoomPane,
    Equalize,
    PreviousTab,
    NextTab,
    #[cfg(windows)]
    RenameTab,
    #[cfg(windows)]
    RenameWorkspace,
    #[cfg(windows)]
    Minimize,
    #[cfg(windows)]
    Maximize,
    #[cfg(windows)]
    CloseWindow,
}

impl Command {
    // 0 はキャンセル。ネイティブ API から受け取った値は定義済みの項目だけを扱う。
    pub fn id(self) -> usize {
        self as usize + 1
    }

    pub fn from_id(id: usize) -> Option<Self> {
        Menu::ALL
            .iter()
            .flat_map(|m| m.groups())
            .flat_map(|g| g.iter())
            .copied()
            .find(|c| c.id() == id)
    }

    pub fn label(self) -> &'static str {
        use Command::*;
        match self {
            #[cfg(target_os = "macos")]
            About => tr!("Hayatty について", "About Hayatty"),
            #[cfg(target_os = "macos")]
            Settings => tr!("設定…", "Settings…"),
            #[cfg(target_os = "macos")]
            NewWindow => tr!("新規ウィンドウ", "New Window"),
            NewWorkspace => tr!("新規ワークスペース", "New Workspace"),
            NewTab => tr!("新規タブ", "New Tab"),
            SplitRight => tr!("右に分割", "Split Right"),
            SplitDown => tr!("下に分割", "Split Down"),
            CloseTab => tr!("タブを閉じる", "Close Tab"),
            ClosePane => tr!("ペインを閉じる…", "Close Pane…"),
            CloseWorkspace => tr!("ワークスペースを閉じる", "Close Workspace"),
            Copy => tr!("コピー", "Copy"),
            CopyOutput => tr!("出力をコピー", "Copy Output"),
            Paste => tr!("貼り付け", "Paste"),
            Find => tr!("履歴を検索", "Find in History"),
            Larger => tr!("文字を大きくする", "Increase Font Size"),
            Smaller => tr!("文字を小さくする", "Decrease Font Size"),
            ResetSize => tr!("標準の文字サイズに戻す", "Reset Font Size"),
            Sidebar => tr!("サイドバーを表示／非表示", "Toggle Sidebar"),
            ZoomPane => tr!("ペインを拡大／復元", "Toggle Pane Zoom"),
            Equalize => tr!("ペインを均等に配置", "Equalize Panes"),
            PreviousTab => tr!("前のタブを表示", "Show Previous Tab"),
            NextTab => tr!("次のタブを表示", "Show Next Tab"),
            #[cfg(windows)]
            RenameTab => tr!("タブ名を変更…", "Rename Tab…"),
            #[cfg(windows)]
            RenameWorkspace => tr!("ワークスペース名を変更…", "Rename Workspace…"),
            #[cfg(windows)]
            Minimize => tr!("最小化", "Minimize"),
            #[cfg(windows)]
            Maximize => tr!("最大化", "Maximize"),
            #[cfg(windows)]
            CloseWindow => tr!("ウィンドウを閉じる", "Close Window"),
        }
    }
}

impl App {
    pub(crate) fn menu_enabled(&self, command: Command) -> bool {
        use Command::*;
        if !self.marked.is_empty() {
            return false;
        }
        match command {
            #[cfg(target_os = "macos")]
            About => true,
            #[cfg(target_os = "macos")]
            Settings => self.rename.is_none() && self.menu.is_none(),
            #[cfg(windows)]
            Minimize | Maximize | CloseWindow => true,
            _ if self.settings
                || self.editor.is_some()
                || self.font.menu.is_some()
                || self.rename.is_some()
                || self.menu.is_some()
                || self.grid_picker.is_some()
                || self.mcp_panel.is_some() =>
            {
                false
            }
            Copy if self.searching() => self.search_hit().is_some(),
            Copy if self.filtering() => self.block().is_some(),
            Paste if self.searching() || self.filtering() => true,
            Find if self.searching() => true,
            NewWorkspace | NewTab | CloseTab | CloseWorkspace | Sidebar => true,
            #[cfg(windows)]
            RenameTab | RenameWorkspace => true,
            CopyOutput => self.block().is_some(),
            PreviousTab | NextTab => {
                self.workspace().cycle_in_pane(false) != self.workspace().active
            }
            _ if !self.terminal_input_active() => false,
            Copy => self.text_range().is_some() || self.block().is_some(),
            Paste => !self.tab().shell.as_ref().is_some_and(super::Shell::is_log),
            Find => !self.tab().term.alternate_screen(),
            SplitRight => self.split_destination(Axis::Right).is_ok(),
            SplitDown => self.split_destination(Axis::Down).is_ok(),
            ClosePane | ZoomPane | Equalize => self.split_view(),
            Larger => i64::from(self.font.terminal_size) < *preferences::TERMINAL_RANGE.end(),
            Smaller => i64::from(self.font.terminal_size) > *preferences::TERMINAL_RANGE.start(),
            ResetSize => i64::from(self.font.terminal_size) != preferences::DEFAULT_TERMINAL_SIZE,
            #[cfg(target_os = "macos")]
            NewWindow => true,
        }
    }

    pub(crate) fn menu_action(&mut self, command: Command) -> Action {
        // メニューの追跡中にも端末の状態が変わり得る。
        if !self.menu_enabled(command) {
            return Action::None;
        }
        self.invoke_command(command)
    }

    pub(super) fn invoke_command(&mut self, command: Command) -> Action {
        use Command::*;
        match command {
            #[cfg(target_os = "macos")]
            About => return Action::About,
            #[cfg(target_os = "macos")]
            Settings => return Action::Settings,
            #[cfg(target_os = "macos")]
            NewWindow => self.new_window(),
            NewWorkspace => self.new_space(Launch::shell()),
            NewTab => self.add(),
            SplitRight | SplitDown => {
                self.pane_key('d', command == SplitDown);
            }
            CloseTab => return self.close(self.workspace().active),
            ClosePane => return self.close_pane(self.tab().id),
            CloseWorkspace => return self.close_workspace(self.current),
            Copy => return Action::CopyText(self.copy()),
            CopyOutput => return Action::Copy(Part::Output),
            Paste => return Action::Paste,
            Find => self.toggle_history_search(),
            Larger | Smaller | ResetSize => {
                let delta = match command {
                    Larger => 1,
                    Smaller => -1,
                    _ => preferences::DEFAULT_TERMINAL_SIZE as i32 - self.font.terminal_size,
                };
                self.set_terminal_size(Some(delta));
            }
            Sidebar => self.toggle(),
            ZoomPane | Equalize => {
                self.pane_key(if command == ZoomPane { 'z' } else { 'e' }, false);
            }
            PreviousTab | NextTab => self.cycle(command == PreviousTab),
            #[cfg(windows)]
            RenameTab => {
                self.begin_rename(Target::Tab(self.workspace().active));
            }
            #[cfg(windows)]
            RenameWorkspace => {
                self.begin_rename(Target::Workspace(self.current));
            }
            #[cfg(windows)]
            Minimize => return Action::Window(Target::Minimize),
            #[cfg(windows)]
            Maximize => return Action::Window(Target::Maximize),
            #[cfg(windows)]
            CloseWindow => return Action::Window(Target::Quit),
        }
        Action::None
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn new_window(&mut self) {
        let dir = self.tab().dir.clone();
        if preferences::read(preferences::Setting::SingleWindow) {
            let mut launch = Launch::shell();
            launch.dir = dir;
            self.new_space(launch);
        } else if let Err(err) = crate::platform::spawn_window(Some(dir)) {
            self.message = Some(err.to_string());
        }
    }

    pub(crate) fn title_content_x(&self) -> i32 {
        #[cfg(target_os = "macos")]
        {
            PINNED_X
        }
        #[cfg(windows)]
        {
            self.menu_buttons()
                .last()
                .map_or(PINNED_X, |b| b.x + b.width + 8)
        }
    }

    #[cfg(windows)]
    pub(crate) fn menu_buttons(&self) -> impl Iterator<Item = Button> {
        let em = self.font.size.max(14);
        // 全角幅で余白を確保し、右にタイトルまたは固定したコマンドの操作領域を残す。
        let widths = [4, 2, 2, 5].map(|chars| chars * em + 16);
        let mut x = PINNED_X - 8;
        let compact = x + widths.iter().sum::<i32>() + 8 + 12 * em + 60 > self.width - CONTROLS;
        Menu::ALL
            .iter()
            .zip(widths)
            .take(if compact { 1 } else { 4 })
            .map(move |(&menu, width)| {
                let width = if compact { 32 } else { width };
                let button = Button {
                    x,
                    width,
                    menu: (!compact).then_some(menu),
                };
                x += width;
                button
            })
    }
}

#[cfg(windows)]
pub(crate) struct Button {
    pub x: i32,
    pub width: i32,
    pub menu: Option<Menu>,
}

#[cfg(test)]
mod tests {
    use super::{
        Command::{self, *},
        Menu, preferences,
    };
    use crate::{
        app::{Action, Part, tests::app},
        language::Choice,
    };

    #[test]
    fn native_ids_and_labels_cover_each_menu_in_both_languages() {
        let mut ids = std::collections::HashSet::new();
        assert_eq!(Command::from_id(0), None);
        assert_eq!(Command::from_id(usize::MAX), None);
        for &menu in Menu::ALL {
            for &group in menu.groups() {
                assert!(!group.is_empty());
                for &command in group {
                    assert!(ids.insert(command.id()));
                    assert_eq!(Command::from_id(command.id()), Some(command));
                    Choice::Japanese.apply();
                    let ja = command.label();
                    Choice::English.apply();
                    assert_ne!(ja, command.label());
                }
            }
        }
        assert_eq!(Menu::File.label(), "File");
        Choice::Japanese.apply();
        assert_eq!(Menu::File.label(), "ファイル");
    }

    #[test]
    fn commands_recheck_focus_before_copying_pasting_or_closing() {
        let mut a = app();
        assert!(!a.menu_enabled(Copy));
        assert_eq!(a.menu_action(Paste), Action::Paste);
        a.tab_mut().term.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07result\r\n\x1b]133;D;0\x07",
        );
        assert!(a.menu_enabled(Copy));
        assert_eq!(a.menu_action(CopyOutput), Action::Copy(Part::Output));
        assert_eq!(a.menu_action(Copy), Action::CopyText(a.copy()));
        assert_eq!(a.menu_action(CloseWorkspace), a.close_workspace(a.current));
        a.menu_action(Find);
        assert!(a.searching());
        assert!(!a.menu_enabled(Copy));
        assert_eq!(a.menu_action(Paste), Action::Paste);
        a.menu_action(Find);
        assert!(!a.searching());
        a.marked.push('あ');
        assert_eq!(a.menu_action(Paste), Action::None);
        assert_eq!(a.menu_action(CloseTab), Action::None);
        a.marked.clear();
        a.open_settings();
        assert!(!a.menu_enabled(CloseWorkspace));
        assert!(!a.menu_enabled(Paste));
        assert!(!a.menu_enabled(SplitDown));
    }

    #[test]
    fn search_and_filter_keep_workspace_actions_available_until_a_dialog_opens() {
        let commands = [
            NewWorkspace,
            NewTab,
            CloseTab,
            CloseWorkspace,
            Sidebar,
            CopyOutput,
            PreviousTab,
            NextTab,
        ];
        for filter in [false, true] {
            let mut a = app();
            assert!(!a.menu_enabled(CopyOutput));
            a.tab_mut().term.feed(
                b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07result\r\n\x1b]133;D;0\x07",
            );
            if filter {
                a.toggle_filter();
                assert!(a.filtering());
            } else {
                a.menu_action(Find);
                assert!(a.searching());
            }
            for command in commands {
                assert!(a.menu_enabled(command), "{command:?}");
            }
            for command in [SplitRight, SplitDown, ClosePane, ZoomPane, Equalize] {
                assert!(!a.menu_enabled(command));
            }
            assert_eq!(a.menu_action(CopyOutput), Action::Copy(Part::Output));
            a.marked.push('あ');
            assert!(commands.iter().all(|&cmd| !a.menu_enabled(cmd)));
            a.marked.clear();
            a.open_settings();
            assert!(commands.iter().all(|&cmd| !a.menu_enabled(cmd)));
        }
        let mut a = app();
        assert!(a.begin_rename(crate::app::Target::Workspace(a.current)));
        assert!(commands.iter().all(|&cmd| !a.menu_enabled(cmd)));
    }

    #[test]
    fn view_commands_respect_limits_and_active_pane() {
        let mut a = app();
        assert!(!a.menu_enabled(ZoomPane));
        assert!(a.menu_enabled(SplitRight));
        a.font.terminal_size = *preferences::TERMINAL_RANGE.start() as i32;
        assert!(!a.menu_enabled(Smaller));
        a.font.terminal_size = *preferences::TERMINAL_RANGE.end() as i32;
        assert!(!a.menu_enabled(Larger));
        a.font.terminal_size = preferences::DEFAULT_TERMINAL_SIZE as i32;
        assert!(!a.menu_enabled(ResetSize));
        a.menu_action(PreviousTab);
        assert_eq!(a.workspace().active, 0);
        a.menu_action(NextTab);
        assert_eq!(a.workspace().active, 1);
        a.select(1);
        assert!(!a.menu_enabled(NextTab));
        assert!(matches!(a.menu_action(CloseTab), Action::ConfirmClose(_)));
        a.tab_mut().term.feed(b"\x1b[?1049h");
        assert!(!a.menu_enabled(Find));
    }
}
