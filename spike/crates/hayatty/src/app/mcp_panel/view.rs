//! MCP パネルで描いたボタンの位置を、マウスとキーボードの両方で使う。
use super::{
    App, Button, HEIGHT, McpButton, Panel, Permission, Phase, Review, ReviewStatus, Target, WIDTH,
    command_preview,
};
use crate::paint::{Canvas, Font, UiIcon};

impl Permission {
    fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "読み取り専用",
            Self::Write => "入力まで許可",
            Self::WriteAndSend => "実行まで許可",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::ReadOnly => "AI は表示内容を読めます。端末への入力はできません。",
            Self::Write => "AI がコマンドを入力し、あなたが Enter で実行します。",
            Self::WriteAndSend => "AI がコマンドを入力し、Enter で実行できます。",
        }
    }
}

impl Panel {
    fn origin(app: &App) -> (i32, i32) {
        ((app.width - WIDTH) / 2, (app.height - HEIGHT) / 2)
    }

    fn buttons(
        &self,
        app: &App,
        phase: Option<Phase>,
        review: Option<&ReviewStatus>,
        mut add: impl FnMut(i32, i32, i32, McpButton, &'static str),
    ) {
        use McpButton::*;
        add(428, 10, 36, Close, "×");
        if let Some(rows) = &self.shares {
            add(306, 10, 112, Back, "戻る  Esc");
            for i in 0..rows.len() {
                add(20, 50 + i as i32 * 34, WIDTH - 40, Visit(i as u8), "");
            }
            return;
        }
        let any_shares = app
            .spaces
            .iter()
            .any(|ws| ws.tabs.iter().any(|t| t.share.is_some()));
        if any_shares {
            add(20, 280, 134, StopAll, "すべて停止");
        }
        if app.tab().share.is_some() {
            add(316, 280, 144, Stop, "このタブを停止");
        }
        if self.inspecting.is_some() {
            add(240, 237, 220, Back, "接続情報に戻る");
            return;
        }
        if self.replacement.is_some() {
            add(20, 237, 210, Keep, "変更しない");
            if self.can_replace(app) {
                add(240, 237, 220, Replace, "この範囲への更新を許可");
            }
            return;
        }
        if let Some(review) = review {
            // Offset this row so double-clicking Copy cannot immediately
            // overwrite the clipboard with the address in the main panel.
            add(20, 237, 210, Dismiss, "受け取りを終了");
            match review {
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
        if any_shares && self.selection.is_none() {
            add(312, 10, 106, Shares, "共有一覧");
        }
        if let Some(phase) = phase {
            if phase != Phase::Closed && app.tab().share.as_ref().is_some_and(|s| !s.live()) {
                add(300, 104, 160, Inspect, "共有内容を確認");
            }
            if phase == Phase::Waiting {
                // Do not overlap Start or Approve when double-clicking.
                add(240, 169, 220, Address, "宛先をコピー（任意）");
            } else if matches!(phase, Phase::Connected | Phase::Paused) {
                add(240, 203, 220, Address, "宛先をコピー（任意）");
            }
            match phase {
                Phase::Verify => add(20, 203, 210, Approve, "番号の一致を確認して許可"),
                Phase::Connected => {
                    add(20, 203, 210, Pause, "一時停止");
                    add(162, 280, 146, Invite, "コマンド案を依頼");
                }
                Phase::Paused => add(20, 203, 210, Resume, "共有を再開"),
                _ => {}
            }
        } else if (self.live || self.selection.is_some()) && app.tab().status.is_none() {
            for (x, permission) in [
                (20, Permission::ReadOnly),
                (170, Permission::Write),
                (320, Permission::WriteAndSend),
            ] {
                add(x, 52, 140, Access(permission), permission.label());
            }
            add(240, 203, 220, Start, "接続を受け付ける");
        }
    }

    pub fn hit(&self, app: &App, x: i32, y: i32) -> Target {
        let (left, top) = Self::origin(app);
        let (x, y) = (x - left, y - top);
        if !(0..WIDTH).contains(&x) || !(0..HEIGHT).contains(&y) {
            return Target::McpButton(McpButton::Close);
        }
        let frame = self.frame.borrow();
        if !frame.current(app) {
            return Target::None;
        }
        frame
            .buttons
            .iter()
            .find(|b| (b.x..b.x + b.width).contains(&x) && (b.y..b.y + 32).contains(&y))
            .map_or(Target::None, |b| Target::McpButton(b.id))
    }

    fn draw_review(&self, app: &App, c: &mut impl Canvas, review: &ReviewStatus) -> &'static str {
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        self.command_drawn.set(None);
        match review {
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
                    "最長 2 分間有効です。画面を閉じると終了します",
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
                    "期限と接続を確認し、必要なら再度依頼してください",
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
                    "接続先と内容を確認してください。自動実行はしません"
                } else {
                    self.note
                }
            }
        }
    }

