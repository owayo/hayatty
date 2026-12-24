//! テスト実行ファイル自身をコンソールの子にして、ConPTY が渡した入力を調べる。同梱版は
//! `HAYATTY_CONPTY_DIR` で場所を指定したときに、OS 標準と同じ内容で確かめる。
use super::*;
use crate::app::{App, KeyModifiers, PasteResult, TerminalKey, tests::app};
use hayatty_pty::{
    EnvPlan, ReaderEvent, Session, SessionOptions, command_line,
    console::{Std, std_handle},
};
use std::time::{Duration, Instant};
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
    let mut env = EnvPlan::product();
    env.set.push((CHILD_MODE.into(), mode.to_string()));
    for backend in backends() {
        let session = Session::start(&SessionOptions::new(&backend, &command, &env)).unwrap();
        send_through(session, backend.name(), mode, answers, &input);
    }
}

fn send_through(
    session: Session,
    backend: &str,
    mode: u32,
    answers: &[bool],
    input: impl Fn(&mut App),
) {
    let mut out = Vec::new();
    let start = Instant::now();
    while !out.windows(READY.len()).any(|s| s == READY) {
        let Some(ReaderEvent::Data { bytes, .. }) =
            session.recv(Duration::from_secs(30).saturating_sub(start.elapsed()))
        else {
            panic!("child not ready: {:?}", String::from_utf8_lossy(&out));
        };
        out.extend_from_slice(&bytes);
    }
    let (tx, rx) = mpsc::channel();
    let mut a = app();
    let (output, events) = mpsc::sync_channel(OUTPUT_SLOTS);
    let (wake, wakes) = mpsc::channel();
    let sink = Sink {
        output,
        wake: Arc::new(move || {
            let _ = wake.send(());
        }),
    };
    let mut shell = Shell::mock(tx, events);
    let ready = InputEvent::new().unwrap();
    shell.ready = Some(ready.clone());
    a.spaces[0].tabs[1].shell = Some(shell);
    input(&mut a);
    let worker = std::thread::spawn(move || {
        for event in rx.try_iter() {
            match event {
                Input::Write(bytes) => write_conpty_input(&session, &bytes).unwrap(),
                Input::Paste(bytes) => ready.paste(&sink, &session, &bytes).unwrap(),
                Input::PasteImage(keys) => ready.paste_image(&session, &keys).unwrap(),
                _ => panic!("unexpected input"),
            }
        }
        session
    });
    let mut answers = answers.iter();
    loop {
        match wakes.recv_timeout(Duration::from_secs(15)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("paste timed out"),
        }
        a.handle_wake();
        if let Some(pending) = a.take_paste_confirmation()
            && *answers.next().expect("unexpected confirmation")
        {
            pending.accept(&mut a);
        }
    }
    assert!(answers.next().is_none());
    let session = worker.join().unwrap();
    session.write(b"x").unwrap();
    let result = session.finish(Duration::from_secs(30)).unwrap();
    for (_, bytes) in result.tail {
        out.extend_from_slice(&bytes);
    }
    assert_eq!(
        result.exit_code,
        Some(0),
        "{backend} mode {mode:#x}: {:?}",
        String::from_utf8_lossy(&out)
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
fn a_pending_probe_does_not_block_another_tab_or_send_to_it() {
    let mut a = app();
    let (input, commands) = mpsc::channel();
    let (output, events) = mpsc::sync_channel(OUTPUT_SLOTS);
    let ready = InputEvent::new().unwrap();
    let mut shell = Shell::mock(input, events);
    shell.ready = Some(ready.clone());
    a.spaces[0].tabs[1].shell = Some(shell);
    a.spaces[0].tabs[1].term.feed(b"\x1b[?2004h");
    let (keys, written) = mpsc::channel();
    a.spaces[0].tabs[0].shell = Some(Shell::mock(keys, mpsc::channel().1));

    let (started, probing) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let (wake, events) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let sink = Sink {
            output,
            wake: Arc::new(move || wake.send(()).unwrap()),
        };
        let Input::Paste(bytes) = commands.recv_timeout(Duration::from_secs(10)).unwrap() else {
            panic!()
        };
        let result = ready.checked_paste(&sink, &bytes, || {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            true
        });
        assert!(result.is_none());
        let Input::Write(key) = commands.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(key.as_slice(), b"K");
    });
    assert!(matches!(a.paste("A\nB"), PasteResult::Done));
    probing.recv_timeout(Duration::from_secs(10)).unwrap();
    a.write("K");
    a.select_tab(0);
    const TEXT: &str = "\u{65e5}\u{672c}"; // 日本
    a.write(TEXT);
    let Input::Write(bytes) = written.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(bytes.as_slice(), TEXT.as_bytes());
    resume.send(()).unwrap();
    events.recv_timeout(Duration::from_secs(10)).unwrap();
    a.sync_output();
    assert!(a.take_paste_confirmation().is_none());
    worker.join().unwrap();
    assert!(written.try_recv().is_err());
}

#[test]
fn a_mode_change_or_close_during_confirmation_cancels_the_paste() {
    for close in [true, false] {
        let (input, _rx) = mpsc::channel();
        let (output, events) = mpsc::sync_channel(1);
        let mut shell = Shell::mock(input, events);
        let ready = InputEvent::new().unwrap();
        shell.ready = Some(ready.clone());
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let sink = Sink {
                output,
                wake: Arc::new(|| {}),
            };
            let mut enabled = false;
            let result = ready.checked_paste(&sink, b"\x1b[200~A\rB\x1b[201~", || {
                std::mem::replace(&mut enabled, true)
            });
            done.send(result.is_none()).unwrap();
        });
        let Output::ReviewPaste(review) = shell.recv_output(Duration::from_secs(10)).unwrap()
        else {
            panic!()
        };
        assert!(review.confirm);
        if close {
            drop(shell);
        } else {
            review.reply.send(()).unwrap();
        }
        assert!(finished.recv_timeout(Duration::from_secs(5)).unwrap());
        drop(review);
        worker.join().unwrap();
    }
}
