//! テスト実行ファイル自身をコンソールの子にして、ConPTY が渡した入力を調べる。同梱版は
//! `HAYATTY_CONPTY_DIR` で場所を指定したときに、OS 標準と同じ内容で確かめる。
use super::*;
use crate::app::{App, KeyModifiers, Part, PasteResult, TerminalKey, tests::app};
use hayatty_pty::{
    command_line,
    console::{Std, std_handle},
};
use std::time::Duration;
use windows_sys::Win32::{System::Console::*, UI::Input::KeyboardAndMouse::VK_LEFT};

#[path = "../../../hayatty-pty/tests/common/mod.rs"]
mod common;
pub(super) use common::backends;

const CHILD_MODE: &str = "HAYATTY_TEST_CONSOLE_INPUT";
const READY: &[u8] = b"INPUT_READY";

fn receive(mode: u32) -> Vec<u8> {
    std_handle(Std::In).unwrap().set_console_mode(mode).unwrap();
    let output = std_handle(Std::Out).unwrap();
    output
        .set_console_mode(
            ENABLE_PROCESSED_OUTPUT
                | ENABLE_WRAP_AT_EOL_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        )
        .unwrap();
    output.write_all(READY).unwrap();
    let mut bytes = Vec::new();
    let mut records = [INPUT_RECORD::default(); 64];
    loop {
        let mut n = 0;
        // SAFETY: この子の標準入力から配列の容量までを読み取る。親が実行時間を制限する。
        assert_ne!(
            unsafe {
                ReadConsoleInputW(
                    GetStdHandle(STD_INPUT_HANDLE),
                    records.as_mut_ptr(),
                    records.len() as u32,
                    &mut n,
                )
            },
            0
        );
        for event in &records[..n as usize] {
            if u32::from(event.EventType) != KEY_EVENT {
                continue;
            }
            // SAFETY: KEY_EVENT の Unicode 入力だけを読む。
            let (key, ch) =
                unsafe { (event.Event.KeyEvent, event.Event.KeyEvent.uChar.UnicodeChar) };
            if key.bKeyDown == 0 {
                continue;
            }
            if key.wVirtualKeyCode == VK_LEFT && key.dwControlKeyState & SHIFT_PRESSED != 0 {
                bytes.extend_from_slice(b"<shift-left>");
            } else if ch != 0 {
                let b = u8::try_from(ch).unwrap();
                if b == b'x' {
                    return bytes;
                }
                bytes.push(b);
            }
        }
    }
}

fn send(test: &str, mode: u32, input: impl Fn(&mut App)) {
    send_with_answers(test, mode, &[], input);
}

fn send_with_answers(test: &str, mode: u32, answers: &[bool], input: impl Fn(&mut App)) {
    send_to(
        &std::env::current_exe().unwrap(),
        test,
        mode,
        answers,
        input,
    );
}

fn send_to(
    exe: &std::path::Path,
    test: &str,
    mode: u32,
    answers: &[bool],
    input: impl Fn(&mut App),
) {
    let command = command_line(&[exe.to_str().unwrap(), "--exact", test, "--nocapture"]);
    for backend in backends() {
        send_through(&backend, &command, mode, answers, &input);
    }
}

fn send_through(
    backend: &hayatty_pty::Backend,
    command: &str,
    mode: u32,
    answers: &[bool],
    input: impl Fn(&mut App),
) {
    let (wake, wakes) = mpsc::channel();
    let shell = Shell::command(
        backend,
        command.into(),
        &[(CHILD_MODE, mode.to_string())],
        120,
        Arc::new(move || {
            let _ = wake.send(());
        }),
    );
    let mut out = Vec::new();
    while !out.windows(READY.len()).any(|s| s == READY) {
        let Ok(Output::Data(bytes)) = shell.recv_output(Duration::from_secs(30)) else {
            panic!("child not ready: {:?}", String::from_utf8_lossy(&out));
        };
        out.extend_from_slice(bytes.as_slice());
    }
    let mut a = app();
    a.spaces[0].tabs[1].shell = Some(shell);
    input(&mut a);
    // The child returns on this key. It waits in line behind an unanswered paste.
    a.spaces[0].tabs[1].send(Input::Write(PtyBytes::copy(b"x")));
    let mut answers = answers.iter();
    while a.spaces[0].tabs[1].status.is_none() {
        wakes
            .recv_timeout(Duration::from_secs(15))
            .expect("the child ends");
        a.handle_wake();
        if let Some(pending) = a.take_paste_confirmation()
            && *answers.next().expect("unexpected confirmation")
        {
            pending.accept(&mut a);
        }
    }
    assert!(answers.next().is_none());
    let tab = &a.spaces[0].tabs[1];
    let screen: Vec<_> = (0..tab.term.rows()).map(|r| tab.term.row_text(r)).collect();
    assert_eq!(
        tab.status.as_deref(),
        Some("Exit 0"),
        "{} mode {mode:#x}: {}",
        backend.name(),
        screen.join("\n")
    );
}

