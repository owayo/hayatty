use crate::shell::{Input, Launch, Output, Shell, Wake};
pub use crate::{blocks::Part, preferences::confirm_close};
use crate::{
    blocks::{self, Filter, MENU},
    changes::Tracker,
    palette::{self, Control, Editor},
    preferences::{FONT_ROWS, FontTarget, PAGES, Page, SETTINGS, Setting, read, save},
    theme::{Appearance, THEMES, Theme},
};
use hayatty_vt::CommandBlock;
use hayatty_vt::{HistoryConfig, Terminal, TextPos, ViewRows};
use std::path::PathBuf;

pub const SIDEBAR: i32 = 228;
pub const PAD: i32 = 18;
pub const BAR: i32 = 40;
pub const TOGGLE_X: i32 = if cfg!(windows) { 44 } else { 116 };
pub const CONTROLS: i32 = if cfg!(windows) { 138 } else { 0 };
pub const TOP: i32 = BAR + 54;
pub const BOTTOM: i32 = 31;
pub const LIST: i32 = BAR + 50;
pub const ITEM: i32 = 58;
pub const UI_FONT_Y: i32 = 99;
pub const TERMINAL_FONT_Y: i32 = UI_FONT_Y + 52;
pub const FONT_FIELDS: [(FontTarget, i32, i32); 3] = [
    (FontTarget::Ui, UI_FONT_Y, 250),
    (FontTarget::Japanese, TERMINAL_FONT_Y + 42, 376),
    (FontTarget::Latin, TERMINAL_FONT_Y + 84, 376),
];
pub const FONT_MENU_Y: i32 = 137;
pub const FONT_MENU_ROW: i32 = 26;
pub const THEME_Y: i32 = 99;
pub const THEME_STEP: i32 = 74;
pub const THEME_BUTTON: i32 = 68;
pub const PAGE_WIDTH: i32 = 460 / PAGES.len() as i32;

pub struct Tab {
    pub id: usize,
    pub custom_name: Option<String>,
    pub title: String,
    pub folder: String,
    pub dir: PathBuf,
    generation: u64,
    pub selected: Option<TextPos>,
    pub filter: Option<Filter>,
    pub term: Terminal,
    pub shell: Option<Shell>,
    pub status: Option<String>,
    pub unread: bool,
    pub history: ViewRows,
    pub offset: usize,
}

impl Tab {
    pub fn display_name(&self) -> String {
        self.custom_name.clone().unwrap_or_else(|| {
            if self.id == 1 {
                self.title.clone()
            } else {
                format!("{} {}", self.title, self.id)
            }
        })
    }
    pub fn send(&self, input: Input) {
        if let Some(shell) = &self.shell {
            let _ = shell.input.send(input);
        }
    }

    fn update(&mut self, active: bool) -> bool {
        let mut changed = false;
        let mut streaming = false;
        for _ in 0..32 {
            let Some(event) = self.shell.as_ref().and_then(|s| s.output.try_recv().ok()) else {
                break;
            };
            match event {
                Output::Data(bytes) => {
                    streaming |= self.term.commands().back().is_some_and(|b| b.end.is_none());
                    self.term.feed(&bytes);
                    let (cwd, generation) = self.term.shell_directory();
                    if self.generation != generation {
                        self.generation = generation;
                        changed = true;
                        let path = std::path::Path::new(cwd);
                        if path.is_absolute() {
                            self.dir = path.into();
                            self.folder = path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                                .into_owned();
                        }
                    }
                    if self.term.has_replies() {
                        let reply = self.term.take_replies();
                        self.send(Input::Write(reply));
                    }
                    if !active {
                        self.unread = true;
                    }
                }
                Output::End(status) => {
                    self.status = Some(status);
                    self.shell = None;
                }
            }
        }
        if streaming
            && let Some(f) = &mut self.filter
            && let Some(b) = self
                .term
                .commands()
                .iter()
                .find(|b| b.prompt == f.block)
                .cloned()
        {
            let cols = self.term.cols();
            f.refresh(&mut self.term, &b, cols);
        }
        changed
    }

    fn scroll(&mut self, delta: i32) {
        if self.term.alternate_screen() {
            return;
        }
        self.offset = self.offset.saturating_add_signed(delta as isize);
        self.history.clear();
        if self.offset == 0 {
            return;
        }
        let width = self.term.cols() as u16;
        let rows = self.term.rows();
        let hist = self.term.history_mut();
        let start = hist.seek_back(hist.end_pos(), width, self.offset);
        hist.rows_forward(start, width, self.offset.min(rows), &mut self.history);
        if self.history.rows.len() < rows {
            self.offset = self.history.rows.len();
        }
    }

