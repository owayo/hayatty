use crate::theme::{Appearance, parse_rgb};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use toml_edit::{Decor, DocumentMut, Item, RawString, Value, value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Setting {
    SingleWindow,
    MatchFolder,
    Restore,
    Confirm,
    ClipboardWrite,
    Sidebar,
    AutoTabWidth,
    Git,
    CursorBlink,
    Case,
    CopyOnSelect,
    #[cfg(windows)]
    PasteCtrlV,
    CopyPrompt,
    Mouse,
    MouseMotion,
    #[cfg(windows)]
    Batch,
    #[cfg(windows)]
    FolderMenu,
    #[cfg(all(windows, feature = "store"))]
    StoreDesktop,
    #[cfg(all(windows, feature = "store"))]
    StoreMenu,
    #[cfg(windows)]
    BundledConpty,
}
pub const SETTINGS: &[(Setting, crate::language::Label)] = &[
    (
        Setting::SingleWindow,
        label!("シングルウィンドウモード", "Single window mode"),
    ),
    (
        Setting::MatchFolder,
        label!(
            "先頭タブと同じフォルダならタブで開く",
            "Open as tab if first tab’s folder matches"
        ),
    ),
    (
        Setting::Restore,
        label!(
            "起動時に前回のワークスペースを復元",
            "Restore workspaces on startup"
        ),
    ),
    (
        Setting::Confirm,
        label!(
            "ワークスペースを閉じる前に確認",
            "Confirm before closing a workspace"
        ),
    ),
    (
        Setting::ClipboardWrite,
        label!(
            "端末からクリップボードへの書き込みを許可",
            "Allow terminal clipboard writes"
        ),
    ),
    (
        Setting::Sidebar,
        label!("起動時にサイドバーを表示", "Show sidebar on startup"),
    ),
    (
        Setting::AutoTabWidth,
        label!("タブ幅を自動調整", "Auto-adjust tab width"),
    ),
    (
        Setting::Git,
        label!(
            "タイトルバーに Git の追加・削除行数を表示",
            "Show Git line changes in title bar"
        ),
    ),
    (
        Setting::CursorBlink,
        label!("カーソルを点滅させる", "Blink the cursor"),
    ),
    (
        Setting::Case,
        label!("フィルタで大文字と小文字を区別", "Case-sensitive filters"),
    ),
    (
        Setting::CopyOnSelect,
        label!("選択した文字を自動でコピー", "Copy on selection"),
    ),
    #[cfg(windows)]
    (
        Setting::PasteCtrlV,
        label!("Ctrl + V で貼り付ける", "Paste with Ctrl + V"),
    ),
    (
        Setting::CopyPrompt,
        label!(
            "コマンドのコピー時にプロンプト記号を付ける",
            "Include prompt when copying commands"
        ),
    ),
    (
        Setting::Mouse,
        label!(
            "端末内のアプリにマウス操作を送る",
            "Send mouse events to terminal apps"
        ),
    ),
    (
        Setting::MouseMotion,
        label!(
            "マウスを動かすだけでアプリに位置を送る",
            "Send pointer motion without clicks"
        ),
    ),
    // The NSIS installer owns the Explorer verbs and restores them on uninstall.
    #[cfg(all(windows, not(feature = "store")))]
    (
        Setting::Batch,
        label!(
            ".bat と .cmd を Hayatty で開く",
            "Open .bat and .cmd in Hayatty"
        ),
    ),
    #[cfg(all(windows, not(feature = "store")))]
    (
        Setting::FolderMenu,
        label!(
            "右クリックに「Hayatty で開く」を追加",
            "Add “Open with Hayatty” to folder menu"
        ),
    ),
    #[cfg(all(windows, feature = "store"))]
    (
        Setting::StoreDesktop,
        label!(
            "デスクトップにショートカットを作成",
            "Create desktop shortcut"
        ),
    ),
    #[cfg(all(windows, feature = "store"))]
    (
        Setting::StoreMenu,
        label!(
            "右クリックに「Hayatty で開く」を追加",
            "Add “Open with Hayatty” to folder menu"
        ),
    ),
    #[cfg(windows)]
    (
        Setting::BundledConpty,
        label!("同梱版の ConPTY を使う", "Use bundled ConPTY"),
    ),
];
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Page {
    #[default]
    General,
    Appearance,
    Fonts,
    Controls,
    Keys,
    Mcp,
    #[cfg(windows)]
    Windows,
}
pub const PAGES: &[(Page, crate::language::Label)] = &[
    (Page::General, label!("一般", "General")),
    (Page::Appearance, label!("外観", "Theme")),
    (Page::Fonts, label!("フォント", "Fonts")),
    (Page::Controls, label!("操作", "Input")),
    (Page::Keys, label!("キー", "Keys")),
    (Page::Mcp, label!("MCP", "MCP")),
    #[cfg(windows)]
    (Page::Windows, label!("Windows 連携", "Windows")),
];
impl Setting {
    pub fn page(self) -> Page {
        match self {
            Self::SingleWindow
            | Self::MatchFolder
            | Self::Restore
            | Self::Confirm
            | Self::ClipboardWrite => Page::General,
            Self::Sidebar | Self::AutoTabWidth | Self::Git | Self::CursorBlink => Page::Appearance,
            Self::Case
            | Self::CopyOnSelect
            | Self::CopyPrompt
            | Self::Mouse
            | Self::MouseMotion => Page::Controls,
            #[cfg(windows)]
            Self::PasteCtrlV => Page::Controls,
            #[cfg(windows)]
            Self::Batch | Self::FolderMenu | Self::BundledConpty => Page::Windows,
            #[cfg(all(windows, feature = "store"))]
            Self::StoreDesktop | Self::StoreMenu => Page::Windows,
        }
    }
}
fn legacy_dir() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::home_dir().map(|p| p.join("Library/Application Support"));
    Ok(base
        .ok_or_else(|| {
            io::Error::other(tr!("設定フォルダがありません", "Settings folder not found"))
        })?
        .join("Hayatty"))
}

// A developer may already have XDG_CONFIG_HOME set. Only tests that explicitly
// start a child with a temporary directory may read or write saved settings.
#[cfg(test)]
pub(crate) const TEST_CONFIG_HOME: &str = "HAYATTY_TEST_CONFIG_HOME";

#[cfg(test)]
pub fn settings_dir() -> io::Result<PathBuf> {
    std::env::var_os(TEST_CONFIG_HOME)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("hayatty"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "no test settings directory",
            )
        })
}

