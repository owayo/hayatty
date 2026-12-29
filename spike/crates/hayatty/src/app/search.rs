//! One active search per window. Only retain the current result, a resumable
//! scan and one range of lines without a match. A queued output wake continues
//! the scan on the terminal's owning thread.
mod matcher;
#[cfg(test)]
mod tests;
mod toolbar;

use super::{App, KeyModifiers, Point, Tab, Target, Terminal, TerminalKey, TextPos};
use hayatty_vt::{clusters::Clusters, history::BlockReader};
use matcher::Matcher;
use std::ops::{ControlFlow, Range};
use std::task::Poll;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

type Hit = (TextPos, TextPos);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SearchAction {
    Field,
    Previous,
    Next,
    Kana,
    Close,
}

struct Scan {
    first: u64,
    last: u64,
    // Lines before this were already complete when the scan started.
    closed: u64,
    line: u64,
    previous: bool,
    origin: Option<TextPos>,
    wrapped: bool,
}

// Why a scan does not go on to the next line.
enum Stop {
    Match(Hit),
    // Check the last grapheme with the continuation before accepting an earlier match.
    Split(Option<Hit>, Range<u32>),
    End,
    Deadline,
}

// Reading the clock takes longer than ruling out a short line.
struct Clock {
    deadline: Instant,
    unread: usize,
}

impl Clock {
    fn expired_after(&mut self, bytes: usize) -> bool {
        // An empty line takes time as well.
        self.unread += bytes + 16;
        if self.unread < 2048 {
            return false;
        }
        self.unread = 0;
        Instant::now() >= self.deadline
    }
}

// The blocks of the history read last. A line that was split can go on in the next block, so keep
// both once there is one. Leave the blocks kept for scrolling alone.
#[derive(Default)]
struct Blocks {
    readers: [BlockReader; 2],
    both: bool,
}

impl Blocks {
    fn reader(&mut self, line: u64) -> &mut BlockReader {
        if self.both && !self.readers[0].holds(line) {
            self.readers.swap(0, 1);
        }
        &mut self.readers[0]
    }

    // Read one line next to a split. The scan itself borrows whole blocks.
    fn line<R>(
        &mut self,
        term: &mut Terminal,
        line: u64,
        read: impl FnOnce(&str, Clusters<'_>) -> R,
    ) -> Option<R> {
        if line >= term.first_screen_line_id() {
            return term.with_logical_line(line, |text, _, clusters| read(text, clusters));
        }
        self.both = true;
        let history = term.history_mut();
        history.with_block(line, self.reader(line), |block| {
            let line = block.line((line - block.first_id) as usize);
            read(line.text, line.clusters)
        })
    }

    fn continues(&mut self, term: &mut Terminal, line: u64) -> bool {
        if line >= term.first_screen_line_id() {
            return term.line_continues_previous(line);
        }
        self.both = true;
        let history = term.history_mut();
        let read = history.with_block(line, self.reader(line), |block| {
            let line = block.line((line - block.first_id) as usize);
            line.continues_previous()
        });
        read == Some(true)
    }

    // Output cannot change which of the lines before this one match. A line that was split goes on
    // under the next number. Leave it out if its match could end on the screen, `reach` characters
    // further.
    fn settled(&mut self, term: &mut Terminal, reach: usize) -> u64 {
        let first = term.history().first_id();
        let (mut line, mut left) = (term.first_screen_line_id(), reach);
        while left > 0 && line > first && self.continues(term, line) {
            line -= 1;
            // No character takes up more than 64 bytes. A split line is far longer than any query,
            // unless something has cut it.
            let read = self.line(term, line, |text, _| text.len() / 64);
            left = left.saturating_sub(read.unwrap_or(0));
        }
        line
    }
}

// Both ends of a cell and its text.
type Cell<'t> = (&'t str, TextPos, TextPos);

// The text starts at `first`.
fn cells<'t>(
    first: TextPos,
    text: &'t str,
    clusters: Clusters<'t>,
) -> impl Iterator<Item = Cell<'t>> {
    clusters.cells(text).scan(first, |pos, (unit, width)| {
        let start = *pos;
        pos.cell += u32::from(width);
        Some((unit, start, *pos))
    })
}

fn longer(a: Range<u64>, b: Range<u64>) -> Range<u64> {
    let len = |r: &Range<u64>| r.end.saturating_sub(r.start);
    if len(&b) > len(&a) { b } else { a }
}

