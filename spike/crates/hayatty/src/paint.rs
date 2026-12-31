use crate::{
    app::*,
    images::{Bitmap, Fit},
    palette,
    preferences::{FONT_ROWS, PAGES, Page, SETTINGS, Setting},
    theme::{SwitchColors, THEMES, Theme},
};
use hayatty_vt::{
    Color, CursorShape, Placeholder, Style, WidthKind,
    style::{Underline, attr},
};
use std::sync::Arc;

pub(crate) mod box_drawing;
mod names;
mod preview;
pub(crate) mod recent;
pub(crate) mod rounded;
#[cfg(any(windows, test))]
pub(crate) mod tint;
use names::NameFit;
pub(crate) use names::NameFits;
#[cfg(windows)]
pub(crate) use preview::PreviewRows;
pub(crate) use preview::split_preview;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Font {
    Body,
    Strong,
    Small,
    Status,
    Emoji,
    UiMono,
    Mono,
    Bold,
    Italic,
    BoldItalic,
}

impl Font {
    fn terminal(attrs: u16) -> Self {
        match (attrs & attr::BOLD != 0, attrs & attr::ITALIC != 0) {
            (false, false) => Self::Mono,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }

    pub fn upright(self) -> Self {
        match self {
            Self::Italic => Self::Mono,
            Self::BoldItalic => Self::Bold,
            other => other,
        }
    }

    pub fn italic(self) -> bool {
        matches!(self, Self::Italic | Self::BoldItalic)
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiIcon {
    App,
    Mcp,
    Repo,
    Branch,
}
impl UiIcon {
    pub fn size(self) -> i32 {
        if self == Self::App { 24 } else { 16 }
    }
}
pub const SWITCH_WIDTH: i32 = 38;
pub const SWITCH_HEIGHT: i32 = 20;
pub const THUMB_SIZE: i32 = 14;
// 両 OS とも、字形とセルの開始位置を保持するスタック領域に上限を設ける。
pub const MAX_RUN: usize = 128;

// 模様を行頭から繰り返し、今回の描画範囲で切る。選択や全角文字で
// 文字列が分割されても、隣の区間と同じ位相でつながる。
pub(crate) fn underline_segments(
    kind: Underline,
    origin: i32,
    [left, top, width, height]: [i32; 4],
    mut emit: impl FnMut(i32, i32, i32, i32),
) {
    let unit = (height / 16).max(1);
    let y = top + height - 3 * unit;
    let (period, segments): (_, &[(i32, i32, i32)]) = match kind {
        Underline::None => return,
        Underline::Double if height >= 5 => {
            emit(left, y - unit, width, unit);
            emit(left, y + unit, width, unit);
            return;
        }
        Underline::Curly if height >= 5 => (6, &[(0, 0, 1), (1, -1, 2), (3, 0, 1), (4, 1, 2)]),
        Underline::Dotted => (3, &[(0, 0, 1)]),
        Underline::Dashed => (7, &[(0, 0, 4)]),
        _ => {
            emit(left, y.max(top), width, unit);
            return;
        }
    };
    let period = period * unit;
    let right = left + width;
    let mut start = left - (left - origin).rem_euclid(period);
    while start < right {
        for &(offset, dy, len) in segments {
            let x = start + offset * unit;
            let end = (x + len * unit).min(right);
            let x = x.max(left);
            if x < end {
                emit(x, y + dy * unit, end - x, unit);
            }
        }
        start += period;
    }
}

// OS に渡す形に変換しながらまとめる。長い行でも作業領域は一定。
pub(crate) const RULE_BATCH: usize = 128;
pub(crate) fn underline_batches<T: Default + Copy>(
    kind: Underline,
    origin: i32,
    bounds: [i32; 4],
    mut convert: impl FnMut(i32, i32, i32, i32) -> T,
    mut fill: impl FnMut(&[T]),
) {
    let mut batch = [T::default(); RULE_BATCH];
    let mut count = 0;
    underline_segments(kind, origin, bounds, |x, y, w, h| {
        batch[count] = convert(x, y, w, h);
        count += 1;
        if count == batch.len() {
            fill(&batch);
            count = 0;
        }
    });
    if count > 0 {
        fill(&batch[..count]);
    }
}

/// 点字の点の大きさと、セルの左上から数えた 2 列と 4 行の位置。
pub(crate) fn braille_grid(w: i32, h: i32) -> (i32, [i32; 2], [i32; 4]) {
    let dot = (w / 4).max(1);
    let column = |i: i32| ((i * 2 + 1) * w - 2 * dot) / 4;
    let row = |i: i32| ((i * 2 + 1) * h - 4 * dot) / 8;
    (dot, [0, 1].map(column), [0, 1, 2, 3].map(row))
}

/// 行ごとの、左と右の点のビット。
pub(crate) const BRAILLE_BITS: [[u32; 2]; 4] = [[1, 8], [2, 16], [4, 32], [64, 128]];
// 単独描画とまとめ描画で丸めをそろえる。点字は左列が 1,2,3,7、右列が 4,5,6,8。
pub(crate) fn braille_dots(
    [left, y, w, h]: [i32; 4],
    text: &str,
    mut emit: impl FnMut(i32, i32, i32),
) {
    let (dot, columns, rows) = braille_grid(w, h);
    for (col, ch) in text.chars().enumerate() {
        let bits = ch as u32 - 0x2800;
        let x = left + col as i32 * w;
        for (dy, pair) in rows.into_iter().zip(BRAILLE_BITS) {
            for (dx, bit) in columns.into_iter().zip(pair) {
                if bits & bit != 0 {
                    emit(x + dx, y + dy, dot);
                }
            }
        }
    }
}
/// 端末の画像のうち、ひと続きのセルに入る部分。
pub(crate) struct ImagePart<'a> {
    pub bitmap: &'a Arc<Bitmap>,
    /// 画像を置く枠の左上。
    pub frame: (i32, i32),
    /// 枠の左上から画像の左上までの画素数。
    pub offset: (i32, i32),
    /// 描くセルの範囲。画像のほかの部分は描かない。
    pub cells: [i32; 4],
    /// `bitmap` の大きさを決めた倍率。
    #[cfg_attr(windows, expect(dead_code, reason = "Windows は画素で描く"))]
    pub scale: f32,
}

/// 1 セルの上半分と下半分の色。
pub(crate) type HalfColors = [Option<u32>; 2];

pub trait Canvas {
    // 個別描画よりも前後の文字と同じ経路で処理した方が速い場合に有効にする。
    const SINGLE_GLYPH_RUNS: bool = false;
    /// 端末の画像を描けるか。描かない描画先では復号もしない。
    const IMAGES: bool = false;
    /// 並んだ半分のブロック文字をまとめて描けるか。描かない描画先では色も集めない。
    const HALF_BLOCKS: bool = false;

    /// 実際に表示した文字列の末尾。入力欄の切り詰めやプロポーショナルフォントの幅を反映する。
    fn field_caret(&mut self, _x: i32, _y: i32) {}

    /// 画素を拡大も縮小もせずに写す。
    fn image(&mut self, _part: &ImagePart<'_>) {}
    /// `cell` から右へ続くセルの、上半分と下半分を塗る。`None` の半分は塗らない。
    /// false なら、呼び出し元が矩形で塗る。
    fn half_blocks(&mut self, _cell: [i32; 4], _colors: &[HalfColors]) -> bool {
        false
    }
    fn theme_button(&mut self, x: i32, y: i32, width: i32, frame: u32, fill: u32) {
        self.rect(x, y, width, 36, 7, frame);
        self.rect(x + 1, y + 1, width - 2, 34, 6, fill);
    }
    fn setting_switch(&mut self, x: i32, y: i32, on: bool, colors: SwitchColors) {
        let SwitchColors { track, thumb, .. } = colors;
        let inset = (SWITCH_HEIGHT - THUMB_SIZE) / 2;
        let offset = if on { SWITCH_WIDTH - SWITCH_HEIGHT } else { 0 };
        self.rect(x, y, SWITCH_WIDTH, SWITCH_HEIGHT, SWITCH_HEIGHT / 2, track);
        self.rect(
            x + inset + offset,
            y + inset,
            THUMB_SIZE,
            THUMB_SIZE,
            THUMB_SIZE / 2,
            thumb,
        );
    }
    fn ui_icon(&mut self, x: i32, y: i32, kind: UiIcon, light: bool);
    fn emoji(&mut self, x: i32, y: i32, ink: u32, background: u32, text: &str) {
        self.emoji_at_size(x, y, None, ink, background, text);
    }
    fn emoji_at_size(
        &mut self,
        x: i32,
        y: i32,
        cell_size: Option<i32>,
        ink: u32,
        _background: u32,
        text: &str,
    ) {
        self.text(
            x,
            y,
            if cell_size.is_some() {
                Font::Mono
            } else {
                Font::Emoji
            },
            ink,
            text,
        );
    }
    fn text_width(&self, font: Font, text: &str) -> i32;
    /// 本文の書体で省略した名前の表。持たない描画先では、描くたびに測る。
    fn name_fits(&mut self) -> Option<&mut NameFits> {
        None
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32);
    /// Blend a solid color over the existing pixels, without replacing the text.
    fn tint(&mut self, _area: [i32; 4], _color: u32, _alpha: u8) {}
    /// Place the following shapes in terminal rows of this logical height, which take
    /// a whole number of device pixels. `None` returns to the rest of the window.
    fn rows(&mut self, _height: Option<i32>) {}
    /// Fill the strokes of a box drawing character. Only a horizontal rule can
    /// span several cells. Return `false` for any other character.
    fn box_drawing(&mut self, ch: char, cell: [i32; 4], cells: usize, ink: u32) -> bool {
        let [x, y, w, h] = cell;
        let axes = |i| {
            [
                box_drawing::Axis::new(x + i as i32 * w, w, w, |n| n),
                box_drawing::Axis::new(y, h, w, |n| n),
            ]
        };
        box_drawing::draw(ch, cells, axes, |x, y, w, h| self.rect(x, y, w, h, 0, ink))
    }
    fn rounded_corner(&mut self, _corner: rounded::Corner, _ink: u32) -> bool {
        false
    }
    fn braille_run(&mut self, _cell: [i32; 4], _ink: u32, _text: &str) -> bool {
        false
    }
    fn underline_pattern(&mut self, kind: Underline, origin: i32, bounds: [i32; 4], ink: u32) {
        underline_segments(kind, origin, bounds, |x, y, w, h| {
            self.rect(x, y, w, h, 0, ink)
        });
    }
    fn command_mark(&mut self, [x, y, w, h]: [i32; 4], ink: u32, _background: u32) {
        self.rect(x, y, w, h, 1, ink);
    }
    fn text(&mut self, x: i32, y: i32, font: Font, color: u32, text: &str);
    /// 名前の先頭の記号が UI の書体では小さすぎるとき、`[x, y, 使える幅]` に大文字の高さで描いて
    /// 幅を返す。`None` なら、名前の続きと一緒に UI の書体で描く。
    fn mark(&mut self, _area: [i32; 3], _color: u32, _mark: char) -> Option<i32> {
        None
    }
    /// `area` の中だけに描く。セルをはみ出す字形の跡を残さず、1 セルだけを戻せる。
    fn clipped(&mut self, _area: [i32; 4], draw: impl FnOnce(&mut Self)) {
        draw(self);
    }
    // 文字色や書体ごとにまとめられない行は、左から連続するセルを描く。
    #[cfg(windows)]
    fn grouped_row(
        &mut self,
        _x: i32,
        _y: i32,
        _cells: &[hayatty_vt::Cell],
        _styles: &[Style],
        _ink: RowInk<'_>,
    ) -> bool {
        false
    }
    // 印字可能な ASCII を 1 セル 1 字形で描く。false ならセルごとに描き直す。
    fn ascii_run(&mut self, _x: i32, _y: i32, _font: Font, _color: u32, _bytes: &[u8]) -> bool {
        false
    }
    // 1 セル 1 字形で表示できる BMP の文字と ASCII の列。
    fn narrow_run(&mut self, _x: i32, _y: i32, _font: Font, _color: u32, _text: &str) -> bool {
        false
    }
    #[cfg(test)]
    fn group_narrow(&self) -> bool {
        true
    }
    // 結合文字や異体字セレクタを含まない BMP の 1 文字で 2 セルを占める。
    fn wide_run(&mut self, _x: i32, _y: i32, _font: Font, _color: u32, _text: &str) -> bool {
        false
    }
    fn title_text(&mut self, x: i32, font: Font, size: i32, color: u32, text: &str) {
        self.text(x, (BAR - size - 4) / 2, font, color, text);
    }
}

pub(crate) const ANSI: [u32; 16] = [
    0x262d38, 0xff737f, 0x80d9a4, 0xf3ce79, 0x79a9ff, 0xd7a3ff, 0x69dadd, 0xd1d9e2, 0x748092,
    0xff96a0, 0xa4ebaf, 0xffde94, 0x99c5ff, 0xe5b6ff, 0x99f3ec, 0xffffff,
];

/// Windows の行単位描画も、表示中の画面と同じパレットを使う。
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) struct RowInk<'a> {
    pub fg: u32,
    /// 端末の背景色。背景がこの色になるセルは塗らず、行の色を見せる。
    pub base: u32,
    /// 行に塗ってある色。選んだコマンドの行では `base` と違う。
    pub row: u32,
    pub palette: &'a hayatty_vt::Palette,
}

// 分解された仮名を含む行だけ描画用のコピーを作る。コピーや検索に使う
// セルと書記素の表には触れず、合成できなければ通常の区間処理に戻す。
#[cfg(windows)]
fn grouped_kana(
    c: &mut impl Canvas,
    x: i32,
    y: i32,
    cells: &[hayatty_vt::Cell],
    extra: &hayatty_vt::row::RowExtra,
    styles: &[Style],
    ink: RowInk<'_>,
) -> bool {
    use hayatty_vt::Cell;
    if !(16..=4 * MAX_RUN).contains(&cells.len()) {
        return false;
    }
    let mut composed = [Cell::EMPTY; 4 * MAX_RUN];
    let row = &mut composed[..cells.len()];
    row.copy_from_slice(cells);
    for cell in row.iter_mut().filter(|cell| cell.is_cluster()) {
        if cell.kind() != WidthKind::WideLeft {
            return false;
        }
        let Some(ch) = composed_kana(extra.cluster(cell.codepoint())) else {
            return false;
        };
        *cell = Cell(Cell::narrow(ch as u32, cell.style()).0 | Cell::WIDE_LEFT);
    }
    c.grouped_row(x, y, row, styles, ink)
}

// 履歴は書式を値で持つ。1 行だけ端末と同じセルに戻し、書式番号はこの行内で振る。
// まとめ描きで扱える 4 組を超えたら、描く前に通常の区間処理に戻す。
#[cfg(windows)]
fn grouped_history(
    canvas: &mut impl Canvas,
    x: i32,
    y: i32,
    history: &hayatty_vt::ViewRows,
    row: usize,
    ink: RowInk<'_>,
) -> bool {
    use hayatty_vt::Cell;
    const LIMIT: usize = 4 * MAX_RUN;
    let len = usize::from(history.rows[row].cells);
    if !(16..=LIMIT).contains(&len) {
        return false;
    }
    let spans = history.row_spans(row);
    // 全角だけの区間は wide_run で既にまとめて描ける。
    if spans.len() == 1
        && history
            .row_text(row)
            .chars()
            .take(16)
            .all(|ch| wide_glyph(ch as u32))
    {
        return false;
    }
    let mut cells = [Cell::EMPTY; LIMIT];
    let mut styles = [Style::default(); 5];
    let mut count = 1;
    let mut units = history.row_cells(row);
    let mut col = 0;
    for span in spans {
        let index = if let Some(index) = styles[..count].iter().position(|s| *s == span.style) {
            index
        } else {
            if count == styles.len() {
                return false;
            }
            styles[count] = span.style;
            count += 1;
            count - 1
        };
        let end = col + usize::from(span.cells);
        if end > len {
            return false;
        }
        while col < end {
            let Some((text, width)) = units.next() else {
                return false;
            };
            let Some(ch) = text.chars().next() else {
                return false;
            };
            let ch = if text.len() == ch.len_utf8() {
                ch
            } else if width == 2
                && let Some(ch) = composed_kana(text)
            {
                ch
            } else {
                return false;
            };
            let cell = Cell::narrow(ch as u32, index as u32);
            match width {
                1 => cells[col] = cell,
                2 if col + 1 < end => {
                    cells[col] = Cell(cell.0 | Cell::WIDE_LEFT);
                    cells[col + 1] = Cell(Cell::blank(index as u32).0 | Cell::WIDE_RIGHT);
                }
                _ => return false,
            }
            col += usize::from(width);
        }
    }
    col == len
        && units.next().is_none()
        && canvas.grouped_row(x, y, &cells[..len], &styles[..count], ink)
}

fn truncate_cells(s: &str, n: usize) -> std::borrow::Cow<'_, str> {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += hayatty_vt::width::char_width(c) as usize;
        if used > n {
            return format!("{}…", &s[..i]).into();
        }
    }
    s.into()
}

// 絵文字フォントに依存せず、通常の未読の丸と形でも区別する。
fn draw_bell(c: &mut impl Canvas, x: i32, y: i32, ink: u32) {
    c.rect(x + 5, y, 2, 3, 1, ink);
    c.rect(x + 2, y + 2, 8, 9, 4, ink);
    c.rect(x + 2, y + 6, 8, 4, 0, ink);
    c.rect(x, y + 9, 12, 2, 1, ink);
    c.rect(x + 4, y + 12, 4, 2, 1, ink);
}

pub fn draw(app: &App, c: &mut impl Canvas) {
    let mut names = NameBuffer::default();
    let ui = app.colors();
    let (w, h) = (app.width, app.height);
    let left = app.left();
    c.rect(0, 0, w, h, 0, ui.base);
    if app.sidebar {
        c.rect(0, 0, left, h, 0, ui.side);
        c.rect(left - 1, 0, 1, h, 0, ui.separator());
        let title = names.fit_name(c, tr!("ワークスペース", "Workspaces"), left - 30);
        c.text(18, BAR + 14, Font::Body, ui.muted, title);
        let selected_row = ui.highlighted_row();
        for (i, space) in app
            .spaces
            .iter()
            .enumerate()
            .skip(app.first)
            .take(app.visible())
        {
            let y = LIST + ITEM * (i - app.first) as i32;
            let active = i == app.current;
            let ui = selected_row.as_ref().filter(|_| active).unwrap_or(ui);
            let hover = app.hover == Target::Workspace(i)
                || app.hover == Target::CloseWorkspace(i)
                || app
                    .menu
                    .as_ref()
                    .is_some_and(|menu| menu.targets_workspace(i, space.id));
            if active || hover {
                c.rect(
                    9,
                    y,
                    left - 18,
                    52,
                    8,
                    if active { ui.active } else { ui.hover },
                );
            }
            if active {
                c.rect(10, y + 12, 3, 28, 2, ui.accent);
            }
            let ink = if active { ui.accent } else { ui.muted };
            if !space.emoji.is_empty() {
                let background = if active {
                    ui.active
                } else if hover {
                    ui.hover
                } else {
                    ui.side
                };
                c.emoji(19, y + 14, ink, background, &space.emoji);
            } else {
                for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                    c.rect(23 + dx, y + 19 + dy, 6, 6, 1, ink);
                }
            }
            let label = space.display_name(app);
            let preview = app.notices.preview(space.id);
            let bell = preview.is_some() || space.tabs.iter().any(|t| t.term.has_bell());
            use hayatty_vt::ProgramState::{Idle, Working};
            let detail = match (space.program_state(), preview) {
                (None | Some(Idle | Working), Some(message)) => Some((message, ui.warning)),
                (Some(state), _) => Some((program_label(state), program_color(ui, state))),
                (None, None) => {
                    let folder = space.tab().display_folder();
                    (space.custom_name.is_some() || folder != label).then_some((folder, ui.muted))
                }
            };
            let name = names.fit_name(c, &label, left - if bell { 106 } else { 90 });
            let name_y = y + if detail.is_some() { 5 } else { 16 };
            c.text(48, name_y, Font::Body, ui.fg, name);
            if bell {
                draw_bell(c, left - 54, name_y + 3, ui.warning);
            }
            if let Some((detail, ink)) = detail {
                let detail =
                    names.fit_prefix(detail, |s| c.text_width(Font::Small, s) <= left - 90);
                c.text(48, y + 28, Font::Small, ink, detail);
            }
            if hover || active {
                c.text(
                    left - 35,
                    y + 14,
                    Font::Strong,
                    if app.hover == Target::CloseWorkspace(i) {
                        ui.negative
                    } else {
                        ui.muted
                    },
                    "×",
                );
            } else if space.tabs.iter().any(|t| t.unread) {
                c.rect(left - 32, y + 22, 7, 7, 4, ui.accent);
            }
        }
        c.rect(13, h - 54, left - 26, 1, 0, ui.separator());
        if app.hover == Target::NewWorkspace {
            c.rect(9, h - 48, left - 18, 41, 7, ui.hover);
        }
        c.rect(19, h - 29, 14, 2, 1, ui.accent);
        c.rect(25, h - 35, 2, 14, 1, ui.accent);
        let label = tr!("新規ワークスペース", "New workspace");
        let end = 44 + c.text_width(Font::Body, label);
        let label = if end <= left - 12 {
            label
        } else {
            tr!("新規作成", "New")
        };
        c.text(44, h - 38, Font::Body, ui.fg, label);
        #[cfg(target_os = "macos")]
        if end <= left - 48
            && let Some(chord) = app.shortcuts.menu_key(menubar::Command::NewWorkspace)
        {
            let text = chord.label();
            let x = left - 16 - c.text_width(Font::Small, &text);
            if end + 6 <= x {
                c.text(x, h - 36, Font::Small, ui.muted, &text);
            }
        }
    }
    titlebar(app, c);
    c.rect(left, BAR, w - left, 42, 0, ui.side);
    c.rect(left, BAR + 41, w - left, 1, 0, ui.separator());
    if app.searching() {
        app.draw_search(c);
    } else {
        let count = app.visible_tab_count();
        draw_tabs(app, c, &mut names, 0..count);
        let x = app.header_x(count);
        if app.hover == Target::Add {
            c.rect(x + 5, BAR + 5, 31, 31, 6, ui.line);
        }
        c.rect(x + 14, BAR + 20, 13, 1, 0, ui.fg);
        c.rect(x + 20, BAR + 14, 1, 13, 0, ui.fg);
        for (axis, button) in app.split_buttons() {
            let enabled = app.menu_enabled(axis.command());
            let hover = enabled && app.hover == Target::Split(axis);
            let (bg, ink) = ui.button(hover, if hover { ui.line } else { ui.side }, ui.fg);
            if hover || ui.highlight_text().is_some() {
                c.rect(button.left + 1, button.top + 1, button.width - 2, 31, 6, bg);
            }
            let ink = if enabled { ink } else { ui.muted };
            let fill = if !enabled {
                ui.line
            } else if ui.highlight_text().is_some() {
                ink
            } else {
                ui.accent
            };
            let x = button.left + (button.width - 20) / 2;
            let y = button.top + (button.height - 16) / 2;
            c.rect(x, y, 20, 16, 3, ink);
            c.rect(x + 1, y + 1, 18, 14, 2, bg);
            match axis {
                panes::Axis::Right => {
                    c.rect(x + 9, y + 1, 1, 14, 0, ink);
                    c.rect(x + 11, y + 2, 7, 12, 1, fill);
                }
                panes::Axis::Down => {
                    c.rect(x + 1, y + 7, 18, 1, 0, ink);
                    c.rect(x + 2, y + 9, 16, 5, 1, fill);
                }
            }
        }
    }
    if let Some((x, y, width, height)) = app.insertion_line() {
        c.rect(x, y, width, height, 1, ui.accent);
    }
    let tab = app.tab();
    if let Some(f) = &tab.filter {
        filtered(app, c, f);
    } else {
        terminal(app, c);
    }
    status_bar(app, c);
    overlays(app, c);
    #[cfg(windows)]
    if app.settings
        && app.font.menu.is_none()
        && let Some([left, top, width, height]) = app.settings_focus
    {
        let (x, y) = app.settings_origin();
        let (x, y) = (x + left, y + top);
        // Keep the keyboard focus distinct from a selected tab, swatch or toggle.
        let ink = if app.editor.is_some() && ui.highlight_text().is_none() {
            0xffffff
        } else {
            ui.fg
        };
        c.rect(x, y, width, 2, 0, ink);
        c.rect(x, y + height - 2, width, 2, 0, ink);
        c.rect(x, y + 2, 2, height - 4, 0, ink);
        c.rect(x + width - 2, y + 2, 2, height - 4, 0, ink);
    }
    if let Some(panel) = &app.mcp_panel {
        panel.draw(app, c);
    }
    if let Some(picker) = &app.grid_picker {
        picker.draw(app, c);
    }
}

pub(crate) fn headers(app: &App, c: &mut impl Canvas, slots: std::ops::Range<usize>) {
    let (x, right) = app.header_edges(&slots);
    c.rect(x, BAR, right - x, 41, 0, app.colors().side);
    if app.searching() {
        app.draw_search(c);
    } else {
        draw_tabs(app, c, &mut NameBuffer::default(), slots);
    }
}

fn program_color(ui: &Theme, state: hayatty_vt::ProgramState) -> u32 {
    use hayatty_vt::ProgramState::*;
    match state {
        Idle => ui.muted,
        Working => ui.accent,
        Done => ui.positive,
        Error => ui.negative,
        Blocked(_) => ui.warning,
    }
}

fn draw_tabs(
    app: &App,
    c: &mut impl Canvas,
    names: &mut NameBuffer,
    slots: std::ops::Range<usize>,
) {
    let ui = app.colors();
    let selected_row = ui.highlighted_row();
    let ws = app.workspace();
    let width = app.tab_width();
    let mut x = app.header_x(slots.start);
    for (i, t) in ws
        .tabs
        .iter()
        .enumerate()
        .skip(ws.first + slots.start)
        .take(slots.len())
    {
        let active = i == ws.active;
        let ui = selected_row.as_ref().filter(|_| active).unwrap_or(ui);
        let hover = app.hover == Target::Tab(i)
            || app.hover == Target::Close(i)
            || app.menu.as_ref().is_some_and(|menu| menu.targets_tab(i));
        if active || hover {
            c.rect(
                x,
                BAR,
                width,
                41,
                0,
                if active { ui.base } else { ui.hover },
            );
        }
        if active {
            c.rect(x, BAR, width, 2, 0, ui.accent);
        }
        let progress = t.progress();
        let program = t.program();
        if let Some(share) = &t.share {
            use crate::mcp::{Phase, room::Notice};
            let (phase, notice) = share.phase_with_notice();
            if matches!(phase, Phase::Connected | Phase::Paused) {
                c.ui_icon(x + 11, BAR + 12, UiIcon::Mcp, ui.light);
            }
            match phase {
                Phase::Connected => match notice {
                    Some(Notice::Approval) => {
                        c.text(x + 27, BAR + 9, Font::Strong, ui.warning, "?")
                    }
                    Some(Notice::Check { unread }) => c.text(
                        x + 27,
                        BAR + 9,
                        Font::Strong,
                        if unread { ui.accent } else { ui.warning },
                        "!",
                    ),
                    Some(Notice::Unread) => c.rect(x + 27, BAR + 16, 9, 9, 3, ui.accent),
                    None => c.rect(x + 28, BAR + 17, 7, 7, 4, ui.positive),
                },
                Phase::Paused => {
                    c.rect(x + 29, BAR + 16, 2, 9, 1, ui.warning);
                    c.rect(x + 33, BAR + 16, 2, 9, 1, ui.warning);
                }
                Phase::Waiting => c.text(x + 12, BAR + 9, Font::Strong, ui.warning, "…"),
                Phase::Verify => c.text(x + 15, BAR + 9, Font::Strong, ui.warning, "?"),
                Phase::Closed => {}
            }
        } else if progress.is_none() && program.is_none() {
            c.text(
                x + 11,
                BAR + 9,
                Font::Strong,
                if active { ui.accent } else { ui.muted },
                ">_",
            );
        }
        let mut name_left = 38;
        if progress.is_some() || program.is_some() {
            use hayatty_vt::Progress;
            use std::fmt::Write;
            let (symbol, value, ink) = if let Some(p) = program {
                use hayatty_vt::ProgramState::*;
                let symbol = match p.state {
                    Idle => "·",
                    Working if p.progress.is_some() => "",
                    Working => "…",
                    Done => "✓",
                    Error => "!",
                    Blocked(_) => "?",
                };
                (symbol, p.progress, program_color(ui, p.state))
            } else {
                match progress.unwrap() {
                    Progress::Running(n) => ("", Some(n), ui.accent),
                    Progress::Error(n) => ("!", n, ui.negative),
                    Progress::Indeterminate => ("…", None, ui.accent),
                    Progress::Paused(n) => ("Ⅱ", n, ui.warning),
                }
            };
            let start = if t.share.is_some() { 38 } else { 11 };
            let text = &mut names.candidate;
            text.clear();
            text.push_str(symbol);
            if let Some(n) = value {
                let _ = write!(text, "{n}%");
            }
            c.text(x + start, BAR + 11, Font::Status, ink, text);
            name_left = name_left.max(start + c.text_width(Font::Status, text) + 7);
        }
        let label = t.display_name();
        let bell = t.term.has_bell() || app.notices.unread((ws.id, t.id));
        let ink = if active { ui.fg } else { ui.muted };
        let mut left = x + name_left;
        let end = x + width - if bell { 52 } else { 36 };
        let mut name = &*label;
        if let Some((mark, rest)) = split_mark(name)
            && let Some(advance) = c.mark([left, BAR + 10, end - left], ink, mark)
        {
            left += advance;
            name = rest;
        }
        let name = names.fit_name(c, name, end - left);
        if bell {
            draw_bell(c, x + width - 48, BAR + 13, ui.warning);
        }
        c.text(left, BAR + 10, Font::Body, ink, name);
        if hover || active {
            c.text(
                x + width - 25,
                BAR + 9,
                Font::Strong,
                if app.hover == Target::Close(i) {
                    ui.negative
                } else {
                    ui.muted
                },
                "×",
            );
        } else if t.unread {
            c.rect(x + width - 22, BAR + 17, 7, 7, 4, ui.accent);
        }
        c.rect(x + width - 1, BAR + 10, 1, 21, 0, ui.separator());
        x += width;
    }
}
// アプリは処理中などの状態を、名前の先頭の記号で伝える。等幅の書体はこの記号を半角の
// 小さな字形で持つことがあるので、名前と分けて大きさをそろえる。
fn split_mark(name: &str) -> Option<(char, &str)> {
    let mut chars = name.chars();
    let mark = chars.next().filter(|ch| {
        matches!(ch, '\u{2300}'..='\u{23ff}' | '\u{25a0}'..='\u{27bf}'
            | '\u{2800}'..='\u{28ff}' | '\u{2b00}'..='\u{2bff}')
    })?;
    let rest = chars.as_str();
    // 異体字セレクタや結合文字が続く記号は、1 文字だけを取り出すと形が変わる。
    (!rest.starts_with(|ch| hayatty_vt::width::char_width(ch) == 0)).then_some((mark, rest))
}