#[cfg(not(test))]
pub fn settings_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".config")))
        .ok_or_else(|| {
            io::Error::other(tr!("設定フォルダがありません", "Settings folder not found"))
        })?;
    Ok(base.join("hayatty"))
}

fn key_name(key: Setting) -> Option<&'static str> {
    Some(match key {
        Setting::SingleWindow => "single-window",
        Setting::MatchFolder => "match-first-tab-folder",
        Setting::Restore => "restore-workspaces",
        Setting::Confirm => "confirm-workspace-close",
        Setting::Sidebar => "show-sidebar",
        Setting::AutoTabWidth => "auto-tab-width",
        Setting::Git => "show-git-diff",
        Setting::CursorBlink => "cursor-blink",
        Setting::Case => "case-sensitive",
        Setting::CopyOnSelect => "copy-on-select",
        #[cfg(windows)]
        Setting::PasteCtrlV => "paste-with-ctrl-v",
        Setting::ClipboardWrite => "clipboard-write",
        Setting::CopyPrompt => "copy-prompt-symbol",
        Setting::Mouse => "mouse-reporting",
        Setting::MouseMotion => "mouse-motion",
        #[cfg(windows)]
        Setting::Batch | Setting::FolderMenu => return None,
        #[cfg(all(windows, feature = "store"))]
        Setting::StoreDesktop | Setting::StoreMenu => return None,
        #[cfg(windows)]
        Setting::BundledConpty => "bundled-conpty",
    })
}
fn initial(key: Setting) -> bool {
    #[cfg(all(windows, feature = "store"))]
    if crate::store::kind(key).is_some() {
        // The actual state is queried on entry to the Windows page.
        return false;
    }
    !matches!(
        key,
        Setting::Case | Setting::MatchFolder | Setting::Restore | Setting::MouseMotion
    )
}
fn set_value(doc: &mut DocumentMut, key: &str, new: impl Into<Value>) {
    let mut new = new.into();
    if let Some(old) = doc.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    doc[key] = Item::Value(new);
}

fn raw(text: Option<&RawString>) -> &str {
    text.and_then(RawString::as_str).unwrap_or_default()
}

fn prepend(decor: &mut Decor, comments: &str) {
    decor.set_prefix(format!("{comments}{}", raw(decor.prefix())));
}

fn remove_value(doc: &mut DocumentMut, key: &str) {
    let Some(index) = doc.iter().position(|(name, _)| name == key) else {
        return;
    };
    let Some((key, item)) = doc.remove_entry(key) else {
        return;
    };
    let mut comments = raw(key.leaf_decor().prefix()).to_owned();
    if let Some(value) = item.as_value() {
        let suffix = raw(value.decor().suffix());
        if suffix.contains('#') {
            comments.push_str(suffix.trim_start());
            comments.push('\n');
        }
    }
    if !comments.contains('#') {
        return;
    }
    // Leave the comments at the same position, even for the first or last key.
    if let Some((mut next, item)) = doc.iter_mut().nth(index) {
        if let Some(table) = item.as_table_mut() {
            prepend(table.decor_mut(), &comments);
        } else {
            prepend(next.leaf_decor_mut(), &comments);
        }
        return;
    }
    comments.push_str(raw(Some(doc.trailing())));
    doc.set_trailing(comments);
}

const COLORS: [&str; 3] = ["custom-background", "custom-foreground", "custom-accent"];
fn write_theme(doc: &mut DocumentMut, theme: Appearance) {
    set_value(doc, "theme", theme.selected.id);
    if let Some(custom) = theme.custom {
        for (key, color) in COLORS.into_iter().zip(custom.components()) {
            set_value(doc, key, format!("#{color:06X}"));
        }
    }
}
const CURSOR_COLOR: &str = "cursor-color";
fn write_cursor_color(doc: &mut DocumentMut, color: Option<u32>) {
    if let Some(color) = color {
        set_value(doc, CURSOR_COLOR, format!("#{color:06X}"));
    } else {
        remove_value(doc, CURSOR_COLOR);
    }
}
const DEFAULT_UI_SIZE: i64 = 14;
pub(crate) const DEFAULT_TERMINAL_SIZE: i64 = 13;
const UI_RANGE: std::ops::RangeInclusive<i64> = 12..=18;
pub(crate) const TERMINAL_RANGE: std::ops::RangeInclusive<i64> = 10..=24;

fn migrate(old: &Path) -> DocumentMut {
    let mut doc = DocumentMut::new();
    for &(key, _) in SETTINGS {
        if let Some(name) = key_name(key) {
            let on = fs::read_to_string(old.join(name))
                .ok()
                .and_then(|s| s.trim().parse::<bool>().ok())
                .unwrap_or_else(|| initial(key));
            doc[name] = value(on);
        }
    }
    let font = fs::read_to_string(old.join("ui-font")).unwrap_or_default();
    let mut lines = font.lines();
    doc["ui-font"] = value(lines.next().unwrap_or(DEFAULT_FONT));
    doc["ui-font-size"] = value(
        lines
            .next()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(DEFAULT_UI_SIZE)
            .clamp(*UI_RANGE.start(), *UI_RANGE.end()),
    );
    doc["terminal-font-size"] = value(DEFAULT_TERMINAL_SIZE);
    let theme = fs::read_to_string(old.join("ui-theme")).unwrap_or_default();
    write_theme(&mut doc, Appearance::decode(&theme));
    doc
}

pub(crate) fn config() -> io::Result<DocumentMut> {
    load_config(
        &settings_dir()?,
        || Ok(migrate(&legacy_dir()?)),
        !cfg!(test),
    )
}

pub(crate) fn config_syntax_message() -> &'static str {
    tr!(
        "config.toml の書式と UTF-8 を確認してください。",
        "Check config.toml syntax and UTF-8 encoding."
    )
}

fn load_config(
    dir: &Path,
    initial: impl FnOnce() -> io::Result<DocumentMut>,
    create: bool,
) -> io::Result<DocumentMut> {
    let file = dir.join("config.toml");
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, config_syntax_message());
    let read = || {
        fs::read_to_string(&file).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                invalid()
            } else {
                e
            }
        })
    };
    let text = match read() {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let doc = initial()?;
            if !create {
                return Ok(doc);
            }
            fs::create_dir_all(dir)?;
            // Publish only a complete file, without replacing a concurrent launch's config.
            let temp = write_config_temp(&file, &doc.to_string())?;
            let result = fs::hard_link(&temp, &file).or_else(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
                // Some removable and network volumes do not support hard links.
                use std::io::Write;
                fs::File::create_new(&file)?.write_all(doc.to_string().as_bytes())
            });
            let _ = fs::remove_file(temp);
            match result {
                Ok(()) => return Ok(doc),
                // A dangling symlink also occupies the name. Retry the read only once.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read()?,
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    };
    text.parse().map_err(|_| invalid())
}

