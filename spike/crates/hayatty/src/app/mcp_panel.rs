use super::{Action, App, Target, Wrap};
use crate::{
    mcp::{LIMIT, Phase, Review, ReviewStatus, Share},
    paint::{Canvas, Font, UiIcon},
};
use std::{cell::Cell, ops::Range, path::Path};

const WIDTH: i32 = 480;
const HEIGHT: i32 = 328;
const PREVIEW: usize = 3;
const MAX_SELECTION_BYTES: usize = 32 * 1024;
const MAX_SELECTION_LINES: usize = 200;
const SELECTION_TOO_LARGE: &str = "200 行、32 KiB 以内の範囲を選び直してください";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum McpButton {
    Codex,
    Claude,
    Address,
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

pub struct Panel {
    displayed: Cell<Option<Phase>>,
    replacement: Option<(String, u64)>,
    preview_drawn: Cell<Option<(i32, i32)>>,
    review: Option<Review>,
    command_drawn: Cell<Option<(i32, i32)>>,
    note_phase: Option<Phase>,
    selection: Option<String>,
    preview: Vec<Range<usize>>,
    offset: usize,
    note: &'static str,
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
        return Err("端末で共有したい部分をドラッグしてから開いてください");
    }
    if text.len() > MAX_SELECTION_BYTES || text.lines().count() > MAX_SELECTION_LINES {
        return Err(SELECTION_TOO_LARGE);
    }
    if text.chars().any(|c| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err("制御文字を含む範囲は共有できません");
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

impl App {
    pub(super) fn show_mcp(&mut self, i: usize) {
        if i != self.workspace().active {
            self.select_tab(i);
        }
        self.marked.clear();
        self.hover = Target::None;
        let mut panel = Panel {
            displayed: Cell::new(None),
            replacement: None,
            preview_drawn: Cell::new(None),
            review: None,
            command_drawn: Cell::new(None),
            note_phase: self.tab().share.as_ref().map(|s| s.phase()),
            selection: None,
            preview: vec![],
            offset: 0,
            note: "",
        };
        let selection = self.range().filter(|(a, b)| a != b);
        if panel.note_phase.is_none()
            || (panel.note_phase == Some(Phase::Connected) && selection.is_some())
        {
            if self.tab().status.is_some() {
                panel.note = "終了したタブは共有できません";
            } else if self.filtering() || self.tab().term.alternate_screen() {
                panel.note = "通常の端末画面で共有する範囲を選んでください";
            } else if let Some((a, b)) = selection {
                let tab = self.tab_mut();
                let Some(text) = tab.term.extract_text_bounded(
                    tab.pos(a),
                    tab.pos(b),
                    MAX_SELECTION_BYTES,
                    MAX_SELECTION_LINES,
                ) else {
                    panel.note = SELECTION_TOO_LARGE;
                    self.mcp_panel = Some(Box::new(panel));
                    return;
                };
                if let Err(note) = validate(&text) {
                    panel.note = note;
                } else {
                    panel.replacement =
                        tab.share.as_ref().map(|s| (s.target.clone(), s.revision()));
                    panel.note = "許可から 15 分間有効です。渡した内容は取り消せません";
                    let mut base = 0;
                    for line in text.split('\n') {
                        for row in Wrap::new(line, line.is_ascii(), 44) {
                            panel
                                .preview
                                .push(base + row.byte_start as usize..base + row.byte_end as usize);
                        }
                        base += line.len() + 1;
                    }
                    panel.selection = Some(text);
                }
            } else {
                panel.note = "端末で共有したい部分をドラッグしてから開いてください";
            }
        }
        self.mcp_panel = Some(Box::new(panel));
    }

    pub fn mcp_copy(&self, button: McpButton) -> Option<String> {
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
        if matches!(button, McpButton::Address | McpButton::Replace) {
            let share = self.tab().share.as_ref()?;
            let method = match share.phase() {
                Phase::Waiting => "connect_tab",
                Phase::Connected | Phase::Paused => "read_output",
                _ => return None,
            };
            let revision = share.revision();
            let version = if revision > 1 {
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
        config(button, &std::env::current_exe().ok()?)
    }

    pub fn mcp_copied(&mut self, button: McpButton, ok: bool) {
        let phase = self.tab().share.as_ref().map(|s| s.phase());
        if let Some(panel) = &mut self.mcp_panel {
            panel.note_phase = phase;
            panel.note = match (ok, button) {
                (false, McpButton::Replace) => {
                    "共有を更新しました。宛先はもう一度コピーしてください"
                }
                (false, _) => "コピーできませんでした。もう一度お試しください",
                (_, McpButton::Replace) => "共有を更新し、宛先をコピーしました。期限は変わりません",
                (_, McpButton::Invite) => "",
                (_, McpButton::CopyCommand) => {
                    panel.end_review();
                    "改行なしでコピーしました。貼り付ける前に接続先を確認してください"
                }
                (_, McpButton::Address) => "宛先をコピーしました。AI の会話に貼り付けてください",
                (_, McpButton::Codex) => "Codex 用の設定をコピーしました（config.toml）",
                _ => "Claude Code 用の設定をコピーしました（.mcp.json）",
            };
        }
    }

    pub(super) fn mcp_action(&mut self, button: McpButton) -> Action {
        use McpButton::*;
        let Some(mut panel) = self.mcp_panel.take() else {
            return Action::None;
        };
        panel.note = "";
        self.hover = Target::None;
        let mut action = Action::None;
        match button {
            Close => return Action::None,
            Codex | Claude | Address | CopyCommand => action = Action::CopyMcp(button),
            Replace | Keep => {
                if button == Keep {
                    panel.note = "共有内容は変更していません";
                } else if panel.can_replace(self)
                    && let Some((_, revision)) = &panel.replacement
                    && let Some(text) = panel.selection.take()
                    && let Some(share) = &self.tab().share
                    && share.replace_selection(*revision, text)
                {
                    self.selection = None;
                    action = Action::CopyMcp(Replace);
                } else {
                    panel.note = "更新できませんでした。接続を確認してください";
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
                    panel.note = "依頼を作成できませんでした。接続状態を確認してください";
                }
            }
            Dismiss => {
                panel.end_review();
                panel.note = "コマンド案の受け取りを終了しました";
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
                    panel.note = "同時に共有できるのは 8 タブまでです";
                } else if let Some(text) = panel.selection.take() {
                    match Share::start(self.workspace().id, self.tab().id, text, self.wake.clone())
                    {
                        Ok(share) => {
                            self.tab_mut().share = Some(share);
                            self.selection = None;
                            panel.preview = Vec::new();
                            action = Action::CopyMcp(Address);
                        }
                        Err(_) => panel.note = "共有を開始できませんでした。開き直してください",
                    }
                }
            }
            Start => panel.note = "このタブでは共有できません",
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
                panel.note = "このタブの共有を停止しました";
            }
            StopAll => {
                panel.end_review();
                if panel.replacement.is_some() {
                    panel.clear_selection();
                }
                for t in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                    t.share = None;
                }
                panel.note = "すべての共有を停止しました";
            }
        }
        panel.note_phase = self.tab().share.as_ref().map(|s| s.phase());
        self.mcp_panel = Some(panel);
        action
    }
}

impl Panel {
    fn clear_selection(&mut self) {
        self.selection = None;
        self.preview = Vec::new();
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
            self.command_drawn.set(None);
            self.note = "";
        }
    }

    pub fn scroll(&mut self, lines: i32) {
        self.offset = self
            .offset
            .saturating_add_signed(-(lines as isize))
            .min(self.preview.len().saturating_sub(PREVIEW));
    }

    fn origin(app: &App) -> (i32, i32) {
        ((app.width - WIDTH) / 2, (app.height - HEIGHT) / 2)
    }

    // The paint and hit test use the same positions. Approval has a dedicated
    // position, so a second click on "copy" cannot authorize a new connection.
    fn buttons(&self, app: &App, mut add: impl FnMut(i32, i32, i32, McpButton, &'static str)) {
        use McpButton::*;
        add(428, 10, 36, Close, "×");
        if app
            .spaces
            .iter()
            .any(|ws| ws.tabs.iter().any(|t| t.share.is_some()))
        {
            add(20, 280, 134, StopAll, "すべて停止");
        }
        if app.tab().share.is_some() {
            add(316, 280, 144, Stop, "このタブを停止");
        }
        if self.replacement.is_some() {
            add(20, 237, 210, Keep, "変更しない");
            if self.can_replace(app) {
                add(240, 237, 220, Replace, "この範囲への更新を許可");
            }
            return;
        }
        if let Some(review) = &self.review {
            // Offset this row so double-clicking Copy cannot immediately
            // overwrite the clipboard with the address in the main panel.
            add(20, 237, 210, Dismiss, "受け取りを終了");
            match review.status() {
                ReviewStatus::Waiting => add(130, 147, 220, Invite, "依頼をもう一度コピー"),
                ReviewStatus::Ready(_)
                    if self.command_drawn.get() == Some((app.width, app.height)) =>
                {
                    add(240, 237, 220, CopyCommand, "コマンドをコピー");
                }
                _ => {}
            }
            return;
        }
        add(20, 52, 211, Codex, "Codex 設定をコピー");
        add(240, 52, 220, Claude, "Claude Code 設定をコピー");
        if let Some(share) = &app.tab().share {
            let phase = share.phase();
            if matches!(phase, Phase::Waiting | Phase::Connected | Phase::Paused) {
                add(240, 203, 220, Address, "宛先をコピー");
            }
            if self.displayed.get() == Some(phase) {
                match phase {
                    Phase::Verify => add(20, 203, 210, Approve, "番号の一致を確認して許可"),
                    Phase::Connected => {
                        add(20, 203, 210, Pause, "一時停止");
                        add(162, 280, 146, Invite, "コマンド案を依頼");
                    }
                    Phase::Paused => add(20, 203, 210, Resume, "共有を再開"),
                    _ => {}
                }
            }
        } else if self.selection.is_some() && app.tab().status.is_none() {
            add(240, 203, 220, Start, "共有を準備して宛先をコピー");
        }
    }

    pub fn hit(&self, app: &App, x: i32, y: i32) -> Target {
        let (left, top) = Self::origin(app);
        let (x, y) = (x - left, y - top);
        if !(0..WIDTH).contains(&x) || !(0..HEIGHT).contains(&y) {
            return Target::McpButton(McpButton::Close);
        }
        let mut target = Target::None;
        self.buttons(app, |bx, by, w, button, _| {
            if (bx..bx + w).contains(&x) && (by..by + 32).contains(&y) {
                target = Target::McpButton(button);
            }
        });
        target
    }

    fn draw_review(&self, app: &App, c: &mut impl Canvas, review: &Review) -> &'static str {
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        self.command_drawn.set(None);
        match review.status() {
            ReviewStatus::Waiting => {
                c.text(
                    x + 20,
                    y + 60,
                    Font::Strong,
                    ui.accent,
                    "AI のコマンド案を 1 件だけ受け取ります",
                );
                c.text(
                    x + 20,
                    y + 90,
                    Font::Small,
                    ui.fg,
                    "依頼を AI に貼り付け、対象ホストと目的を伝えてください",
                );
                c.text(
                    x + 20,
                    y + 113,
                    Font::Small,
                    ui.muted,
                    "依頼から最長 2 分間有効です。この画面を閉じると終了します",
                );
                if self.note.is_empty() {
                    "依頼をコピーしました。AI の会話に貼り付けてください"
                } else {
                    self.note
                }
            }
            ReviewStatus::Ended => {
                c.text(
                    x + 20,
                    y + 74,
                    Font::Strong,
                    ui.muted,
                    "受け取りは終了しました",
                );
                c.text(
                    x + 20,
                    y + 107,
                    Font::Small,
                    ui.fg,
                    "期限と接続状態を確認し、必要ならもう一度依頼してください",
                );
                ""
            }
            ReviewStatus::Ready(proposal) => {
                let Some(lines) = command_preview(&proposal.command).filter(|lines| {
                    app.width >= WIDTH
                        && app.height >= HEIGHT
                        && c.text_width(Font::UiMono, &proposal.intended_host) <= WIDTH - 40
                        && lines
                            .iter()
                            .all(|line| c.text_width(Font::UiMono, line) <= WIDTH - 60)
                }) else {
                    c.text(
                        x + 20,
                        y + 82,
                        Font::Strong,
                        ui.warning,
                        "全文を表示できないためコピーできません",
                    );
                    return "画面を広げるか、短いコマンド案を依頼してください";
                };
                c.text(
                    x + 20,
                    y + 47,
                    Font::Small,
                    ui.warning,
                    "AI が想定したホスト（未確認）",
                );
                c.text(x + 20, y + 69, Font::UiMono, ui.fg, &proposal.intended_host);
                c.rect(x + 20, y + 96, WIDTH - 40, 92, 6, ui.side);
                for (i, line) in lines.into_iter().enumerate() {
                    c.text(x + 30, y + 105 + i as i32 * 24, Font::UiMono, ui.fg, line);
                }
                self.command_drawn.set(Some((app.width, app.height)));
                if self.note.is_empty() {
                    "実行前に接続先と内容を確認してください。自動実行はしません"
                } else {
                    self.note
                }
            }
        }
    }

    pub fn draw(&self, app: &App, c: &mut impl Canvas) {
        let ui = app.colors();
        let (x, y) = Self::origin(app);
        c.rect(x, y, WIDTH, HEIGHT, 12, ui.border);
        c.rect(x + 1, y + 1, WIDTH - 2, HEIGHT - 2, 11, ui.panel);
        c.ui_icon(x + 20, y + 18, UiIcon::Mcp, ui.light);
        c.text(
            x + 46,
            y + 15,
            Font::Strong,
            ui.fg,
            &format!(
                "MCP    ワークスペース {}  /  タブ {}",
                app.workspace().id,
                app.tab().id
            ),
        );
        if self.review.is_none() {
            c.rect(x + 20, y + 97, WIDTH - 40, 1, 0, ui.line);
        }
        let review_note = self
            .review
            .as_ref()
            .map(|review| self.draw_review(app, c, review));
        if let Some(note) = review_note {
            c.text(x + 20, y + 202, Font::Small, ui.accent, note);
        } else if let Some(s) = &app.tab().share
            && self.replacement.is_none()
        {
            let phase = s.phase();
            let (state, hint) = match phase {
                Phase::Waiting => (
                    "接続待ち（2 分間）",
                    "AI に宛先を貼り、接続後に照合番号を確認します",
                ),
                Phase::Verify => (
                    "許可待ち・許可から 15 分間",
                    "AI が表示した番号と違う場合は停止してください",
                ),
                Phase::Connected => (
                    "接続中・読み取り専用",
                    "新しい出力を共有するには、範囲を選び直して MCP を開きます",
                ),
                Phase::Paused => ("一時停止中", "再開するまで AI は選択範囲を読み取れません"),
                Phase::Closed => ("共有終了", "もう一度共有するには範囲を選び直してください"),
            };
            c.text(x + 20, y + 111, Font::Strong, ui.accent, state);
            c.text(x + 20, y + 141, Font::Small, ui.fg, hint);
            if phase == Phase::Verify {
                c.text(
                    x + 20,
                    y + 170,
                    Font::Strong,
                    ui.fg,
                    &format!("照合番号    {}", s.code),
                );
            } else if phase == Phase::Connected {
                c.text(
                    x + 20,
                    y + 170,
                    Font::Small,
                    ui.muted,
                    &format!("共有 #{}    照合番号 {}", s.revision(), s.code),
                );
            }
            self.displayed.set(Some(phase));
        } else if let Some(text) = &self.selection {
            if self.replacement.is_some() {
                self.preview_drawn.set(None);
                if let Some(share) = self.replacement_share(app) {
                    c.text(
                        x + 20,
                        y + 45,
                        Font::Strong,
                        ui.accent,
                        &format!("照合番号 {} の相手に新しい選択範囲を共有", share.code),
                    );
                    if app.width >= WIDTH && app.height >= HEIGHT {
                        self.preview_drawn.set(Some((app.width, app.height)));
                        c.text(
                            x + 20,
                            y + 72,
                            Font::Small,
                            ui.fg,
                            &format!(
                                "共有 #{} を置き換えます。期限は変わりません",
                                share.revision()
                            ),
                        );
                    } else {
                        c.text(
                            x + 20,
                            y + 72,
                            Font::Small,
                            ui.warning,
                            "画面を広げて確認してください",
                        );
                    }
                } else {
                    c.text(
                        x + 20,
                        y + 57,
                        Font::Strong,
                        ui.warning,
                        "接続状態が変わったため更新できません",
                    );
                }
            }
            c.text(
                x + 20,
                y + 107,
                Font::Small,
                ui.warning,
                "選択範囲のみを共有します。秘密情報がないか確認してください",
            );
            for (i, r) in self
                .preview
                .iter()
                .skip(self.offset)
                .take(PREVIEW)
                .enumerate()
            {
                c.text(
                    x + 20,
                    y + 131 + i as i32 * 21,
                    Font::UiMono,
                    ui.fg,
                    &text[r.clone()],
                );
            }
            let to = (self.offset + PREVIEW).min(self.preview.len());
            c.text(
                x + 20,
                y + 210,
                Font::Small,
                ui.muted,
                &format!(
                    "表示 {}–{} / {} 行  ·  {} B",
                    self.offset + 1,
                    to,
                    self.preview.len(),
                    text.len()
                ),
            );
        } else {
            c.text(x + 20, y + 115, Font::Strong, ui.fg, "共有オフ");
            c.text(
                x + 20,
                y + 148,
                Font::Small,
                ui.muted,
                "初回は設定を AI クライアントに登録します",
            );
            c.text(
                x + 20,
                y + 172,
                Font::Small,
                ui.muted,
                "端末で範囲を選び、もう一度 MCP を開いてください",
            );
        }
        let phase = app.tab().share.as_ref().map(|s| s.phase());
        let note = match phase {
            _ if review_note.is_some() || self.replacement.is_some() => "",
            _ if phase == self.note_phase && !self.note.is_empty() => self.note,
            None if self.note_phase.is_some() => "このタブの共有は終了しました",
            Some(Phase::Verify) => "許可すると選択範囲が読めます。渡した内容は取り消せません",
            _ => "",
        };
        c.text(x + 20, y + 247, Font::Small, ui.accent, note);
        self.buttons(app, |bx, by, w, button, label| {
            let ink = match button {
                McpButton::Stop | McpButton::StopAll => ui.negative,
                McpButton::Start
                | McpButton::Approve
                | McpButton::Replace
                | McpButton::Address
                | McpButton::CopyCommand => ui.accent,
                _ => ui.fg,
            };
            let hover = app.hover == Target::McpButton(button);
            c.rect(
                x + bx,
                y + by,
                w,
                32,
                6,
                if hover { ui.hover } else { ui.side },
            );
            c.text(
                x + bx + (w - c.text_width(Font::Small, label)) / 2,
                y + by + 7,
                Font::Small,
                ink,
                label,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
