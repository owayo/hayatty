//! キーボードと日本語入力のメッセージを、本体と同じ順序で処理して確かめる。
use super::{tests::Pump, *};
use crate::{
    app::panes::tests::split_app,
    shell::{
        Input, Output, Shell,
        conpty_tests::{CHILD_MODE, backends, echo_keys, start},
    },
};
use std::{
    cell::{Cell, OnceCell},
    sync::mpsc::{self, Receiver},
};

thread_local! {
    /// OS がメニューの操作待ちに入った回数。
    static MENUS: Cell<usize> = const { Cell::new(0) };
    /// OS が受け取ったシステムメニューの操作。
    static COMMANDS: RefCell<Vec<(u32, isize)>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn framed(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: OS から受け取った引数を、そのまま本体か OS に渡す。
    unsafe {
        match msg {
            // 操作待ちは OS の中のループで動く。入ってしまったときに、試験が止まらないようにする。
            WM_ENTERMENULOOP => {
                MENUS.with(|n| n.set(n.get() + 1));
                PostMessageW(hwnd, WM_CANCELMODE, 0, 0);
                0
            }
            // 設定の保存と WM_QUIT は要らない。
            WM_DESTROY | WM_CLOSE => 0,
            // 変換中の文字列と候補を画面に出さない。変換そのものは動く。
            WM_IME_SETCONTEXT => DefWindowProcW(hwnd, msg, w, 0),
            _ => procedure(hwnd, msg, w, l),
        }
    }
}

/// テストで押したキーだけを引き継ぐ。修飾キーやロックの初期状態は打鍵に混ぜない。
struct TestKeys {
    saved: [u8; 256],
    pressed: Cell<[u8; 256]>,
}

impl TestKeys {
    fn snapshot() -> [u8; 256] {
        let mut keys = [0; 256];
        // SAFETY: このスレッドのキー状態を 256 バイトの配列に受け取る。
        assert_ne!(unsafe { GetKeyboardState(keys.as_mut_ptr()) }, 0);
        keys
    }

    fn new() -> Self {
        Self {
            saved: Self::snapshot(),
            pressed: Cell::new([0; 256]),
        }
    }

    fn set(&self, key: u16, down: bool) {
        let mut keys = self.pressed.get();
        keys[usize::from(key)] = if down { 0x80 } else { 0 };
        // SAFETY: このテスト専用のスレッドから見える状態だけを変える。
        assert_ne!(unsafe { SetKeyboardState(keys.as_ptr()) }, 0);
        self.pressed.set(keys);
    }
}

impl Drop for TestKeys {
    fn drop(&mut self) {
        // SAFETY: テストが途中で失敗しても、同じスレッドで保存した状態を戻す。
        let restored = unsafe { SetKeyboardState(self.saved.as_ptr()) };
        if !std::thread::panicking() {
            assert_ne!(restored, 0);
        }
    }
}

/// 本体と同じ形のウィンドウ。`Pump` のウィンドウは OS のクラスで、システムメニューも持たないので、
/// Alt と IME が本体と同じようには動かない。画面の外に、完全に透明にして置く。
struct Framed(HWND, OnceCell<TestKeys>);

impl Framed {
    fn new() -> Self {
        let name = w!("HayattyKeyboardTest");
        // SAFETY: 作ったスレッドだけでウィンドウを扱う。クラスは同じ内容なので、登録済みでもよい。
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(framed),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hInstance: GetModuleHandleW(null()),
                lpszClassName: name,
                ..Default::default()
            };
            RegisterClassExW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                name,
                null(),
                WS_OVERLAPPEDWINDOW,
                -30000,
                -30000,
                Pump::SIZE.0,
                Pump::SIZE.1,
                null_mut(),
                null_mut(),
                class.hInstance,
                null(),
            );
            assert!(!hwnd.is_null());
            assert_ne!(SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA), 0);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // このスレッドの中だけで有効になり、利用者が使っているウィンドウは変わらない。
            let front = GetForegroundWindow();
            SetFocus(hwnd);
            assert_eq!(GetFocus(), hwnd);
            assert_eq!(GetForegroundWindow(), front);
            let window = Self(hwnd, OnceCell::new());
            window.drain();
            window
        }
    }

    /// 届いているメッセージを、本体のループと同じ順序で処理する。
    fn drain(&self) {
        let mut msg = MSG::default();
        // SAFETY: このスレッドのメッセージだけを取り出す。
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.hwnd == self.0
                    && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                    && dispatch_key(&msg, &mut true)
                {
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn post(&self, msg: u32, w: usize, l: isize) {
        // SAFETY: ポインタを含むメッセージは送らない。
        assert_ne!(unsafe { PostMessageW(self.0, msg, w, l) }, 0);
    }

    /// 準備用の文字を、配列や IME の変換に依存せず、同じウィンドウに 1 文字ずつ届ける。
    fn character(&self, byte: u8) {
        self.post(WM_CHAR, byte.into(), 1);
        self.drain();
    }

    /// キーを押すか離す。値は、本物のキーボードから届くものと同じ。
    fn key(&self, key: u16, down: bool) {
        let keys = self.1.get_or_init(TestKeys::new);
        keys.set(key, down);
        // 最下位のビットは、押した回数の偶奇を示す。
        let alt = keys.pressed.get()[usize::from(VK_MENU)] & 0x80 != 0;
        // SAFETY: キーの値だけを渡す。
        let scan = unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC) };
        let msg = match (down, alt || key == VK_MENU) {
            (true, false) => WM_KEYDOWN,
            (true, true) => WM_SYSKEYDOWN,
            (false, false) => WM_KEYUP,
            (false, true) => WM_SYSKEYUP,
        };
        let flags = u32::from(alt) << 29 | if down { 0 } else { 3 << 30 };
        self.post(msg, key.into(), (1 | scan << 16 | flags) as i32 as isize);
        self.drain();
    }

    fn tap(&self, key: u16) {
        self.key(key, true);
        self.key(key, false);
    }
}

