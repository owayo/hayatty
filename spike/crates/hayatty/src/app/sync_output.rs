//! 同期出力中は、画面を読み出す側だけを止める。
//! 端末への問い合わせ、キーのモード変更、履歴への書き込みはそのまま進める。
use super::{App, Tab, repaint::CommandState};
use hayatty_vt::{
    Cell, CommandBlock, CursorShape, Images, Palette, Style, Terminal, TextPos, row::RowExtra,
};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const HOLD: Duration = Duration::from_millis(150);
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct Guide {
    pub prompt: TextPos,
    pub status: Option<i32>,
}

impl From<&CommandBlock> for Guide {
    fn from(block: &CommandBlock) -> Self {
        Self {
            prompt: block.prompt,
            status: block.status,
        }
    }
}

struct Row {
    cells: std::ops::Range<usize>,
    extra: Option<Box<RowExtra>>,
    guide: Option<Guide>,
    // Changed before the hold and not painted yet.
    dirty: bool,
    id: u16,
    // Only used during release. rows[id].saved_row gives the position of that physical row.
    saved_row: u16,
}

struct Frame {
    deadline: Instant,
    bytes: usize,
    cols: usize,
    alternate: bool,
    cursor: (usize, usize),
    cursor_shape: Option<CursorShape>,
    cursor_blinks: bool,
    last_prompt: Option<TextPos>,
    commands: (Option<TextPos>, Option<CommandState>),
    scroll: u64,
    cells: Vec<Cell>,
    rows: Vec<Row>,
    styles: Vec<Style>,
    style_generation: u64,
    palette: Palette,
    reverse_video: bool,
    // 表だけを写す。画像のデータは端末と共有する。
    images: Option<Arc<Images>>,
}

impl Frame {
    fn capture(tab: &Tab, budget: usize) -> Option<Box<Self>> {
        let t = &tab.term;
        let deadline = Instant::now() + HOLD;
        let styles = t.styles().entries();
        let mut left = budget
            .checked_sub(size_of::<Self>() + t.rows() * size_of::<Row>() + size_of_val(styles))?;
        let used_cells = |row| usize::from(t.row_meta(row).hw).min(t.cols());
        let mut count = 0;
        // 行の追加情報は大量の結合文字を含み得る。確保する前に上限を確認する。
        for row in 0..t.rows() {
            let used = used_cells(row);
            left = left.checked_sub(used * size_of::<Cell>())?;
            count += used;
            if let Some(extra) = t.row_extra(row) {
                left = left.checked_sub(extra.stored_bytes())?;
            }
        }
        let mut cells = Vec::with_capacity(count);
        let mut rows = Vec::with_capacity(t.rows());
        for (row, guide) in tab.live_guides(0..t.rows()).enumerate() {
            // 選択を始めたら保留を解除するため、行末の未使用セルは描かない。
            let start = cells.len();
            cells.extend_from_slice(&t.row_cells(row)[..used_cells(row)]);
            rows.push(Row {
                cells: start..cells.len(),
                extra: t.row_extra(row).map(|e| Box::new(e.clone())),
                guide,
                dirty: t.row_meta(row).is_dirty(),
                id: t.row_id(row),
                saved_row: 0,
            });
        }
        Some(Box::new(Self {
            deadline,
            bytes: budget - left,
            cols: t.cols(),
            alternate: t.alternate_screen(),
            cursor: t.cursor(),
            cursor_shape: t.modes().cursor_visible.then_some(t.modes().cursor_shape),
            cursor_blinks: t.cursor_blinks(),
            last_prompt: t
                .commands()
                .back()
                .filter(|_| !t.alternate_screen())
                .map(|b| b.prompt),
            commands: tab.command_range(),
            scroll: t.scroll_generation(),
            cells,
            rows,
            styles: styles.to_vec(),
            style_generation: t.style_generation(),
            palette: t.palette().clone(),
            reverse_video: t.modes().reverse_video,
            images: t.images().cloned(),
        }))
    }

