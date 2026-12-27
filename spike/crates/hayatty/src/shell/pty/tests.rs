//! The loop, run round by round. Real shells in real tabs are in `macos_tests`.
use super::{
    hub::Io,
    launch::open_pty,
    process::{self, Process},
    reader::Reader,
    tab::{Phase, Tab, exit_reason},
    *,
};
use crate::shell::{MotionReport, PtyBytes, Shell, Worker};
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::{UnixDatagram, UnixStream},
    },
    process::Command,
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::Instant,
};

const LONG: Duration = Duration::from_secs(10);

/// A program that runs until its terminal closes, however slow the machine is.
const IDLE: &str = "exec cat";

fn quiet() -> Wake {
    Arc::new(|| {})
}

/// A shell like that of a tab, but on a terminal that nobody looks at.
fn shell(script: &str) -> Process {
    // They stay open while the shells run. A closed terminal would hang up on them.
    static TERMINALS: Mutex<Vec<(libc::pid_t, File)>> = Mutex::new(Vec::new());
    let (master, slave) = pty();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    let shell = process::spawn(&command, &slave, None).unwrap();
    let mut terminals = TERMINALS.lock().unwrap();
    // SAFETY: signal zero only checks for the presence of the test process.
    terminals.retain(|(pid, _)| unsafe { libc::kill(*pid, 0) } == 0);
    terminals.push((shell.id(), master));
    shell
}

/// Whether the shell has ended. It is not reaped.
fn ended(pid: libc::pid_t, options: libc::c_int) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    let options = options | libc::WEXITED | libc::WNOWAIT;
    // SAFETY: info is writable during the call. WNOWAIT leaves the zombie to the loop.
    unsafe {
        let result = libc::waitid(libc::P_PID, pid as _, info.as_mut_ptr(), options);
        assert_eq!(result, 0);
        info.assume_init().si_pid != 0
    }
}

// A shell that has ended but is not reaped yet.
fn exited() -> Process {
    let child = shell("exit");
    assert!(ended(child.id(), 0));
    child
}

#[test]
fn exit_codes_and_signals_are_reported_as_shells_do() {
    for (script, reason) in [
        ("exit", "Exit 0"),
        ("exit 127", "Exit 127"),
        ("exit 255", "Exit 255"),
        ("kill -TERM $$", "Exit 143"),
        // This process ignores it, but a shell must not.
        ("kill -PIPE $$", "Exit 141"),
        ("kill -KILL $$", "Exit 137"),
    ] {
        let mut shell = shell(script);
        assert!(ended(shell.id(), 0));
        let status = shell.try_wait().unwrap().unwrap();
        assert_eq!(exit_reason(status), reason, "{script}");
    }
    // A program that cannot run has no exit code. The reason stays available.
    let (_master, slave) = pty();
    let mut missing = process::spawn(&Command::new("/var/empty/shell"), &slave, None).unwrap();
    assert!(ended(missing.id(), 0));
    for _ in 0..2 {
        let err = missing.try_wait().unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
    }
}

#[test]
fn a_shell_has_its_terminal_and_nothing_else() {
    let run = |program: &str, args: &[&str]| {
        let (mut master, slave) = pty();
        let mut command = Command::new(program);
        command.args(args);
        let mut child = process::spawn(&command, &slave, None).unwrap();
        drop(slave);
        let mut text = String::new();
        master.read_to_string(&mut text).unwrap();
        assert!(ended(child.id(), 0));
        child.try_wait().unwrap();
        text
    };
    // On macOS a new descriptor is not always close-on-exec at once, so any thread can have
    // one like this.
    // SAFETY: the call takes no pointers.
    let leak = unsafe { libc::fcntl(0, libc::F_DUPFD, 200) };
    assert!(leak >= 200, "{}", io::Error::last_os_error());
    // SAFETY: the descriptor was just opened. It gets one owner.
    let leak = unsafe { File::from_raw_fd(leak) };
    let open = run("/bin/ls", &["-1", "/dev/fd"]);
    let open: Vec<_> = open.lines().collect();
    assert_eq!(open[..3], ["0", "1", "2"]);
    assert!(!open.contains(&&*leak.as_raw_fd().to_string()), "{open:?}");
    // Only a program that has a terminal can open /dev/tty. /bin/sh gets hold of one by
    // itself, but this program does not.
    let copied = run("/bin/dd", &["if=/dev/tty", "count=0"]);
    assert!(copied.starts_with("0+0 records in"), "{copied}");
    // Ctrl+C reaches only what is in the foreground.
    let (mut master, slave) = pty();
    let mut child = process::spawn(&Command::new("/bin/cat"), &slave, None).unwrap();
    drop(slave);
    master.write_all(b"x\n").unwrap();
    // The terminal echoes the line, and then the program does.
    let mut echoes = [0; 6];
    master.read_exact(&mut echoes).unwrap();
    assert_eq!(&echoes, b"x\r\nx\r\n");
    master.write_all(b"\x03").unwrap();
    let start = Instant::now();
    while !ended(child.id(), libc::WNOHANG) {
        assert!(start.elapsed() < LONG, "Ctrl+C has no effect");
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = child.try_wait().unwrap().unwrap();
    assert_eq!(exit_reason(status), "Exit 130");
}

fn thread_cpu() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is writable during the call.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

fn started(master: File, shell: Process) -> Started {
    Started {
        master,
        shell,
        directory: None,
        startup: None,
    }
}

/// A tab on a loop that the test runs with `Io`.
fn attach(hub: &Hub, master: File, shell: Process, wake: Wake) -> Shell {
    attach_started(hub, started(master, shell), wake)
}

fn attach_started(hub: &Hub, started: Started, wake: Wake) -> Shell {
    let (tx, input) = mpsc::channel();
    let output = Arc::new(Mailbox::new(true));
    let outbox = Outbox::new(output.clone(), wake);
    let handle = Some(hub.attach(input, outbox, started));
    let mut ui = Shell::mock(tx, mpsc::channel().1);
    ui.ready = Some(Console { output, handle });
    ui
}

fn run(hub: &Hub) {
    let mut io = Io::new(hub.0.clone());
    loop {
        io.round();
        if io.tabs.is_empty() {
            return;
        }
    }
}

fn console(ui: &Shell) -> &Console {
    ui.ready.as_ref().unwrap()
}

fn close(ui: &Shell) {
    console(ui).handle.as_ref().unwrap().close();
}

fn type_in(ui: &Shell, bytes: &[u8]) {
    ui.send(Input::Write(PtyBytes::copy(bytes))).unwrap();
}

fn pty() -> (File, File) {
    let size = libc::winsize {
        ws_col: 80,
        ws_row: 24,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    open_pty(&size).unwrap()
}

fn make_raw(slave: &File) {
    let fd = slave.as_raw_fd();
    let mut attr = std::mem::MaybeUninit::uninit();
    // SAFETY: the slave is open. tcgetattr initializes the attributes.
    unsafe {
        assert_eq!(libc::tcgetattr(fd, attr.as_mut_ptr()), 0);
        libc::cfmakeraw(attr.as_mut_ptr());
        assert_eq!(libc::tcsetattr(fd, libc::TCSANOW, attr.as_ptr()), 0);
    }
}

// Both ends of a raw PTY. It holds at most 1 KiB of output. Reads and writes at
// the shell's end do not block.
fn raw_pty() -> (File, File) {
    let (master, slave) = pty();
    make_raw(&slave);
    // SAFETY: the slave is open.
    let result = unsafe { libc::fcntl(slave.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    assert_eq!(result, 0);
    (master, slave)
}

/// Output on its way to a UI that this test plays, and the wakes so far.
fn outbox(foreground: bool) -> (Outbox, Console, mpsc::Receiver<()>) {
    let (tx, wakes) = mpsc::channel();
    let output = Arc::new(Mailbox::new(foreground));
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let outbox = Outbox::new(output.clone(), wake);
    let console = Console {
        output,
        handle: None,
    };
    (outbox, console, wakes)
}

fn data(event: Option<Output>) -> Vec<u8> {
    match event {
        Some(Output::Data(bytes)) => bytes.as_slice().to_vec(),
        _ => panic!("missing output"),
    }
}

#[test]
fn arrivals_during_a_drain_share_the_wake_until_the_next_empty_read() {
    let (mut outbox, ui, wakes) = outbox(true);
    outbox.receive(b"abc");
    wakes.try_recv().unwrap();
    assert_eq!(data(ui.take()), b"abc");
    // The UI is parsing the last message. The mailbox is temporarily empty.
    for _ in 0..LIMIT / BATCH {
        assert!(!ui.stopped());
        outbox.receive(&[b'x'; BATCH]);
    }
    assert!(ui.stopped());
    assert!(wakes.try_recv().is_err());
    for _ in 0..LIMIT / BATCH {
        assert_eq!(data(ui.take()).len(), BATCH);
    }
    assert!(!ui.stopped());
    assert!(ui.take().is_none());

    outbox.receive(b"abc");
    wakes.try_recv().unwrap();
    assert_eq!(data(ui.take()), b"abc");
    // The UI empties the mailbox before the loop has told it.
    assert!(ui.take().is_none());
    outbox.mailbox.push(b"abc");
    assert_eq!(data(ui.take()), b"abc");
    outbox.tell();
    assert!(wakes.try_recv().is_err());
    // The other way round, one wake is enough for both.
    outbox.receive(b"abc");
    outbox.receive(b"def");
    wakes.try_recv().unwrap();
    assert!(wakes.try_recv().is_err());
    assert_eq!(data(ui.take()), b"abcdef");

    outbox.send(Output::End("done".into()));
    wakes.try_recv().unwrap();
    assert!(matches!(ui.take(), Some(Output::End(_))));
}

#[test]
fn a_wake_follows_whatever_the_ui_has_not_seen() {
    const BYTES: usize = 200_000;
    let (mut outbox, ui, wakes) = outbox(true);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for n in 0..BYTES {
                // Sweep the arrival across the moment the UI finds nothing left.
                for _ in 0..n % 97 {
                    std::hint::spin_loop();
                }
                outbox.receive(b"x");
            }
        });
        let mut seen = 0;
        while seen < BYTES {
            wakes.recv_timeout(LONG).unwrap();
            while let Some(event) = ui.take() {
                seen += data(Some(event)).len();
            }
        }
    });
}

