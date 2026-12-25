mod shares;
mod view;

use super::{Action, App, OverlayKey, Tab, Target, TextPos, Wrap};
use crate::mcp::{LIMIT, Operation, Outcome, Permission, Phase, Review, ReviewStatus, Share};
use crate::{
    preferences::Page,
    shell::{Input, PtyBytes},
};
use shares::SharedTab;
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    path::Path,
};

const WIDTH: i32 = 480;
const HEIGHT: i32 = 328;
const PREVIEW: usize = 3;
const INSPECT_ROWS: usize = 6;
const MAX_SELECTION_BYTES: usize = 32 * 1024;
const MAX_SELECTION_LINES: usize = 200;
const SELECTION_TOO_LARGE: crate::language::Label = label!(
    "200 行、32 KiB 以内の範囲を選び直してください",
    "Select up to 200 lines and 32 KiB"
);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum McpButton {
    Codex,
    Claude,
    Access(Permission),
    RoomDecision(u64, bool),
    RetryRoom,
    Address,
    Inspect,
    Shares,
    Visit(u8),
    Back,
    Start,
    Approve,
    Replace,
    Keep,
    Invite,
    CopyCommand,
    Dismiss,
    Pause,
    Resume,
    Stop,
    StopAll,
    Close,
}

struct Button {
    id: McpButton,
    x: i32,
    y: i32,
    width: i32,
}

// 接続や依頼の状態が入力イベントの直前に変わっても、まだ描いていない
// ボタンは押せない。配置はパネルを開いている間だけ使い回す。
#[derive(Default)]
struct PanelFrame {
    size: (i32, i32),
    phase: Option<Phase>,
    buttons: Vec<Button>,
    focused: Option<McpButton>,
}

impl PanelFrame {
    fn current(&self, app: &App) -> bool {
        self.size == (app.width, app.height)
            && self.phase == app.tab().share.as_ref().map(|s| s.phase())
    }
}

pub struct Panel {
    permission: Permission,
    live: bool,
    title: String,
    frame: RefCell<PanelFrame>,
    focus: Cell<Option<McpButton>>,
    shares: Option<Vec<SharedTab>>,
    inspecting: Option<(String, u64)>,
    replacement: Option<(String, u64)>,
    preview_drawn: Cell<Option<(i32, i32)>>,
    review: Option<Review>,
    command_drawn: Cell<Option<(i32, i32)>>,
    note_phase: Option<Phase>,
    selection: Option<String>,
    visible_output: bool,
    preview: Vec<Range<usize>>,
    offset: usize,
    note: &'static str,
}

fn preview_rows(text: &str) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut base = 0;
    for line in text.split('\n') {
        for row in Wrap::new(line, line.is_ascii(), 44) {
            rows.push(base + row.byte_start as usize..base + row.byte_end as usize);
        }
        base += line.len() + 1;
    }
    rows
}

// Store updates replace the versioned installation directory. Prefer the per-package
// execution alias so a saved MCP configuration still starts the same publisher's app.
#[cfg(all(windows, feature = "store"))]
fn store_alias() -> Option<std::path::PathBuf> {
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    let mut family = [0u16; 128];
    let mut len = family.len() as u32;
    // SAFETY: len is measured in UTF-16 code units and includes space for the NUL.
    if unsafe { GetCurrentPackageFamilyName(&mut len, family.as_mut_ptr()) } != 0 {
        return None;
    }
    let name = String::from_utf16(&family[..len as usize - 1]).ok()?;
    let path = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join(r"Microsoft\WindowsApps")
        .join(name)
        .join("hayatty.exe");
    path.is_absolute().then_some(path).filter(|p| p.exists())
}

fn config(button: McpButton, exe: &Path) -> Option<String> {
    let command = exe.to_str()?;
    match button {
        McpButton::Codex => {
            let path = serde_json::to_string(command).ok()?;
            Some(format!(
                "[mcp_servers.hayatty]\ncommand = {path}\nargs = [\"--mcp\"]"
            ))
        }
        McpButton::Claude => serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers":{"hayatty":{"type":"stdio","command":command,"args":["--mcp"]}}
        }))
        .ok(),
        _ => None,
    }
}

