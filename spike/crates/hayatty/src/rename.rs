use crate::{
    app::{App, Target},
    emoji::{Item, Picker},
    paint::{Canvas, Font},
    theme::Theme,
};
use unicode_segmentation::UnicodeSegmentation;

pub struct Editor {
    workspace: usize,
    tab: Option<usize>,
    name: String,
    name_edited: bool,
    emoji: String,
    emoji_edited: bool,
    save_failed: bool,
    icon_field: bool,
    pub selected: bool,
    pub picker: Option<Box<Picker>>,
}

impl Editor {
    pub fn text(&self) -> &str {
        if let Some(p) = &self.picker {
            return &p.query;
        }
        if self.icon_field {
            &self.emoji
        } else {
            &self.name
        }
    }
    pub fn input_origin(&self, x: i32, y: i32) -> (i32, i32) {
        if self.icon_field {
            (x + 28, y + 136)
        } else {
            (x + 32, y + 64)
        }
    }
    pub fn pick(&mut self, item: Option<Item>) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if item == Some(Item::Back) {
            self.picker = None;
            return;
        }
        let choice = match item {
            Some(item) => picker.choose(item),
            None => picker.current(),
        };
        if let Some(glyph) = choice {
            self.emoji = glyph.to_string();
            self.emoji_edited = true;
            self.picker = None;
            self.selected = true;
        }
    }
    pub fn switch(&mut self) {
        if self.tab.is_none() {
            self.icon_field = !self.icon_field;
        }
        self.selected = true;
    }
    #[cfg(windows)]
    pub(crate) fn icon_field_active(&self) -> bool {
        self.icon_field && self.picker.is_none()
    }
    pub(crate) fn open_picker(&mut self) {
        self.picker = Some(Box::new(Picker::new(&self.emoji)));
    }
    pub fn input(&mut self, text: &str) {
        if let Some(p) = &mut self.picker {
            p.input(text);
            return;
        }
        let field = if self.icon_field {
            &mut self.emoji
        } else {
            &mut self.name
        };
        if text == "\x08" || text == "\x7f" {
            if self.selected {
                field.clear();
            } else if let Some((pos, _)) = field.grapheme_indices(true).next_back() {
                field.truncate(pos);
            }
        } else {
            let clean: String = text.chars().filter(|c| !c.is_control()).take(256).collect();
            if clean.is_empty() {
                return;
            }
            if self.selected {
                field.clear();
            }
            field.push_str(&clean);
            let max = if self.icon_field { 1 } else { 64 };
            if let Some((pos, _)) = field.grapheme_indices(true).nth(max) {
                field.truncate(pos);
            }
        }
        self.emoji_edited |= self.icon_field;
        self.name_edited |= !self.icon_field;
        self.selected = false;
    }
    fn height(&self) -> i32 {
        if self.tab.is_some() { 174 } else { 258 }
    }
    pub fn origin(&self, w: i32, h: i32) -> (i32, i32) {
        ((w - 444) / 2, (h - self.height()) / 2)
    }
    pub fn draw(&self, c: &mut impl Canvas, ui: &Theme, w: i32, h: i32, marked: &str) {
        let (x, y) = self.origin(w, h);
        let bottom = y + self.height();
        c.rect(x - 1, y - 1, 446, self.height() + 2, 12, ui.border);
        c.rect(x, y, 444, self.height(), 11, ui.panel);
        c.text(
            x + 20,
            y + 14,
            Font::Strong,
            ui.fg,
            if self.tab.is_some() {
                tr!("タブ名を変更", "Rename tab")
            } else {
                tr!("ワークスペース名を変更", "Rename workspace")
            },
        );
        c.rect(
            x + 20,
            y + 53,
            404,
            40,
            6,
            if self.icon_field {
                ui.border
            } else {
                ui.accent
            },
        );
        c.rect(x + 21, y + 54, 402, 38, 5, ui.side);
        let mut name = self.name.as_str();
        if !self.icon_field && self.selected {
            name = "";
        }
        let mut shown = format!("{name}{}", if self.icon_field { "" } else { marked });
        if self.selected && !self.icon_field && marked.is_empty() {
            shown = self.name.clone();
        }
        while c.text_width(Font::Body, &shown) > 377 && !shown.is_empty() {
            let cut = shown.graphemes(true).next().unwrap().len();
            shown.drain(..cut);
        }
        let width = c.text_width(Font::Body, &shown);
        let mut ink = if shown.is_empty() { ui.muted } else { ui.fg };
        if self.icon_field {
            let (left, top) = self.input_origin(x, y);
            c.field_caret(left, top);
        } else {
            c.field_caret(x + 31 + width, y + 62);
            if self.selected && width > 0 && marked.is_empty() {
                ink = ui.on_highlight(ink);
                c.rect(x + 29, y + 60, width + 3, 27, 3, ui.selection);
            } else {
                c.rect(x + 31 + width, y + 62, 1, 22, 0, ui.accent);
            }
        }
        c.text(
            x + 31,
            y + 62,
            Font::Body,
            ink,
            if shown.is_empty() {
                tr!(
                    "空欄で既定の名前に戻す",
                    "Leave blank to restore default name"
                )
            } else {
                &shown
            },
        );
        if self.tab.is_none() {
            c.text(
                x + 20,
                y + 104,
                Font::Small,
                ui.muted,
                tr!("絵文字（任意）", "Emoji (optional)"),
            );
            c.rect(
                x + 20,
                y + 130,
                40,
                36,
                6,
                if self.icon_field {
                    ui.accent
                } else {
                    ui.border
                },
            );
            c.rect(x + 21, y + 131, 38, 34, 5, ui.side);
            if self.emoji.is_empty() {
                c.text(x + 33, y + 137, Font::Body, ui.muted, "＋");
            } else {
                c.emoji(x + 28, y + 136, ui.fg, ui.side, &self.emoji);
            }
            let (fill, ink) = ui.button(false, ui.line, ui.fg);
            c.rect(x + 70, y + 130, 148, 36, 6, fill);
            let label = tr!("絵文字を選択", "Select emoji");
            c.text(
                x + 144 - c.text_width(Font::Body, label) / 2,
                y + 137,
                Font::Body,
                ink,
                label,
            );
            c.text(x + 379, y + 137, Font::Body, ui.accent, tr!("なし", "None"));
        }
        if self.save_failed {
            c.text(
                x + 20,
                bottom - 45,
                Font::Small,
                ui.negative,
                tr!("絵文字を保存できません", "Could not save emoji"),
            );
        } else {
            c.text(
                x + 20,
                bottom - 45,
                Font::Small,
                ui.muted,
                if cfg!(windows) && self.icon_field {
                    tr!("Space で絵文字を選択", "Space to pick emoji")
                } else {
                    tr!("Enter で保存", "Enter to save")
                },
            );
        }
        let (fill, ink) = ui.button(false, ui.line, ui.fg);
        c.rect(x + 204, bottom - 54, 116, 36, 6, fill);
        c.text(
            x + 214,
            bottom - 47,
            Font::Body,
            ink,
            tr!("キャンセル", "Cancel"),
        );
        let (fill, ink) = ui.button(true, ui.accent, ui.base);
        c.rect(x + 330, bottom - 54, 94, 36, 6, fill);
        c.text(
            x + 377 - c.text_width(Font::Strong, tr!("保存", "Save")) / 2,
            bottom - 47,
            Font::Strong,
            ink,
            tr!("保存", "Save"),
        );
    }
}

