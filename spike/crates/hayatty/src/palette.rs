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

pub struct Editor {
    pub preview: Theme,
    pub field: usize,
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

pub fn hit(x: i32, y: i32) -> Option<Control> {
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
    pub fn new(theme: Theme) -> Self {
        Self {
            preview: Theme::custom(theme.components()),
            field: 0,
            code: format!("{:06X}", theme.base),
            replace: true,
            drag: None,
        }
    }

    fn color(&self) -> u32 {
        self.preview.components()[self.field]
    }
    fn update(&mut self, color: u32) {
        let mut colors = self.preview.components();
        colors[self.field] = color;
        self.preview = Theme::custom(colors);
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
            Control::Field(field) => self.field = field,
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
    x: i32,
    y: i32,
    editor: &Editor,
    hover: Option<Control>,
    error: Option<&str>,
) {
    // Keep controls readable even when the draft foreground matches the background.
    let (fg, muted, accent, panel, surface) = (0xe8edf6, 0xa9b7cc, 0x63e6cb, 0x1b212a, 0x2b3543);
    c.rect(x - 1, y - 1, 504, HEIGHT + 2, 12, 0x556478);
    c.rect(x, y, 502, HEIGHT, 11, panel);
    c.text(
        x + 22,
        y + 17,
        Font::Strong,
        fg,
        tr!("カスタムテーマ", "Custom theme"),
    );
    let valid = parse_rgb(&editor.code).is_some();
    c.text(x + 295, y + 19, Font::Small, muted, "HEX");
    c.rect(
        x + 350,
        y + 12,
        130,
        35,
        6,
        if valid { accent } else { 0xff929c },
    );
    c.rect(x + 351, y + 13, 128, 33, 5, surface);
    if editor.replace {
        c.rect(x + 386, y + 18, 63, 23, 2, 0x375e71);
    }
    c.text(
        x + 376,
        y + 17,
        Font::UiMono,
        fg,
        &format!("#{}", editor.code),
    );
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
    for (i, label) in [
        tr!("背景色", "Background"),
        tr!("文字色", "Text"),
        tr!("アクセント", "Accent"),
    ]
    .iter()
    .enumerate()
    {
        let left = x + SWATCH_X + i as i32 * 154;
        let current = editor.field == i;
        let color = if current {
            accent
        } else if hover == Some(Control::Field(i)) {
            muted
        } else {
            surface
        };
        c.rect(left, y + 53, 148, 34, 6, color);
        c.rect(
            left + 1,
            y + 54,
            146,
            32,
            5,
            if current { 0x263d43 } else { surface },
        );
        c.rect(left + 12, y + 61, 18, 18, 3, 0x718094);
        c.rect(left + 13, y + 62, 16, 16, 2, editor.preview.components()[i]);
        c.text(
            left + 40,
            y + 59,
            Font::Body,
            if current { accent } else { fg },
            label,
        );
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
        let primary = control == Control::Apply && valid;
        let fill = if primary {
            accent
        } else if hover == Some(control) {
            0x435062
        } else {
            surface
        };
        c.rect(x + left, y + 304, width, 35, 6, fill);
        let offset = (width - c.text_width(Font::Body, label)) / 2;
        c.text(
            x + left + offset,
            y + 311,
            Font::Body,
            if primary { panel } else { fg },
            label,
        );
    }
    if let Some(message) =
        error.or((!valid).then_some(tr!("6桁の16進数で入力", "Enter 6 hex digits")))
    {
        c.text(x + 118, y + 312, Font::Small, 0xff929c, message);
    }
}
