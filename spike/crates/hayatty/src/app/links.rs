//! Resolve the displayed cell, not the rounded selection boundary. Never scan
//! output as it arrives, and never pass terminal text to a command interpreter.
use super::{App, PAD, Point, Tab, Target};
use hayatty_vt::{OSC_MAX_BYTES, Style, style::attr};
use std::rc::Rc;

mod target;
pub(crate) use target::Destination;

#[derive(PartialEq)]
pub(crate) struct Link {
    pub(crate) start: Point,
    pub(crate) end: Point,
    pub(crate) destination: Destination,
    workspace: usize,
    tab: usize,
}

// Only the open context menu owns this snapshot. A terminal reset can reuse
// a numeric ID, so check both the ID and the original URI before copying.
pub(super) struct MenuLink {
    workspace: usize,
    tab: usize,
    alternate: bool,
    cell: Point,
    id: u16,
    url: String,
}

impl MenuLink {
    pub(super) fn same_screen(&self, app: &App) -> bool {
        self.workspace == app.workspace().id
            && self.tab == app.tab().id
            && self.alternate == app.tab().term.alternate_screen()
            && !app.presentation.held()
    }

    pub(super) fn into_url(self, app: &App) -> Option<String> {
        if !self.same_screen(app) || !app.terminal_input_active() {
            return None;
        }
        let (id, uri) = app.hyperlink_at(self.cell)?;
        (id == self.id && uri == self.url).then_some(self.url)
    }
}

#[derive(Default)]
pub(super) struct Links {
    hover: Option<Rc<Link>>,
    last_cell: Option<Point>,
    pressed: Option<Box<Link>>,
}

impl App {
    pub(crate) fn hovered_link(&self) -> Option<&Link> {
        self.shared_link().map(|link| &**link)
    }

    pub(super) fn shared_link(&self) -> Option<&Rc<Link>> {
        self.links
            .hover
            .as_ref()
            .filter(|_| self.hover == Target::Screen && self.terminal_input_active())
    }

    pub(super) fn refresh_link(&mut self) {
        self.links.last_cell = None;
        if let Some(link) = self.links.hover.as_ref() {
            let (row, col) = link.start;
            let x = self.pane_area().left + PAD + col as i32 * self.font.cell_width();
            let y = self.pane_area().top + row as i32 * self.font.line_height();
            if self.hover != Target::Screen || self.link_at(x, y).as_ref() != Some(link) {
                self.links.hover = None;
            }
        }
    }

    pub(crate) fn cancel_link_press(&mut self) {
        self.links.pressed = None;
    }

    pub(crate) fn update_hover(&mut self, target: Target, x: i32, y: i32) -> bool {
        let cell = (target == Target::Screen)
            .then(|| self.pointer_cell(x, y))
            .flatten();
        if cell.is_some() && target == self.hover && self.links.last_cell == cell {
            return false;
        }
        self.links.last_cell = cell;
        let link = if cell.is_some() {
            self.link_at(x, y)
        } else {
            None
        };
        let changed = self.hover != target || self.links.hover.as_deref() != link.as_ref();
        if changed {
            self.hover = target;
            self.links.hover = link.map(Rc::new);
        }
        changed
    }

    pub(crate) fn press_link(&mut self, x: i32, y: i32, modifier: bool) -> bool {
        self.links.pressed = None;
        if modifier
            && self.hit(x, y) == Target::Screen
            && let Some(link) = self.link_at(x, y)
        {
            self.links.pressed = Some(Box::new(link));
            return true;
        }
        false
    }

    pub(crate) fn release_link(&mut self, x: i32, y: i32, modifier: bool) -> Option<Destination> {
        let pressed = self.links.pressed.take()?;
        if modifier && self.hit(x, y) == Target::Screen && self.link_at(x, y)? == *pressed {
            Some(pressed.destination)
        } else {
            None
        }
    }

    pub(super) fn pointer_cell(&self, x: i32, y: i32) -> Option<Point> {
        if !self.terminal_input_active() || self.presentation.held() || !self.marked.is_empty() {
            return None;
        }
        let left = self.pane_area().left + PAD;
        if x < left || y < self.pane_area().top {
            return None;
        }
        let row = ((y - self.pane_area().top) / self.font.line_height()) as usize;
        let col = ((x - left) / self.font.cell_width()) as usize;
        (row < self.tab().term.rows() && col < self.tab().term.cols()).then_some((row, col))
    }