fn validate(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty() {
        return Err(tr!(
            "端末で共有したい部分をドラッグしてから開いてください",
            "Select text in the terminal and reopen"
        ));
    }
    validate_output(text)
}

fn validate_output(text: &str) -> Result<(), &'static str> {
    if text.len() > MAX_SELECTION_BYTES || text.lines().count() > MAX_SELECTION_LINES {
        return Err(SELECTION_TOO_LARGE.get());
    }
    if text.chars().any(|c| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(tr!(
            "制御文字を含む範囲は共有できません",
            "Cannot share control characters"
        ));
    }
    Ok(())
}

// Prefer a break before a space when the rest still fits. The three slices
// must concatenate to exactly the original command, including every space.
fn command_preview(mut text: &str) -> Option<[&str; 3]> {
    let mut rows = [""; 3];
    let ascii = text.is_ascii();
    for (i, row) in rows.iter_mut().enumerate() {
        let mut end = Wrap::new(text, ascii, 42).next()?.byte_end as usize;
        if end == text.len() {
            *row = text;
            return Some(rows);
        }
        if !text[end..].starts_with(' ')
            && let Some(space) = text[..end].rfind(' ')
            && space > 0
            && Wrap::new(&text[space..], ascii, 42).count() <= 2 - i
        {
            end = space;
        }
        (*row, text) = text.split_at(end);
    }
    None
}

impl Tab {
    pub(super) fn mcp_operation(&mut self, operation: Operation, held: bool) -> Option<Outcome> {
        if self.status.is_some() {
            return None;
        }
        match operation {
            Operation::Input(bytes) => {
                self.shell
                    .as_ref()?
                    .send(Input::Write(PtyBytes::Owned(bytes)))
                    .ok()?;
                Some(Outcome::Queued)
            }
            Operation::Screen => {
                if held || self.filter.is_some() {
                    return None;
                }
                self.restore_history();
                let start = self.pos((0, 0));
                let end = self.pos((self.term.rows() - 1, self.term.cols()));
                let mut text = self.term.extract_text_bounded(
                    start,
                    end,
                    MAX_SELECTION_BYTES,
                    MAX_SELECTION_LINES,
                )?;
                validate_output(&text).ok()?;
                text.truncate(text.trim_end_matches('\n').len());
                Some(Outcome::Screen(text))
            }
        }
    }
}

impl App {
    pub fn open_mcp(&mut self) {
        if self.mcp_panel.is_none()
            && self.menu.is_none()
            && self.rename.is_none()
            && !self.settings
            && !self.selecting
            && !self.reporting_drag()
        {
            self.show_mcp(self.workspace().active);
        }
    }

    pub fn mcp_key(&mut self, key: OverlayKey, repeat: bool) -> Action {
        let Some(panel) = self.mcp_panel.as_mut() else {
            return Action::None;
        };
        self.hover = Target::None;
        match key {
            OverlayKey::Tab { reverse } => panel.step_focus(reverse),
            OverlayKey::Scroll(lines) if panel.shares.is_some() => panel.step_focus(lines > 0),
            OverlayKey::Activate => {
                if !repeat
                    && let Some(button) = panel.focus.get()
                    && panel.frame.get_mut().focused == Some(button)
                {
                    return self.mcp_action(button);
                }
            }
            OverlayKey::Scroll(lines) => _ = panel.scroll(lines),
            OverlayKey::Page(pages) => _ = panel.scroll(pages * panel.preview_lines() as i32),
            OverlayKey::Home => panel.offset = 0,
            OverlayKey::End => {
                panel.offset = panel.preview.len().saturating_sub(panel.preview_lines())
            }
        }
        Action::None
    }

    pub(super) fn show_mcp(&mut self, i: usize) {
        if i != self.workspace().active {
            self.select_tab(i);
        }
        let selection = self.text_range();
        self.present_mcp(selection, false);
    }

    pub(super) fn preview_output(&mut self, visible: Option<(TextPos, TextPos)>) {
        self.present_mcp(visible, true);
    }

