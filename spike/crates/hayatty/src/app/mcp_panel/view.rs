//! MCP パネルで描いたボタンの位置を、マウスとキーボードの両方で使う。
use super::{
    App, Button, HEIGHT, McpButton, Panel, Permission, Phase, Review, ReviewStatus, Target, WIDTH,
    command_preview,
};
use crate::mcp::room::{Confirmation, Departure, Failure, View};
use crate::paint::{Canvas, Font, UiIcon};

impl Permission {
    fn label(self) -> &'static str {
        match self {
            Self::Room => tr!("AI 会話のみ", "Agent chat only"),
            Self::ReadOnly => tr!("読み取り専用", "Read only"),
            Self::Write => tr!("入力まで許可", "Allow typing"),
            Self::WriteAndSend => tr!("実行まで許可", "Allow execution"),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Room => tr!(
                "クラウド AI は会話を提供元に送る場合があります",
                "Cloud agents may share messages with their provider."
            ),
            Self::ReadOnly => tr!(
                "AI は表示内容を読めます。端末への入力はできません。",
                "AI can read the screen but cannot type."
            ),
            Self::Write => tr!(
                "AI がコマンドを入力し、あなたが Enter で実行します。",
                "AI can type. You press Enter to run."
            ),
            Self::WriteAndSend => tr!(
                "AI がコマンドを入力し、Enter で実行できます。",
                "AI can type and press Enter to run commands."
            ),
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
        room: Option<&View>,
        mut add: impl FnMut(i32, i32, i32, McpButton, &'static str),
    ) {
        use McpButton::*;
        add(428, 10, 36, Close, "×");
        if let Some(rows) = &self.shares {
            add(306, 10, 112, Back, tr!("戻る  Esc", "Back  Esc"));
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
            add(20, 280, 134, StopAll, tr!("すべて停止", "Stop all"));
        }
        if app.tab().share.is_some() {
            add(
                316,
                280,
                144,
                Stop,
                tr!("このタブを停止", "Stop sharing tab"),
            );
        }
        if self.inspecting.is_some() {
            add(
                240,
                237,
                220,
                Back,
                tr!("接続情報に戻る", "Back to connection"),
            );
            return;
        }
        if self.replacement.is_some() {
            add(20, 237, 210, Keep, tr!("変更しない", "Keep current"));
            if self.can_replace(app) {
                add(
                    240,
                    237,
                    220,
                    Replace,
                    tr!("この範囲への更新を許可", "Share this selection"),
                );
            }
            return;
        }
        if let Some(review) = review {
            // Offset this row so double-clicking Copy cannot immediately
            // overwrite the clipboard with the address in the main panel.
            add(
                20,
                237,
                210,
                Dismiss,
                tr!("受け取りを終了", "Stop receiving"),
            );
            match review {
                ReviewStatus::Waiting => add(
                    130,
                    147,
                    220,
                    Invite,
                    tr!("依頼をもう一度コピー", "Copy request again"),
                ),
                ReviewStatus::Ready(_)
                    if self.command_drawn.get() == Some((app.width, app.height)) =>
                {
                    add(
                        240,
                        237,
                        220,
                        CopyCommand,
                        tr!("コマンドをコピー", "Copy command"),
                    );
                }
                _ => {}
            }
            return;
        }
        if any_shares && self.selection.is_none() {
            add(312, 10, 106, Shares, tr!("共有一覧", "Shared tabs"));
        }
        if phase == Some(Phase::Connected)
            && app
                .tab()
                .share
                .as_ref()
                .is_some_and(|s| s.permission() == Permission::Room)
        {
            if let Some((token, check)) = room.and_then(|v| v.prompt) {
                let caption = match check {
                    Confirmation::Start { .. } => tr!("LAN 接続を許可", "Allow LAN"),
                    Confirmation::Dial(_) => tr!("接続先を確認して進む", "Connect to peer"),
                    Confirmation::Match { .. } => tr!("照合して許可", "Codes match, allow"),
                };
                // Alternate locations so a double click cannot allow the next peer.
                let row = if token % 2 == 0 { 230 } else { 188 };
                add(
                    20,
                    row,
                    200,
                    RoomDecision(token, false),
                    tr!("拒否", "Decline"),
                );
                add(240, row, 220, RoomDecision(token, true), caption);
            } else if room.is_some_and(|v| v.retry) {
                add(162, 280, 146, RetryRoom, tr!("接続を再試行", "Retry links"));
            }
            return;
        }
        if let Some(phase) = phase {
            if phase != Phase::Closed && app.tab().share.as_ref().is_some_and(|s| !s.live()) {
                add(
                    300,
                    104,
                    160,
                    Inspect,
                    tr!("共有内容を確認", "Review content"),
                );
            }
            if phase == Phase::Waiting {
                // Do not overlap Start or Approve when double-clicking.
                add(
                    240,
                    169,
                    220,
                    Address,
                    tr!("宛先をコピー（任意）", "Copy address (optional)"),
                );
            } else if matches!(phase, Phase::Connected | Phase::Paused) {
                add(
                    240,
                    203,
                    220,
                    Address,
                    tr!("宛先をコピー（任意）", "Copy address (optional)"),
                );
            }
            match phase {
                Phase::Verify => add(
                    20,
                    203,
                    210,
                    Approve,
                    tr!("番号の一致を確認して許可", "Codes match, allow"),
                ),
                Phase::Connected => {
                    add(20, 203, 210, Pause, tr!("一時停止", "Pause"));
                    add(
                        162,
                        280,
                        146,
                        Invite,
                        tr!("コマンド案を依頼", "Request a command"),
                    );
                }
                Phase::Paused => add(20, 203, 210, Resume, tr!("共有を再開", "Resume sharing")),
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
            if self.live {
                add(
                    20,
                    203,
                    210,
                    Access(Permission::Room),
                    tr!("LAN で AI 会話", "LAN agent chat"),
                );
            }
            add(
                240,
                203,
                220,
                Start,
                tr!("接続を受け付ける", "Accept connections"),
            );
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
                    tr!(
                        "AI のコマンド案を 1 件だけ受け取ります",
                        "Receive one command suggestion from AI"
                    ),
                );
                c.text(
                    x + 20,
                    y + 90,
                    Font::Small,
                    ui.fg,
                    tr!(
                        "依頼を AI に貼り付け、対象ホストと目的を伝えてください",
                        "Paste the request into AI chat. Specify host and goal."
                    ),
                );
                c.text(
                    x + 20,
                    y + 113,
                    Font::Small,
                    ui.muted,
                    tr!(
                        "最長 2 分間有効です。画面を閉じると終了します",
                        "Valid for up to 2 min or until you close this panel."
                    ),
                );
                if self.note.is_empty() {
                    tr!(
                        "依頼をコピーしました。AI の会話に貼り付けてください",
                        "Request copied. Paste it into AI chat."
                    )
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
                    tr!("受け取りは終了しました", "Request ended"),
                );
                c.text(
                    x + 20,
                    y + 107,
                    Font::Small,
                    ui.fg,
                    tr!(
                        "期限と接続を確認し、必要なら再度依頼してください",
                        "Check the connection and expiry, then retry."
                    ),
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
                        tr!(
                            "全文を表示できないためコピーできません",
                            "Cannot copy without showing the full command"
                        ),
                    );
                    return tr!(
                        "画面を広げるか、短いコマンド案を依頼してください",
                        "Enlarge the window or request a shorter command."
                    );
                };
                c.text(
                    x + 20,
                    y + 47,
                    Font::Small,
                    ui.warning,
                    tr!(
                        "AI が想定したホスト（未確認）",
                        "Host assumed by AI (unverified)"
                    ),
                );
                c.text(x + 20, y + 69, Font::UiMono, ui.fg, &proposal.intended_host);
                c.rect(x + 20, y + 96, WIDTH - 40, 92, 6, ui.side);
                for (i, line) in lines.into_iter().enumerate() {
                    c.text(x + 30, y + 105 + i as i32 * 24, Font::UiMono, ui.fg, line);
                }
                self.command_drawn.set(Some((app.width, app.height)));
                if self.note.is_empty() {
                    tr!(
                        "接続先と内容を確認してください。自動実行はしません",
                        "Check host and command. No automatic execution."
                    )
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
            &tr_format!(
                "表示 {}–{} / {} 行  ·  {} B",
                "Lines {}–{} of {}  ·  {} B",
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
                Some(Phase::Connected) => tr!("共有中", "Sharing"),
                Some(Phase::Paused) => tr!("一時停止中", "Paused"),
                _ => tr!("許可前の範囲", "Pending"),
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
                tr!("↑ ↓ スクロール  ·  Tab 移動", "↑ ↓ Scroll  ·  Tab Move"),
            );
            c.rect(x + 20, y + 84, WIDTH - 40, 1, 0, ui.separator());
            self.draw_preview(app, c, &text);
        } else {
            c.text(
                x + 20,
                y + 112,
                Font::Strong,
                ui.muted,
                tr!(
                    "この共有内容はもう表示できません",
                    "Shared content is no longer available"
                ),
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
            c.text(
                x + 46,
                y + 15,
                Font::Strong,
                ui.fg,
                tr!("MCP    タブの共有一覧", "MCP    Shared tabs"),
            );
            self.draw_buttons(app, c, phase, None, None);
            return;
        }
        c.text(x + 46, y + 15, Font::Strong, ui.fg, &self.title);
        if phase == Some(Phase::Connected)
            && let Some(share) = &app.tab().share
            && share.permission() == Permission::Room
        {
            let view = share.room_view();
            self.draw_room(app, c, view.as_ref());
            self.draw_buttons(app, c, phase, None, view.as_ref());
            return;
        }
        if self.review.is_none() && self.inspecting.is_none() {
            c.rect(x + 20, y + 97, WIDTH - 40, 1, 0, ui.separator());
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
            let source = if permission == Permission::Room {
                tr!("画面・入力は共有しません", "No screen or input access")
            } else if s.live() {
                tr!("このタブの現在の画面", "Live view of this tab")
            } else {
                tr!("選択範囲のみ", "Selection only")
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
                    tr!("接続待ち（5 分間）", "Listening for 5 minutes"),
                    tr!(
                        "AI に受付中のタブを探して接続するよう伝えてください",
                        "Ask AI to find and connect to a listening tab."
                    ),
                ),
                Phase::Verify => (
                    tr!(
                        "許可待ち・許可から 15 分間",
                        "Pending approval · 15 min once approved"
                    ),
                    tr!(
                        "AI が表示した番号と違う場合は停止してください",
                        "Stop if the code shown by AI does not match."
                    ),
                ),
                Phase::Connected => (
                    tr!("接続中", "Connected"),
                    tr!(
                        "権限を変更するには停止してから接続し直してください",
                        "Stop and reconnect to change permissions."
                    ),
                ),
                Phase::Paused => (
                    tr!("一時停止中", "Paused"),
                    tr!(
                        "再開するまで AI は読み取りも入力もできません",
                        "AI cannot read or type until you resume."
                    ),
                ),
                Phase::Closed => (
                    tr!("共有終了", "Ended"),
                    tr!(
                        "もう一度接続するにはパネルを開き直してください",
                        "Reopen the panel to reconnect."
                    ),
                ),
            };
            c.text(x + 20, y + 111, Font::Strong, ui.accent, state);
            c.text(x + 20, y + 141, Font::Small, ui.fg, hint);
            if phase == Phase::Verify {
                c.text(
                    x + 20,
                    y + 170,
                    Font::Strong,
                    ui.fg,
                    &tr_format!("照合番号    {}", "Pairing code    {}", s.code),
                );
            } else if phase == Phase::Connected {
                c.text(
                    x + 20,
                    y + 170,
                    Font::Small,
                    ui.muted,
                    &tr_format!("照合番号    {}", "Pairing code    {}", s.code),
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
                        &tr_format!(
                            "照合番号 {} の相手に新しい選択範囲を共有",
                            "Share new selection with peer {}",
                            share.code
                        ),
                    );
                    if app.width >= WIDTH && app.height >= HEIGHT {
                        self.preview_drawn.set(Some((app.width, app.height)));
                        c.text(
                            x + 20,
                            y + 72,
                            Font::Small,
                            ui.fg,
                            &tr_format!(
                                "共有 #{} を置き換えます。期限は変わりません",
                                "Replaces share #{}. Expiry stays the same.",
                                share.revision()
                            ),
                        );
                    } else {
                        c.text(
                            x + 20,
                            y + 72,
                            Font::Small,
                            ui.warning,
                            tr!(
                                "画面を広げて確認してください",
                                "Enlarge the window to review"
                            ),
                        );
                    }
                } else {
                    c.text(
                        x + 20,
                        y + 57,
                        Font::Strong,
                        ui.warning,
                        tr!(
                            "接続状態が変わったため更新できません",
                            "Connection changed. Cannot update."
                        ),
                    );
                }
            }
            c.text(
                x + 20,
                y + 107,
                Font::Small,
                ui.warning,
                if self.visible_output {
                    tr!(
                        "メニューを開いた時の表示分です。秘密情報にご注意ください",
                        "Snapshot from menu open. Check for secrets."
                    )
                } else {
                    tr!(
                        "選択範囲のみ共有します。秘密情報がないか確認してください",
                        "Only selected text is shared. Check for secrets."
                    )
                },
            );
            self.draw_preview(app, c, text);
        } else if self.live && phase.is_none() && self.permission == Permission::Room {
            c.text(
                x + 20,
                y + 110,
                Font::Strong,
                ui.fg,
                tr!("AI エージェント同士の会話", "Agent-to-agent chat"),
            );
            c.text(
                x + 20,
                y + 142,
                Font::Small,
                ui.fg,
                tr!(
                    "画面や入力は共有せず、送信した文章だけを渡します。",
                    "Share messages only. No screen or terminal input."
                ),
            );
            c.text(
                x + 20,
                y + 168,
                Font::Small,
                ui.muted,
                tr!(
                    "接続後、AI にルームの作成か参加を依頼します。",
                    "Once paired, ask the agent to create or join a room."
                ),
            );
        } else if self.live && phase.is_none() {
            c.text(
                x + 20,
                y + 111,
                Font::Strong,
                ui.fg,
                tr!("このタブの現在の画面", "Live view of this tab"),
            );
            c.text(
                x + 20,
                y + 143,
                Font::Small,
                ui.fg,
                tr!(
                    "AI が読み取るたびに、その時点の表示内容を渡します。",
                    "AI sees the current screen on each read."
                ),
            );
            c.text(
                x + 20,
                y + 169,
                Font::Small,
                ui.muted,
                tr!(
                    "一部だけ共有するには、文字を選んでから開き直します。",
                    "For a subset, select text and reopen this panel."
                ),
            );
        } else {
            c.text(
                x + 20,
                y + 115,
                Font::Strong,
                ui.fg,
                tr!("共有オフ", "Sharing off"),
            );
            c.text(
                x + 20,
                y + 148,
                Font::Small,
                ui.muted,
                tr!(
                    "初回の設定は「設定」→「MCP」からコピーできます",
                    "Copy setup from Settings → MCP."
                ),
            );
            c.text(
                x + 20,
                y + 172,
                Font::Small,
                ui.muted,
                tr!(
                    "接続するには MCP パネルを開き直してください",
                    "Reopen the MCP panel to connect."
                ),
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
            None if self.note_phase.is_some() => tr!(
                "このタブの共有は終了しました",
                "This tab is no longer shared"
            ),
            Some(Phase::Verify) => app
                .tab()
                .share
                .as_ref()
                .map_or("", |s| s.permission().hint()),
            Some(Phase::Connected | Phase::Paused) => tr!(
                "Esc でパネルを閉じても共有は終了しません",
                "Sharing continues when you close with Esc."
            ),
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
                tr!(
                    "Tab 移動   Enter 決定   Esc 閉じる",
                    "Tab Move   Enter Select   Esc Close"
                ),
            );
        }
        self.draw_buttons(app, c, phase, review.as_ref(), None);
    }