impl Drop for Framed {
    fn drop(&mut self) {
        // SAFETY: このスレッドで作ったウィンドウ。
        unsafe { DestroyWindow(self.0) };
    }
}

/// タブに仮のシェルを付け、送られた入力を読めるようにする。
fn input(space: usize, tab: usize) -> Receiver<Input> {
    let (input, keys) = mpsc::channel();
    // 出力の送り手が無くなると、子が終わった扱いになる。
    let (output, receiver) = mpsc::channel::<Output>();
    std::mem::forget(output);
    with_app(|a| a.spaces[space].tabs[tab].shell = Some(Shell::mock(input, receiver)));
    keys
}

fn sent(keys: &Receiver<Input>) -> String {
    let mut bytes = Vec::new();
    for input in keys.try_iter() {
        if let Input::Write(input) = input {
            bytes.extend_from_slice(input.as_slice());
        }
    }
    String::from_utf8(bytes).unwrap()
}

#[test]
fn the_menu_shortcut_preserves_f10_and_releases_an_unbound_chord() {
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        with_app(|a| a.shortcuts = shortcuts::Shortcuts::default());
        window.tap(VK_F10);
        assert_eq!(sent(&keys), "\x1b[21~");
        assert_eq!(MENUS.get(), 0);
        with_app(|a| {
            let chord = shortcut_key(
                VK_P,
                KeyModifiers {
                    ctrl: true,
                    shift: true,
                    alt: false,
                },
            );
            let command = a.shortcuts.lookup(chord).unwrap();
            assert_eq!(
                a.run_shortcut(command, false),
                Action::Window(Target::MainMenu(None))
            );
            assert_eq!(a.run_shortcut(command, true), Action::None);
            let doc = "[shortcuts-windows]\nmain-menu=''".parse().unwrap();
            a.shortcuts = shortcuts::Shortcuts::load(&doc);
        });
        window.key(VK_CONTROL, true);
        window.key(VK_SHIFT, true);
        window.tap(VK_P);
        window.key(VK_SHIFT, false);
        window.key(VK_CONTROL, false);
        assert_eq!(MENUS.get(), 0);
        assert_eq!(sent(&keys), "\x10");
    });
}

