//! 共有の入出力スレッドの動作。OS 標準と同梱版の両方で確かめる。
#![cfg(windows)]

mod common;

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::backends;
use hayatty_pty::hub::{Action, Client, Connection, Flow, Flush, Handle, Hub};
use hayatty_pty::{Backend, EnvPlan, PseudoConsole, SessionOptions, command_line};

const CHILD: &str = env!("CARGO_BIN_EXE_hayatty-ptychild");
const LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
enum Event {
    Started,
    Output(Vec<u8>),
    Flushed,
    Answered(bool),
    Ended(Result<Option<u32>, String>),
}

enum Step {
    Panic,
    Write(Vec<u8>),
    Resize(u16, u16),
    Ask(Box<dyn FnOnce() -> bool + Send>),
}

/// 出力を受け取るたびに返す指示。
#[derive(Default)]
struct Orders {
    pause: bool,
    /// 知らせるまでの時間と、それまで読むのを休むか。
    flush: Option<(Duration, bool)>,
}

/// 届いたものをそのまま試験へ渡す。
struct Probe {
    events: Sender<Event>,
    steps: Receiver<Step>,
    flow: Arc<Mutex<Orders>>,
}

impl Client for Probe {
    fn started(&mut self, pid: u32) {
        assert_ne!(pid, 0);
        let _ = self.events.send(Event::Started);
    }

    fn output(&mut self, bytes: &[u8]) -> Flow {
        assert!(!bytes.is_empty());
        let _ = self.events.send(Event::Output(bytes.to_vec()));
        let orders = self.flow.lock().unwrap();
        Flow {
            pause: orders.pause,
            flush: orders.flush.map(|(wait, rest)| Flush {
                at: Instant::now() + wait,
                rest,
            }),
        }
    }

    fn next(&mut self, data: &mut Vec<u8>) -> Action {
        assert!(data.is_empty());
        match self.steps.try_recv() {
            Ok(Step::Write(bytes)) => {
                data.extend_from_slice(&bytes);
                Action::Write
            }
            Ok(Step::Panic) => panic!("試験のための異常終了"),
            Ok(Step::Resize(cols, rows)) => Action::Resize(cols, rows),
            Ok(Step::Ask(question)) => Action::Ask(question),
            Err(_) => Action::Wait,
        }
    }

    fn answer(&mut self, yes: bool) {
        let _ = self.events.send(Event::Answered(yes));
    }

    fn flush(&mut self) {
        let _ = self.events.send(Event::Flushed);
    }

    fn end(self: Box<Self>, result: io::Result<Option<u32>>) {
        let result = result.map_err(|err| err.to_string());
        let _ = self.events.send(Event::Ended(result));
    }
}

struct Tab {
    handle: Handle,
    events: Receiver<Event>,
    steps: Sender<Step>,
    flow: Arc<Mutex<Orders>>,
    seen: Vec<u8>,
}

impl Tab {
    fn open(hub: &Hub, backend: &Backend, args: &[&str]) -> Self {
        Self::open_with(hub, backend, args, false)
    }

    fn open_with(hub: &Hub, backend: &Backend, args: &[&str], never_release: bool) -> Self {
        let mut full = vec![CHILD, "NUL"];
        full.extend(args);
        Self::command(hub, backend, command_line(&full), never_release)
    }

    fn command(hub: &Hub, backend: &Backend, line: String, never_release: bool) -> Self {
        Self::start(hub, connect(backend, line, never_release))
    }

    /// 最初の出力を受け取った後は、試験の間には来ない時刻まで、読むのを休む。
    fn resting(hub: &Hub, backend: &Backend, args: &[&str], never_release: bool) -> Self {
        let mut full = vec![CHILD, "NUL"];
        full.extend(args);
        let orders = Orders {
            pause: false,
            flush: Some((Duration::from_secs(3600), true)),
        };
        let open = connect(backend, command_line(&full), never_release);
        let mut tab = Self::start_with(hub, orders, open);
        while !matches!(tab.event(), Event::Output(_)) {}
        tab
    }

    fn start(hub: &Hub, open: impl FnOnce() -> io::Result<Connection> + Send + 'static) -> Self {
        Self::start_with(hub, Orders::default(), open)
    }

