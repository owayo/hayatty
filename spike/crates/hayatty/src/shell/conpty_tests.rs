//! テスト実行ファイル自身をコンソールの子にして、ConPTY が渡した入力を調べる。
use super::*;
use crate::app::{App, KeyModifiers, TerminalKey, tests::app};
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
    a.spaces[0].tabs[1].shell = Some(Shell::mock(tx, mpsc::channel().1));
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
