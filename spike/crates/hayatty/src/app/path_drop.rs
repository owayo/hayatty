//! File drops are one paste. Never submit a line or read the files themselves.
use super::{App, BOTTOM, PasteResult, TOP};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(crate) struct DroppedPaths(String);

impl DroppedPaths {
    pub(crate) fn read(
        count: usize,
        mut path_at: impl FnMut(usize) -> Option<String>,
    ) -> Option<Self> {
        const MAX_BYTES: usize = 1024 * 1024;
        if !(1..=4096).contains(&count) {
            return None;
        }
        let mut text = String::new();
        for i in 0..count {
            let path = path_at(i)?;
            if path.len() > MAX_BYTES
                || !Path::new(&path).is_absolute()
                || path
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
            {
                return None;
            }
            if i != 0 {
                text.push(' ');
            }
            append_path(&mut text, &path);
            if text.len() > MAX_BYTES {
                return None;
            }
        }
        Some(Self(text))
    }
}

#[cfg(target_os = "macos")]
fn append_path(text: &mut String, path: &str) {
    for ch in path.chars() {
        if "\\ ()[]{}<>\"'`!#$&;|*?".contains(ch) {
            text.push('\\');
        }
        text.push(ch);
    }
}

#[cfg(windows)]
fn append_path(text: &mut String, path: &str) {
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || "_-.:\\/".contains(c))
    {
        text.push_str(path);
        return;
    }
    // PowerShell also treats typographic single quotes as string delimiters.
    text.push('\'');
    for ch in path.chars() {
        if matches!(ch, '\'' | '‘' | '’' | '‚' | '‛') {
            text.push(ch);
        }
        text.push(ch);
    }
    text.push('\'');
}

#[derive(PartialEq)]
pub(crate) struct FileDropTarget {
    x: i32,
    y: i32,
    workspace: usize,
    tab: usize,
}

impl FileDropTarget {
    pub(crate) fn at(app: &App, x: i32, y: i32) -> Option<Self> {
        if !(app.left()..app.width).contains(&x)
            || !(TOP..app.height - BOTTOM).contains(&y)
            || !app.terminal_input_active()
            || !app.marked.is_empty()
        {
            return None;
        }
        let workspace = app.workspace();
        let tab = if app.split_view() {
            let (i, _) = app.panes().find(|(_, area)| area.contains(x, y))?;
            &workspace.tabs[i]
        } else {
            workspace.tab()
        };
        if tab.filter.is_some() || tab.shell.as_ref()?.is_log() {
            return None;
        }
        Some(Self {
            x,
            y,
            workspace: workspace.id,
            tab: tab.id,
        })
    }

