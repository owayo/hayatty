//! コマンドを選んだ時点の位置を記録する。出力本文は操作が決まるまで読まない。
use super::{Action, App, BAR, OverlayKey, Part, Target, TextPos};
use crate::paint::{Canvas, Font};

#[derive(Clone, Copy)]
enum Item {
    Copy(Part),
    Filter,
    Preview,
}

const ITEMS: &[(&str, Item)] = &[
    ("コマンドをコピー", Item::Copy(Part::Command)),
    ("出力をコピー", Item::Copy(Part::Output)),
    ("コマンドと出力をコピー", Item::Copy(Part::Both)),
    ("プロンプトをコピー", Item::Copy(Part::Prompt)),
    ("作業フォルダをコピー", Item::Copy(Part::Directory)),
    ("出力をフィルタ", Item::Filter),
    ("表示中の出力を MCP へ…", Item::Preview),
];
const ROW: i32 = 32;
const HEADER: i32 = 32;
const HEIGHT: i32 = HEADER + ITEMS.len() as i32 * ROW + 5;

pub struct OutputMenu {
    x: i32,
    y: i32,
    title: &'static str,
    prompt: TextPos,
    generation: u64,
    visible: Option<(TextPos, TextPos)>,
}

impl OutputMenu {
    fn bounds(&self, app: &App) -> (i32, i32, i32) {
        let width = (app.font.size * 12 + 32).max(228);
        (
            self.x.min(app.width - width - 8).max(1),
            self.y.min(app.height - HEIGHT - 6).max(1),
            width,
        )
    }

    fn current(&self, app: &App) -> bool {
        let tab = app.tab();
        tab.selected == Some(self.prompt)
            && !tab.term.alternate_screen()
            && tab.term.shell_directory().1 == self.generation
            && app.command_at_prompt(self.prompt).is_some()
    }

    pub(super) fn hit(&self, app: &App, x: i32, y: i32) -> Target {
        let (left, top, width) = self.bounds(app);
        let dy = y - top - HEADER;
        if (left..left + width).contains(&x)
            && (0..ITEMS.len() as i32 * ROW).contains(&dy)
            && self.current(app)
        {
            Target::Menu((dy / ROW) as usize)
        } else {
            Target::None
        }
    }

    pub(crate) fn draw(&self, app: &App, c: &mut impl Canvas) {
        let (x, y, width) = self.bounds(app);
        let ui = app.colors();
        let current = self.current(app);
        c.rect(x - 1, y - 1, width + 2, HEIGHT + 2, 9, ui.border);
        c.rect(x, y, width, HEIGHT, 8, ui.panel);
        if current {
            c.text(x + 15, y + 7, Font::Small, ui.muted, self.title);
            c.text(x + width - 38, y + 7, Font::Small, ui.muted, "Esc");
        } else {
            c.text(
                x + 15,
                y + 7,
                Font::Small,
                ui.warning,
                "メニューを開き直してください",
            );
        }
        for (i, (label, item)) in ITEMS.iter().enumerate() {
            let top = y + HEADER + ROW * i as i32;
            if current && app.hover == Target::Menu(i) {
                c.rect(x + 4, top, width - 8, ROW, 5, ui.active);
                c.rect(x + 5, top + 7, 3, ROW - 14, 1, ui.accent);
            }
            let color = match item {
                _ if !current => ui.muted,
                Item::Copy(_) => ui.fg,
                Item::Filter | Item::Preview => ui.accent,
            };
            c.text(
                x + 15,
                top + (ROW - app.font.size - 4) / 2,
                Font::Body,
                color,
                label,
            );
        }
    }
}

impl App {
    pub fn open_output_menu(&mut self) {
        if self.settings
            || self.rename.is_some()
            || self.filtering()
            || self.mcp_panel.is_some()
            || self.grid_picker.is_some()
            || self.menu.is_some()
            || self.selecting
            || !self.marked.is_empty()
            || self.reporting_drag()
            || self.tab().term.alternate_screen()
        {
            return;
        }
        if let Some(pin) = self.pinned.as_ref().filter(|p| p.name.is_some()) {
            let x = self
                .pinned_actions()
                .find(|b| b.3 == Target::PinnedMenu)
                .map_or(self.width, |b| b.0);
            self.show_output_menu(x, BAR, pin.prompt, "画面上端のコマンド");
        } else {
            let prompt = self.visible_blocks().flatten().last().map(|b| b.prompt);
            if let Some(prompt) = prompt {
                self.show_output_menu(self.width, BAR, prompt, "画面内の最後のコマンド");
            }
        }
    }

    pub(super) fn show_output_menu(
        &mut self,
        x: i32,
        y: i32,
        prompt: TextPos,
        title: &'static str,
    ) {
        let tab = self.tab();
        let Some(block) = self.command_at_prompt(prompt) else {
            return;
        };
        let visible = if self.presentation.held() {
            None
        } else {
            let start = block.output.max(tab.pos((0, 0)));
            let bottom = tab.pos((tab.term.rows() - 1, tab.term.cols()));
            let end = block
                .end
                .unwrap_or_else(|| tab.term.cursor_position())
                .min(bottom);
            (start < end).then_some((start, end))
        };
        self.menu = Some(Box::new(OutputMenu {
            x,
            y,
            title,
            prompt,
            visible,
            generation: tab.term.shell_directory().1,
        }));
        self.tab_mut().selected = Some(prompt);
        self.selection = None;
        self.hover = Target::None;
    }