#[test]
fn settings_navigation_and_capture_do_not_send_keys_to_the_terminal() {
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        with_app(|a| {
            a.open_settings();
            a.page = crate::preferences::Page::Keys;
        });
        window.tap(VK_DOWN);
        window.tap(VK_RETURN);
        assert_eq!(with_app(|a| a.shortcuts.recording), Some(true));
        window.tap(VK_TAB);
        assert_eq!(
            with_app(|a| a.shortcuts.recording && a.message.is_some()),
            Some(true)
        );
        window.tap(VK_ESCAPE);
        window.key(VK_CONTROL, true);
        window.tap(VK_TAB);
        window.key(VK_CONTROL, false);
        assert_eq!(with_app(|a| a.page), Some(crate::preferences::Page::Mcp));
        window.tap(VK_ESCAPE);
        assert!(sent(&keys).is_empty());
        window.tap(VK_TAB);
        assert_eq!(sent(&keys), "\t");
    });
}

#[test]
fn rename_commands_target_the_active_tab_and_workspace_including_emoji() {
    Pump::run(|_| {
        let window = Framed::new();
        with_app(|a| {
            a.menu_action(menubar::Command::RenameTab);
            a.write("work");
        });
        window.tap(VK_RETURN);
        with_app(|a| {
            assert_eq!(a.tab().custom_name.as_deref(), Some("work"));
            assert!(a.workspace().tabs[0].custom_name.is_none());
            a.menu_action(menubar::Command::RenameWorkspace);
            a.write("project");
        });
        window.tap(VK_TAB);
        window.tap(VK_SPACE);
        with_app(|a| assert!(a.rename.as_ref().unwrap().picker.is_some()));
        window.tap(VK_ESCAPE);
        window.tap(VK_RETURN);
        with_app(|a| assert_eq!(a.workspace().custom_name.as_deref(), Some("project")));
    });
}

#[test]
fn ctrl_t_opens_one_tab_or_reaches_the_shell_after_rebinding() {
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        let tabs = with_app(|a| {
            let doc = "[shortcuts-windows]\nnew-tab='Ctrl+Shift+T'"
                .parse()
                .unwrap();
            a.shortcuts = shortcuts::Shortcuts::load(&doc);
            a.workspace().tabs.len()
        })
        .unwrap();
        window.key(VK_CONTROL, true);
        window.tap(VK_T);
        assert_eq!(sent(&keys), "\x14");
        assert_eq!(with_app(|a| a.workspace().tabs.len()), Some(tabs));

        with_app(|a| a.shortcuts = shortcuts::Shortcuts::default());
        window.key(VK_T, true);
        window.post(WM_KEYDOWN, VK_T.into(), (1 << 30) | 1);
        window.drain();
        window.key(VK_T, false);
        window.key(VK_CONTROL, false);
        assert_eq!(with_app(|a| a.workspace().tabs.len()), Some(tabs + 1));
        assert!(sent(&keys).is_empty());
    });
}

#[test]
fn backspace_test_keys_isolate_and_restore_modifiers() {
    std::thread::spawn(|| {
        let held = |key: u16| TestKeys::snapshot()[usize::from(key)] & 0x80 != 0;
        let initial_ctrl = held(VK_CONTROL);
        {
            let outer = TestKeys::new();
            outer.set(VK_CONTROL, true);
            assert!(held(VK_CONTROL));
            {
                let inner = TestKeys::new();
                inner.set(VK_BACK, true);
                assert!(!held(VK_CONTROL));
                assert!(held(VK_BACK));
            }
            assert!(held(VK_CONTROL));
            assert!(!held(VK_BACK));
        }
        assert_eq!(held(VK_CONTROL), initial_ctrl);
    })
    .join()
    .unwrap();
}

