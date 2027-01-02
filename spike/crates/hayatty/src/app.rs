use crate::shell::{Input, Launch, Output, PtyBytes, Shell, Wake};
mod blink;
mod context_menu;
mod directory_emojis;
mod exit;
mod grid_size;
mod keyboard;
mod links;
mod mcp_panel;
pub(crate) mod menubar;
mod mouse;
mod notifications;
pub(crate) use notifications::program_label;
pub(crate) mod panes;
mod path_drop;
mod reorder;
mod repaint;
mod resize;
mod row_grid;
mod scrollback;
mod search;
mod selection;
pub(crate) mod shortcuts;
mod sidebar;
mod sync_output;
mod title;
pub use crate::{blocks::Part, preferences::confirm_close};
use crate::{
    blocks::{self, Filter},
    changes::{RepositoryName, Tracker},
    palette::{self, Control, Editor, Subject},
    preferences::{
        self, FONT_ROWS, FontTarget, PAGES, Page, SETTINGS, Setting, WorkspaceName, read_from, save,
    },
    theme::{Appearance, THEMES, Theme},
};
pub(crate) use blink::Caret;
pub(crate) use exit::exit_width;
use hayatty_vt::CommandBlock;
use hayatty_vt::{HistoryConfig, Terminal, TextPos, ViewPos, ViewRows, wrap::Wrap};
pub use keyboard::TerminalKey;
pub(crate) use links::Destination;
pub use mcp_panel::McpButton;
pub(crate) use mouse::Pointer;
pub use mouse::{MouseButton, MouseModifiers};
pub(crate) use path_drop::{DroppedPaths, FileDropTarget};
#[cfg(target_os = "macos")]
pub(crate) use repaint::PointerDamage;
#[cfg(windows)]
pub(crate) use repaint::join;
pub(crate) use repaint::{OutputDamage, marks, runs};
#[cfg(any(windows, test))]
pub(crate) use row_grid::RowGrid;
#[cfg(windows)]
pub(crate) use row_grid::RowTable;
use search::{HistorySearch, SearchAction};
pub(crate) use selection::{Selection, damage::Highlight};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use sync_output::Presentation;

// 通常の通知では、前面と背面全体にそれぞれ一枠ずつ割り当てる。
// 受信した塊を最後まで処理してから、次を読むか決める。
struct OutputBudget {
    timer: Option<(Instant, Duration)>,
    bytes_left: usize,
    events_left: usize,
}

impl OutputBudget {
    const EVENTS: usize = 32;
    // One full macOS batch uses this up.
    const BYTES: usize = if cfg!(target_os = "macos") {
        64 * 1024
    } else {
        128 * 1024
    };
    // 返事のないキー入力でも、背面を小分けにするのは通常の一枠分（4 件 × 8 回）まで。
    const INPUT_EVENTS: usize = 4;
    const INPUT_WAKES: u8 = (Self::EVENTS / Self::INPUT_EVENTS) as u8;

    fn new(slice: Option<Duration>) -> Self {
        Self {
            timer: slice.map(|limit| (Instant::now(), limit)),
            bytes_left: Self::BYTES,
            events_left: Self::EVENTS,
        }
    }

    fn spend(&mut self, bytes: usize) {
        let Some((start, limit)) = self.timer else {
            return;
        };
        self.bytes_left = self.bytes_left.saturating_sub(bytes);
        self.events_left -= 1;
        if self.bytes_left == 0 || start.elapsed() >= limit {
            self.events_left = 0;
        }
    }

    fn exhausted(&self) -> bool {
        self.events_left == 0
    }
}

#[derive(Default)]
struct TabUpdate {
    #[cfg(windows)]
    paste: Option<crate::shell::paste_mode::Review>,
    bell_changed: bool,
    progress_changed: bool,
    // 進捗の数値だけが進んだ。表示中の状態は変わっていない。
    number_only: bool,
    program_changed: bool,
    title_changed: bool,
    history_changed: bool,
    images_grew: bool,
    prompt: bool,
    directory_changed: bool,
    // 見出しの印と MCP の画面だけに表れる。端末の行は描き直さない。
    share_changed: bool,
    repaint: bool,
    full_batch: bool,
    // 受け取り切れなかった分がある。もう一度起こす。
    more: bool,
    received: bool,
    // 最後の入力を書いた後に届いた出力を含む。
    fresh: bool,
}

fn action_width(text: &str, em: i32) -> i32 {
    if text.is_ascii() {
        (text.len() as i32 * em * 2 + 2) / 3
    } else {
        text.chars().count() as i32 * em
    }
}

pub const PAD: i32 = 18;
pub const BAR: i32 = 40;
const MIN_TAB_WIDTH: i32 = 125;
// 左の余白と新規タブボタン、右の余白。
const TAB_MARGIN: i32 = 50;
const SPLIT_BUTTON: i32 = 34;
pub const PINNED_X: i32 = TOGGLE_X + 132;
pub const TOGGLE_X: i32 = if cfg!(windows) { 44 } else { 116 };
pub const ABOUT_SIZE: i32 = 30;
pub const ABOUT_X: i32 = TOGGLE_X - 4 - ABOUT_SIZE;
pub const ABOUT_Y: i32 = (BAR - ABOUT_SIZE) / 2;
pub const CONTROLS: i32 = if cfg!(windows) { 138 } else { 0 };
pub const TOP: i32 = BAR + 54;
pub const BOTTOM: i32 = 31;
const BOTTOM_PADDING: i32 = 24;
const GRID_VERTICAL_INSETS: i32 = TOP + BOTTOM + BOTTOM_PADDING;
pub const LIST: i32 = BAR + 50;
pub const ITEM: i32 = 58;
pub const UI_FONT_Y: i32 = 99;
pub const TERMINAL_FONT_Y: i32 = UI_FONT_Y + 52;
pub const FONT_FIELDS: [(FontTarget, i32, i32); 3] = [
    (FontTarget::Ui, UI_FONT_Y, 250),
    (FontTarget::Japanese, TERMINAL_FONT_Y + 42, 376),
    (FontTarget::Latin, TERMINAL_FONT_Y + 84, 376),
];
// 左に同梱している書体の名前、右にどちらの版を優先するかのスイッチを並べる。
#[cfg(target_os = "macos")]
pub const FONT_SOURCE_ROW: std::ops::Range<i32> = 319..341;
#[cfg(target_os = "macos")]
pub const PREFER_BUNDLED_X: std::ops::Range<i32> = 310..482;
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
pub struct FontLink {
    pub left: i32,
    pub width: i32,
    pub label: &'static str,
    pub url: &'static str,
}
#[cfg(target_os = "macos")]
pub static FONT_LINKS: [FontLink; 2] = [
    FontLink {
        left: 16,
        width: 84,
        label: "Fira Code",
        url: "https://github.com/tonsky/FiraCode/releases/latest",
    },
    FontLink {
        left: 106,
        width: 198,
        label: "Symbols Nerd Font Mono",
        url: "https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/NerdFontsSymbolsOnly",
    },
];
pub const FONT_MENU_Y: i32 = 137;
pub const FONT_MENU_ROW: i32 = 26;
pub const THEME_Y: i32 = 99;
pub const THEME_STEP: i32 = 74;
pub const THEME_BUTTON: i32 = 68;
pub const CURSOR_Y: i32 = THEME_Y + 44;
/// カーソルの色のボタンの左端と幅。「カスタム」はテーマの行とそろえる。
pub const CURSOR_BUTTONS: [(Target, i32, i32); 2] = [
    (Target::AccentCursor, 160, 228),
    (Target::CustomCursor, 396, 84),
];
pub const WORKSPACE_NAME_Y: i32 = CURSOR_Y + 42;
pub const WORKSPACE_NAME_BUTTONS: [(i32, i32, WorkspaceName, crate::language::Label); 3] = [
    (
        176,
        116,
        WorkspaceName::Repository,
        label!("リポジトリ", "Repository"),
    ),
    (
        296,
        96,
        WorkspaceName::Directory,
        label!("フォルダ", "Folder"),
    ),
    (396, 84, WorkspaceName::Number, label!("連番", "Number")),
];
// Reserve the extra width for the longer Windows integration label at the end.
pub const PAGE_WIDTH: i32 = if cfg!(windows) {
    60
} else {
    460 / PAGES.len() as i32
};
pub const MCP_CONFIG: [(McpButton, i32, &str); 2] = [
    (McpButton::Codex, 148, "Codex  (config.toml)"),
    (McpButton::Claude, 198, "Claude Code  (.mcp.json)"),
];

pub struct Tab {
    pub id: usize,
    pub share: Option<Box<crate::mcp::Share>>,
    pub mouse_paused: bool,
    pub(crate) image_click: Option<Box<crate::images::ImageClick>>,
    pub custom_name: Option<String>,
    pub title: String,
    title_refresh: Option<Box<title::Refresh>>,
    pub folder: String,
    pub dir: PathBuf,
    repository: RepositoryName,
    generation: u64,
    pub selected: Option<TextPos>,
    pub filter: Option<Box<Filter>>,
    pub term: Terminal,
    pub shell: Option<Shell>,
    // A shell that exited must never be restarted just by selecting its tab.
    deferred: bool,
    trim_after: Option<Instant>,
    pub status: Option<String>,
    pub unread: bool,
    pub history: ViewRows,
    // リサイズのたびに折り返しの先頭へ丸めると、元の幅に戻しても読んでいた位置に戻れない。
    // 背面で表示行を破棄した場合も、読み直す論理行とセルだけは残す。
    history_anchor: Option<TextPos>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        // どの閉じ方でも通る。中身が空くのはこの後だが、返すのは 1 秒以上たってからなので間に合う。
        crate::compression::tidy();
    }
}