    // The context menu only needs the clicked cell, not the underline range.
    fn hyperlink_at(&self, (row, col): Point) -> Option<(u16, &str)> {
        let tab = self.tab();
        let term = &tab.term;
        if row >= term.rows() || col >= term.cols() {
            return None;
        }
        let id = link_span(tab, (row, col))?.id;
        if id == 0 {
            return None;
        }
        Some((id, term.hyperlink(id)?))
    }

    pub(super) fn menu_link(&self, x: i32, y: i32) -> Option<MenuLink> {
        let cell = self.pointer_cell(x, y)?;
        let (id, uri) = self.hyperlink_at(cell)?;
        let Destination::Web(url) = Destination::parse(uri)? else {
            return None;
        };
        Some(MenuLink {
            workspace: self.workspace().id,
            tab: self.tab().id,
            alternate: self.tab().term.alternate_screen(),
            cell,
            id,
            url,
        })
    }

    pub(super) fn link_at(&self, x: i32, y: i32) -> Option<Link> {
        let (row, col) = self.pointer_cell(x, y)?;
        let tab = self.tab();
        let cols = tab.term.cols();
        let rows = tab.term.rows();
        let span = link_span(tab, (row, col))?;
        let id = span.id;
        let wraps = |r: usize| match tab.history.rows.get(r) {
            // History wrapping only accounts for rows already in scrollback.
            Some(line) => {
                line.wraps
                    || (r + 1 == tab.history.rows.len()
                        && Some(line.line) == tab.term.history().open_line_id())
            }
            None => tab.term.row_meta(r - tab.history.rows.len()).is_wrapped(),
        };
        // Bound each side by whole rows, even for an unbroken line.
        let limit = OSC_MAX_BYTES.div_ceil(cols);
        let mut above = (0..row).rev().take(limit).take_while(|&r| wraps(r));
        let mut below = (row + 1..rows).take(limit).take_while(|&r| wraps(r - 1));
        let (start, end, destination) = if id != 0 {
            let destination = Destination::parse(tab.term.hyperlink(id)?)?;
            let (first, last) = link_row_range(tab, row, span);
            let mut start = (row, first);
            let mut end = (row, last);
            let adjacent = |r, c| link_span(tab, (r, c)).filter(|s| s.id == id);
            while start.1 == 0
                && let Some(r) = above.next()
                && let Some(prev) = adjacent(r, cols - 1)
            {
                start = (r, link_row_range(tab, r, prev).0);
            }
            while end.1 == cols - 1
                && let Some(r) = below.next()
                && let Some(next) = adjacent(r, 0)
            {
                end = (r, link_row_range(tab, r, next).1);
            }
            (start, end, destination)
        } else {
            let first = above.last().unwrap_or(row);
            let last = below.last().unwrap_or(row);
            self.bare_link_at((row, col), first, last)?
        };
        Some(Link {
            start,
            end,
            destination,
            workspace: self.workspace().id,
            tab: tab.id,
        })
    }

    fn bare_link_at(
        &self,
        (row, col): Point,
        first: usize,
        last: usize,
    ) -> Option<(Point, Point, Destination)> {
        let tab = self.tab();
        let history = &tab.history;
        let cols = tab.term.cols();
        let len = (last - first + 1) * cols;
        let mut stack_chars = [' '; 256];
        let mut wide_chars;
        let chars = if len <= stack_chars.len() {
            &mut stack_chars[..len]
        } else {
            #[cfg(test)]
            tests::LINE_BUFFER_CELLS.set(tests::LINE_BUFFER_CELLS.get() + len);
            wide_chars = vec![' '; len];
            &mut wide_chars[..]
        };
        // Keep one boundary character per column. Only clusters need extra text.
        let mut tails = Vec::new();
        for r in first..=last {
            let offset = (r - first) * cols;
            let chars = &mut chars[offset..offset + cols];
            if r < history.rows.len() {
                let mut i = 0;
                for span in history.row_spans(r) {
                    let end = (i + usize::from(span.cells)).min(cols);
                    if visible_link(span.style) != Some(0) {
                        chars[i..end].fill('\x01');
                    }
                    i = end;
                }
                i = 0;
                for (text, width) in history.row_cells(r) {
                    if i >= cols {
                        break;
                    }
                    let width = usize::from(width);
                    if width > 0 && chars[i] != '\x01' {
                        chars[i] = cell_head(text, offset + i, &mut tails);
                        if width == 2 && i + 1 < cols {
                            chars[i + 1] = '\0';
                        }
                    }
                    i += width;
                }
            } else {
                let live = r - history.rows.len();
                for (i, &cell) in tab
                    .term
                    .row_cells(live)
                    .iter()
                    .take(usize::from(tab.term.row_meta(live).hw))
                    .enumerate()
                {
                    let style = tab.term.style_of(cell);
                    if visible_link(style) != Some(0) {
                        chars[i] = '\x01';
                        continue;
                    }
                    if cell.kind() == hayatty_vt::WidthKind::WideRight {
                        chars[i] = '\0';
                    } else if cell.is_cluster() {
                        let text = tab.term.row_extra(live)?.cluster(cell.codepoint());
                        chars[i] = cell_head(text, offset + i, &mut tails);
                    } else if cell.codepoint() != 0 {
                        chars[i] = char::from_u32(cell.codepoint()).unwrap_or(' ');
                    }
                }
            }
        }
        let at = (row - first) * cols + col;
        let (start, end, destination) = bare_target(chars, at, &tab.dir, &tails)?;
        let point = |i| (first + i / cols, i % cols);
        Some((point(start), point(end - 1), destination))
    }
}