// 省略する名前があるときだけ、同じ描画中の候補と書記素の境界を使い回す。
#[derive(Default)]
struct NameBuffer {
    ends: Vec<usize>,
    candidate: String,
}

impl NameBuffer {
    fn fit_name<'a>(&'a mut self, c: &mut impl Canvas, text: &'a str, width: i32) -> &'a str {
        let fit = match c.name_fits().and_then(|fits| fits.get(text, width)) {
            Some(fit) => fit,
            None => {
                let fit = self.measure(text, |s| c.text_width(Font::Body, s) <= width);
                if let Some(fits) = c.name_fits() {
                    fits.insert(text, width, fit);
                }
                fit
            }
        };
        self.shorten(text, fit)
    }

    fn fit_prefix<'a>(&'a mut self, text: &'a str, fits: impl Fn(&str) -> bool) -> &'a str {
        let fit = self.measure(text, fits);
        self.shorten(text, fit)
    }

    fn shorten<'a>(&'a mut self, text: &'a str, fit: NameFit) -> &'a str {
        match fit {
            NameFit::Whole => text,
            NameFit::Hidden => "",
            NameFit::Cut(end) => {
                self.candidate.clear();
                self.candidate.push_str(&text[..end]);
                self.candidate.push('…');
                &self.candidate
            }
        }
    }

    fn measure(&mut self, text: &str, fits: impl Fn(&str) -> bool) -> NameFit {
        use unicode_segmentation::UnicodeSegmentation;
        if fits(text) {
            return NameFit::Whole;
        }

        let mut boundaries = text.grapheme_indices(true).map(|(i, g)| i + g.len());
        self.ends.clear();
        self.ends.push(0);
        let mut probe = |end: usize| {
            self.candidate.clear();
            self.candidate.push_str(&text[..end]);
            self.candidate.push('…');
            fits(&self.candidate)
        };
        // 先頭から少ししか表示できないときは、末尾まで分割しない。
        let mut low = 0;
        let mut high = 8;
        loop {
            let count = high + 1 - self.ends.len();
            self.ends.extend(boundaries.by_ref().take(count));
            if self.ends.len() <= high || self.ends[high] == text.len() {
                high = self.ends.len() - 1;
                break;
            }
            if !probe(self.ends[high]) {
                break;
            }
            low = high;
            high *= 2;
        }
        // 字形によって幅が単調に増えなくても、実際に収まった候補だけを残す。
        while low + 1 < high {
            let mid = (low + high) / 2;
            if probe(self.ends[mid]) {
                low = mid;
            } else {
                high = mid;
            }
        }
        // high が末尾なら、幅を超えたのは最初に測った元の名前だけ。
        // Windows では短い名前でも一時的に起きるので、最後の1文字を「…」に替える前に確かめる。
        if self.ends[high] == text.len() && fits(text) {
            return NameFit::Whole;
        }
        if low == 0 && !fits("…") {
            return NameFit::Hidden;
        }
        NameFit::Cut(self.ends[low])
    }
}
// U+2580..U+259F は比率と象限をセルの端から求める。隣の文字との間に余白を残さない。
#[inline]
pub(crate) fn block_element(
    ch: char,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    (ink, background): (u32, u32),
    mut rect: impl FnMut(i32, i32, i32, i32, u32),
) {
    let code = ch as i32;
    let (mx, my) = ((w + 1) / 2, h / 2);
    let mut fill = |dx, dy, width, height| rect(x + dx, y + dy, width, height, ink);
    match ch {
        '▀' => fill(0, 0, w, my),
        '▁'..='█' => {
            let height = (h * (code - 0x2580) + 4) / 8;
            fill(0, h - height, w, height);
        }
        '▉'..='▏' => fill(0, 0, (w * (0x2590 - code) + 4) / 8, h),
        '▐' => fill(mx, 0, w - mx, h),
        '░'..='▓' => {
            // Ghostty と同じ 8 ビットの濃度で、選択や反転を反映した背景に重ねる。
            let alpha = (ch as u32 - 0x2590) * 0x40;
            let shade = crate::theme::mix_ratio(background, ink, alpha, 255);
            rect(x, y, w, h, shade);
        }
        '▔' => fill(0, 0, w, (h + 4) / 8),
        '▕' => {
            let width = w - (w * 7 + 4) / 8;
            fill(w - width, 0, width, h);
        }
        '▖'..='▟' => {
            // 左上、右上、左下、右下の順で下位ビットから割り当てる。
            let mask = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(code - 0x2596) as usize];
            for (bit, dx, dy, width, height) in [
                (1, 0, 0, mx, my),
                (2, mx, 0, w - mx, my),
                (4, 0, my, mx, h - my),
                (8, mx, my, w - mx, h - my),
            ] {
                if mask & bit != 0 {
                    fill(dx, dy, width, height);
                }
            }
        }
        _ => unreachable!(),
    }
}

// 点字と罫線はフォントの余白が行の境目に出やすいのでセル全体を使う。
fn terminal_text(
    app: &App,
    c: &mut impl Canvas,
    x: i32,
    y: i32,
    font: Font,
    colors: (u32, u32),
    text: &str,
) {
    let (ink, background) = colors;
    let (w, h) = (app.font.cell_width(), app.font.line_height());
    let Some(ch) = text.chars().next() else {
        return;
    };
    match text {
        "╭" | "╮" | "╰" | "╯" => rounded::draw(c, [x, y, w, h], ch, colors),
        _ => {
            if text.len() == 3 && box_drawing::paint(c, ch, [x, y, w, h], 1, ink) {
                return;
            }
            if ('▀'..='▟').contains(&ch) && text.len() == 3 {
                return block_element(ch, x, y, w, h, colors, |x, y, w, h, color| {
                    c.rect(x, y, w, h, 0, color)
                });
            }
            if ch == Placeholder::CHAR {
                // 画像のセル。文字を描き終えてから、画像をまとめて描く。
                return;
            }
            if matches!(ch,'\u{1f000}'..='\u{1faff}' | '\u{2300}'..='\u{27ff}')
                && (hayatty_vt::width::char_width(ch) == 2
                    || text.contains('\u{fe0f}')
                    || text.contains('\u{200d}'))
                && !text.contains('\u{fe0e}')
            {
                return c.emoji_at_size(x, y, Some(h), ink, background, text);
            }
            if !('\u{2800}'..='\u{28ff}').contains(&ch) || text.len() != 3 {
                return c.text(x, y, font, ink, text);
            }
            braille_dots([x, y, w, h], text, |x, y, d| c.rect(x, y, d, d, 0, ink));
        }
    }
}

fn ascii_text<C: Canvas>(
    c: &mut C,
    mut x: i32,
    y: i32,
    cw: i32,
    font: Font,
    color: u32,
    text: &str,
) {
    for part in text.trim_end_matches(' ').as_bytes().chunks(MAX_RUN) {
        if (!C::SINGLE_GLYPH_RUNS && part.len() < 2) || !c.ascii_run(x, y, font, color, part) {
            for (i, &byte) in part.iter().enumerate() {
                if byte != b' ' {
                    c.text(
                        x + i as i32 * cw,
                        y,
                        font,
                        color,
                        char::from(byte).encode_utf8(&mut [0; 4]),
                    );
                }
            }
        }
        x += part.len() as i32 * cw;
    }
}

// プレビュー、変換中の文字列、フィルタも端末と同じ書体と文字送りで描く。
fn terminal_line(
    app: &App,
    c: &mut impl Canvas,
    mut x: i32,
    y: i32,
    colors: (u32, u32),
    text: &str,
) -> i32 {
    use unicode_segmentation::UnicodeSegmentation;
    let cw = app.font.cell_width();
    let ascii = |c: &mut _, x, s: &str| {
        ascii_text(c, x, y, cw, Font::Mono, colors.0, s);
        x + cw * s.len() as i32
    };
    if text.as_bytes().iter().all(|b| matches!(b, b' '..=b'~')) {
        return ascii(c, x, text);
    }
    // 結合文字が基底の ASCII と離れないように、書記素の境界で分ける。
    let mut start = 0;
    let mut clusters = text.grapheme_indices(true).peekable();
    let mut buffer = [0; 3 * MAX_RUN];
    while let Some((i, cluster)) = clusters.next() {
        if matches!(cluster.as_bytes(), [b' '..=b'~']) {
            continue;
        }
        if start < i {
            x = ascii(c, x, &text[start..i]);
        }
        start = i + cluster.len();
        // 合成が必要になった区間だけコピーする。原文は書記素単位で進め、
        // 描画用の長さは合成後の 1 字あたり 3 バイトで数える。
        let mut copied = false;
        let mut len = 0;
        let mut append = |unit: &str| {
            if len == buffer.len() {
                return false;
            }
            if wide_cluster(unit) {
                if copied {
                    buffer[len..len + 3].copy_from_slice(unit.as_bytes());
                }
            } else if let Some(ch) = composed_kana(unit) {
                if !copied {
                    buffer[..len].copy_from_slice(&text.as_bytes()[i..i + len]);
                    copied = true;
                }
                ch.encode_utf8(&mut buffer[len..]);
            } else {
                return false;
            }
            len += 3;
            true
        };
        if append(cluster) {
            while let Some((pos, next)) = clusters.next_if(|(_, next)| append(next)) {
                start = pos + next.len();
            }
            let run = if copied {
                std::str::from_utf8(&buffer[..len]).expect("composed kana are valid UTF-8")
            } else {
                &text[i..start]
            };
            wide_text(c, x, y, cw, Font::Mono, colors.0, run);
            x += 2 * cw * (len / 3) as i32;
        } else {
            terminal_text(app, c, x, y, Font::Mono, colors, cluster);
            if let Some(base) = cluster.chars().next() {
                x += cw * i32::from(hayatty_vt::width::char_width(base));
            }
        }
    }
    ascii(c, x, &text[start..])
}

// 描画時だけ全角仮名と濁点・半濁点の組を 1 字にする。異体字セレクタや
// ほかの結合文字が続く場合は書記素全体を元のまま描く。
fn composed_kana(text: &str) -> Option<char> {
    if text.len() != 6 {
        return None;
    }
    let mut chars = text.chars();
    match (chars.next()?, chars.next()?, chars.next()) {
        (base, mark @ ('\u{3099}' | '\u{309a}'), None) => {
            unicode_normalization::char::compose(base, mark)
        }
        _ => None,
    }
}

fn wide_cluster(text: &str) -> bool {
    text.len() == 3
        && text
            .chars()
            .next()
            .is_some_and(|ch| wide_glyph(ch as u32) && hayatty_vt::width::char_width(ch) == 2)
}

fn wide_text<C: Canvas>(c: &mut C, x: i32, y: i32, cw: i32, font: Font, ink: u32, text: &str) {
    if (C::SINGLE_GLYPH_RUNS || text.len() > 3) && c.wide_run(x, y, font, ink, text) {
        return;
    }
    for (i, ch) in text.chars().enumerate() {
        c.text(
            x + i as i32 * 2 * cw,
            y,
            font,
            ink,
            ch.encode_utf8(&mut [0; 4]),
        );
    }
}

// 全角用の書体で 1 字形ずつ配置できる BMP の範囲。結合文字は呼び出し側で除く。
pub(crate) fn wide_glyph(ch: u32) -> bool {
    matches!(ch, 0x2e80..=0xd7ff | 0xf900..=0xffef)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Text,
    Narrow,
    Wide,
    Fill(char),
    Braille,
}

// 対象は独立した文字だけ。結合文字や異体字セレクタを含むセル、
// 絵文字と図形で描く罫線や点字は従来の経路に残す。
fn narrow_glyph(text: &str) -> bool {
    let Some(c) = text.chars().next() else {
        return false;
    };
    c.len_utf8() == text.len()
        && matches!(c as u32,
        0xc0..=0x24f | 0x370..=0x52f | 0x1e00..=0x1fff |
        0x2010..=0x2027 | 0x2190..=0x2193 | 0x2212 | 0x25cf | 0x2713 | 0x276f)
}

fn narrow_text(c: &mut impl Canvas, x: i32, y: i32, cw: i32, font: Font, ink: u32, text: &str) {
    if c.narrow_run(x, y, font, ink, text) {
        return;
    }
    // 書体にない文字を含む場合も前後の ASCII のまとまりは維持する。
    let mut start = 0;
    let mut col = 0;
    for (byte, ch) in text.char_indices().filter(|(_, ch)| !ch.is_ascii()) {
        if start < byte {
            ascii_text(c, x + col * cw, y, cw, font, ink, &text[start..byte]);
            col += (byte - start) as i32;
        }
        start = byte + ch.len_utf8();
        c.text(x + col * cw, y, font, ink, &text[byte..start]);
        col += 1;
    }
    if start < text.len() {
        ascii_text(c, x + col * cw, y, cw, font, ink, &text[start..]);
    }
}

struct CellRun {
    bytes: [u8; 3 * MAX_RUN],
    byte_len: usize,
    #[cfg(test)]
    group_narrow: bool,
    start: usize,
    len: usize,
    kind: RunKind,
    braille: String,
    style: Style,
    selected: bool,
}

impl CellRun {
    fn cells(&self) -> usize {
        self.len * if self.kind == RunKind::Wide { 2 } else { 1 }
    }

    // 履歴と表示中の行で、まとめて描けるセルの条件をそろえる。
    fn push(
        &mut self,
        col: usize,
        cells: usize,
        style: Style,
        text: &str,
        selected: bool,
        draw: &mut impl FnMut(usize, usize, Style, &str, RunKind),
    ) {
        let mut buf = [0; 4];
        let text = if cells == 2
            && let Some(ch) = composed_kana(text)
        {
            ch.encode_utf8(&mut buf)
        } else {
            text
        };
        let kind = match (cells, text.as_bytes()) {
            (1, [b' '..=b'~']) => Some(RunKind::Text),
            #[cfg(test)]
            (1, [_, _] | [_, _, _]) if !self.group_narrow && narrow_glyph(text) => None,
            (1, [_, _] | [_, _, _]) if narrow_glyph(text) => Some(RunKind::Text),
            (1, [_, _, _]) => match text.chars().next() {
                Some('\u{2800}'..='\u{28ff}') => Some(RunKind::Braille),
                Some(ch @ ('█' | '░'..='▓')) => Some(RunKind::Fill(ch)),
                Some(ch) if box_drawing::horizontal(ch) => Some(RunKind::Fill(ch)),
                _ => None,
            },
            (2, [_, _, _]) if text.chars().next().is_some_and(|ch| wide_glyph(ch as u32)) => {
                Some(RunKind::Wide)
            }
            _ => None,
        };
        let Some(kind) = kind else {
            self.flush(draw);
            draw(col, cells, style, text, RunKind::Text);
            return;
        };
        let unbounded = match self.kind {
            RunKind::Fill(ch) => box_drawing::horizontal(ch),
            kind => kind == RunKind::Braille,
        };
        if (self.len == MAX_RUN && !unbounded)
            || self.kind != kind
            || self.start + self.cells() != col
            || self.style != style
            || self.selected != selected
        {
            self.flush(draw);
        }
        if self.len == 0 {
            self.start = col;
            self.byte_len = 0;
            self.kind = kind;
            self.style = style;
            self.selected = selected;
        }
        match kind {
            // この描画中だけ最長の区間の容量を再利用する。
            RunKind::Braille => self.braille.push_str(text),
            RunKind::Fill(_) if self.len > 0 => {}
            _ => {
                let end = self.byte_len + text.len();
                self.bytes[self.byte_len..end].copy_from_slice(text.as_bytes());
                self.byte_len = end;
            }
        }
        self.len += 1;
    }

    fn flush(&mut self, draw: &mut impl FnMut(usize, usize, Style, &str, RunKind)) {
        if self.len == 0 {
            return;
        }
        let end = match self.kind {
            RunKind::Braille => {
                draw(self.start, self.len, self.style, &self.braille, self.kind);
                self.braille.clear();
                self.len = 0;
                return;
            }
            RunKind::Fill(_) => 3,
            RunKind::Wide => self.len * 3,
            RunKind::Text | RunKind::Narrow => self.byte_len,
        };
        let text = std::str::from_utf8(&self.bytes[..end]).expect("セル単位の UTF-8");
        let kind = if self.kind == RunKind::Text && self.len != end {
            RunKind::Narrow
        } else {
            self.kind
        };
        draw(self.start, self.cells(), self.style, text, kind);
        self.len = 0;
    }
}

/// 横に並ぶ半分のブロック文字。画像や動画ではセルごとに書式が変わるので、色だけを集める。
#[derive(Default)]
struct HalfRun {
    /// 最初のセル。
    cell: [i32; 4],
    colors: Vec<HalfColors>,
}

impl HalfRun {
    /// 形や色を変えるか、文字に線を重ねる属性。
    const DECORATED: u16 =
        attr::DIM | attr::ITALIC | attr::UNDERLINE | attr::HIDDEN | attr::STRIKE | attr::OVERLINE;

    /// 並びに加えたら true を返す。加えないときは、並びをそこで描き終える。
    fn push(
        &mut self,
        c: &mut impl Canvas,
        cell: [i32; 4],
        cells: usize,
        text: &str,
        colors: Option<(u32, Option<u32>)>,
    ) -> bool {
        let end = self.cell[0] + self.colors.len() as i32 * self.cell[2];
        let joined = !self.colors.is_empty() && end == cell[0];
        let pair = colors.and_then(|(ink, background)| match text {
            "▀" => Some([Some(ink), background]),
            "▄" => Some([background, Some(ink)]),
            "█" => Some([Some(ink); 2]),
            _ => text.bytes().all(|b| b == b' ').then_some([background; 2]),
        });
        if !joined || pair.is_none() {
            self.flush(c);
            self.cell = cell;
        }
        let Some(pair) = pair else {
            return false;
        };
        self.colors.extend(std::iter::repeat_n(pair, cells));
        true
    }

    fn flush(&mut self, c: &mut impl Canvas) {
        let parts = || self.colors.chunk_by(|a, b| a == b);
        // CPU で塗る描画先では、画像 1 枚に矩形 6 つほどの手間がかかる。
        if parts().nth(3).is_none() || !c.half_blocks(self.cell, &self.colors) {
            let [mut x, y, w, h] = self.cell;
            let middle = h / 2;
            for same in parts() {
                let [upper, lower] = same[0];
                let width = same.len() as i32 * w;
                let mut fill = |y, h, color: Option<u32>| {
                    if let Some(color) = color {
                        c.rect(x, y, width, h, 0, color);
                    }
                };
                if upper == lower {
                    fill(y, h, upper);
                } else {
                    fill(y, middle, upper);
                    fill(y + middle, h - middle, lower);
                }
                x += width;
            }
        }
        self.colors.clear();
    }
}

fn terminal<C: Canvas>(app: &App, c: &mut C) {
    if app.split_view() {
        if C::IMAGES {
            app.images.borrow_mut().begin();
        }
        for (index, area) in app.panes() {
            pane_rows(
                app,
                c,
                index,
                area,
                0..app.workspace().tabs[index].term.rows(),
            );
        }
        if C::IMAGES {
            app.images.borrow_mut().trim();
        }
        c.rows(Some(app.font.line_height()));
        for area in app.dividers() {
            c.rect(
                area.left,
                area.top,
                area.width,
                area.height,
                0,
                app.colors().side,
            );
            let (x, y, w, h) = if area.width < area.height {
                (area.width / 2, 0, 1, area.height)
            } else {
                (0, area.height / 2, area.width, 1)
            };
            c.rect(
                area.left + x,
                area.top + y,
                w,
                h,
                0,
                app.colors().separator(),
            );
            // A short grip makes the draggable part visible on a quiet terminal.
            if w == 1 {
                c.rect(
                    area.left + x - 1,
                    area.top + (h - 22) / 2,
                    3,
                    22,
                    1,
                    app.colors().muted,
                );
            } else {
                c.rect(
                    area.left + (w - 22) / 2,
                    area.top + y - 1,
                    22,
                    3,
                    1,
                    app.colors().muted,
                );
            }
        }
        c.rows(None);
        return;
    }
    let bg = app.terminal_background();
    if bg != app.colors().base {
        c.rect(
            app.left(),
            TOP,
            app.width - app.left(),
            app.height - TOP - BOTTOM,
            0,
            bg,
        );
    }
    terminal_rows(app, c, 0..app.tab().term.rows());
    split_preview(app, c, TOP..app.height);
}

pub(crate) fn terminal_rows<C: Canvas>(app: &App, c: &mut C, rows: std::ops::Range<usize>) {
    draw_rows(app, c, app.workspace().active, app.pane_area(), rows);
}

pub(crate) fn pane_rows(
    app: &App,
    c: &mut impl Canvas,
    index: usize,
    area: crate::app::panes::Area,
    rows: std::ops::Range<usize>,
) {
    let lh = app.font.line_height();
    let y = area.top + rows.start as i32 * lh;
    let height = rows.len() as i32 * lh;
    let active = app.workspace().active == index;
    let bg = app.pane_colors(index, app.pane_palette(index)).1;
    let first = rows.contains(&0);
    c.rows(Some(lh));
    c.rect(area.left, y, area.width, height, 0, bg);
    c.clipped([area.left, y, area.width, height], |c| {
        draw_rows(app, c, index, area, rows)
    });
    if active {
        c.rows(Some(lh));
        c.rect(area.left + 1, y, 2, height, 0, app.colors().accent);
    }
    if first {
        c.rows(Some(lh));
        let button = area.close_button(lh);
        let hover = app.hover == Target::ClosePane(app.workspace().tabs[index].id);
        let ui = app.colors();
        let size = button.width.min(lh);
        let top = button.top + (lh - size) / 2;
        let left = button.left + (button.width - size) / 2;
        c.rect(
            left,
            top,
            size,
            size,
            4,
            if hover { ui.hover } else { ui.side },
        );
        let ink = if hover { ui.negative } else { ui.muted };
        let x = button.left + (button.width - c.text_width(Font::Strong, "×")) / 2;
        let y = button.top + (lh - app.font.size - 4) / 2;
        c.clipped([button.left, button.top, button.width, lh], |c| {
            c.text(x, y, Font::Strong, ink, "×");
        });
    }
    c.rows(None);
    if active {
        split_preview(app, c, y..y + height);
    }
}

