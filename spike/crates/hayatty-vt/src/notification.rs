//! OSC 9 と OSC 777 の通知。出力を読み終えるまで最新の 1 件だけを保持する。

use crate::{Outcome, Terminal};

const MAX_TITLE_BYTES: usize = 128;
const MAX_BODY_BYTES: usize = 512;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

impl Terminal {
    pub fn take_notification(&mut self) -> Option<Box<Notification>> {
        self.pext.notification.take()
    }

    pub(crate) fn osc_notification(&mut self, number: u32, rest: &[u8]) -> Outcome {
        let Ok(text) = std::str::from_utf8(rest) else {
            return Outcome::Malformed;
        };
        let (title, body) = if number == 9 {
            // ConEmu の進捗と作業ディレクトリは通知とは別のメッセージ。
            if matches!(text.split(';').next(), Some("4" | "9")) {
                return Outcome::Ignored;
            }
            ("", text)
        } else {
            let Some(message) = text.strip_prefix("notify;") else {
                return Outcome::Ignored;
            };
            let Some(pair) = message.split_once(';') else {
                return Outcome::Malformed;
            };
            pair
        };
        if title.len() > MAX_TITLE_BYTES || body.len() > MAX_BODY_BYTES {
            return Outcome::Dropped;
        }
        // 送信元と同じ行に表示するため、改行や文字の向きを変える制御文字を許さない。
        if body.trim().is_empty()
            || text.chars().any(|c| {
                c.is_control()
                    || matches!(
                        c,
                        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                            | '\u{2066}'..='\u{2069}'
                    )
            })
        {
            return Outcome::Malformed;
        }
        let pending = self.pext.notification.get_or_insert_default();
        title.clone_into(&mut pending.title);
        body.clone_into(&mut pending.body);
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use crate::Terminal;

    #[test]
    fn notification_survives_all_splits_and_is_consumed_once() {
        for (osc, title, body) in [
            ("\x1b]9;完了\x07", "", "完了"),
            ("\x1b]777;notify;Build;Done; ok\x1b\\", "Build", "Done; ok"),
        ] {
            for split in 0..=osc.len() {
                let mut t = Terminal::new(8, 2, Default::default());
                let (start, end) = osc.as_bytes().split_at(split);
                t.feed(start);
                t.feed(end);
                let notice = t.take_notification().unwrap();
                assert_eq!(notice.title, title);
                assert_eq!(notice.body, body);
                assert!(t.take_notification().is_none());
                assert!(!t.has_bell());
                assert!(t.row_text(0).is_empty());
            }
        }
    }

    #[test]
    fn malformed_messages_progress_and_directories_do_not_replace_a_notice() {
        let mut t = Terminal::new(8, 2, Default::default());
        t.feed(b"\x1b]9;first\x07\x1b]777;notify;Build;last\x07");
        for osc in [
            "9;4;1;42",
            "9;4;0",
            "9;9;/tmp",
            "9;9",
            "9;  ",
            "9x;bad",
            "777;other;title;no",
            "777;notify;missing",
            "777;notify;title;",
            "777;notify;bad\u{85};text",
            "9;hidden\u{202e}name",
            "9;bad\u{7f}",
        ] {
            t.feed(format!("\x1b]{osc}\x07").as_bytes());
        }
        t.feed(b"\x1b]9;bad\xff\x07\x1b]9;cancelled\x18");
        t.feed(format!("\x1b]9;{}\x07", "a".repeat(513)).as_bytes());
        t.feed(format!("\x1b]777;notify;{};ok\x07", "a".repeat(129)).as_bytes());
        assert_eq!(t.take_notification().unwrap().body, "last");
        // The OSC scanner strips ordinary C0 controls before dispatch.
        t.feed(b"\x1b]9;foo\nbar\x07");
        assert_eq!(t.take_notification().unwrap().body, "foobar");
        t.feed(b"\x1b]9;old\x07\x1bc");
        assert!(t.take_notification().is_none());
    }
}
