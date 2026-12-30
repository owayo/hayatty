//! Only title changes request a delayed frame. Drawing for another reason can
//! always use the latest title, even while the request is pending.
use super::{App, Tab, Target, sync_output::HOLD};
use std::{borrow::Cow, time::Instant};

pub(super) struct Refresh {
    next: Instant,
    pending: bool,
}

impl Tab {
    pub(super) fn application_title(&self) -> Option<&str> {
        self.term
            .title()
            .filter(|_| self.shell.as_ref().is_some_and(|s| !s.is_log()))
    }

    pub(super) fn title_repaint(&mut self, visible: bool, active: bool) -> bool {
        if !visible || self.custom_name.is_some() || self.shell.as_ref().is_some_and(|s| s.is_log())
        {
            self.title_refresh = None;
            return false;
        }
        if self.shell.is_none() || (self.term.title().is_none() && self.title_refresh.is_none()) {
            self.title_refresh = None;
            return true;
        }
        let now = Instant::now();
        let refresh = self.title_refresh.get_or_insert_with(|| {
            Box::new(Refresh {
                next: now,
                pending: false,
            })
        });
        refresh.pending = now < refresh.next;
        if refresh.pending {
            return false;
        }
        refresh.next = now + if active { HOLD } else { HOLD * 2 };
        true
    }

    pub(super) fn title_pending(&self) -> bool {
        self.title_refresh.as_ref().is_some_and(|r| r.pending)
    }
}

impl Target {
    pub(crate) fn tab_index(self) -> Option<usize> {
        match self {
            Self::Tab(i) | Self::Close(i) | Self::Mcp(i) => Some(i),
            _ => None,
        }
    }
}

