use super::*;
use std::{
    fs::{OpenOptions, remove_file},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(3);

#[test]
fn new_shell_uses_hayatty_colors_even_when_the_launcher_disables_them() {
    let mut cmd = std::process::Command::new("/usr/bin/env");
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
    line.split_whitespace().map(|s| s.parse().ok()).collect()
}

fn open(command: &Path) -> (Shell, Vec<i32>) {
    let launch = Launch {
        command: command.into(),
        dir: std::env::temp_dir(),
        ..Launch::shell()
    };
    let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
    let mut text = Vec::new();
    let ids = loop {
        match shell.recv_output(LIMIT).unwrap() {
            Output::Data(data) => text.extend_from_slice(data.as_slice()),
            Output::End(reason) => panic!("No process IDs: {reason}"),
            Output::Directory(_) => panic!("unexpected inherited directory"),
        }
        // Rarely, sh first warns that a new job is already in its own process group.
        let mut lines = text.split_inclusive(|b| *b == b'\n');
        if let Some(ids) = lines.find_map(process_ids) {
            break ids;
        }
    };
    (shell, ids)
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

fn wait_full(shell: &Shell) {
    let start = Instant::now();
    while !shell.ready.as_ref().unwrap().full() {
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
        let start = Instant::now();
        enter("exit");
        assert_exited(&shell, "Exit 0");
        // A hangup sleeps for 100 ms. Anything quicker did not signal the shell.
        let quick = start.elapsed() < Duration::from_millis(100);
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
    // Unlike bash and zsh, dash does not open /dev/tty and so can close the PTY.
    let command = script(
        "#!/bin/dash
trap '' HUP; sleep 12 </dev/null >/dev/null 2>&1 &
echo $$ $!; exec </dev/null >/dev/null 2>&1; wait",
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
            let start = Instant::now();
            // Nothing reads all of this, so the shell exits with some still to write.
            let bytes = PtyBytes::Owned(vec![b'a'; 256 * 1024]);
            shell.send(Input::Write(bytes)).unwrap();
            assert_exited(&shell, "Exit 0");
            let quick = start.elapsed() < Duration::from_millis(100);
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
        .env("XDG_CONFIG_HOME", &root)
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
