//! App shortcuts are matched before encoding a key for the terminal. A window with
//! default bindings only needs the static table, including for native menus.
use super::{Action, App, Target, menubar::Command};
use crate::preferences::{self, Page};
use toml_edit::{DocumentMut, Item, Table, value};

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const CMD: u8 = 8;
pub const LEFT: u8 = 1;
pub const RIGHT: u8 = 2;
pub const UP: u8 = 3;
pub const DOWN: u8 = 4;
pub const PGUP: u8 = 5;
pub const PGDN: u8 = 6;
pub const DELETE: u8 = 7;
pub const BACKSPACE: u8 = 8;
pub const TAB: u8 = 9;
pub const ENTER: u8 = 13;
pub const ESC: u8 = 27;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Chord {
    pub code: u8,
    mods: u8,
}
impl Chord {
    pub fn from_event(code: u8, ctrl: bool, alt: bool, shift: bool, cmd: bool) -> Self {
        Self {
            code,
            mods: u8::from(ctrl)
                | (u8::from(alt) << 1)
                | (u8::from(shift) << 2)
                | (u8::from(cmd) << 3),
        }
    }

    fn valid(self) -> bool {
        if self.mods & (CTRL | ALT | CMD) == 0
            || !matches!(self.code, b'A'..=b'Z' | b'0'..=b'9' | b'[' | b']' | b',' | b'.' | b'/' | b';' | b'-' | b'=' | b'+' | LEFT..=PGDN | TAB)
        {
            return false;
        }
        #[cfg(windows)]
        if self.mods & CMD != 0
            || (self.mods & ALT != 0 && self.code == TAB)
            || (self.mods == CTRL && self.code == b'V')
        {
            return false;
        }
        #[cfg(target_os = "macos")]
        if (self.mods == CMD && matches!(self.code, b'H' | b'M' | b'Q' | TAB))
            || (self.mods == CMD | CTRL && self.code == b'F')
            || (self.mods == CMD | SHIFT && self.code == TAB)
        {
            return false;
        }
        true
    }

