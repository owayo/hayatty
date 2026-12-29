use super::*;
use crate::app::tests::{app, connect_output};
use std::os::windows::process::CommandExt;

#[test]
fn visible_text_includes_scrolled_rows_and_conceals_hidden_cells() {
    let mut app = app();
    let term = &mut app.tab_mut().term;
    term.resize(32, 3);
    term.feed("old\r\nfirst\r\n中e\u{301}\x1b[8mhidden\x1b[m!\r\nlast".as_bytes());
    let text = |app: &App| String::from_utf16(&Screen::read(app).text).unwrap();
    assert_eq!(text(&app), "first\r\n中e\u{301}      !\r\nlast\r\n");
    app.scroll(false, 1);
    assert_eq!(text(&app), "old\r\nfirst\r\n中e\u{301}      !\r\n");
}

#[test]
fn held_output_exposes_only_the_frame_being_shown() {
    use crate::shell::Output;
    let mut app = app();
    let output = connect_output(app.tab_mut());
    app.tab_mut().term.feed(b"shown");
    output
        .send(Output::from_bytes(b"\x1b[?2026h\rhidden"))
        .unwrap();
    app.output_event(false, |_| true);
    assert_eq!(app.tab().term.row_text(0), "hidden");
    assert!(
        String::from_utf16(&Screen::read(&app).text)
            .unwrap()
            .starts_with("shown\r\n")
    );
    output.send(Output::from_bytes(b"\x1b[?2026l")).unwrap();
    app.output_event(false, |_| true);
    assert!(
        String::from_utf16(&Screen::read(&app).text)
            .unwrap()
            .starts_with("hidden\r\n")
    );
}

#[test]
fn composition_covers_cells_without_changing_the_terminal() {
    let mut app = app();
    let _output = connect_output(app.tab_mut());
    let term = &mut app.tab_mut().term;
    term.resize(8, 2);
    term.feed(b"12345678\r\nabcdefgh\x1b[1;7H");
    app.marked = "日本".into();
    assert_eq!(
        String::from_utf16(&Screen::read(&app).text).unwrap(),
        "123456日\r\n本cdefgh\r\n"
    );
    assert_eq!(app.tab().term.row_text(0), "12345678");
}

#[test]
fn uia_client_reads_the_selected_tab_in_a_hidden_window() {
    // This class has no real shell, painting, session saving or focus changes.
    unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_GETOBJECT | TAB_CHANGED => procedure(hwnd, msg, w, l),
                WM_DESTROY => {
                    disconnect(hwnd);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, w, l),
            }
        }
    }

    std::thread::spawn(|| unsafe {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("HayattySyntheticTextProvider"),
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.lpszClassName,
            w!("Synthetic"),
            WS_POPUP,
            0,
            0,
            1000,
            600,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        assert!(!hwnd.is_null());
        let mut app = app();
        app.tab_mut().custom_name = Some("First".into());
        app.tab_mut()
            .term
            .feed("visible 日本\r\nline two".as_bytes());
        app.spaces[0].tabs[0].custom_name = Some("Second".into());
        app.spaces[0].tabs[0].term.feed(b"switched");
        STATE.with(|slot| {
            *slot.borrow_mut() = Some(State {
                native_caret: None,
                app,
                double_click: None,
                frames: frames::Frames::new(),
                repaint: repaint::Repaint::default(),
                font_warmup: None,
                resources: RenderResources::default(),
                surrogate: None,
                composing: false,
            })
        });
        assert_eq!(IsWindowVisible(hwnd), 0);
        // Use a separate UIA client process. It looks up only this synthetic HWND.
        let mut child = std::process::Command::new("powershell.exe")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("accessibility.ps1"),
            ])
            .env("HAYATTY_TEST_HWND", (hwnd as usize).to_string())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            use std::io::BufRead;
            let mut first = String::new();
            std::io::BufReader::new(out).read_line(&mut first).unwrap();
            let _ = send.send(first);
        });
        let deadline = Instant::now() + Duration::from_secs(35);
        let mut switched = false;
        while child.try_wait().unwrap().is_none() {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            if let Ok(first) = recv.try_recv()
                && first.trim() == "switch"
            {
                // The external client has registered its NameProperty handler.
                // Go through real tab selection and keep pumping TAB_CHANGED.
                with_app(|app| app.select_tab(0)).unwrap();
                switched = true;
                drop(child.stdin.take());
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let result = child.wait_with_output().unwrap();
        reader.join().unwrap();
        DestroyWindow(hwnd);
        UnregisterClassW(class.lpszClassName, class.hInstance);
        STATE.with(|slot| slot.borrow_mut().take());
        assert!(
            switched && result.status.success(),
            "UIA client failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    })
    .join()
    .unwrap();
}
