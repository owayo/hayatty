//! 直前の描画と比較して端末の行だけで更新できる範囲を求める。
use super::{App, OutputBudget, Presentation, Tab, TabUpdate, Target, TextPos, links::Link};
use hayatty_vt::Images;
use std::{ops::Range, rc::Rc, sync::Arc};

// 表示位置だけを記録する。並びや表示範囲の変更は全体を描き直す。
#[derive(Default, Clone, Copy)]
pub(crate) struct Headers(u64);

impl Headers {
    #[must_use]
    pub(super) fn mark(&mut self, slot: usize) -> bool {
        if slot >= u64::BITS as usize {
            return false;
        }
        self.0 |= 1 << slot;
        true
    }

    pub(crate) fn ranges(mut self) -> impl Iterator<Item = Range<usize>> {
        std::iter::from_fn(move || {
            if self.0 == 0 {
                return None;
            }
            let start = self.0.trailing_zeros();
            let end = start + (self.0 >> start).trailing_ones();
            self.0 &= u64::MAX.checked_shl(end).unwrap_or(0);
            Some(start as usize..end as usize)
        })
    }
}

// The target under the pointer in a paint. Comparing two paints covers any
// number of moves in between, and links that output removed or replaced.
#[derive(PartialEq)]
pub(super) struct Pointed {
    target: Target,
    link: Option<Rc<Link>>,
}

impl Default for Pointed {
    fn default() -> Self {
        Self {
            target: Target::None,
            link: None,
        }
    }
}

impl Pointed {
    fn new(app: &App) -> Self {
        Self {
            target: app.hover,
            link: app.shared_link().cloned(),
        }
    }

    // The underlined rows of a link, or the row with command marks.
    fn rows(&self) -> Range<usize> {
        match (&self.link, self.target) {
            (Some(link), _) => link.start.0..link.end.0 + 1,
            (None, Target::More(row)) => row..row + 1,
            _ => 0..0,
        }
    }
}

/// The areas whose highlight differs from the last paint.
#[derive(Default)]
pub(crate) struct PointerDamage {
    pub(crate) title: bool,
    pub(crate) status: bool,
    /// The highlighted rows in the last paint and now, even if they agree.
    pub(crate) rows: [Range<usize>; 2],
    changed: bool,
    headers: Headers,
    // The sidebar and controls without an area of their own.
    window: bool,
}

impl PointerDamage {
    /// The rows to repaint where nothing scrolled.
    #[cfg(any(windows, test))]
    pub(crate) fn span(&self) -> Range<usize> {
        let [old, new] = &self.rows;
        match (old.is_empty(), new.is_empty()) {
            _ if !self.changed => 0..0,
            (true, _) => new.clone(),
            (_, true) => old.clone(),
            _ => old.start.min(new.start)..old.end.max(new.end),
        }
    }

    /// Whether the pixels from `source`, now at `row`, have the wrong highlight.
    pub(crate) fn row_changed(&self, source: usize, row: usize) -> bool {
        (self.changed || source != row)
            && (self.rows[0].contains(&source) || self.rows[1].contains(&row))
    }
}

// paint::terminal_rows と同じ条件。失敗色の線でも選択背景は独立して変わる。
const LINE: u8 = 1;
const FAILED: u8 = 2;
const SELECTED: u8 = 4;
const DOTS: u8 = 8;

/// 表示している行ごとの、コマンドの印の見た目。
pub(crate) fn marks(app: &App) -> impl Iterator<Item = u8> {
    let selected = app.tab().selected;
    let mut previous = None;
    app.visible_blocks().enumerate().map(move |(row, block)| {
        let Some(block) = block else {
            previous = None;
            return 0;
        };
        let mut mark = LINE;
        if block.status.is_some_and(|s| s != 0) {
            mark |= FAILED;
        }
        if selected == Some(block.prompt) {
            mark |= SELECTED;
        }
        if previous.replace(block.prompt) != Some(block.prompt)
            || matches!(app.hover, Target::More(r) if r == row)
        {
            mark |= DOTS;
        }
        mark
    })
}