#[test]
fn only_the_selected_tab_and_questions_wake_the_ui_at_once() {
    let (mut outbox, ui, wakes) = outbox(false);
    let long = [b'x'; 4 * QUESTION];
    for bytes in [b"progress 1".as_slice(), &long, b"\x1b[?2026h"] {
        outbox.receive(bytes);
        assert!(outbox.flush.is_some());
    }
    assert!(wakes.try_recv().is_err());
    outbox.tell();
    wakes.try_recv().unwrap();
    assert_eq!(outbox.flush, None);
    while ui.take().is_some() {}
    // A program asks at the end of its output, however long that is.
    for start in [b"".as_slice(), &long, &[&long[..], b"\x1b[31"].concat()] {
        outbox.receive(&[start, b"\x1b[6n"].concat());
        wakes.try_recv().unwrap();
        assert_eq!(outbox.flush, None);
        while ui.take().is_some() {}
    }
    // Text that looks like the rest of a question is none.
    outbox.receive(&[b'n'; 4 * QUESTION]);
    assert!(wakes.try_recv().is_err());
    // The UI has to make room.
    while !outbox.full {
        outbox.receive(&[b'x'; BATCH]);
    }
    wakes.try_recv().unwrap();
    while ui.take().is_some() {}
    ui.set_foreground(true);
    outbox.receive(b"shown");
    wakes.try_recv().unwrap();
}

struct Wait {
    /// The shell ended without a signal.
    exited: bool,
    elapsed: Duration,
    cpu: Duration,
    rounds: usize,
}

// Run the loop to EOF, then until the shell is gone or gets a signal. A socket whose
// peer has gone stays readable just like a closed PTY, whether or not the child runs.
fn wait_after_eof(child: Process, limit: Duration, closes: bool) -> Wait {
    let (master, peer) = UnixStream::pair().unwrap();
    drop(peer);
    let hub = Hub::new().unwrap();
    let ui = attach(&hub, OwnedFd::from(master).into(), child, quiet());
    let mut io = Io::new(hub.0.clone());
    let phase = |io: &Io| io.tabs.values().next().map(|tab| tab.phase);
    io.round();
    while phase(&io) == Some(Phase::Running) {
        io.round();
    }
    if let Some(tab) = io.tabs.values_mut().next() {
        tab.deadline = Some(Instant::now() + limit);
        // Input can still arrive. It must neither end the wait nor keep it busy.
        type_in(&ui, b"x");
    }
    let (start, used, mut rounds) = (Instant::now(), thread_cpu(), 0);
    let handle = console(&ui).handle.as_ref().unwrap();
    std::thread::scope(|scope| {
        if closes {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                handle.close();
            });
        }
        while phase(&io) == Some(Phase::Exiting) {
            io.round();
            rounds += 1;
        }
    });
    let (elapsed, cpu) = (start.elapsed(), thread_cpu() - used);
    let exited = io.tabs.is_empty();
    while !io.tabs.is_empty() {
        io.round();
    }
    Wait {
        exited,
        elapsed,
        cpu,
        rounds,
    }
}

#[test]
fn a_shell_that_is_already_exiting_ends_the_wait() {
    let wait = wait_after_eof(shell("sleep 0.1"), LONG, false);
    assert!(wait.exited);
    assert!(wait.elapsed < LONG / 2);
}

#[test]
fn a_shell_that_ended_before_the_loop_needs_no_wait() {
    let wait = wait_after_eof(exited(), LONG, false);
    assert!(wait.exited);
    assert!(wait.elapsed < LONG / 2);
}