// A live cell or the entire history span that contains the pointer. Keep the
// index so extending a history hit never has to search for that span again.
struct LinkSpan {
    id: u16,
    first: usize,
    last: usize,
    index: usize,
}

fn visible_link(style: Style) -> Option<u16> {
    #[cfg(test)]
    tests::STYLE_READS.set(tests::STYLE_READS.get() + 1);
    (style.attrs & attr::HIDDEN == 0).then_some(style.link)
}

fn link_span(tab: &Tab, (row, col): Point) -> Option<LinkSpan> {
    if let Some(live) = row.checked_sub(tab.history.rows.len()) {
        if col >= usize::from(tab.term.row_meta(live).hw) {
            return None;
        }
        let style = tab.term.style_of(tab.term.row_cells(live)[col]);
        return Some(LinkSpan {
            id: visible_link(style)?,
            first: col,
            last: col,
            index: 0,
        });
    }
    let cells = usize::from(tab.history.rows[row].cells);
    if col >= cells {
        return None;
    }
    let spans = tab.history.row_spans(row);
    // Entering a previous wrapped row always lands on its last cell.
    let mut first = 0;
    let mut index = 0;
    if col + 1 == cells {
        first = cells - usize::from(spans.last()?.cells);
        index = spans.len() - 1;
    } else {
        while col >= first + usize::from(spans.get(index)?.cells) {
            first += usize::from(spans[index].cells);
            index += 1;
        }
    }
    let span = spans[index];
    Some(LinkSpan {
        id: visible_link(span.style)?,
        first,
        last: first + usize::from(span.cells) - 1,
        index,
    })
}

fn link_row_range(tab: &Tab, row: usize, span: LinkSpan) -> (usize, usize) {
    let mut first = span.first;
    let mut last = span.last;
    if let Some(live) = row.checked_sub(tab.history.rows.len()) {
        let cells = &tab.term.row_cells(live)[..usize::from(tab.term.row_meta(live).hw)];
        let matches = |i: usize| visible_link(tab.term.style_of(cells[i])) == Some(span.id);
        while first > 0 && matches(first - 1) {
            first -= 1;
        }
        while last + 1 < cells.len() && matches(last + 1) {
            last += 1;
        }
    } else {
        let spans = tab.history.row_spans(row);
        for prev in spans[..span.index].iter().rev() {
            if visible_link(prev.style) != Some(span.id) {
                break;
            }
            first -= usize::from(prev.cells);
        }
        for next in &spans[span.index + 1..] {
            if visible_link(next.style) != Some(span.id) {
                break;
            }
            last += usize::from(next.cells);
        }
    }
    (first, last)
}

fn cell_head<'a>(text: &'a str, column: usize, tails: &mut Vec<(usize, &'a str)>) -> char {
    let mut chars = text.chars();
    let head = chars.next().unwrap_or(' ');
    if !chars.as_str().is_empty() {
        tails.push((column, chars.as_str()));
    }
    head
}

