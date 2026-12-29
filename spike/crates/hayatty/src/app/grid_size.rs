//! Window size in terminal cells. The picker and its presets live only while open.
use super::{Action, App, BOTTOM, BOTTOM_PADDING, OverlayKey, PAD, Target};
use crate::{
    paint::{Canvas, Font},
    preferences,
};

const WIDTH: i32 = 452;
const HEIGHT: i32 = 282;
const PAGE: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    Field(usize),
    Preset(usize),
    Prev,
    Next,
    Add,
    Update,
    Remove,
    Cancel,
    Apply,
    Panel,
}

pub struct Picker {
    fields: [String; 2],
    focus: usize,
    replace: bool,
    sizes: Vec<(i32, i32)>,
    first: usize,
    selected: Option<usize>,
    message: Option<&'static str>,
}

impl Picker {
    fn new((cols, rows): (usize, usize), sizes: Option<Vec<(i32, i32)>>) -> Self {
        Self {
            fields: [cols.to_string(), rows.to_string()],
            focus: 0,
            replace: true,
            message: sizes
                .is_none()
                .then_some(tr!("設定を確認してください", "Check your settings")),
            sizes: sizes.unwrap_or_default(),
            selected: None,
            first: 0,
        }
    }

    fn focus(&mut self, field: usize) {
        self.focus = field;
        self.replace = true;
        self.message = None;
    }

