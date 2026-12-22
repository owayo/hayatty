use super::*;
use std::{
    fs::{OpenOptions, remove_file},
    io::Write,
    os::unix::fs::OpenOptionsExt,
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
fn start(script: &str) -> (Shell, Vec<i32>) {
    let command = std::env::temp_dir().join(format!("hayatty-shell-{}", getrandom::u64().unwrap()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&command)
        .unwrap();
    writeln!(file, "#!/bin/sh\n{script}").unwrap();
    drop(file);
    let launch = Launch {
        command: command.clone(),
        dir: std::env::temp_dir(),
        ..Launch::shell()
    };
    let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
    let mut line = Vec::new();
    while !line.contains(&b'\n') {
        match shell.recv_output(LIMIT).unwrap() {
            Output::Data(data) => line.extend_from_slice(data.as_slice()),
            Output::End(reason) => panic!("No process IDs: {reason}"),
            Output::Directory(_) => panic!("unexpected inherited directory"),
        }
    }
    remove_file(command).unwrap();
    let ids = std::str::from_utf8(&line)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    (shell, ids)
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

#[test]
fn shell_exit_is_reaped_without_another_keystroke_or_dropping_the_tab() {
    let (shell, pids) = start("echo $$");
    assert!(matches!(shell.recv_output(LIMIT), Ok(Output::End(_))));
    assert_gone(&pids);
    drop(shell);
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
    let (shell, ids) = start(
        "stty -echo; echo $$; read -r go; head -c 32768 /dev/zero; read -r line; stty size; echo \"$line\"; head -c 131072 /dev/zero",
    );
    let write = |s: &[u8]| shell.send(Input::Write(PtyBytes::copy(s))).unwrap();
    write(b"go\n");
    let wait_full = || {
        let start = Instant::now();
        while !shell.ready.as_ref().unwrap().full() {
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_full();
    shell.send(Input::Resize(100, 30)).unwrap();
    write(b"ok\n");
    let mut bytes = Vec::new();
    while bytes.len() < 32768 + b"30 100\r\nok\r\n".len() {
        let Output::Data(data) = shell.recv_output(LIMIT).unwrap() else {
            panic!()
        };
        bytes.extend_from_slice(data.as_slice());
    }
    assert!(bytes[..32768].iter().all(|b| *b == 0));
    assert!(bytes[32768..].starts_with(b"30 100\r\nok\r\n"));
    wait_full();
    drop(shell);
    assert_gone(&ids);
}

#[test]
fn all_data_precedes_exit_across_multiple_pauses() {
    let (shell, ids) = start(
        "stty raw -echo; echo $$; head -c 1 >/dev/null; head -c 131072 /dev/zero; printf done",
    );
    shell.send(Input::Write(PtyBytes::copy(b"x"))).unwrap();
    let mut bytes = Vec::new();
    while let Output::Data(data) = shell.recv_output(LIMIT).unwrap() {
        bytes.extend_from_slice(data.as_slice());
    }
    assert_eq!(bytes.len(), 131072 + 4);
    assert!(bytes[..131072].iter().all(|b| *b == 0));
    assert_eq!(&bytes[131072..], b"done");
    assert_gone(&ids);
}