impl App {
    pub(crate) fn pointer_damage(&self) -> PointerDamage {
        let now = Pointed::new(self);
        let mut damage = PointerDamage {
            rows: [self.pointed.rows(), now.rows()],
            changed: now != self.pointed,
            ..Default::default()
        };
        if !damage.changed {
            return damage;
        }
        let ws = self.workspace();
        for pointed in [&self.pointed, &now] {
            damage.status |= pointed.link.is_some();
            match pointed.target {
                Target::None | Target::Caption | Target::Screen | Target::More(_) => {}
                Target::Tab(i) | Target::Close(i) | Target::Mcp(i) => {
                    // Tabs outside the strip have nothing to repaint.
                    let slot = i.checked_sub(ws.first).filter(|&s| s < self.capacity());
                    damage.window |= slot.is_some_and(|slot| !damage.headers.mark(slot));
                }
                Target::Search(_) => damage.window |= !damage.headers.mark(0),
                Target::Copy(_)
                | Target::Filter
                | Target::Latest
                | Target::Mouse
                | Target::GridSize
                | Target::Notification => damage.status = true,
                Target::About
                | Target::Toggle
                | Target::Settings
                | Target::PinnedOutput
                | Target::PinnedFilter
                | Target::PinnedMenu => damage.title = true,
                #[cfg(windows)]
                Target::Minimize | Target::Maximize | Target::Quit => damage.title = true,
                _ => damage.window = true,
            }
        }
        damage
    }

    /// The header slots to repaint. An open search field takes the whole strip,
    /// so any change there is a single area.
    pub(crate) fn dirty_headers(&self) -> impl Iterator<Item = Range<usize>> {
        let dirty = self.headers.0 | self.pointer_damage().headers.0;
        let field = self.searching() && dirty != 0;
        Headers(if field { 1 } else { dirty }).ranges()
    }

    /// The left and right edges of the header slots.
    pub(crate) fn header_edges(&self, slots: &Range<usize>) -> (i32, i32) {
        if self.searching() {
            (self.left(), self.width)
        } else {
            (self.header_x(slots.start), self.header_x(slots.end))
        }
    }
}

pub(crate) type CommandState = (TextPos, Option<TextPos>, Option<i32>);
// 桁、形、点滅。どれかが変われば、文字が同じでもカーソルの行を描き直す。
type CursorState = (usize, Option<hayatty_vt::CursorShape>, bool);

fn cursor_state(app: &App) -> CursorState {
    let ((_, col), shape) = app.display_cursor();
    (col, shape, app.display_blinks())
}

impl Tab {
    pub(crate) fn command_state(&self) -> Option<CommandState> {
        self.term
            .commands()
            .back()
            .map(|b| (b.prompt, b.end, b.status))
    }

    pub(super) fn command_range(&self) -> (Option<TextPos>, Option<CommandState>) {
        let first = self.term.commands().front().map(|c| c.prompt);
        (first, self.command_state())
    }

    // この経路は履歴か絞り込みを表示している前面タブだけで使う。終了、作業フォルダ、
    // 共有状態などから来た更新要求は残す。通常画面の変更行の印には触れない。
    pub(super) fn update_reading(
        &mut self,
        screen: &mut Presentation,
        budget: &mut OutputBudget,
        filter_rows: Option<usize>,
        muted: u32,
    ) -> TabUpdate {
        let before = ReadingView::new(self);
        let filtered = filter_rows.and_then(|rows| {
            let f = self.filter.as_ref()?;
            let running = before
                .command
                .is_some_and(|(prompt, end, _)| prompt == f.block && end.is_none());
            (running || f.pending).then(|| (rows, f.visible_key(rows)))
        });
        let history = self.history.rows.len();
        let mixed = filter_rows.is_none() && history < self.term.rows();
        let scrolled = self.term.scroll_generation();
        let cursor = self.visible_cursor();
        if mixed {
            self.term.clear_dirty_rows();
        }
        let mut update = self.update(Some(screen), OutputBudget::EVENTS, budget, None, muted);
        if update.repaint || !update.received {
            return update;
        }
        update.repaint = update.prompt || before != ReadingView::new(self);
        if !update.repaint {
            if let Some((rows, key)) = filtered {
                update.repaint = self
                    .filter
                    .as_ref()
                    .is_none_or(|f| f.visible_key(rows) != key);
            } else if mixed {
                // 端末の先頭から履歴へ移った分だけ表示中の履歴行が増えれば、
                // 残りの行の表示位置は変わらない。移る直前の書き換えも見落とさない。
                let now = self.history.rows.len();
                let moved = self.term.scroll_generation().wrapping_sub(scrolled);
                update.repaint = now.checked_sub(history) != Some(moved as usize)
                    || self.term.changed_scroll()
                    || cursor != self.visible_cursor()
                    || (0..self.term.rows().saturating_sub(now))
                        .any(|r| self.term.row_meta(r).is_dirty());
            }
        }
        update
    }