fn folder_name(dir: &std::path::Path) -> String {
    dir.file_name()
        .unwrap_or(dir.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// 端末生成時とテーマの確定時に、色を解除したときの戻り先を更新する。
fn configure_colors(term: &mut Terminal, theme: &Theme, cursor: Option<u32>) {
    let rgb = |color: u32| {
        let [_, r, g, b] = color.to_be_bytes();
        (r, g, b)
    };
    term.set_ansi_colors(&crate::paint::ANSI);
    term.set_reply_config(hayatty_vt::ReplyConfig {
        foreground: rgb(theme.fg),
        background: rgb(theme.base),
        cursor: rgb(cursor.unwrap_or(theme.accent)),
        dark: !theme.light,
        ..*term.reply_config()
    });
}

struct GridMetrics {
    left: i32,
    width: i32,
    height: row_grid::RowGrid,
    scale: f32,
}

impl GridMetrics {
    fn apply(&self, term: &mut Terminal) {
        // 幅は GDI と同じく、両端をピクセル座標に変換してから差を取る。行の高さは一定である。
        let px = |n: i32| (n as f32 * self.scale).round() as u32;
        let grid_px = (
            px(self.left + self.width * term.cols() as i32) - px(self.left),
            self.height.pixels() as u32 * term.rows() as u32,
        );
        let config = hayatty_vt::ReplyConfig {
            cell_width_px: px(self.width) as u16,
            cell_height_px: self.height.pixels() as u16,
            grid_px,
            ..*term.reply_config()
        };
        term.set_reply_config(config);
    }
}

impl Tab {
    pub(crate) fn program(&self) -> Option<hayatty_vt::ProgramStatus> {
        let status = self.term.program_status()?;
        (!self.shell.as_ref().is_some_and(Shell::is_log)).then_some(status)
    }

    pub(crate) fn progress(&self) -> Option<hayatty_vt::Progress> {
        self.shell.as_ref()?;
        self.term.progress()
    }

    fn reported_directory(&self) -> Option<&hayatty_vt::DirectoryReport> {
        self.term
            .directory_report()
            .filter(|_| self.shell.as_ref().is_some_and(|shell| !shell.is_log()))
    }

    pub(crate) fn display_folder(&self) -> &str {
        if let Some(report) = self.reported_directory() {
            return std::path::Path::new(report.path())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(report.path());
        }
        &self.folder
    }

    pub(crate) fn shell_launch(&self) -> Launch {
        let mut launch = Launch::shell();
        #[cfg(target_os = "macos")]
        if let Some(report) = self.reported_directory() {
            launch.inherit_directory(report);
            return launch;
        }
        #[cfg(windows)]
        let usable = crate::shell::can_start_in(&self.dir);
        #[cfg(not(windows))]
        let usable = true;
        if usable && self.dir.is_absolute() && self.dir.is_dir() {
            launch.dir.clone_from(&self.dir);
        }
        #[cfg(windows)]
        if let Some(report) = self.reported_directory() {
            // Keep the last confirmed directory as the fallback until the worker checks the hint.
            launch.reported_dir = Some(report.path().into());
        }
        launch
    }

    pub fn display_name(&self) -> Cow<'_, str> {
        match self
            .custom_name
            .as_deref()
            .or_else(|| self.application_title())
        {
            Some(name) => name.into(),
            None if self.id == 1 => self.title.as_str().into(),
            None => format!("{} {}", self.title, self.id).into(),
        }
    }
    pub fn send(&self, input: Input) {
        if let Some(shell) = &self.shell {
            let _ = shell.send(input);
        }
    }

    fn replies(shell: &Option<Shell>) -> impl FnMut(PtyBytes) {
        |reply| {
            if let Some(shell) = shell {
                shell.send_reply(reply);
            }
        }
    }

    fn flush_replies(&mut self) {
        if self.term.has_replies() {
            Self::replies(&self.shell)(self.term.take_reply_bytes());
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if !visible && let Some(filter) = &mut self.filter {
            filter.hide();
        }
        if self.term.set_visible(visible) {
            self.flush_replies();
        }
    }

    fn feed_output(&mut self, bytes: &[u8]) {
        self.term
            .feed_with_reply_bytes(bytes, Self::replies(&self.shell));
    }

    fn feed_segment(&mut self, bytes: &[u8]) -> usize {
        self.term
            .feed_display_segment_with_reply_bytes(bytes, Self::replies(&self.shell))
    }

    fn update(
        &mut self,
        mut display: Option<&mut Presentation>,
        limit: usize,
        budget: &mut OutputBudget,
        pending: Option<&resize::Layout>,
        muted: u32,
        keys: &shortcuts::Shortcuts,
    ) -> TabUpdate {
        // 入力先でなくても可視ペインは同期出力を保留する。入力の優先度は変えない。
        let active = display
            .as_ref()
            .is_some_and(|screen| screen.active(self.id));
        if let Some(shell) = &self.shell {
            shell.set_foreground(active);
        }
        let had_bell = self.term.has_bell();
        let progress = self.progress();
        let program = self.program();
        let images = self.term.image_bytes();
        let installed = self.term.history_mut().install_ready();
        let mut update = TabUpdate::default();
        let streaming = self.filter.as_ref().is_some_and(|f| {
            self.term
                .commands()
                .back()
                .is_some_and(|b| b.end.is_none() && b.prompt == f.block)
        });
        let pushed = self.term.history().stats().pushed_rows;
        let mut received = 0;
        for _ in 0..limit {
            let Some(event) = self.shell.as_ref().and_then(Shell::try_output) else {
                break;
            };
            received += 1;
            update.fresh |= self.shell.as_ref().is_some_and(Shell::may_answer);
            let bytes = match event {
                Output::Data(bytes) => {
                    let bytes = bytes.as_slice();
                    #[cfg(feature = "measure-ui")]
                    crate::measure::received(bytes, active);
                    #[cfg(feature = "measure-ui")]
                    let start = crate::measure::pipeline::active().then(|| {
                        crate::measure::pipeline::consumed(bytes.len());
                        Instant::now()
                    });
                    if self.term.is_bell_run(bytes) || self.term.is_tab_status_run(bytes) {
                        // 表示行と未読印は変えず、バッチの最後にタブ表示の差分だけを反映する。
                        self.feed_output(bytes);
                    } else if let Some(screen) = &mut display {
                        // A visible neighbour can also be showing scrollback. Refresh
                        // it for terminal data, not for unchanged bells or tab status.
                        update.repaint |=
                            screen.feed(self, bytes) || (!active && !screen.holding(self.id));
                    } else {
                        update.repaint |= !self.unread;
                        self.unread = true;
                        self.feed_output(bytes);
                    }
                    #[cfg(feature = "measure-ui")]
                    if let Some(start) = start {
                        crate::measure::pipeline::fed(start);
                    }
                    let (cwd, generation) = self.term.shell_directory();
                    if self.generation != generation {
                        self.generation = generation;
                        update.prompt = true;
                        let path = std::path::Path::new(cwd);
                        if path.is_absolute() && path != self.dir {
                            update.repaint = true;
                            update.directory_changed = true;
                            self.dir = path.into();
                            self.folder = folder_name(path);
                            self.repository.directory_changed();
                        }
                    }
                    bytes.len()
                }
                #[cfg(windows)]
                Output::ReviewPaste(review) => {
                    // 背面に移っていたら返事を捨て、入力側の待ちを解除する。
                    if active {
                        update.paste = Some(review);
                    }
                    0
                }
                Output::Directory(path) => {
                    self.folder = folder_name(&path);
                    self.dir = path;
                    self.repository.directory_changed();
                    update.directory_changed = true;
                    update.repaint = true;
                    0
                }
                Output::End(status) => {
                    #[cfg(feature = "measure-ui")]
                    if crate::measure::pipeline::active() {
                        crate::measure::pipeline::ended(&status, &self.term);
                    }
                    update.repaint |= display.is_some();
                    update.share_changed |= self.share.is_some();
                    if let Some(screen) = &mut display {
                        screen.finish(self);
                    }
                    if self.shell.as_ref().is_some_and(Shell::is_log) {
                        self.term.cancel_sync_output();
                        self.term.clear_programs();
                        self.term.cancel_clipboard_transfer();
                        self.term.cancel_image_transfer();
                    } else {
                        self.show_exit(&status, muted, keys);
                    }
                    self.term.clear_title();
                    self.share = None;
                    self.status = Some(status);
                    self.shell = None;
                    0
                }
            };
            budget.spend(bytes);
            if budget.exhausted() {
                break;
            }
        }
        update.received = received != 0;
        update.title_changed = update.received && self.term.take_title_change();
        if update.received
            && self.term.take_directory_change()
            && self.shell.as_ref().is_some_and(|shell| !shell.is_log())
        {
            update.directory_changed = true;
            update.repaint = true;
        }
        update.bell_changed = had_bell != self.term.has_bell();
        let current = self.program();
        let latest = self.progress();
        update.progress_changed = progress != latest || program != current;
        update.program_changed = program.map(|p| p.state) != current.map(|p| p.state);
        let kind = |p: Option<hayatty_vt::Progress>| p.map(|p| std::mem::discriminant(&p));
        update.number_only =
            update.progress_changed && !update.program_changed && kind(progress) == kind(latest);
        update.images_grew = self.term.image_bytes() > images;
        if update.received
            && let Some(click) = &mut self.image_click
            && !click.update(&self.term)
        {
            self.image_click = None;
        }
        update.history_changed = installed || pushed != self.term.history().stats().pushed_rows;
        if installed && self.term.history().is_settled() {
            crate::compression::tidy();
        }
        if update.received && (update.prompt || self.shell.is_none()) {
            self.term.trim();
            // 残りの圧縮は急がない。続けて打つコマンドの間には出さず、止まるのを待つ。
            let waiting = self.term.history().has_idle_blocks();
            self.trim_after = waiting.then(|| Instant::now() + sync_output::HOLD);
        } else if update.received
            && (self.term.holds_spare_memory()
                || (update.history_changed && self.term.history().stats().sealed_blocks > 0))
        {
            self.trim_after = Some(Instant::now() + sync_output::HOLD);
        }
        update.full_batch = (received == limit || budget.exhausted()) && self.shell.is_some();
        // 上限に達しても、残りが無いことは多い。残りを調べられない相手だけ、もう一度起きて確かめる。
        let more = self.shell.as_ref().and_then(Shell::has_more);
        update.more = more.unwrap_or(update.full_batch);
        if (received > 0 || installed)
            && let Some(top) = self.history_anchor
            && (self.term.alternate_screen()
                || self.term.history().line_count() == 0
                || top < self.term.history().first_pos()
                || (!self.history.rows.is_empty()
                    && self.history.rows.len() < self.term.rows()
                    && pushed != self.term.history().stats().pushed_rows))
        {
            self.refresh_history(display.as_ref().is_some_and(|screen| !screen.hidden));
        }
        if let Some(mut share) = self.share.take() {
            update.share_changed |= share.changed();
            if share.phase() == crate::mcp::Phase::Closed {
                update.share_changed = true;
            } else {
                let held = display
                    .as_ref()
                    .is_some_and(|screen| screen.holding(self.id));
                share.service(|operation| {
                    if let Some(layout) = pending {
                        update.history_changed |= layout.apply(self, false);
                    }
                    self.mcp_operation(operation, held)
                });
                self.share = Some(share);
            }
        }
        // 画面を消したコマンドの記録は、位置が変わる。選択とフィルタは、同じコマンドを追う。
        let moved = self.term.take_moved_command();
        if let Some((_, to)) = moved.filter(|&(from, _)| self.selected == Some(from)) {
            self.selected = Some(to);
        }
        // 前面のフィルタは、見えている行を前後で比べるため、呼び出し側が追いつかせる。
        if let Some(f) = &mut self.filter {
            f.pending |= (received > 0 && streaming) || f.expired(&self.term);
            if let Some((_, to)) = moved.filter(|&(from, _)| from == f.block) {
                f.follow(to);
            }
        }
        update
    }

    // 背面のタブは選択時に追いつく。代替画面の内容は主画面の出力に含めない。
    fn refresh_filter(&mut self) {
        let Some(f) = &mut self.filter else { return };
        if !f.pending || self.term.alternate_screen() {
            return;
        }
        if let Some(b) = self
            .term
            .commands()
            .iter()
            .rev()
            .find(|b| b.prompt == f.block)
            .cloned()
        {
            let cols = self.term.cols();
            f.refresh(&mut self.term, &b, cols);
        } else {
            f.detach(&mut self.term);
        }
    }

    fn latest(&mut self) -> bool {
        if self.history_anchor.take().is_none() {
            return false;
        }
        self.history = ViewRows::new();
        self.term.history_mut().drop_cache();
        true
    }

    fn refresh_history(&mut self, visible: bool) {
        let Some(anchor) = &mut self.history_anchor else {
            return;
        };
        if self.term.alternate_screen() || self.term.history().line_count() == 0 {
            self.latest();
            return;
        }
        *anchor = (*anchor).max(self.term.history().first_pos());
        if visible {
            self.scroll(0);
        } else if !self.history.rows.is_empty() {
            self.history = ViewRows::new();
            self.term.history_mut().drop_cache();
        }
    }

    fn restore_history(&mut self) {
        if self.history_anchor.is_some() && self.history.rows.is_empty() {
            self.refresh_history(true);
        }
    }

    fn scroll(&mut self, delta: i32) {
        if self.term.alternate_screen() || (delta <= 0 && self.history_anchor.is_none()) {
            return;
        }
        let width = self.term.cols() as u16;
        let rows = self.term.rows();
        let hist = self.term.history_mut();
        let (mut start, cell) = match self.history_anchor {
            None => (hist.end_pos(), 0),
            Some(anchor) => (
                ViewPos {
                    line: anchor.line,
                    row: self.history.rows.first().map_or(0, |r| r.row),
                },
                anchor.cell,
            ),
        };
        if delta == 0 || self.history.rows.is_empty() {
            // 幅の変更後も元の先頭セルを含む行から読み始める。
            let first = hist.first_cell(start.line);
            start.row = if cell <= first {
                0
            } else {
                hist.with_line(start.line, |l| {
                    Wrap::new(l.text, l.is_ascii(), width)
                        .with_clusters(l.clusters)
                        .take_while(|seg| first + seg.cell_start <= cell)
                        .count()
                        .saturating_sub(1) as u32
                })
                .unwrap_or(0)
            };
        }
        // 末尾からの距離を数え直さず、今読んでいる行から移動する。
        if delta > 0 {
            // 折り返し行は右端の詰め物を含めて表示時の幅になる。幅が同じで、
            // 確定済みの同じ論理行内を戻るなら、末尾まで数え直さずに済む。
            let back = delta as u32;
            if start.row >= back
                && let Some(top) = self.history.rows.first()
                && top.wraps
                && top.cells + u16::from(top.pad) == width
                && start.line >= hist.first_id()
                && start.line < hist.next_id()
                && Some(start.line) != hist.open_line_id()
            {
                start.row -= back;
            } else {
                start = hist.seek_back(start, width, delta as usize);
            }
        } else if delta < 0 {
            let mut skip = delta.unsigned_abs() as usize;
            if let Some(row) = self.history.rows.get(skip) {
                start = ViewPos {
                    line: row.line,
                    row: row.row,
                };
            } else {
                while skip > 0 && start < hist.end_pos() {
                    let remaining = hist
                        .row_count(start.line, width)
                        .unwrap_or(1)
                        .saturating_sub(start.row) as usize;
                    if skip < remaining {
                        start.row += skip as u32;
                        break;
                    }
                    skip -= remaining;
                    start.line += 1;
                    start.row = 0;
                }
            }
        }
        if start >= hist.end_pos() {
            self.latest();
            return;
        }
        self.history.clear();
        hist.rows_forward(start, width, rows, &mut self.history);
        // 操作で移動したときと、履歴から元の行が消えたときにだけ基準を更新する。
        self.history_anchor = self.history.rows.first().map(|row| TextPos {
            line: row.line,
            cell: if delta == 0 && row.line == start.line {
                cell
            } else {
                row.cell_start
            },
        });
    }

    fn output_fills_page(&mut self, start: TextPos, end: TextPos) -> bool {
        let rows = self.term.rows();
        let cols = self.term.cols() as u16;
        if end.line.saturating_sub(start.line) >= rows as u64 {
            return true;
        }
        // 少ない論理行でも、長い行が折り返されて画面を占める場合がある。
        let mut count = 0;
        for line in start.line..=end.line {
            if line == end.line && end.cell == 0 {
                break;
            }
            let hist = self.term.history();
            let from = if line == start.line {
                hist.cell_in_text(start)
            } else {
                0
            };
            let to = if line == end.line {
                hist.cell_in_text(end)
            } else {
                u32::MAX
            };
            let n = self.term.with_logical_line(line, |text, ascii, clusters| {
                Wrap::new(text, ascii, cols)
                    .with_clusters(clusters)
                    .filter(|r| {
                        r.cell_start < to && (from == 0 || r.cell_start + u32::from(r.cells) > from)
                    })
                    .take(rows - count)
                    .count()
            });
            count += n.unwrap_or(1);
            if count >= rows {
                return true;
            }
        }
        false
    }

    fn pos(&self, (row, col): (usize, usize)) -> TextPos {
        if let Some(hist) = self.history.rows.get(row) {
            TextPos {
                line: hist.line,
                cell: hist.cell_start + col.min(hist.cells as usize) as u32,
            }
        } else {
            let screen = (row - self.history.rows.len()).min(self.term.rows() - 1);
            // 右端の空き 1 セルを含めると、次の行に送った全角文字まで選ばれる。
            let col = if col >= self.term.cols() && self.term.row_meta(screen).is_wrapped() {
                hayatty_vt::row::row_take_len(
                    self.term.row_cells(screen),
                    &self.term.row_meta(screen),
                )
            } else {
                col
            };
            self.term.text_pos_of(screen, col)
        }
    }

    // OSC 133 の開始位置は昇順。カーソルを戻す出力もあるので、終了位置の順序は仮定しない。
    fn block_on_row(
        &self,
        row: usize,
        start: TextPos,
        expired: &mut usize,
    ) -> Option<&CommandBlock> {
        #[cfg(test)]
        tests::BLOCK_LOOKUPS.set(tests::BLOCK_LOOKUPS.get() + 1);
        let blocks = self.term.commands();
        let cells = self
            .history
            .rows
            .get(row)
            .map_or(self.term.cols(), |r| usize::from(r.cells));
        let end = TextPos {
            line: start.line,
            cell: start.cell + cells as u32,
        };
        let n = blocks.partition_point(|b| b.prompt <= end);
        if n <= *expired {
            return None;
        }
        let hit = blocks
            .range(*expired..n)
            .rev()
            .find(|b| b.end.is_none_or(|e| start < e));
        if hit.is_none() {
            // ここまでのコマンドはすべて終了済み。下の行では再検索しない。
            *expired = n;
        }
        hit
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Search(SearchAction),
    Notification,
    GridSize,
    Grid(grid_size::Control),
    Mcp(usize),
    McpButton(McpButton),
    NewWorkspace,
    Workspace(usize),
    CloseWorkspace(usize),
    SidebarResize,
    PaneResize(panes::Axis),
    Split(panes::Axis),
    ClosePane(usize),
    Toggle,
    Add,
    Tab(usize),
    Close(usize),
    Screen,
    #[cfg(windows)]
    Minimize,
    #[cfg(windows)]
    MainMenu(Option<menubar::Menu>),
    #[cfg(windows)]
    Maximize,
    #[cfg(windows)]
    Quit,
    Caption,
    About,
    Page(Page),
    Shortcut(shortcuts::Button),
    Language(crate::language::Choice),
    WorkspaceName(WorkspaceName),
    Preference(usize),
    Theme(usize),
    CustomTheme,
    AccentCursor,
    CustomCursor,
    Palette(Control),
    Emoji(crate::emoji::Item),
    Fonts(FontTarget),
    #[cfg(target_os = "macos")]
    FontLink(&'static FontLink),
    #[cfg(target_os = "macos")]
    PreferBundled,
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
    Latest,
    Mouse,
    PinnedOutput,
    PinnedFilter,
    PinnedMenu,
    None,
    Settings,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Resize(i32, i32),
    CopyMcp(McpButton),
    #[cfg(target_os = "macos")]
    OpenFontPage(&'static str),
    Copy(Part),
    CopyText(String),
    Paste,
    #[cfg(windows)]
    Associate(usize, bool),
    #[cfg(windows)]
    Window(Target),
    None,
    ConfirmClose(CloseRequest),
    About,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CloseScope {
    All,
    Pane(usize),
    Right(usize),
    Others(usize),
    WorkspacesBelow,
    OtherWorkspaces,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CloseRequest {
    space: usize,
    id: usize,
    count: usize,
    layout: u64,
    scope: CloseScope,
}

impl CloseRequest {
    pub(crate) fn needs_confirmation(self) -> bool {
        matches!(self.scope, CloseScope::Pane(_)) || preferences::confirm_close()
    }
}

pub enum OverlayKey {
    Tab { reverse: bool },
    Activate,
    Scroll(i32),
    Page(i32),
    Home,
    End,
}

#[derive(Clone, Copy, Default)]
pub struct KeyModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

pub enum PasteResult {
    Done,
    Confirm(PendingPaste),
}

pub struct PendingPaste {
    workspace: usize,
    tab: usize,
    action: PasteAction,
}

enum PasteAction {
    Write(Vec<u8>),
    #[cfg(windows)]
    Approve(crate::shell::paste_mode::Reply),
}

impl PendingPaste {
    pub const WARNING: crate::language::Label = label!(
        "貼り付け先で改行が Enter として扱われ、コマンドが実行される可能性があります。複数行を貼り付けますか？",
        "Line breaks may act as Enter and run commands. Paste multiple lines?"
    );

    fn still_targeted(&self, app: &App) -> bool {
        let requested = match &self.action {
            PasteAction::Write(_) => false,
            #[cfg(windows)]
            PasteAction::Approve(_) => true,
        };
        app.workspace().id == self.workspace
            && app.tab().id == self.tab
            && app.tab().term.modes().bracketed_paste == requested
            && app.terminal_input_active()
            && app.tab().shell.is_some()
    }

    pub fn accept(self, app: &mut App) -> bool {
        // 確認中も Apple イベントや端末の出力が届く。別のタブや入力欄には送らない。
        if !self.still_targeted(app) {
            return false;
        }
        match self.action {
            PasteAction::Write(bytes) => {
                app.write_terminal(PtyBytes::Owned(bytes));
                true
            }
            #[cfg(windows)]
            PasteAction::Approve(reply) => {
                reply.approve();
                true
            }
        }
    }
}

type Point = (usize, usize);

pub struct Workspace {
    pub id: usize,
    pub custom_name: Option<String>,
    pub emoji: String,
    next_tab: usize,
    pub tabs: Vec<Tab>,
    pub(crate) splits: Option<Box<panes::Splits>>,
    pub active: usize,
    pub first: usize,
}
impl Workspace {
    pub fn display_name(&self, app: &App) -> Cow<'_, str> {
        if let Some(name) = &self.custom_name {
            return name.as_str().into();
        }
        // Use the same tab as folder matching and emoji lookup. OSC 7 and
        // OSC 9;9 are display hints only and must not initiate file access.
        if app.workspace_name != WorkspaceName::Number
            && let Some(tab) = self.tabs.first()
        {
            if app.workspace_name == WorkspaceName::Repository
                && tab.reported_directory().is_none()
                && let Some(name) = tab.repository.get(&tab.dir, &app.changes)
            {
                return name.into();
            }
            let folder = tab.display_folder();
            if !folder.trim().is_empty() {
                return folder.into();
            }
        }
        tr_format!("ワークスペース {}", "Workspace {}", self.id).into()
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub(crate) fn program_state(&self) -> Option<hayatty_vt::ProgramState> {
        self.tabs
            .iter()
            .filter_map(Tab::program)
            .map(|p| p.state)
            .max_by_key(|state| state.priority())
    }

    // ウィンドウ、ワークスペース、フィルタの切り替え。見出しだけのタブは対象外。
    fn set_visible(&mut self, visible: bool) {
        if let Some(splits) = &self.splits {
            let show_others = self.tab().filter.is_none();
            for (i, tab) in self.tabs.iter_mut().enumerate() {
                if splits.selected(tab.id) {
                    tab.set_visible(visible && (i == self.active || show_others));
                }
            }
        } else {
            self.tabs[self.active].set_visible(visible);
        }
    }

    // Only the first tab can supply the workspace emoji, even when it is in the background.
    fn output_tabs(
        &mut self,
    ) -> impl Iterator<Item = (usize, &mut Tab, Option<&mut String>, Option<&panes::Splits>)> {
        let splits = self.splits.as_deref();
        let id = self.id;
        let mut tabs = self.tabs.iter_mut();
        let first = tabs
            .next()
            .map(|tab| (id, tab, Some(&mut self.emoji), splits));
        first
            .into_iter()
            .chain(tabs.map(move |tab| (id, tab, None, splits)))
    }
}

struct PinnedOutput {
    prompt: TextPos,
    // 履歴が消えると、残った分だけが出力になる。
    output: TextPos,
    end: Option<TextPos>,
    // 短い出力も判定結果を残し、次の通知で高さを計算し直さない。
    name: Option<String>,
}

pub struct App {
    live_resize: bool,
    scrollback: preferences::Scrollback,
    search: Option<Box<HistorySearch>>,
    pub grid_picker: Option<Box<grid_size::Picker>>,
    // The status font is measured by the native canvas. Only the drawn label is clickable.
    pub grid_button: std::cell::Cell<Option<(i32, i32)>>,
    pub(crate) notices: notifications::Inbox,
    pub mcp_panel: Option<Box<mcp_panel::Panel>>,
    pub transient: bool,
    pub(crate) session: crate::session::Session,
    pub(crate) restore_error: Option<crate::session::LayoutError>,
    pub changes: Tracker,
    pub workspace_name: WorkspaceName,
    auto_tab_width: bool,
    pub show_git: bool,
    pub case_sensitive: bool,
    copy_prompt: bool,
    clipboard_write: bool,
    copy_on_select: bool,
    /// 端末で押した Ctrl + V を、アプリに渡さずに貼り付ける。
    #[cfg(windows)]
    pub(crate) paste_ctrl_v: bool,
    blink: blink::Blink,
    /// 点滅の消灯中など、カーソルを除いた本文を描く間だけ立てる。
    pub(crate) omit_cursor: bool,
    pub(crate) selecting: bool,
    reorder: Option<Box<reorder::Drag>>,
    pub(crate) drag_timer: bool,
    mouse: mouse::MouseState,
    mouse_enabled: bool,
    mouse_motion_enabled: bool,
    #[cfg(windows)]
    pub maximized: bool,
    pub settings: bool,
    /// Keyboard focus within the settings panel, in panel coordinates.
    #[cfg(windows)]
    pub(crate) settings_focus: Option<[i32; 4]>,
    pub shortcuts: shortcuts::Shortcuts,
    pub page: Page,
    pub language: crate::language::Choice,
    pub rename: Option<crate::rename::Editor>,
    pub appearance: Appearance,
    #[cfg(windows)]
    contrast_theme: Option<Theme>,
    pub editor: Option<Editor>,
    pub font: crate::preferences::Fonts,
    pub menu: Option<Box<context_menu::ContextMenu>>,
    block_confirm_repeat: bool,
    pub options: Vec<bool>,
    #[cfg(windows)]
    folder_registration: Option<Arc<std::sync::OnceLock<std::io::Result<()>>>>,
    pub message: Option<String>,
    pub width: i32,
    pub height: i32,
    display_scale: f32,
    pub spaces: Vec<Workspace>,
    pub(crate) directory_emojis: directory_emojis::DirectoryEmojis,
    pub current: usize,
    pub first: usize,
    pub sidebar: bool,
    sidebar_width: i32,
    sidebar_drag: Option<sidebar::Drag>,
    pub hover: Target,
    links: links::Links,
    pub focused: bool,
    pub(crate) bar_width: i32,
    // ワークスペースとタブの ID。閉じたタブの添字を別のタブが引き継ぐことがある。
    focus_target: Option<(usize, usize)>,
    pub selection: Option<Selection>,
    pub marked: String,
    next_id: usize,
    wake: Wake,
    wake_pending: Arc<AtomicBool>,
    background_cursor: usize,
    input_wakes_left: u8,
    presentation: Presentation,
    // 描くときに復号する。端末が画像を持たなければ空のまま。
    pub(crate) images: std::cell::RefCell<crate::images::Cache>,
    pub(crate) chrome_dirty: bool,
    // タイトルバーとステータスバーだけに出る変更。
    pub(crate) title_dirty: bool,
    pub(crate) status_dirty: bool,
    pub(crate) reading_dirty: bool,
    pub(crate) headers: repaint::Headers,
    numbers: repaint::Numbers,
    /// What the last paint highlighted under the pointer.
    pointed: repaint::Pointed,
    pub(crate) input_response: bool,
    pub(crate) input_follow_up: bool,
    follow_until: Option<Instant>,
    #[cfg(windows)]
    paste_confirmation: Option<Box<PendingPaste>>,
    wheel_remainder: f64,
    wheel_sidebar: bool,
    pinned: Option<PinnedOutput>,
}
impl App {
    pub fn new(
        width: i32,
        height: i32,
        wake: Wake,
        launch: Launch,
        config: preferences::StartupConfig,
    ) -> Self {
        let mut app = Self::from_config(width, height, wake, &config.doc);
        app.transient = launch.transient();
        if !app.transient && !cfg!(test) {
            app.directory_emojis =
                directory_emojis::DirectoryEmojis::new(preferences::settings_dir().ok());
        }
        if !cfg!(test) && crate::session::restore_with_config(&mut app, !launch.explicit, &config) {
            if launch.explicit {
                app.sync_output();
                app.reopen_with_config(launch, &config.doc);
            }
            return app;
        }
        app.new_space(launch);
        if app.restore_error.is_some() {
            app.open_settings();
        }
        #[cfg(feature = "measure-ui")]
        crate::measure::headers::setup(&mut app);
        #[cfg(feature = "measure-ui")]
        crate::measure::terminals::setup(&mut app);
        app
    }
    #[cfg(test)]
    pub(crate) fn empty(width: i32, height: i32, wake: Wake) -> Self {
        Self::from_config(width, height, wake, &preferences::snapshot())
    }

    fn from_config(width: i32, height: i32, wake: Wake, config: &toml_edit::DocumentMut) -> Self {
        let language = crate::language::Choice::read(config);
        if !cfg!(test) {
            language.apply();
        }
        let wake_pending = Arc::new(AtomicBool::new(false));
        let pending = wake_pending.clone();
        let wake: Wake = Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                #[cfg(feature = "measure-ui")]
                crate::measure::notification();
                wake();
            }
        });
        Self {
            live_resize: false,
            transient: false,
            session: Default::default(),
            restore_error: None,
            directory_emojis: Default::default(),
            scrollback: preferences::scrollback(config),
            search: None,
            grid_picker: None,
            grid_button: std::cell::Cell::new(None),
            notices: Default::default(),
            mcp_panel: None,
            changes: Tracker::new(wake.clone()),
            workspace_name: WorkspaceName::read(config),
            auto_tab_width: read_from(config, Setting::AutoTabWidth),
            show_git: read_from(config, Setting::Git),
            case_sensitive: read_from(config, Setting::Case),
            copy_prompt: read_from(config, Setting::CopyPrompt),
            clipboard_write: read_from(config, Setting::ClipboardWrite),
            copy_on_select: read_from(config, Setting::CopyOnSelect),
            #[cfg(windows)]
            paste_ctrl_v: read_from(config, Setting::PasteCtrlV),
            blink: blink::Blink::new(read_from(config, Setting::CursorBlink)),
            omit_cursor: false,
            selecting: false,
            reorder: None,
            drag_timer: false,
            mouse: mouse::MouseState::default(),
            mouse_enabled: read_from(config, Setting::Mouse),
            mouse_motion_enabled: read_from(config, Setting::MouseMotion),
            #[cfg(windows)]
            maximized: false,
            settings: false,
            #[cfg(windows)]
            settings_focus: None,
            shortcuts: shortcuts::Shortcuts::load(config),
            page: Page::General,
            language,
            rename: None,
            appearance: preferences::load_theme(config),
            #[cfg(windows)]
            contrast_theme: None,
            editor: None,
            font: preferences::Fonts::load(config),
            menu: None,
            block_confirm_repeat: false,
            options: vec![],
            #[cfg(windows)]
            folder_registration: None,
            message: None,
            width,
            height,
            display_scale: 1.0,
            spaces: vec![],
            current: 0,
            first: 0,
            sidebar: read_from(config, Setting::Sidebar),
            sidebar_width: preferences::sidebar_width(config),
            sidebar_drag: None,
            hover: Target::None,
            links: Default::default(),
            focused: true,
            bar_width: 2,
            focus_target: None,
            selection: None,
            marked: String::new(),
            next_id: 1,
            wake,
            wake_pending,
            background_cursor: 0,
            input_wakes_left: 0,
            presentation: Presentation::default(),
            images: Default::default(),
            chrome_dirty: true,
            title_dirty: false,
            status_dirty: false,
            reading_dirty: false,
            headers: repaint::Headers::default(),
            numbers: repaint::Numbers::default(),
            pointed: repaint::Pointed::default(),
            input_response: false,
            input_follow_up: false,
            follow_until: None,
            #[cfg(windows)]
            paste_confirmation: None,
            wheel_remainder: 0.0,
            wheel_sidebar: false,
            pinned: None,
        }
    }
    pub fn left(&self) -> i32 {
        self.left_for(self.width)
    }
    pub fn visible(&self) -> usize {
        ((self.height - LIST - 54) / ITEM).max(1) as usize
    }
    pub fn size(&self) -> (usize, usize) {
        if self.split_view() {
            return self
                .pane_area()
                .size(self.font.cell_width(), self.font.line_height());
        }
        self.grid_for(self.width, self.height)
    }
    #[cfg(windows)]
    pub(crate) fn grid_rows(&self) -> usize {
        self.grid_for(self.width, self.height).1
    }
    fn grid_for(&self, width: i32, height: i32) -> (usize, usize) {
        (
            ((width - self.left_for(width) - 2 * PAD) / self.font.cell_width()).clamp(8, 1000)
                as usize,
            self.row_grid()
                .rows_above(height - BOTTOM - BOTTOM_PADDING)
                .clamp(2, 500) as usize,
        )
    }
    fn grid_metrics(&self) -> GridMetrics {
        GridMetrics {
            left: self.pane_area().left + PAD,
            width: self.font.cell_width(),
            height: self.row_grid(),
            scale: self.display_scale,
        }
    }
    pub(crate) fn display_scale(&self) -> f32 {
        self.display_scale
    }
    /// 別のスレッドから、表示に関わる変化を知らせる口。
    pub(crate) fn waker(&self) -> &Wake {
        &self.wake
    }
    pub fn set_display_scale(&mut self, scale: f32) {
        if self.display_scale == scale {
            return;
        }
        self.display_scale = scale;
        // 行の高さを画素の整数にそろえるので、同じ大きさでも入る行数が変わる。
        self.resize(self.width, self.height);
    }
    fn grid_bottom(&self) -> i32 {
        self.pane_area().top + self.tab().term.rows() as i32 * self.font.line_height()
    }
    pub fn workspace(&self) -> &Workspace {
        &self.spaces[self.current]
    }
    pub fn tab(&self) -> &Tab {
        self.workspace().tab()
    }
    pub(crate) fn tab_mut(&mut self) -> &mut Tab {
        let ws = &mut self.spaces[self.current];
        &mut ws.tabs[ws.active]
    }
    /// Where typed text appears, in the coordinates of the window.
    pub fn cursor(&self) -> (i32, i32) {
        self.field_cursor().unwrap_or_else(|| {
            let (x, y) = self.cursor_cell();
            (x, self.window_y(y))
        })
    }

    /// The cell of the terminal cursor, in the coordinates of the rows.
    pub(crate) fn cursor_cell(&self) -> (i32, i32) {
        let ((r, c), _) = self.display_cursor();
        (
            self.pane_area().left + PAD + c as i32 * self.font.cell_width(),
            self.pane_area().top + r as i32 * self.font.line_height(),
        )
    }

    /// The caret of the field that takes the input instead of the terminal.
    pub(crate) fn field_cursor(&self) -> Option<(i32, i32)> {
        if self.font.menu.is_some() {
            let (x, y) = self.settings_origin();
            return Some((x + 110, y + UI_FONT_Y));
        }
        if let Some(edit) = &self.rename {
            if edit.picker.is_some() {
                let (x, y) = crate::emoji::Picker::origin(self.width, self.height);
                return Some((x + 33, y + 16));
            }
            let (x, y) = edit.origin(self.width, self.height);
            return Some(edit.input_origin(x, y));
        }
        self.search_cursor().or_else(|| {
            let f = self.tab().filter.as_ref()?;
            Some((
                self.left()
                    + 26
                    + (f.query()
                        .chars()
                        .map(|c| hayatty_vt::width::char_width(c) as i32)
                        .sum::<i32>()
                        * self.font.cell_width())
                    .min(self.width - self.left() - 190),
                TOP + 32,
            ))
        })
    }
    pub(crate) fn header_x(&self, slot: usize) -> i32 {
        self.left() + 4 + self.tab_width() * slot as i32
    }
    // タブを1つと「＋」を残せない幅では、メニューとキーから分割する。
    fn split_buttons_fit(&self) -> bool {
        self.width - self.left() >= MIN_TAB_WIDTH + TAB_MARGIN + 2 * SPLIT_BUTTON
    }
    pub(crate) fn split_buttons(&self) -> impl Iterator<Item = (panes::Axis, panes::Area)> {
        let end = self.width - 5;
        [panes::Axis::Right, panes::Axis::Down]
            .into_iter()
            .take(if self.split_buttons_fit() { 2 } else { 0 })
            .enumerate()
            .map(move |(i, axis)| {
                (
                    axis,
                    panes::Area {
                        left: end - (2 - i as i32) * SPLIT_BUTTON,
                        top: BAR + 4,
                        width: SPLIT_BUTTON,
                        height: 33,
                    },
                )
            })
    }
    fn tab_space(&self) -> i32 {
        let buttons = if self.split_buttons_fit() {
            2 * SPLIT_BUTTON
        } else {
            0
        };
        self.width - self.left() - TAB_MARGIN - buttons
    }
    pub fn tab_width(&self) -> i32 {
        // Keep the close buttons in place as applications update their titles.
        let width =
            (self.tab_space() / self.workspace().tabs.len().max(1) as i32).max(MIN_TAB_WIDTH);
        if self.auto_tab_width {
            width
        } else {
            width.min(190)
        }
    }
    pub fn capacity(&self) -> usize {
        (self.tab_space() / self.tab_width()).max(1) as usize
    }
    pub(crate) fn visible_tab_count(&self) -> usize {
        let ws = self.workspace();
        (ws.tabs.len() - ws.first).min(self.capacity())
    }
    pub fn new_space(&mut self, launch: Launch) {
        self.append_space();
        self.directory_emojis.reload();
        self.directory_emojis
            .apply(&mut self.spaces[self.current].emoji, &launch.dir);
        self.open(launch);
    }
    pub(crate) fn append_space(&mut self) {
        self.stop_divider();
        self.cancel_reorder();
        self.spaces.push(Workspace {
            id: self.next_id,
            custom_name: None,
            emoji: String::new(),
            next_tab: 1,
            splits: None,
            tabs: vec![],
            active: 0,
            first: 0,
        });
        self.next_id += 1;
        self.current = self.spaces.len() - 1;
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
            {
                // Path components ignore trailing separators and "." without allocating a copy.
                let mut requested = dir.iter();
                first.iter().all(|part| {
                    requested
                        .next()
                        .is_some_and(|p| part.eq_ignore_ascii_case(p))
                }) && requested.next().is_none()
            }
            #[cfg(target_os = "macos")]
            {
                first == dir
            }
        };
        std::iter::once(self.current)
            .chain(0..self.spaces.len())
            .find(matches)
    }
    pub fn reopen(&mut self, launch: Launch) {
        self.sync_output();
        if self.settings {
            self.open_settings();
        }
        self.reopen_with_config(launch, &preferences::snapshot());
    }
    fn reopen_with_config(&mut self, launch: Launch, config: &toml_edit::DocumentMut) {
        if read_from(config, Setting::SingleWindow)
            && read_from(config, Setting::MatchFolder)
            && let Some(i) = self.matching_space(&launch.dir)
        {
            self.current = i;
            self.open(launch);
        } else {
            self.new_space(launch);
        }
    }
    pub(crate) fn open(&mut self, launch: Launch) {
        self.append_tab(launch, false);
        self.select(self.current);
    }
    fn new_terminal(&self, cols: usize, rows: usize) -> Terminal {
        let mut term = Terminal::new(
            cols,
            rows,
            HistoryConfig::with_budget(self.scrollback.per_terminal),
        );
        // 遅延起動したタブには選択前に AppleScript でコマンドが届くこともある。
        term.set_visible(false);
        configure_colors(&mut term, self.terminal_theme(), self.appearance.cursor);
        term.set_reply_config(hayatty_vt::ReplyConfig {
            cursor_blink: self.blink.allowed(),
            advertise_osc52: self.clipboard_write,
            ..*term.reply_config()
        });
        self.grid_metrics().apply(&mut term);
        term
    }
    pub(crate) fn append_tab(&mut self, launch: Launch, deferred: bool) {
        self.cancel_reorder();
        let (cols, rows) = if deferred { (2, 1) } else { self.size() };
        let folder = folder_name(&launch.dir);
        let title = launch.name.clone();
        let dir = launch.dir.clone();
        let log = launch.is_log();
        let shell =
            (!deferred).then(|| Shell::open(launch, cols as u16, rows as u16, self.wake.clone()));
        let mut term = self.new_terminal(cols, rows);
        let ws = &mut self.spaces[self.current];
        // A script holding a closed tab's ID must never target its replacement.
        let id = ws.next_tab;
        ws.next_tab += 1;
        if let Some(s) = &mut ws.splits {
            s.add(ws.tabs[ws.active].id, id);
        }
        if log {
            // A pipe has no terminal driver to translate bare LF to CRLF.
            term.feed(b"\x1b[20h");
        }
        if !deferred {
            crate::compression::enable(&mut term, &self.wake);
        }
        ws.tabs.push(Tab {
            id,
            share: None,
            mouse_paused: false,
            image_click: None,
            custom_name: None,
            title,
            folder,
            dir,
            repository: RepositoryName::default(),
            generation: 0,
            selected: None,
            filter: None,
            shell,
            deferred,
            trim_after: None,
            title_refresh: None,
            term,
            status: None,
            unread: false,
            history: ViewRows::new(),
            history_anchor: None,
        });
        ws.active = ws.tabs.len() - 1;
    }
    pub(crate) fn start_restored_shell(&mut self, workspace: usize, index: usize) {
        if !self.spaces[workspace].tabs[index].deferred {
            return;
        }
        let layout = self.tab_layout(workspace, index);
        let (cols, rows) = layout.size;
        let mut term = self.new_terminal(cols, rows);
        layout.metrics.apply(&mut term);
        let tab = &mut self.spaces[workspace].tabs[index];
        let launch = tab.shell_launch();
        if tab.dir != launch.dir {
            tab.dir.clone_from(&launch.dir);
            tab.folder = folder_name(&tab.dir);
            tab.repository.directory_changed();
        }
        tab.term = term;
        crate::compression::enable(&mut tab.term, &self.wake);
        tab.shell = Some(Shell::open(
            launch,
            cols as u16,
            rows as u16,
            self.wake.clone(),
        ));
        tab.deferred = false;
    }
    pub fn add(&mut self) {
        self.open(self.tab().shell_launch());
    }
    pub fn select(&mut self, i: usize) {
        self.stop_divider();
        self.cancel_reorder();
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
        self.cancel_reorder();
        if i >= self.workspace().tabs.len() {
            return;
        }
        self.close_search();
        // 追加や並べ替えで添字が変わっても、切り替え前の端末に通知する。
        // 分割内の入れ替えは配置確定後に start_visible_panes が処理する。
        let (previous_space, previous_tab) = self.presentation.target();
        let ws = &mut self.spaces[self.current];
        if ws.id != previous_space {
            if let Some(old) = self.spaces.iter_mut().find(|w| w.id == previous_space) {
                old.set_visible(false);
            }
        } else if ws.splits.is_none()
            && ws.tabs[i].id != previous_tab
            && let Some(old) = ws.tabs.iter_mut().find(|t| t.id == previous_tab)
        {
            old.set_visible(false);
        }
        let ws = &self.spaces[self.current];
        self.presentation.focus(ws.id, ws.tabs[i].id);
        self.select_pane_tab(i);
        self.start_restored_shell(self.current, i);
        self.spaces[self.current].active = i;
        self.prune_pane_frames();
        if self.presentation.hidden {
            self.sync_tab_size(self.current, i);
        }
        if !self.split_view() {
            self.sync_visibility();
        }
        let ws = &mut self.spaces[self.current];
        if let Some(shell) = &ws.tabs[i].shell {
            shell.set_foreground(true);
        }
        self.input_wakes_left = 0;
        self.follow_until = None;
        if !self.presentation.held() {
            ws.tabs[i].term.cancel_sync_output();
        }
        self.grid_picker = None;
        self.mcp_panel = None;
        ws.tabs[i].unread = false;
        self.chrome_dirty |= ws.tabs[i].term.has_bell();
        ws.tabs[i].term.clear_bell();
        if self.focused && !self.presentation.hidden {
            self.chrome_dirty |= self.notices.acknowledge((ws.id, ws.tabs[i].id));
        }
        if !self.presentation.hidden {
            ws.tabs[i].restore_history();
            ws.tabs[i].refresh_filter();
            self.wake_filter();
        }
        self.sync_focus();
        self.selecting = false;
        self.wheel_remainder = 0.0;
        self.reveal_tab();
        self.pinned = None;
        self.refresh_pinned();
        self.selection = None;
        self.hover = Target::None;
        self.links = Default::default();
        self.marked.clear();
        self.menu = None;
        self.refresh_git(true);
    }
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.stop_divider();
            self.cancel_sidebar_drag();
            self.cancel_reorder();
            self.links = Default::default();
            self.end_selection_drag();
        }
        self.changes.set_window_focus(focused);
        self.read_visible_notification();
        self.sync_focus();
    }

    fn sync_visibility(&mut self) {
        if !self.presentation.hidden {
            if self.split_view() {
                self.start_visible_panes();
                return;
            }
            self.sync_tab_size(self.current, self.workspace().active);
        }
        self.spaces[self.current].set_visible(!self.presentation.hidden);
    }

    pub fn change_visibility(&mut self, visible: bool) {
        let hidden = !visible;
        if self.presentation.hidden == hidden {
            return;
        }
        if hidden {
            self.cancel_reorder();
        }
        self.presentation.hidden = hidden;
        self.follow_until = None;
        self.input_wakes_left = 0;
        self.changes.set_window_visible(visible);
        self.read_visible_notification();
        self.presentation.clear();
        if !self.spaces.is_empty() {
            self.sync_visibility();
            self.clear_pane_frames();
            self.tab_mut().term.cancel_sync_output();
            if hidden {
                self.tab_mut().term.set_clipboard_writes(false);
            }
            if visible {
                self.tab_mut().restore_history();
                self.tab_mut().refresh_filter();
                self.wake_filter();
                self.search_tick(true);
                self.refresh_pinned();
            } else {
                self.stop_mouse();
                self.selecting = false;
            }
        }
    }

    fn sync_focus(&mut self) {
        let next = self.focused.then(|| (self.workspace().id, self.tab().id));
        if self.focus_target == next {
            return;
        }
        let mouse = std::mem::take(&mut self.mouse);
        if let Some((workspace, tab)) = self.focus_target
            && let Some(previous) = self
                .spaces
                .iter_mut()
                .find(|w| w.id == workspace)
                .and_then(|w| w.tabs.iter_mut().find(|t| t.id == tab))
        {
            previous.term.set_clipboard_writes(false);
            mouse.finish(previous);
            if previous.term.modes().focus_events {
                previous.send(Input::Write(PtyBytes::copy(b"\x1b[O")));
            }
        }
        self.focus_target = next;
        if next.is_some() && self.tab().term.modes().focus_events {
            // 通常のキー入力と違い、履歴の読み取り位置や選択範囲を変えない。
            self.tab().send(Input::Write(PtyBytes::copy(b"\x1b[I")));
        }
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
        let ws = self.workspace();
        if ws.splits.is_none() {
            let n = ws.tabs.len();
            self.select_tab((ws.active + if reverse { n - 1 } else { 1 }) % n);
        } else {
            self.select_tab(ws.cycle_in_pane(reverse));
        }
    }
    pub fn cycle_space(&mut self, reverse: bool) {
        let n = self.spaces.len();
        self.select((self.current + if reverse { n - 1 } else { 1 }) % n);
    }
    pub fn close(&mut self, i: usize) -> Action {
        self.cancel_reorder();
        let ws = self.workspace();
        if ws
            .splits
            .as_ref()
            .and_then(|s| s.pane_tabs(ws.tabs[i].id))
            .is_some_and(|ids| ids.len() == 1)
        {
            return self.close_pane(ws.tabs[i].id);
        }
        let ws = &mut self.spaces[self.current];
        if ws.tabs.len() == 1 {
            return self.close_workspace(self.current);
        }
        self.chrome_dirty |= self.notices.retain(|n| n.source != (ws.id, ws.tabs[i].id));
        let fallback = ws
            .splits
            .as_ref()
            .and_then(|s| s.replacement(&ws.tabs, ws.active, i));
        let first_id = ws.tabs[0].id;
        ws.tabs.remove(i);
        if ws.active > i {
            ws.active -= 1;
        }
        let next = fallback
            .and_then(|id| ws.tabs.iter().position(|t| t.id == id))
            .unwrap_or_else(|| ws.active.min(ws.tabs.len() - 1));
        self.after_closing_tabs(first_id, next);
        Action::None
    }
    fn after_closing_tabs(&mut self, first_id: usize, next: usize) {
        let ws = &mut self.spaces[self.current];
        if ws.tabs[0].id != first_id {
            self.directory_emojis.apply(&mut ws.emoji, &ws.tabs[0].dir);
            self.chrome_dirty = true;
        }
        let split = ws.splits.is_some();
        let next = ws.prune_panes(next);
        if split && ws.splits.is_none() {
            ws.active = next;
            self.resize(self.width, self.height);
        }
        self.select_tab(next);
    }
    pub fn close_workspace(&self, i: usize) -> Action {
        self.request_close(i, CloseScope::All)
    }
    fn close_pane(&self, id: usize) -> Action {
        self.request_close(self.current, CloseScope::Pane(id))
    }
    // 一括操作の確認中は、同じ件数でも順序の変更やタブの入れ替わりを検出する。
    // ドラッグの開始・確定と終了確認のときだけ走査し、選択中の行や端末の出力は比較しない。
    fn workspace_layout(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut layout = DefaultHasher::new();
        self.next_id.hash(&mut layout);
        for ws in &self.spaces {
            (ws.id, ws.next_tab, ws.tabs.len()).hash(&mut layout);
            for tab in &ws.tabs {
                tab.id.hash(&mut layout);
            }
        }
        layout.finish()
    }
    fn request_close(&self, space: usize, scope: CloseScope) -> Action {
        let ws = &self.spaces[space];
        Action::ConfirmClose(CloseRequest {
            space,
            id: ws.id,
            count: ws.tabs.len(),
            layout: self.workspace_layout(),
            scope,
        })
    }
    pub fn question(&self, request: CloseRequest) -> String {
        let ws = &self.spaces[request.space];
        let (subject, count) = match request.scope {
            CloseScope::Pane(id) => {
                let tab = ws.tabs.iter().find(|tab| tab.id == id).unwrap();
                let name = tab.display_name();
                let count = ws.splits.as_ref().unwrap().pane_tabs(id).unwrap().len();
                let unit = if count == 1 { "tab" } else { "tabs" };
                return tr_format!(
                    "「{name}」を表示しているペインを閉じますか？\nこのペインのタブ {count} 個と実行中のプロセスを終了します。",
                    "Close the pane showing “{name}”?\nThis closes {count} {unit} and ends their running processes."
                );
            }
            CloseScope::All => {
                return tr_format!(
                    "「{}」を閉じますか？\nこのワークスペースのタブ {} 個と実行中のプロセスを終了します。",
                    "Close “{}”?\nThis closes all {} tabs in the workspace and ends their running processes.",
                    ws.display_name(self),
                    request.count
                );
            }
            CloseScope::WorkspacesBelow | CloseScope::OtherWorkspaces => {
                let below = matches!(request.scope, CloseScope::WorkspacesBelow);
                let start = if below { request.space + 1 } else { 0 };
                let (spaces, tabs) = self.spaces[start..]
                    .iter()
                    .filter(|ws| ws.id != request.id)
                    .fold((0usize, 0), |(spaces, tabs), ws| {
                        (spaces + 1, tabs + ws.tabs.len())
                    });
                let subject = match (below, spaces) {
                    (true, 1) => tr!("下のワークスペース", "workspace below"),
                    (true, _) => tr!("下のワークスペース", "workspaces below"),
                    (false, 1) => tr!("その他のワークスペース", "other workspace"),
                    (false, _) => tr!("その他のワークスペース", "other workspaces"),
                };
                let unit = if tabs == 1 { "tab" } else { "tabs" };
                return tr_format!(
                    "{subject} {spaces} 個を閉じますか？\n中のタブ {tabs} 個と実行中のプロセスも終了します。",
                    "Close {spaces} {subject}?\nThis closes {tabs} {unit} and ends all processes running in those workspaces."
                );
            }
            CloseScope::Right(i) => (tr!("右のタブ", "tabs to the right"), request.count - i - 1),
            CloseScope::Others(_) => (tr!("その他のタブ", "other tabs"), request.count - 1),
        };
        tr_format!(
            "{subject} {count} 個を閉じますか？\n対象のタブで実行中のプロセスも終了します。",
            "Close {count} {subject}?\nRunning processes in these tabs will also end."
        )
    }
    pub fn apply_close(&mut self, request: CloseRequest) -> bool {
        // 同じ件数でも順位が変わっていれば「右のタブ」などの対象が変わる。
        if request.layout != self.workspace_layout() {
            return false;
        }
        self.cancel_reorder();
        let ws = &mut self.spaces[request.space];
        let first_id = ws.tabs[0].id;
        let next = match request.scope {
            CloseScope::All => return self.remove_space(request.space),
            CloseScope::WorkspacesBelow | CloseScope::OtherWorkspaces => {
                let active = self.workspace().id;
                let fallback = if matches!(request.scope, CloseScope::WorkspacesBelow) {
                    self.spaces.truncate(request.space + 1);
                    request.space
                } else {
                    self.spaces.retain(|ws| ws.id == request.id);
                    0
                };
                self.after_removing_spaces(active, fallback);
                return false;
            }
            _ if self.current != request.space => return false,
            CloseScope::Pane(id) => {
                let Some(next) = ws.remove_pane_tabs(id) else {
                    return false;
                };
                next
            }
            CloseScope::Right(i) => {
                ws.tabs.truncate(i + 1);
                ws.active.min(i)
            }
            CloseScope::Others(i) => {
                let keep = ws.tabs[i].id;
                ws.tabs.retain(|tab| tab.id == keep);
                0
            }
        };
        self.chrome_dirty |= self.notices.retain_live(&self.spaces);
        self.after_closing_tabs(first_id, next);
        false
    }
    pub fn remove_space(&mut self, i: usize) -> bool {
        self.cancel_reorder();
        if self.spaces.len() == 1 {
            self.session.discard = true;
            return true;
        }
        let active = self.workspace().id;
        self.spaces.remove(i);
        self.after_removing_spaces(active, i.min(self.spaces.len() - 1));
        false
    }
    fn after_removing_spaces(&mut self, active: usize, fallback: usize) {
        self.chrome_dirty |= self.notices.retain_live(&self.spaces);
        // 表示中のタブを選び直すと選択範囲が消える。復元したシェルは最後の表示先だけで起動する。
        if let Some(i) = self.spaces.iter().position(|ws| ws.id == active) {
            self.current = i;
            self.reveal_workspace();
            self.hover = Target::None;
        } else {
            self.select(fallback);
        }
    }
    pub fn toggle(&mut self) {
        self.cancel_sidebar_drag();
        self.sidebar = !self.sidebar;
        self.resize(self.width, self.height);
    }
    pub fn handle_wake(&mut self) -> bool {
        let repaint = self.drain_output(Some(Duration::from_millis(2)));
        #[cfg(windows)]
        if let Some(result) = self
            .folder_registration
            .as_ref()
            .and_then(|slot| slot.get())
        {
            let visible = self.settings && self.page == Page::Windows;
            if visible && let Err(error) = result {
                self.message = Some(error.to_string());
            }
            self.folder_registration = None;
            return repaint || (visible && !self.presentation.hidden);
        }
        repaint
    }
    #[cfg(windows)]
    pub fn take_paste_confirmation(&mut self) -> Option<PendingPaste> {
        let pending = *self.paste_confirmation.take()?;
        pending.still_targeted(self).then_some(pending)
    }

    pub fn take_clipboard_write(&mut self) -> Option<String> {
        self.tab_mut().term.take_clipboard_write()
    }

    fn set_clipboard_write_allowed(&mut self, allowed: bool) {
        self.clipboard_write = allowed;
        for tab in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            tab.term.set_reply_config(hayatty_vt::ReplyConfig {
                advertise_osc52: allowed,
                ..*tab.term.reply_config()
            });
            // 許可するときは、出力を読む直前にフォーカスと表示状態も確かめる。
            if !allowed {
                tab.term.set_clipboard_writes(false);
            }
        }
    }
    #[cfg(any(windows, test, feature = "measure-ui"))]
    pub(crate) fn holding_frame(&self) -> bool {
        self.presentation.held()
    }
    pub fn sync_output(&mut self) {
        // 外部コマンドは非表示のタブも参照する。予約済みの UI 通知は消費しない。
        self.drain_output(None);
    }
    #[cfg(target_os = "macos")]
    pub fn prepare_first_frame(&mut self) -> bool {
        if !self.wake_pending.load(Ordering::Acquire) {
            return false;
        }
        // 予約済みの通知で後続の出力と同期出力のタイマーを処理する。
        self.sync_output();
        (0..self.tab().term.rows()).any(|row| self.display_row(row).1 != 0)
    }
    fn background_budget(
        &mut self,
        slice: Option<Duration>,
        received: bool,
        answered: bool,
    ) -> OutputBudget {
        let mut budget = OutputBudget::new(slice);
        // キーのエコーは、前面を読み終えた直後に届くことがある。
        // 次の巡回までの背面処理を短くし、前面に届いた回も背面を 1 件は進める。
        if slice.is_some() && self.input_wakes_left != 0 {
            self.input_wakes_left -= 1;
            budget.events_left = if received {
                1
            } else {
                OutputBudget::INPUT_EVENTS
            };
            budget.bytes_left = 8 * 1024;
        }
        if answered {
            self.input_wakes_left = 0;
        }
        budget
    }
    fn drain_output(&mut self, slice: Option<Duration>) -> bool {
        if slice.is_some() {
            // キューを読む前に解除し、処理中に届いた出力にも次の通知を保証する。
            self.wake_pending.swap(false, Ordering::Acquire);
        }
        let ws = &self.spaces[self.current];
        self.presentation.focus(ws.id, ws.tab().id);
        let expired = self.presentation.any_held() && self.expire_frame(Instant::now());
        let filter_rows = self.filtering().then(|| self.filter_rows());
        let muted = self.terminal_theme().muted;
        let window = self.resizing().then(|| self.window_layout());
        // 共有中の背面タブは、許可済みの操作が届いたときだけこの配置を反映する。
        let pending = |tab: &Tab, splits: Option<&panes::Splits>| {
            window
                .as_ref()
                .filter(|_| tab.share.is_some())
                .map(|layout| layout.for_tab(splits, tab.id))
        };
        let ws = &mut self.spaces[self.current];
        let tab = &mut ws.tabs[ws.active];
        let previous = tab.term.mouse_mode();
        tab.term.set_clipboard_writes(
            self.clipboard_write
                && self.focused
                && !self.presentation.hidden
                && tab.shell.as_ref().is_some_and(|shell| !shell.is_log()),
        );
        let mut budget = OutputBudget::new(slice);
        let foreground = if !self.presentation.hidden
            && (filter_rows.is_some() || !tab.history.rows.is_empty())
        {
            tab.update_reading(
                &mut self.presentation,
                &mut budget,
                filter_rows,
                muted,
                &self.shortcuts,
            )
        } else {
            let layout = pending(tab, ws.splits.as_deref());
            tab.update(
                Some(&mut self.presentation),
                OutputBudget::EVENTS,
                &mut budget,
                layout.as_ref(),
                muted,
                &self.shortcuts,
            )
        };
        // Mixed history/live output can lose individual dirty flags
        // on the next drain. Keep this request until the next paint.
        self.reading_dirty |= foreground.repaint && !tab.history.rows.is_empty();
        // 背面の未読表示、タイトルや進捗だけの更新、同期出力の保留と、入力より前に届いていた出力は、
        // 入力への応答とみなさない。前面のタブに見える変化が届くまで、入力直後の枠を残す。
        let answered = slice.is_some()
            && foreground.fresh
            && foreground.repaint
            && !self.presentation.held()
            && !self.presentation.hidden
            && tab.shell.is_some();
        self.input_response = answered && self.input_wakes_left != 0;
        // A cursor change can precede the text, and a hold can hide the rest of a
        // response. Never extend the window on subsequent reads, or boost a full
        // queue of streaming output.
        if foreground.full_batch || tab.shell.is_none() {
            self.follow_until = None;
        } else if self.input_response {
            self.follow_until = Some(Instant::now() + Duration::from_millis(34));
        }
        self.input_follow_up = answered
            && !self.input_response
            && self.follow_until.is_some_and(|end| Instant::now() < end);
        if foreground.received && foreground.repaint {
            // 表示に影響する出力だけを活動とみなし、カーソルを点灯から数え直す。
            self.blink.touch();
        }
        match &tab.shell {
            None => self.mouse = mouse::MouseState::default(),
            Some(shell) if previous != tab.term.mouse_mode() => {
                shell.discard_motion();
                self.mouse.modes_changed();
            }
            Some(_) => {}
        }
        let away = !self.focused || self.presentation.hidden;
        let notice = foreground.received && self.notices.collect(ws.id, tab, !away, away);
        let sender = self
            .notices
            .latest()
            .is_some_and(|n| n.source == (ws.id, tab.id));
        let title = foreground.title_changed && tab.title_repaint(!self.presentation.hidden, true);
        let status = foreground.progress_changed || foreground.share_changed;
        let header = foreground.bell_changed || status || title || notice;
        self.chrome_dirty |= self.sidebar && foreground.program_changed;
        self.chrome_dirty |= foreground.bell_changed || notice || foreground.directory_changed;
        // 通知を出したタブの名前は、ステータスバーにも出る。
        self.status_dirty |= sender && title;
        if title || status {
            self.chrome_dirty |= !self.headers.mark(ws.active.saturating_sub(ws.first));
        }
        let mut repaint = expired || foreground.repaint || header;
        let mut more = foreground.more;
        let mut history_changed = foreground.history_changed;
        let mut images_grew = foreground.images_grew;
        if foreground.directory_changed && ws.active == 0 {
            self.directory_emojis.apply(&mut ws.emoji, &tab.dir);
        }
        #[cfg(windows)]
        if let Some(review) = foreground.paste {
            let pending = PendingPaste {
                workspace: ws.id,
                tab: tab.id,
                action: PasteAction::Approve(review.reply),
            };
            if review.confirm {
                self.paste_confirmation = Some(Box::new(pending));
            } else if pending.accept(self) {
                repaint |= self.terminal_sent();
            }
        }
        let count = self.spaces.iter().map(|ws| ws.tabs.len()).sum::<usize>();
        let active = self.spaces[..self.current]
            .iter()
            .map(|ws| ws.tabs.len())
            .sum::<usize>()
            + self.workspace().active;
        let limit = if slice.is_some() {
            (OutputBudget::EVENTS / (count - 1).max(1)).max(1)
        } else {
            OutputBudget::EVENTS
        };
        // 背面全体の枠を使い切ったら、次の通知で未処理のタブから再開する。
        // 前回からタブが減っている場合も、現在の順序で一巡する。
        let start = self.background_cursor % count;
        let ws = self.workspace();
        let base = active - ws.active;
        let visible_tabs = base + ws.first..base + (ws.first + self.capacity()).min(ws.tabs.len());
        let visible_space = ws.id;
        let show_panes = !self.presentation.hidden && !self.filtering();
        let mut budget = self.background_budget(slice, foreground.received, answered);
        let mut numbers = repaint::Headers::default();
        'scan: for range in [start..count, 0..start] {
            for (index, (space, t, emoji, splits)) in self
                .spaces
                .iter_mut()
                .flat_map(Workspace::output_tabs)
                .enumerate()
                .take(range.end)
                .skip(range.start)
            {
                if index == active {
                    continue;
                }
                if budget.exhausted() {
                    self.background_cursor = index;
                    more = true;
                    break 'scan;
                }
                t.term.set_clipboard_writes(false);
                let shown = space == visible_space
                    && show_panes
                    && splits.is_some_and(|s| s.selected(t.id));
                let layout = pending(t, splits);
                let mut background = t.update(
                    shown.then_some(&mut self.presentation),
                    limit,
                    &mut budget,
                    layout.as_ref(),
                    muted,
                    &self.shortcuts,
                );
                if shown {
                    t.unread = false;
                    if background.received {
                        t.restore_history();
                    }
                    repaint |= background.repaint;
                    background.repaint = background.directory_changed;
                }
                if background.directory_changed
                    && let Some(emoji) = emoji
                {
                    self.directory_emojis.apply(emoji, &t.dir);
                }
                let notice = background.received && self.notices.collect(space, t, false, away);
                let visible = visible_tabs.contains(&index);
                let sender = background.title_changed
                    && self
                        .notices
                        .latest()
                        .is_some_and(|n| n.source == (space, t.id));
                let title = background.title_changed
                    && t.title_repaint(!self.presentation.hidden && (visible || sender), false);
                let changed = background.repaint
                    || background.bell_changed
                    || notice
                    || (self.sidebar && background.program_changed);
                self.chrome_dirty |= changed;
                let named = title && sender;
                self.status_dirty |= named;
                // 数値だけなら、見出しの列でまとめて描く。隠れている間は起床も予約しない。
                let waits = visible
                    && background.number_only
                    && !self.presentation.hidden
                    && numbers.mark(index - visible_tabs.start);
                let header = visible
                    && (title
                        || background.share_changed
                        || (background.progress_changed && !waits));
                if header {
                    self.chrome_dirty |= !self.headers.mark(index - visible_tabs.start);
                }
                // MCP の画面には、ほかのワークスペースの共有も並ぶ。
                let listed = background.share_changed && self.mcp_panel.is_some();
                repaint |= changed || named || header || listed;
                history_changed |= background.history_changed;
                images_grew |= background.images_grew;
                more |= background.more;
            }
        }
        let typing = self.input_response || self.input_follow_up || self.input_wakes_left != 0;
        let numbers = self.numbers.advance(numbers, typing, Instant::now());
        repaint |= !numbers.is_empty();
        self.headers.add(numbers);
        if history_changed {
            repaint |= self.enforce_scrollback();
        }
        if images_grew {
            let tabs = self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs);
            // 前面のタブに届いた画像は、出力の処理で描き直しを頼んである。
            repaint |=
                crate::images::limit_total(&mut tabs.map(|tab| &mut tab.term).collect::<Vec<_>>());
        }
        if self.images.get_mut().collect() {
            // 端末の行は変わらないので、画像のある行だけを選ばずに全体を描き直す。
            self.chrome_dirty = true;
            repaint = true;
        }
        if foreground.received || history_changed {
            repaint |= self.clear_expired_drag();
        }
        let git_changed = self.refresh_git(foreground.prompt);
        if self.changes.take_name_change() {
            self.chrome_dirty = true;
            repaint = true;
        }
        self.title_dirty |= git_changed;
        self.status_dirty |= git_changed;
        self.chrome_dirty |= !cfg!(windows) && foreground.prompt && !self.split_view();
        repaint |= git_changed;
        if self.presentation.held() && self.selection.is_some() {
            repaint |= self.release_frame();
        }
        if foreground.repaint || slice.is_none() {
            self.refresh_pinned();
            self.refresh_link();
        }
        if self.searching() {
            repaint |= self.search_tick(foreground.received);
        }
        if self.filter_work() {
            let rows = self.filter_rows();
            let tab = self.tab_mut();
            let filter = tab.filter.as_mut().unwrap();
            let before = filter.visible_key(rows);
            filter.step(&mut tab.term);
            repaint |= before != filter.visible_key(rows);
            more |= filter.scanning();
        }
        if more {
            (self.wake)();
        }
        #[cfg(feature = "measure-ui")]
        if crate::measure::pipeline::active() {
            crate::measure::pipeline::drained(foreground.received, history_changed);
            if crate::measure::pipeline::is("hidden") {
                return false;
            }
        }
        repaint && !self.presentation.hidden
    }
    /// Return whether input changed the local display before the PTY echoes it.
    pub fn write(&mut self, data: impl AsRef<[u8]>) -> bool {
        if let Some(picker) = &mut self.grid_picker {
            picker.input(data.as_ref());
            return true;
        }
        if self.mcp_panel.is_some() {
            return false;
        }
        if let Some(menu) = &mut self.font.menu {
            self.hover = Target::None;
            if let Ok(s) = std::str::from_utf8(data.as_ref()) {
                menu.input(s);
            }
            return true;
        }
        if let Some(editor) = &mut self.rename {
            if let Ok(s) = std::str::from_utf8(data.as_ref()) {
                editor.input(s);
            }
            return true;
        }
        if let Some(editor) = &mut self.editor {
            if let Ok(text) = std::str::from_utf8(data.as_ref()) {
                editor.input(text);
            }
            return true;
        }
        if self.settings || self.menu.is_some() {
            return false;
        }
        if self.searching() {
            if let Ok(text) = std::str::from_utf8(data.as_ref()) {
                self.search_input(text);
            }
            return true;
        }
        let tab = self.tab_mut();
        if let Some(f) = &mut tab.filter {
            let bytes = data.as_ref();
            if bytes == b"\x08" || bytes == b"\x7f" {
                f.backspace(tab.term.cols());
            } else if !bytes.starts_with(&[27])
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                f.extend_query(text, tab.term.cols());
            }
            self.wake_filter();
            return true;
        }
        if let Some(log) = tab.shell.as_ref().filter(|shell| shell.is_log()) {
            if data.as_ref() == b"\x03" {
                log.cancel_log();
            }
            return false;
        }
        self.write_terminal(PtyBytes::copy(data.as_ref()))
    }
    fn write_terminal(&mut self, bytes: PtyBytes) -> bool {
        self.tab().send(Input::Write(bytes));
        self.terminal_sent()
    }
    fn terminal_sent(&mut self) -> bool {
        let acknowledged =
            self.focused && !self.presentation.hidden && self.tab_mut().term.acknowledge_programs();
        self.chrome_dirty |= acknowledged;
        let tab = self.tab_mut();
        let block = tab.selected.take().is_some();
        let moved = tab.latest();
        if tab.shell.is_some() {
            self.input_wakes_left = OutputBudget::INPUT_WAKES;
            self.blink.touch();
            self.follow_until = None;
        }
        let selection = self.selection.take().is_some();
        if moved {
            self.refresh_pinned();
        }
        acknowledged || moved || block || selection
    }
    fn terminal_input_active(&self) -> bool {
        !self.filtering()
            && !self.searching()
            && !self.settings
            && self.editor.is_none()
            && self.font.menu.is_none()
            && self.rename.is_none()
            && self.menu.is_none()
            && self.grid_picker.is_none()
            && self.mcp_panel.is_none()
    }
    /// 画像しかないクリップボードを貼り付けるときに呼ぶ。端末は画像を渡せないので、貼り付けの操作が
    /// あったことだけを伝える。画像を扱うアプリは自分で読みに行く。伝えたら true。
    pub(crate) fn paste_image(&mut self) -> bool {
        let tab = self.tab();
        if !self.terminal_input_active()
            || !tab.term.modes().bracketed_paste
            || tab.shell.as_ref().is_some_and(Shell::is_log)
        {
            return false;
        }
        // 中身のない貼り付けで伝える。Windows の Claude Code はこれに反応しない。
        #[cfg(target_os = "macos")]
        self.write_terminal(PtyBytes::copy(b"\x1b[200~\x1b[201~"));
        #[cfg(windows)]
        {
            let key = |alt| {
                let mods = KeyModifiers {
                    alt,
                    ctrl: !alt,
                    ..Default::default()
                };
                self.encode_key(TerminalKey::Character('v'), mods)
            };
            let keys = Box::new([key(true), key(false)]);
            tab.send(Input::PasteImage(keys));
            self.terminal_sent();
        }
        true
    }
    pub fn paste(&mut self, text: &str) -> PasteResult {
        if self.mcp_panel.is_some() {
            return PasteResult::Done;
        }
        if self.font.menu.is_some() || self.grid_picker.is_some() {
            self.write(text);
            return PasteResult::Done;
        }
        if let Some(editor) = &mut self.rename {
            editor.input(text);
            return PasteResult::Done;
        }
        if let Some(editor) = &mut self.editor {
            if crate::theme::parse_rgb(text).is_some() {
                editor.input(text);
            }
            return PasteResult::Done;
        }
        if self.settings || self.menu.is_some() {
            return PasteResult::Done;
        }
        if self.searching() {
            self.search_input(text.trim_start_matches(char::is_control));
            return PasteResult::Done;
        }
        let tab = self.tab_mut();
        if let Some(filter) = &mut tab.filter {
            filter.extend_query(text, tab.term.cols());
            self.wake_filter();
            return PasteResult::Done;
        }
        if tab.shell.as_ref().is_some_and(Shell::is_log) {
            return PasteResult::Done;
        }
        let bracketed = tab.term.modes().bracketed_paste;
        let mut bytes = Vec::with_capacity(text.len() + if bracketed { 12 } else { 0 });
        if bracketed {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        let start = bytes.len();
        // C0・DEL・C1 は貼り付けの中でも制御として解釈され得る。
        // UTF-8 の継続バイトを誤って消さないよう文字単位で扱う。
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' | '\n' => {
                    if ch == '\r' {
                        chars.next_if_eq(&'\n');
                    }
                    bytes.push(b'\r');
                }
                '\t' => bytes.push(b'\t'),
                _ if ch.is_control() => {}
                _ => bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        if !bracketed && let Some(first) = bytes.iter().position(|&b| b == b'\r') {
            if first + 1 != bytes.len() {
                return PasteResult::Confirm(PendingPaste {
                    workspace: self.workspace().id,
                    tab: self.tab().id,
                    action: PasteAction::Write(bytes),
                });
            }
            bytes.pop();
        }
        if bytes.len() == start {
            return PasteResult::Done;
        }
        if bracketed {
            bytes.extend_from_slice(b"\x1b[201~");
            #[cfg(windows)]
            if bytes.contains(&b'\r') && tab.shell.as_ref().is_some_and(Shell::is_conpty) {
                // 確認を取り消したら選択と履歴位置も保つ。送信直前にだけ最新行へ戻す。
                tab.send(Input::Paste(bytes.into_boxed_slice()));
                return PasteResult::Done;
            }
        }
        self.write_terminal(PtyBytes::Owned(bytes));
        PasteResult::Done
    }
    /// 画面のどこかが変わったら true を返す。
    pub fn wheel(&mut self, sidebar: bool, lines: f64) -> bool {
        if !lines.is_finite() || lines == 0.0 {
            return false;
        }
        if self.wheel_sidebar != sidebar || self.wheel_remainder.signum() != lines.signum() {
            self.wheel_remainder = 0.0;
        }
        self.wheel_sidebar = sidebar;
        let total = self.wheel_remainder + lines;
        self.wheel_remainder = total.fract();
        let step = total.trunc() as i32;
        step != 0 && self.scroll(sidebar, step)
    }
    /// 画面のどこかが変わったら true を返す。動く先が無くても、端末の選択とリンクの強調、
    /// 出力の保留は解く。
    pub fn scroll(&mut self, sidebar: bool, lines: i32) -> bool {
        let mut changed = self.hovered_link().is_some();
        self.links = Default::default();
        let up = -(lines as isize);
        if self.settings && self.page == Page::Keys {
            self.hover = Target::None;
            #[cfg(windows)]
            {
                self.settings_focus = None;
            }
            return self.shortcuts.scroll(up);
        }
        if let Some(panel) = &mut self.mcp_panel {
            return panel.scroll(lines);
        }
        if let Some(edit) = &mut self.rename {
            let moved = edit.picker.as_mut().is_some_and(|p| p.scroll(lines));
            if moved {
                self.hover = Target::None;
            }
            return moved;
        }
        if let Some(menu) = &mut self.font.menu {
            let first = menu
                .first
                .saturating_add_signed(up)
                .min(menu.results.len().saturating_sub(FONT_ROWS));
            if first == menu.first {
                return false;
            }
            menu.first = first;
            menu.active = menu.active.clamp(first, first + FONT_ROWS - 1);
            self.hover = Target::None;
            return true;
        }
        if self.settings || self.menu.is_some() {
            return false;
        }
        if sidebar && self.sidebar {
            let first = self
                .first
                .saturating_add_signed(up)
                .min(self.spaces.len().saturating_sub(self.visible()));
            return std::mem::replace(&mut self.first, first) != first || changed;
        }
        self.stop_mouse();
        let drag = self.drag_pointer();
        if drag.is_none() {
            changed |= self.selection.take().is_some();
        }
        let visible = self.filter_rows();
        let tab = self.tab_mut();
        if let Some(f) = &mut tab.filter {
            let before = f.visible_key(visible);
            f.scroll_by(lines, visible);
            if f.scanning() {
                f.step(&mut tab.term);
            }
            changed |= before != f.visible_key(visible);
            self.wake_filter();
            return changed;
        }
        changed |= self.release_frame();
        let top = self.tab().history_anchor;
        self.tab_mut().scroll(lines);
        changed |= top != self.tab().history_anchor;
        if let Some((x, y)) = drag {
            changed |= self.move_drag(x, y);
        }
        self.refresh_pinned();
        changed
    }

    // 先頭行がコマンド出力の途中なら、そのコマンドだけをタイトルバーに固定する。
    // 履歴を読むのは対象が変わったときだけ。引数や出力本文は保持しない。
    fn refresh_pinned(&mut self) {
        if self.presentation.held() || self.presentation.hidden {
            return;
        }
        let tab = self.tab();
        let top = tab.pos((0, 0));
        let Some(block) = self
            .block_at(0)
            .filter(|b| b.prompt < top && b.output <= top)
        else {
            self.pinned = None;
            return;
        };
        let output = block.output.max(tab.term.history().first_pos());
        if self
            .pinned
            .as_ref()
            .is_some_and(|p| (p.prompt, p.output, p.end) == (block.prompt, output, block.end))
        {
            return;
        }
        let (prompt, start) = (block.prompt, block.input);
        // 画面を消したコマンドは、打った文字が画面に残っていない。
        let cleared = block.command.clone().filter(|_| start == block.output);
        let finished = block.end;
        let end = block.output.min(TextPos {
            line: start.line,
            cell: start.cell.saturating_add(48),
        });
        if let Some(stop) = finished
            && !self.tab_mut().output_fills_page(output, stop)
        {
            self.pinned = Some(PinnedOutput {
                prompt,
                output,
                end: finished,
                name: None,
            });
            return;
        }
        // 出力の先頭が履歴から消えただけなら、名前は読み直さない。
        let known = self.pinned.take();
        let known = known.filter(|p| (p.prompt, p.end) == (prompt, finished));
        let name = known.and_then(|p| p.name).unwrap_or_else(|| {
            let text = match &cleared {
                Some(command) => command.to_string(),
                None => self.tab_mut().term.extract_text(start, end),
            };
            text.split_whitespace()
                .next()
                .filter(|s| !s.contains('='))
                .unwrap_or(tr!("表示中の出力", "Visible output"))
                .chars()
                .take(48)
                .collect()
        });
        self.pinned = Some(PinnedOutput {
            prompt,
            output,
            end: finished,
            name: Some(name),
        });
    }
    pub fn pinned_name(&self) -> Option<&str> {
        let name = self.pinned.as_ref()?.name.as_deref()?;
        (!self.settings && self.rename.is_none() && !self.filtering()).then_some(name)
    }
    pub fn pinned_actions(&self) -> impl Iterator<Item = (i32, i32, &'static str, Target)> {
        let em = self.font.size;
        let mut right = self.width - CONTROLS - 12;
        let content = self.title_content_x();
        // 3 ボタンの余白と間隔で 70 px。狭い画面では差分の件数より出力の操作を優先する。
        if right - content >= 4 * em + 70 + 144
            && self
                .changes
                .value
                .as_ref()
                .is_some_and(|r| r.changes.is_some())
        {
            right -= 144;
        }
        let available = right - content;
        let visible = self.pinned_name().is_some();
        // コマンド名が「…」だけにならないように、名前に全角 4 文字分を残す。
        let full = available >= 10 * em + 70 + 24 + 4 * em;
        let copy = if full {
            tr!("出力をコピー", "Copy output")
        } else {
            tr!("出力", "Output")
        };
        [
            ("⋮", Target::PinnedMenu),
            (copy, Target::PinnedOutput),
            (
                if full {
                    tr!("フィルタ", "Filter")
                } else {
                    tr!("絞込", "Find")
                },
                Target::PinnedFilter,
            ),
        ]
        .into_iter()
        .filter_map(move |(text, action)| {
            let width = if action == Target::PinnedMenu {
                30
            } else {
                action_width(text, em) + 16
            };
            right -= width;
            let x = right;
            right -= 4;
            (visible && x >= content).then_some((x, width, text, action))
        })
    }
    // Text and hit testing share the same button bounds, from right to left.
    pub fn status_actions(&self) -> impl Iterator<Item = (i32, &'static str, Target)> {
        let em = self.font.size;
        let mouse = self.mouse_status().map(|label| (label, Target::Mouse));
        let latest = (!self.filtering() && !self.tab().history.rows.is_empty())
            .then_some((tr!("最新へ", "Latest"), Target::Latest));
        let compact = self.width - self.left()
            < 18 * em
                + 64
                + if self.changes.value.is_some() { 210 } else { 0 }
                + if latest.is_some() { 3 * em + 18 } else { 0 }
                + if mouse.is_some() { 6 * em + 18 } else { 0 }
                // The full English labels take a little more than 18 em.
                + self.exit_beside_actions().map_or(0, |label| {
                    exit_width(action_width(&label, em)) + 3 * em / 2
                });
        let buttons: &[_] = if self.filtering() {
            &[(
                label!("結果をコピー", "Copy results"),
                Target::Copy(Part::Output),
            )]
        } else if self.block().is_none() {
            &[]
        } else if compact {
            &[
                (label!("絞込", "Find"), Target::Filter),
                (label!("出力", "Output"), Target::Copy(Part::Output)),
                (label!("コマンド", "Command"), Target::Copy(Part::Command)),
            ]
        } else {
            &[
                (label!("フィルタ", "Filter"), Target::Filter),
                (
                    label!("出力をコピー", "Copy output"),
                    Target::Copy(Part::Output),
                ),
                (
                    label!("コマンドをコピー", "Copy command"),
                    Target::Copy(Part::Command),
                ),
            ]
        };
        let mut x = self.width - 6;
        latest
            .into_iter()
            .chain(mouse)
            .chain(buttons.iter().map(|(label, action)| (label.get(), *action)))
            .map(move |(text, target)| {
                x -= action_width(text, em) + 18;
                (x, text, target)
            })
            .take_while(|(start, _, _)| *start >= self.left())
    }
    pub fn hit(&self, x: i32, y: i32) -> Target {
        if let Some(picker) = &self.grid_picker {
            return picker.hit(self, x, y);
        }
        if let Some(panel) = &self.mcp_panel {
            return panel.hit(self, x, y);
        }
        if let Some(edit) = &self.rename {
            return edit
                .picker
                .as_ref()
                .and_then(|p| p.hit(self.width, self.height, x, y))
                .map_or(Target::None, Target::Emoji);
        }
        // 縦に狭いウィンドウでは設定の見出しがタイトルバーの一部を覆う。
        let in_settings = self.settings && {
            let (sx, sy) = self.settings_origin();
            (sx..sx + 502).contains(&x) && (sy..sy + self.settings_height()).contains(&y)
        };
        if y < BAR && !in_settings {
            #[cfg(windows)]
            if x >= self.width - CONTROLS {
                return match (self.width - 1 - x) / 46 {
                    0 => Target::Quit,
                    1 => Target::Maximize,
                    _ => Target::Minimize,
                };
            }
            if self.menu.is_none()
                && (ABOUT_X..ABOUT_X + ABOUT_SIZE).contains(&x)
                && (ABOUT_Y..ABOUT_Y + ABOUT_SIZE).contains(&y)
            {
                return Target::About;
            }
        }
        if self.settings {
            let (sx, sy) = self.settings_origin();
            let dx = x - sx;
            if let Some(editor) = &self.editor {
                return editor.hit(dx, y - sy).map_or(Target::None, Target::Palette);
            }
            if (sy + 49..sy + 89).contains(&y) && (21..481).contains(&dx) {
                let index = ((dx - 21) / PAGE_WIDTH) as usize;
                return Target::Page(PAGES[index.min(PAGES.len() - 1)].0);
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
            if self.page == Page::Keys
                && let Some(button) = self.shortcuts.hit(dx, y - sy)
            {
                return Target::Shortcut(button);
            }
            if self.page == Page::Mcp && (340..480).contains(&dx) {
                for (button, top, _) in MCP_CONFIG {
                    if (top..top + 36).contains(&(y - sy)) {
                        return Target::McpButton(button);
                    }
                }
            }
            if self.page == Page::Fonts {
                #[cfg(target_os = "macos")]
                if FONT_SOURCE_ROW.contains(&(y - sy)) {
                    if PREFER_BUNDLED_X.contains(&dx) {
                        return Target::PreferBundled;
                    }
                    // インストールする書体を使わない間は、配布先も要らない。
                    if self.font.prefer_bundled {
                        return Target::None;
                    }
                    return FONT_LINKS
                        .iter()
                        .find(|link| (link.left..link.left + link.width).contains(&dx))
                        .map_or(Target::None, Target::FontLink);
                }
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
            if self.page == Page::Appearance && (CURSOR_Y..CURSOR_Y + 36).contains(&(y - sy)) {
                return CURSOR_BUTTONS
                    .iter()
                    .find(|(_, left, width)| (*left..left + width).contains(&dx))
                    .map_or(Target::None, |button| button.0);
            }
            if self.page == Page::Appearance
                && (WORKSPACE_NAME_Y..WORKSPACE_NAME_Y + crate::language::HEIGHT)
                    .contains(&(y - sy))
            {
                return WORKSPACE_NAME_BUTTONS
                    .iter()
                    .find(|(left, width, ..)| (*left..left + width).contains(&dx))
                    .map_or(Target::None, |button| Target::WorkspaceName(button.2));
            }
            if self.page == Page::General {
                use crate::language::{BUTTONS, HEIGHT, TOP};
                if (TOP..TOP + HEIGHT).contains(&(y - sy)) {
                    for (left, width, choice, _) in BUTTONS {
                        if (left..left + width).contains(&dx) {
                            return Target::Language(choice);
                        }
                    }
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
            return if (x >= sx + 450 && y < sy + 53) || !in_settings {
                Target::Settings
            } else {
                Target::None
            };
        }
        if let Some(menu) = &self.menu {
            return menu.hit(self, x, y);
        }
        if y < BAR {
            if (5..BAR - 5).contains(&y)
                && let Some((_, _, _, action)) = self
                    .pinned_actions()
                    .find(|(left, width, _, _)| (*left..*left + *width).contains(&x))
            {
                return action;
            }
            if (TOGGLE_X..TOGGLE_X + 36).contains(&x) {
                return Target::Toggle;
            }
            if (TOGGLE_X + 40..TOGGLE_X + 118).contains(&x) {
                return Target::Settings;
            }
            #[cfg(windows)]
            if let Some(button) = self.menu_buttons().find(|b| b.x <= x && x < b.x + b.width) {
                return Target::MainMenu(button.menu);
            }
            return Target::Caption;
        }
        if self.on_sidebar_edge(x, y) {
            return Target::SidebarResize;
        }
        if x >= self.left() {
            if y < BAR + 42 && self.searching() {
                return self.search_target(x);
            }
            if y >= BAR + 42 {
                let right = self.width - x;
                if y >= self.height - BOTTOM {
                    if self
                        .notices
                        .button
                        .get()
                        .is_some_and(|(_, start, end)| (start..end).contains(&x))
                    {
                        return Target::Notification;
                    }
                    if self
                        .grid_button
                        .get()
                        .is_some_and(|(start, end)| (start..end).contains(&x))
                    {
                        return Target::GridSize;
                    }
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
                if let Some(control) = self.pane_control(x, y) {
                    return control;
                }
                if self.split_view() && !self.pane_area().contains(x, y) {
                    return if self.whole_area().contains(x, y) {
                        Target::Screen
                    } else {
                        Target::None
                    };
                }
                if y >= self.grid_bottom() {
                    return Target::None;
                }
                let area = self.pane_area();
                if y >= area.top
                    && (x >= area.left + area.width - PAD || x < area.left + PAD)
                    && let row = ((y - area.top) / self.font.line_height()) as usize
                    && area.command_margin(self.split_view(), row).contains(&x)
                    && self.block_at(row).is_some()
                {
                    return Target::More(row);
                }
                return Target::Screen;
            }
            if let Some((axis, _)) = self.split_buttons().find(|(_, area)| area.contains(x, y)) {
                return Target::Split(axis);
            }
            let offset = x - self.left() - 4;
            if offset < 0 {
                return Target::None;
            }
            let n = offset / self.tab_width();
            let ws = self.workspace();
            let count = self.visible_tab_count();
            if (n as usize) < count {
                let i = ws.first + n as usize;
                return if offset % self.tab_width() >= self.tab_width() - 32 {
                    Target::Close(i)
                } else if offset % self.tab_width() < 36 && ws.tabs[i].share.is_some() {
                    Target::Mcp(i)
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
                if x > self.left() - 40 {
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
            ((y - self.pane_area().top) / self.font.line_height()).clamp(0, rows as i32 - 1)
                as usize,
            ((x - self.pane_area().left - PAD + self.font.cell_width() / 2)
                / self.font.cell_width())
            .clamp(0, cols as i32) as usize,
        )
    }
    #[cfg(test)]
    pub fn click(&mut self, x: i32, y: i32) -> Action {
        self.click_count(x, y, 1)
    }
    #[cfg(test)]
    pub fn click_count(&mut self, x: i32, y: i32, clicks: usize) -> Action {
        self.local_click(x, y, clicks, MouseModifiers::default())
    }
    pub fn local_click(&mut self, x: i32, y: i32, clicks: usize, mods: MouseModifiers) -> Action {
        #[cfg(windows)]
        {
            self.settings_focus = None;
        }
        self.cancel_reorder();
        self.selecting = false;
        self.focus_pane_on_click(x, y);
        if self.split_view()
            && !self.marked.is_empty()
            && self.whole_area().contains(x, y)
            && !self.pane_area().contains(x, y)
        {
            return Action::None;
        }
        if self.rename.is_some() {
            self.rename_click(x, y);
            return Action::None;
        }
        let target = self.hit(x, y);
        if self.grid_picker.is_some() && target == Target::None {
            self.escape();
            return Action::None;
        }
        if let Some(editor) = &mut self.editor {
            editor.drag = None;
        }
        if self.menu.is_some() {
            return self.finish_menu(target);
        }
        match target {
            // Keep the IME's input target before closing search or selecting a command.
            Target::More(_) | Target::PinnedMenu if !self.marked.is_empty() => return Action::None,
            Target::Search(_) | Target::SidebarResize => {}
            // メニューを開いた時点では、検索欄の入力先と選択を変えない。
            #[cfg(windows)]
            Target::MainMenu(_) => {}
            _ => self.close_search(),
        }
        match target {
            Target::Search(action) => self.search_action(action),
            Target::Notification => {
                if let Some((source, ..)) = self.notices.button.get() {
                    self.open_notification(source);
                }
            }
            Target::GridSize => self.open_grid_picker(),
            Target::Grid(control) => return self.grid_click(control),
            #[cfg(windows)]
            Target::Minimize | Target::Maximize | Target::Quit | Target::MainMenu(_) => {
                return Action::Window(target);
            }
            Target::Mcp(i) => self.show_mcp(i),
            Target::McpButton(button) if self.settings => return Action::CopyMcp(button),
            Target::McpButton(button) => return self.mcp_action(button),
            Target::Filter => self.toggle_filter(),
            Target::Mouse => {
                self.stop_mouse();
                let tab = self.tab_mut();
                tab.mouse_paused = !tab.mouse_paused;
            }
            Target::Latest => {
                self.tab_mut().latest();
                self.selection = None;
                self.hover = Target::None;
                self.refresh_pinned();
            }
            Target::PinnedOutput | Target::PinnedFilter | Target::PinnedMenu => {
                let Some(prompt) = self.pinned.as_ref().map(|p| p.prompt) else {
                    return Action::None;
                };
                self.tab_mut().selected = Some(prompt);
                self.selection = None;
                match target {
                    Target::PinnedOutput => return Action::Copy(Part::Output),
                    Target::PinnedFilter => self.toggle_filter(),
                    _ => self.show_output_menu(
                        x,
                        BAR,
                        prompt,
                        tr!("画面上端のコマンド", "Command at top"),
                        None,
                    ),
                }
            }
            Target::Copy(part) => return Action::Copy(part),
            Target::Case | Target::Exclude => self.filter_change(target),
            Target::More(_) => self.context(x, y),
            Target::Shortcut(button) => self.shortcut_button(button),
            Target::Page(page) => {
                self.shortcuts.recording = false;
                self.font.menu = None;
                self.marked.clear();
                self.page = page;
                self.message = self.restore_warning();
                #[cfg(all(windows, feature = "store"))]
                self.store_integration(None);
            }
            Target::Language(choice) => match preferences::save_language(choice) {
                Ok(()) => {
                    self.language = choice;
                    choice.apply();
                    self.message = self.restore_warning();
                    self.chrome_dirty = true;
                    #[cfg(target_os = "macos")]
                    crate::platform::update_main_menu(&self.shortcuts);
                    #[cfg(windows)]
                    if let Err(err) = crate::platform::sync_language(choice) {
                        self.message = Some(err);
                    }
                }
                Err(err) => self.message = Some(err.to_string()),
            },
            Target::WorkspaceName(mode) => match mode.save() {
                Ok(()) => {
                    self.workspace_name = mode;
                    self.message = None;
                    self.chrome_dirty = true;
                }
                Err(err) => self.message = Some(err.to_string()),
            },
            Target::Preference(i) => return self.setting(i),
            Target::Theme(i) => self.apply_theme(THEMES[i]),
            Target::CustomTheme => {
                self.message = None;
                let custom = preferences::config()
                    .map(|doc| preferences::load_theme(&doc).custom)
                    .unwrap_or(self.appearance.custom);
                self.editor = Some(Editor::new(custom.unwrap_or(self.appearance.selected)));
            }
            Target::AccentCursor => self.apply_cursor_color(None),
            Target::CustomCursor => {
                self.message = None;
                self.editor = Some(Editor::for_cursor(self.appearance.cursor_color()));
            }
            Target::Palette(control) => self.edit_color(control, x - self.settings_origin().0),
            Target::Fonts(target) => self.font.open(target),
            #[cfg(target_os = "macos")]
            Target::FontLink(link) => {
                self.message = Some(
                    tr!(
                        "インストールしたら Hayatty を開き直してください",
                        "Reopen Hayatty after installing the font."
                    )
                    .into(),
                );
                return Action::OpenFontPage(link.url);
            }
            #[cfg(target_os = "macos")]
            Target::PreferBundled => {
                let previous = self.font.cell_width();
                let result = self.font.set_prefer_bundled(!self.font.prefer_bundled);
                self.message = result.err().map(|e| e.to_string());
                if previous != self.font.cell_width() {
                    self.resize(self.width, self.height);
                }
            }
            Target::CloseFonts => {
                self.marked.clear();
                self.font.menu = None;
            }
            Target::Family(i) => self.select_font(i),
            Target::FontSize(delta) => {
                self.message = self.font.change_ui_size(delta).err().map(|e| e.to_string())
            }
            Target::TerminalFontSize(delta) => self.set_terminal_size(Some(delta)),
            Target::ResetTerminalFonts => self.set_terminal_size(None),
            Target::Menu(_) | Target::Caption | Target::Emoji(_) => {}
            Target::Split(axis) => return self.menu_action(axis.command()),
            Target::Add => self.add(),
            Target::Tab(i) => {
                self.select_tab(i);
                self.press_reorder(target, x, y);
            }
            Target::Workspace(i) => {
                self.select(i);
                self.press_reorder(target, x, y);
            }
            Target::SidebarResize => self.begin_sidebar_drag(x),
            Target::PaneResize(_) => {
                self.begin_divider(x, y);
            }
            Target::ClosePane(id) => return self.close_pane(id),
            Target::NewWorkspace => self.new_space(Launch::shell()),
            Target::CloseWorkspace(i) => return self.close_workspace(i),
            Target::Toggle => self.toggle(),
            Target::Close(i) => return self.close(i),
            Target::Screen => {
                let p = self.point(x, y);
                let block = self.block_at(p.0).map(|b| b.prompt);
                self.release_frame();
                self.tab_mut().selected = block;
                self.selection = Some(if mods.alt {
                    self.begin_rectangle(p, x, y)
                } else {
                    self.selection_at(x, y, clicks)
                        .unwrap_or_else(|| self.begin_drag(p, x, y))
                });
                self.selecting = true;
            }
            Target::About => return Action::About,
            Target::Settings => return Action::Settings,
            Target::None => {}
        }
        Action::None
    }
    pub fn drag(&mut self, x: i32, y: i32) -> bool {
        if self.sidebar_drag.is_some() {
            return self.drag_sidebar(x);
        }
        if self.dragging_divider() {
            return self.drag_divider(x, y);
        }
        if self.reorder.is_some() {
            return self.drag_reorder(x, y);
        }
        let (sx, sy) = self.settings_origin();
        if let Some(editor) = &mut self.editor {
            editor.drag_to(x - sx, y - sy);
            return true;
        }
        self.move_drag(x, y)
    }
    // クリックだけなら選択は残さない。空の選択があると部分描画と同期出力が止まる。
    fn end_selection_drag(&mut self) -> bool {
        if !std::mem::take(&mut self.selecting) {
            return false;
        }
        if self.text_range().is_none() {
            self.selection = None;
            return false;
        }
        true
    }

    // ボタンを離したときに一度だけコピーする。選択なしで通常のコピーを
    // 呼ぶと、直近のコマンドと出力がクリップボードに入ってしまう。
    pub fn finish_selection(&mut self) -> bool {
        self.stop_divider();
        self.clear_expired_drag();
        self.end_selection_drag()
            && self.copy_on_select
            && self.rename.is_none()
            && !self.settings
            && !self.filtering()
    }
    #[cfg(windows)]
    pub fn cancel_drag(&mut self) -> bool {
        self.stop_divider();
        self.cancel_link_press();
        if self.reporting_drag() {
            self.stop_mouse();
        }
        self.end_selection_drag();
        self.cancel_sidebar_drag() || self.cancel_reorder()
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
        if self.searching() {
            return self
                .search_hit()
                .map_or_else(String::new, |(a, b)| self.tab_mut().term.extract_text(a, b));
        }
        self.tab_mut().restore_history();
        if let Some(cols) = self.rectangle_columns() {
            let Some((top, bottom)) = self.text_range() else {
                return String::new();
            };
            return self
                .tab_mut()
                .term
                .extract_rectangle_bounded(top, bottom, cols, usize::MAX, usize::MAX)
                .unwrap_or_default();
        }
        let Some((a, b)) = self.text_range() else {
            return self.copy_part(Part::Both);
        };
        self.tab_mut().term.extract_text(a, b)
    }

    fn refresh_git(&mut self, force: bool) -> bool {
        let space = &self.spaces[self.current];
        let tab = space.tab();
        #[cfg(target_os = "macos")]
        if tab.reported_directory().is_some() {
            return self.changes.switch(std::path::Path::new(""), false, false);
        }
        // Another tab in the folder of the first one checks the name of the workspace, too.
        let names_it = space.tabs[0].dir == tab.dir;
        let changed = self.changes.switch(&tab.dir, self.show_git, force);
        if changed && names_it {
            let first = &mut self.spaces[self.current].tabs[0];
            self.chrome_dirty |= first
                .repository
                .invalidate_if_changed(&first.dir, &self.changes);
        }
        changed
    }
    fn set_terminal_size(&mut self, delta: Option<i32>) {
        let previous = self.font.cell_width();
        let result = if let Some(delta) = delta {
            self.font.change_terminal_size(delta)
        } else {
            self.font.reset_terminal()
        };
        self.message = result.err().map(|e| e.to_string());
        if previous != self.font.cell_width() {
            self.resize(self.width, self.height);
        }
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
    fn restore_warning(&self) -> Option<String> {
        if self.page != Page::General {
            return None;
        }
        if let Some(error) = self.restore_error {
            return Some(error.warning());
        }
        if SETTINGS
            .iter()
            .zip(&self.options)
            .any(|((key, _), enabled)| *key == Setting::Restore && !enabled)
            && crate::session::layout_exists()
        {
            return Some(
                tr!(
                    "復元はオフですが、workspaces.json が残っています。",
                    "Restore is off, but workspaces.json still exists."
                )
                .into(),
            );
        }
        None
    }
    pub fn open_settings(&mut self) {
        #[cfg(windows)]
        {
            self.settings_focus = None;
        }
        self.cancel_reorder();
        self.close_search();
        self.grid_picker = None;
        self.stop_mouse();
        self.end_selection_drag();
        self.mcp_panel = None;
        self.shortcuts.recording = false;
        self.settings = !self.settings;
        self.editor = None;
        if self.font.menu.take().is_some() {
            self.marked.clear();
        }
        self.menu = None;
        self.message = None;
        self.selection = None;
        self.options = Vec::new();
        if self.settings {
            let config = preferences::config().unwrap_or_else(|e| {
                if self.restore_error.is_none() && e.kind() == std::io::ErrorKind::InvalidData {
                    self.message = Some(e.to_string());
                }
                Default::default()
            });
            self.options
                .extend(SETTINGS.iter().map(|(key, _)| read_from(&config, *key)));
            if self.message.is_none() {
                self.message = self.restore_warning();
            }
            #[cfg(all(windows, feature = "store"))]
            self.store_integration(None);
        }
    }
    #[cfg(windows)]
    pub(crate) fn set_contrast_theme(&mut self, theme: Option<Theme>) -> bool {
        if self.contrast_theme == theme {
            return false;
        }
        self.contrast_theme = theme;
        self.refresh_terminal_colors();
        true
    }

    /// Color queries follow the committed theme, never a transient editor preview.
    fn terminal_theme(&self) -> &Theme {
        #[cfg(windows)]
        if let Some(theme) = &self.contrast_theme {
            return theme;
        }
        &self.appearance.selected
    }

    pub fn colors(&self) -> &Theme {
        let theme = self.terminal_theme();
        if theme.highlight_text().is_none()
            && let Some(Subject::Theme { preview, .. }) = self.editor.as_ref().map(|e| &e.subject)
        {
            return preview;
        }
        theme
    }
    /// 端末のカーソルの色。編集中の色、保存した色の順に探し、どちらもなければ default を返す。
    pub fn cursor_color(&self, default: u32) -> u32 {
        self.editor
            .as_ref()
            .and_then(Editor::cursor_color)
            .or(self.appearance.cursor)
            .unwrap_or(default)
    }
    fn refresh_terminal_colors(&mut self) {
        let theme = *self.terminal_theme();
        for tab in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            configure_colors(&mut tab.term, &theme, self.appearance.cursor);
            tab.flush_replies();
        }
    }

    fn apply_theme(&mut self, theme: Theme) {
        let next = Appearance {
            selected: theme,
            custom: if theme.id == "custom" {
                Some(theme)
            } else {
                self.appearance.custom
            },
            ..self.appearance
        };
        let saved = preferences::save_theme(next);
        self.apply_appearance(next, saved);
    }
    fn apply_cursor_color(&mut self, color: Option<u32>) {
        let next = Appearance {
            cursor: color,
            ..self.appearance
        };
        let saved = preferences::save_cursor_color(color);
        self.apply_appearance(next, saved);
    }
    fn apply_appearance(&mut self, next: Appearance, saved: std::io::Result<()>) {
        if saved.is_ok() {
            self.appearance = next;
            self.refresh_terminal_colors();
            self.editor = None;
            self.message = None;
        } else {
            self.message = Some(tr!("配色の保存に失敗", "Could not save colors").into());
        }
    }
    pub fn next_color_field(&mut self, reverse: bool) {
        if let Some(Subject::Theme { field, .. }) = self.editor.as_ref().map(|e| &e.subject) {
            let next = (field + if reverse { 2 } else { 1 }) % 3;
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
                    match editor.subject {
                        Subject::Theme { preview, .. } => self.apply_theme(preview),
                        Subject::Cursor(color) => self.apply_cursor_color(Some(color)),
                    }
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
        370
    }
    pub fn page_settings(&self) -> impl Iterator<Item = (usize, &'static str)> {
        SETTINGS
            .iter()
            .enumerate()
            .filter_map(|(i, (key, label))| (key.page() == self.page).then_some((i, label.get())))
    }
    pub fn options_y(&self) -> i32 {
        if self.page == Page::Appearance {
            WORKSPACE_NAME_Y + crate::language::HEIGHT + 4
        } else if self.page == Page::General {
            130
        } else {
            99
        }
    }
    pub fn preference_height(&self) -> i32 {
        if self.page == Page::General {
            41
        } else if self.page == Page::Appearance {
            29
        } else if self.page == Page::Controls {
            // Windows では Ctrl + V の行が加わる。
            if cfg!(windows) { 40 } else { 43 }
        } else {
            45
        }
    }
    #[cfg(all(windows, feature = "store"))]
    fn store_integration(&mut self, change: Option<(u32, bool)>) {
        if self.page != Page::Windows {
            return;
        }
        let integration = match crate::store::Integration::open() {
            Ok(integration) => integration,
            Err(error) => {
                self.message = Some(error);
                return;
            }
        };
        self.message = change.and_then(|(kind, on)| integration.apply(kind, Some(on)).err());
        for ((key, _), option) in SETTINGS.iter().zip(&mut self.options) {
            if let Some(kind) = crate::store::kind(*key) {
                match integration.apply(kind, None) {
                    Ok(actual) => *option = actual,
                    Err(error) => {
                        self.message.get_or_insert(error);
                    }
                }
            }
        }
    }
    #[cfg(windows)]
    pub(crate) fn registering_folder_menu(&self) -> bool {
        self.folder_registration.is_some()
    }

    #[cfg(windows)]
    pub(crate) fn register_folder_menu(
        &mut self,
        register: impl FnOnce() -> std::io::Result<()> + Send + 'static,
    ) {
        if self.registering_folder_menu() {
            return;
        }
        // UAC の応答を待つ間に閉じられるので、ウィンドウは結果の受け取り口だけを持つ。
        let slot = Arc::new(std::sync::OnceLock::new());
        let receiver = Arc::downgrade(&slot);
        let wake = self.waker().clone();
        match std::thread::Builder::new()
            .name("explorer-menu".into())
            .spawn(move || {
                let result = register();
                if let Some(slot) = receiver.upgrade() {
                    let _ = slot.set(result);
                    wake();
                }
            }) {
            Ok(_) => self.folder_registration = Some(slot),
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    fn setting(&mut self, i: usize) -> Action {
        let key = SETTINGS[i].0;
        let on = !self.options[i];
        #[cfg(all(windows, feature = "store"))]
        if let Some(kind) = crate::store::kind(key) {
            self.store_integration(Some((kind, on)));
            return Action::None;
        }
        #[cfg(windows)]
        if key == Setting::Batch {
            return Action::Associate(i, on);
        }
        #[cfg(windows)]
        if key == Setting::FolderMenu && self.registering_folder_menu() {
            return Action::None;
        }
        let result = if key == Setting::Restore && on {
            crate::session::enable(self)
        } else {
            save(key, on)
        };
        if let Err(e) = result {
            self.message = Some(e.to_string());
            return Action::None;
        }
        self.options[i] = on;
        self.message = self.restore_warning();
        match key {
            Setting::Restore if !on => match crate::session::forget() {
                Ok(()) => {
                    self.restore_error = None;
                    self.message = None;
                }
                Err(e) => self.message = Some(e.to_string()),
            },
            #[cfg(windows)]
            Setting::FolderMenu if on => {
                self.register_folder_menu(crate::associations::enable_primary_menu);
            }
            Setting::Sidebar => {
                if on != self.sidebar {
                    self.toggle();
                }
            }
            Setting::AutoTabWidth => {
                self.auto_tab_width = on;
                self.chrome_dirty = true;
            }
            Setting::Git => {
                self.show_git = on;
                self.refresh_git(false);
            }
            Setting::Case => self.case_sensitive = on,
            Setting::CopyPrompt => self.copy_prompt = on,
            Setting::CopyOnSelect => self.copy_on_select = on,
            #[cfg(windows)]
            Setting::PasteCtrlV => self.paste_ctrl_v = on,
            Setting::CursorBlink => {
                self.blink.enabled = on;
                self.refresh_cursor_blink();
            }
            Setting::ClipboardWrite => self.set_clipboard_write_allowed(on),
            Setting::Mouse => self.mouse_enabled = on,
            Setting::MouseMotion => self.mouse_motion_enabled = on,
            _ => {}
        }
        Action::None
    }
    pub fn block(&self) -> Option<&CommandBlock> {
        let tab = self.tab();
        if tab.term.alternate_screen() {
            return None;
        }
        if let Some(pos) = tab.selected {
            self.command_at_prompt(pos)
        } else if self.presentation.held() {
            self.command_at_prompt(self.presentation.last_prompt()?)
        } else {
            tab.term.commands().back()
        }
    }
    fn command_at_prompt(&self, pos: TextPos) -> Option<&CommandBlock> {
        let blocks = self.tab().term.commands();
        blocks
            .binary_search_by_key(&pos, |b| b.prompt)
            .ok()
            .map(|i| &blocks[i])
    }
    pub fn block_at(&self, row: usize) -> Option<&CommandBlock> {
        let tab = self.tab();
        let blocks = tab.term.commands();
        if blocks.is_empty() || tab.term.alternate_screen() || row >= tab.term.rows() {
            return None;
        }
        if self.presentation.held() {
            return self.command_at_prompt(self.presentation.prompt_at(row)?);
        }
        tab.block_on_row(row, tab.pos((row, 0)), &mut 0)
    }
    pub fn context(&mut self, x: i32, y: i32) {
        self.cancel_reorder();
        if self.settings
            || !self.marked.is_empty()
            || self.rename.is_some()
            || self.mcp_panel.is_some()
            || self.grid_picker.is_some()
        {
            return;
        }
        if self.menu.is_some() {
            self.finish_menu(Target::None);
        }
        if x < self.left()
            && let Target::Workspace(i) | Target::CloseWorkspace(i) = self.hit(x, y)
        {
            self.show_workspace_menu(y, i);
            return;
        }
        if (BAR..BAR + 42).contains(&y)
            && let Target::Tab(i) | Target::Close(i) | Target::Mcp(i) = self.hit(x, y)
        {
            self.show_tab_menu(x, y, i);
            return;
        }
        if self.tab().filter.is_some()
            || x < self.pane_area().left
            || !(self.pane_area().top..self.grid_bottom()).contains(&y)
        {
            return;
        }
        self.show_cell_menu(x, y);
    }
    // Enter・空白の長押しでメニューが閉じても、同じ打鍵の続きをシェルへ渡さない。
    pub fn overlay_active(&mut self, confirm: bool, repeat: bool) -> bool {
        let active = self.menu.is_some() || self.mcp_panel.is_some() || self.grid_picker.is_some();
        if confirm {
            if !repeat {
                self.block_confirm_repeat = active;
            }
            return active || self.block_confirm_repeat;
        }
        active
    }

    pub fn overlay_key(&mut self, key: OverlayKey, repeat: bool) -> Action {
        if self.grid_picker.is_some() {
            self.grid_key(key, repeat)
        } else if self.menu.is_some() {
            self.menu_key(key, repeat)
        } else {
            self.mcp_key(key, repeat)
        }
    }
    pub fn block_step(&mut self, previous: bool) {
        self.close_search();
        self.release_frame();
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
            .and_then(|p| blocks.binary_search_by_key(&p, |b| b.prompt).ok())
            .map_or(blocks.len() - 1, |i| {
                if previous {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(blocks.len() - 1)
                }
            });
        let b = blocks[i].clone();
        tab.selected = Some(b.prompt);
        tab.filter = Some(Box::new(Filter::new(&mut tab.term, &b, case, cols)));
        self.wake_filter();
        self.sync_visibility();
        self.clear_pane_frames();
        self.menu = None;
        self.selection = None;
    }
    pub fn toggle_filter(&mut self) {
        self.close_search();
        self.stop_mouse();
        self.menu = None;
        if self.tab_mut().filter.take().is_some() {
            self.tab_mut().selected = None;
            self.sync_visibility();
            return;
        }
        if let Some(b) = self.block().cloned() {
            self.release_frame();
            self.clear_pane_frames();
            let case = self.case_sensitive;
            let cols = self.size().0;
            let tab = self.tab_mut();
            tab.selected = Some(b.prompt);
            tab.filter = Some(Box::new(Filter::new(&mut tab.term, &b, case, cols)));
            self.wake_filter();
            self.sync_visibility();
            self.selection = None;
        }
    }
    pub fn escape(&mut self) -> bool {
        if self.shortcuts.recording {
            self.shortcuts.recording = false;
            self.message = None;
            return true;
        }
        if self.dragging_divider() {
            self.stop_divider();
            return true;
        }
        if self.cancel_sidebar_drag() || self.cancel_reorder() {
            return true;
        }
        if self.grid_picker.take().is_some() {
            self.hover = Target::None;
            self.marked.clear();
            return true;
        }
        if let Some(panel) = &mut self.mcp_panel {
            if !panel.back_to_main() {
                self.mcp_panel = None;
            }
            self.hover = Target::None;
            return true;
        }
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
            #[cfg(windows)]
            {
                self.settings_focus = None;
            }
            self.message = None;
            return true;
        }
        if self.font.menu.take().is_some() {
            self.marked.clear();
            return true;
        }
        if self.settings {
            self.open_settings();
        } else if self.menu.is_some() {
            self.finish_menu(Target::None);
        } else if self.searching() {
            self.close_search();
        } else if self.tab_mut().filter.take().is_some() {
            self.tab_mut().selected = None;
            self.sync_visibility();
            self.hover = Target::None;
        } else {
            return self.tab_mut().selected.take().is_some();
        }
        true
    }
    pub fn copy_part(&mut self, part: Part) -> String {
        let tab = self.tab_mut();
        if let Some(f) = &tab.filter
            && part == Part::Output
        {
            return f.copy_result(&mut tab.term);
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
        ((self.height - GRID_VERTICAL_INSETS - 91) / self.font.line_height()).max(1) as usize
    }
    fn filter_change(&mut self, target: Target) {
        let cols = self.size().0;
        if let Some(f) = &mut self.tab_mut().filter {
            if target == Target::Case {
                f.toggle_case(cols);
            } else {
                f.toggle_exclude(cols);
            }
            self.wake_filter();
        }
    }
    fn filter_work(&self) -> bool {
        !self.presentation.hidden && self.tab().filter.as_ref().is_some_and(|f| f.scanning())
    }
    fn wake_filter(&self) {
        if self.filter_work() {
            (self.wake)();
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
        let lines = match key {
            'A' => 1,
            'B' => -1,
            'H' => i32::MAX,
            'F' => -i32::MAX,
            'P' => page,
            'N' => -page,
            _ => return true,
        };
        self.scroll(false, lines);
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        pub(crate) static BLOCK_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) fn app() -> App {
        app_with_wake(Arc::new(|| {}))
    }
    /// 端末がこの大きさになるように、ウィンドウの大きさを変える。
    pub(crate) fn grid(a: &mut App, cols: i32, rows: i32) {
        a.resize(
            a.left() + 2 * PAD + cols * a.font.cell_width(),
            GRID_VERTICAL_INSETS + rows * a.font.line_height(),
        );
    }
    pub(crate) fn app_with_wake(wake: Wake) -> App {
        let mut app = App::empty(1000, 600, wake);
        app.show_git = false;
        app.sidebar = true;
        app.sidebar_width = preferences::DEFAULT_SIDEBAR_WIDTH;
        app.copy_prompt = true;
        let shell = |id| Tab {
            id,
            share: None,
            mouse_paused: false,
            image_click: None,
            custom_name: None,
            title: "test".into(),
            dir: PathBuf::new(),
            folder: String::new(),
            repository: RepositoryName::default(),
            generation: 0,
            selected: None,
            filter: None,
            term: Terminal::new(72, 20, Default::default()),
            shell: None,
            deferred: false,
            trim_after: None,
            title_refresh: None,
            status: None,
            unread: false,
            history: ViewRows::new(),
            history_anchor: None,
        };
        app.spaces = vec![
            Workspace {
                id: 1,
                next_tab: 3,
                splits: None,
                custom_name: None,
                emoji: String::new(),
                tabs: vec![shell(1), shell(2)],
                active: 1,
                first: 0,
            },
            Workspace {
                id: 2,
                next_tab: 2,
                splits: None,
                custom_name: None,
                emoji: String::new(),
                tabs: vec![shell(1)],
                active: 0,
                first: 0,
            },
        ];
        app.next_id = 3;
        app.presentation.focus(1, 2);
        app.spaces[0].tabs[0].term.set_visible(false);
        app.spaces[1].set_visible(false);
        app.refresh_terminal_colors();
        app
    }

    #[test]
    fn closing_settings_releases_the_snapshot_and_message() {
        let mut a = app();
        for escape in [true, false] {
            a.open_settings();
            assert_eq!(a.options.len(), SETTINGS.len());
            a.message = Some("settings error".into());
            #[cfg(windows)]
            {
                a.settings_focus = Some([10, 10, 100, 20]);
            }
            if escape {
                assert!(a.escape());
            } else {
                a.open_settings();
            }
            assert!(!a.settings);
            assert_eq!(a.options.capacity(), 0);
            assert!(a.message.is_none());
            #[cfg(windows)]
            assert!(a.settings_focus.is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn explorer_registration_ignores_repeated_requests_and_closed_settings() {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel();
        let mut a = app_with_wake(Arc::new(move || tx.send(()).unwrap()));
        a.page = Page::Windows;
        a.settings = true;
        let (release, wait) = mpsc::channel();
        a.register_folder_menu(move || {
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            Err(std::io::Error::other("registration failed"))
        });
        let (duplicate, started) = mpsc::channel();
        a.register_folder_menu(move || {
            duplicate.send(()).unwrap();
            Ok(())
        });
        assert_eq!(started.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        a.open_settings();
        a.select_tab(0);
        assert_eq!(a.workspace().active, 0);
        assert!(a.registering_folder_menu());
        release.send(()).unwrap();
        while a.registering_folder_menu() {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            a.handle_wake();
        }
        assert!(a.message.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn closing_the_window_does_not_wait_for_explorer_registration() {
        use std::sync::mpsc;
        let (release, wait) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let mut a = app();
        a.register_folder_menu(move || {
            finished
                .send(wait.recv_timeout(Duration::from_secs(10)))
                .unwrap();
            Ok(())
        });
        drop(a);
        release.send(()).unwrap();
        assert_eq!(done.recv_timeout(Duration::from_secs(10)).unwrap(), Ok(()));
    }

    /// エージェントの画面。フレームごとに変わるのは、`mark` のある 5 行目だけ。
    pub(crate) fn agent_lines(mark: char) -> Vec<String> {
        [
            "● \x1b[32msrc/main.rs\x1b[m を確認しています",
            "  日本語 e\u{301} か\u{3099} ⚠\u{fe0f}",
            "\x1b[44m 背景 \x1b[K\x1b[m",
            "",
            &format!("{mark} 考え中…"),
            "see https://example.invalid/a",
            "\x1b[3m斜体 fgj\x1b[m \x1b[4m下線\x1b[m",
            "plain text",
        ]
        .map(String::from)
        .into()
    }

    /// `top` 行目からの `lines` を、中身が同じ行も含めて全部書き直す。よくある書き方ごとに返す。
    /// カーソルは、いつも最後の行の次の行頭に置く。
    pub(crate) fn rewrites(top: usize, lines: &[String]) -> Vec<(&'static str, String)> {
        let home = format!("\x1b[{};1H", top + 1);
        let end = format!("\x1b[{};1H", top + lines.len() + 1);
        let joined = lines.join("\r\n");
        let each = |before: &str, after: &str| -> String {
            let line = |line: &String| format!("{before}{line}{after}\r\n");
            lines.iter().map(line).collect()
        };
        let mut all = vec![
            ("everything below", format!("{home}\x1b[J{joined}{end}")),
            ("each line", home.clone() + &each("\x1b[2K", "")),
            // Ink の書き方。カーソルのある行から、上へ順に消す。
            (
                "upwards",
                "\x1b[2K\x1b[1A".repeat(lines.len()) + "\x1b[2K\x1b[G" + &each("", ""),
            ),
            // 消さずに上から重ね、行の残りだけを消す。
            ("over the old text", home + &each("", "\x1b[K")),
        ];
        if top == 0 {
            all.push(("the whole screen", format!("\x1b[H\x1b[2J{joined}{end}")));
        }
        all
    }

    #[test]
    fn temporary_colors_stay_in_one_tab_and_reset_to_the_new_theme() {
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"\x1b]4;1;#010203\x07\x1b]11;#040506\x07");
        a.appearance.selected = Theme::custom([0x123456, 0x999999, 0x888888]);
        a.refresh_terminal_colors();
        let query = b"\x1b]4;1;?\x07\x1b]11;?\x07";
        let baseline = b"\x1b]4;1;rgb:ffff/7373/7f7f\x07\x1b]11;rgb:1212/3434/5656\x07";
        for ws in &mut a.spaces {
            for tab in &mut ws.tabs {
                tab.term.feed(query);
                if ws.id == 1 && tab.id == 2 {
                    assert_eq!(
                        tab.term.take_replies(),
                        b"\x1b]4;1;rgb:0101/0202/0303\x07\x1b]11;rgb:0404/0505/0606\x07"
                    );
                    tab.term.feed(b"\x1b]104\x07\x1b]111\x07");
                    tab.term.feed(query);
                }
                assert_eq!(tab.term.take_replies(), baseline);
            }
        }
        assert_eq!(a.appearance.selected.base, 0x123456);
    }

    #[test]
    fn da1_advertises_clipboard_writes_even_before_a_tab_gets_focus() {
        let mut a = app();
        a.set_focused(false);
        for (enabled, expected) in [
            (true, b"\x1b[?62;22;52c".as_slice()),
            (false, b"\x1b[?62;22c"),
        ] {
            a.set_clipboard_write_allowed(enabled);
            a.append_tab(Launch::shell(), true);
            for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                tab.term.feed(b"\x1b[c\x1b]52;c;SGVsbG8=\x07");
                assert_eq!(tab.term.take_replies(), expected);
                assert!(tab.term.take_clipboard_write().is_none());
            }
        }
    }

    #[test]
    fn clipboard_writes_only_leave_the_focused_visible_terminal_once() {
        let mut a = app();
        a.set_clipboard_write_allowed(true);
        a.set_focused(true);
        let tx = connect_output(a.tab_mut());
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        let send = |tx: &std::sync::mpsc::Sender<Output>| {
            tx.send(Output::from_bytes(b"\x1b]52;c;SGVsbG8=\x07"))
                .unwrap();
        };
        send(&other);
        a.handle_wake();
        assert!(a.take_clipboard_write().is_none());
        send(&tx);
        a.handle_wake();
        assert_eq!(a.take_clipboard_write().as_deref(), Some("Hello"));
        assert!(a.take_clipboard_write().is_none());
        a.set_focused(false);
        send(&tx);
        a.handle_wake();
        assert!(a.take_clipboard_write().is_none());
        a.set_focused(true);
        a.change_visibility(false);
        send(&tx);
        a.handle_wake();
        assert!(a.take_clipboard_write().is_none());
        a.change_visibility(true);
        a.set_clipboard_write_allowed(false);
        send(&tx);
        a.handle_wake();
        assert!(a.take_clipboard_write().is_none());
    }

    fn size_replies(term: &mut Terminal) -> Vec<u8> {
        term.feed(b"\x1b[16t\x1b[14t\x1b[18t");
        term.take_replies()
    }

    #[test]
    fn size_replies_follow_the_font_even_when_the_grid_is_unchanged() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        for size in [13, 20] {
            a.font.terminal_size = size;
            let (w, h) = (a.font.cell_width(), a.font.line_height());
            #[cfg(windows)]
            if size == 20 {
                assert_eq!((w, h), (12, 24));
            }
            // 右端と下端の余り、サイドバー、余白はグリッドに含めない。
            a.resize(
                a.left() + 2 * PAD + 80 * w + 1,
                GRID_VERTICAL_INSETS + 10 * h + 1,
            );
            let expected = format!("\x1b[6;{h};{w}t\x1b[4;{};{}t\x1b[8;10;80t", 10 * h, 80 * w);
            for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                assert_eq!(size_replies(&mut tab.term), expected.as_bytes());
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn fractional_dpi_rounds_grid_boundaries_only_once() {
        let mut a = app();
        a.font.terminal_size = 15;
        assert_eq!(a.font.cell_width(), 9);
        a.resize(a.left() + 2 * PAD + 720, GRID_VERTICAL_INSETS + 180);
        a.set_display_scale(1.25);
        // The grid is 900 px wide, even though one 11.25 px cell reports 11 px.
        // A 22.5 px row takes 23 px, so 225 px leave room for nine of them.
        assert_eq!(
            size_replies(&mut a.tab_mut().term),
            b"\x1b[6;23;11t\x1b[4;207;900t\x1b[8;9;80t"
        );
        a.resize(a.left() + 2 * PAD + 720 + 36, GRID_VERTICAL_INSETS + 180);
        assert_eq!(
            size_replies(&mut a.tab_mut().term),
            b"\x1b[6;23;11t\x1b[4;207;945t\x1b[8;9;84t"
        );
    }

    #[test]
    fn scale_changes_reach_hidden_and_new_tabs_without_resizing_the_grid() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        a.font.terminal_size = 13;
        let (w, h) = (a.font.cell_width(), a.font.line_height());
        a.resize(a.left() + 2 * PAD + 80 * w, GRID_VERTICAL_INSETS + 10 * h);
        a.change_visibility(false);
        a.set_display_scale(2.0);
        a.change_visibility(true);
        a.appearance.selected = Theme::custom([0x123456, 0x999999, 0x888888]);
        a.refresh_terminal_colors();
        for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            assert_eq!(
                size_replies(&mut tab.term),
                format!(
                    "\x1b[6;{};{}t\x1b[4;{};{}t\x1b[8;10;80t",
                    h * 2,
                    w * 2,
                    h * 20,
                    w * 160
                )
                .as_bytes()
            );
        }
        a.append_tab(Launch::shell(), true);
        assert_eq!(
            size_replies(&mut a.tab_mut().term),
            format!(
                "\x1b[6;{};{}t\x1b[4;{};{}t\x1b[8;1;2t",
                h * 2,
                w * 2,
                h * 2,
                w * 4
            )
            .as_bytes()
        );
        a.set_display_scale(1.0);
        let term = &mut a.spaces[1].tabs[0].term;
        assert_eq!(term.reply_config().background, (0x12, 0x34, 0x56));
        assert_eq!(
            size_replies(term),
            format!("\x1b[6;{h};{w}t\x1b[4;{};{}t\x1b[8;10;80t", h * 10, w * 80).as_bytes()
        );
    }

    #[test]
    fn color_replies_match_rendered_theme_including_inactive_and_deferred_tabs() {
        let mut a = app();
        a.append_tab(Launch::shell(), true);
        for theme in [
            THEMES[3],
            THEMES[0],
            Theme::custom([0xddeeff, 0x111122, 0xad2200]),
        ] {
            a.appearance.selected = theme;
            a.refresh_terminal_colors();
            for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                let term = &mut tab.term;
                term.feed(b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07\x1b[?996n");
                let rgb = |c: u32| {
                    let [_, r, g, b] = c.to_be_bytes();
                    format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
                };
                let expected = format!(
                    "\x1b]10;{}\x07\x1b]11;{}\x1b\\\x1b]12;{}\x07\x1b[?997;{}n",
                    rgb(theme.fg),
                    rgb(theme.base),
                    rgb(theme.accent),
                    if theme.light { 2 } else { 1 }
                );
                assert_eq!(term.take_replies(), expected.as_bytes());
                for i in 0..=255 {
                    term.feed(format!("\x1b]4;{i};?\x1b\\").as_bytes());
                    let color = term
                        .palette()
                        .resolve(hayatty_vt::Color::indexed(i), theme.fg);
                    let expected = format!("\x1b]4;{i};{}\x1b\\", rgb(color));
                    assert_eq!(term.take_replies(), expected.as_bytes());
                }
            }
        }
        a.append_tab(Launch::shell(), true);
        assert_eq!(a.tab().term.reply_config().background, (0xdd, 0xee, 0xff));
    }

    #[cfg(windows)]
    #[test]
    fn contrast_changes_only_the_default_colors_and_leaves_the_saved_theme_intact() {
        let mut a = app();
        let saved = Appearance::decode("custom 012345 abcdef ff8000");
        a.apply_appearance(saved, Ok(()));
        let explicit = a.tab().id;
        a.tab_mut()
            .term
            .feed(b"\x1b]10;#123456\x07\x1b]11;#654321\x07\x1b]4;1;#bada55\x07");
        let system = Theme::high_contrast(0xffffff, 0x202020, 0x923b00, 0xffffff);
        assert!(a.set_contrast_theme(Some(system)));
        assert!(!a.set_contrast_theme(Some(system)));
        assert_eq!(a.colors(), &system);
        assert_eq!(a.appearance, saved);
        a.append_tab(Launch::shell(), true);
        for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            assert_eq!(tab.term.reply_config().background, (255, 255, 255));
            assert_eq!(tab.term.reply_config().foreground, (32, 32, 32));
            assert!(!tab.term.reply_config().dark);
            if tab.id == explicit {
                tab.term.feed(b"\x1b]10;?\x07\x1b]11;?\x07");
                assert_eq!(
                    tab.term.take_replies(),
                    b"\x1b]10;rgb:1212/3434/5656\x07\x1b]11;rgb:6565/4343/2121\x07"
                );
                assert_eq!(
                    tab.term.palette().resolve(hayatty_vt::Color::indexed(1), 0),
                    0xbada55
                );
            }
        }
        assert!(a.set_contrast_theme(None));
        assert_eq!(a.colors(), &saved.selected);
        assert_eq!(a.appearance, saved);
        for tab in a.spaces.iter().flat_map(|ws| &ws.tabs) {
            assert_eq!(tab.term.reply_config().background, (1, 0x23, 0x45));
            assert!(tab.term.reply_config().dark);
        }
    }

    #[test]
    fn only_subscribed_shells_receive_committed_brightness_changes() {
        let mut a = app();
        a.appearance = Appearance::decode("blue");
        a.refresh_terminal_colors();
        let (tx, keys) = std::sync::mpsc::channel();
        for space in &mut a.spaces {
            for tab in &mut space.tabs {
                tab.shell = Some(Shell::mock(tx.clone(), std::sync::mpsc::channel().1));
            }
        }
        a.spaces[1].tabs[0].feed_output(b"\x1b[?2031h");
        a.appearance = Appearance::decode("light");
        a.refresh_terminal_colors();
        a.appearance = Appearance::decode("light");
        a.refresh_terminal_colors();
        let Input::Write(bytes) = keys.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(bytes.as_slice(), b"\x1b[?997;2n");
        a.spaces[1].tabs[0].feed_output(b"\x1b[?2031l");
        a.appearance = Appearance::decode("blue");
        a.refresh_terminal_colors();
        assert!(keys.try_recv().is_err());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn osc7_keeps_the_display_path_separate_from_the_launch_directory() {
        let mut a = app();
        let dir = PathBuf::from("/usr");
        let tx = connect_output(a.tab_mut());
        tx.send(Output::Directory(dir.clone())).unwrap();
        a.sync_output();
        for i in 0..1000 {
            tx.send(Output::from_bytes(b"\x1b]7;file://localhost/tmp\x07"))
                .unwrap();
            assert_eq!(a.drain_output(None), i == 0);
        }
        assert_eq!(a.tab().dir, dir);
        assert_eq!(a.tab().display_folder(), "tmp");
        assert_eq!(
            a.tab().shell_launch().reported_dir.as_deref(),
            Some(std::path::Path::new("/tmp"))
        );
        for changed in [true, false] {
            tx.send(Output::from_bytes(
                b"\x1b]7;kitty-shell-cwd://localhost/tmp/next%20dir\x07",
            ))
            .unwrap();
            assert_eq!(a.drain_output(None), changed);
            assert_eq!(a.tab().dir, dir);
            assert_eq!(a.tab().display_folder(), "next%20dir");
            assert_eq!(
                a.tab().shell_launch().reported_dir.as_deref(),
                Some(std::path::Path::new("/tmp/next%20dir"))
            );
        }
        for changed in [true, false] {
            tx.send(Output::from_bytes(b"\x1b]7;\x07")).unwrap();
            assert_eq!(a.drain_output(None), changed);
            assert_eq!(a.tab().display_folder(), "usr");
            let launch = a.tab().shell_launch();
            assert!(launch.reported_dir.is_none());
            assert_eq!(launch.dir, dir);
        }
        tx.send(Output::from_bytes(
            b"\x1b]7;file://other.invalid/tmp/remote\x07",
        ))
        .unwrap();
        a.sync_output();
        assert_eq!(a.tab().display_folder(), "remote");
        assert!(a.tab().shell_launch().reported_dir.is_none());
        assert!(
            Launch::directory(std::env::temp_dir())
                .unwrap()
                .reported_dir
                .is_none()
        );
        tx.send(Output::from_bytes(b"\x1b]133;A;cwd=/tmp\x07"))
            .unwrap();
        a.sync_output();
        assert_eq!(a.tab().dir, std::path::Path::new("/tmp"));
        assert!(a.tab().shell_launch().reported_dir.is_none());
    }

    #[test]
    #[cfg(windows)]
    fn conemu_changes_only_the_display_and_the_next_shell_hint() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let start = std::env::temp_dir();
        tx.send(Output::Directory(start.clone())).unwrap();
        a.sync_output();
        let path = r"C:\demo\猫 next";
        let report = format!("\x1b]9;9;{path}\x07");
        for i in 0..1000 {
            tx.send(Output::from_bytes(report.as_bytes())).unwrap();
            assert_eq!(a.drain_output(None), i == 0);
        }
        assert_eq!(a.tab().dir, start);
        assert_eq!(a.tab().display_folder(), "猫 next");
        assert_eq!(a.tab().generation, 0);
        assert!(a.tab().term.commands().is_empty());
        assert!(a.notices.latest().is_none());
        let launch = a.tab().shell_launch();
        assert_eq!(launch.dir, start);
        assert_eq!(launch.reported_dir, Some(PathBuf::from(path)));
        assert!(Launch::directory(start).unwrap().reported_dir.is_none());

        tx.send(Output::from_bytes(b"\x1b]133;A;cwd=D:\\confirmed\x07"))
            .unwrap();
        a.sync_output();
        assert_eq!(a.tab().display_folder(), "confirmed");
        assert_eq!(a.tab().dir, std::path::Path::new(r"D:\confirmed"));
        assert!(a.tab().term.directory_report().is_none());
    }

    #[test]
    fn new_tab_inherits_the_selected_tabs_last_reported_directory() {
        let mut a = app();
        let dir = std::env::temp_dir();
        let tx = connect_output(&mut a.spaces[0].tabs[0]);
        tx.send(Output::from_bytes(
            format!("\x1b]133;A;cwd={}\x07", dir.display()).as_bytes(),
        ))
        .unwrap();
        a.sync_output();
        a.select_tab(0);
        assert_eq!(a.tab().dir, dir);
        a.add();
        assert_eq!(a.tab().dir, dir);
        assert_eq!(a.tab().folder, folder_name(&dir));
        assert_eq!(a.workspace().tabs.len(), 3);
        assert_eq!(a.spaces[1].tabs.len(), 1);
    }

    #[test]
    fn new_tab_uses_default_when_the_reported_directory_is_gone() {
        let mut a = app();
        a.tab_mut().dir = std::env::temp_dir().join("hayatty-missing-test-folder");
        a.add();
        assert_eq!(a.tab().dir, Launch::shell().dir);
    }

    #[test]
    #[cfg(windows)]
    fn new_tab_uses_default_when_no_shell_can_start_in_the_directory() {
        let root = std::env::temp_dir().join(format!("hayatty-long-{}", std::process::id()));
        // 256 文字以下の名前を重ねて、全体の長さを合わせる。
        let folder = |length: usize| {
            let rest = length - root.as_os_str().len() - 1;
            let (first, last) = (rest / 2, rest - rest / 2 - 1);
            root.join("a".repeat(first)).join("b".repeat(last))
        };
        let mut a = app();
        let default = Launch::shell().dir;
        for (length, starts) in [(258, true), (259, false), (330, false)] {
            let dir = folder(length);
            assert_eq!(dir.as_os_str().len(), length);
            std::fs::create_dir_all(&dir).unwrap();
            a.tab_mut().dir.clone_from(&dir);
            let launch = a.tab().shell_launch();
            assert_eq!(
                launch.dir,
                if starts { dir } else { default.clone() },
                "{length}"
            );
            // 引き継ぐと決めた場所では、OS がプロセスを始められる。
            let mut child = std::process::Command::new("cmd.exe");
            let status = child
                .args(["/d", "/c", "exit 0"])
                .current_dir(launch.dir)
                .status();
            assert!(status.unwrap().success(), "{length}");
        }
        std::fs::remove_dir_all(root).unwrap();
        // 名前だけで断る。`server` には問い合わせない。
        a.tab_mut().dir = r"\\server.invalid\share\folder".into();
        assert_eq!(a.tab().shell_launch().dir, default);
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn check_command_views(mut check: impl FnMut(&App)) {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let t = &mut a.tab_mut().term;
        *t = Terminal::new(12, 9, Default::default());
        for _ in 0..2 {
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07long output wraps\r\n\x1b]133;D;1\x07\r\n");
        }
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07go\r\n\x1b]133;C\x07ok\r\nmore");
        let selected = t.commands().back().unwrap().prompt;
        check(&a);
        a.tab_mut().selected = Some(selected);
        a.hover = Target::More(7);
        check(&a);
        a.scroll(false, 2);
        assert!(!a.tab().history.rows.is_empty());
        check(&a);
        a.scroll(false, -2);
        tx.send(Output::from_bytes(
            b"\x1b[?2026h\x1b]133;D;1\x07\r\nnew\r\n",
        ))
        .unwrap();
        a.output_event(false, |_| true);
        assert!(a.holding_frame());
        check(&a);
    }

    #[test]
    fn painted_blocks_match_hit_testing_across_wrapped_history_and_prompt_gaps() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(12, 9, Default::default());
        let check = |a: &App| {
            let rows = a.tab().term.rows();
            let expected: Vec<_> = (0..rows).map(|i| a.block_at(i).map(|b| b.prompt)).collect();
            assert_eq!(
                a.visible_blocks()
                    .map(|b| b.map(|b| b.prompt))
                    .collect::<Vec<_>>(),
                expected
            );
            for start in 0..=rows {
                let guides = a.blocks_in(start..rows).map(|b| b.map(|b| b.prompt));
                assert!(guides.eq(expected[start..].iter().copied()), "row {start}");
            }
        };
        for _ in 0..12 {
            a.tab_mut().term.feed("\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x0712345678901日本語\r\n\x1b]133;D;0\x07\r\n\r\n".as_bytes());
        }
        check(&a);
        for delta in [1, 3, 4, 1, 8, -5, -2, -30] {
            a.scroll(false, delta);
            check(&a);
        }
        a.tab_mut().term.feed(b"\x1b[?1049h");
        check(&a);
        assert!(a.visible_blocks().all(|b| b.is_none()));
        a.tab_mut().term.feed(b"\x1b[?1049l");
        check(&a);
    }

    #[test]
    fn expired_commands_are_skipped_for_the_rest_of_the_frame() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        for _ in 0..1025 {
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07done\r\n\x1b]133;D;0\x07");
        }
        assert_eq!(t.commands().len(), 1024);
        t.feed(&b"\r\n".repeat(t.rows()));
        let tab = a.tab();
        let mut expired = 0;
        for (row, pos) in tab.term.row_starts().enumerate() {
            assert!(tab.block_on_row(row, pos, &mut expired).is_none());
            assert_eq!(expired, 1024);
        }
        let selected = tab.term.commands()[987].prompt;
        a.tab_mut().selected = Some(selected);
        assert_eq!(a.block().unwrap().prompt, selected);
        a.block_step(true);
        assert_eq!(
            a.block().unwrap().prompt,
            a.tab().term.commands()[986].prompt
        );
    }

    #[test]
    fn pinned_actions_target_the_visible_output_even_when_a_new_command_has_finished() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(32, 5, Default::default());
        let first = "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight";
        let feed = |a: &mut App, name: &str, output: &str| {
            a.tab_mut().term.feed(format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{name} --option\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07"
            ).as_bytes());
            a.sync_output();
        };
        feed(&mut a, "first", first);
        assert_eq!(a.pinned_name(), Some("first"));
        feed(&mut a, "second", "short");
        assert_eq!(a.copy_part(Part::Output), "short");
        let button = |a: &App, target| {
            let (x, w, _, _) = a.pinned_actions().find(|b| b.3 == target).unwrap();
            assert!(x >= PINNED_X && x + w < a.width - CONTROLS);
            let center = x + w / 2;
            assert_eq!(a.hit(center, BAR / 2), target);
            center
        };
        a.scroll(false, 2);
        let output = button(&a, Target::PinnedOutput);
        assert_eq!(a.click(output, BAR / 2), Action::Copy(Part::Output));
        assert_eq!(a.copy_part(Part::Output), first.replace("\r\n", "\n"));
        let menu = button(&a, Target::PinnedMenu);
        a.click(menu, BAR / 2);
        assert!(a.menu.is_some());
        assert_eq!(a.copy_part(Part::Command), "$ first --option");
        a.escape();
        let filter = button(&a, Target::PinnedFilter);
        a.click(filter, BAR / 2);
        assert!(a.filtering());
        assert!(a.pinned_name().is_none());
        a.write("three");
        assert_eq!(a.copy(), "three");
        a.escape();
        a.width = 580;
        a.font.size = 18;
        a.changes.value = Some(crate::changes::Repository {
            name: "repo".into(),
            host: None,
            branch: "main".into(),
            changes: Some(Default::default()),
        });
        button(&a, Target::PinnedMenu);
        button(&a, Target::PinnedOutput);
        a.width = 520;
        button(&a, Target::PinnedMenu);
        button(&a, Target::PinnedOutput);
        button(&a, Target::PinnedFilter);
        a.scroll(false, 100);
        assert!(a.pinned_name().is_none());
        a.scroll(false, -1);
        assert_eq!(a.pinned_name(), Some("first"));
        a.select_tab(0);
        assert_eq!(a.pinned_actions().count(), 0);
        a.select_tab(1);
        assert_eq!(a.pinned_name(), Some("first"));
        a.tab_mut().term.feed(b"\x1b[?1049h");
        a.sync_output();
        assert!(a.pinned_name().is_none());
    }

    #[test]
    fn pinned_actions_follow_wrapping_and_recheck_the_page_after_resize() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(10, 4, Default::default());
        let text = "日本語".repeat(8);
        a.tab_mut().term.feed(
            format!("\x1b]133;A\x07$ \x1b]133;B\x07show\r\n\x1b]133;C\x07{text}\r\n").as_bytes(),
        );
        a.sync_output();
        assert_eq!(a.pinned_name(), Some("show"));
        a.tab_mut().term.feed(b"\x1b]133;D;0\x07");
        a.sync_output();
        assert_eq!(a.pinned_name(), Some("show"));
        a.resize(1000, 600);
        assert_eq!(a.pinned_name(), None);
    }

    #[test]
    fn focus_reports_follow_the_active_terminal_only_when_requested() {
        let mut a = app();
        let listen = |tab: &mut Tab| {
            let (input, keys) = std::sync::mpsc::channel();
            let (_, output) = std::sync::mpsc::channel();
            tab.shell = Some(Shell::mock(input, output));
            keys
        };
        let main = listen(a.tab_mut());
        let other = listen(&mut a.spaces[1].tabs[0]);
        a.select_tab(1);
        a.set_focused(false);
        a.set_focused(true);
        assert!(main.try_recv().is_err());
        a.tab_mut().term.feed(b"\x1b[?1004h");
        a.spaces[1].tabs[0].term.feed(b"\x1b[?1004h");
        a.select_tab(1);
        assert!(main.try_recv().is_err());
        a.select(1);
        let report = |keys: &std::sync::mpsc::Receiver<Input>, expected: &[u8]| {
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(bytes.as_slice(), expected);
            assert!(keys.try_recv().is_err());
        };
        report(&main, b"\x1b[O");
        report(&other, b"\x1b[I");
        a.set_focused(false);
        a.set_focused(false);
        report(&other, b"\x1b[O");
        a.select(0);
        assert!(main.try_recv().is_err());
        a.set_focused(true);
        a.set_focused(true);
        report(&main, b"\x1b[I");
        a.tab_mut().term.feed(b"\x1b[?1004l");
        a.select_tab(0);
        assert!(main.try_recv().is_err());
    }

    #[test]
    fn short_replies_reach_the_queue_inline_before_the_next_key() {
        let mut a = app();
        let tab = &mut a.spaces[0].tabs[0];
        let (input, keys) = std::sync::mpsc::channel();
        let (_tx, output) = std::sync::mpsc::channel();
        tab.shell = Some(Shell::mock(input, output));
        tab.feed_output(b"\x1b[?2033h");
        tab.set_visible(true);
        assert_eq!(tab.feed_segment(b"\x1b[6n"), 4);
        tab.send(Input::Write(PtyBytes::copy(b"K")));
        for expected in [
            b"\x1b[?999;2n".as_slice(),
            b"\x1b[?999;1n",
            b"\x1b[1;1R",
            b"K",
        ] {
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!()
            };
            assert!(matches!(bytes, PtyBytes::Inline { .. }));
            assert_eq!(bytes.as_slice(), expected);
        }
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn invisible_windows_answer_queries_without_display_work_and_restore_pinned_actions() {
        let mut a = app();
        let (tx, output) = std::sync::mpsc::channel();
        let (input, keys) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut().term = Terminal::new(20, 3, Default::default());
        tx.send(Output::from_bytes(b"\x1b[?2026h")).unwrap();
        a.output_event(false, |_| true);
        assert!(a.presentation.held());
        a.change_visibility(false);
        assert!(!a.presentation.held());
        tx.send(Output::from_bytes(
            b"\x1b[?2026h\x1b]133;A\x07$ \x1b]133;B\x07show\r\n\x1b]133;C\x07one\r\ntwo\r\nthree\r\nfour\x1b[6n"
        )).unwrap();
        assert!(!a.output_event(false, |_| panic!()));
        assert!(!a.presentation.held());
        assert!(!a.output_event(true, |_| panic!()));
        assert_eq!(a.pinned_name(), None);
        assert!(!a.tab().unread);
        let Input::Write(reply) = keys.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(reply.as_slice(), b"\x1b[3;5R");
        a.change_visibility(true);
        assert!(!a.tab().term.modes().sync_output);
        assert_eq!(a.pinned_name(), Some("show"));
        assert_eq!(a.tab().term.row_text(2), "four");
    }

    #[test]
    fn large_filter_wakes_only_until_the_visible_search_finishes() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed(&b"one\r\ntwo\r\n".repeat(5000));
        t.feed(b"last\r\n\x1b]133;D;0\x07");
        a.toggle_filter();
        assert!(a.filter_work() && a.wake_pending.load(Ordering::Acquire));
        a.tab_mut().term.feed(b"\x1b[?1049h\x1b[Hother");
        a.write("o");
        a.handle_wake();
        a.write("ne");
        assert_eq!(a.copy(), vec!["one"; 5000].join("\n"));
        a.select_tab(0);
        a.handle_wake();
        assert!(!a.wake_pending.load(Ordering::Acquire));
        a.select_tab(1);
        for _ in 0..16 {
            if !a.wake_pending.load(Ordering::Acquire) {
                break;
            }
            a.handle_wake();
        }
        assert!(!a.filter_work() && !a.wake_pending.load(Ordering::Acquire));
        let f = a.tab().filter.as_ref().unwrap();
        assert_eq!((f.matched(), f.total()), (5000, 10001));
        assert_eq!(f.visible_rows(1).next(), Some("one"));
        a.write("more");
        assert!(a.filter_work());
        a.tab_mut().term.feed(b"\x1b[?1049l");
        assert!(a.escape());
        a.handle_wake();
        assert!(!a.filtering() && !a.wake_pending.load(Ordering::Acquire));
        assert_eq!(
            a.copy_part(Part::Output),
            "one\ntwo\n".repeat(5000) + "last"
        );
    }

    #[test]
    fn hidden_streaming_filter_catches_up_after_returning_from_the_alternate_screen() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07first\r\n");
        a.toggle_filter();
        a.change_visibility(false);
        tx.send(Output::from_bytes(
            b"last\r\n\x1b]133;D;0\x07\x1b[?1049hother",
        ))
        .unwrap();
        assert!(!a.handle_wake());
        assert!(a.tab().filter.as_ref().unwrap().pending);
        a.change_visibility(true);
        assert_eq!(a.copy(), "first");
        tx.send(Output::from_bytes(b"\x1b[?1049l")).unwrap();
        assert!(a.handle_wake());
        assert!(!a.tab().filter.as_ref().unwrap().pending);
        assert_eq!(a.copy(), "first\nlast");
    }

    #[test]
    fn background_filter_catches_up_on_selection_even_after_the_command_ends() {
        let mut a = app();
        let (tx, output) = std::sync::mpsc::channel();
        let (input, _) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07first\r\n");
        a.toggle_filter();
        a.select_tab(0);
        tx.send(Output::from_bytes(b"last\r\n\x1b]133;D;0\x07other"))
            .unwrap();
        a.handle_wake();
        let f = a.workspace().tabs[1].filter.as_ref().unwrap();
        assert!(f.pending);
        assert_eq!(f.result(), "first");
        a.select_tab(1);
        assert!(!a.tab().filter.as_ref().unwrap().pending);
        assert_eq!(a.copy(), "first\nlast");
    }

    #[test]
    fn a_short_command_keeps_the_titlebar_free() {
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
        a.sync_output();
        assert_eq!(a.pinned_actions().count(), 0);
        assert_eq!(a.hit(a.width - CONTROLS - 60, BAR / 2), Target::Caption);
        a.tab_mut().term.feed(&b"later\r\n".repeat(18));
        a.sync_output();
        assert_eq!(a.tab().term.row_text(0), "ok");
        assert_eq!(a.pinned_actions().count(), 0);
    }

    #[test]
    fn ordinary_typing_requests_one_paint_per_echo_and_none_before_it() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let mut paints = 0;
        for i in 1..=30 {
            paints += usize::from(a.write("a"));
            assert_eq!(paints, i - 1);
            tx.send(Output::from_bytes(b"a")).unwrap();
            paints += usize::from(a.output_event(false, |_| panic!("not synchronized")));
            assert_eq!(paints, i);
        }
        assert!(!a.send_key(TerminalKey::Enter, KeyModifiers::default()));
        a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 2)));
        assert!(a.send_key(TerminalKey::Cursor('D'), KeyModifiers::default()));
        assert!(a.selection.is_none());
        a.tab_mut().selected = Some(TextPos { line: 0, cell: 0 });
        assert!(a.write("日"));
        assert!(a.tab().selected.is_none());
        assert!(!a.write("本"));
    }

    #[test]
    fn typing_returns_to_live_output_and_sends_cursor_keys_without_a_heap_buffer() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (_, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut().term.feed(&b"row\r\n".repeat(50));
        a.scroll(false, 1);
        assert!(!a.tab().history.rows.is_empty());
        assert!(a.write("日本"));
        assert!(a.tab().history.rows.is_empty());
        assert!(!a.send_key(TerminalKey::Cursor('C'), KeyModifiers::default()));
        a.tab_mut().term.feed(b"\x1b[?1h");
        a.send_key(TerminalKey::Cursor('A'), KeyModifiers::default());
        for expected in ["日本", "\x1b[C", "\x1bOA"] {
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!()
            };
            assert!(matches!(bytes, PtyBytes::Inline { .. }));
            assert_eq!(bytes.as_slice(), expected.as_bytes());
        }
    }

    #[test]
    fn modified_cursor_keys_keep_their_modifiers_in_both_cursor_modes() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (_, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        let shift = KeyModifiers {
            shift: true,
            ..Default::default()
        };
        let alt = KeyModifiers {
            alt: true,
            ..Default::default()
        };
        let ctrl = KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        let all = KeyModifiers {
            shift: true,
            alt: true,
            ctrl: true,
        };
        for mode in [b"\x1b[?1l", b"\x1b[?1h"] {
            a.tab_mut().term.feed(mode);
            for (code, mods, expected) in [
                ('D', shift, b"\x1b[1;2D"),
                ('C', shift, b"\x1b[1;2C"),
                ('A', alt, b"\x1b[1;3A"),
                ('B', alt, b"\x1b[1;3B"),
                ('H', ctrl, b"\x1b[1;5H"),
                ('F', all, b"\x1b[1;8F"),
            ] {
                a.send_key(TerminalKey::Cursor(code), mods);
                let Input::Write(bytes) = keys.try_recv().unwrap() else {
                    panic!()
                };
                assert!(matches!(bytes, PtyBytes::Inline { .. }));
                assert_eq!(bytes.as_slice(), expected);
            }
        }
    }

    #[test]
    fn restoring_private_modes_updates_paste_and_cursor_visibility() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (_, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.tab_mut()
            .term
            .feed(b"\x1b[?2004h\x1b[?2004;25s\x1b[?2004;25l");
        assert!(a.display_cursor().1.is_none());
        a.paste("one");
        let Input::Write(bytes) = keys.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(bytes.as_slice(), b"one");
        a.tab_mut().term.feed(b"\x1b[?2004;25r");
        assert!(a.display_cursor().1.is_some());
        a.paste("one\ntwo");
        let Input::Write(bytes) = keys.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(bytes.as_slice(), b"\x1b[200~one\rtwo\x1b[201~");
    }

    #[test]
    fn paste_normalizes_newlines_once_and_never_injects_an_end_marker() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (_, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        for bracketed in [false, true] {
            if bracketed {
                a.tab_mut().term.feed(b"\x1b[?2004h");
            }
            a.paste("\0\x03\x1b\x7f\u{9b}");
            assert!(keys.try_recv().is_err());
            let result = a.paste("日\r\n本\n語\r\r\n\x1b[201~\0tail\t\x03\x04\x08\x7f\u{9b}👩‍💻");
            if !bracketed {
                assert!(keys.try_recv().is_err());
                let PasteResult::Confirm(pending) = result else {
                    panic!()
                };
                pending.accept(&mut a);
            }
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!()
            };
            let body = "日\r本\r語\r\r[201~tail\t👩‍💻";
            if bracketed {
                assert_eq!(
                    bytes.as_slice(),
                    format!("\x1b[200~{body}\x1b[201~").as_bytes()
                );
            } else {
                assert_eq!(bytes.as_slice(), body.as_bytes());
            }
            assert!(keys.try_recv().is_err());
        }
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07");
        a.toggle_filter();
        a.paste("a\nb\0👩‍💻");
        a.write(b"\x7f");
        assert_eq!(a.tab().filter.as_ref().unwrap().query(), "ab");
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn pasting_an_image_only_reports_the_paste_to_apps_that_asked_for_it() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (_, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        assert!(!a.paste_image());
        assert!(keys.try_recv().is_err());
        a.tab_mut().term.feed(b"\x1b[?2004h");
        assert!(a.paste_image());
        #[cfg(target_os = "macos")]
        {
            let Input::Write(bytes) = keys.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(bytes.as_slice(), b"\x1b[200~\x1b[201~");
        }
        // The input thread picks one of the two after it has looked at the console.
        #[cfg(windows)]
        for (mode, claude, other) in [
            ("", "\x1bv", "\x16"),
            ("\x1b[>1u", "\x1b[118;3u", "\x1b[118;5u"),
        ] {
            if !mode.is_empty() {
                a.tab_mut().term.feed(mode.as_bytes());
                assert!(a.paste_image());
            }
            let Input::PasteImage(image) = keys.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(image[0].as_slice(), claude.as_bytes());
            assert_eq!(image[1].as_slice(), other.as_bytes());
        }
        a.settings = true;
        assert!(!a.paste_image());
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn paste_never_submits_a_single_line_or_sends_after_a_target_change() {
        let mut a = app();
        let (tx, input) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(tx, std::sync::mpsc::channel().1));
        for end in ["\n", "\r", "\r\n", "\n\x03"] {
            a.paste(&format!("test{end}"));
            let Input::Write(bytes) = input.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(bytes.as_slice(), b"test");
        }
        let PasteResult::Confirm(pending) = a.paste("one\r\ntwo") else {
            panic!()
        };
        a.tab_mut().id += 1;
        pending.accept(&mut a);
        assert!(input.try_recv().is_err());
        let PasteResult::Confirm(pending) = a.paste("one\ntwo") else {
            panic!()
        };
        a.tab_mut().term.feed(b"\x1b[?2004h");
        pending.accept(&mut a);
        assert!(input.try_recv().is_err());
        a.paste("one\r\ntwo\n");
        let Input::Write(bytes) = input.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(bytes.as_slice(), b"\x1b[200~one\rtwo\r\x1b[201~");
    }

    #[test]
    fn scrollback_preserves_styled_clusters_and_hidden_cells() {
        use crate::paint::{Canvas, Font, UiIcon, draw};
        #[derive(Default)]
        struct Row(Vec<(i32, u32, bool, String)>);
        impl Canvas for Row {
            fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
            fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
            fn text_width(&self, _: Font, text: &str) -> i32 {
                text.len() as i32
            }
            fn text(&mut self, x: i32, y: i32, font: Font, fg: u32, text: &str) {
                if y == TOP && matches!(font, Font::Bold | Font::Mono) {
                    self.0
                        .push((x, fg, matches!(font, Font::Bold), text.to_owned()));
                }
            }
        }
        let mut a = app();
        a.tab_mut().term = Terminal::new(20, 3, Default::default());
        a.tab_mut()
            .term
            .feed("\x1b[1;31me\u{301}東\x1b[0;8mX\x1b[0mZ".as_bytes());
        let mut before = Row::default();
        draw(&a, &mut before);
        assert_eq!(before.0.len(), 3);
        assert_eq!(before.0[0].3, "e\u{301}");
        assert!(before.0[0].2);
        assert_eq!(before.0[1].3, "東");
        assert_eq!(before.0[2].3, "Z");
        assert_ne!(before.0[0].1, before.0[2].1);
        a.tab_mut().term.feed(b"\r\n1\r\n2\r\n3");
        a.scroll(false, 1);
        let mut after = Row::default();
        draw(&a, &mut after);
        assert_eq!(before.0, after.0);
    }

    #[test]
    fn scroll_is_anchored_during_output_and_releases_history_on_return() {
        let mut a = app();
        let tab = a.tab_mut();
        tab.term = Terminal::new(12, 4, Default::default());
        for i in 0..12 {
            tab.term.feed(format!("line {i}\r\n").as_bytes());
        }
        a.scroll(false, 500);
        assert_eq!(a.tab().history.row_text(0), "line 0");
        a.scroll(false, -1);
        assert_eq!(a.tab().history.row_text(0), "line 1");
        a.scroll(false, -7);
        assert_eq!(a.tab().history.rows.len(), 1);
        assert_eq!(a.tab().history.row_text(0), "line 8");
        let (tx, output) = std::sync::mpsc::channel();
        let (input, _) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        tx.send(Output::from_bytes(b"line 12\r\nline 13\r\n"))
            .unwrap();
        a.handle_wake();
        assert_eq!(a.tab().history.rows.len(), 3);
        assert_eq!(a.tab().history.row_text(0), "line 8");
        assert_eq!(a.tab().history.row_text(2), "line 10");
        assert_eq!(a.tab().term.row_text(0), "line 11");
        let x = a.width - 20;
        let y = a.height - 12;
        assert_eq!(a.hit(x, y), Target::Latest);
        a.click(x, y);
        assert_eq!(a.tab().history.text.capacity(), 0);
        assert_ne!(a.hit(x, y), Target::Latest);
        a.scroll(false, 2);
        tx.send(Output::from_bytes(b"\x1b[?1049h")).unwrap();
        a.handle_wake();
        assert!(a.tab().history.rows.is_empty());
    }
    #[test]
    fn precise_wheel_accumulates_fractional_rows_and_resets_on_direction_change() {
        let mut a = app();
        a.tab_mut().term.feed(&b"line\r\n".repeat(40));
        assert!(!a.wheel(false, 0.5));
        assert!(a.wheel(false, 2.75));
        assert_eq!(a.tab().history.rows.len(), 3);
        assert!(!a.wheel(false, -0.5));
        assert!(a.wheel(false, -0.5));
        assert_eq!(a.tab().history.rows.len(), 2);
        assert!(!a.wheel(true, 0.5));
        assert!(!a.wheel(false, 0.5));
        assert!(a.wheel(false, -2.0));
        assert!(a.tab().history.rows.is_empty());
    }
    #[test]
    fn a_wheel_reports_only_visible_changes() {
        let mut a = app();
        a.tab_mut().term.feed(&b"word\r\n".repeat(40));
        // 最新の行より下にも、履歴の先頭より上にも動かない。
        assert!(!a.wheel(false, -1.));
        assert!(a.wheel(false, 500.));
        assert!(!a.wheel(false, 1.));
        assert!(a.wheel(false, -500.));
        // 動かなくても、選択は解く。
        a.click_count(a.left() + PAD + 1, TOP + 1, 2);
        a.finish_selection();
        assert!(a.wheel(false, -1.) && a.selection.is_none());
        assert!(!a.wheel(false, -1.));
        a.tab_mut().term.feed(b"\x1b[?1049h");
        assert!(!a.wheel(false, 1.) && !a.wheel(false, -1.));
        a.tab_mut().term.feed(b"\x1b[?1049l");

        // 絞り込みの結果。
        let mut output = String::from("\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        (0..60).for_each(|n| output += &format!("{n}\r\n"));
        a.tab_mut().term.feed(output.as_bytes());
        a.toggle_filter();
        assert!(a.filtering() && !a.wheel(false, 1.));
        assert!(a.wheel(false, -1.) && a.wheel(false, -500.));
        assert!(!a.wheel(false, -1.));
        a.toggle_filter();

        // 全部見えているサイドバーと、1 つだけ隠れているサイドバー。
        assert!(!a.wheel(true, -1.));
        while a.spaces.len() <= a.visible() {
            a.spaces.push(app().spaces.remove(0));
        }
        assert!(!a.wheel(true, 1.) && a.wheel(true, -1.));
        assert!(!a.wheel(true, -1.));

        // 設定には動くものが無い。書体の一覧は、動いたときだけ強調を消す。
        a.open_settings();
        assert!(!a.wheel(false, -1.) && !a.wheel(true, 1.));
        a.font.menu = Some(Box::new(preferences::FontMenu {
            target: FontTarget::Latin,
            list: vec!["Mono".into(); 30],
            query: String::new(),
            results: (0..30).collect(),
            first: 0,
            active: 0,
        }));
        a.hover = Target::Family(2);
        assert!(!a.wheel(false, 1.) && a.hover == Target::Family(2));
        assert!(a.wheel(false, -1.) && a.hover == Target::None);
        assert!(a.wheel(false, -500.) && !a.wheel(false, -1.));
        a.font.menu = None;
        a.open_settings();

        // 名前の変更には動くものが無く、絵文字の一覧は動く。
        assert!(a.begin_rename(Target::Workspace(0)));
        assert!(!a.wheel(false, -1.));
        a.rename.as_mut().unwrap().picker = Some(Box::new(crate::emoji::Picker::new("")));
        assert!(!a.wheel(false, 1.) && a.wheel(false, -1.));
        assert!(a.wheel(false, -500.) && !a.wheel(false, -1.));
    }
    #[test]
    fn scrolling_back_in_a_wrapped_line_loads_only_the_display_pass() {
        let mut a = app();
        let t = a.tab_mut();
        t.term = Terminal::new(
            80,
            40,
            HistoryConfig {
                block_bytes: 4096,
                keep_raw: 0,
                cache_blocks: 0,
                ..Default::default()
            },
        );
        t.term.feed("あ".repeat(8000).as_bytes());
        t.term.feed(b"\r\n");
        t.term.feed(&b"B\r\n".repeat(39));
        t.scroll(40);
        assert_eq!(t.history.rows[0].row, 160);
        // キャッシュを無効にし、行数を調べるためだけの再展開も検出する。
        let before = t.term.history().stats().unpacked;
        t.scroll(1);
        assert_eq!(t.term.history().stats().unpacked - before, 1);
        assert_eq!(t.history.rows.len(), 40);
        assert_eq!(t.history.rows[0].row, 159);
        assert_eq!(t.history.rows[39].row, 198);
        let (start, end) = (t.pos((0, 0)), t.pos((39, 80)));
        assert_eq!(t.term.extract_text(start, end), "あ".repeat(1600));
        t.scroll(-1);
        assert_eq!(t.history.rows[0].row, 160);
    }

    #[test]
    fn scrolling_back_preserves_styled_padding_and_clamps_stale_rows() {
        let mut a = app();
        let t = a.tab_mut();
        t.term = Terminal::new(9, 3, Default::default());
        t.term.feed(b"\x1b[31m");
        t.term.feed("あ".repeat(48).as_bytes());
        t.term.feed("e\u{301}\x1b[0m\r\n\r\nx\r\ny".as_bytes());
        t.scroll(2);
        assert!(t.history.rows[0].pad);
        for width in [9, 24] {
            // 幅の変更直後で、表示中の行番号がまだ古い場合も含める。
            if width != t.term.cols() {
                t.term.resize(width, 3);
            }
            let top = t.history.rows[0];
            let from = ViewPos {
                line: top.line,
                row: top.row,
            };
            let hist = t.term.history_mut();
            let expected = hist.seek_back(from, width as u16, 1);
            let mut view = ViewRows::new();
            hist.rows_forward(expected, width as u16, 3, &mut view);
            t.scroll(1);
            assert_eq!(t.history.rows, view.rows);
            assert_eq!(t.history.text, view.text);
            assert_eq!(t.history.spans, view.spans);
        }
        t.term.history_mut().discard_oldest_block();
        t.scroll(1);
        assert!(t.history.rows.is_empty());
    }

    #[test]
    fn rewrap_preserves_the_first_visible_cell() {
        let mut a = app();
        let t = a.tab_mut();
        t.term = Terminal::new(8, 3, Default::default());
        t.term
            .feed(b"0123456789abcdefghijklmnopqrst\r\n1\r\n2\r\n3\r\n4\r\n5");
        t.scroll(5);
        let old = t.history.rows[0];
        assert!(old.cell_start > 0);
        t.term.resize(13, 3);
        t.scroll(0);
        let new = t.history.rows[0];
        assert_eq!(old.line, new.line);
        assert!(
            new.cell_start <= old.cell_start
                && old.cell_start < new.cell_start + u32::from(new.cells)
        );
        for cols in [7, 9, 11, 10, 8] {
            t.term.resize(cols, 3);
            t.scroll(0);
        }
        assert_eq!(t.history.rows[0], old);
        t.scroll(1);
        let moved = t.history.rows[0];
        assert_ne!(moved.cell_start, old.cell_start);
        for cols in [13, 4, 8] {
            t.term.resize(cols, 3);
            t.scroll(0);
        }
        assert_eq!(t.history.rows[0], moved);
    }
    pub(crate) fn connect_output(tab: &mut Tab) -> std::sync::mpsc::Sender<Output> {
        let (tx, output) = std::sync::mpsc::channel();
        let (input, _) = std::sync::mpsc::channel();
        tab.shell = Some(Shell::mock(input, output));
        tx
    }

    #[test]
    fn bells_repaint_once_per_tab_without_focus_changes_or_unread_output() {
        let mut a = app();
        let fg = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        for tx in [&fg, &bg, &other] {
            for i in 0..64 {
                a.chrome_dirty = false;
                tx.send(Output::from_bytes(b"\x07\x07")).unwrap();
                assert_eq!(a.drain_output(Some(Duration::MAX)), i == 0);
                assert_eq!(a.chrome_dirty, i == 0);
            }
            assert_eq!((a.current, a.workspace().active), (0, 1));
        }
        for tab in a.spaces.iter().flat_map(|ws| &ws.tabs) {
            assert!(tab.term.has_bell());
            assert!(!tab.unread);
        }
        a.select_tab(1);
        assert!(!a.tab().term.has_bell());
        assert!(a.spaces[0].tabs[0].term.has_bell());
        bg.send(Output::from_bytes(b"next")).unwrap();
        assert!(a.drain_output(Some(Duration::MAX)));
        assert!(a.spaces[0].tabs[0].unread);
        a.select(1);
        assert!(!a.tab().term.has_bell());
        a.select(0);
        assert!(a.workspace().tabs[0].term.has_bell());
        a.select_tab(0);
        assert!(!a.tab().term.has_bell());
        assert!(!a.tab().unread);
    }

    #[test]
    fn split_osc_and_bells_mixed_with_output_only_mark_the_sender() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        for &byte in b"\x1b]0;Title\x07" {
            bg.send(Output::from_bytes(&[byte])).unwrap();
            a.drain_output(None);
            assert!(!a.workspace().tabs[0].term.has_bell());
        }
        bg.send(Output::from_bytes(b"A\x07B")).unwrap();
        assert!(a.drain_output(None));
        let tab = &a.workspace().tabs[0];
        assert!(tab.unread && tab.term.has_bell());
        assert_eq!(tab.term.row_text(0), "AB");
        assert!(!a.tab().term.has_bell());
        assert!(!a.spaces[1].tabs[0].term.has_bell());
    }

    #[test]
    fn heavy_output_yields_at_a_chunk_boundary_and_preserves_queued_exit() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        for n in 0..9 {
            let mut chunk = vec![0x7f; 16384];
            chunk[0] = b'a' + n;
            tx.send(Output::Data(PtyBytes::Owned(chunk))).unwrap();
        }
        tx.send(Output::End("done".into())).unwrap();
        other.send(Output::from_bytes(b"other")).unwrap();
        assert!(a.drain_output(Some(Duration::MAX)));
        #[cfg(target_os = "macos")]
        {
            assert_eq!(a.tab().term.row_text(0), "abcd");
            assert!(a.tab().status.is_none());
            assert_eq!(a.spaces[1].tabs[0].term.row_text(0), "other");
            assert!(a.wake_pending.load(Ordering::Acquire));
            assert!(a.drain_output(Some(Duration::MAX)));
        }
        assert_eq!(a.tab().term.row_text(0), "abcdefgh");
        assert!(a.tab().status.is_none());
        assert_eq!(a.spaces[1].tabs[0].term.row_text(0), "other");
        assert!(a.wake_pending.load(Ordering::Acquire));
        assert!(a.drain_output(Some(Duration::MAX)));
        assert_eq!(a.tab().term.row_text(0), "abcdefghi");
        assert_eq!(a.tab().status.as_deref(), Some("done"));
    }

    #[test]
    fn expired_slices_always_advance_foreground_and_rotate_across_workspaces() {
        let mut a = app();
        let left = connect_output(&mut a.spaces[0].tabs[0]);
        let right = connect_output(&mut a.spaces[1].tabs[0]);
        let active = connect_output(a.tab_mut());
        for tx in [active, left, right] {
            for c in b"abc" {
                tx.send(Output::from_bytes(&[*c])).unwrap();
            }
        }
        for (fg, left, right) in [("a", "a", ""), ("ab", "a", "a"), ("abc", "ab", "a")] {
            assert!(a.drain_output(Some(Duration::ZERO)));
            assert_eq!(a.tab().term.row_text(0), fg);
            assert_eq!(a.spaces[0].tabs[0].term.row_text(0), left);
            assert_eq!(a.spaces[1].tabs[0].term.row_text(0), right);
            assert!(a.wake_pending.load(Ordering::Acquire));
        }
        // 次の候補を含むワークスペースがなくなっても残りの出力を回収する。
        a.spaces.pop();
        a.drain_output(Some(Duration::ZERO));
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "abc");
    }

    #[test]
    fn only_visible_foreground_responses_get_input_priority() {
        let mut a = app();
        let active = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        assert!(!a.write("x"));
        bg.send(Output::from_bytes(b"unread")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.input_response);
        active.send(Output::from_bytes(b"x")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(a.input_response);
        active.send(Output::from_bytes(b"stream")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.input_response);
        assert!(a.input_follow_up);
        bg.send(Output::from_bytes(b"more")).unwrap();
        a.output_event(false, |_| panic!());
        assert!(!a.input_follow_up);

        // Nothing appears while a frame is held. Its release answers the key.
        assert!(!a.write("y"));
        active.send(Output::from_bytes(b"\x1b[?2026h")).unwrap();
        assert!(!a.output_event(false, |_| true));
        assert!(!a.input_response);
        active.send(Output::from_bytes(b"partial")).unwrap();
        assert!(!a.output_event(false, |_| panic!()));
        assert!(!a.input_response);
        active.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(a.input_response);

        // So does the text that arrives after a title or a progress report.
        assert!(!a.write("z"));
        for status in [b"\x1b]0;busy\x07".as_slice(), b"\x1b]9;4;1;50\x07"] {
            active.send(Output::from_bytes(status)).unwrap();
            a.output_event(false, |_| true);
            assert!(!a.input_response && !a.input_follow_up);
        }
        active.send(Output::from_bytes(b"z")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(a.input_response);
    }

    #[test]
    fn a_hold_after_the_first_response_keeps_the_rest_quick() {
        let mut a = app();
        let active = connect_output(a.tab_mut());
        a.write("x");
        active.send(Output::from_bytes(b"\x1b[?25l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(a.input_response);
        active.send(Output::from_bytes(b"\x1b[?2026hx")).unwrap();
        a.output_event(false, |_| true);
        assert!(!a.input_response && !a.input_follow_up);
        a.follow_until = Some(Instant::now() + Duration::from_secs(60));
        active.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.input_response && a.input_follow_up);
        // Output that no key asked for keeps the display interval.
        a.follow_until = None;
        active.send(Output::from_bytes(b"\x1b[?2026hmore")).unwrap();
        a.output_event(false, |_| true);
        active.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.input_response && !a.input_follow_up);
    }
    #[test]
    fn input_follow_ups_end_on_timeout_backlog_switch_or_hide() {
        let mut a = app();
        let active = connect_output(a.tab_mut());
        for stop in 0..4 {
            a.write("x");
            active.send(Output::from_bytes(b"\x1b[?25l")).unwrap();
            a.handle_wake();
            assert!(a.input_response);
            match stop {
                0 => a.follow_until = Some(Instant::now()),
                1 => {
                    active.send(Output::from_bytes(b"busy")).unwrap();
                    a.drain_output(Some(Duration::ZERO));
                    assert!(!a.input_follow_up);
                }
                2 => {
                    let original = a.workspace().active;
                    a.select_tab(0);
                    a.select_tab(original);
                }
                _ => {
                    a.change_visibility(false);
                    a.change_visibility(true);
                }
            }
            active.send(Output::from_bytes(b"x\x1b[?25h")).unwrap();
            a.handle_wake();
            assert!(!a.input_response && !a.input_follow_up);
        }
    }

    #[test]
    fn a_key_limits_background_work_until_the_first_foreground_packet() {
        let mut a = app();
        let active = connect_output(a.tab_mut());
        let left = connect_output(&mut a.spaces[0].tabs[0]);
        let right = connect_output(&mut a.spaces[1].tabs[0]);
        for tx in [left, right] {
            for byte in b"abcdefghij" {
                tx.send(Output::from_bytes(&[*byte])).unwrap();
            }
            tx.send(Output::End("done".into())).unwrap();
        }
        a.write("x");
        // 最初の通知は背面の出力。前面からはまだ返っていない。
        assert!(a.drain_output(Some(Duration::MAX)));
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "abcd");
        assert!(a.wake_pending.load(Ordering::Acquire));
        active.send(Output::from_bytes(b"x")).unwrap();
        assert!(a.drain_output(Some(Duration::MAX)));
        assert_eq!(a.tab().term.row_text(0), "x");
        assert_eq!(a.spaces[1].tabs[0].term.row_text(0), "a");
        assert!(a.wake_pending.load(Ordering::Acquire));
        a.drain_output(Some(Duration::MAX));
        for tab in [&a.spaces[0].tabs[0], &a.spaces[1].tabs[0]] {
            assert_eq!(tab.term.row_text(0), "abcdefghij");
            assert_eq!(tab.status.as_deref(), Some("done"));
        }
    }

    #[test]
    fn a_silent_key_never_leaves_background_output_throttled() {
        let mut a = app();
        let _active = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        for i in 0..24 {
            let mut packet = vec![0x7f; 4096];
            packet[0] = b'a' + i;
            bg.send(Output::Data(PtyBytes::Owned(packet))).unwrap();
        }
        a.write("x");
        for i in 1..=8 {
            a.drain_output(Some(Duration::MAX));
            assert!(!a.input_response);
            assert_eq!(a.spaces[0].tabs[0].term.cursor(), (0, 2 * i));
            assert!(a.wake_pending.load(Ordering::Acquire));
        }
        a.drain_output(Some(Duration::MAX));
        assert_eq!(a.spaces[0].tabs[0].term.cursor(), (0, 24));
        assert!(!a.wake_pending.load(Ordering::Acquire));
    }

    #[test]
    fn repeated_keys_advance_all_background_queues_and_do_not_follow_tab_switches() {
        let mut a = app();
        let active = connect_output(a.tab_mut());
        let left = connect_output(&mut a.spaces[0].tabs[0]);
        let right = connect_output(&mut a.spaces[1].tabs[0]);
        for _ in 0..10 {
            for tx in [&active, &left, &right] {
                tx.send(Output::from_bytes(b"x")).unwrap();
            }
            a.write("x");
            a.drain_output(Some(Duration::MAX));
        }
        assert_eq!(a.tab().term.cursor(), (0, 10));
        assert_eq!(a.spaces[0].tabs[0].term.cursor(), (0, 5));
        assert_eq!(a.spaces[1].tabs[0].term.cursor(), (0, 5));
        a.write("y");
        a.select_tab(0);
        a.drain_output(Some(Duration::MAX));
        assert!(!a.input_response);
        assert_eq!(a.tab().term.cursor(), (0, 10));
        assert_eq!(a.spaces[1].tabs[0].term.cursor(), (0, 10));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn first_frame_waits_for_visible_output_and_keeps_the_queued_wake() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        assert!(!a.prepare_first_frame());
        tx.send(Output::from_bytes(b"\x1b[?2026hready")).unwrap();
        (a.wake)();
        assert!(!a.prepare_first_frame());
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.prepare_first_frame());
        assert_eq!(a.tab().term.row_text(0), "ready");
        assert!(a.wake_pending.load(Ordering::Acquire));
        tx.send(Output::from_bytes(b"!")).unwrap();
        assert!(a.handle_wake());
        assert_eq!(a.tab().term.row_text(0), "ready!");
    }

    #[test]
    fn external_reads_have_a_full_queue_per_tab_and_keep_the_ui_wake() {
        let mut a = app();
        for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
            let tx = connect_output(tab);
            for _ in 0..32 {
                tx.send(Output::from_bytes(b"x")).unwrap();
            }
        }
        a.write("x");
        (a.wake)();
        a.sync_output();
        for tab in a.spaces.iter().flat_map(|ws| &ws.tabs) {
            assert_eq!(tab.term.row_text(0), "x".repeat(32));
        }
        assert!(a.wake_pending.load(Ordering::Acquire));
    }

    #[test]
    fn output_bursts_share_one_wake_and_finish_without_repainting_unread_tabs() {
        use std::sync::atomic::AtomicUsize;
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let mut a = app_with_wake(Arc::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        }));
        // Git の結果通知は PTY の通知回数に含めない。
        a.changes = Tracker::new(Arc::new(|| {}));
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let fg = connect_output(a.tab_mut());
        for _ in 0..31 {
            bg.send(Output::from_bytes(b"x")).unwrap();
            (a.wake)();
        }
        fg.send(Output::from_bytes(b"input")).unwrap();
        (a.wake)();
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(a.drain_output(Some(Duration::MAX)));
        assert_eq!(a.tab().term.row_text(0), "input");
        assert!(a.spaces[0].tabs[0].unread);
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "x".repeat(16));
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert!(!a.drain_output(Some(Duration::MAX)));
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "x".repeat(31));
        fg.send(Output::End("Exit 0".into())).unwrap();
        (a.wake)();
        assert!(a.handle_wake());
        assert_eq!(a.tab().status.as_deref(), Some("Exit 0"));
        assert_eq!(count.load(Ordering::Relaxed), 3);
    }

    #[cfg(windows)]
    #[test]
    fn a_console_asks_for_another_wake_only_while_something_is_left() {
        let mut a = app();
        // Git の結果通知は、出力の残りと関係がない。
        a.changes = Tracker::new(Arc::new(|| {}));
        // 背面のタブが多いと、1 回の通知で受け取るのは 1 件ずつになる。
        let launch = a.tab().shell_launch();
        for _ in 0..20 {
            a.append_tab(launch.clone(), true);
        }
        a.select_tab(1);
        let (shell, add) = Shell::mock_console();
        a.spaces[0].tabs[0].shell = Some(shell);
        let drain = |a: &mut App| {
            a.drain_output(Some(Duration::MAX));
            a.wake_pending.load(Ordering::Acquire)
        };
        add(Output::from_bytes(b"one"));
        assert!(!drain(&mut a));
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "one");
        // 出力だけでなく、終了の知らせも残りに数える。
        add(Output::from_bytes(b" two"));
        add(Output::End("Exit 0".into()));
        assert!(drain(&mut a));
        assert_eq!(a.spaces[0].tabs[0].term.row_text(0), "one two");
        assert!(a.spaces[0].tabs[0].status.is_none());
        assert!(!drain(&mut a));
        assert_eq!(a.spaces[0].tabs[0].status.as_deref(), Some("Exit 0"));
    }

    /// 入力への応答か、その続きか。
    #[cfg(windows)]
    fn drained(a: &mut App) -> (bool, bool) {
        a.drain_output(Some(Duration::MAX));
        (a.input_response, a.input_follow_up)
    }

    #[cfg(windows)]
    const STATUS: &[u8] = b"\x1b7\x1b[5;1Hstatus\x1b8";

    #[cfg(windows)]
    #[test]
    fn output_that_waited_before_a_key_is_not_its_answer() {
        for reading in [false, true] {
            let mut a = app();
            a.changes = Tracker::new(Arc::new(|| {}));
            let (shell, add) = Shell::mock_console();
            a.tab_mut().shell = Some(shell);
            for _ in 0..2 {
                // 打鍵の前から待っていた分と、打鍵を書く前に届いた分。どちらも表示を変える。
                add(Output::from_bytes(STATUS));
                a.write("x");
                assert_eq!(drained(&mut a), (false, false));
                add(Output::from_bytes(STATUS));
                a.tab().shell.as_ref().unwrap().mock_writing();
                assert_eq!(drained(&mut a), (false, false));
                if reading {
                    // 少しさかのぼっていても、見えている最新の行が変われば同じになる。
                    a.tab_mut().term.feed(&b"\r\n".repeat(60));
                    a.scroll(false, 3);
                }
                add(Output::from_bytes(b"\x1b[Hx"));
                assert_eq!(drained(&mut a), (true, false), "{reading}");
                // 続いて届いた分は、応答の続きとして急ぐ。
                add(Output::from_bytes(b"\x1b[Hy"));
                assert_eq!(drained(&mut a), (false, true), "{reading}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_answer_is_found_behind_older_output() {
        let mut a = app();
        a.changes = Tracker::new(Arc::new(|| {}));
        let (shell, add) = Shell::mock_console();
        a.tab_mut().shell = Some(shell);
        let key = |a: &mut App| {
            a.write("x");
            a.tab().shell.as_ref().unwrap().mock_writing();
        };
        // 古い出力だけで 1 回分の枠を使い切る。応答は次の回に受け取る。
        for _ in 0..OutputBudget::BYTES / (16 * 1024) {
            add(Output::Data(PtyBytes::Owned(vec![b'o'; 16 * 1024])));
        }
        key(&mut a);
        add(Output::from_bytes(b"\x1b[Hx"));
        assert_eq!(drained(&mut a), (false, false));
        assert_eq!(drained(&mut a), (true, false));
        // 短い出力は、応答とつながって 1 つになる。
        add(Output::from_bytes(b"\x1b[Hold\x1b["));
        key(&mut a);
        add(Output::from_bytes(b"Hnew"));
        assert_eq!(drained(&mut a), (true, false));
        // 見えない変化は、応答とみなさない。
        key(&mut a);
        add(Output::from_bytes(b"\x1b]0;title\x07"));
        assert_eq!(drained(&mut a), (false, false));
        add(Output::from_bytes(b"\x1b[Hx"));
        assert_eq!(drained(&mut a), (true, false));
    }

    #[cfg(windows)]
    #[test]
    fn a_full_batch_ends_the_follow_ups_even_if_nothing_is_left() {
        let mut a = app();
        a.changes = Tracker::new(Arc::new(|| {}));
        let (shell, add) = Shell::mock_console();
        a.tab_mut().shell = Some(shell);
        a.write("x");
        a.tab().shell.as_ref().unwrap().mock_writing();
        add(Output::from_bytes(b"\x1b[?25l"));
        a.drain_output(Some(Duration::MAX));
        assert!(a.input_response && a.follow_until.is_some());
        add(Output::Data(PtyBytes::Owned(vec![
            0x7f;
            OutputBudget::BYTES
        ])));
        a.drain_output(Some(Duration::MAX));
        assert!(!a.input_follow_up && a.follow_until.is_none());
        assert!(!a.wake_pending.load(Ordering::Acquire));
    }

    #[test]
    fn resizing_terminal_fonts_updates_every_grid_and_hit_test_independently() {
        let mut a = app();
        a.font = crate::preferences::Fonts::defaults();
        a.font.terminal_size = 13;
        a.resize(1000, 600);
        let original = a.size();
        assert_eq!(a.font.line_height(), 16);
        assert_eq!(original.1, ((600 - GRID_VERTICAL_INSETS) / 16) as usize);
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
    fn a_pixel_resize_keeps_the_selection_until_the_grid_changes() {
        let mut a = app();
        let w = a.left() + 2 * PAD + 80 * a.font.cell_width();
        a.resize(w, 600);
        a.tab_mut().term.feed("A日本語B".as_bytes());
        let x = a.left() + PAD + a.font.cell_width();
        a.click(x, TOP + 2);
        a.drag(x + 6 * a.font.cell_width(), TOP + 2);
        a.finish_selection();
        a.resize(w + 1, 600);
        assert_eq!(a.copy(), "日本語");
        a.resize(w + a.font.cell_width(), 600);
        assert!(a.range().is_none());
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
        let dir = std::env::temp_dir().join(format!("hayatty-picker-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        a.spaces[0].tabs[0].dir = dir.clone();
        a.directory_emojis = directory_emojis::DirectoryEmojis::new(Some(dir.clone()));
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
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(a.spaces[0].emoji, "🚀");
    }
    #[test]
    fn close_last_tab_only_requests_workspace_confirmation() {
        let mut a = app();
        a.cycle_space(false);
        assert_eq!(a.close(0), a.close_workspace(1));
        assert_eq!(a.spaces.len(), 2);
        a.select(0);
        assert_eq!(a.tab().id, 2);
        assert_eq!(a.close(0), Action::None);
        assert_eq!(a.tab().id, 2);
        assert!(!a.remove_space(1));
        assert!(a.remove_space(0));
    }
    #[test]
    fn first_visit_and_cd_keep_the_resolved_workspace_name_until_the_check_finishes() {
        let root = std::env::temp_dir().join(format!("hayatty-sidebar-{}", std::process::id()));
        let project = root.join("project");
        let src = project.join("src");
        let docs = project.join("docs");
        let other = root.join("other").join("src");
        let plain = root.join("plain");
        for dir in [&src, &docs, &other, &plain] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for dir in [&project, &root.join("other")] {
            assert!(
                std::process::Command::new("git")
                    .args(["init", "-q", "-b", "main"])
                    .arg(dir)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut a = app();
        let first = connect_output(&mut a.spaces[0].tabs[0]);
        first.send(Output::Directory(src.clone())).unwrap();
        a.sync_output();
        let wait_for = |a: &mut App, expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while a.workspace().display_name(a) != expected {
                assert!(Instant::now() < deadline, "{expected}");
                std::thread::sleep(Duration::from_millis(10));
                a.sync_output();
            }
        };
        wait_for(&mut a, "project");
        // Select a different repository so the first visit clears the status bar.
        let second = connect_output(&mut a.spaces[0].tabs[1]);
        second.send(Output::Directory(other.clone())).unwrap();
        a.sync_output();
        let deadline = Instant::now() + Duration::from_secs(15);
        while a.changes.value.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
            a.sync_output();
        }
        a.changes.set_window_visible(false);
        a.select_tab(0);
        assert_eq!(a.workspace().display_name(&a), "project");
        first.send(Output::Directory(docs)).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().display_name(&a), "project");
        a.changes.set_window_visible(true);
        first.send(Output::Directory(other)).unwrap();
        a.sync_output();
        wait_for(&mut a, "other");
        first.send(Output::Directory(plain)).unwrap();
        a.sync_output();
        wait_for(&mut a, "plain");
        drop(a);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creating_or_deleting_the_repository_renames_the_workspace_from_any_tab_in_its_folder() {
        let root =
            std::env::temp_dir().join(format!("hayatty-sidebar-init-{}", std::process::id()));
        let project = root.join("project");
        let src = project.join("src");
        std::fs::create_dir_all(&src).unwrap();
        // On Windows, a check that is still running keeps its folder in use.
        let remove = |path: &std::path::Path| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while let Err(error) = std::fs::remove_dir_all(path) {
                assert!(Instant::now() < deadline, "{error}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        for active in [0, 1] {
            let mut a = app();
            a.select_tab(active);
            for tab in &mut a.spaces[0].tabs {
                let output = connect_output(tab);
                output.send(Output::Directory(src.clone())).unwrap();
            }
            let mut wait_for = |expected: &str| {
                let deadline = Instant::now() + Duration::from_secs(15);
                a.sync_output();
                while a.workspace().display_name(&a) != expected
                    || a.changes.value.is_some() != (expected == "project")
                {
                    assert!(Instant::now() < deadline, "{expected} with tab {active}");
                    std::thread::sleep(Duration::from_millis(10));
                    // Coming back to the window asks Git again, as a prompt does.
                    a.changes.set_window_focus(false);
                    a.changes.set_window_focus(true);
                    a.sync_output();
                }
            };
            wait_for("src");
            let init = std::process::Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .arg(&project)
                .status();
            assert!(init.unwrap().success());
            wait_for("project");
            remove(&project.join(".git"));
            wait_for("src");
        }
        remove(&root);
    }

    #[test]
    fn workspace_names_follow_first_tab_changes_and_ignore_tab_titles() {
        let mut a = app();
        assert_eq!(a.workspace_name, WorkspaceName::Repository);
        assert_eq!(a.workspace().display_name(&a), "ワークスペース 1");
        let first = connect_output(&mut a.spaces[0].tabs[0]);
        let second = connect_output(&mut a.spaces[0].tabs[1]);
        a.workspace_name = WorkspaceName::Directory;
        let path = std::env::temp_dir();
        second.send(Output::Directory(path.join("second"))).unwrap();
        first.send(Output::Directory(path.join("first"))).unwrap();
        first.send(Output::from_bytes(b"\x1b]2;Agent\x07")).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().active, 1);
        assert_eq!(a.workspace().display_name(&a), "first");
        first.send(Output::Directory(path.join("next"))).unwrap();
        a.sync_output();
        assert_eq!(a.workspace().display_name(&a), "next");
        a.move_by(Target::Tab(1), -1);
        assert_eq!(a.workspace().display_name(&a), "second");
        a.workspace_name = WorkspaceName::Number;
        assert_eq!(a.workspace().display_name(&a), "ワークスペース 1");
        crate::language::Choice::English.apply();
        assert_eq!(a.workspace().display_name(&a), "Workspace 1");
        crate::language::Choice::Japanese.apply();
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
    #[cfg(windows)]
    #[test]
    fn folder_matching_ignores_case_slashes_and_trailing_separators() {
        let mut a = app();
        a.spaces[1].tabs[0].dir = r"C:\work".into();
        let config = "single-window = true\nmatch-first-tab-folder = true"
            .parse()
            .unwrap();
        for dir in [
            r"C:\work\",
            r"C:\work/",
            "C:/work",
            r"c:\WORK",
            r"C:\work\.",
        ] {
            let mut launch = Launch::shell();
            launch.dir = dir.into();
            let tabs = a.spaces[1].tabs.len();
            a.reopen_with_config(launch, &config);
            assert_eq!(a.spaces.len(), 2);
            assert_eq!(a.current, 1);
            assert_eq!(a.workspace().tabs.len(), tabs + 1);
        }
        for other in [r"C:\", r"C:\work2", r"C:\work\sub", r"D:\work"] {
            assert_eq!(a.matching_space(other.as_ref()), None);
        }
    }

    #[test]
    fn reopening_a_matching_directory_adds_a_tab_only_with_both_settings_enabled() {
        let dir = std::env::temp_dir();
        for (single, matching) in [(true, true), (true, false), (false, true)] {
            let mut a = app();
            a.spaces[1].tabs[0].dir = dir.clone();
            let mut config = toml_edit::DocumentMut::new();
            config["single-window"] = toml_edit::value(single);
            config["match-first-tab-folder"] = toml_edit::value(matching);
            a.reopen_with_config(Launch::directory(dir.clone()).unwrap(), &config);
            assert_eq!(a.tab().dir, dir);
            if single && matching {
                assert_eq!(a.spaces.len(), 2);
                assert_eq!(a.workspace().id, 2);
                assert_eq!(a.workspace().tabs.len(), 2);
                assert_eq!(a.tab().id, 2);
            } else {
                assert_eq!(a.spaces.len(), 3);
                assert_eq!(a.workspace().id, 3);
                assert_eq!(a.workspace().tabs.len(), 1);
            }
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn matching_a_symlink_prefers_the_current_workspace_over_an_exact_path() {
        let mut a = app();
        a.spaces[0].tabs[0].dir = "/private/tmp".into();
        a.spaces[1].tabs[0].dir = "/tmp".into();
        a.current = 1;
        assert_eq!(
            a.matching_space(std::path::Path::new("/private/tmp")),
            Some(1)
        );
    }
    #[test]
    fn auto_tab_width_shares_space_equally_and_saves_the_switch() {
        let Some(_) = preferences::test_settings("auto-tab-width") else {
            return;
        };
        let mut a = app();
        let title = "A very long tab name ".repeat(3);
        a.spaces[0].tabs[0].custom_name = Some("x".into());
        a.tab_mut().custom_name = Some(title.clone());
        let equal = a.tab_space() / 2;
        assert!(equal > 190);
        assert_eq!(a.tab_width(), equal);
        let start = a.header_x(0);
        for i in 0..2 {
            let left = start + i as i32 * equal;
            assert_eq!(a.hit(left + 45, BAR + 20), Target::Tab(i));
            assert_eq!(a.hit(left + equal - 1, BAR + 20), Target::Close(i));
        }
        a.open_settings();
        a.page = Page::Appearance;
        let (row, (i, _)) = a
            .page_settings()
            .enumerate()
            .find(|(_, (i, _))| SETTINGS[*i].0 == Setting::AutoTabWidth)
            .unwrap();
        let (x, y) = a.settings_origin();
        let y = y + a.options_y() + row as i32 * a.preference_height() + 10;
        for (on, width) in [(false, 190), (true, equal)] {
            assert_eq!(a.hit(x + 460, y), Target::Preference(i));
            a.click(x + 460, y);
            assert_eq!(a.options[i], on);
            assert_eq!(a.tab_width(), width);
            assert_eq!(app().tab_width(), width);
            a.open_settings();
            assert_eq!(
                a.tab_tooltip_at(start + width + 45, BAR + 20).as_deref(),
                Some(title.as_str())
            );
            a.open_settings();
        }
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
            for (target, left, width) in CURSOR_BUTTONS {
                for dx in [left, left + width - 1] {
                    for dy in [CURSOR_Y, CURSOR_Y + 35] {
                        assert_eq!(a.hit(x + dx, y + dy), target);
                    }
                }
                assert_eq!(a.hit(x + left - 1, y + CURSOR_Y), Target::None);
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
    fn cursor_reply(term: &mut Terminal) -> String {
        term.feed(b"\x1b]12;?\x07");
        String::from_utf8(term.take_replies()).unwrap()
    }
    fn cursor_rgb(color: u32) -> String {
        let [_, r, g, b] = color.to_be_bytes();
        format!("\x1b]12;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x07")
    }
    #[test]
    fn cursor_color_preview_leaves_the_theme_and_replies_alone() {
        let mut a = app();
        a.appearance = Appearance::decode("blue");
        a.refresh_terminal_colors();
        let accent = THEMES[1].accent;
        a.open_settings();
        a.page = Page::Appearance;
        let (x, y) = a.settings_origin();
        a.click(x + 440, y + CURSOR_Y + 18);
        assert_eq!(a.copy(), format!("#{accent:06X}"));
        // テーマの編集で使う切り替えとリセットは、見えないだけでなく反応もしない。
        let (x, y) = a.settings_origin();
        for (dx, dy) in [(30, 70), (200, 70), (460, 70), (60, 320)] {
            assert_eq!(a.hit(x + dx, y + dy), Target::None);
        }
        a.click(x + 30, y + 102);
        assert_eq!(a.cursor_color(0xffffff), 0);
        a.drag(x + 474, y + 102);
        assert_eq!(a.cursor_color(0), 0xffffff);
        a.paste("#ff8000");
        a.next_color_field(false);
        assert_eq!(a.cursor_color(0), 0xff8000);
        a.click(x + 52, y + 227);
        assert_eq!(a.cursor_color(0xffffff), 0x008000);
        for b in b"00aaff" {
            a.write([*b]);
        }
        assert_eq!(a.cursor_color(0), 0x00aaff);
        assert_eq!(a.colors(), &THEMES[1]);
        assert_eq!(cursor_reply(&mut a.tab_mut().term), cursor_rgb(accent));
        a.write(b"\x08");
        a.edit_color(Control::Apply, 0);
        assert!(a.editor.is_some());
        assert!(a.escape());
        assert!(a.settings);
        assert_eq!(a.appearance, Appearance::decode("blue"));
        assert_eq!(a.cursor_color(0x123456), 0x123456);
    }
    #[test]
    fn saved_cursor_color_is_the_default_in_every_tab_and_theme() {
        let mut a = app();
        a.append_tab(Launch::shell(), true);
        a.tab_mut().term.feed(b"\x1b]12;#010203\x07");
        let temporary = a.tab().id;
        let chosen = Some(0xff8000);
        for (theme, cursor) in [
            (THEMES[0], None),
            (THEMES[0], chosen),
            (THEMES[3], chosen),
            (Theme::custom([0xddeeff, 0x111122, 0xad2200]), chosen),
            // アクセント色と同じ色を選んでも、固定した色として扱う。
            (THEMES[1], Some(THEMES[1].accent)),
            (THEMES[2], Some(THEMES[1].accent)),
            (THEMES[2], None),
        ] {
            let next = Appearance {
                selected: theme,
                cursor,
                ..a.appearance
            };
            a.apply_appearance(next, Ok(()));
            for tab in a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                let expected = if tab.id == temporary {
                    0x010203
                } else {
                    cursor.unwrap_or(theme.accent)
                };
                assert_eq!(cursor_reply(&mut tab.term), cursor_rgb(expected));
            }
        }
        a.apply_appearance(
            Appearance {
                cursor: chosen,
                ..a.appearance
            },
            Ok(()),
        );
        a.append_tab(Launch::shell(), true);
        assert_eq!(cursor_reply(&mut a.tab_mut().term), cursor_rgb(0xff8000));
        let tabs = a.spaces.iter_mut().flat_map(|ws| &mut ws.tabs);
        for tab in tabs.filter(|tab| tab.id == temporary) {
            tab.term.feed(b"\x1b]112\x07");
            assert_eq!(cursor_reply(&mut tab.term), cursor_rgb(0xff8000));
        }
    }
    #[test]
    fn failed_color_saves_keep_the_editor_and_the_previous_colors() {
        let mut a = app();
        a.appearance = Appearance::decode("light");
        a.refresh_terminal_colors();
        a.settings = true;
        a.editor = Some(Editor::for_cursor(0xff8000));
        let next = Appearance {
            cursor: Some(0xff8000),
            ..a.appearance
        };
        a.apply_appearance(next, Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(a.appearance, Appearance::decode("light"));
        assert_eq!(a.cursor_color(0), 0xff8000);
        assert!(a.message.is_some());
        let accent = cursor_rgb(THEMES[3].accent);
        assert_eq!(cursor_reply(&mut a.tab_mut().term), accent);
        a.apply_appearance(next, Ok(()));
        assert!(a.editor.is_none() && a.message.is_none());
        assert_eq!(cursor_reply(&mut a.tab_mut().term), cursor_rgb(0xff8000));
    }
    #[test]
    fn git_labels_share_the_status_bar_with_copy_and_filter_actions() {
        use crate::paint::{Canvas, Font, UiIcon, draw};
        #[derive(Default)]
        struct Bar {
            icons: Vec<UiIcon>,
            labels: Vec<(i32, String, i32, u32)>,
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
            fn text(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str) {
                if y >= 600 - BOTTOM {
                    let end = x + self.text_width(font, text);
                    self.labels.push((x, text.to_owned(), end, color));
                }
            }
        }
        let mut a = app();
        a.font.size = 18;
        a.changes.value = Some(crate::changes::Repository {
            name: "日本語のリポジトリ".into(),
            host: Some("gitlab.example.org".into()),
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
                    assert_eq!(bar.labels[1].1, "gitlab.example.org");
                    assert_eq!(bar.labels[1].3, a.colors().gitlab);
                    assert_eq!(bar.labels[2].1, "feature/ステータス表示");
                } else if width == 580 {
                    let host = a.changes.value.as_mut().unwrap().host.take();
                    assert!(
                        !bar.labels
                            .iter()
                            .any(|label| Some(&label.1) == host.as_ref())
                    );
                    let mut plain = Bar::default();
                    draw(&a, &mut plain);
                    plain.labels.sort_by_key(|label| label.0);
                    assert_eq!(plain.labels, bar.labels);
                    a.changes.value.as_mut().unwrap().host = host;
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