    fn draw_room(&self, app: &App, c: &mut impl Canvas, view: Option<&View>) {
        let ui = app.colors();
        let (x, y) = Self::origin(app);
        let mut line = |row, text: &str, color| c.text(x + 20, y + row, Font::Small, color, text);
        let Some(view) = view else {
            line(
                64,
                tr!(
                    "AI 会話のみ · 画面や入力は共有しません",
                    "Chat only · No screen or input access"
                ),
                ui.accent,
            );
            line(
                101,
                tr!(
                    "AI に room_open での作成か参加を頼んでください",
                    "Ask the agent to create or join with room_open."
                ),
                ui.fg,
            );
            line(
                136,
                tr!(
                    "参加には相手の IPv4 アドレスとポートが必要です",
                    "To join, specify the peer’s IPv4 address and port."
                ),
                ui.muted,
            );
            return;
        };
        if let Some((_, check)) = view.prompt {
            match check {
                Confirmation::Start { local, join } => {
                    line(57, &format!("{}   ·   {local}", view.name), ui.accent);
                    if let Some(peer) = join {
                        line(88, &tr_format!("参加先   {peer}", "Join   {peer}"), ui.fg);
                    } else {
                        line(
                            88,
                            tr!("この LAN でルームを作成", "Create a room on this LAN"),
                            ui.fg,
                        );
                    }
                    line(
                        120,
                        tr!(
                            "相手と照合した後に会話と接続先を共有します",
                            "After pairing, share messages and peer addresses."
                        ),
                        ui.muted,
                    );
                    line(148, Permission::Room.hint(), ui.warning);
                }
                Confirmation::Dial(addr) => {
                    line(
                        63,
                        tr!("参加者から紹介された接続先", "A member suggested this peer"),
                        ui.fg,
                    );
                    line(98, &addr.to_string(), ui.accent);
                    line(
                        132,
                        tr!(
                            "相手の画面にあるアドレスと照合してください",
                            "Check the address on the other screen."
                        ),
                        ui.warning,
                    );
                }
                Confirmation::Match { peer, code } => {
                    line(55, &tr_format!("相手   {peer}", "Peer   {peer}"), ui.fg);
                    line(
                        84,
                        tr!(
                            "両方の PC で次の 2 行が一致することを確認",
                            "Compare both lines on the two PCs."
                        ),
                        ui.warning,
                    );
                    for (i, group) in [code >> 64, code & u64::MAX as u128].iter().enumerate() {
                        let hex = format!("{group:016X}");
                        line(
                            116 + i as i32 * 25,
                            &format!(
                                "{}   {}   {}   {}",
                                &hex[..4],
                                &hex[4..8],
                                &hex[8..12],
                                &hex[12..]
                            ),
                            ui.accent,
                        );
                    }
                }
            }
            return;
        }
        if view.ended {
            line(
                72,
                tr!("LAN 接続が終了しました", "LAN connection ended"),
                ui.warning,
            );
            line(
                114,
                match view.failure {
                    Some(Failure::PairingInterrupted) => tr!(
                        "照合が中断しました。拒否、時間切れ、満員の可能性があります",
                        "Pairing stopped. Possible refusal, timeout or full room."
                    ),
                    Some(Failure::ApprovalDeclinedOrExpired) => tr!(
                        "許可されなかったか、確認の期限が切れました",
                        "Approval was declined or expired."
                    ),
                    _ => tr!(
                        "接続先と LAN の許可を確認してください",
                        "Check LAN access and the peer address."
                    ),
                },
                ui.fg,
            );
            line(
                150,
                if view.can_reopen {
                    tr!(
                        "AI に room_open で再試行を依頼できます",
                        "Ask the agent to retry with room_open."
                    )
                } else {
                    tr!(
                        "このタブの共有を停止し、接続し直してください",
                        "Stop sharing this tab and reconnect."
                    )
                },
                ui.muted,
            );
            return;
        }
        let address = view.address.map(|a| a.to_string()).unwrap_or_default();
        line(49, &format!("{}   ·   {address}", view.name), ui.accent);
        let count = view.members.len();
        let unread = view.unread;
        let missing = view.missing;
        line(
            76,
            &tr_format!(
                "接続中 {count}   ·   未接続 {missing}   ·   未読 {unread}",
                "Connected {count}   ·   Missing {missing}   ·   Unread {unread}"
            ),
            ui.fg,
        );
        // Unreachable introductions can coexist with all seven member rows.
        let spacing = if view.full && missing > 0 { 18 } else { 21 };
        for (index, member) in view.members.iter().enumerate() {
            line(101 + index as i32 * spacing, member, ui.fg);
        }
        let mut disconnected = false;
        for (index, (member, reason)) in view.departed.iter().enumerate() {
            let (status, color) = match reason {
                Departure::Closed => (tr!("退出", "Left"), ui.muted),
                Departure::Timeout => (
                    tr!("切断（応答なし）", "Disconnected (timeout)"),
                    ui.warning,
                ),
                Departure::ConnectionError => (tr!("切断", "Disconnected"), ui.warning),
            };
            disconnected |= *reason != Departure::Closed;
            line(
                101 + (count + index) as i32 * spacing,
                &format!("{member}   ·   {status}"),
                color,
            );
        }
        if view.full || disconnected {
            line(
                if missing > 0 { 227 } else { 251 },
                if view.full && disconnected {
                    tr!(
                        "退出者を含め満員です。共有を停止して新しいルームへ",
                        "Full including past members. Stop sharing and start over."
                    )
                } else if disconnected {
                    tr!(
                        "このタブの共有を停止して参加し直してください",
                        "To reconnect, stop sharing this tab and rejoin."
                    )
                } else {
                    tr!(
                        "満員のため新規参加はできません。退出した人も数えます",
                        "Room full. People who left still count."
                    )
                },
                ui.warning,
            );
        }
        if view.retry {
            line(
                251,
                tr!(
                    "未接続の相手がいます。再試行には確認が必要です",
                    "Retry missing links and verify the addresses."
                ),
                ui.warning,
            );
        } else if missing > 0 {
            line(
                251,
                tr!(
                    "全員宛ての送信は接続中の相手だけに届きます",
                    "Broadcasts reach connected peers only."
                ),
                ui.warning,
            );
        } else if !view.full && !disconnected {
            line(
                251,
                tr!(
                    "終了するにはこのタブの共有を停止します",
                    "Stop sharing this tab to leave the room."
                ),
                ui.muted,
            );
        }
    }

