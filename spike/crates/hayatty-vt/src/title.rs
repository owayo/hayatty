//! An application title is transient. Keep one bounded value per terminal.
use crate::{Outcome, Terminal};

const MAX_TITLE: usize = 256;

pub(crate) struct Title {
    text: String,
    changed: bool,
}

/// A label must fit on one line and cannot override the surrounding text direction.
pub(crate) fn unsafe_label(text: &str) -> bool {
    text.chars().any(|c| c.is_control() || matches!(c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    ))
}

impl Terminal {
    pub fn title(&self) -> Option<&str> {
        let title = &self.pext.title.as_ref()?.text;
        (!title.is_empty()).then_some(title)
    }

    pub fn take_title_change(&mut self) -> bool {
        let Some(title) = &mut self.pext.title else {
            return false;
        };
        let changed = std::mem::take(&mut title.changed);
        if title.text.is_empty() {
            self.pext.title = None;
        }
        changed
    }

    pub fn clear_title(&mut self) {
        if let Some(title) = &mut self.pext.title {
            title.text.clear();
            title.changed = true;
        }
    }

    pub(crate) fn osc_title(&mut self, bytes: &[u8]) -> Outcome {
        if bytes.len() > MAX_TITLE {
            return Outcome::Dropped;
        }
        if bytes == self.title().unwrap_or_default().as_bytes() {
            return Outcome::Executed;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Outcome::Malformed;
        };
        if unsafe_label(text) {
            return Outcome::Malformed;
        }
        if text.trim().is_empty() {
            self.clear_title();
        } else {
            let title = self.pext.title.get_or_insert_with(|| {
                Box::new(Title {
                    text: String::with_capacity(MAX_TITLE),
                    changed: false,
                })
            });
            text.clone_into(&mut title.text);
            title.changed = true;
        }
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use crate::Terminal;

    #[test]
    fn titles_survive_splits_without_touching_commands_or_replies() {
        for raw in ["\x1b]2;日本語;Build\x07", "\x1b]0;日本語;Build\x1b\\"] {
            for split in 0..=raw.len() {
                let mut t = Terminal::new(12, 3, Default::default());
                let (a, b) = raw.as_bytes().split_at(split);
                for part in [a, b] {
                    assert!(part.is_empty() || t.is_tab_status_run(part));
                    t.feed(part);
                }
                assert_eq!(t.title(), Some("日本語;Build"));
                assert!(t.take_title_change());
                assert!(!t.has_bell());
                assert!(t.commands().is_empty());
                assert!(t.row_text(0).is_empty());
                t.feed(raw.as_bytes());
                assert!(!t.take_title_change());
                t.feed(b"\x1b[20t\x1b[21t\x1b]1;icon\x07");
                assert!(t.take_replies().is_empty());
                assert_eq!(t.title(), Some("日本語;Build"));
                t.feed(b"\x1b]2;\x07");
                assert!(t.take_title_change());
                assert!(t.title().is_none());
            }
        }
    }

    #[test]
    fn titles_are_bounded_and_clear_on_reset() {
        let mut t = Terminal::new(12, 3, Default::default());
        let max = "x".repeat(super::MAX_TITLE);
        t.feed(format!("\x1b]0;{max}\x07").as_bytes());
        assert!(t.take_title_change());
        t.feed(format!("\x1b]2;{max}x\x07").as_bytes());
        for bad in [
            "\x1b]2;a\nb\x07",
            "\x1b]0;bad\u{202e}\x07",
            "\x1b]2x;wrong\x07",
            "\x1b]0\x07",
            "\x1b]0;cut\x18",
        ] {
            t.feed(bad.as_bytes());
        }
        t.feed(b"\x1b]2;\xff\x07");
        assert_eq!(t.title(), Some(max.as_str()));
        assert!(!t.take_title_change());
        let batch = b"\x1b]2;first\x07\x1b]0;last\x07";
        assert!(t.is_tab_status_run(batch));
        t.feed(batch);
        assert_eq!(t.title(), Some("last"));
        assert!(t.take_title_change());
        t.feed(b"\x1bc");
        assert!(t.take_title_change());
        assert!(t.title().is_none());
    }
}