fn write_config_temp(file: &Path, text: &str) -> io::Result<PathBuf> {
    let id = getrandom::u64().map_err(io::Error::other)?;
    let temp = file.with_file_name(format!(".config.{id:016x}.tmp"));
    write_temp(temp, text.as_bytes())
}

pub(crate) fn write_temp(temp: PathBuf, data: &[u8]) -> io::Result<PathBuf> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.create_new(true).write(true).open(&temp)?;
    if let Err(error) = output.write_all(data) {
        drop(output);
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

fn edit(change: impl FnOnce(&mut DocumentMut)) -> io::Result<()> {
    let mut doc = config()?;
    change(&mut doc);
    save_config(&doc)
}
pub(crate) fn save_config(doc: &DocumentMut) -> io::Result<()> {
    save_config_at(&settings_dir()?.join("config.toml"), doc)
}

fn save_config_at(path: &Path, doc: &DocumentMut) -> io::Result<()> {
    // Resolve the whole chain before choosing the directory for the atomic replacement.
    let file = path.canonicalize()?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // toml_edit normalizes line endings. Detect the existing style only when saving.
    use io::BufRead;
    let mut first_line = String::new();
    io::BufReader::new(fs::File::open(&file)?).read_line(&mut first_line)?;
    let mut text = doc.to_string();
    if first_line.ends_with("\r\n") {
        text = text.replace('\n', "\r\n");
    }
    let temp = write_config_temp(&file, &text)?;
    let result = replace_config(&temp, &file, metadata);
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn replace_config(temp: &Path, file: &Path, _metadata: fs::Metadata) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = _metadata.permissions().mode() & 0o777;
        fs::set_permissions(temp, fs::Permissions::from_mode(mode))?;
    }
    fs::rename(temp, file)
}

/// One read per window. Keep the error as well as the defaults so that a
/// failed read never looks like a request to discard a saved session.
pub(crate) struct StartupConfig {
    pub doc: DocumentMut,
    pub error: Option<io::ErrorKind>,
}

impl StartupConfig {
    pub fn load() -> Self {
        match config() {
            Ok(doc) => Self { doc, error: None },
            Err(e) => Self {
                doc: DocumentMut::new(),
                error: Some(e.kind()),
            },
        }
    }

    pub fn single_window(&self) -> bool {
        read_from(&self.doc, Setting::SingleWindow)
    }
}

/// 設定画面の表示など、操作のたびに読み直す。
pub fn snapshot() -> DocumentMut {
    config().unwrap_or_default()
}

pub const DEFAULT_SIDEBAR_WIDTH: i32 = 228;
pub const MIN_SIDEBAR_WIDTH: i32 = 160;
const SIDEBAR_WIDTH: &str = "sidebar-width";

pub fn sidebar_width(doc: &DocumentMut) -> i32 {
    doc.get(SIDEBAR_WIDTH)
        .and_then(|item| item.as_integer())
        .and_then(|n| i32::try_from(n).ok())
        .filter(|&n| n >= MIN_SIDEBAR_WIDTH)
        .unwrap_or(DEFAULT_SIDEBAR_WIDTH)
}

