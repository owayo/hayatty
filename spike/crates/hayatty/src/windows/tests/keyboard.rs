//! キーボードのメッセージを、本体と同じ順序で処理して確かめる。
use super::{tests::Pump, *};
use crate::shell::{
    Input, Output, Shell,
    conpty_tests::{CHILD_MODE, backends, echo_keys, start},
};
use std::{
    cell::Cell,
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
            _ => procedure(hwnd, msg, w, l),
        }
    }
}

/// 本体と同じ形のウィンドウ。`Pump` のウィンドウは OS のクラスで、システムメニューも持たないので、
/// Alt と IME が本体と同じようには動かない。画面の外に、完全に透明にして置く。
struct Framed(HWND);

impl Framed {
    fn new() -> Self {
        let name = w!("HayattyKeyboardTest");
        // SAFETY: 作ったスレッドだけでウィンドウを扱う。クラスは同じ内容なので、登録済みでもよい。
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(framed),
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
            let window = Self(hwnd);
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

    /// キーを押すか離す。値は、本物のキーボードから届くものと同じ。
    fn key(&self, key: u16, down: bool) {
        let mut keys = [0; 256];
        // SAFETY: 変わるのは、このスレッドから見えるキーの状態だけ。
        let scan = unsafe {
            GetKeyboardState(keys.as_mut_ptr());
            keys[usize::from(key)] = if down { 0x80 } else { 0 };
            assert_ne!(SetKeyboardState(keys.as_ptr()), 0);
            MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC)
        };
        let alt = keys[usize::from(VK_MENU)] != 0;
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
                window.tap(b'A'.into());
                window.tap(b'B'.into());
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
            window.tap(b'X'.into());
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