    const NAMES: &[(u8, &'static str)] = &[
        (LEFT, "Left"),
        (RIGHT, "Right"),
        (UP, "Up"),
        (DOWN, "Down"),
        (PGUP, "PageUp"),
        (PGDN, "PageDown"),
        (TAB, "Tab"),
    ];
    const MODS: &[(u8, &'static str, &'static str)] = &[
        (CTRL, "Ctrl+", "⌃"),
        (ALT, "Alt+", "⌥"),
        (SHIFT, "Shift+", "⇧"),
        (CMD, "Cmd+", "⌘"),
    ];

    fn format(self, symbols: bool) -> String {
        let mut s = String::new();
        if self.code == 0 {
            return s;
        }
        for &(bit, name, icon) in Self::MODS {
            if self.mods & bit != 0 {
                s.push_str(if symbols { icon } else { name });
            }
        }
        if let Some((_, name)) = Self::NAMES.iter().find(|(k, _)| *k == self.code) {
            s.push_str(name);
        } else {
            s.push(char::from(self.code));
        }
        s
    }
    pub fn label(self) -> String {
        self.format(cfg!(target_os = "macos"))
    }

    fn parse(mut s: &str) -> Option<Self> {
        if s.is_empty() {
            return Some(Self::default());
        }
        let mut mods = 0;
        for &(bit, name, _) in Self::MODS {
            if let Some(rest) = s.strip_prefix(name) {
                mods |= bit;
                s = rest;
            }
        }
        let code = match s.as_bytes() {
            [c] => *c,
            _ => Self::NAMES.iter().find(|(_, name)| *name == s)?.0,
        };
        let key = Self { code, mods };
        key.valid().then_some(key)
    }

    #[cfg(target_os = "macos")]
    pub fn equivalent(self) -> (String, objc2_app_kit::NSEventModifierFlags) {
        use objc2_app_kit::NSEventModifierFlags as Mods;
        let mut flags = Mods::empty();
        for (bit, flag) in [
            (CTRL, Mods::Control),
            (SHIFT, Mods::Shift),
            (ALT, Mods::Option),
            (CMD, Mods::Command),
        ] {
            if self.mods & bit != 0 {
                flags |= flag;
            }
        }
        let s = match self.code {
            0 => String::new(),
            LEFT => "\u{f702}".into(),
            RIGHT => "\u{f703}".into(),
            UP => "\u{f700}".into(),
            DOWN => "\u{f701}".into(),
            PGUP => "\u{f72c}".into(),
            PGDN => "\u{f72d}".into(),
            code => char::from(code).to_ascii_lowercase().to_string(),
        };
        (s, flags)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Menu(Command),
    #[cfg(windows)]
    Settings,
    #[cfg(windows)]
    MainMenu,
    Mcp,
    Output,
    Notification,
    Filter,
    Block(bool),
    Pane(char),
    MoveTab(isize),
    MoveSpace(isize),
    Space(bool),
    TabAt(usize),
    SpaceAt(usize),
    OtherTab(bool),
}
use Command::*;
use Op::*;

impl Op {
    fn name(self) -> String {
        match self {
            Menu(c) => c.label(),
            #[cfg(windows)]
            Settings => tr!("設定", "Settings"),
            #[cfg(windows)]
            MainMenu => tr!("タイトルバーのメニュー", "Title bar menu"),
            Mcp => tr!("AI と共有", "Share with AI"),
            Output => tr!("コマンドの操作メニュー", "Command menu"),
            Notification => tr!("最新の通知元へ移動", "Go to latest notification"),
            Filter => tr!("出力をフィルタ", "Filter output"),
            Block(true) => tr!("前のコマンド", "Previous command"),
            Block(false) => tr!("次のコマンド", "Next command"),
            Pane(ch) => return tr_format!("ペインへ移動 {ch}", "Focus pane {ch}"),
            MoveTab(-1) => tr!("タブを左へ移動", "Move tab left"),
            MoveTab(_) => tr!("タブを右へ移動", "Move tab right"),
            MoveSpace(-1) => tr!("ワークスペースを上へ", "Move workspace up"),
            MoveSpace(_) => tr!("ワークスペースを下へ", "Move workspace down"),
            Space(true) => tr!("前のワークスペース", "Previous workspace"),
            Space(false) => tr!("次のワークスペース", "Next workspace"),
            TabAt(i) => return tr_format!("タブ {i} を選択", "Select tab {i}"),
            SpaceAt(i) => return tr_format!("ワークスペース {i} を選択", "Select workspace {i}"),
            OtherTab(true) => tr!("前のタブ（別キー）", "Previous tab (alternate)"),
            OtherTab(false) => tr!("次のタブ（別キー）", "Next tab (alternate)"),
        }
        .to_owned()
    }
}

struct Binding {
    id: &'static str,
    op: Op,
    key: Chord,
}
const fn bind(id: &'static str, op: Op, win: (u8, u8), mac: (u8, u8)) -> Binding {
    let (mods, code) = if cfg!(windows) { win } else { mac };
    Binding {
        id,
        op,
        key: Chord { mods, code },
    }
}
#[cfg(windows)]
pub const SETTINGS: Op = Settings;
#[cfg(target_os = "macos")]
pub const SETTINGS: Op = Menu(Settings);
const NONE: (u8, u8) = (0, 0);
const CS: u8 = CTRL | SHIFT;
const CA: u8 = CTRL | ALT;
const CAS: u8 = CA | SHIFT;
const MS: u8 = CMD | SHIFT;
const MA: u8 = CMD | ALT;
const BINDINGS: &[Binding] = &[
    bind("new-tab", Menu(NewTab), (CTRL, b'T'), (CMD, b'T')),
    bind("close-tab", Menu(CloseTab), (CS, b'W'), (CMD, b'W')),
    bind("previous-tab", Menu(PreviousTab), (CS, TAB), (MS, b'[')),
    bind("next-tab", Menu(NextTab), (CTRL, TAB), (MS, b']')),
    bind("previous-tab-alt", OtherTab(true), (CS, b'['), (CS, TAB)),
    bind("next-tab-alt", OtherTab(false), (CS, b']'), (CTRL, TAB)),
    bind("move-tab-left", MoveTab(-1), (CS, PGUP), (MA | SHIFT, b'[')),
    bind("move-tab-right", MoveTab(1), (CS, PGDN), (MA | SHIFT, b']')),
    bind("new-workspace", Menu(NewWorkspace), (CS, b'N'), (CMD, b'N')),
    bind(
        "close-workspace",
        Menu(CloseWorkspace),
        (CAS, b'W'),
        (MS, b'W'),
    ),
    bind(
        "previous-workspace",
        Space(true),
        (CA, b'['),
        (CMD | CTRL, b'['),
    ),
    bind(
        "next-workspace",
        Space(false),
        (CA, b']'),
        (CMD | CTRL, b']'),
    ),
    bind(
        "move-workspace-up",
        MoveSpace(-1),
        (CAS, b'['),
        (MA | CTRL, b'['),
    ),
    bind(
        "move-workspace-down",
        MoveSpace(1),
        (CAS, b']'),
        (MA | CTRL, b']'),
    ),
    #[cfg(target_os = "macos")]
    bind("new-window", Menu(NewWindow), NONE, (MS, b'N')),
    bind("settings", SETTINGS, (CS, b','), (CMD, b',')),
    #[cfg(windows)]
    bind("main-menu", MainMenu, (CS, b'P'), NONE),
    bind("sidebar", Menu(Sidebar), (CS, b'B'), (CMD, b'B')),
    bind("find", Menu(Find), (CS, b'F'), (CMD, b'F')),
    bind("filter", Filter, (ALT | SHIFT, b'F'), (ALT | SHIFT, b'F')),
    bind("copy", Menu(Copy), (CS, b'C'), (CMD, b'C')),
    bind("paste", Menu(Paste), (CS, b'V'), (CMD, b'V')),
    bind(
        "copy-output",
        Menu(CopyOutput),
        (CAS, b'C'),
        (MA | SHIFT, b'C'),
    ),
    bind("output-menu", Output, (CS, b'O'), (MS, b'O')),
    bind("previous-command", Block(true), (CS, UP), (CMD, UP)),
    bind("next-command", Block(false), (CS, DOWN), (CMD, DOWN)),
    bind("latest-notification", Notification, (CS, b'U'), (MS, b'U')),
    bind("mcp", Mcp, (CS, b'M'), (MS, b'M')),
    bind("split-right", Menu(SplitRight), (CA, b'D'), (CMD, b'D')),
    bind("split-down", Menu(SplitDown), (CAS, b'D'), (MS, b'D')),
    bind("pane-left", Pane('←'), (CA, LEFT), (MA, LEFT)),
    bind("pane-right", Pane('→'), (CA, RIGHT), (MA, RIGHT)),
    bind("pane-up", Pane('↑'), (CA, UP), (MA, UP)),
    bind("pane-down", Pane('↓'), (CA, DOWN), (MA, DOWN)),
    bind("zoom-pane", Menu(ZoomPane), (CA, b'Z'), (MA, b'Z')),
    bind("equalize", Menu(Equalize), (CA, b'E'), (MA, b'E')),
    bind("close-pane", Menu(ClosePane), NONE, NONE),
    bind("larger", Menu(Larger), NONE, (CMD, b'+')),
    bind("smaller", Menu(Smaller), NONE, (CMD, b'-')),
    bind("reset-size", Menu(ResetSize), NONE, (CMD, b'0')),
    bind("tab-1", TabAt(1), (CTRL, b'1'), (CTRL, b'1')),
    bind("tab-2", TabAt(2), (CTRL, b'2'), (CTRL, b'2')),
    bind("tab-3", TabAt(3), (CTRL, b'3'), (CTRL, b'3')),
    bind("tab-4", TabAt(4), (CTRL, b'4'), (CTRL, b'4')),
    bind("tab-5", TabAt(5), (CTRL, b'5'), (CTRL, b'5')),
    bind("tab-6", TabAt(6), (CTRL, b'6'), (CTRL, b'6')),
    bind("tab-7", TabAt(7), (CTRL, b'7'), (CTRL, b'7')),
    bind("tab-8", TabAt(8), (CTRL, b'8'), (CTRL, b'8')),
    bind("tab-9", TabAt(9), (CTRL, b'9'), (CTRL, b'9')),
    bind("workspace-1", SpaceAt(1), (CA, b'1'), (CMD, b'1')),
    bind("workspace-2", SpaceAt(2), (CA, b'2'), (CMD, b'2')),
    bind("workspace-3", SpaceAt(3), (CA, b'3'), (CMD, b'3')),
    bind("workspace-4", SpaceAt(4), (CA, b'4'), (CMD, b'4')),
    bind("workspace-5", SpaceAt(5), (CA, b'5'), (CMD, b'5')),
    bind("workspace-6", SpaceAt(6), (CA, b'6'), (CMD, b'6')),
    bind("workspace-7", SpaceAt(7), (CA, b'7'), (CMD, b'7')),
    bind("workspace-8", SpaceAt(8), (CA, b'8'), (CMD, b'8')),
    bind("workspace-9", SpaceAt(9), (CA, b'9'), (CMD, b'9')),
];

const TABLE: &str = if cfg!(windows) {
    "shortcuts-windows"
} else {
    "shortcuts-macos"
};
type Keys = [Chord; BINDINGS.len()];
#[derive(Default)]
pub struct Shortcuts {
    custom: Option<Box<Keys>>,
    first: usize,
    selected: usize,
    pub recording: bool,
}
impl Shortcuts {
    pub fn load(doc: &DocumentMut) -> Self {
        let Some(table) = doc.get(TABLE).and_then(Item::as_table) else {
            return Self::default();
        };
        let mut keys = std::array::from_fn(|i| BINDINGS[i].key);
        for (i, b) in BINDINGS.iter().enumerate() {
            if let Some(key) = table
                .get(b.id)
                .and_then(Item::as_str)
                .and_then(Chord::parse)
            {
                keys[i] = key;
            }
        }
        // Older versions let users assign Ctrl+Shift+P before main-menu existed.
        // Keep their binding and leave the new command unassigned in that case.
        #[cfg(windows)]
        if !table.contains_key("main-menu") {
            let menu = BINDINGS.iter().position(|b| b.op == MainMenu).unwrap();
            if keys.iter().filter(|&&key| key == keys[menu]).count() > 1 {
                keys[menu] = Chord::default();
            }
        }
        // A hand-edited file may contain a swap. Validate the final set, never
        // let row order silently decide which command will run.
        if keys
            .iter()
            .enumerate()
            .any(|(i, k)| k.code != 0 && keys[..i].contains(k))
        {
            return Self::default();
        }
        Self {
            custom: Some(Box::new(keys)),
            ..Self::default()
        }
    }

    fn key(&self, i: usize) -> Chord {
        self.custom.as_ref().map_or(BINDINGS[i].key, |keys| keys[i])
    }
    pub fn menu_key(&self, c: Command) -> Option<Chord> {
        let i = BINDINGS.iter().position(|b| b.op == Menu(c))?;
        Some(self.key(i)).filter(|k| k.code != 0)
    }
    fn index(&self, key: Chord) -> Option<usize> {
        if key.code == 0 || key.mods & (CTRL | ALT | CMD) == 0 {
            return None;
        }
        if let Some(keys) = &self.custom {
            keys.iter().position(|k| *k == key)
        } else {
            BINDINGS.iter().position(|b| b.key == key)
        }
    }
    pub fn lookup(&self, key: Chord) -> Option<Op> {
        self.index(key).map(|i| BINDINGS[i].op)
    }

    fn change(doc: &mut DocumentMut, i: usize, key: Chord) -> Result<Self, String> {
        let current = Self::load(doc);
        if let Some(other) = current.index(key).filter(|j| *j != i) {
            let name = BINDINGS[other].op.name();
            return Err(tr_format!(
                "「{name}」と重複しています",
                "Already used by {name}"
            ));
        }
        let b = &BINDINGS[i];
        let item = doc
            .entry(TABLE)
            .or_insert_with(|| Item::Table(Table::new()));
        let Some(table) = item.as_table_mut() else {
            return Err(tr!("キー設定の形式が不正です", "Invalid shortcut table").into());
        };
        // Releasing an older binding must not enable another action as a side effect.
        #[cfg(windows)]
        if b.op != MainMenu && !table.contains_key("main-menu") {
            let menu = BINDINGS.iter().position(|b| b.op == MainMenu).unwrap();
            if current.key(i) == BINDINGS[menu].key && current.key(menu).code == 0 {
                table["main-menu"] = value("");
            }
        }
        if key == b.key {
            table.remove(b.id);
            if table.is_empty() {
                doc.remove(TABLE);
            }
        } else {
            table[b.id] = value(key.format(false));
        }
        let updated = Self::load(doc);
        if updated.key(i) != key
            || (0..BINDINGS.len()).any(|j| j != i && updated.key(j) != current.key(j))
        {
            return Err(tr!(
                "設定ファイル内のキーが重複しています",
                "Conflicting keys in config.toml"
            )
            .into());
        }
        Ok(updated)
    }
    pub(crate) fn select(&mut self, i: usize) {
        self.selected = i.min(BINDINGS.len() - 1);
        self.first = self
            .first
            .clamp((self.selected + 1).saturating_sub(ROWS), self.selected);
    }
    pub fn scroll(&mut self, lines: isize) -> bool {
        if self.recording {
            return false;
        }
        let old = self.first;
        self.first = self
            .first
            .saturating_add_signed(lines)
            .min(BINDINGS.len() - ROWS);
        self.selected = self.selected.clamp(self.first, self.first + ROWS - 1);
        self.first != old
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Edit(usize),
    Clear(usize),
    Reset(usize),
    Previous,
    Next,
}
pub const TOP: i32 = 96;
pub const HEIGHT: i32 = 33;
pub const ROWS: usize = 6;
pub const CLEAR: i32 = 356;
pub const RESET: i32 = 413;
pub const NAV: i32 = TOP + ROWS as i32 * HEIGHT + 5;

impl Shortcuts {
    pub fn hit(&self, x: i32, y: i32) -> Option<Button> {
        if !(22..480).contains(&x) {
            return None;
        }
        if (TOP..TOP + HEIGHT * ROWS as i32).contains(&y) {
            let index = self.first + ((y - TOP) / HEIGHT) as usize;
            if index >= BINDINGS.len() {
                return None;
            }
            return Some(if x >= RESET {
                Button::Reset(index)
            } else if x >= CLEAR {
                Button::Clear(index)
            } else {
                Button::Edit(index)
            });
        }
        if (NAV..NAV + 30).contains(&y) {
            if x < 100 && self.first != 0 {
                return Some(Button::Previous);
            }
            if x >= 402 && self.first + ROWS < BINDINGS.len() {
                return Some(Button::Next);
            }
        }
        None
    }
    pub fn rows(&self) -> impl Iterator<Item = (usize, String, String)> + '_ {
        (self.first..(self.first + ROWS).min(BINDINGS.len())).map(|i| {
            let label = if self.recording && i == self.selected {
                tr!("キーを入力…", "Press keys…").into()
            } else if self.key(i).code == 0 {
                "—".into()
            } else {
                self.key(i).label()
            };
            (i, BINDINGS[i].op.name(), label)
        })
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    pub fn range(&self) -> String {
        format!(
            "{}–{} / {}",
            self.first + 1,
            (self.first + ROWS).min(BINDINGS.len()),
            BINDINGS.len()
        )
    }
}

impl App {
    fn save_key(&mut self, i: usize, key: Chord) {
        let failed = |_: std::io::Error| {
            tr!("キーの保存に失敗しました", "Could not save shortcut").to_string()
        };
        let save = || {
            let mut doc = preferences::config().map_err(failed)?;
            let updated = Shortcuts::change(&mut doc, i, key)?;
            preferences::save_config(&doc).map_err(failed)?;
            Ok(updated)
        };
        match save() {
            Ok(updated) => {
                self.shortcuts.custom = updated.custom;
                self.shortcuts.recording = false;
                self.message = None;
                #[cfg(target_os = "macos")]
                crate::platform::update_main_menu(&self.shortcuts);
            }
            Err(msg) => self.message = Some(msg),
        }
    }
    pub(super) fn shortcut_button(&mut self, button: Button) {
        self.message = None;
        let keys = &mut self.shortcuts;
        keys.recording = false;
        match button {
            Button::Edit(i) => {
                keys.select(i);
                keys.recording = true;
            }
            Button::Clear(i) => {
                keys.select(i);
                self.save_key(i, Chord::default());
            }
            Button::Reset(i) => {
                keys.select(i);
                self.save_key(i, BINDINGS[i].key);
            }
            Button::Previous | Button::Next => {
                keys.scroll(if button == Button::Previous {
                    -(ROWS as isize)
                } else {
                    ROWS as isize
                });
                keys.select(keys.first);
            }
        }
    }

    /// Handle key capture before any window, menu or terminal shortcut can run.
    pub fn shortcut_editor(&mut self, key: Chord, repeat: bool) -> bool {
        if !self.settings || self.page != Page::Keys {
            return false;
        }
        let i = self.shortcuts.selected;
        if self.shortcuts.recording {
            if !repeat {
                if key.code == ESC {
                    self.shortcuts.recording = false;
                    self.message = None;
                } else if key.valid() {
                    self.save_key(i, key);
                } else {
                    self.message = Some(
                        tr!(
                            "予約済みか、使えないキーです。Esc で取り消し",
                            "Reserved or unsupported shortcut. Esc to cancel"
                        )
                        .into(),
                    );
                }
            }
            return true;
        }
        if self.shortcuts.lookup(key) == Some(SETTINGS) || key.code == ESC {
            return false;
        }
        if key.mods == 0 {
            match key.code {
                UP => self.shortcuts.select(i.saturating_sub(1)),
                DOWN => self.shortcuts.select(i + 1),
                PGUP => self.shortcut_button(Button::Previous),
                PGDN => self.shortcut_button(Button::Next),
                ENTER if !repeat => self.shortcut_button(Button::Edit(i)),
                BACKSPACE | DELETE if !repeat => self.shortcut_button(Button::Clear(i)),
                _ => {}
            }
        }
        true
    }

    pub fn run_shortcut(&mut self, op: Op, repeat: bool) -> Action {
        if repeat
            && matches!(
                op,
                Menu(
                    NewTab
                        | NewWorkspace
                        | CloseTab
                        | CloseWorkspace
                        | ClosePane
                        | SplitRight
                        | SplitDown
                ) | SETTINGS
            )
        {
            return Action::None;
        }
        match op {
            SETTINGS => return Action::Settings,
            #[cfg(windows)]
            MainMenu if !repeat => return Action::Window(Target::MainMenu(None)),
            #[cfg(windows)]
            MainMenu => {}
            Menu(command @ (ClosePane | Larger | Smaller | ResetSize)) => {
                return self.menu_action(command);
            }
            Menu(c) => return self.invoke_command(c),
            Block(previous) => self.block_step(previous),
            Pane(ch) => {
                self.pane_key(ch, false);
            }
            Filter => self.toggle_filter(),
            Output => self.open_output_menu(),
            Notification => self.open_latest_notification(),
            Mcp => self.open_mcp(),
            MoveTab(delta) => self.move_by(Target::Tab(self.workspace().active), delta),
            MoveSpace(delta) => self.move_by(Target::Workspace(self.current), delta),
            Space(previous) => self.cycle_space(previous),
            OtherTab(previous) => self.cycle(previous),
            TabAt(n) => self.select_tab(n - 1),
            SpaceAt(n) => self.select(n - 1),
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;

    #[test]
    fn defaults_round_trip_and_have_unique_keys_and_names() {
        let keys = Shortcuts::default();
        for (i, b) in BINDINGS.iter().enumerate() {
            assert!(
                !BINDINGS[..i]
                    .iter()
                    .any(|other| other.id == b.id || other.op == b.op)
            );
            assert_eq!(Chord::parse(&b.key.format(false)), Some(b.key), "{}", b.id);
            if b.key.code != 0 {
                assert_eq!(keys.lookup(b.key), Some(b.op), "{}", b.id);
            }
            if let Menu(command) = b.op {
                assert_eq!(keys.menu_key(command), Some(b.key).filter(|k| k.code != 0));
            }
        }
        assert_eq!(
            keys.menu_key(NewTab).unwrap().label(),
            if cfg!(windows) { "Ctrl+T" } else { "⌘T" }
        );
    }

    #[test]
    #[cfg(windows)]
    fn main_menu_binding_can_be_changed_and_cleared_without_overriding_old_bindings() {
        let key = Chord::parse("Ctrl+Shift+P").unwrap();
        let custom = Chord::parse("Ctrl+Shift+J").unwrap();
        let keys = Shortcuts::default();
        let i = keys.index(key).unwrap();
        assert_eq!(keys.lookup(key), Some(MainMenu));
        let mut doc = DocumentMut::new();
        assert!(Shortcuts::change(&mut doc, i, keys.menu_key(NewTab).unwrap()).is_err());
        let changed = Shortcuts::change(&mut doc, i, custom).unwrap();
        assert_eq!(changed.lookup(key), None);
        assert_eq!(changed.lookup(custom), Some(MainMenu));
        let cleared = Shortcuts::change(&mut doc, i, Chord::default()).unwrap();
        assert_eq!(cleared.lookup(custom), None);
        assert_eq!(cleared.lookup(key), None);

        let mut old = "[shortcuts-windows]\nnew-tab='Ctrl+Shift+P'"
            .parse()
            .unwrap();
        assert_eq!(Shortcuts::load(&old).lookup(key), Some(Menu(NewTab)));
        let restored = Shortcuts::change(&mut old, 0, BINDINGS[0].key).unwrap();
        assert_eq!(restored.lookup(key), None);
        assert_eq!(
            Shortcuts::change(&mut old, i, key).unwrap().lookup(key),
            Some(MainMenu)
        );
    }

    #[test]
    fn filter_keeps_alt_shift_f_on_both_platforms() {
        let keys = Shortcuts::default();
        let filter = Chord::from_event(b'F', false, true, true, false);
        assert_eq!(keys.lookup(filter), Some(Filter));
        assert_eq!(
            keys.lookup(Chord::from_event(b'F', false, true, true, true)),
            None
        );
    }

    #[test]
    fn a_binding_replaces_the_default_and_can_be_removed_or_reset() {
        let mut doc = "sidebar = false # user\n[unrelated]\na = 1\n"
            .parse::<DocumentMut>()
            .unwrap();
        let tab = Shortcuts::default().menu_key(NewTab).unwrap();
        let custom = Chord::parse("Ctrl+Shift+T").unwrap();
        let i = Shortcuts::default().index(tab).unwrap();
        let mut keys = Shortcuts::change(&mut doc, i, custom).unwrap();
        assert_eq!(keys.lookup(tab), None);
        assert_eq!(keys.lookup(custom), Some(Menu(NewTab)));
        assert_eq!(keys.menu_key(NewTab), Some(custom));
        assert_eq!(
            Shortcuts::load(&doc.to_string().parse().unwrap()).menu_key(NewTab),
            Some(custom)
        );
        let saved = doc.to_string();
        let other = keys.menu_key(CloseTab).unwrap();
        assert!(Shortcuts::change(&mut doc, i, other).is_err());
        assert_eq!(saved, doc.to_string());
        keys = Shortcuts::change(&mut doc, i, Chord::default()).unwrap();
        assert_eq!(keys.menu_key(NewTab), None);
        assert_eq!(keys.lookup(custom), None);
        keys = Shortcuts::change(&mut doc, i, tab).unwrap();
        assert_eq!(keys.lookup(tab), Some(Menu(NewTab)));
        assert!(doc.get(TABLE).is_none());
        assert!(doc.to_string().contains("false # user"));
        assert_eq!(doc["unrelated"]["a"].as_integer(), Some(1));
    }

    #[test]
    fn invalid_config_never_steals_bare_text_or_a_different_command() {
        let keys = Shortcuts::default();
        for text in [
            "A",
            "Shift+X",
            "Ctrl+",
            "Ctrl+Alt+BadTab",
            "F12",
            "not a key",
        ] {
            assert!(Chord::parse(text).is_none(), "{text}");
        }
        let close = keys.menu_key(CloseTab).unwrap();
        let doc = format!("[{TABLE}]\nnew-tab='{}'", close.format(false))
            .parse()
            .unwrap();
        assert_eq!(Shortcuts::load(&doc).lookup(close), Some(Menu(CloseTab)));
        #[cfg(windows)]
        assert_eq!(Chord::parse("Ctrl+V"), None);
        #[cfg(target_os = "macos")]
        assert_eq!(Chord::parse("Ctrl+Cmd+F"), None);
    }

    #[test]
    fn capturing_a_key_cannot_run_its_command_or_create_extra_tabs() {
        let mut a = app();
        let count = a.workspace().tabs.len();
        let chord = a.shortcuts.menu_key(NewTab).unwrap();
        a.open_settings();
        a.page = Page::Keys;
        let (x, y) = a.settings_origin();
        a.click(x + 120, y + TOP + 5);
        assert!(a.shortcuts.recording);
        assert!(a.shortcut_editor(chord, true));
        assert!(a.shortcut_editor(Chord::default(), false));
        assert!(a.message.is_some());
        assert!(a.shortcuts.recording);
        assert!(a.escape());
        assert!(a.settings && !a.shortcuts.recording);
        assert!(a.scroll(false, -200));
        assert_eq!(a.shortcuts.first + ROWS, BINDINGS.len());
        assert!(a.scroll(false, 200));
        assert_eq!(a.shortcuts.first, 0);
        a.open_settings();
        assert!(!a.shortcut_editor(chord, false));
        a.run_shortcut(Menu(NewTab), true);
        assert_eq!(a.workspace().tabs.len(), count);
    }

    #[test]
    fn recording_and_restarting_use_the_same_menu_and_keyboard_binding() {
        const CHILD: &str = "HAYATTY_TEST_SHORTCUT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut a = app();
            a.open_settings();
            a.page = Page::Keys;
            let (x, y) = a.settings_origin();
            let next = Chord::parse("Ctrl+Shift+T").unwrap();
            let old = a.shortcuts.menu_key(NewTab).unwrap();
            let tabs = a.workspace().tabs.len();
            a.click(x + 70, y + TOP + 8);
            assert!(a.shortcut_editor(next, false));
            assert_eq!(a.workspace().tabs.len(), tabs);
            assert!(!a.shortcuts.recording, "{:?}", a.message);
            assert_eq!(a.shortcuts.lookup(old), None);
            assert_eq!(a.shortcuts.menu_key(NewTab), Some(next));
            assert_eq!(app().shortcuts.lookup(next), Some(Menu(NewTab)));
            a.click(x + CLEAR + 5, y + TOP + 8);
            assert_eq!(app().shortcuts.menu_key(NewTab), None);
            a.click(x + RESET + 5, y + TOP + 8);
            assert_eq!(app().shortcuts.menu_key(NewTab), Some(old));
            return;
        }
        let root = std::env::temp_dir().join(format!("hayatty-keys-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("hayatty");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "# keep this\n").unwrap();
        let test = std::thread::current();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test.name().unwrap()])
            .env(CHILD, "1")
            .env(preferences::TEST_CONFIG_HOME, &root)
            .status()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(result.success());
    }
}
