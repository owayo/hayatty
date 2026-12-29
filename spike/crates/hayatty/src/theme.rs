//! UI and default terminal colors. Escape sequences retain their own palette.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub id: &'static str,
    pub label: crate::language::Label,
    pub light: bool,
    pub base: u32,
    pub side: u32,
    pub bar: u32,
    pub panel: u32,
    pub hover: u32,
    pub line: u32,
    pub border: u32,
    pub fg: u32,
    pub muted: u32,
    pub accent: u32,
    pub active: u32,
    pub selection: u32,
    #[cfg(windows)]
    highlight_text: Option<u32>,
    pub block: u32,
    pub guide: u32,
    pub off: u32,
    pub positive: u32,
    pub negative: u32,
    pub warning: u32,
    pub github: u32,
    pub gitlab: u32,
}

#[derive(Clone, Copy)]
pub struct SwitchColors {
    #[cfg(windows)]
    pub background: u32,
    pub track: u32,
    pub thumb: u32,
}

impl Theme {
    /// Use the system's two color pairs as supplied, without blending the edges.
    #[cfg(windows)]
    pub fn high_contrast(base: u32, fg: u32, highlight: u32, text: u32) -> Self {
        Self {
            id: "contrast",
            label: label!("コントラスト", "Contrast"),
            light: brightness(base) > 145,
            base,
            fg,
            bar: base,
            side: base,
            panel: base,
            hover: base,
            line: base,
            block: base,
            active: highlight,
            selection: highlight,
            highlight_text: Some(text),
            accent: fg,
            border: fg,
            guide: fg,
            off: fg,
            muted: fg,
            positive: fg,
            negative: fg,
            warning: fg,
            github: fg,
            gitlab: fg,
        }
    }