    pub(crate) fn paste(self, app: &mut App, paths: DroppedPaths) -> bool {
        // Reading the drag pasteboard can dispatch events. Recheck the destination.
        if Self::at(app, self.x, self.y).as_ref() != Some(&self) {
            return false;
        }
        if app.tab().id != self.tab {
            app.focus_pane(self.x, self.y);
        }
        app.tab().id == self.tab && matches!(app.paste(&paths.0), PasteResult::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::tests::app,
        shell::{Input, Shell},
    };
    use std::sync::mpsc;

    #[cfg(target_os = "macos")]
    const FILES: [&str; 2] = ["/tmp/画像 1 (A).png", "/tmp/it's $5;[a]&b"];
    #[cfg(target_os = "macos")]
    const EXPECTED: &str = r"/tmp/画像\ 1\ \(A\).png /tmp/it\'s\ \$5\;\[a\]\&b";
    #[cfg(windows)]
    const FILES: [&str; 2] = [r"C:\Work\猫.png", r"C:\Home\it's $5; A’s"];
    #[cfg(windows)]
    const EXPECTED: &str = r"C:\Work\猫.png 'C:\Home\it''s $5; A’’s'";

    fn paths() -> DroppedPaths {
        DroppedPaths::read(FILES.len(), |i| Some(FILES[i].into())).unwrap()
    }

    fn split_app() -> (App, [mpsc::Receiver<Input>; 2]) {
        let mut a = app();
        // Split the two existing test tabs without launching a real shell.
        a.spaces[0].splits = Some(
            serde_json::from_str(
                r#"{"zoom":false,"root":{"Split":{"axis":"Right","ratio":500,"children":[
                    {"Leaf":{"tabs":[1],"selected":1}},
                    {"Leaf":{"tabs":[2],"selected":2}}
                ]}}}"#,
            )
            .unwrap(),
        );
        a.resize(a.width, a.height);
        let keys = std::array::from_fn(|i| {
            let (input, keys) = mpsc::channel();
            a.spaces[0].tabs[i].shell = Some(Shell::mock(input, mpsc::channel().1));
            keys
        });
        (a, keys)
    }

    fn assert_one_write(keys: &mpsc::Receiver<Input>, expected: &str) {
        let Input::Write(bytes) = keys.try_recv().unwrap() else {
            panic!("expected a single write")
        };
        assert_eq!(bytes.as_slice(), expected.as_bytes());
        assert!(keys.try_recv().is_err());
    }

    #[test]
    fn only_the_pane_under_the_drop_receives_one_paste() {
        let (mut a, [left, right]) = split_app();
        let x = a.left();
        let right_x = a.pane_area().left;
        a.spaces[0].tabs[0].term.feed(b"\x1b[?2004h");
        let target = FileDropTarget::at(&a, x, TOP).unwrap();
        assert!(target.paste(&mut a, paths()));
        assert_one_write(&left, &format!("\x1b[200~{EXPECTED}\x1b[201~"));
        assert!(right.try_recv().is_err());

        a.select_tab(1);
        let target = FileDropTarget::at(&a, right_x, TOP).unwrap();
        assert!(target.paste(&mut a, paths()));
        assert_one_write(&right, EXPECTED);
        assert!(left.try_recv().is_err());
    }

    #[test]
    fn focus_change_does_not_redirect_a_pending_drop() {
        let (mut a, [left, right]) = split_app();
        let target = FileDropTarget::at(&a, a.pane_area().left, TOP).unwrap();
        a.select_tab(0);
        assert!(target.paste(&mut a, paths()));
        assert_one_write(&right, EXPECTED);
        assert!(left.try_recv().is_err());
    }

    #[test]
    fn zooming_away_the_target_cancels_a_pending_drop() {
        let (mut a, [left, right]) = split_app();
        let target = FileDropTarget::at(&a, a.left(), TOP).unwrap();
        assert!(a.pane_key('z', false));
        assert!(!target.paste(&mut a, paths()));
        for keys in [left, right] {
            assert!(
                keys.try_iter()
                    .all(|event| matches!(event, Input::Resize(..)))
            );
        }
    }

    #[test]
    fn filtered_inactive_pane_cannot_receive_a_drop() {
        let (mut a, [left, right]) = split_app();
        a.select_tab(0);
        a.tab_mut()
            .term
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07first\r\n");
        a.toggle_filter();
        assert!(a.filtering());
        a.select_tab(1);
        assert!(FileDropTarget::at(&a, a.left(), TOP).is_none());
        assert!(left.try_recv().is_err());
        assert!(right.try_recv().is_err());
    }

    #[test]
    fn divider_is_not_a_drop_target() {
        let (a, _) = split_app();
        let divider = a.dividers().next().unwrap();
        assert!(FileDropTarget::at(&a, divider.left, divider.top).is_none());
    }

    #[test]
    fn invalid_inactive_pane_never_falls_back_to_the_active_shell() {
        let (mut a, [left, right]) = split_app();
        let x = a.left();
        let target = FileDropTarget::at(&a, x, TOP).unwrap();
        a.spaces[0].tabs[0].shell = None;
        assert!(!target.paste(&mut a, paths()));
        assert!(FileDropTarget::at(&a, x, TOP).is_none());
        assert_eq!(a.workspace().active, 1);
        assert!(left.try_recv().is_err());
        assert!(right.try_recv().is_err());
    }

    #[test]
    fn one_paste_in_drop_order_without_enter() {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, mpsc::channel().1));
        for bracketed in [false, true] {
            let expected = if bracketed {
                a.tab_mut().term.feed(b"\x1b[?2004h");
                format!("\x1b[200~{EXPECTED}\x1b[201~")
            } else {
                EXPECTED.into()
            };
            let target = FileDropTarget::at(&a, a.left(), TOP).unwrap();
            assert!(target.paste(&mut a, paths()));
            assert_one_write(&keys, &expected);
        }
    }

    #[test]
    fn reject_invalid_or_oversized_drops_as_a_whole() {
        for count in [0, 4097] {
            assert!(DroppedPaths::read(count, |_| panic!()).is_none());
        }
        assert!(DroppedPaths::read(2, |i| (i == 0).then(|| FILES[0].to_owned())).is_none());
        assert!(DroppedPaths::read(1, |_| Some("relative.png".into())).is_none());
        for suffix in ["\n", "\r", "\0", "\t", "\x1b[201~", "\u{2028}"] {
            assert!(
                DroppedPaths::read(2, |i| {
                    Some(format!("{}{}", FILES[i], if i == 0 { "" } else { suffix }))
                })
                .is_none()
            );
        }
        let large = format!("{}{}", FILES[0], "x".repeat(512 * 1024));
        assert!(DroppedPaths::read(2, |_| Some(large.clone())).is_none());
    }

    #[test]
    fn only_the_original_terminal_can_receive_the_drop() {
        let mut a = app();
        let x = a.left();
        assert!(FileDropTarget::at(&a, x, TOP).is_none());
        let (input, keys) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input.clone(), mpsc::channel().1));
        for (x, y) in [
            (x - 1, TOP),
            (a.width, TOP),
            (x, TOP - 1),
            (x, a.height - BOTTOM),
        ] {
            assert!(FileDropTarget::at(&a, x, y).is_none());
        }
        let target = FileDropTarget::at(&a, x, TOP).unwrap();
        a.settings = true;
        assert!(!target.paste(&mut a, paths()));
        a.settings = false;
        let target = FileDropTarget::at(&a, x, TOP).unwrap();
        a.select_tab(0);
        a.tab_mut().shell = Some(Shell::mock(input, mpsc::channel().1));
        assert!(FileDropTarget::at(&a, x, TOP).is_some());
        assert!(!target.paste(&mut a, paths()));
        assert!(keys.try_recv().is_err());
    }
}