impl Scan {
    fn new(
        term: &Terminal,
        closed: u64,
        previous: bool,
        origin: Option<TextPos>,
        missed: &Range<u64>,
    ) -> Self {
        let first = term.history().first_id();
        let last = term.end_line_id() - 1;
        let mut scan = Self {
            first,
            last,
            closed,
            line: first,
            previous,
            origin: origin.filter(|p| (first..=last).contains(&p.line)),
            wrapped: false,
        };
        scan.line = scan.origin.map_or_else(|| scan.entry(missed), |p| p.line);
        scan
    }

    // Visit the starting line in two parts. After wrapping, include the
    // original hit so a single match remains selected in both directions.
    fn starts(&self) -> Range<u32> {
        if let Some(p) = self.origin.filter(|p| p.line == self.line) {
            let split = p.cell.saturating_add(u32::from(!self.previous));
            if self.previous != self.wrapped {
                return 0..split;
            }
            return split..u32::MAX;
        }
        0..u32::MAX
    }

    // The end of the history where the scan comes in, past any lines ruled out.
    fn entry(&self, missed: &Range<u64>) -> u64 {
        if self.previous {
            self.last
        } else if missed.contains(&self.first) {
            missed.end
        } else {
            self.first
        }
    }

    fn advance(&mut self, missed: &Range<u64>) -> bool {
        if self.wrapped && self.origin.is_some_and(|p| self.line == p.line) {
            return false;
        }
        // Step over the lines ruled out next to this one.
        let mut line = self.line;
        if self.previous && missed.contains(&line.wrapping_sub(1)) {
            line = missed.start;
        } else if !self.previous && missed.contains(&(line + 1)) {
            line = missed.end - 1;
        }
        if self.previous && line > self.first {
            self.line = line - 1;
        } else if !self.previous && line < self.last {
            self.line = line + 1;
        } else if !self.wrapped && self.origin.is_some() {
            self.wrapped = true;
            self.line = self.entry(missed);
        } else {
            return false;
        }
        true
    }

    // Complete lines which the scan covers before or after it wraps. Leave out
    // the starting line, as each side only checks a part of it.
    fn leg(&self, wrapped: bool) -> Range<u64> {
        match self.origin {
            Some(p) if self.previous == wrapped => (p.line + 1).max(self.first)..self.closed,
            Some(p) => self.first..p.line.min(self.closed),
            None => self.first..self.closed,
        }
    }

    // The longest run of complete lines which the scan has ruled out so far.
    fn ruled_out(&self) -> Range<u64> {
        let leg = self.leg(self.wrapped);
        let passed = if self.previous {
            leg.start.max(self.line + 1)..leg.end
        } else {
            leg.start..leg.end.min(self.line)
        };
        if self.wrapped {
            longer(self.leg(false), passed)
        } else {
            passed
        }
    }