#[test]
fn backspace_is_encoded_before_the_system_turns_it_into_text() {
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        let press = |mode: &str| {
            with_app(|a| a.tab_mut().term.feed(mode.as_bytes()));
            window.tap(VK_BACK);
            window.key(VK_CONTROL, true);
            window.tap(VK_BACK);
            window.key(VK_CONTROL, false);
            sent(&keys)
        };
        assert_eq!(press(""), "\x7f\x08");
        assert_eq!(press("\x1b[?67h"), "\x08\x7f");
        assert_eq!(press("\x1b[>1u"), "\x7f\x1b[127;5u");
        assert_eq!(press("\x1b[<u\x1b[?67l"), "\x7f\x08");
        // 検索欄とフィルタの入力中は、端末に送らずに 1 文字を消す。
        type Field = (fn(&mut App), fn(&App) -> String);
        let fields: [Field; 2] = [
            (App::toggle_history_search, App::search_text),
            (App::toggle_filter, |a| {
                a.tab().filter.as_ref().unwrap().query().to_owned()
            }),
        ];
        with_app(|a| {
            let command = b"\x1b]133;A\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07out\r\n";
            a.tab_mut().term.feed(command);
        });
        for (toggle, text) in fields {
            for mode in ["", "\x1b[?67h"] {
                with_app(|a| {
                    a.tab_mut().term.feed(mode.as_bytes());
                    toggle(a);
                });
                window.character(b'a');
                window.character(b'b');
                assert_eq!(with_app(|a| text(a)).unwrap(), "ab", "{mode:?}");
                assert_eq!(sent(&keys), "", "{mode:?}");
                window.tap(VK_BACK);
                assert_eq!(with_app(|a| text(a)).unwrap(), "a", "{mode:?}");
                assert_eq!(sent(&keys), "", "{mode:?}");
                with_app(|a| {
                    toggle(a);
                    a.tab_mut().term.feed(b"\x1b[?67l");
                });
            }
        }
    });
}

/// ConPTY は 0x08 を Ctrl + Backspace、0x7f を Backspace と解釈する。符号だけを調べても、
/// 取り違えに気付けないので、子が受け取るキーまで確かめる。
#[test]
fn backspace_reaches_the_console_as_it_was_pressed() {
    const TEST: &str = "platform::keyboard::backspace_reaches_the_console_as_it_was_pressed";
    if std::env::var_os(CHILD_MODE).is_some() {
        return echo_keys(0);
    }
    let exe = std::env::current_exe().unwrap();
    let command =
        hayatty_pty::command_line(&[exe.to_str().unwrap(), "--exact", TEST, "--nocapture"]);
    for backend in backends() {
        let command = command.clone();
        Pump::run(move |_| {
            let window = Framed::new();
            let shell = start(&backend, &command, 0, Arc::new(|| {}));
            with_app(|a| a.tab_mut().shell = Some(shell));
            window.tap(VK_BACK);
            window.key(VK_CONTROL, true);
            window.tap(VK_BACK);
            window.key(VK_CONTROL, false);
            // echo_keys は小文字の x を受け取ったときだけ終了する。
            window.character(b'x');
            let shell = with_app(|a| a.tab_mut().shell.take()).flatten().unwrap();
            let mut term = hayatty_vt::Terminal::new(120, 40, Default::default());
            loop {
                match shell.recv_output(Duration::from_secs(30)).unwrap() {
                    Output::Data(bytes) => term
                        .feed_with_reply_bytes(bytes.as_slice(), |reply| shell.send_reply(reply)),
                    Output::End(status) => break assert_eq!(status, "Exit 0"),
                    _ => {}
                }
            }
            let text = term.row_text(0);
            assert!(
                text.contains("<08><7f+ctrl><78>"),
                "{}: {text:?}",
                backend.name()
            );
        });
    }
}

