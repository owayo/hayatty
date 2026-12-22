//! 通知はタブの位置でなく、ワークスペース ID とタブ ID で追跡する。

use super::{App, Tab, Workspace};
use hayatty_vt::Notification;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

type Source = (usize, usize);
const MAX_NOTICES: usize = 32;
const ATTENTION_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) struct Notice {
    pub source: Source,
    pub text: Box<str>,
    read: bool,
}

#[derive(Default)]
pub(crate) struct Inbox {
    entries: Vec<Notice>,
    last_attention: Option<Instant>,
    attention: bool,
    pub button: Cell<Option<(Source, i32, i32)>>,
}

impl Inbox {
    pub(super) fn collect(
        &mut self,
        space: usize,
        tab: &mut Tab,
        visible: bool,
        away: bool,
    ) -> bool {
        let message = tab.term.take_notification();
        let source = (space, tab.id);
        let Some(shell) = &tab.shell else {
            return self.retain(|n| n.source != source);
        };
        let Some(message) = message else {
            return false;
        };
        if visible || shell.is_log() {
            return false;
        }
        self.push(source, *message, away)
    }

    fn push(&mut self, source: Source, message: Notification, away: bool) -> bool {
        let text = if message.title.is_empty() {
            message.body
        } else {
            format!("{} — {}", message.title, message.body)
        };
        if let Some(i) = self.entries.iter().position(|n| n.source == source) {
            if !self.entries[i].read && self.entries[i].text.as_ref() == text {
                return false;
            }
            self.entries.remove(i);
        } else if self.entries.len() == MAX_NOTICES {
            self.entries.remove(0);
        }
        self.attention |= away;
        self.entries.push(Notice {
            source,
            text: text.into_boxed_str(),
            read: false,
        });
        true
    }

    pub(super) fn retain(&mut self, keep: impl FnMut(&Notice) -> bool) -> bool {
        let old = self.entries.len();
        self.entries.retain(keep);
        if self.entries.is_empty() && old != 0 {
            self.entries = Vec::new();
            self.attention = false;
            self.button.set(None);
        }
        old != self.entries.len()
    }

    pub(super) fn acknowledge(&mut self, source: Source) -> bool {
        self.retain(|n| !n.read && n.source != source)
    }

    pub(super) fn retain_live(&mut self, spaces: &[Workspace]) -> bool {
        self.retain(|n| {
            spaces
                .iter()
                .any(|w| w.id == n.source.0 && w.tabs.iter().any(|t| t.id == n.source.1))
        })
    }

    pub(crate) fn latest(&self) -> Option<&Notice> {
        self.entries
            .iter()
            .rev()
            .find(|n| !n.read)
            .or_else(|| self.entries.last())
    }

    pub(crate) fn unread(&self, source: Source) -> bool {
        self.entries.iter().any(|n| n.source == source && !n.read)
    }

    pub(crate) fn preview(&self, space: usize) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|n| n.source.0 == space && !n.read)
            .map(|n| n.text.as_ref())
    }

    // OS の応答に関係なく本文はアプリに残す。再試行用のタイマーは作らない。
    fn take_attention(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.attention)
            || self.entries.is_empty()
            || self
                .last_attention
                .is_some_and(|last| now.duration_since(last) < ATTENTION_INTERVAL)
        {
            return false;
        }
        self.last_attention = Some(now);
        true
    }
}

impl App {
    pub(crate) fn take_attention(&mut self) -> bool {
        if !self.notices.attention {
            return false;
        }
        if self.focused && !self.presentation.hidden {
            self.notices.attention = false;
            return false;
        }
        self.notices.take_attention(Instant::now())
    }

    // フォーカス復帰で未読印は消すが、見落とさないよう本文は選択操作まで残す。
    pub(super) fn read_visible_notification(&mut self) {
        if self.focused && !self.presentation.hidden && !self.notices.entries.is_empty() {
            let source = (self.workspace().id, self.tab().id);
            if let Some(n) = self.notices.entries.iter_mut().find(|n| n.source == source) {
                self.chrome_dirty |= !n.read;
                n.read = true;
            }
        }
    }

    pub(super) fn open_notification(&mut self, source: Source) {
        if !self.notices.entries.iter().any(|n| n.source == source) {
            return;
        }
        let Some(space) = self.spaces.iter().position(|w| w.id == source.0) else {
            return;
        };
        let ws = &mut self.spaces[space];
        if let Some(tab) = ws.tabs.iter().position(|t| t.id == source.1) {
            ws.active = tab;
            self.select(space);
        }
    }