    pub(super) fn input(&mut self, bytes: &[u8]) {
        let value = &mut self.fields[self.focus];
        if matches!(bytes, b"\x08" | b"\x7f") {
            if self.replace {
                value.clear();
            } else {
                value.pop();
            }
        } else if !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit) {
            let limit = [4, 3][self.focus];
            if bytes.len() + if self.replace { 0 } else { value.len() } > limit {
                return;
            }
            if self.replace {
                value.clear();
            }
            value.push_str(std::str::from_utf8(bytes).unwrap());
        } else {
            return;
        }
        self.replace = false;
        self.message = None;
    }

    fn values(&self) -> Result<(i32, i32), &'static str> {
        match (self.fields[0].parse(), self.fields[1].parse()) {
            (Ok(cols @ 8..=1000), Ok(rows @ 2..=500)) => Ok((cols, rows)),
            (Ok(8..=1000), _) => Err(tr!("行数は 2〜500 です", "Enter 2 to 500 rows")),
            _ => Err(tr!("列数は 8〜1000 です", "Enter 8 to 1000 columns")),
        }
    }

    fn change(
        &mut self,
        control: Control,
        save: impl FnOnce(&[(i32, i32)], &[(i32, i32)]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut sizes = self.sizes.clone();
        let selected = if control == Control::Remove {
            sizes.remove(
                self.selected
                    .ok_or(tr!("サイズを選んでください", "Select a size"))?,
            );
            None
        } else {
            let size = self.values()?;
            if sizes.contains(&size) {
                return Err(tr!("すでに登録されています", "Size already saved"));
            }
            if control == Control::Add {
                if sizes.len() >= preferences::SIZE_LIMIT {
                    return Err(tr!("登録は 100 件までです", "Limit of 100 sizes"));
                }
                sizes.push(size);
                Some(sizes.len() - 1)
            } else {
                let index = self
                    .selected
                    .ok_or(tr!("サイズを選んでください", "Select a size"))?;
                sizes[index] = size;
                Some(index)
            }
        };
        save(&self.sizes, &sizes)?;
        self.sizes = sizes;
        self.selected = selected;
        self.first =
            selected.unwrap_or(self.first.min(self.sizes.len().saturating_sub(1))) / PAGE * PAGE;
        Ok(())
    }

    fn origin(app: &App) -> (i32, i32) {
        let right = app
            .grid_button
            .get()
            .map_or(app.width - PAD, |(_, end)| end);
        ((right - WIDTH).max(8), app.height - BOTTOM - HEIGHT - 5)
    }

    // The same rectangles drive both painting and pointer hit testing.
    fn controls(&self) -> impl Iterator<Item = (Control, i32, i32, i32)> {
        use Control::*;
        [
            (Prev, 110, 46, 32),
            (Next, 146, 46, 32),
            (Field(0), 208, 79, 100),
            (Field(1), 332, 79, 100),
            (Add, 208, 133, 70),
            (Update, 285, 133, 70),
            (Remove, 362, 133, 70),
            (Cancel, 208, 230, 116),
            (Apply, 332, 230, 100),
        ]
        .into_iter()
        .chain(
            (self.first..self.sizes.len())
                .take(PAGE)
                .enumerate()
                .map(|(row, i)| (Preset(i), 16, 84 + 37 * row as i32, 162)),
        )
    }

    fn enabled(&self, control: Control) -> bool {
        match control {
            Control::Prev => self.first > 0,
            Control::Next => self.first + PAGE < self.sizes.len(),
            Control::Update | Control::Remove => self.selected.is_some(),
            _ => true,
        }
    }

    pub(super) fn hit(&self, app: &App, x: i32, y: i32) -> Target {
        let (left, top) = Self::origin(app);
        let (x, y) = (x - left, y - top);
        for (control, dx, dy, w) in self.controls() {
            if (dx..dx + w).contains(&x) && (dy..dy + 33).contains(&y) && self.enabled(control) {
                return Target::Grid(control);
            }
        }
        if (0..WIDTH).contains(&x) && (0..HEIGHT).contains(&y) {
            Target::Grid(Control::Panel)
        } else {
            Target::None
        }
    }

    pub(crate) fn draw(&self, app: &App, c: &mut impl Canvas) {
        use Control::*;
        let (x, y) = Self::origin(app);
        let ui = app.colors();
        c.rect(x - 1, y - 1, WIDTH + 2, HEIGHT + 2, 11, ui.border);
        c.rect(x, y, WIDTH, HEIGHT, 10, ui.panel);
        c.text(
            x + 18,
            y + 10,
            Font::Strong,
            ui.fg,
            tr!("ウィンドウサイズ", "Window size"),
        );
        c.text(
            x + 18,
            y + 54,
            Font::Small,
            ui.muted,
            tr!("サイズ一覧", "Saved sizes"),
        );
        c.rect(x + 192, y + 50, 1, 214, 0, ui.separator());
        c.text(
            x + 208,
            y + 54,
            Font::Small,
            ui.muted,
            tr!("列数", "Columns"),
        );
        c.text(x + 332, y + 54, Font::Small, ui.muted, tr!("行数", "Rows"));
        c.text(
            x + 314,
            y + 79 + (29 - app.font.size) / 2,
            Font::Status,
            ui.muted,
            "×",
        );
        if self.sizes.is_empty() {
            c.text(
                x + 19,
                y + 96,
                Font::Small,
                ui.muted,
                tr!("登録なし", "No saved sizes"),
            );
        }
        if let Some(message) = self.message {
            c.text(x + 208, y + 185, Font::Small, ui.warning, message);
        }
        for (control, dx, dy, w) in self.controls() {
            let (left, top) = (x + dx, y + dy);
            let enabled = self.enabled(control);
            let hover = app.hover == Target::Grid(control);
            let focused = control == Field(self.focus);
            let selected = matches!(control, Preset(i) if self.selected == Some(i));
            let field = matches!(control, Field(_));
            let mut ink = if !enabled {
                ui.muted
            } else if control == Remove {
                ui.negative
            } else {
                ui.fg
            };
            let fill = if control == Apply {
                ink = ui.base;
                if hover { ui.fg } else { ui.accent }
            } else if selected || (focused && self.replace) {
                ink = ui.on_highlight(ui.accent);
                ui.active
            } else if hover {
                ui.hover
            } else if field {
                ui.base
            } else if enabled {
                ui.bar
            } else {
                ui.panel
            };
            if field || selected {
                c.rect(
                    left - 1,
                    top - 1,
                    w + 2,
                    35,
                    6,
                    if focused || selected {
                        ui.accent
                    } else {
                        ui.border
                    },
                );
            }
            let (fill, ink) = if enabled && !field {
                ui.button(selected || hover || control == Apply, fill, ink)
            } else {
                (fill, ink)
            };
            c.rect(left, top, w, 33, 5, fill);
            let size;
            let text = match control {
                Field(i) => self.fields[i].as_str(),
                Preset(i) => {
                    let (cols, rows) = self.sizes[i];
                    size = format!("{cols} × {rows}");
                    size.as_str()
                }
                Prev => "‹",
                Next => "›",
                Add => tr!("追加", "Add"),
                Update => tr!("更新", "Update"),
                Remove => tr!("削除", "Delete"),
                Cancel => tr!("キャンセル", "Cancel"),
                Apply => tr!("適用", "Apply"),
                Panel => continue,
            };
            let font = if field || matches!(control, Preset(_)) {
                Font::Status
            } else {
                Font::Body
            };
            let width = c.text_width(font, text);
            let tx = left + (w - width) / 2;
            c.text(tx, top + (29 - app.font.size) / 2, font, ink, text);
            if focused && !self.replace {
                c.rect(tx + width + 1, top + 7, 1, 19, 0, ui.accent);
            }
        }
    }
}

