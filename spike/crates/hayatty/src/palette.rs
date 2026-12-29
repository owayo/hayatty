//! The editor keeps a draft. Rendering uses it immediately, disk writes happen only on Apply.
use crate::{
    paint::{Canvas, Font},
    theme::{Theme, brightness, parse_rgb},
};

pub const HEIGHT: i32 = 350;
const TILE: i32 = 19;
const SWATCH_X: i32 = 23;
const SWATCH_Y: i32 = 96;
const SLIDER_X: i32 = 52;
const SLIDER_Y: i32 = 215;
const STEPS: i32 = 384;
/// カーソルの見本を描く位置と大きさ。カスタムテーマでは、同じ場所で選ぶ色を切り替える。
pub const SAMPLE: [i32; 4] = [SWATCH_X, 51, TILE * 24, 38];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    Field(usize),
    Hex,
    Swatch(usize),
    Slider(usize),
    Reset,
    Cancel,
    Apply,
}

pub enum Subject {
    /// field は背景色・文字色・アクセントの順。
    Theme { preview: Theme, field: usize },
    /// テーマはそのままで、端末のカーソルの色だけを選ぶ。
    Cursor(u32),
}

pub struct Editor {
    pub subject: Subject,
    pub code: String,
    pub replace: bool,
    pub drag: Option<Control>,
}

fn swatch(index: usize) -> u32 {
    let x = index as u32 % 24;
    let row = index / 24;
    if row == 0 {
        return (x * 255 / 23) * 0x010101;
    }
    let (lo, hi) = [(197, 255), (118, 250), (36, 230), (24, 151), (18, 78)][row - 1];
    let rise = (hi - lo) * (x % 4) / 4;
    let (up, down) = (lo + rise, hi - rise);
    let (r, g, b) = [
        (hi, up, lo),
        (down, hi, lo),
        (lo, hi, up),
        (lo, down, hi),
        (up, lo, hi),
        (hi, lo, down),
    ][x as usize / 4];
    (r << 16) | (g << 8) | b
}

fn with_channel(rgb: u32, channel: usize, value: u32) -> u32 {
    let shift = (2 - channel) * 8;
    (rgb & !(255 << shift)) | (value << shift)
}

fn hit(x: i32, y: i32) -> Option<Control> {
    let relative = x - SWATCH_X;
    match y {
        12..=47 if (350..480).contains(&x) => Some(Control::Hex),
        53..=87 if (0..456).contains(&relative) && relative % 154 < 148 => {
            Some(Control::Field((relative / 154) as usize))
        }
        _ if (0..TILE * 24).contains(&relative) && (SWATCH_Y..SWATCH_Y + TILE * 6).contains(&y) => {
            Some(Control::Swatch(
                ((y - SWATCH_Y) / TILE * 24 + relative / TILE) as usize,
            ))
        }
        _ if (SLIDER_X - 6..SLIDER_X + STEPS + 6).contains(&x)
            && (SLIDER_Y..SLIDER_Y + 81).contains(&y) =>
        {
            Some(Control::Slider(((y - SLIDER_Y) / 27) as usize))
        }
        304..=339 => match x {
            22..=110 => Some(Control::Reset),
            269..=380 => Some(Control::Cancel),
            390..=479 => Some(Control::Apply),
            _ => None,
        },
        _ => None,
    }
}

