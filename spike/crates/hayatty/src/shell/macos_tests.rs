use super::*;
use std::{
    fs::{OpenOptions, remove_file},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    process::Command,
    ptr,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(3);
// On a busy machine, a new script can take many seconds to start.
const START_LIMIT: Duration = Duration::from_secs(30);

#[test]
fn new_shell_uses_hayatty_colors_even_when_the_launcher_disables_them() {
    let mut cmd = Command::new("/usr/bin/env");
    cmd.env_clear().envs([
        ("TERM", "dumb"),
        ("TERM_PROGRAM", "other"),
        ("TERM_PROGRAM_VERSION", "other"),
        ("COLORTERM", ""),
        ("NO_COLOR", "1"),
        ("FORCE_COLOR", "0"),
        ("KEEP", "yes"),
    ]);
    set_terminal_environment(&mut cmd);
    let output = cmd.output().unwrap();
    assert!(output.status.success());
    let vars = String::from_utf8(output.stdout).unwrap();
    let mut lines: Vec<_> = vars.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "COLORTERM=truecolor",
            "KEEP=yes",
            "TERM=xterm-256color",
            "TERM_PROGRAM=hayatty",
            concat!("TERM_PROGRAM_VERSION=", env!("CARGO_PKG_VERSION")),
        ]
    );
}

#[test]
fn shell_lang_defaults_to_utf8_only_when_missing_or_empty() {
    use std::{collections::BTreeMap, ffi::OsStr};

    for lang in [None, Some(""), Some("C"), Some("ja_JP.UTF-8")] {
        let mut vars = BTreeMap::new();
        if let Some(value) = lang {
            vars.insert("LANG".into(), value.into());
        }
        set_shell_lang(&mut vars);
        let actual = &vars[OsStr::new("LANG")];
        match lang {
            None | Some("") => assert!(actual.to_str().unwrap().ends_with(".UTF-8")),
            Some(expected) => assert_eq!(actual.as_os_str(), OsStr::new(expected)),
        }
        assert_eq!(vars.len(), 1);
    }

    let mut vars = BTreeMap::from([
        ("LC_ALL".into(), "C".into()),
        ("LC_CTYPE".into(), "ja_JP.UTF-8".into()),
    ]);
    set_shell_lang(&mut vars);
    assert_eq!(vars[OsStr::new("LC_ALL")], "C");
    assert_eq!(vars[OsStr::new("LC_CTYPE")], "ja_JP.UTF-8");
}

#[test]
fn shell_lang_checks_the_system_locale_before_using_it() {
    assert_eq!(shell_locale("ja", Some("JP")), "ja_JP.UTF-8");
    assert_eq!(shell_locale("zz", Some("ZZ")), "en_US.UTF-8");
    assert_eq!(shell_locale("ja", None), "en_US.UTF-8");
}

// Report only synthetic PIDs. Do not load the user's interactive shell configuration.
fn start(text: &str) -> (Shell, Vec<i32>) {
    let command = script(&format!("#!/bin/sh\n{text}"));
    let started = open(&command);
    remove_file(command).unwrap();
    started
}