fn draw_rows<C: Canvas>(
    app: &App,
    c: &mut C,
    index: usize,
    area: crate::app::panes::Area,
    rows: std::ops::Range<usize>,
) {
    let active = index == app.workspace().active;
    let tab = &app.workspace().tabs[index];
    let palette = app.pane_palette(index);
    let mut ui = *app.colors();
    (ui.fg, ui.base) = app.pane_colors(index, palette);
    let (w, left) = (area.left + area.width, area.left);
    let styles = app.pane_styles(index);
    let link = app.hovered_link().filter(|_| active);
    let x0 = left + PAD;
    let selection = if active {
        app.range().or_else(|| app.search_range())
    } else {
        None
    };
    let rectangle = app.rectangle_columns().is_some();
    let (cw, lh) = (app.font.cell_width(), app.font.line_height());
    c.rows(Some(lh));
    let mut run = CellRun {
        bytes: [0; 3 * MAX_RUN],
        byte_len: 0,
        #[cfg(test)]
        group_narrow: c.group_narrow(),
        start: 0,
        len: 0,
        kind: RunKind::Text,
        braille: String::new(),
        style: Style::default(),
        selected: false,
    };
    let mut halves = HalfRun::default();
    // 右端の印をコマンドの先頭にだけ描くため、更新範囲の直前も 1 行だけ調べる。
    let mut blocks = app.pane_blocks(index, rows.start.saturating_sub(1)..rows.end);
    let mut previous = if rows.start == 0 {
        None
    } else {
        blocks.next().flatten().map(|b| b.prompt)
    };
    for (row, block) in rows.clone().zip(blocks) {
        let y = area.top + row as i32 * lh;
        let mut row_bg = ui.base;
        if let Some(b) = block {
            let selected = Some(b.prompt) == tab.selected;
            let ink = if b.status.is_some_and(|s| s != 0) {
                ui.negative
            } else if selected {
                ui.accent
            } else {
                ui.guide
            };
            if selected {
                row_bg = ui.block;
                c.rect(
                    left + 3,
                    y,
                    w - left - 4,
                    app.font.line_height(),
                    0,
                    ui.block,
                );
            }
            // 行の境目に隙間ができないよう、左の線は角を丸めずに描く。
            c.rect(left + 6, y, 2, lh, 0, ink);
            if (active && matches!(app.hover,Target::More(r) if r==row))
                || previous != Some(b.prompt)
            {
                let margin = area.command_margin(app.split_view(), row);
                let x = if margin.end == w { w - 12 } else { left + 11 };
                for d in [-4, 0, 4] {
                    c.command_mark([x, y + (lh - 3) / 2 + d, 3, 3], ui.muted, row_bg);
                }
            }
        }
        previous = block.map(|b| b.prompt);
        let live = row
            .checked_sub(tab.history.rows.len())
            .map(|r| app.pane_row(index, r));
        let highlight = link.filter(|link| (link.start.0..=link.end.0).contains(&row));
        #[cfg(windows)]
        if highlight.is_none()
            && !selection.is_some_and(|(start, end)| {
                if rectangle {
                    (start.0..=end.0).contains(&row)
                } else {
                    start < end && start.0 <= row && (row, 0) < end
                }
            })
        {
            let ink = RowInk {
                fg: ui.fg,
                base: ui.base,
                row: row_bg,
                palette,
            };
            let grouped = if let Some((cells, used, extra)) = live {
                let row = &cells[..used.min(cells.len())];
                if let Some(extra) = extra {
                    grouped_kana(c, x0, y, row, extra, styles, ink)
                } else {
                    c.grouped_row(x0, y, row, styles, ink)
                }
            } else {
                grouped_history(c, x0, y, &tab.history, row, ink)
            };
            if grouped {
                continue;
            }
        }
        let selected = |col: usize, width: usize| {
            selection.is_some_and(|(start, end)| {
                if rectangle {
                    (start.0..=end.0).contains(&row) && col < end.1 && col + width > start.1
                } else {
                    (row, col) >= start && (row, col) < end
                }
            })
        };
        // Italic ink can cross into a neighbouring cell. Finish the row's
        // backgrounds before painting that suffix, without buffering its text.
        // Rows without italics still take one pass.
        let mut paint_row = |replay: Option<usize>| {
            let mut deferred = None;
            let mut draw = |col: usize, cells: usize, s: Style, text: &str, kind: RunKind| {
                if replay.is_some_and(|start| col < start) {
                    return;
                }
                let x = x0 + col as i32 * cw;
                let width = cells as i32 * cw;
                let (mut fg, mut bg) =
                    (palette.resolve(s.fg, ui.fg), palette.resolve(s.bg, ui.base));
                if s.attrs & attr::REVERSE != 0 {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if selected(col, cells) {
                    bg = ui.selection;
                    fg = ui.on_highlight(fg);
                }
                if C::HALF_BLOCKS && (!halves.colors.is_empty() || matches!(text, "▀" | "▄")) {
                    let plain =
                        replay.is_none() && deferred.is_none() && s.attrs & HalfRun::DECORATED == 0;
                    let colors = plain.then_some((fg, (bg != ui.base).then_some(bg)));
                    if halves.push(c, [x, y, cw, lh], cells, text, colors) {
                        return;
                    }
                }
                if bg != ui.base {
                    if replay.is_none() {
                        c.rect(x, y, width, lh, 0, bg);
                    }
                } else {
                    bg = row_bg;
                }
                if replay.is_none() && (deferred.is_some() || s.attrs & attr::ITALIC != 0) {
                    deferred.get_or_insert(col);
                    return;
                }
                if s.attrs & attr::HIDDEN != 0 {
                    return;
                }
                if s.attrs & attr::DIM != 0 {
                    fg = crate::theme::mix(fg, bg, 50);
                }
                if !matches!(text, "" | " ") {
                    let font = Font::terminal(s.attrs);
                    if kind == RunKind::Braille && cells > 1 {
                        let cell = [x, y, cw, lh];
                        if !c.braille_run(cell, fg, text) {
                            braille_dots(cell, text, |x, y, d| c.rect(x, y, d, d, 0, fg));
                        }
                    } else if kind == RunKind::Wide {
                        wide_text(c, x, y, cw, font, fg, text);
                    } else if kind == RunKind::Narrow {
                        narrow_text(c, x, y, cw, font, fg, text);
                    } else if let Some(ch @ '─'..='╿') = text.chars().next()
                        && text.len() == 3
                        && box_drawing::paint(c, ch, [x, y, cw, lh], cells, fg)
                    {
                    } else if cells > 1 && matches!(text, "█" | "░" | "▒" | "▓") {
                        block_element(
                            text.chars().next().unwrap(),
                            x,
                            y,
                            width,
                            lh,
                            (fg, bg),
                            |x, y, w, h, color| c.rect(x, y, w, h, 0, color),
                        );
                    } else if (text.len() > 1 && text.is_ascii())
                        || (C::SINGLE_GLYPH_RUNS && matches!(text.as_bytes(), [b'!'..=b'~']))
                    {
                        ascii_text(c, x, y, cw, font, fg, text);
                    } else {
                        terminal_text(app, c, x, y, font, (fg, bg), text);
                    }
                }
                if s.attrs & attr::UNDERLINE != 0 {
                    let ink = palette.resolve(s.ul, fg);
                    match s.underline() {
                        Underline::Single => c.rect(x, y + lh - 3, width, 1, 0, ink),
                        kind => c.underline_pattern(kind, x0, [x, y, width, lh], ink),
                    }
                }
                if s.attrs & attr::STRIKE != 0 {
                    c.rect(x, y + lh / 2, width, 1, 0, fg);
                }
                if s.attrs & attr::OVERLINE != 0 {
                    c.rect(x, y, width, 1, 0, fg);
                }
            };
            let mut paint_cell = |col, cells, mut style: Style, text: &str| {
                if let Some(link) = highlight
                    && (link.start..=link.end).contains(&(row, col))
                {
                    style.attrs |= attr::UNDERLINE;
                    style.ul = Color::DEFAULT;
                    style.fg = if style.fg == Color::DEFAULT {
                        Color(0x0200_0000 | ui.accent)
                    } else {
                        Color::DEFAULT
                    };
                }
                run.push(col, cells, style, text, selected(col, cells), &mut draw);
            };
            let Some((cells, used, extra)) = live else {
                let mut col = 0;
                let mut chars = tab.history.row_cells(row);
                for span in tab.history.row_spans(row) {
                    let end = col + usize::from(span.cells);
                    while col < end {
                        let Some((unit, width)) = chars.next() else {
                            break;
                        };
                        let cells = usize::from(width);
                        paint_cell(col, cells, span.style, unit);
                        col += cells;
                    }
                }
                // 画面の行と同じように、選んだ範囲の空いた所も塗る。行が履歴へ移っても、見え方が
                // 変わらない。
                if selection.is_some() && !rectangle {
                    for col in (col..tab.term.cols()).filter(|&col| selected(col, 1)) {
                        paint_cell(col, 1, Style::default(), " ");
                    }
                }
                run.flush(&mut draw);
                return deferred;
            };
            let end = if selection.is_some() && !rectangle {
                cells.len()
            } else {
                used.min(cells.len())
            };
            for (col, cell) in cells[..end].iter().copied().enumerate() {
                if (cell.0 == 0 && !selected(col, 1))
                    || cell.kind() == WidthKind::WideRight
                    || (rectangle && cell.kind() == WidthKind::WrapPad)
                {
                    continue;
                }
                let width = if cell.kind() == WidthKind::WideLeft {
                    2
                } else {
                    1
                };
                let style = styles
                    .get(cell.style() as usize)
                    .copied()
                    .unwrap_or_default();
                paint_cell(col, width, style, cell_text(cell, extra, &mut [0; 4]));
            }
            run.flush(&mut draw);
            deferred
        };
        if let Some(first) = paint_row(None) {
            paint_row(Some(first));
        }
        halves.flush(c);
    }
    if C::IMAGES {
        terminal_images(app, c, index, area, rows.clone());
    }
    let ((row, col), shape) = app.display_cursor();
    if active
        && shape.is_some()
        && !app.omit_cursor
        && !app.searching()
        && rows.contains(&row)
        && tab.history.rows.is_empty()
        && tab.shell.is_some()
    {
        let composing = !app.marked.is_empty()
            && app.rename.is_none()
            && app.font.menu.is_none()
            && tab.filter.is_none();
        let cursor = if composing {
            let end = draw_preedit(app, c, row, col);
            Some(Cursor::thin(app, end))
        } else {
            Cursor::new(app)
        };
        if let Some(cursor) = cursor {
            cursor.draw(app, c);
        }
    }
    c.rows(None);
}

/// 入力カーソル。本文と一緒に描くときも、点滅のために切り離して描くときも同じ画素にする。
#[derive(Clone, PartialEq)]
pub(crate) struct Cursor {
    /// 塗る範囲。下の文字も、この外には描かない。
    pub(crate) area: [i32; 4],
    pub(crate) color: u32,
    /// ブロックで隠れる文字と書体。空白の上では None。
    pub(crate) glyph: Option<(String, Font)>,
}

impl Cursor {
    pub(crate) fn new(app: &App) -> Option<Self> {
        let ((row, col), shape) = app.display_cursor();
        let shape = shape?;
        // ほかの欄に入力している間は、端末のカーソルを出さない。
        if app.field_cursor().is_some() {
            return None;
        }
        let at = app.cursor_cell();
        if !app.focused || shape == CursorShape::Bar {
            return Some(Self::thin(app, at));
        }
        let y = at.1;
        // 全角文字の右半分にいるときも、文字全体に重ねる。
        let (cw, lh) = (app.font.cell_width(), app.font.line_height());
        let (cells, _, extra) = app.display_row(row);
        let edge = cells
            .get(col)
            .is_some_and(|cell| cell.kind() == WidthKind::WideRight);
        let start = col.saturating_sub(usize::from(edge));
        let cell = cells.get(start).copied().unwrap_or_default();
        let x = app.pane_area().left + PAD + start as i32 * cw;
        let width = if cell.kind() == WidthKind::WideLeft {
            cw * 2
        } else {
            cw
        };
        let color = app
            .display_palette()
            .cursor(app.cursor_color(app.colors().accent));
        if shape == CursorShape::Underline {
            return Some(Self {
                area: [x, y + lh - 2, width, 2],
                color,
                glyph: None,
            });
        }
        let attrs = app
            .display_styles()
            .get(cell.style() as usize)
            .map_or(0, |style| style.attrs);
        let mut buf = [0; 4];
        let text = cell_text(cell, extra, &mut buf);
        let visible = attrs & attr::HIDDEN == 0 && !matches!(text, "" | " ");
        Some(Self {
            area: [x, y, width, lh],
            color,
            glyph: visible.then(|| (text.to_owned(), Font::terminal(attrs))),
        })
    }

    // 縦棒。フォーカスがない間は下線にする。
    fn thin(app: &App, (x, y): (i32, i32)) -> Self {
        let (cw, lh) = (app.font.cell_width(), app.font.line_height());
        let (area, color) = if app.focused {
            ([x, y + 1, app.bar_width, lh - 2], app.colors().accent)
        } else {
            ([x, y + lh - 2, cw, 2], app.colors().muted)
        };
        Self {
            area,
            color: app.display_palette().cursor(app.cursor_color(color)),
            glyph: None,
        }
    }

    /// 行のまとめ描きを維持し、最後にカーソルの下の 1 文字だけを描き直す。
    pub(crate) fn draw<C: Canvas>(&self, app: &App, c: &mut C) {
        let [x, y, w, h] = self.area;
        c.rect(x, y, w, h, 0, self.color);
        let Some((text, font)) = &self.glyph else {
            return;
        };
        let ink = cursor_ink(self.color);
        c.clipped(self.area, |c| {
            if let Some(ch) = composed_kana(text) {
                wide_text(
                    c,
                    x,
                    y,
                    app.font.cell_width(),
                    *font,
                    ink,
                    ch.encode_utf8(&mut [0; 4]),
                );
            } else {
                terminal_text(app, c, x, y, *font, (ink, self.color), text);
            }
        });
    }
}

/// 同じ画像の続きが並んだ、長方形のセル。
struct ImageStrip {
    image: u32,
    placement: u32,
    /// 画像の左上のセルが来る、画面の桁と行。画面の外にもなる。
    corner: (i32, i32),
    cols: std::ops::Range<usize>,
    rows: std::ops::Range<usize>,
}

impl ImageStrip {
    fn cell(row: usize, col: usize, place: Placeholder) -> Self {
        Self {
            image: place.image,
            placement: place.placement,
            corner: (
                col as i32 - i32::from(place.column),
                row as i32 - i32::from(place.row),
            ),
            cols: col..col + 1,
            rows: row..row + 1,
        }
    }

    fn continues(&self, other: &Self) -> bool {
        (self.image, self.placement, self.corner) == (other.image, other.placement, other.corner)
    }
}

/// 文字を描き終えた行に、画像を重ねる。画像を持たない画面では、最初の判定だけで戻る。
fn terminal_images(
    app: &App,
    c: &mut impl Canvas,
    index: usize,
    area: crate::app::panes::Area,
    rows: std::ops::Range<usize>,
) {
    let tab = &app.workspace().tabs[index];
    let all = rows.len() == tab.term.rows();
    let images = app.pane_images(index);
    let Some(images) = images else {
        if all && !app.split_view() {
            app.images.borrow_mut().trim_unseen();
        }
        return;
    };
    let (cw, lh) = (app.font.cell_width(), app.font.line_height());
    let scale = app.display_scale();
    let cell = (
        f64::from(cw) * f64::from(scale),
        f64::from(app.row_grid().pixels()),
    );
    let fit = |strip: &ImageStrip| {
        let (image, place) = images.find(strip.image, strip.placement)?;
        let native = tab
            .image_click
            .as_ref()
            .is_some_and(|click| click.native(image, strip.placement, place));
        Some((image, Fit::new(image, place, cell, native)))
    };
    let mut cache = app.images.borrow_mut();
    if !app.split_view() {
        cache.begin();
    }
    for strip in image_strips(app, index, rows) {
        let Some((image, fit)) = fit(&strip) else {
            continue;
        };
        let Some(bitmap) = cache.get(image, fit.size, app.waker()) else {
            continue;
        };
        let x = |col: i32| area.left + PAD + col * cw;
        let y = |row: i32| area.top + row * lh;
        c.image(&ImagePart {
            bitmap: &bitmap,
            frame: (x(strip.corner.0), y(strip.corner.1)),
            offset: fit.offset,
            cells: [
                x(strip.cols.start as i32),
                y(strip.rows.start as i32),
                strip.cols.len() as i32 * cw,
                strip.rows.len() as i32 * lh,
            ],
            scale,
        });
    }
    if app.split_view() {
        return;
    }
    if !all {
        // 書き直しの多くは、変わった行だけを描いて済ませる。全体を描くのを待つと、見えなくなった
        // 画像の画素が、合計の上限までたまる。
        if !cache.crowded() {
            return;
        }
        for (image, fit) in image_strips(app, index, 0..tab.term.rows())
            .iter()
            .filter_map(fit)
        {
            cache.keep(image, fit.size);
        }
    }
    cache.trim();
}

fn image_strips(app: &App, index: usize, rows: std::ops::Range<usize>) -> Vec<ImageStrip> {
    // 縦に続く相手は直前の行にある。1 行に多くの画像が並ぶ画面でも、探す量を増やさない。
    const NEIGHBOURS: usize = 16;
    let mut strips: Vec<ImageStrip> = Vec::new();
    for row in rows {
        let first = strips.len();
        image_cells(app, index, row, |col, place| {
            let cell = ImageStrip::cell(row, col, place);
            match strips[first..].last_mut() {
                Some(last) if last.cols.end == col && last.continues(&cell) => last.cols.end += 1,
                _ => strips.push(cell),
            }
        });
        for strip in strips.split_off(first) {
            let above = strips.iter_mut().rev().take(NEIGHBOURS).find(|above| {
                above.rows.end == row && above.cols == strip.cols && above.continues(&strip)
            });
            match above {
                Some(above) => above.rows.end += 1,
                None => strips.push(strip),
            }
        }
    }
    strips
}

/// 省略された画像番号を描画時と同じ方法で補う。マウス報告の位置は 0 始まりに変換済み。
pub(crate) fn image_click(app: &App, col: usize, row: usize) -> Option<crate::images::ImageClick> {
    let images = app.display_images()?;
    let mut hit = None;
    image_cells(app, app.workspace().active, row, |at, p| {
        if at == col {
            hit = Some(p);
        }
    });
    let p = hit?;
    let (_, thumbnail) = images.find(p.image, p.placement)?;
    Some(crate::images::ImageClick::new(
        p.image,
        p.placement,
        thumbnail,
        images.version(),
    ))
}

/// 1 行にある画像のセルを、左から順に渡す。
fn image_cells(app: &App, index: usize, row: usize, mut visit: impl FnMut(usize, Placeholder)) {
    let tab = &app.workspace().tabs[index];
    if let Some(row) = row.checked_sub(tab.history.rows.len()) {
        let (cells, used, extra) = app.pane_row(index, row);
        let cells = &cells[..used.min(cells.len())];
        let styles = app.pane_styles(index);
        Placeholder::in_cells(cells, extra, styles, visit);
    } else if tab.history.row_text(row).contains(Placeholder::CHAR) {
        let mut left: Option<(usize, Placeholder)> = None;
        let mut read = |col: usize, text: &str, style: &Style| {
            // 番号を省いたセルは、すぐ左のセルから補う。
            let before = left.filter(|(at, _)| at + 1 == col).map(|(_, place)| place);
            left = Placeholder::read(text, style, before).map(|place| (col, place));
            if let Some((col, place)) = left {
                visit(col, place);
            }
        };
        let mut col = 0;
        let mut units = tab.history.row_cells(row);
        for span in tab.history.row_spans(row) {
            let end = col + usize::from(span.cells);
            while col < end {
                let Some((text, width)) = units.next() else {
                    break;
                };
                read(col, text, &span.style);
                col += usize::from(width);
            }
        }
    }
}

#[inline]
fn cell_text<'a>(
    cell: hayatty_vt::Cell,
    extra: Option<&'a hayatty_vt::row::RowExtra>,
    buf: &'a mut [u8; 4],
) -> &'a str {
    if cell.is_cluster() {
        extra.map_or("", |e| e.cluster(cell.codepoint()))
    } else if cell.codepoint() != 0 {
        char::from_u32(cell.codepoint())
            .unwrap_or(char::REPLACEMENT_CHARACTER)
            .encode_utf8(buf)
    } else {
        ""
    }
}

// IME の変換中は画面だけを覆う。シェルが入力を確定するまで端末のセルは変えない。
fn draw_preedit(app: &App, c: &mut impl Canvas, mut row: usize, mut col: usize) -> (i32, i32) {
    use unicode_segmentation::UnicodeSegmentation;
    let (cw, lh) = (app.font.cell_width(), app.font.line_height());
    let (cols, rows) = (app.tab().term.cols(), app.tab().term.rows());
    let left = app.pane_area().left + PAD;
    let palette = app.display_palette();
    let mut ui = *app.colors();
    (ui.fg, ui.base) = app.pane_colors(app.workspace().active, palette);
    let mut text = app.marked.as_str();
    let mut caret = app.cursor_cell();
    while row < rows && !text.is_empty() {
        // 最終行では下に折り返せないので、収まらない分だけ開始位置を左に寄せる。
        let limit = if row + 1 == rows {
            cols
        } else {
            cols.saturating_sub(col)
        };
        let (mut bytes, mut width) = (0, 0);
        for cluster in text.graphemes(true) {
            let cells = usize::from(hayatty_vt::width::char_width(
                cluster.chars().next().unwrap(),
            ));
            if width + cells > limit {
                break;
            }
            bytes += cluster.len();
            width += cells;
        }
        if width > 0 {
            col = col.min(cols - width);
            let end = col + width;
            let cells = app.display_row(row).0;
            // 覆う範囲の端が既存の全角文字を分断する場合は、残り半分も隠す。
            let right_half = |i: usize| {
                cells
                    .get(i)
                    .is_some_and(|cell| cell.kind() == WidthKind::WideRight)
            };
            let start = col.saturating_sub(usize::from(right_half(col)));
            let stop = end + usize::from(right_half(end));
            let y = app.pane_area().top + row as i32 * lh;
            c.rect(
                left + start as i32 * cw,
                y,
                (stop - start) as i32 * cw,
                lh,
                0,
                ui.base,
            );
            let x = terminal_line(
                app,
                c,
                left + col as i32 * cw,
                y,
                (ui.accent, ui.base),
                &text[..bytes],
            );
            caret = (x.min(left + cols as i32 * cw - app.bar_width), y);
        }
        text = &text[bytes..];
        row += 1;
        col = 0;
    }
    caret
}

// Leave both ends visible so branches with the same prefix stay distinguishable.
fn fit_label<'a>(c: &impl Canvas, text: &'a str, budget: i32) -> std::borrow::Cow<'a, str> {
    let fits = |s: &str| c.text_width(Font::Status, s) <= budget;
    if fits(text) {
        return text.into();
    }
    if !fits("…") {
        return "".into();
    }
    let mut low = 0;
    let mut high = text.len();
    let short = |n: usize| {
        let head = text.floor_char_boundary(n.div_ceil(2));
        let tail = text.ceil_char_boundary(text.len() - n / 2);
        format!("{}…{}", &text[..head], &text[tail..])
    };
    while low + 1 < high {
        let mid = (low + high) / 2;
        if fits(&short(mid)) {
            low = mid;
        } else {
            high = mid;
        }
    }
    short(low).into()
}

fn font_label(name: &str, bundled: bool) -> std::borrow::Cow<'_, str> {
    if bundled {
        format!("{name}{}", tr!("（同梱版）", " (bundled)")).into()
    } else if cfg!(target_os = "macos") && name == crate::preferences::DEFAULT_FONT {
        tr!("システム標準", "System default").into()
    } else {
        name.into()
    }
}

// 左の書体名は、右のスイッチの対象と、OS に入れる版の配布先を兼ねて示す。
#[cfg(target_os = "macos")]
fn font_source(app: &App, c: &mut impl Canvas, names: &mut NameBuffer, x: i32, y: i32) {
    let ui = app.colors();
    let top = y + FONT_SOURCE_ROW.start;
    let height = FONT_SOURCE_ROW.end - FONT_SOURCE_ROW.start;
    let text_y = top + (height - app.font.size - 2) / 2;
    let on = app.font.prefer_bundled;
    for link in &FONT_LINKS {
        let left = x + link.left;
        if app.hover == Target::FontLink(link) {
            c.rect(left, top, link.width, height, 4, ui.hover);
        }
        let label = names.fit_prefix(link.label, |s| {
            c.text_width(Font::Small, s) <= link.width - 12
        });
        let ink = if on { ui.muted } else { ui.accent };
        c.text(left + 6, text_y, Font::Small, ink, label);
        if !on {
            let width = c.text_width(Font::Small, label);
            c.rect(left + 6, text_y + app.font.size + 2, width, 1, 0, ink);
        }
    }
    let background = if app.hover == Target::PreferBundled {
        let width = PREFER_BUNDLED_X.end - PREFER_BUNDLED_X.start;
        c.rect(x + PREFER_BUNDLED_X.start, top, width, height, 4, ui.hover);
        ui.hover
    } else {
        ui.panel
    };
    let right = 430;
    let label = names.fit_prefix(tr!("同梱版を優先", "Prefer bundled"), |s| {
        c.text_width(Font::Small, s) <= right - PREFER_BUNDLED_X.start - 6
    });
    let left = x + right - c.text_width(Font::Small, label);
    c.text(left, text_y, Font::Small, ui.fg, label);
    c.setting_switch(
        x + right + 8,
        top + (height - SWITCH_HEIGHT) / 2,
        on,
        ui.switch_colors(on, background),
    );
}

fn settings_hint(app: &App) -> &str {
    if let Some(message) = &app.message {
        return message;
    }
    if let Target::Preference(i) = app.hover {
        match SETTINGS[i].0 {
            Setting::AutoTabWidth => {
                return tr!(
                    "タブ列の空き幅を各タブに均等に分けます。",
                    "Share the available space equally across tabs."
                );
            }
            Setting::CursorBlink => {
                return tr!(
                    "しばらく操作しないと、点灯したまま止まります。",
                    "Stays lit after a while without activity."
                );
            }
            _ => {}
        }
    }
    if app.hover == Target::WorkspaceName(crate::preferences::WorkspaceName::Repository) {
        return tr!(
            "先頭タブが Git 管理外ならフォルダ名を使います。",
            "Outside Git, use the first tab’s folder name."
        );
    }
    #[cfg(target_os = "macos")]
    match app.hover {
        Target::FontLink(_) => {
            return tr!(
                "配布ページをブラウザで開く",
                "Open the download page in your browser"
            );
        }
        Target::PreferBundled => {
            return tr!(
                "オフのときは、インストールした版を先に使います",
                "When off, installed fonts are used first."
            );
        }
        _ => {}
    }
    #[cfg(windows)]
    if app.settings_focus.is_some() {
        return tr!(
            "Tab で移動　Enter で決定　Esc で閉じる",
            "Tab to move   Enter to select   Esc to close"
        );
    }
    tr!(
        "変更は自動で保存されます。Esc で閉じる",
        "Saved automatically   Esc Close"
    )
}

pub(crate) fn status_bar(app: &App, c: &mut impl Canvas) {
    let ui = app.colors();
    let tab = app.tab();
    let left = app.left();
    let y = app.height - BOTTOM;
    let text_top = y + (BOTTOM - app.font.size - 4) / 2;
    let mut x = left + PAD;
    let mut right = app.width - PAD;
    let repo = app.changes.value.as_ref();
    c.rect(left, y, app.width - left, BOTTOM, 0, ui.bar);
    c.rect(left, y, app.width - left, 1, 0, ui.separator());

    app.notices.button.set(None);
    if let Some(link) = app.hovered_link() {
        app.grid_button.set(None);
        let label = fit_label(c, link.destination.preview(), right - x);
        c.text(x, text_top, Font::Status, ui.accent, &label);
        return;
    }

    let mut buttons = app.status_actions().peekable();
    let actions = buttons.peek().is_some();
    for (start, text, target) in buttons {
        let color = if app.hover == target {
            ui.fg
        } else {
            ui.accent
        };
        c.text(start + 9, text_top, Font::Status, color, text);
        right = start - 6;
    }
    app.grid_button.set(None);
    let (cols, rows) = app.size();
    let size = format!("{cols} × {rows}");
    let width = c.text_width(Font::Status, &size);
    let notice = app.notices.latest();
    // 終わったシェルの表示は、リポジトリ名や画面の大きさより先に場所を取る。
    let exit = app
        .exit_beside_actions()
        .filter(|_| actions && notice.is_none());
    let exit_room = exit
        .as_ref()
        .map_or(0, |label| exit_width(c.text_width(Font::Status, label)));
    let reserve = if notice.is_some() {
        268
    } else if repo.is_some() {
        180
    } else {
        24
    };
    if right - x >= reserve + exit_room + width {
        right -= width;
        app.grid_button.set(Some((right - 7, right + width + 6)));
        let active = app.hover == Target::GridSize || app.grid_picker.is_some();
        if active {
            c.rect(right - 7, y + 3, width + 13, BOTTOM - 6, 5, ui.hover);
        }
        c.text(
            right,
            text_top,
            Font::Status,
            if active { ui.accent } else { ui.muted },
            &size,
        );
        right -= 24;
        if !actions && notice.is_none() {
            let width = c.text_width(Font::Status, "UTF-8");
            if right - x >= width + if repo.is_some() { 282 } else { 96 } {
                right -= width;
                c.text(right, text_top, Font::Status, ui.muted, "UTF-8");
                right -= 24;
            }
        }
    }
    if let Some(n) = notice
        && let Some(w) = app.spaces.iter().find(|w| w.id == n.source.0)
        && let Some(t) = w.tabs.iter().find(|t| t.id == n.source.1)
    {
        let label = tr_format!(
            "通知  {} / {}  {}",
            "Notification  {} / {}  {}",
            truncate_cells(&w.display_name(app), 20),
            truncate_cells(&t.display_name(), 20),
            n.text,
        );
        let label = fit_label(c, &label, right - x);
        let width = c.text_width(Font::Status, &label);
        app.notices.button.set(Some((n.source, x, x + width)));
        if app.hover == Target::Notification {
            c.rect(x - 5, y + 3, width + 10, BOTTOM - 6, 5, ui.hover);
        }
        c.text(x, text_top, Font::Status, ui.warning, &label);
        return;
    }
    if let Some(repo) = repo
        && right - x >= 62 + exit_room
    {
        let end = right - if actions { exit_room } else { 102 };
        // Two 16px icons, 6px before each name, 18px between groups.
        let available = (end - x - 62).max(0);
        let branch_width = c.text_width(Font::Status, &repo.branch);
        let name_limit = available - branch_width.min(available / 2);
        let name = fit_label(c, &repo.name, name_limit);
        let name_width = c.text_width(Font::Status, &name);
        let branch = fit_label(c, &repo.branch, available - name_width);
        c.ui_icon(x, y + 8, UiIcon::Repo, ui.light);
        c.text(x + 22, text_top, Font::Status, ui.fg, &name);
        x += 22 + name_width;
        // Only use space left over after both Git labels fit in full.
        if let Some(host) = &repo.host
            && name == repo.name
            && branch == repo.branch
        {
            let host_width = c.text_width(Font::Status, host);
            if name_width + 8 + host_width + branch_width <= available {
                c.text(x + 8, text_top, Font::Status, ui.remote_host(host), host);
                x += 8 + host_width;
            }
        }
        x += 18;
        c.ui_icon(x, y + 8, UiIcon::Branch, ui.light);
        c.text(x + 22, text_top, Font::Status, ui.accent, &branch);
        x += 22 + c.text_width(Font::Status, &branch) + 24;
    }
    // 点の色はシェルの有無を示す。操作が並ぶ間は、シェルが終わったときだけ出す。
    let state = if actions {
        exit.filter(|_| right - x >= exit_room - 24)
    } else {
        Some(tab.exit_label().unwrap_or(tab.title.as_str().into()))
    };
    if let Some(state) = state {
        let label = fit_label(c, &state, right - x - 15);
        c.rect(
            x,
            y + 13,
            7,
            7,
            4,
            if tab.shell.is_some() {
                ui.accent
            } else {
                ui.warning
            },
        );
        c.text(x + 15, text_top, Font::Status, ui.muted, &label);
        if actions {
            x += 15 + c.text_width(Font::Status, &label) + 24;
        }
    }
    if actions {
        let label = if app.mouse_status().is_some() {
            Some(if tab.mouse_paused {
                tr!("右のボタンで再開", "Resume at right")
            } else {
                tr!("Shift を押しながらドラッグで選択", "Shift-drag to select")
            })
        } else if tab.selected.is_some() && !app.filtering() && app.block().is_some() {
            // 既定の対象である直近のコマンドは示さない。選んだコマンドは画面の外に出ることもある。
            Some(tr!("選択したコマンド", "Selected command"))
        } else {
            None
        };
        if let Some(label) = label
            && right - x >= c.text_width(Font::Status, label)
        {
            c.text(x, text_top, Font::Status, ui.muted, label);
        }
    }
}

pub(crate) fn titlebar(app: &App, c: &mut impl Canvas) {
    let ui = app.colors();
    let w = app.width;
    c.rect(0, 0, w, BAR, 0, ui.bar);
    c.rect(0, BAR - 1, w, 1, 0, ui.separator());
    let x = TOGGLE_X;
    if app.hover == Target::About {
        c.rect(ABOUT_X, ABOUT_Y, ABOUT_SIZE, ABOUT_SIZE, 6, ui.line);
    }
    c.ui_icon(
        ABOUT_X + (ABOUT_SIZE - UiIcon::App.size()) / 2,
        (BAR - UiIcon::App.size()) / 2,
        UiIcon::App,
        ui.light,
    );
    if app.hover == Target::Toggle {
        c.rect(x, 5, 36, 30, 6, ui.line);
    }
    c.rect(x + 8, 12, 20, 16, 3, ui.muted);
    c.rect(x + 9, 13, 18, 14, 2, ui.side);
    c.rect(x + 14, 13, 1, 14, 0, ui.muted);
    if app.sidebar {
        c.rect(x + 10, 14, 3, 12, 1, ui.accent);
    }
    let right = w - CONTROLS;
    if app.hover == Target::Settings || app.settings {
        c.rect(x + 40, 5, 78, 30, 6, ui.line);
    }
    let settings = tr!("設定", "Settings");
    if c.text_width(Font::Body, settings) <= 42 {
        for (y, d) in [(14, 4), (20, 11), (26, 6)] {
            c.rect(x + 49, y, 16, 1, 0, ui.muted);
            c.rect(x + 49 + d, y - 2, 4, 5, 2, ui.fg);
        }
        c.title_text(x + 73, Font::Body, app.font.size, ui.fg, settings);
    } else {
        let offset = (78 - c.text_width(Font::Small, settings)) / 2;
        c.title_text(x + 40 + offset, Font::Small, app.font.size, ui.fg, settings);
    }
    #[cfg(windows)]
    for button in app.menu_buttons() {
        let x = button.x;
        if app.hover == Target::MainMenu(button.menu) {
            c.rect(x, 5, button.width, 30, 6, ui.line);
        }
        if let Some(menu) = button.menu {
            let label = menu.label();
            let offset = (button.width - c.text_width(Font::Small, label)) / 2;
            c.title_text(x + offset, Font::Small, app.font.size, ui.fg, label);
        } else {
            for y in [14, 19, 24] {
                c.rect(x + 8, y, 16, 2, 1, ui.fg);
            }
        }
    }
    let content = app.title_content_x();
    let mut title_right = right;
    let mut pinned_end = content;
    if let Some(name) = app.pinned_name() {
        let mut left = right;
        for (x, width, label, target) in app.pinned_actions() {
            left = left.min(x);
            pinned_end = pinned_end.max(x + width);
            let hover = app.hover == target;
            let ink = if hover { ui.fg } else { ui.accent };
            let (fill, ink) = ui.button(hover, if hover { ui.line } else { ui.hover }, ink);
            c.rect(x, 5, width, 30, 6, fill);
            if target == Target::PinnedMenu {
                for dy in [-5, 0, 5] {
                    c.rect(x + width / 2 - 2, BAR / 2 + dy - 2, 4, 4, 2, ink);
                }
            } else {
                let center = x + (width - c.text_width(Font::Status, label)) / 2;
                c.title_text(center, Font::Status, app.font.size, ink, label);
            }
        }
        title_right = left;
        let name = fit_label(c, name, left - content - 24);
        if !name.is_empty() {
            let start = left - c.text_width(Font::Status, &name) - 14;
            title_right = start - 9;
            c.rect(start - 9, 13, 2, 14, 1, ui.guide);
            c.title_text(start, Font::Status, app.font.size, ui.fg, &name);
        }
    }
    if let Some(stats) = app.changes.value.as_ref().and_then(|r| r.changes) {
        let a = format!("+{}", stats.added);
        let d = format!("−{}", stats.removed);
        let added_width = c.text_width(Font::Status, &a);
        let start = right - 32 - added_width - c.text_width(Font::Status, &d);
        if start - 8 > pinned_end {
            title_right = title_right.min(start - 8);
            c.rect(start - 8, 6, right - 4 - start, 27, 6, ui.hover);
            let y = (BAR - app.font.size - 4) / 2;
            c.text(start, y, Font::Status, ui.positive, &a);
            c.text(start + added_width + 10, y, Font::Status, ui.negative, &d);
        }
    }
    // 中央に寄せ、固定したコマンドと差分の表示を優先する。文字の上でもドラッグできる。
    let title = crate::window_title();
    let width = c.text_width(Font::Small, title);
    let last = title_right - 12 - width;
    if content <= last {
        let x = ((w - width) / 2).clamp(content, last);
        c.title_text(x, Font::Small, app.font.size, ui.muted, title);
    }
    if let Target::Split(axis) = app.hover
        && !app.searching()
        && app.split_buttons().any(|(a, _)| a == axis)
    {
        let command = axis.command();
        let label = command.label();
        let text = match (app.split_destination(axis), app.shortcuts.menu_key(command)) {
            (Err(reason), _) => format!("{label}  {reason}"),
            (Ok(_), Some(key)) => format!("{label}  {}", key.label()),
            (Ok(_), None) => label.to_owned(),
        };
        let width = c.text_width(Font::Small, &text) + 22;
        let x = right - width - 6;
        c.rect(x, 4, width, 32, 6, ui.hover);
        c.title_text(x + 11, Font::Small, app.font.size, ui.fg, &text);
    }
    #[cfg(windows)]
    for (i, target) in [Target::Minimize, Target::Maximize, Target::Quit]
        .iter()
        .enumerate()
    {
        let x = right + i as i32 * 46;
        let bg = if app.hover == *target {
            if i == 2 { 0xc42b38 } else { ui.line }
        } else {
            ui.bar
        };
        c.rect(x, 0, 46, BAR - 1, 0, bg);
        match i {
            0 => c.rect(x + 18, 20, 11, 1, 0, ui.fg),
            1 => {
                // A rounded GDI fill with a null pen loses its last pixel on two edges.
                let mut outline = |left, top, size| {
                    c.rect(left, top, size, size, 0, bg);
                    c.rect(left, top, size, 1, 0, ui.fg);
                    c.rect(left, top + size - 1, size, 1, 0, ui.fg);
                    c.rect(left, top, 1, size, 0, ui.fg);
                    c.rect(left + size - 1, top, 1, size, 0, ui.fg);
                };
                if app.maximized {
                    outline(x + 20, 14, 9);
                    outline(x + 17, 17, 9);
                } else {
                    outline(x + 18, 15, 11);
                }
            }
            _ => c.title_text(
                x + 18,
                Font::Strong,
                app.font.size + 2,
                if app.hover == Target::Quit {
                    0xffffff
                } else {
                    ui.fg
                },
                "×",
            ),
        }
    }
}

