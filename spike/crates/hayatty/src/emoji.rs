//! Workspace emoji picker. Both platforms use their native color fonts.
use crate::{
    language::Label,
    paint::{Canvas, Font},
    theme::Theme,
};
use std::rc::Rc;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

#[cfg(any(windows, test))]
pub(crate) mod font;

include!("emoji_normalize.rs");
const KEYWORDS: &str = include_str!(concat!(env!("OUT_DIR"), "/emoji_keywords.tsv"));
const GROUPS: &[&str] = include!(concat!(env!("OUT_DIR"), "/emoji_groups.rs"));
const WIDTH: i32 = 502;
const HEIGHT: i32 = 350;
const COLS: usize = 11;
const PAGE: usize = COLS * 5;
const STEP: i32 = 42;
/// 描画した絵文字の画像を残す枚数。端末の出力だけで増え続けないようにする。
#[cfg(any(windows, test))]
pub(crate) const IMAGES: usize = 64;
/// 一覧の表示中に残す枚数。一覧だけで分類と 1 ページの 64 枚が並び、ポインターや選択で背景の
/// 違う数枚が加わる。後ろの端末やサイドバーの絵文字も同じ所に入る。
#[cfg(any(windows, test))]
pub(crate) const PICKER_IMAGES: usize = 160;
const TOP: i32 = 93;
// Where the category name starts, and where the numbers beside it end.
const NAME: i32 = 118;
const RANGE: i32 = 304;
pub(crate) const CATEGORIES: [(&str, Label); 9] = [
    ("😀", label!("表情", "Smileys")),
    ("👋", label!("人物", "People")),
    ("🐾", label!("自然", "Nature")),
    ("🍙", label!("食事", "Food")),
    ("🚗", label!("旅行", "Travel")),
    ("⚽", label!("趣味", "Activity")),
    ("💡", label!("道具", "Objects")),
    ("💜", label!("記号", "Symbols")),
    ("🏁", label!("旗", "Flags")),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    Clear,
    Category(usize),
    Glyph(usize),
    Prev,
    Next,
    Back,
}

pub struct Picker {
    category: usize,
    index: usize,
    first: usize,
    pub query: String,
    // The font on this computer has no glyph for these.
    missing: Rc<[char]>,
    values: Vec<&'static str>,
}

fn offered<'a>(glyphs: &'a str, missing: &[char]) -> impl Iterator<Item = &'a str> {
    glyphs
        .split_ascii_whitespace()
        .filter(move |glyph| !glyph.contains(missing))
}

fn normalize_query(text: &str) -> String {
    let halfwidth = |ch| matches!(ch, 'ｦ'..='ﾟ');
    let skin_tone = |ch| matches!(ch, '\u{1f3fb}'..='\u{1f3ff}');
    if !text.contains(|ch| halfwidth(ch) || skin_tone(ch)) {
        return normalize(text);
    }
    // 濁点・半濁点は直前の半角カナとまとめて変換する。™ や ‼ には NFKC をかけない。
    let mut plain = String::with_capacity(text.len());
    for part in text.graphemes(true) {
        if part.starts_with(halfwidth) {
            plain.extend(part.nfkc());
        } else {
            plain.push_str(part);
        }
    }
    plain.retain(|ch| !skin_tone(ch));
    normalize(&plain)
}