    fn draw_preview(&self, app: &App, c: &mut impl Canvas, text: &str) {
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        let count = self.preview_lines();
        let (top, status) = if self.inspecting.is_some() {
            (98, 244)
        } else {
            (131, 210)
        };
        for (i, row) in self
            .preview
            .iter()
            .skip(self.offset)
            .take(count)
            .enumerate()
        {
            c.text(
                x + 20,
                y + top + i as i32 * 21,
                Font::UiMono,
                ui.fg,
                &text[row.clone()],
            );
        }
        if self.preview.len() > count {
            let height = count as i32 * 21;
            let thumb = (height * count as i32 / self.preview.len() as i32).max(8);
            let pos = (height - thumb) * self.offset as i32 / (self.preview.len() - count) as i32;
            c.rect(x + WIDTH - 15, y + top, 4, height, 2, ui.line);
            c.rect(x + WIDTH - 15, y + top + pos, 4, thumb, 2, ui.accent);
        }
        let to = (self.offset + count).min(self.preview.len());
        c.text(
            x + 20,
            y + status,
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
    }

    fn draw_snapshot(
        &self,
        app: &App,
        c: &mut impl Canvas,
        target: &str,
        revision: u64,
        phase: Option<Phase>,
    ) {
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        if let Some(share) = &app.tab().share
            && share.target == target
            && let Some((current, text)) = share.local_snapshot()
            && current == revision
        {
            let state = match phase {
                Some(Phase::Connected) => "共有中",
                Some(Phase::Paused) => "一時停止中",
                _ => "許可前の範囲",
            };
            c.text(
                x + 20,
                y + 53,
                Font::Strong,
                ui.accent,
                &format!("{state}  #{revision}"),
            );
            c.text(
                x + 207,
                y + 55,
                Font::Small,
                ui.muted,
                "↑ ↓ スクロール  ·  Tab 移動",
            );
            c.rect(x + 20, y + 84, WIDTH - 40, 1, 0, ui.line);
            self.draw_preview(app, c, &text);
        } else {
            c.text(
                x + 20,
                y + 112,
                Font::Strong,
                ui.muted,
                "この共有内容はもう表示できません",
            );
        }
    }

    pub fn draw(&self, app: &App, c: &mut impl Canvas) {
        let ui = app.colors();
        let (x, y) = Self::origin(app);
        let phase = app.tab().share.as_ref().map(|s| s.phase());
        c.rect(x, y, WIDTH, HEIGHT, 12, ui.border);
        c.rect(x + 1, y + 1, WIDTH - 2, HEIGHT - 2, 11, ui.panel);
        c.ui_icon(x + 20, y + 18, UiIcon::Mcp, ui.light);
        if self.shares.is_some() {
            c.text(x + 46, y + 15, Font::Strong, ui.fg, "MCP    タブの共有一覧");
            self.draw_buttons(app, c, phase, None);
            return;
        }
        c.text(x + 46, y + 15, Font::Strong, ui.fg, &self.title);
        if self.review.is_none() && self.inspecting.is_none() {
            c.rect(x + 20, y + 97, WIDTH - 40, 1, 0, ui.line);
        }
        let review = self.review.as_ref().map(Review::status);
        let review_note = review
            .as_ref()
            .map(|review| self.draw_review(app, c, review));
        if let Some((target, revision)) = &self.inspecting {
            self.draw_snapshot(app, c, target, *revision, phase);
        } else if let Some(note) = review_note {
            c.text(x + 20, y + 202, Font::Small, ui.accent, note);
        } else if let (Some(s), Some(phase)) = (&app.tab().share, phase)
            && self.replacement.is_none()
        {
            let permission = s.permission();
            let source = if s.live() {
                "このタブの現在の画面"
            } else {
                "選択範囲のみ"
            };
            c.text(
                x + 20,
                y + 62,
                Font::Small,
                if permission == Permission::ReadOnly {
                    ui.fg
                } else {
                    ui.warning
                },
                &format!("{source}  /  {}", permission.label()),
            );
            let (state, hint) = match phase {
                Phase::Waiting => (
                    "接続待ち（5 分間）",
                    "AI に受付中のタブを探して接続するよう伝えてください",
                ),
                Phase::Verify => (
                    "許可待ち・許可から 15 分間",
                    "AI が表示した番号と違う場合は停止してください",
                ),
                Phase::Connected => (
                    "接続中",
                    "権限を変更するには停止してから接続し直してください",
                ),
                Phase::Paused => ("一時停止中", "再開するまで AI は読み取りも入力もできません"),
                Phase::Closed => ("共有終了", "もう一度接続するにはパネルを開き直してください"),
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
                    &format!("照合番号    {}", s.code),
                );
            }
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
                if self.visible_output {
                    "メニューを開いた時の表示分です。秘密情報にご注意ください"
                } else {
                    "選択範囲のみ共有します。秘密情報がないか確認してください"
                },
            );
            self.draw_preview(app, c, text);
        } else if self.live && phase.is_none() {
            c.text(x + 20, y + 111, Font::Strong, ui.fg, "このタブの現在の画面");
            c.text(
                x + 20,
                y + 143,
                Font::Small,
                ui.fg,
                "AI が読み取るたびに、その時点の表示内容を渡します。",
            );
            c.text(
                x + 20,
                y + 169,
                Font::Small,
                ui.muted,
                "一部だけ共有するには、文字を選んでから開き直します。",
            );
        } else {
            c.text(x + 20, y + 115, Font::Strong, ui.fg, "共有オフ");
            c.text(
                x + 20,
                y + 148,
                Font::Small,
                ui.muted,
                "初回の設定は「設定」→「MCP」からコピーできます",
            );
            c.text(
                x + 20,
                y + 172,
                Font::Small,
                ui.muted,
                "接続するには MCP パネルを開き直してください",
            );
        }
        let note = match phase {
            _ if review_note.is_some()
                || self.replacement.is_some()
                || self.inspecting.is_some() =>
            {
                ""
            }
            _ if phase == self.note_phase && !self.note.is_empty() => self.note,
            None if self.live || self.selection.is_some() => self.permission.hint(),
            None if self.note_phase.is_some() => "このタブの共有は終了しました",
            Some(Phase::Verify) => app
                .tab()
                .share
                .as_ref()
                .map_or("", |s| s.permission().hint()),
            Some(Phase::Connected | Phase::Paused) => "Esc でパネルを閉じても共有は終了しません",
            _ => "",
        };
        c.text(x + 20, y + 247, Font::Small, ui.accent, note);
        if phase.is_none()
            && self.inspecting.is_none()
            && self.replacement.is_none()
            && self.review.is_none()
        {
            c.text(
                x + 172,
                y + 287,
                Font::Small,
                ui.muted,
                "Tab 移動   Enter 決定   Esc 閉じる",
            );
        }
        self.draw_buttons(app, c, phase, review.as_ref());
    }

    fn draw_buttons(
        &self,
        app: &App,
        c: &mut impl Canvas,
        phase: Option<Phase>,
        review: Option<&ReviewStatus>,
    ) {
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        let mut frame = self.frame.borrow_mut();
        let size = (app.width, app.height);
        if frame.phase != phase || frame.size != size {
            self.focus.set(None);
        }
        frame.phase = phase;
        frame.size = size;
        frame.focused = None;
        frame.buttons.clear();
        self.buttons(app, phase, review, |bx, by, w, button, label| {
            if (app.width < WIDTH || app.height < HEIGHT)
                && matches!(
                    button,
                    McpButton::Approve | McpButton::Start | McpButton::Resume
                )
            {
                c.text(
                    x + bx,
                    y + 210,
                    Font::Small,
                    ui.warning,
                    "画面を広げて確認してください",
                );
                return;
            }
            let entry = if let McpButton::Visit(index) = button {
                let Some(row) = self
                    .shares
                    .as_ref()
                    .and_then(|rows| rows.get(usize::from(index)))
                else {
                    return;
                };
                let Some((_, _, phase)) = row.locate(app) else {
                    row.draw_row(app, c, x + bx, y + by, Phase::Closed);
                    return;
                };
                Some((row, phase))
            } else {
                None
            };
            frame.buttons.push(Button {
                id: button,
                x: bx,
                y: by,
                width: w,
            });
            if self.focus.get() == Some(button) {
                frame.focused = Some(button);
                c.rect(x + bx - 2, y + by - 2, w + 4, 36, 8, ui.accent);
            }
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
            let selected = match button {
                McpButton::Access(permission) => self.permission == permission,
                _ => false,
            };
            c.rect(
                x + bx,
                y + by,
                w,
                32,
                6,
                if hover {
                    ui.hover
                } else if selected {
                    ui.active
                } else {
                    ui.side
                },
            );
            if selected {
                c.rect(x + bx + 9, y + by + 29, w - 18, 2, 1, ui.accent);
            }
            if let Some((row, phase)) = entry {
                row.draw_row(app, c, x + bx, y + by, phase);
                return;
            }
            c.text(
                x + bx + (w - c.text_width(Font::Small, label)) / 2,
                y + by + 7,
                Font::Small,
                ink,
                label,
            );
        });
        frame.buttons.sort_unstable_by_key(|b| (b.y, b.x));
        self.focus.set(frame.focused);
    }
}