/// Alt を最後に離しても、OS はメニューの操作待ちに入らず、次のキーが端末に届く。
#[test]
fn keys_after_alt_reach_the_terminal() {
    const B: u16 = b'B' as u16;
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        for (name, events, expected) in [
            ("Alt だけ", &[(VK_MENU, true), (VK_MENU, false)][..], ""),
            (
                "Alt + B で B が先",
                &[(VK_MENU, true), (B, true), (B, false), (VK_MENU, false)],
                "\x1bb",
            ),
            (
                "Alt + B で Alt が先",
                &[(VK_MENU, true), (B, true), (VK_MENU, false), (B, false)],
                "\x1bb",
            ),
        ] {
            for &(key, down) in events {
                window.key(key, down);
            }
            assert_eq!(sent(&keys), expected, "{name}");
            assert_eq!(MENUS.get(), 0, "{name}");
            window.tap(VK_F5);
            window.tap(b'X'.into());
            assert_eq!(sent(&keys), "\x1b[15~x", "{name}");
        }
        with_app(App::toggle_history_search);
        window.tap(VK_MENU);
        window.tap(b'X'.into());
        assert_eq!(with_app(|a| a.search_text()).unwrap(), "x");
        assert_eq!((sent(&keys), MENUS.get()), (String::new(), 0));
    });
}

/// 実際にはメニューを開かず、終了もせずに、OS に届いた操作だけを控える。
unsafe extern "system" fn commands(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HCBT_SYSCOMMAND as i32 {
        COMMANDS.with(|all| all.borrow_mut().push((w as u32, l)));
        return 1;
    }
    // SAFETY: 受け取った引数を次のフックに渡す。
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

#[test]
fn link_errors_belong_to_the_window_and_startup_errors_need_no_owner() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    thread_local! {
        static OWNER: Cell<Option<HWND>> = const { Cell::new(None) };
    }
    unsafe extern "system" fn cancel_dialog(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: HCBT_CREATEWND の間だけ有効な作成情報を読む。
        if code == HCBT_CREATEWND as i32 {
            let owner = unsafe { (*(*(l as *const CBT_CREATEWNDW)).lpcs).hwndParent };
            OWNER.set(Some(owner));
            return 1; // ダイアログは表示しない。
        }
        unsafe { CallNextHookEx(null_mut(), code, w, l) }
    }
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        // SAFETY: このテストのスレッドでダイアログを作る間だけ監視する。
        unsafe {
            let hook = SetWindowsHookExW(
                WH_CBT,
                Some(cancel_dialog),
                null_mut(),
                GetCurrentThreadId(),
            );
            assert!(!hook.is_null());
            open_link(window.0, Destination::File("invalid\0path".into()));
            let link = OWNER.take();
            error("startup");
            let startup = OWNER.take();
            UnhookWindowsHookEx(hook);
            assert_eq!(link, Some(window.0));
            assert_eq!(startup, Some(null_mut()));
        }
        window.tap(VK_UP);
        window.tap(VK_F5);
        assert_eq!(sent(&keys), "\x1b[A\x1b[15~");
    });
}

#[test]
fn alt_space_and_alt_f4_still_reach_the_system() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    Pump::run(|_| {
        let window = Framed::new();
        let keys = input(0, 1);
        // SAFETY: このスレッドだけに付け、終わる前に外す。
        let hook =
            unsafe { SetWindowsHookExW(WH_CBT, Some(commands), null_mut(), GetCurrentThreadId()) };
        assert!(!hook.is_null());
        for key in [VK_SPACE, VK_F4] {
            window.key(VK_MENU, true);
            window.tap(key);
            window.key(VK_MENU, false);
        }
        // SAFETY: 上で付けたフック。
        unsafe { UnhookWindowsHookEx(hook) };
        let expected = [(SC_KEYMENU, b' ' as isize), (SC_CLOSE, 0)];
        assert_eq!(COMMANDS.with(|all| all.take()), expected);
        assert_eq!(sent(&keys), "");
    });
}

/// `target` が当たる位置。
fn find(target: Target) -> isize {
    with_app(|a| {
        let points = (0..a.height).step_by(8);
        points
            .flat_map(|y| (0..a.width).step_by(8).map(move |x| (x, y)))
            .find(|&(x, y)| a.hit(x, y) == target)
    })
    .flatten()
    .map(pack)
    .unwrap()
}