    // Check one line and move on to the next. The text starts at the cell `first`.
    fn visit(
        &mut self,
        (text, ascii, clusters): (&str, bool, Clusters<'_>),
        first: u32,
        (continued, split): (bool, bool),
        matcher: &mut Matcher,
        missed: &Range<u64>,
        clock: &mut Clock,
    ) -> ControlFlow<Stop> {
        #[cfg(test)]
        tests::LINES_READ.set(tests::LINES_READ.get() + u64::from(!matcher.partial()));
        let mut starts = self.starts();
        // A half-width voiced mark extends the preceding grapheme. Only the scan
        // starting on that side of the split sees the whole grapheme.
        if continued && self.line > self.first && text.starts_with(['ﾞ', 'ﾟ']) {
            starts.start = starts.start.max(1);
        }
        // Leave the last grapheme to the joined text. An apparent match there
        // must not displace an earlier one when searching backwards.
        let text = if split && let Some((end, _)) = text.grapheme_indices(true).next_back() {
            &text[..end]
        } else {
            text
        };
        let found = matcher.line(
            text,
            ascii,
            clusters,
            starts.start.saturating_sub(first)..starts.end.saturating_sub(first),
            self.previous,
            clock.deadline,
        );
        let Poll::Ready(found) = found else {
            return ControlFlow::Break(Stop::Deadline);
        };
        matcher.reset_line();
        let pos = |cell| TextPos {
            line: self.line,
            cell: first + cell,
        };
        let found = found.map(|(start, end)| (pos(start), pos(end)));
        if split && (self.previous || found.is_none()) {
            return ControlFlow::Break(Stop::Split(found, starts));
        }
        if let Some(hit) = found {
            return ControlFlow::Break(Stop::Match(hit));
        }
        if !self.advance(missed) {
            return ControlFlow::Break(Stop::End);
        }
        if clock.expired_after(text.len()) {
            return ControlFlow::Break(Stop::Deadline);
        }
        ControlFlow::Continue(())
    }

    // Match through the last grapheme or into the continuation, joining before folding.
    fn across(
        &self,
        term: &mut Terminal,
        blocks: &mut Blocks,
        matcher: &Matcher,
        starts: Range<u32>,
    ) -> Option<Hit> {
        let pattern = matcher.pattern();
        if pattern.is_empty() {
            return None;
        }
        // Where each line starts in the text, and how much of it was left out before that.
        let (mut text, mut parts) = (String::new(), Vec::new());
        blocks.line(term, self.line, |line, _| {
            // Every grapheme has at least one character.
            let from = line.grapheme_indices(true).nth_back(pattern.len());
            let from = from.map_or(0, |(index, _)| index);
            parts.push((self.line, 0, from));
            text.push_str(&line[from..]);
        })?;
        let split = text.len();
        // A mark that joins the letter before a split does not count, so read more than enough.
        let (mut line, mut left) = (self.line, 2 * pattern.len());
        while left > 0 && blocks.continues(term, line + 1) {
            line += 1;
            parts.push((line, text.len(), 0));
            blocks.line(term, line, |line, _| {
                for grapheme in line.graphemes(true).take(left) {
                    text.push_str(grapheme);
                    left -= 1;
                }
            })?;
        }
        // Rule out repeated ASCII prefixes in one pass before comparing overlapping windows.
        if text.is_ascii() && !matcher.may_match(&text, true) {
            return None;
        }
        // Give each folded character the bytes of its grapheme.
        #[cfg(test)]
        tests::SPLITS_FOLDED.set(tests::SPLITS_FOLDED.get() + 1);
        let mut chars = Vec::new();
        for (index, grapheme) in text.grapheme_indices(true) {
            let bytes = index..index + grapheme.len();
            chars.extend(matcher.folded(grapheme).map(|ch| (ch, bytes.clone())));
        }
        // On the line where navigation began, many overlapping matches can
        // lie on the wrong side of the cursor. Walk its cells at most once to
        // exclude those starts, including when the first cells were evicted.
        let mut allowed = 0..split;
        if starts != (0..u32::MAX) {
            let first = TextPos {
                line: self.line,
                cell: term.history().first_cell(self.line),
            };
            let skipped = parts[0].2;
            allowed = blocks.line(term, self.line, |text, clusters| {
                let mut bytes = 0..0;
                for (unit, pos, _) in cells(first, text, clusters) {
                    if pos.cell >= starts.end {
                        break;
                    }
                    bytes.end += unit.len();
                    if pos.cell < starts.start {
                        bytes.start = bytes.end;
                    }
                }
                bytes.start.saturating_sub(skipped)..bytes.end.saturating_sub(skipped)
            })?;
        }
        // Only convert the two endpoints of the selected match.
        let mut cell = |byte: usize| {
            #[cfg(test)]
            tests::SPLIT_LOOKUPS.set(tests::SPLIT_LOOKUPS.get() + 1);
            let part = parts.partition_point(|&(_, start, _)| start <= byte) - 1;
            let (line, start, before) = parts[part];
            let mut left = before + byte - start;
            let first = TextPos {
                line,
                cell: term.history().first_cell(line),
            };
            blocks.line(term, line, |text, clusters| {
                cells(first, text, clusters).find_map(|(unit, start, end)| {
                    let found = left < unit.len();
                    left = left.saturating_sub(unit.len());
                    found.then_some((start, end))
                })
            })?
        };
        let mut hits = chars.windows(pattern.len()).filter_map(|chars| {
            let bytes = chars[0].1.start..chars[chars.len() - 1].1.end;
            let same = || chars.iter().map(|c| c.0).eq(pattern.iter().copied());
            if !allowed.contains(&bytes.start) || bytes.end < split || !same() {
                return None;
            }
            Some((cell(bytes.start)?.0, cell(bytes.end - 1)?.1))
        });
        if self.previous {
            hits.next_back()
        } else {
            hits.next()
        }
    }
}

#[derive(Default)]
pub(super) struct HistorySearch {
    owner: (usize, usize),
    query: String,
    kana: bool,
    matcher: Matcher,
    scan: Option<Scan>,
    hit: Option<Hit>,
    // A mark on the next line can still change the final grapheme.
    hit_at_split: bool,
    // The user asked for this result and has not seen it yet. A scan caused by
    // output leaves the page where the user is reading.
    reveal: bool,
    screen: u64,
    settled: u64,
    // The first position which was left in the history or on the screen.
    kept: Option<TextPos>,
    // Each history line in this range failed to match. Output never changes a
    // complete line. The live screen (including a partially scrolled line) is
    // always mutable, so leave it out.
    missed: Range<u64>,
    // Output arrived during the scan.
    dirty: bool,
    blocks: Blocks,
}

impl HistorySearch {
    fn pending(&self) -> bool {
        self.scan.is_some()
    }

