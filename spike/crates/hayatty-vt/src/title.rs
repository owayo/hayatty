//! OSC 0・2 の一時的なタブ名。CSI 22 t が届いた端末だけに復元用の名前を持つ。
use crate::{Outcome, Terminal};

const MAX_TITLE: usize = 256;
const MAX_SAVED: usize = 10;

pub(crate) struct Title {
    text: String,
    saved: Vec<Box<str>>,
    overflow: usize,
    changed: bool,
}

impl Title {
    fn set(&mut self, text: &str) {
        if self.text != text {
            text.clone_into(&mut self.text);
            self.changed = true;
        }
    }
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
        if title.text.is_empty() && title.saved.is_empty() {
            self.pext.title = None;
        }
        changed
    }

    fn title_mut(&mut self) -> &mut Title {
        self.pext.title.get_or_insert_with(|| {
            Box::new(Title {
                text: String::with_capacity(MAX_TITLE),
                saved: Vec::new(),
                overflow: 0,
                changed: false,
            })
        })
    }

    pub(crate) fn save_title(&mut self) {
        let title = self.title_mut();
        if title.saved.len() == MAX_SAVED {
            // 外側のアプリの名前を残す。上限を超えた分は、対応する復元も読み飛ばす。
            title.overflow = title.overflow.saturating_add(1);
        } else {
            title.saved.push(title.text.as_str().into());
        }
    }

    pub(crate) fn restore_title(&mut self) {
        let Some(title) = &mut self.pext.title else {
            return;
        };
        if title.overflow > 0 {
            title.overflow -= 1;
        } else if let Some(saved) = title.saved.pop() {
            title.set(&saved);
            if title.saved.is_empty() {
                title.saved = Vec::new();
            }
        }
    }

    /// リセットとシェルの終了でだけ、保存した名前も捨てる。
    pub fn clear_title(&mut self) {
        if let Some(title) = &mut self.pext.title {
            title.set("");
            title.saved = Vec::new();
            title.overflow = 0;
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
            if let Some(title) = &mut self.pext.title {
                title.set("");
            }
        } else {
            self.title_mut().set(text);
        }
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use crate::Terminal;

    #[test]
    fn title_stack_restores_an_empty_or_named_title_across_splits() {
        for selector in ["", ";0", ";2"] {
            let input = format!("\x1b[22{selector}t\x1b]2;notes.txt - NVIM\x07\x1b[23{selector}t");
            for split in 0..=input.len() {
                for initial in [None, Some("shell")] {
                    let mut t = Terminal::new(12, 3, Default::default());
                    if initial.is_some() {
                        t.feed(b"\x1b]0;shell\x07");
                        assert!(t.take_title_change());
                    }
                    let (a, b) = input.as_bytes().split_at(split);
                    for part in [a, b] {
                        assert!(part.is_empty() || t.is_tab_status_run(part), "{part:?}");
                        t.feed(part);
                        t.take_title_change();
                    }
                    assert_eq!(t.title(), initial, "{selector}, split {split}");
                    assert!(t.take_replies().is_empty());
                }
            }
        }
    }

    #[test]
    fn title_stack_handles_nested_apps_and_ignores_icon_names() {
        let mut t = Terminal::new(12, 3, Default::default());
        t.feed(b"\x1b]2;shell\x07\x1b[22;0t\x1b]0;outer\x07\x1b[22;2t\x1b]2;\x07");
        assert!(t.take_title_change());
        assert!(t.title().is_none());
        t.feed(b"\x1b[22;1t\x1b[22;3t\x1b[22;2;0t\x1b]0;inner\x07");
        assert!(t.take_title_change());
        t.feed(b"\x1b[23;1t\x1b[23;3t\x1b[23;2;0t\x1b[20t\x1b[21t");
        assert!(!t.take_title_change());
        assert!(t.take_replies().is_empty());
        t.feed(b"\x1b[23t");
        assert_eq!(t.title(), Some("outer"));
        assert!(t.take_title_change());
        t.feed(b"\x1b[22t\x1b[23t");
        assert!(!t.take_title_change());
        t.feed(b"\x1b[23t");
        assert_eq!(t.title(), Some("shell"));
        assert!(t.take_title_change());
        t.feed(b"\x1b[23t");
        assert!(!t.take_title_change());
        assert_eq!(t.title(), Some("shell"));
        for mixed in [b"\x1b[22tX".as_slice(), b"\x1b[23t\x1b[2J", b"\x1b[22;0H"] {
            assert!(!t.is_tab_status_run(mixed));
        }
    }

    #[test]
    fn title_stack_balances_deep_nesting_and_ends_with_the_session() {
        let mut t = Terminal::new(12, 3, Default::default());
        t.feed(b"\x1b]2;shell\x07");
        for i in 0..100 {
            t.feed(format!("\x1b[22t\x1b]2;app{i}\x07").as_bytes());
        }
        assert_eq!(t.pext.title.as_ref().unwrap().saved.len(), super::MAX_SAVED);
        for _ in 0..99 {
            t.feed(b"\x1b[23t");
            assert_ne!(t.title(), Some("shell"));
        }
        t.feed(b"\x1b[23t");
        assert_eq!(t.title(), Some("shell"));
        assert_eq!(t.pext.title.as_ref().unwrap().saved.capacity(), 0);
        for exit in [false, true] {
            t.feed(b"\x1b]2;old\x07\x1b[22t\x1b]2;other\x07");
            assert!(t.take_title_change());
            if exit {
                t.finish_shell(Some(0), "bye", crate::Color::DEFAULT);
            } else {
                t.feed(b"\x1bc");
            }
            assert!(t.take_title_change());
            t.feed(b"\x1b[23t");
            assert!(t.title().is_none());
            assert!(!t.take_title_change());
        }
    }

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