/// `split_app` で選ばれていない、左のペインの中。
fn other_pane() -> isize {
    with_app(|a| pack((a.left() + 80, a.height / 2))).unwrap()
}

fn pack((x, y): (i32, i32)) -> isize {
    (x as u16 as u32 | (y as u16 as u32) << 16) as isize
}

#[test]
fn pressing_a_second_mouse_button_does_not_release_the_drag() {
    Pump::run(|pump| {
        let window = Framed::new();
        let keys = input(0, 1);
        let (left, cw, lh) = with_app(|a| {
            a.tab_mut().term.feed(b"\x1b[?1002;1006h");
            (a.left() + PAD, a.font.cell_width(), a.font.line_height())
        })
        .unwrap();
        let d = scale(window.0);
        let point = |col: i32| {
            pack((
                ((left + col * cw + cw / 2) as f32 * d).round() as i32,
                ((TOP + lh / 2) as f32 * d).round() as i32,
            ))
        };
        // SAFETY: このスレッドのウィンドウに、座標とボタンの状態だけを渡す。
        unsafe {
            for (down, up, both) in [
                (WM_RBUTTONDOWN, WM_RBUTTONUP, 3),
                (WM_MBUTTONDOWN, WM_MBUTTONUP, 17),
            ] {
                SendMessageW(window.0, WM_LBUTTONDOWN, 1, point(1));
                assert_eq!(sent(&keys), "\x1b[<0;2;1M");
                SendMessageW(window.0, down, both, point(1));
                SendMessageW(window.0, up, 1, point(1));
                assert_eq!(sent(&keys), "");
                assert_eq!(GetCapture(), window.0);
                SendMessageW(window.0, WM_MOUSEMOVE, 1, point(4));
                assert_eq!(with_app(|a| a.reporting_drag()), Some(true));
                SendMessageW(window.0, WM_LBUTTONUP, 0, point(4));
                assert_eq!(sent(&keys), "\x1b[<0;5;1m");
            }
            SendMessageW(window.0, WM_LBUTTONDOWN, 1, point(1));
            SetCapture(pump.hwnd);
            assert_eq!(with_app(|a| a.reporting_drag()), Some(false));
            assert_eq!(sent(&keys), "\x1b[<0;2;1M\x1b[<0;2;1m");
            ReleaseCapture();
        }
    });
}

#[test]
fn client_cursor_survives_mouse_motion_and_capture() {
    Pump::run(|_| {
        let window = Framed::new();
        let (left, y) = with_app(|a| (a.left(), a.height / 2)).unwrap();
        let d = scale(window.0);
        let point = |x| pack(((x as f32 * d).round() as i32, (y as f32 * d).round() as i32));
        // SAFETY: このスレッドのウィンドウに、ポインタを含まないメッセージだけを送る。
        unsafe {
            let cursor = |hit: u32| {
                SendMessageW(window.0, WM_SETCURSOR, window.0 as usize, hit as isize);
                GetCursor()
            };
            for (x, id) in [(left + 80, IDC_IBEAM), (left - 3, IDC_SIZEWE)] {
                let expected = LoadCursorW(null_mut(), id);
                SendMessageW(window.0, WM_MOUSEMOVE, 0, point(x));
                assert_eq!(GetCursor(), expected);
                assert_eq!(cursor(HTCLIENT), expected);
                SendMessageW(window.0, WM_LBUTTONDOWN, 1, point(x));
                assert_eq!(GetCapture(), window.0);
                SendMessageW(window.0, WM_MOUSEMOVE, 1, point(x + 30));
                assert_eq!(cursor(HTCLIENT), expected);
                ReleaseCapture();
            }
            assert_eq!(cursor(HTTOP), LoadCursorW(null_mut(), IDC_SIZENS));
        }
    });
}

