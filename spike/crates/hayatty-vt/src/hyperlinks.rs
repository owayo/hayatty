//! OSC 8 destinations belong to a terminal. Styles, including those in compressed
//! history, store only the ID. Never recycle an evicted ID onto another target.
use crate::{Outcome, Terminal};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

const MAX_LINKS: usize = 4096;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Links {
    ids: HashMap<Arc<str>, u16>,
    urls: VecDeque<Arc<str>>,
    bytes: usize,
    last: u16,
}

impl Links {
    fn intern(&mut self, uri: &str) -> Option<u16> {
        if let Some(id) = self.ids.get(uri) {
            return Some(*id);
        }
        let id = self.last.checked_add(1)?;
        while self.urls.len() >= MAX_LINKS || self.bytes + uri.len() > MAX_BYTES {
            let old = self.urls.pop_front()?;
            self.ids.remove(&old);
            self.bytes -= old.len();
        }
        let key = Arc::<str>::from(uri);
        self.bytes += key.len();
        self.last = id;
        self.ids.insert(key.clone(), id);
        self.urls.push_back(key);
        Some(id)
    }

    fn get(&self, id: u16) -> Option<&str> {
        let distance = usize::from(self.last.checked_sub(id)?) + 1;
        self.urls
            .get(self.urls.len().checked_sub(distance)?)
            .map(AsRef::as_ref)
    }
}

impl Terminal {
    /// The original OSC 8 URI, if it is still retained. Callers decide what can be opened.
    pub fn hyperlink(&self, id: u16) -> Option<&str> {
        self.hyperlinks.as_ref()?.get(id)
    }

    pub(crate) fn set_link(&mut self, id: u16) {
        if self.cur_style.link != id {
            self.cur_style.link = id;
            self.style_dirty = true;
        }
    }

    pub(crate) fn osc_link(&mut self, rest: &[u8]) -> Outcome {
        self.set_link(0);
        // Ignore optional parameters. Only the first separator delimits the URI.
        let Some(at) = rest.iter().position(|&b| b == b';') else {
            return Outcome::Malformed;
        };
        let Ok(uri) = std::str::from_utf8(&rest[at + 1..]) else {
            return Outcome::Malformed;
        };
        if uri.is_empty() {
            return Outcome::Executed;
        }
        if uri.chars().any(char::is_control) {
            return Outcome::Malformed;
        }
        let Some(id) = self.hyperlinks.get_or_insert_with(Box::default).intern(uri) else {
            return Outcome::Dropped;
        };
        self.set_link(id);
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_sequences_keep_link_over_sgr_but_not_cursor_restore_or_erase() {
        let mut t = Terminal::new(80, 4, Default::default());
        let data =
            b"\x1b]8;id=x;https://example.com/a;b\x1b\\A\x1b[0mB\x1b[mC\x1b7\x1b]8;;\x07\x1b8D";
        for b in data {
            t.feed(&[*b]);
        }
        for col in 0..3 {
            let style = t.style_of(t.row_cells(0)[col]);
            assert_eq!(t.hyperlink(style.link), Some("https://example.com/a;b"));
        }
        assert_eq!(t.style_of(t.row_cells(0)[3]).link, 0);
        t.feed(b"\x1b]8;;https://example.com\x07\x1b[2K");
        assert_eq!(t.style_of(t.row_cells(0)[0]).link, 0);
        t.feed(b"\x1bc");
        assert!(t.hyperlink(1).is_none());
    }

    #[test]
    fn reset_preserves_both_the_link_and_selective_erase_protection() {
        let mut t = Terminal::new(20, 2, Default::default());
        t.feed(b"\x1b]8;;https://example.com\x07\x1b[1\"q\x1b[53mA\x1b[0mB\x1b[mC");
        t.feed(b"\x1b[0\"qD\x1b]8;;\x07\x1b[?2K");
        assert_eq!(t.row_text(0), "ABC");
        for col in 0..3 {
            let style = t.style_of(t.row_cells(0)[col]);
            assert_eq!(t.hyperlink(style.link), Some("https://example.com"));
            assert_eq!(style.attrs & crate::style::attr::OVERLINE != 0, col == 0);
        }
    }

    #[test]
    fn malformed_and_oversized_openers_cannot_extend_a_previous_link() {
        let mut t = Terminal::new(80, 4, Default::default());
        for end in [
            b"\x1b]8;malformed\x07".as_slice(),
            b"\x1b]8;;\xff\x07",
            format!("\x1b]8;;{}\x07", "x".repeat(crate::OSC_MAX_BYTES)).as_bytes(),
        ] {
            t.feed(b"\x1b]8;;https://example.com\x07");
            assert_ne!(t.current_style().link, 0);
            t.feed(end);
            assert_eq!(t.current_style().link, 0);
        }
    }

    #[test]
    fn history_ids_never_resolve_to_another_url() {
        let mut links = Links::default();
        let first = links.intern("first").unwrap();
        assert_eq!(links.intern("first"), Some(first));
        for i in 0..MAX_LINKS {
            links.intern(&format!("url/{i}")).unwrap();
        }
        assert_eq!(links.get(first), None);
        assert_eq!(links.get(first + 1), Some("url/0"));
        assert_eq!(links.urls.len(), MAX_LINKS);
        links.last = u16::MAX;
        assert!(links.intern("new").is_none());
    }
}