impl Editor {
    fn open(subject: Subject) -> Self {
        let mut editor = Self {
            subject,
            code: String::new(),
            replace: true,
            drag: None,
        };
        editor.select_code();
        editor
    }
    pub fn new(theme: Theme) -> Self {
        Self::open(Subject::Theme {
            preview: Theme::custom(theme.components()),
            field: 0,
        })
    }
    pub fn for_cursor(color: u32) -> Self {
        Self::open(Subject::Cursor(color))
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Control> {
        // カーソルの色には切り替える欄がなく、既定には「外観」のボタンで戻す。
        hit(x, y).filter(|control| {
            matches!(self.subject, Subject::Theme { .. })
                || !matches!(control, Control::Field(_) | Control::Reset)
        })
    }

    /// カーソルの色を選んでいるときの下書き。
    pub fn cursor_color(&self) -> Option<u32> {
        match self.subject {
            Subject::Cursor(color) => Some(color),
            Subject::Theme { .. } => None,
        }
    }

    fn color(&self) -> u32 {
        match &self.subject {
            Subject::Theme { preview, field } => preview.components()[*field],
            Subject::Cursor(color) => *color,
        }
    }
    fn update(&mut self, color: u32) {
        match &mut self.subject {
            Subject::Theme { preview, field } => {
                let mut colors = preview.components();
                colors[*field] = color;
                *preview = Theme::custom(colors);
            }
            Subject::Cursor(current) => *current = color,
        }
    }
    fn select_code(&mut self) {
        self.code = format!("{:06X}", self.color());
        self.replace = true;
    }
    pub fn input(&mut self, text: &str) {
        if text == "\x08" || text == "\x7f" {
            if self.replace {
                self.code.clear();
            } else {
                self.code.pop();
            }
            self.replace = false;
        } else if let Some(color) = parse_rgb(text) {
            self.update(color);
            self.select_code();
        } else if text.len() == 1 && text.as_bytes()[0].is_ascii_hexdigit() {
            if self.replace {
                self.code.clear();
            }
            if self.code.len() < 6 {
                self.code.push_str(&text.to_ascii_uppercase());
            }
            self.replace = false;
        }
        if let Some(color) = parse_rgb(&self.code) {
            self.update(color);
        }
    }

    pub fn press(&mut self, control: Control, x: i32) {
        self.drag = None;
        match control {
            Control::Field(next) => {
                if let Subject::Theme { field, .. } = &mut self.subject {
                    *field = next;
                }
            }
            Control::Swatch(index) => {
                self.drag = Some(control);
                self.update(swatch(index));
            }
            Control::Slider(channel) => {
                self.drag = Some(control);
                let value =
                    ((x - SLIDER_X).clamp(0, STEPS - 1) * 255 + (STEPS - 1) / 2) / (STEPS - 1);
                self.update(with_channel(self.color(), channel, value as u32));
            }
            Control::Hex => {}
            _ => return,
        }
        self.select_code();
    }

    // The entire grid is a single Tab stop. Arrows move within its 24 columns.
    #[cfg(windows)]
    pub(crate) fn keyboard_areas(&self, swatch: usize) -> Vec<[i32; 4]> {
        let mut areas = vec![[350, 12, 130, 35]];
        let theme = self.cursor_color().is_none();
        if theme {
            areas.extend((0..3).map(|i| [SWATCH_X + 154 * i, 53, 148, 34]));
        }
        areas.push(Self::swatch_area(swatch));
        areas.extend((0..3).map(|i| [SLIDER_X - 6, SLIDER_Y + i * 27, STEPS + 12, 27]));
        if theme {
            areas.push([22, 304, 88, 35]);
        }
        areas.extend([[269, 304, 111, 35], [390, 304, 90, 35]]);
        areas
    }

    #[cfg(windows)]
    pub(crate) fn swatch_area(index: usize) -> [i32; 4] {
        [
            SWATCH_X + index as i32 % 24 * TILE,
            SWATCH_Y + index as i32 / 24 * TILE,
            TILE,
            TILE,
        ]
    }

    #[cfg(windows)]
    pub(crate) fn step_channel(&mut self, channel: usize, delta: i32) {
        let rgb = self.color();
        let value = ((rgb >> ((2 - channel) * 8)) & 255) as i32;
        self.update(with_channel(
            rgb,
            channel,
            (value + delta).clamp(0, 255) as u32,
        ));
        self.select_code();
    }

    pub fn drag_to(&mut self, x: i32, y: i32) {
        match self.drag {
            Some(slider @ Control::Slider(_)) => self.press(slider, x),
            Some(Control::Swatch(_)) => {
                if let Some(tile @ Control::Swatch(_)) = hit(x, y) {
                    self.press(tile, x);
                }
            }
            _ => {}
        }
    }
}

pub fn draw(
    c: &mut impl Canvas,
    ui: &Theme,
    x: i32,
    y: i32,
    editor: &Editor,
    hover: Option<Control>,
    error: Option<&str>,
) {
    // Keep controls readable even when the draft foreground matches the background.
    let contrast = ui.highlight_text().is_some();
    let (fg, muted, accent, panel, surface, border, selection, error_ink) = if contrast {
        (
            ui.fg,
            ui.muted,
            ui.accent,
            ui.panel,
            ui.side,
            ui.border,
            ui.selection,
            ui.negative,
        )
    } else {
        (
            0xe8edf6, 0xa9b7cc, 0x63e6cb, 0x1b212a, 0x2b3543, 0x556478, 0x375e71, 0xff929c,
        )
    };
    c.rect(x - 1, y - 1, 504, HEIGHT + 2, 12, border);
    c.rect(x, y, 502, HEIGHT, 11, panel);
    let (title, components, field) = match &editor.subject {
        Subject::Theme { preview, field } => (
            tr!("カスタムテーマ", "Custom theme"),
            Some(preview.components()),
            *field,
        ),
        Subject::Cursor(_) => (tr!("カーソルの色", "Cursor color"), None, 0),
    };
    c.text(x + 22, y + 17, Font::Strong, fg, title);
    let valid = parse_rgb(&editor.code).is_some();
    c.text(x + 295, y + 19, Font::Small, muted, "HEX");
    c.rect(
        x + 350,
        y + 12,
        130,
        35,
        6,
        if valid { accent } else { error_ink },
    );
    c.rect(x + 351, y + 13, 128, 33, 5, surface);
    if editor.replace {
        c.rect(x + 386, y + 18, 63, 23, 2, selection);
    }
    if editor.replace && contrast {
        // The prefix is outside the selection.
        c.text(x + 376, y + 17, Font::UiMono, fg, "#");
        c.text(
            x + 386,
            y + 17,
            Font::UiMono,
            ui.on_highlight(fg),
            &editor.code,
        );
    } else {
        c.text(
            x + 376,
            y + 17,
            Font::UiMono,
            fg,
            &format!("#{}", editor.code),
        );
    }
    if !editor.replace {
        c.rect(
            x + 386 + editor.code.len() as i32 * 10,
            y + 20,
            1,
            19,
            0,
            accent,
        );
    }
    for (i, (label, value)) in [
        tr!("背景色", "Background"),
        tr!("文字色", "Text"),
        tr!("アクセント", "Accent"),
    ]
    .iter()
    .zip(components.iter().flatten())
    .enumerate()
    {
        let left = x + SWATCH_X + i as i32 * 154;
        let current = field == i;
        let color = if current {
            accent
        } else if hover == Some(Control::Field(i)) {
            muted
        } else {
            surface
        };
        let (fill, ink) = ui.button(
            current,
            if current { 0x263d43 } else { surface },
            if current { accent } else { fg },
        );
        c.rect(left, y + 53, 148, 34, 6, color);
        c.rect(left + 1, y + 54, 146, 32, 5, fill);
        c.rect(left + 12, y + 61, 18, 18, 3, 0x718094);
        c.rect(left + 13, y + 62, 16, 16, 2, *value);
        c.text(left + 40, y + 59, Font::Body, ink, label);
    }
    let rgb = editor.color();
    for i in 0..144 {
        let (sx, sy) = (
            x + SWATCH_X + (i % 24) as i32 * TILE,
            y + SWATCH_Y + (i / 24) as i32 * TILE,
        );
        let ink = swatch(i);
        c.rect(sx, sy, TILE - 1, TILE - 1, 0, ink);
        if ink == rgb || hover == Some(Control::Swatch(i)) {
            let outline = if brightness(ink) > 145 {
                0x101319
            } else {
                0xffffff
            };
            c.rect(sx + 2, sy + 2, 14, 14, 0, outline);
            c.rect(sx + 4, sy + 4, 10, 10, 0, ink);
        }
    }
    for (i, label) in ["R", "G", "B"].iter().enumerate() {
        let top = y + SLIDER_Y + i as i32 * 27;
        let value = ((rgb >> ((2 - i) * 8)) & 255) as i32;
        c.text(x + 23, top + 1, Font::UiMono, muted, label);
        for step in 0..STEPS {
            let color = with_channel(rgb, i, (step * 255 / (STEPS - 1)) as u32);
            c.rect(x + SLIDER_X + step, top + 7, 1, 12, 0, color);
        }
        let handle = x + SLIDER_X + (value * (STEPS - 1) + 127) / 255;
        c.rect(handle - 4, top + 2, 9, 22, 3, 0x0d141c);
        c.rect(handle - 3, top + 3, 7, 20, 2, fg);
        c.text(x + 450, top + 1, Font::UiMono, fg, &format!("{value:>3}"));
    }
    for (left, width, control, label) in [
        (22, 88, Control::Reset, tr!("リセット", "Reset")),
        (269, 111, Control::Cancel, tr!("キャンセル", "Cancel")),
        (390, 90, Control::Apply, tr!("適用", "Apply")),
    ] {
        if control == Control::Reset && components.is_none() {
            continue;
        }
        let primary = control == Control::Apply && valid;
        let fill = if primary {
            accent
        } else if hover == Some(control) {
            0x435062
        } else {
            surface
        };
        let (fill, ink) = ui.button(
            primary || hover == Some(control),
            fill,
            if primary { panel } else { fg },
        );
        c.rect(x + left, y + 304, width, 35, 6, fill);
        let offset = (width - c.text_width(Font::Body, label)) / 2;
        c.text(x + left + offset, y + 311, Font::Body, ink, label);
    }
    if let Some(message) =
        error.or((!valid).then_some(tr!("6桁の16進数で入力", "Enter 6 hex digits")))
    {
        let left = if components.is_some() { 118 } else { 22 };
        c.text(x + left, y + 312, Font::Small, error_ink, message);
    }
}
