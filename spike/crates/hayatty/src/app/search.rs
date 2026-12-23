//! One active search per window. Only retain the current result and a resumable
//! scan. A queued output wake continues the scan on the terminal's owning thread.
mod matcher;
#[cfg(test)]
mod tests;
mod toolbar;

use super::{App, KeyModifiers, Point, Tab, Target, Terminal, TerminalKey, TextPos};
use matcher::Matcher;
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
    line: u64,
    previous: bool,
    origin: Option<TextPos>,
    wrapped: bool,
}

impl Scan {
    fn new(term: &Terminal, first: u64, previous: bool, origin: Option<TextPos>) -> Self {
        let last = term.end_line_id() - 1;
        let first = first.min(last);
        let origin = origin.filter(|p| (first..=last).contains(&p.line));
        Self {
            first,
            last,
            line: origin.map_or(if previous { last } else { first }, |p| p.line),
            previous,
            origin,
            wrapped: false,
        }
    }

    // Visit the starting line in two parts. After wrapping, include the
    // original hit so a single match remains selected in both directions.
    fn starts(&self) -> std::ops::Range<u32> {
        if let Some(p) = self.origin.filter(|p| p.line == self.line) {
            let split = p.cell.saturating_add(u32::from(!self.previous));
            if self.previous != self.wrapped {
                return 0..split;
            }
            return split..u32::MAX;
        }
        0..u32::MAX
    }

    fn advance(&mut self) -> bool {
        if self.wrapped && self.origin.is_some_and(|p| self.line == p.line) {
            return false;
        }
        if self.previous && self.line > self.first {
            self.line -= 1;
        } else if !self.previous && self.line < self.last {
            self.line += 1;
        } else if !self.wrapped && self.origin.is_some() {
            self.wrapped = true;
            self.line = if self.previous { self.last } else { self.first };
        } else {
            return false;
        }
        true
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
    screen: u64,
    // Each whole history line in missed_from..screen failed to match.
    // The live screen (including a partially scrolled line) is always mutable.
    missed_from: u64,
    dirty: Option<u64>,
}

impl HistorySearch {
    fn pending(&self) -> bool {
        self.scan.is_some()
    }

    fn restart(&mut self, term: &Terminal, previous: bool, origin: Option<TextPos>) {
        self.screen = term.first_screen_line_id();
        self.missed_from = self.screen;
        self.dirty = None;
        self.hit = None;
        self.matcher.reset_line();
        self.scan = (!self.query.is_empty())
            .then(|| Scan::new(term, term.history().first_id(), previous, origin));
    }

    fn update(&mut self, term: &Terminal, received: bool) {
        let screen = term.first_screen_line_id();
        let first = term.history().first_id();
        if !received
            && self.hit.is_none_or(|(pos, _)| pos.line >= first)
            && self.scan.as_ref().is_none_or(|s| s.first >= first)
        {
            return;
        }
        let changed = self.screen.min(screen).max(first);
        self.screen = screen;
        self.missed_from = screen;
        if let Some((start, _)) = self.hit {
            if start.line < first {
                self.restart(term, true, None);
            } else if start.line >= changed {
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
            self.dirty = Some(self.dirty.map_or(changed, |id| id.min(changed)));
            if scan.last < first {
                self.restart(term, true, None);
                return;
            }
            if scan.line >= changed && self.matcher.partial() {
                // Do not let repeated writes to a long live line prevent
                // the rest of the history from being visited.
                self.matcher.reset_line();
                if !scan.advance() {
                    self.scan = self
                        .dirty
                        .take()
                        .map(|id| Scan::new(term, id.max(first), true, None));
                    return;
                }
            }
            scan.first = scan.first.max(first);
            if scan.line < first {
                self.matcher.reset_line();
                scan.line = first;
            }
        } else if !self.query.is_empty() {
            self.scan = Some(Scan::new(term, changed, true, None));
        }
    }

    fn step(&mut self, term: &mut Terminal) {
        let deadline = Instant::now() + Duration::from_millis(1);
        for _ in 0..2048 {
            let Some(scan) = &mut self.scan else { return };
            let id = scan.line;
            let result = term.with_logical_line(id, |text, ascii, clusters| {
                self.matcher.line(
                    text,
                    ascii,
                    clusters,
                    scan.starts(),
                    scan.previous,
                    deadline,
                )
            });
            let Poll::Ready(found) = result.unwrap_or(Poll::Ready(None)) else {
                return;
            };
            self.matcher.reset_line();
            if let Some((start, end)) = found {
                self.hit = Some((
                    TextPos {
                        line: id,
                        cell: start,
                    },
                    TextPos {
                        line: id,
                        cell: end,
                    },
                ));
                self.scan = None;
                self.dirty = None;
                return;
            }
            if scan.previous && scan.origin.is_none() {
                if id == self.screen {
                    // An extended query has just rechecked the live screen.
                    // Advance past the contiguous suffix its prefix ruled out.
                    scan.line = self.missed_from;
                } else if id + 1 == self.missed_from && result.is_some() {
                    self.missed_from = id;
                }
            }
            if !scan.advance() {
                self.scan = self
                    .dirty
                    .take()
                    .map(|line| Scan::new(term, line.max(term.history().first_id()), true, None));
            }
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
        self.tab_mut().filter = None;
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
        search.update(&tab.term, changed);
        if search.pending() {
            search.step(&mut tab.term);
            if search.pending() {
                (self.wake)();
            } else if let Some((pos, _)) = search.hit {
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
                search.matcher = Matcher::new(&search.query, search.kana);
                search.restart(&self.tab().term, true, None);
            }
            SearchAction::Next | SearchAction::Previous => {
                let origin = search.hit.map(|(a, _)| a);
                search.restart(&self.tab().term, action == SearchAction::Previous, origin);
            }
            _ => {}
        }
        if search.pending() {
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
            let term = &self.tab().term;
            let matcher = Matcher::new(&search.query, search.kana);
            // Appending a combining mark can change the last folded scalar.
            let reuse = old < search.query.len()
                && matcher.extends(&search.matcher)
                && search.screen == term.first_screen_line_id();
            let missed_from = search.missed_from;
            search.matcher = matcher;
            search.restart(term, true, None);
            if reuse {
                search.missed_from = missed_from.max(term.history().first_id());
            }
            if search.pending() {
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
