//! OSC 9、99、777 の通知。出力を読み終えるまで最新の 1 件だけを保持する。

use crate::{Outcome, Terminal};
use unicode_segmentation::UnicodeSegmentation;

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
    partial: Option<(Box<str>, Transfer)>,
}

#[derive(Default)]
struct Transfer {
    message: Notification,
    title_clipped: bool,
    body_clipped: bool,
}

// 上限からはみ出した最初の文字を含む書記素を丸ごと除く。絵文字の途中でも切らない。
fn prefix(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let end = text.ceil_char_boundary(limit + 1);
    let (start, _) = text[..end].grapheme_indices(true).next_back().unwrap();
    &text[..start]
}

impl Transfer {
    fn append(&mut self, part: &Fragment<'_>) {
        let (field, clipped, limit) = if part.body {
            (
                &mut self.message.body,
                &mut self.body_clipped,
                MAX_BODY_BYTES,
            )
        } else {
            (
                &mut self.message.title,
                &mut self.title_clipped,
                MAX_TITLE_BYTES,
            )
        };
        // 切り詰めで数バイト余っても、後続の断片で隙間を埋めない。
        if *clipped {
            return;
        }
        let room = limit - field.len();
        if part.text.len() <= room {
            field.push_str(part.text);
            return;
        }
        *clipped = true;
        if field.is_empty() {
            field.push_str(prefix(part.text, limit));
            return;
        }
        // 書記素は断片をまたぐ。上限を超えたときだけ、境界の次の 1 文字までをつなぐ。
        let end = part.text.ceil_char_boundary(room + 1);
        let joined = [field.as_str(), &part.text[..end]].concat();
        prefix(&joined, limit).clone_into(field);
    }
}

struct Fragment<'a> {
    id: &'a str,
    body: bool,
    done: bool,
    text: &'a str,
}