    fn present_mcp(&mut self, selection: Option<(TextPos, TextPos)>, visible_output: bool) {
        self.marked.clear();
        self.hover = Target::None;
        let (ws, tab) = (self.workspace().id, self.tab().id);
        let mut panel = Panel {
            permission: Permission::default(),
            live: false,
            title: if self.font.size > 14 || ws >= 100 || tab >= 100 {
                tr_format!(
                    "MCP    WS {ws}  /  タブ {tab}",
                    "MCP    WS {ws}  /  Tab {tab}"
                )
            } else {
                tr_format!(
                    "MCP    ワークスペース {ws}  /  タブ {tab}",
                    "MCP    Workspace {ws}  /  Tab {tab}"
                )
            },
            frame: RefCell::default(),
            focus: Cell::new(None),
            shares: None,
            inspecting: None,
            replacement: None,
            preview_drawn: Cell::new(None),
            review: None,
            command_drawn: Cell::new(None),
            note_phase: self.tab().share.as_ref().map(|s| s.phase()),
            selection: None,
            visible_output,
            preview: vec![],
            offset: 0,
            note: "",
        };
        if panel.note_phase.is_none()
            || (panel.note_phase == Some(Phase::Connected)
                && (visible_output || selection.is_some())
                && self.tab().share.as_ref().is_some_and(|s| !s.live()))
        {
            if self.tab().status.is_some() {
                panel.note = tr!("終了したタブは共有できません", "Cannot share an exited tab");
            } else if selection.is_none() && !visible_output && !self.filtering() {
                panel.live = true;
            } else if self.filtering() || self.tab().term.alternate_screen() {
                panel.note = tr!(
                    "通常の端末画面で共有する範囲を選んでください",
                    "Select text on the primary terminal screen"
                );
            } else if self.presentation.held() {
                panel.note = tr!(
                    "描画の更新が終わってから開き直してください",
                    "Wait for the screen to refresh and reopen"
                );
            } else if let Some((start, end)) = selection {
                let columns = if visible_output {
                    None
                } else {
                    self.rectangle_columns()
                };
                let tab = self.tab_mut();
                if start.line < tab.term.history().first_id() {
                    panel.note = tr!(
                        "履歴から消えた行があります。選び直してください",
                        "Some lines expired. Select again."
                    );
                    self.mcp_panel = Some(Box::new(panel));
                    return;
                }
                let text = if let Some(columns) = columns {
                    tab.term.extract_rectangle_bounded(
                        start,
                        end,
                        columns,
                        MAX_SELECTION_BYTES,
                        MAX_SELECTION_LINES,
                    )
                } else {
                    tab.term.extract_text_bounded(
                        start,
                        end,
                        MAX_SELECTION_BYTES,
                        MAX_SELECTION_LINES,
                    )
                };
                let Some(text) = text else {
                    panel.note = SELECTION_TOO_LARGE.get();
                    self.mcp_panel = Some(Box::new(panel));
                    return;
                };
                if let Err(note) = validate(&text) {
                    panel.note = note;
                } else {
                    panel.replacement =
                        tab.share.as_ref().map(|s| (s.target.clone(), s.revision()));
                    panel.preview = preview_rows(&text);
                    panel.selection = Some(text);
                }
            } else if visible_output {
                panel.note = tr!(
                    "画面内に共有できる出力がありません",
                    "No visible output to share"
                );
            } else {
                panel.note = tr!(
                    "端末で共有したい部分をドラッグしてから開いてください",
                    "Select text in the terminal and reopen"
                );
            }
        }
        self.mcp_panel = Some(Box::new(panel));
    }