#[test]
fn palette_replies_reach_the_console_with_both_terminators() {
    const REPLIES: &[u8] =
        b"\x1b]4;1;rgb:ffff/7373/7f7f\x1b\\\x1b]4;1;rgb:ffff/7373/7f7f\x07\x1b[?997;2n";
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        assert_eq!(receive(mode.parse().unwrap()), REPLIES);
        return;
    }
    send(
        "shell::conpty_tests::palette_replies_reach_the_console_with_both_terminators",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        |a| {
            a.spaces[0].tabs[1]
                .shell
                .as_ref()
                .unwrap()
                .send_reply(REPLIES.to_vec())
        },
    );
}

#[test]
fn extended_keys_reach_the_console() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let mode = mode.parse().unwrap();
        let bytes = receive(mode);
        let arrow = if mode == 0 {
            b"<shift-left>".as_slice()
        } else {
            b"\x1b[1;2D"
        };
        assert_eq!(
            bytes,
            [
                b"\x1b[13;2u\x1b[105;5u\x1b[99;5u\x1b[57376u\r".as_slice(),
                arrow,
                b"\x1b[27;2;13~\x1b[27;2;13~\x1b[27;5;105~"
            ]
            .concat()
        );
        return;
    }
    for mode in [0, ENABLE_VIRTUAL_TERMINAL_INPUT] {
        send(
            "shell::conpty_tests::extended_keys_reach_the_console",
            mode,
            |a| {
                let shift = KeyModifiers {
                    shift: true,
                    ..Default::default()
                };
                let ctrl = KeyModifiers {
                    ctrl: true,
                    ..Default::default()
                };
                a.spaces[0].tabs[1].term.feed(b"\x1b[>1u");
                a.send_key(TerminalKey::Enter, shift);
                a.send_key(TerminalKey::Character('i'), ctrl);
                a.send_key(TerminalKey::Character('c'), ctrl);
                a.send_key(TerminalKey::Function(13), Default::default());
                a.send_key(TerminalKey::Enter, Default::default());
                a.send_key(TerminalKey::Cursor('D'), shift);
                a.spaces[0].tabs[1].term.feed(b"\x1b[<u\x1b[>4;1m");
                a.send_key(TerminalKey::Enter, shift);
                a.spaces[0].tabs[1].term.feed(b"\x1b[>4;2m");
                a.send_key(TerminalKey::Enter, shift);
                a.send_key(TerminalKey::Character('i'), ctrl);
            },
        );
    }
}

#[test]
fn paste_checks_the_receiving_console() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let mode = mode.parse().unwrap();
        let bytes = receive(mode);
        if mode == 0 {
            assert_eq!(bytes, b"CA\rBK");
        } else {
            assert_eq!(bytes, b"\x1b[200~C\r\x1b[201~\x1b[200~A\rB\x1b[201~K");
        }
        return;
    }
    for mode in [0, ENABLE_VIRTUAL_TERMINAL_INPUT] {
        send_with_answers(
            "shell::conpty_tests::paste_checks_the_receiving_console",
            mode,
            if mode == 0 { &[false, true] } else { &[] },
            |a| {
                a.spaces[0].tabs[1].term.feed(b"\x1b[?2004h");
                assert!(matches!(a.paste("C\r\n"), PasteResult::Done));
                if mode == 0 {
                    assert!(matches!(a.paste("D\nE"), PasteResult::Done));
                }
                assert!(matches!(a.paste("A\r\nB"), PasteResult::Done));
                a.write("K");
            },
        );
    }
}