#[test]
fn a_shell_that_keeps_running_uses_up_the_wait_without_spinning() {
    // The second wait outlasts the deadline that the loop knew of at first.
    for limit in [100, 200].map(Duration::from_millis) {
        // On a busy machine, the loop can be done waiting before this test sets the deadline.
        let mut waits = (0..20).map(|_| wait_after_eof(shell(IDLE), limit, false));
        let wait = waits.find(|wait| wait.elapsed > limit * 9 / 10).unwrap();
        assert!(!wait.exited);
        assert!(wait.cpu < Duration::from_millis(25), "{:?}", wait.cpu);
        // The loop will hear of the end. It does not look for it time and again.
        assert!(wait.rounds < 10, "{} rounds", wait.rounds);
    }
}

#[test]
fn closing_the_tab_interrupts_the_wait() {
    let wait = wait_after_eof(shell(IDLE), LONG, true);
    assert!(!wait.exited);
    assert!(wait.elapsed < LONG / 2);
}

/// End the shell of a tab without a loop.
fn finish(mut tab: Tab) {
    let pid = tab.pid() as libc::pid_t;
    tab.close();
    assert!(ended(pid, 0));
    tab.exited();
    tab.expire(Instant::now() + LONG);
    assert_eq!(tab.phase, Phase::Gone);
}

// A tab without a loop. The test decides what happens and when.
fn lone_tab(master: File, shell: Process, input: mpsc::Receiver<Input>) -> (Tab, Console) {
    let (outbox, console, _) = outbox(true);
    let closed = Arc::new(AtomicBool::new(false));
    let tab = Tab::new(
        1,
        started(master, shell),
        input,
        outbox,
        closed,
        Worker::start(),
    );
    (tab, console)
}

#[test]
fn a_shell_that_cannot_be_watched_is_looked_for_after_its_output_was_read() {
    let (master, mut slave) = raw_pty();
    slave.write_all(b"last").unwrap();
    // It opened nothing, so its terminal stays open like that of a background job.
    let (mut tab, ui) = lone_tab(master, shell("sleep 0.1"), mpsc::channel().1);
    let unwatched = io::Error::from_raw_os_error(libc::ESRCH);
    tab.start(Err(unwatched)).unwrap();
    let mut reader = Reader::new();
    while tab.wants_turn() {
        assert_eq!(tab.due(), None);
        tab.read(&mut reader, true, &AtomicBool::new(false))
            .unwrap();
    }
    assert_eq!(data(ui.take()), b"last");
    assert_eq!(tab.phase, Phase::Exiting);
    // Only this test decides when to give up.
    tab.deadline = None;
    let (start, mut looks) = (Instant::now(), 0);
    while tab.phase == Phase::Exiting {
        let due = tab.due().unwrap();
        assert!(due < Instant::now() + Duration::from_millis(2));
        assert!(start.elapsed() < LONG);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        tab.expire(Instant::now());
        looks += 1;
    }
    assert_eq!(tab.phase, Phase::Gone);
    assert!(looks > 1);
}

#[test]
fn a_shell_keeps_its_pid_until_both_signals_are_sent() {
    let (master, _slave) = raw_pty();
    let child = shell(IDLE);
    let pid = child.id();
    let (mut tab, _ui) = lone_tab(master, child, mpsc::channel().1);
    tab.start(Ok(())).unwrap();
    tab.close();
    assert!(matches!(tab.phase, Phase::HungUp(_)));
    let due = tab.due().unwrap();
    assert!(due <= Instant::now() + Duration::from_millis(100));
    // It ends before the second signal, and the loop hears of that.
    // SAFETY: the shell has not been reaped, so the PID is still its own.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert!(ended(pid, 0));
    tab.exited();
    tab.expire(due - Duration::from_millis(1));
    assert!(matches!(tab.phase, Phase::HungUp(_)));
    assert!(ended(pid, libc::WNOHANG), "reaped too early");
    tab.expire(due);
    assert_eq!(tab.phase, Phase::Gone);
}

// A shell that has begun to exit but whose output is still in the PTY.
fn exiting(name: &str, args: &[&str]) -> (File, Process) {
    let (master, slave) = pty();
    let mut command = Command::new(name);
    command.args(args).args(["-c", "echo last"]);
    let child = process::spawn(&command, &slave, None).unwrap();
    // Only the shell may keep the slave open, as in a tab.
    drop(slave);
    let start = Instant::now();
    let watch = || {
        let hub = Hub::new().unwrap();
        hub.0.register(hub::event(
            child.id() as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT,
            libc::NOTE_EXIT,
            1,
        ))
    };
    while watch().is_ok() {
        assert!(start.elapsed() < LONG);
        std::thread::sleep(Duration::from_millis(1));
    }
    (master, child)
}

#[test]
fn output_of_a_shell_that_ended_before_the_loop_is_delivered_without_delay() {
    let deliver = |name: &str, args: &[&str]| {
        let (master, child) = exiting(name, args);
        let hub = Hub::new().unwrap();
        let start = Instant::now();
        let ui = attach(&hub, master, child, quiet());
        std::thread::spawn(move || run(&hub));
        let mut bytes = Vec::new();
        loop {
            match ui.recv_output(LONG / 2) {
                Ok(Output::Data(data)) => bytes.extend_from_slice(data.as_slice()),
                Ok(Output::End(status)) => break assert_eq!(status, "Exit 0"),
                Ok(_) => panic!("unexpected output"),
                Err(e) => panic!("{name}: {e}"),
            }
        }
        assert_eq!(bytes, b"last\r\n", "{name}");
        start.elapsed()
    };
    for (name, args) in [
        ("/bin/bash", &["--noprofile", "--norc"][..]),
        ("/bin/zsh", &["-f"]),
    ] {
        // A hangup takes 100 ms. Leave room for a slow machine.
        let quick = |_| deliver(name, args) < Duration::from_millis(50);
        assert!((0..50).any(quick), "{name}");
    }
}

// Run the loop on this thread. `step` plays both the UI and the shell. It runs each
// time output is handed over, so its place among the reads is fixed: after the
// first 1 KiB of a batch, and after the last read of a batch that ends short.
fn drive(child: Process, step: impl Fn(usize, &Shell, &File) + Send + Sync + 'static) -> File {
    let (master, mut slave) = raw_pty();
    // The terminal outlives the tab, as with a job in the background.
    let _master = master.try_clone().unwrap();
    slave.write_all(&[b'a'; 1024]).unwrap();
    let state = Arc::new(Mutex::new(None));
    let wake = Arc::new({
        let state = state.clone();
        move || {
            let mut state = state.lock().unwrap();
            let (n, ui, slave): &mut (usize, Shell, File) = state.as_mut().unwrap();
            while ui.try_output().is_some() {}
            step(*n, ui, slave);
            *n += 1;
        }
    });
    let hub = Hub::new().unwrap();
    let ui = attach(&hub, master, child, wake);
    *state.lock().unwrap() = Some((0, ui, slave.try_clone().unwrap()));
    run(&hub);
    // The loop survives a panic in here. The test must not.
    assert!(!state.is_poisoned());
    let mut left = [0; 8];
    let err = slave.read(&mut left).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "{left:?}");
    slave
}