    fn start_with(
        hub: &Hub,
        orders: Orders,
        open: impl FnOnce() -> io::Result<Connection> + Send + 'static,
    ) -> Self {
        let (tx, events) = channel();
        let (steps, rx) = channel();
        let flow = Arc::new(Mutex::new(orders));
        let shared = flow.clone();
        let handle = hub.open(
            |_| {
                Box::new(Probe {
                    events: tx,
                    steps: rx,
                    flow: shared,
                })
            },
            open,
        );
        Self {
            handle,
            events,
            steps,
            flow,
            seen: Vec::new(),
        }
    }

    fn step(&self, step: Step) {
        self.steps.send(step).unwrap();
        self.handle.notify();
    }

    fn write(&self, bytes: &[u8]) {
        self.step(Step::Write(bytes.to_vec()));
    }

    fn event(&mut self) -> Event {
        let event = self.events.recv_timeout(LIMIT).expect("止まらずに届く");
        if let Event::Output(bytes) = &event {
            self.seen.extend_from_slice(bytes);
        }
        event
    }

    fn wait_for(&mut self, needle: &str) {
        let start = Instant::now();
        while !self.contains(needle) {
            assert!(
                start.elapsed() < LIMIT,
                "{needle:?} が届かない: {}",
                self.text()
            );
            if let Event::Ended(result) = self.event() {
                panic!("{needle:?} の前に終わった: {result:?} {}", self.text());
            }
        }
    }

    fn end(&mut self) -> Result<Option<u32>, String> {
        loop {
            if let Event::Ended(result) = self.event() {
                return result;
            }
        }
    }

    fn contains(&self, needle: &str) -> bool {
        self.seen
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.seen).into_owned()
    }
}

fn connect(
    backend: &Backend,
    line: String,
    never_release: bool,
) -> impl FnOnce() -> io::Result<Connection> + Send + 'static {
    let backend = backend.clone();
    move || {
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(&backend, &line, &env);
        options.never_release = never_release;
        Connection::open(&options)
    }
}

fn cmd(hub: &Hub, backend: &Backend) -> Tab {
    Tab::command(hub, backend, "cmd.exe /d /q /k prompt $".into(), false)
}

/// 行の番号が、欠けも重複もなく並んでいるか。
fn assert_lines(text: &str, count: usize) {
    let mut expected = 1;
    let mut rest = text;
    while let Some(at) = rest.find('L') {
        rest = &rest[at + 1..];
        let digits = rest.get(..6).unwrap_or_default();
        if rest.as_bytes().get(6) == Some(&b':')
            && let Ok(n) = digits.parse::<usize>()
        {
            assert_eq!(n, expected);
            expected += 1;
        }
    }
    assert_eq!(expected - 1, count);
}

#[test]
fn twenty_consoles_echo_on_one_thread_and_resize() {
    for backend in backends() {
        let hub = Hub::new().unwrap();
        let mut tabs: Vec<_> = (0..20).map(|_| cmd(&hub, &backend)).collect();
        for (i, tab) in tabs.iter_mut().enumerate() {
            assert!(matches!(tab.event(), Event::Started));
            tab.step(Step::Resize(100, 30 + i as u16));
            tab.write(format!("echo [tab-%NUMBER_OF_PROCESSORS:~0,0%{i}]\r").as_bytes());
        }
        for (i, tab) in tabs.iter_mut().enumerate() {
            tab.wait_for(&format!("[tab-{i}]"));
            tab.write(b"exit 7\r");
        }
        for tab in &mut tabs {
            assert_eq!(tab.end(), Ok(Some(7)), "{}", backend.name());
        }
        assert!(hub.wait_idle(LIMIT));
    }
}

#[test]
fn a_full_receiver_stops_only_its_own_console() {
    const LINES: usize = 60_000;
    for backend in backends() {
        let hub = Hub::new().unwrap();
        let mut full = Tab::open(&hub, &backend, &["lines", &LINES.to_string()]);
        full.flow.lock().unwrap().pause = true;
        assert!(matches!(full.event(), Event::Started));
        let mut other = cmd(&hub, &backend);
        other.write(b"echo other-%NUMBER_OF_PROCESSORS:~0,0%done\r");
        other.wait_for("other-done");
        // 1 回だけ届いて止まっている。OS 標準は、始まりの指示と本文を分けて送ることがある。
        assert!(matches!(full.event(), Event::Output(_)));
        assert!(matches!(
            full.events.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout)
        ));
        full.flow.lock().unwrap().pause = false;
        full.handle.resume();
        assert_eq!(full.end(), Ok(Some(0)));
        if backend.name() == "bundled" {
            assert_lines(&full.text(), LINES);
        } else {
            // OS 標準は画面を描き直して送るので、流れた行の全部は届かない。
            assert!(full.contains(&format!("L{LINES:06}:")));
        }
        other.handle.close();
        assert!(hub.wait_idle(LIMIT));
    }
}

