//! Track changes since the last completed paint. The bitmap is scratch space,
//! never a copy of the window that needs to survive an idle period.
mod guides;

use super::*;
use guides::Guides;
use hayatty_vt::TextPos;
use std::ops::Range;

pub(super) const RELEASE: usize = SYNC_TIMER + 2;

struct Band {
    rows: Range<usize>,
    part: Section,
    rect: RECT,
}

enum Section {
    Rows,
    Pane(usize, crate::app::panes::Area),
    Headers(Range<usize>),
    Title,
    Status,
}

#[derive(Clone, Copy, Default)]
struct Bars {
    title: bool,
    status: bool,
}

struct Pending {
    band: Band,
    bars: Bars,
    shifted: bool,
}

#[derive(Default)]
struct History {
    top: Option<TextPos>,
    // タイトルバーに固定した出力の名前。履歴を消すと、同じ出力でも名前が変わる。
    pinned: Option<String>,
    positions: Vec<TextPos>,
    count: usize,
}

impl History {
    fn top(app: &App) -> Option<TextPos> {
        app.tab().history.rows.first().map(|row| TextPos {
            line: row.line,
            cell: row.cell_start,
        })
    }

    fn bars(&self, app: &App) -> Bars {
        Bars {
            title: self.pinned.as_deref() != app.pinned_name(),
            status: self.top.is_some() != Self::top(app).is_some(),
        }
    }

    fn presented(&mut self, app: &App) {
        if self.pinned.as_deref() != app.pinned_name() {
            self.pinned = app.pinned_name().map(String::from);
        }
        self.top = Self::top(app);
        self.count = app.tab().history.rows.len();
        if self.top.is_none() {
            self.positions = Vec::new();
        } else {
            self.positions.clear();
            self.positions.extend(app.tab().visible_rows());
        }
    }

    fn slide(&self, app: &App) -> Option<Slide> {
        let rows = app.tab().term.rows();
        let old = &self.positions;
        if old.len() != rows || app.hovered_link().is_some() || matches!(app.hover, Target::More(_))
        {
            return None;
        }
        let first = Self::top(app)?;
        let (source, dest) = if first > old[0] {
            (old.binary_search(&first).ok()?, 0)
        } else {
            (0, app.tab().visible_rows().position(|pos| pos == old[0])?)
        };
        let shift = dest as isize - source as isize;
        let length = rows - source.max(dest);
        if shift == 0
            || !app
                .tab()
                .visible_rows()
                .skip(dest)
                .take(length)
                .eq(old[source..source + length].iter().copied())
        {
            return None;
        }
        Some(Slide {
            area: 0..rows,
            target: dest..dest + length,
            shift,
        })
    }
}

// Physical row IDs are a permutation, so the surviving part of a single
// scroll has exactly one source. A second, incompatible move falls back.
struct Slide {
    area: Range<usize>,
    target: Range<usize>,
    shift: isize,
}

impl Slide {
    fn find(previous: &[u16], app: &App) -> Option<Self> {
        let term = &app.tab().term;
        let rows = term.rows();
        if rows != previous.len() || matches!(app.hover, Target::More(_)) {
            return None;
        }
        let changed = |&r: &usize| app.display_row_id(r) != previous[r];
        let start = (0..rows).find(changed)?;
        let end = (start..rows).rfind(changed)? + 1;
        let area = start..end;
        let first = app.display_row_id(start);
        let source = area.clone().find(|&r| previous[r] == first)?;
        let up = source - start;
        let down = area.len() - up;
        let (target, shift) = if up <= down {
            (start..end - up, -(up as isize))
        } else {
            (start + down..end, down as isize)
        };
        if !target.clone().all(|r| {
            r.checked_add_signed(-shift)
                .is_some_and(|src| previous[src] == app.display_row_id(r))
        }) {
            return None;
        }
        Some(Self {
            area,
            target,
            shift,
        })
    }

    /// `row` の画素が移る前にあった行。
    fn source(&self, row: usize) -> usize {
        if self.target.contains(&row) {
            row.saturating_add_signed(-self.shift)
        } else {
            row
        }
    }

    /// 分割先の色や境界線が、画素と一緒に違う行へ移った。
    fn recolors(&self, preview: Option<&paint::PreviewRows>, row: usize) -> bool {
        preview.is_some_and(|p| p.moved(self.source(row), row))
    }

    fn pixels(&self, app: &App, dpi: f32) -> i32 {
        self.shift as i32 * RowGrid::new(app.font.line_height(), dpi).pixels()
    }

    fn move_window(&self, hwnd: HWND, app: &App, dpi: f32) -> bool {
        let mut rect = Band::new(app, dpi, self.area.clone()).rect;
        // 端末のすべての行を表す帯は、最後の行の下の余白も含む。余白まで動かすと、画面の外へ
        // 出た行の画素が余白に残り、描き直す行には入らない。
        let grid = RowGrid::new(app.font.line_height(), dpi);
        rect.bottom = grid.device(logical_rows(app, &self.area).end);
        (unsafe { GetUpdateRect(hwnd, null_mut(), 0) == 0 })
            && scroll_window(hwnd, rect, self.pixels(app, dpi))
    }
}

fn scroll_window(hwnd: HWND, rect: RECT, dy: i32) -> bool {
    // Windows invalidates exposed pixels, including any portion whose
    // source was obscured. Never read the window DC as a backing store.
    unsafe {
        ScrollWindowEx(
            hwnd,
            0,
            dy,
            &rect,
            &rect,
            null_mut(),
            null_mut(),
            SW_INVALIDATE,
        ) != 0
    }
}

fn pane_updates(
    app: &App,
    damage: &OutputDamage,
    dpi: f32,
    mut transfer: impl FnMut(RECT, i32) -> bool,
) -> Option<(Vec<crate::app::panes::Band>, Bars)> {
    let updates = app.pane_updates(damage, dpi, |part, shift| {
        let rows = app.workspace().tabs[part.index].term.rows();
        let rect = Band::pane(app, dpi, part.index, part.scroll_area(), 0..rows).rect;
        let dy = shift * RowGrid::new(app.font.line_height(), dpi).pixels();
        transfer(rect, dy)
    })?;
    let bars = Bars {
        title: updates.title,
        status: updates.status,
    };
    Some((updates.bands, bars))
}

// 絵文字の位置は DPI の倍率を掛ける前の行の上端で記録する。
fn logical_rows(app: &App, rows: &Range<usize>) -> Range<i32> {
    let top = |row: usize| TOP + row as i32 * app.font.line_height();
    top(rows.start)..top(rows.end)
}

impl Band {
    fn new(app: &App, dpi: f32, rows: Range<usize>) -> Self {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let y = logical_rows(app, &rows);
        let grid = RowGrid::new(app.font.line_height(), dpi);
        let rect = RECT {
            left: px(app.left()),
            top: grid.device(y.start),
            right: px(app.width),
            bottom: if rows.start == 0 && rows.end == app.grid_rows() {
                grid.device(y.end).max(px(app.height - BOTTOM))
            } else {
                grid.device(y.end)
            },
        };
        Self {
            rows,
            part: Section::Rows,
            rect,
        }
    }

    fn pane(
        app: &App,
        dpi: f32,
        index: usize,
        area: crate::app::panes::Area,
        rows: Range<usize>,
    ) -> Self {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let grid = RowGrid::new(app.font.line_height(), dpi);
        let y = |r: usize| grid.device(area.top + r as i32 * app.font.line_height());
        let rect = RECT {
            left: px(area.left),
            right: px(area.left + area.width),
            top: y(rows.start),
            bottom: y(rows.end),
        };
        Self {
            rect,
            rows,
            part: Section::Pane(index, area),
        }
    }

    fn headers(app: &App, dpi: f32, headers: Range<usize>) -> Self {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let (left, right) = app.header_edges(&headers);
        let rect = RECT {
            left: px(left),
            top: px(BAR),
            right: px(right),
            bottom: px(BAR + 41),
        };
        Self {
            rows: 0..0,
            part: Section::Headers(headers),
            rect,
        }
    }

    fn bar(app: &App, dpi: f32, title: bool) -> Self {
        let px = |v: i32| (v as f32 * dpi).round() as i32;
        let (left, top, bottom, part) = if title {
            (0, 0, BAR, Section::Title)
        } else {
            (app.left(), app.height - BOTTOM, app.height, Section::Status)
        };
        let rect = RECT {
            left: px(left),
            top: px(top),
            right: px(app.width),
            bottom: px(bottom),
        };
        Self {
            rect,
            part,
            rows: 0..0,
        }
    }

    fn strips(app: &App, dpi: f32, bars: Bars) -> impl Iterator<Item = Self> {
        bars.title
            .then(|| Self::bar(app, dpi, true))
            .into_iter()
            .chain(
                app.dirty_headers()
                    .map(move |slots| Self::headers(app, dpi, slots)),
            )
            .chain(bars.status.then(|| Self::bar(app, dpi, false)))
    }

    // Check the holes between strips too. The bounding rectangle alone
    // cannot distinguish an exposed area from a combined row/header paint.
    fn covers(&self, dst: HDC, mut r: RECT, app: &App, dpi: f32, bars: Bars) -> bool {
        let mut left = r.left;
        let mut top = self.rect.top;
        let mut bottom = self.rect.top;
        let gap = |left, top, right, bottom| {
            left < right
                && top < bottom
                && unsafe {
                    RectVisible(
                        dst,
                        &RECT {
                            left,
                            top,
                            right,
                            bottom,
                        },
                    ) != 0
                }
        };
        if bars.title {
            let title = Self::bar(app, dpi, true).rect;
            let next = app.dirty_headers().next().map_or(self.rect.top, |slots| {
                Self::headers(app, dpi, slots).rect.top
            });
            if gap(r.left, title.bottom, self.rect.left, r.bottom)
                || gap(self.rect.left, title.bottom, r.right, next)
            {
                return false;
            }
            r.top = r.top.max(next);
            r.left = r.left.max(self.rect.left);
            left = r.left;
        }
        if r.left < self.rect.left || r.right > self.rect.right {
            return false;
        }
        if bars.status {
            let status = Self::bar(app, dpi, false).rect;
            if gap(r.left, self.rect.bottom, r.right, status.top) {
                return false;
            }
            r.bottom = r.bottom.min(self.rect.bottom);
        }
        if r.top >= r.bottom {
            return true;
        }
        for slots in app.dirty_headers() {
            let h = Self::headers(app, dpi, slots).rect;
            if gap(left, h.top, h.left, h.bottom) {
                return false;
            }
            top = h.top;
            bottom = h.bottom;
            left = h.right;
        }
        r.top >= top
            && r.bottom <= self.rect.bottom
            && !gap(left, top, r.right, bottom)
            && !gap(r.left, bottom, r.right, self.rect.top)
    }
}

// A running command can extend through the last row. On completion
// invalidate that whole suffix, including the old line below its new end.
#[derive(Default, PartialEq)]
struct Commands {
    first: Option<TextPos>,
    last: Option<(TextPos, Option<TextPos>, Option<i32>)>,
    /// ステータスバーに操作を出していれば、選んだコマンドが対象かどうか。
    actions: Option<bool>,
}

impl Commands {
    fn current(app: &App) -> Self {
        let (first, last) = app.display_commands();
        Self {
            first,
            last,
            actions: app.command_actions(),
        }
    }

    fn changed_from(&self, app: &App) -> usize {
        let tab = app.tab();
        let rows = tab.term.rows();
        let after = Self::current(app);
        if (self.first, self.last) == (after.first, after.last) || tab.term.alternate_screen() {
            return rows;
        }
        if app.holding_frame() {
            // The terminal may already hold commands that are not displayed.
            return 0;
        }
        let commands = tab.term.commands();
        let Some(mut prompt) = after.first else {
            return 0;
        };
        if let Some((old, end, status)) = self.last {
            if self.first != after.first {
                return 0;
            }
            let Ok(index) = commands.binary_search_by_key(&old, |block| block.prompt) else {
                return 0;
            };
            let previous = &commands[index];
            // Several complete commands can arrive in a single wake. Skip
            // the previous command only if it was already final last time.
            prompt = if end.is_some() && previous.end == end && previous.status == status {
                commands.get(index + 1).map_or(old, |c| c.prompt)
            } else {
                old
            };
        }
        tab.visible_rows()
            .position(|start| {
                start.line > prompt.line
                    || (start.line == prompt.line
                        && start.cell.saturating_add(tab.term.cols() as u32) >= prompt.cell)
            })
            .unwrap_or(rows)
    }
}

/// 昇順に並んだ `rows` に含まれるかを、上の行から順に答える。
fn among(rows: impl Iterator<Item = usize>) -> impl FnMut(usize) -> bool {
    let mut rows = rows.peekable();
    move |row| {
        while rows.next_if(|&next| next < row).is_some() {}
        rows.peek() == Some(&row)
    }
}

fn covers(rect: &RECT, update: &RECT) -> bool {
    update.left >= rect.left
        && update.top >= rect.top
        && update.right <= rect.right
        && update.bottom <= rect.bottom
}

/// 1 回の描画でここまでに描いた帯を、すべて収めるビットマップの大きさと種類。
#[derive(Default)]
struct Extent {
    width: i32,
    height: i32,
    direct: bool,
}

/// 直近 1〜2 秒の描画で使った、一番高い帯。
#[derive(Default)]
struct Tallest {
    since: Option<Instant>,
    before: i32,
    current: i32,
}

impl Tallest {
    fn add(&mut self, now: Instant, height: i32) -> i32 {
        let since = *self.since.get_or_insert(now);
        // 描画の間隔によらず同じ早さで忘れるように、最初の描画から 1 秒ごとに区切る。
        let seconds = now.duration_since(since).as_secs();
        if seconds > 0 {
            self.since = Some(since + Duration::from_secs(seconds));
            let last = std::mem::take(&mut self.current);
            self.before = if seconds == 1 { last } else { 0 };
        }
        self.current = self.current.max(height);
        self.current.max(self.before)
    }
}

#[derive(Default)]
pub(super) struct Repaint {
    damage: OutputDamage,
    commands: Commands,
    guides: Guides,
    history: History,
    highlight: Option<Highlight>,
    previous: Vec<u16>,
    pending: Option<Pending>,
    buffer: Option<Buffer>,
    drawn: Extent,
    tallest: Tallest,
    /// 点滅のために無効にした範囲。
    cursor: Option<Band>,
    /// カーソルの範囲だけの、点灯と消灯の絵。点滅が続く間だけ持つ。
    phases: [Option<Buffer>; 2],
    /// ウィンドウ全体を描いた回数。写す範囲は更新範囲で切り取られるので、画素では分からない。
    #[cfg(test)]
    pub(super) full_paints: usize,
}

impl Repaint {
    fn band(&self, app: &App, dpi: f32) -> Option<Band> {
        let mut rows = self.damage.rows(app, dpi)?;
        // A drag can change either end before WM_PAINT. The update region
        // below keeps the disjoint rows even if a second move reverses it.
        if self.highlight.is_some()
            || self.commands != Commands::current(app)
            || app.selection.is_some()
            || app.search_range().is_some()
            || self.history.top.is_some()
            || !app.tab().history.rows.is_empty()
        {
            rows = 0..app.tab().term.rows();
        } else {
            for row in self.guides.changed_rows(app, None) {
                rows = join(&rows, &(row..row + 1));
            }
        }
        if let Some(cell) = &self.cursor {
            rows = join(&rows, &cell.rows);
        }
        // 無効にした行の文字は、描く前に元へ戻ることがある。更新範囲には残っているので、
        // 帯から外すとウィンドウ全体を描き直すことになる。
        if let Some(pending) = &self.pending {
            rows = join(&rows, &pending.band.rows);
        }
        Some(Band::new(app, dpi, rows))
    }

    fn changes(
        &self,
        app: &App,
        band: &Band,
        emoji: Option<&mut EmojiRenderer>,
        apply: impl FnOnce(&Slide) -> bool,
        mut visit: impl FnMut(Range<usize>),
    ) -> Option<Slide> {
        if self.damage.reverse_video_changed(app) {
            visit(band.rows.clone());
            return None;
        }
        let term = &app.tab().term;
        let mut old_cursor = self.damage.cursor;
        let guides = self.commands.changed_from(app);
        let history = app.tab().history.rows.len();
        let moved = self.history.top != History::top(app) || self.history.count != history;
        let pointer = app.pointer_damage();
        // ScrollWindowEx already moved pixels. A second input can return
        // to the original row before WM_PAINT records the first move.
        if history != 0
            && (guides < term.rows()
                || app.reading_dirty
                || self.pending.as_ref().is_some_and(|p| p.shifted))
        {
            visit(band.rows.clone());
            return None;
        }
        if moved {
            // A history row is immutable at a fixed width. Require the
            // entire overlap to match, including wrapped cell offsets.
            // Scrolling dismisses a link before invalidation, but its underline
            // still belongs to the previous frame.
            let slide = (history != 0
                && pointer.rows.iter().all(Range::is_empty)
                && self.highlight.is_none()
                && app.selection.is_none()
                && app.search_range().is_none()
                && !app.holding_frame()
                && self.damage.scroll == Some(app.display_scroll())
                && !(0..term.rows()).any(|row| app.display_dirty(row)))
            .then(|| self.history.slide(app))
            .flatten()
            .filter(apply);
            let Some(slide) = slide else {
                visit(band.rows.clone());
                return None;
            };
            if let Some(emoji) = emoji {
                emoji.scroll_rows(
                    logical_rows(app, &slide.area),
                    slide.shift as i32 * app.font.line_height(),
                );
            }
            let mut marked = among(self.guides.changed_rows(app, Some(&slide)));
            let preview = paint::PreviewRows::new(app);
            runs(
                band.rows.clone(),
                |row| {
                    !slide.target.contains(&row)
                        || row == slide.target.start
                        || marked(row)
                        || slide.recolors(preview.as_ref(), row)
                },
                &mut visit,
            );
            drop(marked);
            return Some(slide);
        }
        let current = Highlight::new(app);
        if history != 0 {
            if self.damage.scroll != Some(app.display_scroll()) || app.holding_frame() {
                visit(band.rows.clone());
                return None;
            }
            let mut marked = among(self.guides.changed_rows(app, None));
            runs(
                band.rows.clone(),
                |row| {
                    marked(row)
                        || Highlight::changed(self.highlight, current, row, None)
                        || pointer.row_changed(row, row)
                        // 出力の描画を待つ間に変わった、カーソルの点灯と消灯も含める。
                        || self.cursor.as_ref().is_some_and(|cell| cell.rows.contains(&row))
                        || (row >= history && app.display_dirty(row - history))
                },
                &mut visit,
            );
            return None;
        }
        let slide = if self.damage.scroll != Some(app.display_scroll()) {
            let slide = Slide::find(&self.previous, app);
            let Some(slide) = slide.filter(|_| self.damage.scroll.is_some()).filter(apply) else {
                visit(band.rows.clone());
                return None;
            };
            // 転送が成功してから、空いた行を描き直す前に移す。
            if let Some(emoji) = emoji {
                emoji.scroll_rows(
                    logical_rows(app, &slide.area),
                    slide.shift as i32 * app.font.line_height(),
                );
            }
            if slide.area.contains(&old_cursor) {
                old_cursor = old_cursor.saturating_add_signed(slide.shift);
            }
            Some(slide)
        } else {
            None
        };
        // 同じ所に同じ形で残るカーソルは描き直さない。画素を移すと、前のカーソルも一緒に動く。
        let cursor = slide.is_some() || self.damage.cursor_moved(app);
        let moved = slide.as_ref().map(|s| (&s.target, s.shift));
        let mut marked = among(self.guides.changed_rows(app, slide.as_ref()));
        let preview = slide.as_ref().and_then(|_| paint::PreviewRows::new(app));
        let source = |row: usize| slide.as_ref().map_or(row, |s| s.source(row));
        runs(
            band.rows.clone(),
            |r| {
                r >= guides
                    || marked(r)
                    || (cursor && (r == old_cursor || r == app.display_cursor().0.0))
                    || self.cursor.as_ref().is_some_and(|cell| cell.rows.contains(&r))
                    || self.damage.text_changed(app, r)
                    // 画素と一緒に移った強調が、いまの強調と食い違う行を直す。
                    || Highlight::changed(self.highlight, current, r, moved)
                    // The pointer stays put when identical links scroll past it.
                    || pointer.row_changed(source(r), r)
                    || slide.as_ref().is_some_and(|s| {
                        s.recolors(preview.as_ref(), r)
                        // First command dots depend on the preceding row. The rows
                        // vacated by the move must be painted even if no text arrived.
                            || r == s.target.start
                            || r == s.area.end
                            || (s.area.contains(&r) && !s.target.contains(&r))
                    })
            },
            &mut visit,
        );
        drop(marked);
        slide
    }