    pub(crate) fn open_latest_notification(&mut self) {
        if let Some(n) = self.notices.latest() {
            self.open_notification(n.source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        Output,
        tests::{app, connect_output},
    };

    #[test]
    fn background_notification_can_be_opened_after_a_tab_is_removed() {
        let mut a = app();
        a.spaces[0].tabs.push(app().spaces.remove(0).tabs.remove(0));
        a.spaces[0].tabs[2].id = 3;
        let bg = connect_output(&mut a.spaces[0].tabs[2]);
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        bg.send(Output::from_bytes(b"\x1b]777;notify;Build;Done\x07"))
            .unwrap();
        a.drain_output(None);
        assert_eq!(a.notices.latest().unwrap().source, (1, 3));
        assert_eq!(a.notices.latest().unwrap().text.as_ref(), "Build — Done");
        assert!(!a.take_attention());
        a.close(0);
        assert_eq!(a.tab().id, 2);
        other.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        a.drain_output(None);
        assert_eq!(a.notices.latest().unwrap().source, (2, 1));
        a.open_notification((1, 3));
        assert_eq!((a.workspace().id, a.tab().id), (1, 3));
        assert!(!a.notices.unread((1, 3)));
        a.open_latest_notification();
        assert_eq!((a.workspace().id, a.tab().id), (2, 1));
        assert!(a.notices.latest().is_none());
    }

    #[test]
    fn current_tab_must_be_visible_and_focused_to_mark_as_read() {
        let mut a = app();
        let fg = connect_output(a.tab_mut());
        a.set_focused(false);
        a.change_visibility(false);
        fg.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        a.drain_output(None);
        assert!(a.notices.unread((1, 2)));
        a.set_focused(true);
        assert!(a.notices.unread((1, 2)));
        a.change_visibility(true);
        assert!(!a.notices.unread((1, 2)));
        assert_eq!(a.notices.latest().unwrap().text.as_ref(), "Done");
        assert!(!a.take_attention());
        a.select_tab(0);
        assert!(a.notices.latest().is_none());
        assert_eq!(a.notices.entries.capacity(), 0);
    }

    #[test]
    fn ordinary_output_and_notifications_never_schedule_a_wake() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        a.wake = std::sync::Arc::new(|| panic!("unexpected wake"));
        for bytes in [b"ordinary".as_slice(), b"\x1b]9;Done\x07"] {
            bg.send(Output::from_bytes(bytes)).unwrap();
            a.drain_output(None);
            assert!(!a.output_event(false, |_| panic!("unexpected timer")));
        }
        assert!(a.notices.unread((1, 1)));
    }

    #[test]
    fn permission_failure_never_discards_the_in_app_message_or_retries() {
        let mut a = app();
        let fg = connect_output(a.tab_mut());
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        fg.send(Output::from_bytes(b"\x1b]9;visible\x07")).unwrap();
        bg.send(Output::from_bytes(b"log\x1b]9;4;1;42\x07\x1b]9;9;/tmp\x07"))
            .unwrap();
        a.drain_output(None);
        assert!(a.notices.latest().is_none());
        a.set_focused(false);
        bg.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        a.drain_output(None);
        // Consume but do not deliver the platform request.
        assert!(a.take_attention());
        assert!(!a.take_attention());
        assert_eq!(a.notices.latest().unwrap().source, (1, 1));
        for _ in 0..50 {
            bg.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
            assert!(!a.drain_output(None));
            assert!(!a.take_attention());
        }
        bg.send(Output::End("Exit 0".into())).unwrap();
        assert!(a.drain_output(None));
        assert!(a.notices.latest().is_none());
        a.open_notification((1, 1));
        assert_eq!(a.tab().id, 2);
    }

    #[test]
    fn a_burst_keeps_only_the_latest_message_per_source_and_limits_attention() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let mut calls = 0;
        for n in 0..1000 {
            let message = Notification {
                title: "x".repeat(128),
                body: format!("message {n:0>504}"),
            };
            inbox.push((1, (n / 2) % 64), message, true);
            calls += usize::from(inbox.take_attention(now));
        }
        assert_eq!(calls, 1);
        assert_eq!(inbox.entries.len(), MAX_NOTICES);
        assert!(inbox.latest().unwrap().text.ends_with("999"));
        assert_eq!(
            inbox.entries.iter().map(|n| n.text.len()).sum::<usize>(),
            MAX_NOTICES * (128 + 512 + " — ".len())
        );
        assert!(!inbox.take_attention(now + Duration::from_secs(2)));
        let later = now + Duration::from_secs(3);
        inbox.push(
            (1, 1),
            Notification {
                title: String::new(),
                body: "new".into(),
            },
            true,
        );
        assert!(inbox.take_attention(later));
    }

    #[test]
    fn closing_a_source_clears_unread_messages_and_cannot_retarget_a_click() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let other = connect_output(&mut a.spaces[1].tabs[0]);
        for tx in [bg, other] {
            tx.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        }
        a.drain_output(None);
        a.close(0);
        assert!(!a.notices.unread((1, 1)));
        assert!(a.notices.unread((2, 1)));
        a.remove_space(1);
        assert!(a.notices.latest().is_none());
        a.open_notification((2, 1));
        assert_eq!((a.workspace().id, a.tab().id), (1, 2));
    }
}
