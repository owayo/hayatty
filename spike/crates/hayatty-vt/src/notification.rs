//! OSC 9、99、777 の通知。出力を読み終えるまで最新の 1 件だけを保持する。

use crate::{Outcome, Terminal};

const MAX_ID_BYTES: usize = 64;
const MAX_TITLE_BYTES: usize = 128;
const MAX_BODY_BYTES: usize = 512;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

// 未完成の OSC 99 は、受け取り待ちの通知を上書きしない。どちらもなければ箱ごと解放する。
#[derive(Default)]
pub(crate) struct Notifications {
    ready: Option<Box<Notification>>,
    partial: Option<(Box<str>, Notification)>,
}

struct Fragment<'a> {
    id: &'a str,
    body: bool,
    done: bool,
    text: &'a str,
}

fn fragment(bytes: &[u8]) -> Result<Fragment<'_>, Outcome> {
    let text = std::str::from_utf8(bytes).map_err(|_| Outcome::Malformed)?;
    let (metadata, text) = text.split_once(';').ok_or(Outcome::Malformed)?;
    let (mut id, mut body, mut done, mut plain) = (None, None, None, false);
    if !metadata.is_empty() {
        for pair in metadata.split(':') {
            match pair.split_once('=').ok_or(Outcome::Malformed)? {
                ("i", value) if id.is_none() => {
                    if value.len() > MAX_ID_BYTES {
                        return Err(Outcome::Dropped);
                    }
                    if value.is_empty()
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
                    {
                        return Err(Outcome::Malformed);
                    }
                    id = Some(value);
                }
                ("p", part @ ("title" | "body")) if body.is_none() => body = Some(part == "body"),
                ("d", flag @ ("0" | "1")) if done.is_none() => done = Some(flag == "1"),
                ("e", "0") if !plain => plain = true,
                // 問い合わせや操作、平文以外のデータは通知にも応答にも使わない。
                _ => return Err(Outcome::Ignored),
            }
        }
    }
    if crate::title::unsafe_label(text) {
        return Err(Outcome::Malformed);
    }
    Ok(Fragment {
        id: id.unwrap_or_default(),
        body: body.unwrap_or(false),
        done: done.unwrap_or(true),
        text,
    })
}

impl Terminal {
    pub fn take_notification(&mut self) -> Option<Box<Notification>> {
        let notices = self.pext.notifications.as_mut()?;
        let ready = notices.ready.take();
        if notices.partial.is_none() {
            self.pext.notifications = None;
        }
        ready
    }

    /// 途中で終わった OSC 99 の断片だけを捨てる。受信済みの通知は残す。
    pub fn cancel_notification_transfer(&mut self) {
        if let Some(notices) = &mut self.pext.notifications {
            notices.partial = None;
            if notices.ready.is_none() {
                self.pext.notifications = None;
            }
        }
    }