    fn bars(&self, app: &App) -> Bars {
        let mut bars = self.history.bars(app);
        bars.status |= self.commands.actions != Commands::current(app).actions;
        let pointer = app.pointer_damage();
        bars.title |= pointer.title;
        bars.status |= pointer.status;
        bars
    }

    // A hover can move back before WM_PAINT. Its invalid rectangle still needs a paint.
    fn include_pending_bars(&self, mut bars: Bars) -> Bars {
        if let Some(pending) = &self.pending {
            bars.status |= pending.bars.status;
            bars.title |= pending.bars.title;
        }
        bars
    }

    /// `invalidate` で無効にした範囲が、描かれるのを待っている。
    pub(super) fn scheduled(&self) -> bool {
        self.pending.is_some()
    }

    /// 前回の描画から変わった所だけを無効にする。何も変わっていなければ false を返す。
    pub(super) fn invalidate(
        &mut self,
        hwnd: HWND,
        app: &App,
        emoji: Option<&mut EmojiRenderer>,
    ) -> bool {
        let dpi = scale(hwnd);
        if app.split_view() {
            let ready = self.pending.is_none();
            let mut shifted = false;
            if let Some((parts, bars)) = pane_updates(app, &self.damage, dpi, |rect, dy| {
                // After the first move, the only invalid pixels belong to
                // earlier, disjoint panes. Never move a pending frame twice.
                let moved = ready
                    && (shifted || unsafe { GetUpdateRect(hwnd, null_mut(), 0) == 0 })
                    && scroll_window(hwnd, rect, dy);
                shifted |= moved;
                moved
            }) {
                // A blink delayed until the next output frame can be in a different pane.
                let mut changed = !parts.is_empty() || self.cursor.is_some();
                let bars = self.include_pending_bars(bars);
                for strip in Band::strips(app, dpi, bars) {
                    changed = true;
                    if unsafe { InvalidateRect(hwnd, &strip.rect, 0) } == 0 {
                        return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
                    }
                }
                if let Some(cell) = &self.cursor
                    && unsafe { InvalidateRect(hwnd, &cell.rect, 0) } == 0
                {
                    return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
                }
                for part in parts {
                    let band = Band::pane(app, dpi, part.index, part.area, part.rows);
                    if unsafe { InvalidateRect(hwnd, &band.rect, 0) } == 0 {
                        return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
                    }
                }
                if changed {
                    self.pending = Some(Pending {
                        band: Band::new(app, dpi, 0..app.grid_rows()),
                        bars,
                        shifted,
                    });
                }
                return changed;
            }
            self.pending = None;
            return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
        }
        let Some(band) = self.band(app, dpi) else {
            self.pending = None;
            return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
        };
        let mut ok = true;
        let mut changed = false;
        let shift = self.changes(
            app,
            &band,
            emoji,
            |s| self.pending.is_none() && s.move_window(hwnd, app, dpi),
            |rows| {
                changed = true;
                let rect = Band::new(app, dpi, rows).rect;
                // SAFETY: Windows copies the rectangle into its update region.
                ok &= unsafe { InvalidateRect(hwnd, &rect, 0) != 0 };
            },
        );
        let bars = self.include_pending_bars(self.bars(app));
        for strip in Band::strips(app, dpi, bars) {
            changed = true;
            let rect = strip.rect;
            ok &= unsafe { InvalidateRect(hwnd, &rect, 0) != 0 };
        }
        if !ok {
            self.pending = None;
            return unsafe { InvalidateRect(hwnd, null(), 0) != 0 };
        }
        if changed {
            self.pending = Some(Pending {
                band,
                bars,
                shifted: shift.is_some(),
            });
        }
        changed
    }

    // カーソルの範囲。端数の倍率でも、塗る側と同じ丸め方をする。
    fn cursor_cell(app: &App, dpi: f32) -> Option<Band> {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let grid = RowGrid::new(app.font.line_height(), dpi);
        let [x, y, w, h] = paint::Cursor::new(app)?.area;
        let row = app.display_cursor().0.0;
        Some(Band {
            rows: row..row + 1,
            part: if app.split_view() {
                Section::Pane(app.workspace().active, app.pane_area())
            } else {
                Section::Rows
            },
            rect: RECT {
                left: px(x),
                top: grid.device(y),
                right: px(x + w),
                bottom: grid.device(y + h),
            },
        })
    }

    /// 点滅で変わる範囲だけを無効にする。`now` が偽なら、次の出力の描画まで待つ。
    pub(super) fn invalidate_cursor(&mut self, hwnd: HWND, app: &App, now: bool) {
        let dpi = scale(hwnd);
        self.cursor = Self::cursor_cell(app, dpi);
        if !app.split_view() {
            self.include_cursor(app, dpi);
        }
        if now && let Some(cell) = &self.cursor {
            // SAFETY: Windows copies the rectangle into its update region.
            unsafe { InvalidateRect(hwnd, &cell.rect, 0) };
        }
    }

    // 見出しだけの更新が先に待っていても、全体を描き直さずに 1 回で済ませる。
    fn include_cursor(&mut self, app: &App, dpi: f32) {
        if let (Some(Pending { band, .. }), Some(cell)) = (&mut self.pending, &self.cursor) {
            *band = Band::new(app, dpi, join(&band.rows, &cell.rows));
        }
    }

    /// 点滅だけの更新なら、用意した絵を移して終える。false なら通常の描画に進む。
    /// 出力の更新範囲、間引き、作業用のビットマップの期限には触れない。
    pub(super) fn paint_cursor(
        &mut self,
        hwnd: HWND,
        app: &mut App,
        resources: &mut RenderResources,
    ) -> bool {
        let Some(cell) = self.cursor.take() else {
            return false;
        };
        // SAFETY: BeginPaint clips the destination to the invalid part of the cell.
        unsafe {
            let mut update = RECT::default();
            if GetUpdateRect(hwnd, &mut update, 0) == 0 || !covers(&cell.rect, &update) {
                return false;
            }
            let mut ps = PAINTSTRUCT::default();
            let dst = BeginPaint(hwnd, &mut ps);
            if !dst.is_null() {
                self.copy_cursor(dst, resources, app, scale(hwnd), &cell);
            }
            EndPaint(hwnd, &ps);
        }
        if !app.blinking() {
            self.phases = Default::default();
        }
        true
    }

    fn copy_cursor(
        &mut self,
        dst: HDC,
        resources: &mut RenderResources,
        app: &mut App,
        dpi: f32,
        cell: &Band,
    ) {
        let r = cell.rect;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let omit = app.omit_cursor;
        if self.phases.iter().all(Option::is_none) {
            // 両方を一度に描いておき、以後の点滅では書体にも絵文字にも触れない。
            for (omit, phase) in [false, true].into_iter().zip(&mut self.phases) {
                app.omit_cursor = omit;
                *phase = Buffer::create(dst, w, h, false)
                    .inspect(|buffer| draw(buffer.dc, resources, app, dpi, Some(cell)));
            }
            app.omit_cursor = omit;
        }
        // SAFETY: each bitmap covers the entire cell.
        let copied = self.phases[usize::from(omit)]
            .as_ref()
            .is_some_and(|phase| unsafe {
                BitBlt(dst, r.left, r.top, w, h, phase.dc, 0, 0, SRCCOPY) != 0
            });
        if !copied {
            draw(dst, resources, app, dpi, None);
        }
    }

    /// 端末の全部の行を描き終えた。
    #[cfg(test)]
    fn presented(&mut self, app: &mut App, dpi: f32) {
        let rows = app.tab().term.rows();
        self.presented_rows(app, dpi, 0..rows);
    }

    /// `rows` を描き終え、ウィンドウの全体がいまの表示になった。
    fn presented_rows(&mut self, app: &mut App, dpi: f32, rows: impl Iterator<Item = usize>) {
        let term = &app.tab().term;
        self.previous.clear();
        self.previous
            .extend((0..term.rows()).map(|r| app.display_row_id(r)));
        self.highlight = Highlight::new(app);
        self.history.presented(app);
        self.commands = Commands::current(app);
        self.guides.presented(app);
        app.reading_dirty = false;
        self.damage.presented_rows(app, dpi, rows);
    }

    fn copy(
        &mut self,
        dst: HDC,
        resources: &mut RenderResources,
        app: &App,
        dpi: f32,
        rect: RECT,
        band: Option<&Band>,
    ) {
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let rows = band.map(|b| b.rows.clone());
        // 分割先の色は、画素を読めるビットマップでは表を引くだけで重ねられる。
        let direct = matches!(app.hover, Target::Split(_))
            || !app.split_view() && cell_cache::needed(app, rows);
        let drawn = &mut self.drawn;
        drawn.width = drawn.width.max(w);
        drawn.height = drawn.height.max(h);
        drawn.direct |= direct;
        if self
            .buffer
            .as_ref()
            .is_none_or(|b| b.width < w || b.height < h || (direct && !b.dib.accessible()))
        {
            // いまの帯だけに合わせると、先に描いた帯のために次の描画でも作り直す。
            self.buffer = Buffer::create(dst, drawn.width, drawn.height, drawn.direct);
        }
        if let Some(buffer) = &mut self.buffer {
            if band.is_none() {
                buffer.fill_edges(app, dpi, w, h);
            }
            buffer.draw(resources, app, dpi, band);
            // SAFETY: the source bitmap covers the entire strip.
            if unsafe { BitBlt(dst, rect.left, rect.top, w, h, buffer.dc, 0, 0, SRCCOPY) } != 0 {
                return;
            }
        }
        draw(dst, resources, app, dpi, None);
    }

    /// 1 回の描画を終えるたびに呼ぶ。最近の帯に比べて大きすぎるビットマップは手放す。
    fn trim(&mut self, now: Instant) {
        let drawn = std::mem::take(&mut self.drawn);
        let tallest = self.tallest.add(now, drawn.height);
        if self.buffer.as_ref().is_some_and(|b| b.height > 4 * tallest) {
            self.buffer = None;
        }
    }

    pub(super) fn release(&mut self, hwnd: HWND, resources: &mut RenderResources) {
        resources.marks = Vec::new();
        resources.cells.release();
        resources.tiles = Vec::new();
        resources.tint = None;
        self.damage.release();
        self.history.positions = Vec::new();
        if let Some(emoji) = &mut resources.emoji {
            emoji.release_images();
        }
        unsafe { KillTimer(hwnd, RELEASE) };
        self.buffer = None;
        self.tallest = Tallest::default();
    }

    pub(super) fn paint(&mut self, hwnd: HWND, app: &mut App, resources: &mut RenderResources) {
        let dpi = scale(hwnd);
        self.cursor = None;
        self.phases = Default::default();
        // SAFETY: BeginPaint clips the destination to the actual invalid region.
        // A larger update (e.g. an input event before WM_PAINT) wins over the band.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dst = BeginPaint(hwnd, &mut ps);
            let r = ps.rcPaint;
            let pending = self.pending.take();
            if !dst.is_null() && r.right > r.left && r.bottom > r.top {
                let band = pending.filter(|p| p.band.covers(dst, r, app, dpi, p.bars));
                #[cfg(feature = "measure-ui")]
                crate::measure::wheel::painting(hwnd, app, dpi, band.is_none());
                #[cfg(feature = "measure-ui")]
                crate::measure::commands::presented(app, band.is_none());
                let mut painted = Vec::new();
                if let Some(pending) = &band {
                    for strip in Band::strips(app, dpi, pending.bars) {
                        self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
                    }
                }
                if band.is_some() && app.split_view() {
                    for (index, area) in app.panes() {
                        runs(
                            0..app.workspace().tabs[index].term.rows(),
                            |row| {
                                let strip = Band::pane(app, dpi, index, area, row..row + 1);
                                RectVisible(dst, &strip.rect) != 0
                            },
                            |rows| {
                                let strip = Band::pane(app, dpi, index, area, rows);
                                self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
                            },
                        );
                    }
                } else if let Some(Pending { band, .. }) = band {
                    // Include any extra invalidation inside the bounds (e.g.
                    // an uncovered part of a scroll), preserving gaps between rows.
                    runs(
                        band.rows,
                        |row| {
                            let strip = Band::new(app, dpi, row..row + 1);
                            RectVisible(dst, &strip.rect) != 0
                        },
                        |rows| {
                            let strip = Band::new(app, dpi, rows);
                            self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
                            #[cfg(feature = "measure-ui")]
                            crate::measure::headers::rows_painted(app, &strip.rows);
                            painted.push(strip.rows);
                        },
                    );
                } else {
                    let mut rect = RECT::default();
                    GetClientRect(hwnd, &mut rect);
                    self.copy(dst, resources, app, dpi, rect, None);
                    painted.push(0..app.tab().term.rows());
                    #[cfg(test)]
                    {
                        self.full_paints += 1;
                    }
                }
                self.trim(Instant::now());
                self.presented_rows(app, dpi, painted.into_iter().flatten());
                // 記録した後に呼ぶ。予約できなければ、いま記録した分も残さない。
                if SetTimer(hwnd, RELEASE, 1000, None) == 0 {
                    self.release(hwnd, resources);
                }
            }
            EndPaint(hwnd, &ps);
        }
    }
}

#[cfg(any(test, feature = "measure-ui"))]
impl Repaint {
    fn draw_pane_updates(
        &mut self,
        dst: HDC,
        app: &App,
        resources: &mut RenderResources,
        dpi: f32,
        available: bool,
    ) -> Option<usize> {
        let (parts, bars) = pane_updates(app, &self.damage, dpi, |r, dy| {
            if !available {
                return false;
            }
            let top = r.top + dy.max(0);
            // SAFETY: the source and destination overlap inside the same pane.
            unsafe {
                BitBlt(
                    dst,
                    r.left,
                    top,
                    r.right - r.left,
                    r.bottom - r.top - dy.abs(),
                    dst,
                    r.left,
                    top - dy,
                    SRCCOPY,
                ) != 0
            }
        })?;
        for strip in Band::strips(app, dpi, bars) {
            self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
        }
        let mut count = 0;
        for part in parts {
            count += part.rows.len();
            let strip = Band::pane(app, dpi, part.index, part.area, part.rows);
            self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
        }
        Some(count)
    }

    /// Paint the changes as `invalidate` and `paint` do, with a bitmap in place
    /// of the window. Return the number of rows, or `None` after a full paint.
    pub(super) fn draw_update(
        &mut self,
        dst: HDC,
        app: &mut App,
        resources: &mut RenderResources,
    ) -> Option<usize> {
        let dpi = 1.;
        if app.split_view()
            && let Some(count) = self.draw_pane_updates(dst, app, resources, dpi, true)
        {
            self.presented_rows(app, dpi, std::iter::empty());
            self.trim(Instant::now());
            return Some(count);
        }
        let mut parts = Vec::new();
        let band = self.band(app, dpi);
        if let Some(band) = &band {
            let slide = |slide: &Slide| {
                let r = Band::new(app, dpi, slide.target.clone()).rect;
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let from = r.top - slide.pixels(app, dpi);
                // SAFETY: GDI copies overlapping parts of one bitmap in a safe order.
                unsafe { BitBlt(dst, r.left, r.top, w, h, dst, r.left, from, SRCCOPY) != 0 }
            };
            let emoji = resources.emoji.as_deref_mut();
            self.changes(app, band, emoji, slide, |rows| parts.push(rows));
            for strip in Band::strips(app, dpi, self.bars(app)) {
                self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
            }
            for rows in &parts {
                let strip = Band::new(app, dpi, rows.clone());
                self.copy(dst, resources, app, dpi, strip.rect, Some(&strip));
            }
            self.presented_rows(app, dpi, parts.iter().cloned().flatten());
        } else {
            let window = RECT {
                left: 0,
                top: 0,
                right: app.width,
                bottom: app.height,
            };
            self.copy(dst, resources, app, dpi, window, None);
            let rows = app.tab().term.rows();
            self.presented_rows(app, dpi, 0..rows);
        }
        self.trim(Instant::now());
        band.map(|_| parts.iter().map(Range::len).sum())
    }
}

#[cfg(feature = "measure-ui")]
pub(super) fn draw_full(buffer: &mut Buffer, resources: &mut RenderResources, app: &App) {
    buffer.draw(resources, app, 1., None);
}

fn draw(dc: HDC, resources: &mut RenderResources, app: &App, dpi: f32, band: Option<&Band>) {
    draw_surface(dc, None, resources, app, dpi, band);
}

fn draw_surface(
    dc: HDC,
    dib: Option<&mut cell_cache::Bitmap>,
    resources: &mut RenderResources,
    app: &App,
    dpi: f32,
    band: Option<&Band>,
) {
    unsafe {
        let saved = SaveDC(dc);
        SetBkMode(dc, TRANSPARENT as i32);
        let updated = band.map(|b| match b.part {
            Section::Rows => logical_rows(app, &b.rows),
            Section::Pane(_, area) => {
                let offset = area.top - TOP;
                let y = logical_rows(app, &b.rows);
                y.start + offset..y.end + offset
            }
            Section::Headers(_) => BAR..BAR + 41,
            Section::Title => 0..BAR,
            Section::Status => app.height - BOTTOM..app.height,
        });
        let editor = app.rename.as_ref();
        resources.picking = editor.is_some_and(|editor| editor.picker.is_some());
        let mut canvas = Surface::for_paint(dc, dpi, &app.font, resources, updated);
        // A strip may reuse the DIB from a previous full repaint.
        canvas.cache_ascii = dib.is_some() && band.is_none() && !app.split_view();
        canvas.dib = dib;
        if let Some(band) = band
            && !matches!(band.part, Section::Rows)
        {
            canvas.origin = (band.rect.left, band.rect.top);
            match &band.part {
                Section::Headers(slots) => paint::headers(app, &mut canvas, slots.clone()),
                Section::Title => paint::titlebar(app, &mut canvas),
                Section::Status => paint::status_bar(app, &mut canvas),
                Section::Pane(index, area) => {
                    paint::pane_rows(app, &mut canvas, *index, *area, band.rows.clone())
                }
                Section::Rows => unreachable!(),
            }
        } else if let Some(band) = band {
            canvas.origin = (band.rect.left, band.rect.top);
            let height = app.font.line_height();
            // 既定色を切り替えると、最終行とステータスバーの間の余白も変わる。
            if band.rows.start == 0 && band.rows.end == app.grid_rows() {
                let end = TOP + band.rows.end as i32 * height;
                if end < app.height - BOTTOM {
                    canvas.rect(
                        app.left(),
                        end,
                        app.width - app.left(),
                        app.height - BOTTOM - end,
                        0,
                        app.terminal_background(),
                    );
                }
            }
            canvas.rows(Some(height));
            canvas.rect(
                app.left(),
                TOP + band.rows.start as i32 * height,
                app.width - app.left(),
                band.rows.len() as i32 * height,
                0,
                app.terminal_background(),
            );
            paint::terminal_rows(app, &mut canvas, band.rows.clone());
            paint::split_preview(app, &mut canvas, logical_rows(app, &band.rows));
        } else {
            paint::draw(app, &mut canvas);
            #[cfg(feature = "measure-ui")]
            crate::measure::headers::full_paint();
            #[cfg(feature = "measure-ui")]
            crate::measure::drag::full_paint();
        }
        RestoreDC(dc, saved);
    }
}

