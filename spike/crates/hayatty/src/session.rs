//! Persist layout only. A restored tab always starts a fresh shell.
use crate::{
    app::App,
    preferences::{self, Setting},
    shell::Launch,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs::{self, File, TryLockError},
    io::{self, Read, Seek, Write},
    path::PathBuf,
    process,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 1024 * 1024;
// Even a deferred tab owns a small terminal. Bound their total across workspaces.
const MAX_TABS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutError {
    ConfigSyntax,
    ConfigRead,
    Read,
    Invalid,
    TooLarge,
    TooManyTabs,
}

impl LayoutError {
    fn reason(self) -> String {
        match self {
            Self::ConfigSyntax => preferences::config_syntax_message().into(),
            Self::ConfigRead => {
                tr!("config.toml を読み込めません。", "Cannot read config.toml.").into()
            }
            Self::Read => tr!("配置を読み込めません", "Cannot read layout").into(),
            Self::Invalid => tr!("配置が不正です", "Invalid layout").into(),
            Self::TooLarge => tr!("配置は 1 MiB までです", "Layout over 1 MiB").into(),
            Self::TooManyTabs => tr_format!("タブは {MAX_TABS} 個までです", "Over {MAX_TABS} tabs"),
        }
    }

    pub(crate) fn warning(self) -> String {
        let reason = self.reason();
        if matches!(self, Self::ConfigSyntax | Self::ConfigRead) {
            return tr_format!(
                "{reason} 配置の保存を停止中です。",
                "{reason} Layout saving paused."
            );
        }
        tr_format!(
            "{reason}。保存停止中。復元オフで配置を削除",
            "{reason}. Saving paused. Disable restore to delete it."
        )
    }
}

impl From<LayoutError> for io::Error {
    fn from(error: LayoutError) -> Self {
        Self::new(io::ErrorKind::InvalidData, error.reason())
    }
}

pub(crate) fn save_error(err: &io::Error) -> String {
    tr_format!(
        "ワークスペースの配置を保存できませんでした。以前の配置を残しています。\n{err}",
        "Could not save the workspace layout. Any previously saved layout is unchanged.\n{err}"
    )
}

fn check_tabs(total: usize) -> Result<(), LayoutError> {
    if total > MAX_TABS {
        return Err(LayoutError::TooManyTabs);
    }
    Ok(())
}

fn check_size(data: &[u8]) -> Result<(), LayoutError> {
    if data.len() > MAX_BYTES {
        return Err(LayoutError::TooLarge);
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Layout {
    current: usize,
    spaces: Vec<Space>,
}
#[derive(Serialize, Deserialize)]
struct Space {
    name: Option<String>,
    emoji: String,
    active: usize,
    tabs: Vec<Tab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    splits: Option<crate::app::panes::Splits>,
}
#[derive(Serialize, Deserialize)]
struct Tab {
    name: Option<String>,
    directory: PathBuf,
}

impl Layout {
    fn capture(app: &App) -> Self {
        Self {
            current: app.current,
            spaces: app
                .spaces
                .iter()
                .map(|space| Space {
                    name: space.custom_name.clone(),
                    emoji: space.emoji.clone(),
                    active: space.active,
                    splits: space.splits.as_ref().map(|s| s.saved(&space.tabs)),
                    tabs: space
                        .tabs
                        .iter()
                        .map(|t| Tab {
                            name: t.custom_name.clone(),
                            directory: t.dir.clone(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
    fn validate(&self) -> Result<(), LayoutError> {
        if self.current >= self.spaces.len()
            || self.spaces.iter().any(|s| {
                s.active >= s.tabs.len()
                    || s.splits
                        .as_ref()
                        .is_some_and(|split| !split.valid(s.tabs.len(), s.active))
            })
        {
            return Err(LayoutError::Invalid);
        }
        Ok(())
    }

    fn apply(self, app: &mut App, activate: bool) -> Result<(), LayoutError> {
        check_tabs(self.spaces.iter().map(|s| s.tabs.len()).sum())?;
        self.validate()?;
        let shell = Launch::shell();
        app.directory_emojis.reload();
        app.spaces.reserve_exact(self.spaces.len());
        for (i, space) in self.spaces.into_iter().enumerate() {
            app.append_space();
            // A growing Vec would leave nearly half the terminal slots unused at 129 tabs.
            app.spaces[i].tabs.reserve_exact(space.tabs.len());
            for (j, tab) in space.tabs.into_iter().enumerate() {
                let mut launch = shell.clone();
                if tab.directory.is_absolute() {
                    launch.dir = tab.directory;
                }
                app.append_tab(launch, true);
                app.spaces[i].tabs[j].custom_name = tab.name;
            }
            let ws = &mut app.spaces[i];
            ws.custom_name = space.name;
            ws.emoji = space.emoji;
            app.directory_emojis.apply(&mut ws.emoji, &ws.tabs[0].dir);
            ws.active = space.active;
            ws.splits = space.splits.map(Box::new);
        }
        app.current = self.current;
        // An explicit directory will open a new tab immediately after restore.
        if activate {
            app.select(self.current);
        }
        Ok(())
    }
}

fn write(name: &str, data: &[u8]) -> io::Result<()> {
    let dir = preferences::settings_dir()?;
    fs::create_dir_all(&dir)?;
    let id = getrandom::u64().map_err(io::Error::other)?;
    let temp = preferences::write_temp(dir.join(format!("{name}.{id}.tmp")), data)?;
    fs::rename(&temp, dir.join(name)).inspect_err(|_| {
        let _ = fs::remove_file(temp);
    })
}
fn load(name: &str) -> Result<Option<Vec<u8>>, LayoutError> {
    let path = preferences::settings_dir()
        .map_err(|_| LayoutError::Read)?
        .join(name);
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(LayoutError::Read),
    };
    let mut data = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| LayoutError::Read)?;
    check_size(&data)?;
    Ok(Some(data))
}
pub fn window_size() -> Option<(i32, i32)> {
    let data = load("window-size.json").ok()??;
    let (w, h) = serde_json::from_slice::<(i32, i32)>(&data).ok()?;
    (w >= 580 && h >= 370 && w <= 32768 && h <= 32768).then_some((w, h))
}
pub fn save_size(width: i32, height: i32) {
    if width >= 580 && height >= 370 {
        let _ = write("window-size.json", format!("[{width},{height}]").as_bytes());
    }
}
const FILE: &str = "workspaces.json";

#[derive(Serialize, Deserialize)]
struct Window {
    id: u64,
    layout: Layout,
}

#[derive(Default)]
pub(crate) struct Session {
    // Keep only the lock and the identity of the saved window while the UI runs.
    active: Option<File>,
    #[cfg(target_os = "macos")]
    finished: bool,
    // A merged window replaces the original prefix once, leaving later additions intact.
    owned: Cell<Option<(u64, usize)>>,
    pub(crate) discard: bool,
}

fn validate_windows(windows: &[Window]) -> Result<(), LayoutError> {
    let mut tabs = 0;
    for (i, window) in windows.iter().enumerate() {
        window.layout.validate()?;
        tabs += window
            .layout
            .spaces
            .iter()
            .map(|s| s.tabs.len())
            .sum::<usize>();
        check_tabs(tabs)?;
        if windows[..i].iter().any(|other| other.id == window.id) {
            return Err(LayoutError::Invalid);
        }
    }
    Ok(())
}

fn read_windows() -> Result<Vec<Window>, LayoutError> {
    let Some(data) = load(FILE)? else {
        return Ok(Vec::new());
    };
    // The original format was a single layout object.
    let windows: Vec<Window> = if data.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        let layout = serde_json::from_slice(&data).map_err(|_| LayoutError::Invalid)?;
        vec![Window { id: 0, layout }]
    } else {
        serde_json::from_slice(&data).map_err(|_| LayoutError::Invalid)?
    };
    if windows.is_empty() {
        return Err(LayoutError::Invalid);
    }
    validate_windows(&windows)?;
    Ok(windows)
}

fn lock_file(name: &str) -> io::Result<File> {
    let dir = preferences::settings_dir()?;
    fs::create_dir_all(&dir)?;
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))
}

// Lock a stable inode across the entire read/modify/rename transaction.
fn transaction() -> io::Result<File> {
    let lock = lock_file("workspaces.lock")?;
    lock.lock()?;
    Ok(lock)
}

pub fn forget() -> io::Result<()> {
    forget_locked(&transaction()?)
}

fn forget_locked(lock: &File) -> io::Result<()> {
    let mut result = remove_layout();
    // Both the old PID suffix and the new random suffix are decimal integers.
    for entry in fs::read_dir(preferences::settings_dir()?)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|s| s.strip_prefix("workspaces.json."))
            .and_then(|s| s.strip_suffix(".tmp"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            result = result.and(fs::remove_file(entry.path()));
        }
    }
    result?;
    lock.set_len(0)
}

pub(crate) fn layout_exists() -> bool {
    preferences::settings_dir().is_ok_and(|dir| dir.join(FILE).exists())
}

pub(crate) fn enable(app: &mut App) -> io::Result<()> {
    let lock = transaction()?;
    if app.session.active.is_some() || app.session.owned.get().is_some() {
        return preferences::save(Setting::Restore, true);
    }
    let (active, first) = join_session()?;
    // A manual edit can leave the previous layout behind. Never erase an active session.
    if first
        && app.restore_error.is_none()
        && preferences::config()?
            .get("restore-workspaces")
            .and_then(|value| value.as_bool())
            == Some(false)
    {
        forget_locked(&lock)?;
    }
    preferences::save(Setting::Restore, true)?;
    app.session.active = Some(active);
    Ok(())
}

fn remove_layout() -> io::Result<()> {
    match fs::remove_file(preferences::settings_dir()?.join(FILE)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Reset on the first launch. No running window keeps other windows' state in memory.
#[derive(Default, Serialize, Deserialize)]
struct SessionLog {
    pending: Vec<(u32, u64)>, // Child PID and stable window ID, even if the parent closes first.
    closed: Vec<(u64, u64)>,  // Window ID and close time in milliseconds.
}

impl SessionLog {
    fn read(lock: &mut File) -> io::Result<Self> {
        // At most two integer pairs per saved window.
        let mut data = Vec::new();
        lock.take((MAX_TABS * 128 + 1) as u64)
            .read_to_end(&mut data)?;
        if data.len() > MAX_TABS * 128 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if data.is_empty() {
            return Ok(Self::default());
        }
        Ok(serde_json::from_slice(&data)?)
    }

    fn write(&self, lock: &mut File) -> io::Result<()> {
        let data = serde_json::to_vec(self)?;
        lock.rewind()?;
        lock.write_all(&data)?;
        lock.set_len(data.len() as u64)
    }
}

pub fn save(app: &App) -> io::Result<()> {
    save_at(app, SystemTime::now())
}

fn save_at(app: &App, time: SystemTime) -> io::Result<()> {
    if app.transient || app.restore_error.is_some() {
        return Ok(());
    }
    let enabled = match preferences::config() {
        Ok(doc) => preferences::read_from(&doc, Setting::Restore),
        Err(_) if app.session.active.is_none() => return Ok(()),
        Err(err) => return Err(err),
    };
    if enabled {
        let now = time
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis() as u64;
        let mut lock = transaction()?;
        // Disabling restore may have deleted the file while we waited.
        if !preferences::read_from(&preferences::config()?, Setting::Restore) {
            return Ok(());
        }
        let mut windows = read_windows()?;
        let mut log = SessionLog::read(&mut lock)?;
        let (id, count) = match app.session.owned.get() {
            Some(owner) => owner,
            None => (getrandom::u64().map_err(io::Error::other)?, 1),
        };
        let window = if app.session.discard {
            None
        } else {
            check_tabs(app.spaces.iter().map(|s| s.tabs.len()).sum())?;
            Some(Window {
                id,
                layout: Layout::capture(app),
            })
        };
        if let Some(index) = windows.iter().position(|w| w.id == id) {
            if index + count > windows.len() || app.session.owned.get().is_none() {
                return Err(LayoutError::Invalid.into());
            }
            windows.splice(index..index + count, window);
        } else {
            windows.extend(window);
        }
        log.closed.retain(|&(other, _)| other != id);
        // Only expire windows closed in this session. Open and unclaimed ones have no timestamp.
        windows.retain(|w| {
            !log.closed
                .iter()
                .any(|&(other, at)| other == w.id && now.saturating_sub(at) > 10_000)
        });
        log.closed
            .retain(|&(other, _)| windows.iter().any(|w| w.id == other));
        if !app.session.discard {
            log.closed.push((id, now));
        }
        if windows.is_empty() {
            remove_layout()?;
            return lock.set_len(0);
        }
        validate_windows(&windows)?;
        let data = serde_json::to_vec(&windows)?;
        check_size(&data)?;
        // Deep splits can exceed the JSON reader's nesting limit even when they serialize.
        if windows
            .iter()
            .flat_map(|w| &w.layout.spaces)
            .any(|space| space.splits.is_some())
        {
            serde_json::from_slice::<Vec<Window>>(&data).map_err(|_| LayoutError::Invalid)?;
        }
        log.write(&mut lock)?;
        write(FILE, &data)?;
        app.session
            .owned
            .set((!app.session.discard).then_some((id, 1)));
    }
    Ok(())
}

/// AppKit can keep the view alive while shells exit, or ask it to finish again.
#[cfg(target_os = "macos")]
pub(crate) fn finish_window(app: &mut App, width: i32, height: i32) -> io::Result<()> {
    if app.session.finished {
        return Ok(());
    }
    app.session.finished = true;
    save_size(width, height);
    let result = save(app);
    // A new process may own and update the restored layout as soon as this lock drops.
    app.session.active.take();
    result
}

pub const CHILD_FLAG: &str = "--restore-window";

fn spawn_window() -> io::Result<u32> {
    #[cfg(target_os = "macos")]
    return crate::platform::spawn_window(None);
    #[cfg(windows)]
    {
        // A window that inherits the pipe of a Git command would keep it open until it closes.
        let _inheriting = hayatty_pty::inheritance_lock();
        Ok(process::Command::new(std::env::current_exe()?)
            .arg(CHILD_FLAG)
            .spawn()?
            .id())
    }
}

// Only the first normal launch restores the whole session. Shared locks disappear
// even on a crash. The transaction serializes the election and child assignments.
fn join_session() -> io::Result<(File, bool)> {
    let active = lock_file("workspaces.active")?;
    let first = match active.try_lock() {
        Ok(()) => {
            active.unlock()?;
            true
        }
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Error(e)) => return Err(e),
    };
    active.lock_shared()?;
    Ok((active, first))
}

// Each child gets one slot. A new first window invalidates any unclaimed slots
// before starting its own children, even if the previous parent exited early.
fn claim(lock: &mut File, pid: u32) -> io::Result<u64> {
    let mut log = SessionLog::read(lock)?;
    let index = log
        .pending
        .iter()
        .position(|&(p, _)| p == pid)
        .ok_or(io::ErrorKind::InvalidData)?;
    let (_, id) = log.pending.swap_remove(index);
    log.write(lock)?;
    Ok(id)
}

fn try_restore(
    app: &mut App,
    activate: bool,
    single_window: bool,
    child: Option<u32>,
    mut spawn: impl FnMut() -> io::Result<u32>,
) -> Result<bool, LayoutError> {
    let mut lock = transaction().map_err(|_| LayoutError::Read)?;
    let (active, first) = join_session().map_err(|_| LayoutError::Read)?;
    let claimed = if let Some(pid) = child {
        Some(claim(&mut lock, pid).map_err(|_| LayoutError::Read)?)
    } else if first {
        lock.set_len(0).map_err(|_| LayoutError::Read)?;
        None
    } else {
        app.session.active = Some(active);
        return Ok(false);
    };
    let mut windows = read_windows()?;
    if windows.is_empty() && child.is_none() {
        app.session.active = Some(active);
        return Ok(false);
    }
    let index = match claimed {
        Some(id) => windows
            .iter()
            .position(|w| w.id == id)
            .ok_or(LayoutError::Invalid)?,
        None => 0,
    };
    let mut window = windows.remove(index);
    let mut count = 1;
    if child.is_none() && !windows.is_empty() {
        if single_window {
            count += windows.len();
            for other in windows {
                window.layout.spaces.extend(other.layout.spaces);
            }
        } else {
            let mut log = SessionLog::default();
            let result = windows
                .into_iter()
                .try_for_each(|other| spawn().map(|pid| log.pending.push((pid, other.id))));
            log.write(&mut lock).map_err(|_| LayoutError::Read)?;
            result.map_err(|_| LayoutError::Read)?;
        }
    }
    drop(lock);
    window.layout.apply(app, activate)?;
    app.session.active = Some(active);
    app.session.owned.set(Some((window.id, count)));
    Ok(true)
}

#[cfg(test)]
pub fn restore(app: &mut App, activate: bool) -> bool {
    restore_with_config(app, activate, &preferences::StartupConfig::load())
}

pub fn restore_with_config(
    app: &mut App,
    activate: bool,
    config: &preferences::StartupConfig,
) -> bool {
    if app.transient {
        return false;
    }
    if let Some(kind) = config.error {
        app.restore_error = Some(if kind == io::ErrorKind::InvalidData {
            LayoutError::ConfigSyntax
        } else {
            LayoutError::ConfigRead
        });
        return false;
    }
    if !preferences::read_from(&config.doc, Setting::Restore) {
        return false;
    }
    let child = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == CHILD_FLAG)
        .then(process::id);
    try_restore(app, activate, config.single_window(), child, spawn_window).unwrap_or_else(
        |error| {
            // A fresh workspace must not replace the one we failed to load on exit.
            app.restore_error = Some(error);
            false
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn settings_writes_require_an_explicit_test_directory() {
        // Check the common guard first. Even a regression must not touch the user's files.
        assert!(preferences::settings_dir().is_err());
        assert!(preferences::save(Setting::Restore, true).is_err());
        assert!(write(FILE, b"[]").is_err());
        assert!(write("window-size.json", b"[900,600]").is_err());
        assert!(forget().is_err());
    }

    fn deferred_app(counts: &[usize]) -> App {
        let mut app = App::empty(800, 500, Arc::new(|| {}));
        app.show_git = false;
        let mut launch = Launch::shell();
        launch.dir = std::env::temp_dir();
        for (i, &count) in counts.iter().enumerate() {
            app.append_space();
            app.spaces[i].custom_name = Some(format!("project {i}"));
            for j in 0..count {
                app.append_tab(launch.clone(), true);
                app.spaces[i].tabs[j].custom_name = Some(format!("tab {i}.{j}"));
            }
            app.spaces[i].active = count / 2;
        }
        app.current = counts.len() / 2;
        app
    }

    #[test]
    fn only_explicit_workspace_names_survive_restore_and_reset() {
        use crate::{app::Target, preferences::WorkspaceName};

        let mut app = deferred_app(&[2]);
        app.spaces[0].custom_name = None;
        app.workspace_name = WorkspaceName::Directory;
        let folder = app.workspace().tabs[0].folder.clone();
        assert_eq!(app.workspace().display_name(&app), folder);
        assert!(Layout::capture(&app).spaces[0].name.is_none());

        // Even a deliberate name identical to the suggestion is an override.
        app.begin_rename(Target::Workspace(0));
        app.write(&folder);
        app.finish_rename(true);
        let mut restored = deferred_app(&[]);
        restored.workspace_name = WorkspaceName::Number;
        Layout::capture(&app).apply(&mut restored, false).unwrap();
        assert_eq!(restored.workspace().display_name(&restored), folder);
        restored.begin_rename(Target::Workspace(0));
        restored.write("\x08");
        restored.finish_rename(true);
        assert_eq!(
            restored.workspace().display_name(&restored),
            "ワークスペース 1"
        );
        assert!(Layout::capture(&restored).spaces[0].name.is_none());
        assert!(restored.workspace().tabs.iter().all(|t| t.shell.is_none()));
    }

    #[test]
    fn layouts_at_and_above_128_tabs_restore_in_order_and_stay_lazy() {
        for counts in [&[128][..], &[129], &[32, 64, 33]] {
            let layout = Layout::capture(&deferred_app(counts));
            let saved = serde_json::to_vec_pretty(&layout).unwrap();
            let mut app = deferred_app(&[]);
            let activate = counts.len() > 1;
            serde_json::from_slice::<Layout>(&saved)
                .unwrap()
                .apply(&mut app, activate)
                .unwrap();
            app.resize(960, 610);
            assert_eq!(app.current, counts.len() / 2);
            assert_eq!(app.spaces.len(), counts.len());
            for (i, ws) in app.spaces.iter().enumerate() {
                assert_eq!(ws.display_name(&app), format!("project {i}"));
                assert_eq!(ws.tabs.len(), counts[i]);
                assert_eq!(ws.active, counts[i] / 2);
                for (j, tab) in ws.tabs.iter().enumerate() {
                    assert_eq!(tab.display_name(), format!("tab {i}.{j}"));
                    assert_eq!(
                        tab.shell.is_some(),
                        activate && i == app.current && j == ws.active
                    );
                    if tab.shell.is_none() {
                        assert_eq!((tab.term.cols(), tab.term.rows()), (2, 1));
                    }
                }
            }
            assert_eq!(
                serde_json::to_vec_pretty(&Layout::capture(&app)).unwrap(),
                saved
            );
        }
    }

    #[test]
    fn invalid_indices_reject_the_whole_layout_before_starting_any_tabs() {
        let source = deferred_app(&[2, 1]);
        for (current, active) in [(2, 0), (0, 1), (1, usize::MAX)] {
            let mut layout = Layout::capture(&source);
            layout.current = current;
            layout.spaces[1].active = active;
            let mut app = deferred_app(&[]);
            assert_eq!(layout.apply(&mut app, true), Err(LayoutError::Invalid));
            assert!(app.spaces.is_empty());
        }
    }

    #[test]
    fn separate_processes_keep_both_windows_in_either_exit_order() {
        const ROLE: &str = "HAYATTY_TEST_WINDOW";
        let command = |role: &str| {
            let mut cmd = process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", std::thread::current().name().unwrap()])
                .env(ROLE, role);
            cmd
        };
        if let Ok(role) = std::env::var(ROLE) {
            let mut app = deferred_app(&[]);
            if role == "split" {
                let file = preferences::settings_dir().unwrap().join(FILE);
                let saved = fs::read(&file).unwrap();
                assert_eq!(
                    try_restore(&mut app, false, false, None, || Err(
                        io::ErrorKind::Other.into()
                    )),
                    Err(LayoutError::Read)
                );
                assert!(app.spaces.is_empty());
                assert_eq!(fs::read(&file).unwrap(), saved);
                let mut child = None;
                assert!(
                    try_restore(&mut app, false, false, None, || {
                        assert!(child.is_none());
                        let process = command("child").spawn()?;
                        let pid = process.id();
                        child = Some(process);
                        Ok(pid)
                    })
                    .unwrap()
                );
                assert_eq!(app.spaces.len(), 1);
                assert_eq!(app.workspace().active, 1);
                assert!(child.unwrap().wait().unwrap().success());
                save(&app).unwrap();
            } else if role == "child" {
                let pid = Some(process::id());
                assert!(
                    try_restore(&mut app, false, false, pid, || panic!("recursive launch"))
                        .unwrap()
                );
                assert_eq!(app.spaces.len(), 1);
                assert_eq!(app.workspace().active, 1);
                assert!(
                    try_restore(&mut deferred_app(&[]), false, false, pid, || unreachable!())
                        .is_err()
                );
                let mut extra = deferred_app(&[]);
                assert!(!restore(&mut extra, false));
                assert!(extra.restore_error.is_none());
                app.spaces[0].tabs[1].custom_name = Some("updated".into());
                save(&app).unwrap();
            } else if role == "restart" {
                assert!(restore(&mut app, false));
                let mut names: Vec<_> = app.spaces.iter().map(|s| s.display_name(&app)).collect();
                names.sort();
                assert_eq!(names, ["A", "B"]);
                assert_eq!(app.spaces[1].tabs[1].display_name(), "updated");
                save(&app).unwrap();
                save(&app).unwrap();
                assert_eq!(read_windows().unwrap().len(), 1);
            } else {
                let mut app = deferred_app(&[2]);
                app.spaces[0].custom_name = Some(role);
                save(&app).unwrap();
                save(&app).unwrap();
            }
            return;
        }
        let root = std::env::temp_dir().join(format!("hayatty-windows-{}", std::process::id()));
        let dir = root.join("hayatty");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        let config = dir.join("config.toml");
        let start = |role| {
            command(role)
                .env(preferences::TEST_CONFIG_HOME, &root)
                .spawn()
                .unwrap()
        };
        for (a, b, concurrent) in [("A", "B", false), ("B", "A", false), ("A", "B", true)] {
            fs::write(
                &config,
                "restore-workspaces = true\nsingle-window = false\n",
            )
            .unwrap();
            let mut first = start(a);
            let second = concurrent.then(|| start(b));
            assert!(first.wait().unwrap().success());
            assert!(second.unwrap_or_else(|| start(b)).wait().unwrap().success());
            assert!(start("split").wait().unwrap().success());
            fs::write(&config, "restore-workspaces = true\nsingle-window = true\n").unwrap();
            assert!(start("restart").wait().unwrap().success());
            fs::remove_file(dir.join(FILE)).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    use preferences::test_settings as session_dir;

    #[test]
    fn only_the_last_ten_seconds_of_closures_survive_and_explicit_close_discards() {
        let Some(dir) = session_dir("close-times") else {
            return;
        };
        fs::write(
            dir.join("config.toml"),
            "restore-workspaces = true\nsingle-window = false\n",
        )
        .unwrap();
        let close = |app: &App, millis| {
            save_at(app, UNIX_EPOCH + std::time::Duration::from_millis(millis)).unwrap();
        };
        for i in 0..3 {
            let mut app = deferred_app(&[1]);
            app.spaces[0].custom_name = Some(format!("window {i}"));
            close(&app, [0, 1, 10_001][i]);
        }
        let mut parent = deferred_app(&[]);
        assert!(try_restore(&mut parent, false, false, None, || Ok(42)).unwrap());
        assert_eq!(parent.workspace().display_name(&parent), "window 1");
        assert!(parent.remove_space(0));
        close(&parent, 30_000);
        let mut child = deferred_app(&[]);
        assert!(try_restore(&mut child, false, false, Some(42), || unreachable!()).unwrap());
        assert_eq!(child.workspace().display_name(&child), "window 2");
        close(&deferred_app(&[1]), 40_000);
        close(&deferred_app(&[1]), 51_000);
        assert_eq!(read_windows().unwrap().len(), 2);
        assert!(child.remove_space(0));
        close(&child, 62_000);
        assert!(!dir.join(FILE).exists());
    }

    #[test]
    fn failed_replacement_and_disabling_restore_clean_up_layout_temps() {
        let Some(dir) = session_dir("layout-temp") else {
            return;
        };
        let file = dir.join(FILE);
        fs::create_dir(&file).unwrap();
        let err = write(FILE, b"private").unwrap_err();
        assert!(save_error(&err).contains(&err.to_string()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let stale = dir.join("workspaces.json.123.tmp");
        let other = dir.join("workspaces.json.notes.tmp");
        fs::write(&stale, b"private").unwrap();
        fs::write(&other, b"notes").unwrap();
        fs::write(dir.join("config.toml"), "restore-workspaces = false\n").unwrap();
        assert!(forget().is_err());
        assert!(!stale.exists());
        assert!(other.exists());
        let mut app = deferred_app(&[1]);
        app.open_settings();
        assert!(app.message.unwrap().contains(FILE));
        fs::remove_dir(&file).unwrap();
        write(FILE, b"saved").unwrap();
        fs::write(&stale, b"private").unwrap();
        forget().unwrap();
        assert!(!file.exists());
        assert!(!stale.exists());
        assert!(other.exists());
    }

    #[test]
    fn reenable_after_manual_disable_discards_only_an_inactive_layout() {
        let Some(dir) = session_dir("reenable") else {
            return;
        };
        let config = dir.join("config.toml");
        let file = dir.join(FILE);
        save(&deferred_app(&[1])).unwrap();
        let saved = fs::read(&file).unwrap();
        let mut today = deferred_app(&[1]);
        today.spaces[0].custom_name = Some("today".into());
        fs::write(&config, "[").unwrap();
        assert!(enable(&mut today).is_err());
        assert_eq!(fs::read(&file).unwrap(), saved);
        fs::write(&config, "restore-workspaces = false\n").unwrap();
        assert!(!restore(&mut today, false));
        enable(&mut today).unwrap();
        assert!(!file.exists());
        save(&today).unwrap();
        drop(today);

        let mut restored = deferred_app(&[]);
        assert!(restore(&mut restored, false));
        assert_eq!(restored.spaces.len(), 1);
        assert_eq!(restored.workspace().display_name(&restored), "today");
        let saved = fs::read(&file).unwrap();
        fs::write(&config, "restore-workspaces = false\n").unwrap();
        enable(&mut deferred_app(&[1])).unwrap();
        assert_eq!(fs::read(&file).unwrap(), saved);
    }

    #[test]
    fn restore_uses_the_settings_that_opened_the_window() {
        let Some(dir) = session_dir("startup-snapshot") else {
            return;
        };
        save(&deferred_app(&[1])).unwrap();
        let startup = preferences::StartupConfig::load();
        fs::write(dir.join("config.toml"), "restore-workspaces = false").unwrap();
        let mut app = deferred_app(&[]);
        assert!(restore_with_config(&mut app, false, &startup));
        assert_eq!(app.spaces.len(), 1);
        drop(app);
        assert!(!restore(&mut deferred_app(&[]), false));
    }

    #[test]
    fn config_errors_preserve_the_layout_at_launch_and_exit() {
        let Some(dir) = session_dir("bad-config") else {
            return;
        };
        let file = dir.join(FILE);
        let config = dir.join("config.toml");
        save(&deferred_app(&[1])).unwrap();
        let saved = fs::read(&file).unwrap();
        let mut active = deferred_app(&[]);
        assert!(restore(&mut active, false));
        active.spaces[0].custom_name = Some("changed".into());
        for bytes in [
            b"cursor-color = #FF8000".as_slice(),
            b"# \x82\xa0",
            b"\xff\xfe#\0",
        ] {
            fs::write(&config, bytes).unwrap();
            assert_eq!(
                save(&active).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            let mut provisional = deferred_app(&[1]);
            assert!(!restore(&mut provisional, false));
            provisional.open_settings();
            assert_eq!(
                provisional.message,
                Some(LayoutError::ConfigSyntax.warning())
            );
            fs::write(&config, "restore-workspaces = true\n").unwrap();
            save(&provisional).unwrap();
            assert_eq!(fs::read(&file).unwrap(), saved);
        }
        fs::write(&config, "restore-workspaces = false\n").unwrap();
        let mut disabled = deferred_app(&[]);
        assert!(!restore(&mut disabled, false));
        assert!(disabled.restore_error.is_none());
    }

    #[test]
    fn failed_restores_and_rejected_saves_preserve_the_existing_file() {
        let Some(dir) = session_dir("session") else {
            return;
        };
        let file = dir.join(FILE);
        let legacy = Layout::capture(&deferred_app(&[1, 2]));
        fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut migrated = deferred_app(&[]);
        assert!(restore(&mut migrated, false));
        assert_eq!((migrated.current, migrated.workspace().active), (1, 1));
        #[cfg(target_os = "macos")]
        {
            finish_window(&mut migrated, 900, 600).unwrap();
            let mut reopened = deferred_app(&[]);
            assert!(restore(&mut reopened, false));
            reopened.spaces[0].custom_name = Some("reopened".into());
            save(&reopened).unwrap();
            finish_window(&mut migrated, 1200, 800).unwrap();
            assert_eq!(window_size(), Some((900, 600)));
            assert_eq!(
                read_windows().unwrap()[0].layout.spaces[0].name.as_deref(),
                Some("reopened")
            );
        }
        #[cfg(windows)]
        save(&migrated).unwrap();
        drop(migrated);
        assert_eq!(read_windows().unwrap().len(), 1);
        let saved = fs::read(&file).unwrap();
        let mut transient = deferred_app(&[]);
        transient.transient = true;
        assert!(!restore(&mut transient, false));
        save(&transient).unwrap();
        fs::write(dir.join("config.toml"), "restore-workspaces = false\n").unwrap();
        assert!(!restore(&mut deferred_app(&[]), false));
        save(&deferred_app(&[1])).unwrap();
        assert_eq!(fs::read(&file).unwrap(), saved);
        fs::write(dir.join("config.toml"), "restore-workspaces = true\n").unwrap();
        assert!(save(&deferred_app(&[MAX_TABS - 2])).is_err());
        assert_eq!(fs::read(&file).unwrap(), saved);
        forget().unwrap();
        let mut fresh = deferred_app(&[]);
        assert!(!restore(&mut fresh, false));
        assert!(fresh.restore_error.is_none());
        drop(fresh);

        fs::create_dir(&file).unwrap();
        let mut unreadable = deferred_app(&[]);
        assert!(!restore(&mut unreadable, false));
        assert_eq!(unreadable.restore_error, Some(LayoutError::Read));
        fs::remove_dir(&file).unwrap();
        unreadable.append_space();
        unreadable.append_tab(Launch::shell(), true);

        let mut source = deferred_app(&[MAX_TABS - 1, 1]);
        save(&source).unwrap();
        let mut fresh = deferred_app(&[]);
        assert!(restore(&mut fresh, false));
        assert_eq!(fresh.spaces[0].tabs.len(), MAX_TABS - 1);
        let saved = fs::read(&file).unwrap();
        save(&unreadable).unwrap();
        assert_eq!(fs::read(&file).unwrap(), saved);
        source.append_tab(Launch::shell(), true);
        assert!(save(&source).is_err());
        assert_eq!(fs::read(&file).unwrap(), saved);
        let excess = serde_json::to_vec(&Layout::capture(&source)).unwrap();
        let mut oversized = deferred_app(&[1]);
        oversized.spaces[0].custom_name = Some("a".repeat(MAX_BYTES));
        assert!(save(&oversized).is_err());
        assert_eq!(fs::read(&file).unwrap(), saved);

        let mut invalid = Layout::capture(&fresh);
        drop(fresh);
        invalid.current = invalid.spaces.len();
        for (data, error) in [
            (excess, LayoutError::TooManyTabs),
            (vec![b' '; MAX_BYTES + 1], LayoutError::TooLarge),
            (serde_json::to_vec(&invalid).unwrap(), LayoutError::Invalid),
            (b"{".to_vec(), LayoutError::Invalid),
        ] {
            fs::write(&file, &data).unwrap();
            let mut app = deferred_app(&[]);
            assert!(!restore(&mut app, false));
            assert_eq!(app.restore_error, Some(error));
            assert!(app.spaces.is_empty());
            app.append_space();
            app.append_tab(Launch::shell(), true);
            app.open_settings();
            assert_eq!(app.message, Some(error.warning()));
            app.open_settings();
            save(&app).unwrap();
            assert_eq!(fs::read(&file).unwrap(), data);
        }

        let mut app = deferred_app(&[]);
        assert!(!restore(&mut app, false));
        app.append_space();
        app.append_tab(Launch::shell(), true);
        app.open_settings();
        let row = app
            .page_settings()
            .position(|(i, _)| preferences::SETTINGS[i].0 == Setting::Restore)
            .unwrap();
        let (x, y) = app.settings_origin();
        let y = y + app.options_y() + row as i32 * app.preference_height() + 12;
        app.click(x + 460, y);
        assert!(app.restore_error.is_none());
        assert!(!file.exists());
        app.click(x + 460, y);
        save(&app).unwrap();
        assert!(!restore(&mut deferred_app(&[]), false));
        drop(app);
        assert!(restore(&mut deferred_app(&[]), false));
    }

    #[test]
    fn restoring_the_manual_order_preserves_both_active_positions() {
        use crate::app::Target;
        let mut a = crate::app::tests::app();
        a.spaces[0].custom_name = Some("project".into());
        a.spaces[0].tabs[1].custom_name = Some("build".into());
        a.move_by(Target::Tab(1), -1);
        a.move_by(Target::Workspace(0), 1);
        let bytes = serde_json::to_vec(&Layout::capture(&a)).unwrap();
        let mut restored = App::empty(800, 500, Arc::new(|| {}));
        serde_json::from_slice::<Layout>(&bytes)
            .unwrap()
            .apply(&mut restored, false)
            .unwrap();
        assert_eq!((restored.current, restored.workspace().active), (1, 0));
        assert_eq!(restored.workspace().display_name(&restored), "project");
        assert_eq!(restored.tab().display_name(), "build");
    }

    #[test]
    fn splits_restore_visible_tabs_after_reordering_and_accept_legacy_sessions() {
        let mut a = crate::app::tests::app();
        let legacy = serde_json::to_string(&Layout::capture(&a)).unwrap();
        assert!(!legacy.contains("splits"));
        serde_json::from_str::<Layout>(&legacy)
            .unwrap()
            .apply(&mut App::empty(900, 600, Arc::new(|| {})), false)
            .unwrap();
        a.pane_key('d', false);
        a.pane_key('d', true);
        a.move_by(crate::app::Target::Tab(3), -1);
        let before = a.panes().collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&Layout::capture(&a)).unwrap();
        let mut restored = App::empty(a.width, a.height, Arc::new(|| {}));
        restored.sidebar = a.sidebar;
        serde_json::from_slice::<Layout>(&bytes)
            .unwrap()
            .apply(&mut restored, true)
            .unwrap();
        assert_eq!(restored.panes().collect::<Vec<_>>(), before);
        assert_eq!(restored.workspace().active, 2);
        assert!(restored.workspace().tabs[0].shell.is_none());
        for (i, _) in restored.panes() {
            assert!(restored.workspace().tabs[i].shell.is_some());
        }
        let mut bad = Layout::capture(&a);
        bad.spaces[0].tabs.pop();
        assert_eq!(bad.apply(&mut restored, false), Err(LayoutError::Invalid));
    }

    #[test]
    fn twenty_restored_tabs_only_start_shells_on_first_use() {
        let dir = std::env::temp_dir();
        let layout = Layout {
            current: 0,
            spaces: vec![Space {
                active: 13,
                splits: None,
                name: None,
                emoji: "📂".into(),
                tabs: (0..20)
                    .map(|i| Tab {
                        name: Some(format!("tab {i}")),
                        directory: dir.clone(),
                    })
                    .collect(),
            }],
        };
        let saved = serde_json::to_vec(&layout).unwrap();
        let mut app = App::empty(800, 500, Arc::new(|| {}));
        layout.apply(&mut app, true).unwrap();
        app.resize(960, 610);
        assert_eq!(serde_json::to_vec(&Layout::capture(&app)).unwrap(), saved);
        for (i, tab) in app.workspace().tabs.iter().enumerate() {
            assert_eq!(tab.shell.is_some(), i == 13);
            if i != 13 {
                assert_eq!((tab.term.cols(), tab.term.rows()), (2, 1));
            }
        }
        app.set_display_scale(2.0);
        app.select_tab(2);
        assert!(app.tab().shell.is_some());
        let config = app.tab().term.reply_config();
        assert_eq!(i32::from(config.cell_width_px), app.font.cell_width() * 2);
        assert_eq!(i32::from(config.cell_height_px), app.font.line_height() * 2);
        assert_eq!(app.tab().dir, dir);
        assert_eq!((app.tab().term.cols(), app.tab().term.rows()), app.size());
        app.spaces[0].tabs[2].shell = None;
        app.select_tab(13);
        app.select_tab(2);
        assert!(app.tab().shell.is_none());

        let mut explicit = App::empty(800, 500, Arc::new(|| {}));
        let mut layout: Layout = serde_json::from_slice(&saved).unwrap();
        layout.spaces[0].tabs[3].directory = dir.join("hayatty-missing-test-folder");
        layout.apply(&mut explicit, false).unwrap();
        assert!(
            explicit
                .workspace()
                .tabs
                .iter()
                .all(|tab| tab.shell.is_none())
        );
        explicit.select_tab(3);
        assert_eq!(explicit.tab().dir, Launch::shell().dir);
    }

    #[test]
    fn layout_round_trip_never_replays_terminal_input() {
        let mut app = App::new(
            800,
            500,
            Arc::new(|| {}),
            Launch::shell(),
            crate::preferences::StartupConfig::load(),
        );
        app.spaces[0].custom_name = Some("開発".into());
        app.spaces[0].emoji = "🧑‍💻".into();
        app.add();
        app.spaces[0].tabs[1].custom_name = Some("日本語".into());
        app.spaces[0].tabs[1].term.feed(b"not part of the layout");
        app.spaces[0].tabs[0].term.feed(b"\x1b]0;dynamic-title\x07");
        app.spaces[0].tabs[1].term.feed(b"\x1b]2;dynamic-title\x07");
        app.new_space(Launch::shell());
        app.select(0);
        let json = serde_json::to_string(&Layout::capture(&app)).unwrap();
        assert!(!json.contains("not part of the layout"));
        assert!(!json.contains("dynamic-title"));
        let mut restored = App::empty(800, 500, Arc::new(|| {}));
        serde_json::from_str::<Layout>(&json)
            .unwrap()
            .apply(&mut restored, true)
            .unwrap();
        assert_eq!(restored.spaces.len(), 2);
        assert_eq!(restored.workspace().display_name(&restored), "開発");
        assert_eq!(restored.workspace().emoji, "🧑‍💻");
        assert_eq!(restored.tab().custom_name.as_deref(), Some("日本語"));
        assert_eq!(restored.tab().dir, app.tab().dir);
        assert_eq!(
            Layout {
                current: 0,
                spaces: vec![]
            }
            .apply(&mut restored, true),
            Err(LayoutError::Invalid)
        );
    }
}