/// ブロックのカーソルに重ねる文字は、白と黒のうち見分けやすい方で描く。
fn cursor_ink(color: u32) -> u32 {
    if crate::theme::brightness(color) < 128 {
        0xffffff
    } else {
        0
    }
}

// 設定画面が端末を覆う大きさのウィンドウでも、選んでいる色の見え方を確かめられるようにする。
fn cursor_samples(app: &App, c: &mut impl Canvas, color: u32) {
    let (x, y) = app.settings_origin();
    let [left, top, width, height] = palette::SAMPLE;
    let (left, top, ui) = (x + left, y + top, app.colors());
    let (cw, lh) = (app.font.cell_width(), app.font.line_height());
    c.rect(left, top, width, height, 6, 0x718094);
    c.rect(left + 1, top + 1, width - 2, height - 2, 5, ui.base);
    let y = top + (height - lh) / 2;
    let shapes = [CursorShape::Bar, CursorShape::Underline, CursorShape::Block];
    for (i, shape) in shapes.into_iter().enumerate() {
        let start = left + (width * (2 * i as i32 + 1) / 3 - 3 * cw) / 2;
        terminal_line(app, c, start, y, (ui.fg, ui.base), "abc");
        let x = start + cw;
        match shape {
            CursorShape::Bar => c.rect(x, y + 1, app.bar_width, lh - 2, 0, color),
            CursorShape::Underline => c.rect(x, y + lh - 2, cw, 2, 0, color),
            CursorShape::Block => {
                c.rect(x, y, cw, lh, 0, color);
                terminal_text(app, c, x, y, Font::Mono, (cursor_ink(color), color), "b");
            }
        }
    }
}

fn shortcut_settings(app: &App, c: &mut impl Canvas, x: i32, y: i32) {
    use shortcuts::{Button, CLEAR, HEIGHT, NAV, RESET, TOP};
    let ui = app.colors();
    let keys = &app.shortcuts;
    let hovered = |b| app.hover == Target::Shortcut(b);
    for (row, (i, name, key)) in keys.rows().enumerate() {
        let y = y + TOP + row as i32 * HEIGHT;
        let selected = keys.selected() == i;
        let edit = hovered(Button::Edit(i));
        if selected || edit {
            c.rect(
                x + 21,
                y,
                460,
                HEIGHT - 2,
                5,
                if selected { ui.active } else { ui.hover },
            );
        }
        let key_x = x + CLEAR - 10 - c.text_width(Font::Small, &key);
        let name = fit_label(c, &name, key_x - x - 38);
        let row = if selected { ui.highlighted_row() } else { None };
        let row = row.as_ref().unwrap_or(ui);
        c.text(x + 28, y + 5, Font::Status, row.fg, &name);
        c.text(key_x, y + 5, Font::Small, row.accent, &key);
        for (left, button, label) in [
            (CLEAR, Button::Clear(i), tr!("解除", "Clear")),
            (RESET, Button::Reset(i), tr!("戻す", "Reset")),
        ] {
            let ink = if hovered(button) {
                let (fill, ink) = ui.button(!selected, ui.hover, ui.accent);
                c.rect(x + left, y, 54, HEIGHT - 2, 4, fill);
                ink
            } else {
                row.fg
            };
            c.text(x + left + 4, y + 5, Font::Small, ink, label);
        }
    }
    let range = keys.range();
    c.text(
        x + 251 - c.text_width(Font::Small, &range) / 2,
        y + NAV + 4,
        Font::Small,
        ui.muted,
        &range,
    );
    for (left, button, label) in [
        (22, Button::Previous, tr!("‹ 前へ", "‹ Prev")),
        (402, Button::Next, tr!("次へ ›", "Next ›")),
    ] {
        if keys.hit(left, NAV).is_some() {
            let hover = hovered(button);
            let (fill, ink) = ui.button(hover, if hover { ui.hover } else { ui.side }, ui.fg);
            c.rect(x + left, y + NAV, 78, 29, 5, fill);
            c.text(
                x + left + (78 - c.text_width(Font::Small, label)) / 2,
                y + NAV + 4,
                Font::Small,
                ink,
                label,
            );
        }
    }
    let hint = app.message.as_deref().unwrap_or_else(|| {
        if keys.recording {
            tr!(
                "修飾キーと一緒に押して登録　Esc で取消",
                "Press a key with a modifier to save. Esc cancels."
            )
        } else {
            tr!(
                "クリックまたは Enter で変更　戻すで既定値に復元",
                "Click a shortcut or press Enter to edit. Reset restores the default."
            )
        }
    });
    let hint = fit_label(c, hint, 456);
    c.text(x + 22, y + 340, Font::Status, ui.muted, &hint);
}

fn overlays(app: &App, c: &mut impl Canvas) {
    let mut names = NameBuffer::default();
    let ui = app.colors();
    if let Some(edit) = &app.rename {
        if let Some(picker) = &edit.picker {
            let hover = match app.hover {
                Target::Emoji(item) => Some(item),
                _ => None,
            };
            picker.draw(c, ui, app.width, app.height, hover, &app.marked);
        } else {
            edit.draw(c, ui, app.width, app.height, &app.marked);
        }
        return;
    }
    if let Some(menu) = &app.menu {
        menu.draw(app, c);
    }
    if app.settings {
        let (x, y) = app.settings_origin();
        if let Some(editor) = &app.editor {
            let hover = match app.hover {
                Target::Palette(control) => Some(control),
                _ => None,
            };
            palette::draw(c, ui, x, y, editor, hover, app.message.as_deref());
            if let Some(color) = editor.cursor_color() {
                cursor_samples(app, c, color);
            }
            return;
        }
        let h = app.settings_height();
        c.rect(x - 1, y - 1, 504, h + 2, 13, ui.border);
        let panel = ui.panel;
        c.rect(x, y, 502, h, 12, panel);
        c.text(x + 22, y + 16, Font::Strong, ui.fg, tr!("設定", "Settings"));
        let version = crate::version_label();
        let version_x = x + 438 - c.text_width(Font::Body, &version);
        c.text(version_x, y + 16, Font::Body, ui.muted, &version);
        c.text(x + 464, y + 14, Font::Strong, ui.muted, "×");
        c.rect(x + 21, y + 49, 460, 40, 7, ui.side);
        for (index, (page, label)) in PAGES.iter().enumerate() {
            let label = label.get();
            let px = x + 21 + PAGE_WIDTH * index as i32;
            let width = if index + 1 == PAGES.len() {
                x + 481 - px
            } else {
                PAGE_WIDTH
            };
            let selected = app.page == *page;
            if selected || app.hover == Target::Page(*page) {
                c.rect(
                    px + 3,
                    y + 52,
                    width - 6,
                    34,
                    5,
                    if selected { ui.active } else { ui.hover },
                );
            }
            let mut font = Font::Body;
            if c.text_width(font, label) > width - 9 {
                font = Font::Small;
            }
            c.text(
                px + (width - c.text_width(font, label)) / 2,
                y + 58,
                font,
                if selected {
                    ui.on_highlight(ui.accent)
                } else {
                    ui.muted
                },
                label,
            );
        }
        let text_y = (36 - app.font.size - 4) / 2;
        if app.page == Page::Keys {
            return shortcut_settings(app, c, x, y);
        }
        if app.page == Page::Mcp {
            c.text(
                x + 22,
                y + 108,
                Font::Strong,
                ui.fg,
                tr!("MCP サーバーの設定", "MCP server setup"),
            );
            for (button, dy, label) in MCP_CONFIG {
                let hover = app.hover == Target::McpButton(button);
                c.text(x + 22, y + dy + text_y, Font::Body, ui.fg, label);
                let (fill, ink) =
                    ui.button(hover, if hover { ui.hover } else { ui.side }, ui.accent);
                c.rect(x + 340, y + dy, 140, 36, 6, fill);
                let copy = tr!("設定をコピー", "Copy settings");
                c.text(
                    x + 410 - c.text_width(Font::Body, copy) / 2,
                    y + dy + text_y,
                    Font::Body,
                    ink,
                    copy,
                );
            }
            c.text(
                x + 22,
                y + 255,
                Font::Small,
                ui.fg,
                tr!(
                    "タブを右クリックし「MCP接続…」を選びます。",
                    "Right-click a tab and select “MCP connection…”."
                ),
            );
            c.text(
                x + 22,
                y + 280,
                Font::Small,
                ui.muted,
                tr!(
                    "AI による読み取りと端末への入力は接続ごとに許可します。",
                    "Allow AI to read or type per connection."
                ),
            );
        }
        if app.page == Page::Fonts && app.font.menu.is_none() {
            for (target, dy, width) in FONT_FIELDS {
                let top = y + dy;
                c.text(x + 22, top + text_y, Font::Body, ui.fg, target.label());
                let hover = app.hover == Target::Fonts(target);
                let (fill, ink) = ui.button(hover, if hover { ui.active } else { ui.line }, ui.fg);
                c.rect(x + 100, top, width, 36, 6, fill);
                let name = app.font.name(target);
                let label = font_label(name, app.font.bundled(target, name));
                let label = names.fit_name(c, &label, width - 47);
                c.text(x + 111, top + text_y, Font::Body, ink, label);
                c.text(
                    x + 100 + width - 26,
                    top + text_y,
                    Font::Body,
                    if ui.highlight_text().is_some() {
                        ink
                    } else {
                        ui.muted
                    },
                    "▾",
                );
            }
            let top = y + TERMINAL_FONT_Y;
            c.rect(x + 22, top - 8, 454, 1, 0, ui.border);
            c.text(
                x + 22,
                top + text_y,
                Font::Body,
                ui.fg,
                tr!("端末のフォント", "Terminal font"),
            );
            let hover = app.hover == Target::ResetTerminalFonts;
            let (fill, ink) = ui.button(hover, if hover { ui.active } else { ui.line }, ui.accent);
            c.rect(x + 222, top, 128, 36, 6, fill);
            let reset = tr!("既定に戻す", "Reset");
            let offset = (128 - c.text_width(Font::Body, reset)) / 2;
            c.text(x + 222 + offset, top + text_y, Font::Body, ink, reset);
            for (dy, size) in [
                (UI_FONT_Y, app.font.size),
                (TERMINAL_FONT_Y, app.font.terminal_size),
            ] {
                let top = y + dy;
                for (dx, t) in [(360, "−"), (440, "+")] {
                    let (fill, ink) = ui.button(false, ui.line, ui.fg);
                    c.rect(x + dx, top, 36, 36, 6, fill);
                    let offset = (36 - c.text_width(Font::Strong, t)) / 2;
                    c.text(x + dx + offset, top + text_y - 1, Font::Strong, ink, t);
                }
                let text = size.to_string();
                let offset = (44 - c.text_width(Font::Body, &text)) / 2;
                c.text(x + 396 + offset, top + text_y, Font::Body, ui.accent, &text);
            }
            c.rect(x + 22, y + 279, 454, 38, 6, ui.base);
            let preview = tr!("日本語 ABC 0123  1時間38分後", "日本語 ABC 0123  in 1h 38m");
            let top = y + 279 + (38 - app.font.line_height()) / 2;
            terminal_line(app, c, x + 34, top, (ui.fg, ui.base), preview);
            #[cfg(target_os = "macos")]
            font_source(app, c, &mut names, x, y);
        }
        if app.page == Page::Appearance {
            c.text(
                x + 22,
                y + THEME_Y + text_y,
                Font::Body,
                ui.fg,
                tr!("テーマ", "Theme"),
            );
            for (i, theme) in THEMES.iter().enumerate() {
                let left = x + 100 + THEME_STEP * i as i32;
                let top = y + THEME_Y;
                let selected = theme.id == app.appearance.selected.id;
                let frame = if selected {
                    ui.accent
                } else if app.hover == Target::Theme(i) {
                    ui.muted
                } else {
                    ui.border
                };
                let (fill, ink) = ui.button(selected, theme.side, theme.fg);
                c.theme_button(left, top, THEME_BUTTON, frame, fill);
                let offset = (THEME_BUTTON - c.text_width(Font::Body, theme.label.get())) / 2;
                c.text(left + offset, top + 5, Font::Body, ink, theme.label.get());
                c.rect(left + 14, top + 29, THEME_BUTTON - 28, 2, 0, theme.accent);
            }
            let custom = app.appearance.selected.id == "custom";
            let frame = if custom {
                ui.accent
            } else if app.hover == Target::CustomTheme {
                ui.muted
            } else {
                ui.border
            };
            let (fill, ink) = ui.button(custom, ui.side, ui.fg);
            c.theme_button(x + 396, y + THEME_Y, 84, frame, fill);
            let offset = (84 - c.text_width(Font::Body, tr!("カスタム", "Custom"))) / 2;
            c.text(
                x + 396 + offset,
                y + THEME_Y + 8,
                Font::Body,
                ink,
                tr!("カスタム", "Custom"),
            );
            let top = y + CURSOR_Y;
            c.text(
                x + 22,
                top + text_y,
                Font::Body,
                ui.fg,
                tr!("カーソルの色", "Cursor color"),
            );
            for (target, left, width) in CURSOR_BUTTONS {
                let (color, selected, label) = if target == Target::AccentCursor {
                    (
                        Some(ui.accent),
                        app.appearance.cursor.is_none(),
                        tr!("アクセント色に合わせる", "Match accent color"),
                    )
                } else {
                    (
                        app.appearance.cursor,
                        app.appearance.cursor.is_some(),
                        tr!("カスタム", "Custom"),
                    )
                };
                let frame = if selected {
                    ui.accent
                } else if app.hover == target {
                    ui.muted
                } else {
                    ui.border
                };
                // 端末の背景色に置き、選んだ色の見え方をそのまま示す。
                let left = x + left;
                let (fill, ink) = ui.button(selected, ui.base, ui.fg);
                c.theme_button(left, top, width, frame, fill);
                let offset = (width - c.text_width(Font::Body, label)) / 2;
                let text_top = top + if color.is_some() { 5 } else { 8 };
                c.text(left + offset, text_top, Font::Body, ink, label);
                if let Some(color) = color {
                    c.rect(left + 14, top + 29, width - 28, 2, 0, color);
                }
            }
        }
        if matches!(app.page, Page::General | Page::Appearance) {
            use crate::language::{BUTTONS, HEIGHT, TOP};
            let (top, heading, selected, buttons) = if app.page == Page::General {
                (
                    y + TOP,
                    tr!("表示言語", "Display language"),
                    Target::Language(app.language),
                    BUTTONS.map(|(x, w, mode, label)| (x, w, Target::Language(mode), label)),
                )
            } else {
                (
                    y + WORKSPACE_NAME_Y,
                    tr!("ワークスペース名", "Workspace name"),
                    Target::WorkspaceName(app.workspace_name),
                    WORKSPACE_NAME_BUTTONS
                        .map(|(x, w, mode, label)| (x, w, Target::WorkspaceName(mode), label)),
                )
            };
            c.text(x + 22, top + text_y - 2, Font::Body, ui.fg, heading);
            for (left, width, target, label) in buttons {
                let selected = selected == target;
                let hover = app.hover == target;
                let fill = if selected {
                    ui.active
                } else if hover {
                    ui.hover
                } else {
                    ui.line
                };
                let (fill, ink) =
                    ui.button(selected, fill, if selected { ui.accent } else { ui.fg });
                c.rect(x + left, top, width, HEIGHT, 6, fill);
                let text = label.get();
                let offset = (width - c.text_width(Font::Body, text)) / 2;
                c.text(x + left + offset, top + text_y - 2, Font::Body, ink, text);
            }
        }
        let row = app.preference_height();
        for (index, (i, label)) in app.page_settings().enumerate() {
            let y = y + app.options_y() + row * index as i32;
            let hovered = app.hover == Target::Preference(i);
            let background = if hovered { ui.hover } else { panel };
            if hovered {
                c.rect(x + 10, y, 482, row, 6, background);
            }

            let on = app.options[i];
            let hint = match SETTINGS[i].0 {
                Setting::SingleWindow => Some(tr!(
                    "次の起動時は、既存のウィンドウに追加します。",
                    "Open new sessions in the existing window."
                )),
                Setting::MatchFolder => Some(tr!(
                    "シングルウィンドウモードでのみ有効です。",
                    "Requires single window mode."
                )),
                Setting::Restore => Some(tr!(
                    "名前とフォルダを復元し、コマンドは実行しません。",
                    "Restore names and folders. No commands run."
                )),
                Setting::Confirm if cfg!(windows) => Some(tr!(
                    "複数のタブを閉じる前と、シャットダウンの前にも確認します。",
                    "Also ask for multiple tabs and at shutdown."
                )),
                Setting::Confirm => Some(tr!(
                    "複数のタブを閉じる前と、システム終了の前にも確認します。",
                    "Also ask for multiple tabs and at shutdown."
                )),
                Setting::ClipboardWrite => Some(tr!(
                    "SSH 接続先も OSC 52 で書き込めます。読み出しは拒否します。",
                    "OSC 52 allows SSH writes. Reads are blocked."
                )),
                #[cfg(windows)]
                Setting::FolderMenu if app.registering_folder_menu() => Some(tr!(
                    "Windows 11 の右クリックメニューに登録しています…",
                    "Registering the Windows 11 context menu…"
                )),
                #[cfg(windows)]
                Setting::FolderMenu => Some(tr!(
                    "フォルダ本体と空白部分の右クリックに表示します。",
                    "Right-click a folder or its background."
                )),
                #[cfg(all(windows, feature = "store"))]
                Setting::StoreDesktop => Some(tr!(
                    "「Hayatty」という名前で作成します。",
                    "The shortcut is named “Hayatty”."
                )),
                #[cfg(all(windows, feature = "store"))]
                Setting::StoreMenu => Some(tr!(
                    "フォルダ本体や空白部分から Store 版を開きます。",
                    "Open Store app from folders or backgrounds."
                )),
                #[cfg(windows)]
                Setting::Batch => Some(tr!(
                    "ダブルクリックで実行し、終了後も出力を残します。",
                    "Double-click to run and keep the output."
                )),
                #[cfg(windows)]
                Setting::BundledConpty => Some(tr!(
                    "大量の出力をより速く処理できます。次のシェルから有効です。",
                    "Faster heavy output. Applies to new shells."
                )),
                Setting::Case => Some(tr!(
                    "コマンド出力のフィルタに適用します。",
                    "Applies to command output filters."
                )),
                Setting::CopyOnSelect => Some(tr!(
                    "端末でドラッグしてマウスを離すとコピーします。",
                    "Copy when you release the mouse button."
                )),
                #[cfg(windows)]
                Setting::PasteCtrlV => Some(tr!(
                    "オフにすると、端末内のアプリにキーを渡します。",
                    "Turn off to send the key to terminal apps."
                )),
                Setting::CopyPrompt => Some(tr!(
                    "シェルに合わせて > や $ を付けます。",
                    "Include > or $ to match your shell."
                )),
                Setting::Mouse => Some(tr!(
                    "アプリが要求したときだけ送ります。Shift で選択できます。",
                    "On request only. Hold Shift to select."
                )),
                Setting::MouseMotion => Some(tr!(
                    "ポインターの行と列は SSH 接続先にも届きます。",
                    "SSH hosts also receive the row and column."
                )),
                _ => None,
            };
            c.text(
                x + 22,
                y + if hint.is_some() {
                    1
                } else {
                    (row - app.font.size - 6) / 2
                },
                Font::Body,
                ui.fg,
                label,
            );
            if let Some(hint) = hint {
                // 詰めて並べるページでは、説明を次の行の見出しから離す。
                let offset = if row <= 40 { 21 } else { 24 };
                c.text(x + 22, y + offset, Font::Small, ui.muted, hint);
            }
            c.setting_switch(
                x + 440,
                y + (row - SWITCH_HEIGHT) / 2,
                on,
                ui.switch_colors(on, background),
            );
        }
        c.text(
            x + 22,
            y + h - 28,
            Font::Small,
            ui.muted,
            if app.font.menu.is_some() {
                tr!(
                    "↑ ↓ で選択　Enter で決定　Esc で戻る",
                    "↑ ↓ Select   Enter Confirm   Esc Back"
                )
            } else if app.page == Page::Mcp {
                app.message
                    .as_deref()
                    .unwrap_or(tr!("Esc で閉じる", "Esc Close"))
            } else {
                settings_hint(app)
            },
        );
        if let Some(menu) = &app.font.menu {
            let first = menu.first;
            let top = y + FONT_MENU_Y;
            let height = FONT_MENU_ROW * FONT_ROWS as i32;
            let field = y + UI_FONT_Y;
            c.text(
                x + 22,
                field + text_y,
                Font::Body,
                ui.fg,
                menu.target.label(),
            );
            c.rect(x + 100, field, 340, 34, 6, ui.base);
            let input = format!("{}{}", menu.query, app.marked);
            let mut shown = input.as_str();
            while !shown.is_empty() && c.text_width(Font::Body, shown) > 314 {
                shown = &shown[shown.ceil_char_boundary(1)..];
            }
            let caret = x + 110 + c.text_width(Font::Body, shown);
            if shown.is_empty() {
                c.text(
                    x + 115,
                    field + text_y - 1,
                    Font::Body,
                    ui.muted,
                    tr!("書体名で検索", "Search fonts"),
                );
            } else {
                c.text(x + 110, field + text_y - 1, Font::Body, ui.fg, shown);
            }
            c.field_caret(caret, field + 7);
            c.rect(caret, field + 7, 1, 20, 0, ui.accent);
            c.text(x + 455, field + text_y - 1, Font::Body, ui.muted, "×");
            if menu.results.is_empty() {
                c.text(
                    x + 31,
                    top + 10,
                    Font::Body,
                    ui.muted,
                    tr!("該当する書体がありません", "No matching fonts"),
                );
            }
            let selected_row = ui.highlighted_row();
            for (j, &index) in menu.results.iter().enumerate().skip(first).take(FONT_ROWS) {
                let ui = selected_row
                    .as_ref()
                    .filter(|_| j == menu.active)
                    .unwrap_or(ui);
                let family = &menu.list[index];
                let label = font_label(family, app.font.bundled(menu.target, family));
                let row = top + FONT_MENU_ROW * (j - first) as i32;
                if j == menu.active || app.hover == Target::Family(index) {
                    c.rect(
                        x + 22,
                        row,
                        447,
                        FONT_MENU_ROW,
                        4,
                        if j == menu.active {
                            ui.active
                        } else {
                            ui.hover
                        },
                    );
                }
                if index == 0 {
                    c.text(
                        x + 404,
                        row + 4,
                        Font::Small,
                        ui.muted,
                        tr!("既定", "Default"),
                    );
                }
                let label = names.fit_name(c, &label, if index == 0 { 360 } else { 430 });
                c.text(
                    x + 31,
                    row + (FONT_MENU_ROW - app.font.size - 4) / 2,
                    Font::Body,
                    if family == app.font.name(menu.target) {
                        ui.accent
                    } else {
                        ui.fg
                    },
                    label,
                );
            }
            if menu.results.len() > FONT_ROWS {
                let thumb = (height * FONT_ROWS as i32 / menu.results.len() as i32).max(8);
                let offset =
                    first as i32 * (height - thumb) / (menu.results.len() - FONT_ROWS) as i32;
                c.rect(x + 473, top + offset, 3, thumb, 2, ui.muted);
            }
        }
    }
}

// Match terminal_line's advance for each grapheme. Once a grapheme is
// clipped, no earlier part of the input can be shown beside that suffix.
fn filter_tail(text: &str, mut available: usize) -> (&str, usize) {
    use unicode_segmentation::UnicodeSegmentation;
    if available == 0 {
        return ("", 0);
    }
    let mut start = text.len();
    for (i, cluster) in text.grapheme_indices(true).rev() {
        let cells = usize::from(hayatty_vt::width::char_width(
            cluster.chars().next().unwrap(),
        ));
        if cells > available {
            return (&text[start..], 0);
        }
        available -= cells;
        start = i;
    }
    (text, available)
}

fn filtered(app: &App, c: &mut impl Canvas, f: &crate::blocks::Filter) {
    let ui = app.colors();
    let left = app.left();
    let x = left + PAD;
    let w = app.width;
    let cols = app.size().0;
    terminal_line(
        app,
        c,
        x,
        TOP,
        (ui.accent, ui.base),
        &truncate_cells(
            &format!("> {}", f.command.replace(['\n', '\t'], " ")),
            cols - 4,
        ),
    );
    c.text(w - 34, TOP, Font::Strong, ui.fg, "×");
    c.rect(x, TOP + 28, w - x - 128, 32, 6, ui.hover);
    let limit = ((w - x - 148) / app.font.cell_width()).max(0) as usize;
    let (marked, available) = filter_tail(&app.marked, limit);
    let query = f.query();
    let text = if query.len() <= available {
        query
    } else {
        filter_tail(query, available).0
    };
    if text.is_empty() && app.marked.is_empty() {
        c.text(
            x + 14,
            TOP + 33,
            Font::Body,
            ui.muted,
            tr!("出力をフィルタ", "Filter output"),
        );
    }
    let text_y = TOP + 28 + (32 - app.font.line_height()) / 2;
    let cx = terminal_line(app, c, x + 9, text_y, (ui.fg, ui.hover), text);
    // An inactive filter keeps its caret at the end of the committed query.
    let marked_x = if app.focused { cx } else { cx + 2 };
    let end = terminal_line(app, c, marked_x, text_y, (ui.accent, ui.hover), marked);
    let caret = if app.focused { end } else { cx };
    c.field_caret(caret, TOP + 34);
    c.rect(caret, TOP + 34, 2, 20, 1, ui.accent);
    for (dx, label, on) in [
        (118, "Aa", f.case_sensitive()),
        (70, tr!("除外", "Omit"), f.excluding()),
    ] {
        let (fill, ink) = ui.button(
            on,
            if on { ui.active } else { ui.side },
            if on { ui.accent } else { ui.muted },
        );
        c.rect(w - dx, TOP + 28, 42, 32, 6, fill);
        c.text(w - dx + 6, TOP + 33, Font::Body, ink, label);
    }
    c.text(
        x,
        TOP + 69,
        Font::Small,
        ui.muted,
        &tr_format!(
            "{} / {}{} 行    Esc で戻る",
            "{} / {}{} lines    Esc Back",
            f.matched(),
            f.total(),
            if f.scanning() { "…" } else { "" }
        ),
    );
    for (i, line) in f.visible_rows(app.filter_rows()).enumerate() {
        terminal_line(
            app,
            c,
            x,
            TOP + 91 + i as i32 * app.font.line_height(),
            (ui.fg, ui.base),
            line,
        );
    }
}

// 部分描画と全面描画の両方で同じ欠けが生じても、行の中央の色と比べれば分かる。
#[cfg(all(test, any(target_os = "macos", windows)))]
pub(crate) fn assert_solid_command_lines(app: &App, pixels: &[impl PartialEq], scale: f32) {
    let px = |n: i32| (n as f32 * scale).round() as usize;
    let width = px(app.width);
    let line = px(app.left() + 6)..px(app.left() + 8);
    let height = app.font.line_height();
    let grid = crate::app::RowGrid::new(height, scale);
    let y = |n: i32| grid.device(n) as usize;
    for (row, block) in app.visible_blocks().enumerate() {
        if block.is_none() {
            continue;
        }
        let top = TOP + row as i32 * height;
        let center = y(top + height / 2) * width + line.start;
        let ink = &pixels[center];
        assert!(
            ink != &pixels[center - 1],
            "missing line at row {row}, scale {scale}"
        );
        for y in y(top)..y(top + height) {
            let span = &pixels[y * width + line.start..y * width + line.end];
            assert!(
                span.iter().all(|pixel| pixel == ink),
                "row {row}, y {y}, scale {scale}"
            );
        }
    }
}

#[cfg(test)]
pub(crate) fn braille_fixture(separate: bool, history: bool) -> App {
    let mut a = crate::app::tests::app();
    a.resize(960, 240);
    let t = &mut a.tab_mut().term;
    t.resize(70, 5);
    for bits in 0..256 {
        if bits > 0 && bits % 64 == 0 {
            t.feed(b"\r\n");
        }
        match bits {
            32 => t.feed(b"\x1b[31m"),
            64 => t.feed(b"\x1b[44m"),
            128 => t.feed(b"\x1b[7m"),
            192 => t.feed(b"\x1b[0;2;9m"),
            _ => {}
        }
        // 下線色だけを交互に変え、下線のない点字を従来の単独描画に通す。
        if separate {
            t.feed(if bits % 2 == 0 {
                b"\x1b[58;5;1m"
            } else {
                b"\x1b[58;5;2m"
            });
        }
        let ch = char::from_u32(0x2800 + bits).unwrap();
        t.feed(ch.encode_utf8(&mut [0; 4]).as_bytes());
    }
    t.feed("\r\n\x1b[0;3mF⣿⣷⠁\u{301}⠂⠄".as_bytes());
    if history {
        t.feed(&b"\r\n".repeat(5));
        a.scroll(false, 5);
        assert_eq!(a.tab().history.rows.len(), 5);
    }
    a.selection = Some(crate::app::Selection::Drag((2, 7), (2, 49)));
    a
}

