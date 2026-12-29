//! テスト実行ファイル自身をコンソールの子にして、ConPTY が渡した入力を調べる。同梱版は
//! `HAYATTY_CONPTY_DIR` で場所を指定したときに、OS 標準と同じ内容で確かめる。
use super::*;
use crate::app::{
    App, KeyModifiers, Part, PasteResult, TerminalKey,
    tests::{app, grid},
};
use hayatty_pty::{
    command_line,
    console::{Std, set_code_pages, std_handle},
};
use std::time::Duration;
use windows_sys::Win32::{System::Console::*, UI::Input::KeyboardAndMouse::VK_LEFT};

#[path = "../../../hayatty-pty/tests/common/mod.rs"]
mod common;
pub(crate) use common::backends;

pub(crate) const CHILD_MODE: &str = "HAYATTY_TEST_CONSOLE_INPUT";
const READY: &[u8] = b"INPUT_READY";
const OUTPUT_MODE: u32 =
    ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;

/// 子が受け取ったキーを、押された順に渡す。`each` が真を返したら終わる。
fn read_keys(mode: u32, mut each: impl FnMut(&KEY_EVENT_RECORD, u16) -> bool) {
    std_handle(Std::In).unwrap().set_console_mode(mode).unwrap();
    let output = std_handle(Std::Out).unwrap();
    output.set_console_mode(OUTPUT_MODE).unwrap();
    output.write_all(READY).unwrap();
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
            if key.bKeyDown != 0 && each(&key, ch) {
                return;
            }
        }
    }
}

fn receive(mode: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    read_keys(mode, |key, ch| {
        if key.wVirtualKeyCode == VK_LEFT && key.dwControlKeyState & SHIFT_PRESSED != 0 {
            bytes.extend_from_slice(b"<shift-left>");
        } else if ch != 0 {
            let b = u8::try_from(ch).unwrap();
            if b == b'x' {
                return true;
            }
            bytes.push(b);
        }
        false
    });
    bytes
}

/// 受け取ったキーを 1 つずつ画面に書く。親は、次のキーを送る前に届いたことを確かめられる。
pub(crate) fn echo_keys(mode: u32) {
    read_keys(mode, |key, ch| {
        // Ctrl などの修飾キーだけのイベントは、ConPTY の版によって有無が違う。
        if ch == 0 {
            return false;
        }
        let held = |keys: u32| key.dwControlKeyState & keys != 0;
        let alt = if held(LEFT_ALT_PRESSED) { "+alt" } else { "" };
        let ctrl = if held(LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) {
            "+ctrl"
        } else {
            ""
        };
        let text = format!("<{ch:02x}{alt}{ctrl}>");
        std_handle(Std::Out)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        ch == u16::from(b'x')
    });
}