#[test]
fn unread_input_does_not_block_other_consoles_or_the_close() {
    for backend in backends() {
        let hub = Hub::new().unwrap();
        // 入力を読まない子に、パイプにもコンソールにも収まらない量を貼り付ける。
        let mut stuck = Tab::open(&hub, &backend, &["hold", "60000"]);
        assert!(matches!(stuck.event(), Event::Started));
        stuck.write(&vec![b'a'; 8 << 20]);
        let mut other = cmd(&hub, &backend);
        other.write(b"echo other-%NUMBER_OF_PROCESSORS:~0,0%done\r");
        other.wait_for("other-done");
        stuck.handle.close();
        other.handle.close();
        assert!(hub.wait_idle(Duration::from_secs(10)), "{}", backend.name());
        // 閉じた端末には、終わりを知らせない。
        assert!(
            !stuck
                .events
                .try_iter()
                .any(|e| matches!(e, Event::Ended(_)))
        );
    }
}

#[test]
fn output_written_just_before_the_exit_arrives_in_order() {
    for backend in backends() {
        // 参照を手放せない版（古い Windows の OS 標準）の手順も通す。
        for never_release in [false, true] {
            let hub = Hub::new().unwrap();
            let mut tabs: Vec<_> = (0..8)
                .map(|_| Tab::open_with(&hub, &backend, &["lines", "200"], never_release))
                .collect();
            for tab in &mut tabs {
                assert_eq!(tab.end(), Ok(Some(0)), "{} {never_release}", backend.name());
                assert!(tab.contains("L000200:"), "{never_release}: {}", tab.text());
                if backend.name() == "bundled" {
                    assert_lines(&tab.text(), 200);
                }
            }
            assert!(hub.wait_idle(LIMIT));
        }
    }
}

#[test]
fn a_grandchild_keeps_writing_after_the_shell_exits() {
    for backend in backends() {
        // 参照を手放せない版では、シェルが終わるとすぐに閉じる。
        let (console, _ends) = PseudoConsole::create(&backend, 80, 24, 0, 0).unwrap();
        if !console.can_release() {
            continue;
        }
        let hub = Hub::new().unwrap();
        let mut tab = Tab::open(
            &hub,
            &backend,
            &["grandchild", "20", "400", "NUL", "linger=200"],
        );
        assert_eq!(tab.end(), Ok(Some(0)));
        if backend.name() == "bundled" {
            assert_lines(&tab.text(), 20);
        }
        assert!(
            tab.contains("L000020:"),
            "{}: {}",
            backend.name(),
            tab.text()
        );
    }
}

#[test]
fn closing_while_opening_or_flooding_leaves_nothing_behind() {
    for backend in backends() {
        for never_release in [false, true] {
            let hub = Hub::new().unwrap();
            for round in 0..6 {
                let mut tab = Tab::open_with(&hub, &backend, &["flood", "60000"], never_release);
                if round % 2 == 1 {
                    tab.wait_for("F000000");
                }
                tab.handle.close();
            }
            assert!(
                hub.wait_idle(Duration::from_secs(15)),
                "{} {never_release}",
                backend.name()
            );
        }
    }
}

#[test]
fn a_console_that_stopped_because_its_receiver_is_full_can_be_closed() {
    for backend in backends() {
        for never_release in [false, true] {
            let hub = Hub::new().unwrap();
            let mut full = Tab::open_with(&hub, &backend, &["flood", "60000"], never_release);
            full.flow.lock().unwrap().pause = true;
            while !matches!(full.event(), Event::Output(_)) {}
            std::thread::sleep(Duration::from_millis(300));
            full.handle.close();
            assert!(
                hub.wait_idle(Duration::from_secs(5)),
                "{} {never_release}",
                backend.name()
            );
        }
    }
}