    pub fn mcp_copy(&self, button: McpButton) -> Option<String> {
        if self.settings && self.page == Page::Mcp {
            #[cfg(all(windows, feature = "store"))]
            if let Some(alias) = store_alias() {
                return config(button, &alias);
            }
            return config(button, &std::env::current_exe().ok()?);
        }
        let panel = self.mcp_panel.as_ref()?;
        if let Some(review) = &panel.review {
            let share = self.tab().share.as_ref()?;
            return match (button, review.status()) {
                (McpButton::Invite, ReviewStatus::Waiting) => Some(format!(
                    "Hayatty workspace={} tab={}\npropose_command target_id={} request_id={}\nSend one command with intended_host for manual review only. Do not execute.",
                    self.workspace().id,
                    self.tab().id,
                    share.target,
                    review.id
                )),
                (McpButton::CopyCommand, ReviewStatus::Ready(command))
                    if panel.command_drawn.get() == Some((self.width, self.height)) =>
                {
                    Some(command.command.clone())
                }
                _ => None,
            };
        }
        if button == McpButton::Address {
            let share = self.tab().share.as_ref()?;
            let method = match share.phase() {
                Phase::Waiting => "connect_tab",
                Phase::Connected if share.permission() == Permission::Room => "room_status",
                Phase::Connected | Phase::Paused => "read_output",
                _ => return None,
            };
            let revision = share.revision();
            let version = if revision > 1 && !share.live() {
                format!(" (snapshot #{revision})")
            } else {
                String::new()
            };
            return Some(format!(
                "Hayatty workspace={} tab={}{version}\n{method} target_id={}",
                self.workspace().id,
                self.tab().id,
                share.target
            ));
        }
        None
    }

    pub fn mcp_copied(&mut self, button: McpButton, ok: bool) {
        if self.settings && self.page == Page::Mcp {
            self.message = Some(
                match (ok, button) {
                    (false, _) => tr!(
                        "コピーできませんでした。もう一度お試しください",
                        "Copy failed. Try again."
                    ),
                    (_, McpButton::Codex) => tr!(
                        "Codex 用の設定をコピーしました（config.toml）",
                        "Copied Codex settings (config.toml)"
                    ),
                    _ => tr!(
                        "Claude Code 用の設定をコピーしました（.mcp.json）",
                        "Copied Claude Code settings (.mcp.json)"
                    ),
                }
                .to_owned(),
            );
            return;
        }
        let phase = self.tab().share.as_ref().map(|s| s.phase());
        if let Some(panel) = &mut self.mcp_panel {
            panel.note_phase = phase;
            panel.note = match (ok, button) {
                (false, _) => tr!(
                    "コピーできませんでした。もう一度お試しください",
                    "Copy failed. Try again."
                ),
                (_, McpButton::Invite) => "",
                (_, McpButton::CopyCommand) => {
                    panel.end_review();
                    tr!(
                        "改行なしでコピー。貼り付け前に接続先を確認してください",
                        "Copied without newline. Check host before pasting."
                    )
                }
                (_, McpButton::Address) => tr!(
                    "宛先をコピーしました。AI の会話に貼り付けてください",
                    "Address copied. Paste it into AI chat."
                ),
                _ => "",
            };
        }
    }