    fn visible_cursor(&self) -> Option<(usize, usize)> {
        let (r, c) = self.term.cursor();
        let row = self.history.rows.len() + r;
        (row < self.term.rows() && self.term.modes().cursor_visible).then_some((row, c))
    }
}

// 履歴の確定行は不変。先頭位置の補正、コマンドの境界や終了状態、
// 画面全体の配色など、端末の変更行だけでは分からない差を拾う。
#[derive(PartialEq)]
struct ReadingView {
    top: Option<TextPos>,
    alternate: bool,
    palette: u64,
    images: u64,
    command: Option<CommandState>,
}
impl ReadingView {
    fn new(tab: &Tab) -> Self {
        Self {
            top: tab.history_anchor,
            alternate: tab.term.alternate_screen(),
            palette: tab.term.palette().generation(),
            images: version(tab.term.images()),
            command: tab.command_state(),
        }
    }
}

// 画像だけが届いたり消えたりしても、端末の行は変わらない。
fn version(images: Option<&Arc<Images>>) -> u64 {
    images.map_or(0, |images| images.version())
}

/// 条件に合う行を、続いたまとまりごとに上から渡す。
pub(crate) fn runs(
    rows: Range<usize>,
    mut includes: impl FnMut(usize) -> bool,
    mut visit: impl FnMut(Range<usize>),
) {
    let mut start = None;
    let end = rows.end;
    for row in rows {
        if includes(row) {
            start.get_or_insert(row);
        } else if let Some(first) = start.take() {
            visit(first..row);
        }
    }
    if let Some(first) = start {
        visit(first..end);
    }
}

#[derive(PartialEq)]
struct View {
    tab: (usize, usize),
    tabs: (usize, usize),
    size: (i32, i32),
    dpi: f32,
    alternate: bool,
    palette_generation: u64,
    images: u64,
    running: bool,
    // Whether an open search field has a caret.
    search: Option<bool>,
    mouse: Option<&'static str>,
    selected: Option<TextPos>,
    #[cfg(not(windows))]
    bars: Bars,
}

/// 行の外に出る表示。Windows は変わった帯だけを描き、macOS は全体を描き直す。
#[cfg(not(windows))]
#[derive(PartialEq)]
struct Bars {
    command: Option<CommandState>,
    actions: bool,
    reading: bool,
}

impl View {
    fn current(app: &App, dpi: f32) -> Option<Self> {
        let tab = app.tab();
        if app.settings
            || app.rename.is_some()
            || app.insertion_line().is_some()
            || app.menu.is_some()
            || app.mcp_panel.is_some()
            || app.grid_picker.is_some()
            || tab.filter.is_some()
            || !app.marked.is_empty()
        {
            return None;
        }
        Some(Self {
            tab: (app.workspace().id, tab.id),
            tabs: (app.workspace().first, app.workspace().tabs.len()),
            size: (app.width, app.height),
            dpi,
            alternate: tab.term.alternate_screen(),
            palette_generation: app.display_palette().generation(),
            images: version(app.display_images()),
            running: tab.shell.is_some(),
            search: app.searching().then_some(app.focused),
            mouse: app.mouse_status(),
            selected: tab.selected,
            #[cfg(not(windows))]
            bars: Bars {
                command: app.display_commands().1,
                actions: app.block().is_some(),
                reading: !tab.history.rows.is_empty(),
            },
        })
    }
}

#[derive(Default)]
pub(crate) struct OutputDamage {
    view: Option<View>,
    pub(crate) cursor: usize,
    cursor_state: CursorState,
    pub(crate) scroll: Option<u64>,
}