#[test]
fn a_failed_start_reports_the_reason() {
    let hub = Hub::new().unwrap();
    let mut missing = Tab::command(
        &hub,
        &Backend::Inbox,
        "hayatty-no-such-program.exe".into(),
        false,
    );
    assert!(missing.end().is_err());
    let mut panicked = Tab::start(&hub, || panic!("試験のための異常終了"));
    assert!(panicked.end().is_err());
    // 失敗しても、スレッドは動き続けている。
    let mut tab = Tab::open(&hub, &Backend::Inbox, &["tail", "1"]);
    assert_eq!(tab.end(), Ok(Some(0)));
    assert!(hub.wait_idle(LIMIT));
}

#[test]
fn a_panic_ends_only_its_own_console() {
    let hub = Hub::new().unwrap();
    let mut broken = cmd(&hub, &Backend::Inbox);
    let mut other = cmd(&hub, &Backend::Inbox);
    broken.write(b"echo up-%NUMBER_OF_PROCESSORS:~0,0%and-running\r");
    broken.wait_for("up-and-running");
    broken.step(Step::Panic);
    assert!(broken.end().is_err());
    other.write(b"echo still-%NUMBER_OF_PROCESSORS:~0,0%running\r");
    other.wait_for("still-running");
    other.handle.close();
    assert!(hub.wait_idle(LIMIT));
}

#[test]
fn resizes_of_a_console_that_cannot_print_do_not_stop_the_others() {
    for backend in backends() {
        let hub = Hub::new().unwrap();
        // 出力を受け取らずにいると、コンソールは書き込みで止まり、大きさの変更も読まなくなる。
        let mut full = Tab::open(&hub, &backend, &["flood", "3000"]);
        full.flow.lock().unwrap().pause = true;
        assert!(matches!(full.event(), Event::Started));
        assert!(matches!(full.event(), Event::Output(_)));
        std::thread::sleep(Duration::from_millis(300));
        for n in 0..3000 {
            full.step(Step::Resize(80 + n % 40, 24));
        }
        full.step(Step::Resize(97, 33));
        let mut other = cmd(&hub, &backend);
        other.write(b"echo other-%NUMBER_OF_PROCESSORS:~0,0%done\r");
        other.wait_for("other-done");
        full.flow.lock().unwrap().pause = false;
        full.handle.resume();
        assert_eq!(full.end(), Ok(Some(0)), "{}", backend.name());
        other.handle.close();
        assert!(hub.wait_idle(LIMIT));
    }
}

#[test]
fn input_waits_for_the_answer_and_keeps_its_order() {
    let hub = Hub::new().unwrap();
    let mut tab = cmd(&hub, &Backend::Inbox);
    let (go, wait) = channel::<()>();
    tab.step(Step::Ask(Box::new(move || {
        wait.recv_timeout(LIMIT).is_ok()
    })));
    tab.write(b"echo after-%NUMBER_OF_PROCESSORS:~0,0%answer\r");
    // 調べている間も、ほかの端末は動く。
    let mut other = cmd(&hub, &Backend::Inbox);
    other.write(b"echo other-%NUMBER_OF_PROCESSORS:~0,0%done\r");
    other.wait_for("other-done");
    while let Ok(event) = tab.events.try_recv() {
        if let Event::Output(bytes) = event {
            tab.seen.extend(bytes);
        }
    }
    assert!(!tab.contains("after-answer"));
    go.send(()).unwrap();
    while !matches!(tab.event(), Event::Answered(true)) {}
    tab.wait_for("after-answer");
}

#[test]
fn the_last_output_is_told_even_if_nothing_follows() {
    for backend in backends() {
        let hub = Hub::new().unwrap();
        // 短い期限と長い期限の端末が、1 つのタイマーを使う。
        let mut tabs = [(2, false), (2, true), (50, false), (50, true)].map(|(ms, rest)| {
            let tab = cmd(&hub, &backend);
            tab.flow.lock().unwrap().flush = Some((Duration::from_millis(ms), rest));
            tab.write(b"echo last-%NUMBER_OF_PROCESSORS:~0,0%words\r");
            tab
        });
        for tab in &mut tabs {
            tab.wait_for("last-words");
            while !matches!(tab.event(), Event::Flushed) {}
        }
    }
}