// 下線のない罫線に異なる下線色を付けると、見た目を変えずにセルごとに区切れる。
#[cfg(test)]
pub(crate) fn rule_fixture(separate: bool, history: bool) -> App {
    let mut a = crate::app::tests::app();
    a.resize(600, 240);
    let t = &mut a.tab_mut().term;
    t.resize(26, 5);
    for (row, text) in [
        "────────────────────",
        "╭──────────────────╮",
        "┌─────────┬────────┐",
        "───\x1b[31m─────\x1b[44m─────\x1b[0m───────",
        "────────────────────",
    ]
    .into_iter()
    .enumerate()
    {
        if row > 0 {
            t.feed(b"\r\n");
        }
        let mut alternate = false;
        for ch in text.chars() {
            if separate && ch == '─' {
                t.feed(if alternate {
                    b"\x1b[58;5;1m"
                } else {
                    b"\x1b[58;5;2m"
                });
                alternate = !alternate;
            }
            t.feed(ch.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
    if history {
        t.feed(&b"\r\n".repeat(5));
        a.scroll(false, 5);
        assert_eq!(a.tab().history.rows.len(), 5);
    }
    a.selection = Some(crate::app::Selection::Drag((4, 3), (4, 14)));
    a
}

#[cfg(test)]
pub(crate) use tests::line_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    pub(crate) fn line_fixture(a: &App, c: &mut impl Canvas, separate: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let cw = a.font.cell_width();
        let colors = (a.colors().fg, a.colors().base);
        c.rect(0, 0, a.width, a.height, 0, colors.1);
        for (row, line) in [
            // 両 OS の画素比較で、原文が分解形でも合成済みの字形と一致するか確かめる。
            if separate {
                "日本語の出力を絞り込む。１２３がパ"
            } else {
                "日本語の出力を絞り込む。１２３か\u{3099}ハ\u{309a}"
            },
            "id=0123 日本語 42件の処理を完了",
            "箱─┼─罫線 ⣷⣯ e\u{301} あ\u{3099} かな",
            "東京✅🧑‍💻入力中 ｶﾀｶﾅ 𠮷",
            "全角".repeat(40).as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            let mut x = 5;
            let y = 3 + row as i32 * a.font.line_height();
            if !separate {
                terminal_line(a, c, x, y, colors, line);
                continue;
            }
            // 比較用に ASCII 以外を 1 書記素ずつ描く。
            let mut start = 0;
            for (i, cluster) in line.grapheme_indices(true) {
                if matches!(cluster.as_bytes(), [b' '..=b'~']) {
                    continue;
                }
                if start < i {
                    x = terminal_line(a, c, x, y, colors, &line[start..i]);
                }
                terminal_text(a, c, x, y, Font::Mono, colors, cluster);
                x += cw
                    * i32::from(hayatty_vt::width::char_width(
                        cluster.chars().next().unwrap(),
                    ));
                start = i + cluster.len();
            }
            terminal_line(a, c, x, y, colors, &line[start..]);
        }
    }

    #[test]
    fn names_fit_without_splitting_graphemes_or_overdrawing_a_narrow_tab() {
        use unicode_segmentation::UnicodeSegmentation;
        let mut names = NameBuffer::default();
        let text = "e\u{301}🇯🇵👨‍👩‍👧‍👦.日本語 abc ".repeat(5);
        let clusters = text.graphemes(true).collect::<Vec<_>>();
        for width in 0..=clusters.len() + 1 {
            let actual = names.fit_prefix(&text, |s| s.graphemes(true).count() <= width);
            if width >= clusters.len() {
                assert_eq!(actual.as_ptr(), text.as_ptr());
                assert_eq!(actual, text);
            } else if width == 0 {
                assert_eq!(actual, "");
            } else {
                assert_eq!(actual, format!("{}…", clusters[..width - 1].concat()));
            }
        }
        assert_eq!(names.fit_prefix("", |_| true), "");
        assert_eq!(names.fit_prefix("abc", |s| matches!(s, "a…" | "…")), "a…");
    }

    #[test]
    fn a_single_width_outlier_does_not_replace_the_last_grapheme() {
        use std::cell::Cell;

        let mut names = NameBuffer::default();
        for text in ["2", "test 2", "test e\u{301}", "longer than eight 👩‍💻"] {
            let measured = Cell::new(0);
            // 元の名前の初回計測だけが幅を超え、省略した候補はすべて収まる。
            let fits = |candidate: &str| {
                if candidate != text {
                    return true;
                }
                measured.set(measured.get() + 1);
                measured.get() > 1
            };
            assert_eq!(names.fit_prefix(text, fits), text);
            assert_eq!(measured.get(), 2);
            // 普段は1回で済む。
            assert_eq!(names.fit_prefix(text, fits), text);
            assert_eq!(measured.get(), 3);
        }
        // 末尾の字が「…」より広く、本当に収まらないときは省略する。
        assert_eq!(names.fit_prefix("test 界", |s| s != "test 界"), "test …");
    }

    #[test]
    fn a_long_name_limits_both_measurements_and_temporary_storage() {
        let mut names = NameBuffer::default();
        let calls = std::cell::Cell::new(0);
        let text = "a".repeat(100_000);
        let actual = names.fit_prefix(&text, |s| {
            calls.set(calls.get() + 1);
            s.len() <= 43
        });
        assert_eq!(actual, format!("{}…", "a".repeat(40)));
        assert!(calls.get() <= 12);
        assert!(names.ends.len() <= 65);
        let capacity = names.candidate.capacity();
        assert_eq!(names.fit_prefix("abc", |s| s != "abc" && s != "a…"), "…");
        assert_eq!(names.candidate.capacity(), capacity);
    }

    #[test]
    fn rectangle_highlights_both_halves_of_a_selected_wide_glyph() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term.feed("a漢x\r\nb34y".as_bytes());
        let x = a.left() + PAD;
        let w = a.font.cell_width();
        let h = a.font.line_height();
        let mods = crate::app::MouseModifiers {
            alt: true,
            ..Default::default()
        };
        a.local_click(x + 2 * w, TOP, 1, mods);
        a.drag(x + 3 * w, TOP + h);
        let mut grid = Grid::default();
        terminal_rows(&a, &mut grid, 0..2);
        let color = a.colors().selection;
        let rects: Vec<_> = grid.rects.into_iter().filter(|r| r.4 == color).collect();
        assert_eq!(
            rects,
            [
                (x + w, TOP, 2 * w, h, color),
                (x + 2 * w, TOP + h, w, h, color)
            ]
        );
        assert_eq!(a.copy(), "漢\n4");
    }

    type Measure = Box<dyn Fn(Font, &str) -> i32>;
    #[derive(Default)]
    struct Grid {
        tints: Vec<([i32; 4], u32, u8)>,
        measure: Option<Measure>,
        narrow: Vec<String>,
        braille: Vec<usize>,
        cw: i32,
        calls: usize,
        icons: Vec<(i32, i32, UiIcon)>,
        glyphs: Vec<(i32, i32, usize, u32, String)>,
        rects: Vec<(i32, i32, i32, i32, u32)>,
    }
    impl Canvas for Grid {
        fn tint(&mut self, area: [i32; 4], color: u32, alpha: u8) {
            self.tints.push((area, color, alpha));
        }
        fn narrow_run(&mut self, _: i32, _: i32, _: Font, _: u32, text: &str) -> bool {
            self.narrow.push(text.to_owned());
            false
        }
        fn braille_run(&mut self, _: [i32; 4], _: u32, text: &str) -> bool {
            self.braille.push(text.chars().count());
            false
        }

        fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, _: i32, color: u32) {
            self.rects.push((x, y, w, h, color));
        }
        fn ui_icon(&mut self, x: i32, y: i32, icon: UiIcon, _: bool) {
            self.icons.push((x, y, icon));
        }
        fn text_width(&self, font: Font, text: &str) -> i32 {
            if let Some(measure) = &self.measure {
                return measure(font, text);
            }
            text.chars()
                .map(|ch| if ch.is_ascii() { 9 } else { 18 })
                .sum()
        }
        fn text(&mut self, x: i32, y: i32, font: Font, ink: u32, s: &str) {
            self.calls += 1;
            self.glyphs.push((x, y, font as usize, ink, s.into()));
        }
        fn wide_run(&mut self, x: i32, y: i32, font: Font, ink: u32, text: &str) -> bool {
            if self.cw == 0 {
                return false;
            }
            assert!((2..=MAX_RUN).contains(&text.chars().count()));
            self.calls += 1;
            for (i, ch) in text.chars().enumerate() {
                self.glyphs
                    .push((x + 2 * i as i32 * self.cw, y, font as usize, ink, ch.into()));
            }
            true
        }
        fn ascii_run(&mut self, x: i32, y: i32, font: Font, ink: u32, bytes: &[u8]) -> bool {
            if self.cw == 0 {
                return false;
            }
            assert!((2..=MAX_RUN).contains(&bytes.len()));
            self.calls += 1;
            for (i, &b) in bytes.iter().enumerate() {
                assert!((b' '..=b'~').contains(&b));
                if b != b' ' {
                    self.glyphs.push((
                        x + i as i32 * self.cw,
                        y,
                        font as usize,
                        ink,
                        char::from(b).into(),
                    ));
                }
            }
            true
        }
    }

    #[cfg(windows)]
    #[test]
    fn contrast_mode_uses_the_system_text_on_selected_settings_and_terminal_cells() {
        let mut a = crate::app::tests::app();
        let (highlight, text) = (0x75efff, 0x101010);
        let ui = crate::theme::Theme::high_contrast(0x202020, 0xffffff, highlight, text);
        a.set_contrast_theme(Some(ui));
        a.open_settings();
        a.page = Page::General;
        let mut grid = Grid::default();
        overlays(&a, &mut grid);
        let page = PAGES
            .iter()
            .find(|(page, _)| *page == a.page)
            .unwrap()
            .1
            .get();
        assert!(grid.glyphs.iter().any(|g| g.4 == page && g.3 == text));
        assert!(grid.rects.iter().any(|r| r.4 == highlight));
        a.settings = false;
        a.tab_mut().term.feed(b"AB");
        a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 1)));
        let mut grid = Grid::default();
        terminal(&a, &mut grid);
        assert!(grid.glyphs.iter().any(|g| g.4 == "A" && g.3 == text));
        assert!(grid.glyphs.iter().any(|g| g.4 == "B" && g.3 == ui.fg));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn font_sources_fit_the_smallest_window_and_link_only_when_installed_fonts_win() {
        use crate::language::Choice;

        let links = [
            (
                "Fira Code",
                "https://github.com/tonsky/FiraCode/releases/latest",
            ),
            (
                "Symbols Nerd Font Mono",
                "https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/NerdFontsSymbolsOnly",
            ),
        ];
        let mut a = crate::app::tests::app();
        a.font = crate::preferences::Fonts::defaults();
        a.resize(580, 370);
        a.open_settings();
        a.page = Page::Fonts;
        let (x, y) = a.settings_origin();
        let row = y + (FONT_SOURCE_ROW.start + FONT_SOURCE_ROW.end) / 2;
        for (language, size, bundled) in [
            (Choice::Japanese, 12, false),
            (Choice::Japanese, 18, true),
            (Choice::Japanese, 18, false),
            (Choice::English, 12, true),
            (Choice::English, 18, true),
            (Choice::English, 18, false),
        ] {
            language.apply();
            a.font.size = size;
            a.font.prefer_bundled = bundled;
            let render = |a: &App| {
                let mut grid = Grid {
                    measure: Some(Box::new(move |font, text| {
                        crate::platform::test_text_width(size, font, text)
                    })),
                    ..Default::default()
                };
                overlays(a, &mut grid);
                grid
            };
            a.hover = Target::None;
            a.message = None;
            let grid = render(&a);
            let place = |label: &str| {
                let glyph = |g: &&(i32, i32, usize, u32, String)| {
                    g.2 == Font::Small as usize && g.4 == label
                };
                let g = grid.glyphs.iter().find(glyph).expect(label);
                (g.0, g.1, grid.text_width(Font::Small, label), g.3)
            };
            let preview = grid
                .rects
                .iter()
                .find(|r| r.4 == a.colors().base && r.2 == 454)
                .unwrap();
            let mut right = x + 22;
            for label in [
                links[0].0,
                links[1].0,
                tr!("同梱版を優先", "Prefer bundled"),
            ] {
                let (left, top, width, _) = place(label);
                assert!(left >= right && top > preview.1 + preview.3, "{label}");
                assert_eq!(a.hit(left, preview.1 + preview.3), Target::None);
                right = left + width + 6;
            }
            let switch = grid.rects.iter().find(|r| r.2 == SWITCH_WIDTH).unwrap();
            assert!(right <= switch.0 && switch.0 + switch.2 == preview.0 + preview.2);
            for dx in [PREFER_BUNDLED_X.start, 459, PREFER_BUNDLED_X.end - 1] {
                assert_eq!(a.hit(x + dx, row), Target::PreferBundled);
            }
            for (i, (label, url)) in links.into_iter().enumerate() {
                let (left, top, width, ink) = place(label);
                let underlined = grid
                    .rects
                    .iter()
                    .any(|r| (r.0, r.2, r.3) == (left, width, 1) && r.1 > top);
                assert_eq!(underlined, !bundled);
                if bundled {
                    assert_eq!(ink, a.colors().muted);
                    assert_eq!(a.hit(left + width / 2, row), Target::None);
                    continue;
                }
                assert_eq!(ink, a.colors().accent);
                a.message = None;
                assert_eq!(a.click(left + width / 2, row), Action::OpenFontPage(url));
                let installed = tr!(
                    "インストールしたら Hayatty を開き直してください",
                    "Reopen Hayatty after installing the font."
                );
                let hint = tr!(
                    "配布ページをブラウザで開く",
                    "Open the download page in your browser"
                );
                for (message, hover, text) in [
                    (a.message.take(), Target::None, installed),
                    (None, Target::FontLink(&FONT_LINKS[i]), hint),
                    (
                        None,
                        Target::PreferBundled,
                        tr!(
                            "オフのときは、インストールした版を先に使います",
                            "When off, installed fonts are used first."
                        ),
                    ),
                ] {
                    (a.message, a.hover) = (message, hover);
                    let hinted = render(&a);
                    let footer = hinted.glyphs.iter().find(|g| g.4 == text).expect(text);
                    assert!(top + size + 2 <= footer.1 && footer.1 + size + 2 <= y + 370);
                    assert!(footer.0 + hinted.text_width(Font::Small, text) <= x + 476);
                    assert_eq!(a.hit(left, footer.1), Target::None);
                }
                (a.message, a.hover) = (None, Target::None);
            }
        }
    }

    #[test]
    fn bundled_fonts_are_marked_without_changing_the_name() {
        use crate::language::Choice;

        for (language, marked) in [
            (Choice::Japanese, "FiraCode-Regular（同梱版）"),
            (Choice::English, "FiraCode-Regular (bundled)"),
        ] {
            language.apply();
            assert_eq!(font_label("FiraCode-Regular", true), marked);
            assert_eq!(font_label("FiraCode-Regular", false), "FiraCode-Regular");
        }
    }

    #[test]
    fn font_menu_hides_downloads_and_intercepts_clicks() {
        use crate::preferences::{FontMenu, FontTarget};

        let mut a = crate::app::tests::app();
        a.open_settings();
        a.page = Page::Fonts;
        a.font.menu = Some(Box::new(FontMenu {
            target: FontTarget::Latin,
            list: vec![],
            query: String::new(),
            results: vec![],
            first: 0,
            active: 0,
        }));
        let (x, y) = a.settings_origin();
        let mut grid = Grid::default();
        overlays(&a, &mut grid);
        assert!(
            !grid
                .glyphs
                .iter()
                .any(|g| matches!(g.4.as_str(), "Fira Code" | "Symbols Nerd Font Mono"))
        );
        assert_eq!(a.hit(x + 175, y + 330), Target::CloseFonts);
        assert_eq!(a.click(x + 358, y + 330), Action::None);
        assert!(a.font.menu.is_none());
        #[cfg(windows)]
        {
            let mut grid = Grid::default();
            overlays(&a, &mut grid);
            assert!(!grid.glyphs.iter().any(|g| g.2 == Font::Small as usize
                && matches!(g.4.as_str(), "Fira Code" | "Symbols Nerd Font Mono")));
            assert_eq!(a.hit(x + 175, y + 330), Target::None);
            assert_eq!(a.hit(x + 358, y + 330), Target::None);
        }
    }

    #[test]
    fn tab_progress_changes_only_the_visible_tab_header() {
        let mut a = crate::app::tests::app();
        let bg = crate::app::tests::connect_output(&mut a.spaces[0].tabs[0]);
        let hidden = crate::app::tests::connect_output(&mut a.spaces[1].tabs[0]);
        let fg = crate::app::tests::connect_output(a.tab_mut());
        let output = crate::shell::Output::from_bytes;
        let pump = |a: &mut App| a.output_event(false, |_| panic!("unexpected timer"));
        let _ = pump(&mut a);
        hidden.send(output(b"\x1b]9;4;1;77\x07")).unwrap();
        assert!(!pump(&mut a));
        for i in 0..1000 {
            bg.send(output(b"\x1b]9;4;1;42\x07")).unwrap();
            assert_eq!(pump(&mut a), i == 0);
        }
        assert!(!a.spaces[0].tabs[0].unread);
        assert!(a.notices.latest().is_none());
        let mut grid = Grid::default();
        draw(&a, &mut grid);
        assert_eq!(grid.glyphs.iter().filter(|g| g.4 == "42%").count(), 1);
        assert!(!grid.glyphs.iter().any(|g| g.4 == "77%"));
        for (payload, expected) in [("2;14", "!14%"), ("4;51", "Ⅱ51%"), ("3", "…")] {
            bg.send(output(format!("\x1b]9;4;{payload}\x07").as_bytes()))
                .unwrap();
            assert!(pump(&mut a));
            let mut grid = Grid::default();
            draw(&a, &mut grid);
            assert!(grid.glyphs.iter().any(|g| g.4 == expected));
        }
        for i in 0..1000 {
            fg.send(output(b"\x1b]9;4;3\x07")).unwrap();
            assert_eq!(pump(&mut a), i == 0);
        }
        fg.send(output(b"\x1b]9;4;0\x07")).unwrap();
        bg.send(crate::shell::Output::End("Exit 0".into())).unwrap();
        assert!(pump(&mut a));
        let mut grid = Grid::default();
        draw(&a, &mut grid);
        assert!(a.spaces[0].tabs[0].progress().is_none());
        assert!(!grid.glyphs.iter().any(|g| g.4 == "42%" || g.4 == "…"));
        assert!(a.tab().term.progress().is_none());
        assert!(!pump(&mut a));
    }

    #[test]
    fn partial_paint_looks_up_only_the_requested_rows_and_their_predecessor() {
        use crate::app::tests::{BLOCK_LOOKUPS, app};
        let mut a = app();
        a.tab_mut().term.resize(80, 80);
        for commands in [false, true] {
            if commands {
                a.tab_mut()
                    .term
                    .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07");
            }
            for (rows, count) in [(79..80, 2), (0..1, 1), (6..9, 4), (0..80, 80)] {
                BLOCK_LOOKUPS.set(0);
                terminal_rows(&a, &mut Grid::default(), rows);
                assert_eq!(BLOCK_LOOKUPS.get(), if commands { count } else { 0 });
            }
        }
    }

    #[test]
    fn sidebar_keeps_the_workspace_name_above_the_agent_status() {
        use crate::app::tests::{app, connect_output};
        use crate::shell::Output;
        let mut a = app();
        let first = connect_output(&mut a.spaces[0].tabs[0]);
        let path = std::env::temp_dir().join("sample");
        first.send(Output::Directory(path.clone())).unwrap();
        let second = connect_output(a.tab_mut());
        second.send(Output::Directory(path)).unwrap();
        a.workspace_name = crate::preferences::WorkspaceName::Directory;
        let lines = |app: &App| {
            let mut grid = Grid::default();
            draw(app, &mut grid);
            grid.glyphs
                .into_iter()
                .filter(|g| g.0 == 48 && (LIST..LIST + ITEM).contains(&g.1))
                .map(|g| g.4)
                .collect::<Vec<_>>()
        };
        a.sync_output();
        assert_eq!(lines(&a), ["sample"]);
        first
            .send(Output::from_bytes(b"\x1b]7501;state=working\x07"))
            .unwrap();
        a.sync_output();
        assert_eq!(lines(&a), ["sample", "実行中"]);
    }

    #[test]
    fn sidebar_fits_both_workspace_lines_to_the_current_width() {
        let mut a = crate::app::tests::app();
        let label = "long-workspace-name-for-a-project";
        a.spaces[0].custom_name = Some(label.to_owned());
        a.tab_mut().folder = label.to_owned();
        for width in [160, 420] {
            a.click(a.left(), LIST);
            a.finish_layout_drag(width, LIST);
            let mut grid = Grid::default();
            draw(&a, &mut grid);
            for (y, font) in [(LIST + 5, Font::Body), (LIST + 28, Font::Small)] {
                let text = &grid
                    .glyphs
                    .iter()
                    .find(|g| g.0 == 48 && g.1 == y)
                    .unwrap()
                    .4;
                assert!(grid.text_width(font, text) <= width - 90);
                assert_eq!(text == label, width == 420);
            }
        }
    }

    #[test]
    fn tab_titles_use_spare_space_and_keep_the_full_tooltip_when_narrow() {
        let mut a = crate::app::tests::app();
        let title = "日本語の長いタイトルの末尾";
        a.tab_mut().custom_name = Some(title.into());
        for (width, fits) in [(680, false), (1100, true), (580, false)] {
            a.resize(width, 500);
            let ws = a.workspace();
            let slot = ws.active - ws.first;
            let mut grid = Grid::default();
            headers(&a, &mut grid, slot..slot + 1);
            let (x, y, _, _, label) = grid
                .glyphs
                .iter()
                .find(|g| g.2 == Font::Body as usize)
                .unwrap();
            assert_eq!(label == title, fits);
            assert_eq!(label.ends_with('…'), !fits);
            assert_eq!(a.tab_tooltip_at(*x, *y).as_deref(), Some(title));
            let end = a.header_x(slot + 1);
            assert_eq!(a.hit(end - 10, *y), Target::Close(ws.active));
            assert_eq!(a.hit(end + 20, *y), Target::Add);
        }
    }

    #[test]
    fn bell_stays_visible_beside_unread_and_close_marks() {
        let mut app = crate::app::tests::app();
        let tab = &mut app.spaces[0].tabs[0];
        tab.term.feed(b"\x07");
        tab.unread = true;
        let right = app.left() + 4 + app.tab_width();
        let warning = app.colors().warning;
        let tab_bell = (right - 48, BAR + 22, 12, 2, warning);
        let workspace_bell = (app.left() - 54, LIST + 17, 12, 2, warning);
        let unread = (right - 22, BAR + 17, 7, 7, app.colors().accent);
        for hover in [Target::None, Target::Close(0)] {
            app.hover = hover;
            let mut grid = Grid::default();
            draw(&app, &mut grid);
            assert!(grid.rects.contains(&tab_bell));
            assert!(grid.rects.contains(&workspace_bell));
            if hover == Target::None {
                assert!(grid.rects.contains(&unread));
            } else {
                assert!(grid.glyphs.iter().any(|g| g.0 == right - 25 && g.4 == "×"));
            }
        }
        app.select_tab(0);
        let mut grid = Grid::default();
        draw(&app, &mut grid);
        assert!(!grid.rects.contains(&tab_bell));
        assert!(!grid.rects.contains(&workspace_bell));
    }

    #[test]
    fn a_mark_at_the_start_of_a_tab_name_leaves_the_rest_to_the_ui_font() {
        #[derive(Default)]
        struct Marks {
            small: bool,
            marks: Vec<(i32, i32, char)>,
            names: Vec<(i32, String)>,
        }
        impl Canvas for Marks {
            fn mark(&mut self, [x, _, room]: [i32; 3], _: u32, mark: char) -> Option<i32> {
                self.marks.push((x, room, mark));
                self.small.then_some(14)
            }
            fn text(&mut self, x: i32, _: i32, font: Font, _: u32, text: &str) {
                if font == Font::Body {
                    self.names.push((x, text.into()));
                }
            }
            fn text_width(&self, _: Font, text: &str) -> i32 {
                7 * text.chars().count() as i32
            }
            fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
            fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
        }
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        let slot = a.workspace().active;
        let x = a.header_x(slot) + 38;
        let end = a.header_x(slot + 1) - 36;
        let mut draw = |title: &str, small| {
            let title = format!("\x1b]2;{title}\x07");
            a.tab_mut().term.feed(title.as_bytes());
            let mut c = Marks {
                small,
                ..Default::default()
            };
            headers(&a, &mut c, slot..slot + 1);
            c
        };
        let c = draw("◐ Build", true);
        assert_eq!(c.marks, [(x, end - x, '◐')]);
        assert_eq!(c.names, [(x + 14, " Build".to_owned())]);
        // A font with a large enough mark draws the whole name at once.
        let c = draw("◐ Build", false);
        assert_eq!(c.names, [(x, "◐ Build".to_owned())]);
        let c = draw(&format!("⠋{}", "a".repeat(80)), true);
        let (left, name) = &c.names[0];
        assert!(name.ends_with('…'));
        assert!((end - 7..=end).contains(&(left + c.text_width(Font::Body, name))));
        for title in ["Build ◐", "日本語", "─ rule", "✳\u{fe0f} emoji", "🔔 bell"] {
            assert!(draw(title, true).marks.is_empty(), "{title:?}");
        }
    }

    #[test]
    fn unread_sidebar_messages_outrank_only_idle_and_working() {
        use crate::{
            app::tests::{app, connect_output},
            shell::Output,
        };
        let detail = |a: &App| {
            let mut grid = Grid::default();
            draw(a, &mut grid);
            grid.glyphs
                .into_iter()
                .find(|g| g.0 == 48 && g.1 == LIST + 28)
                .unwrap()
                .4
        };
        for (state, label, urgent) in [
            ("", "", false),
            ("idle", "待機中", false),
            ("working", "実行中", false),
            ("blocked", "操作待ち", true),
            ("error", "失敗", true),
            ("done", "完了", true),
        ] {
            let mut a = app();
            let source = connect_output(&mut a.spaces[0].tabs[0]);
            let agent = connect_output(a.tab_mut());
            if !state.is_empty() {
                agent
                    .send(Output::from_bytes(
                        format!("\x1b]7501;state={state}\x07").as_bytes(),
                    ))
                    .unwrap();
                a.sync_output();
                assert_eq!(detail(&a), label);
            }
            a.select(1);
            source
                .send(Output::from_bytes(b"\x1b]9;Build failed\x07"))
                .unwrap();
            a.sync_output();
            assert_eq!(detail(&a), if urgent { label } else { "Build failed" });
            if state == "working" {
                a.select(0);
                a.close(0);
            } else {
                a.open_latest_notification();
            }
            if !state.is_empty() {
                assert_eq!(detail(&a), label);
            }
        }
    }

    #[test]
    fn split_preview_shows_the_bound_shortcut_or_the_reason_it_cannot_split() {
        use panes::Axis;
        let mut a = crate::app::tests::app();
        let keys = "[shortcuts-macos]\nsplit-right = 'Ctrl+Shift+J'\nsplit-down = ''\n[shortcuts-windows]\nsplit-right = 'Ctrl+Shift+J'\nsplit-down = ''";
        a.shortcuts = shortcuts::Shortcuts::load(&keys.parse().unwrap());
        for axis in [Axis::Right, Axis::Down] {
            let mut screen = Grid::default();
            a.hover = Target::Split(axis);
            draw(&a, &mut screen);
            let area = a.split_destination(axis).unwrap();
            assert_eq!(
                screen.tints,
                [(
                    [area.left, area.top, area.width, area.height],
                    a.colors().accent,
                    36
                )]
            );
            let command = axis.command();
            let mut title = command.label().to_owned();
            if axis == Axis::Right {
                let key = a.shortcuts.menu_key(command).unwrap().label();
                assert!(key.ends_with('J'));
                title.push_str("  ");
                title.push_str(&key);
            }
            assert!(screen.glyphs.iter().any(|g| g.4 == title), "{title}");
        }
        a.marked.push('あ');
        let reason = a.split_destination(Axis::Down).unwrap_err();
        let mut screen = Grid::default();
        draw(&a, &mut screen);
        assert!(screen.tints.is_empty());
        assert!(screen.glyphs.iter().any(|g| g.4.contains(reason)));
    }

    #[test]
    fn status_notification_shows_the_sender_and_opens_its_tab() {
        let mut a = crate::app::tests::app();
        let tx = crate::app::tests::connect_output(&mut a.spaces[1].tabs[0]);
        tx.send(crate::shell::Output::from_bytes(b"\x1b]9;Done\x07"))
            .unwrap();
        a.output_event(false, |_| true);
        let mut grid = Grid::default();
        draw(&a, &mut grid);
        assert!(
            grid.glyphs
                .iter()
                .any(|g| g.4.contains("test") && g.4.contains("Done"))
        );
        let x = a.left() + PAD + 1;
        let y = a.height - BOTTOM / 2;
        assert_eq!(a.hit(x, y), Target::Notification);
        // A notification that arrives before the next draw must not retarget this click.
        let newer = crate::app::tests::connect_output(&mut a.spaces[0].tabs[0]);
        newer
            .send(crate::shell::Output::from_bytes(b"\x1b]9;Newer\x07"))
            .unwrap();
        a.sync_output();
        a.click(x, y);
        assert_eq!((a.workspace().id, a.tab().id), (2, 1));
        assert_eq!(a.notices.latest().unwrap().source, (1, 1));
    }

    #[test]
    fn window_title_shows_the_running_version_and_remains_draggable() {
        let mut app = crate::app::tests::app();
        let title = format!("Hayatty v{}", crate::version());
        for width in [580, 1120] {
            app.resize(width, 660);
            let mut grid = Grid::default();
            titlebar(&app, &mut grid);
            let x = grid.glyphs.iter().find(|g| g.4 == title).unwrap().0;
            let end = x + grid.text_width(Font::Small, &title);
            assert!(x >= app.title_content_x() && end < width - CONTROLS);
            assert_eq!(app.hit(x, BAR / 2), Target::Caption);
            assert_eq!(app.hit(end - 1, BAR / 2), Target::Caption);
        }
    }

    #[cfg(windows)]
    #[test]
    fn menu_buttons_share_layout_with_hit_testing_and_keep_search_focus() {
        use crate::language::Choice;
        let mut app = crate::app::tests::app();
        app.font.size = 18;
        for choice in [Choice::Japanese, Choice::English] {
            choice.apply();
            for (width, count) in [(580, 1), (1120, 4)] {
                app.resize(width, 660);
                let mut grid = Grid::default();
                titlebar(&app, &mut grid);
                let buttons: Vec<_> = app.menu_buttons().collect();
                assert_eq!(buttons.len(), count);
                let mut left = TOGGLE_X + 118;
                app.toggle_history_search();
                for b in buttons {
                    assert!(left <= b.x && b.x + b.width < app.title_content_x());
                    left = b.x + b.width;
                    if let Some(menu) = b.menu {
                        let glyph = grid.glyphs.iter().find(|g| g.4 == menu.label()).unwrap();
                        assert!(
                            glyph.0 >= b.x
                                && glyph.0 + grid.text_width(Font::Small, menu.label()) <= left
                        );
                    } else {
                        assert_eq!(count, 1);
                    }
                    let target = Target::MainMenu(b.menu);
                    assert_eq!(app.hit(b.x, BAR / 2), target);
                    assert_eq!(app.hit(left - 1, BAR / 2), target);
                    assert_eq!(
                        app.click(b.x + b.width / 2, BAR / 2),
                        Action::Window(target)
                    );
                    assert!(app.searching());
                }
                app.toggle_history_search();
            }
        }
    }

    #[test]
    fn title_icon_opens_about_and_leaves_room_for_dragging_and_the_sidebar_button() {
        let mut app = crate::app::tests::app();
        for _ in 0..2 {
            let mut grid = Grid::default();
            titlebar(&app, &mut grid);
            let (x, y, icon) = grid.icons[0];
            assert_eq!(icon, UiIcon::App);
            let end = icon.size() - 1;
            assert_eq!(app.hit(x, y), Target::About);
            assert_eq!(app.hit(x + end, y + end), Target::About);
            assert_eq!(app.click(x + end / 2, y + end / 2), Action::About);
            assert_eq!(app.hit(TOGGLE_X - 1, BAR / 2), Target::Caption);
            assert_eq!(app.hit(TOGGLE_X, BAR / 2), Target::Toggle);
            app.toggle();
        }
    }

    #[test]
    #[cfg(windows)]
    fn settings_focus_ring_moves_with_the_panel_and_clears_on_click() {
        let mut a = crate::app::tests::app();
        a.open_settings();
        let (left, width, ..) = crate::language::BUTTONS[0];
        let top = crate::language::TOP;
        a.settings_focus = Some([left, top, width, crate::language::HEIGHT]);
        for (w, h) in [(1000, 600), (580, 370)] {
            a.resize(w, h);
            let (x, y) = a.settings_origin();
            let mut grid = Grid::default();
            draw(&a, &mut grid);
            assert!(
                grid.rects
                    .contains(&(x + left, y + top, width, 2, a.colors().fg))
            );
        }
        let (x, y) = a.settings_origin();
        a.click(x + 25, y + 55);
        assert!(a.settings_focus.is_none());
    }

    #[test]
    fn workspace_name_buttons_fit_and_save_the_mode_for_the_next_window() {
        use crate::preferences::{WorkspaceName, test_settings};
        let Some(_) = test_settings("workspace-name") else {
            return;
        };
        let mut a = crate::app::tests::app();
        a.font.size = 18;
        a.resize(580, 370);
        a.open_settings();
        a.page = Page::Appearance;
        let (x, y) = a.settings_origin();
        let top = y + WORKSPACE_NAME_Y;
        let height = crate::language::HEIGHT;
        const { assert!(CURSOR_Y + 36 < WORKSPACE_NAME_Y) };
        assert!(WORKSPACE_NAME_Y + height < a.options_y());
        assert_eq!(a.workspace_name, WorkspaceName::Repository);
        for language in [
            crate::language::Choice::Japanese,
            crate::language::Choice::English,
        ] {
            language.apply();
            let mut grid = Grid::default();
            overlays(&a, &mut grid);
            for (left, width, mode, label) in WORKSPACE_NAME_BUTTONS {
                let text = grid.glyphs.iter().find(|g| g.4 == label.get()).unwrap();
                assert!(text.0 >= x + left);
                assert!(text.0 + grid.text_width(Font::Body, label.get()) <= x + left + width);
                assert_eq!(a.hit(x + left, top), Target::WorkspaceName(mode));
                assert_eq!(
                    a.hit(x + left + width - 1, top + height - 1),
                    Target::WorkspaceName(mode)
                );
                a.click(x + left + width / 2, top + height / 2);
                assert_eq!(a.workspace_name, mode);
                assert_eq!(crate::app::tests::app().workspace_name, mode);
            }
        }
        crate::language::Choice::Japanese.apply();
    }

    #[test]
    fn language_controls_and_english_settings_fit_at_max_zoom() {
        use crate::language::{BUTTONS, Choice, HEIGHT, TOP};
        let mut app = crate::app::tests::app();
        app.open_settings();
        app.font.size = 18;
        app.resize(580, 370);
        app.page = Page::General;
        let (x, y) = app.settings_origin();
        assert!(y >= 0);
        for choice in [Choice::Japanese, Choice::English] {
            choice.apply();
            app.language = choice;
            let mut grid = Grid::default();
            overlays(&app, &mut grid);
            let heading = if choice == Choice::Japanese {
                "表示言語"
            } else {
                "Display language"
            };
            assert!(grid.glyphs.iter().any(|g| g.4 == heading));
            for (left, width, option, label) in BUTTONS {
                let label = label.get();
                let text = grid.glyphs.iter().find(|g| g.4 == label).unwrap();
                assert!(
                    text.0 >= x + left
                        && text.0 + grid.text_width(Font::Body, label) <= x + left + width
                );
                for dx in [left, left + width - 1] {
                    for dy in [TOP, TOP + HEIGHT - 1] {
                        assert_eq!(app.hit(x + dx, y + dy), Target::Language(option));
                    }
                }
                assert_eq!(app.hit(x + left + width, y + TOP), Target::None);
            }
        }
        for &(page, _) in PAGES {
            app.page = page;
            let mut grid = Grid::default();
            overlays(&app, &mut grid);
            for (row, (index, label)) in app.page_settings().enumerate() {
                let top = y + app.options_y() + row as i32 * app.preference_height();
                let mut found = false;
                for (left, gy, _, _, text) in &grid.glyphs {
                    if (top..top + app.preference_height()).contains(gy) && *left == x + 22 {
                        assert!(
                            *left + grid.text_width(Font::Body, text) < x + 440,
                            "{text}"
                        );
                        assert_eq!(app.hit(*left, *gy), Target::Preference(index));
                        found |= label == text;
                    }
                }
                assert!(found, "{label}");
            }
        }
        Choice::Japanese.apply();
    }

    #[cfg(windows)]
    #[test]
    fn selected_shortcut_uses_the_system_highlight_text() {
        let mut app = crate::app::tests::app();
        app.open_settings();
        app.page = Page::Keys;
        let selected = 0x222222;
        app.set_contrast_theme(Some(crate::theme::Theme::high_contrast(
            0, 0xffffff, 0xfefe60, selected,
        )));
        let mut grid = Grid::default();
        shortcut_settings(&app, &mut grid, 0, 0);
        let row: Vec<_> = grid
            .glyphs
            .iter()
            .filter(|g| g.1 == shortcuts::TOP + 5)
            .collect();
        assert_eq!(row.len(), 4);
        assert!(row.iter().all(|g| g.3 == selected));
    }

    #[test]
    fn shortcut_labels_and_buttons_hit_the_visible_rows_in_both_languages() {
        let mut app = crate::app::tests::app();
        app.open_settings();
        app.page = Page::Keys;
        let (x, y) = app.settings_origin();
        for choice in [
            crate::language::Choice::Japanese,
            crate::language::Choice::English,
        ] {
            choice.apply();
            let mut grid = Grid::default();
            overlays(&app, &mut grid);
            let key = app
                .shortcuts
                .menu_key(menubar::Command::NewTab)
                .unwrap()
                .label();
            for (text, button) in [
                (key.as_str(), shortcuts::Button::Edit(0)),
                (tr!("解除", "Clear"), shortcuts::Button::Clear(0)),
                (tr!("戻す", "Reset"), shortcuts::Button::Reset(0)),
                (tr!("次へ ›", "Next ›"), shortcuts::Button::Next),
            ] {
                let glyph = grid.glyphs.iter().find(|g| g.4 == text).unwrap();
                assert_eq!(app.hit(glyph.0, glyph.1), Target::Shortcut(button));
            }
            assert!(app.scroll(false, -6));
            assert_eq!(
                app.hit(x + 45, y + shortcuts::TOP + 6),
                Target::Shortcut(shortcuts::Button::Edit(6))
            );
            assert!(app.scroll(false, 6));
        }
        crate::language::Choice::Japanese.apply();
    }

    #[test]
    fn every_settings_page_shows_the_cli_version_before_the_close_button() {
        let mut app = crate::app::tests::app();
        app.open_settings();
        app.font.size = 18;
        app.resize(580, 390);
        let (left, top) = app.settings_origin();
        let label = format!("バージョン {}", crate::version());
        for &(page, _) in PAGES {
            app.page = page;
            let mut grid = Grid::default();
            overlays(&app, &mut grid);
            let (x, y, ..) = *grid.glyphs.iter().find(|g| g.4 == label).unwrap();
            assert_eq!(y, top + 16);
            assert!(x > left + 22 + grid.text_width(Font::Strong, "設定"));
            assert!(x + grid.text_width(Font::Body, &label) < left + 450);
            assert_eq!(app.hit(x, y), Target::None);
            assert_eq!(app.hit(left + 437, y), Target::None);
            assert_eq!(app.hit(left + 464, y), Target::Settings);
            #[cfg(windows)]
            assert_eq!(app.hit(app.width - 15, y), Target::Quit);
        }
    }

    #[test]
    fn right_click_menu_labels_match_click_targets_after_a_resize() {
        let mut app = crate::app::tests::app();
        let x = app.left() + app.tab_width() + 50;
        app.context(x, BAR + 12);
        app.resize(580, 370);
        let mut grid = Grid::default();
        overlays(&app, &mut grid);
        let rows: Vec<_> = grid
            .glyphs
            .iter()
            .filter(|(_, _, font, _, _)| *font == Font::Body as usize)
            .map(|(x, y, _, ink, text)| {
                assert!((0..app.width).contains(x) && (0..app.height).contains(y));
                (text.as_str(), app.hit(*x, *y), *ink == app.colors().muted)
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("タブ名を変更…", Target::Menu(0), false),
                ("MCP接続…", Target::Menu(1), false),
                ("左へ移動", Target::Menu(2), false),
                ("右へ移動", Target::None, true),
                ("このタブを閉じる", Target::Menu(4), false),
                ("右のタブを閉じる", Target::None, true),
                ("その他のタブを閉じる", Target::Menu(6), false),
                ("すべてのタブを閉じる", Target::Menu(7), false),
            ]
        );
    }

    #[test]
    fn reverse_video_redraws_defaults_without_changing_explicit_colors_or_history() {
        let mut a = crate::app::tests::app();
        let _sender = crate::app::tests::connect_output(a.tab_mut());
        let (fg, base) = (a.colors().fg, a.colors().base);
        a.tab_mut()
            .term
            .feed(b"A\x1b[7mB\x1b[0;38;2;1;2;3mC\x1b[0m");
        a.marked = "変換".into();
        let check = |app: &App, foreground, background| {
            let mut grid = Grid::default();
            terminal(app, &mut grid);
            for (text, color) in [("A", foreground), ("B", background), ("C", 0x010203)] {
                assert!(
                    grid.glyphs.iter().any(|g| g.4 == text && g.3 == color),
                    "{text} {color:x}"
                );
            }
            assert_eq!(app.terminal_background(), background);
            assert_eq!(app.colors().base, base);
            if !app.marked.is_empty() {
                let x = app.pane_area().left + PAD + 3 * app.font.cell_width();
                assert!(
                    grid.rects
                        .iter()
                        .any(|r| r.0 == x && r.1 == TOP && r.4 == background)
                );
            }
        };
        check(&a, fg, base);
        a.tab_mut().term.feed(b"\x1b[?5h");
        check(&a, base, fg);
        a.marked.clear();
        let rows = a.tab().term.rows();
        a.tab_mut().term.feed(&b"\r\n".repeat(rows));
        a.scroll(false, rows as i32);
        assert!(!a.tab().history.rows.is_empty());
        check(&a, base, fg);
        a.tab_mut().term.feed(b"\x1b[?5l");
        check(&a, fg, base);
    }

    #[test]
    fn ime_preedit_covers_existing_text_only_until_composition_ends() {
        #[derive(Default)]
        struct Visible(Vec<(i32, i32, String)>);
        impl Canvas for Visible {
            fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {
                unreachable!()
            }
            fn text_width(&self, _: Font, _: &str) -> i32 {
                unreachable!()
            }
            fn text(&mut self, x: i32, y: i32, _: Font, _: u32, text: &str) {
                self.0.push((x, y, text.to_owned()));
            }
            fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, _: i32, _: u32) {
                self.0
                    .retain(|(gx, gy, _)| !(x..x + w).contains(gx) || !(y..y + h).contains(gy));
            }
        }
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        let draw = |a: &App| {
            let mut visible = Visible::default();
            terminal(a, &mut visible);
            visible.0.sort_by_key(|g| (g.1, g.0));
            visible.0.into_iter().map(|g| g.2).collect::<String>()
        };
        for (existing, marked, expected) in [
            ("\x1b[2mexample", "ほげ", ">ほげple"),
            ("ほげ後", "ふが", ">ふが後"),
            ("ほげ後", "aか\u{3099}", ">aが後"),
        ] {
            a.tab_mut().term = hayatty_vt::Terminal::new(16, 2, Default::default());
            a.tab_mut()
                .term
                .feed(format!(">{existing}\r\x1b[C").as_bytes());
            let original = draw(&a);
            a.marked = marked.into();
            assert_eq!(draw(&a), expected);
            assert_eq!(a.marked, marked);
            a.marked.clear();
            assert_eq!(draw(&a), original);
            assert_eq!(a.tab().term.cursor(), (0, 1));
        }
    }

    #[test]
    fn cursor_shape_respects_wide_text_focus_visibility_and_preedit() {
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        a.focused = true;
        a.tab_mut().term.feed("語\r".as_bytes());
        let (cw, lh) = (a.font.cell_width(), a.font.line_height());
        let (x, y) = a.cursor();
        let draw = |a: &App| {
            let mut grid = Grid::default();
            terminal_rows(a, &mut grid, 0..1);
            grid
        };
        let rect = |a: &App| draw(a).rects.last().map(|&(x, y, w, h, _)| (x, y, w, h));
        let bar = Some((x, y + 1, 2, lh - 2));
        assert_eq!(rect(&a), bar);
        a.tab_mut().term.feed(b"\x1b[4 q");
        assert_eq!(rect(&a), Some((x, y + lh - 2, 2 * cw, 2)));
        a.tab_mut().term.feed(b"\x1b[2 q");
        assert_eq!(rect(&a), Some((x, y, 2 * cw, lh)));
        assert_eq!(draw(&a).glyphs.last().unwrap().4, "語");
        a.tab_mut().term.feed(b"\x1b[C");
        assert_eq!(rect(&a), Some((x, y, 2 * cw, lh)));
        a.tab_mut().term.feed(b"\r");
        a.focused = false;
        assert_eq!(rect(&a), Some((x, y + lh - 2, cw, 2)));
        a.focused = true;
        a.marked = "変換".into();
        assert_eq!(rect(&a).map(|(_, _, w, h)| (w, h)), Some((2, lh - 2)));
        a.marked.clear();
        a.tab_mut().term.feed(b"\x1b[?25l");
        assert!(draw(&a).rects.is_empty());
        a.tab_mut().term.feed(b"\x1b[?25h\x1b[6 q");
        assert_eq!(rect(&a), bar);
        assert_eq!(a.tab().term.row_text(0), "語");
    }

    #[test]
    fn bar_width_does_not_widen_the_underline_or_block() {
        let mut a = crate::app::tests::app();
        a.focused = true;
        a.bar_width = 5;
        let cw = a.font.cell_width();
        for (shape, width) in [("6", 5), ("4", cw), ("2", cw)] {
            a.tab_mut().term.feed(format!("\x1b[{shape} q").as_bytes());
            assert_eq!(Cursor::new(&a).unwrap().area[2], width);
        }
    }

    #[test]
    fn fields_that_take_the_input_hide_the_terminal_cursor() {
        for shape in ["2", "4", "6"] {
            let mut a = crate::app::tests::app();
            let _tx = crate::app::tests::connect_output(a.tab_mut());
            a.focused = true;
            a.tab_mut().term.feed(format!("\x1b[{shape} q").as_bytes());
            let shown = |a: &App| {
                let mut grid = Grid::default();
                terminal_rows(a, &mut grid, 0..1);
                !grid.rects.is_empty()
            };
            assert!(shown(&a));
            assert_eq!(a.cursor(), a.cursor_cell());
            a.begin_rename(crate::app::Target::Workspace(0));
            assert_ne!(a.cursor(), a.cursor_cell());
            assert!(!shown(&a), "shape {shape}");
            a.finish_rename(false);
            assert!(shown(&a));
        }
    }

    #[test]
    fn cursor_color_applies_to_every_shape_until_the_terminal_overrides_it() {
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"x\r");
        // 最後に描いた矩形がカーソル、最後の文字がその位置の文字。
        let paint = |a: &mut App, shape: &str| {
            let shape = format!("\x1b[{shape} q");
            a.tab_mut().term.feed(shape.as_bytes());
            let mut grid = Grid::default();
            terminal_rows(a, &mut grid, 0..1);
            (grid.rects.last().unwrap().4, grid.glyphs.last().unwrap().3)
        };
        let ui = *a.colors();
        for (cursor, ink) in [(None, 0), (Some(0x2040ff), 0xffffff), (Some(0xffe000), 0)] {
            a.appearance.cursor = cursor;
            let color = cursor.unwrap_or(ui.accent);
            for shape in ["2", "4", "6"] {
                a.focused = false;
                let unfocused = cursor.unwrap_or(ui.muted);
                assert_eq!(paint(&mut a, shape), (unfocused, ui.fg));
                a.focused = true;
                let over = if shape == "2" { ink } else { ui.fg };
                assert_eq!(paint(&mut a, shape), (color, over));
            }
            a.marked = "変換".into();
            assert_eq!(paint(&mut a, "2").0, color);
            a.marked.clear();
            a.tab_mut().term.feed(b"\x1b]12;#010203\x07");
            assert_eq!(paint(&mut a, "2"), (0x010203, 0xffffff));
            a.tab_mut().term.feed(b"\x1b]112\x07");
            assert_eq!(paint(&mut a, "2"), (color, ink));
        }
    }

    #[test]
    fn cursor_color_buttons_fit_the_smallest_window_in_both_languages() {
        use crate::language::Choice;

        let mut a = crate::app::tests::app();
        a.font = crate::preferences::Fonts::defaults();
        a.resize(580, 370);
        a.open_settings();
        a.page = Page::Appearance;
        let (x, y) = a.settings_origin();
        let top = y + CURSOR_Y;
        let accent = a.colors().accent;
        for language in [Choice::Japanese, Choice::English] {
            language.apply();
            for (size, cursor) in [(12, None), (18, None), (18, Some(0xff8000))] {
                a.font.size = size;
                a.appearance.cursor = cursor;
                let mut grid = Grid::default();
                overlays(&a, &mut grid);
                let row = top..top + 36;
                let span = |label: &str| {
                    let found = |g: &&(i32, i32, usize, u32, String)| {
                        g.4 == label && row.contains(&g.1) && g.1 + size + 4 <= row.end
                    };
                    let left = grid.glyphs.iter().find(found).unwrap().0;
                    (left, left + grid.text_width(Font::Body, label))
                };
                let (left, mut previous) = span(tr!("カーソルの色", "Cursor color"));
                assert_eq!(left, x + 22);
                for (target, left, width) in CURSOR_BUTTONS {
                    let (label, color, selected) = if target == Target::AccentCursor {
                        let label = tr!("アクセント色に合わせる", "Match accent color");
                        (label, Some(accent), cursor.is_none())
                    } else {
                        (tr!("カスタム", "Custom"), cursor, cursor.is_some())
                    };
                    let left = x + left;
                    let (start, end) = span(label);
                    assert!(previous < left && left < start && end < left + width);
                    let line = |r: &&(i32, i32, i32, i32, u32)| {
                        (r.0, r.2, r.3) == (left + 14, width - 28, 2) && row.contains(&r.1)
                    };
                    assert_eq!(grid.rects.iter().find(line).map(|r| r.4), color);
                    let frame = (left, top, width, 36, accent);
                    assert_eq!(grid.rects.contains(&frame), selected);
                    previous = left + width;
                }
                assert!(previous <= x + 480);
                assert!(CURSOR_Y + 36 < a.options_y());
            }
        }
        Choice::Japanese.apply();
    }

    #[test]
    fn cursor_editor_shows_every_shape_on_the_theme_background() {
        let mut a = crate::app::tests::app();
        a.font = crate::preferences::Fonts::defaults();
        a.resize(580, 370);
        a.appearance.selected = THEMES[3];
        a.open_settings();
        a.page = Page::Appearance;
        let (x, y) = a.settings_origin();
        a.click(x + 440, y + CURSOR_Y + 18);
        a.paste("#2040FF");
        let (x, y) = a.settings_origin();
        let [left, top, width, height] = palette::SAMPLE;
        let (left, top) = (x + left + 1, y + top + 1);
        let (right, bottom) = (left + width - 2, top + height - 2);
        for size in [10, 24] {
            a.font.terminal_size = size;
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            let mut grid = Grid::default();
            overlays(&a, &mut grid);
            let ground = (left, top, right - left, bottom - top, THEMES[3].base);
            assert!(grid.rects.contains(&ground));
            let shapes: Vec<_> = { grid.rects.iter() }
                .filter(|r| r.4 == 0x2040ff && r.1 < bottom)
                .collect();
            let sizes: Vec<_> = shapes.iter().map(|r| (r.2, r.3)).collect();
            assert_eq!(sizes, [(2, lh - 2), (cw, 2), (cw, lh)]);
            for r in shapes {
                assert!(left <= r.0 && r.0 + r.2 <= right);
                assert!(top <= r.1 && r.1 + r.3 <= bottom);
            }
            let has = |label: &str| grid.glyphs.iter().any(|g| g.4 == label);
            assert!(grid.glyphs.iter().any(|g| g.4 == "b" && g.3 == 0xffffff));
            assert!(has("カーソルの色") && !has("リセット") && !has("背景色"));
        }
        assert!(a.escape());
        assert_eq!(a.colors(), &THEMES[3]);
    }

    #[test]
    fn grapheme_width_matches_the_candidate_anchor_and_history_paint() {
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        a.tab_mut().term = hayatty_vt::Terminal::new(8, 2, Default::default());
        a.tab_mut().term.feed("👩‍💻X".as_bytes());
        let cw = a.font.cell_width();
        let x = a.left() + PAD;
        assert_eq!(a.cursor(), (x + 3 * cw, TOP));
        a.marked = "入力".into();
        let mut grid = Grid::default();
        terminal(&a, &mut grid);
        assert!(grid.glyphs.iter().any(|g| g.0 == x + 3 * cw && g.4 == "入"));
        a.marked.clear();
        a.tab_mut().term.feed(b"\r\nnext\r\n");
        a.scroll(false, 1);
        let mut grid = Grid::default();
        terminal(&a, &mut grid);
        assert!(grid.glyphs.iter().any(|g| g.0 == x + 2 * cw && g.4 == "X"));
    }

    #[test]
    fn ime_preedit_wraps_whole_clusters_and_stays_on_the_grid() {
        let mut a = crate::app::tests::app();
        let _tx = crate::app::tests::connect_output(a.tab_mut());
        a.tab_mut().term = hayatty_vt::Terminal::new(6, 2, Default::default());
        a.tab_mut().term.feed(b"12345");
        a.marked = "か\u{3099}a".into();
        let (cw, lh) = (a.font.cell_width(), a.font.line_height());
        let left = a.left() + PAD;
        for (row, x) in [(0, left), (1, left + 3 * cw)] {
            if row == 1 {
                a.tab_mut().term.feed(b"\x1b[2;6H");
            }
            let mut c = Grid::default();
            terminal(&a, &mut c);
            assert!(
                c.rects
                    .contains(&(x, TOP + lh, 3 * cw, lh, a.colors().base))
            );
            let last = &c.glyphs[c.glyphs.len() - 2..];
            assert_eq!(
                (last[0].0, last[0].1, last[0].4.as_str()),
                (x, TOP + lh, "が")
            );
            assert_eq!(last[1].0, x + 2 * cw);
        }
    }

    #[test]
    fn redraw_during_sync_keeps_the_cursor_clusters_styles_and_input_method_together() {
        let mut a = crate::app::tests::app();
        let tab = &mut a.spaces[0].tabs[1];
        let tx = crate::app::tests::connect_output(tab);
        tab.term.feed("\x1b[31;44mred e\u{301}日\x1b[0m".as_bytes());
        a.marked = "入力".into();
        let draw = |a: &App| {
            let mut c = Grid::default();
            terminal(a, &mut c);
            c
        };
        let before = draw(&a);
        assert!(before.glyphs.iter().any(|g| g.4 == "e\u{301}"));
        assert!(before.glyphs.iter().any(|g| g.4 == "入"));
        let send = |a: &mut App, bytes: &[u8]| {
            tx.send(crate::shell::Output::from_bytes(bytes)).unwrap();
            a.output_event(false, |_| true);
        };
        send(&mut a, b"\x1b[?2026h\x1b[?1049h\x1b[?25l\x1b[32mnew");
        assert!(a.tab().term.alternate_screen());
        let held = draw(&a);
        assert_eq!(held.glyphs, before.glyphs);
        assert_eq!(held.rects, before.rects);
        send(&mut a, b"\x1b[?2026l");
        let after = draw(&a);
        assert_eq!(
            after
                .glyphs
                .iter()
                .map(|g| g.4.as_str())
                .collect::<String>(),
            "new"
        );
        assert_ne!(after.rects, before.rects);
        send(&mut a, b"\x1b[?2026h\x1b[?1049l\x1b[?25h");
        assert_eq!(draw(&a).glyphs, after.glyphs);
        send(&mut a, b"\x1b[?2026l");
        assert_eq!(draw(&a).glyphs, before.glyphs);
    }

    #[test]
    fn temporary_colors_apply_to_existing_cells_and_scrollback() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        t.resize(48, 3);
        t.feed(b"\x1b[31;48;5;42;4;58;5;7mA\x1b[mB");
        t.feed(b"\x1b]4;1;#123456;42;#010203;7;#aabbcc\x07\x1b]10;#fedcba;#102030\x07");
        let check = |a: &App| {
            let mut grid = Grid::default();
            terminal(a, &mut grid);
            assert!(grid.glyphs.iter().any(|g| g.4 == "A" && g.3 == 0x123456));
            assert!(grid.glyphs.iter().any(|g| g.4 == "B" && g.3 == 0xfedcba));
            assert!(grid.rects.iter().any(|r| r.4 == 0x010203));
            assert!(grid.rects.iter().any(|r| r.4 == 0xaabbcc && r.3 == 1));
            assert!(grid.rects.iter().any(|r| r.4 == 0x102030));
        };
        check(&a);
        a.tab_mut().term.feed(b"\r\n1\r\n2\r\n3");
        a.scroll(false, 1);
        check(&a);
        a.tab_mut()
            .term
            .feed(b"\x1b]104\x07\x1b]110\x07\x1b]111\x07");
        let mut grid = Grid::default();
        terminal(&a, &mut grid);
        assert!(grid.glyphs.iter().any(|g| g.4 == "A" && g.3 == ANSI[1]));
        assert!(
            grid.glyphs
                .iter()
                .any(|g| g.4 == "B" && g.3 == a.colors().fg)
        );
    }

    #[test]
    fn split_sync_repaint_uses_the_same_cells_styles_and_palette_until_release() {
        let mut a = crate::app::tests::app();
        a.pane_key('d', false);
        let left = &mut a.spaces[0].tabs[1];
        let tx = crate::app::tests::connect_output(left);
        left.term.feed("\x1b[31me\u{301}".as_bytes());
        let draw = |a: &App| {
            let mut grid = Grid::default();
            terminal(a, &mut grid);
            (grid.glyphs, grid.rects)
        };
        let before = draw(&a);
        assert!(before.0.iter().any(|g| g.4 == "e\u{301}"));
        tx.send(crate::shell::Output::from_bytes(
            b"\x1b[?2026h\x1b[?1049h\x1b]4;1;#010203\x07\x1b]11;#123456\x07\x1b[31mB",
        ))
        .unwrap();
        a.output_event(false, |_| true);
        assert_eq!(draw(&a), before);
        tx.send(crate::shell::Output::from_bytes(b"\x1b[?2026l"))
            .unwrap();
        a.output_event(false, |_| panic!("duplicate timer"));
        let after = draw(&a);
        assert!(after.0.iter().any(|g| g.4 == "B" && g.3 == 0x010203));
        assert!(after.1.iter().any(|r| r.4 == 0x123456));
    }

    #[test]
    fn temporary_colors_wait_for_the_end_of_a_synchronized_frame() {
        let mut a = crate::app::tests::app();
        let tx = crate::app::tests::connect_output(a.tab_mut());
        a.focused = true;
        a.tab_mut().term.feed(b"\x1b]12;#ffeeaa\x07\x1b[31mA");
        let draw = |a: &App| {
            let mut grid = Grid::default();
            terminal(a, &mut grid);
            (grid.glyphs, grid.rects)
        };
        let before = draw(&a);
        assert!(before.1.iter().any(|r| r.4 == 0xffeeaa));
        tx.send(crate::shell::Output::from_bytes(
            b"\x1b[?2026h\x1b]4;1;#010203\x07\x1b]12;#030201\x07",
        ))
        .unwrap();
        a.output_event(false, |_| true);
        assert_eq!(draw(&a), before);
        tx.send(crate::shell::Output::from_bytes(b"\x1b[?2026l"))
            .unwrap();
        a.output_event(false, |_| true);
        let after = draw(&a);
        assert!(after.0.iter().any(|g| g.4 == "A" && g.3 == 0x010203));
        assert!(after.1.iter().any(|r| r.4 == 0x030201));
    }

    #[test]
    fn underline_patterns_keep_phase_and_ink_through_selection_sync_and_history() {
        let mut a = crate::app::tests::app();
        let tab = a.tab_mut();
        let tx = crate::app::tests::connect_output(tab);
        tab.term.resize(48, 3);
        tab.term.feed("\x1b[4:3;58;5;1mA界abc\x1b[24mZ".as_bytes());
        let cw = a.font.cell_width();
        let h = a.font.line_height();
        let x0 = a.left() + PAD;
        let check = |app: &App, stage: &str| {
            let mut c = Grid {
                cw,
                ..Default::default()
            };
            terminal_rows(app, &mut c, 0..1);
            let mut actual = vec![];
            for (x, y, w, height, color) in c.rects {
                if color == ANSI[1] {
                    for dx in 0..w {
                        actual.push((x + dx, y, height));
                    }
                }
            }
            let unit = (h / 16).max(1);
            let expected: Vec<_> = (0..6 * cw)
                .map(|i| {
                    let dy = [0, -1, -1, 0, 1, 1][(i / unit % 6) as usize];
                    (x0 + i, TOP + h + (dy - 3) * unit, unit)
                })
                .collect();
            assert_eq!(actual, expected, "{stage}");
        };
        check(&a, "live");
        a.selection = Some(crate::app::Selection::Drag((0, 1), (0, 4)));
        check(&a, "selection");
        a.selection = None;
        tx.send(crate::shell::Output::from_bytes(
            b"\x1b[?2026h\r\n1\r\n2\r\n3",
        ))
        .unwrap();
        a.output_event(false, |_| true);
        check(&a, "synchronized");
        tx.send(crate::shell::Output::from_bytes(b"\x1b[?2026l"))
            .unwrap();
        a.output_event(false, |_| true);
        a.scroll(false, 1);
        check(&a, "history");
    }

    #[test]
    fn underline_commands_are_bounded_and_distinct() {
        use Underline::*;
        for (kind, count, first) in [
            (None, 0, 0),
            (Single, 1, 96),
            (Double, 2, 96),
            (Curly, 64, 1),
            (Dotted, 32, 1),
            (Dashed, 14, 4),
        ] {
            let mut segments = Vec::new();
            underline_segments(kind, 0, [0, 0, 96, 16], |x, y, w, h| {
                segments.push((x, y, w, h))
            });
            assert_eq!(segments.len(), count);
            assert_eq!(segments.first().map_or(0, |s| s.2), first);
            if kind == Double {
                assert_eq!(segments, [(0, 12, 96, 1), (0, 14, 96, 1)]);
            }
        }
        for (width, commands) in [(12, 1), (96, 1), (1200, 7)] {
            let mut calls = 0;
            underline_batches(
                Curly,
                0,
                [0, 0, width, 16],
                |x, y, w, h| (x, y, w, h),
                |batch| {
                    assert!(!batch.is_empty() && batch.len() <= RULE_BATCH);
                    calls += 1;
                },
            );
            assert_eq!(calls, commands);
        }
    }

    #[test]
    fn overline_follows_text_color_and_survives_scrollback() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        t.resize(48, 3);
        let input = "\x1b[31;4;9;53mA \x1b[55mB\x1b[0;53;7;44m界\x1b[8mX\x1b[0mY";
        for byte in input.bytes() {
            t.feed(&[byte]);
        }
        let cw = a.font.cell_width();
        let lh = a.font.line_height();
        let x = a.left() + PAD;
        let check = |a: &App| {
            let mut c = Grid {
                cw,
                ..Default::default()
            };
            terminal_rows(a, &mut c, 0..1);
            let lines: Vec<_> = c.rects.iter().copied().filter(|r| r.3 == 1).collect();
            assert!(lines.contains(&(x, TOP, 2 * cw, 1, ANSI[1])));
            assert!(lines.contains(&(x + 3 * cw, TOP, 2 * cw, 1, ANSI[4])));
            assert_eq!(lines.iter().filter(|r| r.1 == TOP).count(), 2);
            for y in [TOP + lh - 3, TOP + lh / 2] {
                assert!(lines.contains(&(x, y, 2 * cw, 1, ANSI[1])));
                assert!(lines.contains(&(x + 2 * cw, y, cw, 1, ANSI[1])));
            }
        };
        check(&a);
        a.tab_mut().term.feed(b"\r\n1\r\n2\r\n3");
        a.scroll(false, 1);
        check(&a);
    }

    #[test]
    fn overline_draws_one_rule_per_run_only_on_requested_rows() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        *t = hayatty_vt::Terminal::new(120, 3, Default::default());
        let text = [b'x'; 120];
        t.feed(&text);
        t.feed(b"\r\n\x1b[53m");
        t.feed(&text);
        t.feed(b"\x1b[m\r\n");
        t.feed(&text);
        assert_eq!(t.style_count(), 2);
        let cw = a.font.cell_width();
        for row in 0..3 {
            let mut c = Grid {
                cw,
                ..Default::default()
            };
            terminal_rows(&a, &mut c, row..row + 1);
            assert_eq!(c.calls, 1);
            let rules: Vec<_> = c.rects.into_iter().filter(|r| r.3 == 1).collect();
            if row == 1 {
                assert_eq!(
                    rules,
                    [(
                        a.left() + PAD,
                        TOP + a.font.line_height(),
                        120 * cw,
                        1,
                        a.colors().fg
                    )]
                );
            } else {
                assert!(rules.is_empty());
            }
        }
    }

    #[test]
    fn link_hover_highlights_only_the_label_and_previews_the_actual_target() {
        let mut a = crate::app::tests::app();
        a.tab_mut()
            .term
            .feed(b"x\x1b]8;;https://example.com/94\x07Issue #94\x1b]8;;\x07y");
        let x = a.left() + PAD;
        let cw = a.font.cell_width();
        let draw = |a: &App| {
            let mut grid = Grid {
                cw,
                ..Default::default()
            };
            terminal(a, &mut grid);
            status_bar(a, &mut grid);
            grid
        };
        let before = draw(&a);
        assert!(a.update_hover(Target::Screen, x + cw, TOP + 1));
        let hover = draw(&a);
        let visible: Vec<_> = hover.glyphs.iter().filter(|g| g.1 == TOP).collect();
        assert_eq!(
            visible.iter().map(|g| g.4.as_str()).collect::<String>(),
            "xIssue#94y"
        );
        for glyph in visible {
            let inside = (x + cw..x + 10 * cw).contains(&glyph.0);
            assert_eq!(
                glyph.3,
                if inside {
                    a.colors().accent
                } else {
                    a.colors().fg
                }
            );
        }
        assert!(
            hover
                .rects
                .iter()
                .any(|r| r.0 == x + cw && r.2 == 9 * cw && r.3 == 1)
        );
        assert!(hover.glyphs.iter().any(|g| g.4 == "https://example.com/94"));
        assert!(a.update_hover(Target::None, 0, 0));
        assert_eq!(draw(&a).glyphs, before.glyphs);
    }

    #[test]
    fn status_bar_names_the_target_command_only_while_it_is_selected() {
        use crate::{app::Part, language::Choice};
        let mut a = crate::app::tests::app();
        a.width = 1280;
        for name in ["one", "two"] {
            a.tab_mut().term.feed(
                format!(
                    "\x1b]133;A\x07> \x1b]133;B\x07{name}\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let texts = |a: &App| {
            let mut grid = Grid::default();
            status_bar(a, &mut grid);
            grid.glyphs.sort_by_key(|g| g.0);
            grid.glyphs.into_iter().map(|g| g.4).collect::<Vec<_>>()
        };
        let (cols, rows) = a.size();
        let size = format!("{cols} × {rows}");
        for (language, selected, [command, output, filter]) in [
            (
                Choice::English,
                "Selected command",
                ["Copy command", "Copy output", "Filter"],
            ),
            (
                Choice::Japanese,
                "選択したコマンド",
                ["コマンドをコピー", "出力をコピー", "フィルタ"],
            ),
        ] {
            language.apply();
            for deselect in [App::escape, |a: &mut App| a.write("x")] {
                assert_eq!(texts(&a), [size.as_str(), command, output, filter]);
                assert_eq!(a.copy_part(Part::Command), "> two");
                a.click(a.left() + PAD, TOP);
                assert_eq!(texts(&a), [selected, &size, command, output, filter]);
                assert_eq!(a.copy_part(Part::Command), "> one");
                assert!(deselect(&mut a));
            }
            assert_eq!(texts(&a), [size.as_str(), command, output, filter]);
        }
    }

    #[test]
    fn the_end_of_the_shell_is_named_beside_the_command_actions() {
        use crate::{app::tests::connect_output, language::Choice, shell::Output};
        let mut a = crate::app::tests::app();
        a.width = 1280;
        let tx = connect_output(a.tab_mut());
        for mark in ["A", "D;0\x07\x1b]133;A"] {
            let run = format!("\x1b]133;{mark}\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07ok\r\n");
            tx.send(Output::from_bytes(run.as_bytes())).unwrap();
        }
        tx.send(Output::End("Exit 1".into())).unwrap();
        a.sync_output();
        // The labels from left to right, and the color of the dot before the first one.
        let bar = |a: &App| {
            let mut grid = Grid::default();
            status_bar(a, &mut grid);
            grid.glyphs.sort_by_key(|g| g.0);
            let dot = (grid.glyphs[0].0 - 15, a.height - BOTTOM + 13);
            let dot = grid.rects.iter().find(|r| (r.0, r.1) == dot);
            let labels: Vec<_> = grid.glyphs.into_iter().map(|g| g.4).collect();
            (labels.join(" | "), dot.map(|dot| dot.4))
        };
        let dot = Some(a.colors().warning);
        let (cols, rows) = a.size();
        let size = format!("{cols} × {rows}");
        for (language, exit, selected, copy, actions) in [
            (
                Choice::English,
                "Exit 1",
                "Selected command",
                "Copy results",
                "Copy command | Copy output | Filter",
            ),
            (
                Choice::Japanese,
                "終了 1",
                "選択したコマンド",
                "結果をコピー",
                "コマンドをコピー | 出力をコピー | フィルタ",
            ),
        ] {
            language.apply();
            assert_eq!(bar(&a), (format!("{exit} | {size} | {actions}"), dot));
            a.click(a.left() + PAD, TOP);
            let expected = format!("{exit} | {selected} | {size} | {actions}");
            assert_eq!(bar(&a), (expected, dot));
            a.toggle_filter();
            assert_eq!(bar(&a), (format!("{exit} | {size} | {copy}"), dot));
            a.toggle_filter();
        }
    }

    #[test]
    fn a_tab_without_commands_names_the_exit_in_place_of_its_title() {
        let mut a = crate::app::tests::app();
        a.width = 1280;
        a.tab_mut().term.feed(&b"line\r\n".repeat(60));
        let labels = |a: &App| {
            let mut grid = Grid::default();
            status_bar(a, &mut grid);
            grid.glyphs.sort_by_key(|g| g.0);
            let labels: Vec<_> = grid.glyphs.into_iter().map(|g| g.4).collect();
            labels.join(" | ")
        };
        let (cols, rows) = a.size();
        let size = format!("{cols} × {rows}");
        for (status, label) in [
            (None, "test"),
            (Some("Exit 7"), "終了 7"),
            (Some("Exited"), "終了"),
            (Some("Cancelled"), "中止"),
            (Some("cannot start"), "cannot start"),
        ] {
            a.tab_mut().status = status.map(String::from);
            assert_eq!(labels(&a), format!("{label} | UTF-8 | {size}"));
            a.scroll(false, 30);
            assert_eq!(labels(&a), format!("{size} | 最新へ"));
            a.scroll(false, -30);
        }
    }

    #[test]
    fn the_exit_comes_before_the_repository_and_the_size_in_a_narrow_bar() {
        use crate::{changes::Repository, language::Choice, shell::Output};
        let reason = "端末から読み取れません。".repeat(9);
        for (n, status) in (0..4).flat_map(|n| ["Exit 1", "Exit 70000", &reason].map(|s| (n, s))) {
            let em = [14, 18][n / 2];
            let measure = move |text: &str| -> i32 {
                let width = |c: char| if c.is_ascii() { em * 3 / 5 } else { em };
                text.chars().map(width).sum()
            };
            [Choice::English, Choice::Japanese][n % 2].apply();
            let mut a = crate::app::tests::app();
            a.font.size = em;
            let tx = crate::app::tests::connect_output(a.tab_mut());
            let output = format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07{}",
                "line\r\n".repeat(60)
            );
            tx.send(Output::from_bytes(output.as_bytes())).unwrap();
            tx.send(Output::End(status.into())).unwrap();
            a.sync_output();
            // A long reason is cut like the title of a running shell.
            let needed = (15 + measure(&a.tab().exit_label().unwrap())).min(78);
            for n in 0..8 {
                let [repo, reading, sidebar] = [1, 2, 4].map(|bit| n & bit != 0);
                a.sidebar = sidebar;
                a.scroll(false, if reading { 30 } else { -i32::MAX });
                a.changes.value = repo.then(|| Repository {
                    name: "repository".into(),
                    host: Some("github.com".into()),
                    branch: "feature/status".into(),
                    changes: None,
                });
                for width in 580..1300 {
                    a.width = width;
                    let mut grid = Grid {
                        measure: Some(Box::new(move |_, text| measure(text))),
                        ..Default::default()
                    };
                    status_bar(&a, &mut grid);
                    let dots = grid.rects.iter().filter(|r| (r.2, r.3) == (7, 7));
                    let mut spans: Vec<_> = dots.map(|r| (r.0, r.0 + 7, "dot")).collect();
                    let shown = spans.len() == 1;
                    spans.extend(grid.icons.iter().map(|i| (i.0, i.0 + 16, "icon")));
                    let texts = grid.glyphs.iter();
                    spans.extend(texts.map(|g| (g.0, g.0 + measure(&g.4), g.4.as_str())));
                    spans.sort();
                    let context = format!("{em} {repo} {reading} {sidebar} {width} {spans:?}");
                    assert!(spans.windows(2).all(|s| s[0].1 <= s[1].0), "{context}");
                    let actions = a.status_actions().map(|(x, ..)| x).min().unwrap();
                    let room = actions - 6 - a.left() - PAD;
                    assert_eq!(shown, room >= needed, "{context}");
                    // The default font leaves room for a short code even in the smallest window.
                    assert!(shown || reading || em > 14 || needed == 78, "{context}");
                }
            }
        }
    }

    #[test]
    fn the_exit_code_colors_the_line_of_the_last_command() {
        use crate::{app::tests::connect_output, shell::Output};
        for (status, failed) in [("Exit 1", true), ("Exit 0", false), ("Exited", false)] {
            let mut a = crate::app::tests::app();
            let tx = connect_output(a.tab_mut());
            tx.send(Output::from_bytes(
                b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo",
            ))
            .unwrap();
            tx.send(Output::End(status.into())).unwrap();
            a.sync_output();
            let mut grid = Grid::default();
            terminal_rows(&a, &mut grid, 0..a.tab().term.rows());
            let guides = grid
                .rects
                .iter()
                .filter(|r| (r.0, r.2) == (a.left() + 6, 2));
            let ink = if failed {
                a.colors().negative
            } else {
                a.colors().guide
            };
            // The command and its output. The line about the exit belongs to neither.
            let expected = [0, 1, 2].map(|row| (TOP + row * a.font.line_height(), ink));
            assert_eq!(guides.map(|r| (r.1, r.4)).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn ascii_grid_draw_count() {
        let mut a = crate::app::tests::app();
        let t = &mut a.spaces[0].tabs[1].term;
        *t = hayatty_vt::Terminal::new(120, 40, Default::default());
        t.feed(&[b'x'; 120 * 40]);
        let mut fallback = Grid::default();
        terminal(&a, &mut fallback);
        let mut c = Grid {
            cw: a.font.cell_width(),
            ..Default::default()
        };
        terminal(&a, &mut c);
        assert_eq!(fallback.calls, 4800);
        assert_eq!(c.calls, 40);
        assert_eq!(c.glyphs, fallback.glyphs);
    }

    #[test]
    fn italic_weight_resets_and_cell_positions_survive_selection_and_history() {
        use Font::*;
        let mut app = crate::app::tests::app();
        let t = &mut app.spaces[0].tabs[1].term;
        *t = hayatty_vt::Terminal::new(48, 3, Default::default());
        t.feed(
            "\x1b[3mIf\x1b[23mN\x1b[1;3m太字\x1b[22m日e\u{301}\x1b[1mB\x1b[23mC\x1b[3mD\x1b[0mZ"
                .as_bytes(),
        );
        let check = |app: &mut App| {
            app.selection = Some(crate::app::Selection::Drag((0, 1), (0, 7)));
            for cw in [0, app.font.cell_width()] {
                let mut grid = Grid {
                    cw,
                    ..Default::default()
                };
                terminal_rows(app, &mut grid, 0..1);
                let expected = [
                    (0, Italic, "I"),
                    (1, Italic, "f"),
                    (2, Mono, "N"),
                    (3, BoldItalic, "太"),
                    (5, BoldItalic, "字"),
                    (7, Italic, "日"),
                    (9, Italic, "e\u{301}"),
                    (10, BoldItalic, "B"),
                    (11, Bold, "C"),
                    (12, BoldItalic, "D"),
                    (13, Mono, "Z"),
                ];
                assert_eq!(grid.glyphs.len(), expected.len());
                for ((x, y, index, _, text), (col, font, label)) in grid.glyphs.iter().zip(expected)
                {
                    assert_eq!(
                        (*x, *y),
                        (app.left() + PAD + col * app.font.cell_width(), TOP)
                    );
                    assert_eq!((*index, text.as_str()), (font as usize, label));
                }
            }
        };
        check(&mut app);
        app.tab_mut().term.feed(b"\r\n\r\n\r\n");
        app.scroll(false, 1);
        check(&mut app);
    }

    #[test]
    fn wide_grid_keeps_cell_origins_across_style_selection_and_history() {
        let mut a = crate::app::tests::app();
        let t = &mut a.spaces[0].tabs[1].term;
        *t = hayatty_vt::Terminal::new(280, 3, Default::default());
        t.feed("日本語漢字列\x1b[1;4m東京\x1b[0mか\u{3099}。𠮷ＡＢ".as_bytes());
        let check = |a: &mut App| {
            a.selection = Some(crate::app::Selection::Drag((0, 4), (0, 8)));
            let mut grid = Grid {
                cw: a.font.cell_width(),
                ..Default::default()
            };
            terminal(a, &mut grid);
            assert_eq!(grid.calls, 7);
            for (i, g) in grid.glyphs.iter().enumerate() {
                assert_eq!(g.0, a.left() + PAD + i as i32 * 2 * grid.cw);
            }
            assert_eq!(grid.glyphs[6].2, Font::Bold as usize);
            assert_eq!(grid.glyphs[8].4, "が");
            assert_eq!(grid.glyphs[10].4, "𠮷");
            assert!(
                grid.rects
                    .iter()
                    .any(|r| r.2 == 4 * grid.cw && r.4 == a.colors().selection)
            );
        };
        check(&mut a);
        a.spaces[0].tabs[1].term.feed(b"\r\n\r\n\r\n");
        a.scroll(false, 1);
        check(&mut a);
    }

    #[test]
    fn painting_split_kana_preserves_original_selection_and_history() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        *t = hayatty_vt::Terminal::new(24, 3, Default::default());
        t.feed("日か".as_bytes());
        t.feed("\u{3099}ハ\u{309a}本".as_bytes());
        let check = |a: &mut App| {
            a.selection = Some(crate::app::Selection::Drag((0, 2), (0, 6)));
            for cw in [0, a.font.cell_width()] {
                let mut grid = Grid {
                    cw,
                    ..Default::default()
                };
                terminal_rows(a, &mut grid, 0..1);
                assert_eq!(grid.calls, if cw == 0 { 4 } else { 3 });
                assert_eq!(grid.glyphs[1].4, "が");
                assert_eq!(grid.glyphs[2].4, "パ");
                assert_eq!(grid.glyphs[3].0, a.left() + PAD + 6 * a.font.cell_width());
            }
            assert_eq!(a.range(), Some(((0, 2), (0, 6))));
            assert_eq!(a.copy(), "か\u{3099}ハ\u{309a}");
        };
        check(&mut a);
        let original = "日か\u{3099}ハ\u{309a}本";
        assert_eq!(a.tab().term.row_text(0), original);
        a.tab_mut().term.feed(b"\r\n\r\n\r\n");
        a.scroll(false, 1);
        check(&mut a);
        assert_eq!(a.tab().history.row_text(0), original);
    }

    #[test]
    fn long_runs_split_at_capacity_without_losing_styles_or_cell_offsets() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        *t = hayatty_vt::Terminal::new(4 * MAX_RUN, 2, Default::default());
        t.feed("あ".repeat(MAX_RUN + 1).as_bytes());
        t.feed(b"\x1b[1;32m");
        t.feed(&[b'x'; MAX_RUN + 1]);
        t.feed("e\u{301}\x1b[0mZ".as_bytes());
        let cw = a.font.cell_width();
        let mut grid = Grid {
            cw,
            ..Default::default()
        };
        let mut reference = Grid::default();
        terminal(&a, &mut grid);
        terminal(&a, &mut reference);
        assert_eq!(grid.glyphs, reference.glyphs);
        assert_eq!(grid.calls, 6);
        assert_eq!(grid.glyphs[MAX_RUN + 1].2, Font::Bold as usize);
        assert_eq!(grid.glyphs[2 * MAX_RUN + 2].4, "e\u{301}");
        assert_eq!(
            grid.glyphs.last().unwrap().0,
            a.left() + PAD + (3 * MAX_RUN as i32 + 4) * cw
        );
    }

    #[test]
    fn ascii_runs_preserve_selection_styles_gaps_and_scrollback() {
        let mut a = crate::app::tests::app();
        let t = &mut a.spaces[0].tabs[1].term;
        *t = hayatty_vt::Terminal::new(48, 3, Default::default());
        t.feed("abcde\x1b[1;4;31mFg=>\x1b[0m日e\u{301} XY\x1b[8msecret\x1b[0mZ".as_bytes());
        let cw = a.font.cell_width();
        let x = a.left() + PAD;
        let draw_row = |a: &mut App| {
            a.selection = Some(crate::app::Selection::Drag((0, 2), (0, 4)));
            let mut c = Grid {
                cw,
                ..Default::default()
            };
            terminal(a, &mut c);
            let first: Vec<_> = c.glyphs.into_iter().filter(|g| g.1 == TOP).collect();
            assert_eq!(
                first.iter().map(|g| g.4.as_str()).collect::<String>(),
                "abcdeFg=>日e\u{301}XYZ"
            );
            assert_eq!(first[5].2, Font::Bold as usize);
            assert_ne!(first[5].3, first[0].3);
            assert_eq!(first[10].0, x + 11 * cw);
            assert_eq!(first[10].4, "e\u{301}");
            assert_eq!(first.last().unwrap().0, x + 21 * cw);
            assert!(c.rects.contains(&(
                x + 2 * cw,
                TOP,
                2 * cw,
                a.font.line_height(),
                a.colors().selection
            )));
            assert!(
                c.rects
                    .iter()
                    .any(|r| r.0 == x + 5 * cw && r.2 == 4 * cw && r.3 == 1)
            );
            first
        };
        let before = draw_row(&mut a);
        a.spaces[0].tabs[1].term.feed(b"\r\n1\r\n2\r\n3");
        a.scroll(false, 1);
        assert_eq!(draw_row(&mut a), before);
        let t = &mut a.spaces[0].tabs[1].term;
        t.feed(b"\r\nab\x1b[8Gcd");
        a.scroll(false, -100);
        let mut c = Grid {
            cw,
            ..Default::default()
        };
        terminal(&a, &mut c);
        assert_eq!(c.glyphs.last().unwrap().0, x + 8 * cw);
    }

    #[test]
    fn a_selection_reaches_the_right_edge_on_the_screen_and_in_the_history() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term = hayatty_vt::Terminal::new(12, 5, Default::default());
        let text = "abc\r\n\r\n日本語\r\n\x1b[3Cgap\r\nlast";
        a.tab_mut().term.feed(text.as_bytes());
        // 選択の色で塗ったセル。
        let painted = |a: &mut App| {
            a.selection = Some(crate::app::Selection::Drag((0, 5), (4, 2)));
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            let mut grid = Grid {
                cw,
                ..Default::default()
            };
            terminal(a, &mut grid);
            let color = a.colors().selection;
            let rects: Vec<_> = grid.rects.iter().filter(|r| r.4 == color).collect();
            let (left, mut cells) = (a.left() + PAD, Vec::new());
            for row in 0..5 {
                for col in 0..12 {
                    let (x, y) = (left + col * cw, TOP + row * lh);
                    let covers = |r: &&&_| matches!(***r, (l, t, w, _, _) if t == y && (l..l + w).contains(&x));
                    if rects.iter().any(|r| covers(&r)) {
                        cells.push((row, col));
                    }
                }
            }
            cells
        };
        let edge = [(0, 5..12), (1, 0..12), (2, 0..12), (3, 0..12), (4, 0..2)];
        let edge: Vec<_> = edge
            .into_iter()
            .flat_map(|(row, cols)| cols.map(move |col| (row, col)))
            .collect();
        assert_eq!(painted(&mut a), edge);
        a.tab_mut().term.feed(&b"\r\n".repeat(5));
        a.scroll(false, 5);
        assert_eq!(a.tab().history.rows.len(), 5);
        assert_eq!(painted(&mut a), edge);
    }

    #[test]
    fn history_search_caret_follows_visible_preedit_but_ime_anchor_stays_put() {
        let mut a = crate::app::tests::app();
        a.toggle_history_search();
        a.write("ab");
        let anchor = a.cursor();
        let draw = |a: &App| {
            let mut grid = Grid::default();
            a.draw_search(&mut grid);
            grid
        };
        let y = BAR + 10;
        let accent = a.colors().accent;
        for marked in ["", "へ", "へんかん"] {
            a.marked = marked.into();
            let grid = draw(&a);
            let text = grid.glyphs.iter().find(|g| g.4 == "ab").unwrap();
            let x = text.0 + grid.text_width(Font::Body, "ab");
            if !marked.is_empty() {
                assert!(
                    grid.glyphs
                        .iter()
                        .any(|g| g.0 == x && g.3 == accent && g.4 == marked)
                );
            }
            let caret = x + grid.text_width(Font::Body, marked);
            assert!(grid.rects.contains(&(caret, y, 2, 20, accent)));
            assert_eq!(a.cursor(), anchor);
        }

        a.marked = format!("{}へんかん", "あ".repeat(1000));
        let grid = draw(&a);
        let field = grid
            .rects
            .iter()
            .find(|r| r.3 == 31 && r.4 == a.colors().base)
            .unwrap();
        let preedit = grid
            .glyphs
            .iter()
            .find(|g| g.4.ends_with("へんかん"))
            .unwrap();
        let caret = preedit.0 + grid.text_width(Font::Body, &preedit.4);
        assert!(caret + 2 <= field.0 + field.2);
        assert!(grid.rects.contains(&(caret, y, 2, 20, accent)));
        assert_eq!(a.cursor(), anchor);
        a.focused = false;
        assert!(!draw(&a).rects.iter().any(|r| r.2 == 2 && r.3 == 20));
    }

    #[test]
    fn filter_title_puts_a_command_with_lines_and_tabs_on_one_line() {
        let mut a = crate::app::tests::app();
        // The screen shows a tab as blanks. The shell reports the tab itself.
        a.tab_mut().term.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07a   b\r\n> c\r\n\x1b]133;C;cmdline_url=a%09b%0Ac\x07",
        );
        a.toggle_filter();
        let filter = a.tab().filter.as_ref().unwrap();
        assert_eq!(filter.command, "a\tb\nc");
        let mut grid = Grid::default();
        filtered(&a, &mut grid, filter);
        let left = a.left() + PAD;
        let title: Vec<_> = grid
            .glyphs
            .iter()
            .filter(|g| g.1 == TOP && g.2 == Font::Mono as usize)
            .map(|g| ((g.0 - left) / a.font.cell_width(), g.4.as_str()))
            .collect();
        assert_eq!(title, [(0, ">"), (2, "a"), (4, "b"), (6, "c")]);
    }

    #[test]
    fn filter_caret_follows_preedit_and_keeps_whole_graphemes_in_view() {
        let mut a = crate::app::tests::app();
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07abc\r\n\x1b]133;D;0\x07");
        a.toggle_filter();
        a.write("ab");
        let cw = a.font.cell_width();
        let left = a.left() + PAD;
        let x = left + 9;
        let draw = |a: &App| {
            let mut grid = Grid::default();
            filtered(a, &mut grid, a.tab().filter.as_ref().unwrap());
            grid
        };
        let accent = a.colors().accent;
        let anchor = a.cursor();
        for (marked, cells) in [("", 0), ("へ", 2), ("へんかん", 8)] {
            a.marked = marked.into();
            let grid = draw(&a);
            if cells > 0 {
                assert!(
                    grid.glyphs
                        .iter()
                        .any(|g| g.0 == x + 2 * cw && g.3 == accent && g.4 == "へ")
                );
            }
            let caret = x + (2 + cells) * cw;
            assert!(grid.rects.contains(&(caret, TOP + 34, 2, 20, accent)));
            assert_eq!(a.cursor(), anchor);
        }

        // The field has six cells. The emoji and the combining mark each
        // belong to a single grapheme, just as in terminal_line.
        a.resize(left + 148 + 6 * cw, a.height);
        a.marked = format!("{}👩‍💻か\u{3099}ん", "あ".repeat(1000));
        let grid = draw(&a);
        let y = TOP + 28 + (32 - a.font.line_height()) / 2;
        let shown: Vec<_> = grid
            .glyphs
            .iter()
            .filter(|g| g.2 == Font::Mono as usize && g.1 == y)
            .map(|g| (g.0, g.4.as_str()))
            .collect();
        assert_eq!(shown, [(x, "👩‍💻"), (x + 2 * cw, "が"), (x + 4 * cw, "ん")]);
        assert!(grid.rects.contains(&(x + 6 * cw, TOP + 34, 2, 20, accent)));
        a.focused = false;
        a.marked = "へ".into();
        let grid = draw(&a);
        assert!(grid.rects.contains(&(x + 2 * cw, TOP + 34, 2, 20, accent)));
        assert!(
            grid.glyphs
                .iter()
                .any(|g| g.0 == x + 2 * cw + 2 && g.4 == "へ")
        );
    }

    #[test]
    fn filter_text_batches_wide_clusters_and_preserves_the_next_cell() {
        let a = crate::app::tests::app();
        let cw = a.font.cell_width();
        let mut grouped = Grid {
            cw,
            ..Default::default()
        };
        let mut separate = Grid::default();
        let text = format!("{}a\u{301}字\u{fe00}ｶﾅ日本語", "春".repeat(2 * MAX_RUN + 1));
        let line = |c: &mut Grid| terminal_line(&a, c, 7, 3, (1, 2), &text);
        let end = line(&mut grouped);
        assert_eq!(end, line(&mut separate));
        assert_eq!(end, 7 + (4 * MAX_RUN + 13) as i32 * cw);
        assert_eq!(grouped.glyphs, separate.glyphs);
        assert_eq!(grouped.calls, 8);
        assert_eq!(grouped.glyphs[2 * MAX_RUN + 1].4, "a\u{301}");
        assert_eq!(grouped.glyphs.last().unwrap().0, end - 2 * cw);
    }

    #[test]
    fn filter_line_composes_kana_across_run_boundaries_without_splitting_other_clusters() {
        let a = crate::app::tests::app();
        let cw = a.font.cell_width();
        let mut grouped = Grid {
            cw,
            ..Default::default()
        };
        let mut separate = Grid::default();
        let prefix = "春".repeat(MAX_RUN - 1);
        let suffix = "あ\u{3099}か\u{3099}\u{309a}か\u{3099}\u{fe00}e\u{301}";
        let source = format!("{prefix}か\u{3099}ハ\u{309a}夏{suffix}");
        let expected = format!("{prefix}がパ夏{suffix}");
        let end = terminal_line(&a, &mut grouped, 7, 3, (1, 2), &source);
        assert_eq!(
            end,
            terminal_line(&a, &mut separate, 7, 3, (1, 2), &expected)
        );
        assert_eq!(end, 7 + (2 * MAX_RUN + 11) as i32 * cw);
        assert_eq!(grouped.calls, 6);
        assert_eq!(grouped.glyphs, separate.glyphs);
        assert_eq!(grouped.glyphs[MAX_RUN + 3].4, "か\u{3099}\u{309a}");
        assert_eq!(grouped.glyphs[MAX_RUN + 4].4, "か\u{3099}\u{fe00}");
    }

    #[test]
    fn long_filter_rows_keep_the_grid_across_run_boundaries_and_combining_marks() {
        let a = crate::app::tests::app();
        let cw = a.font.cell_width();
        let text = format!("{}e\u{301}水AB", "a".repeat(2 * MAX_RUN + 1));
        let mut c = Grid {
            cw,
            ..Default::default()
        };
        let end = terminal_line(&a, &mut c, 9, 0, (1, 2), &text);
        assert_eq!(end, 9 + (2 * MAX_RUN + 6) as i32 * cw);
        assert_eq!(c.glyphs[2 * MAX_RUN + 1].4, "e\u{301}");
        assert_eq!(c.glyphs.last().unwrap().0, end - cw);
        assert_eq!(c.calls, 6);
    }

    #[test]
    fn gauge_shades_fill_each_cell_with_one_blended_color() {
        let app = crate::app::tests::app();
        let (w, h) = (app.font.cell_width(), app.font.line_height());
        let mut grid = Grid::default();
        terminal_line(&app, &mut grid, 5, 7, (0xffffff, 0), "░▒▓█");
        assert_eq!(grid.rects.len(), 4);
        for (i, color) in [0x404040, 0x808080, 0xc0c0c0, 0xffffff]
            .into_iter()
            .enumerate()
        {
            assert_eq!(grid.rects[i], (5 + i as i32 * w, 7, w, h, color));
        }
    }

    #[test]
    fn ansi_gauge_uses_the_visible_cell_background() {
        let mut app = crate::app::tests::app();
        app.spaces[0].tabs[1]
            .term
            .feed("\x1b[38;5;35m█\x1b[38;5;242;48;2;16;16;16m░░\x1b[7m░".as_bytes());
        app.selection = Some(crate::app::Selection::Drag((0, 2), (0, 3)));
        let mut grid = Grid::default();
        terminal(&app, &mut grid);
        let (w, h) = (app.font.cell_width(), app.font.line_height());
        let selected = crate::theme::mix_ratio(app.colors().selection, 0x6c6c6c, 64, 255);
        for (i, color) in [0x00af5f, 0x272727, selected, 0x555555]
            .into_iter()
            .enumerate()
        {
            let x = app.left() + PAD + i as i32 * w;
            let last = grid.rects.iter().rfind(|r| r.0 == x && r.1 == TOP);
            assert_eq!(last, Some(&(x, TOP, w, h, color)));
        }
    }

    #[derive(Default)]
    struct Cells(Vec<(i32, i32, i32, i32)>);
    impl Canvas for Cells {
        fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, _: i32, _: u32) {
            self.0.push((x, y, w, h));
        }
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {
            unreachable!()
        }
        fn text_width(&self, _: Font, _: &str) -> i32 {
            unreachable!()
        }
        fn text(&mut self, _: i32, _: i32, _: Font, _: u32, _: &str) {
            unreachable!()
        }
    }

    #[test]
    fn gauges_split_at_selection_style_and_shade_boundaries() {
        let mut a = crate::app::tests::app();
        a.tab_mut()
            .term
            .feed("███░░░░\x1b[4m░░\x1b[0m▒▓█".as_bytes());
        a.selection = Some(crate::app::Selection::Drag((0, 4), (0, 6)));
        let cw = a.font.cell_width();
        let h = a.font.line_height();
        let x = a.left() + PAD;
        let mut c = Grid {
            cw,
            ..Default::default()
        };
        terminal(&a, &mut c);
        let fg = a.colors().fg;
        let shade = |bg| crate::theme::mix_ratio(bg, fg, 64, 255);
        let cells =
            |col, width, color| c.rects.contains(&(x + col * cw, TOP, width * cw, h, color));
        assert!(cells(0, 3, fg));
        assert!(cells(3, 1, shade(a.colors().base)));
        assert!(cells(4, 2, shade(a.colors().selection)));
        assert!(cells(6, 1, shade(a.colors().base)));
        assert!(cells(7, 2, shade(a.colors().base)));
        assert!(c.rects.contains(&(x + 7 * cw, TOP + h - 3, 2 * cw, 1, fg)));
        assert!(cells(11, 1, fg));
    }

    /// 塗った面を画素に残す。`JOIN` なら、並んだ半分のブロック文字をまとめて受け取る。
    struct Pixels<const JOIN: bool> {
        width: i32,
        colors: Vec<u32>,
        /// まとめて受け取った並びの、上端とセルの数。
        runs: Vec<(i32, usize)>,
        rects: usize,
    }

    impl<const JOIN: bool> Pixels<JOIN> {
        fn of(a: &App, rows: usize) -> Self {
            let height = TOP + rows as i32 * a.font.line_height();
            let mut c = Self {
                width: a.width,
                colors: vec![0; (a.width * height) as usize],
                runs: Vec::new(),
                rects: 0,
            };
            terminal_rows(a, &mut c, 0..rows);
            c
        }
        fn fill(&mut self, [x, y, w, h]: [i32; 4], color: u32) {
            for y in y..y + h {
                let start = (y * self.width + x) as usize;
                self.colors[start..start + w as usize].fill(color);
            }
        }
    }

    impl<const JOIN: bool> Canvas for Pixels<JOIN> {
        const HALF_BLOCKS: bool = JOIN;
        fn half_blocks(&mut self, [x, y, w, h]: [i32; 4], colors: &[HalfColors]) -> bool {
            self.runs.push((y, colors.len()));
            for (x, [upper, lower]) in (x..).step_by(w as usize).zip(colors) {
                for (y, h, color) in [(y, h / 2, upper), (y + h / 2, h - h / 2, lower)] {
                    if let Some(color) = *color {
                        self.fill([x, y, w, h], color);
                    }
                }
            }
            true
        }
        fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, _: i32, color: u32) {
            self.rects += 1;
            self.fill([x, y, w, h], color);
        }
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {
            unreachable!()
        }
        fn text_width(&self, _: Font, _: &str) -> i32 {
            unreachable!()
        }
        // 隣のセルと上の行にはみ出す字形の代わり。描く順序が変わると、画素も変わる。
        fn text(&mut self, x: i32, y: i32, _: Font, color: u32, _: &str) {
            self.fill([x - 2, y - 2, 14, 14], color);
        }
    }

    // 並びをまとめても、1 セルずつ描いた画面と同じ画素になる。
    #[test]
    fn half_blocks_join_across_colors_without_changing_a_pixel() {
        let eight =
            "\x1b[31;42m▀\x1b[92;43m▄\x1b[7m▀\x1b[27;1m▄\x1b[0;38;5;99m▀\x1b[36m▄\x1b[33;41m▀▄";
        let three = "\x1b[31;42m▀▀\x1b[33m▄\x1b[34m▀";
        let mut rows = vec![
            (eight.to_owned(), vec![8]),
            (eight.repeat(7), vec![56]),
            // 色の組が 3 つまでなら、矩形で塗る。
            (three.to_owned(), vec![]),
            (format!("{three}\x1b[35m▀"), vec![5]),
            (format!("{three}{}", "\x1b[m \x1b[44m ".repeat(9)), vec![22]),
            (
                format!("{eight}█████████\x1b[45m         \x1b[m   \x1b[35m▄"),
                vec![30],
            ),
            (format!("ab日{eight}cd{eight}"), vec![8, 8]),
            // `▀` か `▄` が来るまでは、まとめない。
            (
                "\x1b[41m \x1b[42m█\x1b[43m \x1b[44m \x1b[45m ".to_owned(),
                vec![],
            ),
            // 斜体より右は、背景をすべて塗ってから文字を描く。
            (format!("\x1b[3ma\x1b[23m{eight}"), vec![]),
        ];
        rows.extend(
            [
                "a▀",
                " a▀",
                "日▀",
                "▌▀",
                "░▀",
                "─▀",
                "\x1b[2m▀",
                "\x1b[3m▀",
                "\x1b[4m▀",
                "\x1b[8m▀",
                "\x1b[9m▀",
                "\x1b[53m▀",
            ]
            .map(|end| (format!("{eight}{end}"), vec![8])),
        );
        let link = rows.len() as i32;
        rows.push((
            format!("\x1b]8;;https://example.com\x07{eight}\x1b]8;;\x07"),
            vec![8],
        ));
        let count = rows.len();
        let mut a = crate::app::tests::app();
        let _output = crate::app::tests::connect_output(a.tab_mut());
        a.focused = true;
        let text = rows.iter().map(|row| &*row.0).collect::<Vec<_>>();
        let term = &mut a.tab_mut().term;
        *term = hayatty_vt::Terminal::new(56, count, Default::default());
        // 全体を 1 つのコマンドの出力にする。
        term.feed(b"\x1b]133;A\x07\x1b]133;B\x07a\x1b]133;C\x07\r");
        term.feed(text.join("\x1b[m\r\n").as_bytes());
        // 並びの途中のセルに、ブロックのカーソルを重ねる。
        term.feed(b"\x1b[m\x1b[2 q\x1b[1;4H");
        let line = a.font.line_height();
        let runs = |a: &App, state: &str| {
            let (apart, joined) = (Pixels::<false>::of(a, count), Pixels::<true>::of(a, count));
            assert!(apart.colors == joined.colors, "{state}");
            joined.runs
        };
        let expected: Vec<_> = (TOP..)
            .step_by(line as usize)
            .zip(&rows)
            .flat_map(|(y, (_, runs))| runs.iter().map(move |&cells| (y, cells)))
            .collect();
        assert_eq!(runs(&a, "plain"), expected);
        // 選択の色は、並びを区切らない。
        a.selection = Some(crate::app::Selection::Drag((0, 3), (0, 5)));
        assert_eq!(runs(&a, "a part of a run"), expected);
        a.selection = Some(crate::app::Selection::Drag((0, 3), (count - 1, 5)));
        runs(&a, "every row");
        a.selection = None;
        a.tab_mut().selected = Some(a.tab().term.commands()[0].prompt);
        assert_eq!(runs(&a, "a command"), expected);
        a.tab_mut().selected = None;
        let (x, y) = (a.left() + PAD + 1, TOP + link * line + 1);
        assert!(a.update_hover(Target::Screen, x, y));
        assert_eq!(runs(&a, "a link"), expected[..expected.len() - 1]);
        a.update_hover(Target::None, 0, 0);
        let scroll = format!("\x1b[{count}H{}", "\r\n".repeat(count));
        a.tab_mut().term.feed(scroll.as_bytes());
        a.scroll(false, count as i32);
        assert_eq!(a.tab().history.rows.len(), count);
        assert_eq!(runs(&a, "history"), expected);
    }

    // 何も書かれていないセルは描かないので、並びもそこで分かれる。
    #[test]
    fn unwritten_cells_split_a_half_block_run() {
        let mut a = crate::app::tests::app();
        let part = "\x1b[31;42m▀\x1b[33m▀\x1b[34m▀\x1b[35m▀";
        let row = format!("{part}\x1b[2C{part}");
        a.tab_mut().term.feed(row.as_bytes());
        let c = Pixels::<true>::of(&a, 1);
        assert_eq!(c.runs, [(TOP, 4); 2]);
        assert!(c.colors == Pixels::<false>::of(&a, 1).colors);
    }

    #[test]
    fn a_half_block_run_with_few_colors_fills_equal_cells_at_once() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term.feed("\x1b[35;44m▄███▄▄▄".as_bytes());
        let c = Pixels::<true>::of(&a, 1);
        assert_eq!((c.runs.len(), c.rects), (0, 5));
        assert!(c.colors == Pixels::<false>::of(&a, 1).colors);
    }

    #[test]
    fn block_elements_fill_the_expected_parts_of_each_cell() {
        for w in 6..=14 {
            let h = 2 * w;
            let mask = |ch| {
                let mut canvas = Cells::default();
                block_element(ch, 0, 0, w, h, (1, 0), |x, y, w, h, color| {
                    canvas.rect(x, y, w, h, 0, color)
                });
                let mut pixels = vec![false; (w * h) as usize];
                for (x, y, width, height) in canvas.0 {
                    assert!(x >= 0 && y >= 0 && x + width <= w && y + height <= h);
                    for yy in y..y + height {
                        for xx in x..x + width {
                            pixels[(yy * w + xx) as usize] = true;
                        }
                    }
                }
                pixels
            };
            for ch in '▀'..='▟' {
                assert!(mask(ch).contains(&true), "{ch}");
            }
            assert!(!mask('█').contains(&false));
            for (a, b) in [
                ('▀', '▄'),
                ('▌', '▐'),
                ('▛', '▗'),
                ('▜', '▖'),
                ('▙', '▝'),
                ('▟', '▘'),
                ('▚', '▞'),
            ] {
                assert!(mask(a).iter().zip(mask(b)).all(|(x, y)| *x != y), "{a} {b}");
            }
            let left = mask('▎');
            for row in left.chunks(w as usize) {
                assert_eq!(row, &left[..w as usize]);
            }
        }
    }

    #[test]
    fn braille_runs_end_at_style_selection_and_cluster_boundaries() {
        for history in [false, true] {
            let a = braille_fixture(false, history);
            let mut grid = Grid::default();
            terminal_rows(&a, &mut grid, 0..5);
            assert_eq!(grid.braille, [32, 32, 64, 7, 42, 15, 64, 2, 2]);
            assert!(grid.glyphs.iter().any(|g| g.4 == "⠁\u{301}"));
        }
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        t.resize(400, 3);
        t.feed(vec!["⣿".repeat(400); 3].join("\r\n").as_bytes());
        let mut grid = Grid::default();
        terminal_rows(&a, &mut grid, 0..3);
        assert_eq!(grid.braille, [400; 3]);
        assert_eq!(grid.rects.len(), 400 * 8 * 3);
    }

    #[test]
    fn horizontal_rules_split_only_at_gaps_joins_colors_and_selection() {
        for history in [false, true] {
            let a = rule_fixture(false, history);
            let cw = a.font.cell_width();
            let lh = a.font.line_height();
            for (row, widths) in [&[20][..], &[18], &[9, 8], &[3, 5, 5, 7], &[3, 11, 6]]
                .into_iter()
                .enumerate()
            {
                let mut c = Grid {
                    cw,
                    ..Default::default()
                };
                terminal_rows(&a, &mut c, row..row + 1);
                let rules: Vec<_> = c
                    .rects
                    .iter()
                    .filter(|r| r.1 == TOP + row as i32 * lh + lh / 2 && r.3 == 1 && r.2 >= 2 * cw)
                    .map(|r| r.2 / cw)
                    .collect();
                assert_eq!(rules, widths, "row {row}, history {history}");
            }
        }
    }

    #[test]
    fn long_rules_use_one_rectangle_per_contiguous_span() {
        let mut a = crate::app::tests::app();
        let t = &mut a.tab_mut().term;
        t.resize(410, 3);
        t.feed(
            format!(
                "{}x\r\n╭{}╮\r\n{}\x1b[2C{}",
                "─".repeat(400),
                "─".repeat(200),
                "─".repeat(128),
                "─".repeat(140)
            )
            .as_bytes(),
        );
        let cw = a.font.cell_width();
        for history in [false, true] {
            if history {
                a.tab_mut().term.feed(b"\r\n\r\n\r\n");
                a.scroll(false, 3);
            }
            let mut c = Grid {
                cw,
                ..Default::default()
            };
            terminal_rows(&a, &mut c, 0..3);
            let widths: Vec<_> = c
                .rects
                .iter()
                .filter(|r| r.3 == 1 && r.2 >= cw)
                .map(|r| r.2 / cw)
                .collect();
            assert_eq!(widths, [400, 200, 128, 140]);
            assert!(c.glyphs.iter().any(|item| item.4 == "x"));
        }
    }

    #[test]
    fn narrow_runs_stop_at_clusters_selectors_styles_and_cell_limits() {
        let mut a = crate::app::tests::app();
        a.tab_mut().term = hayatty_vt::Terminal::new(256, 3, Default::default());
        let prefix = "éaΩ→".repeat(MAX_RUN / 4);
        a.tab_mut()
            .term
            .feed(format!("{prefix}Жоe\u{301}✓\u{fe0e}✓\u{fe0f}ギリシャ●\x1b[1m✓").as_bytes());
        let mut grid = Grid::default();
        terminal_rows(&a, &mut grid, 0..1);
        assert_eq!(grid.narrow, [prefix, "Жо".into(), "●".into(), "✓".into()]);
        for cluster in ["e\u{301}", "✓\u{fe0e}", "✓\u{fe0f}"] {
            assert!(
                grid.glyphs.iter().any(|item| item.4 == cluster),
                "{cluster}"
            );
        }
    }

    #[test]
    fn braille_and_box_drawing_use_the_terminal_grid() {
        let mut app = App::empty(640, 400, Arc::new(|| {}));
        for size in 10..=24 {
            app.font.terminal_size = size;
            let (w, h) = (app.font.cell_width(), app.font.line_height());
            assert_eq!(h, 2 * w);
            let mut c = Cells::default();
            for (i, glyph) in ["┌", "─", "┐"].iter().enumerate() {
                terminal_text(&app, &mut c, i as i32 * w, 0, Font::Mono, (0, 0), glyph);
            }
            assert_eq!(c.0[0].0 + c.0[0].2, c.0[2].0);
            assert_eq!(c.0[2].0 + c.0[2].2, c.0[3].0);
            assert_eq!(c.0[1].1 + c.0[1].3, h);
            c.0.clear();
            terminal_text(&app, &mut c, 0, 0, Font::Mono, (0, 0), "⣿");
            assert_eq!(c.0.len(), 8);
            for &(x, y, dx, dy) in &c.0 {
                assert!(x >= 0 && y >= 0 && x + dx <= w && y + dy <= h);
            }
            let last = c.0[7];
            c.0.clear();
            terminal_text(&app, &mut c, 0, 0, Font::Mono, (0, 0), "⢀");
            assert_eq!(c.0, [last]);
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Picture {
        cells: [i32; 4],
        frame: (i32, i32),
        offset: (i32, i32),
        size: (i32, i32),
        /// 左上の画素の青。どの画像かを見分ける。
        mark: u8,
    }

    /// 画像を描く指示を記録する。画像のセルの文字が描かれたら失敗する。
    #[derive(Default)]
    struct Pictures(Vec<Picture>);

    impl Canvas for Pictures {
        const IMAGES: bool = true;
        fn image(&mut self, part: &ImagePart<'_>) {
            self.0.push(Picture {
                cells: part.cells,
                frame: part.frame,
                offset: part.offset,
                size: (part.bitmap.width, part.bitmap.height),
                mark: part.bitmap.pixels[0],
            });
        }
        fn text(&mut self, _: i32, _: i32, _: Font, _: u32, text: &str) {
            assert!(!text.contains(Placeholder::CHAR));
        }
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn ui_icon(&mut self, _: i32, _: i32, _: UiIcon, _: bool) {}
        fn text_width(&self, _: Font, _: &str) -> i32 {
            0
        }
    }

    impl Pictures {
        fn of(a: &App, rows: std::ops::Range<usize>) -> Vec<Picture> {
            let mut c = Self::default();
            terminal_rows(a, &mut c, rows);
            c.0
        }
    }

    /// 番号と同じ値で塗った画像を、`cols` 桁 `rows` 行の枠に置く。
    fn send_image(a: &mut App, id: u8, cols: usize, rows: usize, size: (i32, i32)) {
        let keys = format!("i={id},c={cols},r={rows},f=24,s={},v={}", size.0, size.1);
        let data = vec![id; (size.0 * size.1 * 3) as usize];
        let term = &mut a.tab_mut().term;
        term.feed(&crate::images::tests::transmit(&keys, &data));
    }

    fn put_image(a: &mut App, id: u8, cols: usize, rows: usize) {
        let cells = crate::images::tests::placeholders(id, cols, rows);
        a.tab_mut().term.feed(cells.as_bytes());
    }

    #[test]
    fn a_click_uses_the_retransmitted_image_at_physical_size() {
        use crate::shell::{Input, Output, Shell};
        fn picture(a: &mut App) -> Picture {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                a.images.get_mut().collect();
                if let Some(p) = Pictures::of(a, 0..20).pop() {
                    return p;
                }
                assert!(std::time::Instant::now() < until && a.images.borrow().waiting() > 0);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        for scale in [1., 1.25, 1.75, 2.] {
            let mut a = crate::app::tests::app();
            a.set_display_scale(scale);
            let (input, keys) = std::sync::mpsc::channel();
            let (tx, output) = std::sync::mpsc::channel();
            a.tab_mut().shell = Some(Shell::mock(input, output));
            a.tab_mut().term.feed(b"\x1b[?1049h\x1b[?1003h\x1b[?1006h");
            send_image(&mut a, 1, 12, 4, (96, 64));
            put_image(&mut a, 1, 12, 4);
            let thumbnail = picture(&mut a);
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            let (x, y) = (a.left() + PAD + 5 * cw, TOP + lh);
            let click = |a: &mut App| {
                assert!(a.mouse_down(x, y, MouseButton::Left, Default::default()));
                assert!(a.mouse_up(x, y, MouseButton::Left));
                for expected in [b"\x1b[<0;6;2M", b"\x1b[<0;6;2m"] {
                    let Input::Write(data) = keys.try_recv().unwrap() else {
                        panic!()
                    };
                    assert_eq!(data.as_slice(), expected);
                }
            };
            let change = |a: &mut App, cols, rows, w: usize, h: usize| {
                let command = crate::images::tests::transmit(
                    &format!("i=1,c={cols},r={rows},s={w},v={h},f=24"),
                    &vec![1; w * h * 3],
                );
                let cells = crate::images::tests::placeholders(1, cols, rows);
                let data = [b"\x1b[H\x1b[J".as_slice(), &command, cells.as_bytes()].concat();
                tx.send(Output::from_bytes(&data)).unwrap();
                a.sync_output();
            };
            click(&mut a);
            assert_eq!(picture(&mut a), thumbnail);
            change(&mut a, 64, 20, 480, 320);
            let full = picture(&mut a);
            assert_eq!(full.size, (480, 320));
            assert_eq!(
                full.offset,
                (
                    ((64 * cw) as f32 * scale).round() as i32 / 2 - 240,
                    20 * a.row_grid().pixels() / 2 - 160
                )
            );
            click(&mut a);
            assert_eq!(picture(&mut a), full);
            change(&mut a, 12, 4, 96, 64);
            assert_eq!(picture(&mut a), thumbnail);
            assert!(a.tab().image_click.is_none());
            click(&mut a);
            change(&mut a, 24, 12, 768, 256);
            let fitted = picture(&mut a);
            let width = ((24 * cw) as f32 * scale).round() as i32;
            assert_eq!(fitted.size, (width, width / 3));
            tx.send(Output::from_bytes(b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\"))
                .unwrap();
            a.sync_output();
            assert!(a.tab().image_click.is_none());
            assert!(Pictures::of(&a, 0..20).is_empty());
        }
    }

    #[test]
    fn painting_some_rows_also_releases_the_pixels_of_unseen_images() {
        let mut a = crate::app::tests::app();
        a.set_display_scale(2.);
        a.resize(1600, 900);
        let (cols, rows) = (a.tab().term.cols() - 1, 20);
        assert!(a.tab().term.rows() > rows + 3);
        for id in 1..=5 {
            send_image(&mut a, id, cols, rows, (16, 4));
        }
        // 下の行に、ずっと見えている小さな画像がある。
        send_image(&mut a, 9, 2, 1, (2, 1));
        a.tab_mut()
            .term
            .feed(format!("\x1b[{};1H", rows + 2).as_bytes());
        put_image(&mut a, 9, 2, 1);
        let small = rows + 1..rows + 2;
        assert_eq!(Pictures::of(&a, small.clone()).len(), 1);
        let mut held = Vec::new();
        // 上の行を書き直し、届いてある画像を 1 枚ずつ見せる。画面の全体は描かない。
        for id in 1..=5 {
            a.tab_mut().term.feed(b"\x1b[H");
            put_image(&mut a, id, cols, rows);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while Pictures::of(&a, 0..rows).is_empty() {
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(std::time::Duration::from_millis(2));
                a.images.get_mut().collect();
            }
            assert!(!a.images.borrow().crowded(), "{id}");
            held.push(a.images.borrow().bytes());
            // 描かなかった行に見えている画像は、復号し直さずに描ける。
            assert_eq!(Pictures::of(&a, small.clone()).len(), 1, "{id}");
        }
        // 5 枚を全部持つと、見えない 4 枚で 16 MiB を超える。
        assert!(4 * held[0] > 16 << 20, "{held:?}");
        assert!(held[4] <= held[0] + (16 << 20), "{held:?}");
    }

    #[test]
    fn an_unrelated_image_uses_its_requested_frame() {
        let mut a = crate::app::tests::app();
        let tx = crate::app::tests::connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"\x1b[?1000h");
        send_image(&mut a, 3, 8, 2, (2, 1));
        put_image(&mut a, 3, 8, 2);
        let x = a.left() + PAD;
        assert!(!a.mouse_down(
            x,
            TOP,
            MouseButton::Left,
            MouseModifiers {
                local: true,
                ..Default::default()
            }
        ));
        assert!(a.tab().image_click.is_none());
        assert!(a.mouse_down(x, TOP, MouseButton::Left, Default::default()));
        assert!(a.mouse_up(x, TOP, MouseButton::Left));
        let unrelated = crate::images::tests::transmit("i=4,c=16,r=4,f=24,s=2,v=1", &[0; 6]);
        tx.send(crate::shell::Output::from_bytes(&unrelated))
            .unwrap();
        a.sync_output();
        a.tab_mut().term.feed(b"\x1b[H\x1b[J");
        put_image(&mut a, 4, 16, 4);
        assert!(Pictures::of(&a, 0..20)[0].size.0 > 2);
    }

    #[test]
    fn image_cells_join_into_rectangles_without_moving_the_image() {
        let mut a = crate::app::tests::app();
        let (cw, lh) = (a.font.cell_width(), a.font.line_height());
        let x = |a: &App, col: i32| a.left() + PAD + col * cw;
        let y = |row: i32| TOP + row * lh;
        send_image(&mut a, 1, 4, 3, (4 * cw, 3 * lh));
        // 縦長の画像は、枠の中央に置く。
        send_image(&mut a, 2, 4, 3, (cw, 3 * lh));
        for (id, col) in [(1, 6), (2, 10)] {
            a.tab_mut().term.feed(format!("\x1b[3;{col}H").as_bytes());
            put_image(&mut a, id, 4, 3);
        }
        let first = Picture {
            cells: [x(&a, 5), y(2), 4 * cw, 3 * lh],
            frame: (x(&a, 5), y(2)),
            offset: (0, 0),
            size: (4 * cw, 3 * lh),
            mark: 1,
        };
        let second = Picture {
            cells: [x(&a, 9), y(2), 4 * cw, 3 * lh],
            frame: (x(&a, 9), y(2)),
            offset: (3 * cw / 2, 0),
            size: (cw, 3 * lh),
            mark: 2,
        };
        assert_eq!(Pictures::of(&a, 0..20), [first, second]);
        // 1 行だけを描いても、枠の位置は変わらない。
        for row in 2..5 {
            let cells = |p: Picture| Picture {
                cells: [p.cells[0], y(row as i32), p.cells[2], lh],
                ..p
            };
            assert_eq!(Pictures::of(&a, row..row + 1), [first, second].map(cells));
        }
        assert_eq!(Pictures::of(&a, 5..20), []);

        // 上から文字を書いたセルには描かない。
        a.tab_mut().term.feed(b"\x1b[4;7HX");
        let part = |col, row, cols, rows| Picture {
            cells: [x(&a, col), y(row), cols * cw, rows * lh],
            ..first
        };
        assert_eq!(
            Pictures::of(&a, 0..20),
            [
                part(5, 2, 4, 1),
                second,
                part(5, 3, 1, 1),
                part(7, 3, 2, 1),
                part(5, 4, 4, 1),
            ]
        );

        // 倍率を変えると、画素の数だけが変わる。
        a.set_display_scale(2.0);
        let scaled = Pictures::of(&a, 4..5);
        assert_eq!(scaled[0].size, (8 * cw, 6 * lh));
        assert_eq!(scaled[0].frame, first.frame);
        assert_eq!(scaled[1].offset, (3 * cw, 0));
    }

    #[test]
    fn images_scroll_into_history_with_their_cells() {
        let mut a = crate::app::tests::app();
        let (cw, lh) = (a.font.cell_width(), a.font.line_height());
        send_image(&mut a, 7, 4, 3, (4 * cw, 3 * lh));
        a.tab_mut().term.feed(b"top\r\n");
        put_image(&mut a, 7, 4, 3);
        a.tab_mut().term.feed(b"\r\n");
        a.tab_mut().term.feed(&b"line\r\n".repeat(40));
        assert_eq!(Pictures::of(&a, 0..20), []);
        a.scroll(false, i32::MAX);
        let at_top = Pictures::of(&a, 0..20);
        assert_eq!(at_top.len(), 1);
        assert_eq!(at_top[0].cells[1..], [TOP + lh, 4 * cw, 3 * lh]);
        // 上の 1 行が隠れたら、残りの 2 行に画像の続きを描く。
        a.scroll(false, -2);
        let moved = Pictures::of(&a, 0..20);
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].cells[1..], [TOP, 4 * cw, 2 * lh]);
        assert_eq!(moved[0].frame.1, TOP - lh);
        // 履歴と表示中の行にまたがっても 1 つにまとまる。
        a.scroll(false, i32::MIN);
        a.tab_mut().term.feed(b"\x1b[H\x1b[J");
        put_image(&mut a, 7, 4, 3);
        a.tab_mut().term.feed(b"\x1b[20;1H\r\n\r\n");
        a.scroll(false, 1);
        assert_eq!(a.tab().history.rows.len(), 1);
        let split = Pictures::of(&a, 0..20);
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].cells[1..], [TOP, 4 * cw, 2 * lh]);
    }

    #[test]
    fn terminals_without_images_only_leave_the_cells_blank() {
        let mut a = crate::app::tests::app();
        put_image(&mut a, 3, 4, 2);
        assert_eq!(Pictures::of(&a, 0..20), []);
        assert!(a.images.borrow().is_empty());
        // 別の番号の画像があっても描かない。
        send_image(&mut a, 4, 4, 2, (4, 4));
        assert_eq!(Pictures::of(&a, 0..20), []);
        assert!(a.images.borrow().is_empty());
        send_image(&mut a, 3, 4, 2, (4, 4));
        assert_eq!(Pictures::of(&a, 0..20).len(), 1);
        assert!(!a.images.borrow().is_empty());
        // 端末が画像を捨てたら、次に全体を描いたときに画素も捨てる。
        a.tab_mut().term.feed(b"\x1bc");
        assert_eq!(Pictures::of(&a, 0..20), []);
        assert!(a.images.borrow().is_empty());
    }

    #[test]
    fn a_held_frame_keeps_the_images_it_was_drawn_with() {
        use crate::{app::tests::connect_output, images::tests::transmit, shell::Output};
        let mut a = crate::app::tests::app();
        let tx = connect_output(a.tab_mut());
        send_image(&mut a, 5, 4, 2, (4, 4));
        put_image(&mut a, 5, 4, 2);
        let mark = |a: &App| Pictures::of(a, 0..20)[0].mark;
        assert_eq!(mark(&a), 5);
        let image = |blue: u8| transmit("i=5,c=4,r=2,f=24,s=1,v=1", &[0, 0, blue]);
        let feed = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.sync_output();
        };
        feed(&mut a, &[b"\x1b[?2026h".as_slice(), &image(9)].concat());
        assert!(a.holding_frame());
        assert_eq!(mark(&a), 5);
        feed(&mut a, b"\x1b[?2026l");
        assert_eq!(mark(&a), 9);
    }
}