    // Applications often erase and rewrite every line to change one of them.
    // The window still shows this frame, so rows that match it stay as they are.
    // Rows are paired by their number in the grid, as the renderer moves pixels.
    fn settle(&mut self, term: &mut Terminal) {
        if self.rows.len() != term.rows()
            || self.cols != term.cols()
            || self.alternate != term.alternate_screen()
        {
            return;
        }
        // Compacting the table renumbers the styles in the cells.
        let comparable = term.styles().entries().starts_with(&self.styles);
        let saved_id = |r: &Row| {
            #[cfg(test)]
            tests::SAVED_ID_READS.set(tests::SAVED_ID_READS.get() + 1);
            r.id
        };
        let mut indexed = false;
        for row in 0..term.rows() {
            let id = term.row_id(row);
            if !indexed && saved_id(&self.rows[row]) != id {
                // IDs are a permutation of 0..rows. Build the inverse only on the first move,
                // using padding in the saved rows instead of allocating another table.
                for pos in 0..self.rows.len() {
                    let physical = usize::from(saved_id(&self.rows[pos]));
                    self.rows[physical].saved_row = pos as u16;
                }
                indexed = true;
            }
            let pos = if indexed {
                usize::from(self.rows[usize::from(id)].saved_row)
            } else {
                row
            };
            let shown = &self.rows[pos];
            if shown.dirty {
                term.set_row_dirty(row, true);
            } else if comparable && term.row_meta(row).is_dirty() {
                let used = usize::from(term.row_meta(row).hw).min(term.cols());
                let same = self.cells[shown.cells.clone()] == term.row_cells(row)[..used]
                    && shown.extra.as_deref() == term.row_extra(row);
                term.set_row_dirty(row, !same);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Presentation {
    // タブの並べ替えで保留先が変わらないよう、位置ではなく ID で識別する。
    target: (usize, usize),
    frame: Option<Box<Frame>>,
    panes: BTreeMap<usize, Box<Frame>>,
    timer_armed: bool,
    pub(super) hidden: bool,
}

impl Presentation {
    pub(super) fn focus(&mut self, space: usize, id: usize) {
        if self.target == (space, id) {
            return;
        }
        if self.target.0 != space {
            self.clear();
            self.panes.clear();
        } else {
            if let Some(frame) = self.frame.take() {
                self.panes.insert(self.target.1, frame);
            }
            self.frame = self.panes.remove(&id);
        }
        self.target = (space, id);
        #[cfg(windows)]
        crate::platform::selected_tab_changed();
    }

    pub(super) fn target(&self) -> (usize, usize) {
        self.target
    }

    pub(super) fn active(&self, id: usize) -> bool {
        self.target.1 == id
    }

    fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.frame
            .iter()
            .chain(self.panes.values())
            .map(Box::as_ref)
    }

    fn for_tab(&self, id: usize) -> Option<&Frame> {
        if self.active(id) {
            self.frame.as_deref()
        } else {
            self.panes.get(&id).map(Box::as_ref)
        }
    }

    pub(super) fn holding(&self, id: usize) -> bool {
        self.for_tab(id).is_some()
    }

    pub(super) fn any_held(&self) -> bool {
        self.held() || !self.panes.is_empty()
    }

    fn release_panes(&mut self, tabs: &mut [Tab], release: impl Fn(usize, &Frame) -> bool) -> bool {
        let mut changed = false;
        self.panes.retain(|&id, frame| {
            if !release(id, frame) {
                return true;
            }
            if let Some(tab) = tabs.iter_mut().find(|tab| tab.id == id) {
                frame.settle(&mut tab.term);
                tab.term.cancel_sync_output();
                changed = true;
            }
            false
        });
        changed
    }

    pub(super) fn held(&self) -> bool {
        self.frame.is_some()
    }

    /// Drop the held frame before the whole window is painted again.
    pub(super) fn clear(&mut self) {
        self.frame = None;
    }

    /// End a hold, leaving marks only on the rows whose text differs from the window.
    pub(super) fn finish(&mut self, tab: &mut Tab) -> bool {
        let frame = if self.active(tab.id) {
            self.frame.take()
        } else {
            self.panes.remove(&tab.id)
        };
        let Some(mut frame) = frame else {
            return false;
        };
        frame.settle(&mut tab.term);
        true
    }

    pub(super) fn last_prompt(&self) -> Option<TextPos> {
        self.frame.as_ref()?.last_prompt
    }

    pub(super) fn prompt_at(&self, row: usize) -> Option<TextPos> {
        Some(self.frame.as_ref()?.rows.get(row)?.guide?.prompt)
    }

    pub(super) fn feed(&mut self, tab: &mut Tab, mut bytes: &[u8]) -> bool {
        if self.hidden {
            tab.feed_output(bytes);
            return false;
        }
        if !tab.history.rows.is_empty() || (self.active(tab.id) && tab.filter.is_some()) {
            // 読んでいる行への影響は履歴位置とフィルタを更新した後、バッチごとに調べる。
            let held = self.finish(tab);
            tab.feed_output(bytes);
            return held;
        }

        let mut repaint = false;
        // 非表示中や履歴の閲覧中に始まった出力には保存画面がない。
        // 途中の状態は保存せず、次の開始を新しい区間として扱う。
        if tab.term.modes().sync_output && !self.holding(tab.id) {
            tab.term.cancel_sync_output();
        }
        if tab.term.modes().sync_output {
            let n = tab.feed_segment(bytes);
            if tab.term.modes().sync_output {
                return false;
            }
            self.finish(tab);
            repaint = true;
            bytes = &bytes[n..];
        }
        if bytes.is_empty() {
            return repaint;
        }
        let n = tab.feed_segment(bytes);
        if !tab.term.modes().sync_output {
            debug_assert_eq!(n, bytes.len());
            return true;
        }

        // 一つの受信データに開始と解除が何回現れても、画面の複製は 1 回まで。
        // 途中まで出力された次のフレームと一緒に描くのを避ける。
        let budget = MAX_FRAME_BYTES - self.frames().map(|f| f.bytes).sum::<usize>();
        if let Some(frame) = Frame::capture(tab, budget) {
            if self.active(tab.id) {
                self.frame = Some(frame);
            } else {
                self.panes.insert(tab.id, frame);
            }
            // The frame keeps these marks. New ones belong to the hidden output.
            tab.term.clear_dirty_rows();
        }
        tab.feed_output(&bytes[n..]);
        if !tab.term.modes().sync_output {
            self.finish(tab);
            return true;
        } else if !self.holding(tab.id) {
            tab.term.cancel_sync_output();
            return true;
        }
        // 開始より前の出力はこの時点で表示できる。
        repaint || &bytes[..n] != b"\x1b[?2026h"
    }
}

impl Tab {
    pub(crate) fn shows_command_guides(&self) -> bool {
        !self.term.commands().is_empty() && !self.term.alternate_screen()
    }

    fn live_guides(&self, rows: Range<usize>) -> impl Iterator<Item = Option<Guide>> {
        let hidden = !self.shows_command_guides();
        // 折り返しの位置だけを対象行まで進める。履歴の行には既に開始位置がある。
        let history = self.history.rows.len();
        let mut starts = self
            .term
            .row_starts()
            .skip(rows.start.saturating_sub(history));
        rows.scan(0, move |expired, row| {
            if hidden {
                return Some(None);
            }
            let start = if row < history {
                self.pos((row, 0))
            } else {
                starts.next()?
            };
            Some(self.block_on_row(row, start, expired).map(Guide::from))
        })
    }
}

impl App {
    fn pane_frame(&self, index: usize) -> Option<&Frame> {
        self.presentation.for_tab(self.workspace().tabs[index].id)
    }

    pub(crate) fn visible_blocks(&self) -> impl Iterator<Item = Option<Guide>> {
        self.blocks_in(0..self.tab().term.rows())
    }

    pub(crate) fn blocks_in(&self, rows: Range<usize>) -> impl Iterator<Item = Option<Guide>> {
        self.pane_blocks(self.workspace().active, rows)
    }

    pub(crate) fn pane_blocks(
        &self,
        index: usize,
        rows: Range<usize>,
    ) -> impl Iterator<Item = Option<Guide>> {
        let mut live = self.workspace().tabs[index].live_guides(rows.clone());
        let frame = self.pane_frame(index);
        rows.map(move |row| match frame {
            Some(frame) => frame.rows[row].guide,
            None => live.next().flatten(),
        })
    }

    pub(crate) fn display_row(&self, row: usize) -> (&[Cell], usize, Option<&RowExtra>) {
        self.pane_row(self.workspace().active, row)
    }

    pub(crate) fn pane_row(&self, index: usize, row: usize) -> (&[Cell], usize, Option<&RowExtra>) {
        let t = &self.workspace().tabs[index].term;
        if let Some(frame) = self.pane_frame(index) {
            let r = &frame.rows[row];
            (
                &frame.cells[r.cells.clone()],
                r.cells.len(),
                r.extra.as_deref(),
            )
        } else {
            (
                t.row_cells(row),
                usize::from(t.row_meta(row).hw),
                t.row_extra(row),
            )
        }
    }

    /// Whether the displayed row changed since the last paint.
    pub(crate) fn display_dirty(&self, row: usize) -> bool {
        self.pane_dirty(self.workspace().active, row)
    }

    pub(super) fn pane_dirty(&self, index: usize, row: usize) -> bool {
        match self.pane_frame(index) {
            Some(frame) => frame.rows[row].dirty,
            None => self.workspace().tabs[index].term.row_meta(row).is_dirty(),
        }
    }

    /// The number of the displayed row in the grid, which it keeps while scrolling.
    #[cfg(windows)]
    pub(crate) fn display_row_id(&self, row: usize) -> u16 {
        self.pane_row_id(self.workspace().active, row)
    }

    pub(super) fn pane_row_id(&self, index: usize, row: usize) -> u16 {
        match self.pane_frame(index) {
            Some(frame) => frame.rows[row].id,
            None => self.workspace().tabs[index].term.row_id(row),
        }
    }

    pub(crate) fn display_scroll(&self) -> u64 {
        self.pane_scroll(self.workspace().active)
    }

    pub(super) fn pane_scroll(&self, index: usize) -> u64 {
        match self.pane_frame(index) {
            Some(frame) => frame.scroll,
            None => self.workspace().tabs[index].term.scroll_generation(),
        }
    }

    /// The first command and the state of the last one, as displayed.
    pub(crate) fn display_commands(&self) -> (Option<TextPos>, Option<CommandState>) {
        self.pane_commands(self.workspace().active)
    }

    pub(super) fn pane_commands(&self, index: usize) -> (Option<TextPos>, Option<CommandState>) {
        match self.pane_frame(index) {
            Some(frame) => frame.commands,
            None => self.workspace().tabs[index].command_range(),
        }
    }

    pub(super) fn pane_alternate(&self, index: usize) -> bool {
        match self.pane_frame(index) {
            Some(frame) => frame.alternate,
            None => self.workspace().tabs[index].term.alternate_screen(),
        }
    }

    pub(super) fn clear_displayed_marks(&mut self, index: usize) {
        let tab = &mut self.spaces[self.current].tabs[index];
        let frame = if self.presentation.active(tab.id) {
            self.presentation.frame.as_mut()
        } else {
            self.presentation.panes.get_mut(&tab.id)
        };
        match frame {
            Some(frame) => frame.rows.iter_mut().for_each(|row| row.dirty = false),
            None => tab.term.clear_dirty_rows(),
        }
    }

    pub(crate) fn display_palette(&self) -> &Palette {
        self.pane_palette(self.workspace().active)
    }

    pub(crate) fn pane_palette(&self, index: usize) -> &Palette {
        match self.pane_frame(index) {
            Some(frame) => &frame.palette,
            None => self.workspace().tabs[index].term.palette(),
        }
    }

    pub(crate) fn pane_reverse_video(&self, index: usize) -> bool {
        if let Some(frame) = self.pane_frame(index) {
            return frame.reverse_video;
        }
        self.workspace().tabs[index].term.modes().reverse_video
    }

    // OSC の応答は元のパレットを使う。明示色とセル単位の SGR 7 はこの後で解決する。
    pub(crate) fn pane_colors(&self, index: usize, palette: &Palette) -> (u32, u32) {
        let ui = self.colors();
        let fg = palette.foreground(ui.fg);
        let bg = palette.background(ui.base);
        if self.pane_reverse_video(index) {
            (bg, fg)
        } else {
            (fg, bg)
        }
    }

    pub(crate) fn terminal_background(&self) -> u32 {
        self.pane_colors(self.workspace().active, self.display_palette())
            .1
    }

    pub(crate) fn display_styles(&self) -> &[Style] {
        self.pane_styles(self.workspace().active)
    }

    pub(crate) fn pane_styles(&self, index: usize) -> &[Style] {
        match self.pane_frame(index) {
            Some(frame) => &frame.styles,
            None => self.workspace().tabs[index].term.styles().entries(),
        }
    }

    /// Tells whether two displayed rows use the same numbers for their styles.
    pub(super) fn pane_style_generation(&self, index: usize) -> u64 {
        match self.pane_frame(index) {
            Some(frame) => frame.style_generation,
            None => self.workspace().tabs[index].term.style_generation(),
        }
    }

    /// 表示中の画面が持つ画像。1 枚もなければ `None`。
    pub(crate) fn display_images(&self) -> Option<&Arc<Images>> {
        self.pane_images(self.workspace().active)
    }

    pub(crate) fn pane_images(&self, index: usize) -> Option<&Arc<Images>> {
        match self.pane_frame(index) {
            Some(frame) => frame.images.as_ref(),
            None => self.workspace().tabs[index].term.images(),
        }
    }

    pub(crate) fn display_cursor(&self) -> ((usize, usize), Option<CursorShape>) {
        match &self.presentation.frame {
            Some(frame) => (frame.cursor, frame.cursor_shape),
            None => {
                let t = &self.tab().term;
                (
                    t.cursor(),
                    t.modes().cursor_visible.then_some(t.modes().cursor_shape),
                )
            }
        }
    }

    pub(super) fn display_blinks(&self) -> bool {
        match &self.presentation.frame {
            Some(frame) => frame.cursor_blinks,
            None => self.tab().term.cursor_blinks(),
        }
    }

    /// 画素を比べている間に、保留の期限が切れないようにする。
    #[cfg(all(test, windows))]
    pub(crate) fn extend_held_frame(&mut self) {
        if let Some(frame) = &mut self.presentation.frame {
            frame.deadline += Duration::from_secs(60);
        }
    }

    pub(super) fn release_frame(&mut self) -> bool {
        let ws = &mut self.spaces[self.current];
        let tab = &mut ws.tabs[ws.active];
        if !self.presentation.finish(tab) {
            return false;
        }
        tab.term.cancel_sync_output();
        self.refresh_pinned();
        true
    }

    pub(super) fn clear_pane_frames(&mut self) -> bool {
        let ws = &mut self.spaces[self.current];
        self.presentation.release_panes(&mut ws.tabs, |_, _| true)
    }

    pub(super) fn prune_pane_frames(&mut self) {
        if self.filtering() {
            self.presentation.clear();
            self.clear_pane_frames();
            return;
        }
        if self.presentation.panes.is_empty() {
            return;
        }
        // 再配置だけでは期限を変えない。非表示になった場合と行列数が変わる場合だけ解除する。
        let (cw, lh) = (self.font.cell_width(), self.font.line_height());
        let ws = &mut self.spaces[self.current];
        self.presentation.release_panes(&mut ws.tabs, |id, frame| {
            ws.splits
                .as_ref()
                .and_then(|s| s.visible_area(id))
                .is_none_or(|area| area.size(cw, lh) != (frame.cols, frame.rows.len()))
        });
    }

    pub(super) fn expire_frame(&mut self, now: Instant) -> bool {
        let mut changed = self
            .presentation
            .frame
            .as_ref()
            .is_some_and(|frame| now >= frame.deadline)
            && self.release_frame();
        let ws = &mut self.spaces[self.current];
        changed |= self
            .presentation
            .release_panes(&mut ws.tabs, |_, f| now >= f.deadline);
        changed
    }

    /// UI ごとに予約する起床は一つ。古い予約が届いたら現在の期限を再確認する。
    pub fn output_event(&mut self, timer: bool, schedule: impl FnOnce(Duration) -> bool) -> bool {
        let mut repaint = if timer {
            self.presentation.timer_armed = false;
            let now = Instant::now();
            for tab in self.spaces.iter_mut().flat_map(|ws| &mut ws.tabs) {
                if tab.trim_after.is_some_and(|due| now >= due) {
                    tab.term.trim();
                    // 多くのタブが同時に止まると、一度には出しきれない。残りは次の回に出す。
                    let waiting = tab.term.history_mut().compress_idle();
                    tab.trim_after = waiting.then(|| now + HOLD);
                }
            }
            self.images.get_mut().drop_dead();
            let numbers = self.numbers.due(now);
            self.headers.add(numbers);
            let changed = !numbers.is_empty() && !self.presentation.hidden;
            self.flush_titles(now, false) || changed
        } else {
            self.handle_wake()
        };
        if self.presentation.timer_armed {
            return repaint;
        }
        // 受信処理中に期限を迎えたペインだけを解除し、残りのうち最初の期限に起こす。
        let held = if self.presentation.any_held() {
            let now = Instant::now();
            repaint |= self.expire_frame(now);
            self.presentation.frames().map(|f| f.deadline - now).min()
        } else {
            None
        };
        let numbers = self.numbers.delay(Instant::now());
        let delay = held.into_iter().chain(numbers).min().or_else(|| {
            let mut tabs = self.spaces.iter().flat_map(|ws| &ws.tabs);
            // Never delay a subsequent synchronized frame beyond its hold time.
            tabs.any(|tab| tab.trim_after.is_some() || tab.title_pending())
                .then_some(HOLD)
        });
        if let Some(delay) = delay {
            self.presentation.timer_armed = schedule(delay);
            if !self.presentation.timer_armed {
                if held.is_some() {
                    repaint |= self.release_frame();
                    repaint |= self.clear_pane_frames();
                }
                repaint |= self.flush_titles(Instant::now(), true);
                let numbers = self.numbers.flush();
                self.headers.add(numbers);
                repaint |= !numbers.is_empty();
            }
        }
        repaint
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            PAD, Part, TOP,
            tests::{app, connect_output},
        },
        shell::{Input, Output, Shell},
    };

    thread_local! {
        pub(super) static SAVED_ID_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn settling_indexes_moved_rows_once_without_growing_the_held_frame() {
        type OriginalRow = (
            Range<usize>,
            Option<Box<RowExtra>>,
            Option<Guide>,
            bool,
            u16,
        );
        assert_eq!(size_of::<Row>(), size_of::<OriginalRow>());
        let mut a = app();
        let tab = a.tab_mut();
        let mut display = Presentation::default();
        display.focus(1, tab.id);
        for rows in [40, 120, hayatty_vt::MAX_ROWS] {
            tab.term = Terminal::new(16, rows, Default::default());
            for (change, reads) in [
                ("x", rows),
                ("\x1b[1S", rows + 1),
                ("\x1b[3;8r\x1b[1T", rows + 3),
            ] {
                SAVED_ID_READS.set(0);
                assert!(!display.feed(tab, b"\x1b[?2026h"));
                assert!(display.held());
                assert!(display.feed(tab, format!("{change}\x1b[?2026l").as_bytes()));
                assert!(!display.held());
                assert_eq!(SAVED_ID_READS.get(), reads, "{rows} rows, {change:?}");
            }
        }

        SAVED_ID_READS.set(0);
        assert!(display.feed(tab, b"\x1b[?2026h\x1b[1S\x1b[?2026l"));
        display.hidden = true;
        assert!(!display.feed(tab, b"\x1b[?2026h"));
        assert!(!display.feed(tab, b"\x1b[1S\x1b[?2026l"));
        assert!(!display.any_held());
        assert_eq!(SAVED_ID_READS.get(), 0);
    }

    #[test]
    fn settling_follows_unpainted_rows_through_scrolls_inserts_and_deletes() {
        let mut a = app();
        let tab = a.tab_mut();
        let mut display = Presentation::default();
        display.focus(1, tab.id);
        for (change, dirty) in [
            ("\x1b[1S", [2, 7]),
            ("\x1b[1T", [0, 4]),
            ("\x1b[2;7r\x1b[1S", [2, 6]),
            ("\x1b[2;7r\x1b[1T", [1, 4]),
            ("\x1b[3;1H\x1b[1L", [2, 4]),
            ("\x1b[3;1H\x1b[1M", [2, 7]),
        ] {
            // Start with the physical rows already rotated.
            tab.term = Terminal::new(16, 8, Default::default());
            tab.term.feed(b"\x1b[2S");
            for row in 1..=8 {
                tab.term.feed(format!("\x1b[{row};1H{row}").as_bytes());
            }
            tab.term.clear_dirty_rows();
            tab.term.set_row_dirty(3, true);
            assert!(!display.feed(tab, b"\x1b[?2026h"));
            assert!(display.feed(tab, format!("{change}\x1b[?2026l").as_bytes()));
            assert_eq!(tab.term.take_dirty_rows(), dirty, "{change:?}");
        }
    }

    #[test]
    fn expiring_scrolled_panes_compares_combining_marks_on_the_moved_rows() {
        let mut a = app();
        assert!(a.pane_key('d', false));
        for tab in &mut a.spaces[0].tabs[1..] {
            tab.term.feed("first\r\ne\u{301}\r\ne\u{301}".as_bytes());
            tab.term.clear_dirty_rows();
            let pushed = tab.term.history().stats().pushed_rows;
            assert!(!a.presentation.feed(tab, b"\x1b[?2026h"));
            // Rewrite the first two moved rows. Only the second accent changes.
            let output = "\x1b[1S\x1b[H\x1b[2Ke\u{301}\x1b[2;1H\x1b[2Ke\u{300}\x1b[5;3H";
            assert!(!a.presentation.feed(tab, output.as_bytes()));
            assert_eq!(tab.term.history().stats().pushed_rows, pushed + 1);
        }
        assert_eq!(a.presentation.frames().count(), 2);
        assert_eq!(a.display_cursor().0, (2, 1));
        assert!(a.expire_frame(Instant::now() + HOLD));
        assert!(!a.presentation.any_held());
        assert_eq!(a.display_cursor().0, (4, 2));
        for tab in &mut a.spaces[0].tabs[1..] {
            let last = tab.term.rows() - 1;
            assert_eq!(tab.term.take_dirty_rows(), [1, last]);
            assert!(!tab.term.modes().sync_output);
        }
    }

    #[test]
    fn settling_does_not_reuse_ids_across_a_resize_or_screen_switch() {
        let mut a = app();
        let tab = a.tab_mut();
        for resize in [true, false] {
            tab.term = Terminal::new(16, 8, Default::default());
            tab.term.clear_dirty_rows();
            let mut frame = Frame::capture(tab, MAX_FRAME_BYTES).unwrap();
            if resize {
                tab.term.resize(20, 8);
            } else {
                tab.term.feed(b"\x1b[?1049h");
            }
            tab.term.set_row_dirty(0, true);
            frame.settle(&mut tab.term);
            assert!(tab.term.row_meta(0).is_dirty());
        }
    }

    #[test]
    fn a_click_keeps_the_command_and_hides_partial_output_without_a_keypress() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let prompt = a.tab().term.commands()[0].prompt;
        a.click(a.left() + PAD + 1, TOP + 1);
        assert!(!a.finish_selection());
        assert_eq!(a.tab().selected, Some(prompt));
        tx.send(Output::from_bytes(b"\x1b[?2026hhalf")).unwrap();
        a.output_event(false, |_| true);
        assert!(a.holding_frame());
        assert_eq!(a.display_cursor().0, (1, 0));
        tx.send(Output::from_bytes(b" done\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.holding_frame());
        assert_eq!(a.display_cursor().0, (1, 9));
    }

    #[test]
    fn dense_queries_in_one_pty_batch_keep_all_replies() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (tx, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        tx.send(Output::from_bytes(&b"\x1b[6n".repeat(4096)))
            .unwrap();
        a.output_event(false, |_| true);
        let mut replies = Vec::new();
        for event in keys.try_iter() {
            let Input::Write(bytes) = event else { panic!() };
            replies.extend_from_slice(bytes.as_slice());
        }
        assert_eq!(replies.len(), 4096 * 6);
        assert_eq!(replies, b"\x1b[1;1R".repeat(4096));
    }

    #[test]
    fn queries_cross_read_and_frame_boundaries_in_both_tabs() {
        let start = "a\x1b[?2026h日\x1b[6n\x1b[?6n".as_bytes();
        let end = "本\x1b[?2026l\x1b[6n".as_bytes();
        let bytes = [start, end].concat();
        for split in 0..=bytes.len() {
            let mut a = app();
            let mut peers = Vec::new();
            for tab in &mut a.spaces[0].tabs {
                let (input, keys) = std::sync::mpsc::channel();
                let (tx, output) = std::sync::mpsc::channel();
                tab.shell = Some(Shell::mock(input, output));
                peers.push((tx, keys));
            }
            for part in [&bytes[..split], &bytes[split..]] {
                for (tx, _) in &peers {
                    tx.send(Output::from_bytes(part)).unwrap();
                }
                a.output_event(false, |_| true);
                if a.presentation.held() {
                    assert_eq!(a.display_cursor().0, (0, 1));
                }
            }
            assert!(!a.presentation.held());
            for (tab, (_, keys)) in a.spaces[0].tabs.iter().zip(peers) {
                assert_eq!(tab.term.row_text(0), "a日本");
                let mut replies = Vec::new();
                for event in keys.try_iter() {
                    let Input::Write(bytes) = event else { panic!() };
                    replies.extend_from_slice(bytes.as_slice());
                }
                assert_eq!(replies, b"\x1b[1;4R\x1b[?1;4;1R\x1b[1;6R", "split {split}");
                assert_eq!(tab.term.counters().replies_dropped, 0);
            }
        }
    }

    #[test]
    fn repeated_palette_queries_and_status_reports_drain_inside_a_complete_frame() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (tx, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        let query = format!("\x1b]4{}\x1b\\\x1b[5n", ";255;?".repeat(16));
        let mut reference = app();
        reference.tab_mut().term.feed(query.as_bytes());
        let expected = reference.tab_mut().term.take_replies().repeat(128);
        let frame = format!("x\x1b[?2026h{}y\x1b[?2026l", query.repeat(128));
        tx.send(Output::from_bytes(frame.as_bytes())).unwrap();
        assert!(a.output_event(false, |_| panic!("complete frame")));
        let mut actual = Vec::new();
        let mut writes = 0;
        for event in keys.try_iter() {
            let Input::Write(bytes) = event else { panic!() };
            assert!(bytes.as_slice().len() <= hayatty_vt::REPLY_BUFFER_MAX);
            actual.extend_from_slice(bytes.as_slice());
            writes += 1;
        }
        assert_eq!(a.tab().term.counters().replies_dropped, 0);
        assert_eq!(actual, expected);
        assert!(writes < 32, "{writes} writes");
        assert_eq!(a.tab().term.row_text(0), "xy");
    }

    #[test]
    fn reverse_video_waits_for_the_end_of_synchronized_output() {
        let mut a = app();
        let tx = crate::app::tests::connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"A\x1b[?2026h\x1b[?5h"))
            .unwrap();
        assert!(a.output_event(false, |_| true));
        assert!(a.tab().term.modes().reverse_video);
        assert_eq!(a.terminal_background(), a.colors().base);
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert_eq!(a.terminal_background(), a.colors().fg);
    }

    #[test]
    fn split_sync_one_timer_expires_only_the_due_pane() {
        let mut a = app();
        a.pane_key('d', false);
        let id = a.workspace().tabs[1].id;
        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let right = connect_output(a.tab_mut());
        left.send(Output::from_bytes(b"\x1b[?2026h\x1b[?5h"))
            .unwrap();
        assert!(!a.output_event(false, |delay| {
            assert!(delay > Duration::ZERO && delay <= HOLD);
            true
        }));
        assert!(a.presentation.timer_armed);
        let deadline = a.presentation.panes[&id].deadline;
        assert!(!a.expire_frame(deadline - Duration::from_nanos(1)));
        assert!(!a.pane_reverse_video(1));
        right
            .send(Output::from_bytes(b"\x1b[?2026h\x1b[?5h"))
            .unwrap();
        assert!(!a.output_event(false, |_| panic!("duplicate timer")));
        a.presentation.panes.get_mut(&id).unwrap().deadline = Instant::now();
        assert!(a.output_event(true, |_| true));
        assert!(a.pane_reverse_video(1));
        assert!(!a.workspace().tabs[1].term.modes().sync_output);
        assert!(a.presentation.panes.is_empty());
        assert!(!a.pane_reverse_video(2));
        assert!(a.presentation.timer_armed);
        a.presentation.frame.as_mut().unwrap().deadline = Instant::now();
        assert!(a.output_event(true, |_| panic!("stale timer")));
        assert!(a.pane_reverse_video(2));
        assert!(!a.presentation.any_held());
    }

    #[test]
    fn split_sync_keeps_the_deadline_when_the_pane_grid_is_unchanged() {
        let mut a = app();
        a.pane_key('d', false);
        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let right = connect_output(a.tab_mut());
        for tx in [&left, &right] {
            tx.send(Output::from_bytes(b"\x1b[?2026h\x1b[?5h")).unwrap();
        }
        a.output_event(false, |_| true);
        let deadline = a.pane_frame(1).unwrap().deadline;
        a.resize(a.width, a.height);
        assert!(!a.pane_reverse_video(1));
        assert!(!a.pane_reverse_video(2));

        // 右側だけを上下に分けても、左側の保留は延長も解除もしない。
        assert!(a.pane_key('d', true));
        assert_eq!(a.panes().count(), 3);
        assert!(a.pane_reverse_video(2));
        assert!(!a.pane_reverse_video(1));
        assert_eq!(a.pane_frame(1).unwrap().deadline, deadline);
        assert!(a.expire_frame(deadline));
        assert!(a.pane_reverse_video(1));
    }

    #[test]
    fn split_sync_only_visible_panes_keep_frames_until_hidden_or_resized() {
        let mut a = app();
        a.pane_key('d', false);
        let hidden = connect_output(&mut a.spaces[0].tabs[0]);
        hidden
            .send(Output::from_bytes(b"\x1b[?2026hhidden"))
            .unwrap();
        a.output_event(false, |_| panic!("hidden tab"));
        assert!(!a.presentation.any_held());

        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let start = |a: &mut App| {
            left.send(Output::from_bytes(b"\x1b[?2026hx")).unwrap();
            a.output_event(false, |_| true);
            assert!(a.pane_frame(1).is_some());
        };
        start(&mut a);
        a.resize(1100, 700);
        assert!(!a.presentation.any_held());
        start(&mut a);
        a.change_visibility(false);
        assert!(!a.presentation.any_held());
        left.send(Output::from_bytes(b"\x1b[?2026hhidden")).unwrap();
        assert!(!a.output_event(false, |_| panic!("hidden window")));
        assert!(!a.presentation.any_held());
        a.change_visibility(true);
        start(&mut a);
        a.select_tab(0);
        assert!(!a.presentation.any_held());
        assert!(!a.workspace().tabs[1].term.modes().sync_output);
        a.select_tab(1);
        a.select_tab(2);
        start(&mut a);
        a.select(1);
        assert!(!a.presentation.any_held());
        a.select(0);
        start(&mut a);
    }

    #[test]
    fn split_sync_frame_budget_is_shared_and_reusable_after_release() {
        let mut a = app();
        a.pane_key('d', false);
        let left = connect_output(&mut a.spaces[0].tabs[1]);
        let right = connect_output(a.tab_mut());
        right.send(Output::from_bytes(b"\x1b[?2026hR")).unwrap();
        a.sync_output();
        // 大画面を割り当てずに、先に開始したペインが全容量を使う状況を再現する。
        a.presentation.frame.as_mut().unwrap().bytes = MAX_FRAME_BYTES;
        left.send(Output::from_bytes(b"\x1b[?2026hL")).unwrap();
        a.sync_output();
        assert!(a.presentation.held());
        assert!(!a.workspace().tabs[1].term.modes().sync_output);
        assert_eq!(a.pane_row(1, 0).1, 1);
        right.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        left.send(Output::from_bytes(b"\x1b[?2026h!")).unwrap();
        a.sync_output();
        assert!(!a.presentation.held());
        assert_eq!(a.pane_row(1, 0).1, 1);
        assert!(a.output_event(false, |_| false));
        assert_eq!(a.pane_row(1, 0).1, 2);
        assert!(!a.presentation.any_held());
    }

    #[test]
    fn soft_reset_restores_the_cursor_when_synchronized_output_ends() {
        let mut a = app();
        let (input, _keys) = std::sync::mpsc::channel();
        let (tx, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        tx.send(Output::from_bytes(b"abc\x1b[?25l\x1b[?2026h\x1b[!p"))
            .unwrap();
        assert!(a.output_event(false, |_| true));
        assert_eq!(a.display_cursor(), ((0, 3), None));
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert_eq!(a.display_cursor(), ((0, 3), Some(CursorShape::default())));
    }

    #[test]
    fn terminal_answers_during_a_hold_without_painting_partial_results() {
        let mut a = app();
        let (input, keys) = std::sync::mpsc::channel();
        let (tx, output) = std::sync::mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        tx.send(Output::from_bytes(
            b"shown\x1b[2 q\x1b[?2026hhidden\x1b[4 q",
        ))
        .unwrap();
        let mut armed = false;
        assert!(a.output_event(false, |d| {
            assert!(d > Duration::ZERO && d <= HOLD);
            armed = true;
            true
        }));
        assert!(armed);
        assert_eq!(a.display_cursor(), ((0, 5), Some(CursorShape::Block)));
        assert_eq!(a.tab().term.modes().cursor_shape, CursorShape::Underline);
        assert_eq!(a.tab().term.row_text(0), "shownhidden");
        let deadline = a.presentation.frame.as_ref().unwrap().deadline;
        tx.send(Output::from_bytes(
            b"!\x1b[?2026h\x1b[?25l\x1b[6n\x1b[?2026$p",
        ))
        .unwrap();
        assert!(!a.output_event(false, |_| panic!("duplicate timer")));
        assert_eq!(a.presentation.frame.as_ref().unwrap().deadline, deadline);
        assert_eq!(a.display_cursor(), ((0, 5), Some(CursorShape::Block)));
        let Input::Write(reply) = keys.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(reply.as_slice(), b"\x1b[1;13R\x1b[?2026;1$y");
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert_eq!(a.display_cursor(), ((0, 12), None));
        assert!(!a.presentation.held());
        assert!(!a.output_event(true, |_| panic!("stale timer")));
    }

    #[test]
    fn every_chunk_boundary_displays_only_finished_frames() {
        let first = b"a\x1b[?2026hbc\x1b[?25;2026l";
        let second = b"d\x1b[?2026hef\x1b[?2026l";
        let pending = b"g\x1b[?2026hhi";
        let bytes = [first.as_slice(), second.as_slice(), pending.as_slice()].concat();
        let mut a = app();
        for width in 1..=bytes.len() {
            let mut display = Presentation::default();
            let tab = a.tab_mut();
            display.focus(1, tab.id);
            tab.term.feed(b"\x1bc");
            let mut offset = 0;
            for chunk in bytes.chunks(width) {
                display.feed(tab, chunk);
                offset += chunk.len();
                let expected = if offset < first.len() {
                    1
                } else if offset == first.len() {
                    3
                } else if offset < first.len() + second.len() {
                    4
                } else if offset == first.len() + second.len() {
                    6
                } else {
                    7
                };
                let cursor = display
                    .frame
                    .as_ref()
                    .map_or_else(|| tab.term.cursor(), |f| f.cursor);
                assert_eq!(cursor, (0, expected), "width {width}, offset {offset}");
            }
            assert!(display.held());
            assert!(display.feed(tab, b"\x1bc"));
            assert!(!display.held());
            assert_eq!(tab.term.cursor(), (0, 0));
        }
    }

    #[test]
    fn stale_timer_rechecks_the_current_frame_then_expires_without_more_pty_data() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"\x1b[?2026h")).unwrap();
        assert!(!a.output_event(false, |_| true));
        tx.send(Output::from_bytes(b"a\x1b[?2026l\x1b[?2026hb"))
            .unwrap();
        assert!(a.output_event(false, |_| panic!("second timer")));
        assert_eq!(a.display_cursor().0, (0, 1));
        let future = Instant::now() + Duration::from_secs(10);
        a.presentation.frame.as_mut().unwrap().deadline = future;
        assert!(!a.output_event(true, |_| true));
        assert!(a.presentation.timer_armed);
        assert!(!a.expire_frame(future - Duration::from_nanos(1)));
        a.presentation.frame.as_mut().unwrap().deadline = Instant::now();
        assert!(a.output_event(true, |_| panic!()));
        assert_eq!(a.display_cursor().0, (0, 2));
        assert!(!a.presentation.held());
        assert!(!a.presentation.timer_armed);
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b[?2026$p");
        assert_eq!(t.take_replies(), b"\x1b[?2026;2$y");
    }

    #[test]
    fn complete_frames_need_no_timer_and_a_failed_timer_never_blocks_display() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"\x1b[?2026ha\x1b[?2026l"))
            .unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.presentation.held());
        tx.send(Output::from_bytes(b"\x1b[?2026hb")).unwrap();
        assert!(a.output_event(false, |_| false));
        assert!(!a.presentation.held());
        assert_eq!(a.display_cursor().0, (0, 2));
        assert!(!a.tab().term.modes().sync_output);
    }

    #[test]
    fn background_data_never_holds_the_front_tab_and_switch_resize_exit_release_storage() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[1].tabs[0]);
        bg.send(Output::from_bytes(b"\x1b[?2026hbackground"))
            .unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.presentation.held());
        let tx = connect_output(a.tab_mut());
        let start = |a: &mut App| {
            tx.send(Output::from_bytes(b"\x1b[?2026hx")).unwrap();
            a.output_event(false, |_| true);
            assert!(a.presentation.held());
        };
        start(&mut a);
        a.select(1);
        assert_eq!(a.tab().term.row_text(0), "background");
        assert!(!a.tab().term.modes().sync_output);
        assert!(!a.presentation.held());
        a.select(0);
        start(&mut a);
        a.resize(1200, 700);
        assert!(!a.presentation.held());
        assert!(!a.tab().term.modes().sync_output);
        start(&mut a);
        tx.send(Output::End("done".into())).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.presentation.held());
        assert_eq!(a.tab().status.as_deref(), Some("done"));
    }

    #[test]
    fn sparse_frames_store_only_used_cells_and_release_them_on_selection() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().term = hayatty_vt::Terminal::new(120, 40, Default::default());
        tx.send(Output::from_bytes(b"abc\r\n\r\nxy\x1b[?2026hhidden"))
            .unwrap();
        a.output_event(false, |_| true);
        let f = a.presentation.frame.as_ref().unwrap();
        assert_eq!(f.cells.len(), 5);
        assert_eq!(f.cells.capacity(), 5);
        assert_eq!(a.display_row(0).0.len(), 3);
        assert!(a.display_row(1).0.is_empty());
        assert_eq!(a.display_row(2).0.len(), 2);
        a.click(a.left() + PAD + 1, TOP + 1);
        assert!(!a.presentation.held());
        assert!(a.selection.is_some());
        assert_eq!(a.display_row(2).0.len(), 120);
    }

    #[test]
    fn holds_are_skipped_in_history_and_cluster_storage_counts_towards_the_limit() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = hayatty_vt::Terminal::new(16, 3, Default::default());
        t.feed("one\r\ntwo\r\nthree\r\ne\u{301}".as_bytes());
        let cells_and_rows = size_of::<Frame>()
            + 9 * size_of::<Cell>()
            + 3 * size_of::<Row>()
            + size_of_val(t.styles().entries());
        assert!(Frame::capture(a.tab(), cells_and_rows).is_none());
        assert!(Frame::capture(a.tab(), MAX_FRAME_BYTES).is_some());
        a.scroll(false, 1);
        assert!(!a.tab().history.rows.is_empty());
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"\x1b[?2026hx\r\ny")).unwrap();
        a.output_event(false, |_| panic!());
        assert!(!a.presentation.held());
        assert_eq!(a.tab().term.row_text(2), "y");
        a.scroll(false, -10);
        tx.send(Output::from_bytes(b"z")).unwrap();
        assert!(a.output_event(false, |_| panic!()));
        assert!(!a.presentation.held());
        tx.send(Output::from_bytes(b"\x1b[?2026l\x1b[?2026hnext"))
            .unwrap();
        a.output_event(false, |_| true);
        assert_eq!(a.display_cursor().0, (2, 2));
        assert!(a.presentation.held());
    }

    #[test]
    fn command_actions_follow_the_displayed_prompt_until_the_new_frame_is_shown() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let t = &mut a.tab_mut().term;
        *t = hayatty_vt::Terminal::new(20, 3, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07first\r\n\x1b]133;C\x07one\r\n\x1b]133;D;0\x07");
        let first = a.block().unwrap().prompt;
        tx.send(Output::from_bytes(
            b"\x1b[?2026h\x1b]133;A\x07$ \x1b]133;B\x07second\r\n\x1b]133;C\x07two\r\nmore\r\n",
        ))
        .unwrap();
        a.output_event(false, |_| true);
        assert_eq!(a.block_at(0).unwrap().prompt, first);
        assert_eq!(a.copy_part(Part::Output), "one");
        assert!(a.presentation.held());
        tx.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
        a.output_event(false, |_| panic!());
        assert_ne!(a.block_at(0).unwrap().prompt, first);
        assert!(a.copy_part(Part::Output).starts_with("two"));
    }
}