#[test]
fn input_during_or_after_a_batch_is_written_before_reading_on() {
    for at in [0, 1] {
        drive(shell(IDLE), move |n, ui, mut slave| {
            if n < at {
                slave.write_all(&[b'b'; 512]).unwrap();
            } else if n == at {
                slave.write_all(&[b'c'; 1024]).unwrap();
                type_in(ui, b"x");
            } else {
                let mut input = [0; 8];
                assert_eq!(slave.read(&mut input).unwrap(), 1);
                close(ui);
            }
        });
    }
}

#[test]
fn input_of_another_tab_is_written_before_reading_on() {
    let hub = Hub::new().unwrap();
    let (master, mut slave) = raw_pty();
    let (other, mut keyboard) = raw_pty();
    slave.write_all(&[b'a'; 1024]).unwrap();
    let state = Arc::new(Mutex::new((0, None)));
    let wake = Arc::new({
        let state = state.clone();
        let ends = Mutex::new((slave, keyboard.try_clone().unwrap()));
        move || {
            let mut state = state.lock().unwrap();
            let (n, tabs): &mut (usize, Option<[Shell; 2]>) = &mut state;
            let [tab, other] = tabs.as_ref().unwrap();
            let (slave, keyboard) = &mut *ends.lock().unwrap();
            while tab.try_output().is_some() {}
            if *n == 0 {
                // The batch would read on.
                slave.write_all(&[b'b'; 1024]).unwrap();
                type_in(other, b"x");
            } else {
                assert_eq!(keyboard.read(&mut [0; 8]).unwrap(), 1);
                close(tab);
                close(other);
            }
            *n += 1;
        }
    });
    let tab = attach(&hub, master, shell(IDLE), wake);
    let other = attach(&hub, other, shell(IDLE), quiet());
    state.lock().unwrap().1 = Some([tab, other]);
    run(&hub);
    assert_eq!(state.lock().unwrap().0, 2);
    assert_eq!(keyboard.read(&mut [0; 8]).unwrap_or(0), 0);
}

#[test]
fn a_round_reads_the_selected_tab_and_one_other() {
    let hub = Hub::new().unwrap();
    let mut io = Io::new(hub.0.clone());
    let mut tabs: Vec<_> = (0..4)
        .map(|n| {
            let (master, slave) = raw_pty();
            let ui = attach(&hub, master, shell(IDLE), quiet());
            ui.set_foreground(n == 2);
            (ui, slave)
        })
        .collect();
    io.round();
    for turn in 0..2 {
        for (_, slave) in &mut tabs {
            slave.write_all(b"a").unwrap();
        }
        // The one that has waited longest is next, however much the selected tab prints.
        let mut others = Vec::new();
        for round in 1..=3 {
            io.round();
            let read = |(ui, _): &(Shell, File)| ui.try_output().is_some();
            let read: Vec<_> = tabs.iter().map(read).collect();
            assert!(read[2], "turn {turn}: {read:?}");
            others.extend((0..4).filter(|&n| n != 2 && read[n]));
            assert_eq!(others.len(), round, "turn {turn}: {read:?}");
            tabs[2].1.write_all(b"a").unwrap();
        }
        others.sort_unstable();
        assert_eq!(others, [0, 1, 3], "turn {turn}");
        io.round();
        assert!(tabs[2].0.try_output().is_some());
    }
    drop(tabs);
    while !io.tabs.is_empty() {
        io.round();
    }
}

#[test]
fn a_resize_during_a_batch_is_applied_before_reading_on() {
    drive(shell(IDLE), |n, ui, mut slave| {
        if n == 0 {
            slave.write_all(&[b'b'; 1024]).unwrap();
            ui.send(Input::Resize(100, 30)).unwrap();
        } else {
            // SAFETY: winsize is plain data and stays writable during the call.
            let size = unsafe {
                let mut size: libc::winsize = std::mem::zeroed();
                let fd = slave.as_raw_fd();
                assert_eq!(libc::ioctl(fd, libc::TIOCGWINSZ, &mut size), 0);
                size
            };
            assert_eq!((size.ws_col, size.ws_row), (100, 30));
            close(ui);
        }
    });
}

#[test]
fn closing_the_tab_ends_a_batch() {
    drive(shell(IDLE), |n, ui, mut slave| {
        assert_eq!(n, 0, "the batch read on");
        slave.write_all(&[b'b'; 1024]).unwrap();
        close(ui);
    });
}

#[test]
fn input_after_the_shell_ended_is_not_written() {
    // A background job can still have the PTY open.
    drive(exited(), |n, ui, mut slave| {
        if n == 0 {
            slave.write_all(&[b'b'; 1024]).unwrap();
        }
        type_in(ui, b"x");
    });
}

#[test]
fn input_is_not_written_if_the_shell_ends_during_a_batch() {
    let child = shell(IDLE);
    let pid = child.id();
    drive(child, move |n, ui, mut slave| {
        if n == 0 {
            slave.write_all(&[b'b'; 1024]).unwrap();
            // SAFETY: the loop has not reaped the child, so the ID is still its own.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            assert!(ended(pid, 0));
            type_in(ui, b"x");
        }
    });
}

#[test]
fn the_rest_of_a_paste_is_not_written_after_the_shell_ended() {
    let (master, mut slave) = raw_pty();
    let child = shell(IDLE);
    let pid = child.id();
    let (tx, input) = mpsc::channel();
    let (mut tab, _ui) = lone_tab(master, child, input);
    tab.start(Ok(())).unwrap();
    let mut received = || {
        let read = || slave.read(&mut [0; 1024]).ok().filter(|&n| n > 0);
        std::iter::from_fn(read).sum::<usize>()
    };
    let go = AtomicBool::new(false);
    // More than the terminal takes.
    let paste = PtyBytes::Owned(vec![b'x'; 64 * 1024]);
    tx.send(Input::Write(paste)).unwrap();
    tab.typed(&go).unwrap();
    assert!(received() > 0);
    tab.write(&go).unwrap();
    assert!(received() > 0);
    // SAFETY: the tab has not reaped the shell, so the PID is still its own.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    assert!(ended(pid, 0));
    // The terminal has room again before the loop hears of the end.
    tab.write(&go).unwrap();
    assert_eq!(received(), 0);
    tab.close();
    assert_eq!(tab.phase, Phase::Gone);
}