    pub fn highlight_text(&self) -> Option<u32> {
        #[cfg(windows)]
        {
            self.highlight_text
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn on_highlight(&self, normal: u32) -> u32 {
        self.highlight_text().unwrap_or(normal)
    }

    /// Titles include badges, status labels and icons. Give all of them the same
    /// foreground when the whole row has the system highlight behind it.
    pub fn highlighted_row(&self) -> Option<Self> {
        #[cfg(windows)]
        if let Some(text) = self.highlight_text {
            return Some(Self::high_contrast(self.active, text, self.active, text));
        }
        None
    }

    pub fn separator(&self) -> u32 {
        if self.highlight_text().is_some() {
            self.border
        } else {
            self.line
        }
    }

    /// Invert window colors for unselected buttons and use both system highlight
    /// colors together for a selected button. Otherwise keep the regular artwork.
    pub fn button(&self, selected: bool, fill: u32, ink: u32) -> (u32, u32) {
        match self.highlight_text() {
            Some(text) if selected => (self.active, text),
            Some(_) => (self.fg, self.base),
            None => (fill, ink),
        }
    }

    pub fn switch_colors(&self, on: bool, _background: u32) -> SwitchColors {
        let (track, thumb) = self.button(
            on,
            if on { self.accent } else { self.off },
            if on || self.light { self.base } else { self.fg },
        );
        SwitchColors {
            #[cfg(windows)]
            background: _background,
            track,
            thumb,
        }
    }
    pub fn custom([base, fg, accent]: [u32; 3]) -> Self {
        let light = brightness(base) > 145;
        let defaults = if light { &THEMES[3] } else { &THEMES[0] };
        let tint = |amount| mix(base, fg, amount);
        Self {
            id: "custom",
            label: label!("カスタム", "Custom"),
            base,
            fg,
            accent,
            light,
            bar: tint(5),
            side: tint(7),
            panel: tint(9),
            line: tint(16),
            border: tint(34),
            hover: tint(13),
            muted: tint(78),
            active: mix(base, accent, 19),
            selection: mix(base, accent, 32),
            block: mix(base, accent, 7),
            guide: mix(base, accent, 43),
            off: tint(43),
            ..*defaults
        }
    }

    pub fn components(&self) -> [u32; 3] {
        [self.base, self.fg, self.accent]
    }

    /// 文字は実際のホスト名のまま描くので、名前からの推測が外れても変わるのは色だけ。
    pub fn remote_host(&self, host: &str) -> u32 {
        if host == "github.com" {
            self.github
        } else if host
            .as_bytes()
            .windows(6)
            .any(|part| part.eq_ignore_ascii_case(b"gitlab"))
        {
            self.gitlab
        } else {
            self.muted
        }
    }
}

pub fn brightness(rgb: u32) -> u32 {
    ((rgb >> 16) * 299 + ((rgb >> 8) & 255) * 587 + (rgb & 255) * 114) / 1000
}

pub(crate) fn mix(a: u32, b: u32, percent: u32) -> u32 {
    mix_ratio(a, b, percent, 100)
}

pub(crate) fn mix_ratio(a: u32, b: u32, amount: u32, scale: u32) -> u32 {
    let channel = |shift: u32| {
        (((a >> shift) & 255) * (scale - amount) + ((b >> shift) & 255) * amount + scale / 2)
            / scale
    };
    channel(16) << 16 | channel(8) << 8 | channel(0)
}

const DARK: Theme = Theme {
    id: "dark",
    label: label!("ダーク", "Dark"),
    light: false,
    #[cfg(windows)]
    highlight_text: None,
    base: 0x101319,
    side: 0x171c24,
    bar: 0x161b22,
    panel: 0x1b212a,
    hover: 0x242f39,
    line: 0x29303b,
    border: 0x46515f,
    fg: 0xe1e8ef,
    muted: 0x96a4b7,
    accent: 0x63e6cb,
    active: 0x25383f,
    selection: 0x335571,
    block: 0x162329,
    guide: 0x3a6261,
    off: 0x485164,
    positive: 0x78dfb7,
    negative: 0xff929c,
    warning: 0xf4c974,
    github: 0xbc8cff,
    gitlab: 0xfc6d26,
};

pub static THEMES: [Theme; 4] = [
    DARK,
    Theme {
        id: "blue",
        label: label!("ブルー", "Blue"),
        base: 0x0c1729,
        side: 0x12213a,
        bar: 0x101d33,
        panel: 0x182a44,
        hover: 0x223756,
        line: 0x2b4062,
        border: 0x455f86,
        fg: 0xe6f1ff,
        muted: 0xa2b8da,
        accent: 0x84caff,
        active: 0x213e60,
        selection: 0x254e7a,
        block: 0x14273f,
        guide: 0x41648a,
        off: 0x4b6485,
        ..DARK
    },
    Theme {
        id: "plum",
        label: label!("プラム", "Plum"),
        base: 0x1b1524,
        side: 0x261e32,
        bar: 0x211a2b,
        panel: 0x2c223a,
        hover: 0x3a2d4b,
        line: 0x423452,
        border: 0x655574,
        fg: 0xf4ebff,
        muted: 0xbdaece,
        accent: 0xe0afff,
        active: 0x483354,
        selection: 0x5a406f,
        block: 0x30223b,
        guide: 0x78558c,
        off: 0x685676,
        ..DARK
    },
    Theme {
        id: "light",
        label: label!("ライト", "Light"),
        light: true,
        #[cfg(windows)]
        highlight_text: None,
        base: 0xffffff,
        side: 0xf2f5f9,
        bar: 0xe9eef5,
        panel: 0xfbfcfe,
        hover: 0xe5edf6,
        line: 0xdce4ef,
        border: 0xa1afbf,
        fg: 0x172638,
        muted: 0x465970,
        accent: 0x00665c,
        active: 0xd5eee9,
        selection: 0xbcdafa,
        block: 0xedf8f5,
        guide: 0x76ada5,
        off: 0x718094,
        positive: 0x12623d,
        negative: 0xad2746,
        warning: 0xa45a00,
        github: 0x7d4ade,
        gitlab: 0xb54008,
    },
];

pub fn by_id(id: &str) -> &'static Theme {
    THEMES
        .iter()
        .find(|theme| theme.id == id.trim())
        .unwrap_or(&THEMES[0])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Appearance {
    pub selected: Theme,
    pub custom: Option<Theme>,
    /// 端末のカーソルの色。None ならテーマのアクセント色に合わせる。
    pub cursor: Option<u32>,
}

pub fn parse_rgb(value: &str) -> Option<u32> {
    let value = value.trim();
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(value, 16).ok()
}

impl Appearance {
    pub fn decode(data: &str) -> Self {
        let mut fields = data.split_whitespace();
        let id = fields.next().unwrap_or_default();
        let custom = (|| {
            Some(Theme::custom([
                parse_rgb(fields.next()?)?,
                parse_rgb(fields.next()?)?,
                parse_rgb(fields.next()?)?,
            ]))
        })();
        let selected = if id == "custom" {
            custom.unwrap_or(DARK)
        } else {
            *by_id(id)
        };
        Self {
            selected,
            custom,
            cursor: None,
        }
    }

    pub fn cursor_color(&self) -> u32 {
        self.cursor.unwrap_or(self.selected.accent)
    }
    #[cfg(test)]
    pub fn encode(self) -> String {
        let mut text = format!("{}\n", self.selected.id);
        if let Some(theme) = self.custom {
            text.push_str(&format!(
                "{:06X} {:06X} {:06X}\n",
                theme.base, theme.fg, theme.accent
            ));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_theme_ids_are_stable_and_unknown_ids_fall_back_to_dark() {
        for theme in &THEMES {
            assert!(std::ptr::eq(by_id(&format!("{}\r\n", theme.id)), theme));
        }
        assert_eq!(by_id("unknown").id, "dark");
        assert_eq!(by_id("").id, "dark");
    }

    fn contrast(a: u32, b: u32) -> f64 {
        // WCAG 2 の相対輝度とコントラスト比。
        let luminance = |rgb: u32| {
            [(16, 0.2126), (8, 0.7152), (0, 0.0722)]
                .map(|(shift, weight)| {
                    let value = f64::from((rgb >> shift) & 255) / 255.;
                    weight
                        * if value <= 0.04045 {
                            value / 12.92
                        } else {
                            ((value + 0.055) / 1.055).powf(2.4)
                        }
                })
                .iter()
                .sum::<f64>()
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[cfg(windows)]
    #[test]
    fn contrast_themes_keep_control_edges_and_text_visible() {
        // Synthetic system colors, including a light window and non-black highlight text.
        for [window, text, highlight, selected] in [
            [0x202020, 0xffffff, 0x75efff, 0x000000],
            [0xfffafa, 0x202020, 0x923b00, 0xffffff],
            [0x2d202e, 0xffffff, 0xa8ea80, 0x202020],
            [0x000000, 0xffffff, 0xffee32, 0x000000],
        ] {
            let ui = Theme::high_contrast(window, text, highlight, selected);
            assert_eq!((ui.base, ui.fg, ui.border), (window, text, text));
            assert_eq!((ui.active, ui.selection), (highlight, highlight));
            assert_eq!(ui.on_highlight(ui.fg), selected);
            assert!(contrast(ui.border, ui.panel) >= 3.0);
            assert!(contrast(ui.fg, ui.panel) >= 4.5);
            for on in [false, true] {
                let (fill, ink) = ui.button(on, ui.line, ui.fg);
                assert!(contrast(fill, ui.panel) >= 3.0);
                assert!(contrast(ink, fill) >= 4.5);
                let switch = ui.switch_colors(on, ui.panel);
                assert!(contrast(switch.track, switch.background) >= 3.0);
                assert!(contrast(switch.thumb, switch.track) >= 3.0);
                if on {
                    assert_eq!((fill, ink), (highlight, selected));
                    assert_eq!((switch.track, switch.thumb), (highlight, selected));
                }
            }
        }
    }

    #[test]
    fn remote_hosts_use_readable_service_colors() {
        for theme in THEMES {
            assert_eq!(theme.remote_host("github.com"), theme.github);
            for host in ["gitlab.com", "my-gitlab.example.org", "GitLab-Work"] {
                assert_eq!(theme.remote_host(host), theme.gitlab, "{host}");
            }
            for host in ["code.example.org", "github.example.org", "git", "社内"] {
                assert_eq!(theme.remote_host(host), theme.muted, "{host}");
            }
            for color in [theme.github, theme.gitlab] {
                let contrast = contrast(color, theme.bar);
                assert!(contrast >= 4.5, "{} {color:06x}: {contrast:.2}", theme.id);
            }
        }
        let light = Theme::custom([0xfdf6e3, 0x223344, 0x005577]);
        assert_eq!(light.remote_host("github.com"), THEMES[3].github);
        let dark = Theme::custom([0x282a36, 0xf8f8f2, 0x50fa7b]);
        assert_eq!(dark.remote_host("gitlab.com"), DARK.gitlab);
    }

    #[test]
    fn saved_colors_survive_selecting_a_preset_and_restarting() {
        let mut appearance = Appearance::decode("custom\n012345 #abCDef 00ffff\n");
        assert_eq!(
            appearance.selected.components(),
            [0x012345, 0xabcdef, 0x00ffff]
        );
        assert_eq!(Appearance::decode(&appearance.encode()), appearance);
        for preset in THEMES {
            appearance.selected = preset;
            assert_eq!(Appearance::decode(&appearance.encode()), appearance);
        }
        assert_eq!(
            Appearance::decode("custom 000000 FFFFFF 00XXCC").selected,
            DARK
        );
        assert!(parse_rgb("##cab123").is_none());
    }
}