fn fragment(bytes: &[u8]) -> Result<Option<Fragment<'_>>, Outcome> {
    let text = std::str::from_utf8(bytes).map_err(|_| Outcome::Malformed)?;
    if crate::title::unsafe_label(text) {
        return Err(Outcome::Malformed);
    }
    let (metadata, text) = text.split_once(';').ok_or(Outcome::Malformed)?;
    let (mut id, mut payload, mut done, mut encoded) = (None, None, None, None);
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
                ("p", value) if payload.is_none() => payload = Some(value),
                ("d", flag @ ("0" | "1")) if done.is_none() => done = Some(flag == "1"),
                ("e", flag @ ("0" | "1")) if encoded.is_none() => encoded = Some(flag == "1"),
                ("i" | "p" | "d" | "e", _) => return Err(Outcome::Malformed),
                // 緊急度や表示条件など、使わないキーの値は保存しない。
                (key, _) if key.len() == 1 => {}
                _ => return Err(Outcome::Malformed),
            }
        }
    }
    // e=1 が p=icon より先に届くこともある。添付データだけを読み飛ばし、
    // 問い合わせや操作、平文以外の題名・本文には応答しない。
    let body = match payload.unwrap_or("title") {
        "close" | "alive" | "?" => return Err(Outcome::Ignored),
        "" => return Err(Outcome::Malformed),
        "title" | "body" if encoded == Some(true) => return Err(Outcome::Ignored),
        "title" => false,
        "body" => true,
        _ => return Ok(None),
    };
    Ok(Some(Fragment {
        id: id.unwrap_or_default(),
        body,
        done: done.unwrap_or(true),
        text,
    }))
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
            Ok(Some(part)) => part,
            Ok(None) => return Outcome::Executed,
            Err(outcome) => return outcome,
        };
        let notices = self.pext.notifications.get_or_insert_default();
        let (id, mut transfer) = match notices.partial.take() {
            Some((id, transfer)) if id.as_ref() == part.id => (Some(id), transfer),
            _ => (None, Transfer::default()),
        };
        transfer.append(&part);
        if !part.done {
            notices.partial = Some((id.unwrap_or_else(|| part.id.into()), transfer));
            return Outcome::Executed;
        }
        let mut message = transfer.message;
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
            // ConEmu の制御番号（12 はプロンプトの印）は通知に含めない。
            let first = text.split(';').next().unwrap_or_default();
            if first.bytes().all(|b| b.is_ascii_digit())
                && matches!(first.parse::<u8>(), Ok(1..=12))
            {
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
        let title = prefix(title, MAX_TITLE_BYTES);
        let body = prefix(body, MAX_BODY_BYTES);
        // 表示しない部分も含め、改行や文字の向きを変える制御文字を許さない。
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
            ("\x1b]9;12 files copied\x07", "", "12 files copied"),
            ("\x1b]9;13;done\x07", "", "13;done"),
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
    fn kitty_extra_metadata_and_attachments_preserve_plain_text_without_replying() {
        for chunk in [1, usize::MAX] {
            let mut t = Terminal::new(8, 2, Default::default());
            for metadata in ["u=2", "o=unfocused", "a=report:w=100:f=app:z=extra"] {
                let osc = format!("\x1b]99;i=job:{metadata};Done\x1b\\");
                for bytes in osc.as_bytes().chunks(chunk) {
                    t.feed(bytes);
                }
                assert_eq!(t.take_notification().unwrap().body, "Done");
            }
            for part in ["p=icon", "e=1:p=icon", "p=buttons:e=1"] {
                let osc = format!("\x1b]99;i=job:d=0:u=2;Build\x07\x1b]99;i=job:{part};QUJD\x07");
                for bytes in osc.as_bytes().chunks(chunk) {
                    t.feed(bytes);
                }
                assert!(t.take_notification().is_none());
                for bytes in b"\x1b]99;i=job:p=body:o=unfocused;Done\x07".chunks(chunk) {
                    t.feed(bytes);
                }
                let notice = t.take_notification().unwrap();
                assert_eq!(notice.title, "Build");
                assert_eq!(notice.body, "Done");
                assert!(t.pext.notifications.is_none());
            }
            assert!(t.take_replies().is_empty());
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
        t.feed(format!("\x1b]99;d=0;{title}\x07\x1b]99;d=0;終了\x07").as_bytes());
        t.feed(format!("\x1b]99;p=body:d=0;{body}\x07\x1b]99;p=body;終了\x07").as_bytes());
        let message = t.take_notification().unwrap();
        assert_eq!(message.title, format!("{title}終"));
        assert_eq!(message.body, format!("{body}終"));
        for bad in [
            format!("\x1b]99;i={id}x;bad\x07"),
            format!("\x1b]99;d=0;old\x07\x1b]99;;{}\x07", "x".repeat(4097)),
        ] {
            t.feed(bad.as_bytes());
            assert!(t.pext.notifications.is_none());
        }
    }

    #[test]
    fn long_notifications_keep_the_prefix_up_to_the_last_whole_grapheme() {
        let mut t = Terminal::new(8, 2, Default::default());
        let prefix = "あ".repeat(170);
        for body in [prefix.clone(), format!("{}...", "あ".repeat(197))] {
            t.feed(format!("\x1b]9;{body}\x07").as_bytes());
            assert_eq!(t.take_notification().unwrap().body, prefix);
            t.feed(format!("\x1b]777;notify;Build;{body}\x07").as_bytes());
            let message = t.take_notification().unwrap();
            assert_eq!(message.title, "Build");
            assert_eq!(message.body, prefix);
        }
        let title = "x".repeat(129);
        let body = "y".repeat(508);
        t.feed(format!("\x1b]777;notify;{title};{body}👩‍💻\x07").as_bytes());
        let message = t.take_notification().unwrap();
        assert_eq!(message.title, "x".repeat(128));
        assert_eq!(message.body, body);
    }

    #[test]
    fn kitty_overflow_preserves_the_prefix_until_done_even_across_a_joiner() {
        let mut t = Terminal::new(8, 2, Default::default());
        let chunk = "あ".repeat(100);
        t.feed(b"\x1b]99;d=0;Build\x07");
        for _ in 0..2 {
            t.feed(format!("\x1b]99;p=body:d=0;{chunk}\x07").as_bytes());
            assert!(t.take_notification().is_none());
        }
        t.feed(b"\x1b]99;p=body:d=0;x\x07\x1b]99;p=body:d=1;(end)\x07");
        let message = t.take_notification().unwrap();
        assert_eq!(message.title, "Build");
        assert_eq!(message.body, "あ".repeat(170));

        let prefix = "x".repeat(124);
        t.feed(format!("\x1b]99;d=0;{prefix}👩\x07\x1b]99;d=0;\u{200d}💻\x07").as_bytes());
        t.feed(b"\x1b]99;d=0;z\x07\x1b]99;p=body;Done\x07");
        let message = t.take_notification().unwrap();
        assert_eq!(message.title, prefix);
        assert_eq!(message.body, "Done");
    }

    #[test]
    fn invalid_data_after_the_limit_still_rejects_the_whole_notice() {
        let mut t = Terminal::new(8, 2, Default::default());
        let body = "a".repeat(513);
        for invalid in [
            format!("\x1b]9;{body}\u{202e}\x07"),
            format!("\x1b]777;notify;{body}\u{7f};Done\x07"),
            format!("\x1b]99;p=body:d=0;{body}\x07\x1b]99;p=body;\u{202e}\x07"),
            format!("\x1b]9;{}\x07", "a".repeat(4097)),
        ] {
            t.feed(b"\x1b]9;keep\x07");
            t.feed(invalid.as_bytes());
            assert_eq!(t.take_notification().unwrap().body, "keep");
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
            b"99;p=alive;invalid",
            b"99;p=close;invalid",
            b"99;p=?;invalid",
            b"99;p=title:p=icon;invalid",
            b"99;d=0:d=1;invalid",
            b"99;e=0:e=1;invalid",
            b"99;u=2:z=bad\xff;invalid",
            "99;z=bad\u{202e};invalid".as_bytes(),
            "99;p=icon;invalid\u{202e}".as_bytes(),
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
    fn conemu_commands_neither_create_nor_replace_notifications() {
        let mut t = Terminal::new(8, 2, Default::default());
        for number in 1..=12 {
            for args in ["", ";value"] {
                let osc = format!("\x1b]9;{number}{args}\x07");
                t.feed(osc.as_bytes());
                assert!(t.take_notification().is_none(), "{osc:?}");
                t.feed(b"\x1b]9;Done\x07\r\n");
                t.feed(osc.as_bytes());
                assert_eq!(t.take_notification().unwrap().body, "Done", "{osc:?}");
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
        assert_eq!(t.take_notification().unwrap().body, "last");
        // The OSC scanner strips ordinary C0 controls before dispatch.
        t.feed(b"\x1b]9;foo\nbar\x07");
        assert_eq!(t.take_notification().unwrap().body, "foobar");
        t.feed(b"\x1b]9;old\x07\x1bc");
        assert!(t.take_notification().is_none());
    }
}