// With a fixed split tree, each pane grows monotonically along each axis.
// Keep any partial cell on an unchanged axis instead of snapping the divider.
fn fit_axis(
    mut low: i32,
    mut high: i32,
    current: i32,
    target: usize,
    cells: impl Fn(i32) -> usize,
) -> i32 {
    if (low..=high).contains(&current) && cells(current) == target {
        return current;
    }
    while low < high {
        let mid = low + (high - low) / 2;
        if cells(mid) < target {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

impl App {
    pub(super) fn open_grid_picker(&mut self) {
        self.stop_mouse();
        self.marked.clear();
        self.grid_picker = Some(Box::new(Picker::new(
            self.size(),
            preferences::load_sizes(),
        )));
    }

    pub(super) fn grid_click(&mut self, control: Control) -> Action {
        use Control::*;
        let Some(picker) = &mut self.grid_picker else {
            return Action::None;
        };
        match control {
            Field(i) => picker.focus(i),
            Preset(i) => {
                let (cols, rows) = picker.sizes[i];
                picker.selected = Some(i);
                picker.fields = [cols.to_string(), rows.to_string()];
                picker.focus(0);
            }
            Prev | Next => {
                picker.first = if control == Prev {
                    picker.first - PAGE
                } else {
                    picker.first + PAGE
                };
                picker.selected = None;
                picker.message = None;
            }
            Add | Update | Remove => {
                picker.message = Some(match picker.change(control, preferences::save_sizes) {
                    Ok(()) if control == Remove => tr!("一覧から削除しました", "Size deleted"),
                    Ok(()) => tr!("一覧に保存しました", "Size saved"),
                    Err(message) => message,
                });
            }
            Apply => match picker.values() {
                Ok((cols, rows)) => return Action::Resize(cols, rows),
                Err(message) => picker.message = Some(message),
            },
            Cancel => {
                self.escape();
            }
            Panel => {}
        }
        Action::None
    }

    pub(super) fn grid_key(&mut self, key: OverlayKey, repeat: bool) -> Action {
        let picker = self.grid_picker.as_mut().unwrap();
        match key {
            OverlayKey::Tab { .. } => picker.focus(1 - picker.focus),
            OverlayKey::Activate if !repeat => return self.grid_click(Control::Apply),
            OverlayKey::Scroll(n) => {
                let i = picker.focus;
                let value = picker.fields[i].parse::<i32>().unwrap_or_default();
                picker.fields[i] = (value + n).clamp(1, [1000, 500][i]).to_string();
                picker.focus(i);
            }
            _ => {}
        }
        Action::None
    }

    // Invert grid_for, allowing a partial last cell at the native minimum size.
    pub fn grid_window_size(
        &self,
        cols: i32,
        rows: i32,
        minimum: (i32, i32),
        maximum: (i32, i32),
    ) -> Result<(i32, i32), &'static str> {
        let target = (cols as usize, rows as usize);
        let content = 2 * PAD + cols * self.font.cell_width();
        // With the sidebar at half the window, the first width that fits is 2 * content - 1.
        let mut width = (content + self.left_for(2 * content - 1)).max(minimum.0);
        let bottom = self.row_grid().bottom_of(rows);
        let mut height = (bottom + BOTTOM + BOTTOM_PADDING).max(minimum.1);

        if self.split_view()
            && (width..=maximum.0).contains(&self.width)
            && (height..=maximum.1).contains(&self.height)
            && self.size() == target
        {
            return Ok((self.width, self.height));
        }

        // A zoomed or narrow window can show just one pane. Allow that only
        // while it stays that way, and never hide a visible split to make it fit.
        let actual = if self.split_view()
            && (self.dividers().next().is_some() || self.split_grid_for(width, height).is_some())
        {
            let grid = |w, h| self.split_grid_for(w, h).unwrap_or_default();
            width = fit_axis(width, maximum.0, self.width, target.0, |w| {
                grid(w, maximum.1).0
            });
            height = fit_axis(height, maximum.1, self.height, target.1, |h| {
                grid(width, h).1
            });
            grid(width, height)
        } else {
            self.grid_for(width, height)
        };

        if actual.0 > target.0 || actual.1 > target.1 {
            return Err(tr!("最小サイズを下回ります", "Below minimum size"));
        }
        if width > maximum.0 || height > maximum.1 || actual != target {
            return Err(tr!("画面に収まりません", "Too large for screen"));
        }
        Ok((width, height))
    }

    pub fn grid_resized(&mut self, result: Result<(), &'static str>) {
        if let Some(picker) = &mut self.grid_picker {
            if let Err(message) = result {
                picker.message = Some(message);
            } else {
                self.escape();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{TOP, tests::app},
        paint::{self, UiIcon},
        shell::{Input, Shell},
    };
    use std::sync::mpsc;

    #[test]
    fn grid_dimensions_round_trip_for_each_sidebar_and_font_size() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        for sidebar in [false, true] {
            a.sidebar = sidebar;
            for size in [10, 13, 24] {
                a.font.terminal_size = size;
                let (w, h) = a.grid_window_size(100, 30, (0, 0), (4000, 3000)).unwrap();
                let line = a.font.line_height();
                assert_eq!(h - BOTTOM - (TOP + 30 * line), 24);
                assert_eq!(a.grid_for(w, h - 1), (100, 29));
                assert_eq!(a.grid_for(w, h), (100, 30));
                assert_eq!(a.grid_for(w, h + line - 1), (100, 30));
                assert_eq!(a.grid_for(w, h + line), (100, 31));
                assert!(
                    a.grid_window_size(100, 30, (w + 1, h + 1), (4000, 3000))
                        .is_ok()
                );
                assert!(
                    a.grid_window_size(100, 30, (w + a.font.cell_width(), h), (4000, 3000))
                        .is_err()
                );
                assert!(a.grid_window_size(100, 30, (0, 0), (w, h - 1)).is_err());
            }
        }
    }

    const SCREEN: (i32, i32) = (4000, 3000);

    fn apply_size(a: &mut App, cols: i32, rows: i32) {
        assert_eq!(a.grid_click(Control::Apply), Action::Resize(cols, rows));
        let (w, h) = a.grid_window_size(cols, rows, (0, 0), SCREEN).unwrap();
        a.resize(w, h);
        a.grid_resized(Ok(()));
        assert_eq!(a.size(), (cols as usize, rows as usize));
        assert_eq!((a.tab().term.cols(), a.tab().term.rows()), a.size());
    }

    #[test]
    fn applying_the_picker_sizes_the_active_terminal_and_pty() {
        for split in [None, Some(false), Some(true)] {
            let mut a = app();
            a.font = preferences::Fonts::defaults();
            let (w, h) = a.grid_window_size(160, 40, (0, 0), SCREEN).unwrap();
            a.resize(w, h);
            if let Some(down) = split {
                assert!(a.pane_key('d', down));
                assert_eq!(a.panes().count(), 2);
            }
            let (tx, input) = mpsc::channel();
            a.tab_mut().shell = Some(Shell::mock(tx, mpsc::channel().1));
            let (cols, rows) = a.size();
            a.open_grid_picker();
            apply_size(&mut a, cols as i32, rows as i32);
            assert_eq!((a.width, a.height), (w, h));
            assert!(input.try_recv().is_err());

            a.open_grid_picker();
            a.write(b"92");
            a.grid_click(Control::Field(1));
            a.write(b"25");
            apply_size(&mut a, 92, 25);
            assert!(matches!(input.try_recv(), Ok(Input::Resize(92, 25))));
            assert!(input.try_recv().is_err());
        }
    }

    #[test]
    fn nested_splits_keep_their_ratios_and_respect_window_limits() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        a.font.terminal_size = 12;
        a.set_display_scale(1.25);
        let (w, h) = a.grid_window_size(160, 40, (0, 0), SCREEN).unwrap();
        a.resize(w + 3, h + 5);
        a.pane_key('d', false);
        let bar = a.dividers().next().unwrap();
        assert!(a.begin_divider(bar.left + 1, bar.top));
        assert!(a.drag_divider(bar.left - 90, bar.top));
        a.stop_divider();
        a.pane_key('←', false);
        a.pane_key('d', true);
        a.pane_key('↑', false);
        assert_eq!(a.panes().count(), 3);
        let before = a.pane_area();
        let (cols, rows) = a.size();
        a.open_grid_picker();
        apply_size(&mut a, cols as i32, rows as i32);
        assert_eq!((a.width, a.height), (w + 3, h + 5));
        assert_eq!(a.pane_area(), before);

        let (width, height) = a.grid_window_size(80, 30, (0, 0), SCREEN).unwrap();
        assert_eq!(
            a.grid_window_size(80, 30, (0, 0), (width - 1, height)),
            Err(tr!("画面に収まりません", "Too large for screen"))
        );
        assert_eq!(
            a.grid_window_size(80, 30, (0, 0), (width, height - 1)),
            Err(tr!("画面に収まりません", "Too large for screen"))
        );
        assert_eq!(
            a.grid_window_size(79, 29, (width, height), SCREEN),
            Err(tr!("最小サイズを下回ります", "Below minimum size"))
        );
        assert_eq!(a.pane_area(), before);
        a.resize(width, height);
        assert_eq!(a.size(), (80, 30));
        assert_eq!(a.panes().count(), 3);
    }

    #[test]
    fn resizing_from_a_single_visible_pane_accounts_for_splits_that_reappear() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        let (w, h) = a.grid_window_size(96, 30, (0, 0), SCREEN).unwrap();
        let (narrow, _) = a.grid_window_size(16, 30, (0, 0), SCREEN).unwrap();
        a.resize(w, h);
        a.pane_key('d', false);
        a.pane_key('z', false);
        assert_eq!(
            a.grid_window_size(80, 24, (0, 0), SCREEN)
                .map(|(w, h)| a.grid_for(w, h)),
            Ok((80, 24))
        );
        a.pane_key('z', false);
        a.resize(narrow, h);
        assert_eq!(a.panes().count(), 1);
        assert_eq!(a.grid_window_size(16, 30, (0, 0), SCREEN), Ok((narrow, h)));
        let (w, h) = a.grid_window_size(80, 24, (0, 0), SCREEN).unwrap();
        a.resize(w, h);
        assert_eq!(a.panes().count(), 2);
        assert_eq!(a.size(), (80, 24));
    }

    #[test]
    fn saved_sizes_follow_edits_only_after_successful_writes() {
        use Control::*;
        let mut picker = Picker::new((88, 28), Some((80..85).map(|cols| (cols, 24)).collect()));
        let mut stored = picker.sizes.clone();
        let mut save = |old: &[(i32, i32)], new: &[(i32, i32)]| {
            assert_eq!(old, stored);
            stored = new.to_vec();
            Ok(())
        };
        picker.change(Add, &mut save).unwrap();
        assert_eq!(picker.first, PAGE);
        assert_eq!(picker.selected, Some(PAGE));
        assert!(picker.change(Add, &mut save).is_err());
        picker.input(b"92");
        picker.change(Update, &mut save).unwrap();
        assert_eq!(picker.sizes[PAGE], (92, 28));
        assert!(picker.change(Remove, |_, _| Err("failed")).is_err());
        assert_eq!(picker.sizes[PAGE], (92, 28));
        picker.change(Remove, &mut save).unwrap();
        assert_eq!(picker.sizes, stored);
        assert_eq!(picker.first, 0);
        assert_eq!(picker.selected, None);
    }

    #[derive(Default)]
    struct Bar(Option<(i32, i32)>);
    impl Canvas for Bar {
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
        fn text_width(&self, _: Font, text: &str) -> i32 {
            text.chars().count() as i32 * 9
        }
        fn text(&mut self, x: i32, y: i32, _: Font, _: u32, text: &str) {
            if text.contains(" × ") && y >= 600 - BOTTOM {
                self.0 = Some((x, y));
            }
        }
    }

    #[test]
    fn clicking_the_drawn_size_keeps_edits_out_of_the_shell() {
        let mut a = app();
        a.font = preferences::Fonts::defaults();
        let (input, keys) = mpsc::channel();
        let (_, output) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        let mut bar = Bar::default();
        paint::draw(&a, &mut bar);
        let (x, y) = bar.0.unwrap();
        assert_eq!(a.hit(x, y), Target::GridSize);
        a.click(x, y);
        let picker = a.grid_picker.as_ref().unwrap();
        let (cols, rows) = a.size();
        assert_eq!(picker.values(), Ok((cols as i32, rows as i32)));
        a.write(b"0");
        assert_eq!(a.overlay_key(OverlayKey::Activate, false), Action::None);
        a.write(b"\x08");
        a.paste("96");
        a.overlay_key(OverlayKey::Tab { reverse: false }, false);
        a.write(b"31");
        a.paste("123\r");
        assert_eq!(
            a.overlay_key(OverlayKey::Activate, false),
            Action::Resize(96, 31)
        );
        assert!(keys.try_recv().is_err());
        a.grid_resized(Err("test"));
        assert!(a.grid_picker.is_some());
        assert!(a.escape());
        assert_eq!(a.size(), (cols, rows));
        a.click(x, y);
        a.grid_picker = Some(Box::new(Picker::new(a.size(), Some(vec![(80, 24)]))));
        let (left, top) = Picker::origin(&a);
        a.click(left + 32, top + 90);
        assert_eq!(a.click(left + 352, top + 245), Action::Resize(80, 24));
        let (w, h) = a.grid_window_size(80, 24, (0, 0), (4000, 3000)).unwrap();
        a.resize(w, h);
        a.grid_resized(Ok(()));
        assert!(a.grid_picker.is_none());
        assert_eq!(a.size(), (80, 24));
        assert!(matches!(keys.try_recv(), Ok(Input::Resize(80, 24))));
        assert!(keys.try_recv().is_err());
        assert!(a.grid_button.get().is_none());
    }
}