    pub(super) fn mcp_action(&mut self, button: McpButton) -> Action {
        use McpButton::*;
        let Some(mut panel) = self.mcp_panel.take() else {
            return Action::None;
        };
        if button != Close {
            let frame = panel.frame.get_mut();
            if !frame.current(self) || !frame.buttons.iter().any(|b| b.id == button) {
                self.mcp_panel = Some(panel);
                return Action::None;
            }
        }
        panel.invalidate_frame();
        panel.note = "";
        self.hover = Target::None;
        let mut action = Action::None;
        match button {
            Close => return Action::None,
            Codex | Claude => return Action::None,
            Address | CopyCommand => action = Action::CopyMcp(button),
            Access(permission) => panel.permission = permission,
            RetryRoom => {
                if let Some(share) = &self.tab().share {
                    share.retry_room();
                }
            }
            RoomDecision(token, allow) => {
                if let Some(share) = &self.tab().share {
                    share.decide_room(token, allow);
                }
            }
            Shares => panel.shares = Some(SharedTab::collect_from(self)),
            Visit(index) => {
                if let Some((workspace, tab, _)) = panel
                    .shares
                    .as_ref()
                    .and_then(|rows| rows.get(usize::from(index)))
                    .and_then(|row| row.locate(self))
                {
                    self.current = workspace;
                    self.reveal_workspace();
                    self.select_tab(tab);
                    self.show_mcp(tab);
                    return Action::None;
                }
            }
            Inspect => {
                if let Some(share) = &self.tab().share
                    && let Some((revision, text)) = share.local_snapshot()
                {
                    panel.inspecting = Some((share.target.clone(), revision));
                    panel.preview = preview_rows(&text);
                    panel.offset = 0;
                } else {
                    panel.note = tr!("共有は終了しました", "Sharing ended");
                }
            }
            Back => {
                panel.back_to_main();
            }
            Replace | Keep => {
                if button == Keep {
                    panel.note = tr!("共有内容は変更していません", "Shared content unchanged");
                } else if panel.can_replace(self)
                    && let Some((_, revision)) = &panel.replacement
                    && let Some(text) = panel.selection.take()
                    && let Some(share) = &self.tab().share
                    && share.replace_selection(*revision, text)
                {
                    self.selection = None;
                    panel.note = tr!(
                        "共有を更新しました。期限は変わりません",
                        "Share updated. Expiry unchanged."
                    );
                } else {
                    panel.note = tr!(
                        "更新できませんでした。接続を確認してください",
                        "Update failed. Check connection."
                    );
                }
                panel.clear_selection();
            }
            Invite => {
                if panel.review.is_none() {
                    panel.review = self.tab().share.as_ref().and_then(|s| s.invite());
                    panel.command_drawn.set(None);
                }
                if panel.review.is_some() {
                    action = Action::CopyMcp(Invite);
                } else {
                    panel.note = tr!(
                        "依頼を作成できませんでした。接続状態を確認してください",
                        "Request failed. Check connection."
                    );
                }
            }
            Dismiss => {
                panel.end_review();
                panel.note = tr!(
                    "コマンド案の受け取りを終了しました",
                    "Stopped receiving commands"
                );
            }
            Start if self.tab().share.is_none() && self.tab().status.is_none() => {
                if self
                    .spaces
                    .iter()
                    .flat_map(|ws| &ws.tabs)
                    .filter(|t| t.share.is_some())
                    .count()
                    >= LIMIT
                {
                    panel.note = tr!(
                        "同時に共有できるのは 8 タブまでです",
                        "Share up to 8 tabs at a time"
                    );
                } else if panel.live || panel.selection.is_some() {
                    match Share::prepare(
                        self.workspace().id,
                        self.tab().id,
                        panel.selection.take(),
                        panel.permission,
                        self.wake.clone(),
                    ) {
                        Ok(share) => {
                            self.tab_mut().share = Some(share);
                            self.selection = None;
                            panel.clear_selection();
                        }
                        Err(_) => {
                            panel.note = tr!(
                                "共有を開始できませんでした。開き直してください",
                                "Could not start sharing. Reopen the panel."
                            )
                        }
                    }
                }
            }
            Start => panel.note = tr!("このタブでは共有できません", "Cannot share this tab"),
            Approve | Pause | Resume => {
                panel.end_review();
                if let Some(share) = &self.tab().share {
                    share.transition(if button == Pause {
                        Phase::Paused
                    } else {
                        Phase::Connected
                    });
                }
            }
            Stop => {
                panel.end_review();
                panel.clear_selection();
                self.tab_mut().share = None;
                panel.note = tr!("このタブの共有を停止しました", "Stopped sharing this tab");
            }
            StopAll => {
                panel.end_review();
                if panel.replacement.is_some() || panel.inspecting.is_some() {
                    panel.clear_selection();
                }
                for t in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                    t.share = None;
                }
                panel.note = tr!("すべての共有を停止しました", "Stopped all sharing");
            }
        }
        panel.note_phase = self.tab().share.as_ref().map(|s| s.phase());
        self.mcp_panel = Some(panel);
        action
    }
}

impl Panel {
    pub(super) fn back_to_main(&mut self) -> bool {
        if self.shares.take().is_none() && self.inspecting.is_none() {
            return false;
        }
        self.clear_selection();
        self.invalidate_frame();
        true
    }

    fn invalidate_frame(&mut self) {
        self.focus.set(None);
        let frame = self.frame.get_mut();
        frame.buttons.clear();
        frame.focused = None;
    }

    fn step_focus(&self, reverse: bool) {
        // Esc で閉じられるので、× は巡回対象にしない。
        let frame = self.frame.borrow();
        let mut actions = frame.buttons.iter().map(|b| b.id).filter(|&id| {
            id != McpButton::Close && !(self.shares.is_some() && id == McpButton::Back)
        });
        let len = actions.clone().count();
        if len == 0 {
            return;
        }
        let previous = actions.clone().position(|id| self.focus.get() == Some(id));
        let next = if reverse {
            previous.unwrap_or(0).checked_sub(1).unwrap_or(len - 1)
        } else {
            previous.map_or(0, |index| (index + 1) % len)
        };
        self.focus.set(actions.nth(next));
    }