#[test]
fn a_long_paste_gives_way_to_other_tabs() {
    // It takes 8 KiB at once.
    let (master, mut program) = UnixStream::pair().unwrap();
    program.set_nonblocking(true).unwrap();
    let (tx, input) = mpsc::channel();
    let master = File::from(OwnedFd::from(master));
    let (mut tab, _ui) = lone_tab(master, shell(IDLE), input);
    tab.start(Ok(())).unwrap();
    let mut received = || {
        let mut buf = [0; 8192];
        let n = program.read(&mut buf).unwrap_or(0);
        buf[..n].to_vec()
    };
    let paste: Vec<u8> = (0..6000).map(|i| (i % 251) as u8).collect();
    let send = |bytes| tx.send(Input::Write(PtyBytes::copy(bytes))).unwrap();
    // Another tab has input, too.
    let signaled = AtomicBool::new(true);
    send(&paste);
    tab.typed(&signaled).unwrap();
    assert_eq!(received(), paste[..4096]);
    // More input does not bring the next turn forward. Neither the reply nor the
    // key following it can pass the rest of the paste.
    let mut term = hayatty_vt::Terminal::new(80, 24, Default::default());
    term.feed_with_reply_bytes(b"\x1b[6n", |reply| tx.send(Input::Write(reply)).unwrap());
    send(b"next");
    tab.typed(&signaled).unwrap();
    assert_eq!(received(), b"");
    tab.write(&signaled).unwrap();
    assert_eq!(received(), paste[4096..]);
    tab.write(&signaled).unwrap();
    assert_eq!(received(), b"\x1b[1;1R");
    tab.write(&signaled).unwrap();
    assert_eq!(received(), b"next");
    finish(tab);
}

#[test]
fn a_stalled_motion_precedes_new_positions_and_the_next_key() {
    let (master, mut program) = UnixStream::pair().unwrap();
    program.set_nonblocking(true).unwrap();
    let (tx, input) = mpsc::channel();
    let ui = Shell::mock(tx, mpsc::channel().1);
    let master = File::from(OwnedFd::from(master));
    let (mut tab, _console) = lone_tab(master, shell(IDLE), input);
    tab.start(Ok(())).unwrap();
    let send = |bytes| ui.send_motion(MotionReport::copy(bytes)).unwrap();
    let first = b"\x1b[<32;999;1000M";
    let stalled = b"\x1b[<32;1000;1000M";
    let latest = b"\x1b[<32;1002;1000M";
    send(first);
    ui.send_reply(PtyBytes::copy(b"\x1b[1;1R"));
    send(stalled);
    // One write per turn. After the reply the writer has taken the next position.
    let signaled = AtomicBool::new(true);
    tab.typed(&signaled).unwrap();
    tab.write(&signaled).unwrap();
    send(b"\x1b[<32;1001;1000M");
    send(latest);
    type_in(&ui, b"k");
    tab.typed(&signaled).unwrap();
    for _ in 0..3 {
        tab.write(&signaled).unwrap();
    }
    let expected = [first.as_slice(), b"\x1b[1;1R", stalled, latest, b"k"].concat();
    let mut data = vec![0; expected.len()];
    program.read_exact(&mut data).unwrap();
    assert_eq!(data, expected);
    finish(tab);
}

#[test]
fn a_job_that_never_stops_printing_does_not_keep_the_tab_of_an_ended_shell() {
    let written = Arc::new(AtomicUsize::new(1024));
    drive(exited(), {
        let written = written.clone();
        move |n, _, mut slave| {
            assert!(n < 1000, "the tab stays");
            let more = slave.write(&[b'b'; 1024]).unwrap_or(0);
            written.fetch_add(more, Relaxed);
        }
    });
    // It read 64 KiB. The terminal holds the rest.
    let written = written.load(Relaxed);
    assert!(written < 70 * 1024, "{written}");
}

#[test]
fn a_full_mailbox_and_a_full_terminal_let_the_loop_sleep() {
    let (master, mut slave) = raw_pty();
    let hub = Hub::new().unwrap();
    let ui = attach(&hub, master, shell(IDLE), quiet());
    let mut io = Io::new(hub.0.clone());
    // More than the terminal takes, and nobody reads it.
    ui.send(Input::Write(PtyBytes::Owned(vec![b'x'; 64 * 1024])))
        .unwrap();
    let start = Instant::now();
    while !console(&ui).stopped() {
        assert!(start.elapsed() < LONG);
        let _ = slave.write(&[b'a'; 1024]);
        io.round();
    }
    // More output is waiting. The program writes it once there is room.
    while slave.write(&[b'a'; 1024]).is_ok() {}
    let handle = console(&ui).handle.as_ref().unwrap();
    let (start, mut rounds) = (Instant::now(), 0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            handle.close();
        });
        while start.elapsed() < Duration::from_millis(50) {
            io.round();
            rounds += 1;
        }
    });
    assert!(rounds < 10, "{rounds} rounds for nothing");
    while !io.tabs.is_empty() {
        io.round();
    }
    let taken = std::iter::from_fn(|| ui.try_output());
    let taken: usize = taken.map(|event| data(Some(event)).len()).sum();
    assert_eq!(taken, LIMIT);
}

#[test]
fn a_tab_writes_until_it_is_another_tabs_turn() {
    let (master, mut slave) = raw_pty();
    let (tx, input) = mpsc::channel();
    let (mut tab, _ui) = lone_tab(master, shell(IDLE), input);
    tab.start(Ok(())).unwrap();
    let mut turn = |inputs: usize, signaled| {
        for _ in 0..inputs {
            tx.send(Input::Write(PtyBytes::copy(b"x"))).unwrap();
        }
        tab.write(&AtomicBool::new(signaled)).unwrap();
        slave.read(&mut [0; 1024]).unwrap()
    };
    // Input for another tab is waiting. The rest follows, on a busy machine in two rounds.
    assert_eq!(turn(3, true), 1);
    let rest = turn(0, false);
    assert!(rest == 2 || rest == 1 && turn(0, false) == 1);
    // The terminal has room for all of it, but writing that takes too long.
    assert!(turn(1000, false) < 1000);
    assert!(tab.wants_events());
    finish(tab);
}

#[test]
fn input_before_the_terminal_was_opened_is_written() {
    let (master, mut slave) = raw_pty();
    let hub = Hub::new().unwrap();
    let mut io = Io::new(hub.0.clone());
    let (tx, input) = mpsc::channel();
    let (outbox, console, _wakes) = outbox(true);
    tx.send(Input::Write(PtyBytes::copy(b"early"))).unwrap();
    // The request came and went while a helper started the shell.
    let started = started(master, shell(IDLE));
    let handle = hub.attach(input, outbox, started);
    io.round();
    let mut input = [0; 8];
    assert_eq!(slave.read(&mut input).unwrap(), 5);
    drop(console);
    handle.close();
    while !io.tabs.is_empty() {
        io.round();
    }
}

