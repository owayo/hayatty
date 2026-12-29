//! What a tab shows once its shell has ended.
use super::{App, Tab};
use hayatty_vt::Color;
use std::borrow::Cow;

/// The line below the last output. A code means a failure. The status bar shows a plain 0.
fn notice(status: &str, shortcuts: &super::shortcuts::Shortcuts) -> String {
    let close_tab = shortcuts
        .menu_key(super::menubar::Command::CloseTab)
        .map(|key| key.label());
    let hint = match close_tab {
        Some(key) => tr_format!("{key} でタブを閉じます。", "Press {key} to close this tab."),
        None => tr!(
            "メニューからタブを閉じられます。",
            "Use the menu to close this tab."
        )
        .into(),
    };
    match status.strip_prefix("Exit ") {
        Some(code) if code != "0" => tr_format!(
            "シェルは終了しました（終了コード {code}）。{hint}",
            "The shell has exited (exit code {code}). {hint}"
        ),
        // The shell did not start, or its terminal failed.
        None if status != "Exited" => tr_format!(
            "シェルを利用できません。{hint}理由: {status}",
            "The shell is unavailable. {hint} Reason: {status}"
        ),
        _ => tr_format!(
            "シェルは終了しました。{hint}",
            "The shell has exited. {hint}"
        ),
    }
}

/// The room for the exit beside the actions: a gap, the dot and the label. A long reason
/// is cut instead of pushing out everything else.
pub(crate) fn exit_width(label: i32) -> i32 {
    24 + 15 + label.min(63)
}

impl Tab {
    /// Say below the output that the shell has ended, in a color that stands back from it.
    pub(super) fn show_exit(
        &mut self,
        status: &str,
        muted: u32,
        shortcuts: &super::shortcuts::Shortcuts,
    ) {
        // Windows reports 32 bits without a sign. Shells read them as a signed number.
        let code = status.strip_prefix("Exit ").and_then(|n| n.parse().ok());
        let [_, r, g, b] = muted.to_be_bytes();
        self.term.finish_shell(
            code.map(u32::cast_signed),
            &notice(status, shortcuts),
            Color::rgb(r, g, b),
        );
    }

    /// How the shell ended, in the words of the status bar.
    pub(crate) fn exit_label(&self) -> Option<Cow<'_, str>> {
        // These are application status codes. Shell titles and output stay verbatim.
        Some(match self.status.as_deref()? {
            "Exited" => tr!("終了", "Exited").into(),
            "Cancelled" => tr!("中止", "Cancelled").into(),
            reason => match reason.strip_prefix("Exit ") {
                Some(code) => tr_format!("終了 {code}", "Exit {code}").into(),
                None => reason.into(),
            },
        })
    }
}

