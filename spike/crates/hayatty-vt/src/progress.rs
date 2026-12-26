//! OSC 9;4 の進捗は端末の現在値だけを保持する。

use crate::{Outcome, Terminal};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Running(u8),
    Error(Option<u8>),
    Indeterminate,
    Paused(Option<u8>),
}

impl Terminal {
    pub fn progress(&self) -> Option<Progress> {
        self.pext.progress
    }

    pub(crate) fn osc_progress(&mut self, payload: &[u8]) -> Outcome {
        if self.pext.program_seen {
            return Outcome::Ignored;
        }
        let mut fields = payload.split(|&byte| byte == b';');
        let state = fields.next().unwrap_or_default();
        let value = match fields.next() {
            None | Some(b"") => None,
            Some(bytes) if bytes.len() <= 3 && bytes.iter().all(u8::is_ascii_digit) => {
                let n = bytes.iter().fold(0u16, |n, b| n * 10 + u16::from(b - b'0'));
                if n > 100 {
                    return Outcome::Malformed;
                }
                Some(n as u8)
            }
            _ => return Outcome::Malformed,
        };
        if fields.next().is_some() {
            return Outcome::Malformed;
        }
        self.pext.progress = match (state, value) {
            (b"0", _) => None,
            (b"1", Some(n)) => Some(Progress::Running(n)),
            (b"2", n) => Some(Progress::Error(n)),
            (b"3", _) => Some(Progress::Indeterminate),
            (b"4", n) => Some(Progress::Paused(n)),
            _ => return Outcome::Malformed,
        };
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use crate::{Progress::*, Terminal};

    #[test]
    fn progress_reports_are_independent_of_chunk_boundaries_and_notifications() {
        for report in [b"\x1b]9;4;1;42\x07".as_slice(), b"\x1b]9;4;1;42\x1b\\"] {
            for i in 0..=report.len() {
                let mut t = Terminal::new(20, 3, Default::default());
                for part in [&report[..i], &report[i..]] {
                    if !part.is_empty() {
                        assert!(t.is_tab_status_run(part), "split {i}");
                        t.feed(part);
                    }
                }
                assert_eq!(t.progress(), Some(Running(42)));
                assert!(t.take_notification().is_none());
                assert!(!t.has_bell());
                assert!(t.row_text(0).is_empty());
            }
        }
    }

    #[test]
    fn invalid_reports_keep_the_previous_state_and_end_markers_clear_it() {
        let mut t = Terminal::new(20, 3, Default::default());
        for (payload, expected) in [
            ("1;0", Some(Running(0))),
            ("1;100", Some(Running(100))),
            ("2;64", Some(Error(Some(64)))),
            ("3", Some(Indeterminate)),
            ("4;42", Some(Paused(Some(42)))),
            ("0", None),
            ("2", Some(Error(None))),
            ("4", Some(Paused(None))),
            ("0;0", None),
        ] {
            t.feed(format!("\x1b]9;4;{payload}\x07").as_bytes());
            assert_eq!(t.progress(), expected);
        }
        t.feed(b"\x1b]9;4;1;42\x07");
        for bad in [
            "1", "1;", "1;101", "2;9999", "4;-1", "3;x", "0;1;2", "5;1", "1;+1", "1;4x", "1;42;",
        ] {
            t.feed(format!("\x1b]9;4;{bad}\x07").as_bytes());
            assert_eq!(t.progress(), Some(Running(42)));
            assert!(t.take_notification().is_none());
        }
        for end in [b"\x1b]133;D;0\x07".as_slice(), b"\x1b]633;A\x07", b"\x1bc"] {
            t.feed(b"\x1b]9;4;1;42\x07");
            t.feed(end);
            assert_eq!(t.progress(), None);
        }
        for bytes in [
            b"\x1b]9;4;1;42\x07X".as_slice(),
            b"\x1b]9;4;1;1\x1b[2J",
            b"\x1b]9;Done\x07",
            b"\x1b]9;4;1;4\x18X",
        ] {
            assert!(!t.is_tab_status_run(bytes));
        }
    }
}