// A source that returns `n` KiB in reads of 1 KiB, like a busy PTY.
fn busy(n: usize) -> (File, UnixDatagram) {
    let (master, slave) = UnixDatagram::pair().unwrap();
    let size: libc::c_int = 256 * 1024;
    // SAFETY: the option value is an int that lives through the call.
    let result = unsafe {
        libc::setsockopt(
            master.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            ptr::from_ref(&size).cast(),
            size_of_val(&size) as libc::socklen_t,
        )
    };
    assert_eq!(result, 0);
    master.set_nonblocking(true).unwrap();
    for _ in 0..n {
        assert_eq!(slave.send(&[b'a'; 1024]).unwrap(), 1024);
    }
    (OwnedFd::from(master).into(), slave)
}

// Read once. Return the size of the batch and the number of messages.
fn read_batch(signaled: bool, n: usize) -> (Option<usize>, usize) {
    let (mut master, _slave) = busy(n);
    let (mut outbox, ui, _wakes) = outbox(true);
    let signaled = AtomicBool::new(signaled);
    let batch = Reader::new()
        .read(&mut master, &mut outbox, LIMIT, true, &signaled)
        .unwrap();
    (batch, std::iter::from_fn(|| ui.take()).count())
}

#[test]
fn small_reads_reach_the_ui_as_one_large_batch() {
    // On a busy machine the time limit can end a batch early.
    assert!((0..100).any(|_| read_batch(false, 100) == (Some(64 * 1024), 1)));
}

#[test]
fn waiting_input_ends_a_batch_after_one_read() {
    assert_eq!(read_batch(true, 3), (Some(1024), 1));
}

#[test]
fn input_for_a_shell_that_has_ended_does_not_split_its_last_output() {
    let all_in_one_round = |_| {
        let hub = Hub::new().unwrap();
        let (master, _slave) = busy(32);
        let ui = attach(&hub, master, exited(), quiet());
        type_in(&ui, b"x");
        let mut io = Io::new(hub.0.clone());
        io.round();
        let read = LIMIT - console(&ui).output.room();
        while !io.tabs.is_empty() {
            io.round();
        }
        let output = std::iter::from_fn(|| ui.try_output());
        let output = output.take_while(|event| !matches!(event, Output::End(_)));
        let total: usize = output.map(|event| data(Some(event)).len()).sum();
        assert_eq!(total, 32 * 1024);
        read == 32 * 1024
    };
    // On a busy machine the time limit can end a batch early.
    assert!((0..100).any(all_in_one_round));
}

#[test]
fn a_program_in_the_background_gets_time_to_go_on_only_while_nobody_waits() {
    let hub = Hub::new().unwrap();
    let mut io = Io::new(hub.0.clone());
    let mut tab = || {
        let (master, slave) = raw_pty();
        let ui = attach(&hub, master, shell(IDLE), quiet());
        ui.set_foreground(false);
        io.round();
        (ui, slave)
    };
    let (flood, mut slave) = tab();
    let (other, waiting) = tab();
    // SAFETY: the descriptor is open. This program waits until it can write on.
    unsafe { libc::fcntl(slave.as_raw_fd(), libc::F_SETFL, 0) };
    let writer = std::thread::spawn(move || while slave.write(&[b'a'; 4096]).is_ok() {});
    let mut mean = |meanwhile: &dyn Fn()| {
        let (mut bytes, mut batches) = (0, 0);
        while batches < 100 {
            meanwhile();
            io.round();
            while other.try_output().is_some() {}
            let batch = LIMIT - console(&flood).output.room();
            batches += usize::from(batch > 0);
            bytes += batch;
            while flood.try_output().is_some() {}
        }
        bytes / batches
    };
    // Without the time to go on, a batch ends with the 1 KiB that the terminal holds. Try
    // again on a busy machine. The program can miss its time, and the loop can lose some.
    assert!((0..100).any(|_| mean(&|| {}) > 4 * 1024));
    // The other tab is in line whenever this one has its turn.
    let both = || drop((&waiting).write(b"x"));
    assert!((0..10).any(|_| mean(&both) < 2 * 1024));
    // The answer to what was typed may arrive at any moment.
    let typing = || type_in(&other, b"x");
    assert!((0..10).any(|_| mean(&typing) < 2 * 1024));
    drop((flood, other));
    while !io.tabs.is_empty() {
        io.round();
    }
    writer.join().unwrap();
}