    fn stop(&mut self) {
        if let Some(scan) = self.scan.take() {
            // An unfinished scan can leave a gap between its lines and the
            // range it was heading for. Keep the one that saves more reading.
            self.missed = longer(self.missed.clone(), scan.ruled_out());
        }
        self.matcher.reset_line();
        self.dirty = false;
    }

    fn forget(&mut self) {
        self.scan = None;
        self.missed = 0..0;
    }

    fn restart(&mut self, term: &mut Terminal, previous: bool, origin: Option<TextPos>) {
        self.stop();
        self.screen = term.first_screen_line_id();
        self.settled = self.blocks.settled(term, self.matcher.pattern().len());
        self.kept = Some(term.history().first_pos());
        self.hit = None;
        self.hit_at_split = false;
        self.scan = (!self.query.is_empty())
            .then(|| Scan::new(term, self.settled, previous, origin, &self.missed));
    }

    // Every line has been checked without a match.
    fn finish(&mut self, term: &mut Terminal) {
        if let Some(scan) = self.scan.take() {
            self.missed = scan.first..scan.closed;
        }
        if self.dirty {
            self.restart(term, true, None);
        }
    }

    fn update(&mut self, term: &mut Terminal, received: bool) {
        let screen = term.first_screen_line_id();
        let kept = term.history().first_pos();
        let first = kept.line;
        // The first line has lost its start, so it reads differently.
        let cut = self.kept.replace(kept) != Some(kept) && kept.cell > 0;
        // Lines dropped from the history no longer count for its length.
        self.missed.start = self.missed.start.max(first);
        if !received
            && self.hit.map_or(!cut, |(pos, _)| pos >= kept)
            && self.scan.as_ref().is_none_or(|s| s.first >= first)
        {
            return;
        }
        // Lines from here on may differ from what has been checked.
        let changed = self.screen.min(screen);
        self.screen = screen;
        let settled = self.blocks.settled(term, self.matcher.pattern().len());
        let closed = self.settled.min(settled);
        self.settled = settled;
        self.missed.end = self.missed.end.min(closed);
        if let Some((start, end)) = self.hit {
            if start < kept {
                self.restart(term, true, None);
            } else if end.line >= changed || (self.hit_at_split && end.line + 1 == changed) {
                // The screen is mutable. Check the same position first, then
                // look for an earlier match if the terminal overwrote it.
                self.restart(
                    term,
                    true,
                    Some(TextPos {
                        line: start.line,
                        cell: start.cell.saturating_add(1),
                    }),
                );
            }
        } else if let Some(scan) = &mut self.scan {
            // Finish the snapshot even while output is streaming. Only the
            // former screen and appended lines need a second pass on a miss.
            self.dirty = true;
            scan.first = scan.first.max(first);
            scan.closed = scan.closed.min(closed);
            if scan.last < first {
                self.restart(term, true, None);
            } else if scan.line < first || (cut && scan.line == first) {
                self.matcher.reset_line();
                scan.line = first;
            } else if scan.line >= changed && self.matcher.partial() {
                // Do not let repeated writes to a long live line prevent
                // the rest of the history from being visited.
                self.matcher.reset_line();
                if !scan.advance(&self.missed) {
                    self.finish(term);
                }
            }
        } else {
            self.restart(term, true, None);
        }
    }