// One character per terminal column; skip the right half of wide characters.
// Explicit OSC 8 targets always take precedence over this fallback.
fn bare_target(
    line: &[char],
    at: usize,
    cwd: &std::path::Path,
    tails: &[(usize, &str)],
) -> Option<(usize, usize, Destination)> {
    let token_text = |start: usize, end: usize| {
        let mut text = String::with_capacity(end - start);
        let mut extra = tails.partition_point(|&(i, _)| i < start);
        for (i, &ch) in line[start..end].iter().enumerate() {
            if ch != '\0' {
                text.push(ch);
                if let Some(&(column, tail)) = tails.get(extra)
                    && column == start + i
                {
                    text.push_str(tail);
                    extra += 1;
                }
                if text.len() > OSC_MAX_BYTES {
                    return None;
                }
            }
        }
        Some(text)
    };
    let punctuation = |c| matches!(c, '：' | '『' | '』' | '【' | '】' | '，' | '；');
    let boundary = |c: char| {
        c.is_whitespace()
            || punctuation(c)
            || matches!(
                c,
                '\x01' | '"' | '\'' | '<' | '>' | '\x60' | '。' | '、' | '「' | '」' | '（' | '）'
            )
    };
    // Quoted file paths may include spaces. Keep the quotes outside the hit area.
    if let Some((left, right)) = quoted_range(line, at) {
        let token = &line[left..right];
        if token.iter().any(|&c| c == ' ' || punctuation(c)) && !token.contains(&'\x01') {
            let path = token_text(left, right)?;
            if !path.contains("://")
                && let Some(file) = Destination::path(&path, cwd)
            {
                return Some((left, right, file));
            }
        }
    }
    if boundary(line[at]) {
        return None;
    }
    let mut start = line[..at]
        .iter()
        .rposition(|&c| boundary(c))
        .map_or(0, |i| i + 1);
    let mut end = line[at..]
        .iter()
        .position(|&c| boundary(c))
        .map_or(line.len(), |i| at + i);
    // A wide separator leaves its second column immediately before the token.
    while start < end && matches!(line[start], '\0' | '(' | '[' | '{') {
        start += 1;
    }
    let scheme = line[start..end]
        .windows(3)
        .position(|w| w == [':', '/', '/']);
    if let Some(separator) = scheme {
        // Japanese prose immediately following a URL isn't part of the address.
        let scheme = separator + start;
        start = line[start..scheme]
            .iter()
            .rposition(|c| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '.' | '-'))
            .map_or(start, |n| start + n + 1);
        if !line[start..scheme]
            .iter()
            .map(char::to_ascii_lowercase)
            .eq("file".chars())
        {
            end = line[start..end]
                .iter()
                .position(|c| !c.is_ascii())
                .map_or(end, |n| start + n);
        }
    } else if !line[start..end]
        .iter()
        .any(|c| matches!(c, '/' | '\\' | '@'))
    {
        return None;
    }
    let mut balance = [0i32; 3];
    for c in &line[start..end] {
        match c {
            '(' => balance[0] += 1,
            ')' => balance[0] -= 1,
            '[' => balance[1] += 1,
            ']' => balance[1] -= 1,
            '{' => balance[2] += 1,
            '}' => balance[2] -= 1,
            _ => {}
        }
    }
    while end > start {
        match line[end - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' => {}
            ')' if balance[0] < 0 => balance[0] += 1,
            ']' if balance[1] < 0 => balance[1] += 1,
            '}' if balance[2] < 0 => balance[2] += 1,
            _ => break,
        }
        end -= 1;
    }
    let uri =
        scheme.is_some() || line[start..end].starts_with(&['m', 'a', 'i', 'l', 't', 'o', ':']);
    if !uri {
        end = start + target::path_end(&line[start..end]);
    }
    if !(start..end).contains(&at) {
        return None;
    }
    let text = token_text(start, end)?;
    let destination = if uri {
        Destination::parse(&text)?
    } else {
        Destination::path(&text, cwd)?
    };
    Some((start, end, destination))
}

