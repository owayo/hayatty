//! 直前の描画と比較して端末の行だけで更新できる範囲を求める。
mod numbers;
mod painted;

pub(super) use numbers::Numbers;

use super::{App, OutputBudget, Presentation, Tab, TabUpdate, Target, TextPos, links::Link};
use hayatty_vt::Images;
use painted::PaintedRows;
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

    pub(super) fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(super) fn add(&mut self, other: Self) {
        self.0 |= other.0;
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

/// The bars that changed and the areas whose highlight differs from the last paint.
#[derive(Default)]
pub(crate) struct PointerDamage {
    pub(crate) title: bool,
    pub(crate) status: bool,
    /// The highlighted rows in the last paint and now, even if they agree.
    pub(crate) rows: [Range<usize>; 2],
    changed: bool,
    headers: Headers,
    // The sidebar and controls without an area of their own.
    pub(super) window: bool,
}

impl PointerDamage {
    /// The rows to repaint where nothing scrolled.
    #[cfg(any(windows, test))]
    pub(crate) fn span(&self) -> Range<usize> {
        let [old, new] = &self.rows;
        if self.changed { join(old, new) } else { 0..0 }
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
    pane_marks(app, app.workspace().active)
}

pub(super) fn pane_marks(app: &App, index: usize) -> impl Iterator<Item = u8> {
    let tab = &app.workspace().tabs[index];
    let selected = tab.selected;
    let active = index == app.workspace().active;
    let mut previous = None;
    app.pane_blocks(index, 0..tab.term.rows())
        .enumerate()
        .map(move |(row, block)| {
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
                || (active && matches!(app.hover, Target::More(r) if r == row))
            {
                mark |= DOTS;
            }
            mark
        })
}

impl App {
    /// Whether the status bar shows command actions, and if so, for a selected command.
    pub(crate) fn command_actions(&self) -> Option<bool> {
        self.block().map(|_| self.tab().selected.is_some())
    }

    pub(crate) fn pointer_damage(&self) -> PointerDamage {
        let now = Pointed::new(self);
        let mut damage = PointerDamage {
            title: self.title_dirty,
            status: self.status_dirty,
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
                Target::None
                | Target::Caption
                | Target::SidebarResize
                | Target::PaneResize(_)
                | Target::Screen
                | Target::More(_) => {}
                // Each pane tracks its own close button in the first row.
                Target::ClosePane(_) if self.split_view() => {}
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
                Target::Minimize | Target::Maximize | Target::Quit | Target::MainMenu(_) => {
                    damage.title = true
                }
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
// 行、桁、形、点滅、フォーカス。どれかが変われば、文字が同じでもカーソルの行を描き直す。
// 隠れている間は None。どこへ動いても、描くものは無い。
type CursorState = Option<(usize, usize, hayatty_vt::CursorShape, bool, bool)>;

fn cursor_state(app: &App) -> CursorState {
    let ((row, col), shape) = app.display_cursor();
    shape.map(|shape| (row, col, shape, app.display_blinks(), app.focused))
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
        keys: &super::shortcuts::Shortcuts,
    ) -> TabUpdate {
        let before = ReadingView::new(self);
        let history = self.history.rows.len();
        let mixed = filter_rows.is_none() && history < self.term.rows();
        let scrolled = self.term.scroll_generation();
        let cursor = self.visible_cursor();
        if mixed {
            self.term.clear_dirty_rows();
        }
        let mut update = self.update(
            Some(screen),
            OutputBudget::EVENTS,
            budget,
            None,
            muted,
            keys,
        );
        // 圧縮の結果だけが届いた回も、古い行が消えて表示位置が動いていないかを比べる。
        update.repaint |= filter_rows.is_some_and(|rows| self.refresh_shown_filter(rows))
            || update.prompt
            || before != ReadingView::new(self);
        if mixed && !update.repaint {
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
        update
    }

    /// 前面に見えているフィルタを追いつかせる。件数か、見えている行が変わったら真を返す。
    pub(super) fn refresh_shown_filter(&mut self, rows: usize) -> bool {
        let key = |tab: &Self| tab.filter.as_ref().map(|f| f.visible_key(rows));
        if self.term.alternate_screen() || self.filter.as_ref().is_none_or(|f| !f.pending) {
            return false;
        }
        let before = key(self);
        self.refresh_filter();
        key(self) != before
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
    reverse_video: bool,
    images: u64,
    command: Option<CommandState>,
}
impl ReadingView {
    fn new(tab: &Tab) -> Self {
        Self {
            // フィルタの下に隠れている間は、履歴の表示位置が動いても見た目は変わらない。
            top: tab.history_anchor.filter(|_| tab.filter.is_none()),
            alternate: tab.term.alternate_screen(),
            palette: tab.term.palette().generation(),
            reverse_video: tab.term.modes().reverse_video,
            images: version(tab.term.images()),
            command: tab.command_state(),
        }
    }
}

// 画像だけが届いたり消えたりしても、端末の行は変わらない。
fn version(images: Option<&Arc<Images>>) -> u64 {
    images.map_or(0, |images| images.version())
}

/// 両方を含む範囲。空の範囲は、位置を問わず数えない。
#[cfg(any(windows, test))]
pub(crate) fn join(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.clone(),
        (_, true) => a.clone(),
        _ => a.start.min(b.start)..a.end.max(b.end),
    }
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
    // サイドバーの先頭に出すワークスペース。
    first: usize,
    size: (i32, i32),
    dpi: f32,
    alternate: bool,
    palette_generation: u64,
    images: u64,
    // 別の画像をクリックすると、等倍だった画像は枠に合わせた大きさに戻る。
    enlarged: bool,
    running: bool,
    // Whether an open search field has a caret.
    search: Option<bool>,
    mouse: Option<&'static str>,
    #[cfg(not(windows))]
    bars: Bars,
}

/// コマンドの選択と、行の外に出る表示。Windows は変わった行と帯だけを描き、macOS は
/// 全体を描き直す。
#[cfg(not(windows))]
#[derive(PartialEq)]
struct Bars {
    selected: Option<TextPos>,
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
            first: app.first,
            size: (app.width, app.height),
            dpi,
            alternate: tab.term.alternate_screen(),
            palette_generation: app.display_palette().generation(),
            images: version(app.display_images()),
            enlarged: tab.image_click.as_ref().is_some_and(|click| {
                app.display_images()
                    .is_some_and(|images| click.enlarges(images))
            }),
            running: tab.shell.is_some(),
            search: app.searching().then_some(app.focused),
            mouse: app.mouse_status(),
            #[cfg(not(windows))]
            bars: Bars {
                selected: tab.selected,
                command: app.display_commands().1,
                actions: app.block().is_some(),
                reading: !tab.history.rows.is_empty(),
            },
        })
    }
}

#[derive(Default)]
pub(super) struct PaneDamage {
    pub(super) text: PaintedRows,
    pub(super) marks: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct OutputDamage {
    view: Option<View>,
    reverse_video: bool,
    pub(crate) cursor: usize,
    cursor_state: CursorState,
    pub(crate) scroll: Option<u64>,
    painted: PaintedRows,
    // 表示中のペインの順。タブやワークスペースには写しを持たせない。
    pub(super) panes: Vec<PaneDamage>,
}

impl OutputDamage {
    pub(crate) fn reverse_video_changed(&self, app: &App) -> bool {
        self.reverse_video != app.pane_reverse_video(app.workspace().active)
    }

    /// 本文が前回の描画から変わった。書き直しても同じに見える行は数えない。スクロールした後は、
    /// 画素を移すか全部の行を描くので、比べずに変更の印だけで決める。
    pub(crate) fn text_changed(&self, app: &App, row: usize) -> bool {
        app.display_dirty(row)
            && (self.scroll != Some(app.display_scroll())
                || !self.painted.matches(app, app.workspace().active, row))
    }

    /// カーソルの位置か見た目が、前回の描画から変わった。
    pub(crate) fn cursor_moved(&self, app: &App) -> bool {
        self.cursor_state != cursor_state(app)
    }

    /// What the pointer highlights and which bars changed, unless the whole window needs a paint.
    pub(crate) fn pointer(&self, app: &App, dpi: f32) -> Option<PointerDamage> {
        if app.chrome_dirty || self.view.as_ref()? != &View::current(app, dpi)? {
            return None;
        }
        Some(app.pointer_damage()).filter(|pointer| !pointer.window)
    }

    /// 変わった行をすべて含む範囲。何も変わっていなければ空になる。
    #[cfg(any(windows, test))]
    pub(crate) fn rows(&self, app: &App, dpi: f32) -> Option<Range<usize>> {
        let pointer = self.pointer(app, dpi)?;
        let count = app.tab().term.rows();
        if self.reverse_video_changed(app) || self.scroll != Some(app.display_scroll()) {
            return Some(0..count);
        }
        let mut rows = pointer.span();
        if self.cursor_moved(app) {
            let cursor = app.display_cursor().0.0;
            let (first, last) = (self.cursor.min(cursor), self.cursor.max(cursor));
            rows = join(&rows, &(first..last + 1));
        }
        for row in (0..count).filter(|&row| self.text_changed(app, row)) {
            rows = join(&rows, &(row..row + 1));
        }
        Some(rows)
    }

    /// 端末の全部の行を描き終えた。
    #[cfg(test)]
    pub(crate) fn presented(&mut self, app: &mut App, dpi: f32) {
        let rows = app.tab().term.rows();
        self.presented_rows(app, dpi, 0..rows);
    }

    /// `rows` を描き終え、ウィンドウの全体がいまの表示になった。
    pub(crate) fn presented_rows(
        &mut self,
        app: &mut App,
        dpi: f32,
        rows: impl Iterator<Item = usize>,
    ) {
        let mut full = app.chrome_dirty;
        if app.split_view() {
            self.painted = PaintedRows::default();
            app.record_panes(self);
            self.view = None;
        } else {
            self.panes = Vec::new();
            let view = View::current(app, dpi);
            // 履歴とフィルタの行は、端末の行と対応しない。見た目の条件が変われば、同じセルでも画素が違う。
            let live = view.is_some() && app.tab().history.rows.is_empty();
            full |= view.is_none() || view != self.view;
            if !live || view != self.view {
                self.painted = PaintedRows::default();
            }
            if live {
                self.painted.record(app, rows);
            }
            self.view = view;
        }
        self.reverse_video = app.pane_reverse_video(app.workspace().active);
        self.cursor = app.display_cursor().0.0;
        self.cursor_state = cursor_state(app);
        let headers = std::mem::take(&mut app.headers);
        app.numbers
            .painted(if full { Headers(u64::MAX) } else { headers });
        app.pointed = Pointed::new(app);
        self.scroll = Some(app.display_scroll());
        app.chrome_dirty = false;
        app.title_dirty = false;
        app.status_dirty = false;
        app.clear_displayed_marks(app.workspace().active);
    }

    /// 描いた行の写しを手放す。次の更新では、変更の印が付いた行をすべて描く。
    pub(crate) fn release(&mut self) {
        self.painted = PaintedRows::default();
        self.panes = Vec::new();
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
            // 数値だけの更新はまとめて描くので、状態を変える。
            let progress = format!("\x1b]9;4;{};50\x07", 1 + i % 2);
            bg.send(Output::from_bytes(progress.as_bytes())).unwrap();
            assert!(a.handle_wake());
            a.tab_mut().term.feed(cursor.as_bytes());
            assert_eq!(damage.rows(&a, 1.), Some(rows), "{i} {cursor:?}");
            damage.presented(&mut a, 1.);
        }
    }

    #[test]
    fn rewriting_every_line_counts_only_the_rows_that_changed() {
        use crate::app::tests::{agent_lines, rewrites};
        let frame = |way: usize, mark| rewrites(0, &agent_lines(mark)).swap_remove(way);
        for way in 0..rewrites(0, &[]).len() {
            for alternate in [false, true] {
                for synchronized in [false, true] {
                    // 1 フレームが届く回数。
                    for reads in 1..=3 {
                        let mut a = app();
                        let tx = connect_output(a.tab_mut());
                        if alternate {
                            a.tab_mut().term.feed(b"\x1b[?1049h");
                        }
                        a.tab_mut().term.feed(frame(way, ' ').1.as_bytes());
                        let mut damage = OutputDamage::default();
                        damage.presented(&mut a, 1.);
                        for (step, mark) in ['|', '/', '/', '-'].into_iter().enumerate() {
                            let (name, mut bytes) = frame(way, mark);
                            if synchronized {
                                bytes = format!("\x1b[?2026h{bytes}\x1b[?2026l");
                            }
                            let label = format!(
                                "{name}, alternate {alternate}, synchronized {synchronized}, reads {reads}, step {step}"
                            );
                            for part in bytes.as_bytes().chunks(bytes.len().div_ceil(reads)) {
                                tx.send(Output::from_bytes(part)).unwrap();
                                a.handle_wake();
                                if a.holding_frame() {
                                    assert_eq!(damage.rows(&a, 1.), Some(0..0), "{label}");
                                    damage.presented(&mut a, 1.);
                                }
                            }
                            // 3 回目は、2 回目と同じ画面を書き直す。
                            let changed = if step == 2 { 0..0 } else { 4..5 };
                            assert_eq!(damage.rows(&a, 1.), Some(changed), "{label}");
                            damage.presented(&mut a, 1.);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_prompt_redrawn_over_blank_rows_counts_nothing() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut damage = OutputDamage::default();
        a.tab_mut().term.feed(b"\x1b[4;1H$ ls");
        damage.presented(&mut a, 1.);
        // zsh は、プロンプトの下を消してから書き直す。
        a.tab_mut().term.feed(b"\r\x1b[J$ ls");
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        a.tab_mut().term.feed(b"\r\x1b[J$ cd");
        assert_eq!(damage.rows(&a, 1.), Some(3..4));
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

    /// 表示している行の文字。
    fn page(a: &App) -> Vec<String> {
        let tab = a.tab();
        let row = |row: usize| match row.checked_sub(tab.history.rows.len()) {
            Some(live) => tab.term.row_text(live),
            None => tab.history.row_text(row).to_owned(),
        };
        (0..tab.term.rows()).map(row).collect()
    }

    #[test]
    fn a_full_history_repaints_the_page_only_when_it_loses_a_visible_row() {
        use crate::app::scrollback::limited::{first_id, lines, terminal};
        // 履歴の下に最新の行が見えているページ、履歴だけのページ、最古の行に近いページ。
        for back in [3, 20, 600] {
            let mut a = app();
            let (term, compressor) = terminal(72, 20);
            a.tab_mut().term = term;
            let tx = connect_output(a.tab_mut());
            let mut sent = 3000;
            a.tab_mut().term.feed(lines(0..sent).as_bytes());
            let mut wake = |a: &mut App, count: u64| {
                let (first, shown) = (first_id(a), page(a));
                if count > 0 {
                    tx.send(Output::from_bytes(lines(sent..sent + count).as_bytes()))
                        .unwrap();
                    sent += count;
                }
                let repaint = a.handle_wake();
                if !a.tab().history.rows.is_empty() {
                    assert_eq!(repaint, page(a) != shown, "back {back}, sent {sent}");
                }
                (first_id(a) > first, repaint)
            };
            compressor.hold(true);
            wake(&mut a, 60);
            assert!(first_id(&a) > 0);
            a.scroll(false, back);
            // 何も届かず、圧縮の結果だけで古い行が消える。
            compressor.hold(false);
            assert_eq!(wake(&mut a, 0), (true, false));
            while a.tab().history.rows.len() < 20 {
                assert!(!wake(&mut a, 1).1);
            }
            // 圧縮の結果が、出力と一緒に届いた回と、結果だけが届いた回。
            let mut quiet = [0; 2];
            let mut moved = 0;
            for step in 0.. {
                compressor.hold(true);
                moved += usize::from(wake(&mut a, 60).1);
                compressor.hold(false);
                let (evicted, repaint) = wake(&mut a, [30, 0][step % 2]);
                quiet[step % 2] += usize::from(evicted && !repaint);
                moved += usize::from(repaint);
                if moved >= 3 {
                    break;
                }
            }
            assert!(quiet.iter().all(|&n| n >= 2), "{quiet:?}");
            assert_eq!(a.tab().history.rows[0].line, first_id(&a));
        }
    }

    /// 上限に達した履歴を持つアプリ。最後の関数は、圧縮の結果だけが届く通知を、古い行が消えるまで
    /// 繰り返し、描き直しを求めたかを返す。
    fn full() -> (
        App,
        std::sync::mpsc::Sender<Output>,
        impl FnMut(&mut App) -> bool,
    ) {
        use crate::app::scrollback::limited::{first_id, lines, terminal};
        let mut a = app();
        let (term, compressor) = terminal(72, 20);
        a.tab_mut().term = term;
        let tx = connect_output(a.tab_mut());
        let mut sent = 3000;
        a.tab_mut().term.feed(lines(0..sent).as_bytes());
        a.sync_output();
        let evict = move |a: &mut App| {
            let first = first_id(a);
            loop {
                compressor.hold(true);
                a.tab_mut().term.feed(lines(sent..sent + 60).as_bytes());
                sent += 60;
                compressor.hold(false);
                let repaint = a.handle_wake();
                if repaint || first_id(a) > first {
                    return repaint;
                }
            }
        };
        (a, tx, evict)
    }

    #[test]
    fn evictions_leave_a_held_frame_alone() {
        let (mut a, tx, mut evict) = full();
        let mut quiet = 0;
        for _ in 0..50 {
            if !a.holding_frame() {
                tx.send(Output::from_bytes(b"\x1b[?2026h")).unwrap();
                a.handle_wake();
            }
            let repaint = evict(&mut a);
            // 期限が過ぎて保留が終わった回は、その描画と区別できない。
            if a.holding_frame() {
                assert!(!repaint);
                quiet += 1;
            }
        }
        assert!(quiet > 0);
    }

    #[test]
    fn an_open_search_repaints_when_its_hit_leaves_a_full_history() {
        let (mut a, tx, mut evict) = full();
        tx.send(Output::from_bytes(b"needle\r\n")).unwrap();
        a.handle_wake();
        for _ in 0..3 {
            evict(&mut a);
        }
        a.toggle_history_search();
        a.write("needle");
        while a.search_hit().is_none() {
            a.handle_wake();
        }
        // 見つけた行より下のページを読む。
        a.scroll(false, -50);
        assert!(a.search_hit().unwrap().0.line < a.tab().history.rows[0].line);
        let mut quiet = 0;
        while !evict(&mut a) {
            assert!(a.search_hit().is_some());
            quiet += 1;
        }
        assert!(quiet >= 3 && a.search_hit().is_none());
    }

    #[test]
    fn losing_the_target_of_a_selection_or_a_link_repaints() {
        use crate::app::{PAD, Selection, TOP, scrollback::limited::first_id};
        let (mut a, tx, mut evict) = full();
        a.scroll(false, 40);
        let line = first_id(&a);
        a.selection = Some(Selection::Anchored {
            anchor: TextPos { line, cell: 0 },
            end: a.tab().pos((3, 5)),
            pointer: (0, 0),
        });
        let shown = page(&a);
        assert!(evict(&mut a));
        assert!(a.selection.is_none());
        assert_eq!(page(&a), shown);
        assert!(!evict(&mut a));
        a.scroll(false, -i32::MAX);

        tx.send(Output::from_bytes(b"https://example.com/\r\n"))
            .unwrap();
        a.handle_wake();
        evict(&mut a);
        while !page(&a)[0].starts_with("https") {
            a.scroll(false, 1);
        }
        let (x, y) = (a.left() + PAD + 5 * a.font.cell_width(), TOP + 1);
        a.update_hover(Target::Screen, x, y);
        assert!(a.hovered_link().is_some());
        let mut quiet = 0;
        while !evict(&mut a) {
            assert!(a.hovered_link().is_some());
            quiet += 1;
        }
        assert!(quiet >= 3 && a.hovered_link().is_none());
    }

    #[test]
    fn a_page_under_an_open_filter_moves_without_a_repaint() {
        use crate::app::scrollback::limited::first_id;
        let (mut a, tx, mut evict) = full();
        tx.send(Output::from_bytes(
            b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\n\x1b]133;D;0\x07",
        ))
        .unwrap();
        a.handle_wake();
        a.scroll(false, i32::MAX);
        a.toggle_filter();
        for shared in [false, true, false, true] {
            let first = first_id(&a);
            let repaint = if shared {
                let tabs = a.spaces.iter().flat_map(|w| &w.tabs);
                let used = tabs.map(|t| t.term.history().shared_budget_bytes());
                a.scrollback.total = used.sum::<usize>() - 1;
                a.enforce_scrollback()
            } else {
                a.scrollback.total = usize::MAX;
                evict(&mut a)
            };
            assert!(!repaint, "{shared}");
            assert!(first_id(&a) > first);
            assert_eq!(a.tab().history_anchor.unwrap().line, first_id(&a));
        }
        assert_eq!(a.copy(), "one");
        a.toggle_filter();
        assert_eq!(a.tab().history.rows[0].line, first_id(&a));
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
    fn a_line_cut_from_the_history_repaints_the_marks_below_it() {
        // 2 つ目は、カーソルを見えない所へ戻す。
        for erase in ["\x1b[2J", "\x1b7\x1b[H\x1b[J\x1b8"] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let (cols, rows) = (a.tab().term.cols(), a.tab().term.rows());
            // 出力の 1 行目が履歴から画面へ続く。続きの文字を消した後、その次の行で終わる。
            let run = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
            let text = "x".repeat(cols + 5);
            let end = "\x1b[H\x1b[2K\x1b[2;1H\x1b]133;D;0\x07";
            let bytes = format!("{run}{text}\x1b[{rows};1H\n\n{end}");
            a.tab_mut().term.feed(bytes.as_bytes());
            assert_ne!(marks(&a).next(), Some(0));
            a.scroll(false, 2);
            assert_eq!(a.tab().history.rows.len(), 2);
            let mut feed = |text: &str| {
                tx.send(Output::from_bytes(text.as_bytes())).unwrap();
                a.handle_wake()
            };
            // タイトルなど、ここまでの変化を先に反映する。カーソルは見えない所へ移す。
            while feed(&format!("\x1b[{rows};1H")) {}
            assert!(!feed("\x1b[m"));
            // 続きだった行も、終わったコマンドの外に出る。文字はどこも変わらない。
            assert!(feed(erase), "{erase:?}");
            assert_eq!(marks(&a).skip(2).max(), Some(0), "{erase:?}");
        }
    }

    #[test]
    fn choosing_another_image_repaints_the_enlarged_one() {
        use crate::app::{PAD, TOP};
        use crate::images::tests::{placeholders, transmit};
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"\x1b[?1000h");
        let image = |id: u8, cols: usize, rows: usize| {
            transmit(&format!("i={id},c={cols},r={rows},f=24,s=2,v=1"), &[id; 6])
        };
        let show = |cols, rows| {
            let first = placeholders(1, cols, rows);
            format!("\x1b[H\x1b[J{first}\x1b[12;1H{}", placeholders(2, 4, 2))
        };
        for id in [1, 2] {
            a.tab_mut().term.feed(&image(id, 4, 2));
        }
        a.tab_mut().term.feed(show(4, 2).as_bytes());
        let click = |a: &mut App, row: i32| {
            let y = TOP + row * a.font.line_height() + 1;
            let (x, left) = (a.left() + PAD + 1, crate::app::MouseButton::Left);
            assert!(a.mouse_down(x, y, left, Default::default()));
            assert!(a.mouse_up(x, y, left));
        };
        let receive = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.handle_wake();
        };
        // クリックに応えて、アプリが 1 枚目の枠を広げる。
        click(&mut a, 0);
        receive(&mut a, &[image(1, 8, 4), show(8, 4).into_bytes()].concat());
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        receive(&mut a, show(8, 4).as_bytes());
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        // 同じ画像をもう一度クリックしても、等倍のままになる。
        click(&mut a, 0);
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        // 別の画像をクリックすると、1 枚目は枠に合わせた大きさに戻る。文字は同じでも描き直す。
        click(&mut a, 11);
        receive(&mut a, show(8, 4).as_bytes());
        assert_eq!(damage.rows(&a, 1.), None);
        damage.presented(&mut a, 1.);
        receive(&mut a, show(8, 4).as_bytes());
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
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
    fn reverse_video_changes_only_visible_terminal_rows_once() {
        let mut a = crate::app::tests::app();
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        for mode in [b"\x1b[?5h", b"\x1b[?5l"] {
            a.tab_mut().term.feed(mode);
            assert_eq!(damage.rows(&a, 1.), Some(0..a.tab().term.rows()));
            damage.presented(&mut a, 1.);
            a.tab_mut().term.feed(mode);
            assert_eq!(damage.rows(&a, 1.), Some(0..0));
        }
        a.pane_key('d', false);
        damage.presented(&mut a, 1.);
        let left = &mut a.spaces[0].tabs[1].term;
        left.feed(b"\x1b[?5h");
        let rows = left.rows();
        let bands = a.pane_changes(&damage).unwrap();
        assert_eq!(bands.len(), 1);
        assert_eq!((bands[0].index, bands[0].rows.clone()), (1, 0..rows));
        assert_eq!(a.terminal_background(), a.colors().base);
        damage.presented(&mut a, 1.);
        a.spaces[0].tabs[1].term.feed(b"\x1b[?5h");
        assert!(a.pane_changes(&damage).unwrap().is_empty());
    }

    #[test]
    fn split_sync_reverse_video_waits_for_a_second_read_with_either_pane_focused() {
        for active in [1, 2] {
            let mut a = app();
            assert!(a.pane_key('d', false));
            a.select_tab(active);
            let left = connect_output(&mut a.spaces[0].tabs[1]);
            let mut damage = OutputDamage::default();
            damage.presented(&mut a, 1.);

            left.send(Output::from_bytes(b"\x1b[?2026h\x1b[?5h"))
                .unwrap();
            a.output_event(false, |_| true);
            assert!(a.workspace().tabs[1].term.modes().reverse_video);
            assert!(!a.pane_reverse_video(1), "active {active}");
            assert!(a.pane_changes(&damage).unwrap().is_empty());

            left.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
            assert!(a.output_event(false, |_| panic!("duplicate timer")));
            assert!(a.pane_reverse_video(1));
            assert!(!a.pane_reverse_video(2));
            let bands = a.pane_changes(&damage).unwrap();
            assert_eq!(bands.len(), 1);
            assert_eq!(bands[0].index, 1);
            assert_eq!(bands[0].rows, 0..a.workspace().tabs[1].term.rows());
            damage.presented(&mut a, 1.);
            assert!(a.pane_changes(&damage).unwrap().is_empty());
        }
    }

    #[test]
    fn split_sync_keeps_pending_rows_across_repaint_and_focus_changes() {
        let mut a = app();
        a.pane_key('d', false);
        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let mut damage = OutputDamage::default();
        damage.presented(&mut a, 1.);
        left.send(Output::from_bytes(b"A\x1b[?2026h\x1b[4;1HB"))
            .unwrap();
        assert!(a.output_event(false, |_| true));
        let bands = a.pane_changes(&damage).unwrap();
        assert_eq!(bands.len(), 1);
        assert_eq!(bands[0].rows, 0..1);
        damage.presented(&mut a, 1.);
        a.select_tab(1);
        assert_eq!(a.display_cursor().0, (0, 1));
        a.select_tab(2);
        assert_eq!(a.pane_row(1, 3).1, 0);
        damage.presented(&mut a, 1.);

        left.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!("duplicate timer")));
        let bands = a.pane_changes(&damage).unwrap();
        assert_eq!(bands.len(), 1);
        assert_eq!(bands[0].index, 1);
        assert_eq!(bands[0].rows, 3..4);
        assert_eq!(a.pane_row(1, 3).1, 1);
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
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        a.tab_mut().term.feed(b"\x1b]4;1;?\x07\x1b]11;#invalid\x07");
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
        a.tab_mut().term.feed(b"\x1b]104\x07\x1b]111\x07");
        assert!(damage.rows(&a, 1.).is_none());
        damage.presented(&mut a, 1.);
        assert_eq!(damage.rows(&a, 1.), Some(0..0));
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