impl App {
    // The strip or title can change between entering a tab and the system asking for its text.
    pub(crate) fn tab_tooltip_at(&self, x: i32, y: i32) -> Option<Cow<'_, str>> {
        if self.reorder.is_some() {
            return None;
        }
        let index = self.hit(x, y).tab_index()?;
        Some(self.workspace().tabs.get(index)?.display_name())
    }

    pub(super) fn flush_titles(&mut self, now: Instant, force: bool) -> bool {
        let mut changed = false;
        let capacity = self.capacity();
        for (i, ws) in self.spaces.iter_mut().enumerate() {
            for (j, t) in ws.tabs.iter_mut().enumerate() {
                let Some(r) = &mut t.title_refresh else {
                    continue;
                };
                if !r.pending {
                    continue;
                }
                let visible = i == self.current && (ws.first..ws.first + capacity).contains(&j);
                let sender = self
                    .notices
                    .latest()
                    .is_some_and(|n| n.source == (ws.id, t.id));
                if self.presentation.hidden || (!visible && !sender) || t.custom_name.is_some() {
                    r.pending = false;
                } else if force || now >= r.next {
                    r.pending = false;
                    r.next = now + if j == ws.active { HOLD } else { HOLD * 2 };
                    self.status_dirty |= sender;
                    self.chrome_dirty |= visible && !self.headers.mark(j - ws.first);
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{
        BAR, Output,
        tests::{app, connect_output},
    };
    use std::time::Instant;

    #[test]
    fn tab_tooltip_reads_the_full_current_title_without_selecting_the_tab() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let x = a.header_x(0) + 42;
        let y = BAR + 20;
        let title = "ビルド結果と次の作業 & 確認事項 🔍 最後まで表示";
        bg.send(Output::from_bytes(format!("\x1b]2;{title}\x07").as_bytes()))
            .unwrap();
        a.sync_output();
        assert_eq!(a.tab_tooltip_at(x, y).as_deref(), Some(title));
        assert_eq!(
            a.tab_tooltip_at(a.header_x(1) - 8, y).as_deref(),
            Some(title)
        );
        assert_eq!(a.workspace().active, 1);
        assert_eq!(
            a.tab_tooltip_at(a.header_x(1) + 42, y).as_deref(),
            Some("test 2")
        );
        a.spaces[0].tabs[0].custom_name = Some("作業用".into());
        assert_eq!(a.tab_tooltip_at(x, y).as_deref(), Some("作業用"));
        assert!(a.tab_tooltip_at(a.header_x(2) + 10, y).is_none());
        assert!(a.tab_tooltip_at(x, BAR + 42).is_none());
        a.toggle_history_search();
        assert!(a.tab_tooltip_at(x, y).is_none());
    }

    #[test]
    fn title_is_temporary_and_a_manual_name_wins() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let original = a.tab().display_name().into_owned();
        let _ = a.drain_output(None);
        tx.send(Output::from_bytes("\x1b]2;ビルド\x07".as_bytes()))
            .unwrap();
        assert!(a.drain_output(None));
        assert_eq!(a.tab().display_name(), "ビルド");
        assert_eq!(a.tab().title, "test");
        assert!(a.tab().custom_name.is_none());
        a.select_tab(0);
        assert_eq!(a.tab().display_name(), "test");
        a.select_tab(1);
        assert_eq!(a.tab().display_name(), "ビルド");
        a.tab_mut().custom_name = Some("作業用".into());
        tx.send(Output::from_bytes(b"\x1b]0;hidden\x07")).unwrap();
        assert!(!a.drain_output(None));
        assert_eq!(a.tab().display_name(), "作業用");
        a.tab_mut().custom_name = None;
        assert_eq!(a.tab().display_name(), "hidden");
        tx.send(Output::from_bytes(b"\x1b]2;\x07")).unwrap();
        assert!(a.drain_output(None));
        assert_eq!(a.tab().display_name(), original);
        tx.send(Output::from_bytes(b"\x1b]2;Build\x07")).unwrap();
        a.sync_output();
        tx.send(Output::End("Exit 0".into())).unwrap();
        a.sync_output();
        assert_eq!(a.tab().display_name(), original);
        assert!(a.tab().term.title().is_none());
    }

    #[test]
    fn notification_sender_title_changes_even_outside_visible_workspace() {
        let mut a = app();
        let tx = connect_output(&mut a.spaces[1].tabs[0]);
        tx.send(Output::from_bytes(b"\x1b]9;Done\x07")).unwrap();
        assert!(a.drain_output(None));
        for title in [b"A", b"B"] {
            a.chrome_dirty = false;
            a.status_dirty = false;
            tx.send(Output::from_bytes(
                &[b"\x1b]2;".as_slice(), title, b"\x07"].concat(),
            ))
            .unwrap();
            let repaint = a.drain_output(None);
            assert!(repaint || a.flush_titles(Instant::now(), true));
            // 見えるのは、ステータスバーの通知だけ。
            assert!(a.status_dirty && !a.chrome_dirty);
            assert!(a.headers.ranges().next().is_none());
        }
    }

    #[test]
    fn duplicate_and_hidden_titles_do_not_request_frames_or_timers() {
        let mut a = app();
        let bg = connect_output(&mut a.spaces[0].tabs[0]);
        let hidden = connect_output(&mut a.spaces[1].tabs[0]);
        a.sync_output();
        for i in 0..1000 {
            bg.send(Output::from_bytes(b"\x1b]2;Build\x07")).unwrap();
            hidden
                .send(Output::from_bytes(if i % 2 == 0 {
                    b"\x1b]0;A\x07"
                } else {
                    b"\x1b]2;B\x07"
                }))
                .unwrap();
            assert_eq!(
                a.output_event(false, |_| panic!("unexpected timer")),
                i == 0
            );
        }
        assert!(!a.workspace().tabs[0].unread);
        a.select(1);
        assert_eq!(a.tab().display_name(), "B");
    }

    #[test]
    fn rapid_changes_share_a_timer_and_leave_the_last_title_visible() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.sync_output();
        tx.send(Output::from_bytes(b"\x1b]0;First\x07")).unwrap();
        assert!(a.output_event(false, |_| panic!("scheduled for a single change")));
        a.tab_mut().title_refresh.as_mut().unwrap().next =
            Instant::now() + std::time::Duration::from_secs(60);
        let mut scheduled = 0;
        for i in 0..1000 {
            tx.send(Output::from_bytes(if i % 2 == 0 {
                b"\x1b]0;A\x07"
            } else {
                b"\x1b]2;Z\x07"
            }))
            .unwrap();
            assert!(!a.output_event(false, |_| {
                scheduled += 1;
                true
            }));
        }
        assert_eq!(scheduled, 1);
        tx.send(Output::from_bytes(b"\x1b]2;\x07")).unwrap();
        assert!(!a.output_event(false, |_| panic!("extra timer for an empty title")));
        tx.send(Output::from_bytes(b"\x1b]2;Z\x07")).unwrap();
        assert!(!a.output_event(false, |_| panic!("extra timer after clearing")));
        a.tab_mut().title_refresh.as_mut().unwrap().next = Instant::now();
        assert!(a.output_event(true, |_| panic!("rescheduled after last change")));
        assert_eq!(a.tab().display_name(), "Z");
        assert!(!a.output_event(false, |_| panic!("idle timer")));
        tx.send(Output::from_bytes(b"\x1b]2;Final\x07")).unwrap();
        assert!(a.output_event(false, |_| false));
        assert_eq!(a.tab().display_name(), "Final");
    }
}