pub(super) struct Buffer {
    pub(super) dc: HDC,
    pub(super) dib: cell_cache::Bitmap,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Buffer {
    // ウィンドウの大きさは切り捨てて論理座標に直すので、倍率によっては、右端と下端に
    // 1〜2 画素が余る。前に描いた帯の画素を見せないように、余りだけを先に塗る。
    fn fill_edges(&self, app: &App, dpi: f32, w: i32, h: i32) {
        let px = |n: i32| (n as f32 * dpi).round() as i32;
        let (right, bottom) = (px(app.width), px(app.height));
        for (left, top) in [(right, 0), (0, bottom)] {
            if left < w && top < h {
                let rect = RECT {
                    left,
                    top,
                    right: w,
                    bottom: h,
                };
                // SAFETY: the buffer owns the DC, and GDI owns the brush.
                unsafe {
                    SetDCBrushColor(self.dc, rgb(app.colors().base));
                    FillRect(self.dc, &rect, GetStockObject(DC_BRUSH));
                }
            }
        }
    }

    fn draw(&mut self, resources: &mut RenderResources, app: &App, dpi: f32, band: Option<&Band>) {
        let dib = self.dib.accessible().then_some(&mut self.dib);
        draw_surface(self.dc, dib, resources, app, dpi, band);
    }
    pub(super) fn new(dst: HDC, width: i32, height: i32) -> Option<Self> {
        Self::create(dst, width, height, true)
    }
    pub(super) fn create(dst: HDC, width: i32, height: i32, direct: bool) -> Option<Self> {
        // SAFETY: select the bitmap only into its own memory DC. On failure,
        // release each object already created before drawing directly.
        unsafe {
            let dc = CreateCompatibleDC(dst);
            if dc.is_null() {
                return None;
            }
            let Some(dib) = cell_cache::Bitmap::new(dst, width, height, direct) else {
                DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, dib.bitmap());
            if old.is_null() {
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                dib,
                old,
                width,
                height,
            })
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{app, connect_output};
    use crate::shell::Output;

    #[test]
    fn history_title_and_status_can_change_without_redrawing_the_sidebar_or_tabs() {
        let a = app();
        let bars = Bars {
            title: true,
            status: true,
        };
        let band = Band::new(&a, 1., 0..a.tab().term.rows());
        let r = RECT {
            left: 0,
            top: 0,
            right: a.width,
            bottom: a.height,
        };
        // SAFETY: the memory DC and its private bitmap outlive this clip.
        unsafe {
            let reference = GetDC(null_mut());
            let dst = Buffer::new(reference, a.width, a.height);
            ReleaseDC(null_mut(), reference);
            let dst = dst.unwrap();
            assert!(!band.covers(dst.dc, r, &a, 1., bars));
            ExcludeClipRect(dst.dc, 0, BAR, a.left(), a.height);
            ExcludeClipRect(
                dst.dc,
                a.left(),
                band.rect.bottom,
                a.width,
                a.height - BOTTOM,
            );
            assert!(!band.covers(dst.dc, r, &a, 1., bars));
            ExcludeClipRect(dst.dc, a.left(), BAR, a.width, band.rect.top);
            assert!(band.covers(dst.dc, r, &a, 1., bars));
        }
    }

    #[test]
    fn scrolling_identical_links_repaints_the_pointer_and_the_moved_highlight() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        let line = b"https://example.com\r\n";
        a.tab_mut().term.feed(&line.repeat(60));
        let x = a.left() + PAD + 1;
        let y = TOP + 4 * a.font.line_height() + 1;
        a.update_hover(Target::Screen, x, y);
        assert_eq!(a.hovered_link().unwrap().start.0, 4);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(line);
        let band = repaint.band(&a, 1.).unwrap();
        let mut rows = Vec::new();
        let slide = repaint.changes(&a, &band, None, |_| true, |r| rows.extend(r));
        assert_eq!(slide.unwrap().shift, -1);
        assert!(rows.contains(&3) && rows.contains(&4));
        assert!(!rows.contains(&2));
    }

    #[test]
    fn repaint_when_source_pixels_are_unavailable_or_the_view_changes() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        a.tab_mut().term.feed(&b"history\r\n".repeat(40));
        a.tab_mut().term.feed("\x1b[8;1H✅\x1b[20;1H".as_bytes());
        let mut resources = RenderResources::default();
        pixels_with(&a, 1., None, &mut resources);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"tail\r\n");
        let band = repaint.band(&a, 1.).unwrap();
        let mut parts = Vec::new();
        let mut attempted = false;
        let slide = repaint.changes(
            &a,
            &band,
            resources.emoji.as_deref_mut(),
            |_| {
                attempted = true;
                false
            },
            |r| parts.push(r),
        );
        assert!(attempted && slide.is_none());
        let emoji = resources.emoji.as_mut().unwrap();
        assert!(emoji.visible());
        emoji.begin(Some(logical_rows(&a, &(7..8))));
        assert!(!emoji.visible());
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], 0..a.tab().term.rows());
        for dpi in [1.25, 1.5, 1.75, 2.] {
            assert!(repaint.band(&a, dpi).is_none());
        }
        a.scroll(false, 1);
        assert_eq!(repaint.band(&a, 1.).unwrap().rows, 0..a.tab().term.rows());
    }

    fn apply_strip(a: &App, dpi: f32, screen: &mut [u32], width: usize, strip: &Band) {
        let update = pixels(a, dpi, Some(strip));
        let r = strip.rect;
        for (row, src) in screen
            .chunks_exact_mut(width)
            .skip(r.top as usize)
            .zip(update.chunks_exact((r.right - r.left) as usize))
        {
            row[r.left as usize..r.right as usize].copy_from_slice(src);
        }
    }

    fn apply_strips(a: &App, dpi: f32, screen: &mut [u32], width: usize, bars: Bars) {
        for strip in Band::strips(a, dpi, bars) {
            apply_strip(a, dpi, screen, width, &strip);
        }
    }

    #[test]
    fn pane_scroll_matches_full_paint() {
        for dpi in [1., 1.25] {
            let mut screen = None;
            let mut repaint = Repaint::default();
            let mut resources = RenderResources::default();
            crate::app::panes::tests::exercise_pane_scroll(dpi, |a, label, success| {
                let px = |v: i32| (v as f32 * dpi).round() as i32;
                let (w, h) = (px(a.width), px(a.height));
                let dst = screen
                    .get_or_insert_with(|| Buffer::new(null_mut(), w, h).unwrap())
                    .dc;
                let count = repaint.draw_pane_updates(dst, a, &mut resources, dpi, success);
                if count.is_none() {
                    draw(dst, &mut resources, a, dpi, None);
                }
                let actual = capture(w, h, |dc| unsafe {
                    assert_ne!(BitBlt(dc, 0, 0, w, h, dst, 0, 0, SRCCOPY), 0);
                });
                let expected = pixels(a, dpi, None);
                // プレビューの色変換表と GDI では予約バイトが異なる。表示する RGB を比べる。
                let mask = if matches!(a.hover, Target::Split(_)) {
                    0xffffff
                } else {
                    u32::MAX
                };
                if let Some(i) = actual
                    .iter()
                    .zip(&expected)
                    .position(|(x, y)| (x ^ y) & mask != 0)
                {
                    panic!(
                        "{label}, dpi {dpi}: ({}, {}) {:#010x} != {:#010x}",
                        i % w as usize,
                        i / w as usize,
                        actual[i],
                        expected[i]
                    );
                }
                repaint.presented(a, dpi);
                count
            });
        }
    }

    #[test]
    fn split_overlays_match_full_paint() {
        let dpi = 1.;
        let mut screen = Vec::new();
        let mut repaint = Repaint::default();
        crate::app::panes::tests::exercise_pane_damage(|a, label| {
            let updates = pane_updates(a, &repaint.damage, dpi, |_, _| false);
            if let Some((parts, bars)) = &updates {
                let width = a.width as usize;
                apply_strips(a, dpi, &mut screen, width, *bars);
                for part in parts {
                    let strip = Band::pane(a, dpi, part.index, part.area, part.rows.clone());
                    apply_strip(a, dpi, &mut screen, width, &strip);
                }
                let expected = pixels(a, dpi, None);
                if let Some(i) = screen.iter().zip(expected).position(|(x, y)| *x != y) {
                    panic!("{label}: ({}, {})", i % width, i / width);
                }
            } else {
                screen = pixels(a, dpi, None);
            }
            repaint.presented(a, dpi);
            updates.map(|(parts, _)| parts)
        });
    }

    fn apply_updates(
        a: &App,
        dpi: f32,
        screen: &mut [u32],
        band: &Band,
        slide: Option<Slide>,
        parts: Vec<Range<usize>>,
        resources: &mut RenderResources,
    ) {
        let w = band.rect.right as usize;
        if let Some(s) = slide {
            let r = Band::new(a, dpi, s.target.clone()).rect;
            let old = screen.to_vec();
            for y in r.top..r.bottom {
                let at = y as usize * w;
                let from = (y - s.pixels(a, dpi)) as usize * w;
                screen[at + r.left as usize..at + w]
                    .copy_from_slice(&old[from + r.left as usize..from + w]);
            }
        }
        for rows in parts {
            let strip = Band::new(a, dpi, rows);
            let update = pixels_with(a, dpi, Some(&strip), resources);
            let r = strip.rect;
            for (row, src) in screen
                .chunks_exact_mut(w)
                .skip(r.top as usize)
                .zip(update.chunks_exact((r.right - r.left) as usize))
            {
                row[r.left as usize..].copy_from_slice(src);
            }
        }
    }

    #[test]
    fn command_updates_and_action_strips_match_full_paint() {
        for dpi in [1., 1.25, 1.5] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for text in [
                "\x1b[8;1H\x1b]133;A\x07$ \x1b]133;B\x07first",
                "\r\n\x1b]133;C\x07result",
                "\x1b]9;4;1;42\x07",
                "\r\n\x1b]133;D;1\x07",
                "\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07",
                "ok\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
                "long\r\n\x1b]133;C\x07",
                &"長い出力\r\n".repeat(30),
                "\x1b]133;D;1\x07\x1b]133;A\x07$ \x1b]133;B\x07",
                "one\r\n\x1b]133;C\x07result\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07result\r\n\x1b]133;D;1\x07\x1b]133;A\x07$ \x1b]133;B\x07",
                "\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07",
            ] {
                tx.send(Output::from_bytes(text.as_bytes())).unwrap();
                assert!(a.handle_wake());
                let band = repaint
                    .band(&a, dpi)
                    .unwrap_or_else(|| panic!("full {text:?}"));
                let w = band.rect.right as usize;
                apply_strips(&a, dpi, &mut screen, w, repaint.bars(&a));
                let mut parts = Vec::new();
                let slide = repaint.changes(&a, &band, None, |_| true, |rows| parts.push(rows));
                apply_updates(
                    &a,
                    dpi,
                    &mut screen,
                    &band,
                    slide,
                    parts,
                    &mut RenderResources::default(),
                );
                let expected = pixels(&a, dpi, None);
                if let Some(i) = screen.iter().zip(expected).position(|(a, b)| *a != b) {
                    panic!("dpi {dpi}, {text:?}, ({}, {})", i % w, i / w);
                }
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn pending_history_shift_cannot_be_undone_by_skipping_the_next_paint() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(&b"history\r\n".repeat(100)))
            .unwrap();
        assert!(a.handle_wake());
        a.scroll(false, 6);
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.);
        a.scroll(false, 3);
        let band = repaint.band(&a, 1.).unwrap();
        let slide = repaint.changes(&a, &band, None, |_| true, |_| {}).unwrap();
        assert_eq!(slide.shift, 3);
        repaint.pending = Some(Pending {
            band,
            bars: Bars::default(),
            shifted: true,
        });
        a.scroll(false, -3);
        let band = repaint.band(&a, 1.).unwrap();
        let mut parts = Vec::new();
        assert!(
            repaint
                .changes(
                    &a,
                    &band,
                    None,
                    |_| panic!("already moved"),
                    |r| parts.push(r)
                )
                .is_none()
        );
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], 0..a.tab().term.rows());
    }

    #[test]
    fn history_links_selections_and_live_output_do_not_move_stale_pixels() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(
            &b"https://example.com text\r\n".repeat(90),
        ))
        .unwrap();
        assert!(a.handle_wake());
        let mut repaint = Repaint::default();
        let assert_replay = |a: &App, repaint: &Repaint| {
            let band = repaint.band(a, 1.).unwrap();
            let mut parts = Vec::new();
            assert!(
                repaint
                    .changes(
                        a,
                        &band,
                        None,
                        |_| panic!("unexpected transfer"),
                        |r| parts.push(r)
                    )
                    .is_none()
            );
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0], 0..a.tab().term.rows());
        };
        a.scroll(false, 6);
        let x = a.left() + PAD + 2;
        let y = TOP + a.font.line_height() + 1;
        a.update_hover(Target::Screen, x, y);
        assert!(a.hovered_link().is_some());
        repaint.presented(&mut a, 1.);
        a.scroll(false, 3);
        assert_replay(&a, &repaint);
        a.update_hover(Target::None, 0, 0);
        a.click(x, y);
        a.drag(x + 12, TOP - 2);
        repaint.presented(&mut a, 1.);
        assert!(a.selection_scroll_tick());
        assert_replay(&a, &repaint);
        a.finish_selection();
        a.scroll(false, -3);
        repaint.presented(&mut a, 1.);
        tx.send(Output::from_bytes(b"\x1b[2;3Hnew")).unwrap();
        assert!(a.handle_wake());
        tx.send(Output::from_bytes(b"\x1b[2;3H")).unwrap();
        a.handle_wake();
        assert_replay(&a, &repaint);
        repaint.presented(&mut a, 1.);
        assert!(!a.reading_dirty);
        a.toggle_history_search();
        assert!(a.searching());
        assert!(repaint.band(&a, 1.).is_none());
    }

    #[test]
    fn wheel_damage_matches_full_paint_across_both_history_edges() {
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let mut text = String::new();
            for code in [1, 0, 1] {
                text.push_str("\x1b]133;A\x07$ \x1b]133;B\x07build\r\n\x1b]133;C\x07");
                for line in 0..36 {
                    text.push_str(&format!(
                        "{code} {line:02} {}\x1b[32m東京\x1b[0m ✅\r\n",
                        "abc".repeat(if line % 5 == 0 { 30 } else { 3 })
                    ));
                }
                text.push_str(&format!("\x1b]133;D;{code}\x07"));
            }
            tx.send(Output::from_bytes(text.as_bytes())).unwrap();
            a.handle_wake();
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            let mut slides = 0;
            let mut titles = 0;
            for lines in [
                3,
                3,
                3,
                6,
                3,
                3,
                3,
                1,
                -1,
                20,
                3,
                i32::MAX,
                -3,
                -20,
                -3,
                -1,
                -2,
                -i32::MAX,
            ] {
                a.scroll(false, lines);
                let band = repaint.band(&a, dpi).unwrap();
                let w = band.rect.right as usize;
                let bars = repaint.history.bars(&a);
                titles += usize::from(bars.title);
                apply_strips(&a, dpi, &mut screen, w, bars);
                let mut parts = Vec::new();
                let slide = repaint.changes(&a, &band, None, |_| true, |rows| parts.push(rows));
                slides += usize::from(slide.is_some());
                apply_updates(
                    &a,
                    dpi,
                    &mut screen,
                    &band,
                    slide,
                    parts,
                    &mut RenderResources::default(),
                );
                let expected = pixels(&a, dpi, None);
                if let Some(i) = screen.iter().zip(expected).position(|(a, b)| *a != b) {
                    panic!("dpi {dpi}, lines {lines}, ({}, {})", i % w, i / w);
                }
                repaint.presented(&mut a, dpi);
            }
            assert!(titles >= 2);
            assert!(slides >= 6);
            assert!(repaint.history.positions.is_empty());
        }
    }

    #[test]
    fn word_line_and_cleared_highlights_match_full_paint() {
        for dpi in [1., 1.25, 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut()
                .term
                .feed("hello 日本語\r\nsecond line\r\n".as_bytes());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for clicks in [2, 3, 1] {
                a.click_count(a.left() + PAD + 2, TOP + 2, clicks);
                a.finish_selection();
                assert_eq!(a.selection.is_some(), clicks != 1);
                let band = repaint.band(&a, dpi).unwrap();
                let mut parts = Vec::new();
                let slide = repaint.changes(&a, &band, None, |_| false, |r| parts.push(r));
                assert!(!parts.is_empty());
                apply_updates(
                    &a,
                    dpi,
                    &mut screen,
                    &band,
                    slide,
                    parts,
                    &mut RenderResources::default(),
                );
                assert!(screen == pixels(&a, dpi, None), "{dpi}, {clicks} clicks");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn selection_damage_matches_full_repaint() {
        for dpi in [1., 1.25, 1.5] {
            for (history, alt) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut a = app();
                let tx = connect_output(a.tab_mut());
                tx.send(Output::from_bytes(
                    b"\x1b]133;A\x07$ test\x1b]133;C\x07\r\n",
                ))
                .unwrap();
                tx.send(Output::from_bytes(
                    &"0123456789 日本 ✅ https://example.com\r\n"
                        .repeat(if history { 50 } else { 17 })
                        .into_bytes(),
                ))
                .unwrap();
                a.handle_wake();
                if history {
                    a.scroll(false, 24);
                }
                let x = a.left() + PAD;
                let y = TOP + a.font.line_height() / 2;
                let cw = a.font.cell_width();
                let lh = a.font.line_height();
                a.update_hover(Target::Screen, x + 20 * cw, y + 7 * lh);
                a.local_click(
                    x + 6 * cw,
                    y + 5 * lh,
                    1,
                    MouseModifiers {
                        alt,
                        ..Default::default()
                    },
                );
                let mut repaint = Repaint::default();
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for (step, (row, col)) in [(5, 9), (8, 9), (9, 9), (9, 24), (2, 4), (4, 8), (5, 6)]
                    .into_iter()
                    .enumerate()
                {
                    assert!(a.drag(x + col * cw, y + row * lh));
                    if step == 3 && !history {
                        tx.send(Output::from_bytes(b"\x1b[16;1Hchanged")).unwrap();
                        assert!(a.handle_wake());
                    }
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let slide =
                        repaint.changes(&a, &band, None, |_| false, |rows| parts.push(rows));
                    if step == 0 {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0], 5..6);
                    }
                    if step == 2 {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0], if alt { 9..10 } else { 8..10 });
                    }
                    if step == 3 && !history {
                        assert!(parts.iter().any(|r| r.contains(&15)));
                    }
                    apply_updates(
                        &a,
                        dpi,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let expected = pixels(&a, dpi, None);
                    if let Some(i) = screen.iter().zip(expected).position(|(a, b)| *a != b) {
                        let w = band.rect.right as usize;
                        panic!(
                            "{dpi}, step {step}, history {history}, alt {alt}, ({},{})",
                            i % w,
                            i / w
                        );
                    }
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    #[test]
    fn output_moves_the_pixels_around_a_kept_selection() {
        for dpi in [1., 1.25, 1.5, 2.] {
            for kind in ["word", "text", "rectangle"] {
                let mut a = app();
                let tx = connect_output(a.tab_mut());
                let line = "0123456789 日本 path/file.rs:12\r\n";
                tx.send(Output::from_bytes(line.repeat(30).as_bytes()))
                    .unwrap();
                assert!(a.handle_wake());
                let (cw, lh) = (a.font.cell_width(), a.font.line_height());
                let (x, y) = (a.left() + PAD, TOP + lh / 2);
                if kind == "word" {
                    a.click_count(x + 20 * cw, y + 4 * lh, 2);
                } else {
                    let modifiers = MouseModifiers {
                        alt: kind == "rectangle",
                        ..Default::default()
                    };
                    a.local_click(x + 3 * cw, y + 3 * lh, 1, modifiers);
                    assert!(a.drag(x + 14 * cw, y + 6 * lh));
                }
                a.finish_selection();
                assert!(a.range().is_some());
                let copied = a.copy();
                let mut repaint = Repaint::default();
                let mut resources = RenderResources::default();
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                // The last lines push every selected row into the history.
                let steps = [
                    "next\r\n",
                    "日本\r\ntwo\r\n",
                    "typed",
                    "\x1b[18;4Hedit\x1b[20;1H",
                ]
                .into_iter()
                .chain(["\r\nmore"; 8]);
                for (step, output) in steps.enumerate() {
                    tx.send(Output::from_bytes(output.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    if dpi == 1. {
                        let painted: usize = parts.iter().map(Range::len).sum();
                        assert_eq!(slide.is_some(), output.contains('\n'));
                        assert!(painted <= 6, "{kind}, step {step}: {parts:?}");
                    }
                    apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                    let label = format!("{dpi}, {kind}, step {step}");
                    assert!(screen == pixels(&a, dpi, None), "{label}");
                    repaint.presented(&mut a, dpi);
                }
                assert_eq!(a.copy(), copied);
            }
        }
    }
    /// 全面を描いた画面と違う所。CI でだけ起きる失敗を、場所と値と、描き直しても同じかで絞り込む。
    fn difference(a: &App, dpi: f32, screen: &[u32], width: usize) -> Option<String> {
        let expected = pixels(a, dpi, None);
        let wrong: Vec<_> = (0..screen.len())
            .filter(|&i| screen[i] != expected[i])
            .map(|i| (i % width, i / width))
            .collect();
        let &(x, y) = wrong.first()?;
        let (left, right) = (
            wrong.iter().map(|p| p.0).min()?,
            wrong.iter().map(|p| p.0).max()?,
        );
        let bottom = wrong.last()?.1;
        let steady = pixels(a, dpi, None) == expected;
        let row = |from: &[u32]| {
            let colors = from[y * width + left..=y * width + right].iter().take(24);
            colors
                .map(|c| format!(" {:06x}", c & 0xff_ffff))
                .collect::<String>()
        };
        Some(format!(
            "({x},{y}): {} pixels in x {left}..={right}, y {y}..={bottom}, a second full paint is {}\n\
             partial{}\nfull   {}",
            wrong.len(),
            if steady { "the same" } else { "different" },
            row(screen),
            row(&expected),
        ))
    }

    // Paint only the changed bars, headers and rows, and compare the window with a full paint.
    fn update_headers(
        a: &mut App,
        dpi: f32,
        repaint: &mut Repaint,
        screen: &mut [u32],
        label: &str,
    ) -> Range<usize> {
        let band = repaint.band(a, dpi).unwrap();
        let w = band.rect.right as usize;
        apply_strips(a, dpi, screen, w, repaint.bars(a));
        let mut parts = Vec::new();
        let slide = repaint.changes(a, &band, None, |_| true, |rows| parts.push(rows));
        let painted = parts.clone();
        let mut resources = RenderResources::default();
        apply_updates(a, dpi, screen, &band, slide, parts, &mut resources);
        if let Some(wrong) = difference(a, dpi, screen, w) {
            panic!("{label}, {wrong}");
        }
        repaint.presented_rows(a, dpi, painted.into_iter().flatten());
        assert!(a.headers.ranges().next().is_none());
        band.rows
    }

    #[test]
    fn pointer_moves_repaint_only_what_was_and_is_highlighted() {
        let text = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07".to_owned()
            + "see https://example.invalid/one and https://example.invalid/two\r\nplain\r\n"
            + "https://example.invalid/"
            + &"wrapped".repeat(20)
            + "\r\n"
            + &"see https://example.invalid/one and https://example.invalid/two\r\n".repeat(12);
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            tx.send(Output::from_bytes(text.as_bytes())).unwrap();
            assert!(a.handle_wake());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            let (x, y) = (a.left() + PAD + 1, TOP + 1);
            // A cell of the terminal, another target, or output below the pointer.
            let cell = |row: i32, col: i32| (Target::Screen, x + col * cw, y + row * lh, "");
            let part = |target: Target| (target, 0, 0, "");
            let print = |text: &'static str| (Target::Screen, -1, 0, text);
            for (step, moves) in [
                vec![cell(1, 6)],
                vec![cell(1, 40)],
                vec![cell(2, 1)],
                vec![cell(4, 2)],
                vec![cell(3, 30), cell(5, 1), cell(6, 6)],
                vec![print("x")],
                vec![print("\r\nnext")],
                vec![cell(7, 6), print("\r\nmore\r\nlines")],
                vec![cell(8, 6), print("\x1b[H\x1b[J")],
                vec![part(Target::More(0))],
                vec![part(Target::Tab(0))],
                vec![part(Target::Close(0)), print("y")],
                vec![part(Target::Tab(1))],
                vec![part(Target::Settings)],
                vec![part(Target::Toggle), part(Target::About)],
                vec![part(Target::Quit)],
                vec![part(Target::Filter)],
                vec![part(Target::Copy(crate::app::Part::Output))],
                vec![part(Target::GridSize)],
                vec![part(Target::None)],
            ]
            .into_iter()
            .enumerate()
            {
                for (target, x, y, output) in moves {
                    if output.is_empty() {
                        a.update_hover(target, x, y);
                    } else {
                        tx.send(Output::from_bytes(output.as_bytes())).unwrap();
                        assert!(a.handle_wake());
                    }
                }
                let label = format!("{dpi}, step {step}");
                assert!(repaint.band(&a, dpi).is_some(), "{label}");
                update_headers(&mut a, dpi, &mut repaint, &mut screen, &label);
            }
            // The sidebar has no area of its own.
            a.update_hover(Target::Workspace(0), 0, 0);
            assert!(repaint.band(&a, dpi).is_none());
        }
    }
    #[test]
    fn an_open_search_repaints_only_its_field_and_the_changed_rows() {
        // The buttons, by their distance from the right edge.
        const KANA: i32 = 130;
        const PREVIOUS: i32 = 86;
        const NEXT: i32 = 54;
        enum Step {
            Type(&'static str),
            Output(&'static str),
            Press(i32),
        }
        use Step::{Output as Print, Press, Type};
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let log = "alpha beta ガンマ\r\nplain\r\n".repeat(16) + "$ ";
            tx.send(Output::from_bytes(log.as_bytes())).unwrap();
            assert!(a.handle_wake());
            a.toggle_history_search();
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (i, step) in [
                Print("one\r\n"),
                Type("b"),
                Type("eta"),
                Print("two\r\nthree\r\n"),
                Press(PREVIOUS),
                Press(NEXT),
                // The found text is overwritten, then every match is gone from the screen.
                Print("\x1b[H\x1b[Jbeta\r\nnew\x1b[20;1H"),
                Print("\x1b[H\x1b[Jgone\x1b[20;1H"),
                Print("\r\nlast"),
                Type("?"),
                Print("\r\nmiss"),
                Type("\x08"),
                Press(KANA),
                Type("\x08\x08\x08\x08がんま"),
                Print("\r\nガンマ\r\n"),
                Press(NEXT),
            ]
            .into_iter()
            .enumerate()
            {
                match step {
                    Type(text) => drop(a.write(text)),
                    Print(bytes) => tx.send(Output::from_bytes(bytes.as_bytes())).unwrap(),
                    Press(offset) => {
                        let x = a.width - offset;
                        a.local_click(x, BAR + 20, 1, Default::default());
                    }
                }
                for _ in 0..3 {
                    a.handle_wake();
                }
                let label = format!("{dpi}, step {i}");
                assert!(repaint.band(&a, dpi).is_some(), "{label}");
                update_headers(&mut a, dpi, &mut repaint, &mut screen, &label);
            }
        }
    }
    #[test]
    fn a_shared_tab_repaints_its_header_and_the_changed_rows() {
        use crate::mcp::{Permission, Phase, Share, TestConnection};
        for (dpi, index) in [1., 1.25, 1.5, 1.75, 2.]
            .into_iter()
            .flat_map(|dpi| [(dpi, 0), (dpi, 1)])
        {
            let mut a = app();
            let fg = connect_output(a.tab_mut());
            let (tx, woken) = std::sync::mpsc::channel();
            let wake = std::sync::Arc::new(move || {
                let _ = tx.send(());
            });
            let tab = &mut a.spaces[0].tabs[index];
            tab.share = Some(Share::prepare(1, tab.id, None, Permission::ReadOnly, wake).unwrap());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            let wait = || {
                woken
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .expect("shared tab notification")
            };
            let share = a.spaces[0].tabs[index].share.as_ref();
            let client = TestConnection::open(&share.unwrap().target).unwrap();
            wait();
            // The connection alone changes the mark. Typed text then only repaints its row.
            for (phase, input) in [
                (None, ""),
                (Some(Phase::Connected), "\x1b[3;1Hx"),
                (None, "y"),
                (Some(Phase::Paused), ""),
                (Some(Phase::Connected), "z"),
            ] {
                if let Some(phase) = phase {
                    let share = a.spaces[0].tabs[index].share.as_ref();
                    share.unwrap().transition(phase);
                }
                if !input.is_empty() {
                    fg.send(Output::from_bytes(input.as_bytes())).unwrap();
                }
                assert!(a.handle_wake());
                assert_eq!(a.headers.ranges().next().is_some(), input != "y");
                let label = format!("{dpi}, tab {index}, {phase:?}, {input:?}");
                let rows = update_headers(&mut a, dpi, &mut repaint, &mut screen, &label);
                assert_eq!(rows.is_empty(), input.is_empty(), "{label}");
            }
            drop(client);
            wait();
            assert!(a.handle_wake());
            assert!(a.spaces[0].tabs[index].share.is_none());
            let label = format!("{dpi}, tab {index}, closed");
            assert!(update_headers(&mut a, dpi, &mut repaint, &mut screen, &label).is_empty());
        }
    }

    #[test]
    fn a_numbered_tab_matches_full_paint_after_replacing_an_ellipsis() {
        let dpi = 1.5;
        for sidebar in [false, true] {
            let mut a = app();
            a.sidebar = sidebar;
            a.resize(640, 360);
            let width = (a.width as f32 * dpi) as usize;
            let expected = pixels(&a, dpi, None);
            assert_eq!(a.tab().display_name(), "test 2");

            a.tab_mut().custom_name = Some("test …".into());
            let mut screen = pixels(&a, dpi, None);
            assert!(screen != expected);
            a.tab_mut().custom_name = None;
            apply_strip(&a, dpi, &mut screen, width, &Band::headers(&a, dpi, 1..2));
            assert!(screen == expected, "sidebar {sidebar}");
        }
    }

    #[test]
    fn tab_headers_match_full_paint_alone_and_with_input() {
        // Without the monospaced font Windows substitutes one, and the marks still match.
        let scales = [1., 1.25, 1.5, 1.75, 2.];
        for (dpi, (font, title)) in scales.into_iter().flat_map(|dpi| {
            [
                (crate::preferences::DEFAULT_FONT, "日本語の長い見出し"),
                ("Cascadia Mono", "◐ 日本語の長い見出し"),
                ("BIZ UDGothic", "⠋ Build"),
            ]
            .map(|case| (dpi, case))
        }) {
            let title = format!("\x1b]2;{title}\x07");
            let mut a = app();
            a.font.family = font.into();
            let fg = connect_output(a.tab_mut());
            let bg = connect_output(&mut a.spaces[0].tabs[0]);
            a.hover = Target::Close(0);
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (update, input) in [
                ("\x1b]9;4;1;100\x07", ""),
                ("\x1b]9;4;1;5\x07", "\x1b[3;1Hx"),
                ("\x1b]9;4;0\x07", "\x1b]9;4;3\x07"),
                (title.as_str(), "\x1b[6;1Hy"),
            ] {
                bg.send(Output::from_bytes(update.as_bytes())).unwrap();
                assert!(a.handle_wake());
                if !input.is_empty() {
                    fg.send(Output::from_bytes(input.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                }
                assert_eq!(a.headers.ranges().next().unwrap().start, 0);
                let label = format!("{dpi}, {update:?}");
                let rows = update_headers(&mut a, dpi, &mut repaint, &mut screen, &label);
                assert_eq!(rows.is_empty(), !input.starts_with("\x1b["));
            }
        }
    }

    #[test]
    fn separated_updates_and_scrolling_match_full_paint() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            for i in 0..19 {
                a.tab_mut()
                    .term
                    .feed(format!("{i:02} \x1b[41m日本語\x1b[0m\r\n").as_bytes());
            }
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (step, bytes) in [
                "\x1b[1;1HX\x1b[20;1HY",
                "\r\nnext",
                "\x1b[2S",
                "\x1b[T",
                "\x1b[4;15r\x1b[S",
                "\x1b[2T",
                "\x1b[r\x1b[?1049h",
                "alternate\r\nabc\x1b[20;1H",
                "\r\nmore",
                "\r\n1\r\n2 \x1b[42m日本\x1b[0m\r\n3\r\n4\r\n5\r\n6",
                "\x1b[?1049l",
                "\x1b[1;1H\x1b]133;A\x07prompt\x1b]133;B\x07",
                "\x1b[20;1H\r\noutput",
                "\r\x1b[1m汉字例\x1b[0m",
                "\r\n한글文字",
            ]
            .into_iter()
            .enumerate()
            {
                a.tab_mut().term.feed(bytes.as_bytes());
                let full = pixels(&a, dpi, None);
                if let Some(band) = repaint.band(&a, dpi) {
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    if step == 0 {
                        assert_eq!(parts, [0..1, 19..20]);
                    }
                    if dpi == 1. && (1..=5).contains(&step) {
                        assert!(slide.is_some(), "step {step}");
                        assert!(parts.iter().map(Range::len).sum::<usize>() <= 6);
                    }
                    if step == 9 {
                        // 速いログと同じく、先頭の行と、下に空いた行に分かれる。
                        assert_eq!(slide.as_ref().map(|s| s.shift), Some(-6));
                        assert_eq!(parts, [0..1, 13..20]);
                    }
                    if step == 13 {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0], 19..20);
                    }
                    if step == 14 {
                        assert_eq!(slide.as_ref().map(|s| s.shift), Some(-1));
                    }
                    apply_updates(
                        &a,
                        dpi,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let w = band.rect.right as usize;
                    let mismatch = screen.iter().zip(&full).position(|(a, b)| a != b);
                    assert!(
                        mismatch.is_none(),
                        "dpi {dpi}, step {step}, pixel {:?}",
                        mismatch.map(|i| (i % w, i / w))
                    );
                } else {
                    assert!(matches!(step, 6 | 10 | 11));
                    screen = full;
                }
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn the_tallest_band_is_kept_for_one_to_two_seconds() {
        let start = Instant::now();
        let mut tallest = Tallest::default();
        for (ms, height, expected) in [
            (0, 900, 900),
            (999, 16, 900),
            (1000, 16, 900),
            (1999, 16, 900),
            (2000, 16, 16),
            (2700, 80, 80),
            (3990, 16, 80),
            // 前の描画が遅れても、忘れる時刻はずれない。
            (4000, 16, 16),
            (4100, 80, 80),
            // 描画のない 1 秒の区間を挟んだら、その前の高さは数えない。
            (6000, 16, 16),
        ] {
            let now = start + Duration::from_millis(ms);
            assert_eq!(tallest.add(now, height), expected, "{ms} ms");
        }
    }

    #[test]
    fn the_bands_of_a_paint_share_one_bitmap() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        // 最後の行だけが、画素を直接扱えるビットマップを必要とする。
        let text = "log\x1b[20;1H日本語で進み具合を示す行";
        a.tab_mut().term.feed(text.as_bytes());
        assert!(!cell_cache::needed(&a, Some(0..19)) && cell_cache::needed(&a, Some(19..20)));
        let rows = |rows| Band::new(&a, 1., rows);
        let title = || Band::bar(&a, 1., true);
        let status = || Band::bar(&a, 1., false);
        for (case, bands) in [
            ("scrolled log", vec![rows(0..1), rows(12..19)]),
            ("tall band first", vec![rows(5..12), rows(0..1)]),
            (
                "Japanese status row",
                vec![rows(0..1), rows(12..18), rows(19..20)],
            ),
            ("tab header", vec![Band::headers(&a, 1., 0..1), rows(3..4)]),
            ("bars", vec![title(), rows(3..4), status()]),
        ] {
            let mut repaint = Repaint::default();
            let mut resources = RenderResources::default();
            let now = Instant::now();
            let mut used = Vec::new();
            capture(a.width, a.height, |dc| {
                for _ in 0..3 {
                    for band in &bands {
                        repaint.copy(dc, &mut resources, &a, 1., band.rect, Some(band));
                        used.push(repaint.buffer.as_ref().unwrap().dc);
                    }
                    repaint.trim(now);
                }
            });
            // 最初の描画で大きさが決まれば、後の描画のどの帯でも作り直さない。
            let settled = &used[bands.len() - 1..];
            assert!(settled.iter().all(|dc| *dc == settled[0]), "{case}");
        }
    }

    #[test]
    fn no_paint_shows_what_its_bitmap_held_before() {
        // 使うビットマップの種類は、描く行の中身で決まる。
        for text in [
            "plain log",
            "日本語で進み具合を示す行\r\n│ 罫線のある行 ├────┤ ╭─╮",
        ] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(text.as_bytes());
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                // 切り捨てて論理座標に直すと同じ大きさになる、最大のウィンドウ。
                let client = |n: i32| ((n + 1) as f32 * dpi).ceil() as i32 - 1;
                let window = RECT {
                    left: 0,
                    top: 0,
                    right: client(a.width),
                    bottom: client(a.height),
                };
                assert_eq!((window.right as f32 / dpi) as i32, a.width);
                for (case, band) in [
                    ("window", None),
                    ("rows", Some(Band::new(&a, dpi, 0..4))),
                    ("tab header", Some(Band::headers(&a, dpi, 0..1))),
                    ("title", Some(Band::bar(&a, dpi, true))),
                    ("status", Some(Band::bar(&a, dpi, false))),
                ] {
                    let rect = band.as_ref().map_or(window, |band| band.rect);
                    let direct = cell_cache::needed(&a, None);
                    let [first, second] = [WHITE_BRUSH, BLACK_BRUSH].map(|stale| {
                        let mut repaint = Repaint::default();
                        capture(rect.right, rect.bottom, |dc| {
                            let all = RECT {
                                left: 0,
                                top: 0,
                                right: rect.right - rect.left,
                                bottom: rect.bottom - rect.top,
                            };
                            let buffer = Buffer::create(dc, all.right, all.bottom, direct).unwrap();
                            // SAFETY: the bitmap is selected, and GDI owns the brush.
                            unsafe { FillRect(buffer.dc, &all, GetStockObject(stale)) };
                            let used = buffer.dc;
                            repaint.buffer = Some(buffer);
                            let mut resources = RenderResources::default();
                            repaint.copy(dc, &mut resources, &a, dpi, rect, band.as_ref());
                            assert_eq!(repaint.buffer.as_ref().unwrap().dc, used);
                        })
                    });
                    let wrong = first.iter().zip(second).position(|(a, b)| *a != b);
                    let at = wrong.map(|i| (i % rect.right as usize, i / rect.right as usize));
                    assert_eq!(at, None, "{text:?}, {case}, scale {dpi}");
                }
            }
        }
    }

    #[test]
    fn a_tall_bitmap_goes_after_two_seconds_of_short_updates() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"log");
        let window = RECT {
            left: 0,
            top: 0,
            right: a.width,
            bottom: a.height,
        };
        let row = Band::new(&a, 1., 0..1);
        let one = row.rect.bottom - row.rect.top;
        let height = |repaint: &Repaint| repaint.buffer.as_ref().map(|b| b.height);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut resources = RenderResources::default();
        capture(a.width, a.height, |dc| {
            // 解放のタイマーに届かない間隔なら、どの速さで更新しても同じように縮む。
            for gap in [16, 300, 990] {
                let mut repaint = Repaint::default();
                repaint.copy(dc, &mut resources, &a, 1., window, None);
                repaint.trim(start);
                let mut ms = 0;
                while height(&repaint) == Some(a.height) && ms < 3000 {
                    ms += gap;
                    repaint.copy(dc, &mut resources, &a, 1., row.rect, Some(&row));
                    repaint.trim(at(ms));
                }
                assert!((2000..3000).contains(&ms), "every {gap} ms: {ms}");
                assert_eq!(height(&repaint), None);
                repaint.copy(dc, &mut resources, &a, 1., row.rect, Some(&row));
                repaint.trim(at(ms + gap));
                assert_eq!(height(&repaint), Some(one));
            }
            let mut repaint = Repaint::default();
            repaint.copy(dc, &mut resources, &a, 1., window, None);
            repaint.trim(start);
            repaint.release(null_mut(), &mut resources);
            assert_eq!(height(&repaint), None);
            assert_eq!(repaint.tallest.add(start, one), one);
        });
    }

    #[test]
    fn a_window_paint_keeps_a_tall_bitmap_only_while_it_is_recent() {
        crate::platform::tests::Pump::run(|p| {
            let height = || state(|s| s.repaint.buffer.as_ref().map(|b| b.height)).flatten();
            let full = height();
            assert_eq!(full, with_app(|a| a.height));
            p.show("x");
            assert_eq!(height(), full);
            // 全面を描いたのが、2 秒より前だったことにする。
            state(|s| {
                let since = s.repaint.tallest.since.as_mut().unwrap();
                *since -= Duration::from_secs(2);
            });
            p.show("y");
            assert_eq!(height(), None);
        });
    }

    #[test]
    fn full_ascii_repaints_match_gdi_with_selection_link_and_cursor() {
        let mut a = app();
        crate::app::tests::grid(&mut a, 100, 20);
        let _tx = connect_output(a.tab_mut());
        let mut lines: Vec<_> = (0..20)
            .map(|i| {
                format!(
                    "build {i:02} finished in {} ms {}",
                    i * 17,
                    "abcd ".repeat(14)
                )
            })
            .collect();
        lines[0] = format!("https://example.org/{}", "test".repeat(16));
        lines[1] = ('!'..='~').collect();
        lines[2] = "fj_W%".repeat(18);
        a.tab_mut().term.feed(lines.join("\r\n").as_bytes());
        a.tab_mut().term.feed(b"\x1b[6;14H\x1b[2 q");
        a.focused = true;
        a.omit_cursor = false;
        assert!(paint::Cursor::new(&a).is_some());
        a.selection = Some(Selection::Drag((3, 3), (4, 6)));
        a.update_hover(Target::Screen, a.left() + PAD + 1, TOP + 1);
        assert!(a.hovered_link().is_some());
        let mut resources = RenderResources::default();
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut repaint = Repaint::default();
            let w = (a.width as f32 * dpi).round() as i32;
            let h = (a.height as f32 * dpi).round() as i32;
            let rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let expected = pixels(&a, dpi, None);
            for _ in 0..2 {
                let actual = capture(w, h, |dc| {
                    repaint.copy(dc, &mut resources, &a, dpi, rect, None);
                });
                assert!(repaint.buffer.as_ref().unwrap().dib.accessible());
                let wrong = actual
                    .iter()
                    .zip(&expected)
                    .position(|(p, q)| (p ^ q) & 0xffffff != 0);
                assert_eq!(wrong, None, "scale {dpi}");
            }
        }
    }

    #[test]
    fn a_fast_log_drawn_through_one_bitmap_matches_full_paint() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let (w, h) = (a.width, a.height);
        let mut resources = RenderResources::default();
        let mut repaint = Repaint::default();
        capture(w, h, |dc| {
            assert_eq!(repaint.draw_update(dc, &mut a, &mut resources), None);
            for (step, lines) in [19, 6, 1, 9, 5, 2, 10, 6].into_iter().enumerate() {
                let text = (0..lines).map(|line| {
                    // 帯ごとに要るビットマップの種類が変わるように、書式のない行を混ぜる。
                    let text = match (step + line) % 4 {
                        0 => "\x1b[32m処理が終わりました\x1b[0m、残り 12 件 ✅",
                        1 => "\x1b[36mINFO\x1b[0m compiled module in 12 ms",
                        _ => "plain text without any color",
                    };
                    format!("\r\n{step}/{line:02} {text}")
                });
                let text: String = text.collect();
                tx.send(Output::from_bytes(text.as_bytes())).unwrap();
                assert!(a.handle_wake());
                let rows = repaint.draw_update(dc, &mut a, &mut resources);
                assert_eq!(repaint.drawn.height, 0, "step {step}");
                if step > 0 {
                    // 先頭の行と、移動後の旧カーソル行と、下に空いた行。
                    assert_eq!(rows, Some(lines + 2), "step {step}");
                }
                // SAFETY: どちらの DC も、この大きさのビットマップを選んでいる。
                let shown = capture(w, h, |copy| unsafe {
                    assert_ne!(BitBlt(copy, 0, 0, w, h, dc, 0, 0, SRCCOPY), 0);
                });
                let full = pixels(&a, 1., None);
                let wrong = shown.iter().zip(full).position(|(a, b)| *a != b);
                let at = wrong.map(|i| (i % w as usize, i / w as usize));
                assert_eq!(at, None, "step {step}");
            }
        });
    }

    #[test]
    fn images_match_their_source_and_follow_partial_repaints() {
        use crate::images::tests::{placeholders, transmit};
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            a.set_display_scale(dpi);
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(&b"line\r\n".repeat(60));
            let px = |n: i32| (n as f32 * dpi).round() as i32;
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            let (x, y) = (a.left() + PAD + 5 * cw, TOP + 2 * lh);
            let (left, top) = (px(x), px(y));
            // 枠とちょうど同じ大きさにして、1 画素ずつ比べる。
            let (w, h) = (px(4 * cw), px(3 * lh));
            let right = px(x + 4 * cw).min(left + w);
            let bottom = px(y + 3 * lh).min(top + h);
            let width = px(a.width);
            for solid in [255, 0] {
                a.tab_mut().term.feed(b"\x1b[H\x1b[2J\x1b[?25l");
                let plain = pixels(&a, dpi, None);
                let color = |i: i32| {
                    let i = i as u32;
                    [
                        i as u8,
                        (i / 256) as u8,
                        (i * 7) as u8,
                        solid | (i * 5) as u8,
                    ]
                };
                let data: Vec<_> = (0..w * h).flat_map(color).collect();
                let image = transmit(&format!("i=1,c=4,r=3,f=32,s={w},v={h}"), &data);
                a.tab_mut().term.feed(&image);
                a.tab_mut().term.feed(b"\x1b[3;6H");
                a.tab_mut().term.feed(placeholders(1, 4, 3).as_bytes());
                let full = pixels(&a, dpi, None);
                for (i, (&got, &before)) in full.iter().zip(&plain).enumerate() {
                    let (x, y) = (i as i32 % width, i as i32 / width);
                    let at = format!("dpi {dpi}, alpha {solid}, ({x}, {y})");
                    if !(left..right).contains(&x) || !(top..bottom).contains(&y) {
                        assert_eq!(got, before, "{at}");
                        continue;
                    }
                    let [r, g, b, alpha] = color((y - top) * w + x - left).map(u32::from);
                    for (over, shift) in [(r, 16), (g, 8), (b, 0)] {
                        let under = before >> shift & 255;
                        let want = (over * alpha + under * (255 - alpha)) / 255;
                        assert!((got >> shift & 255).abs_diff(want) <= 2, "{at} {got:06x}");
                    }
                }
            }

            // 部分描画と、画素の転送を重ねても、全体を描いた結果と同じになる。
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            let mut slides = 0;
            for step in 0..8 {
                match step {
                    0 => a.tab_mut().term.feed(b"\x1b[4;7HX"),
                    1 => a.tab_mut().term.feed(b"\x1b[20;1H\r\nnext"),
                    2 => a.tab_mut().term.feed(b"\x1b[2;1H\x1b[M"),
                    3 | 4 => drop(a.scroll(false, 3)),
                    5 => drop(a.scroll(false, -2)),
                    6 => drop(a.scroll(false, i32::MIN)),
                    _ => a.tab_mut().term.feed(b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\"),
                }
                let Some(slid) = follow(&mut a, dpi, &mut repaint, &mut screen, step) else {
                    assert_eq!(step, 7);
                    break;
                };
                slides += usize::from(slid);
            }
            assert!(dpi != 1. || slides >= 3);
        }
    }

    /// 描き直す所だけを `screen` に反映し、全体を描いた結果と比べる。画素を転送したら true を返す。
    fn follow(
        a: &mut App,
        dpi: f32,
        repaint: &mut Repaint,
        screen: &mut [u32],
        step: usize,
    ) -> Option<bool> {
        let width = (a.width as f32 * dpi).round() as i32;
        let full = pixels(a, dpi, None);
        let band = repaint.band(a, dpi)?;
        for strip in Band::strips(a, dpi, repaint.history.bars(a)) {
            let r = strip.rect;
            for y in r.top..r.bottom {
                let row = (y * width + r.left) as usize..(y * width + r.right) as usize;
                screen[row.clone()].copy_from_slice(&full[row]);
            }
        }
        let mut parts = Vec::new();
        let slide = repaint.changes(a, &band, None, |_| true, |r| parts.push(r));
        let slid = slide.is_some();
        let resources = &mut RenderResources::default();
        apply_updates(a, dpi, screen, &band, slide, parts, resources);
        let wrong = screen.iter().zip(&full).position(|(a, b)| a != b);
        let at = wrong.map(|i| (i as i32 % width, i as i32 / width));
        assert!(at.is_none(), "dpi {dpi}, step {step}, {at:?}");
        repaint.presented(a, dpi);
        Some(slid)
    }

    #[test]
    fn an_image_keeps_its_pixels_while_its_top_leaves_the_window() {
        use crate::images::tests::{placeholders, transmit};
        const ROWS: usize = 8;
        for (size, dpi) in [
            (13, 1.),
            (13, 1.25),
            (15, 1.25),
            (13, 1.5),
            (13, 1.75),
            (11, 1.75),
        ] {
            let mut a = app();
            a.font.terminal_size = size;
            a.set_display_scale(dpi);
            let _tx = connect_output(a.tab_mut());
            // 縮小せずに置ける大きさにする。
            let w = (4. * a.font.cell_width() as f32 * dpi).round() as usize;
            let grid = RowGrid::new(a.font.line_height(), dpi);
            let h = ROWS * grid.pixels() as usize;
            // 縦に 1 画素ずれても分かるように、1 段ごとに色を変える。
            let line = |y: usize| [y as u8, (y * 7) as u8, (y * 31) as u8, 255].repeat(w);
            let data: Vec<_> = (0..h).flat_map(line).collect();
            let image = transmit(&format!("i=1,c=4,r={ROWS},f=32,s={w},v={h}"), &data);
            a.tab_mut().term.feed(&image);
            a.tab_mut().term.feed(b"\x1b[?25l\x1b[H");
            a.tab_mut().term.feed(placeholders(1, 4, ROWS).as_bytes());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            let (width, top) = ((a.width as f32 * dpi).round(), grid.device(TOP) as usize);
            let column = ((a.left() + PAD + 1) as f32 * dpi).round() as usize;
            for y in 0..h {
                let [r, g, b] = [y as u8, (y * 7) as u8, (y * 31) as u8].map(u32::from);
                let pixel = screen[(top + y) * width as usize + column] & 0xffffff;
                assert_eq!(pixel, r << 16 | g << 8 | b, "size {size}, dpi {dpi}, {y}");
            }
            repaint.presented(&mut a, dpi);
            for step in 1..ROWS {
                a.tab_mut().term.feed(b"\x1b[S");
                assert_eq!(
                    follow(&mut a, dpi, &mut repaint, &mut screen, step),
                    Some(true),
                    "size {size}, dpi {dpi}"
                );
            }
        }
    }

    #[test]
    fn every_size_and_scale_scrolls_by_moving_pixels() {
        // Text, rules, blocks, corners, braille, underlines and wide cells.
        let lines = [
            "\x1b[32mINFO\x1b[0m 日本語 text \x1b[4munder\x1b[0m",
            "┏━━┳━━┓ ╔══╗ ╭──╮ \x1b[44mbackground\x1b[0m",
            "┃ab┃cd┃ ║ef║ │gh│ ▁▂▃▄▅▆▇█ ░▒▓",
            "┗━━┻━━┛ ╚══╝ ╰──╯ \x1b[31m⣀⣤⣶⣿\x1b[0m e\u{301}",
        ];
        for size in 10..=24 {
            for dpi in [1., 106. / 96., 1.25, 1.5, 1.75, 2.] {
                let mut a = app();
                a.font.terminal_size = size;
                a.set_display_scale(dpi);
                a.resize(672, 480);
                let tx = connect_output(a.tab_mut());
                tx.send(Output::from_bytes(lines.join("\r\n").repeat(9).as_bytes()))
                    .unwrap();
                assert!(a.handle_wake());
                let mut repaint = Repaint::default();
                let mut resources = RenderResources::default();
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for (step, line) in lines.iter().enumerate() {
                    let output = format!("\r\n{line}");
                    tx.send(Output::from_bytes(output.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                    let label = format!("size {size}, dpi {dpi}, step {step}");
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    assert!(slide.is_some(), "{label}");
                    let painted: usize = parts.iter().map(Range::len).sum();
                    assert!(painted <= 4, "{label}: {parts:?}");
                    apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                    let full = pixels(&a, dpi, None);
                    let w = band.rect.right as usize;
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(mismatch.map(|i| (i % w, i / w)), None, "{label}");
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    #[test]
    fn partial_scrolls_across_commands_match_full_paint() {
        let command = |name: &str, end: &str| {
            format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07out\r\nput\r\n{end}")
        };
        let text = "plain\r\n".to_owned()
            + &command("passed", "\x1b]133;D;0\x07")
            + &command("failed", "\x1b]133;D;1\x07")
            + &command("again", "\x1b]133;D;0\x07")
            + &command("running", "");
        for (dpi, chosen) in [1., 1.5, 2.]
            .into_iter()
            .flat_map(|dpi| [(dpi, None), (dpi, Some(1)), (dpi, Some(3))])
        {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(text.as_bytes());
            a.tab_mut().selected = chosen.map(|i: usize| a.tab().term.commands()[i].prompt);
            let mut repaint = Repaint::default();
            let mut resources = RenderResources::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            for (top, bottom) in [(1, 9), (3, 14), (5, 20)] {
                for motion in [
                    "\x1b[S",
                    "\x1b[2T",
                    "\x1b[7;1H\x1b[2L",
                    "\x1b[6;1H\x1b[M",
                    "\x1bM",
                ] {
                    let region = format!("\x1b[{top};{bottom}r\x1b[{top};1H{motion}\x1b[18;1H");
                    a.tab_mut().term.feed(region.as_bytes());
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    let label = format!("{dpi}, {chosen:?}, {top}..{bottom}, {motion:?}");
                    assert!(slide.is_some(), "{label}");
                    apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                    let full = pixels(&a, dpi, None);
                    let w = band.rect.right as usize;
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(mismatch.map(|i| (i % w, i / w)), None, "{label}");
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    /// 下分割の境界線がある行。
    fn split_border(a: &App) -> usize {
        let area = a.split_destination(panes::Axis::Down).unwrap();
        let border = ((area.top - TOP) / a.font.line_height()) as usize;
        assert!((5..a.tab().term.rows() - 3).contains(&border), "{border}");
        border
    }

    #[test]
    fn a_split_preview_scrolls_by_moving_pixels_and_leaves_no_tint_behind() {
        let line = |i: usize| format!("{i:02} \x1b[44m日本語\x1b[0m text \x1b[4munder\x1b[0m ✅");
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let rows = a.tab().term.rows();
            let text: Vec<_> = (0..rows).map(line).collect();
            a.tab_mut().term.feed(text.join("\r\n").as_bytes());
            let border = split_border(&a);
            // 境界の上だけ、下だけ、またぐ領域。行は 1 から数える。
            let above = format!("\x1b[2;{border}r\x1b[S");
            let below = format!("\x1b[{};{rows}r\x1b[T", border + 2);
            let across = format!("\x1b[{};{}r", border - 2, border + 3);
            let mut repaint = Repaint::default();
            let mut resources = RenderResources::default();
            repaint.presented(&mut a, dpi);
            // 方向を変えたときと離れたときは、全体を描き直して前の色を消す。
            for hover in [
                Target::Split(panes::Axis::Down),
                Target::Split(panes::Axis::Right),
                Target::Split(panes::Axis::Down),
                Target::None,
            ] {
                a.update_hover(hover, 0, 0);
                assert!(repaint.band(&a, dpi).is_none());
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for (step, (bytes, shift)) in [
                    ("\x1b[20;1H\r\nnext".to_owned(), -1),
                    ("\x1b[3S".to_owned(), -3),
                    ("\x1b[2T".to_owned(), 2),
                    (above.clone(), -1),
                    (below.clone(), 1),
                    (format!("{across}\x1b[2S"), -2),
                    (format!("{across}\x1b[2T"), 2),
                    ("\x1b[r\x1b[20;1H\r\nlast".to_owned(), -1),
                ]
                .into_iter()
                .enumerate()
                {
                    let label = format!("dpi {dpi}, {hover:?}, step {step}");
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut parts = Vec::new();
                    let emoji = resources.emoji.as_deref_mut();
                    let slide = repaint.changes(&a, &band, emoji, |_| true, |r| parts.push(r));
                    assert_eq!(slide.as_ref().map(|s| s.shift), Some(shift), "{label}");
                    let painted: usize = parts.iter().map(Range::len).sum();
                    // 空いた行、先頭と末尾の隣、カーソルの前後に、境界をまたいだ行が加わる。
                    let limit = 2 * shift.unsigned_abs() + 5;
                    assert!(painted <= limit, "{label}: {parts:?}");
                    apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                    let full = pixels(&a, dpi, None);
                    let w = band.rect.right as usize;
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(mismatch.map(|i| (i % w, i / w)), None, "{label}");
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    #[test]
    fn a_split_preview_follows_the_history_in_both_directions() {
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            for i in 0..90 {
                let line = format!("\x1b[32m{i:02}\x1b[0m 日本語 text\r\n");
                a.tab_mut().term.feed(line.as_bytes());
            }
            a.scroll(false, 30);
            let mut repaint = Repaint::default();
            let mut resources = RenderResources::default();
            repaint.presented(&mut a, dpi);
            for axis in [panes::Axis::Down, panes::Axis::Right] {
                a.update_hover(Target::Split(axis), 0, 0);
                assert!(repaint.band(&a, dpi).is_none());
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for lines in [1, 3, -1, -3, 5, -5] {
                    let label = format!("dpi {dpi}, {axis:?}, lines {lines}");
                    a.scroll(false, lines);
                    // スクロールはホバーを変えない。端末の外にあるポインターは動いていない。
                    assert!(a.hover == Target::Split(axis), "{label}");
                    let band = repaint.band(&a, dpi).unwrap();
                    let w = band.rect.right as usize;
                    apply_strips(&a, dpi, &mut screen, w, repaint.bars(&a));
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    assert!(slide.is_some(), "{label}");
                    let painted: usize = parts.iter().map(Range::len).sum();
                    let limit = 2 * lines.unsigned_abs() as usize + 2;
                    assert!(painted <= limit, "{label}: {parts:?}");
                    apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                    let full = pixels(&a, dpi, None);
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(mismatch.map(|i| (i % w, i / w)), None, "{label}");
                    repaint.presented(&mut a, dpi);
                }
            }
        }
    }

    #[test]
    fn a_split_preview_drawn_into_the_kept_bitmap_matches_gdi() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        for i in 0..19 {
            let line = format!("{i:02} plain text \x1b[41m日本語\x1b[0m 🚀\r\n");
            a.tab_mut().term.feed(line.as_bytes());
        }
        let border = split_border(&a);
        let mut resources = RenderResources::default();
        for axis in [panes::Axis::Right, panes::Axis::Down] {
            a.hover = Target::Split(axis);
            for dpi in [1., 1.25, 1.5, 2.] {
                let mut repaint = Repaint::default();
                let band = Band::new(&a, dpi, 0..a.tab().term.rows());
                let part = Band::new(&a, dpi, border - 1..border + 2);
                for (rect, band) in [
                    (
                        RECT {
                            left: 0,
                            top: 0,
                            right: (a.width as f32 * dpi).round() as i32,
                            bottom: (a.height as f32 * dpi).round() as i32,
                        },
                        None,
                    ),
                    (band.rect, Some(&band)),
                    (part.rect, Some(&part)),
                ] {
                    let (w, h) = (rect.right, rect.bottom);
                    let shown = capture(w, h, |dc| {
                        repaint.copy(dc, &mut resources, &a, dpi, rect, band);
                    });
                    assert!(resources.tint.is_some());
                    // 表を使わずに、GDI だけで描いた画面。
                    let expected = pixels(&a, dpi, band);
                    let line = rect.right - rect.left;
                    let wrong = expected.iter().enumerate().find_map(|(i, pixel)| {
                        let (x, y) = (i as i32 % line, i as i32 / line);
                        let at = (y + rect.top) * w + x + rect.left;
                        ((shown[at as usize] ^ pixel) & 0xffffff != 0).then_some((x, y))
                    });
                    assert_eq!(wrong, None, "{axis:?}, dpi {dpi}, {w}x{h}");
                }
                repaint.release(null_mut(), &mut resources);
                assert!(resources.tint.is_none());
            }
        }
    }

    #[test]
    fn output_under_a_split_preview_draws_a_few_rows() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let (w, h) = (a.width, a.height);
        let mut resources = RenderResources::default();
        let mut repaint = Repaint::default();
        a.tab_mut().term.feed(&b"synthetic output\r\n".repeat(24));
        split_border(&a);
        capture(w, h, |dc| {
            for hover in [
                Target::None,
                Target::Split(panes::Axis::Right),
                Target::Split(panes::Axis::Down),
                Target::None,
            ] {
                a.update_hover(hover, 0, 0);
                assert_eq!(repaint.draw_update(dc, &mut a, &mut resources), None);
                for i in 0..4 {
                    let line = format!("synthetic output {i}\r\n");
                    tx.send(Output::from_bytes(line.as_bytes())).unwrap();
                    assert!(a.handle_wake());
                    let rows = repaint.draw_update(dc, &mut a, &mut resources);
                    let extra = if hover == Target::Split(panes::Axis::Down) {
                        // 境界の上へ移った行と、境界線のある行。
                        2
                    } else {
                        0
                    };
                    assert_eq!(rows, Some(3 + extra), "{hover:?} {i}");
                    // SAFETY: どちらの DC も、この大きさのビットマップを選んでいる。
                    let shown = capture(w, h, |copy| unsafe {
                        assert_ne!(BitBlt(copy, 0, 0, w, h, dc, 0, 0, SRCCOPY), 0);
                    });
                    let full = pixels(&a, 1., None);
                    let wrong = shown
                        .iter()
                        .zip(full)
                        .position(|(a, b)| (a ^ b) & 0xffffff != 0);
                    let at = wrong.map(|i| (i % w as usize, i / w as usize));
                    assert_eq!(at, None, "{hover:?} {i}");
                }
            }
        });
    }

    #[test]
    fn command_marks_follow_scrolls_inside_a_region() {
        for finished in [false, true] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let term = &mut a.tab_mut().term;
            term.feed(&b"history\r\n".repeat(24));
            term.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07editor\r\n\x1b]133;C\x07output\r\n");
            if finished {
                term.feed(b"\x1b]133;D;0\x07");
            }
            assert!(term.history().line_count() > 0);
            assert_eq!(term.commands().back().unwrap().end.is_some(), finished);
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, 1.);

            a.tab_mut().term.feed(b"\x1b[?1049h");
            assert!(repaint.band(&a, 1.).is_none());
            for i in 1..=20 {
                a.tab_mut()
                    .term
                    .feed(format!("\x1b[{i};1H{i:02} 日本語").as_bytes());
            }
            a.tab_mut().term.feed(b"\x1b[1;19r");
            let mut screen = pixels(&a, 1., None);
            repaint.presented(&mut a, 1.);
            for alternate in [true, false] {
                if !alternate {
                    a.tab_mut().term.feed(b"\x1b[r\x1b[?1049l\x1b[1;19r");
                    assert!(repaint.band(&a, 1.).is_none());
                    screen = pixels(&a, 1., None);
                    repaint.presented(&mut a, 1.);
                }
                assert_eq!(a.tab().term.alternate_screen(), alternate);
                assert!(!a.tab().term.commands().is_empty());
                for bytes in ["\x1b[S", "\x1b[T", "\x1b[5;1H\x1b[L", "\x1b[M"] {
                    a.tab_mut().term.feed(bytes.as_bytes());
                    let band = repaint.band(&a, 1.).unwrap();
                    let mut parts = Vec::new();
                    let slide = repaint.changes(&a, &band, None, |_| true, |r| parts.push(r));
                    assert!(slide.is_some(), "{bytes:?}");
                    let count = parts.iter().map(Range::len).sum::<usize>();
                    // The marks of a command that moved, or stayed while others moved, add rows.
                    let limit = if alternate { 6 } else { 7 };
                    assert!(count <= limit, "{bytes:?} {parts:?}");
                    apply_updates(
                        &a,
                        1.,
                        &mut screen,
                        &band,
                        slide,
                        parts,
                        &mut RenderResources::default(),
                    );
                    let full = pixels(&a, 1., None);
                    let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                    assert_eq!(
                        mismatch, None,
                        "{bytes:?} alt={alternate} finished={finished}"
                    );
                    repaint.presented(&mut a, 1.);
                }
            }
        }
    }

    #[test]
    fn sidebar_emoji_does_not_change_scroll_damage() {
        let check = |icon: &str| {
            let mut a = app();
            a.spaces[0].emoji = icon.to_owned();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(&b"row\r\n".repeat(24));
            let mut resources = RenderResources::default();
            let mut screen = pixels_with(&a, 1., None, &mut resources);
            assert_eq!(resources.emoji.is_some(), !icon.is_empty());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, 1.);
            a.tab_mut().term.feed(b"next\r\n");
            let band = repaint.band(&a, 1.).unwrap();
            let mut parts = Vec::new();
            let slide = repaint.changes(
                &a,
                &band,
                resources.emoji.as_deref_mut(),
                |_| true,
                |r| parts.push(r),
            );
            assert!(slide.is_some());
            let rows = parts.iter().map(Range::len).sum::<usize>();
            apply_updates(&a, 1., &mut screen, &band, slide, parts, &mut resources);
            assert!(screen == pixels(&a, 1., None));
            assert_eq!(resources.emoji.is_some(), !icon.is_empty());
            rows
        };
        let rows = check("");
        assert!(rows <= 4);
        assert_eq!(check("🚀"), rows);
    }

    #[test]
    fn scrolling_emoji_match_full_paint_and_expire_at_fractional_scales() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            // 4 行分ならどの倍率でも整数ピクセル。中間の絵文字は転送だけで移す。
            a.tab_mut()
                .term
                .feed("\x1b[3;18r\x1b[4;1H✅\x1b[12;1H🚀✅\x1b[15;1H👍🏽\x1b[15;1H".as_bytes());
            let mut resources = RenderResources::default();
            let mut screen = pixels_with(&a, dpi, None, &mut resources);
            assert!(resources.emoji.is_some());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            for (bytes, moved, visible) in [
                ("\x1b[4S", true, true),
                ("\x1b[11;1H\x1b[2K", false, true),
                ("\x1b[4T", true, true),
                ("\x1b[12;1H\x1b[2K", false, false),
                ("\x1b[5;1H✅", false, true),
                ("\x1b[4S", true, false),
            ] {
                a.tab_mut().term.feed(bytes.as_bytes());
                let band = repaint.band(&a, dpi).unwrap();
                let mut parts = Vec::new();
                let slide = repaint.changes(
                    &a,
                    &band,
                    resources.emoji.as_deref_mut(),
                    |_| true,
                    |r| parts.push(r),
                );
                assert_eq!(slide.is_some(), moved, "{dpi} {bytes:?}");
                apply_updates(&a, dpi, &mut screen, &band, slide, parts, &mut resources);
                let full = pixels(&a, dpi, None);
                let mismatch = screen.iter().zip(full).position(|(a, b)| *a != b);
                assert_eq!(mismatch, None, "{dpi} {bytes:?}");
                assert_eq!(resources.emoji.is_some(), visible, "{dpi} {bytes:?}");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    #[test]
    fn a_blink_and_a_header_share_one_partial_paint() {
        for dpi in [1., 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let bg = connect_output(&mut a.spaces[0].tabs[0]);
            a.tab_mut().term.feed(b"\x1b[6;3H");
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            bg.send(Output::from_bytes(b"\x1b]9;4;1;50\x07")).unwrap();
            assert!(a.handle_wake());
            let band = repaint.band(&a, dpi).unwrap();
            assert!(band.rows.is_empty());
            repaint.pending = Some(Pending {
                band,
                bars: Bars::default(),
                shifted: false,
            });
            // 見出しが先でも点滅が先でも、カーソルの行を足すだけで済ませる。
            repaint.cursor = Repaint::cursor_cell(&a, dpi);
            repaint.include_cursor(&a, dpi);
            let after = repaint.pending.take().unwrap().band;
            let before = repaint.band(&a, dpi).unwrap();
            for band in [after, before] {
                assert_eq!(band.rows, 5..6);
                assert!(covers(&band.rect, &repaint.cursor.as_ref().unwrap().rect));
            }
        }
    }

    #[test]
    fn a_blink_held_for_output_is_not_lost_while_text_is_selected() {
        for selected in [false, true] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.tab_mut().term.feed(b"\x1b[6;3H");
            a.selection = selected.then_some(crate::app::Selection::Drag((1, 0), (1, 4)));
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, 1.);
            a.tab_mut().term.feed(b"\x1b7\x1b[9;1Hx\x1b8");
            repaint.cursor = Repaint::cursor_cell(&a, 1.);
            let band = repaint.band(&a, 1.).unwrap();
            let mut rows = Vec::new();
            repaint.changes(&a, &band, None, |_| true, |r| rows.extend(r));
            assert_eq!(rows, [5, 8], "{selected}");
        }
    }

    #[test]
    fn split_blink_matches_full_paint_over_wide_characters_in_offset_panes() {
        for dpi in [1., 1.25, 1.5] {
            for down in [true, false] {
                let mut a = app();
                a.set_display_scale(dpi);
                assert!(a.pane_key('d', down));
                let _tx = connect_output(a.tab_mut());
                a.focused = true;
                a.tab_mut()
                    .term
                    .feed("\x1b[1 q\x1b[3;4H文字\x1b[3;5H".as_bytes());
                let mut resources = RenderResources::default();
                let mut repaint = Repaint::default();
                let width = (a.width as f32 * dpi).round() as i32;
                let height = (a.height as f32 * dpi).round() as i32;
                let mut screen = pixels_with(&a, dpi, None, &mut resources);
                let cell = Repaint::cursor_cell(&a, dpi).unwrap();
                let r = cell.rect;
                for omit in [true, false, true, false] {
                    a.omit_cursor = omit;
                    let strip = capture(width, height, |dc| {
                        repaint.copy_cursor(dc, &mut resources, &mut a, dpi, &cell);
                    });
                    for y in r.top..r.bottom {
                        let range = (y * width + r.left) as usize..(y * width + r.right) as usize;
                        screen[range.clone()].copy_from_slice(&strip[range]);
                    }
                    assert!(
                        screen == pixels(&a, dpi, None),
                        "dpi={dpi} down={down} omit={omit}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_blink_only_replaces_the_cursor_and_keeps_pending_output() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            a.resize(640, 240);
            let _tx = connect_output(a.tab_mut());
            let width = (a.width as f32 * dpi) as usize;
            for (text, column) in [
                ("", 5),
                ("gj", 5),
                ("\x1b[1;3;4mWf\x1b[0m", 5),
                ("日本", 5),
                ("日本", 6),
                ("┼", 5),
                ("e\u{301}", 5),
                ("🚀", 5),
                ("\u{e0b0}", 5),
            ] {
                for (shape, selected) in [(2, false), (4, false), (6, false), (2, true)] {
                    let label = format!(
                        "dpi {dpi}, shape {shape}, {text:?} at {column}, selected {selected}"
                    );
                    a.selection = selected.then_some(crate::app::Selection::Drag((2, 3), (2, 7)));
                    a.tab_mut().term.feed(
                        format!("\x1b[2J\x1b[{shape} q\x1b[3;4Hj{text}W\x1b[3;{column}H")
                            .as_bytes(),
                    );
                    let mut resources = RenderResources::default();
                    let mut repaint = Repaint::default();
                    let mut screen = pixels_with(&a, dpi, None, &mut resources);
                    repaint.presented(&mut a, dpi);
                    let lit = screen.clone();
                    a.omit_cursor = true;
                    let dark = pixels(&a, dpi, None);
                    assert!(lit != dark, "{label}");
                    let cell = Repaint::cursor_cell(&a, dpi).unwrap();
                    let r = cell.rect;
                    for omit in [true, false, true, false] {
                        a.omit_cursor = omit;
                        // 絵の外を塗れば、この色の上に跡が残る。
                        let strip = capture(width as i32, (a.height as f32 * dpi) as i32, |dc| {
                            repaint.copy_cursor(dc, &mut resources, &mut a, dpi, &cell);
                        });
                        for (i, pixel) in strip.iter().enumerate() {
                            let (x, y) = ((i % width) as i32, (i / width) as i32);
                            if (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y) {
                                screen[i] = *pixel;
                            } else {
                                assert_eq!(*pixel, 0, "{label} at {x},{y}");
                            }
                        }
                        assert_eq!(a.omit_cursor, omit);
                        assert!(
                            screen == if omit { &dark } else { &lit }[..],
                            "{label} {omit}"
                        );
                    }
                    // 点滅の後の出力も、変わった行だけで済む。
                    a.tab_mut().term.feed(b"\x1b[3;12Hz");
                    let band = repaint.band(&a, dpi).unwrap();
                    let mut rows = Vec::new();
                    repaint.changes(&a, &band, None, |_| true, |r| rows.extend(r));
                    assert_eq!(rows, [2], "{label}");
                }
            }
        }
    }

    #[test]
    fn the_emoji_list_keeps_its_images_until_it_closes() {
        use crate::emoji::{Item, PICKER_IMAGES};
        let mut a = app();
        let terminal: String = ('\u{1f330}'..'\u{1f350}').collect();
        a.tab_mut().term.feed(terminal.as_bytes());
        assert!(a.begin_rename(Target::Workspace(0)));
        a.rename.as_mut().unwrap().open_picker();
        let mut resources = RenderResources::default();
        let mut repaint = Repaint::default();
        let mut paint = |a: &App| {
            let before = resources.emoji.as_ref().map_or(0, |e| e.renders);
            pixels_with(a, 1., None, &mut resources);
            // 1 秒の待機を挟んでも、表示中の画像は残す。
            repaint.release(null_mut(), &mut resources);
            let emoji = resources.emoji.as_ref();
            (
                emoji.map_or(0, |e| e.renders).saturating_sub(before),
                emoji.map(|e| e.images()),
            )
        };
        assert!(paint(&a).0 > 60);
        assert_eq!(paint(&a).0, 0);
        for i in 0..55 {
            a.hover = Target::Emoji(Item::Glyph(i));
            let (drawn, kept) = paint(&a);
            assert!(drawn <= 2, "{i}: {drawn}");
            assert!(kept.unwrap() <= PICKER_IMAGES);
        }
        // 見つからない検索の間も、描画器を作り直さない。
        a.hover = Target::None;
        let edit = a.rename.as_mut().unwrap();
        edit.input("zzzzz");
        a.tab_mut().term.feed(b"\x1b[2J");
        assert_eq!(paint(&a).0, 0);
        a.rename.as_mut().unwrap().picker.as_mut().unwrap().clear();
        assert!(paint(&a).0 <= 2);
        // 閉じると、次の描画と待機で描画器も画像も手放す。
        a.rename = None;
        assert_eq!(paint(&a), (0, None));
        a.tab_mut().term.feed("\x1b[H✅".as_bytes());
        assert_eq!(paint(&a), (1, Some(0)));
    }

    #[test]
    fn partial_repaints_keep_only_visible_emoji_alive() {
        let mut a = app();
        a.tab_mut().term.feed("✅\r\n".as_bytes());
        let mut resources = RenderResources::default();
        let mut repaint = Repaint::default();
        let buffer = unsafe {
            let screen = GetDC(null_mut());
            let buffer = Buffer::new(screen, a.width, a.height);
            ReleaseDC(null_mut(), screen);
            buffer.unwrap()
        };
        draw(buffer.dc, &mut resources, &a, 1., None);
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"x");
        let band = repaint.band(&a, 1.).unwrap();
        assert_eq!(band.rows, 1..2);
        draw(buffer.dc, &mut resources, &a, 1., Some(&band));
        assert!(resources.emoji.is_some());
        repaint.presented(&mut a, 1.);
        a.tab_mut().term.feed(b"\x1b[1;1H\x1b[2K");
        let band = repaint.band(&a, 1.).unwrap();
        draw(buffer.dc, &mut resources, &a, 1., Some(&band));
        assert!(resources.emoji.is_none());
    }

    #[test]
    fn output_includes_old_cursor_scroll_and_changes_to_the_surrounding_ui() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.0);
        a.tab_mut().term.feed(b"\x1b[4;1H");
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..4);
        repaint.presented(&mut a, 1.0);
        // 元の所に戻ったカーソルは数えない。
        a.tab_mut().term.feed(b"\x1b[2;1HX\x1b[4;1H");
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 1..2);
        a.tab_mut().term.feed(&b"\r\n".repeat(22));
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..20);
        assert!(repaint.band(&a, 1.25).is_none());
        a.selection = Some(crate::app::Selection::Drag((0, 0), (0, 1)));
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..20);
        a.selection = None;
        a.marked = "変換".into();
        assert!(repaint.band(&a, 1.0).is_none());
        a.marked.clear();
        // A hold still shows the scroll before it, but not the text inside.
        tx.send(Output::from_bytes(b"\x1b[?2026hhidden\x1b[20;1H"))
            .unwrap();
        a.handle_wake();
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 0..20);
        repaint.presented(&mut a, 1.0);
        assert!(repaint.band(&a, 1.0).unwrap().rows.is_empty());
        tx.send(Output::from_bytes(b"\x1b[5;1Hmore\x1b[20;1H\x1b[?2026l"))
            .unwrap();
        a.handle_wake();
        assert_eq!(repaint.band(&a, 1.0).unwrap().rows, 4..20);
        repaint.presented(&mut a, 1.0);
        a.resize(1200, 800);
        assert!(repaint.band(&a, 1.0).is_none());
    }

    fn pixels(a: &App, dpi: f32, band: Option<&Band>) -> Vec<u32> {
        pixels_with(a, dpi, band, &mut RenderResources::default())
    }

    // 選択や強調を含めて表示条件を保ったまま、区間ごとに描いた画素と比べる。
    fn sequential_pixels(a: &App, dpi: f32) -> Vec<u32> {
        pixels_with(
            a,
            dpi,
            None,
            &mut RenderResources {
                sequential: true,
                ..Default::default()
            },
        )
    }

    fn pixels_with(
        a: &App,
        dpi: f32,
        band: Option<&Band>,
        resources: &mut RenderResources,
    ) -> Vec<u32> {
        let (w, h) = band.map_or(
            (
                (a.width as f32 * dpi).round() as i32,
                (a.height as f32 * dpi).round() as i32,
            ),
            |b| (b.rect.right - b.rect.left, b.rect.bottom - b.rect.top),
        );
        capture(w, h, |dc| draw(dc, resources, a, dpi, band))
    }

    fn capture(w: i32, h: i32, paint: impl FnOnce(HDC)) -> Vec<u32> {
        // SAFETY: GDI の書き込み完了後に試験用の DIB を読み取る。
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bits.is_null());
            let old = SelectObject(dc, bitmap);
            paint(dc);
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits.cast::<u32>(), (w * h) as usize).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            pixels
        }
    }

    #[test]
    fn rounded_corners_join_straight_rules_at_both_scales() {
        let mut resources = RenderResources::default();
        paint::rounded::tests::check(|a, scale, separate| {
            capture(a.width * scale as i32, a.height * scale as i32, |dc| {
                // SAFETY: DC を復元するまで描画用のフォントを保持する。
                unsafe {
                    let saved = SaveDC(dc);
                    let mut c = Surface::new(dc, scale as f32, &a.font, &mut resources);
                    if separate {
                        // 部分描画は画面の左上と異なる原点でも同じ場所に戻る。
                        c.origin = (3, 5);
                        assert_ne!(SetViewportOrgEx(dc, 3, 5, null_mut()), 0);
                    }
                    paint::rounded::tests::draw(a, &mut c, separate);
                    drop(c);
                    RestoreDC(dc, saved);
                }
            })
            // GDI の矩形と AlphaBlend で異なる予約バイトを除き、表示する RGB を比べる。
            .into_iter()
            .map(|pixel| pixel & 0x00ff_ffff)
            .collect()
        });
    }

    #[test]
    fn filter_lines_match_individual_clusters() {
        let mut a = app();
        a.resize(486, 152);
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let pixels = |separate| {
                capture(
                    (a.width as f32 * dpi) as i32,
                    (a.height as f32 * dpi) as i32,
                    |dc| {
                        let mut resources = RenderResources::default();
                        // SAFETY: 復元するまで描画に使うフォントを保持する。
                        unsafe {
                            let saved = SaveDC(dc);
                            SetBkMode(dc, TRANSPARENT as i32);
                            let mut canvas = Surface::new(dc, dpi, &a.font, &mut resources);
                            paint::line_fixture(&a, &mut canvas, separate);
                            drop(canvas);
                            RestoreDC(dc, saved);
                        }
                    },
                )
            };
            assert!(pixels(false) == pixels(true), "dpi {dpi}");
        }
    }

    #[test]
    fn box_drawing_matches_cells_drawn_apart_in_every_path() {
        let rows = [
            "┏━━━━━━┳━━━━━━━━┓ ╔═════╦═════╗",
            "┃ Name ┃ Value  ┃ ║ one ║ two ║",
            "┡━━━━━━╇━━━━━━━━┩ ╠═════╬═════╣",
            "│ \x1b[1mbold\x1b[0m │ 0001   │ ╟─────╫─────╢",
            "├──────┼────────┤ ╚═════╩═════╝",
            "└──────┴────────┘ ╒══╤══╕ ╓──╥──╖",
            "\x1b[44m┄┄┄┅┅┅┈┈┈┉┉┉╌╌╌╍╍╍\x1b[0m ╞══╪══╡ ╟──╫──╢",
            "\x1b[7m━━━╸╺━━━╴╶━╼╾━\x1b[0m\x1b[2m┆┇┊┋╎╏\x1b[0m ╘══╧══╛ ╙──╨──╜",
            "\x1b[4m━━═══\x1b[0m ╱╲╳ ┍┑┕┙┎┒┖┚ ╽╿╹╻ 罫線━━╋━━",
        ];
        let mut a = app();
        a.tab_mut().term.feed(rows.join("\r\n").as_bytes());
        a.selection = Some(crate::app::Selection::Drag((7, 4), (7, 9)));
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            assert!(pixels(&a, dpi, None) == sequential_pixels(&a, dpi), "{dpi}");
        }
    }
    #[test]
    fn horizontal_rules_match_separate_cells_at_fractional_scales() {
        for history in [false, true] {
            let grouped = crate::paint::rule_fixture(false, history);
            let separate = crate::paint::rule_fixture(true, history);
            for scale in [1., 1.25, 1.5, 1.75, 2.] {
                assert!(
                    pixels(&grouped, scale, None) == pixels(&separate, scale, None),
                    "scale {scale}, history {history}"
                );
            }
        }
    }

    #[test]
    fn braille_runs_match_separate_cells_at_fractional_scales() {
        for history in [false, true] {
            let grouped = crate::paint::braille_fixture(false, history);
            let separate = crate::paint::braille_fixture(true, history);
            for scale in [1., 1.25, 1.5, 1.75, 2.] {
                assert!(
                    pixels(&grouped, scale, None) == pixels(&separate, scale, None),
                    "scale {scale}, history {history}"
                );
            }
        }
    }

    #[test]
    fn styled_text_and_fallbacks_match_sequential_paint() {
        for (case, line) in [
            "\x1b[1mabcd\x1b[22mefgh".repeat(10),
            "\x1b[3mIf\x1b[1mfi\x1b[22m日本\x1b[23mXY".repeat(8),
            "\x1b[3mIf\x1b[44;1m時e\u{301}\x1b[0mabc".repeat(8),
            "\x1b[48;5;236;31mabcd\x1b[32mefgh".repeat(10),
            format!("\x1b[48;5;236m{}\x1b[K", "a".repeat(60)),
            "│ item 0001   │ value 0002  ".repeat(3),
            "─".repeat(80),
            "Привет, мир! ".repeat(6),
            "\x1b[41maaaa\x1b[42mbbbb".repeat(10),
            "\x1b[1mBold\x1b[22me\u{301}水Ω✓✅".repeat(5),
            "\x1b[1ma\x1b[4mb\x1b[9mc\x1b[7md\x1b[2me\x1b[0m".repeat(12),
            "─ ─ │ │ Привет! │─".repeat(3),
            "abcd  efgh  ".repeat(7),
            "a".repeat(64) + "\x1b[4;31mtail",
        ]
        .into_iter()
        .enumerate()
        {
            let mut a = app();
            a.resize(1024, 240);
            a.tab_mut().term.feed(line.as_bytes());
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                a.selection = None;
                let grouped = pixels(&a, dpi, None);
                let sequential = sequential_pixels(&a, dpi);
                let diff = grouped
                    .iter()
                    .zip(&sequential)
                    .filter(|(p, q)| p != q)
                    .count();
                assert_eq!(diff, 0, "case {case} dpi {dpi}");
            }
        }
    }

    #[test]
    fn colored_ascii_matches_sequential_paint_at_fractional_scale() {
        let mut a = app();
        a.resize(1600, 480);
        let term = &mut a.tab_mut().term;
        term.feed(&b"\x1b[31mabcd\x1b[32mefgh\x1b[0m".repeat(16));
        term.feed(b"\r\n\x1b[33mINFO    \x1b[34m42  \x1b[33mcomplete  \x1b[34m/opt/test");
        term.feed("\r\n\x1b[31merror \x1b[32m日本語\x1b[31m e\u{301}    \x1b[4mend".as_bytes());
        for dpi in [1., 1.25, 1.5, 2.] {
            a.selection = None;
            let grouped = pixels(&a, dpi, None);
            assert!(grouped == sequential_pixels(&a, dpi), "dpi {dpi}");
        }
    }

    #[test]
    fn mixed_fonts_match_sequential_paint_across_scales_and_styles() {
        let mut a = app();
        a.resize(1600, 480);
        let term = &mut a.tab_mut().term;
        for line in [
            "12:34:56 [情報] id=0042 処理完了 0512 件を記録中",
            "時1分2秒3、完了0件。 123g試験",
            "\x1b[31m12:34:56 \x1b[32m[情報] \x1b[33mid=0042 \x1b[34m処理完了 0512 件を記録中",
            "\x1b[31m12:34:56 \x1b[1;32m[情報] \x1b[0;31mid=0042 \x1b[1;32m処理完了 0512 件を記録中",
            "\x1b[31m日本 ab\x1b[33m文字 cd\x1b[34m英語 ef\x1b[31m末尾。",
            "\x1b[31mabc日\x1b[32mdef本\x1b[33mghi語\x1b[34mjkl字\x1b[35mmno句",
            "\x1b[31mabc日\x1b[32mdef本\x1b[33m半角ｶﾅ",
            "\x1b[31mabc日\x1b[32mdef本\x1b[4m下線",
            "\x1b[31mabc日\x1b[32mdef本\x1b[43m背景",
            "\x1b[31mabc日\x1b[32mdef本\x1b[31mghi字e\u{301}",
            "\x1b[32mabc日123本xyz語   。完了 1 件",
            "\x1b[1mabc日123本xyz語   。完了 1 件",
            "\x1b[44mabc日123本xyz語   。完了 1 件",
            "abc日123本xyz語   。完了 1 件 文字色の変更\x1b[34m末尾",
            "abc日123本xyz語   。完了 1 件 e\u{301}𠮷",
        ] {
            term.feed(line.as_bytes());
            term.feed(b"\x1b[0m\r\n");
        }
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            a.selection = None;
            let grouped = pixels(&a, dpi, None);
            assert!(grouped == sequential_pixels(&a, dpi), "dpi {dpi}");
        }
    }

    #[test]
    fn long_mixed_rows_fall_back_before_drawing_a_prefix() {
        let mut a = app();
        a.resize(3000, 320);
        let term = &mut a.tab_mut().term;
        assert!(term.cols() > 2 * paint::MAX_RUN + 8);
        for suffix in ["日".repeat(paint::MAX_RUN), "a".repeat(2 * paint::MAX_RUN)] {
            term.feed(format!("a日b{suffix}\r\n").as_bytes());
        }
        let actual = pixels(&a, 1., None);
        assert!(actual == sequential_pixels(&a, 1.));
    }

    #[test]
    fn repeated_symbols_query_each_face_once_per_paint() {
        let mut resources = RenderResources::default();
        let fonts = crate::preferences::Fonts::defaults();
        capture(96, 3200, |dc| {
            // SAFETY: restore the selected fonts before dropping the resources.
            unsafe {
                let saved = SaveDC(dc);
                SetBkMode(dc, TRANSPARENT as i32);
                for rows in [40, 125] {
                    let mut counts = |sequential| {
                        let mut c = Surface::new(dc, 1.25, &fonts, &mut resources);
                        c.sequential = sequential;
                        for row in 0..rows {
                            for (col, text) in ["⏺", "⎿", "✻"].into_iter().enumerate() {
                                c.text(
                                    col as i32 * c.cell.0,
                                    row * c.cell.1,
                                    Font::Mono,
                                    0xff0000,
                                    text,
                                );
                            }
                        }
                        let queries = c.symbol_queries;
                        c.text(0, 0, Font::Bold, 0xffff00, "✻");
                        assert_eq!(c.symbol_queries[0], queries[0] + 1);
                        queries
                    };
                    let cached = counts(false);
                    assert_eq!(cached[0], 3);
                    assert_eq!(counts(true), cached.map(|n| n * rows as usize));
                }
                RestoreDC(dc, saved);
            }
        });
    }

    #[test]
    fn repeated_symbols_match_sequential_paint_with_selection_and_cursor() {
        let mut a = app();
        let _tx = connect_output(a.tab_mut());
        a.focused = true;
        a.resize(860, 320);
        let term = &mut a.tab_mut().term;
        let line = "⏺ abcd · ⎿ ━━ ✻ ｶﾅ ✅ \u{f07b} e\u{301} ✻\u{fe0e} ✓\u{fe0e} ✓";
        for sgr in ["0", "0", "1", "31;44", "3", "1;3", "0"] {
            term.feed(format!("\x1b[{sgr}m{line} \x1b[3mIf\x1b[0m✻\r\n").as_bytes());
        }
        term.feed(b"\x1b[2;1H\x1b[2 q");
        a.selection = Some(crate::app::Selection::Drag((3, 2), (4, 16)));
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            assert!(
                pixels(&a, dpi, None) == sequential_pixels(&a, dpi),
                "dpi {dpi}"
            );
        }
        assert!(a.tab().term.row_text(0).starts_with(line));
    }

    #[test]
    fn narrow_glyphs_match_individual_cells_across_scales_and_styles() {
        let mut a = app();
        a.resize(1080, 520);
        let samples = [
            "café déjà größer señal",
            "Καλημέρα κόσμε",
            "Привет, мир!",
            "● ✓ → … • ❯",
            "ø ←┌ é\u{301} e\u{301} ⇓ ✓\u{fe0e} ✈\u{fe0f} \u{378}▞⣿",
        ];
        for (case, line) in samples.into_iter().enumerate() {
            let t = &mut a.tab_mut().term;
            t.feed(b"\x1b[H\x1b[2J");
            for sgr in ["0", "1", "3", "1;3", "32;44", "1;34", "4;35"] {
                t.feed(format!("\x1b[{sgr}m{}\x1b[0m\r\n", line.repeat(3)).as_bytes());
            }
            t.feed(format!("\x1b[10;{}HéΩ", t.cols() - 1).as_bytes());
            a.selection = Some(crate::app::Selection::Drag((4, 3), (5, 8)));
            for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                let grouped = pixels(&a, dpi, None);
                let expected = sequential_pixels(&a, dpi);
                let width = (a.width as f32 * dpi) as usize;
                let diff = grouped
                    .iter()
                    .zip(&expected)
                    .position(|(a, b)| a != b)
                    .map(|i| (i % width, i / width));
                assert_eq!(diff, None, "case={case} dpi={dpi}");
            }
        }
    }

    #[test]
    fn grouped_history_and_unselected_rows_keep_the_same_pixels() {
        use crate::app::{Selection, Target};
        let mut a = app();
        a.resize(1024, 386);
        let t = &mut a.tab_mut().term;
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let rows = t.rows();
        let lines = [
            "\x1b[31mabcd\x1b[32mefgh".repeat(8),
            "ab日本cde語 ".repeat(6),
            "\x1b[1mxxxx\x1b[22myyyy".repeat(8),
            "\x1b[3mIf fj 日本".repeat(5),
            "Привет, мир! ".repeat(5),
            "│ abc │ def │".repeat(5),
            "─".repeat(64),
            "\x1b[44mbackground test ".repeat(4),
            "abc e\u{301} 日本😀".repeat(5),
            "https://example.org/long-link".to_owned(),
        ];
        for line in lines.iter().cycle().take(rows * 3) {
            t.feed(line.as_bytes());
            t.feed(b"\x1b[0m\r\n");
        }
        let command = t.commands()[0].prompt;
        for back in [0, 3, rows - 3] {
            a.scroll(false, back as i32);
            for (case, selection) in [
                None,
                Some(((0, 0), (0, 0))),
                Some(((1, 3), (5, 4))),
                Some(((5, 2), (3, 0))),
            ]
            .into_iter()
            .enumerate()
            {
                a.tab_mut().selected = (case == 2).then_some(command);
                a.selection = selection.map(|(start, end)| Selection::Drag(start, end));
                for r in 0..rows {
                    a.update_hover(
                        Target::Screen,
                        a.left() + PAD + 1,
                        TOP + r as i32 * a.font.line_height() + 1,
                    );
                    if a.hovered_link().is_some() {
                        break;
                    }
                }
                assert!(a.hovered_link().is_some());
                for dpi in [1., 1.25, 1.5, 1.75, 2.] {
                    let grouped = pixels(&a, dpi, None);
                    let expected = sequential_pixels(&a, dpi);
                    assert!(
                        grouped == expected,
                        "history={} case={case} dpi={dpi}",
                        a.tab().history.rows.len()
                    );
                }
            }
        }
    }

    #[test]
    fn cursor_shape_replaces_only_one_row_across_scales() {
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            a.focused = true;
            a.resize(640, 280);
            a.tab_mut().term.feed("\x1b[3;1H語e\u{301}\r".as_bytes());
            let mut repaint = Repaint::default();
            repaint.presented(&mut a, dpi);
            let mut screen = pixels(&a, dpi, None);
            for seq in ["2 q", "4 q", "6 q", "3G\x1b[2 q", "?25l", "?25h", "0 q"] {
                a.tab_mut().term.feed(format!("\x1b[{seq}").as_bytes());
                let band = repaint.band(&a, dpi).unwrap();
                assert_eq!(band.rows, 2..3);
                let r = band.rect;
                let strip = pixels(&a, dpi, Some(&band));
                for (row, src) in screen
                    .chunks_mut(r.right as usize)
                    .skip(r.top as usize)
                    .zip(strip.chunks_exact((r.right - r.left) as usize))
                {
                    row[r.left as usize..].copy_from_slice(src);
                }
                assert!(screen == pixels(&a, dpi, None), "dpi {dpi} after {seq}");
                repaint.presented(&mut a, dpi);
            }
        }
    }

    // Apply the pending changes as WM_PAINT does. Return the number of rows, or
    // `None` after a full paint.
    fn update_window(
        a: &mut App,
        dpi: f32,
        repaint: &mut Repaint,
        screen: &mut Vec<u32>,
        label: &str,
    ) -> Option<usize> {
        let Some(band) = repaint.band(a, dpi) else {
            *screen = pixels(a, dpi, None);
            repaint.presented(a, dpi);
            return None;
        };
        let mut count = 0;
        repaint.changes(a, &band, None, |_| true, |rows| count += rows.len());
        update_headers(a, dpi, repaint, screen, label);
        Some(count)
    }

    /// 倍率と、サイドバーの有無。
    const LAYOUTS: [(f32, bool); 6] = [
        (1., true),
        (1., false),
        (1.25, true),
        (1.5, false),
        (1.75, true),
        (2., false),
    ];

    /// 変わった所だけを描いた画面を持ち、描くたびに全面を描いた画面と比べる。
    struct Follower {
        dpi: f32,
        repaint: Repaint,
        screen: Vec<u32>,
    }

    impl Follower {
        fn new(a: &mut App, dpi: f32) -> Self {
            let mut repaint = Repaint::default();
            let screen = pixels(a, dpi, None);
            repaint.presented(a, dpi);
            Self {
                dpi,
                repaint,
                screen,
            }
        }

        /// 描いた行の数と、描いたバー。全面を描いたら None。
        fn update(&mut self, a: &mut App, label: &str) -> Option<(usize, Vec<&'static str>)> {
            let label = format!("{}, {label}", self.dpi);
            let Bars { title, status } = self.repaint.bars(a);
            let rows = update_window(a, self.dpi, &mut self.repaint, &mut self.screen, &label)?;
            let bars = [("title", title), ("status", status)].into_iter();
            Some((rows, bars.filter(|b| b.1).map(|b| b.0).collect()))
        }
    }

    #[test]
    fn the_cursor_row_is_painted_only_when_the_cursor_looks_different() {
        /// 操作の名前、描く行の数、操作。
        type Step = (&'static str, usize, fn(&mut App));
        fn feed(a: &mut App, text: &str) {
            a.tab_mut().term.feed(text.as_bytes());
        }
        fn on_link(a: &App) -> (i32, i32) {
            let (cell, line) = (a.font.cell_width(), a.font.line_height());
            (a.left() + PAD + 8 * cell + 1, TOP + line + 1)
        }
        // カーソルは、リンクのある 2 行目に置いてから始める。
        let steps: [Step; 23] = [
            ("nothing", 0, |_| {}),
            ("a round trip", 0, |a| feed(a, "\x1b[9;1H\x1b[2;9H")),
            ("losing the focus", 1, |a| a.set_focused(false)),
            ("the focus", 1, |a| a.set_focused(true)),
            ("a block", 1, |a| feed(a, "\x1b[2 q")),
            ("the same block", 0, |a| feed(a, "\x1b[2 q")),
            ("an underline", 1, |a| feed(a, "\x1b[4 q")),
            ("blinking", 1, |a| feed(a, "\x1b[?12h")),
            ("a steady block", 1, |a| feed(a, "\x1b[2 q")),
            ("text elsewhere", 1, |a| feed(a, "\x1b7\x1b[5;1Htext\x1b8")),
            ("a link below", 1, |a| {
                let (x, y) = on_link(a);
                assert!(a.update_hover(Target::Screen, x, y));
            }),
            ("a wheel over the link", 1, |a| assert!(a.wheel(false, -1.))),
            ("the same wheel", 0, |a| assert!(!a.wheel(false, -1.))),
            ("a selection", 1, |a| {
                let (x, y) = on_link(a);
                a.click_count(x, y, 2);
                a.finish_selection();
                assert!(a.range().is_some());
            }),
            ("the end of the selection", 1, |a| {
                assert!(a.wheel(false, -1.))
            }),
            ("hiding", 1, |a| feed(a, "\x1b[?25l")),
            ("moving while hidden", 0, |a| feed(a, "\x1b[7;1H")),
            ("the focus while hidden", 0, |a| a.set_focused(false)),
            ("showing", 1, |a| feed(a, "\x1b[?25h")),
            ("moving", 2, |a| feed(a, "\x1b[2;9H")),
            ("reading the history", 20, |a| assert!(a.wheel(false, 3.))),
            ("the focus while reading", 0, |a| a.set_focused(true)),
            ("the latest row", 20, |a| assert!(a.wheel(false, -3.))),
        ];
        for (dpi, sidebar) in LAYOUTS {
            let mut a = app();
            a.sidebar = sidebar;
            let _tx = connect_output(a.tab_mut());
            feed(&mut a, &"line\r\n".repeat(30));
            feed(
                &mut a,
                "\x1b[2;1Hsee https://example.invalid/a 日本\x1b[2;9H",
            );
            let mut window = Follower::new(&mut a, dpi);
            for (label, rows, change) in steps {
                change(&mut a);
                let painted = window.update(&mut a, label).map(|(rows, _)| rows);
                assert_eq!(painted, Some(rows), "{dpi}, {label}");
            }
        }
    }

    #[test]
    fn choosing_a_command_repaints_only_its_rows_and_the_status_bar() {
        for (dpi, sidebar) in LAYOUTS {
            let mut a = app();
            a.sidebar = sidebar;
            let _tx = connect_output(a.tab_mut());
            // 4 行のコマンドを 9 個。画面には 5 個目の最後の行から見える。
            for n in 0..9 {
                let run = format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\n日本語\r\ntwo\r\n\x1b]133;D;{}\x07",
                    n % 2
                );
                a.tab_mut().term.feed(run.as_bytes());
            }
            let mut window = Follower::new(&mut a, dpi);
            let click = |a: &mut App, row: i32| {
                let (x, y) = (a.left() + PAD + 2, TOP + row * a.font.line_height() + 2);
                a.click(x, y);
                a.finish_selection();
            };
            let mut expect = |a: &mut App, label: &str, rows: usize, bars: &[&str]| {
                let painted = window.update(a, label).unwrap();
                assert_eq!((painted.0, &*painted.1), (rows, bars), "{dpi}, {label}");
            };
            click(&mut a, 16);
            expect(&mut a, "a command", 4, &["status"]);
            click(&mut a, 12);
            expect(&mut a, "another command", 8, &[]);
            a.write("x");
            expect(&mut a, "typing", 4, &["status"]);
            // 履歴の中でも、位置が同じなら選んだコマンドの行だけを描く。
            a.scroll(false, 6);
            expect(&mut a, "reading the history", 20, &["status"]);
            click(&mut a, 10);
            expect(&mut a, "a command in the history", 4, &["status"]);
            click(&mut a, 11);
            expect(&mut a, "the same command", 0, &[]);
            // 選んだまま動かすときは、空いた行と先頭の行だけを描く。
            a.scroll(false, 2);
            expect(&mut a, "scrolling", 3, &[]);
            // 選んですぐ動かせば、移した画素に残る前の背景も描き直す。
            click(&mut a, 5);
            a.scroll(false, 1);
            expect(&mut a, "another command and scrolling", 10, &[]);
        }
    }

    #[test]
    fn a_new_name_for_the_pinned_output_repaints_the_title() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let send = |a: &mut App, text: &str| {
            tx.send(Output::from_bytes(text.as_bytes())).unwrap();
            assert!(a.handle_wake());
        };
        let start = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
        send(&mut a, &(start.to_owned() + &"line\r\n".repeat(20)));
        assert_eq!(a.pinned_name(), Some("run"));
        let mut window = Follower::new(&mut a, 1.);
        // コマンドの先頭が見えるまで戻ってから履歴を消すと、同じ出力の名前を読み直す。
        a.scroll(false, 3);
        assert_eq!(a.pinned_name(), None);
        send(&mut a, "\x1b[3J");
        assert!(a.pinned_name().is_some_and(|name| name != "run"));
        let (_, bars) = window.update(&mut a, "renamed").unwrap();
        assert_eq!(bars, ["title"]);
        send(&mut a, "x");
        assert_eq!(window.update(&mut a, "output"), Some((1, vec![])));
    }

    #[test]
    fn git_and_notice_bars_match_full_paint_at_every_scale() {
        for (dpi, sidebar) in LAYOUTS {
            let mut a = app();
            a.sidebar = sidebar;
            let _tx = connect_output(a.tab_mut());
            let sender = connect_output(&mut a.spaces[0].tabs[0]);
            a.tab_mut().term.feed(b"text");
            a.changes.value = Some(crate::changes::Repository {
                name: "repo".into(),
                host: None,
                branch: "main".into(),
                changes: Some(crate::changes::Changes {
                    added: 12,
                    removed: 3,
                }),
            });
            let mut window = Follower::new(&mut a, dpi);
            // Git の管理外のフォルダへ移ると、上下のバーの表示が消える。
            a.tab_mut().dir = "elsewhere".into();
            assert!(a.handle_wake());
            let painted = window.update(&mut a, "git");
            assert_eq!(painted, Some((0, vec!["title", "status"])), "{dpi}");
            // 新しい通知はサイドバーにも出る。その後の名前は、見出しとステータスバーに出る。
            for (output, painted) in [
                ("\x1b]9;Done\x07", None),
                ("\x1b]2;build\x07", Some((0, vec!["status"]))),
            ] {
                sender.send(Output::from_bytes(output.as_bytes())).unwrap();
                assert!(a.handle_wake());
                let renamed = painted.is_some();
                assert_eq!(a.dirty_headers().next().is_some(), renamed, "{dpi}");
                assert_eq!(window.update(&mut a, output), painted, "{dpi}, {output:?}");
            }
        }
    }

    #[test]
    fn synchronized_frames_repaint_only_the_rows_that_differ() {
        // As Ink does: hide the cursor, erase every line and write it again.
        let frame = |mark: char| {
            let mut bytes = "\x1b[?25l\x1b[?2026h".to_owned() + &"\x1b[2K\x1b[1A".repeat(12);
            for line in 0..12 {
                let mark = if line == 9 { mark } else { ' ' };
                bytes += &format!("\x1b[2K\x1b[G\x1b[32m{line:02}\x1b[0m e\u{301}日本 {mark}\r\n");
            }
            bytes + "\x1b[?2026l\x1b[?25h"
        };
        for dpi in [1., 1.25, 1.5, 1.75, 2.] {
            for alternate in [false, true] {
                let mut a = app();
                let tx = connect_output(a.tab_mut());
                if alternate {
                    a.tab_mut().term.feed(b"\x1b[?1049h");
                }
                let intro = "\x1b]133;A\x07$ \x1b]133;B\x07agent\r\n\x1b]133;C\x07".to_owned();
                a.tab_mut().term.feed(intro.as_bytes());
                a.tab_mut().term.feed(&b"log\r\n".repeat(20));
                a.tab_mut().term.feed(frame('|').as_bytes());
                let mut repaint = Repaint::default();
                let mut screen = pixels(&a, dpi, None);
                repaint.presented(&mut a, dpi);
                for mark in ['/', '-', '\\'] {
                    let bytes = frame(mark);
                    let (first, last) = bytes.split_at(120);
                    for (part, held) in [(first, true), (last, false)] {
                        tx.send(Output::from_bytes(part.as_bytes())).unwrap();
                        assert!(a.handle_wake());
                        assert_eq!(a.holding_frame(), held);
                        a.extend_held_frame();
                        let label = format!("{dpi}, {alternate}, {mark:?}, held {held}");
                        let rows = update_window(&mut a, dpi, &mut repaint, &mut screen, &label);
                        // The cursor row, then the row with the new mark as well.
                        assert_eq!(rows, Some(if held { 1 } else { 2 }), "{label}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_rewritten_screen_paints_only_the_rows_that_changed() {
        use crate::app::tests::{agent_lines, rewrites};
        /// 名前と、強調を付ける操作。
        type Mark = (&'static str, fn(&mut App));
        fn cell(a: &App, row: i32, col: i32) -> (i32, i32) {
            let (cw, lh) = (a.font.cell_width(), a.font.line_height());
            (a.left() + PAD + col * cw + 1, TOP + row * lh + 1)
        }
        // 書き直しの間、ずっと見えている強調。変わる行は 6 行目、リンクは 7 行目にある。
        let highlights: [Mark; 5] = [
            ("no highlight", |_| {}),
            ("a selection", |a| {
                let ((x, y), (to_x, to_y)) = (cell(a, 2, 3), cell(a, 6, 9));
                a.click(x, y);
                a.drag(to_x, to_y);
                a.finish_selection();
                assert!(a.range().is_some());
            }),
            ("a link", |a| {
                let (x, y) = cell(a, 6, 8);
                a.update_hover(Target::Screen, x, y);
                assert!(a.hovered_link().is_some());
            }),
            ("a chosen command", |a| {
                let (x, y) = cell(a, 0, 1);
                a.click(x, y);
                a.finish_selection();
            }),
            ("a search", |a| {
                // 代替画面では開かない。
                a.toggle_history_search();
                a.write("plain");
                for _ in 0..3 {
                    a.handle_wake();
                }
                let found = a.search_range().is_some();
                assert_ne!(found, a.tab().term.alternate_screen());
            }),
        ];
        let frame = |way: usize, mark| rewrites(1, &agent_lines(mark)).swap_remove(way);
        let mut turn = 0;
        for (dpi, sidebar) in LAYOUTS {
            for (name, highlight) in highlights {
                for way in 0..rewrites(1, &[]).len() {
                    // 代替画面か、同期出力か、1 フレームが届く回数。
                    let (alternate, synchronized, reads) = [
                        (false, false, 1),
                        (true, true, 1),
                        (false, true, 2),
                        (true, false, 2),
                        (false, false, 2),
                    ][turn % 5];
                    turn += 1;
                    let mut a = app();
                    a.sidebar = sidebar;
                    let tx = connect_output(a.tab_mut());
                    let start = if alternate { "\x1b[?1049h" } else { "" };
                    let command = "\x1b]133;A\x07$ \x1b]133;B\x07agent\r\n\x1b]133;C\x07";
                    // 上へ消していく書き方は、カーソルが下にある状態から始める。
                    let below = [0, way].map(|way| frame(way, ' ').1).concat();
                    let first = [start, "\x1b[H", command, &below].concat();
                    a.tab_mut().term.feed(first.as_bytes());
                    highlight(&mut a);
                    let mut window = Follower::new(&mut a, dpi);
                    for mark in ['|', '/'] {
                        let (way, mut bytes) = frame(way, mark);
                        let linked = a.hovered_link().is_some();
                        if synchronized {
                            bytes = format!("\x1b[?2026h{bytes}\x1b[?2026l");
                        }
                        let label = format!(
                            "{way}, {name}, alternate {alternate}, synchronized {synchronized}, reads {reads}, {mark}"
                        );
                        for part in bytes.as_bytes().chunks(bytes.len().div_ceil(reads)) {
                            tx.send(Output::from_bytes(part)).unwrap();
                            a.handle_wake();
                            if a.holding_frame() {
                                a.extend_held_frame();
                                let painted = window.update(&mut a, &label);
                                assert_eq!(painted, Some((0, vec![])), "{dpi}, {label}");
                            }
                        }
                        // 検索は、出力の後に何回かに分けて探し直す。
                        for _ in 0..3 {
                            a.handle_wake();
                        }
                        // 受信の途中で文字が消えたリンクは、ポインターを動かすまで強調しない。
                        let lost = linked && a.hovered_link().is_none();
                        let expected = if lost {
                            (2, vec!["status"])
                        } else {
                            (1, vec![])
                        };
                        let painted = window.update(&mut a, &label);
                        assert_eq!(painted, Some(expected), "{dpi}, {label}");
                    }
                }
            }
        }
    }

    /// 画面の書き直しに、選択、リンク、スクロール、コマンドの終わりを混ぜる。
    #[test]
    fn random_rewrites_match_full_paint_with_highlights_and_scrolls() {
        use crate::app::tests::rewrites;
        let mut count = 0;
        for (seed, (dpi, sidebar)) in LAYOUTS.into_iter().enumerate() {
            let mut state = (seed as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut next = |limit: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % limit as u64) as usize
            };
            let mut a = app();
            a.sidebar = sidebar;
            a.resize(640, 360);
            let (cols, rows) = (a.tab().term.cols(), a.tab().term.rows());
            let texts = [
                "".into(),
                "plain".into(),
                "plain".into(),
                "  日本語 😀".into(),
                "\x1b[32m緑\x1b[m \x1b[7mrev\x1b[m".into(),
                "e\u{301}か\u{3099} ⚠\u{fe0f}".into(),
                "\x1b[44m 背景 \x1b[K\x1b[m".into(),
                "https://example.invalid/a".into(),
                "\x1b[3mfgj\x1b[m \x1b[38;2;200;100;50m█▓ ─┼\x1b[m".into(),
                // 右端まで書く行と、次の行へ折り返す行。
                "x".repeat(cols),
                "y".repeat(cols + 3),
            ];
            let tx = connect_output(a.tab_mut());
            let run = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
            a.tab_mut().term.feed(run.as_bytes());
            let mut lines = vec![texts[1].clone(); rows - 4];
            let mut window = Follower::new(&mut a, dpi);
            let mut log = Vec::new();
            for step in 0..90 {
                for _ in 0..next(3) {
                    lines[next(rows - 4)] = texts[next(texts.len())].clone();
                }
                let at = |a: &App, row: usize, col: usize| {
                    let (cw, lh) = (a.font.cell_width(), a.font.line_height());
                    let x = a.left() + PAD + col as i32 * cw + 1;
                    (x, TOP + row as i32 * lh + 1)
                };
                let (x, y) = at(&a, next(rows), next(30));
                let action = next(12);
                log.push(format!("action {action} at {x},{y}"));
                match action {
                    0 | 1 => drop(a.update_hover(Target::Screen, x, y)),
                    2 => {
                        a.click(x, y);
                        let (x, y) = at(&a, next(rows), next(30));
                        a.drag(x, y);
                        a.finish_selection();
                    }
                    3 => {
                        a.click(x, y);
                        a.finish_selection();
                    }
                    4 => a.tab_mut().term.feed(b"\x1b7\x1b[99;1H\r\nlog\x1b8"),
                    // 右端に同じ文字を書き直し、次の行とのつながりだけを切る。
                    5 => {
                        let last = a.tab().term.row_cells(1)[cols - 1].codepoint();
                        let last = char::from_u32(last).filter(|&c| c > ' ').unwrap_or('x');
                        let same = format!("\x1b7\x1b[2;{cols}H{last}\x1b8");
                        a.tab_mut().term.feed(same.as_bytes());
                    }
                    6 => {
                        a.tab_mut().term.feed(b"\x1b]133;D;1\x07");
                        a.tab_mut().term.feed(run.as_bytes());
                    }
                    7 => window.repaint.damage.release(),
                    _ => {}
                }
                let (way, mut bytes) = {
                    let mut ways = rewrites(next(2), &lines);
                    let way = next(ways.len());
                    ways.swap_remove(way)
                };
                if next(2) == 0 {
                    bytes = format!("\x1b[?2026h{bytes}\x1b[?2026l");
                }
                let reads = 1 + next(3);
                log.push(format!("{way}, {reads} reads, {bytes:?}"));
                for part in bytes.as_bytes().chunks(bytes.len().div_ceil(reads)) {
                    tx.send(Output::from_bytes(part)).unwrap();
                    a.handle_wake();
                    a.extend_held_frame();
                    // 続きが届くまで描かないこともある。
                    if next(3) != 0 {
                        let from = log.len().saturating_sub(6);
                        let label = format!("step {step}\n{}", log[from..].join("\n"));
                        let painted = window.update(&mut a, &label);
                        count += usize::from(painted.is_some_and(|(painted, _)| painted < rows));
                    }
                }
            }
        }
        assert!(count > 200, "{count}");
    }

    #[test]
    fn rows_that_change_back_before_the_paint_stay_in_the_band() {
        let mut a = app();
        let mut repaint = Repaint::default();
        let feed = |a: &mut App, text: &str| a.tab_mut().term.feed(text.as_bytes());
        feed(&mut a, "\x1b[3;1Hone\r\ntwo\r\nthree\x1b[15;1H");
        repaint.presented(&mut a, 1.);
        // 消しただけの画面で、描画を頼んだ。
        feed(&mut a, "\x1b[3;1H\x1b[J\x1b[15;1H");
        let band = repaint.band(&a, 1.).unwrap();
        assert_eq!(band.rows, 2..5);
        repaint.pending = Some(Pending {
            band,
            bars: Bars::default(),
            shifted: false,
        });
        // 描く前に元の文字へ戻り、別の行だけが変わる。
        feed(&mut a, "\x1b[3;1Hone\r\ntwo\r\nthree\x1b[9;1Hnew\x1b[15;1H");
        let band = repaint.band(&a, 1.).unwrap();
        assert_eq!(band.rows, 2..9);
        let mut parts = Vec::new();
        repaint.changes(&a, &band, None, |_| true, |rows| parts.extend(rows));
        assert_eq!(parts, [8]);
    }

    #[test]
    fn a_wrap_cut_by_the_same_character_moves_the_marks_below() {
        for (dpi, sidebar) in LAYOUTS {
            let mut a = app();
            a.sidebar = sidebar;
            let tx = connect_output(a.tab_mut());
            let cols = a.tab().term.cols();
            let text = "x".repeat(cols + 5)
                + "\r\nplain\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07out\r\n";
            a.tab_mut().term.feed(text.as_bytes());
            let mut window = Follower::new(&mut a, dpi);
            // 右端の文字を同じ文字で書き直すと、次の行へ続く印だけが消える。
            let before = a.tab().term.row_cells(0).to_vec();
            let same = format!("\x1b7\x1b[1;{cols}Hx\x1b8");
            tx.send(Output::from_bytes(same.as_bytes())).unwrap();
            assert!(a.handle_wake());
            assert_eq!(a.tab().term.row_cells(0), before);
            assert!(!a.tab().term.row_meta(0).is_wrapped());
            // 下の行の数え方が 1 行ずれ、コマンドの先頭の印が 4 行目から 3 行目へ移る。
            let painted = window.update(&mut a, "cut");
            assert_eq!(painted, Some((2, vec![])), "{dpi}");
        }
    }

    #[test]
    fn random_synchronized_output_matches_full_paint_at_any_split() {
        const PARTS: [&str; 28] = [
            "\x1b[?2026h",
            "\x1b[?2026h",
            "\x1b[?2026l",
            "\x1b[?2026l",
            "\x1b[?25l",
            "\x1b[?25h",
            "\r\n",
            "\r\nline\r\n",
            "plain text",
            "\x1b[31m赤い文字\x1b[0m",
            "e\u{301}か\u{3099}",
            "\x1b[2K\x1b[1A\x1b[2K\x1b[G",
            "\x1b[H",
            "\x1b[5;3H",
            "\x1b[9;1Hsame",
            "\x1b[K",
            "\x1b[J",
            "\x1b[2;8r\x1b[8;1H\r\n\x1b[r",
            "\x1b[3;1H\x1b[L",
            "\x1b[3;1H\x1b[M",
            "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07",
            "\x1b]133;D;0\x07",
            "\x1b]133;D;1\x07",
            "\x1b[44m\x1b[2K\x1b[0m",
            // 同じ内容の書き直し。
            "\x1b[H\x1b[2J一行目\r\n\x1b[31m赤い行\x1b[0m\r\n\r\nlast\x1b[9;1H",
            "\x1b[H\x1b[J一行目\r\n\x1b[32m緑の行\x1b[0m\r\n\r\nlast\x1b[9;1H",
            "\x1b7\x1b[H\x1b[2K一行目\r\n\x1b[2K\x1b[31m赤い行\x1b[0m\x1b8",
            "\x1b[H一行目\x1b[K\r\ne\u{301}か\u{3099}\x1b[K\x1b[9;1H",
        ];
        for seed in 1..=8u64 {
            let dpi = if seed % 2 == 0 { 1. } else { 1.5 };
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut next = |limit: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % limit as u64) as usize
            };
            let mut a = app();
            a.resize(640, 320);
            let tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            let mut screen = pixels(&a, dpi, None);
            repaint.presented(&mut a, dpi);
            let mut log = Vec::new();
            for step in 0..60 {
                let bytes: String = (0..=next(6)).map(|_| PARTS[next(PARTS.len())]).collect();
                let split = next(bytes.len() + 1);
                for part in [&bytes.as_bytes()[..split], &bytes.as_bytes()[split..]] {
                    log.push(String::from_utf8_lossy(part).into_owned());
                    tx.send(Output::from_bytes(part)).unwrap();
                    // A paint can also be skipped until the next output.
                    if a.handle_wake() && next(4) != 0 {
                        let label = format!(
                            "seed {seed}, step {step}, {:?}",
                            &log[log.len().saturating_sub(6)..]
                        );
                        update_window(&mut a, dpi, &mut repaint, &mut screen, &label);
                    }
                }
            }
        }
    }
    #[test]
    fn surrounding_changes_still_force_full_paint_during_a_hold() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().term.feed(b"\x1b[?1049h");
        let mut repaint = Repaint::default();
        repaint.presented(&mut a, 1.);
        tx.send(Output::from_bytes(b"done\x1b[?2026hpartial"))
            .unwrap();
        a.handle_wake();
        assert!(a.holding_frame());
        assert!(repaint.band(&a, 1.).is_some());
        assert!(repaint.band(&a, 1.25).is_none());
        a.chrome_dirty = true;
        assert!(repaint.band(&a, 1.).is_none());
        a.chrome_dirty = false;
        a.tab_mut().term.feed(b"\x1b[?1049l");
        assert!(repaint.band(&a, 1.).is_none());
    }

    #[test]
    fn command_guides_match_full_paint() {
        crate::app::tests::check_command_views(|a| {
            for dpi in [1., 1.25, 1.5] {
                let full = pixels(a, dpi, None);
                paint::assert_solid_command_lines(a, &full, dpi);
                for row in 0..a.tab().term.rows() {
                    let band = Band::new(a, dpi, row..row + 1);
                    let strip = pixels(a, dpi, Some(&band));
                    let r = band.rect;
                    let width = (r.right - r.left) as usize;
                    let x = |n: i32| ((n as f32 * dpi).round() as i32 - r.left) as usize;
                    let guide = x(a.left() + 4)..x(a.left() + 10);
                    let dots = x(a.width - 14)..x(a.width - 7);
                    for (dy, line) in strip.chunks_exact(width).enumerate() {
                        let start = (r.top as usize + dy) * r.right as usize + r.left as usize;
                        for area in [&guide, &dots] {
                            assert_eq!(
                                &line[area.clone()],
                                &full[start + area.start..start + area.end],
                                "row {row}, dy {dy}, dpi {dpi}"
                            );
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn reverse_video_paints_through_the_space_below_the_last_row() {
        for dpi in [1., 1.25, 1.5] {
            let mut a = app();
            a.set_display_scale(dpi);
            a.resize(850, 419);
            a.tab_mut().term.feed(b"abc");
            let mut repaint = Repaint::default();
            for mode in [b"\x1b[?5h", b"\x1b[?5l"] {
                repaint.presented(&mut a, dpi);
                a.tab_mut().term.feed(mode);
                let band = repaint.band(&a, dpi).unwrap();
                let r = band.rect;
                assert_eq!(r.bottom, ((a.height - BOTTOM) as f32 * dpi).round() as i32);
                let full = pixels(&a, dpi, None);
                let strip = pixels(&a, dpi, Some(&band));
                let expected = full
                    .chunks(r.right as usize)
                    .take(r.bottom as usize)
                    .skip(r.top as usize)
                    .flat_map(|row| &row[r.left as usize..]);
                assert!(expected.eq(&strip), "dpi {dpi}");
            }
        }
    }

    #[test]
    fn echo_matches_full_paint_at_fractional_scale() {
        for dpi in [1.0, 1.25, 1.5] {
            let mut a = app();
            let _tx = connect_output(a.tab_mut());
            let mut repaint = Repaint::default();
            a.tab_mut().term.feed(b"\x1b[5;2H");
            repaint.presented(&mut a, dpi);
            a.tab_mut()
                .term
                .feed("echo\x1b[3mf\x1b[1;4;44m日本語\x1b[0mN".as_bytes());
            let band = repaint.band(&a, dpi).unwrap();
            assert_eq!(band.rows, 4..5);
            let r = band.rect;
            let full = pixels(&a, dpi, None);
            let strip = pixels(&a, dpi, Some(&band));
            let expected = full
                .chunks(r.right as usize)
                .take(r.bottom as usize)
                .skip(r.top as usize)
                .flat_map(|row| &row[r.left as usize..]);
            assert!(expected.eq(&strip), "dpi {dpi}");
        }
    }
}
