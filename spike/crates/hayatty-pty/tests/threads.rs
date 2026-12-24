//! 端末を増やしてもスレッドが増えず、閉じた後にハンドルが残らないこと。ほかの試験の分を数えない
//! よう、別の実行ファイルで試す。
#![cfg(windows)]

mod common;

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use hayatty_pty::hub::{Action, Client, Connection, Flow, Handle, Hub};
use hayatty_pty::{
    Backend, EnvPlan, OwnedHandle, PseudoConsole, SessionOptions, SpawnOptions, spawn,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};

use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

const LIMIT: Duration = Duration::from_secs(30);

fn handles() -> u32 {
    let mut count = 0;
    // SAFETY: 自分のプロセスを指す値と、有効な出力先である。
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
        0
    );
    count
}

fn threads() -> usize {
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut count = 0;
    // SAFETY: スナップショットは最後まで開いたままで、`entry` には大きさを入れてある。
    unsafe {
        let snapshot =
            OwnedHandle::from_raw(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)).unwrap();
        let mut more = Thread32First(snapshot.as_raw(), &mut entry);
        while more != 0 {
            count += usize::from(entry.th32OwnerProcessID == std::process::id());
            more = Thread32Next(snapshot.as_raw(), &mut entry);
        }
    }
    count
}

/// 端末を `count` 個、1 つずつ作って閉じたときに残るハンドルの数。`Hub` を通さないので、残るのは OS の
/// 分である。`ReleasePseudoConsole` が無い版の OS 標準の ConPTY は、1 個につき 1 つ残す。
fn left_by_the_system(backend: &Backend, count: u32) -> u32 {
    let env = EnvPlan::product();
    let before = handles();
    for _ in 0..count {
        let (mut console, ends) = PseudoConsole::create(backend, 80, 24, 0, 0).unwrap();
        let child = spawn(
            &console,
            &SpawnOptions {
                command_line: "cmd.exe /d /q /k",
                cwd: None,
                env: &env,
                priority_class: 0,
            },
        )
        .unwrap();
        console.close_pty_ends();
        child.kill(1);
        // 出力の行き先が残っていると、古い版では閉じる処理が戻らない。
        drop(ends);
        console.close();
    }
    handles().saturating_sub(before)
}

struct Echo {
    seen: Vec<u8>,
    ready: Sender<()>,
    pending: Option<&'static [u8]>,
}

impl Client for Echo {
    fn started(&mut self, _: u32) {}
    fn output(&mut self, bytes: &[u8]) -> Flow {
        self.seen.extend_from_slice(bytes);
        if self.seen.windows(5).any(|w| w == b"ready") {
            self.seen.clear();
            let _ = self.ready.send(());
        }
        Flow::default()
    }
    fn next(&mut self, data: &mut Vec<u8>) -> Action {
        match self.pending.take() {
            Some(bytes) => {
                data.extend_from_slice(bytes);
                Action::Write
            }
            None => Action::Wait,
        }
    }
    fn answer(&mut self, _: bool) {}
    fn flush(&mut self) {}
    fn end(self: Box<Self>, result: io::Result<Option<u32>>) {
        panic!("途中で終わった: {result:?}");
    }
}

fn open(hub: &Hub, backend: &Backend, count: usize) -> Vec<(Handle, Receiver<()>)> {
    (0..count)
        .map(|_| {
            let (ready, started) = channel();
            let backend = backend.clone();
            let handle = hub.open(
                |_| {
                    Box::new(Echo {
                        seen: Vec::new(),
                        ready,
                        pending: Some(b"echo re%OS:~0,0%ady\r"),
                    })
                },
                move || {
                    let env = EnvPlan::product();
                    Connection::open(&SessionOptions::new(&backend, "cmd.exe /d /q /k", &env))
                },
            );
            (handle, started)
        })
        .collect()
}

#[test]
fn twenty_consoles_use_as_many_threads_as_one_and_leave_no_handles() {
    for backend in common::backends() {
        left_by_the_system(&backend, 1);
        let system = left_by_the_system(&backend, 20);
        let hub = Hub::new().unwrap();
        let mut tabs = open(&hub, &backend, 1);
        for (_, started) in &tabs {
            started.recv_timeout(LIMIT).unwrap();
        }
        let settled = |expected: Option<usize>| {
            // 補助のスレッドと、OS の待機用のスレッドが落ち着くまで待つ。
            let start = Instant::now();
            let mut last = threads();
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let now = threads();
                let same = expected.is_none_or(|n| now <= n);
                if now == last && same || start.elapsed() > Duration::from_secs(10) {
                    return now;
                }
                last = now;
            }
        };
        let one = settled(None);
        tabs.extend(open(&hub, &backend, 19));
        for (_, started) in &tabs[1..] {
            started.recv_timeout(LIMIT).unwrap();
        }
        let twenty = settled(Some(one));
        assert!(twenty <= one, "{}: {one} -> {twenty}", backend.name());

        // 1 回目に閉じた後を基準にし、開いて閉じてもハンドルが増えないことを見る。
        let mut left = Vec::new();
        for _ in 0..3 {
            for (handle, _) in &tabs {
                handle.close();
            }
            assert!(hub.wait_idle(LIMIT));
            settled(Some(one));
            left.push(handles());
            tabs = open(&hub, &backend, 10);
            for (_, started) in &tabs {
                started.recv_timeout(LIMIT).unwrap();
            }
        }
        // 2 回で 20 個を閉じている。
        assert!(
            left[2] < left[0] + system + 10,
            "{}: {left:?}, {system}",
            backend.name()
        );
    }
}