    fn step(&mut self, term: &mut Terminal, deadline: Instant) {
        let screen = term.first_screen_line_id();
        let kept = term.history().first_pos();
        let first_cell = |line| if line == kept.line { kept.cell } else { 0 };
        let mut clock = Clock {
            deadline,
            unread: 0,
        };
        while let Some(scan) = &mut self.scan {
            let (matcher, missed) = (&mut self.matcher, &self.missed);
            let read = if scan.line < screen {
                let history = term.history_mut();
                history.with_block(scan.line, self.blocks.reader(scan.line), |block| {
                    let first = block.first_id;
                    let lines = first..screen.min(first + block.lines.len() as u64);
                    while lines.contains(&scan.line) {
                        let line = block.line((scan.line - first) as usize);
                        let split = (line.continues_previous(), line.is_split());
                        let line = (line.text, line.is_ascii(), line.clusters);
                        let cell = first_cell(scan.line);
                        scan.visit(line, cell, split, matcher, missed, &mut clock)?;
                    }
                    ControlFlow::Continue(())
                })
            } else {
                // Only a query beginning with a folded mark can match a leading
                // voiced mark. Avoid a second walk over the screen otherwise.
                let continued = matches!(
                    matcher.pattern().first().copied(),
                    Some('\u{3099}' | '\u{309a}')
                ) && term.line_continues_previous(scan.line);
                let split = (continued, term.line_continues_previous(scan.line + 1));
                let cell = first_cell(scan.line);
                term.with_logical_line(scan.line, |text, ascii, clusters| {
                    let line = (text, ascii, clusters);
                    scan.visit(line, cell, split, matcher, missed, &mut clock)
                })
            };
            let stop = match read {
                Some(ControlFlow::Break(Stop::Split(found, starts))) => {
                    let joined = scan.across(term, &mut self.blocks, matcher, starts);
                    self.hit_at_split = joined.is_some_and(|(_, end)| end.line == scan.line);
                    match joined.or(found) {
                        Some(hit) => Some(Stop::Match(hit)),
                        None => (!scan.advance(missed)).then_some(Stop::End),
                    }
                }
                Some(flow) => flow.break_value(),
                // The screen has lost this line since the scan started.
                None => {
                    matcher.reset_line();
                    (!scan.advance(missed)).then_some(Stop::End)
                }
            };
            match stop {
                Some(Stop::Match(hit)) => {
                    self.stop();
                    self.hit = Some(hit);
                }
                Some(Stop::End) => self.finish(term),
                Some(Stop::Deadline) => return,
                Some(Stop::Split(..)) | None => {}
            }
            // Unpacking a block takes longer than reading the clock.
            if Instant::now() >= deadline {
                return;
            }
        }
    }
}

impl Tab {
    fn reveal_match(&mut self, pos: TextPos) {
        let hist = self.term.history();
        if pos.line > self.term.first_screen_line_id()
            || (pos.line == self.term.first_screen_line_id() && pos.cell >= hist.open_cells())
        {
            self.latest();
            return;
        }
        // Use the same cell anchor as a reflow, even when the match
        // starts on a later wrapped row of the line.
        self.history_anchor = Some(pos);
        self.scroll(0);
    }
}

impl App {
    pub(crate) fn searching(&self) -> bool {
        self.search.is_some()
    }

    #[cfg(all(test, windows))]
    pub(crate) fn search_text(&self) -> String {
        self.search.as_ref().unwrap().query.clone()
    }

    pub(crate) fn search_range(&self) -> Option<(Point, Point)> {
        let (a, b) = self.search.as_ref()?.hit?;
        let tab = self.tab();
        Some((tab.visible_point(a), tab.visible_point(b)))
    }

    pub(super) fn search_hit(&self) -> Option<Hit> {
        self.search.as_ref()?.hit
    }

    pub fn toggle_history_search(&mut self) {
        if self.searching() {
            self.close_search();
            return;
        }
        if self.settings || self.tab().term.alternate_screen() {
            return;
        }
        self.stop_mouse();
        self.menu = None;
        self.selecting = false;
        self.selection = None;
        self.marked.clear();
        self.release_frame();
        if self.tab_mut().filter.take().is_some() {
            self.sync_visibility();
        }
        self.search = Some(Box::new(HistorySearch {
            owner: (self.workspace().id, self.tab().id),
            ..Default::default()
        }));
        self.hover = Target::None;
        self.refresh_pinned();
    }