    fn pos(&self, (row, col): (usize, usize)) -> TextPos {
        if let Some(hist) = self.history.rows.get(row) {
            TextPos {
                line: hist.line,
                cell: hist.cell_start + col.min(hist.cells as usize) as u32,
            }
        } else {
            self.term.text_pos_of(row - self.history.rows.len(), col)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    NewWorkspace,
    Workspace(usize),
    CloseWorkspace(usize),
    Toggle,
    Add,
    Tab(usize),
    Close(usize),
    Screen,
    #[cfg(windows)]
    Minimize,
    #[cfg(windows)]
    Maximize,
    #[cfg(windows)]
    Quit,
    Caption,
    Page(Page),
    Preference(usize),
    Theme(usize),
    CustomTheme,
    Palette(Control),
    Emoji(crate::emoji::Item),
    Fonts(FontTarget),
    CloseFonts,
    ResetTerminalFonts,
    Family(usize),
    FontSize(i32),
    TerminalFontSize(i32),
    Menu(usize),
    Copy(Part),
    Filter,
    Case,
    Exclude,
    More(usize),
    None,
    Settings,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Copy(Part),
    #[cfg(windows)]
    Associate(usize, bool),
    #[cfg(windows)]
    Window(Target),
    None,
    CloseWorkspace(usize),
    Settings,
}
type Point = (usize, usize);

pub struct Workspace {
    pub id: usize,
    pub custom_name: Option<String>,
    pub emoji: String,
    next_tab: usize,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub first: usize,
}
impl Workspace {
    pub fn name(&self) -> String {
        self.custom_name
            .clone()
            .unwrap_or_else(|| format!("ワークスペース {}", self.id))
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
}

pub struct App {
    pub transient: bool,
    pub changes: Tracker,
    pub show_git: bool,
    pub case_sensitive: bool,
    copy_prompt: bool,
    copy_on_select: bool,
    selecting: bool,
    #[cfg(windows)]
    pub maximized: bool,
    pub settings: bool,
    pub page: Page,
    pub rename: Option<crate::rename::Editor>,
    pub appearance: Appearance,
    pub editor: Option<Editor>,
    pub font: crate::preferences::Fonts,
    pub menu: Option<(i32, i32)>,
    pub options: Vec<bool>,
    pub message: Option<String>,
    pub width: i32,
    pub height: i32,
    pub spaces: Vec<Workspace>,
    pub current: usize,
    pub first: usize,
    pub sidebar: bool,
    pub hover: Target,
    pub focused: bool,
    pub selection: Option<(Point, Point)>,
    pub marked: String,
    next_id: usize,
    wake: Wake,
}
impl App {
    pub fn new(width: i32, height: i32, wake: Wake, launch: Launch) -> Self {
        let mut app = Self::empty(width, height, wake);
        #[cfg(windows)]
        {
            app.transient = launch.is_batch();
        }
        if !cfg!(test) && crate::session::restore(&mut app) {
            if launch.explicit {
                app.reopen(launch);
            }
            return app;
        }
        app.new_space(launch);
        app
    }
    pub(crate) fn empty(width: i32, height: i32, wake: Wake) -> Self {
        Self {
            transient: false,
            changes: Tracker::new(wake.clone()),
            show_git: read(Setting::Git),
            case_sensitive: read(Setting::Case),
            copy_prompt: read(Setting::CopyPrompt),
            copy_on_select: read(Setting::CopyOnSelect),
            selecting: false,
            #[cfg(windows)]
            maximized: false,
            settings: false,
            page: Page::General,
            rename: None,
            appearance: crate::preferences::load_theme(),
            editor: None,
            font: crate::preferences::Fonts::load(),
            menu: None,
            options: vec![],
            message: None,
            width,
            height,
            spaces: vec![],
            current: 0,
            first: 0,
            sidebar: read(Setting::Sidebar),
            hover: Target::None,
            focused: true,
            selection: None,
            marked: String::new(),
            next_id: 1,
            wake,
        }
    }
    pub fn left(&self) -> i32 {
        if self.sidebar { SIDEBAR } else { 0 }
    }
    pub fn visible(&self) -> usize {
        ((self.height - LIST - 54) / ITEM).max(1) as usize
    }
    pub fn size(&self) -> (usize, usize) {
        (
            ((self.width - self.left() - 2 * PAD) / self.font.cell_width()).clamp(8, 1000) as usize,
            ((self.height - TOP - BOTTOM) / self.font.line_height()).clamp(2, 500) as usize,
        )
    }
    pub fn workspace(&self) -> &Workspace {
        &self.spaces[self.current]
    }
    pub fn tab(&self) -> &Tab {
        self.workspace().tab()
    }
    fn tab_mut(&mut self) -> &mut Tab {
        let ws = &mut self.spaces[self.current];
        &mut ws.tabs[ws.active]
    }
    pub fn cursor(&self) -> (i32, i32) {
        if self.font.menu.is_some() {
            let (x, y) = self.settings_origin();
            return (x + 110, y + UI_FONT_Y);
        }
        if let Some(edit) = &self.rename {
            if edit.picker.is_some() {
                let (x, y) = crate::emoji::Picker::origin(self.width, self.height);
                return (x + 33, y + 16);
            }
            let (x, y) = edit.origin(self.width, self.height);
            return edit.input_origin(x, y);
        }
        if let Some(f) = &self.tab().filter {
            return (
                self.left()
                    + 26
                    + (f.query
                        .chars()
                        .map(|c| hayatty_vt::width::char_width(c) as i32)
                        .sum::<i32>()
                        * self.font.cell_width())
                    .min(self.width - self.left() - 190),
                TOP + 32,
            );
        }
        let (r, c) = self.tab().term.cursor();
        (
            self.left() + PAD + c as i32 * self.font.cell_width(),
            TOP + r as i32 * self.font.line_height(),
        )
    }
    pub fn tab_width(&self) -> i32 {
        ((self.width - self.left() - 50) / self.workspace().tabs.len().max(1) as i32)
            .clamp(125, 190)
    }
    pub fn capacity(&self) -> usize {
        ((self.width - self.left() - 50) / self.tab_width()).max(1) as usize
    }
    pub fn new_space(&mut self, launch: Launch) {
        self.spaces.push(Workspace {
            id: self.next_id,
            custom_name: None,
            emoji: String::new(),
            next_tab: 1,
            tabs: vec![],
            active: 0,
            first: 0,
        });
        self.next_id += 1;
        self.current = self.spaces.len() - 1;
        self.open(launch);
    }
    fn matching_space(&self, dir: &std::path::Path) -> Option<usize> {
        #[cfg(target_os = "macos")]
        let requested = dir.metadata().ok();
        let matches = |i: &usize| {
            let first = &self.spaces[*i].tabs[0].dir;
            #[cfg(target_os = "macos")]
            if first != dir
                && let Some(requested) = &requested
            {
                use std::os::unix::fs::MetadataExt;
                return first.metadata().is_ok_and(|first| {
                    first.dev() == requested.dev() && first.ino() == requested.ino()
                });
            }
            #[cfg(windows)]
            if let (Some(a), Some(b)) = (first.to_str(), dir.to_str()) {
                return a.eq_ignore_ascii_case(b);
            }
            first == dir
        };
        std::iter::once(self.current)
            .chain(0..self.spaces.len())
            .find(matches)
    }
    pub fn reopen(&mut self, launch: Launch) {
        self.update();
        if self.settings {
            self.open_settings();
        }
        if read(Setting::SingleWindow)
            && read(Setting::MatchFolder)
            && let Some(i) = self.matching_space(&launch.dir)
        {
            self.current = i;
            self.open(launch);
        } else {
            self.new_space(launch);
        }
    }
    pub(crate) fn open(&mut self, launch: Launch) {
        let (cols, rows) = self.size();
        let folder = launch
            .dir
            .file_name()
            .unwrap_or(launch.dir.as_os_str())
            .to_string_lossy()
            .into_owned();
        let title = launch.name.clone();
        let dir = launch.dir.clone();
        let shell = Shell::open(launch, cols as u16, rows as u16, self.wake.clone());
        let ws = &mut self.spaces[self.current];
        // A script holding a closed tab's ID must never target its replacement.
        let id = ws.next_tab;
        ws.next_tab += 1;
        ws.tabs.push(Tab {
            id,
            custom_name: None,
            title,
            folder,
            dir,
            generation: 0,
            selected: None,
            filter: None,
            shell: Some(shell),
            term: Terminal::new(cols, rows, HistoryConfig::default()),
            status: None,
            unread: false,
            history: ViewRows::new(),
            offset: 0,
        });
        ws.active = ws.tabs.len() - 1;
        self.select(self.current);
    }
    pub fn add(&mut self) {
        self.open(Launch::shell());
    }
    pub fn select(&mut self, i: usize) {
        if i >= self.spaces.len() {
            return;
        }
        self.current = i;
        self.reveal_workspace();
        self.select_tab(self.workspace().active);
    }
    fn reveal_workspace(&mut self) {
        let i = self.current;
        self.first = self
            .first
            .min(i)
            .max((i + 1).saturating_sub(self.visible()))
            .min(self.spaces.len().saturating_sub(self.visible()));
    }
    pub fn select_tab(&mut self, i: usize) {
        let ws = &mut self.spaces[self.current];
        if i >= ws.tabs.len() {
            return;
        }
        ws.active = i;
        ws.tabs[i].unread = false;
        self.reveal_tab();
        self.selection = None;
        self.hover = Target::None;
        self.marked.clear();
        self.menu = None;
        self.refresh_git(true);
    }
    fn reveal_tab(&mut self) {
        let capacity = self.capacity();
        let ws = &mut self.spaces[self.current];
        let i = ws.active;
        ws.first = ws
            .first
            .min(i)
            .max((i + 1).saturating_sub(capacity))
            .min(ws.tabs.len().saturating_sub(capacity));
    }
    pub fn cycle(&mut self, reverse: bool) {
        let n = self.workspace().tabs.len();
        self.select_tab((self.workspace().active + if reverse { n - 1 } else { 1 }) % n);
    }
    pub fn cycle_space(&mut self, reverse: bool) {
        let n = self.spaces.len();
        self.select((self.current + if reverse { n - 1 } else { 1 }) % n);
    }
    pub fn close(&mut self, i: usize) -> Action {
        let ws = &mut self.spaces[self.current];
        if ws.tabs.len() == 1 {
            return Action::CloseWorkspace(self.current);
        }
        ws.tabs.remove(i);
        if ws.active > i {
            ws.active -= 1;
        }
        let next = ws.active.min(ws.tabs.len() - 1);
        self.select_tab(next);
        Action::None
    }
    pub fn question(&self, i: usize) -> String {
        let ws = &self.spaces[i];
        format!(
            "「{}」を閉じますか？\nこのワークスペースのタブ {} 個と実行中のプロセスを終了します。",
            ws.name(),
            ws.tabs.len()
        )
    }
    pub fn remove_space(&mut self, i: usize) -> bool {
        if self.spaces.len() == 1 {
            return true;
        }
        self.spaces.remove(i);
        if self.current > i {
            self.current -= 1;
        }
        self.select(self.current.min(self.spaces.len() - 1));
        false
    }
    pub fn resize(&mut self, w: i32, h: i32) {
        if w < 1 || h < 1 {
            return;
        }
        self.width = w;
        self.height = h;
        let (cols, rows) = self.size();
        for tab in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            if (cols, rows) != (tab.term.cols(), tab.term.rows()) {
                tab.term.resize(cols, rows);
                tab.send(Input::Resize(cols as u16, rows as u16));
                tab.scroll(0);
                if let Some(f) = &mut tab.filter {
                    f.apply(cols);
                }
            }
        }
        // Resizing only changes which tabs fit. It must not re-select the
        // current tab, cancel composition or start a Git refresh on every pixel.
        self.selection = None;
        self.reveal_workspace();
        self.reveal_tab();
    }
    pub fn toggle(&mut self) {
        self.sidebar = !self.sidebar;
        self.resize(self.width, self.height);
    }
    pub fn update(&mut self) {
        let mut refresh = false;
        for (i, ws) in self.spaces.iter_mut().enumerate() {
            for (j, t) in ws.tabs.iter_mut().enumerate() {
                let active = i == self.current && j == ws.active;
                refresh |= t.update(active) && active;
            }
        }
        self.refresh_git(refresh);
    }
    pub fn write(&mut self, data: impl AsRef<[u8]>) {
        if let Some(menu) = &mut self.font.menu {
            self.hover = Target::None;
            if let Ok(s) = std::str::from_utf8(data.as_ref()) {
                menu.input(s);
            }
            return;
        }
        if let Some(editor) = &mut self.rename {
            if let Ok(s) = std::str::from_utf8(data.as_ref()) {
                editor.input(s);
            }
            return;
        }
        if let Some(editor) = &mut self.editor {
            if let Ok(text) = std::str::from_utf8(data.as_ref()) {
                editor.input(text);
            }
            return;
        }
        if self.settings || self.menu.is_some() {
            return;
        }
        let cols = self.size().0;
        if let Some(f) = &mut self.tab_mut().filter {
            let bytes = data.as_ref();
            if bytes == b"\x08" || bytes == b"\x7f" {
                f.query.pop();
            } else if !bytes.starts_with(&[27])
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                f.query.extend(
                    text.chars()
                        .filter(|c| !c.is_control())
                        .take(512usize.saturating_sub(f.query.chars().count())),
                );
            }
            f.apply(cols);
            return;
        }
        self.tab_mut().selected = None;
        let tab = self.tab_mut();
        tab.offset = 0;
        tab.history.clear();
        tab.send(Input::Write(data.as_ref().to_vec()));
        self.selection = None;
    }
    pub fn paste(&mut self, text: &str) {
        if self.font.menu.is_some() {
            self.write(text);
            return;
        }
        if let Some(editor) = &mut self.rename {
            editor.input(text);
            return;
        }
        if let Some(editor) = &mut self.editor {
            if crate::theme::parse_rgb(text).is_some() {
                editor.input(text);
            }
            return;
        }
        let text = text
            .replace("\r\n", "\r")
            .replace('\n', "\r")
            .replace(['\x1b', '\0'], "");
        if !self.filtering() && self.tab().term.modes().bracketed_paste {
            self.write(format!("\x1b[200~{text}\x1b[201~"));
        } else {
            self.write(text);
        }
    }
    pub fn arrow(&mut self, code: char) {
        let prefix = if self.tab().term.modes().app_cursor_keys {
            'O'
        } else {
            '['
        };
        self.write(format!("\x1b{prefix}{code}"));
    }
    pub fn scroll(&mut self, sidebar: bool, lines: i32) {
        if let Some(edit) = &mut self.rename {
            if let Some(p) = &mut edit.picker {
                p.scroll(lines);
                self.hover = Target::None;
            }
            return;
        }
        if let Some(menu) = &mut self.font.menu {
            menu.first = menu
                .first
                .saturating_add_signed(-(lines as isize))
                .min(menu.results.len().saturating_sub(FONT_ROWS));
            menu.active = menu.active.clamp(menu.first, menu.first + FONT_ROWS - 1);
            self.hover = Target::None;
            return;
        }
        if self.settings || self.menu.is_some() {
            return;
        }
        let visible = self.filter_rows();
        if sidebar && self.sidebar {
            self.first = self
                .first
                .saturating_add_signed(-lines.signum() as isize)
                .min(self.spaces.len().saturating_sub(self.visible()));
        } else {
            self.selection = None;
            if let Some(f) = &mut self.tab_mut().filter {
                f.offset = f
                    .offset
                    .saturating_add_signed(-(lines as isize))
                    .min(f.rows.len().saturating_sub(visible));
            } else {
                self.tab_mut().scroll(lines);
            }
        }
    }
    // Text and hit testing share the same button bounds, from right to left.
    pub fn status_actions(&self) -> impl Iterator<Item = (i32, &'static str, Target)> {
        let em = self.font.size;
        let compact = self.width - self.left()
            < 18 * em + 64 + if self.changes.value.is_some() { 210 } else { 0 };
        let buttons: &[_] = if self.filtering() {
            &[("結果をコピー", Target::Copy(Part::Output))]
        } else if self.block().is_none() {
            &[]
        } else if compact {
            &[
                ("絞込", Target::Filter),
                ("出力", Target::Copy(Part::Output)),
                ("コマンド", Target::Copy(Part::Command)),
            ]
        } else {
            &[
                ("フィルタ", Target::Filter),
                ("出力をコピー", Target::Copy(Part::Output)),
                ("コマンドをコピー", Target::Copy(Part::Command)),
            ]
        };
        let mut x = self.width - 6;
        buttons.iter().map(move |&(text, target)| {
            x -= text.chars().count() as i32 * em + 18;
            (x, text, target)
        })
    }
    pub fn hit(&self, x: i32, y: i32) -> Target {
        if let Some(edit) = &self.rename {
            return edit
                .picker
                .as_ref()
                .and_then(|p| p.hit(self.width, self.height, x, y))
                .map_or(Target::None, Target::Emoji);
        }
        #[cfg(windows)]
        if y < BAR && x >= self.width - CONTROLS {
            return match (self.width - 1 - x) / 46 {
                0 => Target::Quit,
                1 => Target::Maximize,
                _ => Target::Minimize,
            };
        }
        if self.settings {
            let (sx, sy) = self.settings_origin();
            let dx = x - sx;
            if self.editor.is_some() {
                return palette::hit(dx, y - sy).map_or(Target::None, Target::Palette);
            }
            if (sy + 49..sy + 89).contains(&y)
                && (21..21 + PAGE_WIDTH * PAGES.len() as i32).contains(&dx)
            {
                return Target::Page(PAGES[((dx - 21) / PAGE_WIDTH) as usize].0);
            }
            if let Some(menu) = &self.font.menu {
                let row = y - sy - FONT_MENU_Y;
                if (22..477).contains(&dx) && (0..FONT_MENU_ROW * FONT_ROWS as i32).contains(&row) {
                    return menu
                        .results
                        .get(menu.first + (row / FONT_MENU_ROW) as usize)
                        .copied()
                        .map_or(Target::None, Target::Family);
                }
                if (100..440).contains(&dx) && (UI_FONT_Y..FONT_MENU_Y).contains(&(y - sy)) {
                    return Target::None;
                }
                return Target::CloseFonts;
            }
            if self.page == Page::Fonts {
                for (target, top, width) in FONT_FIELDS {
                    if (top..top + 36).contains(&(y - sy)) && (100..100 + width).contains(&dx) {
                        return Target::Fonts(target);
                    }
                }
            }
            if self.page == Page::Fonts && (UI_FONT_Y..UI_FONT_Y + 36).contains(&(y - sy)) {
                return match dx {
                    360..=395 => Target::FontSize(-1),
                    440..=475 => Target::FontSize(1),
                    _ => Target::None,
                };
            }
            if self.page == Page::Fonts
                && (TERMINAL_FONT_Y..TERMINAL_FONT_Y + 36).contains(&(y - sy))
            {
                return match dx {
                    222..=349 => Target::ResetTerminalFonts,
                    360..=395 => Target::TerminalFontSize(-1),
                    440..=475 => Target::TerminalFontSize(1),
                    _ => Target::None,
                };
            }
            if self.page == Page::Appearance
                && (sy + THEME_Y..sy + THEME_Y + 36).contains(&y)
                && dx >= 100
            {
                if (396..480).contains(&dx) {
                    return Target::CustomTheme;
                }
                let slot = dx - 100;
                let i = (slot / THEME_STEP) as usize;
                if i < THEMES.len() && slot % THEME_STEP < THEME_BUTTON {
                    return Target::Theme(i);
                }
            }
            let dy = y - sy - self.options_y();
            if (0..502).contains(&dx)
                && dy >= 0
                && let Some((i, _)) = self
                    .page_settings()
                    .nth((dy / self.preference_height()) as usize)
            {
                return Target::Preference(i);
            }
            return if (x >= sx + 450 && y < sy + 53)
                || x < sx
                || x >= sx + 502
                || y < sy
                || y >= sy + self.settings_height()
            {
                Target::Settings
            } else {
                Target::None
            };
        }
        if let Some((mx, my)) = self.menu {
            return if (mx..mx + 228).contains(&x)
                && (my + 5..my + 5 + MENU.len() as i32 * 32).contains(&y)
            {
                Target::Menu(((y - my - 5) / 32) as usize)
            } else {
                Target::None
            };
        }
        if y < BAR {
            if (TOGGLE_X..TOGGLE_X + 36).contains(&x) {
                return Target::Toggle;
            }
            if (TOGGLE_X + 40..TOGGLE_X + 118).contains(&x) {
                return Target::Settings;
            }
            return Target::Caption;
        }
        if x >= self.left() {
            if y >= BAR + 42 {
                let right = self.width - x;
                if y >= self.height - BOTTOM {
                    return self
                        .status_actions()
                        .find(|(start, _, _)| x >= *start)
                        .map_or(Target::None, |(_, _, target)| target);
                }
                if self.filtering() {
                    if y < TOP + 28 && right < 52 {
                        return Target::Filter;
                    }
                    if (TOP + 29..TOP + 61).contains(&y) {
                        return match right {
                            0..=74 => Target::Exclude,
                            75..=122 => Target::Case,
                            _ => Target::None,
                        };
                    }
                    return Target::None;
                }
                if right < PAD
                    && y >= TOP
                    && let row = self.point(x, y).0
                    && self.block_at(row).is_some()
                {
                    return Target::More(row);
                }
                return Target::Screen;
            }
            let offset = x - self.left() - 4;
            if offset < 0 {
                return Target::None;
            }
            let n = offset / self.tab_width();
            let ws = self.workspace();
            let count = self.capacity().min(ws.tabs.len());
            if (n as usize) < count {
                let i = ws.first + n as usize;
                return if offset % self.tab_width() >= self.tab_width() - 32 {
                    Target::Close(i)
                } else {
                    Target::Tab(i)
                };
            }
            if offset - self.tab_width() * (count as i32) < 40 {
                return Target::Add;
            }
            return Target::None;
        }
        if y >= self.height - 53 {
            return Target::NewWorkspace;
        }

        if y >= LIST {
            let i = self.first + ((y - LIST) / ITEM) as usize;
            if i < self.spaces.len() && i < self.first + self.visible() {
                if x > SIDEBAR - 40 {
                    return Target::CloseWorkspace(i);
                }
                return Target::Workspace(i);
            }
        }
        Target::None
    }
    fn point(&self, x: i32, y: i32) -> Point {
        let (cols, rows) = self.size();
        (
            ((y - TOP) / self.font.line_height()).clamp(0, rows as i32 - 1) as usize,
            ((x - self.left() - PAD + self.font.cell_width() / 2) / self.font.cell_width())
                .clamp(0, cols as i32) as usize,
        )
    }
    pub fn click(&mut self, x: i32, y: i32) -> Action {
        self.selecting = false;
        if self.rename.is_some() {
            self.rename_click(x, y);
            return Action::None;
        }
        let target = self.hit(x, y);
        if let Some(editor) = &mut self.editor {
            editor.drag = None;
        }
        if self.menu.take().is_some() {
            if let Target::Menu(i) = target {
                if let Some(part) = MENU[i].1 {
                    return Action::Copy(part);
                }
                self.toggle_filter();
            } else {
                self.tab_mut().selected = None;
            }
            return Action::None;
        }
        match target {
            #[cfg(windows)]
            Target::Minimize | Target::Maximize | Target::Quit => return Action::Window(target),
            Target::Filter => self.toggle_filter(),
            Target::Copy(part) => return Action::Copy(part),
            Target::Case | Target::Exclude => self.filter_change(target),
            Target::More(_) => self.context(x, y),
            Target::Page(page) => {
                self.font.menu = None;
                self.marked.clear();
                self.page = page;
                self.message = None;
            }
            Target::Preference(i) => return self.setting(i),
            Target::Theme(i) => self.apply_theme(THEMES[i]),
            Target::CustomTheme => {
                self.message = None;
                self.editor = Some(Editor::new(
                    self.appearance.custom.unwrap_or(self.appearance.selected),
                ));
            }
            Target::Palette(control) => self.edit_color(control, x - self.settings_origin().0),
            Target::Fonts(target) => self.font.open(target),
            Target::CloseFonts => {
                self.marked.clear();
                self.font.menu = None;
            }
            Target::Family(i) => self.select_font(i),
            Target::FontSize(delta) => {
                self.message = self.font.change_ui_size(delta).err().map(|e| e.to_string())
            }
            Target::TerminalFontSize(_) | Target::ResetTerminalFonts => {
                let previous = self.font.cell_width();
                let result = if let Target::TerminalFontSize(delta) = target {
                    self.font.change_terminal_size(delta)
                } else {
                    self.font.reset_terminal()
                };
                self.message = result.err().map(|e| e.to_string());
                if previous != self.font.cell_width() {
                    self.resize(self.width, self.height);
                }
            }
            Target::Menu(_) | Target::Caption | Target::Emoji(_) => {}
            Target::Add => self.add(),
            Target::Tab(i) => self.select_tab(i),
            Target::Workspace(i) => self.select(i),
            Target::NewWorkspace => self.new_space(Launch::shell()),
            Target::CloseWorkspace(i) => return Action::CloseWorkspace(i),
            Target::Toggle => self.toggle(),
            Target::Close(i) => return self.close(i),
            Target::Screen => {
                let p = self.point(x, y);
                let block = self.block_at(p.0).map(|b| b.prompt);
                self.tab_mut().selected = block;
                self.selection = Some((p, p));
                self.selecting = true;
            }
            Target::Settings => return Action::Settings,
            Target::None => {}
        }
        Action::None
    }
    pub fn drag(&mut self, x: i32, y: i32) {
        let (sx, sy) = self.settings_origin();
        if let Some(editor) = &mut self.editor {
            editor.drag_to(x - sx, y - sy);
            return;
        }
        if self.selecting
            && let Some((a, _)) = self.selection
        {
            self.selection = Some((a, self.point(x, y)));
        }
    }
    // ドラッグの終了時に一度だけコピーする。選択なしで通常のコピーを
    // 呼ぶと、直近のコマンドと出力がクリップボードに入ってしまう。
    pub fn finish_selection(&mut self) -> bool {
        std::mem::take(&mut self.selecting)
            && self.copy_on_select
            && self.selection.is_some_and(|(start, end)| start != end)
            && self.rename.is_none()
            && !self.settings
            && !self.filtering()
    }
    #[cfg(windows)]
    pub fn cancel_drag(&mut self) {
        self.selecting = false;
    }
    pub fn range(&self) -> Option<(Point, Point)> {
        self.selection.map(|(a, b)| (a.min(b), a.max(b)))
    }
    pub fn copy(&mut self) -> String {
        if let Some(editor) = &self.rename {
            return editor.text().to_owned();
        }
        if let Some(editor) = &self.editor {
            return format!("#{}", editor.code);
        }
        if self.settings {
            return String::new();
        }
        if self.filtering() {
            return self.copy_part(Part::Output);
        }
        let Some((a, b)) = self.range().filter(|(a, b)| a != b) else {
            return self.copy_part(Part::Both);
        };
        let tab = self.tab_mut();
        tab.term.extract_text(tab.pos(a), tab.pos(b))
    }

    fn refresh_git(&mut self, force: bool) {
        let dir = &self.spaces[self.current].tab().dir;
        self.changes.switch(dir, self.show_git, force);
    }
    fn select_font(&mut self, i: usize) {
        self.marked.clear();
        let previous = self.font.cell_width();
        self.message = self.font.choose(i).err().map(|e| e.to_string());
        if previous != self.font.cell_width() {
            self.resize(self.width, self.height);
        }
    }
    pub fn step_font(&mut self, delta: isize) {
        if let Some(menu) = &mut self.font.menu {
            self.hover = Target::None;
            menu.step(delta);
        }
    }
    pub fn confirm_font(&mut self) {
        if let Some(menu) = &self.font.menu
            && let Some(&i) = menu.results.get(menu.active)
        {
            self.select_font(i);
        }
    }
    pub fn open_settings(&mut self) {
        self.settings = !self.settings;
        self.editor = None;
        if self.font.menu.take().is_some() {
            self.marked.clear();
        }
        self.menu = None;
        self.message = None;
        self.selection = None;
        self.options = SETTINGS.iter().map(|(key, _)| read(*key)).collect();
    }
    pub fn colors(&self) -> &Theme {
        self.editor
            .as_ref()
            .map_or(&self.appearance.selected, |editor| &editor.preview)
    }
    fn apply_theme(&mut self, theme: Theme) {
        let next = Appearance {
            selected: theme,
            custom: if theme.id == "custom" {
                Some(theme)
            } else {
                self.appearance.custom
            },
        };
        match crate::preferences::save_theme(next) {
            Ok(()) => {
                self.appearance = next;
                self.editor = None;
                self.message = None;
            }
            Err(_) => self.message = Some("テーマの保存に失敗".into()),
        }
    }
    pub fn next_color_field(&mut self, reverse: bool) {
        if let Some(editor) = self.editor.as_ref() {
            let next = (editor.field + if reverse { 2 } else { 1 }) % 3;
            self.edit_color(Control::Field(next), 0);
        }
    }
    pub fn edit_color(&mut self, control: Control, x: i32) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        self.message = None;
        match control {
            Control::Apply => {
                if crate::theme::parse_rgb(&editor.code).is_some() {
                    let theme = editor.preview;
                    self.apply_theme(theme);
                }
            }
            Control::Cancel => self.editor = None,
            Control::Reset => {
                let selected = self.appearance.selected;
                *editor = Editor::new(if selected.id == "custom" {
                    THEMES[0]
                } else {
                    selected
                });
            }
            _ => editor.press(control, x),
        }
    }
    pub fn settings_origin(&self) -> (i32, i32) {
        (
            (self.width - 502) / 2,
            (self.height - self.settings_height()) / 2,
        )
    }
    pub fn settings_height(&self) -> i32 {
        if self.editor.is_some() {
            return palette::HEIGHT;
        }
        350
    }
    pub fn page_settings(&self) -> impl Iterator<Item = (usize, &'static str)> {
        SETTINGS
            .iter()
            .enumerate()
            .filter_map(|(i, (key, label))| (key.page() == self.page).then_some((i, *label)))
    }
    pub fn options_y(&self) -> i32 {
        if self.page == Page::Appearance {
            THEME_Y + 42
        } else {
            99
        }
    }
    pub fn preference_height(&self) -> i32 {
        45
    }
    fn setting(&mut self, i: usize) -> Action {
        let key = SETTINGS[i].0;
        let on = !self.options[i];
        #[cfg(windows)]
        if key == Setting::Batch {
            return Action::Associate(i, on);
        }
        if let Err(e) = save(key, on) {
            self.message = Some(e.to_string());
            return Action::None;
        }
        self.options[i] = on;
        self.message = None;
        match key {
            Setting::Restore if !on => {
                self.message = crate::session::forget().err().map(|e| e.to_string());
            }
            #[cfg(windows)]
            Setting::FolderMenu if on => {
                if let Err(err) = crate::associations::enable_primary_menu() {
                    self.message = Some(err.to_string());
                }
            }
            Setting::Sidebar => {
                if on != self.sidebar {
                    self.toggle();
                }
            }
            Setting::Git => {
                self.show_git = on;
                self.refresh_git(false);
            }
            Setting::Case => self.case_sensitive = on,
            Setting::CopyPrompt => self.copy_prompt = on,
            Setting::CopyOnSelect => self.copy_on_select = on,
            _ => {}
        }
        Action::None
    }
    pub fn block(&self) -> Option<&CommandBlock> {
        let tab = self.tab();
        if tab.term.alternate_screen() {
            return None;
        }
        let blocks = tab.term.commands();
        if let Some(pos) = tab.selected {
            blocks.iter().find(|b| b.prompt == pos)
        } else {
            blocks.back()
        }
    }
    pub fn block_at(&self, row: usize) -> Option<&CommandBlock> {
        let tab = self.tab();
        if tab.term.alternate_screen() || row >= tab.term.rows() {
            return None;
        }
        let start = tab.pos((row, 0));
        let end = tab.pos((row, tab.term.cols()));
        tab.term
            .commands()
            .iter()
            .rev()
            .find(|b| b.prompt <= end && b.end.is_none_or(|e| start < e))
    }
    pub fn context(&mut self, x: i32, y: i32) {
        if self.rename.is_some() {
            return;
        }
        if self.settings || self.tab().filter.is_some() || x < self.left() || y < TOP {
            return;
        }
        self.menu = None;
        let row = self.point(x, y).0;
        if let Some(pos) = self.block_at(row).map(|b| b.prompt) {
            self.tab_mut().selected = Some(pos);
            self.selection = None;
            self.menu = Some((x.min(self.width - 238), y.min(self.height - 208)));
        }
    }
    pub fn block_step(&mut self, previous: bool) {
        if self.tab().term.alternate_screen() {
            return;
        }
        let case = self.case_sensitive;
        let cols = self.size().0;
        let tab = self.tab_mut();
        let blocks = tab.term.commands();
        if blocks.is_empty() {
            return;
        }
        let i = tab
            .selected
            .and_then(|p| blocks.iter().position(|b| b.prompt == p))
            .map_or(blocks.len() - 1, |i| {
                if previous {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(blocks.len() - 1)
                }
            });
        let b = blocks[i].clone();
        tab.selected = Some(b.prompt);
        tab.filter = Some(Filter::new(&mut tab.term, &b, case, cols));
        self.menu = None;
        self.selection = None;
    }
    pub fn toggle_filter(&mut self) {
        self.menu = None;
        if self.tab_mut().filter.take().is_some() {
            self.tab_mut().selected = None;
            return;
        }
        if let Some(b) = self.block().cloned() {
            let case = self.case_sensitive;
            let cols = self.size().0;
            let tab = self.tab_mut();
            tab.selected = Some(b.prompt);
            tab.filter = Some(Filter::new(&mut tab.term, &b, case, cols));
            self.selection = None;
        }
    }
    pub fn escape(&mut self) -> bool {
        if let Some(edit) = &mut self.rename {
            if let Some(picker) = &mut edit.picker {
                if picker.query.is_empty() {
                    edit.picker = None;
                } else {
                    picker.clear();
                }
                self.marked.clear();
                self.hover = Target::None;
                return true;
            }
            self.finish_rename(false);
            return true;
        }
        if self.editor.take().is_some() {
            self.message = None;
            return true;
        }
        if self.font.menu.take().is_some() {
            self.marked.clear();
            return true;
        }
        if self.settings {
            self.settings = false;
        } else if self.menu.take().is_some() || self.tab_mut().filter.take().is_some() {
            self.tab_mut().selected = None;
        } else {
            return self.tab_mut().selected.take().is_some();
        }
        true
    }
    pub fn copy_part(&mut self, part: Part) -> String {
        if let Some(f) = &self.tab().filter
            && part == Part::Output
        {
            return f.result.clone();
        }
        let Some(b) = self.block().cloned() else {
            return String::new();
        };
        let prefix = self.copy_prompt && matches!(part, Part::Command | Part::Both);
        let tab = self.tab_mut();
        if prefix {
            blocks::with_prompt(&mut tab.term, &b, part, &tab.title)
        } else {
            blocks::extract(&mut tab.term, &b, part)
        }
    }
    pub fn filter_rows(&self) -> usize {
        ((self.height - BOTTOM - TOP - 91) / self.font.line_height()).max(1) as usize
    }
    fn filter_change(&mut self, target: Target) {
        let cols = self.size().0;
        if let Some(f) = &mut self.tab_mut().filter {
            if target == Target::Case {
                f.case = !f.case;
            } else {
                f.exclude = !f.exclude;
            }
            f.apply(cols);
        }
    }
    pub fn filtering(&self) -> bool {
        self.tab().filter.is_some()
    }
    pub fn navigate(&mut self, key: char) -> bool {
        if self.settings || self.menu.is_some() {
            return true;
        }
        if !self.filtering() {
            return false;
        }
        let page = self.filter_rows() as i32;
        match key {
            'A' => self.scroll(false, 1),
            'B' => self.scroll(false, -1),
            'H' => self.scroll(false, i32::MAX),
            'F' => self.scroll(false, -i32::MAX),
            'P' => self.scroll(false, page),
            'N' => self.scroll(false, -page),
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut app = App::empty(1000, 600, std::sync::Arc::new(|| {}));
        app.show_git = false;
        app.sidebar = true;
        app.copy_prompt = true;
        let shell = |id| Tab {
            id,
            custom_name: None,
            title: "test".into(),
            dir: PathBuf::new(),
            folder: String::new(),
            generation: 0,
            selected: None,
            filter: None,
            term: Terminal::new(72, 20, Default::default()),
            shell: None,
            status: None,
            unread: false,
            history: ViewRows::new(),
            offset: 0,
        };
        app.spaces = vec![
            Workspace {
                id: 1,
                next_tab: 3,
                custom_name: None,
                emoji: String::new(),
                tabs: vec![shell(1), shell(2)],
                active: 1,
                first: 0,
            },
            Workspace {
                id: 2,
                next_tab: 2,
                custom_name: None,
                emoji: String::new(),
                tabs: vec![shell(1)],
                active: 0,
                first: 0,
            },
        ];
        app.next_id = 3;
        app
    }
    #[test]
    fn resizing_terminal_fonts_updates_every_grid_and_hit_test_independently() {
        let mut a = app();
        a.font = crate::preferences::Fonts::defaults();
        a.font.terminal_size = 13;
        a.resize(1000, 600);
        let original = a.size();
        assert_eq!(a.font.line_height(), 16);
        assert_eq!(original.1, ((600 - TOP - BOTTOM) / 16) as usize);
        a.font.size = 18;
        assert_eq!(original, a.size());
        a.font.terminal_size = 20;
        a.marked = "変換中".into();
        a.resize(1000, 600);
        assert_eq!(a.marked, "変換中");
        let (cols, rows) = a.size();
        assert!(cols < original.0 && rows < original.1);
        for tab in a.spaces.iter().flat_map(|s| &s.tabs) {
            assert_eq!((tab.term.cols(), tab.term.rows()), (cols, rows));
        }
        a.tab_mut().term.feed("Aあ".as_bytes());
        let (x, y) = a.cursor();
        assert_eq!(a.point(x, y), (0, 3));
        assert_eq!(a.point(x, y + a.font.line_height()), (1, 3));
        a.open_settings();
        a.page = Page::Fonts;
        let (x, y) = a.settings_origin();
        for (target, top, width) in FONT_FIELDS {
            assert_eq!(a.hit(x + 99 + width, y + top + 18), Target::Fonts(target));
        }
        assert_eq!(
            a.hit(x + 260, y + TERMINAL_FONT_Y + 18),
            Target::ResetTerminalFonts
        );
        for (dx, delta) in [(378, -1), (458, 1)] {
            assert_eq!(a.hit(x + dx, y + UI_FONT_Y + 18), Target::FontSize(delta));
            assert_eq!(
                a.hit(x + dx, y + TERMINAL_FONT_Y + 18),
                Target::TerminalFontSize(delta)
            );
        }
    }
    #[test]
    fn copy_on_select_requires_a_new_nonempty_drag_and_preserves_manual_copy() {
        let mut a = app();
        a.copy_on_select = true;
        a.font.terminal_size = 13;
        a.resize(1000, 600);
        a.tab_mut().term.feed("A日本語B".as_bytes());
        let x = a.left() + PAD;
        let cell = a.font.cell_width();
        a.click(x, TOP + 2);
        assert!(!a.finish_selection());
        a.click(x + 7 * cell, TOP + 2);
        a.drag(x + cell, TOP + 2);
        assert!(a.finish_selection());
        assert_eq!(a.copy(), "日本語");
        assert!(!a.finish_selection());
        a.copy_on_select = false;
        a.click(x, TOP + 2);
        a.drag(x + 8 * cell, TOP + 2);
        assert!(!a.finish_selection());
        assert_eq!(a.copy(), "A日本語B");
        a.copy_on_select = true;
        a.click(x, TOP + 2);
        a.drag(x + cell, TOP + 2);
        a.drag(x, TOP + 2);
        assert!(!a.finish_selection());
    }
    #[test]
    fn picker_keeps_search_in_the_dialog_and_applies_only_on_save() {
        let mut a = app();
        a.begin_rename(Target::Workspace(0));
        let (x, y) = a.rename.as_ref().unwrap().origin(a.width, a.height);
        a.click(x + 130, y + 145);
        a.paste("いいね");
        assert!(a.escape());
        assert!(a.rename.as_ref().unwrap().picker.is_some());
        a.write("ろけっと");
        let (px, py) = crate::emoji::Picker::origin(a.width, a.height);
        a.click(px + 41, py + 114);
        assert!(a.rename.as_ref().unwrap().picker.is_none());
        assert!(a.spaces[0].emoji.is_empty());
        a.finish_rename(true);
        assert_eq!(a.spaces[0].emoji, "🚀");
    }
    #[test]
    fn close_last_tab_only_requests_workspace_confirmation() {
        let mut a = app();
        a.cycle_space(false);
        assert_eq!(a.close(0), Action::CloseWorkspace(1));
        assert_eq!(a.spaces.len(), 2);
        a.select(0);
        assert_eq!(a.tab().id, 2);
        assert_eq!(a.close(0), Action::None);
        assert_eq!(a.tab().id, 2);
        assert!(!a.remove_space(1));
        assert!(a.remove_space(0));
    }
    #[test]
    fn folder_matching_only_uses_the_first_tab_and_prefers_the_current_space() {
        let mut a = app();
        let dir = PathBuf::from("日本語 & Test");
        a.spaces[0].tabs[1].dir = dir.clone();
        assert_eq!(a.matching_space(&dir), None);
        a.spaces[1].tabs[0].dir = dir.clone();
        assert_eq!(a.matching_space(&dir), Some(1));
        a.spaces[0].tabs[0].dir = dir.clone();
        a.current = 0;
        assert_eq!(a.matching_space(&dir), Some(0));
        a.current = 1;
        assert_eq!(a.matching_space(&dir), Some(1));
    }
    #[test]
    fn settings_and_toggle_stay_on_left_even_without_sidebar() {
        let mut a = app();
        for _ in 0..2 {
            assert_eq!(a.hit(TOGGLE_X + 60, 18), Target::Settings);
            assert_eq!(a.hit(TOGGLE_X + 10, 18), Target::Toggle);
            a.toggle();
        }
    }
    #[test]
    fn theme_preview_is_live_and_can_be_cancelled_without_writing() {
        let mut a = app();
        a.appearance = Appearance::decode("blue");
        a.open_settings();
        for h in [370, 390, 600] {
            a.page = Page::Appearance;
            a.height = h;
            let (x, y) = a.settings_origin();
            assert!(y >= 0);
            for i in 0..THEMES.len() {
                assert_eq!(
                    a.hit(x + 115 + i as i32 * THEME_STEP, y + THEME_Y + 15),
                    Target::Theme(i)
                );
            }
            for (index, (page, _)) in PAGES.iter().enumerate() {
                let px = x + 23 + index as i32 * PAGE_WIDTH;
                assert_eq!(a.hit(px, y + 61), Target::Page(*page));
                a.click(px, y + 61);
                for (row, (i, _)) in a.page_settings().enumerate() {
                    assert_eq!(
                        a.hit(
                            x + 460,
                            y + a.options_y() + row as i32 * a.preference_height() + 12
                        ),
                        Target::Preference(i)
                    );
                }
            }
            a.page = Page::Appearance;
        }
        let (x, y) = a.settings_origin();
        a.click(x + 425, y + THEME_Y + 15);
        let (x, y) = a.settings_origin();
        a.click(x + 30, y + 102);
        assert_eq!(a.colors().base, 0);
        a.drag(x + 474, y + 102);
        assert_eq!(a.colors().base, 0xffffff);
        a.next_color_field(false);
        a.paste("#17253a");
        a.next_color_field(false);
        for b in b"ae307b" {
            a.write([*b]);
        }
        assert_eq!(a.colors().components(), [0xffffff, 0x17253a, 0xae307b]);
        a.click(x + 52, y + 227);
        assert_eq!(a.colors().accent, 0x00307b);
        a.drag(x + 510, y + 250);
        assert_eq!(a.colors().accent, 0xff307b);
        a.write(b"\x08");
        a.edit_color(Control::Apply, 0);
        assert!(a.editor.is_some());
        assert!(a.escape());
        assert!(a.settings);
        assert_eq!(a.colors(), &THEMES[1]);
        assert_eq!(a.appearance.custom, None);
    }
    #[test]
    fn git_labels_share_the_status_bar_with_copy_and_filter_actions() {
        use crate::paint::{Canvas, Font, UiIcon, draw};
        #[derive(Default)]
        struct Bar {
            icons: Vec<UiIcon>,
            labels: Vec<(i32, String, i32)>,
        }
        impl Canvas for Bar {
            fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
            fn ui_icon(&mut self, _: i32, _: i32, kind: UiIcon, _: bool) {
                self.icons.push(kind);
            }
            fn text_width(&self, _: Font, text: &str) -> i32 {
                text.chars()
                    .map(|c| if c.is_ascii() { 8 } else { 16 })
                    .sum()
            }
            fn text(&mut self, x: i32, y: i32, font: Font, _: u32, text: &str) {
                if y >= 600 - BOTTOM {
                    self.labels
                        .push((x, text.to_owned(), x + self.text_width(font, text)));
                }
            }
        }
        let mut a = app();
        a.font.size = 18;
        a.changes.value = Some(crate::changes::Repository {
            name: "日本語のリポジトリ".into(),
            branch: "feature/ステータス表示".into(),
            changes: None,
        });
        for mode in 0..3 {
            if mode == 1 {
                a.tab_mut().term.feed(b"\x1b]133;A\x07> \x1b]133;B\x07echo ok\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
            } else if mode == 2 {
                a.toggle_filter();
            }
            for width in [580, 768, 1280] {
                a.width = width;
                let mut bar = Bar::default();
                draw(&a, &mut bar);
                assert_eq!(bar.icons, [UiIcon::App, UiIcon::Repo, UiIcon::Branch]);
                bar.labels.sort_by_key(|label| label.0);
                assert!(bar.labels.windows(2).all(|pair| pair[0].2 <= pair[1].0));
                assert!(bar.labels.last().unwrap().2 <= width);
                if width == 1280 {
                    assert_eq!(bar.labels[0].1, "日本語のリポジトリ");
                    assert_eq!(bar.labels[1].1, "feature/ステータス表示");
                }
                assert_eq!(a.status_actions().count(), [0, 3, 1][mode]);
                for (x, _, target) in a.status_actions() {
                    assert_eq!(a.hit(x + 10, a.height - 12), target);
                }
            }
        }
        a.spaces[1].tabs[0].dir = "elsewhere".into();
        a.select(1);
        assert!(a.changes.value.is_none());
        let mut bar = Bar::default();
        draw(&a, &mut bar);
        assert_eq!(bar.icons, [UiIcon::App]);
    }
    #[test]
    fn right_click_selects_an_earlier_block_and_filter_stays_in_its_tab() {
        let mut a = app();
        for text in ["one", "two"] {
            a.tab_mut().term.feed(format!("\x1b]133;A\x07> \x1b]133;B\x07echo {text}\r\n\x1b]133;C\x07{text}\r\n\x1b]133;D;0\x07").as_bytes());
        }
        assert_eq!(a.copy_part(Part::Command), "> echo two");
        a.context(350, TOP + 5);
        assert_eq!(a.copy_part(Part::Command), "> echo one");
        assert_eq!(a.copy(), "> echo one\none");
        a.copy_prompt = false;
        assert_eq!(a.copy_part(Part::Command), "echo one");
        assert_eq!(a.copy(), "echo one\none");
        a.toggle_filter();
        a.write("on");
        assert_eq!(a.copy(), "one");
        a.select(1);
        assert!(!a.filtering());
        a.select(0);
        assert!(a.escape());
        assert_eq!(a.copy_part(Part::Output), "two");
    }
}