#[test]
fn a_program_gets_time_to_go_on_only_if_no_other_tab_waits() {
    // Each read finds 1 KiB. The program needs three more tries for the next one.
    struct Program(usize);
    impl Read for Program {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            if self.0 % 4 == 1 {
                buf[..1024].fill(b'a');
                return Ok(1024);
            }
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
    let go = AtomicBool::new(false);
    let read = |refill, foreground| {
        let (mut outbox, ui, _wakes) = outbox(foreground);
        let batch = Reader::new()
            .read(&mut Program(0), &mut outbox, 32 * 1024, refill, &go)
            .unwrap();
        (batch, data(ui.take()).len())
    };
    assert_eq!(read(false, true), (Some(1024), 1024));
    assert_eq!(read(false, false), (Some(1024), 1024));
    // The UI of the selected tab gets the first part ahead of the rest.
    assert!((0..100).any(|_| read(true, true) == (Some(32 * 1024), 1024)));
    // A background tab hands over smaller pieces, but nothing ahead of the rest.
    assert!((0..100).any(|_| read(true, false) == (Some(32 * 1024), 16 * 1024)));
}

#[test]
fn the_mailbox_takes_reads_up_to_its_limit() {
    let (mut outbox, ui, _wakes) = outbox(true);
    // Large batches, then as many small ones as a slow program likes.
    for bytes in [BATCH, 1024, 1] {
        for i in 0..LIMIT / bytes {
            assert!(!outbox.full);
            assert_eq!(outbox.mailbox.room(), LIMIT - i * bytes);
            outbox.receive(&vec![b'x'; bytes]);
        }
        assert!(outbox.full);
        assert_eq!(outbox.mailbox.room(), 0);
        let events = std::iter::from_fn(|| ui.take()).count();
        assert_eq!(events, LIMIT / BATCH, "{bytes}");
        assert_eq!(outbox.mailbox.room(), LIMIT);
        outbox.full = false;
    }
}

#[test]
fn a_blocked_write_sleeps_then_finishes_in_order() {
    let (master, mut slave) = raw_pty();
    let hub = Hub::new().unwrap();
    let ui = attach(&hub, master, shell(IDLE), quiet());
    let sent: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
    let (received, cpu) = std::thread::scope(|scope| {
        // Dropping the tab ends the loop, even if an assertion fails.
        let ui = ui;
        let worker = scope.spawn(|| {
            let used = thread_cpu();
            run(&hub);
            thread_cpu() - used
        });
        // The PTY takes about 1 KiB. The rest waits until the shell reads, and
        // more input and output arrive in the meantime.
        for part in sent.chunks(1024) {
            type_in(&ui, part);
            slave.write_all(b"a").unwrap();
            assert!(ui.recv_output(LONG).is_ok());
            std::thread::sleep(Duration::from_millis(25));
        }
        let (start, mut received) = (Instant::now(), Vec::new());
        while received.len() < sent.len() && start.elapsed() < LONG {
            let mut buf = [0; 1024];
            match slave.read(&mut buf) {
                Ok(n) => received.extend_from_slice(&buf[..n]),
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        drop(ui);
        (received, worker.join().unwrap())
    });
    assert!(received == sent);
    assert!(cpu < Duration::from_millis(25), "{cpu:?}");
}

#[test]
fn input_wakes_a_loop_that_is_about_to_wait() {
    // A socket stands in for the terminal. The test sees the input within the microsecond
    // in which the loop looks for more and goes to sleep.
    let (master, mut slave) = UnixStream::pair().unwrap();
    slave.set_nonblocking(true).unwrap();
    let hub = Hub::new().unwrap();
    let master = OwnedFd::from(master).into();
    let ui = attach(&hub, master, shell(IDLE), quiet());
    std::thread::scope(|scope| {
        // Dropping the tab ends the loop, even if an assertion fails.
        let ui = ui;
        scope.spawn(|| run(&hub));
        for n in 0..20_000 {
            type_in(&ui, b"x");
            let start = Instant::now();
            while slave.read(&mut [0; 8]).is_err() {
                assert!(start.elapsed() < LONG, "input {n} is still waiting");
            }
            for _ in 0..n % 199 {
                std::hint::spin_loop();
            }
        }
    });
}

#[test]
fn nothing_is_lost_wherever_input_meets_the_loop() {
    let (master, mut slave) = raw_pty();
    let hub = Hub::new().unwrap();
    let ui = attach(&hub, master, shell(IDLE), quiet());
    let closed = AtomicBool::new(false);
    let (seen, arrivals) = mpsc::channel();
    // Reads end at multiples of 1 KiB. A lost or repeated one breaks a cycle of 251.
    let text: Vec<u8> = (0..251).cycle().take(251 + 1024).collect();
    let pause = |time| {
        let start = Instant::now();
        while start.elapsed() < time {
            std::hint::spin_loop();
        }
    };
    let (lost, intact) = std::thread::scope(|scope| {
        // Dropping the tab ends both threads, even if an assertion fails.
        struct Tab<'a>(Shell, &'a AtomicBool);
        impl Drop for Tab<'_> {
            fn drop(&mut self) {
                self.1.store(true, Relaxed);
            }
        }
        let tab = Tab(ui, &closed);
        let ui = &tab.0;
        scope.spawn(|| run(&hub));
        // A shell that never stops writing and reports each byte it reads.
        scope.spawn(|| {
            let mut at = 0;
            while !closed.load(Relaxed) {
                at = (at + slave.write(&text[at..][..1024]).unwrap_or(0)) % 251;
                let mut buf = [0; 8];
                let n = slave.read(&mut buf).unwrap_or(0);
                buf[..n].iter().for_each(|&b| seen.send(b).unwrap());
            }
        });
        let (mut byte, mut at, mut intact) = (0, 0, true);
        let lost = (0..2000).find(|round: &u64| {
            // Sweep the first byte across a batch, and the others across the
            // moment the loop has written the one before.
            pause(Duration::from_micros(round * 7 % 300));
            let sent = [byte, byte + 1, byte + 2];
            byte = (byte + 3) % 252;
            for b in sent {
                type_in(ui, &[b]);
                pause(Duration::from_nanos(round * 13 % 4000));
            }
            let arrived = sent.iter().all(|&b| arrivals.recv_timeout(LONG) == Ok(b));
            // Half of the time, let the queue fill up and stay full.
            while round % 16 < 8
                && let Some(Output::Data(bytes)) = ui.try_output()
            {
                for part in bytes.as_slice().chunks(251) {
                    intact &= *part == text[at..][..part.len()];
                    at = (at + part.len()) % 251;
                }
            }
            !arrived
        });
        (lost, intact)
    });
    assert_eq!(lost, None);
    assert!(intact);
}

/// A tab whose shell returns every line, on a hub whose thread runs.
fn echo(hub: &Hub) -> Shell {
    let script = "stty -echo; while read -r line; do echo \"<$line>\"; done";
    open(hub, script, quiet())
}

fn open(hub: &Hub, script: &str, wake: Wake) -> Shell {
    let script = script.to_owned();
    connect(hub, wake, move || {
        let (master, slave) = pty();
        make_raw(&slave);
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]);
        Ok(started(master, process::spawn(&command, &slave, None)?))
    })
}

fn connect(
    hub: &Hub,
    wake: Wake,
    connect: impl FnOnce() -> io::Result<Started> + Send + 'static,
) -> Shell {
    let (tx, input) = mpsc::channel();
    let mut ui = Shell::mock(tx, mpsc::channel().1);
    ui.ready = Some(start(Ok(hub), input, wake, connect));
    ui
}

fn ask(ui: &Shell, text: &str) {
    ui.send(Input::Write(PtyBytes::Owned(format!("{text}\n").into())))
        .unwrap();
    let mut bytes = Vec::new();
    while !bytes.ends_with(format!("<{text}>\n").as_bytes()) {
        bytes.extend(data(ui.recv_output(LONG).ok()));
    }
}

fn status(ui: &Shell) -> String {
    loop {
        match ui.recv_output(LONG).unwrap() {
            Output::End(status) => return status,
            Output::Data(_) => {}
            Output::Directory(_) => panic!("unexpected directory"),
        }
    }
}

#[test]
fn a_shell_that_does_not_start_delays_neither_running_tabs_nor_the_cleanup_of_others() {
    let hub = Hub::new().unwrap();
    let running = echo(&hub);
    ask(&running, "before");
    let mut blocked: Vec<_> = (0..2)
        .map(|_| {
            let (go, wait) = mpsc::channel::<()>();
            let (started, starts) = mpsc::channel();
            let tab = connect(&hub, quiet(), move || {
                started.send(()).unwrap();
                let _ = wait.recv();
                Err(io::Error::other("no answer"))
            });
            starts.recv_timeout(LONG).unwrap();
            (tab, go)
        })
        .collect();
    let (third, starts) = mpsc::channel();
    let next = connect(&hub, quiet(), move || {
        third.send(()).unwrap();
        Err(io::Error::other("its turn came"))
    });
    for n in 0..20 {
        ask(&running, &n.to_string());
    }
    // What has to be cleaned up does not wait for the shells that start.
    let (done, cleaned) = mpsc::channel();
    let clean = Box::new(move || done.send(()).unwrap());
    hub.0.help(clean, false).unwrap();
    cleaned.recv_timeout(LONG).unwrap();
    // Only two shells start at a time. The third follows as soon as one is through.
    std::thread::sleep(Duration::from_millis(20));
    assert!(starts.try_recv().is_err());
    let (tab, go) = blocked.pop().unwrap();
    drop(go);
    assert_eq!(status(&tab), "no answer");
    assert_eq!(status(&next), "its turn came");
    ask(&running, "after");
}