    pub(super) fn close_search(&mut self) {
        if let Some(search) = self.search.take() {
            self.marked.clear();
            self.hover = Target::None;
            // A tab may have been removed before select_tab updates its index.
            if let Some(tab) = self
                .spaces
                .iter_mut()
                .find(|w| w.id == search.owner.0)
                .and_then(|w| w.tabs.iter_mut().find(|t| t.id == search.owner.1))
            {
                tab.term.history_mut().drop_cache();
            }
        }
    }

    pub(super) fn search_tick(&mut self, changed: bool) -> bool {
        self.search_until(changed, Instant::now() + Duration::from_millis(1))
    }

    fn search_until(&mut self, changed: bool, deadline: Instant) -> bool {
        if self.presentation.hidden || !self.searching() {
            return false;
        }
        if self.tab().term.alternate_screen() {
            self.close_search();
            return true;
        }
        let mut search = self.search.take().unwrap();
        let before = (search.pending(), search.hit);
        let tab = self.tab_mut();
        search.update(&mut tab.term, changed);
        if search.pending() {
            search.step(&mut tab.term, deadline);
            if search.pending() {
                (self.wake)();
            } else if std::mem::take(&mut search.reveal)
                && let Some((pos, _)) = search.hit
            {
                tab.reveal_match(pos);
                self.release_frame();
                self.refresh_pinned();
            }
        }
        let repaint = before != (search.pending(), search.hit);
        self.search = Some(search);
        if repaint {
            self.mark_search();
        }
        repaint
    }

    // The field is drawn in place of the tab headers.
    fn mark_search(&mut self) {
        self.chrome_dirty |= !self.headers.mark(0);
    }

    pub(super) fn search_action(&mut self, action: SearchAction) {
        if action == SearchAction::Close {
            self.close_search();
            return;
        }
        let Some(mut search) = self.search.take() else {
            return;
        };
        match action {
            SearchAction::Kana => {
                search.kana = !search.kana;
                search.forget();
                search.matcher = Matcher::new(&search.query, search.kana);
                search.restart(&mut self.tab_mut().term, true, None);
            }
            SearchAction::Next | SearchAction::Previous => {
                let origin = search.hit.map(|(a, _)| a);
                let previous = action == SearchAction::Previous;
                search.restart(&mut self.tab_mut().term, previous, origin);
            }
            _ => {}
        }
        if search.pending() {
            search.reveal = true;
            (self.wake)();
        }
        self.search = Some(search);
        self.mark_search();
    }

    pub(super) fn search_input(&mut self, text: &str) {
        let Some(mut search) = self.search.take() else {
            return;
        };
        let old = search.query.len();
        if matches!(text, "\x08" | "\x7f") {
            if let Some((index, _)) = search.query.grapheme_indices(true).next_back() {
                search.query.truncate(index);
            }
        } else {
            for ch in text.chars() {
                if ch.is_control() || search.query.len() + ch.len_utf8() > 512 {
                    break;
                }
                search.query.push(ch);
            }
        }
        if old != search.query.len() {
            let matcher = Matcher::new(&search.query, search.kana);
            // Appending a combining mark can change the last folded scalar.
            if old > search.query.len() || !matcher.extends(&search.matcher) {
                search.forget();
            }
            search.matcher = matcher;
            search.restart(&mut self.tab_mut().term, true, None);
            if search.pending() {
                search.reveal = true;
                (self.wake)();
            }
        }
        self.search = Some(search);
        self.mark_search();
    }

    pub(super) fn search_key(&mut self, key: TerminalKey, mods: KeyModifiers) {
        use TerminalKey::*;
        match key {
            Backspace | Delete => self.search_input("\x08"),
            Escape => self.close_search(),
            Enter | Keypad(b'\r') if mods.shift => self.search_action(SearchAction::Previous),
            Enter | Keypad(b'\r') | Cursor('B') => self.search_action(SearchAction::Next),
            Cursor('A') => self.search_action(SearchAction::Previous),
            Keypad(ch) => self.search_input(&(ch as char).to_string()),
            _ => {}
        }
    }
}