/// 確定した文字は、変換を始めた端末に届く。クリックした操作は、その後に 1 回で済む。
#[test]
fn composed_text_stays_where_it_was_typed() {
    type Case = (&'static str, u32, fn() -> isize, fn(&App) -> bool);
    let cases: [Case; 4] = [
        (
            "別のタブ",
            WM_LBUTTONDOWN,
            || find(Target::Tab(0)),
            |a| a.workspace().active == 0,
        ),
        (
            "別のワークスペース",
            WM_LBUTTONDOWN,
            || find(Target::Workspace(1)),
            |a| a.current == 1,
        ),
        (
            "名前の変更",
            WM_LBUTTONDBLCLK,
            || find(Target::Tab(1)),
            |a| a.rename.is_some(),
        ),
        (
            "別のペイン",
            WM_LBUTTONDOWN,
            || {
                with_app(|a| *a = split_app());
                other_pane()
            },
            |a| a.workspace().active == 1,
        ),
    ];
    for (name, msg, at, done) in cases {
        Pump::run(move |_| {
            let window = Framed::new();
            let at = at();
            let from = with_app(|a| a.workspace().active).unwrap();
            let keys = input(0, from);
            // SAFETY: ポインタを含まないメッセージを、本体の処理に渡す。
            unsafe { procedure(window.0, WM_IME_STARTCOMPOSITION, 0, 0) };
            // IME は、確定した文字を WM_CHAR として投稿する。
            for unit in "日本語".encode_utf16() {
                window.post(WM_CHAR, unit.into(), 0);
            }
            // SAFETY: 上と同じ。
            unsafe {
                procedure(window.0, msg, 1, at);
                ReleaseCapture();
            }
            assert_eq!(sent(&keys), "日本語", "{name}");
            assert_eq!(with_app(|a| done(a)), Some(true), "{name}");
        });
    }
}

/// 変換中の右クリックは無視する。入力先を変えず、確定もしない。
#[test]
fn a_right_click_leaves_the_composition_alone() {
    Pump::run(|_| {
        let window = Framed::new();
        with_app(|a| *a = split_app());
        let from = with_app(|a| a.workspace().active).unwrap();
        let keys = input(0, from);
        let at = other_pane();
        // SAFETY: ポインタを含まないメッセージを、本体の処理に渡す。
        unsafe { procedure(window.0, WM_IME_STARTCOMPOSITION, 0, 0) };
        window.post(WM_CHAR, 'あ' as usize, 0);
        // SAFETY: 上と同じ。
        unsafe { procedure(window.0, WM_RBUTTONDOWN, 2, at) };
        assert_eq!(sent(&keys), "");
        assert_eq!(with_app(|a| a.workspace().active), Some(from));
        assert_eq!(state(|s| s.composing), Some(true));
        window.drain();
        assert_eq!(sent(&keys), "あ");
    });
}

/// 入っている日本語の IME で変換を始め、実際に確定させる。
#[test]
fn the_installed_ime_commits_before_the_click() {
    Pump::run(|_| {
        let window = Framed::new();
        let (first, second) = (input(0, 0), input(0, 1));
        let text: Vec<u16> = "にほんご".encode_utf16().collect();
        // SAFETY: このスレッドのウィンドウの入力コンテキストを借り、すぐに返す。
        unsafe {
            let context = ImmGetContext(window.0);
            let bytes = size_of_val(text.as_slice()) as u32;
            let text = text.as_ptr().cast();
            ImmSetCompositionStringW(context, SCS_SETSTR, text, bytes, null(), 0);
            ImmReleaseContext(window.0, context);
        }
        window.drain();
        if state(|s| s.composing) != Some(true) {
            eprintln!("日本語の IME が無いため省略");
            return;
        }
        assert_eq!(sent(&second), "");
        let at = find(Target::Tab(0));
        window.post(WM_LBUTTONDOWN, 1, at);
        window.post(WM_LBUTTONUP, 0, at);
        window.drain();
        assert_eq!(with_app(|a| a.workspace().active), Some(0));
        assert_eq!(state(|s| s.composing), Some(false));
        assert_eq!(
            (sent(&first), sent(&second)),
            (String::new(), "にほんご".into())
        );
    });
}