impl OutputDamage {
    pub(crate) fn cursor_moved(&self, app: &App) -> bool {
        self.cursor != app.display_cursor().0.0 || self.cursor_state != cursor_state(app)
    }

    /// What the pointer highlights, unless the whole window needs a paint.
    pub(crate) fn pointer(&self, app: &App, dpi: f32) -> Option<PointerDamage> {
        if app.chrome_dirty || self.view.as_ref()? != &View::current(app, dpi)? {
            return None;
        }
        Some(app.pointer_damage()).filter(|pointer| !pointer.window)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn rows(&self, app: &App, dpi: f32) -> Option<Range<usize>> {
        let pointer = self.pointer(app, dpi)?;
        let term = &app.tab().term;
        let cursor = app.display_cursor().0.0;
        let mut rows = self.cursor.min(cursor)..self.cursor.max(cursor) + 1;
        if self.scroll != Some(app.display_scroll()) {
            rows = 0..term.rows();
        } else {
            let mut dirty = false;
            for row in 0..term.rows() {
                if app.display_dirty(row) {
                    dirty = true;
                    rows.start = rows.start.min(row);
                    rows.end = rows.end.max(row + 1);
                }
            }
            let span = pointer.span();
            if (app.headers.0 != 0 || pointer.changed)
                && !dirty
                && self.cursor == cursor
                && self.cursor_state == cursor_state(app)
            {
                return Some(span);
            }
            if !span.is_empty() {
                rows = rows.start.min(span.start)..rows.end.max(span.end);
            }
        }
        Some(rows)
    }

    pub(crate) fn presented(&mut self, app: &mut App, dpi: f32) {
        self.view = View::current(app, dpi);
        self.cursor = app.display_cursor().0.0;
        self.cursor_state = cursor_state(app);
        app.headers = Headers::default();
        app.pointed = Pointed::new(app);
        self.scroll = Some(app.display_scroll());
        app.chrome_dirty = false;
        app.clear_displayed_marks();
    }
}

#[cfg(test)]
mod sharing;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{app, connect_output};
    use crate::shell::Output;

    #[test]
    fn headers_group_neighbours_without_losing_the_last_slot() {
        let mut h = Headers::default();
        for i in [63, 1, 2, 1, 4] {
            assert!(h.mark(i));
        }
        assert!(!h.mark(64));
        assert_eq!(h.ranges().collect::<Vec<_>>(), [1..3, 4..5, 63..64]);
    }