impl App {
    /// The exit to name beside the actions on a command. A tab without them names it in
    /// place of its title.
    pub(crate) fn exit_beside_actions(&self) -> Option<Cow<'_, str>> {
        let label = self.tab().exit_label()?;
        (self.filtering() || self.block().is_some()).then_some(label)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        app::{
            App, MouseButton, MouseModifiers, OutputDamage, PAD, Part, TOP,
            tests::{app, connect_output},
        },
        automation::{Arguments, Reply, execute},
        language::Choice,
        shell::{Output, Shell},
    };
    use hayatty_vt::{Style, Terminal};
    use std::sync::mpsc::{self, Sender, TryRecvError};

    const KEYS: &str = if cfg!(target_os = "macos") {
        "⌘W"
    } else {
        "Ctrl+Shift+W"
    };
    const RUN: &str = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";

    fn failed() -> String {
        format!("シェルは終了しました（終了コード 1）。{KEYS} でタブを閉じます。")
    }

    fn send(tx: &Sender<Output>, output: &str) {
        tx.send(Output::from_bytes(output.as_bytes())).unwrap();
    }

    /// Sent alone, so that a single wake is sure to reach it.
    fn exit(tx: &Sender<Output>, status: &str) {
        tx.send(Output::End(status.into())).unwrap();
    }

    /// The rows of the screen, down to the last one with text.
    fn rows(term: &Terminal) -> Vec<String> {
        let mut rows: Vec<_> = (0..term.rows())
            .map(|row| term.row_text(row).trim_end().to_owned())
            .collect();
        let used = rows.iter().rposition(|row| !row.is_empty());
        rows.truncate(used.map_or(0, |last| last + 1));
        rows
    }

    fn assert_copies(a: &mut App, output: &str) {
        assert_eq!(a.copy_part(Part::Output), output);
        assert_eq!(
            a.copy_part(Part::Both),
            format!("$ run\n{output}").trim_end()
        );
        assert_eq!(
            execute(a, b"Read", Arguments::default()),
            Ok(Reply::Text(output.into()))
        );
        a.toggle_filter();
        assert_eq!(a.copy(), output);
        a.toggle_filter();
    }

    #[test]
    fn the_exit_follows_the_last_output_in_both_languages() {
        for (status, japanese, english) in [
            (
                "Exit 1",
                "シェルは終了しました（終了コード 1）。KEYS でタブを閉じます。",
                "The shell has exited (exit code 1). Press KEYS to close this tab.",
            ),
            // Windows reports 32 bits without a sign.
            (
                "Exit 3221225786",
                "シェルは終了しました（終了コード 3221225786）。KEYS でタブを閉じます。",
                "The shell has exited (exit code 3221225786). Press KEYS to close this tab.",
            ),
            (
                "Exit 0",
                "シェルは終了しました。KEYS でタブを閉じます。",
                "The shell has exited. Press KEYS to close this tab.",
            ),
            (
                "Exited",
                "シェルは終了しました。KEYS でタブを閉じます。",
                "The shell has exited. Press KEYS to close this tab.",
            ),
        ] {
            for (language, notice) in [(Choice::English, english), (Choice::Japanese, japanese)] {
                language.apply();
                let mut a = app();
                a.tab_mut().term.resize(100, 20);
                let tx = connect_output(a.tab_mut());
                send(&tx, "one\r\ntwo");
                a.sync_output();
                exit(&tx, status);
                assert!(a.handle_wake());
                assert_eq!(
                    rows(&a.tab().term),
                    ["one", "two", &notice.replace("KEYS", KEYS)]
                );
            }
        }
    }

    #[test]
    fn the_exit_closes_the_running_command_and_stays_out_of_copies() {
        for (status, code) in [
            ("Exit 1", Some(1)),
            ("Exit 0", Some(0)),
            ("Exit 3221225786", Some(0xc000_013a_u32 as i32)),
            ("Exited", None),
        ] {
            for output in ["one\r\ntwo\r\n", "one\r\ntwo"] {
                let mut a = app();
                a.tab_mut().term.resize(100, 20);
                let tx = connect_output(a.tab_mut());
                send(&tx, &format!("{RUN}{output}"));
                a.sync_output();
                exit(&tx, status);
                assert!(a.handle_wake());
                assert_eq!(rows(&a.tab().term).len(), 4, "{status}");
                let block = a.block().unwrap();
                assert!(block.end.is_some(), "{status}");
                assert_eq!(block.status, code, "{status}");
                assert_copies(&mut a, "one\ntwo");
            }
        }
    }

    #[test]
    fn an_exit_at_the_prompt_keeps_the_result_of_the_finished_command() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        send(
            &tx,
            &format!("{RUN}one\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07"),
        );
        a.sync_output();
        exit(&tx, "Exit 1");
        assert!(a.handle_wake());
        assert_eq!(rows(&a.tab().term), ["$ run", "one", "$", &failed()]);
        assert_eq!(a.block().unwrap().status, Some(0));
        assert_copies(&mut a, "one");
    }

    #[test]
    fn an_exit_on_a_cleared_screen_stays_out_of_earlier_commands() {
        let clear = "\x1b[H\x1b[2J";
        for (output, screen, retained) in [
            // Ctrl+L at the next prompt moves the command to scrollback.
            (
                format!("one\r\ntwo\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07{clear}$ "),
                &["$"][..],
                "one\ntwo",
            ),
            // The last command clears the screen itself.
            (clear.into(), &[], ""),
        ] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            send(&tx, &format!("{RUN}{output}"));
            a.sync_output();
            exit(&tx, "Exit 1");
            assert!(a.handle_wake());
            let notice = failed();
            assert_eq!(rows(&a.tab().term), [screen, &[&notice]].concat());
            for part in [Part::Command, Part::Output, Part::Both] {
                let copied = a.copy_part(part);
                assert!(!copied.contains("シェル"), "{part:?}: {copied}");
            }
            assert_eq!(
                execute(&mut a, b"Read", Arguments::default()),
                Ok(Reply::Text(retained.to_owned()))
            );
        }
    }

    #[test]
    fn an_exit_inside_a_full_screen_app_or_a_held_frame_is_visible() {
        for (output, expected) in [
            (
                "one\r\n\x1b[?1049h\x1b[2J\x1b[3;5r\x1b[?6h\x1b[?7l\x1b[44;1mfull screen",
                &["$ run", "one"][..],
            ),
            (
                "one\r\n\x1b[?2026h\x1b[31mtwo",
                &["$ run", "one", "two"][..],
            ),
        ] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            send(&tx, &format!("{RUN}{output}"));
            assert!(a.handle_wake());
            let mut damage = OutputDamage::default();
            damage.presented(&mut a, 1.);
            exit(&tx, "Exit 1");
            assert!(a.handle_wake());
            // The whole window, with the status bar and the lines of the commands.
            assert!(damage.rows(&a, 1.).is_none());
            assert!(!a.holding_frame());
            let term = &a.tab().term;
            assert!(!term.alternate_screen());
            let mut lines = expected.to_vec();
            let notice = failed();
            lines.push(&notice);
            assert_eq!(rows(term), lines);
            let ink = term.style_of(term.row_cells(expected.len())[0]);
            let plain = Style {
                fg: ink.fg,
                ..Default::default()
            };
            assert_eq!(ink, plain);
            assert_eq!(
                term.palette().resolve(ink.fg, 0),
                a.appearance.selected.muted
            );
            assert_copies(&mut a, &expected[1..].join("\n"));
        }
    }

    #[test]
    fn an_exit_in_the_background_shows_when_its_tab_is_selected() {
        let mut a = app();
        let tx = connect_output(&mut a.spaces[0].tabs[0]);
        send(&tx, &format!("{RUN}one"));
        assert!(a.handle_wake());
        exit(&tx, "Exit 1");
        assert!(!a.handle_wake());
        a.select_tab(0);
        assert_eq!(rows(&a.tab().term), ["$ run", "one", &failed()]);
        assert_eq!(a.block().unwrap().status, Some(1));
        assert_copies(&mut a, "one");
    }

    #[test]
    fn an_exit_leaves_the_reading_position_and_an_open_filter_alone() {
        let lines: Vec<_> = (0..60).map(|i| format!("line {i}")).collect();
        for back in [3, 30] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            send(&tx, &format!("{RUN}{}", lines.join("\r\n")));
            assert!(a.handle_wake());
            a.scroll(false, back);
            let top = a.tab().history.rows[0].line;
            let mut damage = OutputDamage::default();
            damage.presented(&mut a, 1.);
            exit(&tx, "Exit 1");
            assert!(a.handle_wake());
            assert!(damage.rows(&a, 1.).is_none());
            assert_eq!(a.tab().history.rows[0].line, top);
            a.scroll(false, -i32::MAX);
            assert_eq!(rows(&a.tab().term).last(), Some(&failed()));
            assert_copies(&mut a, &lines.join("\n"));
        }
        for tab in [0, 1] {
            let mut a = app();
            a.select_tab(tab);
            let tx = connect_output(a.tab_mut());
            send(&tx, &format!("{RUN}{}", lines.join("\r\n")));
            assert!(a.handle_wake());
            a.toggle_filter();
            a.select_tab(1);
            exit(&tx, "Exit 1");
            assert_eq!(a.handle_wake(), tab == 1);
            a.select_tab(tab);
            assert_eq!(a.tab().filter.as_ref().unwrap().total(), lines.len());
            assert_eq!(a.copy(), lines.join("\n"));
        }
    }

    #[test]
    fn an_exit_wraps_at_the_bottom_of_a_narrow_terminal() {
        let mut a = app();
        a.tab_mut().term = Terminal::new(20, 6, Default::default());
        let tx = connect_output(a.tab_mut());
        send(&tx, &format!("{RUN}{}", "line\r\n".repeat(6)));
        a.sync_output();
        exit(&tx, "Exit 1");
        assert!(a.handle_wake());
        let term = &mut a.tab_mut().term;
        let last = term.end_line_id() - 1;
        assert_eq!(term.logical_line_text(last), Some(failed()));
        assert!(term.row_text(5).ends_with('。'));
        assert_eq!(term.row_text(1), "line");
        assert_copies(&mut a, &["line"; 6].join("\n"));
    }

    #[test]
    fn a_shell_that_cannot_start_gives_the_reason() {
        let reason = "The system cannot find the file specified.\r\n(os error 2)";
        let mut a = app();
        a.tab_mut().term.resize(160, 20);
        let tx = connect_output(a.tab_mut());
        exit(&tx, reason);
        assert!(a.handle_wake());
        assert_eq!(
            rows(&a.tab().term),
            [format!(
                "シェルを利用できません。{KEYS} でタブを閉じます。理由: The system cannot find the file specified.  (os error 2)"
            )]
        );
        assert_eq!(a.tab().status.as_deref(), Some(reason));
    }

    #[test]
    fn an_ended_tab_sends_neither_input_nor_replies() {
        let mut a = app();
        let (input, keys) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        a.tab_mut().shell = Some(Shell::mock(input, output));
        a.set_focused(true);
        a.select_tab(1);
        // Focus and pointer reports, bracketed paste and half of a query.
        send(&tx, "\x1b[?1003;1004;1006;2004h\x1b[6");
        a.sync_output();
        exit(&tx, "Exit 1");
        assert!(a.handle_wake());
        let (x, y) = (a.left() + PAD + 1, TOP + 1);
        a.write("x");
        a.paste("y");
        assert!(!a.mouse_down(x, y, MouseButton::Left, MouseModifiers::default()));
        a.set_focused(false);
        a.set_focused(true);
        assert!(matches!(keys.try_recv(), Err(TryRecvError::Disconnected)));
        assert_eq!(rows(&a.tab().term), [failed()]);
    }
}