#[test]
fn an_image_is_offered_with_the_key_that_the_running_app_reads() {
    const TEST: &str =
        "shell::conpty_tests::an_image_is_offered_with_the_key_that_the_running_app_reads";
    let exe = std::env::current_exe().unwrap();
    if std::env::var_os(CHILD_MODE).is_some() {
        let claude = exe.file_name().unwrap() == "Claude.exe";
        // 後から打ったキーは、相手を確かめている間もキーを追い越さない。
        let expected: &[u8] = if claude { b"\x1bvK" } else { b"\x16K" };
        assert_eq!(receive(ENABLE_VIRTUAL_TERMINAL_INPUT), expected);
        return;
    }
    let dir = std::env::temp_dir().join(format!("hayatty-image-key-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let claude = dir.join("Claude.exe");
    if std::fs::hard_link(&exe, &claude).is_err() {
        std::fs::copy(&exe, &claude).unwrap();
    }
    for exe in [&exe, &claude] {
        send_to(exe, TEST, ENABLE_VIRTUAL_TERMINAL_INPUT, &[], |a| {
            assert!(!a.paste_image());
            a.spaces[0].tabs[1].term.feed(b"\x1b[?2004h");
            assert!(a.paste_image());
            a.write("K");
        });
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_exit_is_shown_below_the_output_of_a_console() {
    const TEST: &str = "shell::conpty_tests::the_exit_is_shown_below_the_output_of_a_console";
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let out = std_handle(Std::Out).unwrap();
        out.set_console_mode(ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING)
            .unwrap();
        out.write_all(b"\x1b]133;A\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo")
            .unwrap();
        if mode == "full screen" {
            out.write_all(b"\r\n\x1b[?1049h\x1b[2J\x1b[3;5r\x1b[4;2Hhidden")
                .unwrap();
        }
        std::process::exit(3);
    }
    crate::language::Choice::English.apply();
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        for mode in ["line", "full screen"] {
            let (wake, wakes) = mpsc::channel();
            let mut a = app();
            a.tab_mut().term.resize(100, 20);
            a.tab_mut().shell = Some(Shell::command(
                &backend,
                command.clone(),
                &[(CHILD_MODE, mode.into())],
                100,
                Arc::new(move || {
                    let _ = wake.send(());
                }),
            ));
            while a.tab().status.is_none() {
                wakes
                    .recv_timeout(Duration::from_secs(15))
                    .expect("the child ends");
                a.sync_output();
            }
            let term = &a.tab().term;
            let rows = (0..term.rows()).map(|row| term.row_text(row));
            // The first line names the running test.
            let rows: Vec<_> = rows.filter(|row| !row.is_empty()).skip(1).collect();
            let context = format!("{} {mode}: {rows:?}", backend.name());
            let exit = "The shell has exited (exit code 3). Press Ctrl+Shift+W to close this tab.";
            assert_eq!(rows, ["> run", "one", "two", exit], "{context}");
            assert_eq!(a.block().unwrap().status, Some(3), "{context}");
            assert_eq!(a.copy_part(Part::Output), "one\ntwo", "{context}");
        }
    }
    crate::language::Choice::Japanese.apply();
}

#[test]
fn a_paste_is_dropped_if_another_tab_is_selected_before_the_check_ends() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        assert_eq!(receive(mode.parse().unwrap()), b"K");
        return;
    }
    let (keys, written) = mpsc::channel();
    send(
        "shell::conpty_tests::a_paste_is_dropped_if_another_tab_is_selected_before_the_check_ends",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        |a| {
            a.spaces[0].tabs[1].term.feed(b"\x1b[?2004h");
            a.spaces[0].tabs[0].shell = Some(Shell::mock(keys.clone(), mpsc::channel().1));
            assert!(matches!(a.paste("A\nB"), PasteResult::Done));
            a.write("K");
            a.select_tab(0);
            const TEXT: &str = "\u{65e5}\u{672c}"; // 日本
            a.write(TEXT);
            let Input::Write(bytes) = written.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(bytes.as_slice(), TEXT.as_bytes());
        },
    );
    assert!(written.try_recv().is_err());
}
