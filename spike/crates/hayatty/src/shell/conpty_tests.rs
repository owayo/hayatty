//! テスト実行ファイル自身をコンソールの子にして、ConPTY が渡した入力を調べる。
use super::*;
use crate::app::{App, KeyModifiers, PasteResult, TerminalKey, tests::app};
use hayatty_pty::{
    Backend, EnvPlan, ReaderEvent, Session, SessionOptions, command_line,
    console::{Std, std_handle},
};
use std::time::{Duration, Instant};
use windows_sys::Win32::{System::Console::*, UI::Input::KeyboardAndMouse::VK_LEFT};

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

fn send(test: &str, mode: u32, input: impl FnOnce(&mut App)) {
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", test, "--nocapture"]);
    let mut env = EnvPlan::product();
    env.set.push((CHILD_MODE.into(), mode.to_string()));
    let session = Session::start(&SessionOptions::new(&Backend::Inbox, &command, &env)).unwrap();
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
    let mut shell = Shell::mock(tx, mpsc::channel().1);
    let ready = InputEvent::new().unwrap();
    ready
        .child_pid
        .store(session.child().pid(), std::sync::atomic::Ordering::Relaxed);
    shell.ready = Some(ready);
    a.spaces[0].tabs[1].shell = Some(shell);
    input(&mut a);
    for event in rx.try_iter() {
        let Input::Write(bytes) = event else { panic!() };
        write_conpty_input(&session, &bytes).unwrap();
    }
    session.write(b"x").unwrap();
    let result = session.finish(Duration::from_secs(30)).unwrap();
    for (_, bytes) in result.tail {
        out.extend_from_slice(&bytes);
    }
    assert_eq!(
        result.exit_code,
        Some(0),
        "mode {mode:#x}: {:?}",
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
            assert_eq!(bytes, b"CA\rB");
        } else {
            assert_eq!(bytes, b"\x1b[200~C\r\x1b[201~\x1b[200~A\rB\x1b[201~");
        }
        return;
    }
    for mode in [0, ENABLE_VIRTUAL_TERMINAL_INPUT] {
        send(
            "shell::conpty_tests::paste_checks_the_receiving_console",
            mode,
            |a| {
                a.spaces[0].tabs[1].term.feed(b"\x1b[?2004h");
                assert!(matches!(a.paste("C\r\n"), PasteResult::Done));
                if mode == 0 {
                    // 確認を取り消した操作は、子に何も送らない。
                    assert!(matches!(a.paste("D\nE"), PasteResult::Confirm(_)));
                    let PasteResult::Confirm(pending) = a.paste("A\r\nB") else {
                        panic!()
                    };
                    pending.accept(a);
                } else {
                    // 起動直後などで PID が不明なら、確認を出す。確認中に VT 入力が
                    // 有効だと分かった場合も、保護なしのデータを送らない。
                    let ready = a.tab().shell.as_ref().unwrap().ready.clone().unwrap();
                    let pid = ready
                        .child_pid
                        .swap(0, std::sync::atomic::Ordering::Relaxed);
                    let PasteResult::Confirm(pending) = a.paste("F\nG") else {
                        panic!()
                    };
                    ready
                        .child_pid
                        .store(pid, std::sync::atomic::Ordering::Relaxed);
                    pending.accept(a);
                    assert!(matches!(a.paste("A\r\nB"), PasteResult::Done));
                }
            },
        );
    }
}