impl Picker {
    pub fn new(current: &str) -> Self {
        // The list knows newer emoji than the font may have. Every opening checks
        // for a font update, which makes them available.
        #[cfg(windows)]
        let missing = font::missing();
        #[cfg(not(windows))]
        let missing = [];
        Self::without(current, missing)
    }
    fn without(current: &str, missing: impl Into<Rc<[char]>>) -> Self {
        let mut p = Self {
            category: 0,
            index: 0,
            first: 0,
            query: String::new(),
            missing: missing.into(),
            values: Vec::new(),
        };
        if !current.is_empty() {
            for (category, glyphs) in GROUPS.iter().enumerate() {
                if let Some(index) = offered(glyphs, &p.missing).position(|s| s == current) {
                    p.category = category;
                    p.index = index;
                    p.first = index / PAGE * PAGE;
                    break;
                }
            }
        }
        p.values.extend(offered(GROUPS[p.category], &p.missing));
        p
    }
    fn values(&self) -> &[&'static str] {
        &self.values
    }
    fn refresh(&mut self) {
        self.index = 0;
        self.first = 0;
        self.values.clear();
        let q = normalize_query(self.query.trim());
        if q.is_empty() {
            self.values
                .extend(offered(GROUPS[self.category], &self.missing));
            return;
        }
        let code = q.strip_prefix(':').filter(|s| !s.is_empty());
        if let Some(name) = code
            .and_then(|s| s.strip_suffix(':'))
            .filter(|s| !s.is_empty())
        {
            self.search(name);
            return;
        }
        // :) や :D などの顔文字を優先し、一致しなければ入力途中のショートコードを探す。
        self.search(&q);
        if self.values.is_empty()
            && let Some(name) = code
        {
            self.search(name);
        }
    }
    fn search(&mut self, q: &str) {
        // 名前とショートコード、別名、部分一致の順。候補は一つの配列で保持する。
        let mut primary = 0;
        let mut exact = 0;
        for line in KEYWORDS.lines() {
            let Some((glyph, keywords)) = line.split_once('\t') else {
                continue;
            };
            if !q
                .split_ascii_whitespace()
                .all(|word| keywords.contains(word))
                || glyph.contains(&*self.missing)
            {
                continue;
            }
            let mut fields = keywords.split('\t');
            if fields.by_ref().take(4).any(|s| s == q) {
                self.values.insert(primary, glyph);
                primary += 1;
                exact += 1;
            } else if fields.any(|s| s == q) {
                self.values.insert(exact, glyph);
                exact += 1;
            } else {
                self.values.push(glyph);
            }
        }
    }
    pub fn input(&mut self, text: &str) {
        if matches!(text, "\x08" | "\x7f") {
            if let Some((i, _)) = self.query.grapheme_indices(true).next_back() {
                self.query.truncate(i);
            }
        } else {
            let max = 48usize.saturating_sub(self.query.chars().count());
            self.query
                .extend(text.chars().filter(|c| !c.is_control()).take(max));
        }
        self.refresh();
    }
    pub fn clear(&mut self) {
        self.query.clear();
        self.refresh();
    }
    fn start(&self) -> usize {
        self.first
    }
    pub fn category(&mut self, reverse: bool) {
        let n = GROUPS.len();
        self.category = (self.category + if reverse { n - 1 } else { 1 }) % n;
        self.clear();
    }
    pub fn step(&mut self, dx: isize, dy: isize) {
        self.index = self
            .index
            .saturating_add_signed(dx + dy * COLS as isize)
            .min(self.values().len().saturating_sub(1));
        if self.index < self.first {
            self.first = self.index / COLS * COLS;
        } else if self.index >= self.first + PAGE {
            self.first = self.index / COLS * COLS + COLS - PAGE;
        }
    }
    /// 表示する行が変わったら true を返す。
    pub fn scroll(&mut self, lines: i32) -> bool {
        let last_row = self.values.len().saturating_sub(PAGE).div_ceil(COLS);
        let first = (self.first / COLS)
            .saturating_add_signed(-(lines as isize))
            .min(last_row)
            * COLS;
        if first == self.first {
            return false;
        }
        self.first = first;
        self.index = self.index.clamp(first, first + PAGE - 1);
        true
    }
    pub fn page(&mut self, previous: bool) {
        if previous && self.first > 0 {
            self.first = self.first.saturating_sub(PAGE);
        } else if !previous && self.first + PAGE < self.values.len() {
            self.first += PAGE;
        } else {
            return;
        }
        self.index = self.first;
    }
    pub fn current(&self) -> Option<&'static str> {
        self.values.get(self.index).copied()
    }
    pub fn choose(&mut self, item: Item) -> Option<&'static str> {
        match item {
            Item::Category(i) => {
                self.category = i;
                self.clear();
            }
            Item::Clear => self.clear(),
            Item::Glyph(i) => return self.values().get(i).copied(),
            Item::Prev => self.page(true),
            Item::Next => self.page(false),
            Item::Back => {}
        }
        None
    }
    // The numbers of the shown entries, to the right of the category name.
    fn range(&self) -> String {
        let end = (self.first + PAGE).min(self.values.len());
        format!("{}–{} / {}", self.first + 1, end, self.values.len())
    }
    /// The room left between the name of this category and the numbers.
    #[cfg(all(test, windows))]
    pub(crate) fn label_gap(&self, c: &impl Canvas) -> i32 {
        let name = CATEGORIES[self.category].1.get();
        RANGE - c.text_width(Font::Small, &self.range()) - NAME - c.text_width(Font::Body, name)
    }
    pub fn origin(w: i32, h: i32) -> (i32, i32) {
        ((w - WIDTH) / 2, (h - HEIGHT) / 2)
    }
    pub fn hit(&self, w: i32, h: i32, x: i32, y: i32) -> Option<Item> {
        let (ox, oy) = Self::origin(w, h);
        let (x, y) = (x - ox, y - oy);
        if !self.query.is_empty() && (434..482).contains(&x) && (8..46).contains(&y) {
            return Some(Item::Clear);
        }
        if self.query.trim().is_empty() && (25..475).contains(&x) && (49..87).contains(&y) {
            return Some(Item::Category(((x - 25) / 50) as usize));
        }
        if (20..482).contains(&x) && (TOP..TOP + 200).contains(&y) {
            let i = self.start() + ((y - TOP) / 40) as usize * COLS + ((x - 20) / STEP) as usize;
            return (i < self.values().len()).then_some(Item::Glyph(i));
        }
        if (302..338).contains(&y) {
            return match x {
                20..=100 => Some(Item::Back),
                322..=395 if self.start() > 0 => Some(Item::Prev),
                408..=481 if self.start() + PAGE < self.values().len() => Some(Item::Next),
                _ => None,
            };
        }
        None
    }
    pub fn draw(
        &self,
        c: &mut impl Canvas,
        ui: &Theme,
        w: i32,
        h: i32,
        hover: Option<Item>,
        marked: &str,
    ) {
        let (x, y) = Self::origin(w, h);
        c.rect(x - 1, y - 1, WIDTH + 2, HEIGHT + 2, 12, ui.border);
        c.rect(x, y, WIDTH, HEIGHT, 11, ui.panel);
        c.rect(x + 20, y + 9, 462, 36, 6, ui.accent);
        c.rect(x + 21, y + 10, 460, 34, 5, ui.side);
        let mut search = format!("{}{marked}", self.query);
        while !search.is_empty() && c.text_width(Font::Body, &search) > 393 {
            search.remove(0);
        }
        if search.is_empty() {
            c.text(
                x + 36,
                y + 16,
                Font::Body,
                ui.muted,
                tr!(
                    "絵文字を検索（いいね・ねこ・rocket）",
                    "Search emoji (like, cat, rocket)"
                ),
            );
        } else {
            c.text(x + 33, y + 16, Font::Body, ui.fg, &search);
            c.text(x + 454, y + 15, Font::Strong, ui.muted, "×");
        }
        let caret = x + 33 + c.text_width(Font::Body, &search);
        c.field_caret(caret, y + 17);
        c.rect(caret, y + 17, 1, 20, 0, ui.accent);
        if !self.query.trim().is_empty() {
            c.text(
                x + 24,
                y + 59,
                Font::Body,
                ui.muted,
                &tr_format!("検索結果  {} 件", "Results  {}", self.values.len()),
            );
            if self.values.is_empty() {
                c.text(
                    x + 98,
                    y + 177,
                    Font::Body,
                    ui.muted,
                    tr!("一致する絵文字がありません", "No matching emoji"),
                );
            }
        } else {
            c.rect(x + 22, y + 49, 456, 38, 7, ui.side);
            for (i, (icon, _)) in CATEGORIES.iter().enumerate() {
                let left = x + 25 + 50 * i as i32;
                let bg = if i == self.category {
                    ui.active
                } else if hover == Some(Item::Category(i)) {
                    ui.hover
                } else {
                    ui.side
                };
                if bg != ui.side {
                    c.rect(left + 1, y + 51, 48, 34, 6, bg);
                }
                let ink = if i == self.category {
                    ui.on_highlight(ui.fg)
                } else {
                    ui.fg
                };
                c.emoji(left + 13, y + 56, ink, bg, icon);
                if i == self.category {
                    c.rect(left + 15, y + 83, 20, 2, 1, ui.on_highlight(ui.accent));
                }
            }
            let shown = match hover {
                Some(Item::Category(i)) => i,
                _ => self.category,
            };
            c.text(
                x + NAME,
                y + 310,
                Font::Body,
                ui.fg,
                CATEGORIES[shown].1.get(),
            );
        }
        for (j, s) in self
            .values()
            .iter()
            .skip(self.start())
            .take(PAGE)
            .enumerate()
        {
            let left = x + 20 + (j % COLS) as i32 * STEP;
            let top = y + TOP + (j / COLS) as i32 * 40;
            let i = self.start() + j;
            let selected =
                self.index == i && (hover != Some(Item::Glyph(i)) || ui.highlight_text().is_some());
            let bg = if selected {
                ui.active
            } else if hover == Some(Item::Glyph(i)) {
                ui.hover
            } else {
                ui.panel
            };
            if bg != ui.panel {
                c.rect(left + 2, top + 1, 38, 38, 6, bg);
            }
            let ink = if selected {
                ui.on_highlight(ui.fg)
            } else {
                ui.fg
            };
            c.emoji(left + 9, top + 8, ink, bg, s);
        }
        if !self.values.is_empty() {
            let range = self.range();
            c.text(
                x + RANGE - c.text_width(Font::Small, &range),
                y + 312,
                Font::Small,
                ui.muted,
                &range,
            );
        }
        for (dx, item, label) in [
            (20, Item::Back, tr!("戻る", "Back")),
            (322, Item::Prev, tr!("前へ", "Prev")),
            (408, Item::Next, tr!("次へ", "Next")),
        ] {
            let enabled = self.hit(w, h, x + dx, y + 319).is_some();
            let bg = if hover == Some(item) {
                ui.hover
            } else {
                ui.line
            };
            let (bg, ink) = ui.button(
                hover == Some(item),
                bg,
                if enabled { ui.fg } else { ui.muted },
            );
            c.rect(x + dx, y + 302, 74, 36, 6, bg);
            let left = x + dx + (74 - c.text_width(Font::Body, label)) / 2;
            c.text(left, y + 309, Font::Body, ink, label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_search_handles_japanese_english_and_empty_results() {
        let mut p = Picker::without("", Vec::new());
        for (query, glyph) in [
            ("いいね", "👍"),
            ("ろけっと", "🚀"),
            ("ROCKET", "🚀"),
            ("猫", "🐱"),
            ("❤", "❤️"),
        ] {
            p.clear();
            p.input(query);
            assert!(p.values.contains(&glyph), "{query}");
        }
        p.input("zzzzz");
        p.step(1, 0);
        assert_eq!(p.current(), None);
        p.clear();
        assert_eq!(p.current(), Some("😀"));
    }
    #[test]
    fn searches_readings_nicknames_shortcodes_and_combinations() {
        let mut p = Picker::without("", Vec::new());
        for (query, glyph) in [
            ("うれしなき", "😂"),
            ("プログラマー", "👨‍💻"),
            ("かいはつしゃ", "🧑‍💻"),
            ("りょうかい", "👍"),
            ("ほのお", "🔥"),
            ("おすし", "🍣"),
            ("DEPLOY", "🚀"),
            ("：＋１：", "👍"),
            ("kitty", "🐱"),
            ("ねこ　顔", "🐱"),
            ("ねこ meow", "🐱"),
            ("  :thumbs_up:  ", "👍"),
            ("outer_space", "🚀"),
            ("笑顔", "😄"),
            (":D", "😀"),
        ] {
            p.clear();
            p.input(query);
            assert_eq!(
                p.values.iter().filter(|&&v| v == glyph).count(),
                1,
                "{query}"
            );
        }
        for (query, glyph) in [
            ("❤", "❤️"),
            ("ROCKET", "🚀"),
            ("ろけっと", "🚀"),
            (":+1:", "👍"),
            ("ねこ", "🐈"),
        ] {
            p.clear();
            p.input(query);
            assert_eq!(p.current(), Some(glyph), "{query}");
        }
        p.clear();
        p.input("👨‍💻");
        p.input("\x08");
        assert!(p.query.is_empty());
    }

    #[test]
    fn query_normalization_keeps_symbols_and_combines_kana_marks() {
        assert_eq!(normalize_query("ﾌﾟﾛｸﾞﾗﾏｰ ™ ‼"), "ぷろぐらまー ™ ‼");
        assert_eq!(normalize_query("👍🏻👩🏿‍💻"), "👍👩‍💻");
    }

    #[test]
    fn partial_shortcodes_halfwidth_kana_and_skin_tones_find_the_base_emoji() {
        let mut p = Picker::without("", Vec::new());
        for (query, count, first) in [
            (":rocket", 4, "🚀"),
            (":+1", 1, "👍"),
            ("ﾛｹｯﾄ", 2, "🚀"),
            ("👍🏽", 1, "👍"),
            ("👩🏽‍💻", 1, "👩‍💻"),
            (":rocket:", 4, "🚀"),
            ("ロケット", 2, "🚀"),
            (":)", 5, "😃"),
            ("™", 1, "™️"),
        ] {
            p.clear();
            p.input(query);
            assert_eq!(p.values.len(), count, "{query}");
            assert_eq!(p.current(), Some(first), "{query}");
            assert_eq!(p.query, query);
        }
    }

    #[test]
    fn emoji_without_a_glyph_are_left_out_of_lists_and_searches() {
        let all = Picker::without("", Vec::new());
        let mut p = Picker::without("🚀", vec!['🚀', '🐱']);
        // The workspace already uses one that the font lacks, so nothing is selected.
        assert_eq!((p.category, p.current()), (0, all.current()));
        let mut hidden = Vec::new();
        for (i, glyphs) in GROUPS.iter().enumerate() {
            p.choose(Item::Category(i));
            hidden.extend(
                glyphs
                    .split_ascii_whitespace()
                    .filter(|glyph| !p.values.contains(glyph)),
            );
            assert!(!p.values.is_empty());
        }
        // Joined emoji need the same glyph.
        assert!(hidden.contains(&"🚀") && hidden.contains(&"🐱") && hidden.contains(&"🧑‍🚀"));
        assert!(hidden.iter().all(|glyph| glyph.contains(['🚀', '🐱'])));
        for (query, glyph) in [("rocket", "🚀"), ("ねこ", "🐱"), ("🧑‍🚀", "🧑‍🚀")]
        {
            p.clear();
            p.input(query);
            assert!(!p.values.contains(&glyph), "{query}");
        }
        p.clear();
        p.input("ねこ");
        assert!(p.values.contains(&"🐈"));
        // Entries before the current one do not shift the selection.
        assert_eq!(Picker::without("🚗", vec!['🚀']).current(), Some("🚗"));
        assert_eq!(
            Picker::without("🛸", vec!['🚀', '🚗']).current(),
            Some("🛸")
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_font_decides_which_characters_are_missing() {
        // U+10FFFF is a noncharacter, so no version of the font has it.
        let ask = crate::platform::missing_emoji;
        for refresh in [false, true] {
            let (missing, file) = ask(&['😀', '👩', '\u{10ffff}'], refresh).unwrap();
            assert_eq!(missing, ['\u{10ffff}']);
            // Without the file, every opening would ask the font again.
            assert!(file.is_some());
        }
        assert!(ask(&[], false).unwrap().0.is_empty());
        let p = Picker::new("");
        assert!(p.values.contains(&"😀") && p.values.len() > 100);
        assert!(Rc::ptr_eq(&p.missing, &Picker::new("").missing));
        font::changed();
        assert_eq!(Picker::new("").missing, p.missing);
    }

    #[derive(Default)]
    struct Images {
        kept: crate::paint::recent::Recent<(String, u32, u32)>,
        limit: usize,
        drawn: usize,
    }
    impl Canvas for Images {
        fn emoji(&mut self, _: i32, _: i32, ink: u32, background: u32, text: &str) {
            let key = (text.to_owned(), ink, background);
            if self.kept.find(|k| *k == key).is_none() {
                self.drawn += 1;
                self.kept.push(key, self.limit);
            }
        }
        fn text_width(&self, _: Font, text: &str) -> i32 {
            text.chars().count() as i32
        }
        fn text(&mut self, _: i32, _: i32, _: Font, _: u32, _: &str) {}
        fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
        fn ui_icon(&mut self, _: i32, _: i32, _: crate::paint::UiIcon, _: bool) {}
    }

    #[test]
    fn moving_over_the_list_only_draws_the_emoji_that_look_different() {
        let ui = &crate::theme::THEMES[0];
        let mut p = Picker::without("", []);
        // 端末とサイドバーに出ている絵文字も、同じ描画の中で使われる。
        let paint = |p: &Picker, c: &mut Images, hover| {
            for i in 0..40 {
                c.emoji(0, 0, ui.fg, ui.base, &format!("terminal {i}"));
            }
            c.drawn = 0;
            p.draw(c, ui, 640, 400, hover, "");
            c.drawn
        };
        let mut images = Images {
            limit: PICKER_IMAGES,
            ..Default::default()
        };
        // 選択中の「😀」は、分類と一覧で同じ画像を使う。
        assert_eq!(paint(&p, &mut images, None), CATEGORIES.len() + PAGE - 1);
        assert_eq!(paint(&p, &mut images, None), 0);
        for round in 0..2 {
            let items = (0..PAGE)
                .map(Item::Glyph)
                .chain((0..CATEGORIES.len()).map(Item::Category));
            for item in items {
                // 新しくポインターが載った 1 枚と、選択中の色が戻る 1 枚まで。
                let drawn = paint(&p, &mut images, Some(item));
                assert!(drawn <= 2, "{round} {item:?}: {drawn}");
            }
        }
        for _ in 0..PAGE {
            p.step(1, 0);
            let drawn = paint(&p, &mut images, None);
            // 端では 1 行だけ送る。
            assert!(drawn <= COLS + 2, "{drawn}");
        }
        assert!(images.kept.len() <= PICKER_IMAGES);
        // 閉じた後は、次に描く 1 枚で元の枚数へ戻る。
        images.limit = IMAGES;
        images.emoji(0, 0, 0, 0, "next");
        assert_eq!(images.kept.len(), IMAGES);
    }
    #[test]
    fn scroll_tracks_rows_and_keeps_the_selection_visible() {
        let mut p = Picker::without("", Vec::new());
        assert!(!p.scroll(1) && p.scroll(-1));
        assert_eq!(p.current(), Some(p.values[COLS]));
        assert_eq!(p.hit(WIDTH, HEIGHT, 41, TOP + 20), Some(Item::Glyph(COLS)));
        p.step(0, -1);
        assert_eq!(p.start(), 0);
        assert!(p.scroll(-1000) && !p.scroll(-1));
        assert!(p.start() + PAGE >= p.values.len());
        assert!(p.current().is_some());
        p.input("rocket");
        assert_eq!(p.start(), 0);
        assert_eq!(p.current(), Some("🚀"));
    }

    #[test]
    fn groups_and_pages_only_offer_single_graphemes() {
        let mut p = Picker::without("", Vec::new());
        assert_eq!(GROUPS.len(), CATEGORIES.len());
        for (i, glyphs) in GROUPS.iter().enumerate() {
            let cat = p.hit(WIDTH, HEIGHT, 48 + i as i32 * 50, 68).unwrap();
            p.choose(cat);
            for (j, glyph) in glyphs.split_ascii_whitespace().enumerate() {
                if j > 0 && j % PAGE == 0 {
                    p.page(false);
                }
                assert_eq!(glyph.graphemes(true).count(), 1);
                let x = 41 + (j % COLS) as i32 * STEP;
                let y = TOP + 20 + ((j % PAGE) / COLS) as i32 * 40;
                let cell = p.hit(WIDTH, HEIGHT, x, y).unwrap();
                assert_eq!(p.choose(cell), Some(glyph));
            }
            assert_eq!(p.hit(WIDTH, HEIGHT, 429, 317), None);
        }
        assert_eq!(Picker::without("🚀", Vec::new()).current(), Some("🚀"));
    }
}