impl App {
    pub fn begin_rename(&mut self, target: Target) -> bool {
        let (ws, tab, name) = match target {
            Target::Workspace(i) => (i, None, self.spaces[i].display_name(self)),
            Target::Tab(i) => (
                self.current,
                Some(self.workspace().tabs[i].id),
                self.workspace().tabs[i].display_name(),
            ),
            _ => return false,
        };
        let space = &self.spaces[ws];
        self.rename = Some(Editor {
            workspace: space.id,
            tab,
            name: name.into_owned(),
            name_edited: false,
            emoji: space.emoji.clone(),
            emoji_edited: false,
            save_failed: false,
            icon_field: false,
            selected: true,
            picker: None,
        });
        self.marked.clear();
        self.selection = None;
        true
    }
    pub fn finish_rename(&mut self, save: bool) {
        self.marked.clear();
        let Some(mut edit) = self.rename.take() else {
            return;
        };
        if !save {
            return;
        }
        let Some(ws) = self.spaces.iter_mut().find(|w| w.id == edit.workspace) else {
            return;
        };
        let name = edit.name.trim();
        let custom = (!name.is_empty()).then(|| name.to_owned());
        if let Some(id) = edit.tab {
            if let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == id) {
                tab.custom_name = custom;
            }
        } else {
            if edit.emoji_edited {
                let emoji = edit.emoji.trim();
                if self
                    .directory_emojis
                    .remember(&ws.tabs[0].dir, emoji)
                    .is_err()
                {
                    edit.save_failed = true;
                    self.rename = Some(edit);
                    return;
                }
                ws.emoji = emoji.to_owned();
            }
            // Saving just an emoji must not freeze the suggested workspace name.
            if edit.name_edited {
                ws.custom_name = custom;
            }
        }
    }
    pub fn rename_click(&mut self, x: i32, y: i32) {
        let Some(edit) = &mut self.rename else {
            return;
        };
        if let Some(picker) = &edit.picker {
            if let Some(item) = picker.hit(self.width, self.height, x, y) {
                edit.pick(Some(item));
                self.hover = Target::None;
                self.marked.clear();
            }
            return;
        }
        let (left, top) = edit.origin(self.width, self.height);
        let (x, y) = (x - left, y - top);
        let h = edit.height();
        if (h - 54..h - 18).contains(&y) && (204..424).contains(&x) {
            self.finish_rename(x >= 330);
        } else if (20..424).contains(&x) && (53..93).contains(&y) {
            edit.icon_field = false;
            edit.selected = true;
        } else if edit.tab.is_none() && (130..166).contains(&y) && (20..424).contains(&x) {
            edit.icon_field = true;
            edit.selected = true;
            if x >= 368 {
                edit.emoji.clear();
                edit.emoji_edited = true;
            } else if (70..218).contains(&x) {
                edit.open_picker();
                self.hover = Target::None;
                self.marked.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emoji_and_backspace_use_whole_graphemes() {
        let mut editor = Editor {
            workspace: 1,
            tab: None,
            name: "old".into(),
            name_edited: false,
            emoji: String::new(),
            emoji_edited: false,
            save_failed: false,
            icon_field: false,
            selected: true,
            picker: None,
        };
        editor.input("新しい名前");
        editor.switch();
        editor.input("🧑‍💻🎲");
        assert_eq!(editor.text(), "🧑‍💻");
        editor.input("\x08");
        assert_eq!(editor.emoji, "");
        assert_eq!(editor.name, "新しい名前");
    }
}