    pub(crate) fn osc_kitty_notification(&mut self, bytes: &[u8]) -> Outcome {
        let part = match fragment(bytes) {
            Ok(part) => part,
            Err(outcome) => return outcome,
        };
        let notices = self.pext.notifications.get_or_insert_default();
        let (id, mut message) = match notices.partial.take() {
            Some((id, message)) if id.as_ref() == part.id => (Some(id), message),
            _ => (None, Notification::default()),
        };
        let (field, limit) = if part.body {
            (&mut message.body, MAX_BODY_BYTES)
        } else {
            (&mut message.title, MAX_TITLE_BYTES)
        };
        if field.len() + part.text.len() > limit {
            return Outcome::Dropped;
        }
        field.push_str(part.text);
        if !part.done {
            notices.partial = Some((id.unwrap_or_else(|| part.id.into()), message));
            return Outcome::Executed;
        }
        if message.title.trim().is_empty() {
            message.title.clear();
        }
        if message.body.trim().is_empty() {
            if message.title.is_empty() {
                return Outcome::Malformed;
            }
            message.body = std::mem::take(&mut message.title);
        }
        **notices.ready.get_or_insert_default() = message;
        Outcome::Executed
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
        if body.trim().is_empty() || crate::title::unsafe_label(text) {
            return Outcome::Malformed;
        }
        let pending = self
            .pext
            .notifications
            .get_or_insert_default()
            .ready
            .get_or_insert_default();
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
            ("\x1b]99;;完了\x07", "", "完了"),
            ("\x1b]99;p=body:e=0;Done; ok\x1b\\", "", "Done; ok"),
            (
                "\x1b]99;i=job:d=0;Build\x1b\\\x1b]99;i=job:p=body;完了\x1b\\",
                "Build",
                "完了",
            ),
            (
                "\x1b]99;d=0:p=title;Bu\x07\x1b]99;d=0;ild\x07\x1b]99;p=body:d=0;Do\x07\x1b]99;p=body:d=1;ne\x07",
                "Build",
                "Done",
            ),
            ("\x1b]777;notify;Build;Done; ok\x1b\\", "Build", "Done; ok"),
        ] {
            for split in 0..=osc.len() {
                let mut t = Terminal::new(8, 2, Default::default());
                let (start, end) = osc.as_bytes().split_at(split);
                t.feed(start);
                if !end.is_empty() {
                    assert!(t.take_notification().is_none(), "split {split}");
                }
                t.feed(end);
                let notice = t.take_notification().unwrap();
                assert_eq!(notice.title, title);
                assert_eq!(notice.body, body);
                assert!(t.take_notification().is_none());
                assert!(t.pext.notifications.is_none());
                assert!(t.take_replies().is_empty());
                assert!(!t.has_bell());
                assert!(t.row_text(0).is_empty());
            }
        }
    }

    #[test]
    fn kitty_fragments_are_local_to_one_id_and_do_not_hide_a_ready_message() {
        let mut t = Terminal::new(8, 2, Default::default());
        let first = b"\x1b]99;i=a:d=0;Wrong\x07";
        for byte in first {
            let part = std::slice::from_ref(byte);
            assert!(t.is_tab_status_run(part));
            t.feed(part);
            assert!(t.take_notification().is_none());
        }
        t.feed(b"\x1b]9;older\x07\x1b]99;i=b:d=0;Right\x07");
        assert_eq!(t.take_notification().unwrap().body, "older");
        t.feed(b"\x1b]99;p=body:i=b;Done\x07");
        let message = t.take_notification().unwrap();
        assert_eq!(message.title, "Right");
        assert_eq!(message.body, "Done");
        t.feed(first);
        t.feed(b"\x1b]99;p=body:i=b;Other\x07");
        let message = t.take_notification().unwrap();
        assert!(message.title.is_empty());
        assert_eq!(message.body, "Other");
        assert!(t.pext.notifications.is_none());
    }

    #[test]
    fn kitty_limits_count_utf8_bytes_across_all_fragments() {
        let mut t = Terminal::new(8, 2, Default::default());
        let id = "i".repeat(super::MAX_ID_BYTES);
        let title = "x".repeat(125);
        let body = "y".repeat(509);
        t.feed(format!("\x1b]99;i={id}:d=0;{title}\x07\x1b]99;i={id}:d=0;終\x07").as_bytes());
        t.feed(
            format!("\x1b]99;i={id}:p=body:d=0;{body}\x07\x1b]99;i={id}:p=body;了\x07").as_bytes(),
        );
        let message = t.take_notification().unwrap();
        assert_eq!(message.title.len(), 128);
        assert_eq!(message.body.len(), 512);
        for bad in [
            format!("\x1b]99;i={id}x;bad\x07"),
            format!("\x1b]99;d=0;{title}\x07\x1b]99;;終了\x07"),
            format!("\x1b]99;p=body:d=0;{body}\x07\x1b]99;p=body;終了\x07"),
            format!("\x1b]99;d=0;old\x07\x1b]99;;{}\x07", "x".repeat(4097)),
        ] {
            t.feed(bad.as_bytes());
            assert!(t.pext.notifications.is_none());
        }
    }

    #[test]
    fn invalid_or_cancelled_kitty_messages_discard_only_the_unfinished_notice() {
        let mut t = Terminal::new(8, 2, Default::default());
        for bad in [
            b"99;missing".as_slice(),
            b"99x;;invalid",
            b"99;i=bad id;invalid",
            b"99;i=a:i=b;invalid",
            b"99;d=2;invalid",
            b"99;e=1;SGVsbG8=",
            b"99;a=report;invalid",
            b"99;p=close;invalid",
            b"99;p=?;invalid",
            b"99;p=icon;invalid",
            b"99;;invalid\nline",
            b"99;;invalid\xff",
            "99;;invalid\u{202e}".as_bytes(),
        ] {
            t.feed(b"\x1b]9;keep\x07\x1b]99;d=0;old\x07\x1b]");
            t.feed(bad);
            t.feed(b"\x07");
            assert_eq!(t.take_notification().unwrap().body, "keep", "{bad:?}");
            assert!(t.pext.notifications.is_none());
            assert!(t.take_replies().is_empty());
        }
        for end in [
            b"\x1b]99;p=body;cancel\x18".as_slice(),
            b"\x1b]99;p=body;cancel\x1a",
            b"\x1b]99;p=body;cancel\x1b[0m",
            b"\x1b[!p",
            b"\x1bc",
        ] {
            t.feed(b"\x1b]99;d=0;old\x07");
            t.feed(end);
            assert!(t.pext.notifications.is_none());
        }
        t.feed(b"\x1b]99;;   \x07");
        assert!(t.pext.notifications.is_none());
        t.feed(b"\x1b]99;d=0;old\x07");
        t.finish_shell(Some(0), "Exit", crate::Color::rgb(0, 0, 0));
        assert!(t.pext.notifications.is_none());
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