pub fn save_sidebar_width(width: i32) -> io::Result<()> {
    edit(|doc| set_value(doc, SIDEBAR_WIDTH, i64::from(width)))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceName {
    #[default]
    Repository,
    Directory,
    Number,
}

impl WorkspaceName {
    const KEY: &str = "workspace-name";

    pub fn read(doc: &DocumentMut) -> Self {
        match doc.get(Self::KEY).and_then(Item::as_str) {
            Some("directory") => Self::Directory,
            Some("number") => Self::Number,
            _ => Self::Repository,
        }
    }

    pub fn save(self) -> io::Result<()> {
        let value = match self {
            Self::Repository => "repository",
            Self::Directory => "directory",
            Self::Number => "number",
        };
        edit(|doc| set_value(doc, Self::KEY, value))
    }
}

const SIZE_KEY: &str = "window-sizes";
pub const SIZE_LIMIT: usize = 100;

fn window_sizes(doc: &DocumentMut) -> Option<Vec<(i32, i32)>> {
    let Some(item) = doc.get(SIZE_KEY) else {
        return Some(vec![(80, 24), (100, 30), (120, 36), (132, 43), (160, 48)]);
    };
    let list = item.as_array()?;
    if list.len() > SIZE_LIMIT {
        return None;
    }
    let mut sizes = Vec::with_capacity(list.len());
    for entry in list {
        let (cols, rows) = entry.as_str()?.split_once('x')?;
        let size = (cols.parse().ok()?, rows.parse().ok()?);
        if !matches!(size, (8..=1000, 2..=500)) || sizes.contains(&size) {
            return None;
        }
        sizes.push(size);
    }
    Some(sizes)
}

pub fn load_sizes() -> Option<Vec<(i32, i32)>> {
    window_sizes(&config().ok()?)
}

#[derive(Clone, Copy)]
pub struct Scrollback {
    pub per_terminal: usize,
    pub total: usize,
}

pub fn scrollback(doc: &DocumentMut) -> Scrollback {
    let bytes = |name: &str| {
        doc.get("scrollback")?
            .get(name)?
            .as_str()?
            .strip_suffix("MiB")?
            .trim()
            .parse::<usize>()
            .ok()?
            .checked_mul(1024 * 1024)
            .filter(|n| *n > 0)
    };
    Scrollback {
        per_terminal: bytes("limit-per-terminal")
            .unwrap_or(hayatty_vt::history::DEFAULT_BUDGET_BYTES),
        total: bytes("limit-total").unwrap_or(256 * 1024 * 1024),
    }
}

fn set_sizes(doc: &mut DocumentMut, sizes: &[(i32, i32)]) {
    let Some(mut previous) = window_sizes(doc) else {
        return;
    };
    if !doc.contains_key(SIZE_KEY) {
        doc[SIZE_KEY] = value(toml_edit::Array::new());
    }
    let Some(list) = doc[SIZE_KEY].as_array_mut() else {
        return;
    };
    // The picker appends, replaces or removes one entry. Preserve untouched literals.
    for i in (0..list.len()).rev() {
        if list.len() > sizes.len() && !sizes.contains(&previous[i]) {
            previous.remove(i);
            let old = list.remove(i);
            let comments = format!("{}{}", raw(old.decor().prefix()), raw(old.decor().suffix()));
            if comments.contains('#') {
                if let Some(next) = list.get_mut(i) {
                    prepend(next.decor_mut(), &comments);
                } else {
                    list.set_trailing(format!("{comments}{}", raw(Some(list.trailing()))));
                }
            }
        }
    }
    if list.is_empty() {
        list.set_trailing_comma(false);
    }
    for (i, (cols, rows)) in sizes.iter().enumerate() {
        if i >= list.len() {
            list.push(format!("{cols}x{rows}"));
        } else if previous[i] != (*cols, *rows) {
            list.replace(i, format!("{cols}x{rows}"));
        }
    }
}

pub fn save_sizes(previous: &[(i32, i32)], sizes: &[(i32, i32)]) -> Result<(), &'static str> {
    let mut doc = config().map_err(|_| tr!("設定を読み込めません", "Could not read settings"))?;
    if window_sizes(&doc).as_deref() != Some(previous) {
        return Err(tr!("一覧を開き直してください", "Reopen the list"));
    }
    set_sizes(&mut doc, sizes);
    save_config(&doc).map_err(|_| tr!("一覧を保存できません", "Could not save list"))
}
pub fn load_theme(doc: &DocumentMut) -> Appearance {
    let text = |k: &str| doc.get(k).and_then(Item::as_str).unwrap_or("");
    Appearance {
        cursor: parse_rgb(text(CURSOR_COLOR)),
        ..Appearance::decode(&format!(
            "{} {} {} {}",
            text("theme"),
            text(COLORS[0]),
            text(COLORS[1]),
            text(COLORS[2])
        ))
    }
}
pub fn save_theme(theme: Appearance) -> io::Result<()> {
    edit(|doc| {
        if theme.selected.id == "custom" {
            write_theme(doc, theme);
        } else {
            set_value(doc, "theme", theme.selected.id);
        }
    })
}
pub fn save_cursor_color(color: Option<u32>) -> io::Result<()> {
    edit(|doc| write_cursor_color(doc, color))
}
pub fn read(key: Setting) -> bool {
    read_from(&snapshot(), key)
}
pub fn read_from(doc: &DocumentMut, key: Setting) -> bool {
    #[cfg(windows)]
    if key == Setting::Batch {
        return crate::associations::enabled();
    }
    #[cfg(windows)]
    if key == Setting::FolderMenu {
        return crate::associations::folder_menu_enabled();
    }
    key_name(key)
        .and_then(|name| doc.get(name)?.as_bool())
        .unwrap_or_else(|| initial(key))
}
pub fn save(key: Setting, on: bool) -> io::Result<()> {
    #[cfg(windows)]
    if key == Setting::FolderMenu {
        return crate::associations::set_folder_menu(on);
    }
    let name = key_name(key)
        .ok_or_else(|| io::Error::other(tr!("Windows の設定です。", "Windows setting only.")))?;
    edit(|doc| set_value(doc, name, on))
}
pub fn save_language(choice: crate::language::Choice) -> io::Result<()> {
    edit(|doc| set_value(doc, crate::language::KEY, choice.key()))
}

pub fn init_language() {
    // Early diagnostics and --help should never create or migrate settings.
    let config = settings_dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join("config.toml")).ok())
        .and_then(|text| text.parse().ok())
        .unwrap_or_default();
    crate::language::Choice::read(&config).apply();
}

pub fn confirm_close() -> bool {
    read(Setting::Confirm)
}

pub const DEFAULT_FONT: &str = if cfg!(windows) {
    "Yu Gothic UI"
} else {
    "システム標準"
};
pub const FONT_ROWS: usize = 7;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontTarget {
    Ui,
    Japanese,
    Latin,
}
impl FontTarget {
    fn key(self) -> &'static str {
        match self {
            Self::Ui => "ui-font",
            Self::Japanese => "terminal-font-japanese",
            Self::Latin => "terminal-font-latin",
        }
    }
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Ui => DEFAULT_FONT,
            #[cfg(windows)]
            Self::Japanese => crate::platform::terminal_faces().1,
            #[cfg(windows)]
            Self::Latin => crate::platform::terminal_faces().0,
            #[cfg(target_os = "macos")]
            Self::Japanese => DEFAULT_FONT,
            #[cfg(target_os = "macos")]
            Self::Latin => crate::platform::bundled_fonts::default_latin(),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Ui => tr!("UI 書体", "UI font"),
            Self::Japanese => tr!("日本語", "Japanese"),
            Self::Latin => tr!("英数字", "Latin"),
        }
    }
}

pub struct FontMenu {
    pub target: FontTarget,
    pub list: Vec<String>,
    pub query: String,
    pub results: Vec<usize>,
    pub first: usize,
    pub active: usize,
}

impl FontMenu {
    fn new(target: FontTarget, mut list: Vec<String>, selected: &str) -> Self {
        let default = target.default_name();
        list.retain(|s| {
            !s.is_empty()
                && !s.starts_with(['@', '.'])
                && s != default
                && !(default == "BIZ UDGothic" && s == "BIZ UDゴシック")
        });
        list.sort_unstable();
        list.dedup();
        list.insert(0, default.into());
        let active = list.iter().position(|f| f == selected).unwrap_or(0);
        Self {
            target,
            query: String::new(),
            results: (0..list.len()).collect(),
            first: active.min(list.len().saturating_sub(FONT_ROWS)),
            active,
            list,
        }
    }
    pub fn input(&mut self, text: &str) {
        if matches!(text, "\x08" | "\x7f") {
            self.query.pop();
        } else {
            self.query.extend(
                text.chars()
                    .filter(|c| !c.is_control())
                    .take(64usize.saturating_sub(self.query.chars().count())),
            );
        }
        let query = self.query.trim().as_bytes();
        let matches = |s: &str| {
            query.is_empty()
                || s.as_bytes()
                    .windows(query.len())
                    .any(|w| w.eq_ignore_ascii_case(query))
        };
        self.results.clear();
        self.results
            .extend(self.list.iter().enumerate().filter_map(|(i, s)| {
                (matches(s) || (s == "BIZ UDGothic" && matches("BIZ UDゴシック"))).then_some(i)
            }));
        self.first = 0;
        self.active = 0;
    }
    pub fn step(&mut self, delta: isize) {
        self.active = self
            .active
            .saturating_add_signed(delta)
            .min(self.results.len().saturating_sub(1));
        self.first = self
            .first
            .min(self.active)
            .max((self.active + 1).saturating_sub(FONT_ROWS));
    }
}