/// この実行ファイルのテスト `test` をコンソールの子として始め、入力を読み始めるまで待つ。
pub(crate) fn start(backend: &hayatty_pty::Backend, command: &str, mode: u32, wake: Wake) -> Shell {
    let shell = Shell::command(
        backend,
        command.into(),
        &[(CHILD_MODE, mode.to_string())],
        120,
        wake,
    );
    let mut out = Vec::new();
    while !out.windows(READY.len()).any(|s| s == READY) {
        let Ok(Output::Data(bytes)) = shell.recv_output(Duration::from_secs(30)) else {
            panic!("child not ready: {:?}", String::from_utf8_lossy(&out));
        };
        out.extend_from_slice(bytes.as_slice());
    }
    // 同梱版の起動時の DA1 に先に答える。読み捨てると、次に子が求めた応答を
    // ConPTY が受け取ってしまう。試験で使う画面に起動時の表示は残さない。
    hayatty_vt::Terminal::new(120, 24, Default::default())
        .feed_with_reply_bytes(&out, |bytes| shell.send_reply(bytes));
    shell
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
    let wake = Arc::new(move || {
        let _ = wake.send(());
    });
    let mut a = app();
    a.spaces[0].tabs[1].shell = Some(start(backend, command, mode, wake));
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
fn conemu_directory_reports_forwarded_by_the_console() {
    const TEST: &str = "shell::conpty_tests::conemu_directory_reports_forwarded_by_the_console";
    const PATH: &str = "C:\\demo\\\u{65e5}\u{672c} \u{8a9e}";
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        assert_eq!(set_code_pages(65001, 65001), (true, true));
        let out = std_handle(Std::Out).unwrap();
        out.set_console_mode(OUTPUT_MODE).unwrap();
        let end = if mode == "BEL" { "\x07" } else { "\x1b\\" };
        let text = format!("\x1b]9;9;{PATH}{end}\x1b]9;4;1;42{end}\x1b]9;Done{end}sent\r\n");
        out.write_all(text.as_bytes()).unwrap();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        for end in ["BEL", "ST"] {
            let shell = Shell::command(
                &backend,
                command.clone(),
                &[(CHILD_MODE, end.into())],
                120,
                Arc::new(|| {}),
            );
            let mut term = hayatty_vt::Terminal::new(120, 24, Default::default());
            let mut raw = Vec::new();
            loop {
                match shell.recv_output(Duration::from_secs(30)).unwrap() {
                    Output::Data(bytes) => {
                        raw.extend_from_slice(bytes.as_slice());
                        term.feed_with_reply_bytes(bytes.as_slice(), |reply| {
                            shell.send_reply(reply)
                        });
                    }
                    Output::End(status) => {
                        assert_eq!(status, "Exit 0");
                        break;
                    }
                    _ => panic!("unexpected event"),
                }
            }
            // ConPTY versions can consume individual sequences or change the terminator.
            let text = String::from_utf8_lossy(&raw);
            assert!(text.contains("sent"));
            let cwd = text.contains("\x1b]9;9;");
            let progress = text.contains("\x1b]9;4;");
            let notice = text.contains("\x1b]9;Done");
            eprintln!(
                "{} {end} OSC 9;9={cwd} 9;4={progress} 9={notice}",
                backend.name()
            );
            assert_eq!(
                term.directory_report().map(|r| r.path()),
                cwd.then_some(PATH)
            );
            assert_eq!(
                term.progress(),
                progress.then_some(hayatty_vt::Progress::Running(42))
            );
            assert_eq!(
                term.take_notification().as_ref().map(|n| n.body.as_str()),
                notice.then_some("Done")
            );
        }
    }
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
                .send_reply(PtyBytes::copy(REPLIES))
        },
    );
}

#[test]
fn osc21_replies_reach_the_console() {
    // 子の OSC を ConPTY が転送するかとは独立に、コアから子への経路を確かめる。
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        assert_eq!(
            receive(mode.parse().unwrap()),
            b"\x1b]21;2=rgb:aa/bb/cc;cursor=rgb:11/22/33\x07\x1b]21;2=rgb:aa/bb/cc\x1b\\"
        );
        return;
    }
    send(
        "shell::conpty_tests::osc21_replies_reach_the_console",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        |a| {
            let tab = &mut a.spaces[0].tabs[1];
            let shell = tab.shell.as_ref().unwrap();
            tab.term.feed_with_reply_bytes(
                b"\x1b]21;2=#abc;cursor=#123;2=?;cursor=?\x07\x1b]21;2=?\x1b\\",
                |bytes| shell.send_reply(bytes),
            );
        },
    );
}

