//! ローカルの共有一覧。開いた時点で行を固定し、終了した共有の行は詰めない。
use super::{App, LIMIT, Phase};
use crate::paint::{Canvas, Font, UiIcon};

pub(super) struct SharedTab {
    workspace: usize,
    tab: usize,
    target: String,
    label: String,
}

impl SharedTab {
    pub(super) fn collect_from(app: &App) -> Vec<Self> {
        let mut entries = Vec::new();
        for ws in &app.spaces {
            for tab in &ws.tabs {
                if let Some(share) = &tab.share {
                    entries.push(Self {
                        workspace: ws.id,
                        tab: tab.id,
                        target: share.target.clone(),
                        label: tr_format!(
                            "ワークスペース {}   /   タブ {}",
                            "Workspace {}   /   Tab {}",
                            ws.id,
                            tab.id
                        ),
                    });
                }
            }
        }
        debug_assert!(entries.len() <= LIMIT);
        entries
    }

    pub(super) fn locate(&self, app: &App) -> Option<(usize, usize, Phase)> {
        let (i, ws) = app
            .spaces
            .iter()
            .enumerate()
            .find(|(_, ws)| ws.id == self.workspace)?;
        let (j, tab) = ws.tabs.iter().enumerate().find(|(_, t)| t.id == self.tab)?;
        let share = tab.share.as_ref()?;
        let phase = share.phase();
        (share.target == self.target && phase != Phase::Closed).then_some((i, j, phase))
    }

    pub(super) fn draw_row(&self, app: &App, c: &mut impl Canvas, x: i32, y: i32, phase: Phase) {
        let ui = app.colors();
        use crate::mcp::room::Notice;
        let notice = if phase == Phase::Connected {
            self.locate(app)
                .and_then(|(i, j, _)| app.spaces[i].tabs[j].share.as_ref()?.room_notice())
        } else {
            None
        };
        let (label, color) = match phase {
            Phase::Waiting => (tr!("接続待ち", "Listening"), ui.muted),
            Phase::Verify => (tr!("許可待ち", "Pending"), ui.warning),
            Phase::Connected => match notice {
                Some(Notice::Approval) => (tr!("許可待ち", "Pending"), ui.warning),
                Some(Notice::Check { unread: true }) => {
                    (tr!("未読・要確認", "Check · New"), ui.accent)
                }
                Some(Notice::Check { unread: false }) => (tr!("要確認", "Check"), ui.warning),
                Some(Notice::Unread) => (tr!("未読あり", "Unread"), ui.accent),
                None => (tr!("接続中", "Connected"), ui.positive),
            },
            Phase::Paused => (tr!("一時停止中", "Paused"), ui.warning),
            Phase::Closed => (tr!("共有終了", "Ended"), ui.muted),
        };
        let active = self.workspace == app.workspace().id && self.tab == app.tab().id;
        if active && phase != Phase::Closed {
            c.rect(x + 2, y + 6, 3, 20, 1, ui.accent);
        }
        if matches!(phase, Phase::Connected | Phase::Paused) {
            c.ui_icon(x + 14, y + 8, UiIcon::Mcp, ui.light);
        }
        c.text(
            x + 40,
            y + 7,
            Font::Small,
            if phase == Phase::Closed {
                ui.muted
            } else {
                ui.fg
            },
            &self.label,
        );
        c.text(x + 324, y + 7, Font::Small, color, label);
        if phase != Phase::Closed {
            c.text(x + 414, y + 6, Font::Strong, ui.muted, "›");
        }
    }
}