fn font_from_config(doc: &DocumentMut, target: FontTarget) -> Option<String> {
    doc.get(target.key())
        .and_then(Item::as_str)
        .filter(|name| {
            !name.trim().is_empty() && name.len() < 256 && !name.contains(char::is_control)
        })
        .map(str::to_owned)
}

#[cfg(target_os = "macos")]
const PREFER_BUNDLED: &str = "prefer-bundled-fonts";
#[cfg(target_os = "macos")]
pub fn prefer_bundled_fonts(doc: &DocumentMut) -> bool {
    doc.get(PREFER_BUNDLED)
        .and_then(Item::as_bool)
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn write_prefer_bundled(doc: &mut DocumentMut, on: bool) {
    if on {
        set_value(doc, PREFER_BUNDLED, true);
    } else {
        remove_value(doc, PREFER_BUNDLED);
    }
}

fn reset_terminal_fonts(doc: &mut DocumentMut) {
    remove_value(doc, FontTarget::Japanese.key());
    remove_value(doc, FontTarget::Latin.key());
    #[cfg(target_os = "macos")]
    write_prefer_bundled(doc, false);
    set_value(doc, "terminal-font-size", DEFAULT_TERMINAL_SIZE);
}

pub struct Fonts {
    #[cfg(target_os = "macos")]
    pub symbols: crate::symbol_fonts::SymbolFonts,
    #[cfg(target_os = "macos")]
    pub prefer_bundled: bool,
    #[cfg(target_os = "macos")]
    measured_width: std::cell::Cell<Option<(i32, i32)>>,
    pub family: String,
    pub size: i32,
    pub terminal_size: i32,
    japanese: Option<String>,
    latin: Option<String>,
    pub menu: Option<Box<FontMenu>>,
}
impl Fonts {
    #[cfg(test)]
    pub fn defaults() -> Self {
        Self::from_config(&DocumentMut::new())
    }

    pub fn load(doc: &DocumentMut) -> Self {
        let mut fonts = Self::from_config(doc);
        #[cfg(target_os = "macos")]
        crate::platform::bundled_fonts::prefer(fonts.prefer_bundled);
        // 他の OS で保存した名前も設定ファイルに残し、この起動時だけ既定に戻す。
        #[cfg(windows)]
        if fonts.family != DEFAULT_FONT && !crate::platform::installed(&fonts.family) {
            fonts.family = DEFAULT_FONT.into();
        }
        for name in [&mut fonts.japanese, &mut fonts.latin] {
            if name
                .as_deref()
                .is_some_and(|s| !crate::platform::installed(s))
            {
                *name = None;
            }
        }
        fonts
    }
    pub fn ui_font(doc: &DocumentMut) -> (String, i32) {
        let family = font_from_config(doc, FontTarget::Ui).unwrap_or_else(|| DEFAULT_FONT.into());
        let size = doc
            .get("ui-font-size")
            .and_then(Item::as_integer)
            .unwrap_or(DEFAULT_UI_SIZE)
            .clamp(*UI_RANGE.start(), *UI_RANGE.end()) as i32;
        (family, size)
    }
    fn from_config(doc: &DocumentMut) -> Self {
        let (family, size) = Self::ui_font(doc);
        let terminal_size =
            doc.get("terminal-font-size")
                .and_then(Item::as_integer)
                .unwrap_or(DEFAULT_TERMINAL_SIZE)
                .clamp(*TERMINAL_RANGE.start(), *TERMINAL_RANGE.end()) as i32;
        Self {
            #[cfg(target_os = "macos")]
            symbols: crate::symbol_fonts::SymbolFonts::from_config(doc),
            #[cfg(target_os = "macos")]
            prefer_bundled: prefer_bundled_fonts(doc),
            #[cfg(target_os = "macos")]
            measured_width: std::cell::Cell::new(None),
            family,
            size,
            terminal_size,
            japanese: font_from_config(doc, FontTarget::Japanese),
            latin: font_from_config(doc, FontTarget::Latin),
            menu: None,
        }
    }
    pub fn cell_width(&self) -> i32 {
        let default = (self.terminal_size * 3 + 2) / 5;
        #[cfg(target_os = "macos")]
        {
            if let Some((size, width)) = self.measured_width.get()
                && size == self.terminal_size
            {
                return width;
            }
            let width = crate::platform::terminal_cell_width(
                self.name(FontTarget::Latin),
                self.terminal_size,
            )
            .unwrap_or(default);
            self.measured_width.set(Some((self.terminal_size, width)));
            width
        }
        #[cfg(not(target_os = "macos"))]
        {
            default
        }
    }
    pub fn line_height(&self) -> i32 {
        // 全角を正方形にし、点字の 2 列 × 4 行も縦横を同じ間隔にする。
        self.cell_width() * 2
    }
    pub fn change_terminal_size(&mut self, delta: i32) -> io::Result<()> {
        let size = i64::from(self.terminal_size + delta)
            .clamp(*TERMINAL_RANGE.start(), *TERMINAL_RANGE.end());
        edit(|doc| set_value(doc, "terminal-font-size", size))?;
        self.terminal_size = size as i32;
        Ok(())
    }
    pub fn name(&self, target: FontTarget) -> &str {
        match target {
            FontTarget::Ui => &self.family,
            FontTarget::Japanese => self
                .japanese
                .as_deref()
                .unwrap_or_else(|| target.default_name()),
            FontTarget::Latin => self
                .latin
                .as_deref()
                .unwrap_or_else(|| target.default_name()),
        }
    }
    /// この名前を同梱版で描いているか。OS の版と名前が同じなので、画面では印を付けて区別する。
    pub fn bundled(&self, target: FontTarget, name: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            target == FontTarget::Latin && crate::platform::bundled_fonts::in_use(name)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (target, name);
            false
        }
    }
    pub fn open(&mut self, target: FontTarget) {
        self.menu = Some(Box::new(FontMenu::new(
            target,
            crate::platform::fonts(target),
            self.name(target),
        )));
    }
    pub fn choose(&mut self, index: usize) -> io::Result<()> {
        let Some(menu) = self.menu.take() else {
            return Ok(());
        };
        let Some(family) = menu.list.get(index) else {
            return Ok(());
        };
        let target = menu.target;
        edit(|doc| {
            if index == 0 {
                remove_value(doc, target.key());
            } else {
                set_value(doc, target.key(), family);
            }
        })?;
        match target {
            FontTarget::Ui => self.family.clone_from(family),
            FontTarget::Japanese => self.japanese = (index != 0).then(|| family.clone()),
            FontTarget::Latin => {
                self.latin = (index != 0).then(|| family.clone());
                #[cfg(target_os = "macos")]
                self.measured_width.set(None);
            }
        }
        Ok(())
    }
    pub fn reset_terminal(&mut self) -> io::Result<()> {
        edit(reset_terminal_fonts)?;
        self.japanese = None;
        self.latin = None;
        self.terminal_size = DEFAULT_TERMINAL_SIZE as i32;
        #[cfg(target_os = "macos")]
        self.use_bundled(false);
        Ok(())
    }
    #[cfg(target_os = "macos")]
    pub fn set_prefer_bundled(&mut self, on: bool) -> io::Result<()> {
        edit(|doc| write_prefer_bundled(doc, on))?;
        self.use_bundled(on);
        Ok(())
    }
    // 名前と大きさが同じでも、版が変われば字形とセル幅が変わり得る。
    #[cfg(target_os = "macos")]
    fn use_bundled(&mut self, on: bool) {
        self.prefer_bundled = on;
        self.symbols.prefer_bundled(on);
        crate::platform::bundled_fonts::prefer(on);
        self.measured_width.set(None);
    }
    pub fn change_ui_size(&mut self, delta: i32) -> io::Result<()> {
        let size = i64::from(self.size + delta).clamp(*UI_RANGE.start(), *UI_RANGE.end());
        edit(|doc| set_value(doc, "ui-font-size", size))?;
        self.size = size as i32;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn test_settings(tag: &str) -> Option<PathBuf> {
    // Only the child reads these settings. Other tests may run concurrently.
    const CHILD: &str = "HAYATTY_TEST_SESSION_DIR";
    let Some(dir) = std::env::var_os(CHILD) else {
        let root = std::env::temp_dir().join(format!("hayatty-{tag}-{}", std::process::id()));
        let dir = root.join("hayatty");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("config.toml"), "restore-workspaces = true\n").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, &dir)
            .env(TEST_CONFIG_HOME, &root)
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(output.status.success(), "{output:?}");
        return None;
    };
    let dir = PathBuf::from(dir);
    assert_eq!(settings_dir().unwrap(), dir);
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_to_a_preset_preserves_and_reloads_external_custom_colors() {
        let Some(dir) = test_settings("colors") else {
            return;
        };
        let stale = Appearance::decode("blue #000000 #ffffff #ff0000");
        let latest = Appearance::decode("custom #123456 #abcdef #00ff00");
        let mut app = crate::app::tests::app();
        app.appearance = stale;
        for manual in [false, true] {
            if manual {
                fs::write(dir.join("config.toml"), "theme = 'custom'\ncustom-background = '#123456'\ncustom-foreground = '#abcdef'\ncustom-accent = '#00ff00' # edited\n").unwrap();
            } else {
                save_theme(latest).unwrap();
            }
            save_theme(stale).unwrap();
            let doc = config().unwrap();
            assert_eq!(doc["theme"].as_str(), Some("blue"));
            assert_eq!(load_theme(&doc).custom, latest.custom);
            if manual {
                assert!(doc.to_string().contains("'#00ff00' # edited"));
            }
        }
        app.open_settings();
        app.page = Page::Appearance;
        let (x, y) = app.settings_origin();
        app.click(x + 425, y + crate::app::THEME_Y + 15);
        assert_eq!(app.colors().components(), latest.selected.components());
    }

    #[test]
    fn malformed_toml_and_non_utf8_report_the_same_actionable_error() {
        let dir =
            std::env::temp_dir().join(format!("hayatty-invalid-{}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        for bytes in [
            b"cursor-color = #FF8000".as_slice(),
            b"# \x82\xa0",
            b"\xff\xfe#\0",
        ] {
            fs::write(dir.join("config.toml"), bytes).unwrap();
            let err = load_config(&dir, || unreachable!(), false).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(err.to_string(), config_syntax_message());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dangling_config_link_does_not_restart_migration() {
        let dir = std::env::temp_dir().join(format!("hayatty-link-{}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("config.toml");
        std::os::unix::fs::symlink("missing.toml", &file).unwrap();
        let result = load_config(&dir, || Ok(DocumentMut::new()), true);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_link(&file).unwrap(), Path::new("missing.toml"));
        assert!(!dir.join("missing.toml").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_first_launches_read_the_same_complete_config() {
        let dir = std::env::temp_dir().join(format!("hayatty-first-{}", getrandom::u64().unwrap()));
        let ready = std::sync::Barrier::new(2);
        let launch = |id: i64| {
            load_config(
                &dir,
                || {
                    let mut doc = DocumentMut::new();
                    doc["id"] = value(id);
                    ready.wait();
                    Ok(doc)
                },
                true,
            )
            .unwrap()["id"]
                .as_integer()
                .unwrap()
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| launch(1));
            let second = launch(2);
            assert_eq!(first.join().unwrap(), second);
        });
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saving_follows_relative_links_and_leaves_broken_links_alone() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("hayatty-save-{}", getrandom::u64().unwrap()));
        let target = dir.join("dotfiles/settings.toml");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let file = dir.join("config.toml");
        symlink("current", &file).unwrap();
        symlink("dotfiles/settings.toml", dir.join("current")).unwrap();
        let doc: DocumentMut = "single-window = true".parse().unwrap();
        assert!(save_config_at(&file, &doc).is_err());
        assert!(!target.exists());
        fs::write(&target, "single-window = false").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        save_config_at(&file, &doc).unwrap();
        assert_eq!(fs::read_link(&file).unwrap(), Path::new("current"));
        assert!(dir.join("current").is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), doc.to_string());
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(dir.join("dotfiles")).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_width_is_independent_of_visibility_and_rejects_invalid_values() {
        for setting in [
            "",
            "sidebar-width = 159",
            "sidebar-width = 'wide'",
            "sidebar-width = 4294967296",
        ] {
            let doc = setting.parse().unwrap();
            assert_eq!(sidebar_width(&doc), DEFAULT_SIDEBAR_WIDTH);
        }
        let doc = "show-sidebar = false\nsidebar-width = 342".parse().unwrap();
        assert_eq!(sidebar_width(&doc), 342);
        assert!(!read_from(&doc, Setting::Sidebar));
    }

    #[test]
    fn edits_keep_comments_unknown_keys_order_and_crlf() {
        let dir =
            std::env::temp_dir().join(format!("hayatty-comments-{}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("config.toml");
        let original = "\
# heading
cursor-color = 'blue' # cursor
bundled-conpty = true # Windows
ui-font-size = 14 # user interface
unknown = 'unchanged'
# Japanese
terminal-font-japanese = 'Example' # font
terminal-font-latin = 'Latin'
terminal-font-size = 20 # points
window-sizes = [
    '80x24', # small
    '100x30', # large
] # list
# end
";
        fs::write(&file, original.replace('\n', "\r\n")).unwrap();
        let mut doc: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        set_value(&mut doc, "bundled-conpty", false);
        set_value(&mut doc, "ui-font-size", 15);
        write_cursor_color(&mut doc, None);
        reset_terminal_fonts(&mut doc);
        for sizes in [
            &[(80, 24), (100, 30), (120, 36)][..],
            &[(80, 24), (99, 31), (120, 36)],
            &[(80, 24), (120, 36)],
            &[],
        ] {
            set_sizes(&mut doc, sizes);
            save_config_at(&file, &doc).unwrap();
            let text = fs::read_to_string(&file).unwrap();
            assert!(!text.replace("\r\n", "").contains(['\r', '\n']));
            assert!(text.starts_with("# heading\r\n# cursor\r\nbundled-conpty = false # Windows\r\nui-font-size = 15 # user interface\r\nunknown = 'unchanged'"), "{text}");
            for marker in [
                "# Japanese",
                "# font",
                "# points",
                "# small",
                "# large",
                "# list",
                "# end",
            ] {
                assert_eq!(text.matches(marker).count(), 1, "{text}");
            }
            doc = text.parse().unwrap();
            assert_eq!(window_sizes(&doc).unwrap(), sizes);
        }
        fs::remove_dir_all(dir).unwrap();
        let mut last: DocumentMut = "# header\ncursor-color = 'red' # note\n# tail\n"
            .parse()
            .unwrap();
        write_cursor_color(&mut last, None);
        assert_eq!(last.to_string(), "# header\n# note\n# tail\n");
    }

    #[test]
    fn window_presets_round_trip_without_overwriting_other_settings() {
        let mut doc: DocumentMut = "# other settings\nsidebar = true\n".parse().unwrap();
        assert_eq!(window_sizes(&doc).unwrap()[0], (80, 24));
        for sizes in [vec![(88, 29), (128, 37)], vec![]] {
            set_sizes(&mut doc, &sizes);
            let stored = doc.to_string();
            assert!(stored.starts_with("# other settings\nsidebar = true"));
            doc = stored.parse().unwrap();
            assert_eq!(window_sizes(&doc), Some(sizes));
        }
        for invalid in [
            r#"["80x24", "80x24"]"#,
            r#"["0x100"]"#,
            r#"["20x501"]"#,
            "[1]",
            "false",
        ] {
            let doc = format!("window-sizes = {invalid}").parse().unwrap();
            assert!(window_sizes(&doc).is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn preferring_bundled_fonts_is_optional_and_part_of_the_terminal_reset() {
        for (stored, on) in [
            ("", false),
            ("prefer-bundled-fonts = false", false),
            ("prefer-bundled-fonts = true", true),
            ("prefer-bundled-fonts = 'true'", false),
        ] {
            let fonts = Fonts::from_config(&stored.parse().unwrap());
            assert_eq!(fonts.prefer_bundled, on, "{stored}");
        }
        let original = "# fonts\ntheme = \"blue\"\n\n[scrollback]\nlimit-total = \"64 MiB\"\n";
        let mut doc: DocumentMut = original.parse().unwrap();
        write_prefer_bundled(&mut doc, true);
        doc = doc.to_string().parse().unwrap();
        assert!(prefer_bundled_fonts(&doc));
        write_prefer_bundled(&mut doc, false);
        assert_eq!(doc.to_string(), original);
        write_prefer_bundled(&mut doc, true);
        reset_terminal_fonts(&mut doc);
        assert!(!prefer_bundled_fonts(&doc));
        assert_eq!(doc["theme"].as_str(), Some("blue"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn changing_the_font_source_measures_the_cell_again() {
        let mut fonts = Fonts::defaults();
        let width = fonts.cell_width();
        fonts.measured_width.set(Some((fonts.terminal_size, 99)));
        assert_eq!(fonts.cell_width(), 99);
        for on in [true, false] {
            fonts.use_bundled(on);
            assert_eq!((fonts.prefer_bundled, fonts.cell_width()), (on, width));
        }
        assert!(!fonts.bundled(FontTarget::Ui, "FiraCode-Regular"));
        assert!(!fonts.bundled(FontTarget::Latin, "Menlo"));
    }

    #[test]
    fn cursor_color_is_optional_and_independent_of_the_theme() {
        let plum = crate::theme::by_id("plum");
        for (stored, color) in [
            ("", None),
            ("cursor-color = '#ff8000'", Some(0xff8000)),
            ("cursor-color = '00AAFF'", Some(0x00aaff)),
            ("cursor-color = '#000000'", Some(0)),
            ("cursor-color = ''", None),
            ("cursor-color = 'orange'", None),
            ("cursor-color = '#ff80'", None),
            ("cursor-color = 16744448", None),
            ("cursor-color = { light = '#ff8000' }", None),
        ] {
            let doc = format!("theme = 'plum'\n{stored}\n").parse().unwrap();
            let appearance = load_theme(&doc);
            assert_eq!(appearance.cursor, color, "{stored}");
            assert_eq!(appearance.cursor_color(), color.unwrap_or(plum.accent));
            assert_eq!(appearance.selected, *plum);
        }

        let original = "# colors\ntheme = \"light\"\n\n[scrollback]\nlimit-total = \"64 MiB\"\n";
        let mut doc: DocumentMut = original.parse().unwrap();
        write_cursor_color(&mut doc, Some(0x00aaff));
        write_theme(&mut doc, Appearance::decode("plum"));
        doc = doc.to_string().parse().unwrap();
        assert_eq!(load_theme(&doc).cursor, Some(0x00aaff));
        assert_eq!(load_theme(&doc).selected, *plum);
        write_theme(&mut doc, Appearance::decode("light"));
        write_cursor_color(&mut doc, None);
        assert_eq!(doc.to_string(), original);

        // テーマを選び直しても、手で書いた値には触らない。
        doc[CURSOR_COLOR] = value("orange");
        write_theme(&mut doc, Appearance::decode("blue"));
        assert_eq!(doc[CURSOR_COLOR].as_str(), Some("orange"));
    }

    #[cfg(windows)]
    #[test]
    fn missing_fonts_use_defaults_without_changing_shared_settings() {
        let mut doc = DocumentMut::new();
        doc["ui-font"] = value("システム標準");
        doc["terminal-font-japanese"] = value("Hayatty Missing JP");
        doc["terminal-font-latin"] = value("Hayatty Missing Latin");
        let before = doc.to_string();
        let fonts = Fonts::load(&doc);
        for target in [FontTarget::Ui, FontTarget::Japanese, FontTarget::Latin] {
            assert_eq!(fonts.name(target), target.default_name());
        }
        assert_eq!(doc.to_string(), before);
    }

    #[test]
    fn terminal_fonts_and_reset_leave_ui_and_other_preferences_alone() {
        let mut doc: DocumentMut = r#"
ui-font = "Custom UI"
ui-font-size = 17
terminal-font-japanese = "Japanese"
terminal-font-latin = "Latin"
terminal-font-size = 21
theme = "blue"
"#
        .parse()
        .unwrap();
        let fonts = Fonts::from_config(&doc);
        assert_eq!(fonts.name(FontTarget::Japanese), "Japanese");
        assert_eq!(fonts.name(FontTarget::Latin), "Latin");
        reset_terminal_fonts(&mut doc);
        let fonts = Fonts::from_config(&doc);
        assert_eq!((fonts.size, fonts.terminal_size), (17, 13));
        assert_eq!(fonts.name(FontTarget::Ui), "Custom UI");
        assert_eq!(doc["theme"].as_str(), Some("blue"));
        for target in [FontTarget::Japanese, FontTarget::Latin] {
            assert!(!doc.contains_key(target.key()));
            assert_eq!(fonts.name(target), target.default_name());
        }
        #[cfg(target_os = "macos")]
        {
            let expected = if crate::platform::installed("FiraCode-Regular") {
                "FiraCode-Regular"
            } else {
                "Menlo"
            };
            assert_eq!(Fonts::defaults().name(FontTarget::Latin), expected);
            assert_eq!(fonts.name(FontTarget::Latin), expected);
        }
    }

    #[test]
    fn font_search_preserves_indices_and_handles_japanese_and_empty_results() {
        let names = ["@Vertical", "Test Mono", "書体Ａ", "Test Mono", "書体Ｂ"];
        let mut menu = FontMenu::new(FontTarget::Ui, names.map(String::from).into(), "書体Ａ");
        assert_eq!(menu.list.len(), 4);
        assert_eq!(menu.list[menu.active], "書体Ａ");
        menu.input("mONO");
        assert_eq!(menu.results, [1]);
        menu.input("x");
        menu.step(1);
        assert!(menu.results.is_empty());
        for _ in 0..5 {
            menu.input("\x08");
        }
        menu.input("書体");
        menu.step(1);
        assert_eq!(menu.list[menu.results[menu.active]], "書体Ｂ");
        menu.step(-1);
        assert_eq!(menu.list[menu.results[menu.active]], "書体Ａ");
    }

    #[test]
    fn font_sizes_have_independent_defaults_and_limits() {
        let sizes = |s: &str| {
            let fonts = Fonts::from_config(&s.parse().unwrap());
            (fonts.size, fonts.terminal_size)
        };
        assert_eq!(sizes(""), (14, 13));
        assert_eq!(sizes("ui-font-size = 16"), (16, 13));
        assert_eq!(sizes("terminal-font-size = 19"), (14, 19));
        assert_eq!(
            sizes("ui-font-size = -1\nterminal-font-size = 1000"),
            (12, 24)
        );
        assert_eq!(sizes("ui-font-size = 90\nterminal-font-size = 0"), (18, 10));
    }

    #[test]
    fn migration_keeps_custom_ui_size_and_adds_terminal_default() {
        let dir = std::env::temp_dir().join(format!("hayatty-legacy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("ui-font");
        fs::write(&file, "Test Font\n15").unwrap();
        let doc = migrate(&dir);
        assert_eq!(doc["copy-on-select"].as_bool(), Some(true));
        #[cfg(windows)]
        assert_eq!(doc["bundled-conpty"].as_bool(), Some(true));
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
        assert_eq!(doc["ui-font"].as_str(), Some("Test Font"));
        assert_eq!(doc["ui-font-size"].as_integer(), Some(15));
        assert_eq!(doc["terminal-font-size"].as_integer(), Some(13));
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_v_pastes_until_it_is_turned_off() {
        let mut doc = DocumentMut::new();
        assert!(read_from(&doc, Setting::PasteCtrlV));
        doc["paste-with-ctrl-v"] = value(false);
        assert!(!read_from(&doc, Setting::PasteCtrlV));
    }

    #[cfg(windows)]
    #[test]
    fn bundled_conpty_is_the_default_until_it_is_turned_off() {
        // 設定を読めないときも、空の設定と同じ既定になる。
        let mut doc = DocumentMut::new();
        assert!(read_from(&doc, Setting::BundledConpty));
        doc["bundled-conpty"] = value(false);
        assert!(!read_from(&doc, Setting::BundledConpty));
        doc["bundled-conpty"] = value(true);
        assert!(read_from(&doc, Setting::BundledConpty));
    }

    #[cfg(windows)]
    #[test]
    fn only_the_unpacked_build_offers_registry_integration() {
        #[cfg(feature = "store")]
        for key in [Setting::StoreDesktop, Setting::StoreMenu] {
            assert_eq!(key.page(), Page::Windows);
            assert!(SETTINGS.iter().any(|(item, _)| *item == key));
            assert!(!read_from(&DocumentMut::new(), key));
            assert!(key_name(key).is_none());
        }
        for key in [Setting::Batch, Setting::FolderMenu] {
            assert_eq!(
                SETTINGS.iter().any(|(item, _)| *item == key),
                !cfg!(feature = "store")
            );
        }
        assert!(
            SETTINGS
                .iter()
                .any(|(key, _)| *key == Setting::BundledConpty)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_settings_only_include_supported_controls() {
        assert_eq!(PAGES.len(), 6);
        assert!(SETTINGS.iter().all(|(key, _)| key_name(*key).is_some()));
    }
}