#[test]
fn decbkm_backspace_reaches_the_console() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let bytes = receive(mode.parse().unwrap());
        // ConPTY 自身の文字変換と区別するため、同じ子で BS・DEL を直接送った結果と比べる。
        assert_eq!(bytes.len(), 4, "{bytes:?}");
        assert_eq!(bytes[..2], bytes[2..]);
        return;
    }
    send(
        "shell::conpty_tests::decbkm_backspace_reaches_the_console",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        |a| {
            a.tab().send(Input::Write(PtyBytes::copy(b"\x08\x7f")));
            a.tab_mut().term.feed(b"\x1b[?67h");
            a.send_key(TerminalKey::Backspace, Default::default());
            a.send_key(
                TerminalKey::Backspace,
                KeyModifiers {
                    ctrl: true,
                    ..Default::default()
                },
            );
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

/// 受け取ったキーを書き返す子（`echo_keys`）を持つタブ。
struct Echo {
    app: App,
    wakes: mpsc::Receiver<()>,
    /// 調べ終えた文字数。
    seen: usize,
    name: String,
}

impl Echo {
    fn new(backend: &hayatty_pty::Backend, command: &str, mode: u32) -> Self {
        let (wake, wakes) = mpsc::channel();
        let wake = Arc::new(move || {
            let _ = wake.send(());
        });
        let mut app = app();
        // 子のコンソールと同じ大きさと、同じカーソルの位置から始める。
        app.tab_mut().term.resize(120, 40);
        app.tab_mut().term.feed(READY);
        app.tab_mut().shell = Some(start(backend, command, mode, wake));
        Self {
            app,
            wakes,
            seen: READY.len(),
            name: format!("{} mode {mode:#x}", backend.name()),
        }
    }

    /// 前に調べた後に書き返されたものが `done` を満たすまで待つ。
    fn wait(&mut self, step: &str, done: impl Fn(&str) -> bool) -> String {
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            self.app.sync_output();
            let term = &self.app.tab().term;
            let text: String = (0..term.rows()).map(|row| term.row_text(row)).collect();
            let new = &text[self.seen..];
            if done(new) {
                self.seen = text.len();
                return new.to_owned();
            }
            let late = std::time::Instant::now() >= limit;
            assert!(!late, "{}, {step}: only {new:?} arrived", self.name);
            let _ = self.wakes.recv_timeout(Duration::from_millis(50));
        }
    }

    /// `last` で終わる列を読み飛ばす。
    fn skip(&mut self, step: &str, last: &str) {
        self.wait(step, |new| new.contains(last) && new.ends_with('>'));
    }

    /// 次のキーを送らなくても `expected` だけが届く。
    fn expect(&mut self, step: &str, expected: &str) {
        let new = self.wait(step, |new| new == expected || !expected.starts_with(new));
        assert_eq!(new, expected, "{}, {step}", self.name);
    }
}

/// 拡張キーと OSC 4 の返事には、win32-input-mode の列が入る。それを受け取った後の ConPTY でも、
/// Esc と Alt の組は、次のキーを待たずに 1 回だけ届く。
#[test]
fn escape_and_alt_arrive_at_once_after_extended_keys() {
    const TEST: &str = "shell::conpty_tests::escape_and_alt_arrive_at_once_after_extended_keys";
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return echo_keys(mode.parse().unwrap());
    }
    let mods = |shift, alt, ctrl| KeyModifiers { shift, alt, ctrl };
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        for mode in [0, ENABLE_VIRTUAL_TERMINAL_INPUT] {
            let mut echo = Echo::new(&backend, &command, mode);
            for step in ["start", "Shift + Enter", "OSC 4 reply", "modifyOtherKeys"] {
                let tab = echo.app.tab_mut();
                match step {
                    // Claude Code などが使う Kitty のキー入力。終えたら元に戻す。
                    "Shift + Enter" => {
                        tab.term.feed(b"\x1b[>1u");
                        echo.app
                            .send_key(TerminalKey::Enter, mods(true, false, false));
                        echo.app.tab_mut().term.feed(b"\x1b[<u");
                        echo.skip(step, "<75");
                    }
                    "OSC 4 reply" => {
                        let shell = tab.shell.as_ref().unwrap();
                        shell.send_reply(PtyBytes::copy(b"\x1b]4;1;rgb:ffff/7373/7f7f\x07"));
                        echo.skip(step, "<07");
                    }
                    // Vim などが使う。この方式の中でも、Esc は 1 バイトの ESC になる。
                    "modifyOtherKeys" => {
                        tab.term.feed(b"\x1b[>4;2m");
                        echo.app
                            .send_key(TerminalKey::Character('i'), mods(false, false, true));
                        echo.skip(step, "<7e");
                    }
                    _ => {}
                }
                echo.app
                    .send_key(TerminalKey::Escape, KeyModifiers::default());
                echo.expect(step, "<1b>");
                echo.app.write("b");
                echo.expect(step, "<62>");
            }
            echo.app.tab_mut().term.feed(b"\x1b[>4;0m");
            for ch in "[]OPX^_".chars() {
                let step = format!("Alt + {ch}");
                echo.app
                    .send_key(TerminalKey::Character(ch), mods(false, true, false));
                let code = u32::from(ch);
                let arrived = match mode {
                    0 => format!("<{code:02x}+alt>"),
                    _ => format!("<1b><{code:02x}>"),
                };
                echo.expect(&step, &arrived);
                echo.app.write("b");
                echo.expect(&step, "<62>");
            }
            echo.app
                .send_key(TerminalKey::Character('['), mods(false, true, true));
            echo.expect("Ctrl + Alt + [", "<1b><1b>");
            echo.app.write("x");
        }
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
fn clearing_the_console_buffer_keeps_the_last_command() {
    const TEST: &str = "shell::conpty_tests::clearing_the_console_buffer_keeps_the_last_command";
    if std::env::var_os(CHILD_MODE).is_some() {
        let out = std_handle(Std::Out).unwrap();
        out.set_console_mode(OUTPUT_MODE).unwrap();
        out.write_all(b"\x1b]133;A\x07$ \x1b]133;B\x07seq old\r\n\x1b]133;C\x07")
            .unwrap();
        out.write_all("old\r\n".repeat(60).as_bytes()).unwrap();
        out.write_all(
            b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07clear; make test\r\n\x1b]133;C\x07",
        )
        .unwrap();
        // Wait until ConPTY has drawn the command before overwriting its cells.
        read_keys(ENABLE_VIRTUAL_TERMINAL_INPUT, |_, ch| ch == u16::from(b'x'));
        let (_, (cols, rows)) = out.cursor_and_size().unwrap();
        let size = cols as u32 * rows as u32;
        let origin = COORD { X: 0, Y: 0 };
        let mut written = 0;
        // SAFETY: The child owns this console. The count is its current buffer size,
        // and written points to a live DWORD for the duration of the call.
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            assert_ne!(
                FillConsoleOutputCharacterW(handle, u16::from(b' '), size, origin, &mut written),
                0
            );
            assert_eq!(written, size);
            assert_ne!(SetConsoleCursorPosition(handle, origin), 0);
        }
        for n in 1..=9 {
            out.write_all(format!("new {n}\r\n").as_bytes()).unwrap();
        }
        out.write_all(b"\x1b]133;D;1\x07\x1b]133;A\x07$ \x1b]133;B\x07")
            .unwrap();
        std::process::exit(0);
    }

    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        let (wake, wakes) = mpsc::channel();
        let mut a = app();
        a.tab_mut().term.resize(80, 40);
        a.tab_mut().shell = Some(Shell::command(
            &backend,
            command.clone(),
            &[(CHILD_MODE, "clear".into())],
            80,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        ));
        let mut ready = false;
        while a.tab().status.is_none() {
            wakes
                .recv_timeout(Duration::from_secs(30))
                .expect("child output");
            a.sync_output();
            let term = &a.tab().term;
            if !ready && (0..term.rows()).any(|row| term.row_text(row).contains("INPUT_READY")) {
                ready = true;
                a.write("x");
            }
        }
        let name = backend.name();
        assert_eq!(a.tab().status.as_deref(), Some("Exit 0"), "{name}");
        assert_eq!(a.block().unwrap().status, Some(1), "{name}");
        assert_eq!(a.copy_part(Part::Command), "$ clear; make test", "{name}");
        let output = a.copy_part(Part::Output);
        let lines: Vec<_> = output.lines().map(str::trim_end).collect();
        let expected: Vec<_> = (1..=9).map(|n| format!("new {n}")).collect();
        assert_eq!(lines, expected, "{name}");
    }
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
fn a_line_longer_than_the_screen_is_kept_when_the_size_changes() {
    const TEST: &str =
        "shell::conpty_tests::a_line_longer_than_the_screen_is_kept_when_the_size_changes";
    const CHILD_LINE_END: &str = "HAYATTY_TEST_LINE_END";
    // Every other number is followed by a wide character, which cannot start in the last column.
    let words: Vec<_> = (0..1200)
        .map(|n| format!("{n:04}{}", ["", "\u{8a9e}"][n % 2])) // 語
        .collect();
    let line = words.join(" ");
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        assert_eq!(set_code_pages(65001, 65001), (true, true));
        let out = std_handle(Std::Out).unwrap();
        out.set_console_mode(OUTPUT_MODE).unwrap();
        let mut text: String = line
            .split_inclusive(' ')
            .enumerate()
            .map(|(n, word)| format!("\x1b[{}m{word}", 31 + n % 6))
            .collect();
        if std::env::var(CHILD_LINE_END).unwrap() == "newline" {
            text += "\r\n";
        }
        // The system ConPTY can send a line break if it draws between two writes at the right edge.
        out.write_all(text.as_bytes()).unwrap();
        receive(mode.parse().unwrap());
        return;
    }
    // The system ConPTY fills the last column with a blank if a wide character did not fit.
    let line = line.replace(' ', "");
    fn text(a: &mut App) -> String {
        let term = &mut a.tab_mut().term;
        let (line, end) = (term.history().first_id(), term.cursor_position());
        let text = term.extract_text(hayatty_vt::TextPos { line, cell: 0 }, end);
        text.replace(' ', "")
    }
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    let backends = backends();
    // The cursor is below the line, or on the last of its rows.
    for (backend, end) in backends
        .iter()
        .flat_map(|backend| [(backend, "newline"), (backend, "open")])
    {
        let (wake, wakes) = mpsc::channel();
        let mut a = app();
        grid(&mut a, 80, 40);
        let mode = ENABLE_VIRTUAL_TERMINAL_INPUT.to_string();
        a.tab_mut().shell = Some(Shell::command(
            backend,
            command.clone(),
            &[(CHILD_MODE, mode), (CHILD_LINE_END, end.into())],
            80,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        ));
        while !text(&mut a).contains("INPUT_READY") {
            wakes
                .recv_timeout(Duration::from_secs(30))
                .expect("the child is ready");
            a.sync_output();
        }
        // The last pair of sizes arrives together.
        for sizes in [
            &[(128, 40)][..],
            &[(80, 50)],
            &[(60, 40)],
            &[(80, 30)],
            &[(80, 10), (128, 40)],
        ] {
            for &(cols, rows) in sizes {
                grid(&mut a, cols, rows);
            }
            // The system ConPTY sends the whole screen again.
            while wakes.recv_timeout(Duration::from_millis(400)).is_ok() {
                a.sync_output();
            }
            let text = text(&mut a);
            let complete = text.contains(&line) && text.matches('\u{8a9e}').count() == 600;
            assert!(complete, "{} {end} {sizes:?}: {text}", backend.name());
        }
        a.write("x");
        while a.tab().status.is_none() {
            wakes
                .recv_timeout(Duration::from_secs(15))
                .expect("the child ends");
            a.sync_output();
        }
    }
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