// Match pairs from the start so a closing quote cannot open a second path.
fn quoted_range(line: &[char], at: usize) -> Option<(usize, usize)> {
    let mut open = None;
    for (i, &ch) in line.iter().enumerate() {
        if i >= at && open.is_none() {
            break;
        }
        if !matches!(ch, '"' | '\'' | '\x60') {
            continue;
        }
        if let Some((start, quote)) = open {
            if ch == quote {
                if i >= at {
                    return ((start..i).contains(&at)
                        && !line[start].is_whitespace()
                        && !line[i - 1].is_whitespace())
                    .then_some((start, i));
                }
                open = None;
            }
        } else if i == 0 || !line[i - 1].is_alphanumeric() {
            open = Some((i + 1, ch));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;
    use hayatty_vt::Terminal;

    thread_local! {
        pub(super) static LINE_BUFFER_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static STYLE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn point(a: &App, row: i32, col: i32) -> (i32, i32) {
        (
            a.left() + PAD + (col + 1) * a.font.cell_width() - 1,
            crate::app::TOP + row * a.font.line_height() + 1,
        )
    }

    #[test]
    fn short_hyperlink_in_long_line_skips_line_buffers() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(120, 40, Default::default());
        let text = format!(
            "{}\x1b]8;;https://example.invalid/a\x1b\\LINK\x1b]8;;\x1b\\{}",
            "a".repeat(150),
            "b".repeat(146)
        );
        a.tab_mut().term.feed(text.as_bytes());
        let (x, y) = point(&a, 1, 29);
        LINE_BUFFER_CELLS.set(0);
        assert!(a.link_at(x, y).is_none());
        assert_eq!(LINE_BUFFER_CELLS.replace(0), 360);
        for col in 30..34 {
            let (x, y) = point(&a, 1, col);
            STYLE_READS.set(0);
            assert_eq!(a.update_hover(Target::Screen, x, y), col == 30);
            assert_eq!(STYLE_READS.get(), 6); // The label and its two neighbors.
            let link = a.hovered_link().unwrap();
            assert_eq!((link.start, link.end), ((1, 30), (1, 33)));
            assert_eq!(link.destination.preview(), "https://example.invalid/a");
        }
        assert_eq!(LINE_BUFFER_CELLS.get(), 0);

        a.tab_mut().term.feed(&b"\r\n".repeat(40));
        a.scroll(false, 3);
        assert_eq!(a.tab().history.rows.len(), 3);
        let (x, y) = point(&a, 1, 32);
        STYLE_READS.set(0);
        let link = a.link_at(x, y).unwrap();
        assert_eq!((link.start, link.end), ((1, 30), (1, 33)));
        assert_eq!(STYLE_READS.get(), 3); // One style per span, not per cell.
        assert_eq!(LINE_BUFFER_CELLS.get(), 0);
    }

    #[test]
    fn hyperlink_uses_target_not_label_and_requires_matching_release() {
        let mut a = app();
        a.tab_mut().term.feed(
            "前\x1b]8;id=7;https://example.com/94\x07Iss\x1b[0mue #94\x1b]8;;\x07 end".as_bytes(),
        );
        let (x, y) = point(&a, 0, 10);
        assert!(a.update_hover(a.hit(x, y), x, y));
        let link = a.hovered_link().unwrap();
        assert_eq!((link.start, link.end), ((0, 2), (0, 10)));
        assert_eq!(link.destination.preview(), "https://example.com/94");
        assert!(!a.update_hover(a.hit(x, y), x - 1, y));
        assert!(!a.press_link(x, y, false));
        assert!(a.press_link(x, y, true));
        assert!(a.release_link(x, y, false).is_none());
        assert!(a.press_link(x, y, true));
        assert!(a.release_link(x + a.font.cell_width(), y, true).is_none());
        assert!(a.press_link(x, y, true));
        assert_eq!(
            a.release_link(x, y, true).unwrap().preview(),
            "https://example.com/94"
        );
        assert!(a.press_link(x, y, true));
        a.cancel_link_press();
        assert!(a.release_link(x, y, true).is_none());
        assert!(a.press_link(x, y, true));
        a.tab_mut().term.feed(b"\r\x1b[2K");
        a.refresh_link();
        assert!(a.hovered_link().is_none());
        assert!(a.release_link(x, y, true).is_none());
    }

    #[test]
    fn hyperlink_range_stops_at_hidden_cells_other_ids_and_hard_breaks() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(12, 3, Default::default());
        a.tab_mut().term.feed(
            concat!(
                "012345\x1b]8;;https://example.invalid/a\x07ab\x1b[8mx\x1b[28mc",
                "\x1b[31m日\x1b[1mAB\x1b[0mCD",
                "\x1b]8;;https://example.invalid/b\x07EFGHIJKL\r\nMN\x1b]8;;\x07"
            )
            .as_bytes(),
        );
        for history in 0..=2 {
            if history > 0 {
                a.scroll(false, -1);
                a.tab_mut().term.feed(b"\r\nz");
                a.scroll(false, history as i32);
            }
            assert_eq!(a.tab().history.rows.len(), history);
            let ranges: &[_] = &[(6, 7), (9, 15), (16, 23), (24, 25)];
            for &(from, to) in ranges {
                let pos = |i: usize| (i / 12, i % 12);
                for i in from..=to {
                    let (row, col) = pos(i);
                    let (x, y) = point(&a, row as i32, col as i32);
                    let link = a.link_at(x, y).unwrap();
                    assert_eq!(
                        (link.start, link.end),
                        (pos(from), pos(to)),
                        "{history} rows in history, cell {i}"
                    );
                }
            }
            let (x, y) = point(&a, 0, 8);
            assert!(a.link_at(x, y).is_none());
        }
    }

    #[test]
    fn hyperlink_range_keeps_the_wrapped_row_limit() {
        let mut a = app();
        let cols = 120;
        let limit = OSC_MAX_BYTES.div_ceil(cols);
        let row = limit + 1;
        a.tab_mut().term = Terminal::new(cols, 2 * row + 1, Default::default());
        a.tab_mut()
            .term
            .feed(b"\x1b]8;;https://example.invalid/a\x07");
        a.tab_mut().term.feed(&vec![b'x'; cols * (2 * row + 1)]);
        let (x, y) = point(&a, row as i32, 1);
        let link = a.link_at(x, y).unwrap();
        assert_eq!(link.start, (row - limit, 0));
        assert_eq!(link.end, (row + limit, cols - 1));
    }

    #[test]
    fn invalid_hyperlinks_never_fall_back_to_the_label() {
        let mut a = app();
        a.tab_mut().term.feed(concat!(
            "\x1b]8;;data:text/plain,test\x07https://example.invalid/bad\r\n",
            "\x1b]8;;https://example.invalid/a\x07\x1b[8mhttps://example.invalid/hidden\x1b[28m\r\n",
            "https://example.invalid/expired\x1b]8;;\x07"
        ).as_bytes());
        for row in 0..2 {
            let (x, y) = point(&a, row, 2);
            assert!(a.link_at(x, y).is_none());
        }
        let (x, y) = point(&a, 2, 2);
        assert!(a.press_link(x, y, true));
        for i in 0..4096 {
            a.tab_mut()
                .term
                .feed(format!("\x1b]8;;https://example.invalid/{i}\x07").as_bytes());
        }
        assert!(a.release_link(x, y, true).is_none());
        assert!(a.link_at(x, y).is_none());
    }

    #[test]
    fn hyperlink_survives_wrap_scrollback_and_wide_text() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(12, 3, Default::default());
        a.tab_mut()
            .term
            .feed("0123456789\x1b]8;;https://example.com/a\x1b\\日本語\x1b]8;;\x1b\\".as_bytes());
        for i in 0..2 {
            if i == 1 {
                a.tab_mut().term.feed(b"\r\nx\r\ny\r\nz");
                a.scroll(false, 2);
                assert_eq!(a.tab().history.rows.len(), 2);
            }
            for pos in [(0, 10), (0, 11), (1, 0), (1, 3)] {
                let (x, y) = point(&a, pos.0, pos.1);
                let link = a.link_at(x, y).unwrap();
                assert_eq!((link.start, link.end), ((0, 10), (1, 3)));
                assert_eq!(link.destination.preview(), "https://example.com/a");
            }
        }
    }

    #[test]
    fn bare_url_keeps_balanced_parentheses_and_stops_at_japanese_text() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(16, 4, Default::default());
        a.tab_mut()
            .term
            .feed("参照(https://example.com/a(b)).日本語".as_bytes());
        let (x, y) = point(&a, 1, 3);
        assert_eq!(
            a.link_at(x, y).unwrap().destination.preview(),
            "https://example.com/a(b)"
        );
        let (x, y) = point(&a, 1, 13);
        assert!(a.link_at(x, y).is_none());
        let (x, y) = point(&a, 0, 0);
        assert!(a.link_at(x, y).is_none());
    }

    #[test]
    fn hyperlink_does_not_escape_the_tab_or_overlay() {
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"\x1b[?1000;1006h\x1b]8;;https://example.com\x07Example\x1b]8;;\x07");
        let (x, y) = point(&a, 0, 1);
        assert!(a.press_link(x, y, true));
        a.settings = true;
        assert!(a.release_link(x, y, true).is_none());
        assert!(!a.press_link(x, y, true));
        a.settings = false;
        assert!(a.press_link(x, y, true));
        a.select_tab(0);
        a.tab_mut()
            .term
            .feed(b"\x1b]8;;https://example.com\x07Example\x1b]8;;\x07");
        assert!(a.release_link(x, y, true).is_none());
    }

    #[test]
    fn file_links_decode_once_and_paths_use_the_tab_directory() {
        let cwd = std::env::temp_dir();
        let mut a = app();
        a.tab_mut().dir = cwd.clone();
        a.tab_mut().term.feed("src/日.rs:42:7".as_bytes());
        let (x, y) = point(&a, 0, 5);
        assert_eq!(
            std::path::Path::new(a.link_at(x, y).unwrap().destination.preview()),
            cwd.join("src/日.rs")
        );
        #[cfg(target_os = "macos")]
        let (uri, path) = (
            "file://localhost/tmp/%E7%8C%AB%20%2520.md",
            "/tmp/猫 %20.md",
        );
        #[cfg(windows)]
        let (uri, path) = ("file:///C:/Work/%E7%8C%AB%20%2520.md", r"C:\Work\猫 %20.md");
        assert_eq!(Destination::parse(uri).unwrap().preview(), path);
        for bad in [
            "javascript:alert(1)",
            "data:text/plain,test",
            "https:///no-host",
            "file://other/tmp/x",
            "file:////host/path",
            "file:///tmp/%0A",
            "file:///tmp/%00",
            "file:///tmp/%GG",
            "file:///tmp/foo?x",
            "https://example.com/\u{202e}",
        ] {
            assert!(Destination::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn quoted_paths_keep_spaces_and_leave_quotes_outside_the_hit_area() {
        let cwd = std::env::temp_dir();
        let chars: Vec<_> = "see \"./a b.md\" now".chars().collect();
        for at in 5..13 {
            let (start, end, link) = bare_target(&chars, at, &cwd, &[]).unwrap();
            assert_eq!((start, end), (5, 13));
            assert_eq!(std::path::Path::new(link.preview()), cwd.join("a b.md"));
        }
        assert!(bare_target(&chars, 4, &cwd, &[]).is_none());
        assert!(bare_target(&chars, 13, &cwd, &[]).is_none());
    }

    #[test]
    fn bare_links_cross_the_last_history_row_but_stop_at_a_newline() {
        for text in [
            "https://example.com/docs/guide/install?lang=ja",
            "./documentation/terminal/reference/shortcuts.md",
        ] {
            for history in 0..=3 {
                let mut a = app();
                let tab = a.tab_mut();
                tab.dir = std::env::temp_dir();
                tab.term = Terminal::new(20, 4, Default::default());
                tab.term.feed(text.as_bytes());
                tab.term.feed(b"\r\nnext");
                tab.term.feed(&b"\r\nmore".repeat(history));
                a.scroll(false, history as i32);
                assert_eq!(a.tab().history.rows.len(), history);
                for row in 0..3 {
                    let (x, y) = point(&a, row, 1);
                    let link = a.link_at(x, y).unwrap();
                    assert_eq!(link.start, (0, 0));
                    assert_eq!(link.end, (2, (text.len() - 1) % 20));
                    if text.starts_with("https:") {
                        assert_eq!(link.destination.preview(), text);
                    } else {
                        assert_eq!(
                            std::path::Path::new(link.destination.preview()),
                            a.tab().dir.join(text)
                        );
                    }
                }
                let (x, y) = point(&a, 3, 0);
                assert!(a.link_at(x, y).is_none());
            }
        }
    }

    #[test]
    fn contractions_and_separate_code_spans_do_not_quote_prose() {
        for (line, name) in [
            (
                "I've updated ./src/app.rs because it did not work",
                "./src/app.rs",
            ),
            (
                "I've updated ./src/app.rs because it didn't work",
                "./src/app.rs",
            ),
            (
                "\x60foo\x60 を docs/usage.ja.md に追記し、\x60bar\x60 を直した",
                "docs/usage.ja.md",
            ),
            ("I've opened './my file.txt' today", "./my file.txt"),
            ("see \x60docs/a b.md\x60 now", "docs/a b.md"),
            #[cfg(windows)]
            (
                r"see 'C:\Program Files\a.txt' now",
                r"C:\Program Files\a.txt",
            ),
        ] {
            let mut a = app();
            a.tab_mut().dir = std::env::temp_dir();
            a.tab_mut().term.feed(line.as_bytes());
            let col = if line.starts_with('\x60') {
                9
            } else {
                line.find(name).unwrap() as i32
            };
            let (x, y) = point(&a, 0, col);
            let link = a.link_at(x, y).unwrap();
            assert_eq!(
                std::path::Path::new(link.destination.preview()),
                a.tab().dir.join(name)
            );
            if let Some(i) = line.find("because") {
                let (x, y) = point(&a, 0, i as i32);
                assert!(a.link_at(x, y).is_none());
                a.click_count(x, y, 2);
                assert_eq!(a.copy(), "because");
            }
        }
    }

    #[test]
    fn double_click_skips_both_halves_of_a_wide_separator() {
        for (prefix, cols, name) in [
            ("「", 2, "src/app.rs"),
            ("（", 2, "src/app.rs"),
            ("変更した。", 10, "./README.md"),
            ("、", 2, "./日本語.md"),
            ("　", 2, "日本語/file.md"),
            ("(", 1, "src/app.rs"),
            ("「", 2, "https://example.com/a"),
        ] {
            let mut a = app();
            a.tab_mut().dir = std::env::temp_dir();
            a.tab_mut()
                .term
                .feed(format!("{prefix}{name}」").as_bytes());
            let (x, y) = point(&a, 0, cols + 1);
            assert_eq!(a.link_at(x, y).unwrap().start, (0, cols as usize));
            a.click_count(x, y, 2);
            assert_eq!(a.copy(), name);
            let (x, y) = point(&a, 0, cols - 1);
            assert!(a.link_at(x, y).is_none());
        }
    }

    #[test]
    fn paths_preserve_every_codepoint_of_live_and_scrolled_clusters() {
        for name in [
            "./カ\u{3099}イト\u{3099}.md",
            "./cafe\u{301}.md",
            "./👍🏽.txt",
            "./ガイド.md",
        ] {
            let mut a = app();
            a.tab_mut().dir = std::env::temp_dir();
            a.tab_mut().term = Terminal::new(48, 2, Default::default());
            a.tab_mut()
                .term
                .feed(format!("{name}\r\nhttps://example.com/aカ\u{3099}").as_bytes());
            for history in [false, true] {
                if history {
                    a.tab_mut().term.feed(b"\r\nx\r\ny");
                    a.scroll(false, 2);
                }
                let (x, y) = point(&a, 0, 2);
                let link = a.link_at(x, y).unwrap();
                assert_eq!(
                    std::path::Path::new(link.destination.preview()),
                    a.tab().dir.join(name)
                );
                let (x, y) = point(&a, 1, 0);
                let url = a.link_at(x, y).unwrap();
                assert_eq!(url.destination.preview(), "https://example.com/a");
                assert_eq!(url.end, (1, 20));
            }
        }
    }

    #[test]
    fn diagnostics_and_japanese_punctuation_select_only_the_path() {
        for (line, col, path) in [
            ("src/app.rs:3:use std::fs;", 2, "src/app.rs"),
            ("src/app.rs:120:5", 2, "src/app.rs"),
            ("src/app.rs(12,5): error C2065", 2, "src/app.rs"),
            ("対象：src/app.rs", 7, "src/app.rs"),
            ("『src/app.rs』", 3, "src/app.rs"),
            ("【src/app.rs】", 3, "src/app.rs"),
            ("src/app.rs，src/main.rs", 2, "src/app.rs"),
            ("src/app.rs，src/main.rs", 13, "src/main.rs"),
            ("src/app.rs；src/main.rs", 13, "src/main.rs"),
            ("\"./src/名：前.rs\"", 3, "./src/名：前.rs"),
            #[cfg(windows)]
            (r".\src", 2, r".\src"),
            #[cfg(windows)]
            (r"..\src", 3, r"..\src"),
            #[cfg(windows)]
            (r"C:\src\app.rs:4:code", 4, r"C:\src\app.rs"),
        ] {
            let mut a = app();
            a.tab_mut().dir = std::env::temp_dir();
            a.tab_mut().term.feed(line.as_bytes());
            let (x, y) = point(&a, 0, col);
            let link = a.link_at(x, y).unwrap_or_else(|| panic!("{line}"));
            assert_eq!(
                std::path::Path::new(link.destination.preview()),
                a.tab().dir.join(path)
            );
            a.click_count(x, y, 2);
            assert_eq!(a.copy(), path);
        }
        let mut a = app();
        a.tab_mut()
            .term
            .feed(b"https://example.com:8080/a 12:34:56");
        let (x, y) = point(&a, 0, 10);
        assert_eq!(
            a.link_at(x, y).unwrap().destination.preview(),
            "https://example.com:8080/a"
        );
        let (x, y) = point(&a, 0, 29);
        assert!(a.link_at(x, y).is_none());
    }

    #[test]
    fn file_open_checks_the_resolved_object() {
        let root = std::env::temp_dir().join(format!("hayatty-link-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let check = |name| Destination::path(name, &root).unwrap().checked();
        assert!(check("./absent.txt").is_none());
        std::fs::write(root.join("sample.md"), "ok").unwrap();
        assert!(check("./sample.md").is_some());
        std::fs::write(root.join("unsafe.cmd"), "").unwrap();
        assert!(check("./unsafe.cmd").is_none());
        #[cfg(target_os = "macos")]
        {
            std::os::unix::fs::symlink(root.join("unsafe.cmd"), root.join("alias.txt")).unwrap();
            assert!(check("./alias.txt").is_none());
            std::fs::remove_file(root.join("alias.txt")).unwrap();
        }
        for name in ["sample.md", "unsafe.cmd"] {
            std::fs::remove_file(root.join(name)).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
}