    fn draw_buttons(
        &self,
        app: &App,
        c: &mut impl Canvas,
        phase: Option<Phase>,
        review: Option<&ReviewStatus>,
        room: Option<&View>,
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
        self.buttons(app, phase, review, room, |bx, by, w, button, label| {
            if (app.width < WIDTH || app.height < HEIGHT)
                && matches!(
                    button,
                    McpButton::Approve
                        | McpButton::Start
                        | McpButton::Resume
                        | McpButton::RoomDecision(_, true)
                )
            {
                c.text(
                    x + bx,
                    y + 210,
                    Font::Small,
                    ui.warning,
                    tr!(
                        "画面を広げて確認してください",
                        "Enlarge the window to review"
                    ),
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
                McpButton::RoomDecision(_, true)
                | McpButton::Start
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
            let fill = if hover {
                ui.hover
            } else if selected {
                ui.active
            } else {
                ui.side
            };
            let (fill, ink) = if entry.is_none() {
                ui.button(
                    selected || hover || self.focus.get() == Some(button),
                    fill,
                    ink,
                )
            } else {
                (fill, ink)
            };
            c.rect(x + bx, y + by, w, 32, 6, fill);
            if selected {
                c.rect(
                    x + bx + 9,
                    y + by + 29,
                    w - 18,
                    2,
                    1,
                    ui.on_highlight(ui.accent),
                );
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