#[test]
fn a_tab_closed_while_its_shell_starts_ends_it_afterwards() {
    let hub = Hub::new().unwrap();
    let (go, wait) = mpsc::channel::<()>();
    let (begins, begun) = mpsc::channel();
    let (pid, pids) = mpsc::channel();
    let tab = connect(&hub, quiet(), move || {
        begins.send(()).unwrap();
        let _ = wait.recv();
        let (master, slave) = raw_pty();
        let child = shell("trap '' HUP; sleep 12 & wait");
        // The terminal stays open, so nothing else ends the shell.
        pid.send((child.id(), slave)).unwrap();
        Ok(started(master, child))
    });
    begun.recv_timeout(LONG).unwrap();
    drop(tab);
    // The third one never starts. Its turn comes after it was closed.
    let gate = mpsc::channel::<()>();
    let other = connect(&hub, quiet(), move || {
        let _ = gate.1.recv();
        Err(io::ErrorKind::Other.into())
    });
    let unused = Arc::new(AtomicBool::new(false));
    drop(connect(&hub, quiet(), {
        let unused = unused.clone();
        move || {
            unused.store(true, Relaxed);
            Err(io::ErrorKind::Other.into())
        }
    }));
    drop((go, gate.0));
    status(&other);
    let (pid, _slave) = pids.recv_timeout(LONG).unwrap();
    let start = Instant::now();
    // SAFETY: signal zero only checks for the presence of the test process.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(start.elapsed() < LONG, "the shell was not ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!unused.load(Relaxed));
}

// A panic without the report on stderr.
fn unwind() -> ! {
    std::panic::resume_unwind(Box::new(()))
}

#[test]
fn a_panic_ends_only_its_own_tab() {
    let hub = Hub::new().unwrap();
    let kept = echo(&hub);
    ask(&kept, "before");
    // While a shell starts.
    let tab = connect(&hub, quiet(), || unwind());
    assert_eq!(status(&tab), "起動の処理が異常終了した");
    // While its output is read, and again when its end is reported.
    let armed = Arc::new(AtomicBool::new(false));
    let (woken, wakes) = mpsc::channel();
    let wake = Arc::new({
        let armed = armed.clone();
        move || {
            if armed.load(Relaxed) {
                let _ = woken.send(());
                unwind()
            }
        }
    });
    let tab = open(&hub, "echo $$; exec cat", wake);
    let mut line = Vec::new();
    while !line.ends_with(b"\n") {
        line.extend(data(tab.recv_output(LONG).ok()));
    }
    let pid: i32 = String::from_utf8(line).unwrap().trim().parse().unwrap();
    // The next output wakes the UI only if it has found nothing more.
    assert!(tab.try_output().is_none());
    armed.store(true, Relaxed);
    type_in(&tab, b"x");
    // There is no wake for output that the UI takes before the loop is done with it.
    wakes.recv_timeout(LONG).unwrap();
    assert_eq!(status(&tab), "端末の処理が異常終了した");
    // SAFETY: signal zero only checks for the presence of the test process.
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the shell still runs");
    ask(&kept, "after");
    ask(&echo(&hub), "new");
}

#[test]
fn small_output_of_tabs_in_the_background_shares_a_wake() {
    let hub = Hub::new().unwrap();
    let (tx, wakes) = mpsc::channel();
    let wake: Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let tabs: Vec<_> = (0..4)
        .map(|_| {
            let (master, slave) = raw_pty();
            let ui = attach(&hub, master, shell(IDLE), wake.clone());
            ui.set_foreground(false);
            (ui, slave)
        })
        .collect();
    std::thread::scope(|scope| {
        // Dropping the tabs ends the loop, even if an assertion fails.
        let mut tabs = tabs;
        scope.spawn(|| run(&hub));
        // Like the app, look at every tab after a wake, and only then.
        let take = |tabs: &[(Shell, File)]| -> usize {
            tabs.iter()
                .flat_map(|(ui, _)| std::iter::from_fn(|| ui.try_output()))
                .map(|event| data(Some(event)).len())
                .sum()
        };
        let (start, mut woken, mut missing) = (Instant::now(), 0, 0);
        while start.elapsed() < Duration::from_millis(100) {
            for (_, slave) in &mut tabs {
                missing += slave.write(b"tick").unwrap_or(0);
            }
            std::thread::sleep(Duration::from_micros(100));
            let news = wakes.try_iter().count();
            if news > 0 {
                woken += news;
                missing -= take(&tabs);
            }
        }
        let most = tabs.len() * (start.elapsed().as_millis() as usize / 4 + 1);
        assert!(woken <= most, "{woken} wakes, not at most {most}");
        while missing > 0 {
            wakes.recv_timeout(LONG).expect("output without a wake");
            missing -= take(&tabs);
        }
        // A question does not wait for the others. Leave room for a slow machine.
        let ask = |_| {
            std::thread::sleep(Duration::from_millis(5));
            take(&tabs);
            wakes.try_iter().for_each(drop);
            let start = Instant::now();
            (&tabs[0].1).write_all(b"\x1b[6n").unwrap();
            wakes.recv_timeout(LONG).unwrap();
            start.elapsed()
        };
        let quickest = (0..50).map(ask).min().unwrap();
        assert!(quickest < Duration::from_millis(2), "{quickest:?}");
    });
}

#[test]
fn steady_output_in_the_background_does_not_put_off_the_wake() {
    let hub = Hub::new().unwrap();
    let (tx, wakes) = mpsc::channel();
    let wake: Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let (master, mut slave) = raw_pty();
    let ui = attach(&hub, master, shell(IDLE), wake);
    ui.set_foreground(false);
    let mut io = Io::new(hub.0.clone());
    io.round();
    let (mut sent, mut woken) = (0, 0);
    // One is due every 4 ms. If it were put off, it would come once the mailbox is full.
    while woken < 5 {
        assert!(sent < LIMIT, "{woken} wakes");
        sent += slave.write(b"x").unwrap_or(0);
        io.round();
        if wakes.try_iter().count() > 0 {
            woken += 1;
            while ui.try_output().is_some() {}
        }
    }
    drop(ui);
    while !io.tabs.is_empty() {
        io.round();
    }
}

#[test]
fn the_folder_is_reported_before_the_first_output() {
    let (master, mut slave) = raw_pty();
    slave.write_all(b"prompt").unwrap();
    let hub = Hub::new().unwrap();
    let mut started = started(master, shell(IDLE));
    started.directory = Some("/tmp".into());
    let ui = attach_started(&hub, started, quiet());
    let mut io = Io::new(hub.0.clone());
    let start = Instant::now();
    let first = loop {
        io.round();
        if let Some(event) = ui.try_output() {
            break event;
        }
        assert!(start.elapsed() < LONG);
    };
    assert!(matches!(first, Output::Directory(_)));
    drop(ui);
    while !io.tabs.is_empty() {
        io.round();
    }
}
