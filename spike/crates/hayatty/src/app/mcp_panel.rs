use super::{Action, App, Target, Wrap};
use crate::{
    mcp::{LIMIT, Phase, Share},
    paint::{Canvas, Font, UiIcon},
};
use std::{cell::Cell, ops::Range, path::Path};

const WIDTH: i32 = 480;
const HEIGHT: i32 = 328;
const PREVIEW: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum McpButton {
    Codex,
    Claude,
    Address,
    Start,
    Approve,
    Pause,
    Resume,
    Stop,
    StopAll,
    Close,
}

pub struct Panel {
    displayed: Cell<Option<Phase>>,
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
    if text.len() > 32 * 1024 || text.lines().count() > 200 {
        return Err("200 行、32 KiB 以内の範囲を選び直してください");
    }
    if text.chars().any(|c| {
        (c.is_control() && c != '\n')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err("制御文字を含む範囲は共有できません");
    }
    Ok(())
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
            note_phase: self.tab().share.as_ref().map(|s| s.phase()),
            selection: None,
            preview: vec![],
            offset: 0,
            note: "",
        };
        if self.tab().share.is_none() {
            if self.tab().status.is_some() {
                panel.note = "終了したタブは共有できません";
            } else if self.filtering() || self.tab().term.alternate_screen() {
                panel.note = "通常の端末画面で共有する範囲を選んでください";
            } else if let Some((a, b)) = self.range().filter(|(a, b)| a != b) {
                let tab = self.tab_mut();
                let text = tab.term.extract_text(tab.pos(a), tab.pos(b));
                if let Err(note) = validate(&text) {
                    panel.note = note;
                } else {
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
        self.mcp_panel.as_ref()?;
        if button == McpButton::Address {
            let share = self.tab().share.as_ref()?;
            let method = match share.phase() {
                Phase::Waiting => "connect_tab",
                Phase::Connected | Phase::Paused => "read_output",
                _ => return None,
            };
            return Some(format!(
                "Hayatty workspace={} tab={}\n{method} target_id={}",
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
                (false, _) => "コピーできませんでした。もう一度お試しください",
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
            Codex | Claude | Address => action = Action::CopyMcp(button),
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
                if let Some(share) = &self.tab().share {
                    share.transition(if button == Pause {
                        Phase::Paused
                    } else {
                        Phase::Connected
                    });
                }
            }
            Stop => {
                self.tab_mut().share = None;
                panel.note = "このタブの共有を停止しました";
            }
            StopAll => {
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
        add(20, 52, 211, Codex, "Codex 設定をコピー");
        add(240, 52, 220, Claude, "Claude Code 設定をコピー");
        if app
            .spaces
            .iter()
            .any(|ws| ws.tabs.iter().any(|t| t.share.is_some()))
        {
            add(20, 280, 134, StopAll, "すべて停止");
        }
        if let Some(share) = &app.tab().share {
            add(316, 280, 144, Stop, "このタブを停止");
            let phase = share.phase();
            if matches!(phase, Phase::Waiting | Phase::Connected | Phase::Paused) {
                add(240, 203, 220, Address, "宛先をコピー");
            }
            if self.displayed.get() == Some(phase) {
                match phase {
                    Phase::Verify => add(20, 203, 210, Approve, "番号の一致を確認して許可"),
                    Phase::Connected => add(20, 203, 210, Pause, "一時停止"),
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
        c.rect(x + 20, y + 97, WIDTH - 40, 1, 0, ui.line);
        if let Some(s) = &app.tab().share {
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
                    "許可した選択範囲のみ共有中です。新しい出力は含みません",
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
            }
            self.displayed.set(Some(phase));
        } else if let Some(text) = &self.selection {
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
            _ if phase == self.note_phase && !self.note.is_empty() => self.note,
            None if self.note_phase.is_some() => "このタブの共有は終了しました",
            Some(Phase::Verify) => "許可すると選択範囲が読めます。渡した内容は取り消せません",
            _ => "",
        };
        c.text(x + 20, y + 247, Font::Small, ui.accent, note);
        self.buttons(app, |bx, by, w, button, label| {
            let ink = match button {
                McpButton::Stop | McpButton::StopAll => ui.negative,
                McpButton::Start | McpButton::Approve | McpButton::Address => ui.accent,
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