#[test]
fn visibility_queries_round_trip_through_each_console() {
    const TEST: &str = "shell::conpty_tests::visibility_queries_round_trip_through_each_console";
    if std::env::var_os(CHILD_MODE).is_some() {
        std_handle(Std::In)
            .unwrap()
            .set_console_mode(ENABLE_VIRTUAL_TERMINAL_INPUT)
            .unwrap();
        let out = std_handle(Std::Out).unwrap();
        out.set_console_mode(OUTPUT_MODE).unwrap();
        // OS 標準の ConPTY は DECRQM に自分で答えるため、ここでは表示の照会と購読を試す。
        out.write_all(b"\x1b[?998n\x1b[?2033h").unwrap();
        assert_eq!(
            receive(ENABLE_VIRTUAL_TERMINAL_INPUT),
            b"\x1b[?999;2n\x1b[?999;2n\x1b[?999;1nK"
        );
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let command = command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        let (wake, wakes) = mpsc::channel();
        let mut a = app();
        a.change_visibility(false);
        a.tab_mut().shell = Some(Shell::command(
            &backend,
            command.clone(),
            &[(CHILD_MODE, "visibility".into())],
            100,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        ));
        let mut shown = false;
        while a.tab().status.is_none() {
            wakes
                .recv_timeout(Duration::from_secs(15))
                .unwrap_or_else(|e| panic!("{}: {e}", backend.name()));
            a.sync_output();
            if !shown && a.tab().term.modes().visibility_updates {
                shown = true;
                a.change_visibility(true);
                a.write("Kx");
            }
        }
        assert!(shown, "{}", backend.name());
        assert_eq!(
            a.tab().status.as_deref(),
            Some("Exit 0"),
            "{}",
            backend.name()
        );
    }
}

#[test]
fn program_status_replies_reach_the_console_before_da1() {
    // ConPTY が自分で答える問い合わせと区別するため、ここではコアに直接問い合わせる。
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let bytes = receive(mode.parse().unwrap());
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\\x1b[?62;22c"
        );
        return;
    }
    send(
        "shell::conpty_tests::program_status_replies_reach_the_console_before_da1",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        |a| {
            let tab = &mut a.spaces[0].tabs[1];
            let shell = tab.shell.as_ref().unwrap();
            for b in b"\x1b]7501;?\x1b\\\x1b[c" {
                tab.term
                    .feed_with_reply_bytes(&[*b], |bytes| shell.send_reply(bytes));
            }
        },
    );
}

#[test]
fn pixel_mouse_reports_reach_the_console() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        let received = receive(mode.parse().unwrap());
        assert_eq!(
            String::from_utf8_lossy(&received),
            "\x1b[<0;10;20M\x1b[<32;11;20M\x1b[<0;11;20m"
        );
        return;
    }
    send(
        "shell::conpty_tests::pixel_mouse_reports_reach_the_console",
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        App::send_test_pixel_drag,
    );
}
