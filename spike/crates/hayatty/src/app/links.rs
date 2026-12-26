//! Resolve the displayed cell, not the rounded selection boundary. Never scan
//! output as it arrives, and never pass terminal text to a command interpreter.
use super::{App, PAD, Point, Target};
use hayatty_vt::{OSC_MAX_BYTES, style::attr};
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

    // Inspect only the clicked cell. A named link needs neither a scan for
    // bare paths nor the surrounding text used for hover and selection.
    fn hyperlink_at(&self, (row, col): Point) -> Option<(u16, &str)> {
        let tab = self.tab();
        let term = &tab.term;
        if row >= term.rows() || col >= term.cols() {
            return None;
        }
        let style = if let Some(live) = row.checked_sub(tab.history.rows.len()) {
            if col >= usize::from(term.row_meta(live).hw) {
                return None;
            }
            term.style_of(term.row_cells(live)[col])
        } else {
            let mut end = 0;
            tab.history
                .row_spans(row)
                .iter()
                .find(|span| {
                    end += usize::from(span.cells);
                    col < end
                })?
                .style
        };
        if style.link == 0 || style.attrs & attr::HIDDEN != 0 {
            return None;
        }
        Some((style.link, term.hyperlink(style.link)?))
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
        let history = &tab.history;
        let wraps = |r: usize| match history.rows.get(r) {
            Some(line) => line.wraps,
            None => tab.term.row_meta(r - history.rows.len()).is_wrapped(),
        };
        // Only inspect the visible part of a logical line. Bound work even when
        // the application writes a single unbroken line across the whole screen.
        let mut first = row;
        let mut last = row;
        while first > 0 && wraps(first - 1) && (row - first) * cols < OSC_MAX_BYTES {
            first -= 1;
        }
        while last + 1 < rows && wraps(last) && (last - row) * cols < OSC_MAX_BYTES {
            last += 1;
        }
        let len = (last - first + 1) * cols;
        // The common single-row case needs no heap buffers.
        let mut stack_ids = [0u16; 256];
        let mut stack_chars = [' '; 256];
        let (mut wide_ids, mut wide_chars);
        let (ids, chars) = if len <= stack_ids.len() {
            (&mut stack_ids[..len], &mut stack_chars[..len])
        } else {
            wide_ids = vec![0u16; len];
            wide_chars = vec![' '; len];
            (&mut wide_ids[..], &mut wide_chars[..])
        };
        for r in first..=last {
            let offset = (r - first) * cols;
            let ids = &mut ids[offset..offset + cols];
            let chars = &mut chars[offset..offset + cols];
            if r < history.rows.len() {
                let mut i = 0;
                for span in history.row_spans(r) {
                    let end = (i + usize::from(span.cells)).min(cols);
                    if span.style.attrs & attr::HIDDEN != 0 {
                        chars[i..end].fill('\x01');
                    } else {
                        ids[i..end].fill(span.style.link);
                    }
                    i = end;
                }
                i = 0;
                for (text, width) in history.row_cells(r) {
                    if i >= cols {
                        break;
                    }
                    let width = usize::from(width);
                    let ch = text.chars().next().unwrap();
                    if width > 0 && chars[i] != '\x01' {
                        chars[i] = ch;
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
                    if style.attrs & attr::HIDDEN != 0 {
                        continue;
                    }
                    ids[i] = style.link;
                    if cell.kind() == hayatty_vt::WidthKind::WideRight {
                        chars[i] = '\0';
                    } else if !cell.is_cluster() && cell.codepoint() != 0 {
                        chars[i] = char::from_u32(cell.codepoint()).unwrap_or(' ');
                    }
                }
            }
        }
        let at = (row - first) * cols + col;
        let id = ids[at];
        let (start, end, destination) = if id != 0 {
            let destination = Destination::parse(tab.term.hyperlink(id)?)?;
            let start = ids[..at]
                .iter()
                .rposition(|&v| v != id)
                .map_or(0, |i| i + 1);
            let end = ids[at..]
                .iter()
                .position(|&v| v != id)
                .map_or(len, |i| at + i);
            (start, end, destination)
        } else {
            for (ch, &id) in chars.iter_mut().zip(ids.iter()) {
                if id != 0 {
                    *ch = '\x01';
                }
            }
            bare_target(chars, at, &tab.dir)?
        };
        let point = |i| (first + i / cols, i % cols);
        Some(Link {
            start: point(start),
            end: point(end - 1),
            destination,
            workspace: self.workspace().id,
            tab: tab.id,
        })
    }
}

// One character per terminal column; skip the right half of wide characters.
// Explicit OSC 8 targets always take precedence over this fallback.
fn bare_target(
    line: &[char],
    at: usize,
    cwd: &std::path::Path,
) -> Option<(usize, usize, Destination)> {
    let boundary = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\x01' | '"' | '\'' | '<' | '>' | '\x60' | '。' | '、' | '「' | '」' | '（' | '）'
            )
    };
    // Quoted file paths may include spaces. Keep the quotes outside the hit area.
    if let Some(left) = line[..at]
        .iter()
        .rposition(|c| matches!(c, '"' | '\'' | '\x60'))
        && let Some(right) = line[at..].iter().position(|&c| c == line[left])
        && right > 0
    {
        let token = &line[left + 1..at + right];
        if token.contains(&' ') && !token.contains(&'\x01') {
            let path: String = token.iter().copied().filter(|&c| c != '\0').collect();
            if !path.contains("://")
                && let Some(file) = Destination::path(&path, cwd)
            {
                return Some((left + 1, at + right, file));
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
    while start < end && matches!(line[start], '(' | '[' | '{') {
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
    if !(start..end).contains(&at) {
        return None;
    }
    let text: String = line[start..end]
        .iter()
        .copied()
        .filter(|&ch| ch != '\0')
        .collect();
    let destination = if scheme.is_some() || text.starts_with("mailto:") {
        Destination::parse(&text)?
    } else {
        Destination::path(&text, cwd)?
    };
    Some((start, end, destination))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::app;
    use hayatty_vt::Terminal;

    fn point(a: &App, row: i32, col: i32) -> (i32, i32) {
        (
            a.left() + PAD + (col + 1) * a.font.cell_width() - 1,
            crate::app::TOP + row * a.font.line_height() + 1,
        )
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
            let (start, end, link) = bare_target(&chars, at, &cwd).unwrap();
            assert_eq!((start, end), (5, 13));
            assert_eq!(std::path::Path::new(link.preview()), cwd.join("a b.md"));
        }
        assert!(bare_target(&chars, 4, &cwd).is_none());
        assert!(bare_target(&chars, 13, &cwd).is_none());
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
