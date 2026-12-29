use super::{App, SearchAction, Target};
use crate::{
    app::BAR,
    paint::{Canvas, Font},
};
use unicode_segmentation::UnicodeSegmentation;

// Fit the tail so typing and the IME preedit stay visible. A query is capped
// at 512 bytes, but the composed text is controlled by the input method.
fn tail<'a>(c: &impl Canvas, text: &'a str, width: i32) -> (&'a str, i32) {
    if width <= 0 || text.is_empty() {
        return ("", 0);
    }
    if text.len() <= 512 {
        let measured = c.text_width(Font::Body, text);
        if measured <= width {
            return (text, measured);
        }
    }
    let mut start = text.len();
    let mut remaining = width;
    for (i, grapheme) in text.grapheme_indices(true).rev() {
        remaining -= c.text_width(Font::Body, grapheme).max(1);
        if remaining < 0 {
            break;
        }
        start = i;
    }
    // Shaping can change the width of adjacent glyphs. Measure the same
    // run that we draw before placing the caret or fitting the query.
    for (i, _) in text[start..].grapheme_indices(true) {
        let shown = &text[start + i..];
        let measured = c.text_width(Font::Body, shown);
        if measured <= width {
            return (shown, measured);
        }
    }
    ("", 0)
}

impl App {
    fn search_buttons(&self) -> impl Iterator<Item = (i32, i32, SearchAction, &'static str)> {
        let right = self.width - 6;
        let kana = self.search.as_ref().is_some_and(|s| s.kana);
        [
            (
                right - 158,
                62,
                SearchAction::Kana,
                if kana {
                    tr!("あ=ア", "Kana =")
                } else {
                    tr!("あ≠ア", "Kana ≠")
                },
            ),
            (right - 96, 32, SearchAction::Previous, "↑"),
            (right - 64, 32, SearchAction::Next, "↓"),
            (right - 32, 32, SearchAction::Close, "×"),
        ]
        .into_iter()
        .filter(move |(x, ..)| *x >= self.left() + 40)
    }

    pub(in crate::app) fn search_target(&self, x: i32) -> Target {
        let button = self
            .search_buttons()
            .find(|(left, width, ..)| (*left..*left + *width).contains(&x));
        Target::Search(button.map_or(SearchAction::Field, |(_, _, action, _)| action))
    }

    fn search_bounds(&self) -> (i32, i32) {
        let right = self.search_buttons().next().map_or(self.width, |b| b.0) - 8;
        let left = self.left() + if right - self.left() >= 156 { 88 } else { 10 };
        (left, right.max(left))
    }

    pub(in crate::app) fn search_cursor(&self) -> Option<(i32, i32)> {
        let search = self.search.as_ref()?;
        let (left, right) = self.search_bounds();
        let cells: i32 = search
            .query
            .chars()
            .map(|c| i32::from(hayatty_vt::width::char_width(c)))
            .sum();
        Some(((left + cells * self.font.cell_width()).min(right), BAR + 10))
    }

    pub(crate) fn draw_search(&self, c: &mut impl Canvas) {
        let Some(search) = &self.search else { return };
        let ui = self.colors();
        let y = BAR + 10;
        let (left, right) = self.search_bounds();
        if left - self.left() > 10 {
            let (label, ink) = if search.pending() {
                (tr!("検索中…", "Finding…"), ui.muted)
            } else if search.hit.is_none() && !search.query.is_empty() {
                (tr!("該当なし", "No match"), ui.negative)
            } else {
                (tr!("履歴検索", "Find"), ui.accent)
            };
            c.text(self.left() + 10, y, Font::Body, ink, label);
        }
        c.rect(left - 5, BAR + 5, right - left + 10, 31, 5, ui.base);
        let (marked, marked_width) = tail(c, &self.marked, right - left);
        let (query, query_width) = if marked.len() == self.marked.len() {
            tail(c, &search.query, right - left - marked_width)
        } else {
            ("", 0)
        };
        c.text(left, y, Font::Body, ui.fg, query);
        let x = left + query_width;
        if !marked.is_empty() {
            c.text(x, y, Font::Body, ui.accent, marked);
        }
        c.field_caret(x + marked_width, y);
        if self.focused {
            c.rect(x + marked_width, y, 2, 20, 0, ui.accent);
        }
        for (x, width, action, label) in self.search_buttons() {
            let selected = action == SearchAction::Kana && search.kana;
            let hover = self.hover == Target::Search(action);
            let (fill, ink) = ui.button(
                selected || hover,
                ui.hover,
                if selected { ui.accent } else { ui.fg },
            );
            if hover || ui.highlight_text().is_some() {
                c.rect(x, BAR + 5, width, 31, 5, fill);
            }
            let offset = (width - c.text_width(Font::Body, label)) / 2;
            c.text(x + offset, y, Font::Body, ink, label);
        }
    }
}