#[test]
fn a_rest_ends_when_the_child_exits_or_the_console_is_closed() {
    for backend in backends() {
        for never_release in [false, true] {
            let context = format!("{} {never_release}", backend.name());
            let hub = Hub::new().unwrap();
            let mut short = Tab::resting(&hub, &backend, &["lines", "200"], never_release);
            assert_eq!(short.end(), Ok(Some(0)), "{context}");
            assert!(short.contains("L000200:"), "{context}: {}", short.text());
            let flood = Tab::resting(&hub, &backend, &["flood", "60000"], never_release);
            flood.handle.close();
            assert!(hub.wait_idle(Duration::from_secs(10)), "{context}");
        }
    }
}

#[test]
fn a_rest_ends_for_input_a_new_size_or_the_front() {
    let act = |name: &str, tab: &Tab| match name {
        "入力" => tab.write(b"x"),
        "大きさの変更" => tab.step(Step::Resize(100, 30)),
        "前面への切り替え" => tab.handle.flush(),
        "空き" => tab.handle.resume(),
        _ => unreachable!(),
    };
    for backend in backends() {
        let hub = Hub::new().unwrap();
        let names = ["入力", "大きさの変更", "前面への切り替え", "空き"];
        // パイプとコンソールに収まらない量なので、休んでいる間は書き終わらない。
        let mut tabs = names.map(|name| {
            let args = ["lines", "20000"];
            (name, Tab::resting(&hub, &backend, &args, false))
        });
        std::thread::sleep(Duration::from_millis(300));
        for (name, tab) in &tabs {
            // 休んだままである。
            assert!(tab.events.try_recv().is_err(), "{name}");
            tab.flow.lock().unwrap().flush = None;
            act(name, tab);
        }
        for (name, tab) in &mut tabs {
            let context = format!("{} {name}", backend.name());
            assert_eq!(tab.end(), Ok(Some(0)), "{context}");
            assert!(tab.contains("L020000:"), "{context}");
        }
        assert!(hub.wait_idle(LIMIT));
    }
}

#[test]
fn stuck_starts_do_not_stop_running_consoles() {
    let hub = Hub::new().unwrap();
    let mut running = cmd(&hub, &Backend::Inbox);
    assert!(matches!(running.event(), Event::Started));
    let (release, blocked) = channel::<()>();
    let blocked = Arc::new(Mutex::new(blocked));
    let stuck: Vec<_> = (0..3)
        .map(|_| {
            let blocked = blocked.clone();
            Tab::start(&hub, move || {
                let _ = blocked.lock().unwrap().recv_timeout(LIMIT);
                Err(io::Error::other("止まっていた起動"))
            })
        })
        .collect();
    running.write(b"echo still-%NUMBER_OF_PROCESSORS:~0,0%running\r");
    running.wait_for("still-running");
    // 貼り付け先の確認も、止まった起動を待たない。
    let start = Instant::now();
    running.step(Step::Ask(Box::new(|| true)));
    while !matches!(running.event(), Event::Answered(true)) {}
    assert!(start.elapsed() < LIMIT / 3);
    for tab in &stuck {
        tab.handle.close();
    }
    drop(release);
    running.handle.close();
    assert!(hub.wait_idle(LIMIT));
}

#[test]
fn dropping_the_hub_ends_every_child() {
    let report = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("hub-drop-{}.report", std::process::id()));
    let _ = std::fs::remove_file(&report);
    let hub = Hub::new().unwrap();
    let line = command_line(&[CHILD, &report.to_string_lossy(), "hold", "60000"]);
    let mut tab = Tab::command(&hub, &Backend::Inbox, line, false);
    assert!(matches!(tab.event(), Event::Started));
    let start = Instant::now();
    let pid = loop {
        let text = std::fs::read_to_string(&report).unwrap_or_default();
        // 書いている途中の行は、まだ読まない。
        let mut lines = text.split_inclusive('\n').filter(|l| l.ends_with('\n'));
        if let Some(pid) = lines.find_map(|l| l.strip_prefix("pid=")) {
            break pid.trim_end().parse().unwrap();
        }
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    };
    let child = hayatty_pty::open_process_for_query(pid).unwrap();
    drop(hub);
    assert!(hayatty_pty::wait_process(&child, 5_000).unwrap().is_some());
    let _ = std::fs::remove_file(report);
}