    pub(super) fn finish_output_menu(&mut self, target: Target) -> Action {
        let Some(menu) = self.menu.take() else {
            return Action::None;
        };
        self.hover = Target::None;
        if let Target::Menu(i) = target
            && menu.current(self)
        {
            match ITEMS[i].1 {
                Item::Copy(part) => return Action::Copy(part),
                Item::Filter => self.toggle_filter(),
                Item::Preview => self.preview_output(menu.visible),
            }
        } else {
            self.tab_mut().selected = None;
        }
        Action::None
    }

    pub(super) fn output_menu_key(&mut self, key: OverlayKey, repeat: bool) -> Action {
        let current = match self.hover {
            Target::Menu(i) => Some(i),
            _ => None,
        };
        let last = ITEMS.len() - 1;
        let next = match key {
            OverlayKey::Activate => {
                if repeat || current.is_none() {
                    return Action::None;
                }
                return self.finish_output_menu(self.hover);
            }
            OverlayKey::Home | OverlayKey::Page(1) => 0,
            OverlayKey::End | OverlayKey::Page(_) => last,
            OverlayKey::Scroll(1) | OverlayKey::Tab { reverse: true } => {
                current.unwrap_or(0).checked_sub(1).unwrap_or(last)
            }
            OverlayKey::Scroll(_) | OverlayKey::Tab { reverse: false } => {
                current.map_or(0, |i| (i + 1) % ITEMS.len())
            }
        };
        self.hover = Target::Menu(next);
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{OverlayKey::*, TOP, tests::app};
    use crate::shell::Shell;
    use std::sync::mpsc;

    fn feed(app: &mut App, name: &str, text: &str) {
        app.tab_mut().term.feed(
            format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{text}\r\n\x1b]133;D;0\x07"
            )
            .as_bytes(),
        );
        app.sync_output();
    }

    #[test]
    fn keyboard_menu_prefers_the_pinned_output_and_keeps_repeats_out_of_the_shell() {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        let (_tx, output) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        let long = "日本語\r\n".repeat(25);
        feed(&mut a, "first", &long);
        feed(&mut a, "second", "short");
        assert_eq!(a.pinned_name(), Some("first"));
        a.open_output_menu();
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        a.write("ignored");
        a.paste("ignored");
        a.overlay_key(Scroll(1), false);
        assert_eq!(a.hover, Target::Menu(ITEMS.len() - 1));
        a.overlay_key(Tab { reverse: false }, false);
        assert_eq!(a.hover, Target::Menu(0));
        a.overlay_key(Scroll(-1), false);
        assert_eq!(a.overlay_key(Activate, true), Action::None);
        assert!(a.overlay_active(true, false));
        assert_eq!(a.overlay_key(Activate, false), Action::Copy(Part::Output));
        assert!(a.menu.is_none());
        assert!(a.overlay_active(true, true));
        assert_eq!(a.overlay_key(Activate, true), Action::None);
        assert!(!a.overlay_active(true, false));
        assert!(keys.try_recv().is_err());
        assert_eq!(a.copy_part(Part::Output), long.replace("\r\n", "\n"));

        a.open_output_menu();
        a.overlay_key(End, false);
        a.overlay_key(Tab { reverse: true }, false);
        a.overlay_key(Activate, false);
        assert!(a.filtering());
        assert_eq!(a.copy(), long.trim_end().replace("\r\n", "\n"));
        assert!(a.escape());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        a.open_output_menu();
        assert!(a.menu.is_none());
    }

    #[test]
    fn hit_testing_tracks_the_menu_after_resize_and_rejects_a_new_prompt() {
        let mut a = app();
        feed(&mut a, "first", "one");
        feed(&mut a, "second", "two");
        a.open_output_menu();
        a.overlay_key(Home, false);
        assert_eq!(a.overlay_key(Activate, false), Action::Copy(Part::Command));
        assert_eq!(a.copy_part(Part::Command), "$ second");
        a.context(950, TOP + 5);
        a.resize(520, 368);
        let menu = a.menu.as_ref().unwrap();
        let (x, y, w) = menu.bounds(&a);
        assert!(x > 0 && x + w < a.width && y > 0 && y + HEIGHT < a.height);
        for i in 0..ITEMS.len() {
            assert_eq!(a.hit(x + 5, y + HEADER + ROW * i as i32), Target::Menu(i));
        }
        let point = (x + 5, y + HEADER + ROW);
        assert_eq!(a.click(point.0, point.1), Action::Copy(Part::Output));
        assert_eq!(a.copy_part(Part::Output), "one");
        a.open_output_menu();
        a.overlay_key(End, false);
        feed(&mut a, "third", "three");
        assert!(!a.menu.as_ref().unwrap().current(&a));
        assert_eq!(a.overlay_key(Activate, false), Action::None);
        assert!(a.mcp_panel.is_none() && a.menu.is_none());
    }
}