    fn preview_lines(&self) -> usize {
        if self.inspecting.is_some() {
            INSPECT_ROWS
        } else {
            PREVIEW
        }
    }

    fn clear_selection(&mut self) {
        self.live = false;
        self.permission = Permission::default();
        self.selection = None;
        self.visible_output = false;
        self.preview = Vec::new();
        self.offset = 0;
        self.inspecting = None;
        self.replacement = None;
        self.preview_drawn.set(None);
    }

    fn can_replace(&self, app: &App) -> bool {
        self.preview_drawn.get() == Some((app.width, app.height))
            && self.selection.is_some()
            && self.replacement_share(app).is_some()
    }

    fn replacement_share<'a>(&self, app: &'a App) -> Option<&'a Share> {
        let (target, revision) = self.replacement.as_ref()?;
        let share = app.tab().share.as_deref()?;
        (share.phase() == Phase::Connected
            && *target == share.target
            && *revision == share.revision())
        .then_some(share)
    }

    pub(crate) fn end_review(&mut self) {
        if self.review.take().is_some() {
            self.invalidate_frame();
            self.command_drawn.set(None);
            self.note = "";
        }
    }

    /// 表示する行が変わったら true を返す。
    pub fn scroll(&mut self, lines: i32) -> bool {
        let offset = self
            .offset
            .saturating_add_signed(-(lines as isize))
            .min(self.preview.len().saturating_sub(self.preview_lines()));
        std::mem::replace(&mut self.offset, offset) != offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn background_screen_read_restores_a_pending_page() {
        let mut a = crate::app::tests::app();
        let tab = a.tab_mut();
        tab.term = hayatty_vt::Terminal::new(12, 3, Default::default());
        tab.term.feed(b"one\r\ntwo\r\nthree\r\nfour");
        let tx = crate::app::tests::connect_output(tab);
        a.scroll(false, 1);
        a.select_tab(0);
        tx.send(crate::shell::Output::from_bytes(b"\r\nfive"))
            .unwrap();
        a.sync_output();
        let tab = &mut a.spaces[0].tabs[1];
        assert!(tab.history.rows.is_empty());
        let Some(Outcome::Screen(screen)) = tab.mcp_operation(Operation::Screen, false) else {
            panic!("screen unavailable")
        };
        assert_eq!(screen, "one\ntwo\nthree");
        assert_eq!(tab.history.rows.len(), 2);
    }

    #[test]
    fn rectangle_preview_only_includes_the_selected_columns() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term.feed(b"a 12 X\r\nb 34 Y");
        let x = a.left() + crate::app::PAD;
        let w = a.font.cell_width();
        let y = crate::app::TOP;
        a.local_click(
            x + 2 * w,
            y,
            1,
            crate::app::MouseModifiers {
                alt: true,
                ..Default::default()
            },
        );
        a.drag(x + 4 * w, y + a.font.line_height());
        a.finish_selection();
        a.open_mcp();
        let panel = a.mcp_panel.as_ref().unwrap();
        assert_eq!(panel.selection.as_deref(), Some("12\n34"));
        assert!(!panel.live);
    }

    #[test]
    fn a_wheel_reports_whether_the_preview_moved() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term.feed(&b"line\r\n".repeat(20));
        a.selection = Some(crate::app::Selection::Drag((0, 0), (18, 4)));
        a.open_mcp();
        assert!(!a.wheel(false, 1.));
        assert!(a.wheel(false, -1.) && a.wheel(false, -500.));
        assert!(!a.wheel(false, -1.));
        assert!(a.wheel(false, 1.));
    }

    #[test]
    fn a_wide_character_below_the_viewport_stays_out_of_copy_and_preview() {
        let mut a = crate::app::tests::app();
        let tab = a.tab_mut();
        tab.term = hayatty_vt::Terminal::new(6, 4, Default::default());
        tab.term.feed(
            "\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07one\r\ntwo\r\n12345日z".as_bytes(),
        );
        a.scroll(false, 1);
        assert_eq!(a.tab().history.rows.len(), 1);
        a.selection = Some(crate::app::Selection::Drag((1, 0), (3, 6)));
        let expected = "one\ntwo\n12345";
        assert_eq!(a.copy(), expected);
        let tab = a.tab_mut();
        let Some(Outcome::Screen(screen)) = tab.mcp_operation(Operation::Screen, false) else {
            panic!("visible screen unavailable");
        };
        assert_eq!(screen, format!("$ log\n{expected}"));
        assert!(tab.mcp_operation(Operation::Screen, true).is_none());
        a.open_mcp();
        assert_eq!(
            a.mcp_panel.as_ref().unwrap().selection.as_deref(),
            Some(expected)
        );
        a.escape();
        a.open_output_menu();
        a.overlay_key(OverlayKey::End, false);
        a.overlay_key(OverlayKey::Activate, false);
        assert_eq!(
            a.mcp_panel.as_ref().unwrap().selection.as_deref(),
            Some(expected)
        );
        assert!(a.tab().share.is_none());
    }

    #[test]
    fn output_menu_never_starts_sharing_if_the_visible_part_fails_validation() {
        for (rows, body, note) in [
            (204, "example\r\n".repeat(201), SELECTION_TOO_LARGE.get()),
            (
                204,
                format!("{}\r\n", "あ".repeat(11_000)),
                SELECTION_TOO_LARGE.get(),
            ),
            (4, "visible\u{202e}text\r\n".into(), "制御文字"),
        ] {
            let mut a = crate::app::tests::app();
            let term = &mut a.tab_mut().term;
            *term = hayatty_vt::Terminal::new(120, rows, Default::default());
            term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
            term.feed(body.as_bytes());
            term.feed(b"\x1b]133;D;0\x07");
            a.open_output_menu();
            a.overlay_key(OverlayKey::End, false);
            a.overlay_key(OverlayKey::Activate, false);
            let panel = a.mcp_panel.as_ref().unwrap();
            assert!(panel.selection.is_none() && panel.preview.is_empty());
            assert!(panel.note.contains(note), "{}", panel.note);
            assert!(a.tab().share.is_none());
        }
    }

    #[test]
    fn command_preview_retains_all_spaces_and_wide_characters() {
        for text in [
            "a".repeat(120),
            "日".repeat(60),
            format!("{}{}", "x".repeat(41), "語".repeat(39)),
            "a  日本語のテスト  ".repeat(6),
            "abc   def ghi   ".repeat(7),
        ] {
            let rows = command_preview(&text).unwrap();
            assert_eq!(rows.concat(), text);
            assert!(rows.iter().all(|s| hayatty_vt::width::str_width(s) <= 42));
        }
        assert!(command_preview(&"x".repeat(127)).is_none());
    }
    #[test]
    fn settings_escape_paths_for_toml_and_json() {
        for path in [
            r#"C:\Program Files\Hayatty\hayatty.exe"#,
            "/tmp/日本語 \"App\"/hayatty",
        ] {
            let toml = config(McpButton::Codex, Path::new(path)).unwrap();
            let doc: toml_edit::DocumentMut = toml.parse().unwrap();
            let entry = &doc["mcp_servers"]["hayatty"];
            assert_eq!(entry["command"].as_str(), Some(path));
            assert_eq!(entry["args"][0].as_str(), Some("--mcp"));
            let json = config(McpButton::Claude, Path::new(path)).unwrap();
            let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
            let entry = &doc["mcpServers"]["hayatty"];
            assert_eq!(entry["command"], path);
            assert_eq!(entry["args"][0], "--mcp");
        }
    }
    #[test]
    fn never_falls_back_to_a_whole_block_or_truncates_selection() {
        for bad in [
            "",
            " \n ",
            "\0",
            "\x1b",
            "abc\u{202e}def",
            &"a\n".repeat(201),
            &"あ".repeat(11000),
        ] {
            assert!(validate(bad).is_err());
        }
        assert!(validate(&"x".repeat(32 * 1024)).is_ok());
        assert!(validate(&"日本語\n".repeat(200)).is_ok());
    }
}