    #[test]
    fn a_header_alone_never_hides_a_change_of_the_cursor() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        a.tab_mut().term.feed(b"\x1b[4;3H");
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        for (i, (cursor, rows)) in [
            ("", 0..0),
            ("\x1b[2 q", 3..4),
            ("\x1b[2 q", 0..0),
            ("\x1b[?12h", 3..4),
            ("\x1b[?12h", 0..0),
            ("\x1b[?25l", 3..4),
        ]
        .into_iter()
        .enumerate()
        {
            let progress = format!("\x1b]9;4;1;{}\x07", i + 1);
            bg.send(Output::from_bytes(progress.as_bytes())).unwrap();
            assert!(a.handle_wake());
            a.tab_mut().term.feed(cursor.as_bytes());
            assert_eq!(damage.rows(&a, 1.), Some(rows), "{i} {cursor:?}");
            damage.presented(&mut a, 1.);
        }
    }

    #[test]
    fn reading_stays_still_as_live_rows_move_into_history() {
        for back in [3, 20] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            tx.send(Output::from_bytes(
                b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
            ))
            .unwrap();
            assert!(a.handle_wake());
            for i in 0..300 {
                a.tab_mut().term.feed(format!("line {i}\r\n").as_bytes());
            }
            a.scroll(false, back);
            let first = a.tab().history.rows[0];
            assert_eq!(a.pinned_name(), Some("run"));
            for _ in 0..100 {
                tx.send(Output::from_bytes(b"next\r\n")).unwrap();
                assert!(!a.handle_wake());
            }
            assert_eq!(a.tab().history.rows[0], first);
            assert_eq!(a.pinned_name(), Some("run"));
            assert_eq!(a.tab().history.rows.len(), 20);
            for bytes in [
                b"\x1b]4;1;#010203\x07".as_slice(),
                b"\x1b]133;D;1\x07",
                b"\x07",
            ] {
                tx.send(Output::from_bytes(bytes)).unwrap();
                assert!(a.handle_wake(), "{bytes:?}");
            }
            tx.send(Output::End("done".into())).unwrap();
            assert!(a.handle_wake());
        }
    }

    #[test]
    fn losing_the_first_visible_row_invalidates_the_history_page() {
        use hayatty_vt::{HistoryConfig, Terminal};
        let mut a = app();
        a.tab_mut().term = Terminal::new(
            72,
            20,
            HistoryConfig {
                budget_bytes: 64 << 10,
                block_bytes: 2048,
                keep_raw: 0,
                ..Default::default()
            },
        );
        let tx = connect_output(a.tab_mut());
        let mut lines = String::new();
        for n in 0..3000u64 {
            use std::fmt::Write;
            write!(
                lines,
                "{n:06} {:016x}\r\n",
                n.wrapping_mul(0xabcdef987654321)
            )
            .unwrap();
        }
        a.tab_mut().term.feed(lines.as_bytes());
        a.scroll(false, i32::MAX);
        let top = a.tab().history.rows[0].line;
        tx.send(Output::from_bytes(lines.as_bytes())).unwrap();
        assert!(a.handle_wake());
        assert!(a.tab().history.rows[0].line > top);
    }

    #[test]
    fn writes_to_visible_live_rows_and_dirty_rows_entering_history_repaint() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().term.feed(&b"old\r\n".repeat(80));
        a.scroll(false, 3);
        let mut feed = |data: &[u8]| {
            tx.send(Output::from_bytes(data)).unwrap();
            a.handle_wake()
        };
        assert!(!feed(b"hidden"));
        assert!(feed(b"\x1b[2;1H"));
        assert!(feed(b"new"));
        assert!(feed(b"\r\x1b[K"));
        assert!(feed(b"\x1b[20;1H"));
        assert!(feed(b"\x1b[1;1Hnow\x1b[20;1H\r\n"));
        assert!(!feed(b"newer"));
        assert!(feed(b"\x1b[?1049h"));
        assert!(a.tab().history.rows.is_empty());
    }

    #[test]
    fn filter_updates_only_when_visible_text_counts_or_command_change() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(
            b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07first",
        ))
        .unwrap();
        assert!(a.handle_wake());
        a.toggle_filter();
        let mut feed = |data: &[u8]| {
            tx.send(Output::from_bytes(data)).unwrap();
            a.handle_wake()
        };
        assert!(!feed(b"\rfirst"));
        assert!(feed(b"\rother"));
        assert!(feed(b"\r\none"));
        assert!(feed(b"\x1b]133;D;0\x07"));
        assert!(!feed(b"\r\nunrelated"));
        assert_eq!(a.copy(), "other\none");
    }

    #[test]
    fn a_click_leaves_only_the_changed_row_to_repaint() {
        use crate::app::{MouseModifiers, PAD, TOP};
        for alternate in [false, true] {
            for alt in [false, true] {
                for copy in [true, false] {
                    let mut a = app();
                    a.copy_on_select = copy;
                    let mut damage = OutputDamage::default();
                    if alternate {
                        a.tab_mut().term.feed(b"\x1b[?1049h");
                    }
                    a.tab_mut().term.feed(b"\x1b[3;2Hhello");
                    let x = a.left() + PAD + 2;
                    a.local_click(
                        x,
                        TOP + 2,
                        1,
                        MouseModifiers {
                            alt,
                            ..Default::default()
                        },
                    );
                    assert!(a.selection.is_some());
                    assert!(!a.finish_selection());
                    assert!(a.selection.is_none());
                    damage.presented(&mut a, 1.);
                    a.tab_mut().term.feed(b"x");
                    assert_eq!(damage.rows(&a, 1.), Some(2..3));
                }
            }
        }
    }

    #[test]
    fn cursor_shape_only_repaints_the_cursor_row() {
        let mut a = crate::app::tests::app();
        let mut damage = OutputDamage::default();
        a.tab_mut().term.feed(b"\x1b[3;2H");
        for n in [2, 4, 6, 0] {
            damage.presented(&mut a, 1.);
            a.tab_mut().term.feed(format!("\x1b[{n} q").as_bytes());
            assert_eq!(damage.rows(&a, 1.), Some(2..3));
        }
    }

    #[test]
    fn palette_edits_need_one_full_repaint_per_batch() {
        let mut a = crate::app::tests::app();
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        let changes = b"\x1b]4;1;#123456;2;#abc\x07\x1b]11;#000000\x07";
        a.tab_mut().term.feed(changes);
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        a.tab_mut().term.feed(changes);
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        a.tab_mut().term.feed(b"\x1b]4;1;?\x07\x1b]11;#invalid\x07");
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
        a.tab_mut().term.feed(b"\x1b]104\x07\x1b]111\x07");
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        assert_eq!(damage.rows(&a, 1.), Some(0..1));
    }

    #[test]
    fn an_image_arriving_after_its_cells_repaints_the_view_once() {
        use crate::images::tests::{placeholders, transmit};
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let mut damage = OutputDamage::default();
        let feed = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.handle_wake()
        };
        let image = |n: u8| transmit("i=1,c=2,r=1,f=24,s=1,v=1", &[n; 3]);
        assert!(feed(&mut a, placeholders(1, 2, 1).as_bytes()));
        damage.presented(&mut a, 1.);
        assert!(feed(&mut a, &image(1)));
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        // 文字だけの出力では、変わった行だけを描く。
        assert!(feed(&mut a, b"\x1b[5;1Hx"));
        assert_eq!(damage.rows(&a, 1.), Some(1..5));
        damage.presented(&mut a, 1.);
        assert!(feed(&mut a, b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\"));
        assert!(damage.rows(&a, 1.).is_none());

        // 履歴を読んでいる間に届いた画像も、すぐに描く。
        feed(&mut a, &b"\r\nline".repeat(60));
        a.scroll(false, 30);
        assert!(!feed(&mut a, b"\r\nmore"));
        assert!(feed(&mut a, &image(2)));
        assert!(!feed(&mut a, b"\r\nmore"));
    }

    #[test]
    fn an_image_for_a_background_tab_does_not_repaint_the_view() {
        use crate::images::tests::transmit;
        let mut a = app();
        let tx = connect_output(&mut a.spaces[0].tabs[0]);
        let feed = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.handle_wake()
        };
        feed(&mut a, b"x");
        let image = transmit("i=1,c=2,r=1,f=24,s=1,v=1", &[1; 3]);
        assert!(!feed(&mut a, &image));
        assert_eq!(a.spaces[0].tabs[0].term.image_bytes(), 3);
    }

    #[test]
    fn a_large_image_is_drawn_when_its_pixels_are_ready() {
        use crate::images::tests::{placeholders, transmit};
        let (tx, woken) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let mut a = crate::app::tests::app_with_wake(Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }));
        let data = vec![90; 1000 * 700 * 3];
        let term = &mut a.tab_mut().term;
        term.feed(&transmit("i=1,c=8,r=4,f=24,s=1000,v=700", &data));
        term.feed(placeholders(1, 8, 4).as_bytes());
        struct Count(usize);
        impl crate::paint::Canvas for Count {
            const IMAGES: bool = true;
            fn image(&mut self, _: &crate::paint::ImagePart<'_>) {
                self.0 += 1;
            }
            fn text(&mut self, _: i32, _: i32, _: crate::paint::Font, _: u32, _: &str) {}
            fn rect(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: u32) {}
            fn ui_icon(&mut self, _: i32, _: i32, _: crate::paint::UiIcon, _: bool) {}
            fn text_width(&self, _: crate::paint::Font, _: &str) -> i32 {
                0
            }
        }
        let draw = |a: &App| {
            let mut c = Count(0);
            crate::paint::terminal_rows(a, &mut c, 0..20);
            c.0
        };
        let mut damage = OutputDamage::default();
        assert_eq!(draw(&a), 0);
        damage.presented(&mut a, 1.);
        // 復号が終わるまでは、何度起こされても描き直さない。
        woken
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert!(a.handle_wake());
        assert!(damage.rows(&a, 1.).is_none());
        assert_eq!(draw(&a), 1);
        damage.presented(&mut a, 1.);
        assert!(!a.handle_wake());
        assert!(woken.try_recv().is_err());
    }
}