// macOS takes about 100 ms to check a new script. Repeated runs share one file.
fn script(text: &str) -> PathBuf {
    let command = std::env::temp_dir().join(format!("hayatty-shell-{}", getrandom::u64().unwrap()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&command)
        .unwrap();
    writeln!(file, "{text}").unwrap();
    command
}

// The process IDs, if the line is complete and has nothing else.
fn process_ids(line: &[u8]) -> Option<Vec<i32>> {
    let line = std::str::from_utf8(line).ok()?.strip_suffix('\n')?;
    let ids = line
        .split_whitespace()
        .map(|s| s.parse().ok())
        .collect::<Option<Vec<i32>>>()?;
    (!ids.is_empty() && ids.iter().all(|&pid| pid > 0)).then_some(ids)
}

fn open(command: &Path) -> (Shell, Vec<i32>) {
    let launch = Launch {
        command: command.into(),
        dir: std::env::temp_dir(),
        ..Launch::shell()
    };
    let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
    let ids = reported_ids(&shell);
    (shell, ids)
}

/// Wait until a new shell runs and has reported its process IDs.
fn reported_ids(shell: &Shell) -> Vec<i32> {
    let mut text = Vec::new();
    loop {
        match shell.recv_output(START_LIMIT).unwrap() {
            Output::Data(data) => text.extend_from_slice(data.as_slice()),
            Output::End(reason) => panic!("No process IDs: {reason}"),
            Output::Directory(_) => panic!("unexpected inherited directory"),
        }
        // Rarely, sh first warns that a new job is already in its own process group.
        let mut lines = text.split_inclusive(|b| *b == b'\n');
        if let Some(ids) = lines.find_map(process_ids) {
            return ids;
        }
    }
}

fn assert_exited(shell: &Shell, expected: &str) {
    loop {
        match shell.recv_output(LIMIT).unwrap() {
            Output::End(reason) => return assert_eq!(reason, expected),
            Output::Data(_) => {}
            Output::Directory(_) => panic!("unexpected inherited directory"),
        }
    }
}

/// Make a shell exit. Return whether its tab learned of that without a hangup, which takes
/// 100 ms. The time until the shell is gone does not count, because it depends on the machine.
fn exits_without_hangup(shell: &Shell, pid: i32, exit: impl FnOnce()) -> bool {
    let mut event = libc::kevent {
        ident: pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: ptr::null_mut(),
    };
    let limit = libc::timespec {
        tv_sec: LIMIT.as_secs() as libc::time_t,
        tv_nsec: 0,
    };
    // SAFETY: the new descriptor gets one owner.
    let queue = unsafe { OwnedFd::from_raw_fd(libc::kqueue()) };
    let fd = queue.as_raw_fd();
    // SAFETY: one initialized change, and no room for events.
    let watched = unsafe { libc::kevent(fd, &event, 1, ptr::null_mut(), 0, ptr::null()) };
    assert_eq!(watched, 0);
    exit();
    // SAFETY: no changes, and room for one event.
    let ended = unsafe { libc::kevent(fd, ptr::null(), 0, &mut event, 1, &limit) };
    assert_eq!(ended, 1, "the shell still runs");
    let start = Instant::now();
    assert_exited(shell, "Exit 0");
    start.elapsed() < Duration::from_millis(50)
}

fn exists(pid: i32) -> bool {
    // Signal zero only checks for the presence of the test process.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn assert_gone(ids: &[i32]) {
    let start = Instant::now();
    while let Some(pid) = ids.iter().find(|&&pid| exists(pid)) {
        assert!(start.elapsed() < LIMIT, "process {pid} still exists");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Answers every line with that line.
const ECHO: &str = "stty -echo; echo $$; while read -r line; do echo \"<$line>\"; done";

/// Type a line and return the time until the answer to it.
fn ask(shell: &Shell, line: &str) -> Duration {
    ask_while(shell, line, || {})
}

fn ask_while(shell: &Shell, line: &str, meanwhile: impl Fn()) -> Duration {
    let start = Instant::now();
    let input = PtyBytes::Owned(format!("{line}\n").into());
    shell.send(Input::Write(input)).unwrap();
    let (mut bytes, answer) = (Vec::new(), format!("<{line}>\r\n"));
    while !bytes.ends_with(answer.as_bytes()) {
        assert!(start.elapsed() < LIMIT, "no answer to {line}");
        meanwhile();
        match shell.recv_output(Duration::from_micros(100)) {
            Ok(Output::Data(data)) => bytes.extend_from_slice(data.as_slice()),
            Ok(_) => panic!(),
            Err(_) => {}
        }
    }
    start.elapsed()
}

/// Run the calling test again in a process of its own, because other tests start threads
/// and shells at the same time. That process gets `vars`, too. Return whether this is it.
fn alone(test: &str, vars: &[(&str, &str)]) -> bool {
    const CHILD: &str = "HAYATTY_TEST_ALONE";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("shell::macos_tests::{test}")])
        .env(CHILD, "1")
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn threads() -> usize {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: info is writable for all of its size. All zeros are valid, too.
    let info = unsafe {
        let pid = std::process::id() as libc::c_int;
        let to = info.as_mut_ptr().cast();
        assert_eq!(
            libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, to, size),
            size
        );
        info.assume_init()
    };
    info.pti_threadnum as usize
}

fn wait_full(shell: &Shell) {
    let start = Instant::now();
    while !shell.ready.as_ref().unwrap().stopped() {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn shell_exit_is_reaped_without_another_keystroke_or_dropping_the_tab() {
    let (shell, pids) = start("echo $$");
    assert!(matches!(shell.recv_output(LIMIT), Ok(Output::End(_))));
    assert_gone(&pids);
    drop(shell);
}

#[test]
fn the_tab_learns_the_exit_code_or_the_signal() {
    for (end, reason) in [
        ("exit 3", "Exit 3"),
        ("false; exit", "Exit 1"),
        ("kill -TERM $$", "Exit 143"),
    ] {
        let (shell, ids) = start(&format!("echo $$; {end}"));
        assert_exited(&shell, reason);
        assert_gone(&ids);
    }
}

#[test]
fn exit_is_reported_without_the_hangup_delay() {
    // Skip startup files and the history that bash would save on exit.
    let command = script(
        "#!/bin/sh
echo $$; read -r shell
exec /usr/bin/env -i HOME=/var/empty TERM=dumb PS1='ready> ' /bin/$shell",
    );
    let exits_quickly = |name: &str| {
        let (shell, ids) = open(&command);
        let enter = |line: &str| {
            let line = PtyBytes::Owned(format!("{line}\n").into());
            shell.send(Input::Write(line)).unwrap();
        };
        enter(name);
        let mut text = Vec::new();
        while !text.windows(7).any(|s| s == b"ready> ") {
            let Output::Data(data) = shell.recv_output(LIMIT).unwrap() else {
                panic!()
            };
            text.extend_from_slice(data.as_slice());
        }
        let quick = exits_without_hangup(&shell, ids[0], || enter("exit"));
        assert_gone(&ids);
        quick
    };
    let quick = ["zsh -f", "bash --noprofile --norc"]
        .map(|name| (0..20).filter(|_| exits_quickly(name)).count());
    remove_file(&command).unwrap();
    // Leave room for a slow machine to miss a few.
    assert!(
        quick.iter().all(|&n| n > 10),
        "zsh and bash skipped the delay {quick:?} times out of 20"
    );
}

#[test]
fn output_right_before_exit_is_complete() {
    let command =
        script("#!/bin/sh\nstty -echo; echo $$; read -r go; printf '%065532ddone' 0; exit");
    for _ in 0..20 {
        let (shell, ids) = open(&command);
        shell.send(Input::Write(PtyBytes::copy(b"\n"))).unwrap();
        let mut bytes = Vec::new();
        while let Output::Data(data) = shell.recv_output(LIMIT).unwrap() {
            bytes.extend_from_slice(data.as_slice());
        }
        assert_eq!(bytes.len(), 64 * 1024);
        assert!(bytes.ends_with(b"done"));
        assert_gone(&ids);
    }
    remove_file(command).unwrap();
}

#[test]
fn a_shell_that_outlives_its_terminal_is_killed() {
    // Unlike bash and zsh, dash does not open /dev/tty and so can close the PTY. It must not
    // get to its end if the signal reaches its child first.
    let command = script(
        "#!/bin/dash
trap '' HUP; sleep 12 </dev/null >/dev/null 2>&1 &
echo $$ $!; exec </dev/null >/dev/null 2>&1; wait; exec sleep 12",
    );
    for close in [false, true] {
        let (shell, ids) = open(&command);
        if close {
            // Close the tab while its thread waits for the shell to exit.
            std::thread::sleep(Duration::from_millis(30));
            drop(shell);
        } else {
            // Its terminal has gone, so it is killed after ignoring the hangup.
            assert_exited(&shell, "Exit 137");
        }
        assert_gone(&ids);
    }
    remove_file(command).unwrap();
}

#[test]
fn input_left_over_at_exit_does_not_delay_or_fail_it() {
    let command = script("#!/bin/sh\nstty raw -echo; echo $$; head -c 1 >/dev/null; exit");
    let quick = (0..20)
        .filter(|_| {
            let (shell, ids) = open(&command);
            // Nothing reads all of this, so the shell exits with some still to write.
            let bytes = PtyBytes::Owned(vec![b'a'; 256 * 1024]);
            let paste = || shell.send(Input::Write(bytes)).unwrap();
            let quick = exits_without_hangup(&shell, ids[0], paste);
            assert_gone(&ids);
            quick
        })
        .count();
    remove_file(command).unwrap();
    assert!(quick > 10, "skipped the delay {quick} times out of 20");
}

#[test]
fn a_job_that_ignores_hangups_survives_the_exit_of_its_shell() {
    // Only closing the tab ends such a job, as nohup promises.
    let (shell, ids) = start("trap '' HUP; sleep 3 </dev/null >/dev/null 2>&1 & echo $$ $!; exit");
    assert_exited(&shell, "Exit 0");
    assert_gone(&ids[..1]);
    assert!(exists(ids[1]));
    // SAFETY: the job was started above and still runs under this PID.
    unsafe { libc::kill(ids[1], libc::SIGKILL) };
    assert_gone(&ids[1..]);
}

#[test]
fn closing_tabs_and_workspaces_reaps_only_their_processes() {
    let mut app = crate::app::tests::app();
    let (tab, first) = start("trap '' HUP; sleep 12 & echo $$ $!; wait");
    let (other, second) = start("echo $$; sleep 12");
    let (kept, survivor) = start("echo $$; sleep 12");
    app.spaces[0].tabs[0].shell = Some(tab);
    app.spaces[0].tabs[1].shell = Some(kept);
    app.spaces[1].tabs[0].shell = Some(other);
    app.close(0);
    assert_gone(&first);
    assert!(exists(second[0]));
    assert!(!app.remove_space(1));
    assert_gone(&second);
    assert!(exists(survivor[0]));
    drop(app);
    wait_for_shutdown();
    assert!(!exists(survivor[0]));
}

// 保存先は環境変数で決まるので、設定フォルダを変えた子プロセスで試す。
#[test]
fn ending_the_app_saves_its_layout_and_reaps_every_shell() {
    const CHILD: &str = "HAYATTY_TEST_END_APP";
    if std::env::var_os(CHILD).is_some() {
        let mut app = crate::app::tests::app();
        app.spaces[0].tabs[1].custom_name = Some("build".into());
        let (stubborn, first) = start("trap '' HUP; echo $$; sleep 12");
        let (other, second) = start("echo $$; sleep 12");
        app.spaces[0].tabs[1].shell = Some(stubborn);
        app.spaces[1].tabs[0].shell = Some(other);
        let app = std::cell::RefCell::new(app);
        let size = objc2_foundation::NSSize::new(900., 600.);
        // ほかの処理が使っている間は、触らずに戻る。
        let busy = app.borrow_mut();
        crate::platform::finish(&app, size);
        drop(busy);
        assert!(exists(first[0]) && exists(second[0]));
        // もう一度呼ばれても、同じ配置を書く。
        for _ in 0..2 {
            crate::platform::finish(&app, size);
            assert!(!exists(first[0]) && !exists(second[0]));
            assert_eq!(crate::session::window_size(), Some((900, 600)));
            let mut next = crate::app::App::empty(900, 600, Arc::new(|| {}));
            assert!(crate::session::restore(&mut next, false));
            assert_eq!(next.spaces.len(), app.borrow().spaces.len());
            assert_eq!(next.spaces[0].tabs[1].display_name(), "build");
        }
        return;
    }
    let root = std::env::temp_dir().join(format!("hayatty-end-app-{}", std::process::id()));
    let dir = root.join("hayatty");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "restore-workspaces = true\n").unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env(crate::preferences::TEST_CONFIG_HOME, &root)
        .output()
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn closing_a_tab_reaps_a_shell_that_writes_on_hangup() {
    let (shell, ids) = start("trap 'echo goodbye; exit 0' HUP; echo $$; read -r line");
    drop(shell);
    assert_gone(&ids);
}

#[test]
fn closing_a_tab_ends_whatever_is_left_of_its_foreground_job() {
    // The first process gives the job its number, but it can end before the others.
    let (gone, dies, stays) = ("echo $$", "echo $$; exec sleep 12", "trap \"\" HUP; ");
    for (first, last) in [
        (gone.into(), stays),
        (dies.into(), stays),
        (format!("{stays}{dies}"), ""),
        (gone.into(), ""),
    ] {
        let (shell, ids) = start(&format!(
            "set -m; /bin/sh -c '{first}' | \
             /bin/sh -c '{last}read first; echo $PPID $first $$; exec sleep 12'"
        ));
        // SAFETY: this only asks for the group of a process that was started above.
        assert_eq!(unsafe { libc::getpgid(ids[2]) }, ids[1]);
        if first == gone {
            assert_gone(&ids[1..2]);
        }
        drop(shell);
        assert_gone(&ids);
    }
}

#[test]
fn closing_a_tab_spares_its_jobs_in_the_background() {
    let (shell, ids) = start("set -m; sleep 12 & echo $$ $!; wait");
    drop(shell);
    // All signals have been sent by the time the shell is reaped.
    assert_gone(&ids[..1]);
    assert!(exists(ids[1]));
    // SAFETY: the job was started above and still runs under this PID.
    unsafe { libc::kill(ids[1], libc::SIGKILL) };
}

#[test]
fn closing_a_blocked_paste_releases_the_foreground_job() {
    let (shell, ids) =
        start("stty raw -echo; set -m; /bin/sh -c 'trap \"\" HUP; echo $PPID $$; exec sleep 12'");
    assert_ne!(ids[0], ids[1]);
    // SAFETY: query the foreground process created by the synthetic shell.
    assert_eq!(unsafe { libc::getpgid(ids[1]) }, ids[1]);
    shell
        .send(Input::Write(PtyBytes::Owned(vec![b'a'; 1024 * 1024])))
        .unwrap();
    std::thread::sleep(Duration::from_millis(60));
    drop(shell);
    assert_gone(&ids);
}

#[test]
fn a_partial_write_resumes_and_final_output_precedes_exit() {
    let (shell, ids) = start("stty raw -echo; echo $$; sleep 0.1; head -c 131072 | wc -c");
    shell
        .send(Input::Write(PtyBytes::Owned(vec![b'a'; 131072])))
        .unwrap();
    let mut bytes = Vec::new();
    while let Output::Data(data) = shell.recv_output(LIMIT).unwrap() {
        bytes.extend_from_slice(data.as_slice());
    }
    assert_eq!(String::from_utf8(bytes).unwrap().trim(), "131072");
    assert_gone(&ids);
}

#[test]
fn full_output_still_accepts_resize_input_and_close() {
    let full = pty::LIMIT;
    let (shell, ids) = start(&format!(
        "stty -echo; echo $$; read -r go; head -c {full} /dev/zero; read -r line; stty size; echo \"$line\"; head -c {} /dev/zero",
        4 * full
    ));
    let write = |s: &[u8]| shell.send(Input::Write(PtyBytes::copy(s))).unwrap();
    write(b"go\n");
    wait_full(&shell);
    shell.send(Input::Resize(100, 30)).unwrap();
    write(b"ok\n");
    let mut bytes = Vec::new();
    while bytes.len() < full + b"30 100\r\nok\r\n".len() {
        let Output::Data(data) = shell.recv_output(LIMIT).unwrap() else {
            panic!()
        };
        bytes.extend_from_slice(data.as_slice());
    }
    assert!(bytes[..full].iter().all(|b| *b == 0));
    assert!(bytes[full..].starts_with(b"30 100\r\nok\r\n"));
    wait_full(&shell);
    drop(shell);
    assert_gone(&ids);
}

#[test]
fn all_data_precedes_exit_across_multiple_pauses() {
    let size = 4 * pty::LIMIT;
    let (shell, ids) = start(&format!(
        "stty raw -echo; echo $$; head -c 1 >/dev/null; head -c {size} /dev/zero; printf done"
    ));
    shell.send(Input::Write(PtyBytes::copy(b"x"))).unwrap();
    let mut bytes = Vec::new();
    // Nothing but the room in the queue restarts the reads.
    for pause in 1..=3 {
        wait_full(&shell);
        while bytes.len() < pause * pty::LIMIT {
            let Output::Data(data) = shell.recv_output(LIMIT).unwrap() else {
                panic!()
            };
            bytes.extend_from_slice(data.as_slice());
        }
    }
    while let Output::Data(data) = shell.recv_output(LIMIT).unwrap() {
        bytes.extend_from_slice(data.as_slice());
    }
    assert_eq!(bytes.len(), size + 4);
    assert!(bytes[..size].iter().all(|b| *b == 0));
    assert_eq!(&bytes[size..], b"done");
    assert_gone(&ids);
}

#[test]
fn twenty_shells_need_no_more_threads_than_one() {
    // Without LANG, the first shell asks macOS for the locale. That starts threads of the
    // system in this process, and they stay for seconds after the answer.
    let lang = [("LANG", "en_US.UTF-8")];
    if !alone("twenty_shells_need_no_more_threads_than_one", &lang) {
        return;
    }
    let command = script(&format!("#!/bin/sh\n{ECHO}"));
    let before = threads();
    let settled = || {
        let start = Instant::now();
        // The helpers end when no shell is left to start.
        while threads() > before + 1 {
            assert!(start.elapsed() < LIMIT, "{} threads", threads());
            std::thread::sleep(Duration::from_millis(1));
        }
        threads()
    };
    let (first, mut ids) = open(&command);
    assert_eq!(ids.len(), 1);
    let mut shells = vec![first];
    assert_eq!(settled(), before + 1);
    let launch = || Launch {
        command: command.clone(),
        dir: std::env::temp_dir(),
        ..Launch::shell()
    };
    shells.extend((1..20).map(|_| Shell::open(launch(), 80, 24, Arc::new(|| {}))));
    let mut most = 0;
    for shell in &shells[1..] {
        let next = reported_ids(shell);
        assert_eq!(next.len(), 1);
        assert!(!ids.contains(&next[0]));
        ids.push(next[0]);
        most = most.max(threads());
    }
    for turn in 0..3 {
        for (n, shell) in shells.iter().enumerate() {
            ask(shell, &format!("{turn} {n}"));
            most = most.max(threads());
        }
    }
    assert!(most <= 8, "{most} threads");
    assert_eq!(settled(), before + 1);
    remove_file(command).unwrap();
}

#[test]
fn output_that_nobody_takes_does_not_stop_other_tabs() {
    let (shell, _) = start(ECHO);
    let (full, _) = start("echo $$; exec yes");
    let floods = [(); 4].map(|_| start("echo $$; exec yes").0);
    for flood in &floods {
        flood.set_foreground(false);
    }
    wait_full(&full);
    // These never stop, because their output is taken as it arrives.
    let take = || {
        for flood in &floods {
            while flood.try_output().is_some() {}
        }
    };
    let answers = (0..100).map(|n| ask_while(&shell, &n.to_string(), take));
    let quickest = answers.min().unwrap();
    // Leave room for a slow machine.
    assert!(quickest < Duration::from_millis(20), "{quickest:?}");
    assert!(full.ready.as_ref().unwrap().stopped());
}

#[test]
fn a_paste_that_nobody_reads_does_not_stop_other_tabs() {
    let (shell, _) = start(ECHO);
    let (blocked, ids) = start("stty raw -echo; echo $$; exec sleep 12");
    for n in 0..50 {
        blocked
            .send(Input::Write(PtyBytes::Owned(vec![b'a'; 64 * 1024])))
            .unwrap();
        ask(&shell, &n.to_string());
    }
    drop(blocked);
    assert_gone(&ids);
    ask(&shell, "after");
}

#[test]
fn tabs_that_ignore_hangups_end_together_and_delay_nobody() {
    let (shell, _) = start(ECHO);
    let command = script("#!/bin/sh\ntrap '' HUP; echo $$; sleep 12");
    let end_together = |_| {
        let (tabs, ids): (Vec<_>, Vec<_>) = (0..8).map(|_| open(&command)).unzip();
        let ids = ids.concat();
        let start = Instant::now();
        drop(tabs);
        let mut answers = 0;
        while ids.iter().all(|&pid| exists(pid)) {
            ask(&shell, &answers.to_string());
            answers += 1;
            assert!(start.elapsed() < LIMIT);
        }
        // They had their time to exit.
        assert!(start.elapsed() >= Duration::from_millis(100));
        assert_gone(&ids);
        // One after the other would take 800 ms.
        answers > 10 && start.elapsed() < Duration::from_millis(300)
    };
    // Leave room for a slow machine.
    let together = (0..5).any(end_together);
    remove_file(command).unwrap();
    assert!(together);
}

#[test]
fn leaving_the_app_ends_shells_that_were_just_closed_or_still_start() {
    if !alone(
        "leaving_the_app_ends_shells_that_were_just_closed_or_still_start",
        &[],
    ) {
        return;
    }
    let command = script("#!/bin/sh\ntrap '' HUP; echo $$; sleep 12");
    drop(open(&command).0);
    for _ in 0..8 {
        let launch = Launch {
            command: command.clone(),
            dir: std::env::temp_dir(),
            ..Launch::shell()
        };
        drop(Shell::open(launch, 80, 24, Arc::new(|| {})));
    }
    let start = Instant::now();
    wait_for_shutdown();
    assert!(start.elapsed() < Duration::from_secs(1));
    // SAFETY: this only asks for a child that has not been reaped. None is left.
    let left = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
    let err = io::Error::last_os_error().raw_os_error();
    assert_eq!((left, err), (-1, Some(libc::ECHILD)));
    remove_file(command).unwrap();
}

#[test]
fn a_shell_that_cannot_be_started_says_why() {
    let launch = Launch {
        command: "/var/empty/shell".into(),
        dir: std::env::temp_dir(),
        ..Launch::shell()
    };
    let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
    // Input for it goes nowhere.
    let _ = shell.send(Input::Write(PtyBytes::copy(b"x")));
    let reason = loop {
        // The terminal can echo the input first.
        if let Output::End(reason) = shell.recv_output(LIMIT).unwrap() {
            break reason;
        }
    };
    assert!(reason.contains("No such file"), "{reason}");
}

#[test]
fn visibility_queries_round_trip_through_the_raw_pty() {
    let query = b"\x1b[?998n\x1b[?2033h\x1b[?2033$p";
    let expected = b"\x1b[?999;2n\x1b[?999;2n\x1b[?2033;1$y\x1b[?999;1nK";
    let (shell, _) = start(&format!(
        r#"stty raw -echo; echo $$; read -r go; printf '\033[?998n\033[?2033h\033[?2033$p'; head -c {}"#,
        expected.len()
    ));
    let mut app = crate::app::tests::app();
    app.change_visibility(false);
    app.tab_mut().shell = Some(shell);
    app.tab().send(Input::Write(PtyBytes::copy(b"go\n")));
    let mut received = Vec::new();
    while let Output::Data(data) = app
        .tab()
        .shell
        .as_ref()
        .unwrap()
        .recv_output(START_LIMIT)
        .unwrap()
    {
        for &byte in data.as_slice() {
            if received.len() < query.len() {
                let tab = app.tab_mut();
                let shell = tab.shell.as_ref().unwrap();
                tab.term
                    .feed_with_reply_bytes(&[byte], |bytes| shell.send_reply(bytes));
            }
            received.push(byte);
            if received.len() == query.len() {
                app.change_visibility(true);
                app.write("K");
            }
        }
    }
    assert_eq!(received, [query.as_slice(), expected].concat());
}

#[test]
fn canonical_backspace_erases_one_utf8_character_unless_overridden() {
    let cat = |options: &str| {
        let (shell, _) = start(&format!(
            "stty -echo -opost {options} || exit 1; echo $$; exec /bin/cat"
        ));
        // 「あい」+ DEL + LF, then the same edit on ASCII, then EOF.
        let input = b"\xe3\x81\x82\xe3\x81\x84\x7f\nab\x7f\n\x04";
        shell.send(Input::Write(PtyBytes::copy(input))).unwrap();
        let mut received = Vec::new();
        while let Output::Data(data) = shell.recv_output(START_LIMIT).unwrap() {
            received.extend_from_slice(data.as_slice());
        }
        received
    };
    assert_eq!(cat(""), b"\xe3\x81\x82\na\n");
    assert_eq!(cat("-iutf8"), b"\xe3\x81\x82\xe3\x81\na\n");
}

#[test]
fn decbkm_backspace_reaches_the_raw_pty() {
    use crate::app::{KeyModifiers, TerminalKey};
    let (shell, _) = start("stty raw -echo; echo $$; head -c 6");
    let mut app = crate::app::tests::app();
    app.tab_mut().shell = Some(shell);
    for mode in [b"".as_slice(), b"\x1b[?67h", b"\x1b[?67l"] {
        app.tab_mut().term.feed(mode);
        for ctrl in [false, true] {
            app.send_key(
                TerminalKey::Backspace,
                KeyModifiers {
                    ctrl,
                    ..Default::default()
                },
            );
        }
    }
    let shell = app.tab().shell.as_ref().unwrap();
    let mut received = Vec::new();
    while let Output::Data(data) = shell.recv_output(START_LIMIT).unwrap() {
        received.extend_from_slice(data.as_slice());
    }
    assert_eq!(received, b"\x7f\x08\x08\x7f\x7f\x08");
}

#[test]
fn program_status_and_da1_round_trip_through_the_pty() {
    assert_pty_round_trip(
        "\x1b]7501;?\x1b\\\x1b[c",
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\\x1b[?62;22c",
    );
}

#[test]
fn osc21_round_trip_through_the_raw_pty() {
    assert_pty_round_trip(
        "\x1b]21;2=#abc;2=?\x07\x1b]21;2=?\x1b\\",
        b"\x1b]21;2=rgb:aa/bb/cc\x07\x1b]21;2=rgb:aa/bb/cc\x1b\\",
    );
}

fn assert_pty_round_trip(query: &str, expected: &[u8]) {
    let (shell, _) = start(&format!(
        r#"stty raw -echo; echo $$; read -r go; printf '%s' '{query}'; head -c {}"#,
        expected.len()
    ));
    shell.send(Input::Write(PtyBytes::copy(b"go\n"))).unwrap();
    let mut received = Vec::new();
    let mut term = hayatty_vt::Terminal::new(80, 24, Default::default());
    while let Output::Data(data) = shell.recv_output(START_LIMIT).unwrap() {
        for &b in data.as_slice() {
            if received.len() < query.len() {
                term.feed_with_reply_bytes(&[b], |bytes| shell.send_reply(bytes));
            }
            received.push(b);
        }
    }
    assert_eq!(received, [query.as_bytes(), expected].concat());
}

#[test]
fn pixel_mouse_reports_reach_the_raw_pty() {
    let expected = b"\x1b[<0;10;20M\x1b[<32;11;20M\x1b[<0;11;20m";
    let (shell, _) = start(&format!(
        "stty raw -echo; echo $$; head -c {}",
        expected.len()
    ));
    let mut a = crate::app::tests::app();
    a.spaces[0].tabs[1].shell = Some(shell);
    a.send_test_pixel_drag();
    let shell = a.tab().shell.as_ref().unwrap();
    let mut received = Vec::new();
    while let Output::Data(data) = shell.recv_output(START_LIMIT).unwrap() {
        received.extend_from_slice(data.as_slice());
    }
    assert_eq!(received, expected);
}
