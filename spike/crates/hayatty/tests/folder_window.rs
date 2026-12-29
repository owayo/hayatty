//! Run on an idle desktop with cargo test --test folder_window -- --ignored.
#![cfg(windows)]

use std::{
    env, fs,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

fn wait_for(mut ready: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > Duration::from_secs(5) {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

struct Session {
    root: PathBuf,
    children: Vec<Child>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

// Check the keyboard destination too. A minimized window can be the foreground window.
fn focused(pid: u32) -> Option<HWND> {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let mut owner = 0;
    // SAFETY: Both outputs are initialized and live for the duration of each call.
    unsafe {
        let hwnd = GetForegroundWindow();
        (!hwnd.is_null()
            && GetWindowThreadProcessId(hwnd, &mut owner) != 0
            && owner == pid
            && IsIconic(hwnd) == 0
            && GetGUIThreadInfo(0, &mut gui) != 0
            && gui.hwndActive == hwnd
            && gui.hwndFocus == hwnd)
            .then_some(hwnd)
    }
}

#[test]
#[ignore = "activates a real window and needs an idle Windows desktop"]
fn open_folder_activates_new_and_minimized_windows() {
    let root = env::temp_dir().join(format!("hayatty folder {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let mut session = Session {
        root,
        children: Vec::new(),
    };
    let profile = session.root.join("hayatty");
    fs::create_dir(&profile).unwrap();
    fs::write(
        profile.join("config.toml"),
        "single-window = true\nrestore-workspaces = false\nconfirm-workspace-close = false\n",
    )
    .unwrap();

    let mut open = Command::new(env!("CARGO_BIN_EXE_hayatty"));
    open.env("XDG_CONFIG_HOME", &session.root)
        .env("LOCALAPPDATA", &session.root)
        .arg("--directory")
        .arg(&session.root);
    // A start hint can override the first ShowWindow call.
    session
        .children
        .push(open.show_window(SW_SHOWMINIMIZED as u16).spawn().unwrap());
    let pid = session.children[0].id();
    assert!(wait_for(|| focused(pid).is_some()), "new window");
    let hwnd = focused(pid).unwrap();
    // SAFETY: This is the window of our isolated child process.
    unsafe {
        assert_ne!(ShowWindowAsync(hwnd, SW_MINIMIZE), 0);
        assert!(wait_for(|| IsIconic(hwnd) != 0));
    }
    session
        .children
        .push(open.show_window(SW_SHOWNORMAL as u16).spawn().unwrap());
    let sender = &mut session.children[1];
    assert!(wait_for(|| sender.try_wait().unwrap().is_some()));
    assert!(sender.wait().unwrap().success());
    assert!(wait_for(|| focused(pid) == Some(hwnd)), "reused window");
    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    assert!(wait_for(|| session.children[0]
        .try_wait()
        .unwrap()
        .is_some()));
}
